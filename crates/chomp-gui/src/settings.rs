//! What the app remembers between runs, in `%LOCALAPPDATA%\chomp\settings.txt`
//! (`key=value` lines): the game folder, where extracted files go, the
//! panels' widths and the interface's language.

use std::path::PathBuf;

fn file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("chomp").join("settings.txt"))
}

fn read() -> Vec<(String, String)> {
    let Some(text) = file().and_then(|f| std::fs::read_to_string(f).ok()) else { return Vec::new() };
    text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).collect()
}

fn get(key: &str) -> Option<String> {
    read().into_iter().find(|(k, _)| k == key).map(|(_, v)| v).filter(|v| !v.is_empty())
}

fn set(key: &str, value: &str) -> std::io::Result<()> {
    let Some(f) = file() else { return Ok(()) };
    let mut kv: Vec<(String, String)> = read().into_iter().filter(|(k, _)| k != key).collect();
    kv.push((key.into(), value.into()));
    if let Some(d) = f.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(f, kv.iter().map(|(k, v)| format!("{k}={v}\n")).collect::<String>())
}

pub fn game_dir() -> Option<PathBuf> {
    get("game").map(PathBuf::from)
}

pub fn set_game_dir(dir: &std::path::Path) -> std::io::Result<()> {
    set("game", &dir.display().to_string())
}

/// Where Extract writes when it does not ask: the chosen folder, or
/// Documents\Chomp\Extracted.
pub fn extract_dir() -> PathBuf {
    get("extract_dir").map(PathBuf::from).unwrap_or_else(|| {
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
        home.join("Documents").join("Chomp").join("Extracted")
    })
}

pub fn set_extract_dir(dir: &std::path::Path) -> std::io::Result<()> {
    set("extract_dir", &dir.display().to_string())
}

/// The favorite entries, one `archive path<TAB>name` per line, in a file of
/// their own beside the settings (a list can run to thousands).
pub fn favorites() -> Vec<String> {
    let Some(f) = file().map(|f| f.with_file_name("favorites.txt")) else { return Vec::new() };
    std::fs::read_to_string(f).map(|t| t.lines().filter(|l| l.contains('\t')).map(str::to_string).collect()).unwrap_or_default()
}

pub fn set_favorites(keys: &[String]) -> std::io::Result<()> {
    let Some(f) = file().map(|f| f.with_file_name("favorites.txt")) else { return Ok(()) };
    if let Some(d) = f.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(f, keys.iter().map(|k| format!("{k}\n")).collect::<String>())
}

/// Whether Extract asks where to save each file (the default).
pub fn extract_asks() -> bool {
    get("extract_mode").is_none_or(|m| m != "folder")
}

pub fn set_extract_asks(ask: bool) -> std::io::Result<()> {
    set("extract_mode", if ask { "ask" } else { "folder" })
}

/// The interface's language as the user chose it.
pub fn lang() -> Option<crate::i18n::Lang> {
    get("lang").and_then(|l| crate::i18n::Lang::from_code(&l))
}

pub fn set_lang(l: crate::i18n::Lang) -> std::io::Result<()> {
    set("lang", l.code())
}

/// A panel's width as the user left it.
pub fn width(panel: &str) -> Option<f32> {
    get(&format!("width_{panel}")).and_then(|v| v.parse().ok())
}

pub fn set_width(panel: &str, w: f32) -> std::io::Result<()> {
    set(&format!("width_{panel}"), &format!("{w:.0}"))
}

/// The height the user dragged a viewer's list to.
pub fn height(pane: &str) -> Option<f32> {
    get(&format!("height_{pane}")).and_then(|v| v.parse().ok())
}

pub fn set_height(pane: &str, h: f32) -> std::io::Result<()> {
    set(&format!("height_{pane}"), &format!("{h:.0}"))
}

/// The languages whose strings the text search reads: `text_langs=american,brazilian`
/// (or CHOMP_TEXT_LANGS; "all" for every one). By default English and the
/// interface's language. Names the game does not have are left out, and with
/// none left every language is read.
pub fn text_langs() -> Vec<String> {
    let v = std::env::var("CHOMP_TEXT_LANGS").ok().or_else(|| get("text_langs"));
    match v.as_deref().map(str::trim) {
        Some("all") => Vec::new(),
        Some(list) if !list.is_empty() => list.split(',').map(|l| l.trim().to_lowercase()).filter(|l| !l.is_empty()).collect(),
        _ => {
            let mut l = vec!["american".to_string()];
            if crate::i18n::lang() == crate::i18n::Lang::Pt {
                l.push("brazilian".into());
            }
            l
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Fidelity {
    Low,
    #[default]
    Balanced,
    High,
    Complete,
}

impl Fidelity {
    pub const MODEL: [Self; 3] = [Self::Low, Self::Balanced, Self::High];
    pub const MAP: [Self; 4] = [Self::Low, Self::Balanced, Self::High, Self::Complete];

    pub fn daylight(self) -> bool {
        matches!(self, Self::High | Self::Complete)
    }

    fn code(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Balanced => "balanced",
            Self::High => "high",
            Self::Complete => "complete",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Low => crate::i18n::tr("Low"),
            Self::Balanced => crate::i18n::tr("Balanced"),
            Self::High => crate::i18n::tr("High"),
            Self::Complete => crate::i18n::tr("Complete"),
        }
    }
}

pub fn fidelity(key: &str) -> Fidelity {
    let value = get(key);
    #[cfg(test)]
    let value = std::env::var(format!("CHOMP_TEST_{}", key.to_ascii_uppercase())).ok().or(value);
    match value.as_deref() {
        Some("low") => Fidelity::Low,
        Some("high") => Fidelity::High,
        Some("complete") if key == "map_fidelity" => Fidelity::Complete,
        _ => Fidelity::Balanced,
    }
}

pub fn set_fidelity(key: &str, value: Fidelity) -> std::io::Result<()> {
    set(key, value.code())
}

/// What Export writes for a kind of entry (`export_model`, `export_texture`,
/// `export_audio`): the index into `options` of the saved choice, 0 (the
/// first, as stored) when none is.
pub fn export_choice(key: &str, options: &[&str]) -> usize {
    get(key).and_then(|v| options.iter().position(|o| *o == v)).unwrap_or(0)
}

pub fn set_export_choice(key: &str, value: &str) -> std::io::Result<()> {
    set(key, value)
}

pub fn has_key(key: &str) -> bool {
    get(key).is_some()
}

pub fn bool_opt(key: &str, default: bool) -> bool {
    match get(key).as_deref() {
        Some("1" | "true" | "on") => true,
        Some("0" | "false" | "off") => false,
        _ => default,
    }
}

pub fn set_bool_opt(key: &str, value: bool) -> std::io::Result<()> {
    set(key, if value { "1" } else { "0" })
}

pub fn u8_opt(key: &str, default: u8, max: u8) -> u8 {
    get(key)
        .and_then(|v| v.parse::<u8>().ok())
        .map(|v| v.min(max))
        .unwrap_or(default)
}

pub fn set_u8_opt(key: &str, value: u8) -> std::io::Result<()> {
    set(key, &value.to_string())
}

/// A place and look the World can fly back to, saved by name.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedCamera {
    pub name: String,
    pub eye: [f32; 3],
    pub yaw: f32,
    pub pitch: f32,
}

impl SavedCamera {
    /// `name|x|y|z|yaw|pitch`: one entry of the setting.
    fn encode(&self) -> String {
        let name: String = self.name.chars().map(|c| if matches!(c, '|' | ';' | '=') || c.is_control() { ' ' } else { c }).collect();
        format!("{}|{}|{}|{}|{}|{}", name.trim(), self.eye[0], self.eye[1], self.eye[2], self.yaw, self.pitch)
    }

    fn decode(entry: &str) -> Option<Self> {
        let mut part = entry.split('|');
        let name = part.next()?.trim().to_string();
        let mut number = || part.next()?.trim().parse::<f32>().ok().filter(|n| n.is_finite());
        let (x, y, z, yaw, pitch) = (number()?, number()?, number()?, number()?, number()?);
        (!name.is_empty()).then_some(Self { name, eye: [x, y, z], yaw, pitch })
    }
}

/// The cameras saved in the World, oldest first.
pub fn world_cameras() -> Vec<SavedCamera> {
    get("world_cameras").map(|v| v.split(';').filter_map(SavedCamera::decode).collect()).unwrap_or_default()
}

pub fn set_world_cameras(cameras: &[SavedCamera]) -> std::io::Result<()> {
    set("world_cameras", &cameras.iter().map(SavedCamera::encode).collect::<Vec<_>>().join(";"))
}

#[cfg(test)]
mod camera_tests {
    use super::SavedCamera;

    #[test]
    fn a_saved_camera_survives_the_settings_line() {
        let camera = SavedCamera { name: "pier; at dusk|1".into(), eye: [-1235.5, 130., 74.25], yaw: -2.09, pitch: 0.64 };
        let back = SavedCamera::decode(&camera.encode()).unwrap();
        assert_eq!(back.name, "pier  at dusk 1");
        assert_eq!((back.eye, back.yaw, back.pitch), (camera.eye, camera.yaw, camera.pitch));
        assert!(SavedCamera::decode("no numbers|1|2").is_none());
        assert!(SavedCamera::decode("|1|2|3|4|5").is_none());
    }
}
