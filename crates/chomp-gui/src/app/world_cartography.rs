use super::*;
use glam::Vec2;
use std::collections::BTreeMap;

pub(super) struct Cartography {
    pub image: Arc<RenderImage>,
    pub min: Vec2,
    pub max: Vec2,
    land: Vec<bool>,
    raster_width: u32,
    #[cfg(test)]
    triangles: usize,
}

impl Cartography {
    pub fn load(lib: &Library) -> Result<Self, String> {
        let mut archives = BTreeMap::<u32, Vec<&Asset>>::new();
        for asset in &lib.assets {
            if asset.format.starts_with("resource 0x4 ")
                && asset.size <= 8 << 20
                && asset.stored <= 8 << 20
            {
                archives.entry(asset.archive).or_default().push(asset);
            }
        }
        let mut layers = Vec::new();
        let mut min = Vec2::splat(f32::INFINITY);
        let mut max = Vec2::splat(f32::NEG_INFINITY);
        for assets in archives.into_values().filter(|assets| {
            // Probe representative dictionaries even when the archive name is a hash.
            let stride = (assets.len() / 8).max(1);
            assets.iter().step_by(stride).any(|asset| {
                decoded_resource(lib, asset).is_ok_and(|bytes| {
                    chomp_vfs::mesh::named_drawable_paths(&bytes, asset.size as usize)
                        .iter()
                        .any(|(name, _)| name.contains("maptile_") && layer_class(name).is_some())
                })
            })
        }) {
            for asset in assets {
                let Ok(bytes) = decoded_resource(lib, asset) else {
                    continue;
                };
                for (name, offset) in
                    chomp_vfs::mesh::named_drawable_paths(&bytes, asset.size as usize)
                {
                    let Some(class) = layer_class(name) else {
                        continue;
                    };
                    let Ok(mesh) = chomp_vfs::mesh::world_drawable(
                        &bytes,
                        asset.size as usize,
                        false,
                        Some(offset),
                    ) else {
                        continue;
                    };
                    if mesh.positions.iter().any(|p| {
                        !p[0].is_finite()
                            || !p[1].is_finite()
                            || p[0].abs() > 64_000.
                            || p[1].abs() > 64_000.
                    }) {
                        continue;
                    }
                    let xy: Vec<_> = mesh
                        .positions
                        .iter()
                        .map(|p| {
                            let xy = Vec2::new(p[0], p[1]);
                            min = min.min(xy);
                            max = max.max(xy);
                            xy
                        })
                        .collect();
                    let heights: Vec<_> = mesh.positions.iter().map(|p| p[2]).collect();
                    layers.push((class, xy, heights, mesh.indices));
                }
            }
        }
        if layers.is_empty() || !min.is_finite() || !max.is_finite() || !min.cmplt(max).all() {
            return Err(tr("Map cartography unavailable.").into());
        }
        let extent = max - min;
        let scale = 4096. / extent.max_element();
        let width = (extent.x * scale).ceil() as u32;
        let height = (extent.y * scale).ceil() as u32;
        let mut mask = vec![0u8; (width * height) as usize];
        let mut shade = vec![128u8; mask.len()];
        let mut triangles = 0;
        for (class, points, heights, indices) in layers {
            let points: Vec<_> = points
                .into_iter()
                .map(|p| Vec2::new(p.x - min.x, max.y - p.y) * scale)
                .collect();
            for triangle in indices.chunks_exact(3) {
                let [Some(&a), Some(&b), Some(&c)] = [
                    points.get(triangle[0] as usize),
                    points.get(triangle[1] as usize),
                    points.get(triangle[2] as usize),
                ] else {
                    continue;
                };
                let area = (b - a).perp_dot(c - a);
                if area.abs() <= f32::EPSILON {
                    continue;
                }
                let intensity = if matches!(class, 3 | 4) {
                    let z = |i: usize| heights[triangle[i] as usize] * scale;
                    let ab = (b - a).extend(z(1) - z(0));
                    let ac = (c - a).extend(z(2) - z(0));
                    let normal = ab.cross(ac).normalize_or_zero() * area.signum();
                    (128. + 43. * (-normal.x - normal.y)).clamp(70., 185.) as u8
                } else {
                    128
                };
                let lo = a.min(b).min(c).floor();
                let hi = a.max(b).max(c).ceil();
                for y in lo.y.max(0.) as u32..(hi.y as u32).min(height) {
                    for x in lo.x.max(0.) as u32..(hi.x as u32).min(width) {
                        let p = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
                        let u = (b - a).perp_dot(p - a) / area;
                        let v = (p - a).perp_dot(c - a) / area;
                        let i = (y * width + x) as usize;
                        if u >= 0. && v >= 0. && u + v <= 1. && class >= mask[i] {
                            mask[i] = class;
                            shade[i] = intensity;
                        }
                    }
                }
                triangles += 1;
            }
        }
        if triangles == 0 {
            return Err(tr("Map cartography unavailable.").into());
        }
        // Chomp's palette, in the BGRA layout GPUI expects from the renderer.
        let colors = [
            [100, 64, 35, 255],
            [129, 86, 46, 255],
            [157, 127, 78, 255],
            [106, 144, 111, 255],
            [133, 133, 148, 255],
            [200, 223, 230, 255],
        ];
        let land = mask.iter().map(|class| *class >= 3).collect();
        let bytes: Vec<_> = mask
            .into_iter()
            .zip(shade)
            .flat_map(|(class, light)| {
                let mut color = colors[class as usize];
                for value in &mut color[..3] {
                    *value = (u16::from(*value) * u16::from(light) / 128).min(255) as u8;
                }
                color
            })
            .collect();
        let picture = image::RgbaImage::from_raw(width, height, bytes)
            .ok_or_else(|| tr("Map cartography unavailable.").to_string())?;
        Ok(Self {
            image: Arc::new(RenderImage::new(vec![image::Frame::new(picture)])),
            min,
            max,
            land,
            raster_width: width,
            #[cfg(test)]
            triangles,
        })
    }

    pub fn is_land(&self, xy: Vec2) -> bool {
        let scale = 4096. / (self.max - self.min).max_element();
        let col = ((xy.x - self.min.x) * scale) as usize;
        let row = ((self.max.y - xy.y) * scale) as usize;
        col < self.raster_width as usize
            && self
                .land
                .get(row * self.raster_width as usize + col)
                .copied()
                .unwrap_or(false)
    }

    pub fn layout(&self, area: Bounds<Pixels>, center: Vec2, zoom: f32) -> (Bounds<Pixels>, f32) {
        let extent = self.max - self.min;
        let scale = (f32::from(area.size.width) / extent.x)
            .min(f32::from(area.size.height) / extent.y)
            .max(0.000001)
            * zoom;
        (self.layout_at_scale(area, center, scale), scale)
    }

    pub fn layout_at_scale(
        &self,
        area: Bounds<Pixels>,
        center: Vec2,
        scale: f32,
    ) -> Bounds<Pixels> {
        let extent = self.max - self.min;
        let offset = Vec2::new(self.min.x - center.x, center.y - self.max.y) * scale;
        let midpoint = area.center();
        Bounds::new(
            point(midpoint.x + px(offset.x), midpoint.y + px(offset.y)),
            size(px(extent.x * scale), px(extent.y * scale)),
        )
    }

    pub fn coordinate(
        &self,
        area: Bounds<Pixels>,
        center: Vec2,
        zoom: f32,
        p: gpui::Point<Pixels>,
    ) -> Vec2 {
        let (image, scale) = self.layout(area, center, zoom);
        Vec2::new(
            self.min.x + f32::from(p.x - image.origin.x) / scale,
            self.max.y - f32::from(p.y - image.origin.y) / scale,
        )
    }
}

fn layer_class(name: &str) -> Option<u8> {
    Some(if name.contains("_water_shallows") {
        2
    } else if name.contains("_water_routes") {
        1
    } else if name.contains("_water_") {
        0
    } else if name.contains("_terrain_") {
        3
    } else if name.contains("_buildings_") || name.contains("_building_") {
        4
    } else if name.contains("_routes_") || name.contains("_helipads_") {
        5
    } else {
        return None;
    })
}

#[test]
#[ignore = "requires a local RPF9 installation"]
fn map_cartography_from_install() {
    let install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    let index = chomp_vfs::index_with_saved_names(
        &install,
        &chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs()),
    );
    let mut lib = Library::build(install, index);
    for asset in &mut lib.assets {
        asset.dir = SharedString::from("renamed");
    }
    let start = std::time::Instant::now();
    let map = Cartography::load(&lib).expect("native cartography");
    println!(
        "Cartography: {} triangles, {:?} to {:?}, {:.2}s",
        map.triangles,
        map.min,
        map.max,
        start.elapsed().as_secs_f32()
    );
    assert!(map.triangles > 3_000_000);
    let pixels = map.image.as_bytes(0).unwrap();
    for color in [
        [106, 144, 111, 255],
        [133, 133, 148, 255],
        [200, 223, 230, 255],
    ] {
        assert!(
            pixels.chunks_exact(4).any(|p| p == color),
            "missing layer {color:?}"
        );
    }
    let viewport = Bounds::new(point(px(40.), px(80.)), size(px(1136.), px(625.)));
    let center = (map.min + map.max) * 0.5;
    let (image, scale) = map.layout(viewport, center, 2.);
    let world = Vec2::new(-5900., 5400.);
    let cursor = point(
        image.origin.x + px((world.x - map.min.x) * scale),
        image.origin.y + px((map.max.y - world.y) * scale),
    );
    assert!(map.coordinate(viewport, center, 2., cursor).distance(world) < 0.01);
    if let Some(path) = std::env::var_os("CHOMP_CARTOGRAPHY_IMAGE") {
        let dimensions = map.image.size(0);
        let mut rgba = pixels.to_vec();
        for pixel in rgba.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        image::RgbaImage::from_raw(dimensions.width.0 as u32, dimensions.height.0 as u32, rgba)
            .unwrap()
            .save(path)
            .unwrap();
    }
}
