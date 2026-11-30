//! The texture database: `.ttpf` files under `data/ttdb` (and the packs'
//! `data/ttdb`), where the models' textures live, outside the archives.
//! Models cite a texture by its 64-bit hash; [`Database`] finds which file
//! holds it and reads its pixels.
//!
//! A `.ttpf` file:
//! - 0x00 "RDS5"; 0x10 u32 size of the header, in 256-byte units, where the
//!   ETPF block starts;
//! - 0x18 the chunk table, u64 each until a zero: bits 0..26 the chunk's
//!   offset in the file (256-byte units), 26..30 its compression (8 zlib,
//!   1, 5, 6, 7 BCPack), 30..52 the first 4 KB page it holds once
//!   decompressed, 52..64 the bytes of padding after it (up to the next
//!   256-byte boundary and beyond); each chunk holds whole pages, and is
//!   read and decompressed in one DirectStorage request;
//! - the ETPF block: "ETPF", u32 ?, u32 texture count n, u32 ?; then n
//!   descriptors of 16 bytes, then the n textures' hashes, sorted;
//! - a descriptor: u64 bits 0..14 width - 1, 14..28 height - 1, 28..32 mip
//!   count - 1, 35..42 DXGI format; u64 bits 0..20 the first page of the
//!   pixels (tiled in the GPU's 4 KB layout, `ADDR_SW_4KB_S`).
//!
//! [`Store::replace`] writes a texture back: its chunks are recompressed and
//! must fit where they were, so the file keeps its layout and the change is
//! a few byte ranges to overwrite ([`Patch`]).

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

/// One run of pages, compressed.
#[derive(Clone, Copy, Debug)]
struct Chunk {
    /// Its table entry, as in the file.
    raw: u64,
    at: u64,
    page: u64,
    codec: u8,
    /// Its compressed bytes, and the room up to the next chunk.
    size: u64,
    room: u64,
}

const ZLIB: u8 = 8;

/// Bytes to write over a file at an offset: a replaced texture's part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Patch {
    pub file: PathBuf,
    pub offset: u64,
    pub bytes: Vec<u8>,
}

/// One `.ttpf` file's table of contents.
pub struct Store {
    path: PathBuf,
    chunks: Vec<Chunk>,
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
        let raw: Vec<u64> = table.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).take_while(|&x| x != 0).collect();
        let at = |x: u64| (x & 0x3ff_ffff) << 8;
        let chunks = raw
            .iter()
            .enumerate()
            .map(|(k, &x)| {
                let next = raw.get(k + 1).map_or(len, |&n| at(n)).max(at(x));
                let room = next.min(len) - at(x).min(len);
                Chunk { raw: x, at: at(x), page: (x >> 30) & 0x3f_ffff, codec: ((x >> 26) & 0xf) as u8, size: room.saturating_sub(x >> 52), room }
            })
            .collect();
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
        Texture { hash: None, width: e.width, height: e.height, depth: 1, shape: crate::texture::Shape::Flat, mips, format: e.format, swizzle: SWIZZLE, data: 0 }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn hash(&self, i: usize) -> u64 {
        self.hashes[i]
    }

    /// The real mip count (see [`Store::texture`]).
    pub fn mips(&self, i: usize) -> u32 {
        self.entries[i].mips
    }

    /// The chunks holding texture `i`, by number.
    fn span(&self, i: usize) -> Result<std::ops::Range<usize>, String> {
        let e = &self.entries[i];
        let first = self.chunks.partition_point(|c| c.page <= e.page).checked_sub(1).ok_or("texture outside the store")?;
        let last = self.chunks.partition_point(|c| c.page < e.end);
        Ok(first..last.max(first + 1))
    }

    /// Whether its chunks are zlib (the others, BCPack, are not read yet).
    pub fn readable(&self, i: usize) -> bool {
        self.span(i).is_ok_and(|r| self.chunks[r].iter().all(|c| c.codec == ZLIB))
    }

    /// How many chunks hold it.
    pub fn chunk_count(&self, i: usize) -> usize {
        self.span(i).map_or(0, |r| r.len())
    }

    /// Where its first chunk is in the file (the offset the game reads).
    pub fn chunk_offset(&self, i: usize) -> Option<u64> {
        self.span(i).ok().map(|r| self.chunks[r.start].at)
    }

    /// A chunk's pages, decompressed.
    fn inflate(&self, f: &mut std::fs::File, c: &Chunk) -> Result<Vec<u8>, String> {
        if c.codec != ZLIB {
            return Err("texture compressed with BCPack, not supported yet".into());
        }
        let mut raw = vec![0; c.size as usize];
        f.seek(SeekFrom::Start(c.at)).and_then(|_| f.read_exact(&mut raw)).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        flate2::read::ZlibDecoder::new(&raw[..]).read_to_end(&mut out).map_err(|_| "corrupt texture chunk".to_string())?;
        Ok(out)
    }

    /// The texture's pixel data, decompressed from its chunks; `limit`
    /// bounds what is read, for big textures.
    pub fn pixels(&self, i: usize, limit: u64) -> Result<Vec<u8>, String> {
        let e = &self.entries[i];
        let span = self.span(i)?;
        let want = e.end.saturating_sub(e.page).saturating_mul(PAGE).min(limit);
        let mut f = std::fs::File::open(&self.path).map_err(|e| e.to_string())?;
        let skip = ((e.page - self.chunks[span.start].page) * PAGE) as usize;
        let mut out = Vec::new();
        for c in &self.chunks[span] {
            if out.len() as u64 >= skip as u64 + want {
                break;
            }
            out.extend(self.inflate(&mut f, c)?);
        }
        if out.len() <= skip {
            return Err("texture outside the store".into());
        }
        out.drain(..skip);
        out.truncate(want as usize);
        Ok(out)
    }

    /// Patches that give textures their new pixel data, each laid out as
    /// [`Store::pixels`] gives it (from the texture's first page): every
    /// chunk involved with the new data written in, recompressed, over the
    /// old one, and the chunk's table entry when its size changes.
    pub fn replace(&self, textures: &[(usize, &[u8])]) -> Result<Vec<Patch>, String> {
        let mut chunks = std::collections::BTreeSet::new();
        for &(i, _) in textures {
            chunks.extend(self.span(i)?);
        }
        let mut f = std::fs::File::open(&self.path).map_err(|e| e.to_string())?;
        let mut patches = Vec::new();
        for k in chunks {
            let c = self.chunks[k];
            let mut plain = self.inflate(&mut f, &c)?;
            let (lo, hi) = (c.page * PAGE, c.page * PAGE + plain.len() as u64);
            for &(i, data) in textures {
                let start = self.entries[i].page * PAGE;
                let (a, b) = (start.max(lo), (start + data.len() as u64).min(hi));
                if a < b {
                    plain[(a - lo) as usize..(b - lo) as usize].copy_from_slice(&data[(a - start) as usize..(b - start) as usize]);
                }
            }
            let stream = deflate(&plain, c.room).ok_or("the new texture does not fit in the store; try a simpler picture")?;
            if stream.len() as u64 > c.size {
                // The read grows: less padding after the chunk.
                let pad = c.room - stream.len() as u64;
                let entry = (c.raw & !(0xfff << 52)) | (pad << 52);
                patches.push(Patch { file: self.path.clone(), offset: 0x18 + 8 * k as u64, bytes: entry.to_le_bytes().to_vec() });
            }
            patches.push(Patch { file: self.path.clone(), offset: c.at, bytes: stream });
        }
        Ok(patches)
    }

    /// Texture `i`'s pixel data (as [`Store::pixels`] gives it) with `rgba`,
    /// a picture of the texture's size, in mip 0 and halved into the others.
    pub fn repaint(&self, i: usize, rgba: &[u8]) -> Result<Vec<u8>, String> {
        use crate::texture::{self, Layout};
        let t = self.texture(i);
        let c = Codec::of(t.format).ok_or("unknown texture format")?;
        let mut data = self.pixels(i, u64::MAX)?;
        let (mut rgba, mut w, mut h) = (rgba.to_vec(), t.width, t.height);
        for level in 0..t.mips {
            let m = texture::mip(&t, level);
            texture::write(&mut data, &m, c, &Layout::level(&t, c, level)?, &rgba)?;
            (rgba, w, h) = texture::halve(&rgba, w, h);
        }
        Ok(data)
    }
}

/// A zlib stream of `b` no longer than `room`: the quick best first,
/// zopfli (slower, smaller) when that does not fit.
pub(crate) fn deflate(b: &[u8], room: u64) -> Option<Vec<u8>> {
    use std::io::Write;
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    z.write_all(b).ok()?;
    let quick = z.finish().ok()?;
    if quick.len() as u64 <= room {
        return Some(quick);
    }
    let mut small = Vec::new();
    zopfli::compress(zopfli::Options::default(), zopfli::Format::Zlib, b, &mut small).ok()?;
    (small.len() as u64 <= room).then_some(small)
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

    /// Shares the list of paths without keeping previously opened stores alive.
    pub fn unopened(&self) -> Self {
        Self { stores: self.stores.iter().map(|(path, _)| (path.clone(), OnceLock::new())).collect() }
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

    /// The patches that give textures new pictures (mip 0, at the texture's
    /// size, RGBA), by hash; and the textures that could not be, with why.
    /// A store whose patches fail fails all its textures.
    pub fn build(&self, pictures: &[(u64, &[u8])]) -> (Vec<Patch>, Vec<(u64, String)>) {
        let mut by_store: std::collections::BTreeMap<&Path, (&Store, Vec<(u64, usize, Vec<u8>)>)> = Default::default();
        let mut failed = Vec::new();
        for &(hash, rgba) in pictures {
            let Some((store, i)) = self.find(hash) else {
                failed.push((hash, "no such texture".to_string()));
                continue;
            };
            match store.repaint(i, rgba) {
                Ok(data) => by_store.entry(store.path()).or_insert((store, Vec::new())).1.push((hash, i, data)),
                Err(e) => failed.push((hash, e)),
            }
        }
        let mut patches = Vec::new();
        for (store, textures) in by_store.into_values() {
            let refs: Vec<(usize, &[u8])> = textures.iter().map(|(_, i, d)| (*i, d.as_slice())).collect();
            match store.replace(&refs) {
                Ok(p) => patches.extend(p),
                Err(e) => failed.extend(textures.iter().map(|(h, _, _)| (*h, e.clone()))),
            }
        }
        (patches, failed)
    }
}

/// Writes each patch as `<n>.bin` in `dir` and gives the spec that applies
/// them: `file@offset=patch` items joined by `;`, `file` being the store's
/// file name.
pub fn write_patches(patches: &[Patch], dir: &Path) -> Result<String, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut spec = Vec::new();
    for (n, p) in patches.iter().enumerate() {
        let f = dir.join(format!("{n}.bin"));
        std::fs::write(&f, &p.bytes).map_err(|e| e.to_string())?;
        let base = p.file.file_name().map(|b| b.to_string_lossy().to_string()).unwrap_or_default();
        spec.push(format!("{base}@{:#x}={}", p.offset, f.display()));
    }
    Ok(spec.join(";"))
}
