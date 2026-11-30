//! Ogg Opus (RFC 7845) around packets taken as they are: nothing is
//! decoded or encoded again.

/// Samples a page holds before it is closed (one second at 48 kHz).
const PAGE_SAMPLES: u64 = 48_000;
const BEGIN: u8 = 2;
const END: u8 = 4;
/// A stream of its own: any number will do.
const SERIAL: u32 = 0x4348_4d50;

/// The samples a packet holds, at 48 kHz, from its first bytes (RFC 6716, 3.1).
fn packet_samples(p: &[u8]) -> Option<u64> {
    let toc = *p.first()?;
    let config = usize::from(toc >> 3);
    let frame: u64 = match config {
        0..12 => [480, 960, 1920, 2880][config % 4],
        12..16 => [480, 960][config % 2],
        _ => [120, 240, 480, 960][config % 4],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => u64::from(*p.get(1)? & 0x3f),
    };
    (frames > 0).then_some(frame * frames)
}

fn crc(b: &[u8]) -> u32 {
    b.iter().fold(0, |c, &byte| {
        (0..8).fold(c ^ u32::from(byte) << 24, |c, _| if c & 0x8000_0000 != 0 { c << 1 ^ 0x04c1_1db7 } else { c << 1 })
    })
}

#[derive(Default)]
struct Page<'a> {
    packets: Vec<&'a [u8]>,
    segments: usize,
}

impl<'a> Page<'a> {
    fn fits(&self, p: &[u8]) -> bool {
        self.segments + p.len() / 255 < 255
    }

    fn push(&mut self, p: &'a [u8]) {
        self.segments += p.len() / 255 + 1;
        self.packets.push(p);
    }

    fn write(&mut self, out: &mut Vec<u8>, kind: u8, granule: u64, sequence: &mut u32) {
        let start = out.len();
        out.extend(b"OggS\0");
        out.push(kind);
        out.extend(granule.to_le_bytes());
        out.extend(SERIAL.to_le_bytes());
        out.extend(sequence.to_le_bytes());
        out.extend([0; 4]);
        out.push(self.segments as u8);
        for p in &self.packets {
            out.extend(std::iter::repeat_n(255, p.len() / 255));
            out.push((p.len() % 255) as u8);
        }
        for p in &self.packets {
            out.extend_from_slice(p);
        }
        let sum = crc(&out[start..]);
        out[start + 22..start + 26].copy_from_slice(&sum.to_le_bytes());
        *sequence += 1;
        *self = Self::default();
    }
}

/// An `.opus` file with these packets. `length` is how many samples a
/// channel plays (at 48 kHz), the rest of the last packet being cut; 0 plays
/// them all. `None` when there is nothing to write or a packet is not Opus.
pub fn opus(packets: &[&[u8]], length: u64) -> Option<Vec<u8>> {
    let first = packets.first()?;
    let channels: u8 = if first.first()? & 4 != 0 { 2 } else { 1 };
    let mut head = b"OpusHead".to_vec();
    head.extend([1, channels, 0, 0]);
    head.extend(48_000u32.to_le_bytes());
    head.extend([0, 0, 0]);
    let mut tags = b"OpusTags".to_vec();
    tags.extend(5u32.to_le_bytes());
    tags.extend(b"Chomp");
    tags.extend(0u32.to_le_bytes());

    let (mut out, mut sequence) = (Vec::new(), 0);
    for (header, kind) in [(&head, BEGIN), (&tags, 0)] {
        let mut page = Page::default();
        page.push(header);
        page.write(&mut out, kind, 0, &mut sequence);
    }
    let mut page = Page::default();
    let (mut played, mut in_page) = (0u64, 0u64);
    for (i, p) in packets.iter().enumerate() {
        // A packet this size would have to run into a second page.
        if p.len() >= 255 * 255 {
            return None;
        }
        if !page.packets.is_empty() && (!page.fits(p) || in_page >= PAGE_SAMPLES) {
            page.write(&mut out, 0, played, &mut sequence);
            in_page = 0;
        }
        let n = packet_samples(p)?;
        page.push(p);
        played += n;
        in_page += n;
        if i + 1 == packets.len() || (length > 0 && played >= length) {
            let end = if length > 0 { played.min(length) } else { played };
            page.write(&mut out, END, end, &mut sequence);
            break;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each page's kind, granule position and packet bytes; checks the sums.
    fn pages(mut b: &[u8]) -> Vec<(u8, u64, usize)> {
        let mut out = Vec::new();
        while !b.is_empty() {
            assert_eq!(&b[..5], b"OggS\0");
            let n = usize::from(b[26]);
            let body: usize = b[27..27 + n].iter().map(|&s| usize::from(s)).sum();
            let len = 27 + n + body;
            let mut page = b[..len].to_vec();
            page[22..26].fill(0);
            assert_eq!(crc(&page).to_le_bytes(), b[22..26]);
            out.push((b[5], u64::from_le_bytes(b[6..14].try_into().unwrap()), body));
            b = &b[len..];
        }
        out
    }

    #[test]
    fn durations() {
        assert_eq!(packet_samples(&[0xf8]), Some(960));
        assert_eq!(packet_samples(&[0xf9]), Some(1920));
        assert_eq!(packet_samples(&[0xfb, 3]), Some(2880));
        assert_eq!(packet_samples(&[0xfb]), None);
    }

    #[test]
    fn pages_end_where_the_sound_does() {
        // 120 packets of 20 ms: three pages of sound, cut inside the last packet.
        let silent: &[u8] = &[0xf8, 0xff, 0xfe];
        let packets = vec![silent; 120];
        let got = pages(&opus(&packets, 114_000).unwrap());
        assert_eq!(got.iter().map(|p| (p.0, p.1)).collect::<Vec<_>>(), [(BEGIN, 0), (0, 0), (0, 48_000), (0, 96_000), (END, 114_000)]);
        // The 120th packet is past the end: 19 are left for the last page.
        assert_eq!(got[4].2, 19 * silent.len());
    }

    #[test]
    fn nothing_to_write() {
        assert!(opus(&[], 0).is_none());
        assert!(opus(&[&[]], 0).is_none());
    }
}
