//! Design tokens from design/DESIGN.md. Components read colors and fonts only
//! from here; no literal colors elsewhere.

use gpui::{App, Global, Hsla, SharedString, rgb, rgba};

use crate::i18n::tr;

#[derive(Clone)]
pub struct Theme {
    // Surfaces (the game's menu base is #20212c).
    pub bg_app: Hsla,
    pub bg_surface: Hsla,
    pub bg_raised: Hsla,
    pub bg_overlay: Hsla,
    pub border: Hsla,
    pub border_strong: Hsla,
    // Text.
    pub text: Hsla,
    pub text_muted: Hsla,
    pub text_faint: Hsla,
    pub text_on_light: Hsla,
    // HUD palette, sampled from the Extended Look captures: flat pastels.
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub mint: Hsla,
    pub lavender: Hsla,
    pub gold: Hsla,
    pub green: Hsla,
    pub route: Hsla,
    pub wanted: Hsla,
    pub icon_disc: Hsla,
    pub plate: Hsla,
    pub plate_edge: Hsla,
    pub danger: Hsla,
    pub card_foot: Hsla,
    // Fonts. Barlow (OFL) is the target; until it is bundled, Windows'
    // own condensed grotesque stands in.
    pub font_display: SharedString,
    pub font_ui: SharedString,
    pub font_mono: SharedString,
}

impl Global for Theme {}

impl Theme {
    pub fn dark() -> Self {
        Self {
            bg_app: rgb(0x16171f).into(),
            bg_surface: rgb(0x20212c).into(),
            bg_raised: rgb(0x2a2b38).into(),
            bg_overlay: rgb(0x323445).into(),
            border: rgb(0x34364a).into(),
            border_strong: rgb(0x4a4d66).into(),
            text: rgb(0xf7f7f7).into(),
            text_muted: rgb(0xa9abbf).into(),
            text_faint: rgb(0x8b8fa6).into(),
            text_on_light: rgb(0x16171f).into(),
            accent: rgb(0xf5acc5).into(),
            accent_hover: rgb(0xf9c3d6).into(),
            mint: rgb(0x75ead5).into(),
            lavender: rgb(0xa487fe).into(),
            gold: rgb(0xfec23b).into(),
            green: rgb(0x77d678).into(),
            route: rgb(0xfa73a7).into(),
            wanted: rgb(0x781a19).into(),
            icon_disc: rgb(0x282a2c).into(),
            plate: rgba(0x39353be0).into(),
            plate_edge: rgba(0xececf04d).into(),
            danger: rgb(0xff6b6b).into(),
            card_foot: rgb(0x23212d).into(),
            font_display: "Bahnschrift Condensed".into(),
            font_ui: "Segoe UI".into(),
            font_mono: "JetBrains Mono".into(),
        }
    }

    pub fn kind_color(&self, kind: AssetKind) -> Hsla {
        match kind {
            AssetKind::Model => self.lavender,
            AssetKind::Animation => rgb(0xf38cbd).into(),
            AssetKind::Texture => self.mint,
            AssetKind::Audio => self.gold,
            AssetKind::Video => rgb(0xff9a76).into(),
            AssetKind::Data => rgb(0x8ea2ff).into(),
            AssetKind::Archive => self.text_muted,
            AssetKind::Vehicle => rgb(0x7fd4e8).into(),
            AssetKind::Character => rgb(0x9be29a).into(),
            AssetKind::Script => rgb(0xe6d27a).into(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AssetKind {
    Model,
    Texture,
    Audio,
    Video,
    Data,
    Archive,
    Animation,
    /// A catalogued vehicle (chassis + wheels).
    Vehicle,
    /// A catalogued character or ped composition.
    Character,
    /// A compiled script.
    Script,
}

impl AssetKind {
    pub fn is_assembly(self) -> bool {
        matches!(self, AssetKind::Vehicle | AssetKind::Character)
    }

    pub fn label(self) -> &'static str {
        match self {
            AssetKind::Model => tr("MODEL"),
            AssetKind::Animation => tr("ANIMATION"),
            AssetKind::Texture => tr("TEXTURE"),
            AssetKind::Audio => tr("AUDIO"),
            AssetKind::Video => tr("VIDEO"),
            AssetKind::Data => tr("DATA"),
            AssetKind::Archive => "ARCHIVE",
            AssetKind::Vehicle => tr("VEHICLE"),
            AssetKind::Character => tr("CHARACTER"),
            AssetKind::Script => "SCRIPT",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            AssetKind::Model => "icons/cube.svg",
            AssetKind::Animation => "icons/film.svg",
            AssetKind::Texture => "icons/image.svg",
            AssetKind::Audio => "icons/wave.svg",
            AssetKind::Video => "icons/film.svg",
            AssetKind::Data => "icons/doc.svg",
            AssetKind::Script => "icons/script.svg",
            AssetKind::Archive => "icons/rpf.svg",
            AssetKind::Vehicle => "icons/layers.svg",
            AssetKind::Character => "icons/layers.svg",
        }
    }
}

pub trait ActiveTheme {
    fn theme(&self) -> &Theme;
}

impl ActiveTheme for App {
    fn theme(&self) -> &Theme {
        self.global::<Theme>()
    }
}
