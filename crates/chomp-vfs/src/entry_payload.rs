//! RPF9 entries that require their chunk table, payload cipher, or raw Deflate stream.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use crate::rpf9::{Error, Row};
use crate::toc_cipher::PayloadCipher;
use crate::{Kind, decode, read_exact_at, read_stored, sniff_bytes};

#[derive(Debug)]
pub struct EntryEncoding {
    layout: Result<Layout, Error>,
}

struct CipherSpec {
    cipher: Arc<PayloadCipher>,
    key: u32,
    iv: [u8; 16],
    stripes: [u64; 4],
}

impl std::fmt::Debug for CipherSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CipherSpec")
            .field("key", &self.key)
            .field("stripes", &self.stripes)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct Layout {
    cipher: Option<CipherSpec>,
    chunks: Box<[Chunk]>,
    raw_deflate: bool,
    lead: usize,
    size: usize,
}

#[derive(Debug)]
struct Chunk {
    stored: usize,
    pad: usize,
    size: usize,
    codec: u8,
}

struct ChunkTable<'a> {
    words: &'a [u8],
    format: u8,
}

impl<'a> ChunkTable<'a> {
    fn read(toc: &'a [u8], at: usize) -> Result<Self, Error> {
        let v = &toc[at..at + 8];
        let offset = u32::from_le_bytes(v[..4].try_into().unwrap()) as usize;
        let count = u16::from_le_bytes(v[4..6].try_into().unwrap()) as usize;
        let start = at
            .checked_add(offset)
            .ok_or_else(|| Error("invalid RPF9 chunk table offset".into()))?;
        let words = toc
            .get(start..)
            .and_then(|b| b.get(..count * 8))
            .ok_or_else(|| Error("RPF9 chunk table exceeds the index".into()))?;
        Ok(Self {
            words,
            format: v[7],
        })
    }

    fn words(&self) -> impl Iterator<Item = u64> + '_ {
        self.words
            .chunks_exact(8)
            .map(|word| u64::from_le_bytes(word.try_into().unwrap()))
    }
}

impl Chunk {
    fn codec(word: u64, format: u8) -> Option<u8> {
        let shift = match format {
            2 => 62,
            3 => 60,
            4 => 56,
            _ => return None,
        };
        Some(((word >> shift) & 3) as u8)
    }

    fn parse(word: u64, format: u8) -> Result<Self, Error> {
        let (total, pad, size) = match format {
            2 => (
                (word >> 28) & 0x0fff_fff0,
                (word >> 58) & 15,
                (word & 0xff_ffff) << 4,
            ),
            3 => {
                let stored = 0x10000 - ((word >> 16) & 0xffff);
                let pad = (word >> 16) & 15;
                (stored + pad, pad, 0x10000 - (word & 0xffff))
            }
            4 => (
                (word >> 24) & 0x0fff_fff0,
                (word >> 52) & 15,
                word & 0x0fff_ffff,
            ),
            _ => return Err(Error(format!("unsupported RPF9 chunk format {format}"))),
        };
        let stored = total
            .checked_sub(pad)
            .ok_or_else(|| Error("invalid RPF9 chunk padding".into()))?;
        Ok(Self {
            stored: stored as usize,
            pad: pad as usize,
            size: size as usize,
            codec: Self::codec(word, format).unwrap(),
        })
    }
}

impl EntryEncoding {
    pub(crate) fn validates_cipher(
        row: &Row,
        toc: &[u8],
        file: &File,
        offset: u64,
        keys: &Arc<PayloadCipher>,
    ) -> bool {
        let Ok(layout) = Layout::new(row, toc, Some(keys), false) else {
            return false;
        };
        let Some(chunk) = layout.chunks.first() else {
            return false;
        };
        const SAMPLE_LIMIT: usize = 1 << 20;
        if chunk.codec != 3 || chunk.stored > SAMPLE_LIMIT || chunk.size > SAMPLE_LIMIT {
            return false;
        }
        let mut stored = vec![0; chunk.stored];
        if !read_exact_at(file, &mut stored, offset + layout.lead as u64) {
            return false;
        }
        let ciphertext = stored.clone();
        let len = row.stored as usize - layout.lead;
        if layout.decrypt(&mut stored, len).is_err() || ciphertext == stored {
            return false;
        }
        let mut decoded = vec![0; chunk.size + 1];
        let mut zlib = flate2::Decompress::new(true);
        zlib.decompress(&stored, &mut decoded, flate2::FlushDecompress::Finish)
            .is_ok_and(|status| {
                let used = zlib.total_in() as usize;
                status == flate2::Status::StreamEnd
                    && zlib.total_out() == chunk.size as u64
                    && ciphertext[..used] != stored[..used]
            })
    }

    pub(crate) fn from_row(
        row: &Row,
        toc: &[u8],
        keys: Option<&Arc<PayloadCipher>>,
    ) -> Option<Arc<Self>> {
        let raw_deflate = row.raw_deflate && row.chunk_table.is_none();
        let explicit = row.file_cipher.is_some() || raw_deflate;
        if !explicit {
            let at = row.chunk_table?;
            match ChunkTable::read(toc, at) {
                // Pure zlib streams already use the legacy fast path. Any
                // literal block needs its TOC size, even at the end of a file.
                Ok(table)
                    if !table
                        .words()
                        .any(|word| matches!(Chunk::codec(word, table.format), Some(0..=2))) =>
                {
                    return None;
                }
                Ok(_) => {}
                Err(error) => return Some(Arc::new(Self { layout: Err(error) })),
            }
        }
        Some(Arc::new(Self {
            layout: Layout::new(row, toc, keys, raw_deflate),
        }))
    }

    pub(crate) fn classify(&self, file: &File, offset: u64, stored: u64) -> (Kind, String, bool) {
        let Ok(layout) = &self.layout else {
            return (Kind::Data, "encoded RPF9 payload".into(), false);
        };
        let mut prefix = [0; 512];
        let len = (stored as usize).saturating_sub(layout.lead);
        let first = layout.chunks.first();
        let n = prefix.len().min(first.map_or(len, |chunk| chunk.stored));
        let prefix = &mut prefix[..n];
        if !read_exact_at(file, prefix, offset + layout.lead as u64)
            || layout.decrypt(prefix, len).is_err()
        {
            return (Kind::Data, "encoded RPF9 payload".into(), false);
        }
        let (kind, format, _) = if layout.raw_deflate {
            let mut decoder = flate2::Decompress::new(false);
            let mut out = [0; 64];
            let _ = decoder.decompress(prefix, &mut out, flate2::FlushDecompress::None);
            sniff_bytes(&out[..decoder.total_out() as usize])
        } else {
            sniff_bytes(prefix)
        };
        (kind, format, false)
    }
}

impl Layout {
    fn new(
        row: &Row,
        toc: &[u8],
        keys: Option<&Arc<PayloadCipher>>,
        raw_deflate: bool,
    ) -> Result<Self, Error> {
        let cipher = row
            .file_cipher
            .map(|at| {
                let v = &toc[at..at + 64];
                let alg = u16::from_le_bytes(v[4..6].try_into().unwrap());
                if alg != 0x11 {
                    return Err(Error(format!("unsupported RPF9 payload cipher {alg:#x}")));
                }
                let cipher = keys
                    .cloned()
                    .ok_or_else(|| Error("RPF9 payload cipher tables are unavailable".into()))?;
                Ok(CipherSpec {
                    cipher,
                    key: u32::from_le_bytes(v[..4].try_into().unwrap()),
                    iv: v[6..22].try_into().unwrap(),
                    stripes: std::array::from_fn(|i| {
                        let at = 0x18 + 8 * i;
                        u64::from_le_bytes(v[at..at + 8].try_into().unwrap())
                    }),
                })
            })
            .transpose()?;
        let mut chunks = Vec::new();
        let mut lead = 0;
        if let Some(at) = row.chunk_table {
            let table = ChunkTable::read(toc, at)?;
            chunks = table
                .words()
                .map(|word| Chunk::parse(word, table.format))
                .collect::<Result<_, _>>()?;
            let total = chunks
                .iter()
                .map(|c| c.stored as u64 + c.pad as u64)
                .sum::<u64>();
            lead = row
                .stored
                .checked_sub(total)
                .ok_or_else(|| Error("RPF9 chunks exceed the payload".into()))?
                as usize;
        }
        let size = usize::try_from(row.decoded_size).map_err(|e| Error(e.to_string()))?;
        Ok(Self {
            cipher,
            chunks: chunks.into_boxed_slice(),
            raw_deflate,
            lead,
            size,
        })
    }

    fn decrypt(&self, data: &mut [u8], len: usize) -> Result<(), Error> {
        if let Some(c) = &self.cipher {
            c.cipher
                .apply(c.key, c.iv, c.stripes, data, len)
                .ok_or_else(|| Error(format!("RPF9 payload key {:#x} is unavailable", c.key)))?;
        }
        Ok(())
    }

    fn prefix_len(&self, stored: u64, size: usize) -> u64 {
        if size >= self.size || self.raw_deflate {
            return stored;
        }
        if self.chunks.is_empty() {
            return stored.min(size as u64);
        }
        let mut stored = self.lead as u64;
        let mut decoded = 0u64;
        for chunk in &self.chunks {
            stored += chunk.stored as u64 + chunk.pad as u64;
            decoded += chunk.size as u64;
            if decoded >= size as u64 {
                break;
            }
        }
        stored
    }

    fn decode(&self, mut raw: Vec<u8>, stored: u64, limit: usize) -> Result<Vec<u8>, Error> {
        let expected = self.size.min(limit);
        let partial = expected < self.size;
        let mut data = raw
            .get_mut(self.lead..)
            .ok_or_else(|| Error("RPF9 payload prefix exceeds the stored data".into()))?;
        let len = (stored as usize)
            .checked_sub(self.lead)
            .ok_or_else(|| Error("RPF9 payload prefix exceeds the stored data".into()))?;
        self.decrypt(data, len)?;
        if self.raw_deflate {
            let mut out = Vec::new();
            flate2::read::DeflateDecoder::new(&*data)
                .take(expected as u64 + u64::from(!partial))
                .read_to_end(&mut out)
                .map_err(|e| Error(e.to_string()))?;
            return validate_size(out, expected);
        }
        if self.chunks.is_empty() {
            raw.truncate(expected);
            return validate_size(raw, expected);
        }
        let mut out = Vec::new();
        for chunk in &self.chunks {
            let (stored, rest) = data
                .split_at_mut_checked(chunk.stored)
                .ok_or_else(|| Error("RPF9 chunk exceeds the stored data".into()))?;
            let start = out.len();
            match chunk.codec {
                0 => out.extend_from_slice(stored),
                3 => {
                    let mut z = flate2::Decompress::new(true);
                    out.resize(
                        start
                            .checked_add(chunk.size)
                            .and_then(|n| n.checked_add(1))
                            .ok_or_else(|| Error("RPF9 chunk size overflow".into()))?,
                        0,
                    );
                    let status = z
                        .decompress(stored, &mut out[start..], flate2::FlushDecompress::Finish)
                        .map_err(|e| Error(e.to_string()))?;
                    if status != flate2::Status::StreamEnd || z.total_out() != chunk.size as u64 {
                        return Err(Error(
                            "RPF9 zlib chunk did not reach its declared size".into(),
                        ));
                    }
                    out.pop();
                }
                codec => return Err(Error(format!("unsupported RPF9 chunk codec {codec}"))),
            }
            if out.len() - start != chunk.size {
                return Err(Error("RPF9 chunk size mismatch".into()));
            }
            if partial && out.len() >= expected {
                out.truncate(expected);
                break;
            }
            data = rest
                .get_mut(chunk.pad..)
                .ok_or_else(|| Error("RPF9 padding exceeds the stored data".into()))?;
        }
        validate_size(out, expected)
    }
}

fn validate_size(out: Vec<u8>, size: usize) -> Result<Vec<u8>, Error> {
    if out.len() == size {
        Ok(out)
    } else {
        Err(Error(format!(
            "RPF9 payload decoded to {} bytes, expected {size}",
            out.len()
        )))
    }
}

/// Read an indexed entry, honoring its optional RPF9 payload encoding.
pub fn read_entry(
    file: &Path,
    offset: u64,
    stored: u64,
    size: u64,
    encoding: Option<&EntryEncoding>,
) -> Result<Vec<u8>, Error> {
    let layout = encoding
        .map(|e| e.layout.as_ref().map_err(|e| Error(e.0.clone())))
        .transpose()?;
    let raw = read_stored(file, offset, stored).map_err(|e| Error(e.to_string()))?;
    match layout {
        Some(layout) => layout.decode(raw, stored, layout.size),
        None => decode(&raw, size),
    }
}

/// Read a prefix for a preview. Chunked entries only need the blocks that
/// cover the requested decoded prefix.
pub fn read_entry_preview(
    file: &Path,
    offset: u64,
    stored: u64,
    size: u64,
    encoding: Option<&EntryEncoding>,
) -> Result<Vec<u8>, Error> {
    if let Some(encoding) = encoding {
        let layout = encoding.layout.as_ref().map_err(|e| Error(e.0.clone()))?;
        let size = usize::try_from(size).map_err(|e| Error(e.to_string()))?;
        let raw = read_stored(file, offset, layout.prefix_len(stored, size))
            .map_err(|e| Error(e.to_string()))?;
        layout.decode(raw, stored, size)
    } else {
        let span = stored.min(size.saturating_add(size / 4 + 64));
        let raw = read_stored(file, offset, span).map_err(|e| Error(e.to_string()))?;
        crate::decode_chunks(&raw, size, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn previews_the_start_of_a_chunk_cut_short() {
        // Noise barely compresses, so the bytes read stop inside the stream.
        let mut x = 1u32;
        let data: Vec<u8> = (0..65536)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect();
        let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        zlib.write_all(&data).unwrap();
        let raw = zlib.finish().unwrap();
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&raw).unwrap();
        let stored = raw.len() as u64;
        let preview = read_entry_preview(file.path(), 0, stored, 4096, None).unwrap();
        assert_eq!(preview, data[..4096]);
        assert!(crate::decode(&raw[..5000], 65536).is_err());
    }

    #[test]
    fn reads_literal_blocks_between_and_after_zlib_streams() {
        let first = [0x41; 4096];
        let second = [0x42; 2048];
        let middle = b"literal block";
        let last = b"last block";
        let parts = [&first[..], middle, &second[..], last];
        let mut raw = vec![0; 16];
        let mut toc = vec![8, 0, 0, 0, parts.len() as u8, 0, 8, 3];
        for (part, codec) in parts.into_iter().zip([3u64, 0, 3, 0]) {
            let stored = if codec == 3 {
                let mut zlib =
                    flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                zlib.write_all(part).unwrap();
                zlib.finish().unwrap()
            } else {
                part.to_vec()
            };
            let word = (codec << 60)
                | ((0x10000 - stored.len() as u64) << 16)
                | (0x10000 - part.len() as u64);
            toc.extend_from_slice(&word.to_le_bytes());
            raw.extend_from_slice(&stored);
            raw.resize(raw.len().next_multiple_of(16), 0);
        }
        let expected = parts.concat();
        let stored = raw.len() as u64;
        let row = Row {
            chunk_table: Some(0),
            stored,
            decoded_size: expected.len() as u64,
            ..Row::default()
        };
        let encoding = EntryEncoding::from_row(&row, &toc, None).unwrap();
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&raw).unwrap();
        assert_eq!(
            read_entry(file.path(), 0, stored, first.len() as u64, Some(&encoding)).unwrap(),
            expected
        );

        let size = first.len() + middle.len() + 1;
        let span = encoding.layout.as_ref().unwrap().prefix_len(stored, size);
        assert!(span < stored);
        // Leave the final block unreadable to verify the prefix needs only earlier blocks.
        file.as_file().set_len(span).unwrap();
        assert_eq!(
            read_entry_preview(file.path(), 0, stored, size as u64, Some(&encoding)).unwrap(),
            expected[..size]
        );
    }
}
