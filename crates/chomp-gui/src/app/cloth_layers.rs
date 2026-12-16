//! Clothes over clothes. Loose garments are simulated in the game and so
//! hang over what is under them; as stored, what is under may come through
//! in spots. The preview does not simulate: it holds such spots in, just
//! under the garment over them. What is exported is never touched.

use glam::Vec3;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};

/// How near two garments are to be one over the other.
const REACH: f32 = 0.02;
/// How far under the outer one the inner is held.
const GAP: f32 = 0.002;
/// What is no farther out than this is never worn over it.
const SHALLOW: f32 = 0.006;

/// Where a vertex is to a garment worn over it.
#[derive(Clone, Copy, PartialEq)]
enum Side {
    /// Nothing over it, or only an edge: it may well show.
    Clear,
    /// Under it, or come through it: where to hold it.
    Under(Option<Vec3>),
    Through(Vec3),
}

/// Vertices at one place as one: geometries and texture seams split them.
fn welded(positions: &[[f32; 3]]) -> Vec<u32> {
    let mut first: HashMap<[i32; 3], u32> = HashMap::new();
    positions.iter().enumerate().map(|(k, p)| *first.entry(p.map(|v| (v * 20_000.).round() as i32)).or_insert(k as u32)).collect()
}

/// The outer garment's triangles by cells of `REACH`.
struct Sheet {
    corners: Vec<[Vec3; 3]>,
    facing: Vec<Vec3>,
    /// Which sides (0-1, 1-2, 2-0) are its edges.
    edges: Vec<[bool; 3]>,
    cells: HashMap<[i32; 3], Vec<u32>>,
    low: Vec3,
    high: Vec3,
}

fn cell(p: Vec3) -> [i32; 3] {
    (p / REACH).floor().as_ivec3().to_array()
}

impl Sheet {
    fn new(positions: &[[f32; 3]], normals: &[[f32; 3]], indices: &[u32]) -> Sheet {
        let weld = welded(positions);
        let mut sides: HashMap<(u32, u32), u32> = HashMap::new();
        let side = |a: u32, b: u32| (a.min(b), a.max(b));
        let triangles: Vec<[u32; 3]> = indices.chunks_exact(3).map(|t| [t[0], t[1], t[2]]).filter(|t| t.iter().all(|&v| (v as usize) < positions.len())).collect();
        for t in &triangles {
            let w = t.map(|v| weld[v as usize]);
            for k in 0..3 {
                *sides.entry(side(w[k], w[(k + 1) % 3])).or_default() += 1;
            }
        }
        let mut sheet = Sheet { corners: vec![], facing: vec![], edges: vec![], cells: HashMap::new(), low: Vec3::INFINITY, high: Vec3::NEG_INFINITY };
        for t in &triangles {
            let c = t.map(|v| Vec3::from(positions[v as usize]));
            let flat = (c[1] - c[0]).cross(c[2] - c[0]).normalize_or_zero();
            let smooth: Vec3 = t.iter().filter_map(|&v| normals.get(v as usize)).map(|&n| Vec3::from(n)).sum();
            if flat == Vec3::ZERO {
                continue;
            }
            let w = t.map(|v| weld[v as usize]);
            let number = sheet.corners.len() as u32;
            let (low, high) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
            let (a, b) = (cell(low), cell(high));
            for x in a[0]..=b[0] {
                for y in a[1]..=b[1] {
                    for z in a[2]..=b[2] {
                        sheet.cells.entry([x, y, z]).or_default().push(number);
                    }
                }
            }
            (sheet.low, sheet.high) = (sheet.low.min(low), sheet.high.max(high));
            sheet.corners.push(c);
            sheet.facing.push(if flat.dot(smooth) < 0. { -flat } else { flat });
            sheet.edges.push(std::array::from_fn(|k| sides[&side(w[k], w[(k + 1) % 3])] == 1));
        }
        sheet
    }

    /// The side of it `p`, facing `n`, is on.
    fn side(&self, p: Vec3, n: Vec3) -> Side {
        let Some((t, q)) = self.under(p, n) else { return Side::Clear };
        let up = (p - q).dot(self.facing[t]);
        let held = q - self.facing[t] * GAP;
        if up > 0. { Side::Through(held) } else { Side::Under((up > -GAP).then_some(held)) }
    }

    /// What takes `p`, sunk in it, out to just over it.
    fn out(&self, p: Vec3, n: Vec3) -> Option<Vec3> {
        let (t, q) = self.under(p, n)?;
        let up = (p - q).dot(self.facing[t]);
        (up < 0.).then(|| self.facing[t] * (GAP * 0.5 - up))
    }

    /// The triangle facing about as `n` nearest `p`, and where on it.
    fn under(&self, p: Vec3, n: Vec3) -> Option<(usize, Vec3)> {
        if (p + REACH).cmplt(self.low).any() || (p - REACH).cmpgt(self.high).any() {
            return None;
        }
        let c = cell(p);
        let mut best = (REACH, None);
        for x in -1..=1 {
            for y in -1..=1 {
                for z in -1..=1 {
                    for &t in self.cells.get(&[c[0] + x, c[1] + y, c[2] + z]).into_iter().flatten() {
                        let t = t as usize;
                        // Its lining, and its far side, face another way.
                        if self.facing[t].dot(n) < 0.3 {
                            continue;
                        }
                        let (q, weights) = nearest(p, self.corners[t]);
                        // Past its edge; another panel may lap over there.
                        if (0..3).any(|k| self.edges[t][k] && weights[(k + 2) % 3] < 1e-4) {
                            continue;
                        }
                        let far = p.distance(q);
                        if far < best.0 {
                            best = (far, Some((t, q)));
                        }
                    }
                }
            }
        }
        best.1
    }
}

/// The point of a triangle nearest `p`, and its share of each corner.
fn nearest(p: Vec3, [a, b, c]: [Vec3; 3]) -> (Vec3, [f32; 3]) {
    let (ab, ac, ap) = (b - a, c - a, p - a);
    let (d1, d2) = (ab.dot(ap), ac.dot(ap));
    if d1 <= 0. && d2 <= 0. {
        return (a, [1., 0., 0.]);
    }
    let bp = p - b;
    let (d3, d4) = (ab.dot(bp), ac.dot(bp));
    if d3 >= 0. && d4 <= d3 {
        return (b, [0., 1., 0.]);
    }
    let cp = p - c;
    let (d5, d6) = (ab.dot(cp), ac.dot(cp));
    if d6 >= 0. && d5 <= d6 {
        return (c, [0., 0., 1.]);
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0. && d1 >= 0. && d3 <= 0. {
        let v = d1 / (d1 - d3);
        return (a + ab * v, [1. - v, v, 0.]);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0. && d2 >= 0. && d6 <= 0. {
        let w = d2 / (d2 - d6);
        return (a + ac * w, [1. - w, 0., w]);
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0. && d4 - d3 >= 0. && d5 - d6 >= 0. {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return (b + (c - b) * w, [0., 1. - w, w]);
    }
    let sum = va + vb + vc;
    let (v, w) = (vb / sum, vc / sum);
    (a + ab * v + ac * w, [1. - v - w, v, w])
}

/// Holds the spots of `inner` that come through `outer` in. A spot is
/// closed in by parts of it that are under: what comes out over an edge of
/// `outer` (a collar, a cuff), or lies on it whole, is worn so, but for
/// what barely does, least at the edge.
pub fn hold(inner: &mut chomp_vfs::mesh::Mesh, outer: &chomp_vfs::mesh::Mesh) {
    let sheet = Sheet::new(&outer.positions, &outer.normals, &outer.indices);
    if sheet.corners.is_empty() {
        return;
    }
    let weld = welded(&inner.positions);
    let mut used = vec![false; inner.positions.len()];
    for &v in &inner.indices {
        if let Some(&w) = weld.get(v as usize) {
            used[w as usize] = true;
        }
    }
    let sides: Vec<Side> = (0..inner.positions.len()).into_par_iter().map(|k| {
        match inner.normals.get(k) {
            Some(&n) if used[k] => sheet.side(Vec3::from(inner.positions[k]), Vec3::from(n)),
            _ => Side::Clear,
        }
    }).collect();
    if !sides.iter().any(|s| matches!(s, Side::Through(_))) {
        return;
    }
    let mut near: HashMap<u32, Vec<u32>> = HashMap::new();
    for t in inner.indices.chunks_exact(3) {
        let w = [0, 1, 2].map(|k| weld.get(t[k] as usize).copied().unwrap_or(0));
        for k in 0..3 {
            near.entry(w[k]).or_default().extend([w[(k + 1) % 3], w[(k + 2) % 3]]);
        }
    }
    let mut to: HashMap<u32, Vec3> = HashMap::new();
    let mut seen = HashSet::new();
    for (k, side) in sides.iter().enumerate() {
        let k = k as u32;
        if !matches!(side, Side::Through(_)) || !seen.insert(k) {
            continue;
        }
        let (mut spot, mut next, mut closed, mut under) = (vec![k], 0, true, false);
        let mut shows = HashSet::new();
        while let Some(&v) = spot.get(next) {
            next += 1;
            for &w in near.get(&v).into_iter().flatten() {
                match sides[w as usize] {
                    Side::Clear => {
                        closed = false;
                        shows.insert(v);
                    }
                    Side::Under(_) => under = true,
                    Side::Through(_) => {
                        if seen.insert(w) {
                            spot.push(w);
                        }
                    }
                }
            }
        }
        if under {
            to.extend(spot.iter().filter_map(|&v| match sides[v as usize] {
                Side::Through(p) => {
                    let out = p.distance(Vec3::from(inner.positions[v as usize])) - GAP;
                    let shallow = if shows.contains(&v) { SHALLOW * 0.5 } else { SHALLOW };
                    (closed || out < shallow).then_some((v, p))
                }
                _ => None,
            }));
        }
    }
    // What barely clears it would show where the two are cut differently.
    to.extend(sides.iter().enumerate().filter_map(|(k, s)| match s { Side::Under(Some(p)) => Some((k as u32, *p)), _ => None }));
    for (p, w) in inner.positions.iter_mut().zip(&weld) {
        if let Some(held) = to.get(w) {
            *p = held.to_array();
        }
    }
}

/// Lifts what of `over` is sunk in `garment` out to lie on it. What is near
/// a sunk spot is lifted along, less the farther it is, so nothing tears.
pub fn lift(over: &mut chomp_vfs::mesh::Mesh, garment: &chomp_vfs::mesh::Mesh) {
    /// How much less it is lifted per distance from the spot.
    const EASE: f32 = 0.25;
    let sheet = Sheet::new(&garment.positions, &garment.normals, &garment.indices);
    if sheet.corners.is_empty() {
        return;
    }
    let middle = (sheet.low + sheet.high) * 0.5;
    let mut used: Vec<u32> = over.indices.iter().copied().filter(|&v| (v as usize) < over.positions.len()).collect();
    used.sort_unstable();
    used.dedup();
    // The way out is the garment's, whichever way a bead or link faces.
    let sunk: Vec<(Vec3, Vec3)> = used.par_iter().filter_map(|&v| {
        let p = Vec3::from(over.positions[v as usize]);
        sheet.out(p, (p - middle).normalize_or_zero()).map(|by| (p, by))
    }).collect();
    if sunk.is_empty() {
        return;
    }
    over.positions.par_iter_mut().for_each(|at| {
        let p = Vec3::from(*at);
        let by = sunk.iter().map(|(q, by)| {
            let far = by.length();
            *by * ((far - p.distance(*q) * EASE).max(0.) / far)
        }).fold(Vec3::ZERO, |a, b| if b.length_squared() > a.length_squared() { b } else { a });
        *at = (p + by).to_array();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use chomp_vfs::mesh::Mesh;

    /// A square of 11 by 11 vertices a centimetre apart, from `x`, facing up.
    fn square(x: f32, height: impl Fn(usize, usize) -> f32) -> Mesh {
        let mut mesh = Mesh::default();
        for i in 0..11 {
            for j in 0..11 {
                mesh.positions.push([x + i as f32 * 0.01, j as f32 * 0.01, height(i, j)]);
                mesh.normals.push([0., 0., 1.]);
            }
        }
        for i in 0..10u32 {
            for j in 0..10u32 {
                let a = i * 11 + j;
                mesh.indices.extend([a, a + 11, a + 1, a + 1, a + 11, a + 12]);
            }
        }
        mesh
    }

    #[test]
    fn a_spot_that_comes_through_is_held_under() {
        let outer = square(0., |_, _| 0.);
        let mut inner = square(0., |i, j| if i == 5 && j == 5 { 0.006 } else { -0.004 });
        hold(&mut inner, &outer);
        assert!((inner.positions[5 * 11 + 5][2] + GAP).abs() < 1e-5);
        assert_eq!(inner.positions[5 * 11 + 6][2], -0.004);
    }

    #[test]
    fn what_is_sunk_is_lifted_out_whole() {
        // A sheet whose middle is under it, as a chest's is.
        let mut garment = square(0., |_, _| 0.);
        garment.positions.push([0.05, 0.05, -0.3]);
        garment.normals.push([0., 0., 1.]);
        garment.positions.push([0.06, 0.05, -0.3]);
        garment.normals.push([0., 0., 1.]);
        garment.positions.push([0.05, 0.06, -0.3]);
        garment.normals.push([0., 0., 1.]);
        garment.indices.extend([121, 122, 123]);
        let mut over = square(0., |i, _| if i == 5 { -0.006 } else { 0.004 });
        lift(&mut over, &garment);
        assert!(over.positions.iter().all(|p| p[2] > 0.0005));
        // Next to it is taken along; far from it stays.
        assert!(over.positions[6 * 11 + 5][2] > 0.005);
        assert_eq!(over.positions[5][2], 0.004);
    }

    #[test]
    fn what_comes_out_over_an_edge_or_lies_on_it_is_left() {
        let outer = square(0., |_, _| 0.);
        // Goes on past the edge, over it there.
        let mut inner = square(0.05, |i, _| if i > 3 { 0.012 } else { -0.004 });
        let before = inner.positions.clone();
        hold(&mut inner, &outer);
        assert_eq!(inner.positions, before);
        let mut on = square(0., |_, _| 0.004);
        let before = on.positions.clone();
        hold(&mut on, &outer);
        assert_eq!(on.positions, before);
    }
}
