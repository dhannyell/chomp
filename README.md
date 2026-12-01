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

# Chomp — RPF9 archive and asset viewer

Chomp is an open-source Windows desktop tool for browsing local RPF9 archives, previewing 3D models and game assets, and exporting supported content as GLB (glTF), DDS, PNG, WAV, or Ogg Opus. It is written in Rust with a [GPUI](https://www.gpui.rs/) interface.

> Chomp is an independent project and is not affiliated with or endorsed by Rockstar Games or Take-Two.

# Interface

World map

<table>
  <tr>
    <td width="56%" align="center"><img src="docs/world-map-3d.png" alt="Chomp mockup of 3D exploration over a fictional waterfront, with a minimap and coordinates"><br><sub>3D exploration</sub></td>
    <td width="44%" align="center"><img src="docs/world-map.png" alt="Chomp mockup of the same waterfront in the tilted cartographic view"><br><sub>Interactive map</sub></td>
  </tr>
</table>


File Explorer 

<p align="center">
  <img src="docs/screenshot.png" alt="Interface mockup: Chomp asset browser with archive tree, a grid of texture thumbnails and the texture viewer">
</p>

Animations

<p align="center">
  <img src="docs/animation-preview.gif" alt="Interface mockup: selecting clips, playback controls and turning the 3D view">
</p>

Preview 3D Models
<p align="center">
  <img src="docs/model-export.gif" alt="Interface mockup: rotating a sample rover, choosing GLB model from the Export menu, and saving the file">
</p>

<p align="center">
  <sub>Interface mockups with original sample content.</sub>
</p>

## Features

- **Archive browser:** browse RPF9 archives and nested archives, search by name, type or format, filter and sort results, and switch between list and grid views.
- **3D models and assemblies:** export a drawable, a set of selected model parts, or a supported character in its default outfit as a binary glTF (GLB). Character exports preserve separate objects for the parts and bind compatible meshes to a shared skeleton. Supported base-color textures are embedded when available. Cataloged vehicles can be previewed and their bodies exported as GLB.
- **Collision viewer:** overlay supported BVH v6 collision geometry on the matching model, choose the hierarchy level, and navigate between related model and BVH entries.
- **Texture viewer and export:** inspect RGBA, RGB, or individual channels, preview two-channel normal maps with reconstructed blue, and browse array layers and cubemap faces. Export the current view as PNG or save supported textures as DDS with their mipmaps and layers. Export entire dictionaries as PNG or DDS. Volume textures are currently unsupported.
- **Audio player and export:** browse and play supported sounds in AWC banks, including multitrack playback. Export individual sounds or whole banks as WAV or Ogg Opus where supported, or save all tracks of a multitrack sound as channels in one WAV.
- **Video player:** watch Bink 2 videos with optional subtitles in the languages available for the clip. MP4 export requires FFmpeg on the system PATH.
- **World map (experimental):** explore supported regions in a streamed 3D viewer or use the interactive map to find destinations and travel. The minimap and close-up map redraw nearby cartographic meshes for sharper detail.
- **Other previews:** inspect heightmaps, PSO metadata, text, and hexadecimal data.
- **Animation preview (experimental):** inspect animation dictionaries and play compatible human animations with a reference skeleton and model assembled from the game installation. Playback starts automatically; transport controls and manual resource selection are available. Compatibility varies by animation and game build.
- **Thumbnails:** on-demand video and texture thumbnails for visible results, with adjustable sizes.
- **File relations:** inspect references to and from assets using hashes found in metadata.
- **Texture mod workflow (experimental):** preview texture replacements on supported models and build replacement patches and a specification file. Loading these patches in-game requires a compatible external workflow.
- **Usability:** background indexing with cancellation, editable search with selection, copy and paste, resizable media lists, keyboard shortcuts, and English and Portuguese interface text.

Many entries appear under their hashes until Chomp can resolve a name from local game text or a user-supplied name list. Preview, export, and animation support vary by format and build.

## Getting started

1. Download the Windows executable from [Releases](https://github.com/dhannyell/chomp/releases), or build it using the instructions below.
2. Open Chomp and select the local game folder containing `common.rpf` and `levels.rpf`.
3. Once Chomp has a usable index, open **Search** to browse the archives or use the search bar. Indexing runs in the background and can be cancelled.
4. Select an asset. **Export** saves the entry in its native format. Open the arrow beside it for the available conversions and batch exports. The save location follows your extraction preferences.

For a manually assembled GLB, add the pieces through the export menu, then choose **GLB assembly**. For a character recognized in the part catalogs, choose **Character … as GLB** from the same menu. If a skinned model requires a different rig, choose a compatible skeleton under **Animation reference**. Some character materials depend on game-specific texture composition and may export without a base-color image.

If you made texture replacement patches before the mip-tail fix, regenerate them so the smallest mipmaps are written to the correct locations.

## RPF9 compatibility

Chomp can open compatible RPF9 archives from any game. Grand Theft Auto VI (GTA VI) is currently the only known title that uses this version of the format. Support can vary by build.

Chomp uses the archive's table of contents (TOC) to list entries. When a compatible local executable is available in the selected folder, Chomp reads supported encrypted indexes locally. Chomp also accepts user-supplied plaintext TOCs from `%LOCALAPPDATA%\chomp\toc` or the directories listed in `CHOMP_TOC`. Archives with unsupported indexes appear as unavailable.

Chomp releases include the tool. Supply your own authorized game files separately. Game archives, executables, assets, and game keys are not included.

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

Settings, caches and generated indexes are stored under `%LOCALAPPDATA%\chomp`. Extraction and mod patch outputs are written to the destination you choose. Local TOC profiles are stored in `cipher-profiles` and record locations in the executable. `CHOMP_CIPHER_CACHE` overrides that directory.

## License

Chomp's source code is available under MIT or Apache-2.0, at your option ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)). Game content and third-party marks remain subject to their respective rights and terms.
