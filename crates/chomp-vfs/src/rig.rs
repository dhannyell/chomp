//! `RIG0` records: the small programs the game runs to move bones from
//! other values. They come many to a file (a rig dictionary), each under its
//! path ("anim/rig/…").
//!
//! A record is a list of operations over one array of floats. Its input
//! table says which floats are bones' translations, rotations and scales or
//! named values, and its output table which are results: bones' new local
//! transforms. Two kinds are used here: layered rigs add weighted deltas to
//! the pose they read (body and garment shapes), and surface rigs place each
//! of a garment's bones on a blend of body bones (they reproduce the
//! garment's own bind pose when the body is at rest).

use std::collections::HashMap;

/// A bone's translation, in either table.
pub const TRANSLATION: u16 = 768;
/// A bone's rotation (quaternion, x y z w).
pub const ROTATION: u16 = 769;
/// A bone's scale.
pub const SCALE: u16 = 770;
/// A named number.
pub const NUMBER: u16 = 256;

/// A number an animation drives on a bone; zero at rest.
pub const CONTROL: u16 = 771;

const REGISTERS: usize = 1 << 16;

#[derive(Debug, Clone, Copy)]
struct Channel {
    kind: u16,
    slot: usize,
    /// JOAAT of the bone's or value's name.
    id: u32,
}

#[derive(Debug)]
pub struct Rig<'a> {
    inputs: Vec<Channel>,
    outputs: Vec<Channel>,
    /// (operation, offset into `data`).
    ops: Vec<(u8, usize)>,
    data: &'a [u8],
}

/// A bone channel a rig wrote. Rotations use all four numbers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Output {
    pub kind: u16,
    pub bone: u32,
    pub value: [f32; 4],
}

/// The records of a rig dictionary, by lowercase path.
pub fn dictionary(b: &[u8]) -> HashMap<String, std::ops::Range<usize>> {
    let starts: Vec<usize> = b.windows(4).enumerate().filter(|(_, w)| *w == b"RIG0").map(|(i, _)| i).collect();
    let mut out = HashMap::new();
    for (i, &at) in starts.iter().enumerate() {
        let end = starts.get(i + 1).copied().unwrap_or(b.len());
        let record = &b[at..end];
        let Some(from) = record.windows(9).position(|w| w == b"anim/rig/") else { continue };
        let name: String = record[from..].iter().take_while(|&&c| c.is_ascii_alphanumeric() || c == b'/' || c == b'_').map(|&c| c.to_ascii_lowercase() as char).collect();
        out.insert(name, at..end);
    }
    out
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn f32_at(b: &[u8], at: usize) -> Option<f32> {
    u32_at(b, at).map(f32::from_bits)
}

type Quat = [f32; 4];
type Vec3 = [f32; 3];

const IDENTITY: Quat = [0.0, 0.0, 0.0, 1.0];

fn mul(a: Quat, b: Quat) -> Quat {
    let ([ax, ay, az, aw], [bx, by, bz, bw]) = (a, b);
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

fn conjugate(q: Quat) -> Quat {
    [-q[0], -q[1], -q[2], q[3]]
}

fn rotate(q: Quat, v: Vec3) -> Vec3 {
    let r = mul(mul(q, [v[0], v[1], v[2], 0.0]), conjugate(q));
    [r[0], r[1], r[2]]
}

fn normalized(q: Quat) -> Quat {
    let n = q.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 1e-8 { q.map(|x| x / n) } else { IDENTITY }
}

fn dot(a: Quat, b: Quat) -> f32 {
    (0..4).map(|i| a[i] * b[i]).sum()
}

/// `a` towards `b` by `t`, the short way, normalized.
fn nlerp(a: Quat, b: Quat, t: f32) -> Quat {
    let sign = if dot(a, b) < 0.0 { -1.0 } else { 1.0 };
    normalized(std::array::from_fn(|i| a[i] * (1.0 - t) + b[i] * sign * t))
}

/// The shortest rotation from one direction to another.
fn arc(a: Vec3, b: Vec3) -> Quat {
    glam::Quat::from_rotation_arc(glam::Vec3::from(a).normalize_or(glam::Vec3::X), glam::Vec3::from(b).normalize_or(glam::Vec3::X)).to_array()
}

struct Registers {
    values: Vec<f32>,
    written: Vec<bool>,
}

impl Registers {
    fn get<const N: usize>(&self, slot: usize) -> [f32; N] {
        std::array::from_fn(|i| self.values.get(slot + i).copied().unwrap_or(0.0))
    }

    fn set(&mut self, slot: usize, v: &[f32]) {
        for (i, &x) in v.iter().enumerate() {
            if let Some(r) = self.values.get_mut(slot + i) {
                *r = x;
                self.written[slot + i] = true;
            }
        }
    }
}

impl<'a> Rig<'a> {
    pub fn parse(record: &'a [u8]) -> Option<Self> {
        if !record.starts_with(b"RIG0") {
            return None;
        }
        // The sections: operations, inputs, outputs, their data, …
        let count = u16_at(record, 0x10)? as usize;
        if count < 4 {
            return None;
        }
        let section = |i: usize| u32_at(record, 0x14 + 4 * i).map(|x| x as usize);
        let table = |at: usize| -> Option<Vec<Channel>> {
            let n = u32_at(record, at + 8)? as usize;
            (0..n.min(REGISTERS))
                .map(|i| {
                    let e = at + 12 + 8 * i;
                    Some(Channel { kind: u16_at(record, e)?, slot: u16_at(record, e + 2)? as usize, id: u32_at(record, e + 4)? })
                })
                .collect()
        };
        let mut ops = Vec::new();
        let mut at = section(0)? + 0x10;
        loop {
            let word = u32_at(record, at)?;
            at += 4;
            if word == 0xff00_0000 {
                break;
            }
            ops.push(((word >> 24) as u8, (word & 0x00ff_ffff) as usize));
        }
        Some(Self { inputs: table(section(1)?)?, outputs: table(section(2)?)?, ops, data: record.get(section(3)? + 8..)? })
    }

    /// Whether the rig places bones on a blend of others.
    pub fn is_surface(&self) -> bool {
        self.ops.iter().any(|&(c, _)| c == 0x84)
    }

    /// Whether every value it reads is of a kind that is known here.
    pub fn is_known(&self) -> bool {
        self.inputs.iter().all(|c| matches!(c.kind, TRANSLATION | ROTATION | SCALE | NUMBER | CONTROL))
    }

    /// The bones it reads.
    pub fn bones(&self) -> impl Iterator<Item = u32> + '_ {
        self.inputs.iter().filter(|c| matches!(c.kind, TRANSLATION | ROTATION | SCALE)).map(|c| c.id)
    }

    /// The named numbers it reads.
    pub fn numbers(&self) -> impl Iterator<Item = u32> + '_ {
        self.inputs.iter().filter(|c| c.kind == NUMBER).map(|c| c.id)
    }

    /// Runs the rig. `input` gives a channel's value (kind, name hash);
    /// what it does not know is at rest (no translation or rotation, unit
    /// scale, zero). Pose readers read a rest pose. None when the rig holds
    /// an operation that is not decoded.
    pub fn run(&self, input: impl Fn(u16, u32) -> Option<[f32; 4]>) -> Option<Vec<Output>> {
        let mut r = Registers { values: vec![0.0; REGISTERS], written: vec![false; REGISTERS] };
        for c in &self.inputs {
            let rest = match c.kind {
                ROTATION => IDENTITY,
                SCALE => [1.0, 1.0, 1.0, 0.0],
                _ => [0.0; 4],
            };
            let v = input(c.kind, c.id).unwrap_or(rest);
            let width = match c.kind {
                ROTATION => 4,
                TRANSLATION | SCALE => 3,
                _ => 1,
            };
            r.set(c.slot, &v[..width]);
        }
        // Surface blends write their results after the inputs; a rig whose
        // inputs end a vector short of where it reads them starts later.
        let end = self.inputs.iter().map(|c| c.slot + match c.kind { ROTATION => 4, TRANSLATION | SCALE => 3, _ => 1 }).max().unwrap_or(0);
        let blend_base = self.blend_base(end)?;
        let d = self.data;
        for &(code, o) in &self.ops {
            match code {
                0x86 => self.layer(o, &mut r)?,
                0x85 => {
                    let (start, count) = (u16_at(d, o)? as usize, u16_at(d, o + 2)? as usize);
                    for i in 0..count {
                        r.set(start + i, &[f32_at(d, o + 4 + 4 * i)?]);
                    }
                }
                0x84 => self.blend(o, blend_base, &mut r)?,
                // Constants: a number, a vector, a rotation.
                0x20..=0x22 => {
                    let to = u16_at(d, o)? as usize;
                    for i in 0..[1, 3, 4][code as usize - 0x20] {
                        r.set(to + i, &[f32_at(d, o + 2 + 4 * i)?]);
                    }
                }
                // Copies: a number, a vector, a rotation.
                0x23..=0x25 => {
                    let (from, to) = (u16_at(d, o)? as usize, u16_at(d, o + 2)? as usize);
                    let v: Quat = r.get(from);
                    r.set(to, &v[..[1, 3, 4][code as usize - 0x23]]);
                }
                // Between two vectors or two rotations, by a number.
                0x55 | 0x56 => {
                    let [a, b, t, out] = [0, 2, 4, 6].map(|k| u16_at(d, o + k));
                    let (a, b, t, out) = (a? as usize, b? as usize, r.get::<1>(t? as usize)[0], out? as usize);
                    if code == 0x56 {
                        let v = nlerp(r.get(a), r.get(b), t);
                        r.set(out, &v);
                    } else {
                        let (x, y): (Vec3, Vec3) = (r.get(a), r.get(b));
                        let v: Vec3 = std::array::from_fn(|i| x[i] + (y[i] - x[i]) * t);
                        r.set(out, &v);
                    }
                }
                0x81..=0x83 => self.curve(code, o, &mut r)?,
                // Pose readers, at rest.
                0x70 | 0x71 => r.set(u16_at(d, o + 22)? as usize, &[0.0]),
                _ => {
                    let (a, b, out) = (u16_at(d, o)? as usize, u16_at(d, o + 2)? as usize, u16_at(d, o + 4)? as usize);
                    match code {
                        0x51 => { let v = mul(r.get(a), r.get(b)); r.set(out, &v) }
                        0x54 => { let v = mul(conjugate(r.get(a)), r.get(b)); r.set(out, &v) }
                        0x50 => { let v = rotate(r.get(a), r.get(b)); r.set(out, &v) }
                        0x53 => { let v = rotate(conjugate(r.get(a)), r.get(b)); r.set(out, &v) }
                        // The direction from one point to another.
                        0x60 => {
                            let (x, y): (Vec3, Vec3) = (r.get(a), r.get(b));
                            r.set(out, &(glam::Vec3::from(y) - glam::Vec3::from(x)).normalize_or_zero().to_array());
                        }
                        0x61 => { let v = arc(r.get(a), r.get(b)); r.set(out, &v) }
                        0x41 | 0x45 | 0x48 | 0x4b => {
                            let (x, y): (Vec3, Vec3) = (r.get(a), r.get(b));
                            let v: Vec3 = std::array::from_fn(|i| match code {
                                0x41 => x[i] + y[i],
                                0x45 => x[i] - y[i],
                                0x48 => x[i] * y[i],
                                _ if y[i].abs() > 1e-8 => x[i] / y[i],
                                _ => x[i],
                            });
                            r.set(out, &v)
                        }
                        0x40 | 0x46 => {
                            let (x, y) = (r.get::<1>(a)[0], r.get::<1>(b)[0]);
                            r.set(out, &[if code == 0x40 { x + y } else { x * y }])
                        }
                        _ => return None,
                    }
                }
            }
        }
        Some(
            self.outputs
                .iter()
                .filter(|c| r.written.get(c.slot).copied().unwrap_or(false))
                .map(|c| {
                    let value = if c.kind == ROTATION { r.get(c.slot) } else { let v: Vec3 = r.get(c.slot); [v[0], v[1], v[2], 0.0] };
                    Output { kind: c.kind, bone: c.id, value }
                })
                .collect(),
        )
    }

    fn blend_base(&self, end: usize) -> Option<usize> {
        let d = self.data;
        let mut base = None;
        for &(code, o) in &self.ops {
            let mut see = |slot: usize| {
                if (end..end + 7).contains(&slot) {
                    base = Some(base.map_or(slot, |b: usize| b.min(slot)));
                }
            };
            match code {
                0x45 => see(u16_at(d, o)? as usize),
                0x82 => {
                    let n = u16_at(d, o + 8)? as usize;
                    for i in 0..n {
                        see(u16_at(d, o + 16 + 4 * n.checked_sub(1)? + 2 * i)? as usize);
                    }
                }
                _ => {}
            }
        }
        Some(base.unwrap_or(end))
    }

    /// One layer of a layered rig: counts, then (from, weight, to) triples,
    /// then their numbers: three per translation and scale, four per
    /// rotation.
    fn layer(&self, o: usize, r: &mut Registers) -> Option<()> {
        let d = self.data;
        let counts = [u16_at(d, o)?, u16_at(d, o + 2)?, u16_at(d, o + 4)?].map(usize::from);
        let total: usize = counts.iter().sum();
        let mut at = o + 8 + 6 * total;
        for k in 0..total {
            let t = o + 8 + 6 * k;
            let (from, weight, to) = (u16_at(d, t)? as usize, u16_at(d, t + 2)? as usize, u16_at(d, t + 4)? as usize);
            let rotation = k >= counts[0] + counts[1];
            let mut delta = [0.0; 4];
            for (i, v) in delta.iter_mut().enumerate().take(if rotation { 4 } else { 3 }) {
                *v = f32_at(d, at + 4 * i)?;
            }
            at += if rotation { 16 } else { 12 };
            let w = r.get::<1>(weight)[0];
            if rotation {
                let v = mul(normalized(r.get(from)), nlerp(IDENTITY, delta, w));
                r.set(to, &v);
            } else {
                let base: Vec3 = r.get(from);
                let v: Vec3 = std::array::from_fn(|i| base[i] + delta[i] * w);
                r.set(to, &v);
            }
        }
        Some(())
    }

    /// A piecewise linear curve through values held in registers: scalars,
    /// vectors or rotations.
    fn curve(&self, code: u8, o: usize, r: &mut Registers) -> Option<()> {
        let d = self.data;
        let (out, input, n) = (u16_at(d, o)? as usize, u16_at(d, o + 2)? as usize, u16_at(d, o + 8)? as usize);
        if n < 2 {
            return None;
        }
        let time = |i: usize| f32_at(d, o + 12 + 4 * i);
        let slot = |i: usize| u16_at(d, o + 16 + 4 * (n - 1) + 2 * i).map(usize::from);
        let t = r.get::<1>(input)[0];
        let mut k = 0;
        while k + 2 < n && t > time(k + 1)? {
            k += 1;
        }
        let (t0, t1) = (time(k)?, time(k + 1)?);
        let u = if t1 > t0 { ((t - t0) / (t1 - t0)).clamp(0.0, 1.0) } else { 0.0 };
        let (a, b) = (slot(k)?, slot(k + 1)?);
        match code {
            0x81 => { let (x, y) = (r.get::<1>(a)[0], r.get::<1>(b)[0]); r.set(out, &[x + (y - x) * u]) }
            0x82 => {
                let (x, y): (Vec3, Vec3) = (r.get(a), r.get(b));
                let v: Vec3 = std::array::from_fn(|i| x[i] + (y[i] - x[i]) * u);
                r.set(out, &v)
            }
            _ => { let v = nlerp(r.get(a), r.get(b), u); r.set(out, &v) }
        }
        Some(())
    }

    /// The surface blend: each result is a point and a rotation, the
    /// weighted sum over eight bones of an offset and rotation fixed to
    /// each. Offsets, weights and rotations are stored per result, the
    /// vectors component by component.
    fn blend(&self, o: usize, base: usize, r: &mut Registers) -> Option<()> {
        let d = self.data;
        let n = u16_at(d, o)? as usize;
        let triples = o + 4;
        let weights = triples + n * 48;
        let offsets = weights + n * 32;
        let rotations = offsets + n * 96;
        for i in 0..n {
            let mut point = [0.0f32; 3];
            let mut sum = [0.0f32; 4];
            let mut first: Option<Quat> = None;
            for j in 0..8 {
                let w = f32_at(d, weights + 32 * i + 4 * j)?;
                if w == 0.0 {
                    continue;
                }
                let t = triples + 48 * i + 6 * j;
                let (p, q, s) = (u16_at(d, t)? as usize, u16_at(d, t + 2)? as usize, u16_at(d, t + 4)? as usize);
                let mut offset = [0.0; 3];
                for (c, v) in offset.iter_mut().enumerate() {
                    *v = f32_at(d, offsets + 96 * i + 32 * c + 4 * j)?;
                }
                let mut local = [0.0; 4];
                for (c, v) in local.iter_mut().enumerate() {
                    *v = f32_at(d, rotations + 128 * i + 32 * c + 4 * j)?;
                }
                let scale: Vec3 = if r.written.get(s).copied().unwrap_or(false) { r.get(s) } else { [1.0; 3] };
                let turned = rotate(r.get(q), std::array::from_fn(|c| scale[c] * offset[c]));
                let position: Vec3 = r.get(p);
                for c in 0..3 {
                    point[c] += w * (position[c] + turned[c]);
                }
                let mut rotation = mul(r.get(q), local);
                let reference = *first.get_or_insert(rotation);
                if dot(rotation, reference) < 0.0 {
                    rotation = rotation.map(|x| -x);
                }
                for c in 0..4 {
                    sum[c] += w * rotation[c];
                }
            }
            r.set(base + 7 * i, &point);
            r.set(base + 7 * i + 3, &normalized(sum));
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record with one number input, one bone translation output and one
    /// layer adding (1, 2, 3) per unit of the number.
    fn sample() -> Vec<u8> {
        let mut b = vec![0u8; 0x30];
        b[..4].copy_from_slice(b"RIG0");
        b[0x10..0x12].copy_from_slice(&4u16.to_le_bytes());
        let mut sections = Vec::new();
        let section = |b: &mut Vec<u8>, body: &[u8], sections: &mut Vec<u32>| {
            sections.push(b.len() as u32);
            b.extend_from_slice(body);
        };
        let mut ops = vec![0u8; 0x10];
        ops.extend_from_slice(&0x8600_0000u32.to_le_bytes());
        ops.extend_from_slice(&0xff00_0000u32.to_le_bytes());
        section(&mut b, &ops, &mut sections);
        for (kind, slot, id) in [(NUMBER, 8u16, 7u32), (TRANSLATION, 0, 9)] {
            let mut t = vec![0u8; 8];
            t.extend_from_slice(&1u32.to_le_bytes());
            t.extend_from_slice(&kind.to_le_bytes());
            t.extend_from_slice(&slot.to_le_bytes());
            t.extend_from_slice(&id.to_le_bytes());
            section(&mut b, &t, &mut sections);
        }
        let mut data = vec![0u8; 8];
        for x in [1u16, 0, 0, 0, 0, 8, 0] {
            data.extend_from_slice(&x.to_le_bytes());
        }
        for x in [1.0f32, 2.0, 3.0] {
            data.extend_from_slice(&x.to_le_bytes());
        }
        section(&mut b, &data, &mut sections);
        for (i, at) in sections.iter().enumerate() {
            b[0x14 + 4 * i..0x18 + 4 * i].copy_from_slice(&at.to_le_bytes());
        }
        b
    }

    #[test]
    fn a_layer_adds_weighted_deltas() {
        let b = sample();
        let rig = Rig::parse(&b).unwrap();
        assert!(!rig.is_surface());
        assert_eq!(rig.numbers().collect::<Vec<_>>(), [7]);
        let out = rig.run(|kind, id| (kind == NUMBER && id == 7).then_some([0.5, 0.0, 0.0, 0.0])).unwrap();
        assert_eq!(out, [Output { kind: TRANSLATION, bone: 9, value: [0.5, 1.0, 1.5, 0.0] }]);
        // Nothing to add: the bone stays at rest.
        assert_eq!(rig.run(|_, _| None).unwrap()[0].value, [0.0; 4]);
    }

    /// A rig over registers alone: `ops`, each with its data.
    fn run_ops(inputs: &[Channel], output: usize, ops: &[(u8, &[u16])]) -> Quat {
        let (mut data, mut list) = (Vec::new(), Vec::new());
        for (code, words) in ops {
            list.push((*code, data.len()));
            data.extend(words.iter().flat_map(|w| w.to_le_bytes()));
        }
        let rig = Rig { inputs: inputs.to_vec(), outputs: vec![Channel { kind: ROTATION, slot: output, id: 1 }], ops: list, data: &data };
        rig.run(|_, id| Some([[1.0, 2.0, 3.0, 0.0], [1.0, 4.0, 3.0, 0.0], [0.25, 0.0, 0.0, 0.0]][id as usize])).unwrap()[0].value
    }

    #[test]
    fn vectors_are_copied_mixed_and_pointed() {
        let at = |kind, slot, id| Channel { kind, slot, id };
        let inputs = [at(TRANSLATION, 0, 0), at(TRANSLATION, 3, 1), at(NUMBER, 6, 2)];
        assert_eq!(run_ops(&inputs, 8, &[(0x24, &[3, 8])])[..3], [1.0, 4.0, 3.0]);
        assert_eq!(run_ops(&inputs, 8, &[(0x55, &[0, 3, 6, 8])])[..3], [1.0, 2.5, 3.0]);
        // The direction from the first point to the second.
        assert_eq!(run_ops(&inputs, 8, &[(0x60, &[0, 3, 8])])[..3], [0.0, 1.0, 0.0]);
    }

    #[test]
    fn broken_records_are_refused() {
        let b = sample();
        for n in 0..b.len() {
            if let Some(rig) = Rig::parse(&b[..n]) {
                let _ = rig.run(|_, _| Some([1.0; 4]));
            }
        }
    }
}
