//! What is seen of clothes over clothes, from around. No one way of holding
//! what is worn under a garment in suits every cut of cloth: several are
//! tried, and of each spot what shows least that should not is kept.

use chomp_vfs::mesh::Mesh;
use glam::Vec3;
use rayon::prelude::*;
use std::collections::HashMap;

/// A side of a pixel, and how far under what is seen a garment that should
/// be over it counts.
pub const PIXEL: f32 = 0.003;
const DEEP: f32 = 0.03;
pub const VIEWS: usize = 8;
/// Pixels that moving a spot must save.
const GAIN: i32 = 4;

/// From one side: which way is right on it, and which way it looks.
pub fn view(k: usize) -> (Vec3, Vec3) {
    let turn = k as f32 / VIEWS as f32 * std::f32::consts::TAU;
    (Vec3::new(turn.cos(), turn.sin(), 0.), Vec3::new(-turn.sin(), turn.cos(), 0.))
}

/// Pixels `low..=high`.
#[derive(Clone, Copy)]
pub struct Frame {
    pub low: [i32; 2],
    pub high: [i32; 2],
}

impl Frame {
    /// What holds all of `points`.
    pub fn of(points: impl Iterator<Item = Vec3>, right: Vec3) -> Option<Frame> {
        let mut f: Option<Frame> = None;
        for p in points.filter(|p| p.is_finite()) {
            let p = [(p.dot(right) / PIXEL).floor() as i32, (p.z / PIXEL).floor() as i32];
            let f = f.get_or_insert(Frame { low: p, high: p });
            for k in 0..2 {
                f.low[k] = f.low[k].min(p[k]);
                f.high[k] = f.high[k].max(p[k] + 1);
            }
        }
        // Nothing worn is that large.
        f.filter(|f| (0..2).all(|k| f.high[k] - f.low[k] < 4000))
    }

    fn wide(&self) -> usize {
        (self.high[0] - self.low[0] + 1) as usize
    }

    pub fn size(&self) -> usize {
        self.wide() * (self.high[1] - self.low[1] + 1) as usize
    }
}

/// Calls `hit(pixel, depth, face)` for each pixel of `frame` a face of the
/// garment that looks at the viewer is on.
pub fn raster(positions: &[[f32; 3]], normals: &[[f32; 3]], indices: &[u32], (right, to): (Vec3, Vec3), frame: &Frame, mut hit: impl FnMut(usize, f32, usize)) {
    for (face, t) in indices.chunks_exact(3).enumerate() {
        if t.iter().any(|&v| v as usize >= positions.len().min(normals.len())) {
            continue;
        }
        // Seen from its back, it is the inside of the far side.
        if t.iter().map(|&v| Vec3::from(normals[v as usize])).sum::<Vec3>().dot(to) > -0.3 {
            continue;
        }
        let p = [0, 1, 2].map(|k| Vec3::from(positions[t[k] as usize])).map(|c| [c.dot(right) / PIXEL, c.z / PIXEL, c.dot(to)]);
        let area = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (p[1][1] - p[0][1]);
        if area.abs() < 1e-6 || !area.is_finite() {
            continue;
        }
        let span = |k: usize| (p.iter().map(|p| p[k]).fold(f32::MAX, f32::min).ceil().max(frame.low[k] as f32) as i32, p.iter().map(|p| p[k]).fold(f32::MIN, f32::max).floor().min(frame.high[k] as f32) as i32);
        let ((x0, x1), (y0, y1)) = (span(0), span(1));
        for y in y0..=y1 {
            for x in x0..=x1 {
                let (fx, fy) = (x as f32, y as f32);
                let w = |a: usize, b: usize| ((p[b][0] - p[a][0]) * (fy - p[a][1]) - (fx - p[a][0]) * (p[b][1] - p[a][1])) / area;
                let (a, b, c) = (w(1, 2), w(2, 0), w(0, 1));
                if a >= 0. && b >= 0. && c >= 0. {
                    hit((y - frame.low[1]) as usize * frame.wide() + (x - frame.low[0]) as usize, a * p[0][2] + b * p[1][2] + c * p[2][2], face);
                }
            }
        }
    }
}

/// Which faces got much longer than they were, or turned over.
pub fn torn(before: &[[f32; 3]], after: &[[f32; 3]], indices: &[u32]) -> Vec<bool> {
    indices.chunks_exact(3).map(|t| {
        if t.iter().any(|&v| v as usize >= before.len().min(after.len())) || t.iter().all(|&v| before[v as usize] == after[v as usize]) {
            return false;
        }
        let at = |p: &[[f32; 3]]| [0, 1, 2].map(|k| Vec3::from(p[t[k] as usize]));
        let (a, b) = (at(before), at(after));
        let (u, v) = ((a[1] - a[0]).cross(a[2] - a[0]), (b[1] - b[0]).cross(b[2] - b[0]));
        let pulled = (0..3).any(|k| {
            let (x, y) = (a[k].distance(a[(k + 1) % 3]), b[k].distance(b[(k + 1) % 3]));
            y > x * 1.5 && y - x > 0.004
        });
        pulled || u.normalize_or_zero().dot(v.normalize_or_zero()) < 0.5
    }).collect()
}

/// Whether `inner` is seen over `outer` in a good part (a third) of where the
/// two meet, from around: a holster on a vest is worn so, whatever the vest
/// covers. What only comes through does so in less.
pub fn worn_over(inner: &Mesh, outer: &Mesh) -> bool {
    let [over, under] = (0..VIEWS).into_par_iter().map(|k| {
        let way = view(k);
        let frames = [inner, outer].map(|m| Frame::of(m.positions.iter().map(|&p| Vec3::from(p)), way.0));
        let [Some(a), Some(b)] = frames else { return [0; 2] };
        let frame = Frame { low: [0, 1].map(|k| a.low[k].max(b.low[k])), high: [0, 1].map(|k| a.high[k].min(b.high[k])) };
        if (0..2).any(|k| frame.low[k] > frame.high[k]) {
            return [0; 2];
        }
        let [a, b] = [inner, outer].map(|m| {
            let mut far = vec![f32::MAX; frame.size()];
            raster(&m.positions, &m.normals, &m.indices, way, &frame, |at, d, _| far[at] = far[at].min(d));
            far
        });
        a.iter().zip(&b).filter(|(a, b)| (*a - *b).abs() < DEEP).fold([0u32; 2], |[over, under], (a, b)| if a < b { [over + 1, under] } else { [over, under + 1] })
    }).reduce(|| [0; 2], |a, b| [a[0] + b[0], a[1] + b[1]]);
    over * 2 > under
}

/// Takes `inner` in by as much as it is seen to come through the garments
/// `over` it. Says whether it is.
pub fn press(inner: &mut Mesh, weld: &[u32], over: &[&Mesh]) -> bool {
    let (out, seen): (Vec<HashMap<u32, f32>>, Vec<i32>) = (0..VIEWS).into_par_iter().map(|k| {
        let way = view(k);
        let (mut out, mut seen) = (HashMap::<u32, f32>::new(), 0);
        let Some(frame) = Frame::of(inner.positions.iter().map(|&p| Vec3::from(p)), way.0) else { return (out, 0) };
        let mut far = vec![f32::MAX; frame.size()];
        for m in over {
            raster(&m.positions, &m.normals, &m.indices, way, &frame, |at, d, _| far[at] = far[at].min(d));
        }
        raster(&inner.positions, &inner.normals, &inner.indices, way, &frame, |at, d, face| {
            let by = far[at] - d;
            if by > 0. && by < DEEP {
                seen += 1;
                // Along the cloth's own way out it is that much nearer.
                let t = &inner.indices[face * 3..face * 3 + 3];
                let slant = -t.iter().map(|&v| Vec3::from(inner.normals[v as usize])).sum::<Vec3>().normalize_or_zero().dot(way.1);
                for &v in t {
                    let by = (by + 0.001) * slant;
                    out.entry(weld[v as usize]).and_modify(|o| *o = o.max(by)).or_insert(by);
                }
            }
        });
        (out, seen)
    }).unzip();
    let mut by: HashMap<u32, f32> = HashMap::new();
    for (v, d) in out.into_iter().flatten() {
        by.entry(v).and_modify(|o| *o = o.max(d)).or_insert(d);
    }
    if seen.iter().sum::<i32>() < GAIN {
        return false;
    }
    for (v, p) in inner.positions.iter_mut().enumerate() {
        if let (Some(&by), Some(&n)) = (by.get(&weld[v]), inner.normals.get(weld[v] as usize)) {
            *p = (Vec3::from(*p) - Vec3::from(n) * by).to_array();
        }
    }
    true
}

/// Leaves `inner` as whichever of `tries` (its positions as they are, then
/// other ways of holding it under the garments `over` it) shows least that
/// should not be seen, spot by spot: itself where one of those is over it,
/// cloth pulled out of shape, or what is `under` it where, as it was
/// (`still`), it was itself seen.
pub fn choose(inner: &mut Mesh, still: &[[f32; 3]], tries: &[Vec<[f32; 3]>], weld: &[u32], over: &[&Mesh], under: &[&Mesh]) {
    // A spot: what moves together, in any of the ways.
    let moved: Vec<bool> = (0..inner.positions.len()).map(|v| tries[1..].iter().any(|t| t[v] != tries[0][v])).collect();
    let mut up: Vec<u32> = weld.to_vec();
    fn top(up: &mut [u32], mut v: u32) -> u32 {
        while up[v as usize] != v {
            up[v as usize] = up[up[v as usize] as usize];
            v = up[v as usize];
        }
        v
    }
    let faces = || inner.indices.chunks_exact(3).filter(|t| t.iter().all(|&v| (v as usize) < moved.len()));
    for t in faces() {
        for k in 0..3 {
            let (a, b) = (t[k], t[(k + 1) % 3]);
            if moved[a as usize] && moved[b as usize] {
                let (a, b) = (top(&mut up, a), top(&mut up, b));
                up[a as usize] = b;
            }
        }
    }
    let mut spots: HashMap<u32, usize> = HashMap::new();
    let spot: Vec<Option<usize>> = moved.iter().enumerate().map(|(v, &m)| m.then(|| { let n = spots.len(); *spots.entry(top(&mut up, v as u32)).or_insert(n) })).collect();
    if spots.is_empty() {
        return;
    }
    let of_face: Vec<Option<usize>> = inner.indices.chunks_exact(3).map(|t| t.iter().find_map(|&v| spot.get(v as usize).copied().flatten())).collect();
    let out_of_shape: Vec<Vec<bool>> = tries.iter().map(|t| torn(still, t, &inner.indices)).collect();
    let wrong: Vec<Vec<i32>> = (0..VIEWS).into_par_iter().map(|k| {
        let way = view(k);
        let mut wrong = vec![0i32; spots.len() * tries.len()];
        let around = inner.indices.chunks_exact(3).zip(&of_face).filter(|f| f.1.is_some()).flat_map(|f| f.0).flat_map(|&v| tries.iter().filter_map(move |t| t.get(v as usize).map(|&p| Vec3::from(p))));
        let Some(frame) = Frame::of(around, way.0) else { return wrong };
        let depths = |meshes: &[&Mesh]| {
            // The nearest of each, as several may be over a spot.
            let mut far = vec![f32::MAX; frame.size()];
            for m in meshes {
                raster(&m.positions, &m.normals, &m.indices, way, &frame, |at, d, _| far[at] = far[at].min(d));
            }
            far
        };
        let (over, under) = (depths(over), depths(under));
        let mut first = vec![f32::MAX; frame.size()];
        raster(still, &inner.normals, &inner.indices, way, &frame, |at, d, _| first[at] = first[at].min(d));
        for (n, positions) in tries.iter().enumerate() {
            let mut own = vec![(f32::MAX, 0u32); frame.size()];
            raster(positions, &inner.normals, &inner.indices, way, &frame, |at, d, face| if d < own[at].0 { own[at] = (d, face as u32) });
            for (at, &(d, face)) in own.iter().enumerate() {
                let Some(spot) = (d < f32::MAX).then(|| of_face[face as usize]).flatten() else { continue };
                let (over, under) = (over[at], under[at]);
                let shows = d < over && d < under;
                if (shows && (over - d < DEEP || out_of_shape[n][face as usize])) || (under < d && under < over && first[at] < under) {
                    wrong[spot * tries.len() + n] += 1;
                }
            }
        }
        wrong
    }).collect();
    let best: Vec<usize> = (0..spots.len()).map(|s| {
        let score = |n: usize| wrong.iter().map(|w| w[s * tries.len() + n]).sum::<i32>();
        (1..tries.len()).min_by_key(|&n| score(n)).filter(|&n| score(n) + GAIN <= score(0)).unwrap_or(0)
    }).collect();
    for (v, p) in inner.positions.iter_mut().enumerate() {
        *p = tries[spot[v].map_or(0, |s| best[s])][v];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tube(rows: u32, radius: impl Fn(u32, u32) -> f32) -> Mesh {
        const ROUND: u32 = 48;
        let mut mesh = Mesh::default();
        for j in 0..=rows {
            for i in 0..ROUND {
                let a = i as f32 / ROUND as f32 * std::f32::consts::TAU;
                let r = radius(i, j);
                mesh.positions.push([a.cos() * r, a.sin() * r, j as f32 * 0.01]);
                mesh.normals.push([a.cos(), a.sin(), 0.]);
            }
        }
        for j in 0..rows {
            for i in 0..ROUND {
                let (a, b) = (j * ROUND + i, j * ROUND + (i + 1) % ROUND);
                mesh.indices.extend([a, b, a + ROUND, b, b + ROUND, a + ROUND]);
            }
        }
        mesh
    }

    #[test]
    fn what_goes_on_past_a_hem_is_held_under_it() {
        // The outer one ends 10 cm up; the inner one, out by 8 mm round its
        // hem in a spot, goes on below.
        let mut outer = tube(20, |_, _| 0.15);
        outer.positions.iter_mut().for_each(|p| p[2] += 0.1);
        let out = |i: u32, j: u32| (10..16).contains(&i) && (7..14).contains(&j);
        let mut inner = tube(30, |i, j| if out(i, j) { 0.158 } else { 0.147 });
        let weld: Vec<u32> = (0..inner.positions.len() as u32).collect();
        assert!(press(&mut inner, &weld, &[&outer]));
        let radius = |i: u32, j: u32| { let p = inner.positions[(j * 48 + i) as usize]; p[0].hypot(p[1]) };
        assert!((11..15).all(|i| (11..14).all(|j| radius(i, j) < 0.15)));
        // What shows below stays.
        assert!((radius(12, 8) - 0.158).abs() < 1e-5);
    }

    #[test]
    fn of_each_spot_what_shows_least_is_kept() {
        let outer = tube(30, |_, _| 0.15);
        let a = |i: u32, j: u32| (10..16).contains(&i) && (7..14).contains(&j);
        let b = |i: u32, j: u32| (30..36).contains(&i) && (7..14).contains(&j);
        let mut inner = tube(30, |i, j| if a(i, j) { 0.158 } else { 0.147 });
        let still = inner.positions.clone();
        // Right for one spot, and wrong for another.
        let other = tube(30, |i, j| if b(i, j) { 0.158 } else { 0.147 }).positions;
        let weld: Vec<u32> = (0..still.len() as u32).collect();
        choose(&mut inner, &still, &[still.clone(), other.clone()], &weld, &[&outer], &[]);
        for j in 0..=30 {
            for i in 0..48 {
                let v = (j * 48 + i) as usize;
                assert_eq!(inner.positions[v], if a(i, j) { other[v] } else { still[v] });
            }
        }
    }

    #[test]
    fn a_strap_is_worn_over_and_a_spot_is_not() {
        let outer = tube(30, |_, _| 0.15);
        assert!(worn_over(&tube(30, |_, _| 0.153), &outer));
        assert!(!worn_over(&tube(30, |i, _| if i < 6 { 0.153 } else { 0.147 }), &outer));
    }
}
