//! Chomp: view, edit and repack game assets.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod animation_playback;
mod app;
mod assets;
mod data;
mod i18n;
mod mods;
mod mp4;
mod player;
mod settings;
mod sound;
#[allow(dead_code)] // the component library is ahead of the screens
mod theme;
#[allow(dead_code)]
mod ui;
mod wardrobe;
mod win_chrome;

use gpui::{App, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};

fn main() {
    // Configure wgpui's swapchain present mode from persisted Graphics settings before any threads start
    // (default: VSync off -> unlocked FPS unless user explicitly overrides via env vars).
    if std::env::var_os("WGPUI_PRESENT_MODE").is_none()
        && std::env::var_os("WGPUI_DISABLE_VSYNC").is_none()
    {
        let vsync = settings::bool_opt("map_vsync", false);
        // SAFETY: Called once on the main thread before Application/worker threads are created.
        unsafe {
            std::env::set_var("WGPUI_PRESENT_MODE", if vsync { "fifo" } else { "immediate" });
        }
    }
    Application::new().with_assets(assets::Assets).run(|cx: &mut App| {
        i18n::set_lang(settings::lang().unwrap_or_else(i18n::Lang::system));
        cx.set_global(theme::Theme::dark());
        app::bind_keys(cx);
        let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Chomp".into()),
                    appears_transparent: true,
                    ..Default::default()
                }),
                window_min_size: Some(size(px(900.), px(600.))),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| app::Chomp::new(window, cx)),
        )
        .unwrap();
        cx.activate(true);
    });
}
