//! The texture database: `.ttpf` files under `data/ttdb` (and the packs'
//! `data/ttdb`), where the models' textures live, outside the archives.
//! Models cite a texture by its 64-bit hash; [`Database`] finds which file
//! holds it and reads its pixels.
//!
//! A `.ttpf` file:
//! - 0x00 "RDS5"; 0x10 u32 size of the header, in 256-byte units, where the
//!   ETPF block starts;
//! - 0x18 the chunk table, u64 each until a zero: bits 0..28 the chunk's
//!   offset in the file (256-byte units), bits 30..52 the first 4 KB page it
//!   holds once inflated; each chunk is a zlib stream of whole pages;
//! - the ETPF block: "ETPF", u32 ?, u32 texture count n, u32 ?; then n
//!   descriptors of 16 bytes, then the n textures' hashes, sorted;
//! - a descriptor: u64 bits 0..14 width - 1, 14..28 height - 1, 28..32 mip
//!   count - 1, 35..42 DXGI format; u64 bits 0..20 the first page of the
//!   pixels (mip 0 first, tiled in the GPU's 4 KB layout, `ADDR_SW_4KB_S`).

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::texture::{Codec, Texture};

/// Where one texture is.
#[derive(Clone, Copy, Debug)]
struct Entry {
    width: u32,
    height: u32,
    mips: u32,
    format: u32,
    /// First page and the next texture's (the end of its pixels).
    page: u64,
    end: u64,
}

/// One `.ttpf` file's table of contents.
pub struct Store {
    path: PathBuf,
    /// (offset in the file, first page) per chunk.
    chunks: Vec<(u64, u64)>,
    hashes: Vec<u64>,
    entries: Vec<Entry>,
}

const PAGE: u64 = 4096;
/// `ADDR_SW_4KB_S`.
const SWIZZLE: u32 = 5;

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

impl Store {
    pub fn open(path: &Path) -> Result<Store, String> {
        let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let len = f.metadata().map_err(|e| e.to_string())?.len();
        let mut read = |at: u64, n: u64| -> Result<Vec<u8>, String> {
            let n = n.min(len.saturating_sub(at));
            let mut v = vec![0; n as usize];
            f.seek(SeekFrom::Start(at)).and_then(|_| f.read_exact(&mut v)).map_err(|e| e.to_string())?;
            Ok(v)
        };
        let head = read(0, 0x18)?;
        if !head.starts_with(b"RDS5") {
            return Err("not a texture store".into());
        }
        let etpf = (u64_at(&head, 0x10).unwrap() & 0xffff_ffff) << 8;
        if etpf < 0x18 || etpf >= len {
            return Err("invalid texture store".into());
        }
        let table = read(0x18, etpf - 0x18)?;
        let chunks: Vec<(u64, u64)> = table.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).take_while(|&x| x != 0).map(|x| ((x & 0x0fff_ffff) << 8, (x >> 30) & 0x3f_ffff)).collect();
        let block = read(etpf, 0x10)?;
        if !block.starts_with(b"ETPF") {
            return Err("invalid texture store".into());
        }
        let n = u32_at(&block, 8).unwrap() as u64;
        let body = read(etpf + 0x10, n * 24)?;
        if body.len() as u64 != n * 24 {
            return Err("truncated texture store".into());
        }
        let hashes: Vec<u64> = (0..n as usize).map(|i| u64_at(&body, 16 * n as usize + 8 * i).unwrap()).collect();
        let mut entries: Vec<Entry> = (0..n as usize)
            .map(|i| {
                let (a, c) = (u64_at(&body, 16 * i).unwrap(), u64_at(&body, 16 * i + 8).unwrap());
                Entry {
                    width: (a & 0x3fff) as u32 + 1,
                    height: ((a >> 14) & 0x3fff) as u32 + 1,
                    mips: ((a >> 28) & 0xf) as u32 + 1,
                    format: ((a >> 35) & 0x7f) as u32,
                    page: c & 0xf_ffff,
                    end: u64::MAX,
                }
            })
            .collect();
        let mut starts: Vec<u64> = entries.iter().map(|e| e.page).collect();
        starts.sort_unstable();
        starts.dedup();
        for e in &mut entries {
            e.end = starts.get(starts.partition_point(|&p| p <= e.page)).copied().unwrap_or(u64::MAX);
        }
        Ok(Store { path: path.to_path_buf(), chunks, hashes, entries })
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The texture with this hash, by its number here.
    pub fn find(&self, hash: u64) -> Option<usize> {
        self.hashes.binary_search(&hash).ok()
    }

    /// Its header, for [`crate::texture::picture`] over [`Store::pixels`].
    pub fn texture(&self, i: usize) -> Texture {
        let e = &self.entries[i];
        // Laid out as in the archives (the mip tail first, mip 0 last),
        // except a texture small enough for mip 0 to sit in the tail: that
        // one starts the pixels, as if it had no other mips.
        let mips = match Codec::of(e.format) {
            Some(c) if in_tail(e.width, e.height, c) => 1,
            _ => e.mips,
        };
        Texture { hash: None, width: e.width, height: e.height, depth: 1, mips, format: e.format, swizzle: SWIZZLE, data: 0 }
    }

    /// The texture's pixel data (mip 0 first), inflated from its chunks;
    /// `limit` bounds what is read, for big textures.
    pub fn pixels(&self, i: usize, limit: u64) -> Result<Vec<u8>, String> {
        let e = &self.entries[i];
        let first = self.chunks.partition_point(|c| c.1 <= e.page).checked_sub(1).ok_or("texture outside the store")?;
        let want = e.end.saturating_sub(e.page).saturating_mul(PAGE).min(limit);
        let mut f = std::fs::File::open(&self.path).map_err(|e| e.to_string())?;
        let len = f.metadata().map_err(|e| e.to_string())?.len();
        let skip = ((e.page - self.chunks[first].1) * PAGE) as usize;
        let mut out = Vec::new();
        for (k, &(at, page)) in self.chunks.iter().enumerate().skip(first) {
            if out.len() as u64 >= skip as u64 + want || page >= e.end {
                break;
            }
            // A chunk's stream ends where the next chunk starts (or the file does).
            let next = self.chunks.get(k + 1).map_or(len, |c| c.0);
            let size = if next > at { next - at } else { 4 << 20 };
            let mut raw = vec![0; size.min(len.saturating_sub(at)) as usize];
            f.seek(SeekFrom::Start(at)).and_then(|_| f.read_exact(&mut raw)).map_err(|e| e.to_string())?;
            flate2::read::ZlibDecoder::new(&raw[..]).read_to_end(&mut out).map_err(|_| "corrupt texture chunk".to_string())?;
        }
        if out.len() <= skip {
            return Err("texture outside the store".into());
        }
        out.drain(..skip);
        out.truncate(want as usize);
        Ok(out)
    }
}

/// Whether mip 0 fits the mip tail of a 4 KB tile (half a tile's width).
fn in_tail(width: u32, height: u32, c: Codec) -> bool {
    let elems = 12 - c.element_bytes().trailing_zeros();
    let (dw, dh) = (1u32 << elems.div_ceil(2), 1u32 << (elems - elems.div_ceil(2)));
    width.div_ceil(c.block()) <= dw / 2 && height.div_ceil(c.block()) <= dh
}

/// Every `.ttpf` of an installation, opened on first use.
pub struct Database {
    stores: Vec<(PathBuf, OnceLock<Option<Store>>)>,
}

impl Database {
    /// Finds the stores under `root` (the game folder).
    pub fn new(root: &Path) -> Database {
        let mut files = Vec::new();
        let mut dirs = vec![root.join("data").join("ttdb")];
        if let Ok(packs) = std::fs::read_dir(root.join("pack")) {
            dirs.extend(packs.flatten().map(|p| p.path().join("data").join("ttdb")));
        }
        while let Some(d) = dirs.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("ttpf")) {
                    files.push(p);
                }
            }
        }
        files.sort();
        Database { stores: files.into_iter().map(|p| (p, OnceLock::new())).collect() }
    }

    pub fn files(&self) -> usize {
        self.stores.len()
    }

    /// The store holding the texture with this hash, and its number there.
    pub fn find(&self, hash: u64) -> Option<(&Store, usize)> {
        self.stores.iter().find_map(|(p, s)| {
            let s = s.get_or_init(|| Store::open(p).ok()).as_ref()?;
            Some((s, s.find(hash)?))
        })
    }
}
