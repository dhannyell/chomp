//! Texture dictionaries (RAGE `pgDictionary<grcTexture>`, resource type 5)
//! and their pictures, in three steps so another platform only swaps the
//! middle one:
//! 1. [`dictionary`] reads the textures' headers from the resource;
//! 2. [`Layout`] says where mip 0's elements are in the pixel data: on the
//!    the texture's swizzle mode picks the GPU's tiled layout (RDNA2, AMD's
//!    addrlib "GFX10" swizzle modes); plain rows are the other option;
//! 3. [`picture`] turns the elements (BC1-BC7 blocks or plain texels) into
//!    RGBA.
//!
//! The decoded resource is the virtual part (structures, pointers
//! 0x5xxxxxxx) followed by the physical part (pixels, 0x6xxxxxxx).
//!
//! Texture header (0x70 bytes, offsets from its start):
//! - 0x18 u64 pixel data (physical pointer)
//! - 0x38 u16 width, u16 height, u16 depth, u8 shape (1 flat, 2 cube map,
//!   3 volume), u8 DXGI format
//! - 0x40 u8 swizzle mode (addrlib's `ADDR_SW_*` number), 0x42 u16 mips
//!
//! The depth of a flat texture or cube map counts layers (six faces to a
//! cube). Each layer holds its whole mip chain, rounded up to the tile, and
//! the layers follow one another. Volumes are tiled in three dimensions,
//! which is not supported.
//!
//! The tiled addressing follows AMD's address library (addrlib, in Mesa's
//! `src/amd/addrlib`, `gfx10addrlib.cpp` and `gfx10SwizzlePattern.h`),
//! MIT licensed: Copyright (C) 2007-2026 Advanced Micro Devices, Inc.

/// What a texture's depth counts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shape {
    /// One picture, or an array of them.
    Flat,
    /// Cube maps: layers are faces, six to a cube.
    Cube,
    /// A volume: depth is its third dimension.
    Volume,
}

pub struct Texture {
    /// The name's hash.
    pub hash: Option<u32>,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub shape: Shape,
    pub mips: u32,
    pub format: u32,
    pub swizzle: u32,
    /// Offset of the pixel data in the decoded resource.
    pub data: usize,
}

const VIRTUAL: u64 = 0x5000_0000;
const PHYSICAL: u64 = 0x6000_0000;

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}

fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

/// The textures of a decoded dictionary; `virtual_size` is the resource's
/// virtual part (the entry's size), where the pixels start.
pub fn dictionary(b: &[u8], virtual_size: usize) -> Result<Vec<Texture>, String> {
    let end = virtual_size.min(b.len());
    let virt = |p: u64| (p & 0xf000_0000 == VIRTUAL).then(|| (p - VIRTUAL) as usize).filter(|&o| o < end);
    let list = u64_at(b, 0x30).and_then(virt).ok_or("dictionary without a texture list")?;
    let count = u16_at(b, 0x38).ok_or("truncated dictionary")? as usize;
    let hashes = u64_at(b, 0x20).and_then(virt).filter(|_| u16_at(b, 0x28) == Some(count as u16));
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let t = u64_at(b, list + 8 * i).and_then(virt).ok_or("invalid texture pointer")?;
        let h = b.get(t..t + 0x48).ok_or("truncated texture")?;
        // Names are not kept, only their hashes, in a list beside.
        let hash = hashes.and_then(|o| b.get(o + 4 * i..o + 4 * i + 4)).map(|h| u32::from_le_bytes(h.try_into().unwrap()));
        let data = u64_at(h, 0x18).unwrap();
        if data & 0xf000_0000 != PHYSICAL {
            return Err("texture data outside the physical part".into());
        }
        out.push(Texture {
            hash,
            width: u16_at(h, 0x38).unwrap() as u32,
            height: u16_at(h, 0x3a).unwrap() as u32,
            depth: u16_at(h, 0x3c).unwrap().max(1) as u32,
            shape: match h[0x3e] {
                2 => Shape::Cube,
                3 => Shape::Volume,
                _ => Shape::Flat,
            },
            format: h[0x3f] as u32,
            swizzle: h[0x40] as u32,
            mips: (u16_at(h, 0x42).unwrap() as u32).max(1),
            data: virtual_size + (data - PHYSICAL) as usize,
        });
    }
    Ok(out)
}

/// How a DXGI format stores texels.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Codec {
    Bc1,
    Bc2,
    Bc3,
    Bc4,
    Bc5,
    Bc6,
    Bc7,
    Rgba8,
    Bgra8,
    R8,
    Rg8,
    R16,
}

impl Codec {
    pub fn of(dxgi: u32) -> Option<Codec> {
        Some(match dxgi {
            70..=72 => Codec::Bc1,
            73..=75 => Codec::Bc2,
            76..=78 => Codec::Bc3,
            79..=81 => Codec::Bc4,
            82..=84 => Codec::Bc5,
            94..=96 => Codec::Bc6,
            97..=99 => Codec::Bc7,
            27..=32 => Codec::Rgba8,
            87 | 88 | 90..=93 => Codec::Bgra8,
            60..=65 => Codec::R8,
            48..=52 => Codec::Rg8,
            53..=59 => Codec::R16,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Codec::Bc1 => "BC1",
            Codec::Bc2 => "BC2",
            Codec::Bc3 => "BC3",
            Codec::Bc4 => "BC4",
            Codec::Bc5 => "BC5",
            Codec::Bc6 => "BC6H",
            Codec::Bc7 => "BC7",
            Codec::Rgba8 => "RGBA8",
            Codec::Bgra8 => "BGRA8",
            Codec::R8 => "R8",
            Codec::Rg8 => "RG8",
            Codec::R16 => "R16",
        }
    }

    /// Texels per element side.
    pub(crate) fn block(self) -> u32 {
        match self {
            Codec::Rgba8 | Codec::Bgra8 | Codec::R8 | Codec::Rg8 | Codec::R16 => 1,
            _ => 4,
        }
    }

    pub(crate) fn element_bytes(self) -> u32 {
        match self {
            Codec::Bc1 | Codec::Bc4 => 8,
            Codec::Rgba8 | Codec::Bgra8 => 4,
            Codec::R8 => 1,
            Codec::Rg8 | Codec::R16 => 2,
            _ => 16,
        }
    }
}

/// Micro tile (256 bytes) patterns by log2 of the element size: for each
/// address bit, the element coordinate bit it takes, `--` for bits inside
/// an element. Thin `S` and `D` modes, from addrlib's
/// `GFX10_SW_256_S_RBPLUS` and `GFX10_SW_256_D_RBPLUS`; larger blocks add
/// bits Y, X in turn.
const MICRO: [[&[u8; 16]; 5]; 2] = [
    [b"x0x1x2x3y0y1y2y3", b"--x0x1x2y0y1y2x3", b"----x0x1y0y1y2x2", b"------x0y0y1x1x2", b"--------y0y1x0x1"],
    [b"x0x1x2y1y0y2x3y3", b"--x0x1x2y0y1y2x3", b"----x0x1y0y1x2y2", b"------x0y0x1x2y1", b"--------x0y0x1y1"],
];

/// 256-byte micro tile size in elements, by log2 of the element size.
const MICRO_DIM: [[u32; 2]; 5] = [[16, 16], [16, 8], [8, 8], [8, 4], [4, 4]];

/// Where one mip's elements are in the pixel data.
pub struct Layout {
    /// Elements across and down.
    pub cols: u32,
    pub rows: u32,
    pub element_bytes: u32,
    /// Where the mip (or the tail block holding it) starts.
    base: usize,
    /// From one layer to the next.
    layer_bytes: usize,
    kind: Kind,
}

enum Kind {
    /// Plain rows, `pitch` bytes apart.
    Linear { pitch: usize },
    /// Blocks of `1 << log2` bytes, `dim` elements wide and high, `per_row`
    /// to a row; `at` shifts a mip inside the mip tail.
    Tiled { log2: u32, dim: [u32; 2], per_row: u32, x_bits: Vec<u32>, y_bits: Vec<u32>, at: [u32; 2] },
}

/// Elements along a side of mip `i` for placement: addrlib halves mip 0's
/// elements rounding up.
fn padded(texels: u32, i: u32, block: u32) -> u32 {
    texels.max(1).div_ceil(block).div_ceil(1 << i)
}

impl Layout {
    /// Plain rows packed one after another, mip 0 first (a guess for PC).
    pub fn linear(t: &Texture, c: Codec) -> Layout {
        let (cols, rows) = (t.width.div_ceil(c.block()), t.height.div_ceil(c.block()));
        let layer_bytes = (cols * rows * c.element_bytes()) as usize;
        Layout { cols, rows, element_bytes: c.element_bytes(), base: 0, layer_bytes, kind: Kind::Linear { pitch: (cols * c.element_bytes()) as usize } }
    }

    /// Mip 0 in the tiled layout `t`'s swizzle mode names.
    pub fn tiled(t: &Texture, c: Codec) -> Result<Layout, String> {
        Layout::level(t, c, 0)
    }

    /// The same mip in layer `n` of an array or cube map.
    pub fn layer(mut self, n: u32) -> Layout {
        self.base += n as usize * self.layer_bytes;
        self
    }

    /// Mip `level` of the first layer in that layout.
    pub fn level(t: &Texture, c: Codec, level: u32) -> Result<Layout, String> {
        let log2 = match t.swizzle {
            0 => 0,
            1 | 2 => 8,
            5 | 6 => 12,
            9 | 10 => 16,
            s => return Err(format!("tiling mode {s} not supported yet")),
        };
        let display = matches!(t.swizzle, 2 | 6 | 10);
        let (eb, b) = (c.element_bytes(), c.block());
        if t.width == 0 || t.height == 0 || t.width > 16384 || t.height > 16384 || t.mips > 16 || level >= t.mips.max(1) {
            return Err("invalid size".into());
        }
        if t.shape == Shape::Volume && log2 != 0 {
            return Err("volume textures are not supported yet".into());
        }
        let (cols, rows) = ((t.width >> level).max(1).div_ceil(b), (t.height >> level).max(1).div_ceil(b));
        if log2 == 0 {
            // HwlComputeSurfaceInfoLinear: rows aligned to 256 bytes, mips
            // smallest first.
            let align = 256 / eb;
            let row_bytes = |i: u32| padded(t.width, i, b).next_multiple_of(align) as usize * eb as usize;
            let bytes = |i: u32| row_bytes(i) * padded(t.height, i, b) as usize;
            let base = (level + 1..t.mips).map(bytes).sum();
            let layer_bytes = (0..t.mips.max(1)).map(bytes).sum();
            return Ok(Layout { cols, rows, element_bytes: eb, base, layer_bytes, kind: Kind::Linear { pitch: row_bytes(level) } });
        }
        let e_log2 = eb.trailing_zeros();
        // ComputeThinBlockDimension, one sample.
        let elems = log2 - e_log2;
        let w = (elems + 1) / 2;
        let dim = [1u32 << w, 1u32 << (elems - w)];
        // The address bit each coordinate bit lands on.
        let micro = MICRO[display as usize][e_log2 as usize];
        let (mut x_bits, mut y_bits) = (vec![0u32; 4], vec![0u32; 4]);
        let (mut nx, mut ny) = (0, 0);
        for bit in 0..8u32 {
            let (axis, i) = (micro[2 * bit as usize], (micro[2 * bit as usize + 1].wrapping_sub(b'0')) as usize);
            match axis {
                b'x' => {
                    x_bits[i] = bit;
                    nx += 1;
                }
                b'y' => {
                    y_bits[i] = bit;
                    ny += 1;
                }
                _ => {}
            }
        }
        x_bits.truncate(nx);
        y_bits.truncate(ny);
        for (bit, y) in (8..log2).zip([true, false].into_iter().cycle()) {
            if y { y_bits.push(bit) } else { x_bits.push(bit) }
        }
        // The mip tail: the smallest mips share one block, at offset 0;
        // then the others, smallest first, mip 0 last.
        let tail_max = [dim[0] >> 1, dim[1]];
        let max_in_tail = match log2 {
            8 => 0,
            9..=11 => 1 + (1 << (log2 - 9)),
            e => e - 4,
        };
        let mut first_tail = t.mips;
        let mut sizes = Vec::new();
        if t.mips > 1 {
            for i in 0..t.mips {
                let (pw, ph) = (padded(t.width, i, b), padded(t.height, i, b));
                if pw <= tail_max[0] && ph <= tail_max[1] && t.mips - i <= max_in_tail {
                    first_tail = i;
                    break;
                }
                sizes.push(pw.next_multiple_of(dim[0]) as usize * ph.next_multiple_of(dim[1]) as usize * eb as usize);
            }
        }
        let tail = if first_tail < t.mips { 1usize << log2 } else { 0 };
        let layer_bytes = if t.mips > 1 {
            tail + sizes.iter().sum::<usize>()
        } else {
            // A lone mip has whole tiles of its own, however small.
            padded(t.width, 0, b).next_multiple_of(dim[0]) as usize * padded(t.height, 0, b).next_multiple_of(dim[1]) as usize * eb as usize
        };
        let tiled = |base, per_row, at| Layout { cols, rows, element_bytes: eb, base, layer_bytes, kind: Kind::Tiled { log2, dim, per_row, x_bits: x_bits.clone(), y_bits: y_bits.clone(), at } };
        if level >= first_tail {
            // A mip in the tail: its position from the bits of its offset there.
            let m = max_in_tail - 1 - (level - first_tail);
            let off = if m > 6 { 16u32 << m } else { m << 8 };
            let bits = |from: u32| -> u32 { (0..6).map(|k| ((off >> (from + 2 * k)) & 1) << k).sum() };
            let (mut x, mut y) = (bits(9), bits(8));
            if log2 & 1 != 0 {
                std::mem::swap(&mut x, &mut y);
                if e_log2 & 1 != 0 {
                    y = (y << 1) | (x & 1);
                    x >>= 1;
                }
            }
            let md = MICRO_DIM[e_log2 as usize];
            return Ok(tiled(0, 1, [x * md[0], y * md[1]]));
        }
        let base = tail + sizes.iter().skip(level as usize + 1).sum::<usize>();
        Ok(tiled(base, padded(t.width, level, b).next_multiple_of(dim[0]) / dim[0], [0, 0]))
    }

    pub fn byte_len(&self) -> usize { self.layer_bytes }

    /// End of the last used element, excluding padding after this mip.
    pub fn data_end(&self) -> Option<usize> {
        // Tile order and the interleaved bits within a tile both increase
        // along either axis, so the lower-right element has the highest offset.
        let last = self.address(self.cols.checked_sub(1)?, self.rows.checked_sub(1)?);
        last.checked_add(self.element_bytes as usize)
    }

    /// Byte offset of element (x, y) of the mip in the pixel data.
    pub fn address(&self, x: u32, y: u32) -> usize {
        match &self.kind {
            Kind::Linear { pitch } => self.base + y as usize * pitch + (x * self.element_bytes) as usize,
            Kind::Tiled { log2, dim, per_row, x_bits, y_bits, at } => {
                let (x, y) = (x + at[0], y + at[1]);
                let block = (y / dim[1]) as usize * *per_row as usize + (x / dim[0]) as usize;
                let (ix, iy) = (x % dim[0], y % dim[1]);
                let mut a = 0usize;
                for (i, &bit) in x_bits.iter().enumerate() {
                    a |= (((ix >> i) & 1) as usize) << bit;
                }
                for (i, &bit) in y_bits.iter().enumerate() {
                    a |= (((iy >> i) & 1) as usize) << bit;
                }
                self.base + (block << log2) + a
            }
        }
    }
}

/// The blue of a tangent-space normal from its red and green: what makes the
/// vector one long, pointing out of the surface.
pub fn normal_blue(r: u8, g: u8) -> u8 {
    let (x, y) = (r as f32 / 127.5 - 1., g as f32 / 127.5 - 1.);
    ((1. - x * x - y * y).max(0.).sqrt() * 127.5 + 127.5) as u8
}

/// Raw detiled elements of one mip level, in row-major order (`cols * rows * element_bytes`).
/// For block-compressed textures (BC1–BC7) this yields GPU-ready compressed blocks directly.
pub fn detile_raw(pixels: &[u8], layout: &Layout) -> Result<Vec<u8>, String> {
    let eb = layout.element_bytes as usize;
    let cols = layout.cols as usize;
    let rows = layout.rows as usize;
    let mut out = vec![0u8; cols.checked_mul(rows).and_then(|n| n.checked_mul(eb)).ok_or("texture size overflow")?];
    for y in 0..layout.rows {
        let row_dst = y as usize * cols * eb;
        for x in 0..layout.cols {
            let a = layout.address(x, y);
            let src = pixels.get(a..a + eb).ok_or_else(|| "truncated pixel data".to_string())?;
            let dst = row_dst + x as usize * eb;
            out[dst..dst + eb].copy_from_slice(src);
        }
    }
    Ok(out)
}

/// Raw detiled mip chain from `start_level` down to the smallest mip in `t`.
/// Each entry is `(mip_width, mip_height, detiled_bytes)`.
pub fn detile_mip_chain(
    pixels: &[u8],
    t: &Texture,
    c: Codec,
    start_level: u32,
) -> Result<Vec<(u32, u32, Vec<u8>)>, String> {
    let mips = t.mips.max(1);
    if start_level >= mips {
        return Err("mip level out of range".into());
    }
    let mut chain = Vec::with_capacity((mips - start_level) as usize);
    for level in start_level..mips {
        let layout = Layout::level(t, c, level)?;
        let bytes = detile_raw(pixels, &layout)?;
        let w = (t.width >> level).max(1);
        let h = (t.height >> level).max(1);
        chain.push((w, h, bytes));
        if w == 1 && h == 1 {
            break;
        }
    }
    Ok(chain)
}

/// Mip 0 of a BC6H texture as linear RGB floats, `width` × `height`.
pub fn picture_hdr(pixels: &[u8], t: &Texture, layout: &Layout) -> Result<Vec<f32>, String> {
    let (w, h) = (t.width as usize, t.height as usize);
    let mut out = vec![0f32; w * h * 3];
    let mut half = [0u16; 4 * 4 * 3];
    for by in 0..layout.rows {
        for bx in 0..layout.cols {
            let a = layout.address(bx, by);
            let e = pixels.get(a..a + 16).ok_or_else(|| "truncated pixel data".to_string())?;
            bcdec_rs::bc6h_half(e, &mut half, 12, t.format == 96);
            for py in 0..4 {
                for px in 0..4 {
                    let (x, y) = (bx as usize * 4 + px, by as usize * 4 + py);
                    if x < w && y < h {
                        for ch in 0..3 {
                            out[(y * w + x) * 3 + ch] = f16_to_f32(half[(py * 4 + px) * 3 + ch]);
                        }
                    }
                }
            }
        }
    }
    Ok(out)
}

/// Mip 0 as RGBA (8 bits a channel), `width` × `height`. A two-channel
/// normal map (BC5) comes with its blue rebuilt.
pub fn picture(pixels: &[u8], t: &Texture, c: Codec, layout: &Layout) -> Result<Vec<u8>, String> {
    picture_with(pixels, t, c, layout, true)
}

/// [`picture`], choosing whether a two-channel normal map (BC5) gets its
/// blue rebuilt (`blue`) or keeps it empty, as stored.
pub fn picture_with(pixels: &[u8], t: &Texture, c: Codec, layout: &Layout, blue: bool) -> Result<Vec<u8>, String> {
    let (w, h) = (t.width as usize, t.height as usize);
    let mut out = vec![0u8; w * h * 4];
    let eb = layout.element_bytes as usize;
    let elem = |x: u32, y: u32| -> Result<&[u8], String> {
        let a = layout.address(x, y);
        pixels.get(a..a + eb).ok_or_else(|| "truncated pixel data".to_string())
    };
    if c.block() == 1 {
        for y in 0..h {
            for x in 0..w {
                let e = elem(x as u32, y as u32)?;
                let px = match c {
                    Codec::Rgba8 => [e[0], e[1], e[2], e[3]],
                    Codec::Bgra8 => [e[2], e[1], e[0], e[3]],
                    Codec::R8 => [e[0], e[0], e[0], 255],
                    Codec::R16 => [e[1], e[1], e[1], 255],
                    _ => [e[0], e[1], 0, 255],
                };
                out[(y * w + x) * 4..][..4].copy_from_slice(&px);
            }
        }
        return Ok(out);
    }
    if c != Codec::Bc6 {
        use rayon::prelude::*;
        // Each row of blocks alone, at once.
        out.par_chunks_mut(w * 4 * 4).take(layout.rows as usize).enumerate().try_for_each(|(by, rows)| -> Result<(), String> {
            let mut block = [0u8; 4 * 4 * 4];
            let mut one = [0u8; 16];
            let mut two = [0u8; 32];
            for bx in 0..layout.cols {
                let e = elem(bx, by as u32)?;
                match c {
                    Codec::Bc1 => bcdec_rs::bc1(e, &mut block, 16),
                    Codec::Bc2 => bcdec_rs::bc2(e, &mut block, 16),
                    Codec::Bc3 => bcdec_rs::bc3(e, &mut block, 16),
                    Codec::Bc7 => bcdec_rs::bc7(e, &mut block, 16),
                    Codec::Bc4 => {
                        bcdec_rs::bc4(e, &mut one, 4, false);
                        for (i, &v) in one.iter().enumerate() {
                            block[i * 4..i * 4 + 4].copy_from_slice(&[v, v, v, 255]);
                        }
                    }
                    Codec::Bc5 => {
                        bcdec_rs::bc5(e, &mut two, 8, false);
                        for i in 0..16 {
                            // Normal maps: blue from the other two.
                            let (r, g) = (two[i * 2], two[i * 2 + 1]);
                            block[i * 4..i * 4 + 4].copy_from_slice(&[r, g, if blue { normal_blue(r, g) } else { 0 }, 255]);
                        }
                    }
                    _ => unreachable!(),
                }
                let x = bx as usize * 4;
                if x >= w {
                    break;
                }
                let n = 4 * (w - x).min(4);
                for (row, texels) in rows.chunks_exact_mut(w * 4).zip(block.chunks_exact(16)) {
                    row[x * 4..][..n].copy_from_slice(&texels[..n]);
                }
            }
            Ok(())
        })?;
        return Ok(out);
    }
    let mut half = [0u16; 4 * 4 * 3];
    let mut hdr = vec![0f32; w * h * 3];
    for by in 0..layout.rows {
        for bx in 0..layout.cols {
            let e = elem(bx, by)?;
            bcdec_rs::bc6h_half(e, &mut half, 12, t.format == 96);
            for py in 0..4 {
                for px in 0..4 {
                    let (x, y) = (bx as usize * 4 + px, by as usize * 4 + py);
                    if x < w && y < h {
                        for ch in 0..3 {
                            hdr[(y * w + x) * 3 + ch] = f16_to_f32(half[(py * 4 + px) * 3 + ch]).max(0.);
                        }
                    }
                }
            }
        }
    }
    // HDR: scaled so the brightest values (99th percentile) reach white,
    // then gamma.
    let mut sorted: Vec<f32> = hdr.iter().copied().filter(|v| v.is_finite()).collect();
    sorted.sort_by(f32::total_cmp);
    let top = sorted.get(sorted.len() * 99 / 100).copied().unwrap_or(1.).max(1e-6);
    for (i, px) in out.chunks_exact_mut(4).enumerate() {
        for ch in 0..3 {
            px[ch] = ((hdr[i * 3 + ch] / top).clamp(0., 1.).powf(1. / 2.2) * 255.) as u8;
        }
        px[3] = 255;
    }
    Ok(out)
}

/// Writes `rgba` (`width` × `height` of mip 0, 8 bits a channel) into
/// `pixels` as mip 0 of `t`, the other way from [`picture`].
pub fn write(pixels: &mut [u8], t: &Texture, c: Codec, layout: &Layout, rgba: &[u8]) -> Result<(), String> {
    let (w, h) = (t.width as usize, t.height as usize);
    if rgba.len() != w * h * 4 {
        return Err("picture size does not match the texture".into());
    }
    let eb = layout.element_bytes as usize;
    let mut put = |x: u32, y: u32, e: &[u8]| -> Result<(), String> {
        let a = layout.address(x, y);
        pixels.get_mut(a..a + eb).ok_or_else(|| "truncated pixel data".to_string())?.copy_from_slice(e);
        Ok(())
    };
    let n = c.block() as usize;
    for by in 0..layout.rows as usize {
        for bx in 0..layout.cols as usize {
            // Texels past the edge repeat the last row and column.
            let mut block: crate::encode::Block = [[0; 4]; 16];
            for (i, px) in block.iter_mut().enumerate().take(n * n) {
                let (x, y) = ((bx * n + i % n).min(w - 1), (by * n + i / n).min(h - 1));
                px.copy_from_slice(&rgba[(y * w + x) * 4..][..4]);
            }
            put(bx as u32, by as u32, &crate::encode::element(c, &block)?)?;
        }
    }
    Ok(())
}

/// Halves a picture (box filter), for the next mip.
pub fn halve(rgba: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    for y in 0..nh {
        for x in 0..nw {
            for c in 0..4 {
                let at = |xx: u32, yy: u32| rgba[((yy.min(h - 1) * w + xx.min(w - 1)) * 4 + c) as usize] as u32;
                let sum = at(2 * x, 2 * y) + at(2 * x + 1, 2 * y) + at(2 * x, 2 * y + 1) + at(2 * x + 1, 2 * y + 1);
                out[((y * nw + x) * 4 + c) as usize] = ((sum + 2) / 4) as u8;
            }
        }
    }
    (out, nw, nh)
}

/// Mip `level` of `t` described as a texture of its own: in the tiled
/// layouts the mips from `level` on are laid out as such a texture's.
pub fn mip(t: &Texture, level: u32) -> Texture {
    Texture {
        hash: t.hash,
        width: (t.width >> level).max(1),
        height: (t.height >> level).max(1),
        depth: t.depth,
        shape: t.shape,
        mips: t.mips - level,
        format: t.format,
        swizzle: t.swizzle,
        data: t.data,
    }
}

fn f16_to_f32(h: u16) -> f32 {
    let (s, e, m) = ((h >> 15) as u32, ((h >> 10) & 0x1f) as u32, (h & 0x3ff) as u32);
    let v = match e {
        0 => m as f32 / 1024. / 16384.,
        31 => f32::INFINITY,
        _ => (1. + m as f32 / 1024.) * 2f32.powi(e as i32 - 15),
    };
    if s == 1 { -v } else { v }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tex(w: u32, h: u32, mips: u32, swizzle: u32) -> Texture {
        Texture { hash: None, width: w, height: h, depth: 1, shape: Shape::Flat, mips, format: 77, swizzle, data: 0 }
    }

    #[test]
    fn two_channel_normals_rebuild_their_blue_only_when_asked() {
        // One BC5 block of zeros: red and green 0, a flat corner of the map.
        let t = Texture { hash: None, width: 4, height: 4, depth: 1, shape: Shape::Flat, mips: 1, format: 83, swizzle: 0, data: 0 };
        let c = Codec::of(83).unwrap();
        let layout = Layout::linear(&t, c);
        let px = [0u8; 16];
        let rebuilt = picture(&px, &t, c, &layout).unwrap();
        let bare = picture_with(&px, &t, c, &layout, false).unwrap();
        assert_eq!(rebuilt[2], normal_blue(0, 0));
        assert_eq!(bare[2], 0);
        // Red, green and alpha do not depend on it.
        assert_eq!((rebuilt[0], rebuilt[1], rebuilt[3]), (bare[0], bare[1], bare[3]));
    }

    #[test]
    fn mip0_follows_the_smaller_mips() {
        // 64×512 BC3, 5 mips, 4 KB blocks: tail 4 KB + mip 2 8 KB + mip 1
        // 16 KB, then mip 0 (32 KB): 60 KB in all, as in the game's data.
        let l = Layout::tiled(&tex(64, 512, 5, 5), Codec::Bc3).unwrap();
        assert_eq!(l.base, 0x7000);
        assert_eq!(l.address(0, 0), 0x7000);
        // 16-byte elements: 4×4 in a micro tile, y first.
        assert_eq!(l.address(0, 1), 0x7010);
        assert_eq!(l.address(1, 0), 0x7040);
        // 4 KB block of 16×16 elements; the next block across.
        assert_eq!(l.address(16, 0), 0x8000);
    }

    #[test]
    fn every_mip_has_its_own_place() {
        for (w, h, mips, swizzle) in [(64, 512, 5, 5), (256, 256, 9, 5), (1024, 512, 11, 9), (64, 64, 7, 0)] {
            let t = tex(w, h, mips, swizzle);
            let mut taken = std::collections::HashSet::new();
            for level in 0..mips {
                let l = Layout::level(&t, Codec::Bc3, level).unwrap();
                for y in 0..l.rows {
                    for x in 0..l.cols {
                        assert!(taken.insert(l.address(x, y)), "{w}×{h} mode {swizzle} mip {level} ({x}, {y})");
                    }
                }
            }
        }
    }

    #[test]
    fn mip_prefix_ends_at_the_max_element_offset() {
        for (w, h, mips, swizzle) in [(68, 513, 5, 5), (256, 256, 9, 5), (1024, 512, 11, 9), (97, 65, 7, 0)] {
            let texture = tex(w, h, mips, swizzle);
            for level in 0..mips {
                let layout = Layout::level(&texture, Codec::Bc3, level).unwrap();
                let max = (0..layout.rows)
                    .flat_map(|y| (0..layout.cols).map(move |x| (x, y)))
                    .map(|(x, y)| layout.address(x, y))
                    .max()
                    .unwrap();
                assert_eq!(layout.data_end(), Some(max + 16), "mode {swizzle} mip {level}");
            }
        }
    }

    #[test]
    fn layers_follow_one_another() {
        // Strides as the game's data has them: width, height, mips, bytes.
        for (w, h, mips, stride) in [(512, 512, 1, 0x40000), (512, 512, 8, 0x56000), (32, 32, 4, 0x1000), (32, 32, 1, 0x1000)] {
            let t = tex(w, h, mips, 5);
            let at = |n| Layout::tiled(&t, Codec::Bc3).unwrap().layer(n).address(0, 0);
            assert_eq!((at(1) - at(0), at(5) - at(0)), (stride, 5 * stride), "{w}×{h}, {mips} mips");
        }
        let volume = Texture { shape: Shape::Volume, ..tex(32, 32, 1, 5) };
        assert!(Layout::tiled(&volume, Codec::Bc3).is_err());
    }

    #[test]
    fn linear_rows() {
        let l = Layout::linear(&tex(8, 8, 1, 0), Codec::Bc1);
        assert_eq!(l.address(1, 1), 2 * 8 + 8);
    }
}
