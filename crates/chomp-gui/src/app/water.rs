//! What the water is like where the camera is: the game's water fog atlas,
//! grid tiles of extinction and scattering per metre laid out by the atlas's
//! own `GridAtlasInfo` files.

use super::*;
use super::game_data::{TextFiles, attribute, elements};
use chomp_render::WaterOptics;
use glam::Vec2;
use std::sync::Mutex;

/// Texels around the camera averaged into its water, about 60 m each way.
const REACH_METRES: f32 = 60.;

/// One grid atlas (`GridAtlasInfo`): square tiles over a rectangle of the
/// world, each a dictionary `<prefix><row * columns + column>` holding the
/// texture `<suffix>`; rows run south from the north edge.
#[derive(Clone, Debug, PartialEq)]
struct Grid {
    prefix: String,
    texture: u32,
    west: f32,
    north: f32,
    tile: f32,
    columns: u32,
    rows: u32,
}

impl Grid {
    /// The atlas described by a `GridAtlasInfo` file whose client system is
    /// `system`.
    fn find(text: &TextFiles, system: &str) -> Option<Self> {
        let (_, xml) = text.with_root("GridAtlasInfo").find(|(_, xml)| {
            elements(xml, "clientSystemName").first() == Some(&system)
                && elements(xml, "type").first() == Some(&"GS_TYPE_2D_TEXTURE_ATLAS")
        })?;
        Self::parse(xml)
    }

    fn parse(xml: &str) -> Option<Self> {
        let first = |tag| elements(xml, tag).first().map(|s| s.to_string());
        let (width, height, tile) =
            (attribute(xml, "width", "value")?, attribute(xml, "height", "value")?, attribute(xml, "tileSize", "value")?);
        // The origin is the middle of the grid.
        let (x, y) = (attribute(xml, "origin", "x")?, attribute(xml, "origin", "y")?);
        let (prefix, suffix) = (first("tileTextureNamePrefix")?, first("tileTextureNameSuffix")?);
        (tile > 0.).then(|| Self {
            prefix,
            texture: chomp_vfs::rpf9::joaat(&suffix),
            west: x - width / 2.,
            north: y + height / 2.,
            tile,
            columns: (width / tile).round() as u32,
            rows: (height / tile).round() as u32,
        })
    }
}

/// One plane of one tile: its side in texels and RGB per texel.
struct Plane {
    side: usize,
    rgb: Vec<f32>,
}

/// The water fog atlas: scattering (`waterfogatlas`) and extinction
/// (`waterfogatlas2`), both per metre; the weather's timecycle scales each
/// colour channel of them.
#[derive(Default)]
pub(super) struct WaterAtlas {
    grids: Option<[Grid; 2]>,
    by_hash: HashMap<u64, usize>,
    decoded: Mutex<HashMap<(usize, u32), Option<Arc<Plane>>>>,
}

impl WaterAtlas {
    pub fn load(lib: &Library, text: &TextFiles) -> Self {
        let grids = Grid::find(text, "waterfogatlas").zip(Grid::find(text, "waterfogatlas2"));
        let by_hash = if grids.is_some() {
            lib.assets.iter().enumerate().filter_map(|(i, a)| Some((a.hash64?, i))).collect()
        } else {
            HashMap::new()
        };
        Self { grids: grids.map(|(e, s)| [e, s]), by_hash, decoded: Mutex::default() }
    }

    fn plane(&self, lib: &Library, which: usize, n: u32) -> Option<Arc<Plane>> {
        if let Some(done) = self.decoded.lock().unwrap().get(&(which, n)) {
            return done.clone();
        }
        let grid = &self.grids.as_ref()?[which];
        let decode = || -> Option<Plane> {
            let asset = &lib.assets[*self.by_hash.get(&chomp_vfs::rpf9::hash64(&format!("{}{n}", grid.prefix)))?];
            let data = decoded_resource(lib, asset).ok()?;
            let textures = chomp_vfs::texture::dictionary(&data, asset.size as usize).ok()?;
            let t = textures.iter().find(|t| t.hash == Some(grid.texture))?;
            let c = chomp_vfs::texture::Codec::of(t.format)?;
            if c != chomp_vfs::texture::Codec::Bc6 || t.width != t.height {
                return None;
            }
            let layout = chomp_vfs::texture::Layout::tiled(t, c).ok()?;
            let rgb = chomp_vfs::texture::picture_hdr(data.get(t.data..)?, t, &layout).ok()?;
            Some(Plane { side: t.width as usize, rgb })
        };
        let plane = decode().map(Arc::new);
        self.decoded.lock().unwrap().insert((which, n), plane.clone());
        plane
    }

    /// Mean RGB of one plane within [`REACH_METRES`] of `at`.
    fn mean(&self, lib: &Library, which: usize, at: Vec2) -> Option<[f32; 3]> {
        let grid = &self.grids.as_ref()?[which];
        let (gx, gy) = ((at.x - grid.west) / grid.tile, (grid.north - at.y) / grid.tile);
        let (column, row) = (gx.floor() as i64, gy.floor() as i64);
        if !(0..grid.columns as i64).contains(&column) || !(0..grid.rows as i64).contains(&row) {
            return None;
        }
        let side = self.plane(lib, which, row as u32 * grid.columns + column as u32)?.side as f32;
        let texel = grid.tile / side;
        let reach = (REACH_METRES / texel).round() as i64;
        let (cx, cy) = ((gx * side) as i64, (gy * side) as i64);
        let side = side as i64;
        let mut sum = [0f64; 3];
        let mut count = 0;
        for y in cy - reach..=cy + reach {
            for x in cx - reach..=cx + reach {
                let (column, row) = (x.div_euclid(side), y.div_euclid(side));
                if !(0..grid.columns as i64).contains(&column) || !(0..grid.rows as i64).contains(&row) {
                    continue;
                }
                let Some(plane) = self.plane(lib, which, row as u32 * grid.columns + column as u32) else { continue };
                if plane.side as i64 != side {
                    continue;
                }
                let at = (y.rem_euclid(side) * side + x.rem_euclid(side)) as usize * 3;
                for (s, v) in sum.iter_mut().zip(&plane.rgb[at..at + 3]) {
                    *s += f64::from(*v);
                }
                count += 1;
            }
        }
        (count > 0).then(|| sum.map(|s| (s / count as f64) as f32))
    }

    /// The water around `at`, or None outside the atlas.
    pub fn optics(&self, lib: &Library, at: Vec2) -> Option<WaterOptics> {
        Some(WaterOptics { scattering: self.mean(lib, 0, at)?, extinction: self.mean(lib, 1, at)? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_layout_comes_from_its_info_file() {
        let xml = "<GridAtlasInfo><type>GS_TYPE_2D_TEXTURE_ATLAS</type>            <tileTextureNamePrefix>fog-</tileTextureNamePrefix><tileTextureNameSuffix>fog</tileTextureNameSuffix>            <origin x=\"-5120.0\" y=\"7680.0\" z=\"0.0\" /><width value=\"16384\" />            <height value=\"33792\" /><tileSize value=\"512\" /></GridAtlasInfo>";
        let grid = Grid::parse(xml).unwrap();
        assert_eq!((grid.west, grid.north, grid.columns, grid.rows), (-13312., 24576., 32, 66));
        assert_eq!(grid.prefix, "fog-");
        assert_eq!(grid.texture, chomp_vfs::rpf9::joaat("fog"));
    }
}
