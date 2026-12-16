//! Strand hair. Hair, brows, lashes and beards are models of a single
//! triangle; what is drawn is a set of *grooms*, resource `0x58`: guide
//! strands the game grows the full hair from.
//!
//! A groom's main block (the pointer at +8) holds, some way in (entries of
//! varying size come first), a table of its arrays' offsets, which count
//! from the table's start: eleven (unused ones 0) and -1, then nine more
//! (the points' at +0x44); after them, at +0x58, the number of guide strands
//! (u16), at +0x5a the number of root triangles (u16) and at +0x5c the
//! points per strand (u32). The root triangles (at the offset in +0x40) are
//! three guide numbers each (u16): full hair is grown inside them, each
//! strand a blend of the triangle's three guides. A point is four f16: x, y, z in the model's space and a
//! fourth value (a weight; not used here). Every strand has the same
//! number of points.
//!
//! Which grooms belong to which model: resources `0x6e` hold records of 32
//! bytes {model hash64, 0, 0, pointer}; the block a record points at (up to
//! the next record's) cites its grooms by hash64, at 4-byte steps.

use crate::{mesh, Index};
use crate::hair_colour::Gradient;
use std::sync::Arc;
use rayon::prelude::*;
use std::collections::HashMap;

const VIRTUAL: u64 = 0x5000_0000;

/// One guide strand: its points from root to tip.
#[derive(Debug, Clone, Default)]
pub struct Strand {
    pub points: Vec<[f32; 3]>,
    /// Which of its hair colour's four gradients it takes.
    pub shade: u8,
    /// The length its gradient is spread over: its own, or the longest the
    /// groom allows.
    pub span: f32,
}

#[derive(Debug, Clone, Default)]
pub struct Groom {
    pub strands: Vec<Strand>,
    /// Triangles of three guides, by their roots, that hair is grown in.
    pub triangles: Vec<[u16; 3]>,
    /// Every stored point, guide after guide, `per_guide` each (tips that
    /// repeat included): what the game blends, index by index.
    pub rest: Vec<[f32; 3]>,
    pub per_guide: usize,
    /// Per root triangle (the array at +0x48): its low byte weighs how
    /// likely a strand is to grow there.
    pub density: Vec<u32>,
    /// Per guide (the f16 array at +0x30): the longest a strand grown from
    /// it may be.
    pub lengths: Vec<f32>,
    /// The word at +0x60: two f16, how much strand lengths vary (low) and
    /// the shortest share of a length a strand keeps (high).
    pub variation: u32,
    /// The word at +0x7c, which seeds the strands' placement.
    pub seed: u32,
    /// The word at +0x50: flags.
    pub flags: u32,
    /// The byte at +0x12d of the resource: how its clumped strands gather.
    /// 0: in clumps around points drawn in a root triangle, as many per
    /// triangle as the density's third byte says; 1: around the guides
    /// themselves; 2: one clump per triangle, around its middle.
    pub kind: u8,
    /// The word at +0x80, which seeds the clumps.
    pub clump_seed: u32,
    /// Two f16 each, as `variation`: how a clump's length varies (+0x64)
    /// and a strand's within it (+0x68).
    pub clump_variation: u32,
    pub strand_variation: u32,
    /// The 16 bytes at +0x90: along a clumped strand, root to tip, how far
    /// it has come back to its clump's middle (255 all the way).
    pub profile: [u8; 16],
    /// Per guide (the array at +0x00): its second byte is how far from
    /// their clump's middle strands start, in millimetres.
    pub guide_info: Vec<u32>,
    /// Per guide (the array at +0x0c): three bytes, the running shares of
    /// the first three of the four hair colour gradients, out of 255.
    pub shades: Vec<[u8; 3]>,
    /// Per guide (the f16 pairs at +0x08): where its root lies on the
    /// texture of the skin it grows from.
    pub root_uvs: Vec<[f32; 2]>,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

fn f16(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = (h >> 10) & 0x1f;
    let frac = (h & 0x3ff) as f32;
    sign * match exp {
        0 => frac * 2f32.powi(-24),
        31 => f32::NAN,
        e => (1.0 + frac / 1024.0) * 2f32.powi(e as i32 - 15),
    }
}

/// The guide strands of a decoded groom, or None when the data is not one
/// (other resources share the type: cloth, springs).
pub fn parse(b: &[u8]) -> Option<Groom> {
    let main = u64_at(b, 8)?.checked_sub(VIRTUAL)? as usize;
    // The arrays' offsets: eight, three zeros and -1, then nine more; a few
    // entries before them vary in size, so they are looked for.
    let t = (main + 0x20..main + 0x100).step_by(4).find(|&t| {
        let (Some(u32::MAX), Some(g), Some(p), Some(at)) = (u32_at(b, t + 0x2c), u16_at(b, t + 0x58), u32_at(b, t + 0x5c), u32_at(b, t + 0x44)) else { return false };
        g != 0 && (2..=256).contains(&p) && t + at as usize + g as usize * p as usize * 8 <= b.len()
    })?;
    let guides = u16_at(b, t + 0x58)? as usize;
    let points = u32_at(b, t + 0x5c)? as usize;
    let at = t + u32_at(b, t + 0x44)? as usize;
    let data = b.get(at..at + guides * points * 8)?;
    let mut strands = Vec::with_capacity(guides);
    let mut rest = Vec::with_capacity(guides * points);
    let mut length = 0.0f32;
    for s in data.chunks_exact(points * 8) {
        let mut pts: Vec<[f32; 3]> = Vec::with_capacity(points);
        for p in s.chunks_exact(8) {
            let v = [0, 2, 4].map(|k| f16(u16::from_le_bytes([p[k], p[k + 1]])));
            if !v.iter().all(|x| x.is_finite() && x.abs() < 4.0) {
                return None;
            }
            rest.push(v);
            // Points past the tip repeat it.
            if pts.last() != Some(&v) {
                pts.push(v);
            }
        }
        length += pts.windows(2).map(|w| dist(w[0], w[1])).sum::<f32>();
        strands.push(Strand { points: pts, shade: 0, span: 0.0 });
    }
    // Strands are continuous: a few millimetres between points.
    let segments: usize = strands.iter().map(|s| s.points.len().saturating_sub(1)).sum();
    if segments != 0 && length / segments as f32 > 0.05 {
        return None;
    }
    let count = u16_at(b, t + 0x5a)? as usize;
    let at = t + u32_at(b, t + 0x40)? as usize;
    let triangles: Vec<[u16; 3]> = b
        .get(at..at + count * 6)
        .map(|d| d.chunks_exact(6).map(|c| [0, 2, 4].map(|k| u16::from_le_bytes([c[k], c[k + 1]]))).collect())
        .unwrap_or_default();
    // Not triangles after all: none, and strands grow between neighbours.
    let triangles = if triangles.iter().flatten().all(|&g| (g as usize) < guides) {
        triangles
    } else {
        Vec::new()
    };
    // An array at the offset in `slot`, of `n` items of `size` bytes.
    let array = |slot: usize, n: usize, size: usize| {
        let off = u32_at(b, t + slot).filter(|&o| o != 0 && o != u32::MAX)? as usize;
        b.get(t + off..t + off + n * size)
    };
    let density = array(0x48, triangles.len(), 4)
        .map(|d| {
            d.chunks_exact(4)
                .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect()
        })
        .unwrap_or_default();
    let lengths: Vec<f32> = array(0x30, guides, 2)
        .map(|d| {
            d.chunks_exact(2)
                .map(|c| f16(u16::from_le_bytes([c[0], c[1]])))
                .collect()
        })
        .unwrap_or_default();
    let guide_info = array(0x00, guides, 4)
        .map(|d| {
            d.chunks_exact(4)
                .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect()
        })
        .unwrap_or_default();
    let shades: Vec<[u8; 3]> = array(0x0c, guides, 4)
        .map(|d| d.chunks_exact(4).map(|c| [c[0], c[1], c[2]]).collect())
        .unwrap_or_default();
    let root_uvs = array(0x08, guides, 4)
        .map(|d| d.chunks_exact(4).map(|c| [f16(u16::from_le_bytes([c[0], c[1]])), f16(u16::from_le_bytes([c[2], c[3]]))]).collect())
        .unwrap_or_default();
    // The guides as stored are not drawn by the game: each takes a shade by
    // its own shares and a roll from its number.
    let longest = lengths.iter().copied().fold(0.0f32, f32::max);
    let flags = u32_at(b, t + 0x50)?;
    for (g, s) in strands.iter_mut().enumerate() {
        if let Some(&shares) = shades.get(g) {
            s.shade = shade_of(shares.map(|x| x as f32 / 255.0), unit(pcg(g as u32).1));
        }
        s.span = span_of(&s.points, flags, longest);
    }
    let mut profile = [0u8; 16];
    profile.copy_from_slice(b.get(t + 0x90..t + 0xa0)?);
    Some(Groom {
        strands,
        triangles,
        rest,
        per_guide: points,
        density,
        lengths,
        variation: u32_at(b, t + 0x60)?,
        seed: u32_at(b, t + 0x7c)?,
        flags,
        kind: b.get(0x12d).copied().unwrap_or(0),
        clump_seed: u32_at(b, t + 0x80)?,
        clump_variation: u32_at(b, t + 0x64)?,
        strand_variation: u32_at(b, t + 0x68)?,
        profile,
        guide_info,
        shades,
        root_uvs,
    })
}

/// The gradient a roll in [0, 1) picks: as many as the running shares it
/// has reached.
fn shade_of(shares: [f32; 3], roll: f32) -> u8 {
    shares.iter().filter(|&&s| roll >= s).count() as u8
}

/// What a strand's gradient is spread over. Reading bit 0 of the groom's
/// flags as "its own length" is inferred: the game's draw record has such a
/// bit, and otherwise divides by the groom's longest length.
fn span_of(points: &[[f32; 3]], flags: u32, longest: f32) -> f32 {
    let own = points.windows(2).map(|w| dist(w[0], w[1])).sum();
    if flags & 1 != 0 || longest <= 0.0 { own } else { longest }
}

impl Groom {
    /// The strands the game grows from it at full detail: loose ones,
    /// the density words' first bytes summed, and clumped ones, their
    /// second bytes, or the guides' first ([`Groom::kind`] 1).
    pub fn expected(&self) -> usize {
        (0..2).map(|set| self.weights(set).iter().map(|&w| w as usize).sum::<usize>()).sum()
    }

    /// What set `set` (0 loose, 1 clumped) picks from and how likely each
    /// is: per root triangle a byte of its density word, or per guide the
    /// first byte of its word when clumped strands gather around guides.
    fn weights(&self, set: u32) -> Vec<u32> {
        if set == 1 && self.kind == 1 {
            self.guide_info.iter().map(|i| i & 255).collect()
        } else {
            self.density.iter().map(|d| (d >> (8 * set)) & 255).collect()
        }
    }

    /// The area its root triangles cover, in the model's units squared;
    /// 0 without triangles.
    pub fn root_area(&self) -> f32 {
        self.triangles
            .iter()
            .filter_map(|t| {
                let [a, b, c] = t.map(|g| self.strands.get(g as usize).and_then(|s| s.points.first().copied()));
                let n = cross(sub(b?, a?), sub(c?, a?));
                Some(0.5 * (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt())
            })
            .sum()
    }
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn is_groom(format: &str) -> bool {
    format.contains("resource 0x58 ")
}

/// For every model with grooms, its grooms, both as indexes into
/// `ix.items`.
pub fn links(ix: &Index) -> HashMap<u32, Vec<u32>> {
    links_with(ix, &crate::Count::default())
}

/// Whether [`links`] reads this entry.
pub fn reads(i: &crate::Item) -> bool {
    i.format.contains("resource 0x6e ")
}

/// [`links`], adding the stored bytes of each entry it reads to `count`.
pub fn links_with(ix: &Index, count: &crate::Count) -> HashMap<u32, Vec<u32>> {
    let mut by_hash: HashMap<u64, u32> = HashMap::new();
    let mut models: HashMap<u64, u32> = HashMap::new();
    for (k, i) in ix.items.iter().enumerate() {
        let Some(h) = i.hash64 else { continue };
        if is_groom(&i.format) {
            by_hash.insert(h, k as u32);
        } else if i.format.contains("resource 0x4 ") {
            models.insert(h, k as u32);
        }
    }
    let mut out: HashMap<u32, Vec<u32>> = HashMap::new();
    for i in ix.items.iter().filter(|i| reads(i)) {
        let file = ix.root.join(&ix.files[i.file as usize]);
        let read = i.read(&file);
        count.add(i.stored);
        let Ok(b) = read else { continue };
        let mut records: Vec<(u32, usize)> = Vec::new();
        for at in (0..b.len().saturating_sub(32)).step_by(8) {
            let (Some(h), Some(0), Some(0), Some(p)) = (u64_at(&b, at), u64_at(&b, at + 8), u64_at(&b, at + 16), u64_at(&b, at + 24)) else { continue };
            if let (Some(&model), Some(start)) = (models.get(&h), p.checked_sub(VIRTUAL).filter(|&o| (o as usize) < b.len())) {
                records.push((model, start as usize));
            }
        }
        let mut starts: Vec<usize> = records.iter().map(|r| r.1).collect();
        starts.sort_unstable();
        starts.dedup();
        for (model, start) in records {
            let end = starts.iter().copied().find(|&s| s > start).unwrap_or(b.len());
            let grooms: Vec<u32> = (start..end.saturating_sub(7)).step_by(4).filter_map(|at| by_hash.get(&u64_at(&b, at)?).copied()).collect();
            if !grooms.is_empty() {
                let list = out.entry(model).or_default();
                list.extend(grooms.into_iter().filter(|g| !list.contains(g)).collect::<Vec<_>>());
            }
        }
    }
    out
}

/// The game's 24-bit linear congruential step.
fn lcg(x: u32, add: u32) -> u32 {
    12_616_645u32.wrapping_mul(x & 0xff_ffff).wrapping_add(add)
}

/// The game's permuted output of a generator state: 24 bits.
fn rxs(s: u32) -> u32 {
    let w = ((s >> ((s >> 28) + 4)) ^ s).wrapping_mul(277_803_737);
    (w >> 22) ^ (w & 0xff_ffff)
}

/// The game's PCG step: the next state and its output.
fn pcg(state: u32) -> (u32, u32) {
    let s = 747_796_405u32.wrapping_mul(state).wrapping_add(0xac56_4b05);
    (s, rxs(s))
}

/// 24 random bits as a number in [0, 1).
fn unit(x: u32) -> f32 {
    x as f32 / (1u32 << 24) as f32
}

/// The two-dimensional offsets the game's strand pass picks from (its
/// shader's constant table), as f32 bits: pairs, a clumped strand's start
/// around its clump's middle in units of the clump's radius.
const DISC: [u32; 128] = [
    0xbf1c5b29, 0x3ee5e5b0, 0xbeafcd68, 0xbf70ebe1, 0x3f65b7d0, 0xbf6c6bd9, 0xbd9410f9, 0x3ec5e56d,
    0x3e8abd1b, 0xbe0d594f, 0x3e88cd21, 0xbf5ff3bf, 0xbf41f384, 0xbefbf5d8, 0xbf7ecbfd, 0x3dc63172,
    0xbdf8b264, 0xbee68db9, 0xbedbc59c, 0xbcacc0be, 0xbf6f1fde, 0x3f6defe9, 0xbf7f7fff, 0xbf75f3ec,
    0xbf0a3f25, 0xbe8c5d20, 0xbf2d7753, 0xbf5c23b8, 0x3eb37d63, 0x3e37f951, 0xbf3c2b73, 0x3e499956,
    0xbf28d34a, 0x3f3b176a, 0x3f007af2, 0xbf419b91, 0xbbc8ffb9, 0xbf7903f1, 0x3f34536d, 0xbe68198f,
    0xbe95a533, 0x3f0e132b, 0xbd072086, 0x3e07392a, 0x3dcb71b9, 0xbf226741, 0xbedbf5d8, 0xbf2c8366,
    0x3e21f96a, 0x3f186339, 0xbf5157a2, 0xbe6389f8, 0xbf79e7f4, 0x3f02f70a, 0xbf7063e0, 0xbf349774,
    0xbe3ea9a4, 0xbe28198f, 0x3f129718, 0xbf03bf0e, 0xbebc3d68, 0x3e876d11, 0xbca0407d, 0xbf3de376,
    0x3e5fb9bf, 0xbbe703b0, 0xbe928d43, 0xbf259b3d, 0x3f50ebab, 0xbf2cdf6a, 0xbf042b0f, 0x3f33ab65,
    0x3e5649d4, 0x3e8774ef, 0x3f335f5f, 0xbf756feb, 0xbf055f14, 0x3f5ec7c9, 0x3f310364, 0xbf397764,
    0x3eed9dbb, 0x3b460cbf, 0xbd9ab192, 0xbea6fd65, 0x3ee565c3, 0xbee3bde0, 0xbd1461b7, 0x3f1dd745,
    0xbf6fabe1, 0x3eba2d73, 0xbf63d3c7, 0x3e5de9c0, 0xbf0dc316, 0x3d172043, 0xbf4923a3, 0x3f55d7aa,
    0xbf153b2a, 0xbf0bd70a, 0x3f39a36e, 0xbf03f317, 0x3ec46d83, 0xbe8b252d, 0xbd90d174, 0xbc864021,
    0x3e2ad927, 0xbe7029ae, 0x3edb7dc8, 0x3ea49d39, 0x3e6a2a0b, 0xbeba8d65, 0xbf7827f0, 0xbec45d85,
    0x3f795fee, 0xbf42c387, 0xbea13554, 0xbe5c99af, 0x3d8110a1, 0xbec4c597, 0xbf485b9f, 0x3f085b18,
    0x3f00a30e, 0xbf6f07de, 0xbf1baf32, 0x3e61f9f0, 0x3f11e322, 0xbdcb5137, 0x3e0368f1, 0x3e075925,
];

/// Weights at a point of a triangle the game draws from a seed.
fn barycentric(seed: u32) -> [f32; 3] {
    let s1 = lcg(seed, 1_013_904_223);
    let s2 = lcg(s1, 1_013_904_223);
    let s3 = lcg(s2, s1);
    let s4 = lcg(s3, s2);
    let s4x = (s4 >> 12) ^ s4;
    let s5 = lcg(s4x, (s3 >> 12) ^ s3);
    let s6 = lcg(s5, s4x);
    let r1 = unit((s5 & 0xff_ffff) ^ (s5 >> 12)).sqrt();
    let r2 = unit((s6 & 0xff_ffff) ^ (s6 >> 12));
    [1.0 - r1, (1.0 - r2) * r1, r2 * r1]
}

/// The game's pick of a root triangle for strand slot `id`: up to four
/// tries, each a triangle at random kept as likely as `chance` says. The
/// triangle, the try's hash (whose top byte picks a clump) and the number
/// that seeds the strand.
/// Each generator salts it with its own number less one: 0 for loose
/// strands, 1, 15 or 3 for clumped ones as [`Groom::kind`] is 0, 1 or 2.
fn pick(id: u32, tris: usize, salt: u32, chance: impl Fn(usize) -> f32) -> Option<(usize, u32, u32)> {
    let base = 0xef3e_fb11u32.wrapping_add(salt.wrapping_mul(1_664_525));
    for attempt in 0..4u32 {
        let a = attempt.wrapping_mul(1_664_525).wrapping_add(0x8697_1f6d);
        let b = a
            .wrapping_mul(356_399_566)
            .wrapping_add(id.wrapping_mul(1_664_525).wrapping_add(base));
        let c = 835_524_561u32.wrapping_mul(b).wrapping_add(356_399_566);
        let d = c.wrapping_mul(b).wrapping_add(835_524_561);
        let cx = (c >> 16) ^ c;
        let dx = (d >> 16) ^ d;
        let e = a.wrapping_add(d.wrapping_mul(c));
        let ex = (e >> 16) ^ e;
        let f = ((b >> 16) ^ b).wrapping_add(ex.wrapping_mul(cx));
        let g = f.wrapping_mul(dx).wrapping_add(cx);
        let h = g.wrapping_mul(f).wrapping_add(dx);
        let tri = ((f >> 16) % tris as u32) as usize;
        if unit(h.wrapping_mul(g).wrapping_add(ex) & 0xff_ffff) < chance(tri).min(1.0) {
            return Some((tri, g, h >> 8));
        }
    }
    None
}

/// A length shortened at random as a variation word (two f16: how much,
/// and the shortest share kept) and a roll in [0, 1) say.
fn vary(length: f32, variation: u32, roll: f32) -> f32 {
    let spread = f16(variation as u16);
    let least = f16((variation >> 16) as u16);
    length + (length * (roll * (1.0 - least) + least) - length) * spread
}

/// The full hair as the game grows it (its compute pass that interpolates
/// strands), at rest, in two sets: loose strands and clumped ones, as many
/// as [`Groom::expected`] counts, times `scale`. Each strand slot picks a
/// root triangle (up to four tries, kept as likely as the triangle's byte
/// makes it; a slot whose tries all fail grows nothing). A loose strand
/// grows from a point in it at random weights, the blend of the
/// triangle's three guides point by point at those weights, cut to a
/// length drawn from the guides' own. A clumped one belongs to a clump
/// (see [`Groom::kind`]: one of the triangle's, the triangle's only one,
/// or a guide, which its slot then picks instead): it follows the clump's
/// middle strand, grown like a loose one from the clump's point (a point
/// drawn in the triangle, its middle, or the guide), starting off it by
/// the clump's radius in a direction drawn from the game's table and
/// coming back to it as the groom's profile says. Without triangles or the arrays this needs, the guides as
/// they are.
pub fn grow(groom: &Groom, scale: f32) -> Vec<Strand> {
    if !groom.grows() {
        return groom.strands.clone();
    }
    let longest = groom.longest();
    plan(groom, scale).par_iter().map(|p| follow(groom, p, longest)).collect()
}

/// Where one grown strand comes from: what is drawn for it from its number
/// alone, before it follows its guides ([`follow`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Planned {
    /// The guides it blends, by number, and its weights on them.
    pub corners: [usize; 3],
    pub weights: [f32; 3],
    /// The most it may run.
    pub length: f32,
    /// A clumped strand's place on the clump's disc and the clump's radius.
    pub clump: Option<([f32; 2], f32)>,
    /// Which of its hair colour's four gradients it takes.
    pub shade: u8,
}

impl Groom {
    /// Whether strands grow between its guides, or it is drawn as its guides.
    pub fn grows(&self) -> bool {
        let n = self.per_guide;
        let guides = self.strands.len();
        !self.triangles.is_empty()
            && n >= 2
            && self.density.len() == self.triangles.len()
            && self.lengths.len() == guides
            && self.rest.len() == guides * n
    }

    /// The longest any strand may be.
    pub fn longest(&self) -> f32 {
        self.lengths.iter().copied().fold(0.0f32, f32::max)
    }
}

/// The strands [`grow`] grows, in the same order, as they are drawn: none
/// when the groom does not grow strands.
pub fn plan(groom: &Groom, scale: f32) -> Vec<Planned> {
    if !groom.grows() {
        return Vec::new();
    }
    let guides = groom.strands.len();
    let mut out = Vec::new();
    for set in 0..2u32 {
        let clumped = set == 1;
        // Clumped strands around guides pick a guide, the rest a triangle.
        let around_guides = clumped && groom.kind == 1;
        let weights = groom.weights(set);
        if around_guides && weights.len() != guides {
            continue;
        }
        // How likely each is: the game scales its byte by a run-time
        // factor; relative to the likeliest here.
        let top = weights.iter().copied().max().unwrap_or(0).max(1) as f32;
        let salt = match (clumped, groom.kind) {
            (false, _) => 0,
            (true, 1) => 15,
            (true, 2) => 3,
            (true, _) => 1,
        };
        let slots = weights.len() * weights.iter().copied().max().unwrap_or(0) as usize;
        // Each strand is drawn from its own number alone: grow them at once.
        let grown: Vec<Planned> = (0..(slots as f32 * scale) as u32).into_par_iter().filter_map(|id| {
            let Some((which, hash, next)) = pick(id, weights.len(), salt, |t| weights[t] as f32 / top) else {
                return None;
            };
            // The guides the strand blends and its weights on them.
            let corners = if around_guides { [which; 3] } else { groom.triangles[which].map(|g| g as usize) };
            let blend = |w: &[f32; 3], v: &dyn Fn(usize) -> f32| {
                (0..3).map(|k| w[k] * v(corners[k])).sum::<f32>()
            };
            let info = |g: usize, byte: u32| groom.guide_info.get(g).map_or(0, |i| (i >> (8 * byte)) & 255) as f32;
            // `own` seeds what is drawn for this strand alone.
            let (w, length, start, own) = if !clumped {
                let seed = 961u32
                    .wrapping_mul(which as u32)
                    .wrapping_add(groom.seed.wrapping_mul(566_029))
                    .wrapping_add(next.wrapping_mul(31));
                let w = barycentric(seed);
                let length = vary(
                    blend(&w, &|g| groom.lengths[g]),
                    groom.variation,
                    unit(pcg(seed).1),
                );
                (w, length, None, seed)
            } else {
                let cs = groom.clump_seed.wrapping_mul(658_489);
                // The clump: its seed, where its middle strand grows and how
                // far from it strands start; then the seed of the strand.
                let (seed, w, radius, strand) = match groom.kind {
                    1 => {
                        let g = which as u32;
                        let seed = (37 * g).wrapping_add(cs);
                        let strand = (29 * g).wrapping_add(groom.clump_seed.wrapping_mul(14_297));
                        (seed, [1.0, 0.0, 0.0], 0.001 * info(which, 1), strand)
                    }
                    2 => {
                        let seed = 1369u32.wrapping_mul(which as u32).wrapping_add(cs);
                        let radius = 0.001 * ((groom.density[which] >> 24) & 255) as f32;
                        (seed, [1.0 / 3.0; 3], radius, seed)
                    }
                    _ => {
                        let clumps = ((groom.density[which] >> 16) & 255).max(1);
                        let clump = (hash >> 24) % clumps;
                        let seed = 1369u32
                            .wrapping_mul(which as u32)
                            .wrapping_add(cs)
                            .wrapping_add(37 * clump);
                        let w = barycentric(seed);
                        (seed, w, 0.001 * blend(&w, &|g| info(g, 1)), seed)
                    }
                };
                let clump_roll =
                    rxs(1_192_405_134u32.wrapping_add((-93_469_191i32 as u32).wrapping_mul(seed)));
                let clump_length = vary(
                    blend(&w, &|g| groom.lengths[g]),
                    groom.clump_variation,
                    unit(clump_roll),
                );
                let (state, roll) = pcg(strand.wrapping_add(next));
                let length = vary(clump_length, groom.strand_variation, unit(roll));
                let k = (pcg(state).1 & 63) as usize;
                (
                    w,
                    length,
                    Some((
                        [f32::from_bits(DISC[2 * k]), f32::from_bits(DISC[2 * k + 1])],
                        radius,
                    )),
                    strand.wrapping_add(next),
                )
            };
            // The gradient: the third number of the strand's generator
            // against the corners' shares, blended as the guides are.
            let shade = if groom.shades.len() == guides {
                let shares = [0, 1, 2].map(|i| blend(&w, &|g| groom.shades[g][i] as f32 / 255.0));
                let third = pcg(pcg(pcg(own).0).0).1;
                shade_of(shares, unit(third))
            } else {
                0
            };
            Some(Planned { corners, weights: w, length, clump: start, shade })
        }).collect();
        out.extend(grown);
    }
    out
}

/// The points of a strand [`plan`] gives: each step goes where the blended
/// guides do. `longest` is [`Groom::longest`].
pub fn follow(groom: &Groom, planned: &Planned, longest: f32) -> Strand {
    let n = groom.per_guide;
    let Planned { corners, weights: w, length, clump: start, shade } = *planned;
    // Point by point: each step goes where the blended guides do, no
    // further than the length left; steps under a millimetre are dropped.
    let at = |p: usize| -> [f32; 3] {
        [0, 1, 2].map(|c| {
            (0..3)
                .map(|k| w[k] * groom.rest[corners[k] * n + p][c])
                .sum()
        })
    };
    let mut prev = at(0);
    let mut points = vec![prev];
    let mut along = vec![0.0f32];
    let mut used = 0.0f32;
    for p in 1..n {
        let here = at(p);
        let step = sub(here, prev);
        let span = dist(here, prev).max(f32::EPSILON);
        let go = span.min((length - used).max(0.0));
        let go = if go > 1.0 / 1024.0 { go } else { 0.0 };
        used += go;
        let last = *points.last().unwrap();
        points.push([0, 1, 2].map(|c| last[c] + step[c] / span * go));
        along.push(used);
        prev = here;
    }
    // A clumped strand: off the middle across the root's direction, by
    // as much as the profile leaves at each point.
    if let Some(([x, y], radius)) = start {
        let up = normalize(sub(at(n - 1), at(0)));
        let u = normalize(cross(
            up,
            if up[1].abs() < 0.9 {
                [0.0, 1.0, 0.0]
            } else {
                [1.0, 0.0, 0.0]
            },
        ));
        let v = cross(up, u);
        let off = [0, 1, 2].map(|c| (x * u[c] + y * v[c]) * radius);
        for (point, &a) in points.iter_mut().zip(&along) {
            let left = 1.0
                - profile(&groom.profile, if length > 0.0 { a / length } else { 0.0 })
                    / 255.0;
            for c in 0..3 {
                point[c] += off[c] * left;
            }
        }
    }
    // Tips that stop short repeat their last point, as stored guides do.
    points.dedup();
    let span = span_of(&points, groom.flags, longest);
    Strand { points, shade, span }
}

/// The profile at `t` along a strand (0 root, 1 tip): its 16 bytes spread
/// evenly, linearly between them.
fn profile(p: &[u8; 16], t: f32) -> f32 {
    let f = 15.0 * t.clamp(0.0, 1.0);
    let i = (f as usize).min(15);
    let j = (i + 1).min(15);
    p[i] as f32 + (f - i as f32) * (p[j] as f32 - p[i] as f32)
}

impl Strand {
    /// How far along its gradient each point is, 0 to 1.
    fn along(&self) -> Vec<f32> {
        let mut far = 0.0f32;
        let mut last = self.points.first().copied().unwrap_or_default();
        self.points
            .iter()
            .map(|&p| {
                far += dist(last, p);
                last = p;
                if self.span > 0.0 { (far / self.span).min(1.0) } else { 0.0 }
            })
            .collect()
    }

    /// The strand with `segments` segments, its points spread evenly along
    /// it (as it is when it has fewer than two points).
    pub fn even(&self, segments: usize) -> Strand {
        let p = &self.points;
        if p.len() < 2 || segments == 0 {
            return self.clone();
        }
        let mut along = vec![0.0f32; p.len()];
        for k in 1..p.len() {
            along[k] = along[k - 1] + dist(p[k - 1], p[k]);
        }
        let total = along[p.len() - 1];
        let mut k = 0;
        let points = (0..=segments)
            .map(|i| {
                let at = total * i as f32 / segments as f32;
                while k + 2 < p.len() && along[k + 1] < at {
                    k += 1;
                }
                let span = (along[k + 1] - along[k]).max(1e-9);
                let t = ((at - along[k]) / span).clamp(0.0, 1.0);
                [0, 1, 2].map(|c| p[k][c] + t * (p[k + 1][c] - p[k][c]))
            })
            .collect();
        Strand { points, shade: self.shade, span: self.span }
    }
}

/// A groom's strands, as [`grow`] gives them, the middle
/// they grow away from (of a head, an arm) and its root triangles.
pub struct Grown {
    pub strands: Vec<Strand>,
    pub centre: [f32; 3],
    pub triangles: Vec<[u16; 3]>,
    /// The groom's hair colour, when the character names one.
    pub colour: Option<Arc<Gradient>>,
}

/// The grooms' guide strands as they are stored, as line segments: every
/// point of every guide, in order, the repeats past a short guide's tip
/// included, so that each guide of a groom has the same number of points as
/// in the game; nothing grown, resampled or widened. The texture
/// coordinate's v runs from the first point (0) to the last (1). One
/// material; the strands of a groom with a colour (`colours`, one per
/// groom) carry it per vertex.
pub fn guides(grooms: &[Groom], colours: &[Option<Arc<Gradient>>]) -> mesh::Mesh {
    let mut m = mesh::Mesh::default();
    let mut tints = Vec::new();
    for (gi, g) in grooms.iter().enumerate() {
        let colour = colours.get(gi).and_then(Option::as_deref);
        let stored = g.per_guide >= 2 && g.rest.len() == g.strands.len() * g.per_guide;
        for (k, s) in g.strands.iter().enumerate() {
            let points = if stored { &g.rest[k * g.per_guide..(k + 1) * g.per_guide] } else { &s.points[..] };
            if points.len() < 2 {
                continue;
            }
            let first = m.positions.len() as u32;
            let last = (points.len() - 1) as f32;
            let along = Strand { points: points.to_vec(), shade: s.shade, span: s.span }.along();
            for (p, &point) in points.iter().enumerate() {
                m.positions.push(point);
                m.uvs.push([0.0, p as f32 / last]);
                tints.push(colour.map_or([255; 4], |c| opaque(c.at(s.shade, along[p]))));
            }
            for p in 0..points.len() as u32 - 1 {
                m.indices.extend_from_slice(&[first + p, first + p + 1]);
            }
        }
    }
    let count = m.positions.len();
    m.uv_sets = [
        m.uvs.clone(),
        vec![[0.0; 2]; count],
        vec![[0.0; 2]; count],
        vec![[0.0; 2]; count],
    ];
    m.world_tints = tints;
    m.joints = vec![[0; 8]; count];
    m.weights = vec![[0; 8]; count];
    m.regions = vec![[0; 2]; count];
    m.parts = vec![mesh::Part {
        start: 0,
        count: m.indices.len() as u32,
        shader: 0,
        bones: 0,
    }];
    m.materials = vec![mesh::Material {
        lines: true,
        ..Default::default()
    }];
    m
}

/// Strands as flat ribbons `width` wide, each lying across the direction
/// away from its group's centre, facing out. Root triangles (`g.triangles`)
/// are the invisible guide-interpolation mesh and are used only to orient
/// guide strand normals, never emitted as solid geometry. One material: with
/// the colour `tint`, or white when any group has a colour of its own, which
/// its vertices then carry (those of the other groups carry `tint`).
pub fn ribbons(groups: &[Grown], width: f32, tint: [u8; 3]) -> mesh::Mesh {
    let mut m = mesh::Mesh::default();
    let coloured = groups.iter().any(|g| g.colour.is_some());
    let (tint, plain) = if coloured { ([255; 3], opaque(tint)) } else { (tint, [255; 4]) };
    for g in groups {
        // Compute smooth outward normals on the guide roots from g.triangles
        // (without emitting the interpolation triangles as solid geometry).
        let roots: Vec<[f32; 3]> = g.strands.iter().map(|s| s.points[0]).collect();
        let mut root_normals = vec![[0.0f32; 3]; roots.len()];
        for t in &g.triangles {
            let Some(c) = t.iter().map(|&i| roots.get(i as usize).copied()).collect::<Option<Vec<_>>>() else { continue };
            let out = normalize(sub(c[0], g.centre));
            let mut n = cross(sub(c[1], c[0]), sub(c[2], c[0]));
            if n[0] * out[0] + n[1] * out[1] + n[2] * out[2] < 0.0 {
                n = n.map(|x| -x);
            }
            for &vi in t {
                if let Some(acc) = root_normals.get_mut(vi as usize) {
                    acc[0] += n[0];
                    acc[1] += n[1];
                    acc[2] += n[2];
                }
            }
        }
        // Short facial grooms (eyebrows/stubble, <= 6 points) can sit slightly
        // inside the unmorphed base head mesh; lift them 0.9 mm outward along
        // the surface normal so outer eyebrow strands stay visible.
        let max_pts = g.strands.iter().map(|s| s.points.len()).max().unwrap_or(0);
        let lift = if max_pts <= 6 { 0.0009 } else { 0.0 };
        // Strands in chunks at once, each chunk its own run of vertices.
        const CHUNK: usize = 2048;
        let chunks: Vec<mesh::Mesh> = g.strands.par_chunks(CHUNK).enumerate().map(|(ci, strands)| {
            let mut m = mesh::Mesh::default();
            for (k, s) in strands.iter().enumerate() {
                let si = ci * CHUNK + k;
                let n = s.points.len();
                if n < 2 {
                    continue;
                }
                let guide_n = root_normals.get(si).copied().and_then(|acc| {
                    let len = (acc[0] * acc[0] + acc[1] * acc[1] + acc[2] * acc[2]).sqrt();
                    (len > 1e-9).then(|| acc.map(|x| x / len))
                });
                let first = m.positions.len() as u32;
                let drawn = s.along();
                for p in 0..n {
                    let here = s.points[p];
                    let along = sub(s.points[(p + 1).min(n - 1)], s.points[p.saturating_sub(1)]);
                    let out = guide_n.unwrap_or_else(|| normalize(sub(here, g.centre)));
                    let side = normalize(cross(along, out));
                    let v = p as f32 / (n - 1) as f32;
                    // Thinner toward the tip.
                    let half = width * 0.5 * (1.0 - 0.7 * v);
                    for sign in [-1.0, 1.0] {
                        m.positions.push([0, 1, 2].map(|c| here[c] + lift * out[c] + sign * half * side[c]));
                        // Cylindrical cross-section normal rounding so each ribbon shades like a round fiber.
                        let cyl_n = normalize([0, 1, 2].map(|c| out[c] + sign * 0.42 * side[c]));
                        m.normals.push(cyl_n);
                        m.uvs.push([(sign + 1.0) * 0.5, v]);
                        m.world_tints.push(g.colour.as_ref().map_or(plain, |c| opaque(c.at(s.shade, drawn[p]))));
                    }
                }
                for p in 0..n as u32 - 1 {
                    let a = first + 2 * p;
                    // Wound to face out.
                    m.indices.extend_from_slice(&[a, a + 1, a + 2, a + 1, a + 3, a + 2]);
                }
            }
            m
        }).collect();
        for c in chunks {
            let base = m.positions.len() as u32;
            m.positions.extend(c.positions);
            m.normals.extend(c.normals);
            m.uvs.extend(c.uvs);
            m.world_tints.extend(c.world_tints);
            m.indices.extend(c.indices.into_iter().map(|i| i + base));
        }
    }
    let count = m.positions.len();
    m.uv_sets = [m.uvs.clone(), vec![[0.0; 2]; count], vec![[0.0; 2]; count], vec![[0.0; 2]; count]];
    m.joints = vec![[0; 8]; count];
    m.weights = vec![[0; 8]; count];
    m.regions = vec![[0; 2]; count];
    m.parts = vec![mesh::Part { start: 0, count: m.indices.len() as u32, shader: 0, bones: 0 }];
    m.materials = vec![mesh::Material { tint: Some(tint), double_sided: true, ..Default::default() }];
    m
}

fn opaque([r, g, b]: [u8; 3]) -> [u8; 4] {
    [r, g, b, 255]
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l > 1e-9 { v.map(|x| x / l) } else { [0.0, 0.0, 1.0] }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shades_and_spans() {
        // Four equal shares, and a word that only ever gives the last.
        let even = [64, 128, 191].map(|x| x as f32 / 255.0);
        assert_eq!([0.0, 0.3, 0.6, 0.9].map(|r| shade_of(even, r)), [0, 1, 2, 3]);
        assert_eq!(shade_of([0.0; 3], 0.0), 3);
        assert_eq!(shade_of([1.0; 3], 0.999), 0);
        let line = [[0.0; 3], [0.0, 0.0, 1.0], [0.0, 0.0, 3.0]];
        assert_eq!(span_of(&line, 1, 6.0), 3.0);
        assert_eq!(span_of(&line, 0, 6.0), 6.0);
    }

    #[test]
    fn halves() {
        assert_eq!(f16(0x3c00), 1.0);
        assert_eq!(f16(0xc000), -2.0);
        assert!((f16(0x3864) - 0.5488).abs() < 1e-3);
    }

    #[test]
    fn a_made_up_groom() {
        // Main block at 0x10; two strands of three points.
        let mut b = vec![0u8; 0x200];
        b[8..16].copy_from_slice(&(VIRTUAL + 0x10).to_le_bytes());
        // The offset table at 0x30.
        b[0x5c..0x60].copy_from_slice(&u32::MAX.to_le_bytes());
        b[0x88..0x8a].copy_from_slice(&2u16.to_le_bytes());
        // One root triangle, at 0x30 + 0x150.
        b[0x8a..0x8c].copy_from_slice(&1u16.to_le_bytes());
        b[0x70..0x74].copy_from_slice(&0x150u32.to_le_bytes());
        b[0x182..0x184].copy_from_slice(&1u16.to_le_bytes());
        b[0x184..0x186].copy_from_slice(&1u16.to_le_bytes());
        b[0x8c..0x90].copy_from_slice(&3u32.to_le_bytes());
        b[0x74..0x78].copy_from_slice(&0x90u32.to_le_bytes());
        // Points at 0x30 + 0x90 = 0xc0: z falls 0.5, 0.49, 0.49 (a repeated tip).
        for (k, z) in [0x3800u16, 0x37d7, 0x37d7, 0x3800, 0x37d7, 0x37ae].iter().enumerate() {
            b[0xc0 + k * 8 + 4..0xc0 + k * 8 + 6].copy_from_slice(&z.to_le_bytes());
        }
        let g = parse(&b).unwrap();
        assert_eq!(g.strands.len(), 2);
        assert_eq!(g.strands[0].points, vec![[0.0, 0.0, 0.5], [0.0, 0.0, f16(0x37d7)]]);
        assert_eq!(g.strands[1].points.len(), 3);
        let m = ribbons(&[Grown { strands: g.strands.clone(), centre: [0.0, 1.0, 0.0], triangles: Vec::new(), colour: None }], 0.01, [1, 2, 3]);
        assert_eq!(m.positions.len(), 10);
        assert_eq!(m.indices.len(), 18);
        // A ribbon faces away from the centre.
        let [a, b, c] = [0, 1, 2].map(|k| m.positions[m.indices[k] as usize]);
        let n = cross(sub(b, a), sub(c, a));
        assert!(n[1] < 0.0);
        assert_eq!(g.triangles, vec![[0, 1, 1]]);
        let long = Strand { points: (0..9).map(|k| [0.0, 0.0, k as f32]).collect(), ..Default::default() };
        assert_eq!(long.even(4).points, (0..5).map(|k| [0.0, 0.0, 2.0 * k as f32]).collect::<Vec<_>>());
    }

    #[test]
    fn root_area_sums_root_triangles() {
        let root = |x: f32, y: f32| Strand {
            points: vec![[x, y, 0.0], [x, y, 0.01]],
            ..Default::default()
        };
        let square = Groom {
            strands: vec![
                root(0.0, 0.0),
                root(2.0, 0.0),
                root(2.0, 2.0),
                root(0.0, 2.0),
            ],
            triangles: vec![[0, 1, 2], [0, 2, 3]],
            ..Default::default()
        };
        assert!((square.root_area() - 4.0).abs() < 1e-6);
        // A guide number past the strands adds nothing.
        let broken = Groom { triangles: vec![[0, 1, 9]], ..square.clone() };
        assert_eq!(broken.root_area(), 0.0);
        assert_eq!(Groom::default().root_area(), 0.0);
    }

    #[test]
    fn guides_keep_every_stored_point_as_lines() {
        let a = Strand {
            points: vec![[0.0, 0.0, 0.0], [0.0, 0.0, 0.01], [0.0, 0.0, 0.02]],
            ..Default::default()
        };
        let b = Strand {
            points: vec![[1.0, 0.0, 0.0], [1.0, 0.0, 0.01]],
            ..Default::default()
        };
        let lone = Strand {
            points: vec![[5.0, 0.0, 0.0]],
            ..Default::default()
        };
        let m = guides(&[
            Groom {
                strands: vec![a.clone(), lone],
                ..Default::default()
            },
            Groom {
                strands: vec![b.clone()],
                ..Default::default()
            },
        ], &[]);
        // A guide shorter than its groom's points keeps the repeats of its tip.
        let tip = [0.0, 0.0, 1.0];
        let short = Groom {
            strands: vec![Strand { points: vec![[0.0; 3], tip], ..Default::default() }],
            rest: vec![[0.0; 3], tip, tip],
            per_guide: 3,
            ..Default::default()
        };
        assert_eq!(guides(&[short], &[]).positions, vec![[0.0; 3], tip, tip]);
        // Exactly the stored points, in order; a strand of one point has no segment.
        assert_eq!(m.positions, [a.points, b.points].concat());
        assert_eq!(m.indices, vec![0, 1, 1, 2, 3, 4]);
        assert_eq!(
            m.uvs.iter().map(|u| u[1]).collect::<Vec<_>>(),
            vec![0.0, 0.5, 1.0, 0.0, 1.0]
        );
        assert!(m.materials[0].lines && m.materials[0].tint.is_none());
        let glb = crate::gltf::glb(&m, "hair");
        let json_len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
        let json = std::str::from_utf8(&glb[20..20 + json_len]).unwrap();
        assert!(json.contains("\"mode\":1"), "{json}");
    }

    #[test]
    fn grown_strands_blend_their_triangles_guides_within_their_length() {
        // Three straight guides of five points 1 cm apart, rising in z from a
        // right triangle's corners; guide lengths 4 cm, varied down to half.
        let corners = [[0.0, 0.0], [0.1, 0.0], [0.0, 0.1]];
        let rest: Vec<[f32; 3]> = corners
            .iter()
            .flat_map(|&[x, y]| (0..5).map(move |k| [x, y, 0.01 * k as f32]))
            .collect();
        let strands = rest
            .chunks(5)
            .map(|c| Strand { points: c.to_vec(), ..Default::default() })
            .collect();
        // Low f16: 1.0 (all variation), high: 0.5 (down to half).
        let g = Groom {
            strands,
            triangles: vec![[0, 1, 2]],
            rest,
            per_guide: 5,
            density: vec![255],
            lengths: vec![0.04; 3],
            variation: 0x3800_3c00,
            seed: 3,
            ..Default::default()
        };
        let grown = grow(&g, 1.0);
        // Every slot finds the only triangle, which is as dense as can be.
        assert_eq!(grown.len(), 255);
        for s in &grown {
            let [x, y, z] = s.points[0];
            assert!(x >= -1e-6 && y >= -1e-6 && x + y <= 0.1 + 1e-6 && z.abs() < 1e-6);
            // Straight up from the root, no longer than the length drawn.
            let tip = *s.points.last().unwrap();
            assert!((tip[0] - x).abs() < 1e-6 && (tip[1] - y).abs() < 1e-6);
            assert!(tip[2] >= 0.02 - 1e-3 && tip[2] <= 0.04 + 1e-6, "{tip:?}");
        }
        // Lengths do vary, and the same groom grows the same hair.
        assert!(grown.iter().any(|s| s.points.last().unwrap()[2] < 0.035));
        assert_eq!(
            grow(&g, 1.0)
                .iter()
                .map(|s| s.points.clone())
                .collect::<Vec<_>>(),
            grown.iter().map(|s| s.points.clone()).collect::<Vec<_>>()
        );
        // A triangle no strand may grow in grows nothing.
        assert!(
            grow(
                &Groom {
                    density: vec![0],
                    ..g.clone()
                },
                1.0
            )
            .is_empty()
        );
    }

    #[test]
    fn clumps_gather_where_the_groom_kind_says() {
        let corners = [[0.0f32, 0.0], [0.1, 0.0], [0.0, 0.1]];
        let rest: Vec<[f32; 3]> = corners
            .iter()
            .flat_map(|&[x, y]| (0..5).map(move |k| [x, y, 0.01 * k as f32]))
            .collect();
        let strands = rest.chunks(5).map(|c| Strand { points: c.to_vec(), ..Default::default() }).collect();
        // Clumped only (second byte), clumps of 2 mm (the table spans a
        // square, so up to √2 of that off), no profile: strands
        // stay off their middle all the way.
        let g = Groom {
            strands,
            triangles: vec![[0, 1, 2]],
            rest,
            per_guide: 5,
            density: vec![0x0200_1000],
            lengths: vec![0.04; 3],
            guide_info: vec![0x0000_0208, 0x0000_0200, 0x0000_0200],
            ..Default::default()
        };
        let near = |s: &Strand, p: [f32; 2], r: f32| {
            let [x, y, _] = s.points[0];
            ((x - p[0]).powi(2) + (y - p[1]).powi(2)).sqrt() <= r + 1e-5
        };
        // One clump in the triangle's middle, as wide as the density's last byte.
        let middle = Groom { kind: 2, ..g.clone() };
        assert_eq!(middle.expected(), 16);
        let grown = grow(&middle, 1.0);
        assert!(!grown.is_empty());
        for s in &grown { assert!(near(s, [0.1 / 3.0, 0.1 / 3.0], 0.002 * std::f32::consts::SQRT_2), "{:?}", s.points[0]); }
        // Around the guides, as likely as their first byte: only the first.
        let guided = Groom { kind: 1, ..g.clone() };
        assert_eq!(guided.expected(), 8);
        let grown = grow(&guided, 1.0);
        assert!(!grown.is_empty());
        assert!(grown.iter().all(|s| near(s, [0.0, 0.0], 0.002 * std::f32::consts::SQRT_2)));
    }
}
