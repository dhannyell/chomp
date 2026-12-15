//! Compiled scripts (resource type 0x59): the programs that drive missions,
//! shops and the world. Read far enough to list the engine functions
//! (natives) a script calls.
//!
//! Header: 0x10 u32 the name's hash, 0xe8 the code (a virtual pointer),
//! 0xf8 u32 its length.
//!
//! Code: each instruction opens with a u16 word; its handler is the one at
//! `word * 0x3315 mod 2^16` in the interpreter's table. The operands that
//! follow are each stored as `(b * 0x6d⁻¹) ^ key[i]`, i counting the operand
//! bytes. A native call carries a u32, where the native's handler is in the
//! game's executable (relative to where it is loaded), then u8 how many
//! arguments it takes and u8 how many values it returns. Scripts keep no
//! table of natives: the call names its handler directly.
//!
//! Operand bytes 8 to 15 use the key with each byte XORed with 0x88.
//!
//! Scripts also place things: a model's 64-bit key pushed (handler 48,
//! eight bytes), then soon after the place (handler 489, three f32).
//!
//! A name is pushed as its joaat (handler 46, four bytes): the animscene
//! that poses what a script has placed, for one.
//!
//! The words are not walked one by one (their lengths are the
//! interpreter's), so a call is a native call word whose handler, checked
//! in the executable, is one ([`Natives`]); without the executable the
//! counts must be plausible.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const VIRTUAL: u64 = 0x5000_0000;
/// The word of a native call.
const CALL: [u8; 2] = [0x1f, 0xcd];
const KEY: [u8; 8] = [0x85, 0x94, 0xa7, 0xb6, 0xc1, 0xd0, 0xe3, 0xf2];
const SCALE: u8 = 0x6d;
/// What a word's handler is: `word * WORDS mod 2^16`.
const WORDS: u16 = 0x3315;
/// Handlers pushing a u64 and three f32.
const PUSH_KEY: u16 = 48;
const PUSH_PLACE: u16 = 489;
/// The handler pushing a u32, as scripts name things by their joaat.
const PUSH_HASH: u16 = 46;
/// Furthest a place follows its model's key.
const PLACE_AFTER: usize = 24;

/// A model a script places, and where.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    /// The model's 64-bit key (its name's hash).
    pub model: u64,
    pub position: [f32; 3],
    /// Where in the code the key is pushed.
    pub at: u32,
}

fn operand(c: &[u8], at: usize, len: usize) -> Option<Vec<u8>> {
    let b = c.get(at..at + len)?;
    Some(b.iter().enumerate().map(|(k, &v)| {
        let key = if k < 8 { KEY[k] } else { KEY[k - 8] ^ 0x88 };
        (v ^ key).wrapping_mul(SCALE)
    }).collect())
}

fn handler(c: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([c[at], c[at + 1]]).wrapping_mul(WORDS)
}

/// A compiled script.
#[derive(Debug, Clone)]
pub struct Script<'a> {
    /// Hash of the script's name.
    pub name: u32,
    pub code: &'a [u8],
}

/// One call to a native.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Call {
    /// Where in the code.
    pub at: u32,
    /// Where its handler is in the executable, from the image's base.
    pub target: u32,
    pub args: u8,
    pub returns: u8,
}

impl<'a> Script<'a> {
    pub fn read(b: &'a [u8]) -> Option<Self> {
        let u32_at = |o: usize| Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?));
        let code = u64::from_le_bytes(b.get(0xe8..0xf0)?.try_into().ok()?).checked_sub(VIRTUAL)? as usize;
        let len = u32_at(0xf8)? as usize;
        Some(Self { name: u32_at(0x10)?, code: b.get(code..code.checked_add(len)?)? })
    }

    /// Every native call word in the code, decoded. Some may be operand
    /// bytes that happen to match: check them with [`Natives::hash`].
    pub fn calls(&self) -> Vec<Call> {
        let c = self.code;
        let mut out = Vec::new();
        let mut i = 0;
        while i + 8 <= c.len() {
            if c[i..i + 2] == CALL {
                let mut o = [0u8; 6];
                for (k, v) in o.iter_mut().enumerate() {
                    *v = (c[i + 2 + k] ^ KEY[k]).wrapping_mul(SCALE);
                }
                out.push(Call { at: i as u32, target: u32::from_le_bytes([o[0], o[1], o[2], o[3]]), args: o[4], returns: o[5] });
            }
            i += 1;
        }
        out
    }

    /// The u32 values the script pushes: the joaat of names among them, and
    /// numbers (check them against the index).
    pub fn hashes(&self) -> std::collections::HashSet<u32> {
        let c = self.code;
        (0..c.len().saturating_sub(5)).filter(|&i| handler(c, i) == PUSH_HASH).filter_map(|i| Some(u32::from_le_bytes(operand(c, i + 2, 4)?.try_into().ok()?))).collect()
    }

    /// The models the script places: each key pushed with a place pushed
    /// soon after. Some keys are not models' (check them against the
    /// index); places far outside any map are left out.
    pub fn placements(&self) -> Vec<Placement> {
        let c = self.code;
        let places: Vec<(usize, [f32; 3])> = (0..c.len().saturating_sub(13)).filter(|&i| handler(c, i) == PUSH_PLACE).filter_map(|i| {
            let o = operand(c, i + 2, 12)?;
            let p: [f32; 3] = std::array::from_fn(|k| f32::from_le_bytes(o[4 * k..4 * k + 4].try_into().unwrap()));
            (p.iter().all(|v| v.is_finite() && v.abs() < 20_000.) && (p[0].abs() > 1. || p[1].abs() > 1.)).then_some((i, p))
        }).collect();
        (0..c.len().saturating_sub(9)).filter(|&i| handler(c, i) == PUSH_KEY).filter_map(|i| {
            let model = u64::from_le_bytes(operand(c, i + 2, 8)?.try_into().ok()?);
            let next = places.partition_point(|&(at, _)| at <= i);
            let &(_, position) = places.get(next).filter(|&&(at, _)| at - i <= PLACE_AFTER)?;
            (model >> 32 != 0 && model as u32 != 0).then_some(Placement { model, position, at: i as u32 })
        }).collect()
    }
}

/// The natives' handlers in the game's executable: each registers its
/// native under a 64-bit hash, which it stores before the call (`movabs
/// rcx, hash` then `mov [rax], rcx`).
pub struct Natives {
    file: std::sync::Mutex<std::fs::File>,
    /// (virtual address, size, file offset) of each section.
    sections: Vec<(u32, u32, u32)>,
    cache: std::sync::Mutex<HashMap<u32, Option<u64>>>,
}

impl Natives {
    /// The executable in `root` (a PE image that is not a tool's: the
    /// largest one).
    pub fn find(root: &Path) -> Option<Self> {
        let mut exes: Vec<(u64, std::path::PathBuf)> = std::fs::read_dir(root).ok()?
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")))
            .filter_map(|e| Some((e.metadata().ok()?.len(), e.path())))
            .collect();
        exes.sort();
        exes.into_iter().rev().find_map(|(_, p)| Self::open(&p))
    }

    pub fn open(path: &Path) -> Option<Self> {
        let mut f = std::fs::File::open(path).ok()?;
        let mut head = vec![0u8; 4096];
        f.read_exact(&mut head).ok()?;
        let sections = sections(&head)?;
        Some(Self { file: f.into(), sections, cache: Default::default() })
    }

    /// The hash of the native whose handler is at `target`, if one is.
    pub fn hash(&self, target: u32) -> Option<u64> {
        if let Some(&h) = self.cache.lock().ok()?.get(&target) {
            return h;
        }
        let h = self.read_hash(target);
        self.cache.lock().ok()?.insert(target, h);
        h
    }

    fn read_hash(&self, target: u32) -> Option<u64> {
        let &(va, _, raw) = self.sections.iter().find(|&&(va, size, _)| target >= va && target - va < size)?;
        let mut b = vec![0u8; 0x180];
        {
            let mut f = self.file.lock().ok()?;
            f.seek(SeekFrom::Start((target - va + raw) as u64)).ok()?;
            f.read_exact(&mut b).ok()?;
        }
        handler_hash(&b)
    }
}

/// The hash a native's handler stores, from its first bytes.
fn handler_hash(b: &[u8]) -> Option<u64> {
    (0..b.len().saturating_sub(13)).find_map(|i| {
        (b[i..i + 2] == [0x48, 0xb9] && b[i + 10..i + 13] == [0x48, 0x89, 0x08])
            .then(|| u64::from_le_bytes(b[i + 2..i + 10].try_into().unwrap()))
    })
}

fn sections(h: &[u8]) -> Option<Vec<(u32, u32, u32)>> {
    let u16_at = |o: usize| Some(u16::from_le_bytes(h.get(o..o + 2)?.try_into().ok()?));
    let u32_at = |o: usize| Some(u32::from_le_bytes(h.get(o..o + 4)?.try_into().ok()?));
    if h.get(..2)? != b"MZ" {
        return None;
    }
    let pe = u32_at(0x3c)? as usize;
    if h.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    let count = u16_at(pe + 6)? as usize;
    let first = pe + 24 + u16_at(pe + 20)? as usize;
    (0..count).map(|k| {
        let s = first + 40 * k;
        Some((u32_at(s + 12)?, u32_at(s + 8)?.max(u32_at(s + 16)?), u32_at(s + 20)?))
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(o: &[u8]) -> Vec<u8> {
        let inv = (0..=255u8).find(|&x| x.wrapping_mul(SCALE) == 1).unwrap();
        o.iter().enumerate().map(|(k, &v)| v.wrapping_mul(inv) ^ KEY[k]).collect()
    }

    #[test]
    fn a_made_up_script_with_one_native_call() {
        let mut b = vec![0u8; 0x200];
        b[0x10..0x14].copy_from_slice(&0xabcd_1234u32.to_le_bytes());
        b[0xe8..0xf0].copy_from_slice(&(VIRTUAL + 0x180).to_le_bytes());
        b[0xf8..0xfc].copy_from_slice(&16u32.to_le_bytes());
        let mut op = 0x03c1_2b60u32.to_le_bytes().to_vec();
        op.extend([2, 0]);
        b[0x184..0x186].copy_from_slice(&CALL);
        b[0x186..0x18c].copy_from_slice(&encode(&op));
        let s = Script::read(&b).unwrap();
        assert_eq!(s.name, 0xabcd_1234);
        assert_eq!(s.calls(), vec![Call { at: 4, target: 0x03c1_2b60, args: 2, returns: 0 }]);
    }

    #[test]
    fn a_made_up_script_places_a_model() {
        let inv = (0..=u16::MAX).find(|&x| x.wrapping_mul(WORDS) == 1).unwrap();
        let word = |h: u16| h.wrapping_mul(inv).to_le_bytes();
        let enc = |o: &[u8]| -> Vec<u8> {
            let s = (0..=255u8).find(|&x| x.wrapping_mul(SCALE) == 1).unwrap();
            o.iter().enumerate().map(|(k, &v)| v.wrapping_mul(s) ^ if k < 8 { KEY[k] } else { KEY[k - 8] ^ 0x88 }).collect()
        };
        let mut code = Vec::new();
        code.extend(word(PUSH_KEY));
        code.extend(enc(&0xe525_fb69_0d0f_7922u64.to_le_bytes()));
        code.extend(word(PUSH_PLACE));
        let place: Vec<u8> = [186.304f32, -1640.814, 4.535].iter().flat_map(|v| v.to_le_bytes()).collect();
        code.extend(enc(&place));
        let s = Script { name: 0, code: &code };
        assert!(s.hashes().is_empty());
        let mut named = word(PUSH_HASH).to_vec();
        named.extend(enc(&0x1350_9fd6u32.to_le_bytes()));
        assert!(Script { name: 0, code: &named }.hashes().contains(&0x1350_9fd6));
        assert_eq!(s.placements(), vec![Placement { model: 0xe525_fb69_0d0f_7922, position: [186.304, -1640.814, 4.535], at: 0 }]);
    }

    #[test]
    fn a_handler_names_its_native() {
        let mut b = vec![0x90u8; 0x40];
        b[8..10].copy_from_slice(&[0x48, 0xb9]);
        b[10..18].copy_from_slice(&0xfa50_3d92_59c7_b876u64.to_le_bytes());
        b[18..21].copy_from_slice(&[0x48, 0x89, 0x08]);
        assert_eq!(handler_hash(&b), Some(0xfa50_3d92_59c7_b876));
    }
}
