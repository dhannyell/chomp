//! A texture as a DDS file: its own format and blocks, every mip, moved from
//! the GPU's tiled layout to plain rows. Nothing is decoded or compressed
//! again.
//!
//! The header is the DDS one with the DX10 extension, which names the format
//! by its DXGI number. Arrays and cube maps keep every layer, each with its
//! mips, as the format orders them. Volumes are not supported.

use crate::texture::{Codec, Layout, Shape, Texture};

/// "DDS ", the 124-byte header and the 20-byte extension.
const HEADER: usize = 4 + 124 + 20;

/// `t`'s file, from its pixel data.
pub fn write(pixels: &[u8], t: &Texture) -> Result<Vec<u8>, String> {
    let c = Codec::of(t.format).ok_or_else(|| format!("DXGI format {} not supported yet", t.format))?;
    if t.shape == Shape::Volume {
        return Err("volume textures are not supported yet".into());
    }
    let mips = t.mips.max(1);
    let mut out = header(t, c, mips);
    for layer in 0..t.depth.max(1) {
        for level in 0..mips {
            let l = Layout::level(t, c, level)?.layer(layer);
            let eb = l.element_bytes as usize;
            for y in 0..l.rows {
                for x in 0..l.cols {
                    let a = l.address(x, y);
                    out.extend_from_slice(pixels.get(a..a + eb).ok_or("truncated pixel data")?);
                }
            }
        }
    }
    Ok(out)
}

fn header(t: &Texture, c: Codec, mips: u32) -> Vec<u8> {
    let compressed = c.block() > 1;
    // Mip 0's bytes, or one of its rows when it is not compressed.
    let pitch = if compressed { t.width.div_ceil(4) * t.height.div_ceil(4) * c.element_bytes() } else { t.width * c.element_bytes() };
    // CAPS, HEIGHT, WIDTH, PIXELFORMAT; LINEARSIZE or PITCH; MIPMAPCOUNT.
    let flags = 0x1007 | if compressed { 0x8_0000 } else { 0x8 } | if mips > 1 { 0x2_0000 } else { 0 };
    let layers = t.depth.max(1);
    // Whole cubes only; anything else is a plain array.
    let cube = t.shape == Shape::Cube && layers % 6 == 0;
    // TEXTURE; COMPLEX and MIPMAP.
    let caps = 0x1000 | if mips > 1 { 0x40_0008 } else { 0 } | if layers > 1 { 0x8 } else { 0 };
    // CUBEMAP and its six faces.
    let caps2 = if cube { 0xfe00 } else { 0 };
    let mut words = vec![124, flags, t.height, t.width, pitch, 0, mips];
    words.extend([0; 11]);
    // The pixel format only points at the extension.
    words.extend([32, 0x4, u32::from_le_bytes(*b"DX10"), 0, 0, 0, 0, 0]);
    words.extend([caps, caps2, 0, 0, 0]);
    // The format, a 2D texture, whether of cubes, how many (layers or cubes).
    let (flag, count) = if cube { (0x4, layers / 6) } else { (0, layers) };
    words.extend([typed(t.format), 3, flag, count, 0]);
    let mut out = Vec::with_capacity(HEADER);
    out.extend_from_slice(b"DDS ");
    for w in words {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out
}

/// Viewers refuse typeless formats: each is written as its UNORM form.
fn typed(dxgi: u32) -> u32 {
    match dxgi {
        27 | 48 | 60 | 70 | 73 | 76 | 79 | 82 | 94 | 97 => dxgi + 1,
        53 => 56,
        90 => 87,
        92 => 88,
        f => f,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_every_mip_in_plain_rows() {
        let t = Texture { hash: None, width: 64, height: 512, depth: 1, shape: Shape::Flat, mips: 5, format: 76, swizzle: 5, data: 0 };
        // Each element of the tiled data says which it is.
        let mut pixels = vec![0u8; 0xf000];
        let mut want = Vec::new();
        for level in 0..t.mips {
            let l = Layout::level(&t, Codec::Bc3, level).unwrap();
            for y in 0..l.rows {
                for x in 0..l.cols {
                    let mark = [level as u8, x as u8, y as u8, 1].repeat(4);
                    pixels[l.address(x, y)..][..16].copy_from_slice(&mark);
                    want.extend(mark);
                }
            }
        }
        let b = write(&pixels, &t).unwrap();
        let word = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        assert_eq!(&b[..4], b"DDS ");
        assert_eq!((word(4), word(12), word(16), word(20), word(28)), (124, 512, 64, 16 * 128 * 16, 5));
        assert_eq!((word(76), &b[84..88], word(128), word(132), word(140)), (32, &b"DX10"[..], 77, 3, 1));
        assert_eq!(&b[HEADER..], want);
        assert!(write(&pixels[..0x7000], &t).is_err());

        // A cube: six layers, one after another, each with its mips.
        let cube = Texture { depth: 6, shape: Shape::Cube, ..t };
        let six = pixels.repeat(6);
        let b = write(&six, &cube).unwrap();
        let word = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        assert_eq!((word(112), word(136), word(140)), (0xfe00, 4, 1));
        assert_eq!(&b[HEADER..], want.repeat(6));
    }
}
