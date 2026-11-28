//! Localized text (resource 0x6f, `data/lang/<language>_*`): the game's
//! strings, each under a 32-bit key. One table per subject; ambient speech
//! has one per voice, named by the voice's hash.
//!
//! The resource's pointers count from 0x5000_0000. A list of descriptors,
//! `{u32 tag, u32 size, u64 pointer}`, says where the parts are:
//! - tag 0x101: the keys, a Swiss table: groups of 16 control bytes, each
//!   followed by its slots of 16 bytes `{u32 key, u32 0, 01 00 00, u40 string}`
//! - tag 0xa8478889: the strings, 16 bytes each `{u64 0, u64 (offset << 20) | (4 + page)}`
//! - tag 0x10: the pages the strings are in (UTF-8, NUL-terminated), in order

const BASE: u64 = 0x5000_0000;
const KEYS: u32 = 0x101;
const STRINGS: u32 = 0xa847_8889;
const PAGE: u32 = 0x10;

/// One string and its key.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub key: u32,
    pub text: String,
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

/// The table's strings in their own order, or `None` when `b` is not one.
pub fn parse(b: &[u8]) -> Option<Vec<Entry>> {
    let mut pages = Vec::new();
    let (mut keys, mut strings) = (None, None);
    let end = BASE + b.len() as u64;
    let mut o = 0x40;
    while o + 16 <= b.len() {
        let (tag, size, p) = (u32_at(b, o)?, u32_at(b, o + 4)? as usize, u64_at(b, o + 8)?);
        if (BASE..end).contains(&p) {
            let at = (p - BASE) as usize;
            match tag {
                KEYS => keys = Some((at, size)),
                STRINGS => strings = Some((at, size)),
                PAGE => pages.push(at),
                _ => {}
            }
        }
        o += 8;
    }
    let ((kat, ksize), (sat, ssize)) = (keys?, strings?);
    if pages.is_empty() {
        return None;
    }
    let text = |i: usize| -> Option<String> {
        let v = u64_at(b, sat + i * 16 + 8)?;
        let page = (v & 0xf_ffff).checked_sub(4)? as usize;
        let start = pages.get(page)? + (v >> 20) as usize;
        let len = b.get(start..)?.iter().position(|&c| c == 0)?;
        Some(String::from_utf8_lossy(&b[start..start + len]).into_owned())
    };
    let count = ssize / 16;
    let mut found: Vec<(usize, u32)> = Vec::new();
    let mut o = kat;
    while o + 16 <= (kat + ksize).min(b.len()) {
        let (key, zero, flags) = (u32_at(b, o)?, u32_at(b, o + 4)?, u32_at(b, o + 8)?);
        if key != 0 && zero == 0 && flags & 0xff_ffff == 1 {
            let mut idx = [0u8; 8];
            idx[..5].copy_from_slice(&b[o + 11..o + 16]);
            let idx = u64::from_le_bytes(idx) as usize;
            if idx < count {
                found.push((idx, key));
            }
        }
        o += 16;
    }
    found.sort_unstable();
    Some(found.into_iter().filter_map(|(i, key)| Some(Entry { key, text: text(i)? })).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A table of two strings, laid out as the game writes one.
    fn table() -> Vec<u8> {
        let mut b = vec![0u8; 0x200];
        let strings = b"Hey.\0Suspect is on foot!\0";
        b[0x60..0x60 + strings.len()].copy_from_slice(strings);
        // Keys: control bytes, then two slots.
        let k = 0x100;
        b[k] = 0x11;
        b[k + 1] = 0x22;
        for (slot, (key, idx)) in [(0xaabb_cc11u32, 1u8), (0x1234_5622, 0)].into_iter().enumerate() {
            let o = k + 16 + slot * 16;
            b[o..o + 4].copy_from_slice(&key.to_le_bytes());
            b[o + 8] = 1;
            b[o + 11] = idx;
        }
        // Strings: offsets 0 and 5 of page 0.
        let s = 0x160;
        b[s + 8..s + 16].copy_from_slice(&4u64.to_le_bytes());
        b[s + 24..s + 32].copy_from_slice(&((5u64 << 20) | 4).to_le_bytes());
        // Descriptors.
        let d = 0x1a0;
        for (n, (tag, size, at)) in [(STRINGS, 32u32, 0x160u64), (KEYS, 48, 0x100), (PAGE, strings.len() as u32, 0x60)].into_iter().enumerate() {
            let o = d + n * 16;
            b[o..o + 4].copy_from_slice(&tag.to_le_bytes());
            b[o + 4..o + 8].copy_from_slice(&size.to_le_bytes());
            b[o + 8..o + 16].copy_from_slice(&(BASE + at).to_le_bytes());
        }
        b
    }

    #[test]
    fn reads_keys_and_strings_in_order() {
        let e = parse(&table()).unwrap();
        assert_eq!(e, vec![Entry { key: 0x1234_5622, text: "Hey.".into() }, Entry { key: 0xaabb_cc11, text: "Suspect is on foot!".into() }]);
    }

    #[test]
    fn other_bytes_are_not_a_table() {
        assert!(parse(&[0u8; 0x100]).is_none());
    }
}
