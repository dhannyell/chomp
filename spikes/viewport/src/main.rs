//! Spike: a wgpu 3D viewport inside a GPUI window on Windows.
//!
//! SPIKE_MODE=readback (A, default): wgpu draws offscreen, the pixels are read
//! back and painted as a GPUI image. SPIKE_MODE=child (B): a native child
//! window with its own wgpu surface sits over the viewport's rectangle.
//! SPIKE_INSTANCES=N draws N cubes (12 triangles each). SPIKE_SECONDS=S quits
//! after S seconds. Drag with the left button to orbit, wheel to zoom.

mod child;
mod renderer;

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, Application, Bounds, Context, Corners, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point,
    RenderImage, ScrollWheelEvent, Window, WindowBounds, WindowOptions, canvas, div, prelude::*, px, rgb, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Readback,
    Child,
}

#[derive(Default)]
struct Stats {
    frames: u32,
    work: Duration,
    worst: Duration,
    since: Option<Instant>,
    line: String,
    phases: renderer::Phases,
    last_frame: Option<Instant>,
    images: u32,
    lag_sum: u64,
    skipped: u32,
}

struct Viewport {
    mode: Mode,
    /// Mode A draws on the UI thread; mode B hands it to the render thread.
    r: Option<renderer::Renderer>,
    tris: u64,
    yaw: f32,
    pitch: f32,
    zoom: f32,
    drag: Option<Point<Pixels>>,
    last: Option<Arc<RenderImage>>,
    child: Option<child::Child>,
    stats: Stats,
    resize: bool,
    start: Instant,
    /// SPIKE_SYNC=1: mode A waits for each readback (the first version).
    sync: bool,
}

impl Viewport {
    /// Runs in the canvas's prepaint: draws the 3D frame for this rectangle.
    fn frame(&mut self, bounds: Bounds<Pixels>, window: &mut Window) -> Option<Arc<RenderImage>> {
        let scale = window.scale_factor();
        let w = (f32::from(bounds.size.width) * scale).round() as u32;
        let h = (f32::from(bounds.size.height) * scale).round() as u32;
        if w == 0 || h == 0 {
            return None;
        }
        if self.drag.is_none() {
            self.yaw += 0.01; // keep it moving so every frame does real work
        }
        let t = Instant::now();
        let out = match self.mode {
            Mode::Readback => {
                let r = self.r.as_mut().unwrap();
                let mvp = r.mvp(self.yaw, self.pitch, self.zoom, w, h);
                let frame = if self.sync {
                    Some((w, h, r.render_offscreen(w, h, mvp)))
                } else {
                    let (rb, drew) = r.render_offscreen_async(w, h, mvp);
                    if !drew {
                        self.stats.skipped += 1;
                    }
                    rb.map(|rb| {
                        self.stats.lag_sum += rb.lag;
                        (rb.w, rb.h, rb.bgra)
                    })
                };
                if let Some((fw, fh, bgra)) = frame {
                    self.stats.images += 1;
                    let img = image::RgbaImage::from_raw(fw, fh, bgra).expect("size");
                    let new = Arc::new(RenderImage::new(vec![image::Frame::new(img)]));
                    if let Some(old) = self.last.replace(new) {
                        let _ = window.drop_image(old);
                    }
                }
                self.last.clone()
            }
            Mode::Child => {
                if self.child.is_none() {
                    let Ok(handle) = HasWindowHandle::window_handle(window) else { return None };
                    let RawWindowHandle::Win32(h32) = handle.as_raw() else { return None };
                    self.child = Some(child::Child::new(h32.hwnd.get(), self.r.take().unwrap()));
                }
                let c = self.child.as_mut().unwrap();
                let x = (f32::from(bounds.origin.x) * scale).round() as i32;
                let y = (f32::from(bounds.origin.y) * scale).round() as i32;
                if let Some(d) = c.place(x, y, w, h, (self.yaw, self.pitch, self.zoom)) {
                    self.stats.phases.add(0, d);
                }
                None
            }
        };
        let work = t.elapsed();
        let dragging = self.drag.is_some();
        let s = &mut self.stats;
        // Slow frames, one line each: our own work over 20 ms, or a gap over
        // 50 ms since the previous frame (time spent outside our code).
        let gap = s.last_frame.map(|l| t.duration_since(l)).unwrap_or_default();
        s.last_frame = Some(t);
        if work > Duration::from_millis(20) || gap > Duration::from_millis(50) {
            let ms = |d: Duration| d.as_secs_f64() * 1000.0;
            let phases: Vec<String> = renderer::PHASES
                .iter()
                .zip(s.phases.1.iter())
                .filter(|(_, d)| !d.is_zero())
                .map(|(n, d)| format!("{n} {:.1}", ms(*d)))
                .collect();
            let line = format!(
                "SLOW work {:.1} ms, gap {:.1} ms, {w}x{h}, drag {dragging} | {}",
                ms(work),
                ms(gap),
                phases.join(", ")
            );
            log_slow(&line);
        }
        s.phases.1 = Default::default();
        s.frames += 1;
        s.work += work;
        s.worst = s.worst.max(work);
        let since = *s.since.get_or_insert_with(Instant::now);
        let el = since.elapsed();
        if el >= Duration::from_secs(2) {
            s.line = format!(
                "{} {}x{} {} tris | {:.1} fps | 3D work avg {:.2} ms, worst {:.2} ms",
                if self.mode == Mode::Readback { "A readback" } else { "B child-hwnd" },
                w,
                h,
                self.tris,
                s.frames as f64 / el.as_secs_f64(),
                s.work.as_secs_f64() * 1000.0 / s.frames as f64,
                s.worst.as_secs_f64() * 1000.0,
            );
            if self.mode == Mode::Readback {
                let images = s.images.max(1) as f64;
                s.line += &format!(
                    " | {} | new images {:.1}/s, latency {:.2} frames, skipped {}",
                    if self.sync { "sync" } else { "pipelined" },
                    s.images as f64 / el.as_secs_f64(),
                    if self.sync { 0.0 } else { 1.0 + s.lag_sum as f64 / images },
                    s.skipped
                );
                s.images = 0;
                s.lag_sum = 0;
                s.skipped = 0;
            }
            println!("{}", s.line);
            if let Some(c) = &self.child {
                let rep = std::mem::take(&mut *c.shared.report.lock().unwrap());
                for line in &rep.slow {
                    log_slow(line);
                }
                println!("    render thread {:.1} fps", rep.frames as f64 / el.as_secs_f64());
                let mut all = rep.phases;
                all.0[0] = s.phases.0[0];
                let parts: Vec<String> = renderer::PHASES
                    .iter()
                    .zip(all.0.iter())
                    .filter(|(_, p)| p.count > 0)
                    .map(|(n, p)| {
                        format!(
                            "{n} x{} avg {:.2} worst {:.2}",
                            p.count,
                            p.sum.as_secs_f64() * 1000.0 / p.count as f64,
                            p.worst.as_secs_f64() * 1000.0
                        )
                    })
                    .collect();
                println!("    {}", parts.join(" | "));
                s.phases = Default::default();
            }
            s.frames = 0;
            s.work = Duration::ZERO;
            s.worst = Duration::ZERO;
            s.since = Some(Instant::now());
        }
        out
    }
}

fn log_slow(line: &str) {
    println!("{line}");
    use std::io::Write;
    let path = std::env::temp_dir().join("chomp_viewport_slow.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

impl Viewport {
    /// SPIKE_RESIZE=1 swings the sidebar's width, so the viewport changes
    /// size every frame, as while the user drags a splitter or a window edge.
    fn sidebar(&self) -> f32 {
        if self.resize { 220.0 + 150.0 * (self.start.elapsed().as_secs_f32() * 2.0).sin() } else { 220.0 }
    }
}

impl Render for Viewport {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.request_animation_frame();
        let entity = cx.entity();
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x1e1f22))
            .text_color(rgb(0xdddddd))
            .child(
                div().p_2().text_sm().child(if self.stats.line.is_empty() {
                    "measuring...".to_string()
                } else {
                    self.stats.line.clone()
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .gap_2()
                    .p_2()
                    .child(
                        // A sidebar, to check that GPUI layout keeps working beside the viewport.
                        div().w(px(self.sidebar())).bg(rgb(0x2b2d31)).p_2().text_sm().child("asset tree (GPUI)"),
                    )
                    .child(
                        div()
                            .id("viewport")
                            .flex_1()
                            .relative()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, e: &MouseDownEvent, _, _| this.drag = Some(e.position)),
                            )
                            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.drag = None))
                            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                                if let Some(p) = this.drag {
                                    if e.pressed_button != Some(MouseButton::Left) {
                                        this.drag = None;
                                        return;
                                    }
                                    let d = e.position - p;
                                    this.yaw -= f32::from(d.x) * 0.01;
                                    this.pitch = (this.pitch + f32::from(d.y) * 0.01).clamp(-1.5, 1.5);
                                    this.drag = Some(e.position);
                                    cx.notify();
                                }
                            }))
                            .on_scroll_wheel(cx.listener(|this, e: &ScrollWheelEvent, w, cx| {
                                let dy = f32::from(e.delta.pixel_delta(w.line_height()).y);
                                this.zoom = (this.zoom * (1.0 - dy * 0.002)).clamp(0.2, 5.0);
                                cx.notify();
                            }))
                            .child(
                                canvas(
                                    move |bounds, window, cx| entity.update(cx, |this, _| this.frame(bounds, window)),
                                    |bounds, img, window, _| {
                                        if let Some(img) = img {
                                            let _ = window.paint_image(bounds, Corners::default(), img, 0, false);
                                        }
                                    },
                                )
                                .size_full(),
                            )
                            .child(
                                // A GPUI element over the viewport: shows whether overlays (menus,
                                // tooltips, gizmo labels) stay on top in each mode.
                                div()
                                    .absolute()
                                    .top_2()
                                    .left_2()
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .bg(rgb(0x5865f2))
                                    .text_sm()
                                    .child("GPUI overlay"),
                            ),
                    ),
            )
    }
}

fn main() {
    let mode = match std::env::var("SPIKE_MODE").as_deref() {
        Ok("child") => Mode::Child,
        _ => Mode::Readback,
    };
    let instances: u32 = std::env::var("SPIKE_INSTANCES").ok().and_then(|s| s.parse().ok()).unwrap_or(1);
    let resize = std::env::var_os("SPIKE_RESIZE").is_some();
    let seconds: Option<u64> = std::env::var("SPIKE_SECONDS").ok().and_then(|s| s.parse().ok());
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1280.), px(760.)), cx);
        cx.open_window(
            WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() },
            |_, cx| {
                let r = renderer::Renderer::new(instances);
                let tris = r.triangles();
                cx.new(|_| Viewport {
                    mode,
                    r: Some(r),
                    tris,
                    yaw: 0.6,
                    pitch: 0.4,
                    zoom: 1.0,
                    drag: None,
                    last: None,
                    child: None,
                    stats: Stats::default(),
                    resize,
                    start: Instant::now(),
                    sync: std::env::var_os("SPIKE_SYNC").is_some(),
                })
            },
        )
        .unwrap();
        cx.activate(true);
        if let Some(s) = seconds {
            cx.spawn(async move |cx| {
                cx.background_executor().timer(Duration::from_secs(s)).await;
                let _ = cx.update(|cx| cx.quit());
            })
            .detach();
        }
    });
}
