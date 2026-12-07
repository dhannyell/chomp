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
use std::collections::HashMap;

const VIRTUAL: u64 = 0x5000_0000;

/// One guide strand: its points from root to tip.
#[derive(Debug, Clone)]
pub struct Strand {
    pub points: Vec<[f32; 3]>,
}

#[derive(Debug, Clone, Default)]
pub struct Groom {
    pub strands: Vec<Strand>,
    /// Triangles of three guides, by their roots, that hair is grown in.
    pub triangles: Vec<[u16; 3]>,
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
    let mut length = 0.0f32;
    for s in data.chunks_exact(points * 8) {
        let mut pts: Vec<[f32; 3]> = Vec::with_capacity(points);
        for p in s.chunks_exact(8) {
            let v = [0, 2, 4].map(|k| f16(u16::from_le_bytes([p[k], p[k + 1]])));
            if !v.iter().all(|x| x.is_finite() && x.abs() < 4.0) {
                return None;
            }
            // Points past the tip repeat it.
            if pts.last() != Some(&v) {
                pts.push(v);
            }
        }
        length += pts.windows(2).map(|w| dist(w[0], w[1])).sum::<f32>();
        strands.push(Strand { points: pts });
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
    let triangles = if triangles.iter().flatten().all(|&g| (g as usize) < guides) { triangles } else { Vec::new() };
    Some(Groom { strands, triangles })
}

impl Groom {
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
        let read = crate::read_stored(&file, i.offset, i.stored);
        count.add(i.stored);
        let Some(b) = read.ok().and_then(|raw| crate::decode(&raw, i.size).ok()) else { continue };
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

/// A small, stable pseudo-random number in [0, 1) from two integers.
fn noise(a: u32, b: u32) -> f32 {
    let mut x = a.wrapping_mul(0x9e37_79b9) ^ b.wrapping_mul(0x85eb_ca6b);
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    (x >> 8) as f32 / (1u32 << 24) as f32
}

/// The full hair: about `total` strands of `segments` segments, the guides
/// among them. Each grown strand blends three guides at random weights,
/// point by point: those of a root triangle, as many in each as its area
/// gives; without triangles, a guide and its two nearest.
pub fn grow(groom: &Groom, total: usize, segments: usize) -> Vec<Strand> {
    // No more segments than the groom's longest strand has: brows stay short.
    let segments = segments.min(groom.strands.iter().map(|g| g.points.len().saturating_sub(1)).max().unwrap_or(0));
    let s: Vec<Strand> = groom.strands.iter().map(|g| g.even(segments)).collect();
    if s.len() < 3 || total <= s.len() {
        return s;
    }
    let blend = |abc: [&Strand; 3], seed: u32, k: u32| {
        let r1 = noise(seed, 2 * k).sqrt();
        let r2 = noise(seed, 2 * k + 1);
        let w = [1.0 - r1, (1.0 - r2) * r1, r2 * r1];
        let n = abc.iter().map(|g| g.points.len()).min().unwrap_or(0);
        Strand { points: (0..n).map(|p| [0, 1, 2].map(|c| (0..3).map(|g| w[g] * abc[g].points[p][c]).sum())).collect() }
    };
    let mut out = s.clone();
    let extra = total - s.len();
    if !groom.triangles.is_empty() {
        let area = |t: &[u16; 3]| {
            let [a, b, c] = t.map(|g| s[g as usize].points[0]);
            let n = cross(sub(b, a), sub(c, a));
            0.5 * (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt()
        };
        let areas: Vec<f32> = groom.triangles.iter().map(area).collect();
        let sum: f32 = areas.iter().sum();
        if sum > 0.0 {
            for (i, (t, a)) in groom.triangles.iter().zip(&areas).enumerate() {
                let want = a / sum * extra as f32;
                // Whole strands; the fraction left decides one more.
                let n = want as u32 + u32::from(noise(i as u32, 0xffff) < want.fract());
                for k in 0..n {
                    out.push(blend(t.map(|g| &s[g as usize]), i as u32, k));
                }
            }
            return out;
        }
    }
    let per_guide = extra / s.len();
    for (i, g) in s.iter().enumerate() {
        // The two nearest roots.
        let mut near = [(f32::MAX, 0usize); 2];
        for (j, o) in s.iter().enumerate().filter(|(j, _)| *j != i) {
            let d = dist(g.points[0], o.points[0]);
            if d < near[1].0 {
                near[1] = (d, j);
                if d < near[0].0 {
                    near.swap(0, 1);
                }
            }
        }
        for k in 0..per_guide as u32 {
            out.push(blend([g, &s[near[0].1], &s[near[1].1]], i as u32, k));
        }
    }
    out
}

impl Strand {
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
        Strand { points }
    }
}

/// A groom's strands, as [`grow`] gives them (its guides first), the middle
/// they grow away from (of a head, an arm) and its root triangles.
pub struct Grown {
    pub strands: Vec<Strand>,
    pub centre: [f32; 3],
    pub triangles: Vec<[u16; 3]>,
}

/// Strands as flat ribbons `width` wide, each lying across the direction
/// away from its group's centre, facing out. Root triangles (`g.triangles`)
/// are the invisible guide-interpolation mesh and are used only to orient
/// guide strand normals, never emitted as solid geometry. One material with
/// the colour `tint`.
pub fn ribbons(groups: &[Grown], width: f32, tint: [u8; 3]) -> mesh::Mesh {
    let mut m = mesh::Mesh::default();
    let mut strand_id = 0u32;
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
        for (si, s) in g.strands.iter().enumerate() {
            let n = s.points.len();
            if n < 2 {
                continue;
            }
            strand_id = strand_id.wrapping_add(1);
            // Deterministic per-strand melanin hue & brightness variation so packed
            // strands separate visually into natural fibers instead of a flat sheet.
            let h1 = strand_id.wrapping_mul(0x9e37_79b9);
            let h2 = strand_id.wrapping_mul(0x85eb_ca6b);
            let lum = 0.72 + ((h1 >> 24) as f32 / 255.0) * 0.52;
            let warm = ((h2 >> 24) as f32 / 255.0 - 0.5) * 0.14;
            let sr = ((lum + warm) * 212.0).round().clamp(125.0, 255.0) as u8;
            let sg = (lum * 208.0).round().clamp(120.0, 255.0) as u8;
            let sb = ((lum - warm * 0.8) * 204.0).round().clamp(115.0, 255.0) as u8;
            let guide_n = root_normals.get(si).copied().and_then(|acc| {
                let len = (acc[0] * acc[0] + acc[1] * acc[1] + acc[2] * acc[2]).sqrt();
                (len > 1e-9).then(|| acc.map(|x| x / len))
            });
            let first = m.positions.len() as u32;
            for p in 0..n {
                let here = s.points[p];
                let along = sub(s.points[(p + 1).min(n - 1)], s.points[p.saturating_sub(1)]);
                let out = guide_n.unwrap_or_else(|| normalize(sub(here, g.centre)));
                let side = normalize(cross(along, out));
                let v = p as f32 / (n - 1) as f32;
                // Root-to-tip ambient occlusion baked into alpha (darker near scalp roots).
                let ao = (115.0 + 140.0 * v.sqrt()).round().clamp(115.0, 255.0) as u8;
                // Thinner toward the tip.
                let half = width * 0.5 * (1.0 - 0.7 * v);
                for sign in [-1.0, 1.0] {
                    m.positions.push([0, 1, 2].map(|c| here[c] + lift * out[c] + sign * half * side[c]));
                    // Cylindrical cross-section normal rounding so each ribbon shades like a round fiber.
                    let cyl_n = normalize([0, 1, 2].map(|c| out[c] + sign * 0.42 * side[c]));
                    m.normals.push(cyl_n);
                    m.uvs.push([(sign + 1.0) * 0.5, v]);
                    m.world_tints.push([sr, sg, sb, ao]);
                }
            }
            for p in 0..n as u32 - 1 {
                let a = first + 2 * p;
                // Wound to face out.
                m.indices.extend_from_slice(&[a, a + 1, a + 2, a + 1, a + 3, a + 2]);
            }
        }
    }
    let count = m.positions.len();
    m.uv_sets = [m.uvs.clone(), vec![[0.0; 2]; count], vec![[0.0; 2]; count], vec![[0.0; 2]; count]];
    m.joints = vec![[0; 8]; count];
    m.weights = vec![[0; 8]; count];
    m.regions = vec![0; count];
    m.parts = vec![mesh::Part { start: 0, count: m.indices.len() as u32, shader: 0, bones: 0 }];
    m.materials = vec![mesh::Material { tint: Some(tint), double_sided: true, ..Default::default() }];
    m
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
        let m = ribbons(&[Grown { strands: g.strands.clone(), centre: [0.0, 1.0, 0.0], triangles: Vec::new() }], 0.01, [1, 2, 3]);
        assert_eq!(m.positions.len(), 10);
        assert_eq!(m.indices.len(), 18);
        // A ribbon faces away from the centre.
        let [a, b, c] = [0, 1, 2].map(|k| m.positions[m.indices[k] as usize]);
        let n = cross(sub(b, a), sub(c, a));
        assert!(n[1] < 0.0);
        assert_eq!(g.triangles, vec![[0, 1, 1]]);
        let long = Strand { points: (0..9).map(|k| [0.0, 0.0, k as f32]).collect() };
        assert_eq!(long.even(4).points, (0..5).map(|k| [0.0, 0.0, 2.0 * k as f32]).collect::<Vec<_>>());
    }

    #[test]
    fn root_area_sums_root_triangles() {
        let root = |x: f32, y: f32| Strand { points: vec![[x, y, 0.0], [x, y, 0.01]] };
        let square = Groom { strands: vec![root(0.0, 0.0), root(2.0, 0.0), root(2.0, 2.0), root(0.0, 2.0)], triangles: vec![[0, 1, 2], [0, 2, 3]] };
        assert!((square.root_area() - 4.0).abs() < 1e-6);
        // A guide number past the strands adds nothing.
        let broken = Groom { triangles: vec![[0, 1, 9]], ..square.clone() };
        assert_eq!(broken.root_area(), 0.0);
        assert_eq!(Groom::default().root_area(), 0.0);
    }
}
