//! RPF9 entries with an explicit payload cipher or raw Deflate stream.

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

impl Chunk {
    fn parse(word: u64, format: u8) -> Result<Self, Error> {
        let (total, pad, size, codec) = match format {
            2 => (
                (word >> 28) & 0x0fff_fff0,
                (word >> 58) & 15,
                (word & 0xff_ffff) << 4,
                word >> 62,
            ),
            3 => {
                let stored = 0x10000 - ((word >> 16) & 0xffff);
                let pad = (word >> 16) & 15;
                (
                    stored + pad,
                    pad,
                    0x10000 - (word & 0xffff),
                    (word >> 60) & 3,
                )
            }
            4 => (
                (word >> 24) & 0x0fff_fff0,
                (word >> 52) & 15,
                word & 0x0fff_ffff,
                (word >> 56) & 3,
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
            codec: codec as u8,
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
        (row.file_cipher.is_some() || raw_deflate).then(|| {
            Arc::new(Self {
                layout: Layout::new(row, toc, keys, raw_deflate),
            })
        })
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
            let v = &toc[at..at + 8];
            let offset = u32::from_le_bytes(v[..4].try_into().unwrap()) as usize;
            let count = u16::from_le_bytes(v[4..6].try_into().unwrap()) as usize;
            let start = at
                .checked_add(offset)
                .ok_or_else(|| Error("invalid RPF9 chunk table offset".into()))?;
            let table = toc
                .get(start..)
                .and_then(|b| b.get(..count * 8))
                .ok_or_else(|| Error("RPF9 chunk table exceeds the index".into()))?;
            for word in table.chunks_exact(8) {
                chunks.push(Chunk::parse(
                    u64::from_le_bytes(word.try_into().unwrap()),
                    v[7],
                )?);
            }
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

    fn decode(&self, mut raw: Vec<u8>) -> Result<Vec<u8>, Error> {
        let mut data = raw
            .get_mut(self.lead..)
            .ok_or_else(|| Error("RPF9 payload prefix exceeds the stored data".into()))?;
        self.decrypt(data, data.len())?;
        if self.raw_deflate {
            let mut out = Vec::new();
            flate2::read::DeflateDecoder::new(&*data)
                .take(self.size as u64 + 1)
                .read_to_end(&mut out)
                .map_err(|e| Error(e.to_string()))?;
            return validate_size(out, self.size);
        }
        if self.chunks.is_empty() {
            raw.truncate(self.size);
            return validate_size(raw, self.size);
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
            data = rest
                .get_mut(chunk.pad..)
                .ok_or_else(|| Error("RPF9 padding exceeds the stored data".into()))?;
        }
        validate_size(out, self.size)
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
        Some(layout) => layout.decode(raw),
        None => decode(&raw, size),
    }
}
