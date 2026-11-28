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

use gpui::{App, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, prelude::*, px, size};

fn main() {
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
