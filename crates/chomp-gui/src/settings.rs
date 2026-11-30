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
