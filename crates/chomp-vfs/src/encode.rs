//! Block compression, the other way from [`crate::texture::picture`]: RGBA
//! texels into the elements of a texture format, for replacing textures.
//!
//! Plain and quick rather than best: endpoints on the block's principal
//! axis, nearest palette entry per texel. BC7 uses mode 6 only (one subset,
//! RGBA, 4-bit indices), which suits most color textures.

use crate::texture::Codec;

/// A 4×4 block of RGBA texels, row by row.
pub type Block = [[u8; 4]; 16];

/// One element of `c` from a 4×4 block (block formats) or the first texel
/// (the others).
pub fn element(c: Codec, px: &Block) -> Result<Vec<u8>, String> {
    let p = px[0];
    Ok(match c {
        Codec::Bc1 => bc1(px).to_vec(),
        Codec::Bc3 => {
            let mut v = bc4(&px.map(|p| p[3])).to_vec();
            v.extend_from_slice(&bc1_opaque(px));
            v
        }
        Codec::Bc4 => bc4(&px.map(|p| p[0])).to_vec(),
        Codec::Bc5 => {
            let mut v = bc4(&px.map(|p| p[0])).to_vec();
            v.extend_from_slice(&bc4(&px.map(|p| p[1])));
            v
        }
        Codec::Bc7 => bc7_mode6(px).to_vec(),
        Codec::Rgba8 => p.to_vec(),
        Codec::Bgra8 => vec![p[2], p[1], p[0], p[3]],
        Codec::R8 => vec![p[0]],
        Codec::Rg8 => vec![p[0], p[1]],
        Codec::R16 => vec![p[0], p[0]],
        Codec::Bc2 | Codec::Bc6 => return Err(format!("cannot encode {} yet", c.name())),
    })
}

/// The two ends of the block's colors along their main direction (first
/// `n` channels), as floats.
fn ends(px: &Block, n: usize) -> ([f32; 4], [f32; 4]) {
    let mut mean = [0f32; 4];
    for p in px {
        for c in 0..n {
            mean[c] += p[c] as f32 / 16.;
        }
    }
    // Covariance, then its main axis by power iteration.
    let mut cov = [[0f32; 4]; 4];
    for p in px {
        let d: Vec<f32> = (0..n).map(|c| p[c] as f32 - mean[c]).collect();
        for a in 0..n {
            for b in 0..n {
                cov[a][b] += d[a] * d[b];
            }
        }
    }
    let mut axis = [1f32; 4];
    for _ in 0..8 {
        let mut next = [0f32; 4];
        for a in 0..n {
            for b in 0..n {
                next[a] += cov[a][b] * axis[b];
            }
        }
        let len = next.iter().map(|x| x * x).sum::<f32>().sqrt();
        if len < 1e-6 {
            break;
        }
        axis = next.map(|x| x / len);
    }
    let (mut lo, mut hi) = (f32::MAX, f32::MIN);
    for p in px {
        let t: f32 = (0..n).map(|c| (p[c] as f32 - mean[c]) * axis[c]).sum();
        lo = lo.min(t);
        hi = hi.max(t);
    }
    if lo > hi {
        (lo, hi) = (0., 0.);
    }
    let at = |t: f32| {
        let mut v = [0f32; 4];
        for c in 0..n {
            v[c] = (mean[c] + axis[c] * t).clamp(0., 255.);
        }
        v
    };
    (at(lo), at(hi))
}

fn to565(c: [f32; 4]) -> u16 {
    let r = (c[0] * 31. / 255. + 0.5) as u16;
    let g = (c[1] * 63. / 255. + 0.5) as u16;
    let b = (c[2] * 31. / 255. + 0.5) as u16;
    (r.min(31) << 11) | (g.min(63) << 5) | b.min(31)
}

fn from565(v: u16) -> [i32; 3] {
    let (r, g, b) = ((v >> 11) & 31, (v >> 5) & 63, v & 31);
    [(r << 3 | r >> 2) as i32, (g << 2 | g >> 4) as i32, (b << 3 | b >> 2) as i32]
}

fn dist(a: [i32; 3], p: [u8; 4]) -> i32 {
    (0..3).map(|c| (a[c] - p[c] as i32).pow(2)).sum()
}

/// BC1, with the 1-bit alpha mode when some texels are transparent.
fn bc1(px: &Block) -> [u8; 8] {
    if px.iter().any(|p| p[3] < 128) {
        bc1_punch(px)
    } else {
        bc1_opaque(px)
    }
}

/// Four-color BC1 (alpha ignored), also BC3's color half.
fn bc1_opaque(px: &Block) -> [u8; 8] {
    let (a, b) = ends(px, 3);
    let (mut c0, mut c1) = (to565(b), to565(a));
    if c0 < c1 {
        std::mem::swap(&mut c0, &mut c1);
    }
    let mut out = [0u8; 8];
    out[..2].copy_from_slice(&c0.to_le_bytes());
    out[2..4].copy_from_slice(&c1.to_le_bytes());
    if c0 == c1 {
        return out;
    }
    let (e0, e1) = (from565(c0), from565(c1));
    let mix = |w0: i32, w1: i32| [0, 1, 2].map(|c| (e0[c] * w0 + e1[c] * w1) / 3);
    let pal = [e0, e1, mix(2, 1), mix(1, 2)];
    let mut idx = 0u32;
    for (i, p) in px.iter().enumerate() {
        let best = (0..4).min_by_key(|&k| dist(pal[k], *p)).unwrap() as u32;
        idx |= best << (2 * i);
    }
    out[4..].copy_from_slice(&idx.to_le_bytes());
    out
}

/// Three colors and transparent black (c0 <= c1).
fn bc1_punch(px: &Block) -> [u8; 8] {
    let solid: Vec<[u8; 4]> = px.iter().copied().filter(|p| p[3] >= 128).collect();
    let mut b: Block = [[0; 4]; 16];
    for (i, slot) in b.iter_mut().enumerate() {
        *slot = if solid.is_empty() { [0; 4] } else { solid[i % solid.len()] };
    }
    let (lo, hi) = ends(&b, 3);
    let (mut c0, mut c1) = (to565(lo), to565(hi));
    if c0 > c1 {
        std::mem::swap(&mut c0, &mut c1);
    }
    let (e0, e1) = (from565(c0), from565(c1));
    let pal = [e0, e1, [0, 1, 2].map(|c| (e0[c] + e1[c]) / 2)];
    let mut idx = 0u32;
    for (i, p) in px.iter().enumerate() {
        let k = if p[3] < 128 { 3 } else { (0..3).min_by_key(|&k| dist(pal[k], *p)).unwrap() as u32 };
        idx |= k << (2 * i);
    }
    let mut out = [0u8; 8];
    out[..2].copy_from_slice(&c0.to_le_bytes());
    out[2..4].copy_from_slice(&c1.to_le_bytes());
    out[4..].copy_from_slice(&idx.to_le_bytes());
    out
}

/// One channel, eight levels between its extremes (BC4, BC3 alpha, BC5).
fn bc4(v: &[u8; 16]) -> [u8; 8] {
    let (a0, a1) = (*v.iter().max().unwrap(), *v.iter().min().unwrap());
    let mut out = [0u8; 8];
    out[0] = a0;
    out[1] = a1;
    if a0 == a1 {
        return out;
    }
    let level = |k: u32| -> i32 {
        match k {
            0 => a0 as i32,
            1 => a1 as i32,
            k => ((8 - k) as i32 * a0 as i32 + (k - 1) as i32 * a1 as i32) / 7,
        }
    };
    let mut bits = 0u64;
    for (i, &x) in v.iter().enumerate() {
        let k = (0..8).min_by_key(|&k| (level(k) - x as i32).abs()).unwrap() as u64;
        bits |= k << (3 * i);
    }
    out[2..].copy_from_slice(&bits.to_le_bytes()[..6]);
    out
}

const W4: [i32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

/// BC7 mode 6: RGBA endpoints of 7 bits plus a shared low bit each.
fn bc7_mode6(px: &Block) -> [u8; 16] {
    let (a, b) = ends(px, 4);
    // Each endpoint: the low bit that rounds it best.
    let quant = |e: [f32; 4]| -> ([u8; 4], u8) {
        let mut best = ([0u8; 4], 0u8, f32::MAX);
        for p in 0..2u8 {
            let q = e.map(|v| (((v - p as f32) / 2.).round().clamp(0., 127.)) as u8);
            let err: f32 = (0..4).map(|c| (((q[c] << 1) | p) as f32 - e[c]).powi(2)).sum();
            if err < best.2 {
                best = (q, p, err);
            }
        }
        (best.0, best.1)
    };
    let (mut q0, mut p0) = quant(a);
    let (mut q1, mut p1) = quant(b);
    let full = |q: [u8; 4], p: u8| q.map(|v| ((v << 1) | p) as i32);
    let pick = |e0: [i32; 4], e1: [i32; 4], x: [u8; 4]| -> u8 {
        (0..16)
            .min_by_key(|&k| (0..4).map(|c| ((((64 - W4[k]) * e0[c] + W4[k] * e1[c] + 32) >> 6) - x[c] as i32).pow(2)).sum::<i32>())
            .unwrap() as u8
    };
    let mut idx: Vec<u8> = px.iter().map(|&x| pick(full(q0, p0), full(q1, p1), x)).collect();
    // The first texel's index has an implied top bit of zero.
    if idx[0] >= 8 {
        std::mem::swap(&mut q0, &mut q1);
        std::mem::swap(&mut p0, &mut p1);
        for k in &mut idx {
            *k = 15 - *k;
        }
    }
    let mut bits = 0u128;
    let mut at = 0;
    let mut put = |v: u128, n: u32| {
        bits |= (v & ((1 << n) - 1)) << at;
        at += n;
    };
    put(1 << 6, 7);
    for c in 0..4 {
        put(q0[c] as u128, 7);
        put(q1[c] as u128, 7);
    }
    put(p0 as u128, 1);
    put(p1 as u128, 1);
    for (i, &k) in idx.iter().enumerate() {
        put(k as u128, if i == 0 { 3 } else { 4 });
    }
    bits.to_le_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient() -> Block {
        let mut b = [[0u8; 4]; 16];
        for (i, p) in b.iter_mut().enumerate() {
            let t = i as u8;
            *p = [40 + 9 * t, 200 - 7 * t, 90 + 4 * t + (t % 3), 255];
        }
        b
    }

    fn err(a: &Block, b: &[u8]) -> f64 {
        let mut e = 0.;
        for i in 0..16 {
            for c in 0..3 {
                e += (a[i][c] as f64 - b[i * 4 + c] as f64).powi(2);
            }
        }
        (e / 48.).sqrt()
    }

    #[test]
    fn blocks_round_trip() {
        let b = gradient();
        let mut out = [0u8; 64];
        bcdec_rs::bc1(&element(Codec::Bc1, &b).unwrap(), &mut out, 16);
        assert!(err(&b, &out) < 12., "bc1 {}", err(&b, &out));
        bcdec_rs::bc3(&element(Codec::Bc3, &b).unwrap(), &mut out, 16);
        assert!(err(&b, &out) < 12., "bc3 {}", err(&b, &out));
        bcdec_rs::bc7(&element(Codec::Bc7, &b).unwrap(), &mut out, 16);
        assert!(err(&b, &out) < 8., "bc7 {}", err(&b, &out));
        let flat = [[17u8, 99, 230, 255]; 16];
        bcdec_rs::bc7(&element(Codec::Bc7, &flat).unwrap(), &mut out, 16);
        assert!(err(&flat, &out) < 1.5, "bc7 flat {}", err(&flat, &out));
    }

    #[test]
    fn bc1_keeps_holes() {
        let mut b = gradient();
        b[5][3] = 0;
        let mut out = [0u8; 64];
        bcdec_rs::bc1(&element(Codec::Bc1, &b).unwrap(), &mut out, 16);
        assert_eq!(out[5 * 4 + 3], 0);
        assert_eq!(out[6 * 4 + 3], 255);
    }
}
