//! PAMH: terrain heightmaps ("HMAP" read backwards), the tiles under
//! `levels/<map>/terrain/heightmap` and the map's fallback heightmap.
//!
//! Layout (little-endian):
//! - 0x00 "PAMH", u16 version, u16, u32 hash, u16 width, u16 height
//! - 0x10 bounds: min x, y, z then max x, y, z (f32, meters)
//! - 0x28 u32 size of the row table and the cells
//! - 0x2c one row per line of cells: u16 first column, u16 count, u32 start
//! - then two layers of width × height bytes: the highest and the lowest
//!   ground in each cell, 0..=255 over min z..max z.

pub struct Heightmap {
    pub width: usize,
    pub height: usize,
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub high: Vec<u8>,
    pub low: Vec<u8>,
}

pub fn is_pamh(b: &[u8]) -> bool {
    b.starts_with(b"PAMH")
}

pub fn parse(b: &[u8]) -> Result<Heightmap, String> {
    if !is_pamh(b) || b.len() < 0x2c {
        return Err("não é PAMH".into());
    }
    let u16_at = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as usize;
    let f32_at = |o: usize| f32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let (width, height) = (u16_at(12), u16_at(14));
    let cells = width * height;
    let base = 0x2c + 8 * height;
    if cells == 0 || b.len() < base + 2 * cells {
        return Err(format!("PAMH {width}×{height} cortado"));
    }
    Ok(Heightmap {
        width,
        height,
        min: [f32_at(16), f32_at(20), f32_at(24)],
        max: [f32_at(28), f32_at(32), f32_at(36)],
        high: b[base..base + cells].to_vec(),
        low: b[base + cells..base + 2 * cells].to_vec(),
    })
}

impl Heightmap {
    /// A cell's value in meters.
    pub fn meters(&self, v: u8) -> f32 {
        self.min[2] + v as f32 / 255. * (self.max[2] - self.min[2])
    }

    /// The highest ground, lowest and highest, in meters.
    pub fn range(&self) -> (f32, f32) {
        let lo = self.high.iter().copied().min().unwrap_or(0);
        let hi = self.high.iter().copied().max().unwrap_or(0);
        (self.meters(lo), self.meters(hi))
    }

    /// The highest ground as an RGBA picture, `scale` pixels a cell: water
    /// in blues, land in grays brightening with height.
    pub fn picture(&self, scale: usize) -> (usize, usize, Vec<u8>) {
        let (w, h) = (self.width * scale, self.height * scale);
        let top = self.max[2].max(1.);
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let m = self.meters(self.high[(y / scale) * self.width + x / scale]);
                let px = if m <= 0.5 {
                    let d = (-m / self.min[2].abs().max(1.)).clamp(0., 1.);
                    [(30. - 20. * d) as u8, (70. - 40. * d) as u8, (120. - 50. * d) as u8, 255]
                } else {
                    let g = (60. + 195. * (m / top).clamp(0., 1.).sqrt()) as u8;
                    [g, g, g, 255]
                };
                out[(y * w + x) * 4..][..4].copy_from_slice(&px);
            }
        }
        (w, h, out)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_a_tile() {
        let mut b = b"PAMH\x01\x33\x00\x00\x00\x00\x00\x00\x02\x00\x02\x00".to_vec();
        for f in [0f32, 0., -100., 10., 10., 155.] {
            b.extend(f.to_le_bytes());
        }
        b.extend(24u32.to_le_bytes());
        for r in 0..2u32 {
            b.extend([0, 0, 2, 0]);
            b.extend((r * 2).to_le_bytes());
        }
        b.extend([0, 255, 100, 110, 0, 0, 0, 0]);
        let m = super::parse(&b).unwrap();
        assert_eq!((m.width, m.height), (2, 2));
        assert_eq!(m.high, [0, 255, 100, 110]);
        assert_eq!(m.meters(255), 155.);
        assert_eq!(m.meters(100), 0.);
        assert_eq!(m.picture(2).2.len(), 4 * 4 * 4);
    }
}
