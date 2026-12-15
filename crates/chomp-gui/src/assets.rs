//! Assets compiled into the binary: the app's mark (transparent, for the
//! title bar) and the UI icon set. The taskbar icon, on a dark tile, is the
//! executable's resource (build.rs, chomp-icon.ico).

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

macro_rules! embedded {
    ($($name:literal),* $(,)?) => {
        const FILES: &[(&str, &[u8])] = &[
            $(($name, include_bytes!(concat!("../assets/", $name)))),*
        ];
    };
}

embedded!(
    "chomp-mark.svg",
    "icons/library.svg",
    "icons/layers.svg",
    "icons/map.svg",
    "icons/live.svg",
    "icons/gear.svg",
    "icons/search.svg",
    "icons/chevron-right.svg",
    "icons/chevron-left.svg",
    "icons/chevron-down.svg",
    "icons/rpf.svg",
    "icons/folder.svg",
    "icons/cube.svg",
    "icons/image.svg",
    "icons/wave.svg",
    "icons/film.svg",
    "icons/doc.svg",
    "icons/script.svg",
    "icons/swap.svg",
    "icons/check.svg",
    "icons/list.svg",
    "icons/layout-grid.svg",
    "icons/x.svg",
    "icons/sliders-horizontal.svg",
    "icons/download.svg",
    "icons/arrow-left.svg",
    "icons/panel-left-close.svg",
    "icons/panel-left-open.svg",
    "icons/arrow-right.svg",
    "icons/map-pin.svg",
    "icons/star.svg",
    "icons/star-fill.svg",
    "icons/volume.svg",
    "icons/volume-x.svg",
    "icons/repeat.svg",
    "icons/warn.svg",
    "icons/win-min.svg",
    "icons/win-max.svg",
    "icons/win-close.svg",
    "icons/eye.svg",
    "icons/eye-off.svg",
    "icons/bookmark.svg",
    "icons/maximize.svg",
    "icons/minimize.svg",
    "icons/sun.svg",
    "icons/door.svg",
    "icons/trash.svg",
    "icons/help.svg",
);

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(FILES.iter().find(|(n, _)| *n == path).map(|(_, b)| Cow::Borrowed(*b)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(FILES.iter().filter(|(n, _)| n.starts_with(path)).map(|(n, _)| (*n).into()).collect())
    }
}

pub fn app_icon() -> &'static [u8] {
    FILES[0].1
}
