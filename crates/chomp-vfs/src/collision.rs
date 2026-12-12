//! Collision volumes of worn parts: the fragments a garment's tags name
//! (see [`crate::characters::Characters::bounds`]). Each is a composite of
//! capsules whose ends may differ in radius, placed on one bone (a hat's on
//! the head); strand hair rests against them.
//!
//! Fragment: 0x10 the physics LOD. Physics LOD: 0x20 its bound.
//! Bound (all kinds): 0x10 u8 kind, 0x20 the box's largest corner (w: the
//! smaller radius), 0x30 its smallest. Composite (kind 6): 0x70 its
//! children, 0x78 their matrices (four rows of four: three axes, then the
//! place), 0x98 u16 how many. Capsule (kind 2): along its y axis, 0x70
//! f32 the radius at its lower end, the one at its upper end, and the
//! length between them.

/// A capsule: a segment and the radius at each of its ends, in its bone's
/// space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Capsule {
    pub ends: [[f32; 3]; 2],
    pub radii: [f32; 2],
}

const VIRTUAL: u64 = 0x5000_0000;
const COMPOSITE: u8 = 6;
const CAPSULE: u8 = 2;

/// The capsules of a fragment's physics bound, if it is a composite of them.
pub fn capsules(b: &[u8]) -> Vec<Capsule> {
    read(b).unwrap_or_default()
}

fn read(b: &[u8]) -> Option<Vec<Capsule>> {
    let u64_at = |o: usize| Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?));
    let f32_at = |o: usize| Some(f32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?));
    let at = |o: usize| -> Option<usize> {
        let p = u64_at(o)?;
        let p = p.checked_sub(VIRTUAL).filter(|&p| p < b.len() as u64)?;
        Some(p as usize)
    };
    let lod = at(0x10)?;
    let bound = at(lod + 0x20)?;
    if *b.get(bound + 0x10)? != COMPOSITE {
        return None;
    }
    let children = at(bound + 0x70)?;
    let matrices = at(bound + 0x78)?;
    let count = u16::from_le_bytes(b.get(bound + 0x98..bound + 0x9a)?.try_into().ok()?) as usize;
    let mut out = Vec::new();
    for i in 0..count {
        let Some(child) = at(children + 8 * i) else { continue };
        if b.get(child + 0x10) != Some(&CAPSULE) {
            continue;
        }
        let m = matrices + 64 * i;
        let row = |r: usize| -> Option<[f32; 3]> { Some([f32_at(m + 16 * r)?, f32_at(m + 16 * r + 4)?, f32_at(m + 16 * r + 8)?]) };
        let (up, place) = (row(1)?, row(3)?);
        let [low, high, length] = [0, 4, 8].map(|o| f32_at(child + 0x70 + o));
        let (low, high, length) = (low?, high?, length?);
        if ![low, high, length].iter().chain(&up).chain(&place).all(|x| x.is_finite()) || low <= 0.0 || high <= 0.0 || length < 0.0 {
            continue;
        }
        let end = |s: f32| [0, 1, 2].map(|c| place[c] + up[c] * s * length * 0.5);
        out.push(Capsule { ends: [end(-1.0), end(1.0)], radii: [low, high] });
    }
    Some(out)
}

impl Capsule {
    /// `p` moved out to the capsule's surface when inside it, with how far
    /// it moved; None when outside.
    pub fn push_out(&self, p: [f32; 3]) -> Option<[f32; 3]> {
        let [a, b] = self.ends;
        let ab = [0, 1, 2].map(|c| b[c] - a[c]);
        let ap = [0, 1, 2].map(|c| p[c] - a[c]);
        let len2: f32 = ab.iter().map(|x| x * x).sum();
        let t = if len2 > 0.0 { (ap.iter().zip(&ab).map(|(x, y)| x * y).sum::<f32>() / len2).clamp(0.0, 1.0) } else { 0.0 };
        let near = [0, 1, 2].map(|c| a[c] + ab[c] * t);
        let r = self.radii[0] + (self.radii[1] - self.radii[0]) * t;
        let d = [0, 1, 2].map(|c| p[c] - near[c]);
        let dist = d.iter().map(|x| x * x).sum::<f32>().sqrt();
        if dist >= r {
            return None;
        }
        if dist < 1e-6 {
            return None;
        }
        Some([0, 1, 2].map(|c| near[c] + d[c] / dist * r))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_made_up_composite_of_one_capsule() {
        let mut b = vec![0u8; 0x400];
        let put = |b: &mut Vec<u8>, o: usize, v: u64| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
        let putf = |b: &mut Vec<u8>, o: usize, v: f32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        put(&mut b, 0x10, VIRTUAL + 0x40);
        put(&mut b, 0x40 + 0x20, VIRTUAL + 0x80);
        b[0x80 + 0x10] = COMPOSITE;
        put(&mut b, 0x80 + 0x70, VIRTUAL + 0x140);
        put(&mut b, 0x80 + 0x78, VIRTUAL + 0x180);
        b[0x80 + 0x98] = 1;
        put(&mut b, 0x140, VIRTUAL + 0x200);
        b[0x200 + 0x10] = CAPSULE;
        putf(&mut b, 0x270, 0.05);
        putf(&mut b, 0x274, 0.08);
        putf(&mut b, 0x278, 0.2);
        // Its y axis along x, placed at (1, 2, 3).
        putf(&mut b, 0x180 + 16, 1.0);
        for (k, v) in [1.0, 2.0, 3.0].into_iter().enumerate() {
            putf(&mut b, 0x180 + 48 + 4 * k, v);
        }
        let c = capsules(&b);
        assert_eq!(c, vec![Capsule { ends: [[0.9, 2.0, 3.0], [1.1, 2.0, 3.0]], radii: [0.05, 0.08] }]);
        // Inside near the upper end: out to its radius.
        let out = c[0].push_out([1.1, 2.0, 3.01]).unwrap();
        assert!((out[2] - 3.08).abs() < 1e-5);
        assert!(c[0].push_out([1.0, 2.5, 3.0]).is_none());
    }
}
