//! Bounding volume hierarchies (resource BVH v6) built over a drawable's
//! triangles. A BVH entry has the same 64-bit path hash as its model.
//!
//! The decoded resource is the entry's `size` bytes of structures followed by
//! the physical block. In that block the header is at +0x100: +0x0c u32 the
//! leaf count, +0x10 the root's box (f32 min[3], max[3]), +0x28 u32 where the
//! box nodes start, +0x30 u32 the root's id, +0x34 u32 where the leaf slots
//! start (the three offsets are from the header). A node id is its offset from
//! the header divided by 8, with the node's type in the low 3 bits: 4 and 5
//! are box nodes (64 and 128 bytes), 0 to 3 leaves (64 bytes).
//!
//! The tree's shape is in a table ending at the block's u32 at +0x20: its last
//! u32 is the number of levels n, preceded by n pairs of section ends, bottom
//! level first, 128-byte nodes then 64-byte ones. A section holds, per batch
//! of 64 parents (at the batch's first parent), one count word per parent
//! (count in the top byte) and then the child ids in order.
//!
//! Each batch of 2048 leaf slots holds, at its first slot, one array per field
//! with an entry per leaf: geometry (u24), flags (u8, bit 7: two triangles),
//! first triangle (u24), second triangle (u24, ff.. when none).
//!
//! The inner boxes' coordinates are not stored, so they are computed here from
//! the model's triangles.

use std::collections::HashMap;

const HEADER: usize = 0x100;
const SLOT: usize = 64;
const BATCH: usize = 2048;

/// An axis-aligned box: minimum and maximum corners.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl Aabb {
    const EMPTY: Self = Self { min: [f32::MAX; 3], max: [f32::MIN; 3] };

    fn add(&mut self, p: [f32; 3]) {
        for k in 0..3 {
            self.min[k] = self.min[k].min(p[k]);
            self.max[k] = self.max[k].max(p[k]);
        }
    }

    fn union(&mut self, o: &Self) {
        self.add(o.min);
        self.add(o.max);
    }

    /// The 12 edges, as pairs of points.
    pub fn edges(&self, out: &mut Vec<[f32; 3]>) {
        let corner = |i: usize| std::array::from_fn(|k| if i >> k & 1 == 1 { self.max[k] } else { self.min[k] });
        for i in 0..8 {
            for k in 0..3 {
                if i >> k & 1 == 0 {
                    out.push(corner(i));
                    out.push(corner(i | 1 << k));
                }
            }
        }
    }

    /// The largest corner difference, relative to this box's largest side.
    fn miss(&self, o: &Self) -> f32 {
        let size = (0..3).map(|k| self.max[k] - self.min[k]).fold(0.01f32, f32::max);
        (0..3).map(|k| (self.min[k] - o.min[k]).abs().max((self.max[k] - o.max[k]).abs())).fold(0.0f32, f32::max) / size
    }
}

#[derive(Debug, Clone, Copy)]
struct Leaf {
    geometry: u32,
    triangles: [u32; 2],
    two: bool,
}

#[derive(Debug)]
pub struct Bvh {
    leaves: Vec<Leaf>,
    /// Box nodes bottom up: (offset from the header, child ids).
    nodes: Vec<(usize, Vec<u32>)>,
    root: u32,
    leaf_start: usize,
    stored: Aabb,
    /// The 3x4 matrix some resources place the model with.
    matrix: Option<[f32; 12]>,
}

fn word(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).ok_or_else(|| "BVH: data ends early".to_string())
}

/// Reads a decoded BVH v6; `size` is the entry's size.
pub fn parse(b: &[u8], size: usize) -> Result<Bvh, String> {
    let d = b.get(size..).ok_or("BVH: no data block")?;
    if word(d, HEADER)? != 0x8102_0006 {
        return Err("BVH: unknown layout".into());
    }
    let u = |o: usize| word(d, o).map(|v| v as usize);
    let count = u(HEADER + 0x0c)?;
    let boxes = u(HEADER + 0x28)?;
    let root = word(d, HEADER + 0x30)?;
    let leaf_start = u(HEADER + 0x34)?;
    let corner = |at: usize| -> Result<[f32; 3], String> { Ok([f32::from_bits(word(d, at)?), f32::from_bits(word(d, at + 4)?), f32::from_bits(word(d, at + 8)?)]) };
    let stored = Aabb { min: corner(HEADER + 0x10)?, max: corner(HEADER + 0x1c)? };
    if count == 0 || count > (d.len() / SLOT) {
        return Err("BVH: bad leaf count".into());
    }

    let end = u(0x20)?;
    let levels = u(end.checked_sub(4).ok_or("BVH: bad tree table")?)?;
    if !(1..64).contains(&levels) {
        return Err("BVH: bad level count".into());
    }
    let table = end.checked_sub(4 + 8 * levels).ok_or("BVH: bad tree table")?;
    let mut nodes = Vec::new();
    let mut previous = 0;
    for level in 0..levels {
        let ends = [u(table + 8 * level)?, u(table + 8 * level + 4)?];
        for (to, stride) in ends.into_iter().zip([128, 64]) {
            let from = std::mem::replace(&mut previous, to);
            let base = HEADER + boxes;
            if to < from || (to - from) % stride != 0 || base + to > d.len() {
                return Err("BVH: bad tree section".into());
            }
            let total = (to - from) / stride;
            for first in (0..total).step_by(64) {
                let k = 64.min(total - first);
                let mut at = base + from + first * stride;
                let counts = (0..k).map(|i| u(at + 4 * i).map(|w| w >> 24)).collect::<Result<Vec<_>, _>>()?;
                at += 4 * k;
                for (j, c) in counts.into_iter().enumerate() {
                    if !(1..=4).contains(&c) {
                        return Err("BVH: bad child count".into());
                    }
                    let kids = (0..c).map(|i| word(d, at + 4 * i)).collect::<Result<Vec<_>, _>>()?;
                    at += 4 * c;
                    nodes.push((boxes + from + (first + j) * stride, kids));
                }
            }
        }
    }

    let mut leaves = Vec::with_capacity(count);
    for batch in (0..count).step_by(BATCH) {
        let k = BATCH.min(count - batch);
        let at = HEADER + leaf_start + batch * SLOT;
        let fields = d.get(at..at + 11 * k).ok_or("BVH: leaf lists end early")?;
        let u24 = |o: usize| u32::from(fields[o]) | u32::from(fields[o + 1]) << 8 | u32::from(fields[o + 2]) << 16;
        for i in 0..k {
            let second = u24(7 * k + 3 * i);
            let two = second != 0xff_ffff;
            if two != (fields[3 * k + i] & 0x80 != 0) {
                return Err("BVH: bad leaf list".into());
            }
            leaves.push(Leaf { geometry: u24(3 * i), triangles: [u24(4 * k + 3 * i), second], two });
        }
    }

    let matrix = (size >= 0x80).then(|| std::array::from_fn(|k| word(b, 0x50 + 4 * k).map_or(0.0, f32::from_bits)));
    Ok(Bvh { leaves, nodes, root, leaf_start, stored, matrix })
}

/// A tree node laid over a model: its box and how far below the root it is.
#[derive(Debug, Clone, Copy)]
struct Placed {
    bounds: Aabb,
    depth: u16,
    leaf: bool,
}

/// A BVH matched to its model's triangles.
#[derive(Debug)]
pub struct Fit {
    placed: Vec<Placed>,
    pub depth: usize,
    pub leaves: usize,
    pub triangles: usize,
    /// Whether the root's computed box agrees (within 1%) with the stored one.
    pub root_matches: bool,
}

impl Fit {
    /// The boxes cutting the tree at `depth` (0 is the root): the nodes at
    /// that depth and the leaves above it.
    pub fn cut(&self, depth: usize) -> impl Iterator<Item = Aabb> + '_ {
        self.placed.iter().filter(move |p| usize::from(p.depth) == depth || (p.leaf && usize::from(p.depth) < depth)).map(|p| p.bounds)
    }
}

impl Bvh {
    /// Lays the tree over a model given as its positions, triangle indices and
    /// geometries ((first index, index count), in the resource's order).
    pub fn fit(&self, positions: &[[f32; 3]], indices: &[u32], parts: &[(u32, u32)]) -> Result<Fit, String> {
        let triangle = |part: usize, t: u32| -> Option<[u32; 3]> {
            let (start, count) = parts[part];
            let at = (start as usize).checked_add(t as usize * 3)?;
            if (t as usize * 3 + 3) > count as usize {
                return None;
            }
            indices.get(at..at + 3)?.try_into().ok()
        };

        // Leaf geometry numbers leave some parts out: each one is the next
        // part with the right triangle count whose paired triangles touch.
        let mut used: HashMap<u32, Vec<&Leaf>> = HashMap::new();
        for leaf in &self.leaves {
            used.entry(leaf.geometry).or_default().push(leaf);
        }
        let mut order: Vec<u32> = used.keys().copied().collect();
        order.sort_unstable();
        let mut chosen = HashMap::new();
        let mut next = 0;
        for g in order {
            let leaves = &used[&g];
            let size = 1 + leaves.iter().map(|l| if l.two { l.triangles[0].max(l.triangles[1]) } else { l.triangles[0] }).max().unwrap_or(0);
            let fits = |part: usize| {
                if parts[part].1 / 3 != size {
                    return false;
                }
                let (mut pairs, mut touching) = (0usize, 0usize);
                for l in leaves.iter().filter(|l| l.two) {
                    pairs += 1;
                    if let (Some(a), Some(b)) = (triangle(part, l.triangles[0]), triangle(part, l.triangles[1])) {
                        // By position: a seam splits vertices.
                        let shared = a.iter().filter(|&&i| b.iter().any(|&j| positions.get(i as usize) == positions.get(j as usize))).count();
                        touching += usize::from(shared >= 2);
                    }
                }
                touching * 5 >= pairs * 4
            };
            let part = (next..parts.len()).find(|&p| fits(p)).ok_or("BVH: its triangles do not match the model's")?;
            chosen.insert(g, part);
            next = part + 1;
        }

        let mut triangles = 0;
        let mut leaf_boxes = Vec::with_capacity(self.leaves.len());
        for l in &self.leaves {
            let mut bounds = Aabb::EMPTY;
            for &t in &l.triangles[..if l.two { 2 } else { 1 }] {
                let corners = triangle(chosen[&l.geometry], t).ok_or("BVH: its triangles do not match the model's")?;
                for i in corners {
                    bounds.add(*positions.get(i as usize).ok_or("BVH: its triangles do not match the model's")?);
                }
                triangles += 1;
            }
            leaf_boxes.push(bounds);
        }

        // Bottom up for the boxes; children come before their parents.
        let offset = |id: u32| (id & !7) as usize * 8;
        let slot = |id: u32| offset(id).checked_sub(self.leaf_start).map(|o| o / SLOT).filter(|&s| s < leaf_boxes.len());
        let mut boxes: HashMap<usize, (Aabb, usize)> = HashMap::with_capacity(self.nodes.len());
        for (n, (at, kids)) in self.nodes.iter().enumerate() {
            let mut bounds = Aabb::EMPTY;
            for &id in kids {
                let child = if id & 7 < 4 { slot(id).map(|s| leaf_boxes[s]) } else { boxes.get(&offset(id)).map(|b| b.0) };
                bounds.union(&child.ok_or("BVH: broken tree")?);
            }
            boxes.insert(*at, (bounds, n));
        }

        // Top down for the depths.
        let root = boxes.get(&offset(self.root)).ok_or("BVH: broken tree")?;
        let mut placed = Vec::with_capacity(self.nodes.len() + leaf_boxes.len());
        let mut stack = vec![(root.1, 0u16)];
        placed.push(Placed { bounds: root.0, depth: 0, leaf: false });
        let mut deepest = 0;
        while let Some((n, depth)) = stack.pop() {
            for &id in &self.nodes[n].1 {
                let depth = depth + 1;
                deepest = deepest.max(depth);
                if placed.len() > self.nodes.len() + leaf_boxes.len() {
                    return Err("BVH: broken tree".into());
                }
                if id & 7 < 4 {
                    let s = slot(id).ok_or("BVH: broken tree")?;
                    placed.push(Placed { bounds: leaf_boxes[s], depth, leaf: true });
                } else {
                    let &(bounds, child) = boxes.get(&offset(id)).ok_or("BVH: broken tree")?;
                    // A child sits below its parent, so this cannot cycle.
                    if child >= n {
                        return Err("BVH: broken tree".into());
                    }
                    placed.push(Placed { bounds, depth, leaf: false });
                    stack.push((child, depth));
                }
            }
        }

        let mut root_matches = root.0.miss(&self.stored) < 0.01;
        if !root_matches && let Some(m) = self.matrix {
            let mut moved = Aabb::EMPTY;
            for l in &self.leaves {
                for &t in &l.triangles[..if l.two { 2 } else { 1 }] {
                    for i in triangle(chosen[&l.geometry], t).into_iter().flatten() {
                        let q = positions[i as usize];
                        moved.add(std::array::from_fn(|r| (0..3).map(|c| m[r * 4 + c] * q[c]).sum()));
                    }
                }
            }
            root_matches = moved.miss(&self.stored) < 0.01;
        }

        Ok(Fit { placed, depth: usize::from(deepest), leaves: leaf_boxes.len(), triangles, root_matches })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two leaves under one box node, over a part the BVH leaves out and one
    /// it takes.
    fn sample() -> (Vec<u8>, usize) {
        let mut d = vec![0u8; 0x400];
        let put = |d: &mut Vec<u8>, at: usize, v: u32| d[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put(&mut d, HEADER, 0x8102_0006);
        put(&mut d, HEADER + 0x0c, 2);
        for (k, v) in [0.0f32, 0.0, 0.0, 2.0, 1.0, 0.0].into_iter().enumerate() {
            put(&mut d, HEADER + 0x10 + 4 * k, v.to_bits());
        }
        let (boxes, leaves) = (0x80usize, 0x100usize);
        put(&mut d, HEADER + 0x28, boxes as u32);
        put(&mut d, HEADER + 0x30, (boxes / 8) as u32 | 5);
        put(&mut d, HEADER + 0x34, leaves as u32);
        // One level: a 128-byte section with the root, no 64-byte ones.
        put(&mut d, 0x20, 0x40);
        for (k, v) in [128u32, 128, 1].into_iter().enumerate() {
            put(&mut d, 0x34 + 4 * k, v);
        }
        put(&mut d, HEADER + boxes, 2 << 24);
        put(&mut d, HEADER + boxes + 4, (leaves / 8) as u32);
        put(&mut d, HEADER + boxes + 8, ((leaves + SLOT) / 8) as u32);
        // Geometry 0 for both, one triangle each.
        let at = HEADER + leaves;
        d[at + 8..at + 11].copy_from_slice(&[0, 0, 0]);
        d[at + 11..at + 14].copy_from_slice(&[1, 0, 0]);
        d[at + 14..at + 20].copy_from_slice(&[0xff; 6]);
        let mut b = vec![0u8; 16];
        b.extend(d);
        (b, 16)
    }

    #[test]
    fn reads_and_fits() {
        let (b, size) = sample();
        let bvh = parse(&b, size).unwrap();
        let positions = [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [2., 0., 0.], [2., 1., 0.]];
        let indices = [0, 1, 2, 0, 1, 2, 1, 3, 4];
        let fit = bvh.fit(&positions, &indices, &[(0, 3), (3, 6)]).unwrap();
        assert_eq!((fit.depth, fit.leaves, fit.triangles, fit.root_matches), (1, 2, 2, true));
        assert_eq!(fit.cut(0).collect::<Vec<_>>(), [Aabb { min: [0.; 3], max: [2., 1., 0.] }]);
        assert_eq!(fit.cut(1).count(), 2);
        assert!(bvh.fit(&positions, &indices, &[(0, 3)]).is_err());
    }

    #[test]
    fn box_has_twelve_edges() {
        let mut v = Vec::new();
        Aabb { min: [0.; 3], max: [1.; 3] }.edges(&mut v);
        assert_eq!(v.len(), 24);
    }

    #[test]
    fn short_data_is_an_error() {
        let (b, size) = sample();
        for n in [0, size, size + 0x100, size + 0x140, size + 0x200] {
            assert!(parse(&b[..n], size).is_err());
        }
    }
}
