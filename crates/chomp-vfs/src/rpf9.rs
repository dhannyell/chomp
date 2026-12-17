//! RPF9 index (TOC) parsing. The file keeps the index encrypted from 0x40 on;
//! this parses a plaintext index (decoded offline, captured, or unsigned) and
//! the locations and optional encoding descriptors for the archive payloads.
//!
//! Layout:
//! header 0x40 bytes: "9FPR", u32 index size at 4, u32 index limit at 8,
//! u64 salt at 0x10, u16 descriptor count at 0x20, u32 entry count at 0x24.
//! A descriptor contains an ID, count, displacement, stride and group. The
//! descriptor directory follows the signed prefix or starts at 0x40. Then one row per
//! entry with a 1- or 2-byte reference into each group-0 column, all ones
//! meaning absent; the columns' records follow, 8-aligned.

use std::fmt;

pub const HEADER: usize = 64;
const NAME_HASH: u64 = 0xb707_6b62_45d3_5fb5;
const NAME_HASH64: u64 = 0x73bc_b72d_ce74_f11f;
const LOCATION: u64 = 0x33f7_0dfa_f2c5_0989;
/// The compact location some archives use instead (20 bytes a record).
const LOCATION_COMPACT: u64 = 0xba18_0afb_232d_1b4b;
const LOCATION_ALT: u64 = 0x4eaa_16dd_8299_95bc;
const FILE_CIPHER: u64 = 0x2860_30a3_58a7_89fb;
const CHUNKS: u64 = 0xe0c1_2d7a_5d48_84c5;

#[derive(Debug)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

fn err<T>(s: impl Into<String>) -> Result<T, Error> {
    Err(Error(s.into()))
}

pub type Header = [u8; HEADER];

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

pub fn is_rpf9(h: &[u8]) -> bool {
    h.len() >= 4 && &h[..4] == b"9FPR"
}

pub fn salt(h: &Header) -> u64 {
    u64_at(h, 0x10)
}

/// Unsigned archives (written by modding tools) keep the index in plain text.
pub fn is_unsigned(h: &Header) -> bool {
    u16_at(h, 26) == 0 && u32_at(h, 28) == 0 && h[46] == 0 && (1..=2).contains(&h[44]) && u16_at(h, 34) == 0
}

/// Size of the index, header included.
pub fn index_size(h: &Header) -> usize {
    u32_at(h, 4) as usize
}

pub(crate) fn index_limit(h: &Header) -> usize { u32_at(h, 8) as usize }

/// End of the aligned list of prefix descriptors.
pub(crate) fn parameters_offset(h: &Header) -> usize {
    HEADER + (usize::from(u16_at(h, 26)) * 8).next_multiple_of(16)
}

/// Offset of the directory following an aligned signed prefix.
pub(crate) fn signed_directory(h: &Header) -> Option<usize> {
    if h[45] & 1 == 0 || u16_at(h, 26) == 0 {
        return None;
    }
    let length = u32_at(h, 28) as usize;
    parameters_offset(h).checked_add(length)
}

/// One index row: where the payload is, relative to the archive's start.
#[derive(Clone, Copy, Debug, Default)]
pub struct Row {
    pub hash: Option<u32>,
    /// The path's 64-bit hash ([`hash64`]); present on every row.
    pub hash64: Option<u64>,
    pub offset: u64,
    /// Bytes taken in the archive (16-aligned).
    pub stored: u64,
    /// Bytes once decoded, as the index declares.
    pub size: u64,
    pub has_location: bool,
    /// Compact location only: the record's second and last words.
    pub flags: u32,
    pub tag: u32,
    pub(crate) file_cipher: Option<usize>,
    pub(crate) chunk_table: Option<usize>,
    pub(crate) raw_deflate: bool,
    pub(crate) decoded_size: u64,
}

/// Parses a plaintext index (`toc` starts with the 64-byte header).
pub fn parse(toc: &[u8]) -> Result<Vec<Row>, Error> {
    if toc.len() < HEADER || !is_rpf9(toc) {
        return err("missing RPF9 header");
    }
    let h: &Header = toc[..HEADER].try_into().unwrap();
    let unsigned = is_unsigned(h);
    let directory = if unsigned {
        HEADER
    } else {
        signed_directory(h).ok_or_else(|| Error("unknown index layout".into()))?
    };
    const STRIDE: usize = 24;
    let sections = u16_at(h, 32) as usize;
    let rows = u32_at(h, 36) as usize;
    let limit = (u32_at(h, 8) as usize).min(toc.len());
    let start = directory + sections * STRIDE;
    if sections == 0 || start > limit {
        return err("directory out of bounds");
    }
    struct Col {
        id: u64,
        count: u32,
        displacement: usize,
        stride: usize,
    }
    let mut cols = Vec::with_capacity(sections);
    for i in 0..sections {
        let d = &toc[directory + i * STRIDE..directory + (i + 1) * STRIDE];
        let group = u16_at(d, 18);
        let stride = u16_at(d, 16) as usize;
        if group > 1 || stride == 0 {
            return err("invalid descriptor");
        }
        if group == 0 {
            let id = u64_at(d, 0);
            if (id == FILE_CIPHER && stride != 64) || (id == CHUNKS && stride != 8) {
                return err("invalid payload descriptor stride");
            }
            cols.push(Col { id, count: u32_at(d, 8), displacement: u32_at(d, 12) as usize, stride });
        }
    }
    let width = match h[44] {
        1 | 2 => h[44] as usize,
        _ => return err("invalid reference width"),
    };
    let row_bytes = cols.len() * width;
    if row_bytes == 0 || rows > 65535 || start + rows * row_bytes > limit {
        return err("invalid entry matrix");
    }
    let base = (start + rows * row_bytes + 7) & !7;
    for c in &cols {
        if base + c.displacement + c.count as usize * c.stride > limit {
            return err("column exceeds the index");
        }
    }
    let mut out = Vec::with_capacity(rows);
    for i in 0..rows {
        let row = &toc[start + i * row_bytes..start + (i + 1) * row_bytes];
        let mut r = Row::default();
        for (j, c) in cols.iter().enumerate() {
            let (v, missing) = if width == 2 {
                (u16_at(row, j * 2) as u32, 0xffff)
            } else {
                (row[j] as u32, 0xff)
            };
            if v == missing {
                continue;
            }
            if v >= c.count {
                return err(format!("entry {i}: reference outside the column"));
            }
            let at = base + c.displacement + v as usize * c.stride;
            let rec = &toc[at..at + c.stride];
            match c.id {
                NAME_HASH if c.stride == 4 => r.hash = Some(u32_at(rec, 0)),
                NAME_HASH64 if c.stride == 8 => r.hash64 = Some(u64_at(rec, 0)),
                LOCATION if c.stride == 24 => {
                    r.offset = (u64_at(rec, 0) & 0xff_ffff_ffff) * 16;
                    r.stored = (u64_at(rec, 8) & 0xff_ffff_ffff) * 16;
                    r.size = u64_at(rec, 16) & 0x0fff_ffff_ffff;
                    r.decoded_size = r.size;
                    r.raw_deflate = rec[6] == 1;
                    r.has_location = true;
                }
                // u32 size, u32 flags, u32 stored / 16, u32 offset / 16, u32.
                LOCATION_COMPACT if c.stride == 20 && !r.has_location => {
                    r.offset = u32_at(rec, 12) as u64 * 16;
                    r.stored = u32_at(rec, 8) as u64 * 16;
                    r.size = u32_at(rec, 0) as u64;
                    r.decoded_size = u64::from(u32_at(rec, 0) & 0x7fff_fff0)
                        + u64::from(u32_at(rec, 4) & !0xf);
                    r.raw_deflate = rec[17] == 1;
                    r.flags = u32_at(rec, 4);
                    r.tag = u32_at(rec, 16);
                    r.has_location = true;
                }
                LOCATION_ALT if c.stride == 16 && !r.has_location => {
                    r.offset = u64::from(u32_at(rec, 4)) * 16;
                    r.stored = u64::from(u32_at(rec, 0)) * 16;
                    r.size = u64_at(rec, 8) & 0xffff_ffff_ffff;
                    r.decoded_size = r.size;
                    r.raw_deflate = rec[15] == 1;
                    r.has_location = true;
                }
                FILE_CIPHER => r.file_cipher = Some(at),
                CHUNKS => r.chunk_table = Some(at),
                _ => {}
            }
        }
        out.push(r);
    }
    Ok(out)
}

/// JOAAT over the lowercased path, as the index's name hashes.
pub fn joaat(path: &str) -> u32 {
    let mut h: u32 = 0;
    for b in path.bytes() {
        h = h.wrapping_add(b.to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// The index's 64-bit path hash (lowercased; murmur3-128 lanes, folded).
pub fn hash64(path: &str) -> u64 {
    PathHash::default().finish(&path.to_ascii_lowercase().into_bytes())
}

/// [`hash64`] in two parts, for many lowercase paths that start the same: the
/// whole 16-byte blocks of the start are taken in once.
#[derive(Clone, Copy, Default)]
pub struct PathHash {
    a: u64,
    b: u64,
    /// Bytes taken in.
    done: usize,
}

impl PathHash {
    const C1: u64 = 0x87c3_7b91_1142_53d5;
    const C2: u64 = 0x4cf5_ad43_2745_937f;

    #[inline]
    fn lane_a(k: u64) -> u64 {
        k.wrapping_mul(Self::C1).rotate_left(31).wrapping_mul(Self::C2)
    }

    #[inline]
    fn lane_b(k: u64) -> u64 {
        k.wrapping_mul(Self::C2).rotate_left(33).wrapping_mul(Self::C1)
    }

    /// Takes in the whole blocks of `text` past those already taken.
    #[inline]
    pub fn advance(&mut self, text: &[u8]) {
        while self.done + 16 <= text.len() {
            let c = &text[self.done..self.done + 16];
            self.a = (self.a ^ Self::lane_a(u64_at(c, 0))).rotate_left(27).wrapping_add(self.b).wrapping_mul(5).wrapping_add(0x52dc_e729);
            self.b = (self.b ^ Self::lane_b(u64_at(c, 8))).rotate_left(31).wrapping_add(self.a).wrapping_mul(5).wrapping_add(0x3849_5ab5);
            self.done += 16;
        }
    }

    /// The hash of `text`, which starts with the blocks taken in so far.
    pub fn finish(mut self, text: &[u8]) -> u64 {
        self.advance(text);
        let rest = &text[self.done..];
        let mut tail = [0u8; 16];
        tail[..rest.len()].copy_from_slice(rest);
        self.last(&tail, text.len())
    }

    /// [`PathHash::finish`] of the first `len` bytes of `text`, which is zeros
    /// from there for a block at least.
    #[inline]
    pub fn finish_padded(mut self, text: &[u8], len: usize) -> u64 {
        self.advance(&text[..len]);
        self.last(&text[self.done..self.done + 16], len)
    }

    #[inline]
    fn last(self, tail: &[u8], len: usize) -> u64 {
        let len = (len & 255) as u64;
        let mut a = self.a ^ Self::lane_a(u64_at(tail, 0)) ^ len;
        let mut b = self.b ^ Self::lane_b(u64_at(tail, 8)) ^ len;
        a = a.wrapping_add(b);
        b = b.wrapping_add(a);
        let mix = |mut v: u64| {
            v = (v ^ (v >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd);
            v = (v ^ (v >> 33)).wrapping_mul(0xc4ce_b9fe_1a85_ec53);
            v ^ (v >> 33)
        };
        mix(a).wrapping_add(mix(b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hashes_match_the_index() {
        // Both found in data.rpf's index.
        let p = "data/control/prompts.meta";
        assert_eq!(joaat(p), 0x7cfb_97f0);
        assert_eq!(hash64(&p.to_uppercase()), 0x5fca_83d2_f401_bc4d);
    }
}

