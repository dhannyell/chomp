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
//!   1, 3, 4, 5, 6, 7 BCPack), 30..52 the first 4 KB page it holds once
//!   decompressed, 52..64 the bytes of padding after it (up to the next
//!   256-byte boundary and beyond); each chunk holds whole pages, and is
//!   read and decompressed in one DirectStorage request;
//! - the ETPF block: "ETPF", u32 ?, u32 texture count n, u32 ?; then n
//!   descriptors of 16 bytes, then the n textures' hashes, sorted;
//! - a descriptor: u64 bits 0..14 width - 1, 14..28 height - 1, 28..32 mip
//!   count - 1, 35..42 DXGI format, 56..60 tile mode; u64 bits 0..21
//!   the first page of the pixels.
//!
//! [`Store::replace`] writes a texture back: its chunks are recompressed and
//! must fit where they were, so the file keeps its layout and the change is
//! a few byte ranges to overwrite ([`Patch`]).

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use rayon::prelude::*;

use crate::texture::{Codec, Texture};

/// Where one texture is.
#[derive(Clone, Copy, Debug)]
struct Entry {
    width: u32,
    height: u32,
    mips: u32,
    format: u32,
    tile_mode: u32,
    /// Layers (arrays, cube faces) or slices (volumes), and what they are.
    depth: u32,
    shape: crate::texture::Shape,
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
    decoded: u64,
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
/// The longest chunk taken for one, compressed or not.
const CHUNK_LIMIT: u64 = 32 << 20;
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
        let page = |x: u64| (x >> 30) & 0x3f_ffff;
        let virtual_size = u64::from(u32_at(&head, 8).unwrap())
            | (u64::from(head[12]) << 32);
        let chunks = raw
            .iter()
            .enumerate()
            .map(|(k, &x)| {
                let next = raw.get(k + 1).copied();
                let end_offset = next.map_or(len, at).max(at(x));
                let end_page = next.map_or(virtual_size.div_ceil(PAGE), page);
                let room = end_offset.min(len) - at(x).min(len);
                Chunk { raw: x, at: at(x), page: page(x), codec: ((x >> 26) & 0xf) as u8,
                    size: room.saturating_sub(x >> 52), room,
                    decoded: end_page.saturating_sub(page(x)) * PAGE }
            })
            .filter(|c| c.decoded != 0)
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
                    tile_mode: ((a >> 56) & 0xf) as u32,
                    // Bits 42-52 hold depth - 1, bits 53-55 the kind:
                    // 1 flat, 2 cube map, 3 volume, 5 array.
                    depth: ((a >> 42) & 0x7ff) as u32 + 1,
                    shape: match (a >> 53) & 7 {
                        2 => crate::texture::Shape::Cube,
                        3 => crate::texture::Shape::Volume,
                        _ => crate::texture::Shape::Flat,
                    },
                    page: c & 0x1f_ffff,
                    end: u64::MAX,
                }
            })
            .collect();
        let mut starts: Vec<u64> = entries.iter().map(|e| e.page).collect();
        starts.sort_unstable();
        starts.dedup();
        for e in &mut entries {
            e.end = starts.get(starts.partition_point(|&p| p <= e.page)).copied().unwrap_or(virtual_size.div_ceil(PAGE));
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
        let swizzle = if e.tile_mode == 0 { 10 } else { SWIZZLE };
        let mut t = Texture { hash: None, width: e.width, height: e.height, depth: e.depth,
            shape: e.shape, mips: e.mips, format: e.format, swizzle, data: 0 };
        let Some(codec) = Codec::of(e.format) else { return t };
        if (e.tile_mode == 1 && t.mips == 2) || (swizzle == SWIZZLE && in_tail(e.width, e.height, codec)) {
            t.mips = 1;
            return t;
        }
        // The descriptor occasionally undercounts mips. The space up to the
        // next texture tells the count of an ordinary 2D one: where several
        // fit, they differ only in mips of the tail, and lie alike.
        let spacing = e.end.saturating_sub(e.page).saturating_mul(PAGE);
        let fits = |texture: &Texture| crate::texture::Layout::tiled(texture, codec)
            .is_ok_and(|layout| (layout.byte_len() as u64 * texture.depth as u64).next_multiple_of(PAGE) == spacing);
        if e.tile_mode <= 3 && spacing <= 128 << 20 && !fits(&t) {
            let max_mips = (32 - t.width.max(t.height).leading_zeros()).min(16);
            if let Some(mips) = (t.mips..=max_mips).find(|&mips| fits(&Texture { mips, ..t })) {
                t.mips = mips;
            }
        }
        t
    }

    /// The chunk at file offset `offset`.
    fn chunk_by_offset(&self, offset: u64) -> Option<&Chunk> {
        match self.chunks.binary_search_by_key(&offset, |c| c.at) {
            Ok(i) => self.chunks.get(i),
            Err(_) => self.chunks.iter().find(|c| c.at == offset),
        }
    }

    /// Where every chunk starts in the file.
    pub fn chunk_offsets(&self) -> Vec<u64> {
        self.chunks.iter().map(|c| c.at).collect()
    }

    /// The decoded pages of the chunk at file offset `offset`.
    pub fn chunk_at(&self, offset: u64) -> Option<Vec<u8>> {
        let c = self.chunk_by_offset(offset)?;
        let mut f = std::fs::File::open(&self.path).ok()?;
        self.inflate(&mut f, c).ok()
    }

    /// The texture holding byte `delta` of the chunk the game reads at file
    /// offset `offset` (a live read of this store).
    pub fn texture_at(&self, offset: u64, delta: u64) -> Option<usize> {
        let c = self.chunk_by_offset(offset)?;
        let page = c.page + delta / PAGE;
        self.entries.iter().position(|e| e.page <= page && page < e.end)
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

    /// Whether every chunk holding this texture uses a supported decoder.
    pub fn readable(&self, i: usize) -> bool {
        self.span(i).is_ok_and(|r| self.chunks[r].iter().all(|c| matches!(c.codec, 0 | 1 | 3 | 4 | 5 | 7 | ZLIB)))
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
        Self::unpack(c, Self::compressed(f, c)?)
    }

    /// A chunk as it is in the file.
    fn compressed(f: &mut std::fs::File, c: &Chunk) -> Result<Vec<u8>, String> {
        if c.size == 0 || c.size > CHUNK_LIMIT {
            return Err("invalid texture chunk length".into());
        }
        let mut raw = vec![0; c.size as usize];
        f.seek(SeekFrom::Start(c.at)).and_then(|_| f.read_exact(&mut raw)).map_err(|e| e.to_string())?;
        Ok(raw)
    }

    fn unpack(c: &Chunk, raw: Vec<u8>) -> Result<Vec<u8>, String> {
        const LIMIT: u64 = CHUNK_LIMIT;
        match c.codec {
            0 => Ok(raw),
            ZLIB => {
                let mut out = Vec::new();
                flate2::read::ZlibDecoder::new(&raw[..]).take(LIMIT + 1).read_to_end(&mut out)
                    .map_err(|_| "corrupt texture chunk".to_string())?;
                if out.len() as u64 > LIMIT { return Err("texture chunk exceeds the size limit".into()); }
                Ok(out)
            }
            codec => {
                let mode = bcpack::format::Mode::from_codec(codec << 2)
                    .filter(|&mode| mode != bcpack::format::Mode::Bc6h)
                    .ok_or_else(|| format!("unsupported texture chunk codec {codec:#x}"))?;
                let block_bytes = mode.block_bytes() as u64;
                if c.decoded == 0 || c.decoded > LIMIT || c.decoded % block_bytes != 0 {
                    return Err("invalid BCPack chunk length".into());
                }
                static WINDOW: OnceLock<bcpack::bc1::Window> = OnceLock::new();
                static QUADS: OnceLock<bcpack::bc1::QuadTable> = OnceLock::new();
                let window = WINDOW.get_or_init(bcpack::bc1::Window::default_table);
                let quads = QUADS.get_or_init(bcpack::bc1::QuadTable::default_table);
                let pictures = bcpack::decode_chunk(mode, &raw, (c.decoded / block_bytes) as usize, window, quads)
                    .map_err(|e| e.to_string())?;
                Ok(pictures.blocks)
            }
        }
    }

    /// The texture's pixel data, decompressed from its chunks; `limit`
    /// bounds what is read, for big textures.
    pub fn pixels(&self, i: usize, limit: u64) -> Result<Vec<u8>, String> {
        let e = &self.entries[i];
        let want = e.end.saturating_sub(e.page).saturating_mul(PAGE).min(limit);
        self.pixels_prefix(i, want)
    }

    /// Reads a prefix whose length is known from the texture's swizzle and
    /// mip layout, even if another descriptor lies in the chain's padding.
    pub fn pixels_prefix(&self, i: usize, want: u64) -> Result<Vec<u8>, String> {
        let e = &self.entries[i];
        let first = self.span(i)?.start;
        let end = e.page.saturating_add(want.div_ceil(PAGE));
        let last = self.chunks.partition_point(|c| c.page < end).max(first + 1);
        let span = first..last;
        let mut f = std::fs::File::open(&self.path).map_err(|e| e.to_string())?;
        let skip = ((e.page - self.chunks[span.start].page) * PAGE) as usize;
        let mut out = Vec::new();
        let mut left = &self.chunks[span];
        while !left.is_empty() && (out.len() as u64) < skip as u64 + want {
            // As many as should do, at once.
            let mut decoded = out.len() as u64;
            let n = left.iter().take_while(|c| {
                let needed = decoded < skip as u64 + want;
                decoded += c.decoded;
                needed
            }).count();
            let now;
            (now, left) = left.split_at(n);
            let raw = now.iter().map(|c| Self::compressed(&mut f, c)).collect::<Result<Vec<_>, _>>()?;
            let pages: Vec<_> = now.par_iter().zip(raw).map(|(c, raw)| Self::unpack(c, raw)).collect();
            for p in pages {
                out.extend(p?);
            }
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
            if c.codec != ZLIB {
                return Err("only zlib texture chunks support replacement".into());
            }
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
        let mut dirs = vec![root.to_path_buf()];
        while let Some(d) = dirs.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let Ok(kind) = e.file_type() else { continue };
                let p = e.path();
                if kind.is_dir() {
                    dirs.push(p);
                } else if kind.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("ttpf")) {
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

    /// The stores' file names.
    pub fn names(&self) -> Vec<String> {
        self.stores.iter().filter_map(|(p, _)| Some(p.file_name()?.to_string_lossy().into_owned())).collect()
    }

    /// The store whose file has this name (case-insensitive).
    pub fn store_named(&self, name: &str) -> Option<&Store> {
        let (p, s) = self.stores.iter().find(|(p, _)| p.file_name().is_some_and(|f| f.to_string_lossy().eq_ignore_ascii_case(name)))?;
        s.get_or_init(|| Store::open(p).ok()).as_ref()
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


#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn reads_bcpack_from_a_texture_page_above_four_gib() {
        let tex_page = 0x10_0001_u64;
        let (packed, _) = bcpack::encode::synthetic_bc1(41, 512, 12);
        let payload_at = 0x200_usize;
        let end_at = (payload_at + packed.len()).next_multiple_of(256);
        let pad = end_at - payload_at - packed.len();
        let virtual_end = (tex_page + 1) * PAGE;
        let mut store = vec![0; end_at];
        store[..4].copy_from_slice(b"RDS5");
        store[4..8].copy_from_slice(&3u32.to_le_bytes());
        store[8..16].copy_from_slice(&virtual_end.to_le_bytes());
        store[16..20].copy_from_slice(&1u32.to_le_bytes());
        let chunk = (payload_at as u64 >> 8) | (1 << 26) | (tex_page << 30) | ((pad as u64) << 52);
        let sentinel = (end_at as u64 >> 8) | ((tex_page + 1) << 30);
        store[0x18..0x20].copy_from_slice(&chunk.to_le_bytes());
        store[0x20..0x28].copy_from_slice(&sentinel.to_le_bytes());
        store[0x100..0x104].copy_from_slice(b"ETPF");
        store[0x108..0x10c].copy_from_slice(&1u32.to_le_bytes());
        let descriptor = 31 | (31 << 14) | (72_u64 << 35) | (1 << 56);
        store[0x110..0x118].copy_from_slice(&descriptor.to_le_bytes());
        store[0x118..0x120].copy_from_slice(&tex_page.to_le_bytes());
        store[0x120..0x128].copy_from_slice(&5_u64.to_le_bytes());
        store[payload_at..payload_at + packed.len()].copy_from_slice(&packed);
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&store).unwrap();
        file.flush().unwrap();

        let store = Store::open(file.path()).unwrap();
        assert_eq!(store.find(5), Some(0));
        assert_eq!(store.entries[0].page, tex_page);
        assert!(store.readable(0));
        assert_eq!(store.pixels_prefix(0, PAGE).unwrap().len(), PAGE as usize);
        assert!(store.replace(&[(0, &[0; 4])]).is_err());
    }
}
