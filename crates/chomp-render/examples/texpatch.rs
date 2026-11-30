//! Replaces textures of the game folder in CHOMP_GAME's texture database,
//! as patches over the stores (see `chomp_vfs::ttdb`):
//!
//!   texpatch export <hash> <out dir>                 its mips as PNGs
//!   texpatch build <out dir> <hash>=<png|checker>..  the patches and their spec
//!   texpatch build <out dir> @<list>                 the same, one item a line
//!
//! A PNG must have the texture's size; `checker` is a magenta and black
//! board, to spot the texture in the game. The spec (`spec.txt`) is
//! `file@offset=patch` items joined by `;`, the form VIctory's
//! `VICTORY_FILE_PATCH` takes.

use chomp_vfs::texture::{self, Codec, Layout, Texture};
use chomp_vfs::ttdb::Store;

fn main() -> Result<(), String> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let usage = "texpatch export <hash> <out dir> | texpatch build <out dir> <hash>=<png|checker>..";
    let inst = chomp_vfs::install_from_env()?;
    let db = chomp_vfs::ttdb::Database::new(&inst.root);
    let hash = |s: &str| u64::from_str_radix(s.trim().trim_start_matches("0x"), 16).map_err(|e| format!("{s}: {e}"));
    match a.first().map(String::as_str) {
        Some("export") => {
            let (store, i) = db.find(hash(a.get(1).ok_or(usage)?)?).ok_or("no such texture")?;
            let out = std::path::PathBuf::from(a.get(2).ok_or(usage)?);
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            let t = store.texture(i);
            let c = Codec::of(t.format).ok_or("unknown format")?;
            println!("{} #{i}: {}x{} {} (DXGI {}), {} mips, laid out as {}", store.path().display(), t.width, t.height, c.name(), t.format, store.mips(i), t.mips);
            let data = store.pixels(i, u64::MAX)?;
            for level in 0..t.mips.min(4) {
                let m = texture::mip(&t, level);
                let rgba = texture::picture(&data, &m, c, &Layout::level(&t, c, level)?)?;
                save(&out.join(format!("mip{level}.png")), m.width, m.height, rgba)?;
            }
            Ok(())
        }
        Some("build") => {
            let out = std::path::PathBuf::from(a.get(1).ok_or(usage)?);
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            let mut items: Vec<String> = Vec::new();
            for x in &a[2..] {
                match x.strip_prefix('@') {
                    Some(list) => items.extend(std::fs::read_to_string(list).map_err(|e| e.to_string())?.lines().filter(|l| !l.trim().is_empty()).map(String::from)),
                    None => items.push(x.clone()),
                }
            }
            let mut pictures: Vec<(u64, Vec<u8>)> = Vec::new();
            for item in &items {
                let (h, src) = item.split_once('=').ok_or(usage)?;
                let h = hash(h)?;
                let Some((store, i)) = db.find(h) else {
                    eprintln!("{h:016x}: not found");
                    continue;
                };
                match picture(store, i, src.trim()) {
                    Ok(rgba) => pictures.push((h, rgba)),
                    Err(e) => eprintln!("{h:016x}: {e}"),
                }
            }
            let refs: Vec<(u64, &[u8])> = pictures.iter().map(|(h, p)| (*h, p.as_slice())).collect();
            let (patches, failed) = db.build(&refs);
            for (h, e) in &failed {
                eprintln!("{h:016x}: {e}");
            }
            let spec = chomp_vfs::ttdb::write_patches(&patches, &out)?;
            std::fs::write(out.join("spec.txt"), &spec).map_err(|e| e.to_string())?;
            println!("{} textures, {} patches, spec {} chars, in {}", pictures.len() - failed.len(), patches.len(), spec.len(), out.join("spec.txt").display());
            Ok(())
        }
        _ => Err(usage.into()),
    }
}

fn save(p: &std::path::Path, w: u32, h: u32, rgba: Vec<u8>) -> Result<(), String> {
    image::RgbaImage::from_raw(w, h, rgba).ok_or("bad size")?.save(p).map_err(|e| e.to_string())
}

/// The picture for texture `i`: a PNG of its size, or `checker`.
fn picture(store: &Store, i: usize, src: &str) -> Result<Vec<u8>, String> {
    let t: Texture = store.texture(i);
    if src == "checker" {
        let side = (t.width.max(t.height) / 8).max(1);
        return Ok((0..t.height)
            .flat_map(|y| (0..t.width).map(move |x| if (x / side + y / side) % 2 == 0 { [255, 0, 255, 255] } else { [0, 0, 0, 255] }))
            .flatten()
            .collect());
    }
    let img = image::open(src).map_err(|e| e.to_string())?.to_rgba8();
    if (img.width(), img.height()) != (t.width, t.height) {
        return Err(format!("the picture is {}x{}, the texture {}x{}", img.width(), img.height(), t.width, t.height));
    }
    Ok(img.into_raw())
}
