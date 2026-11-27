//! The mod being made: textures replaced by pictures the user picked. Kept
//! in `%LOCALAPPDATA%\chomp\mod.txt`, one `hash<TAB>picture` line each, so
//! the pictures are read again (and may be edited) when the mod is built.

use std::path::{Path, PathBuf};

/// Longest spec an environment variable holds on Windows.
pub const SPEC_LIMIT: usize = 32767;

#[derive(Clone)]
pub struct Replacement {
    pub hash: u64,
    pub picture: PathBuf,
}

#[derive(Default)]
pub struct Mod {
    pub textures: Vec<Replacement>,
}

fn file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("chomp").join("mod.txt"))
}

impl Mod {
    pub fn load() -> Mod {
        let Some(text) = file().and_then(|f| std::fs::read_to_string(f).ok()) else { return Mod::default() };
        Mod { textures: parse(&text) }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let Some(f) = file() else { return Ok(()) };
        if let Some(d) = f.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(f, self.text())
    }

    fn text(&self) -> String {
        self.textures.iter().map(|r| format!("{:016x}\t{}\n", r.hash, r.picture.display())).collect()
    }

    pub fn get(&self, hash: u64) -> Option<&Replacement> {
        self.textures.iter().find(|r| r.hash == hash)
    }

    /// Replaces the texture with the picture, or changes its picture.
    pub fn set(&mut self, hash: u64, picture: PathBuf) {
        match self.textures.iter_mut().find(|r| r.hash == hash) {
            Some(r) => r.picture = picture,
            None => self.textures.push(Replacement { hash, picture }),
        }
    }

    pub fn remove(&mut self, hash: u64) {
        self.textures.retain(|r| r.hash != hash);
    }
}

fn parse(text: &str) -> Vec<Replacement> {
    text.lines()
        .filter_map(|l| {
            let (h, p) = l.split_once('\t')?;
            Some(Replacement { hash: u64::from_str_radix(h.trim(), 16).ok()?, picture: PathBuf::from(p.trim()) })
        })
        .collect()
}

/// A picture as RGBA at the texture's size: scaled when it is another size
/// (and whether it was).
pub fn picture(path: &Path, width: u32, height: u32) -> Result<(Vec<u8>, bool), String> {
    let img = image::open(path).map_err(|e| e.to_string())?.to_rgba8();
    if (img.width(), img.height()) == (width, height) {
        return Ok((img.into_raw(), false));
    }
    let scaled = image::imageops::resize(&img, width, height, image::imageops::FilterType::Lanczos3);
    Ok((scaled.into_raw(), true))
}

/// What building the mod made.
pub struct Built {
    pub textures: usize,
    pub patches: usize,
    pub spec: String,
    /// Textures left out, with why.
    pub failed: Vec<(u64, String)>,
}

/// Writes the mod's patches and `spec.txt` in `dir`.
pub fn build(db: &chomp_vfs::ttdb::Database, items: &[Replacement], dir: &Path) -> Result<Built, String> {
    let mut failed = Vec::new();
    let mut pictures = Vec::new();
    for r in items {
        let Some((store, i)) = db.find(r.hash) else {
            failed.push((r.hash, "no such texture".to_string()));
            continue;
        };
        let t = store.texture(i);
        match picture(&r.picture, t.width, t.height) {
            Ok((rgba, _)) => pictures.push((r.hash, rgba)),
            Err(e) => failed.push((r.hash, e)),
        }
    }
    let refs: Vec<(u64, &[u8])> = pictures.iter().map(|(h, p)| (*h, p.as_slice())).collect();
    let (patches, more) = db.build(&refs);
    let textures = pictures.len() - more.len();
    failed.extend(more);
    let spec = chomp_vfs::ttdb::write_patches(&patches, dir)?;
    std::fs::write(dir.join("spec.txt"), &spec).map_err(|e| e.to_string())?;
    Ok(Built { textures, patches: patches.len(), spec, failed })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mod_file_round_trips() {
        let mut m = Mod::default();
        m.set(0xabc, PathBuf::from(r"C:\pics\a.png"));
        m.set(0x1234_5678_9abc_def0, PathBuf::from(r"D:\b c.png"));
        m.set(0xabc, PathBuf::from(r"C:\pics\a2.png"));
        let back = parse(&m.text());
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].hash, 0xabc);
        assert_eq!(back[0].picture, PathBuf::from(r"C:\pics\a2.png"));
        assert_eq!(back[1].picture, PathBuf::from(r"D:\b c.png"));
    }
}
