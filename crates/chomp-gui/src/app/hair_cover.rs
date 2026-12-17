//! Hair under headwear. The game simulates its strands and so keeps them
//! under a hat; stored, they stand as on a bare head, through it. The
//! preview does not simulate: it holds the guides in, under what covers
//! their roots. What is exported is never touched.

use glam::Vec3;

/// Cells along a side of a [`Cover`]: some 5 mm apart on a head.
const SIDE: usize = 96;
/// How far apart, at most, a triangle is sampled.
const STEP: f32 = 0.002;
/// Nothing farther from the hair's middle covers it.
const REACH: f32 = 0.4;
/// The share of a groom's roots a worn mesh lies over to count as covering
/// it: a hat or a hood, not glasses or earrings.
const SHARE: f32 = 0.2;

/// How near a mesh comes to a middle point, by direction.
struct Cover(Vec<f32>);

/// The cell of a direction, on an octahedron laid flat.
fn cell(d: Vec3) -> (usize, usize) {
    let n = d / (d.x.abs() + d.y.abs() + d.z.abs()).max(1e-9);
    let (x, y) = if n.z >= 0. { (n.x, n.y) } else { ((1. - n.y.abs()) * n.x.signum(), (1. - n.x.abs()) * n.y.signum()) };
    let at = |v: f32| (((v + 1.) / 2. * SIDE as f32) as usize).min(SIDE - 1);
    (at(x), at(y))
}

impl Cover {
    fn new(positions: &[[f32; 3]], indices: &[u32], centre: Vec3) -> Option<Cover> {
        let mut near = vec![f32::INFINITY; SIDE * SIDE];
        let mut any = false;
        for t in indices.chunks_exact(3) {
            let Some([a, b, c]) = corners(positions, t, centre) else { continue };
            if a.length().min(b.length()).min(c.length()) > REACH {
                continue;
            }
            any = true;
            let long = a.distance(b).max(a.distance(c)).max(b.distance(c));
            let n = (long / STEP).ceil().clamp(1., 200.) as usize;
            for i in 0..=n {
                for j in 0..=n - i {
                    let (u, v) = (i as f32 / n as f32, j as f32 / n as f32);
                    let p = a + (b - a) * u + (c - a) * v;
                    let (x, y) = cell(p);
                    let least = &mut near[y * SIDE + x];
                    *least = least.min(p.length());
                }
            }
        }
        any.then_some(Cover(near))
    }

    /// How near it comes in the direction of `d`, if it lies there at all:
    /// the nearest of the cells around.
    fn over(&self, d: Vec3) -> Option<f32> {
        let (x, y) = cell(d);
        let around = |v: usize| v.saturating_sub(1)..=(v + 1).min(SIDE - 1);
        let near = around(y).flat_map(|y| around(x).map(move |x| self.0[y * SIDE + x])).fold(f32::INFINITY, f32::min);
        near.is_finite().then_some(near)
    }
}

fn corners(positions: &[[f32; 3]], t: &[u32], centre: Vec3) -> Option<[Vec3; 3]> {
    let at = |k: usize| positions.get(t[k] as usize).map(|&p| Vec3::from(p) - centre);
    Some([at(0)?, at(1)?, at(2)?])
}

/// Holds `guides` (one after another, `per` points each) under those of
/// `worn` (positions and triangles) that cover their roots, seen from
/// `centre`. `thick` is how far strands stand off their guides. Where they
/// are covered strands are kept from straying (w), and less and less below.
pub fn tuck(guides: &mut [[f32; 4]], per: usize, centre: [f32; 3], thick: f32, worn: &[(Vec<[f32; 3]>, Vec<u32>)]) {
    let per = per.max(1);
    let centre = Vec3::from(centre);
    let from = |p: &[f32; 4]| Vec3::new(p[0], p[1], p[2]) - centre;
    let count = guides.len() / per;
    let covers: Vec<Cover> = worn.iter()
        .filter_map(|(positions, indices)| Cover::new(positions, indices, centre))
        .filter(|cover| {
            // What the hair grows from is no farther out than its roots.
            let under = guides.chunks(per).filter(|g| { let root = from(&g[0]); cover.over(root).is_some_and(|r| r > root.length() + 0.001) }).count();
            under as f32 > SHARE * count as f32
        })
        .collect();
    if covers.is_empty() {
        return;
    }
    for guide in guides.chunks_mut(per) {
        let root = from(&guide[0]).length();
        // How far in the strand is held, easing off once out from under.
        let mut held = 0f32;
        let mut kept = 0f32;
        let mut last = from(&guide[0]);
        for p in guide.iter_mut().skip(1) {
            let d = from(p);
            let far = d.length();
            let ease = (-d.distance(last) / 0.04).exp();
            held *= ease;
            last = d;
            let room = covers.iter().filter_map(|c| c.over(d)).fold(f32::INFINITY, f32::min) - 0.001 - thick;
            kept = if room.is_finite() { 1. } else { kept * ease };
            p[3] = kept;
            let mut to = (far - held).max(root.min(far));
            if to > room {
                to = room.max(0.);
            }
            held = (far - to).max(0.);
            if held > 0. && far > 1e-6 {
                p[..3].copy_from_slice(&(centre + d * (to / far)).to_array());
            }
        }
    }
}

/// A worn mesh's positions and triangles.
pub type Worn = (Vec<[f32; 3]>, Vec<u32>);

/// How far from the skin a root may lie and still grow from it.
const ROOTED: f32 = 0.004;

/// Which of `guides` (one after another, `per` points each) are not to be
/// seen: they grow from skin that is not among `skin`, as the clothes over
/// it hide it, or run from the skin through one of `clothes`.
pub fn covered(guides: &[[f32; 4]], per: usize, skin: &[&Worn], clothes: &[&Worn]) -> Vec<bool> {
    use rayon::prelude::*;
    const BIN: f32 = 0.02;
    let per = per.max(1);
    let bins = |points: &[Vec3], margin: f32| {
        let low = points.iter().copied().fold(Vec3::INFINITY, Vec3::min) - margin;
        let high = points.iter().copied().fold(Vec3::NEG_INFINITY, Vec3::max) + margin;
        let (low, high) = ((low / BIN).floor().as_ivec3(), (high / BIN).floor().as_ivec3());
        (low.x..=high.x).flat_map(move |x| (low.y..=high.y).flat_map(move |y| (low.z..=high.z).map(move |z| [x, y, z])))
    };
    let strand = |g: &[[f32; 4]]| g.iter().map(|p| Vec3::new(p[0], p[1], p[2])).collect::<Vec<_>>();
    let strands: Vec<Vec<Vec3>> = guides.chunks(per).map(strand).collect();
    let reached: std::collections::HashSet<[i32; 3]> = strands.iter().flat_map(|g| bins(g, 0.)).collect();
    // The triangles near each bin some strand reaches.
    let near = |worn: &[&Worn]| {
        let mut near: std::collections::HashMap<[i32; 3], Vec<[Vec3; 3]>> = Default::default();
        for (positions, indices) in worn {
            for t in indices.chunks_exact(3) {
                let Some(t) = corners(positions, t, Vec3::ZERO) else { continue };
                for bin in bins(&t, ROOTED).filter(|b| reached.contains(b)) {
                    near.entry(bin).or_default().push(t);
                }
            }
        }
        near
    };
    let (skin, clothes) = (near(skin), near(clothes));
    strands.par_iter().map(|g| {
        let from = bins(&g[..1], 0.).filter_map(|b| skin.get(&b)).flatten().map(|t| nearest(t, g[0]))
            .min_by(|a, b| a.distance_squared(g[0]).total_cmp(&b.distance_squared(g[0])))
            .filter(|q| q.distance(g[0]) < ROOTED);
        let Some(from) = from else { return true };
        let path: Vec<Vec3> = std::iter::once(from).chain(g.iter().copied()).collect();
        bins(g, 0.).filter_map(|b| clothes.get(&b)).flatten().any(|t| path.windows(2).any(|s| crosses(t, s[0], s[1])))
    }).collect()
}

/// Whether the way from `a` to `b` goes through a triangle.
fn crosses([p, q, r]: &[Vec3; 3], a: Vec3, b: Vec3) -> bool {
    let (d, e, f) = (b - a, *q - *p, *r - *p);
    let h = d.cross(f);
    let side = e.dot(h);
    if side.abs() < 1e-14 {
        return false;
    }
    let s = a - *p;
    let u = s.dot(h) / side;
    let k = s.cross(e);
    let (v, t) = (d.dot(k) / side, f.dot(k) / side);
    u >= 0. && v >= 0. && u + v <= 1. && (0. ..=1.).contains(&t)
}

/// The point of a triangle nearest to `p`.
fn nearest([a, b, c]: &[Vec3; 3], p: Vec3) -> Vec3 {
    let (ab, ac, ap) = (*b - *a, *c - *a, p - *a);
    let n = ab.cross(ac);
    let area = n.length_squared();
    if area > 0. {
        let (v, w) = (ap.cross(ac).dot(n) / area, ab.cross(ap).dot(n) / area);
        if v >= 0. && w >= 0. && v + w <= 1. {
            return *a + ab * v + ac * w;
        }
    }
    let on = |a: Vec3, b: Vec3| a + (b - a) * ((p - a).dot(b - a) / (b - a).length_squared().max(1e-12)).clamp(0., 1.);
    [on(*a, *b), on(*b, *c), on(*c, *a)].into_iter().min_by(|x, y| x.distance_squared(p).total_cmp(&y.distance_squared(p))).unwrap_or(*a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hair_grows_from_drawn_skin_alone() {
        let skin = (vec![[0., 0., 0.], [0.1, 0., 0.], [0., 0.1, 0.]], vec![0, 1, 2]);
        // On it, just off its edge, over it, and away from it.
        let guides = [[0.03, 0.03, 0.001, 0.], [-0.003, 0.05, 0., 0.], [0.03, 0.03, 0.01, 0.], [0.5, 0., 0., 0.]];
        assert_eq!(covered(&guides, 1, &[&skin], &[]), [false, false, true, true]);
        assert_eq!(covered(&guides, 2, &[], &[]), [true, true]);
        // Through what is worn 5 mm over the skin, short of it, and past its edge.
        let cloth = (skin.0.iter().map(|p| [p[0], p[1], 0.005]).collect(), vec![0, 1, 2]);
        let up = |x: f32, z: f32| [x, 0.02, z, 0.];
        let guides = [up(0.03, 0.), up(0.03, 0.01), up(0.03, 0.), up(0.03, 0.004), up(-0.001, 0.), up(-0.001, 0.01)];
        assert_eq!(covered(&guides, 2, &[&skin], &[&cloth]), [true, false, false]);
    }

    /// Half a ball of radius `r`, its top up.
    fn dome(r: f32) -> (Vec<[f32; 3]>, Vec<u32>) {
        let (rings, round) = (8u32, 24u32);
        let mut positions = Vec::new();
        for i in 0..=rings {
            let up = std::f32::consts::FRAC_PI_2 * i as f32 / rings as f32;
            for k in 0..round {
                let a = std::f32::consts::TAU * k as f32 / round as f32;
                positions.push([r * up.cos() * a.cos(), r * up.cos() * a.sin(), r * up.sin()]);
            }
        }
        let indices = (0..rings).flat_map(|i| (0..round).flat_map(move |k| {
            let (a, b) = (i * round + k, i * round + (k + 1) % round);
            [a, b, a + round, b, b + round, a + round]
        })).collect();
        (positions, indices)
    }

    #[test]
    fn strands_stay_under_a_hat_and_come_out_below_it() {
        // From a crown of radius 0.1 out to 0.13, down to below the hat.
        let mut guides: Vec<[f32; 4]> = (0..10).map(|k| {
            let a = 1.3 - 0.2 * k as f32;
            let r = if k == 0 { 0.1 } else { 0.13 };
            [r * a.cos(), 0., r * a.sin(), 0.]
        }).collect();
        let before = guides.clone();
        tuck(&mut guides, 10, [0.; 3], 0., &[dome(0.12)]);
        let far = |p: &[f32; 4]| Vec3::new(p[0], p[1], p[2]).length();
        assert_eq!(guides[0], before[0]);
        assert!(guides[1..7].iter().all(|p| far(p) < 0.12), "{guides:?}");
        assert!(far(&guides[9]) > 0.125);
        assert!(guides[1][3] == 1. && guides[9][3] < 1.);
    }

    #[test]
    fn bare_hair_is_left_alone() {
        let mut guides = vec![[0., 0., 0.1, 0.], [0., 0., 0.2, 0.]];
        let before = guides.clone();
        // The skin it grows from, and a small thing off to a side.
        let aside = (vec![[0.15, 0., 0.], [0.15, 0.01, 0.], [0.15, 0., 0.01]], vec![0, 1, 2]);
        tuck(&mut guides, 2, [0.; 3], 0., &[dome(0.1), aside]);
        assert_eq!(guides, before);
    }
}
