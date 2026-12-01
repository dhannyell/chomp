use super::*;
use glam::{Vec2, Vec3};
use std::collections::BTreeMap;

// Chomp's palette, in the BGRA layout GPUI expects from the renderer.
const COLORS: [[u8; 4]; 6] = [
    [100, 64, 35, 255],
    [129, 86, 46, 255],
    [157, 127, 78, 255],
    [106, 144, 111, 255],
    [133, 133, 148, 255],
    [200, 223, 230, 255],
];

struct MapMesh {
    class: u8,
    lo: Vec3,
    hi: Vec3,
    vertices: Vec<Vec3>,
    indices: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct DetailView {
    pub center: Vec2,
    pub scale: f32,
    pub width: u32,
    pub height: u32,
    pub tilted: bool,
}

impl DetailView {
    fn axes(self) -> (f32, f32) {
        if self.tilted {
            0.52f32.sin_cos()
        } else {
            (0., 1.)
        }
    }

    pub fn project(self, world: Vec3) -> Vec3 {
        let (sin, cos) = self.axes();
        let dy = world.y - self.center.y;
        Vec3::new(
            (world.x - self.center.x) * self.scale + self.width as f32 * 0.5,
            (-dy * cos - world.z * sin) * self.scale + self.height as f32 * 0.5,
            world.z * cos - dy * sin,
        )
    }

    fn unproject(self, pixel: Vec2, depth: f32) -> Vec2 {
        let (sin, cos) = self.axes();
        let relative =
            (pixel - Vec2::new(self.width as f32, self.height as f32) * 0.5) / self.scale;
        self.center + Vec2::new(relative.x, -relative.y * cos - depth * sin)
    }
}

pub(super) struct CartographyDetail {
    pub view: DetailView,
    pub image: Arc<RenderImage>,
    depth: Vec<f32>,
}

impl CartographyDetail {
    pub fn position(&self, pixel: Vec2) -> Option<Vec2> {
        let x = pixel.x.floor();
        let y = pixel.y.floor();
        if x < 0. || y < 0. || x >= self.view.width as f32 || y >= self.view.height as f32 {
            return None;
        }
        let depth = self
            .depth
            .get((y as u32 * self.view.width + x as u32) as usize)
            .copied()?;
        depth.is_finite().then(|| self.view.unproject(pixel, depth))
    }
}

pub(super) struct Cartography {
    pub image: Arc<RenderImage>,
    pub min: Vec2,
    pub max: Vec2,
    land: Vec<bool>,
    raster_width: u32,
    meshes: Vec<MapMesh>,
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
        let mut meshes = Vec::new();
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
                    let vertices: Vec<_> =
                        mesh.positions.into_iter().map(Vec3::from_array).collect();
                    if vertices.is_empty()
                        || vertices
                            .iter()
                            .any(|p| !p.z.is_finite() || p.z.abs() > 10_000.)
                    {
                        continue;
                    }
                    let (lo, hi) = vertices.iter().fold(
                        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                        |(lo, hi), &p| (lo.min(p), hi.max(p)),
                    );
                    min = min.min(lo.truncate());
                    max = max.max(hi.truncate());
                    meshes.push(MapMesh {
                        class,
                        lo,
                        hi,
                        vertices,
                        indices: mesh.indices,
                    });
                }
            }
        }
        if meshes.is_empty() || !min.is_finite() || !max.is_finite() || !min.cmplt(max).all() {
            return Err(tr("Map cartography unavailable.").into());
        }
        let extent = max - min;
        let scale = 2048. / extent.max_element();
        let width = (extent.x * scale).ceil() as u32;
        let height = (extent.y * scale).ceil() as u32;
        let mut mask = vec![0u8; (width * height) as usize];
        let mut shade = vec![128u8; mask.len()];
        let mut triangles = 0;
        for mesh in &meshes {
            let class = mesh.class;
            let points: Vec<_> = mesh
                .vertices
                .iter()
                .map(|p| Vec2::new(p.x - min.x, max.y - p.y) * scale)
                .collect();
            let indices = &mesh.indices;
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
                    let z = |i: usize| mesh.vertices[triangle[i] as usize].z * scale;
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
        let land = mask.iter().map(|class| *class >= 3).collect();
        let bytes: Vec<_> = mask
            .into_iter()
            .zip(shade)
            .flat_map(|(class, light)| {
                let mut color = COLORS[class as usize];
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
            meshes,
            #[cfg(test)]
            triangles,
        })
    }

    pub fn detail(&self, view: DetailView) -> CartographyDetail {
        let mut pixels = vec![COLORS[0]; (view.width * view.height) as usize];
        let mut depth = vec![f32::NEG_INFINITY; pixels.len()];
        let mut priorities = vec![0u8; pixels.len()];
        for mesh in &self.meshes {
            let corners = [
                view.project(mesh.lo),
                view.project(mesh.hi),
                view.project(Vec3::new(mesh.lo.x, mesh.lo.y, mesh.hi.z)),
                view.project(Vec3::new(mesh.hi.x, mesh.hi.y, mesh.lo.z)),
            ];
            let (lo, hi) = corners.into_iter().fold(
                (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                |(lo, hi), p| (lo.min(p), hi.max(p)),
            );
            if hi.x < 0. || hi.y < 0. || lo.x >= view.width as f32 || lo.y >= view.height as f32 {
                continue;
            }
            let points: Vec<_> = mesh.vertices.iter().map(|&p| view.project(p)).collect();
            for tri in mesh.indices.chunks_exact(3) {
                let [Some(&a), Some(&b), Some(&c)] = [
                    points.get(tri[0] as usize),
                    points.get(tri[1] as usize),
                    points.get(tri[2] as usize),
                ] else {
                    continue;
                };
                let ab = b.truncate() - a.truncate();
                let ac = c.truncate() - a.truncate();
                let area = ab.perp_dot(ac);
                if area.abs() < 0.0001 {
                    continue;
                }
                let lo = a.min(b).min(c).floor();
                let hi = a.max(b).max(c).ceil();
                let normal = (mesh.vertices[tri[1] as usize] - mesh.vertices[tri[0] as usize])
                    .cross(mesh.vertices[tri[2] as usize] - mesh.vertices[tri[0] as usize])
                    .normalize_or_zero();
                let mut color = COLORS[mesh.class as usize];
                if matches!(mesh.class, 3 | 4) {
                    let light = (0.63 + 0.47 * normal.dot(Vec3::new(-0.35, -0.45, 0.82)).abs())
                        .clamp(0.63, 1.1);
                    for channel in &mut color[..3] {
                        *channel = (f32::from(*channel) * light) as u8;
                    }
                }
                for y in lo.y.max(0.) as u32..(hi.y as u32).min(view.height) {
                    for x in lo.x.max(0.) as u32..(hi.x as u32).min(view.width) {
                        let p = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - a.truncate();
                        let u = p.perp_dot(ac) / area;
                        let v = ab.perp_dot(p) / area;
                        if u < 0. || v < 0. || u + v > 1. {
                            continue;
                        }
                        let z = a.z + u * (b.z - a.z) + v * (c.z - a.z);
                        let i = (y * view.width + x) as usize;
                        let bias = if mesh.class == 5 && priorities[i] <= 3 {
                            0.65
                        } else {
                            0.03
                        };
                        if (view.tilted && z > depth[i] + 0.03)
                            || (mesh.class >= priorities[i]
                                && (!view.tilted || z >= depth[i] - bias))
                        {
                            priorities[i] = mesh.class;
                            depth[i] = z;
                            pixels[i] = color;
                        }
                    }
                }
            }
        }
        for (z, class) in depth.iter_mut().zip(priorities) {
            if class < 3 {
                *z = f32::NEG_INFINITY;
            }
        }
        let bytes: Vec<_> = pixels.into_iter().flatten().collect();
        let image = image::RgbaImage::from_raw(view.width, view.height, bytes).unwrap();
        CartographyDetail {
            view,
            image: Arc::new(RenderImage::new(vec![image::Frame::new(image)])),
            depth,
        }
    }

    pub fn is_land(&self, xy: Vec2) -> bool {
        let scale = 2048. / (self.max - self.min).max_element();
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
    let neighborhood = DetailView {
        center: Vec2::new(-1200., 175.),
        scale: 1.9,
        width: 900,
        height: 600,
        tilted: false,
    };
    for tilted in [false, true] {
        let start = std::time::Instant::now();
        let detail = map.detail(DetailView {
            tilted,
            ..neighborhood
        });
        let visible = detail.depth.iter().filter(|z| z.is_finite()).count();
        println!(
            "Detail tilted={tilted}: {visible} land pixels, {} ms",
            start.elapsed().as_millis()
        );
        assert!(visible > 100_000);
        assert!(detail.position(Vec2::new(450., 300.)).is_some());
        if let Some(dir) = std::env::var_os("CHOMP_CARTOGRAPHY_DETAIL_DIR") {
            let mut pixels = detail.image.as_bytes(0).unwrap().to_vec();
            for pixel in pixels.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
            let output = std::path::PathBuf::from(dir).join(if tilted {
                "map-tilted.png"
            } else {
                "map-detailed.png"
            });
            image::RgbaImage::from_raw(neighborhood.width, neighborhood.height, pixels)
                .unwrap()
                .save(output)
                .unwrap();
        }
    }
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

#[test]
fn tilted_projection_recovers_world_xy_at_the_surface_depth() {
    let view = DetailView {
        center: Vec2::new(-1200., 150.),
        scale: 2.5,
        width: 960,
        height: 540,
        tilted: true,
    };
    let surface = Vec3::new(-1185., 198., 75.);
    let projected = view.project(surface);
    assert!(
        view.unproject(projected.truncate(), projected.z)
            .distance(surface.truncate())
            < 0.0001
    );
    let ground = view.project(surface.truncate().extend(0.));
    assert!(projected.y < ground.y);
}
