//! Mode B: a native child window over the viewport's rectangle, drawn by its
//! own render thread. The UI thread only moves the window and publishes the
//! camera and size; it never waits on the swapchain. Mouse input passes
//! through to GPUI (HTTRANSPARENT).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use crate::renderer::{Phases, Renderer};

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCHITTEST {
        return LRESULT(HTTRANSPARENT as isize);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// What the UI thread tells the render thread.
#[derive(Clone, Copy, Default)]
pub struct View {
    pub w: u32,
    pub h: u32,
    pub cam: (f32, f32, f32),
}

/// What the render thread reports back, reset by the reader.
#[derive(Default)]
pub struct Report {
    pub frames: u32,
    pub phases: Phases,
    pub slow: Vec<String>,
}

#[derive(Default)]
pub struct Shared {
    pub view: Mutex<View>,
    pub report: Mutex<Report>,
}

pub struct Child {
    hwnd: HWND,
    rect: (i32, i32, u32, u32),
    pub shared: Arc<Shared>,
}

impl Child {
    pub fn new(parent: isize, renderer: Renderer) -> Self {
        let hwnd = unsafe {
            let inst = GetModuleHandleW(None).unwrap();
            let class = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: inst.into(),
                lpszClassName: w!("chomp_viewport"),
                ..Default::default()
            };
            RegisterClassW(&class);
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("chomp_viewport"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
                0,
                0,
                16,
                16,
                Some(HWND(parent as _)),
                None,
                Some(inst.into()),
                None,
            )
            .expect("child window")
        };
        let shared = Arc::new(Shared::default());
        let raw = hwnd.0 as isize;
        let s = shared.clone();
        std::thread::Builder::new()
            .name("viewport-render".into())
            .spawn(move || render_loop(raw, renderer, s))
            .unwrap();
        Self { hwnd, rect: (0, 0, 0, 0), shared }
    }

    /// UI thread, every frame: move the window if the rectangle changed and
    /// publish the size and camera. Returns the time SetWindowPos took.
    pub fn place(&mut self, x: i32, y: i32, w: u32, h: u32, cam: (f32, f32, f32)) -> Option<Duration> {
        let mut took = None;
        if self.rect != (x, y, w, h) {
            let t = Instant::now();
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    x,
                    y,
                    w as i32,
                    h as i32,
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS,
                );
            }
            took = Some(t.elapsed());
            self.rect = (x, y, w, h);
        }
        *self.shared.view.lock().unwrap() = View { w, h, cam };
        took
    }
}

fn render_loop(hwnd: isize, mut r: Renderer, shared: Arc<Shared>) {
    let raw_window = raw_window_handle::RawWindowHandle::Win32(raw_window_handle::Win32WindowHandle::new(
        std::num::NonZeroIsize::new(hwnd).unwrap(),
    ));
    let raw_display = raw_window_handle::RawDisplayHandle::Windows(raw_window_handle::WindowsDisplayHandle::new());
    let surface = unsafe {
        r.instance
            .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(raw_display),
                raw_window_handle: raw_window,
            })
            .expect("surface")
    };
    let caps = surface.get_capabilities(&r.adapter);
    let format = caps.formats.iter().copied().find(|f| !f.is_srgb()).unwrap_or(caps.formats[0]);
    let debounce = Duration::from_millis(
        std::env::var("SPIKE_DEBOUNCE_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(0),
    );
    let mut configured = (0u32, 0u32);
    let mut last_configure: Option<Instant> = None;
    loop {
        let view = *shared.view.lock().unwrap();
        if view.w == 0 || view.h == 0 {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        let start = Instant::now();
        let mut ph = Phases::default();
        let due = last_configure.is_none_or(|l| l.elapsed() >= debounce);
        if configured != (view.w, view.h) && due {
            let t = Instant::now();
            surface.configure(
                &r.device,
                &wgpu::SurfaceConfiguration {
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    format,
                    width: view.w,
                    height: view.h,
                    // Paced by the display: this thread blocks in acquire,
                    // the UI thread never does.
                    present_mode: wgpu::PresentMode::AutoVsync,
                    desired_maximum_frame_latency: 2,
                    alpha_mode: wgpu::CompositeAlphaMode::Auto,
                    view_formats: vec![],
                    color_space: wgpu::SurfaceColorSpace::Auto,
                },
            );
            ph.add(1, t.elapsed());
            configured = (view.w, view.h);
            last_configure = Some(Instant::now());
        }
        if !r.render_surface(&surface, format, view.cam, &mut ph) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let total = start.elapsed();
        let mut rep = shared.report.lock().unwrap();
        rep.frames += 1;
        for (i, p) in ph.0.iter().enumerate() {
            if p.count > 0 {
                rep.phases.add(i, p.sum);
            }
        }
        // This thread waits in acquire by design (vsync); report frames that
        // took more than two refreshes.
        if total > Duration::from_millis(34) {
            let ms = |d: Duration| d.as_secs_f64() * 1000.0;
            let parts: Vec<String> = crate::renderer::PHASES
                .iter()
                .zip(ph.1.iter())
                .filter(|(_, d)| !d.is_zero())
                .map(|(n, d)| format!("{n} {:.1}", ms(*d)))
                .collect();
            rep.slow.push(format!("render thread frame {:.1} ms, {}x{} | {}", ms(total), view.w, view.h, parts.join(", ")));
        }
    }
}
