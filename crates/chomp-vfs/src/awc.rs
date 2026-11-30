//! AWC: the game's sound banks ("ADAT"). The layout is the one earlier RAGE titles used;
//! the codec here is Opus.
//!
//! Header: "ADAT", u16 version, u16 flags, u32 stream count, u32 data offset.
//! Flag 0x40 adds a u32; flag 1 a u16 per stream (its first chunk's index); flag 0x20 adds
//! count + 1 u32 that this reader does not need. Then one u32 per stream:
//! id (low 29 bits) and its chunk count (top 3). Then the chunks, u64 each:
//! type (top byte), size (28 bits), offset (low 28 bits).
//!
//! A stream with its own data chunk is one sound, its format in chunk 0x76.
//! Flag 4 marks a multichannel bank: stream 0 carries the stream format
//! (0x48) and the data, cut into blocks; the other streams are its channels.
//!
//! Sound data are 2048-byte pages of packets, each a u16 length and an Opus
//! packet; a zero length or the page's end moves to the next page.

#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn err<T>(s: impl Into<String>) -> Result<T, Error> {
    Err(Error(s.into()))
}

const DATA: u8 = 0x55;
const FORMAT: u8 = 0x76;
const STREAM_FORMAT: u8 = 0x48;
pub const OPUS: u8 = 11;
/// Not samples but their spectrum, as a convolution takes it.
pub const SPECTRUM: u8 = 2;
/// Floats in one block of a spectrum: 1,024 complex bins, real then imaginary.
const BLOCK: usize = 2048;
const PAGE: usize = 2048;

pub fn is_awc(b: &[u8]) -> bool {
    b.starts_with(b"ADAT")
}

#[derive(Clone, Copy, Debug)]
pub struct Chunk {
    pub kind: u8,
    pub offset: usize,
    pub size: usize,
}

#[derive(Clone, Debug)]
pub struct Stream {
    pub id: u32,
    pub chunks: Vec<Chunk>,
}

/// One playable sound.
#[derive(Clone, Debug)]
pub struct Sound {
    pub id: u32,
    /// Samples, as the bank declares (both channels' for a stereo packet).
    pub samples: u32,
    pub rate: u32,
    pub codec: u8,
    /// Byte ranges of its pages, in order.
    pub pages: Vec<(usize, usize)>,
}

#[derive(Clone, Debug)]
pub struct Bank {
    pub flags: u16,
    pub streams: Vec<Stream>,
    pub sounds: Vec<Sound>,
}

fn u16_at(b: &[u8], o: usize) -> Result<u16, Error> {
    b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]])).ok_or_else(|| Error(format!("unexpected end at {o:#x}")))
}
fn u32_at(b: &[u8], o: usize) -> Result<u32, Error> {
    b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).ok_or_else(|| Error(format!("unexpected end at {o:#x}")))
}

fn pages(start: usize, len: usize) -> Vec<(usize, usize)> {
    (0..len.div_ceil(PAGE)).map(|i| (start + i * PAGE, (len - i * PAGE).min(PAGE))).collect()
}

pub fn parse(b: &[u8]) -> Result<Bank, Error> {
    if !is_awc(b) {
        return err("not AWC");
    }
    let flags = u16_at(b, 6)?;
    let n = u32_at(b, 8)? as usize;
    if n > 0x10_0000 {
        return err("invalid stream count");
    }
    let mut o = 16;
    if flags & 0x40 != 0 {
        o += 4;
    }
    if flags & 1 != 0 {
        o += 2 * n;
    }
    if flags & 0x20 != 0 {
        o += 4 * (n + 1);
    }
    let mut infos = Vec::with_capacity(n);
    for i in 0..n {
        infos.push(u32_at(b, o + 4 * i)?);
    }
    o += 4 * n;
    let mut streams = Vec::with_capacity(n);
    for s in infos {
        let mut chunks = Vec::new();
        for _ in 0..s >> 29 {
            let lo = u32_at(b, o)? as u64;
            let hi = u32_at(b, o + 4)? as u64;
            let r = hi << 32 | lo;
            o += 8;
            let c = Chunk { kind: (r >> 56) as u8, offset: (r & 0xfff_ffff) as usize, size: (r >> 28 & 0xfff_ffff) as usize };
            if c.offset + c.size > b.len() {
                return err(format!("chunk {:02x} outside the file", c.kind));
            }
            chunks.push(c);
        }
        streams.push(Stream { id: s & 0x1fff_ffff, chunks });
    }
    let mut sounds = Vec::new();
    for s in &streams {
        let find = |k| s.chunks.iter().find(|c| c.kind == k).copied();
        if let (Some(d), Some(f)) = (find(DATA), find(FORMAT)) {
            if f.size >= 0x1d {
                sounds.push(Sound {
                    id: s.id,
                    samples: u32_at(b, f.offset)?,
                    rate: u16_at(b, f.offset + 8)? as u32,
                    codec: b[f.offset + 0x1c],
                    pages: pages(d.offset, d.size),
                });
            }
        } else if let (Some(d), Some(f)) = (find(DATA), find(STREAM_FORMAT)) {
            sounds.extend(multichannel(b, d, f)?);
        }
    }
    Ok(Bank { flags, streams, sounds })
}

/// Stream format: u32 blocks, u32 block size, u32 channels, then 16 bytes a
/// channel (id, samples, i16 headroom, u16 rate, u8 codec, ...). Each block:
/// 24 bytes a channel (i32, u32 pages, u32, u32 samples, 8 more), each
/// channel's seek table (u32 a page), padding to 0x800, then the channels'
/// pages one channel after the other.
fn multichannel(b: &[u8], d: Chunk, f: Chunk) -> Result<Vec<Sound>, Error> {
    let blocks = u32_at(b, f.offset)? as usize;
    let block_size = u32_at(b, f.offset + 4)? as usize;
    let ch = u32_at(b, f.offset + 8)? as usize;
    if ch == 0 || ch > 64 || block_size == 0 || f.size < 12 + 16 * ch {
        return err("invalid multichannel format");
    }
    let mut out: Vec<Sound> = (0..ch)
        .map(|c| {
            let at = f.offset + 12 + 16 * c;
            Ok(Sound { id: u32_at(b, at)?, samples: u32_at(b, at + 4)?, rate: u16_at(b, at + 10)? as u32, codec: b[at + 12], pages: Vec::new() })
        })
        .collect::<Result<_, Error>>()?;
    for k in 0..blocks {
        let start = d.offset + k * block_size;
        let end = (start + block_size).min(d.offset + d.size);
        if start >= end {
            break;
        }
        let counts: Vec<usize> = (0..ch).map(|c| u32_at(b, start + 24 * c + 4).map(|v| v as usize)).collect::<Result<_, _>>()?;
        let table: usize = 24 * ch + 4 * counts.iter().sum::<usize>();
        let mut at = start + table.next_multiple_of(0x800);
        for (s, n) in out.iter_mut().zip(&counts) {
            for _ in 0..*n {
                if at + PAGE > end {
                    return err("pages past the block");
                }
                s.pages.push((at, PAGE));
                at += PAGE;
            }
        }
    }
    Ok(out)
}

/// The sound's packets, in order.
pub fn packets<'a>(b: &'a [u8], s: &Sound) -> Vec<&'a [u8]> {
    let mut out = Vec::new();
    for &(start, len) in &s.pages {
        let page = &b[start..start + len];
        let mut o = 0;
        while o + 2 <= page.len() {
            let n = u16::from_le_bytes([page[o], page[o + 1]]) as usize;
            if n == 0 || o + 2 + n > page.len() {
                break;
            }
            out.push(&page[o + 2..o + 2 + n]);
            o += 2 + n;
        }
    }
    out
}

/// The samples of a [`SPECTRUM`] sound. Each block is the transform of 2,048
/// samples starting 1,024 after the block before, so that half of each window
/// repeats the next one's; the last block only marks the end, with a value that
/// is not a number. None when the data is not built this way, which that
/// repetition makes unlikely to pass by chance.
pub fn spectrum(b: &[u8], s: &Sound) -> Option<Vec<f32>> {
    let n = s.samples as usize;
    if n % BLOCK != 0 || n < 2 * BLOCK {
        return None;
    }
    let data: Vec<f32> = s
        .pages
        .iter()
        .flat_map(|&(at, len)| b.get(at..at + len).unwrap_or_default().chunks_exact(4))
        .take(n)
        .map(|v| f32::from_le_bytes([v[0], v[1], v[2], v[3]]))
        .collect();
    if data.len() != n || data[n - BLOCK].is_finite() {
        return None;
    }
    let mut out = Vec::with_capacity(n / 2);
    let mut tail: Vec<f32> = Vec::new();
    let (mut apart, mut energy) = (0f64, 0f64);
    for block in data[..n - BLOCK].chunks_exact(BLOCK) {
        // The first bin is the mean, which has no imaginary part.
        if block[1] != 0. || block.iter().any(|v| !v.is_finite()) {
            return None;
        }
        let window = window_of(block);
        for (&a, &c) in tail.iter().zip(&window) {
            apart += f64::from(a - c).powi(2);
            energy += f64::from(a).powi(2) + f64::from(c).powi(2);
        }
        tail = window[BLOCK / 2..].to_vec();
        out.extend_from_slice(&tail);
    }
    (apart <= energy * 0.01).then_some(out)
}

/// The inverse transform of a block: 2,048 real samples. The bin at half the
/// sample rate is not stored, and counts as zero.
fn window_of(block: &[f32]) -> Vec<f32> {
    let n = block.len();
    let (mut re, mut im) = (vec![0f64; n], vec![0f64; n]);
    re[0] = f64::from(block[0]);
    for k in 1..n / 2 {
        let (r, i) = (f64::from(block[2 * k]), f64::from(block[2 * k + 1]));
        (re[k], im[k]) = (r, i);
        (re[n - k], im[n - k]) = (r, -i);
    }
    let bits = n.trailing_zeros();
    for i in 0..n {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if j > i {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let step = std::f64::consts::TAU / len as f64;
        for k in 0..len / 2 {
            let (wi, wr) = (step * k as f64).sin_cos();
            for a in (k..n).step_by(len) {
                let b = a + len / 2;
                let (r, i) = (re[b] * wr - im[b] * wi, re[b] * wi + im[b] * wr);
                (re[b], im[b]) = (re[a] - r, im[a] - i);
                re[a] += r;
                im[a] += i;
            }
        }
        len *= 2;
    }
    re.iter().map(|&v| (v / n as f64) as f32).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn rebuilds_a_spectrum() {
        use super::*;
        // A tone with nothing at half the rate, which a spectrum drops.
        let signal: Vec<f64> = (0..2048).map(|i| 0.5 * (std::f64::consts::TAU * 32. * i as f64 / 1024.).sin()).collect();
        // Windows over silence, then the signal.
        let at = |i: usize| i.checked_sub(1024).and_then(|i| signal.get(i)).copied().unwrap_or(0.);
        let mut data = Vec::new();
        for start in [0usize, 1024] {
            for k in 0..1024 {
                let (mut re, mut im) = (0., 0.);
                for t in 0..2048 {
                    let (sin, cos) = (-std::f64::consts::TAU * (k * t % 2048) as f64 / 2048.).sin_cos();
                    re += at(start + t) * cos;
                    im += at(start + t) * sin;
                }
                data.extend([re as f32, if k == 0 { 0. } else { im as f32 }]);
            }
        }
        data.extend([f32::NAN; 2048]);
        let b: Vec<u8> = data.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut s = Sound { id: 1, samples: data.len() as u32, rate: 48000, codec: SPECTRUM, pages: vec![(0, b.len())] };
        let out = spectrum(&b, &s).unwrap();
        assert_eq!(out.len(), 2048);
        // The sine's two windows cut it where it is zero, so nothing leaks past the last bin kept.
        assert!(out.iter().zip(&signal).all(|(a, e)| (f64::from(*a) - e).abs() < 0.01));
        // Plain samples are not taken for a spectrum.
        s.samples = 4096;
        assert!(spectrum(&b, &s).is_none());
    }

    #[test]
    fn parses_a_sound() {
        let mut b = b"ADAT".to_vec();
        b.extend([1, 0, 0x02, 0xff, 1, 0, 0, 0, 0, 0, 0, 0]);
        b.extend((2u32 << 29 | 0x1234).to_le_bytes());
        let (data, fmt) = (0x30u64, 0x830u64);
        b.extend((0x55u64 << 56 | 0x800 << 28 | data).to_le_bytes());
        b.extend((0x76u64 << 56 | 0x20 << 28 | fmt).to_le_bytes());
        b.resize(0x30, 0);
        let mut page = vec![3, 0, 0xf8, 0xff, 0xfe, 2, 0, 0xf8, 0x01];
        page.resize(0x800, 0);
        b.extend(page);
        let mut f = vec![0u8; 0x20];
        f[..4].copy_from_slice(&960u32.to_le_bytes());
        f[8..10].copy_from_slice(&48000u16.to_le_bytes());
        f[0x1c] = super::OPUS;
        b.extend(f);
        let bank = super::parse(&b).unwrap();
        assert_eq!(bank.sounds.len(), 1);
        let s = &bank.sounds[0];
        assert_eq!((s.id, s.samples, s.rate, s.codec), (0x1234, 960, 48000, super::OPUS));
        assert_eq!(super::packets(&b, s), vec![&[0xf8, 0xff, 0xfe][..], &[0xf8, 0x01][..]]);
    }
}
