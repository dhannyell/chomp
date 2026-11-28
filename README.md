<p align="center">
  <img src="docs/chomp-logo.svg" alt="Chomp" width="420">
</p>

<p align="center">
  <a href="https://github.com/dhannyell/chomp/releases"><img src="https://img.shields.io/github/v/release/dhannyell/chomp" alt="Latest release"></a>
  <a href="https://github.com/dhannyell/chomp/actions/workflows/release.yml"><img src="https://github.com/dhannyell/chomp/actions/workflows/release.yml/badge.svg" alt="Windows release build"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20x64-0078D4" alt="Windows x64">
  <img src="https://img.shields.io/badge/language-Rust-orange" alt="Rust">
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue" alt="MIT or Apache-2.0"></a>
</p>

Chomp is a Windows desktop tool for exploring RPF9 archives and previewing game assets. It is written in Rust with a [GPUI](https://www.gpui.rs/) interface.

> Chomp is an independent project, not affiliated with Rockstar Games or Take-Two. It does not include game files, keys, or lookup tables. You choose the game installation used by the application.

<p align="center">
  <img src="docs/screenshot.png" alt="Interface mockup: Chomp asset browser with archive tree, a grid of texture thumbnails and the texture viewer">
</p>

<p align="center">
  <img src="docs/animation-preview.gif" alt="Interface mockup: selecting clips, playback controls and turning the 3D view">
</p>

<p align="center">
  <sub>Interface illustrations with original placeholder content. No game assets are shown.</sub>
</p>

## Features

- **Archive browser:** browse RPF9 archives and nested archives, search by name, type or format, filter and sort results, and switch between list and grid views.
- **Encrypted indexes:** read supported encrypted TOCs using cipher material obtained from a local game executable, or use plaintext TOCs supplied by the user. Unknown builds may not be recognized.
- **Previews:** view texture dictionaries, supported 3D models, Bink 2 videos, AWC audio, heightmaps, PSO metadata, text and hexadecimal data. Export supported textures as PNG and extract individual entries.
- **Animation preview (experimental):** inspect animation dictionaries and play compatible human animations with a reference skeleton and model assembled from the game installation. Playback starts automatically; transport controls and manual resource selection are available. Compatibility varies by animation and game build.
- **Thumbnails:** on-demand video and texture thumbnails for visible results, with adjustable sizes.
- **File relations:** inspect references to and from assets using hashes found in metadata.
- **Texture mod workflow (experimental):** preview texture replacements on supported models and build replacement patches and a specification file. Loading these patches in-game requires a compatible external workflow.
- **Usability:** background indexing with cancellation, keyboard shortcuts, and English and Portuguese interface text.

Many assets are identified only by hashes. Chomp can use names recovered from game text or supplied name lists, but cannot recover every original name. Format support is incomplete; some assets cannot yet be previewed, edited or animated. Live game integration is not available.

## Getting started

1. Download the Windows executable from [Releases](https://github.com/dhannyell/chomp/releases), or build it using the instructions below.
2. Open Chomp and select the game folder containing `common.rpf` and `levels.rpf`.
3. Browse the archives or use the search bar. Indexing runs in the background and can be cancelled.

For encrypted indexes, Chomp looks for a supported executable in the selected folder and reads the needed material locally. It can also use plaintext indexes in `%LOCALAPPDATA%\chomp\toc` or the directories in `CHOMP_TOC`. Unsupported indexes appear as unavailable.

## Building

Install a current stable Rust toolchain on Windows. To build the compact distribution executable:

```powershell
cargo build --locked -p chomp-gui --profile dist
```

The executable is `target\dist\chomp.exe`. The `dist` profile strips symbols and optimizes for size. Run the tests with:

```powershell
cargo test --workspace --locked
```

Some optional tests require local game resources and are ignored by default. GitHub Actions builds and attaches a Windows executable when a release is published.

## User data

Settings, caches and generated indexes are stored under `%LOCALAPPDATA%\chomp`. Extraction and mod patch outputs are written to the destination you choose. Local profiles for discovered TOC layouts are stored in `cipher-profiles`; they contain locations in the executable rather than game lookup tables. `CHOMP_CIPHER_CACHE` overrides that directory.

## License

MIT or Apache-2.0, at your option ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).
