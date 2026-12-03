//! Borderless custom titlebar support on Windows for `wgpui` (`winit`) windows.
//!
//! `wgpui` creates native Win32 windows with the default system titlebar and does
//! not wire `TitlebarOptions::appears_transparent` or `WindowControlArea`. This
//! module removes the system titlebar via `WM_NCCALCSIZE` (preserving native
//! resize borders, DWM drop shadow, rounded corners, and Aero Snap) and triggers
//! native window dragging from Chomp's own titlebar.

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;

    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    type Hwnd = isize;
    type Hmonitor = isize;
    type Wparam = usize;
    type Lparam = isize;
    type Lresult = isize;
    type WndProc = unsafe extern "system" fn(Hwnd, u32, Wparam, Lparam) -> Lresult;

    const GWLP_WNDPROC: i32 = -4;
    const GWL_STYLE: i32 = -16;
    const WS_THICKFRAME: isize = 0x0004_0000;
    const WS_CAPTION: isize = 0x00C0_0000;

    const WM_NCDESTROY: u32 = 0x0082;
    const WM_NCCALCSIZE: u32 = 0x0083;
    const WM_NCHITTEST: u32 = 0x0084;
    const WM_NCLBUTTONDOWN: u32 = 0x00A1;

    const HTCLIENT: Lresult = 1;
    const HTCAPTION: Wparam = 2;
    const HTTOP: Lresult = 12;
    const HTTOPLEFT: Lresult = 13;
    const HTTOPRIGHT: Lresult = 14;

    const SM_CXSIZEFRAME: i32 = 32;
    const SM_CYSIZEFRAME: i32 = 33;
    const SM_CXPADDEDBORDER: i32 = 92;

    const MONITOR_DEFAULTTONEAREST: u32 = 2;

    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_FRAMECHANGED: u32 = 0x0020;

    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;

    // Null-terminated UTF-16 property name: "ChompOrigWndProc\0".
    const ORIG_PROC_PROP: &[u16] = &[
        b'C' as u16, b'h' as u16, b'o' as u16, b'm' as u16, b'p' as u16,
        b'O' as u16, b'r' as u16, b'i' as u16, b'g' as u16,
        b'W' as u16, b'n' as u16, b'd' as u16, b'P' as u16, b'r' as u16, b'o' as u16, b'c' as u16,
        0,
    ];

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct NccalcsizeParams {
        rgrc: [Rect; 3],
        lppos: *mut c_void,
    }

    #[repr(C)]
    struct MonitorInfo {
        cb_size: u32,
        rc_monitor: Rect,
        rc_work: Rect,
        dw_flags: u32,
    }

    #[repr(C)]
    struct Margins {
        left: i32,
        right: i32,
        top: i32,
        bottom: i32,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetWindowLongPtrW(hwnd: Hwnd, index: i32, new_long: isize) -> isize;
        fn GetWindowLongPtrW(hwnd: Hwnd, index: i32) -> isize;
        fn CallWindowProcW(prev: WndProc, hwnd: Hwnd, msg: u32, wp: Wparam, lp: Lparam) -> Lresult;
        fn SetPropW(hwnd: Hwnd, name: *const u16, data: *mut c_void) -> i32;
        fn GetPropW(hwnd: Hwnd, name: *const u16) -> *mut c_void;
        fn RemovePropW(hwnd: Hwnd, name: *const u16) -> *mut c_void;
        fn GetSystemMetrics(index: i32) -> i32;
        fn IsZoomed(hwnd: Hwnd) -> i32;
        fn GetWindowRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
        fn MonitorFromWindow(hwnd: Hwnd, flags: u32) -> Hmonitor;
        fn GetMonitorInfoW(hmonitor: Hmonitor, lpmi: *mut MonitorInfo) -> i32;
        fn SetWindowPos(
            hwnd: Hwnd,
            insert_after: Hwnd,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
        fn ReleaseCapture() -> i32;
        fn SendMessageW(hwnd: Hwnd, msg: u32, wp: Wparam, lp: Lparam) -> Lresult;
    }

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmExtendFrameIntoClientArea(hwnd: Hwnd, margins: *const Margins) -> i32;
        fn DwmSetWindowAttribute(
            hwnd: Hwnd,
            attr: u32,
            value: *const c_void,
            size: u32,
        ) -> i32;
    }

    fn hwnd_of(window: &gpui::Window) -> Option<Hwnd> {
        match HasWindowHandle::window_handle(window).ok()?.as_raw() {
            RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
            _ => None,
        }
    }

    fn resize_frame_insets() -> (i32, i32) {
        unsafe {
            let pad = GetSystemMetrics(SM_CXPADDEDBORDER);
            (
                GetSystemMetrics(SM_CXSIZEFRAME) + pad,
                GetSystemMetrics(SM_CYSIZEFRAME) + pad,
            )
        }
    }

    unsafe extern "system" fn frameless_wndproc(
        hwnd: Hwnd,
        msg: u32,
        wparam: Wparam,
        lparam: Lparam,
    ) -> Lresult {
        let orig_ptr = unsafe { GetPropW(hwnd, ORIG_PROC_PROP.as_ptr()) };
        if orig_ptr.is_null() {
            return 0;
        }
        let orig: WndProc = unsafe { std::mem::transmute(orig_ptr) };

        match msg {
            WM_NCCALCSIZE if wparam != 0 => {
                let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
                // Borderless fullscreen clears WS_CAPTION/WS_THICKFRAME; leave its rect untouched.
                if (style & WS_CAPTION) != 0 && (style & WS_THICKFRAME) != 0 {
                    let params = unsafe { &mut *(lparam as *mut NccalcsizeParams) };
                    if unsafe { IsZoomed(hwnd) } != 0 {
                        let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
                        let mut info = MonitorInfo {
                            cb_size: std::mem::size_of::<MonitorInfo>() as u32,
                            rc_monitor: Rect::default(),
                            rc_work: Rect::default(),
                            dw_flags: 0,
                        };
                        if mon != 0 && unsafe { GetMonitorInfoW(mon, &mut info) } != 0 {
                            params.rgrc[0] = info.rc_work;
                        } else {
                            let (fx, fy) = resize_frame_insets();
                            params.rgrc[0].left += fx;
                            params.rgrc[0].top += fy;
                            params.rgrc[0].right -= fx;
                            params.rgrc[0].bottom -= fy;
                        }
                    } else {
                        let (fx, fy) = resize_frame_insets();
                        params.rgrc[0].left += fx;
                        params.rgrc[0].right -= fx;
                        params.rgrc[0].bottom -= fy;
                    }
                }
                return 0;
            }
            WM_NCHITTEST => {
                let hit = unsafe { CallWindowProcW(orig, hwnd, msg, wparam, lparam) };
                if hit == HTCLIENT && unsafe { IsZoomed(hwnd) } == 0 {
                    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
                    if (style & WS_THICKFRAME) != 0 {
                        let mut rect = Rect::default();
                        if unsafe { GetWindowRect(hwnd, &mut rect) } != 0 {
                            let x = (lparam & 0xFFFF) as i16 as i32;
                            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                            let (fx, fy) = resize_frame_insets();
                            let top_border = fy.max(6);
                            let side_border = fx.max(6);
                            if y >= rect.top && y < rect.top + top_border {
                                if x < rect.left + side_border * 2 {
                                    return HTTOPLEFT;
                                }
                                if x >= rect.right - side_border * 2 {
                                    return HTTOPRIGHT;
                                }
                                return HTTOP;
                            }
                        }
                    }
                }
                return hit;
            }
            WM_NCDESTROY => {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_WNDPROC, orig_ptr as isize);
                    RemovePropW(hwnd, ORIG_PROC_PROP.as_ptr());
                }
                return unsafe { CallWindowProcW(orig, hwnd, msg, wparam, lparam) };
            }
            _ => {}
        }

        unsafe { CallWindowProcW(orig, hwnd, msg, wparam, lparam) }
    }

    pub fn install_frameless(window: &gpui::Window) {
        let Some(hwnd) = hwnd_of(window) else { return };
        unsafe {
            if !GetPropW(hwnd, ORIG_PROC_PROP.as_ptr()).is_null() {
                return;
            }
            let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, frameless_wndproc as *const () as isize);
            if prev == 0 {
                return;
            }
            SetPropW(hwnd, ORIG_PROC_PROP.as_ptr(), prev as *mut c_void);

            let dark: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&dark as *const i32).cast(),
                std::mem::size_of::<i32>() as u32,
            );
            // Extend 1px into the top edge so Windows 11 keeps its DWM shadow & rounded corners.
            let margins = Margins { left: 0, right: 0, top: 1, bottom: 0 };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

            SetWindowPos(
                hwnd,
                0,
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    pub fn start_drag(window: &gpui::Window) {
        let Some(hwnd) = hwnd_of(window) else { return };
        unsafe {
            ReleaseCapture();
            SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION, 0);
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn install_frameless(_window: &gpui::Window) {}
    pub fn start_drag(window: &gpui::Window) {
        window.start_window_move();
    }
}

pub use imp::{install_frameless, start_drag};
