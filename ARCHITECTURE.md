# Chomp — architecture

A tool to view, edit and repack the assets in RPF9 archives (games on the RAGE engine), with a graphical interface. Working name.

## Goal and principles

1. **Offline first.** Everything works with the game's files alone: opening, searching, viewing, editing and building mods. The live link to the game is optional.
2. **The PC version is coming.** It should arrive in a few months. Nothing outside the platform and bridge crates depends on where the game runs.
3. **The platform is a parameter.** Xbox and PC differ in texture tiling, audio codec and maybe vertex formats. The differences sit behind a trait, not scattered around.
4. **Mods are layers, not edits.** The original archives are never changed. Each mod is an overlay: a small unsigned rpf plus an entry in the content manifest.
5. **Mods ship without Rockstar's assets.** The package carries only what the author made or changed.
6. **One core for the GUI and the CLI.** The GUI only calls the same crates the CLI uses. Mod builds are reproducible and run in CI.
7. **Game data stays out of the repository.** Indexes, caches and name dictionaries live in a user data directory, never in git.

## Overview

```mermaid
flowchart TB
  gui[chomp-gui<br/>GPUI] --> app
  cli[chomp-cli] --> app
  app[chomp-app<br/>use cases] --> mod[chomp-mod]
  app --> index[chomp-index]
  app --> render[chomp-render<br/>wgpu]
  app --> bridge[chomp-bridge<br/>trait RuntimeBridge]
  mod --> formats[chomp-formats]
  index --> formats
  render --> formats
  formats --> vfs[chomp-vfs<br/>RPF9]
  formats --> platform[chomp-platform<br/>trait Platform]
  vfs --> platform
  platform --> xbox[platform-xbox]
  platform --> pc[platform-pc<br/>at launch]
  bridge --> bp[bridge-pc-dll<br/>at launch]
```

Dependency rule: arrows only point down. `chomp-vfs`, `chomp-formats` and `chomp-platform` are pure (bytes in, bytes out, no threads or UI) and are tested with synthetic fixtures.

## Crates

### chomp-platform — what changes between Xbox and PC

```rust
pub trait Platform: Send + Sync {
    fn id(&self) -> PlatformId;                       // Xbox, Pc
    fn texture_layout(&self, d: &TextureDesc) -> Layout; // tiled (RDNA2) or linear
    fn decode_texture(&self, t: &RawTexture) -> Result<Image>; // detile + BCPack + BCn
    fn encode_texture(&self, img: &Image, fmt: Format) -> Result<RawTexture>;
    fn decode_audio(&self, s: &RawSound) -> Result<Pcm>;       // Opus on Xbox
}
```

- **platform-xbox:** RDNA2/GFX10.3 tiling, BCPack, Opus (AWC).
- **platform-pc** is written at launch. Assumptions to confirm: linear textures, audio in another codec.

### chomp-vfs — RPF9 archives

RPF9 reader and writer.

- Reading: header, TOC, entries, zlib and literal blocks, nested RPFs, the `OS6PATH1` trailer.
- Writing: unsigned RPF9 (`pack`).
- **Index (TOC):** Chomp does not decrypt archives. It reads:
  - `Unsigned`: plain archives (the mods).
  - `Plaintext`: a plain index the user provides (`toc_<salt>_NNN.bin` in `%LOCALAPPDATA%\chomp\toc`), matched to the archive by its header.
- On-demand reads with `ReadAt`/mmap. Never load a 76 GB archive whole.
- Name dictionary: the index holds only hashes of the lowercase path (a 32-bit JOAAT and a 64-bit hash). Names come from the game's own text (`harvest`), from names put together out of its words and naming conventions and confirmed by the 64-bit hash (`namegen`), and from the user's path lists. The first two are found once per game version, in the background, and kept in the names folder.

### chomp-formats — asset types

Each format turns into a neutral representation and back:

| Format | Representation | Read | Write |
|---|---|---|---|
| Texture (dictionary, resource 5) | `Image` (RGBA + mips) | mip 0: RDNA2 detiling (SW_4KB_S etc.) + BC1-7, RGBA8, R16 | later |
| Drawable (`#dr`) | `Mesh` (LODs, geometries, materials) | yes | yes (1 LOD for now) |
| Meta/XML (`CDataFileMgr__ContentDef` etc.) | typed tree + text | yes | yes |
| Audio (AWC, `ADAT`) | `Sound` (PCM + metadata) | Opus: waveform and player | later |
| Video (Bink 2) | frames + audio | player (alpha over a checkerboard) | no |
| Unknown | hex + magic | yes | raw replacement |

`detect(bytes) -> Kind` identifies the type by magic and header, never by extension.

### chomp-index — index and search

- SQLite with FTS5, one file per game build (`<data>/builds/<exe hash>/index.db`).
- Tables: `archive`, `entry` (numeric path, offset, sizes, flags), `name` (hash → candidates, source), `asset` (type, dimensions, counts, content hash), `text` (FTS over XML/meta).
- Incremental, parallel (rayon) and resumable indexing. Thumbnails generated on demand and cached.
- **Diff between builds:** compares by name hash and content hash (Xbox 1.0.2.1 vs. PC, or patch vs. patch) and lists what was added, removed, changed or moved between archives.

### chomp-mod — mod project and layers

```toml
# mod.toml
[mod]
name = "cube-in-the-prison"
version = "0.1.0"
game = ">=1.0.2.1"

[[replace]]                 # overrides an existing asset by name
target = "platform:/levels/americas/.../prop_table.#dr"
source = "assets/cube.glb"

[[add]]                     # new asset
path = "mymod/cube.#dr"
source = "assets/cube.glb"
```

- **Build:** converts the sources (GLB → drawable, PNG → TTPF), produces a small unsigned rpf and a content manifest patch (`ContentChangeSetDef`/`ContentDef`) that mounts that rpf after the original.
- **Layers:** the mods' order sets their priority. Conflicts are detected by name hash before installing and shown to the user.
- **Distribution package:** only the author's sources and outputs, plus the manifest. Not a byte of original assets.
- **Installation:** one `Installer` per runtime (the loader's mod folder). Uninstalling leaves nothing behind.

### chomp-bridge — live link (optional)

```rust
pub trait RuntimeBridge: Send + Sync {
    fn status(&self) -> BridgeStatus;
    fn loaded_assets(&self) -> Result<Vec<LoadedAsset>>;           // what is loaded right now
    fn pick(&self, x: u32, y: u32) -> Result<Option<PickResult>>;  // pixel → draw → resources
    fn hot_reload(&self, target: AssetRef, data: &[u8]) -> Result<()>;
    fn trace(&self, on: bool) -> Result<()>;                       // record the assets loaded along a stretch
}
```

- Transport: a local named pipe with serialized messages (postcard). The game never depends on the tool being open.
- **bridge-pc-dll:** a DLL injected at launch, with file/streaming hooks and D3D12 hooks for picking.
- **Single-player only.** If an anti-cheat is active, the bridge refuses to start.

### chomp-render — preview

- Its own wgpu renderer: mesh with basic materials, texture with mips and channels, grid and orbit camera.
- The same code draws the GUI's viewport and the index's headless thumbnails.

### chomp-app, chomp-cli, chomp-gui

- **chomp-app:** use cases (open a build, search, preview, replace, build a mod, install), with progress and cancellation. It is the only API the interfaces see.
- **chomp-cli:** list, extract and pack archives, plus `mod build`, `mod install` and `index`. Optional JSON output.
- **chomp-gui (GPUI):** virtualized archive tree, search with filters (type, archive, size), preview panel, mod project editor and a "live" panel when a bridge is present.

## Main flows

1. **Open a build:** pick the game folder → detect the platform and build from the exe hash → choose the TocSource → index in the background.
2. **View:** search → select → `detect` → decode through `Platform` → preview.
3. **Make a mod:** "replace with…" on an asset → it goes into `mod.toml` → build → rpf + manifest patch.
4. **Live:** click in the game → `pick` → the tool opens the asset in the index → edit → `hot_reload`.

## User data

`%LOCALAPPDATA%\chomp\` holds indexes, thumbnails, plain indexes and name dictionaries. None of it goes into a repository or a mod package.

## Risks and unknowns

| Risk | Impact | Mitigation |
|---|---|---|
| wgpu viewport inside GPUI | high | spike before anything else; plan B: egui + wgpu, without touching the core |
| Different PC formats | medium | `Platform` isolates them; index the PC version at launch and compare with the diff between builds |
| Manifest override not yet validated in game | high | validate with the cube in game before building the full `chomp-mod` |
| Anti-cheat on PC | medium | full offline mode; bridge single-player only |
| Rare audio codecs (2 and 5, ~0.5% of sounds) | low | shown without decoding; the rest is Opus |

## Phases

0. **Spikes:** wgpu viewport in GPUI; validate the manifest override in game (the cube).
1. **Reading:** `chomp-vfs`, `chomp-platform` + xbox, `detect`, CLI.
2. **Index and search:** `chomp-index`, GUI with tree, search and text/hex preview.
3. **Visual preview:** textures, then drawables, through `chomp-render`.
4. **Mods:** `mod.toml`, build, layers, conflicts, installer.
5. **Live (prototype):** bridge with `loaded_assets`, `pick` and `hot_reload`.
6. **PC launch:** `platform-pc`, a `TocSource` for PC, installer and `bridge-pc-dll`.
