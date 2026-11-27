# Spike: a wgpu viewport inside GPUI (Windows)

gpui 0.2.2 (DirectX 11 + DirectComposition renderer on Windows), wgpu 30.0.2 (DX12), Rust 1.98.1.

## API finding

On Windows, GPUI exposes no native surface: `surface()` only accepts a `CVPixelBuffer` (macOS). GPUI's device is not reachable either. That leaves two strategies, both implemented in the same binary:

- **A — readback** (`SPIKE_MODE=readback`): wgpu draws into an offscreen texture, the pixels come back to the CPU and become a `RenderImage` painted by `window.paint_image` inside a `canvas`. The previous image is freed from the atlas with `window.drop_image`.
- **B — child window** (`SPIKE_MODE=child`): a child HWND with its own wgpu surface, positioned over the viewport's rectangle every frame. `WM_NCHITTEST → HTTRANSPARENT` lets the mouse through to GPUI.

## Measurements

A 1280×760 logical window (a 1554×1058 physical px viewport), instanced cubes, continuous rotation. "3D work" is the CPU time spent in the viewport's frame (for A, it includes the wait for the readback).

| Mode | Triangles | fps | mean 3D work | worst |
|---|---|---|---|---|
| A readback | 12 | 60 | 1.9–2.6 ms | 10.9 ms |
| A readback | 120 thousand | 60 | 2.2 ms | 5.2 ms |
| A readback | 1.2 million | 60 | 2.8–4.1 ms | 6.0 ms |
| B child window | 12 | 60 | 0.5 ms | 1.5 ms |
| B child window | 120 thousand | 60 | 0.5 ms | 1.1 ms |
| B child window | 1.2 million | 60 | 0.5 ms | 0.9 ms |

Both modes stay at the vsync ceiling (60 fps) under every load. In A, the cost of uploading the image (~6.5 MB a frame) to GPUI's atlas is outside the measurement, but it did not bring the fps down.

## Comparison

| | A readback | B child window |
|---|---|---|
| Cost | ~2–4 ms of CPU a frame (synchronous wait; can be pipelined with 2–3 buffers) + copy into the atlas | ~0.5 ms |
| GPUI overlays over the 3D (menus, tooltips, gizmo labels) | work (it is an image like any other) | hidden behind the child HWND |
| Clipping by scrolling/panels | automatic | manual |
| Portability | any GPUI platform | Win32 code per platform |
| Viewport with millions of triangles | yes (the cost does not grow with the scene) | yes |

## Visual check

Confirmed by the user: the cube shows and mode B is correct. In interactive use, though, mode B reached 70 ms in its worst frame.

## Mode B's 70 ms

The slow-frame log (`%TEMP%\chomp_viewport_slow.log`) showed the cause: `get_current_texture` blocked for 29–48 ms. GPUI sometimes draws two frames in a row (0.6 ms apart), each draw presented a 3D frame and the compositor's queue filled up. The UI thread then waited up to two vsyncs.

**Fix:** mode B renders on its own thread, at the vsync's pace (`AutoVsync`). The UI thread only moves the child window and publishes the camera and size; it never waits on the swapchain. After the fix, the per-frame work on the UI thread was ~0.5 ms (worst 1.5 ms).

**What remains:** mode B's 3D thread still misses whole vsyncs at times (waits of 33 to 83 ms, multiples of 16.7). With two independent swapchains, DWM sometimes misses the composition. How often varies widely between runs (from 2 to ~20 in 12–16 s). Using DirectComposition in wgpu (`WGPU_DX12_PRESENTATION_SYSTEM=visual`) or turning it off in GPUI (`GPUI_DISABLE_DIRECT_COMPOSITION=1`) did not fix it. Mode A, under the same conditions, had **zero** slow frames.

Resizing in mode B costs 3.6–8.7 ms per swapchain reconfiguration (worst 23 ms). `SPIKE_DEBOUNCE_MS=N` limits reconfigurations to one every N ms; in between, the compositor stretches the image.

## Pipelined readback in mode A

Now mode A's default (`SPIKE_SYNC=1` returns to the synchronous version). The UI thread never waits on the GPU:

1. `device.poll(Poll)` without blocking.
2. Take the newest frame whose copy has finished, if any (older ones are discarded unshown).
3. Draw the current frame into one of the 3 free buffers and call `map_async`; if all are busy, skip the draw.

The render target and buffers have a **capacity** rounded up to multiples of 256 px and are only recreated when the viewport grows past it. Below that, the frame is drawn in the target's corner (viewport + scissor) and only that region is copied, so resizing does not discard frames in flight. In the first version, which recreated everything on every size change, only 2–3 images a second arrived while resizing.

| Scenario | Version | mean UI-thread work | worst | images/s | latency |
|---|---|---|---|---|---|
| 120 thousand tris, still | synchronous | 2.7–3.9 ms | 6.5 ms | 60 | 0 frames |
| 120 thousand tris, still | pipelined | 1.6–1.7 ms | 3.2 ms | 60 | 1 frame |
| 1.2 million tris, still | synchronous | 4.6–6.0 ms | 7.4 ms | 60 | 0 frames |
| 1.2 million tris, still | pipelined | 1.5–1.7 ms | 2.8 ms | 60 | 1 frame |
| 120 thousand tris, resizing | synchronous | 3.6 ms | 19.3 ms | 60 | 0 frames |
| 120 thousand tris, resizing | pipelined | 1.6–1.7 ms | 2.4 ms | 60 | 1 frame |

The pipelined version's cost does not grow with the scene: what is left (~1.5 ms) is copying ~6.5 MB from the mapped memory into GPUI's image. Leaving out the first frame (pipeline creation, 12–14 ms), there was a single 73 ms spike in ~50 s with 1.2 million triangles, which did not repeat in two 12 s runs.

Possible next gains, if needed: copy the pixels on a helper thread (removes the remaining ~1.5 ms) and render the viewport only when the camera or the scene change, instead of every frame.

## Verdict

**The technical risk is settled:** an interactive 3D viewport inside GPUI on Windows is possible. GPUI stays as the GUI framework.

**Recommendation:** **A (readback) as the default.** It composes correctly with the rest of the interface, dropped no frames and works on any GPUI platform. With the pipelined readback, it costs ~1.5 ms a frame on the UI thread, regardless of the scene, with 1 frame of latency. B is ruled out as the default; it would only be reconsidered for a full-screen viewport, if A's latency becomes a problem.

**Lesson for Chomp:** the 3D renderer runs off the UI thread in both modes, and the UI only exchanges state with it (camera, scene, size, finished frame).

## How to run

```powershell
cargo build --release
$env:SPIKE_MODE='readback'; $env:SPIKE_INSTANCES='10000'; .\target\release\viewport.exe
$env:SPIKE_MODE='child'; .\target\release\viewport.exe
```

`SPIKE_SECONDS=N` closes the window after N seconds. Drag with the left button to orbit and use the wheel to zoom.
