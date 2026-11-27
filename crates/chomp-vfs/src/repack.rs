//! Writing a changed resource back over its archive entry, in place.
//!
//! A compressed resource entry (as the packs store them) is 16 zero bytes
//! and then zlib streams, each starting on a 16-byte boundary; the game
//! reads each stream with its original compressed size. [`repack`]
//! recompresses only the streams whose output changed, and each must fit
//! in its old room, so the change is a few byte ranges to overwrite
//! ([`Patch`]), applied all or none.

use crate::ttdb::Patch;
use std::path::Path;

/// One zlib stream of an entry: where it sits in the stored bytes and
/// where its output goes in the decoded resource.
#[derive(Debug, Clone, Copy)]
pub struct Stream {
    pub raw_at: usize,
    pub raw_len: usize,
    pub out_at: usize,
    pub out_len: usize,
}

/// The entry's zlib streams and the decoded resource; `None` when `raw`
/// is not laid out that way.
pub fn streams(raw: &[u8]) -> Option<(Vec<Stream>, Vec<u8>)> {
    if raw.len() < 18 || raw[..16].iter().any(|&x| x != 0) {
        return None;
    }
    let mut at = 16;
    let mut out = Vec::new();
    let mut v = Vec::new();
    while at + 2 <= raw.len() && raw[at] == 0x78 {
        let mut z = flate2::Decompress::new(true);
        let before = out.len();
        loop {
            out.reserve(1 << 20);
            let i0 = z.total_in() as usize;
            match z.decompress_vec(&raw[at + i0..], &mut out, flate2::FlushDecompress::None) {
                Ok(flate2::Status::StreamEnd) => break,
                Ok(_) if z.total_in() as usize == i0 => return None,
                Ok(_) => {}
                Err(_) => return None,
            }
        }
        let n = z.total_in() as usize;
        v.push(Stream { raw_at: at, raw_len: n, out_at: before, out_len: out.len() - before });
        at += (n + 15) & !15;
    }
    (!v.is_empty()).then_some((v, out))
}

/// Patches that turn the entry stored as `raw` (at `offset` in `file`)
/// into one that decodes to `new`, a changed copy of its decoded resource
/// of the same length. Errors, writing nothing, when a stream does not fit.
pub fn repack(raw: &[u8], new: &[u8], file: &Path, offset: u64) -> Result<Vec<Patch>, String> {
    let (ss, old) = streams(raw).ok_or("the entry is not zlib streams")?;
    if old.len() != new.len() {
        return Err("the resource changed size".into());
    }
    let mut out = Vec::new();
    for s in &ss {
        let (a, b) = (s.out_at, s.out_at + s.out_len);
        if old[a..b] == new[a..b] {
            continue;
        }
        let z = crate::ttdb::deflate(&new[a..b], s.raw_len as u64).ok_or_else(|| format!("stream at {:#x} does not fit in {} bytes", s.raw_at, s.raw_len))?;
        out.push(Patch { file: file.to_path_buf(), offset: offset + s.raw_at as u64, bytes: z });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn zlib(b: &[u8], level: u32) -> Vec<u8> {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(level));
        z.write_all(b).unwrap();
        z.finish().unwrap()
    }

    #[test]
    fn repacks_a_changed_stream() {
        let (a, b): (Vec<u8>, Vec<u8>) = ((0..4000u32).map(|i| (i % 7) as u8).collect(), (0..3000u32).map(|i| (i % 13) as u8).collect());
        let mut raw = vec![0u8; 16];
        let za = zlib(&a, 1);
        raw.extend_from_slice(&za);
        while raw.len() % 16 != 0 {
            raw.push(0);
        }
        let b_at = raw.len();
        raw.extend_from_slice(&zlib(&b, 1));
        let (ss, out) = streams(&raw).unwrap();
        assert_eq!(ss.len(), 2);
        assert_eq!(out, [a.clone(), b.clone()].concat());
        let mut new = out.clone();
        new[4000 + 10] = 200;
        let p = repack(&raw, &new, Path::new("x.rpf"), 1000).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].offset, 1000 + b_at as u64);
        let mut back = Vec::new();
        flate2::read::ZlibDecoder::new(&p[0].bytes[..]).read_to_end(&mut back).unwrap();
        assert_eq!(back, new[4000..]);
    }
}
