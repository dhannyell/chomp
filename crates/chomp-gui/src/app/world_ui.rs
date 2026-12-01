use super::world_cartography::{CartographyDetail, DetailView};
use super::world_catalog::{WorldCatalog, navigable, terrain_path};
use super::*;
use chomp_render::{
    Model, Shading, View, Viewer, WorldDraw, WorldGeometry, WorldInstances, WorldSurface,
    WorldTransform, WorldUpload,
};
use glam::{Quat, Vec2, Vec3, Vec4};
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::AtomicU8;

const MAX_VERTICES: usize = 12_000_000;
const MAX_INDICES: usize = 42_000_000;
const MAX_INSTANCES: usize = 700_000;
const MAP_RADIUS: f32 = 180.;
const GRASS_DISTANCE: f32 = 85.;
const MAP_COLORS: usize = 12;

const TILE_SIDE: f32 = 128.;
const RESIDENT_TILES: usize = 12;
const DISTANT_TILES: usize = 24;
const TILE_VERTICES: usize = 1_050_000;
const TILE_INDICES: usize = 3_500_000;
const TILE_INSTANCES: usize = 75_000;
const TILE_GRASS_INSTANCES: usize = 24_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct TileKey(i32, i32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum TileDetail {
    Near,
    Far,
}

impl TileKey {
    fn at(position: Vec2) -> Self {
        let grid = (position / TILE_SIDE).floor();
        Self(grid.x as i32, grid.y as i32)
    }

    fn center(self) -> Vec2 {
        Vec2::new(self.0 as f32 + 0.5, self.1 as f32 + 0.5) * TILE_SIDE
    }

    fn id(self) -> u64 {
        (u64::from(self.0 as u32) << 32) | u64::from(self.1 as u32)
    }
}

pub(super) fn is_map(a: &Asset) -> bool {
    a.format.starts_with("resource 0x49 ") || a.name.ends_with(".#map")
}

struct Instance {
    id: u32,
    center: Vec3,
    radius: f32,
    indices: std::ops::Range<usize>,
    transform: WorldTransform,
    visibility: Option<(Vec3, f32)>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ModelRef {
    entry: u32,
    member: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Signage {
    Billboard,
    Sign,
}

fn signage(name: &str) -> Option<Signage> {
    if name.contains("_billboard_") {
        Some(Signage::Billboard)
    } else if name.contains("_sign_") {
        Some(Signage::Sign)
    } else {
        None
    }
}

fn signage_lod(name: &str) -> bool {
    signage(name).is_some() && name.contains("_batch_slod")
}

struct MapCopy {
    distance: f32,
    grass: bool,
    transform: WorldTransform,
}

struct Region {
    name: SharedString,
    geometry: Arc<WorldGeometry>,
    textures: Arc<RegionTextures>,
    instances: Vec<Instance>,
    total: usize,
    cells: usize,
    bounds: (Vec3, f32),
    origin: Vec3,
    camera_bounds: (Vec3, f32),
    ground_count: usize,
    distinct: usize,
    terrain: bool,
}

struct RegionTextures {
    sizes: Vec<Option<u32>>,
    surfaces: Vec<TextureSurface>,
    sources: HashMap<u16, WorldTextureSource>,
    database: Arc<chomp_vfs::ttdb::Database>,
}

struct TextureSurface {
    center: Vec3,
    extent: Vec3,
    material: u16,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum WorldTextureKind {
    Color,
    Glyph,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct WorldTextureSource {
    hash: u64,
    kind: WorldTextureKind,
}

struct WorldMaterials<'a> {
    aliases: Option<&'a HashMap<u64, u64>>,
    base_side: u32,
    byte_limit: usize,
    detail_limit: usize,
    database: Arc<chomp_vfs::ttdb::Database>,
    textures: HashMap<WorldTextureSource, Option<u16>>,
    shaders: HashMap<(ModelRef, u16), (u16, usize)>,
    bytes: usize,
    extra_bytes: usize,
    sources: HashMap<u16, WorldTextureSource>,
}

impl WorldMaterials<'_> {
    fn material(
        &mut self,
        mesh: &mut Model,
        id: ModelRef,
        shader: u16,
        descriptor: Option<&chomp_vfs::mesh::Material>,
        large_surface: bool,
        advert_face: bool,
        default_material: u16,
    ) -> (u16, usize) {
        *self.shaders.entry((id, shader)).or_insert_with(|| {
            let fallback = (default_material, 0);
            let Some(descriptor) = descriptor else {
                return fallback;
            };
            let slots = if descriptor.base_color_slots.is_empty() {
                &descriptor.textures[..]
            } else {
                &[]
            };
            let color_hashes = descriptor
                .base_color_slots
                .iter()
                .filter_map(|&i| descriptor.textures.get(i))
                .chain(slots);
            let glyph = descriptor.sign_glyph_atlas();
            // On billboard faces the second colour layer is the printed
            // artwork. UV0 tiles the backing and UV1 fits the printed area.
            let advert = advert_face
                .then(|| {
                    descriptor
                        .texture_parameters
                        .iter()
                        .position(|&name| name == 0x0df4_7048)
                })
                .flatten()
                .and_then(|slot| descriptor.textures.get(slot).copied());
            let candidates = glyph
                .map(|(hash, uv)| {
                    (
                        WorldTextureSource {
                            hash,
                            kind: WorldTextureKind::Glyph,
                        },
                        uv,
                    )
                })
                .into_iter()
                .chain(advert.map(|hash| {
                    (
                        WorldTextureSource {
                            hash,
                            kind: WorldTextureKind::Color,
                        },
                        1,
                    )
                }))
                .chain(color_hashes.copied().map(|hash| {
                    (
                        WorldTextureSource {
                            hash,
                            kind: WorldTextureKind::Color,
                        },
                        0,
                    )
                }));
            for (mut source, uv) in candidates.filter(|(source, _)| {
                source.hash != 0 && (glyph.is_none() || source.kind == WorldTextureKind::Glyph)
            }) {
                if let Some(alias) = self.aliases.and_then(|aliases| aliases.get(&source.hash)) {
                    source.hash = *alias;
                }
                let number = *self.textures.entry(source).or_insert_with(|| {
                    let room = self.byte_limit.saturating_sub(self.bytes);
                    if room < 256 || mesh.textures.len() >= 4096 {
                        return None;
                    }
                    let (store, index) = self.database.find(source.hash)?;
                    let t = store.texture(index);
                    let assigned_color = !descriptor.base_color_slots.is_empty() || advert_face;
                    let format_supported = match source.kind {
                        WorldTextureKind::Color => {
                            is_srgb(t.format)
                                || (assigned_color
                                    && matches!(
                                        t.format,
                                        28 | 71 | 74 | 75 | 77 | 87 | 88 | 91 | 93 | 98
                                    ))
                        }
                        WorldTextureKind::Glyph => matches!(t.format, 28 | 29),
                    };
                    if !format_supported {
                        return None;
                    }
                    let mut side = self.base_side;
                    while side > 8 && (side * side * 4) as usize > room {
                        side /= 2;
                    }
                    let detail = self.base_side >= 64
                        && side == self.base_side
                        && (large_surface || source.kind == WorldTextureKind::Glyph)
                        && self.extra_bytes + 256 * 256 * 4 <= self.detail_limit;
                    let picture = detail
                        .then(|| world_texture(store, index, LARGE_TEXTURE_SIDE, source.kind))
                        .flatten()
                        .or_else(|| world_texture(store, index, side, source.kind))?;
                    let number = mesh.textures.len() as u16;
                    let mut base = (picture.width, picture.height);
                    while base.0.max(base.1) > side {
                        base = ((base.0 / 2).max(1), (base.1 / 2).max(1));
                    }
                    let base_bytes = (base.0 * base.1 * 4) as usize;
                    if self.bytes + base_bytes > self.byte_limit {
                        return None;
                    }
                    self.bytes += base_bytes;
                    self.extra_bytes += picture.rgba.len() - base_bytes;
                    if t.width.max(t.height) > picture.width.max(picture.height) {
                        self.sources.insert(number, source);
                    }
                    mesh.textures.push(Some(Arc::new(picture)));
                    Some(number)
                });
                if let Some(number) = number {
                    return (number, uv);
                }
            }
            fallback
        })
    }
}

const WORLD_TEXTURE_BYTES: usize = 160 << 20;
const BASE_TEXTURE_SIDE: u32 = 128;
const LARGE_TEXTURE_SIDE: u32 = 256;
const BASE_EXTRA_BYTES: usize = 48 << 20;
const NEAR_TEXTURE_SIDE: u32 = 512;
const NEAR_TEXTURES: usize = 24;
const NEAR_DISTANCE: f32 = 36.;

fn world_texture(
    store: &chomp_vfs::ttdb::Store,
    index: usize,
    limit: u32,
    kind: WorldTextureKind,
) -> Option<chomp_render::Image> {
    use chomp_vfs::texture;
    let header = store.texture(index);
    let codec = texture::Codec::of(header.format)?;
    let largest_side = header.width.max(header.height);
    let mips = header.mips.max(1);
    let first = (0..mips)
        .find(|&level| largest_side.checked_shr(level).unwrap_or(0) <= limit)
        .or_else(|| {
            (largest_side.checked_shr(mips - 1).unwrap_or(0) <= NEAR_TEXTURE_SIDE)
                .then_some(mips - 1)
        })?;
    (first..mips)
        .find_map(|level| decode_world_mip(store, index, limit, kind, &header, codec, level))
}

fn decode_world_mip(
    store: &chomp_vfs::ttdb::Store,
    index: usize,
    limit: u32,
    kind: WorldTextureKind,
    header: &chomp_vfs::texture::Texture,
    codec: chomp_vfs::texture::Codec,
    level: u32,
) -> Option<chomp_render::Image> {
    use chomp_vfs::texture;
    let mip = texture::mip(header, level);
    let layout = texture::Layout::level(header, codec, level).ok()?;
    let last = (0..layout.rows)
        .flat_map(|y| (0..layout.cols).map(move |x| (x, y)))
        .map(|(x, y)| layout.address(x, y))
        .max()?;
    let bytes = last.checked_add(layout.element_bytes as usize)?;
    if bytes > 12 << 20 {
        return None;
    }
    let pixels = store.pixels_prefix(index, bytes as u64).ok()?;
    let rgba = texture::picture(&pixels, &mip, codec, &layout).ok()?;
    let mut width = mip.width;
    let mut height = mip.height;
    while width.max(height) > limit {
        width = (width / 2).max(1);
        height = (height / 2).max(1);
    }
    let mut rgba = if (width, height) == (mip.width, mip.height) {
        rgba
    } else {
        let image = image::RgbaImage::from_raw(mip.width, mip.height, rgba)?;
        image::imageops::resize(&image, width, height, image::imageops::FilterType::Triangle)
            .into_raw()
    };
    if kind == WorldTextureKind::Glyph {
        for pixel in rgba.chunks_exact_mut(4) {
            // The red channel stores distance to the glyph edge, and alpha is opaque.
            let coverage = ((f32::from(pixel[0]) - 112.) / 32.).clamp(0., 1.);
            pixel.copy_from_slice(&[255, 255, 255, (coverage * 255.).round() as u8]);
        }
    }
    Some(chomp_render::Image {
        width,
        height,
        rgba,
    })
}

fn common_path(a: &str, b: &str) -> usize {
    a.split('/')
        .zip(b.split('/'))
        .take_while(|(a, b)| a == b)
        .count()
}

fn detailed(p: &chomp_vfs::world_map::Placement) -> bool {
    matches!(p.lod, 0 | 5)
}

fn xy_distance_squared(center: Vec3, position: [f32; 3]) -> f32 {
    (Vec3::from(position) - center).truncate().length_squared()
}

fn terrain_area(a: &Asset) -> &str {
    a.dir
        .rsplit_once('/')
        .map(|(parent, _)| parent)
        .unwrap_or(&a.dir)
}

fn read_region(
    lib: &Library,
    requested: Option<u32>,
    stream: Option<(&WorldCatalog, Vec3)>,
    progress: &AtomicU8,
) -> Result<(Region, WorldUpload), String> {
    read_world_area(lib, requested, stream, None, progress)
}

fn read_world_area(
    lib: &Library,
    requested: Option<u32>,
    stream: Option<(&WorldCatalog, Vec3)>,
    tile: Option<(TileKey, TileDetail)>,
    progress: &AtomicU8,
) -> Result<(Region, WorldUpload), String> {
    let far = tile.is_some_and(|(_, detail)| detail == TileDetail::Far);
    let (max_vertices, max_indices, max_instances) = if far {
        (72_000, 260_000, 3_600)
    } else if tile.is_some() {
        (TILE_VERTICES, TILE_INDICES, TILE_INSTANCES)
    } else {
        (MAX_VERTICES, MAX_INDICES, MAX_INSTANCES)
    };
    let valid_map = |a: &Asset| is_map(a) && a.stored <= 4 << 20 && a.size <= 4 << 20;
    let read = |a: &Asset| {
        chomp_vfs::world_map::placements(&decoded_resource(lib, a).ok()?, a.size as usize)
    };
    let seed = match requested {
        Some(id) => lib
            .assets
            .get(id as usize)
            .filter(|a| valid_map(a) || (tile.is_some() && a.format.contains("heightmap")))
            .and_then(|a| Some((a, if tile.is_some() { Vec::new() } else { read(a)? }))),
        None => lib
            .assets
            .iter()
            .filter(|a| valid_map(a) && navigable(a))
            .take(160)
            .find_map(|a| {
                let poses = read(a)?;
                (poses.iter().filter(|p| detailed(p)).count() >= 5).then_some((a, poses))
            }),
    };
    let (seed, seed_poses) = seed
        .ok_or_else(|| tr("No supported map region with matching models was found.").to_string())?;
    progress.store(5, Ordering::Relaxed);
    let (min, max) = seed_poses.iter().fold(
        (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
        |(min, max), p| {
            let pos = Vec3::from(p.position);
            (min.min(pos), max.max(pos))
        },
    );
    let (center, radius) = stream.map_or_else(
        || {
            (
                (min + max) * 0.5,
                MAP_RADIUS.max((max - min).length() * 0.5).min(350.),
            )
        },
        |(_, center)| {
            (
                center,
                if tile.is_some() {
                    TILE_SIDE * std::f32::consts::FRAC_1_SQRT_2
                } else {
                    MAP_RADIUS
                },
            )
        },
    );
    let read_near = |a: &Asset| {
        chomp_vfs::world_map::placements_near_filtered(
            &decoded_resource(lib, a).ok()?,
            a.size as usize,
            center.to_array(),
            radius,
            !far,
        )
    };
    let mut poses = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut cells = 0;
    let mut batches = 0;
    let mut add_cell = |cell, entries: Vec<chomp_vfs::world_map::Placement>, is_seed: bool| {
        let has_detail = entries.iter().any(detailed);
        let before = poses.len();
        for p in entries {
            if far && p.kind == chomp_vfs::world_map::PlacementKind::Grass {
                continue;
            }
            let distance = xy_distance_squared(center, p.position);
            if tile.is_some_and(|(tile, _)| tile != TileKey::at(Vec3::from(p.position).truncate()))
                || distance > radius * radius
                || (!detailed(&p) && (!is_seed || has_detail))
            {
                continue;
            }
            // Include split placement files without drawing overlapping copies.
            let hash = if p.model != 0 {
                p.model
            } else {
                u64::from(p.name)
            };
            if seen.insert((
                hash,
                p.position.map(f32::to_bits),
                p.rotation.map(f32::to_bits),
                p.scale.map(f32::to_bits),
            )) {
                batches += usize::from(p.kind != chomp_vfs::world_map::PlacementKind::Entity);
                poses.push((distance, cell, p));
            }
        }
        cells += usize::from(poses.len() > before);
    };
    add_cell(seed, read_near(seed).unwrap_or(seed_poses), true);
    let district = seed
        .dir
        .rsplit_once('/')
        .map(|(parent, _)| parent)
        .unwrap_or(&seed.dir);
    let district_prefix = format!("{district}/");
    let same_archive = |a: &&Asset| a.file == seed.file && !std::ptr::eq(*a, seed) && valid_map(a);
    let mut terrain_sectors = std::collections::HashSet::new();
    let spatial_cells = stream
        .map(|(catalog, _)| {
            catalog
                .cells
                .iter()
                .filter(|cell| {
                    cell.intersects(center, radius + if tile.is_some() { 24. } else { 0. })
                })
                .map(|cell| &lib.assets[cell.asset as usize])
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut cells_to_read: Vec<_> = lib
        .assets
        .iter()
        .filter(same_archive)
        .filter(|a| {
            tile.is_none()
                && ((stream.is_none() && a.dir.starts_with(&district_prefix) && navigable(a))
                    || terrain_path(&a.dir) && a.dir.ends_with("_metadata"))
        })
        .collect();
    let nearby_districts: HashSet<_> = spatial_cells
        .iter()
        .copied()
        .filter(|a| navigable(a))
        .filter_map(|a| a.dir.rsplit_once('/').map(|(parent, _)| parent))
        .collect();
    if tile.is_some() {
        cells_to_read.extend(
            spatial_cells
                .iter()
                .copied()
                .filter(|a| !std::ptr::eq(*a, seed) && valid_map(a)),
        );
    } else if stream.is_some() {
        // A batch's geometry can extend beyond the cell's entity bounds.
        cells_to_read.extend(lib.assets.iter().filter(same_archive).filter(|a| {
            navigable(a)
                && a.dir
                    .rsplit_once('/')
                    .is_some_and(|(parent, _)| nearby_districts.contains(parent))
        }));
    }
    let cell_count = cells_to_read.len().max(1);
    for (index, cell) in cells_to_read.into_iter().enumerate() {
        progress.store(5 + (index * 17 / cell_count) as u8, Ordering::Relaxed);
        let Some(entries) = read_near(cell) else {
            continue;
        };
        if terrain_path(&cell.dir) {
            let is_near = entries
                .iter()
                .any(|p| xy_distance_squared(center, p.position) <= (radius + 180.).powi(2));
            if !is_near {
                continue;
            }
            terrain_sectors.insert(terrain_area(cell));
        }
        add_cell(cell, entries, false);
    }
    for cell in lib.assets.iter().filter(same_archive).filter(|a| {
        tile.is_none()
            && a.dir.ends_with("_instance_placement")
            && terrain_sectors.contains(terrain_area(a))
    }) {
        if let Some(entries) = read_near(cell) {
            add_cell(cell, entries, false);
        }
    }
    progress.store(23, Ordering::Relaxed);
    poses.sort_by(|(a, _, _), (b, _, _)| a.total_cmp(b));
    let total = poses.len();
    let _ = batches;
    #[cfg(test)]
    eprintln!(
        "found {total} poses ({batches} batched) in {cells} files, terrain sectors {}",
        terrain_sectors.len()
    );

    let wanted64: std::collections::HashSet<_> = poses
        .iter()
        .map(|(_, _, p)| p.model)
        .filter(|&h| h != 0)
        .collect();
    let wanted32: std::collections::HashSet<_> = poses
        .iter()
        .map(|(_, _, p)| p.name)
        .filter(|&h| h != 0)
        .collect();
    let mut by_hash = HashMap::<_, Vec<u32>>::new();
    let mut by_name = HashMap::<_, Vec<u32>>::new();
    for (id, a) in lib.assets.iter().enumerate().filter(|(_, a)| is_model(a)) {
        if let Some(hash) = a.hash64.filter(|h| wanted64.contains(h)) {
            by_hash.entry(hash).or_default().push(id as u32);
        }
        if let Some(hash) = a.hash.filter(|h| wanted32.contains(h)) {
            by_name.entry(hash).or_default().push(id as u32);
        } else if !a.name.as_bytes().iter().all(u8::is_ascii_hexdigit) {
            let base = a.name.rsplit('/').next().unwrap_or(&a.name);
            let hash = chomp_vfs::rpf9::joaat(base.split(".#").next().unwrap_or(base));
            if wanted32.contains(&hash) {
                by_name.entry(hash).or_default().push(id as u32);
            }
        }
    }

    let mut mesh = Model {
        positions: Vec::new(),
        normals: Vec::new(),
        uvs: Vec::new(),
        indices: Vec::new(),
        parts: Vec::new(),
        textures: Vec::new(),
    };
    mesh.textures.resize(MAP_COLORS, None);
    let mut materials = WorldMaterials {
        aliases: stream.map(|(catalog, _)| &catalog.aliases),
        base_side: if far {
            32
        } else if tile.is_some() {
            64
        } else {
            BASE_TEXTURE_SIDE
        },
        database: stream.filter(|_| tile.is_some()).map_or_else(
            || Arc::new(lib.ttdb.unopened()),
            |(catalog, _)| catalog.textures.clone(),
        ),
        byte_limit: if far {
            2 << 20
        } else if tile.is_some() {
            14 << 20
        } else {
            WORLD_TEXTURE_BYTES
        },
        detail_limit: if tile.is_some() {
            4 << 20
        } else {
            BASE_EXTRA_BYTES
        },
        textures: HashMap::new(),
        shaders: HashMap::new(),
        bytes: 0,
        extra_bytes: 0,
        sources: HashMap::new(),
    };
    let missing: std::collections::HashSet<_> = poses
        .iter()
        .filter_map(|(_, _, p)| {
            (!by_hash.contains_key(&p.model) && !by_name.contains_key(&p.name)).then_some(p.name)
        })
        .collect();
    let local_resource = |a: &Asset| {
        a.file == seed.file
            && a.stored <= 64 << 20
            && a.size <= 64 << 20
            && (a.dir.starts_with(&district_prefix)
                || terrain_sectors.contains(terrain_area(a))
                || nearby_districts
                    .iter()
                    .any(|district| a.dir.starts_with(district)))
    };
    let mut aliases = std::collections::HashSet::new();
    if !missing.is_empty() {
        for a in lib
            .assets
            .iter()
            .filter(|a| local_resource(a) && a.format.starts_with("resource 0x4a "))
        {
            let Ok(b) = decoded_resource(lib, a) else {
                continue;
            };
            aliases.extend(chomp_vfs::world_map::archetype_assets(
                &b,
                a.size as usize,
                &missing,
            ));
        }
    }
    let mut by_alias: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut dictionary_names = missing;
    let mut aliases_by_asset = HashMap::<u32, Vec<u32>>::new();
    for (name, asset) in aliases {
        dictionary_names.insert(asset);
        aliases_by_asset.entry(asset).or_default().push(name);
    }
    if !aliases_by_asset.is_empty() {
        for (id, a) in lib.assets.iter().enumerate().filter(|(_, a)| is_model(a)) {
            let base = a.name.rsplit('/').next().unwrap_or(&a.name);
            let name = chomp_vfs::rpf9::joaat(base.split(".#").next().unwrap_or(base));
            if let Some(archetypes) = a
                .hash
                .and_then(|h| aliases_by_asset.get(&h))
                .or_else(|| aliases_by_asset.get(&name))
            {
                for &archetype in archetypes {
                    by_alias.entry(archetype).or_default().push(id as u32);
                }
            }
        }
    }
    let mut dictionary_members: HashMap<u32, Vec<ModelRef>> = HashMap::new();
    if !dictionary_names.is_empty() {
        for (id, a) in lib.assets.iter().enumerate().filter(|(_, a)| {
            a.file == seed.file
                && a.format.starts_with("resource 0x4 ")
                && a.stored <= 64 << 20
                && a.size <= 64 << 20
                && (a.dir.starts_with(&district_prefix)
                    || terrain_sectors.contains(terrain_area(a))
                    || nearby_districts
                        .iter()
                        .any(|district| a.dir.starts_with(district)))
        }) {
            let Ok(b) = decoded_resource(lib, a) else {
                continue;
            };
            for (name, offset) in chomp_vfs::mesh::named_drawables(&b, a.size as usize) {
                if !dictionary_names.contains(&name) {
                    continue;
                }
                for name in std::iter::once(name)
                    .chain(aliases_by_asset.get(&name).into_iter().flatten().copied())
                {
                    dictionary_members.entry(name).or_default().push(ModelRef {
                        entry: id as u32,
                        member: Some(offset),
                    });
                }
            }
        }
    }
    let mut models = std::collections::BTreeMap::<ModelRef, Vec<MapCopy>>::new();
    let mut unresolved = 0;
    let mut lod_copies = 0;
    for (distance, cell, placement) in poses {
        let rank = |id: u32| {
            let asset = &lib.assets[id as usize];
            (
                asset.file != cell.file,
                std::cmp::Reverse(common_path(&cell.dir, &asset.dir)),
            )
        };
        let model = by_hash
            .get(&placement.model)
            .or_else(|| by_name.get(&placement.name))
            .or_else(|| by_alias.get(&placement.name))
            .and_then(|ids| ids.iter().copied().min_by_key(|&id| rank(id)))
            .map(|entry| ModelRef {
                entry,
                member: None,
            })
            .or_else(|| {
                dictionary_members
                    .get(&placement.name)?
                    .iter()
                    .copied()
                    .min_by_key(|id| rank(id.entry))
            });
        let Some(id) = model else {
            #[cfg(test)]
            eprintln!(
                "unresolved placement {:08x} / {:016x}, map {}",
                placement.name, placement.model, cell.name
            );
            unresolved += 1;
            continue;
        };
        if placement.kind != chomp_vfs::world_map::PlacementKind::Entity
            && lib.assets[id.entry as usize].name.contains("_batchlod")
        {
            lod_copies += 1;
            continue;
        }
        models.entry(id).or_default().push(MapCopy {
            distance,
            grass: placement.kind == chomp_vfs::world_map::PlacementKind::Grass,
            transform: WorldTransform {
                translation: (Vec3::from(placement.position) - center).to_array(),
                rotation: Quat::from_array(placement.rotation).normalize().to_array(),
                scale: placement.scale,
            },
        });
    }
    let mut models: Vec<_> = models.into_iter().collect();
    models.sort_by(|(a, copies_a), (b, copies_b)| {
        let rank = |id: &ModelRef| {
            let asset = &lib.assets[id.entry as usize];
            let scenery = is_map(asset);
            (signage_lod(&asset.name), far && !scenery)
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| copies_a[0].distance.total_cmp(&copies_b[0].distance))
    });
    let mut instances = Vec::new();
    let mut texture_surfaces = Vec::new();
    let mut transforms = vec![WorldTransform::IDENTITY];
    let mut tints = Vec::new();
    let mut draws = Vec::new();
    let mut ground_count = 0;
    let mut distinct = 0;
    let mut unreadable = 0;
    let mut budget = 0;
    let mut overlays_without_texture = 0;
    let mut sign_anchors = Vec::new();
    let mut grass_instances: usize = 0;
    let model_count = models.len().max(1);
    for (index, (id, mut copies)) in models.into_iter().enumerate() {
        if index % 16 == 0 {
            progress.store(35 + (index * 55 / model_count) as u8, Ordering::Relaxed);
        }
        let item = &lib.assets[id.entry as usize];
        let sign = signage(&item.name);
        if let Some(kind) = sign
            && signage_lod(&item.name)
        {
            let before = copies.len();
            // The batch can also contain instances with no loaded HD counterpart.
            copies.retain(|copy| {
                let p = Vec3::from(copy.transform.translation);
                !sign_anchors
                    .iter()
                    .any(|&(other, pos)| kind == other && p.distance_squared(pos) <= 0.15 * 0.15)
            });
            lod_copies += before - copies.len();
            if copies.is_empty() {
                continue;
            }
        }
        let mut grass_accepted = 0;
        if tile.is_some() {
            let allowance = TILE_GRASS_INSTANCES.saturating_sub(grass_instances);
            let before = copies.len();
            copies.retain(|copy| {
                if !copy.grass {
                    true
                } else if grass_accepted < allowance {
                    grass_accepted += 1;
                    true
                } else {
                    false
                }
            });
            budget += before - copies.len();
            if copies.is_empty() {
                continue;
            }
        }
        if tile.is_some()
            && (max_vertices - mesh.positions.len() < 3
                || max_indices - mesh.indices.len() < 3
                || instances.len() >= max_instances)
        {
            budget += copies.len();
            break;
        }
        let geometry = || {
            if item.stored > 64 << 20 || item.size > 64 << 20 {
                return None;
            }
            let data = decoded_resource(lib, item).ok()?;
            let fragment = item.format.contains("fragment");
            if tile.is_none() {
                return chomp_vfs::mesh::world_drawable(
                    &data,
                    item.size as usize,
                    fragment,
                    id.member,
                )
                .ok();
            }
            let available = max_vertices - mesh.positions.len();
            let preferred = if far {
                280
            } else {
                (available * 4 / (model_count - index)).max(2200)
            };
            chomp_vfs::mesh::world_drawable_budgeted(
                &data,
                item.size as usize,
                fragment,
                id.member,
                preferred,
                available,
                max_indices - mesh.indices.len(),
            )
            .ok()
        };
        let Some(part) = geometry() else {
            unreadable += copies.len();
            continue;
        };
        if mesh.positions.len() + part.positions.len() > max_vertices
            || mesh.indices.len() + part.indices.len() > max_indices
            || instances.len() + copies.len() > max_instances
        {
            budget += copies.len();
            continue;
        }
        let (min, max) = part.positions.iter().fold(
            (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(min, max), &p| (min.min(Vec3::from(p)), max.max(Vec3::from(p))),
        );
        let local_center = (min + max) * 0.5;
        let half_size = (max - min) * 0.5;
        let large_surface = half_size.length_squared() >= 16.;
        let default_material = if tile.is_none() {
            (id.entry % MAP_COLORS as u32) as u16
        } else if item.dir.contains("/vegetation/") || copies.iter().all(|copy| copy.grass) {
            chomp_render::WORLD_PLANT_MATERIAL
        } else if item.name.contains("road")
            || item.name.contains("_rd_")
            || terrain_path(&item.dir)
        {
            chomp_render::WORLD_ROAD_MATERIAL
        } else {
            chomp_render::WORLD_BUILDING_MATERIAL
        };
        let pieces: Vec<_> = part
            .parts
            .iter()
            .filter_map(|piece| {
                let descriptor = part.materials.get(piece.shader as usize);
                let advert_face = item.name.contains("_bbd_")
                    && descriptor.is_some_and(|m| m.shader_hash == 0x5129_37b5);
                let (material, uv) = materials.material(
                    &mut mesh,
                    id,
                    piece.shader,
                    descriptor,
                    large_surface,
                    advert_face,
                    default_material,
                );
                let bucket = descriptor.map_or(1, |m| m.render_bucket);
                let surface = if bucket & 4 != 0 {
                    if mesh
                        .textures
                        .get(material as usize)
                        .is_none_or(Option::is_none)
                    {
                        return None;
                    }
                    WorldSurface::Overlay
                } else if bucket & 8 != 0 {
                    WorldSurface::Cutout
                } else {
                    WorldSurface::Solid
                };
                Some((piece, material, surface, uv))
            })
            .collect();
        if pieces.is_empty() {
            overlays_without_texture += copies.len();
            continue;
        }
        grass_instances += grass_accepted;
        if let Some(kind) = sign
            && !signage_lod(&item.name)
        {
            sign_anchors.extend(
                copies
                    .iter()
                    .map(|copy| (kind, Vec3::from(copy.transform.translation))),
            );
        }
        let mut detail_bounds = HashMap::<u16, (Vec3, Vec3)>::new();
        if copies.iter().any(|copy| !copy.grass) {
            for (piece, material, _, _) in &pieces {
                if !materials.sources.contains_key(material) {
                    continue;
                }
                let bounds = detail_bounds
                    .entry(*material)
                    .or_insert((Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)));
                let start = piece.start as usize;
                for &i in &part.indices[start..start + piece.count as usize] {
                    let position = Vec3::from(part.positions[i as usize]);
                    bounds.0 = bounds.0.min(position);
                    bounds.1 = bounds.1.max(position);
                }
            }
        }
        let base = mesh.positions.len() as u32;
        mesh.positions.extend(part.positions);
        mesh.normals.extend(part.normals);
        let mut uvs = part.uvs;
        for (piece, _, _, uv_set) in &pieces {
            if *uv_set == 0 {
                continue;
            }
            let start = piece.start as usize;
            for &vertex in &part.indices[start..start + piece.count as usize] {
                uvs[vertex as usize] = part.uv_sets[*uv_set][vertex as usize];
            }
        }
        mesh.uvs.extend(uvs);
        tints.extend(part.world_tints);
        let vertices = base..mesh.positions.len() as u32;
        let start = mesh.indices.len();
        let parts: Vec<_> = pieces
            .into_iter()
            .map(|(piece, material, surface, _)| {
                let index = mesh.indices.len() as u32;
                let offset = piece.start as usize;
                mesh.indices.extend(
                    part.indices[offset..offset + piece.count as usize]
                        .iter()
                        .map(|i| i + base),
                );
                ((index, piece.count, material), surface)
            })
            .collect();
        let indices = start..mesh.indices.len();
        if terrain_path(&item.dir) {
            ground_count += copies.len();
        }
        distinct += 1;
        let mut groups =
            std::collections::BTreeMap::<Option<(i32, i32)>, Vec<WorldTransform>>::new();
        for copy in copies {
            let [x, y, _] = copy.transform.translation;
            let key = copy
                .grass
                .then(|| ((x / 24.).floor() as i32, (y / 24.).floor() as i32));
            groups.entry(key).or_default().push(copy.transform);
        }
        for (tile, copies) in groups {
            let start = transforms.len() as u32;
            let end = start + copies.len() as u32;
            let visibility = tile.map(|(x, y)| {
                let z = copies[0].translation[2];
                (
                    Vec3::new(x as f32 * 24. + 12., y as f32 * 24. + 12., z),
                    GRASS_DISTANCE + 18.,
                )
            });
            for &(part, surface) in &parts {
                mesh.parts.push(part);
                draws.push(WorldDraw {
                    instances: start..end,
                    vertices: vertices.clone(),
                    visibility,
                    surface,
                });
            }
            for transform in copies {
                let orientation = Quat::from_array(transform.rotation);
                let scale = Vec3::from(transform.scale);
                let center =
                    Vec3::from(transform.translation) + orientation * (local_center * scale);
                if tile.is_none() {
                    let x = (orientation * Vec3::X).abs();
                    let y = (orientation * Vec3::Y).abs();
                    let z = (orientation * Vec3::Z).abs();
                    for (&material, &(min, max)) in &detail_bounds {
                        let extent = ((max - min) * scale).abs() * 0.5;
                        texture_surfaces.push(TextureSurface {
                            center: Vec3::from(transform.translation)
                                + orientation * ((min + max) * scale * 0.5),
                            extent: x * extent.x + y * extent.y + z * extent.z,
                            material,
                        });
                    }
                }
                instances.push(Instance {
                    id: id.entry,
                    center,
                    radius: (half_size * scale).length().max(0.1),
                    indices: indices.clone(),
                    transform,
                    visibility,
                });
                transforms.push(transform);
            }
        }
    }
    let total = total - lod_copies;
    let _ = (unresolved, unreadable, budget, overlays_without_texture);
    #[cfg(test)]
    eprintln!(
        "missing {unresolved} unresolved, {unreadable} unreadable, {budget} budget, {overlays_without_texture} untextured overlays; {lod_copies} distant duplicates"
    );

    let bounds = (Vec3::ZERO, radius);
    let terrain_start = mesh.positions.len() as u32;
    progress.store(90, Ordering::Relaxed);
    let terrain = append_heightmaps(
        lib,
        seed,
        center,
        radius,
        &mut mesh,
        tile.map(|_| spatial_cells.as_slice()),
        max_vertices,
    );
    if instances.is_empty() && !terrain {
        return Err(tr("No supported map region with matching models was found.").into());
    }
    if terrain {
        draws.push(WorldDraw {
            instances: 0..1,
            vertices: terrain_start..mesh.positions.len() as u32,
            visibility: None,
            surface: WorldSurface::Coverage,
        });
    }
    let camera_bounds = (Vec3::ZERO, radius * 2.);
    let geometry = Arc::new(WorldGeometry {
        positions: mesh.positions,
        indices: mesh.indices,
    });
    let texture_sizes = mesh
        .textures
        .iter()
        .map(|image| image.as_ref().map(|img| img.width.max(img.height)))
        .collect();
    let upload = WorldUpload {
        geometry: geometry.clone(),
        normals: mesh.normals,
        uvs: mesh.uvs,
        parts: mesh.parts,
        textures: mesh.textures,
        instances: WorldInstances {
            transforms,
            tints,
            draws,
            bounds: camera_bounds,
            visibility_bounds: None,
        },
    };
    let name = if tile.is_some() {
        seed.dir
            .rsplit_once('/')
            .and_then(|(path, _)| path.rsplit('/').next())
            .map(|name| SharedString::from(name.replace('_', " ")))
            .unwrap_or_else(|| seed.name.clone())
    } else {
        seed.name.clone()
    };
    Ok((
        Region {
            name,
            geometry,
            textures: Arc::new(RegionTextures {
                sizes: texture_sizes,
                surfaces: texture_surfaces,
                sources: materials.sources,
                database: materials.database,
            }),
            instances,
            total,
            cells,
            bounds,
            origin: center,
            camera_bounds,
            terrain,
            ground_count,
            distinct,
        },
        upload,
    ))
}

fn append_heightmaps(
    lib: &Library,
    seed: &Asset,
    center: Vec3,
    radius: f32,
    mesh: &mut Model,
    tile_assets: Option<&[&Asset]>,
    max_vertices: usize,
) -> bool {
    let start = mesh.indices.len();
    let extent = if tile_assets.is_some() {
        TILE_SIDE / 2.
    } else {
        radius + 18.
    };
    let reach = Vec3::new(extent, extent, 0.);
    let region_min = center - reach;
    let region_max = center + reach;
    let mut seen = std::collections::HashSet::new();
    let assets = tile_assets
        .into_iter()
        .flatten()
        .copied()
        .chain(lib.assets.iter().take(if tile_assets.is_some() {
            0
        } else {
            lib.assets.len()
        }));
    for entry in assets.filter(|a| {
        (tile_assets.is_some() || a.file == seed.file)
            && a.format.contains("heightmap")
            && a.size <= 1 << 20
    }) {
        let Ok(data) = decoded_resource(lib, entry) else {
            continue;
        };
        let Ok(tile) = chomp_vfs::pamh::parse(&data) else {
            continue;
        };
        let min = Vec3::from(tile.min);
        let max = Vec3::from(tile.max);
        if !min.is_finite()
            || !max.is_finite()
            || max.x <= min.x
            || max.y <= min.y
            || tile.width < 2
            || tile.height < 2
            || max.x <= region_min.x
            || min.x >= region_max.x
            || max.y <= region_min.y
            || min.y >= region_max.y
            || !seen.insert([min.x, min.y, max.x, max.y].map(f32::to_bits))
        {
            continue;
        }
        let dx = (max.x - min.x) / (tile.width - 1) as f32;
        let dy = (max.y - min.y) / (tile.height - 1) as f32;
        let axis = |lo: f32, hi: f32, tile_min: f32, step: f32, count: usize| {
            let (first, last) = ((lo - tile_min) / step, (hi - tile_min) / step);
            let (first, last) = if tile_assets.is_some() {
                (first.round(), last.round())
            } else {
                (first.floor(), last.ceil())
            };
            let first = first.max(0.) as usize;
            let last = (last as usize).min(count - 1);
            first..=last
        };
        let xs = axis(region_min.x, region_max.x, min.x, dx, tile.width);
        let ys = axis(region_min.y, region_max.y, min.y, dy, tile.height);
        let width = xs.clone().count();
        let height = ys.clone().count();
        if mesh.positions.len() + width * height > max_vertices + 30_000 {
            continue;
        }
        let base = mesh.positions.len() as u32;
        let elevation = |x: usize, y: usize| tile.meters(tile.low[y * tile.width + x]);
        for y in ys {
            for x in xs.clone() {
                let point = Vec3::new(
                    min.x + dx * x as f32,
                    min.y + dy * y as f32,
                    elevation(x, y) - 0.2,
                ) - center;
                let slope_x = (elevation((x + 1).min(tile.width - 1), y)
                    - elevation(x.saturating_sub(1), y))
                    / (2. * dx);
                let slope_y = (elevation(x, (y + 1).min(tile.height - 1))
                    - elevation(x, y.saturating_sub(1)))
                    / (2. * dy);
                mesh.positions.push(point.to_array());
                mesh.normals
                    .push(Vec3::new(-slope_x, -slope_y, 1.).normalize().to_array());
            }
        }
        let width = width as u32;
        for y in 0..height.saturating_sub(1) as u32 {
            for x in 0..width.saturating_sub(1) {
                let i = base + y * width + x;
                mesh.indices
                    .extend([i, i + 1, i + width, i + 1, i + width + 1, i + width]);
            }
        }
    }
    let count = mesh.indices.len() - start;
    if count > 0 {
        mesh.parts.push((
            start as u32,
            count as u32,
            chomp_render::WORLD_TERRAIN_MATERIAL,
        ));
    }
    count > 0
}

type TextureChange = (u16, Option<Arc<chomp_render::Image>>);

struct DetailUpdate {
    changes: Vec<TextureChange>,
    active: HashSet<u16>,
    unavailable: HashSet<u16>,
}

fn nearby_textures(
    textures: &RegionTextures,
    eye: Vec3,
    active: HashSet<u16>,
    mut unavailable: HashSet<u16>,
) -> DetailUpdate {
    let mut distances = vec![f32::INFINITY; textures.sizes.len()];
    for surface in &textures.surfaces {
        let distance = ((eye - surface.center).abs() - surface.extent)
            .max(Vec3::ZERO)
            .length();
        if distance > NEAR_DISTANCE {
            continue;
        }
        let best = &mut distances[surface.material as usize];
        *best = best.min(distance);
    }
    let mut ranked: Vec<_> = distances
        .into_iter()
        .enumerate()
        .filter_map(|(id, distance)| {
            let id = id as u16;
            if !distance.is_finite() || unavailable.contains(&id) {
                return None;
            }
            // Give a retained texture a small advantage to avoid thrashing at the cutoff.
            let score = distance - if active.contains(&id) { 4. } else { 0. };
            Some((score, id))
        })
        .collect();
    ranked.sort_unstable_by(|(a, ai), (b, bi)| a.total_cmp(b).then_with(|| ai.cmp(bi)));

    let mut changes = Vec::new();
    let mut wanted = HashSet::new();
    for (_, id) in ranked {
        if wanted.len() == NEAR_TEXTURES {
            break;
        }
        if active.contains(&id) {
            wanted.insert(id);
            continue;
        }
        let higher = || {
            let source = textures.sources.get(&id)?;
            let (store, index) = textures.database.find(source.hash)?;
            let base = (*textures.sizes.get(id as usize)?)?;
            let hi = world_texture(store, index, NEAR_TEXTURE_SIDE, source.kind)?;
            (hi.width.max(hi.height) > base).then_some(hi)
        };
        if let Some(image) = higher() {
            changes.push((id, Some(Arc::new(image))));
            wanted.insert(id);
        } else {
            unavailable.insert(id);
        }
    }
    let mut evictions: Vec<_> = active.difference(&wanted).map(|&id| (id, None)).collect();
    evictions.append(&mut changes);
    DetailUpdate {
        changes: evictions,
        active: wanted,
        unavailable,
    }
}

fn world_picture(
    frame: Option<Arc<RenderImage>>,
    area: Option<Rc<Cell<Area>>>,
    bg: [f32; 3],
) -> impl IntoElement {
    canvas(
        move |b, window, _| {
            if let Some(area) = area {
                area.set((b, window.scale_factor(), bg));
            }
        },
        move |bounds, _, window, _| {
            if let Some(img) = frame {
                let _ = window.paint_image(bounds, Corners::default(), img, 0, false);
            }
        },
    )
    .size_full()
}

fn travel_transition(t: &Theme) -> Div {
    let background = t.bg_app;
    div().absolute().inset_0().child(
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(380.))
                    .max_w_full()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .text_color(t.text)
                    .child(tr("Traveling…"))
                    .child(loading_track(t, "world-travel", None)),
            )
            .with_animation(
                "world-travel-fade",
                Animation::new(Duration::from_millis(360)),
                move |panel, progress| panel.bg(background.opacity(0.72 + progress * 0.26)),
            ),
    )
}

fn world_loading(t: &Theme, progress: u8) -> Div {
    let stage = match progress {
        0..=4 => tr("Finding map region…"),
        5..=22 => tr("Reading map placements…"),
        23..=34 => tr("Finding map assets…"),
        35..=89 => tr("Loading models and textures…"),
        90..=97 => tr("Preparing terrain…"),
        _ => tr("Preparing the first frame…"),
    };
    div()
        .w(px(460.))
        .max_w_full()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(ui::mono(t, stage.to_string()).text_color(t.text))
                .child(ui::mono(t, format!("{progress}%")).text_color(t.text)),
        )
        .child(loading_track(
            t,
            "world-loading-animation",
            Some(f32::from(progress) / 100.),
        ))
}

#[derive(Clone, Copy)]
struct WorldTravel {
    center: Vec3,
}

struct TiledWorld {
    catalog: Arc<WorldCatalog>,
    regions: HashMap<TileKey, (TileDetail, Arc<Region>)>,
    loading: Option<TileKey>,
    uploading: Option<TileKey>,
    prepared_region: Option<(TileDetail, Arc<Region>)>,
    opening: Vec<TileKey>,
    empty: HashSet<(TileKey, TileDetail)>,
    next_probe: Instant,
}

fn read_tile(
    lib: &Library,
    catalog: &WorldCatalog,
    tile: TileKey,
    height: f32,
    progress: &AtomicU8,
) -> Result<(Region, WorldUpload), String> {
    read_tile_detail(lib, catalog, tile, height, TileDetail::Near, progress)
}

fn read_tile_detail(
    lib: &Library,
    catalog: &WorldCatalog,
    tile: TileKey,
    height: f32,
    detail: TileDetail,
    progress: &AtomicU8,
) -> Result<(Region, WorldUpload), String> {
    let center = tile.center().extend(height);
    let seed = catalog
        .tile_seed(lib, center, TILE_SIDE * std::f32::consts::FRAC_1_SQRT_2)
        .ok_or_else(|| tr("No supported map region with matching models was found.").to_string())?;
    let (region, mut upload) = read_world_area(
        lib,
        Some(seed),
        Some((catalog, center)),
        Some((tile, detail)),
        progress,
    )?;
    // Each tile keeps local CPU geometry. The renderer shares world coordinates across tiles.
    for transform in &mut upload.instances.transforms {
        transform.translation = (Vec3::from(transform.translation) + center).to_array();
    }
    for draw in &mut upload.instances.draws {
        if let Some((point, _)) = &mut draw.visibility {
            *point += center;
        }
    }
    let tile_extent = Vec3::new(TILE_SIDE * 0.5, TILE_SIDE * 0.5, 128.);
    let (lo, hi) = region.instances.iter().fold(
        (center - tile_extent, center + tile_extent),
        |(lo, hi), item| {
            let origin = item.center + center;
            let extent = Vec3::splat(item.radius);
            (lo.min(origin - extent), hi.max(origin + extent))
        },
    );
    upload.instances.visibility_bounds = Some((lo, hi));
    upload.instances.bounds.0 += center;
    Ok((region, upload))
}

fn tile_camera(point: Vec3, heading: Option<View>) -> View {
    let mut camera = heading.unwrap_or(View {
        yaw: -2.09,
        pitch: 0.64,
        shading: Shading::Textured,
        ..View::default()
    });
    camera.fly_eye =
        Some((point + look_back(camera.yaw, camera.pitch) * (TILE_SIDE * 0.9)).to_array());
    camera
}

pub(super) struct WorldView {
    pub(super) cartographic: bool,
    pub(super) viewport_expanded: bool,
    map_area: Rc<Cell<Bounds<Pixels>>>,
    map_status: Option<SharedString>,
    travel_press: Option<gpui::Point<Pixels>>,
    map_center: Vec2,
    map_zoom: f32,
    map_tilt: bool,
    map_dpi: Rc<Cell<f32>>,
    map_detail: Option<Arc<CartographyDetail>>,
    hud_detail: Option<Arc<CartographyDetail>>,
    detail_request: Option<DetailView>,
    search: String,
    search_caret: usize,
    search_anchor: Option<usize>,
    search_focus: FocusHandle,
    tiled: Option<TiledWorld>,
    travel_frame: Option<Arc<RenderImage>>,
    tile_reader: Arc<std::sync::Mutex<()>>,
    progress: u8,
    region: Option<Arc<Region>>,
    error: Option<SharedString>,
    viewer: Option<Viewer>,
    shown: u64,
    view: View,
    frame: Option<(View, Arc<RenderImage>)>,
    sent: Option<View>,
    area: Rc<Cell<Area>>,
    drag: Option<(gpui::Point<Pixels>, f32)>,
    keys: u8,
    fast: bool,
    velocity: Vec3,
    tick: Instant,
    last_motion: Instant,
    focus_listeners: Vec<gpui::Subscription>,
    pub(super) focus: FocusHandle,
    selected: Option<u32>,
    detail_tile: Option<TileKey>,
    detail_busy: bool,
    detail_last: Option<(Instant, Vec3)>,
    detail_active: HashSet<u16>,
    detail_unavailable: HashSet<u16>,
    detail_uploads: VecDeque<TextureChange>,
    last_upload: Option<Instant>,
}

impl Chomp {
    pub(super) fn open_world(&mut self, asset: Option<u32>, cx: &mut Context<Self>) {
        self.screen = Screen::World;
        if !self.assets_ready() {
            cx.notify();
            return;
        }
        if asset.is_none() && self.world.as_ref().is_some_and(|w| w.error.is_none()) {
            cx.notify();
            return;
        }
        self.start_world(asset, None, cx);
    }

    fn start_world(
        &mut self,
        asset: Option<u32>,
        travel: Option<WorldTravel>,
        cx: &mut Context<Self>,
    ) {
        let Some(lib) = self.lib.clone() else { return };
        if self
            .world
            .as_ref()
            .is_some_and(|w| w.region.is_none() && w.error.is_none())
        {
            return;
        }
        let catalog = self.world_catalog.clone();
        let use_tiles = asset.is_none() || travel.is_some();
        self.release_cartography_details();
        let mut previous = self.world.take();
        let retired = previous.as_mut().and_then(|w| w.viewer.take());
        let tile_reader = previous
            .as_ref()
            .map_or_else(Default::default, |w| w.tile_reader.clone());
        let reader = tile_reader.clone();
        let travel_frame =
            travel.and_then(|_| previous.as_mut()?.frame.take().map(|(_, frame)| frame));
        let previous = previous.map(|mut w| {
            if let Some((_, frame)) = w.frame.take() {
                self.stale.push(frame);
            }
            (
                w.search,
                w.search_caret,
                w.search_anchor,
                w.search_focus,
                w.focus,
            )
        });
        let (search, search_caret, search_anchor, search_focus, focus) = previous
            .unwrap_or_else(|| (String::new(), 0, None, cx.focus_handle(), cx.focus_handle()));
        let area = Rc::new(Cell::new((Bounds::default(), 1., [0.1; 3])));
        self.world = Some(WorldView {
            cartographic: false,
            viewport_expanded: false,
            map_area: Rc::new(Cell::new(Bounds::default())),
            map_status: None,
            travel_press: None,
            map_center: Vec2::ZERO,
            map_zoom: 1.,
            map_tilt: true,
            map_dpi: Rc::new(Cell::new(1.)),
            map_detail: None,
            hud_detail: None,
            detail_request: None,
            search,
            search_caret,
            search_anchor,
            search_focus,
            tiled: None,
            travel_frame,
            tile_reader,
            progress: 0,
            region: None,
            error: None,
            viewer: None,
            shown: 0,
            view: View {
                shading: Shading::Textured,
                ..Default::default()
            },
            frame: None,
            sent: None,
            area: area.clone(),
            drag: None,
            focus,
            selected: None,
            keys: 0,
            fast: false,
            velocity: Vec3::ZERO,
            tick: Instant::now(),
            last_motion: Instant::now(),
            focus_listeners: Vec::new(),
            detail_tile: None,
            detail_busy: false,
            detail_last: None,
            detail_active: HashSet::new(),
            detail_unavailable: HashSet::new(),
            detail_uploads: VecDeque::new(),
            last_upload: None,
        });
        cx.notify();
        let progress = Arc::new(AtomicU8::new(0));
        let report = progress.clone();
        let loading_area = area.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
                if !this
                    .update(cx, |this, cx| {
                        let Some(w) = this
                            .world
                            .as_mut()
                            .filter(|w| Rc::ptr_eq(&w.area, &loading_area))
                        else {
                            return false;
                        };
                        if w.region.is_some() || w.error.is_some() {
                            return false;
                        }
                        let next = report.load(Ordering::Relaxed);
                        if w.progress != next {
                            w.progress = next;
                            if this.screen == Screen::World {
                                cx.notify();
                            }
                        }
                        true
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if let Some(viewer) = retired {
                        viewer.retire();
                    }
                    let _reservation = reader.lock().unwrap();
                    if !use_tiles {
                        return read_region(&lib, asset, None, &progress)
                            .map(|(region, upload)| (region, upload, None));
                    }
                    let catalog = catalog.unwrap_or_else(|| Arc::new(WorldCatalog::load(&lib)));
                    let point = travel
                        .map(|travel| travel.center)
                        .or_else(|| catalog.starting_position(&lib))
                        .ok_or_else(|| {
                            tr("No supported map region with matching models was found.")
                                .to_string()
                        })?;
                    let tile = TileKey::at(point.truncate());
                    read_tile(&lib, &catalog, tile, point.z, &progress)
                        .map(|(region, upload)| (region, upload, Some((catalog, tile, point))))
                })
                .await;
            let started = this
                .update(cx, |this, cx| {
                    let Some(w) = this.world.as_mut().filter(|w| Rc::ptr_eq(&w.area, &area)) else {
                        return false;
                    };
                    match result {
                        Ok((region, upload, tiled)) => {
                            w.progress = 98;
                            let mut viewer = Viewer::new();
                            let region = Arc::new(region);
                            if let Some((catalog, key, point)) = tiled {
                                w.view = tile_camera(point, None);
                                w.shown = viewer.show_world_tiles();
                                viewer.world_tile(w.shown, key.id(), Some(upload));
                                w.tiled = Some(TiledWorld {
                                    catalog: catalog.clone(),
                                    regions: [(key, (TileDetail::Near, region.clone()))].into(),
                                    loading: None,
                                    uploading: Some(key),
                                    prepared_region: None,
                                    opening: opening_tiles(point.truncate()),
                                    empty: HashSet::new(),
                                    next_probe: Instant::now(),
                                });
                                this.world_catalog = Some(catalog);
                                this.world_catalog_loading = false;
                            } else {
                                w.view = overview(&region);
                                w.shown = viewer.show_world(upload);
                            }
                            w.viewer = Some(viewer);
                            w.region = Some(region);
                        }
                        Err(err) => w.error = Some(err.into()),
                    }
                    cx.notify();
                    w.viewer.is_some()
                })
                .unwrap_or(false);
            if !started {
                return;
            }
            let _ = this.update(cx, |this, cx| this.load_cartography(cx));
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                if !this
                    .update(cx, |this, cx| {
                        this.update_cartography_detail(&area, cx);
                        let Some(w) = this.world.as_mut().filter(|w| Rc::ptr_eq(&w.area, &area))
                        else {
                            return false;
                        };
                        if this.screen != Screen::World || w.cartographic {
                            w.stop_moving();
                            return true;
                        }
                        let (b, scale, bg) = w.area.get();
                        let now = Instant::now();
                        let dt = (now - std::mem::replace(&mut w.tick, now))
                            .as_secs_f32()
                            .min(0.05);
                        if w.tiled
                            .as_ref()
                            .is_some_and(|tiled| !tiled.opening.is_empty())
                        {
                            w.stop_moving();
                        } else {
                            w.advance(dt);
                        }
                        let Some(viewer) = w.viewer.as_ref() else {
                            return false;
                        };
                        let (width, height) = viewport_size(
                            f32::from(b.size.width) * scale,
                            f32::from(b.size.height) * scale,
                            now.saturating_duration_since(w.last_motion)
                                < Duration::from_millis(140),
                        );
                        let v = View {
                            width,
                            height,
                            background: bg,
                            ..w.view
                        };
                        if w.sent != Some(v) {
                            w.sent = Some(v);
                            if v.width > 0 && v.height > 0 {
                                viewer.view(v);
                            }
                        }
                        if let Some(f) = viewer.take_frame().filter(|f| f.model == w.shown)
                            && let Some(img) = image::RgbaImage::from_raw(f.width, f.height, f.bgra)
                        {
                            if let Some((_, old)) = w.frame.replace((
                                f.view,
                                Arc::new(RenderImage::new(vec![image::Frame::new(img)])),
                            )) {
                                this.stale.push(old);
                            }
                            if w.tiled
                                .as_ref()
                                .is_none_or(|tiled| tiled.opening.is_empty())
                                && let Some(old) = w.travel_frame.take()
                            {
                                this.stale.push(old);
                            }
                            cx.notify();
                        }
                        if w.error.is_none()
                            && let Some(error) = viewer.error()
                        {
                            w.error = Some(error.into());
                            cx.notify();
                        }
                        if let Some(tiled) = w.tiled.as_mut()
                            && let Some((scene, tile)) = viewer.take_uploaded_tile()
                            && scene == w.shown
                            && tiled.uploading.is_some_and(|key| key.id() == tile)
                        {
                            let key = tiled.uploading.take().unwrap();
                            if let Some(region) = tiled.prepared_region.take() {
                                tiled.regions.insert(key, region);
                            }
                        }
                        if w.frame.is_some() {
                            this.load_world_catalog(cx);
                        }
                        this.schedule_world_tile(now, cx);
                        this.refresh_world_textures(now, cx);
                        true
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn schedule_world_tile(&mut self, now: Instant, cx: &mut Context<Self>) {
        let (Some(w), Some(lib)) = (self.world.as_mut(), self.lib.clone()) else {
            return;
        };
        let Some(tiled) = w.tiled.as_mut() else {
            return;
        };
        if tiled.loading.is_some() || tiled.uploading.is_some() || now < tiled.next_probe {
            return;
        }
        tiled.next_probe = now + Duration::from_millis(60);
        let Some(eye) = w.view.fly_eye.map(Vec3::from) else {
            return;
        };
        let height = w.region.as_ref().map_or(eye.z, |r| r.origin.z);
        let direction = look_back(w.view.yaw, w.view.pitch);
        let distance = if direction.z > 0.15 {
            ((eye.z - height) / direction.z).clamp(0., 400.)
        } else {
            0.
        };
        let focus = (eye - direction * distance).truncate();
        let focal_tile = TileKey::at(focus);
        if let Some((_, region)) = tiled.regions.get(&focal_tile) {
            w.region = Some(region.clone());
        }
        let critical = if tiled.opening.is_empty() {
            coverage_tiles(eye.truncate(), focus, w.velocity.truncate())
        } else {
            tiled.opening.retain(|key| {
                !tiled.regions.contains_key(key)
                    && !(tiled.empty.contains(&(*key, TileDetail::Far))
                        && tiled.empty.contains(&(*key, TileDetail::Near)))
            });
            w.progress = 92 + (8 - tiled.opening.len().min(8)) as u8;
            if tiled.opening.is_empty() {
                if let Some(old) = w.travel_frame.take() {
                    self.stale.push(old);
                }
                cx.notify();
            }
            tiled.opening.clone()
        };
        let near = desired_tiles(focus, w.velocity.truncate());
        let far = distant_tiles(focus, -direction.truncate(), &near);
        let wanted =
            |key: &TileKey| near.contains(key) || far.contains(key) || critical.contains(key);
        tiled.empty.retain(|(key, _)| wanted(key));
        let coverage_task = critical.iter().copied().find_map(|key| {
            if tiled.regions.contains_key(&key) {
                return None;
            }
            [TileDetail::Far, TileDetail::Near]
                .into_iter()
                .find(|detail| !tiled.empty.contains(&(key, *detail)))
                .map(|detail| (key, detail))
        });
        let near_task = near.iter().copied().find(|key| {
            !tiled.empty.contains(&(*key, TileDetail::Near))
                && tiled
                    .regions
                    .get(key)
                    .is_none_or(|(level, _)| *level == TileDetail::Far)
        });
        let far_task = far.iter().copied().find(|key| {
            !tiled.empty.contains(&(*key, TileDetail::Far)) && !tiled.regions.contains_key(key)
        });
        let viewer = w.viewer.as_ref().unwrap();
        let dirty_far = far.iter().rev().copied().find(|key| {
            !tiled.empty.contains(&(*key, TileDetail::Far))
                && tiled
                    .regions
                    .get(key)
                    .is_some_and(|(level, _)| *level == TileDetail::Near)
        });
        let near_full = tiled
            .regions
            .values()
            .filter(|(level, _)| *level == TileDetail::Near)
            .count()
            >= RESIDENT_TILES;
        // Keep solid coverage ahead of the camera before upgrading geometry
        // or demoting cells it has already passed.
        let task = if coverage_task.is_some() {
            coverage_task
        } else if near_full && near_task.is_some() && dirty_far.is_some() {
            dirty_far.map(|key| (key, TileDetail::Far))
        } else {
            let near_ready = near
                .iter()
                .filter(|key| tiled.regions.contains_key(key))
                .count();
            if near_ready >= 6
                && !tiled.regions.is_empty()
                && tiled.regions.len() < 17
                && near_task != Some(focal_tile)
            {
                far_task
                    .map(|key| (key, TileDetail::Far))
                    .or(near_task.map(|key| (key, TileDetail::Near)))
            } else {
                near_task
                    .map(|key| (key, TileDetail::Near))
                    .or(far_task.or(dirty_far).map(|key| (key, TileDetail::Far)))
            }
        };
        let Some((key, detail)) = task else { return };
        let needs_room = !tiled.regions.contains_key(&key)
            && tiled.regions.len() >= RESIDENT_TILES + DISTANT_TILES;
        if needs_room || (near_full && detail == TileDetail::Near) {
            let Some(old) = tiled
                .regions
                .iter()
                .filter(|(old, (quality, _))| {
                    *old != &focal_tile
                        && (!wanted(old) || (coverage_task.is_some() && !critical.contains(old)))
                        && (!near_full
                            || detail != TileDetail::Near
                            || *quality == TileDetail::Near)
                })
                .map(|(&old, _)| old)
                .max_by(|a, b| {
                    a.center()
                        .distance_squared(focus)
                        .total_cmp(&b.center().distance_squared(focus))
                })
            else {
                return;
            };
            if let Some((_, region)) = tiled.regions.remove(&old)
                && w.region
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &region))
            {
                w.region = tiled
                    .regions
                    .values()
                    .next()
                    .map(|(_, region)| region.clone());
            }
            viewer.world_tile(w.shown, old.id(), None);
        }
        tiled.loading = Some(key);
        let catalog = tiled.catalog.clone();
        let area = w.area.clone();
        let reader = w.tile_reader.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let _reservation = reader.lock().unwrap();
                    read_tile_detail(&lib, &catalog, key, height, detail, &AtomicU8::new(0))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(w) = this.world.as_mut().filter(|w| Rc::ptr_eq(&w.area, &area)) else {
                    return;
                };
                let Some(tiled) = w.tiled.as_mut() else {
                    return;
                };
                tiled.loading = None;
                match result {
                    Ok((region, upload)) => {
                        let viewer = w.viewer.as_ref().unwrap();
                        viewer.world_tile(w.shown, key.id(), Some(upload));
                        tiled.prepared_region = Some((detail, Arc::new(region)));
                        tiled.uploading = Some(key);
                    }
                    Err(_) => {
                        tiled.empty.insert((key, detail));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_world_catalog(&mut self, cx: &mut Context<Self>) {
        if self.world_catalog.is_some() || self.world_catalog_loading {
            return;
        }
        let Some(lib) = self.lib.clone() else { return };
        self.world_catalog_loading = true;
        cx.spawn(async move |this, cx| {
            let source = lib.clone();
            let catalog = cx
                .background_executor()
                .spawn(async move { WorldCatalog::load(&source) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .lib
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &lib))
                {
                    this.world_catalog = Some(Arc::new(catalog));
                    this.world_catalog_loading = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn refresh_world_textures(&mut self, now: Instant, cx: &mut Context<Self>) {
        let Some(w) = self.world.as_mut() else { return };
        let tile = w.tiled.as_ref().and_then(|_| {
            w.region
                .as_ref()
                .map(|region| TileKey::at(region.origin.truncate()))
        });
        if w.detail_tile != tile {
            if w.detail_busy {
                return;
            }
            if let (Some(viewer), Some(old)) = (&w.viewer, w.detail_tile) {
                let reset = w.detail_active.drain().map(|id| (id, None)).collect();
                viewer.world_tile_textures(w.shown, old.id(), reset);
            }
            w.detail_tile = tile;
            w.detail_last = None;
            w.detail_unavailable.clear();
            w.detail_uploads.clear();
        }
        if tile.is_some_and(|key| {
            w.tiled
                .as_ref()
                .and_then(|tiled| tiled.regions.get(&key))
                .is_none_or(|(detail, _)| *detail == TileDetail::Far)
        }) {
            return;
        }
        if !w.detail_uploads.is_empty() {
            if w.last_upload
                .is_none_or(|then| now.duration_since(then) >= Duration::from_millis(32))
                && let Some(viewer) = &w.viewer
            {
                let count = w
                    .detail_uploads
                    .len()
                    .min(if tile.is_some() { 1 } else { 4 });
                let changes = w.detail_uploads.drain(..count).collect();
                if let Some(tile) = tile {
                    viewer.world_tile_textures(w.shown, tile.id(), changes);
                } else {
                    viewer.world_textures(w.shown, changes);
                }
                w.last_upload = Some(now);
            }
            return;
        }
        let (Some(eye), Some(textures)) = (
            w.view.fly_eye.map(Vec3::from),
            w.region.as_ref().map(|region| region.textures.clone()),
        ) else {
            return;
        };
        let offset = if tile.is_some() {
            w.region.as_ref().unwrap().origin
        } else {
            Vec3::ZERO
        };
        if w.detail_busy
            || w.frame.is_none()
            || w.detail_last.is_some_and(|(then, previous)| {
                now.duration_since(then) < Duration::from_millis(350)
                    || eye.distance_squared(previous) < 36.
            })
        {
            return;
        }
        w.detail_busy = true;
        w.detail_last = Some((now, eye));
        let area = w.area.clone();
        let active = w.detail_active.clone();
        let unavailable = w.detail_unavailable.clone();
        let original_textures = textures.clone();
        cx.spawn(async move |this, cx| {
            let update = cx
                .background_executor()
                .spawn(async move { nearby_textures(&textures, eye - offset, active, unavailable) })
                .await;
            let _ = this.update(cx, |this, _| {
                let Some(w) = this.world.as_mut().filter(|w| Rc::ptr_eq(&w.area, &area)) else {
                    return;
                };
                w.detail_busy = false;
                if w.region
                    .as_ref()
                    .is_none_or(|region| !Arc::ptr_eq(&region.textures, &original_textures))
                {
                    w.detail_last = None;
                    return;
                }
                w.detail_unavailable = update.unavailable;
                if this.screen != Screen::World
                    || w.view
                        .fly_eye
                        .map(Vec3::from)
                        .is_none_or(|current| current.distance_squared(eye) > 144.)
                {
                    w.detail_last = None;
                    return;
                }
                w.detail_active = update.active;
                w.detail_uploads.extend(update.changes);
            });
        })
        .detach();
    }

    pub(super) fn focus_world_search(&self, window: &mut Window) -> bool {
        let Some(w) = self
            .world
            .as_ref()
            .filter(|w| self.world_catalog.is_some() && (w.region.is_some() || w.error.is_some()))
        else {
            return false;
        };
        window.focus(&w.search_focus);
        true
    }

    fn world_search_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(w) = self.world.as_mut() else { return };
        let key = &event.keystroke;
        if key.modifiers.alt || key.modifiers.platform {
            return;
        }
        let mut line = super::search_ui::Line {
            text: &mut w.search,
            caret: w.search_caret,
            anchor: w.search_anchor,
        };
        let done = line.key(
            &key.key,
            key.modifiers.control,
            key.modifiers.shift,
            key.key_char.as_deref(),
            || cx.read_from_clipboard().and_then(|item| item.text()),
        );
        w.search_caret = line.caret;
        w.search_anchor = line.anchor;
        if let Some(copy) = done.copy {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy));
        }
        if done.used {
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn world_search(
        &self,
        w: &WorldView,
        t: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(catalog) = &self.world_catalog else {
            return div()
                .text_size(px(12.))
                .text_color(t.text_muted)
                .child(tr("Indexing map destinations…"));
        };
        let focused = w.search_focus.is_focused(window);
        let display = if focused {
            format!(
                "{}│{}",
                &w.search[..w.search_caret],
                &w.search[w.search_caret..]
            )
        } else if w.search.is_empty() {
            tr("Search a district or enter X, Y").into()
        } else {
            w.search.clone()
        };
        let results = if focused {
            world_destinations(catalog, &w.search)
        } else {
            Vec::new()
        };
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .id("world-search")
                    .track_focus(&w.search_focus)
                    .h(px(32.))
                    .w(px(350.))
                    .max_w_full()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(8.))
                    .rounded(px(3.))
                    .border_1()
                    .border_color(if focused { t.text } else { t.border })
                    .bg(t.bg_raised)
                    .cursor_text()
                    .overflow_hidden()
                    .child(ui::icon("icons/search.svg", 15., t.text_muted))
                    .child(
                        div()
                            .whitespace_nowrap()
                            .text_color(if focused || !w.search.is_empty() {
                                t.text
                            } else {
                                t.text_muted
                            })
                            .child(display),
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.focus_world_search(window);
                        cx.notify();
                    }))
                    .on_key_down(cx.listener(Self::world_search_key))
                    .on_action(cx.listener(|this, _: &Open, window, cx| {
                        cx.stop_propagation();
                        let Some(w) = this.world.as_ref() else { return };
                        if let Some((_, travel)) = this.world_catalog.as_ref().and_then(|catalog| {
                            world_destinations(catalog, &w.search).into_iter().next()
                        }) {
                            window.focus(&w.focus);
                            this.close_cartography(window, cx);
                            this.start_world(None, Some(travel), cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &Escape, window, cx| {
                        cx.stop_propagation();
                        if let Some(w) = &this.world {
                            window.focus(&w.focus);
                            cx.notify();
                        }
                    })),
            )
            .children((focused && results.is_empty()).then(|| {
                div()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(tr("No map destinations found."))
            }))
            .children(
                results
                    .into_iter()
                    .enumerate()
                    .map(|(index, (name, travel))| {
                        let focus = w.focus.clone();
                        div()
                            .id(("world-destination", index))
                            .w(px(350.))
                            .max_w_full()
                            .px(px(8.))
                            .py(px(4.))
                            .rounded(px(3.))
                            .cursor_pointer()
                            .bg(t.bg_raised)
                            .hover(|row| row.bg(t.icon_disc))
                            .child(name)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                window.focus(&focus);
                                this.close_cartography(window, cx);
                                this.start_world(None, Some(travel), cx);
                            }))
                    }),
            )
    }

    pub(super) fn toggle_world_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(w) = self
            .world
            .as_mut()
            .filter(|w| !w.cartographic && w.region.is_some())
        {
            w.viewport_expanded = !w.viewport_expanded;
            window.focus(&w.focus);
            cx.notify();
        }
    }
    pub(super) fn toggle_world_map(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.world.as_ref().is_some_and(|w| w.cartographic) {
            self.close_cartography(window, cx);
        } else if self.world.as_ref().is_some_and(|w| w.region.is_some()) {
            self.open_cartography(window, cx);
        }
    }

    fn open_cartography(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(w) = self.world.as_mut() else { return };
        w.cartographic = true;
        w.stop_moving();
        w.drag = None;
        w.map_status = None;
        w.travel_press = None;
        if let Some(map) = &self.world_cartography
            && w.map_center == Vec2::ZERO
        {
            w.map_center = (map.min + map.max) * 0.5;
        }
        window.focus(&w.focus);
        self.load_cartography(cx);
        cx.notify();
    }

    pub(super) fn close_cartography(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(w) = self.world.as_mut().filter(|w| w.cartographic) else {
            return;
        };
        w.cartographic = false;
        w.drag = None;
        window.focus(&w.focus);
        cx.notify();
    }

    pub(super) fn release_cartography_details(&mut self) {
        if let Some(w) = &mut self.world {
            for detail in [w.map_detail.take(), w.hud_detail.take()]
                .into_iter()
                .flatten()
            {
                self.stale.push(detail.image.clone());
            }
        }
    }

    fn update_cartography_detail(&mut self, identity: &Rc<Cell<Area>>, cx: &mut Context<Self>) {
        let (Some(w), Some(map)) = (
            self.world
                .as_mut()
                .filter(|w| Rc::ptr_eq(&w.area, identity)),
            self.world_cartography.clone(),
        ) else {
            return;
        };
        if self.screen != Screen::World || w.detail_request.is_some() {
            return;
        }
        let cartographic = w.cartographic;
        let (center, scale, width, height, dpi, tilted) = if cartographic {
            let bounds = w.map_area.get();
            if w.map_zoom < 3. || bounds.size.width <= px(1.) || bounds.size.height <= px(1.) {
                return;
            }
            let (_, scale) = map.layout(bounds, w.map_center, w.map_zoom);
            (
                w.map_center,
                scale,
                f32::from(bounds.size.width),
                f32::from(bounds.size.height),
                w.map_dpi.get(),
                w.map_tilt && w.map_zoom >= 6.,
            )
        } else {
            if w.tiled.as_ref().is_some_and(|t| !t.opening.is_empty()) || w.frame.is_none() {
                return;
            }
            let Some(position) = w.world_position() else {
                return;
            };
            (position.truncate(), 0.35, 188., 132., w.area.get().1, false)
        };
        let density = dpi.max(1.).min(1536. / width.max(height));
        let width = (width * density).round().max(1.) as u32;
        let height = (height * density).round().max(1.) as u32;
        let request = DetailView {
            center,
            scale: scale * density,
            width,
            height,
            tilted,
        };
        let old = if cartographic {
            &w.map_detail
        } else {
            &w.hud_detail
        };
        if old.as_ref().is_some_and(|old| {
            old.view.width == width
                && old.view.height == height
                && old.view.tilted == tilted
                && (old.view.scale - request.scale).abs() < 0.001
                && old.view.center.distance(center) * request.scale
                    < if cartographic { 12. } else { 20. }
        }) {
            return;
        }
        w.detail_request = Some(request);
        let identity = identity.clone();
        cx.spawn(async move |this, cx| {
            let detail = cx
                .background_executor()
                .spawn(async move { map.detail(request) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(w) = this
                    .world
                    .as_mut()
                    .filter(|w| Rc::ptr_eq(&w.area, &identity))
                else {
                    return;
                };
                w.detail_request = None;
                let slot = if cartographic {
                    &mut w.map_detail
                } else {
                    &mut w.hud_detail
                };
                if let Some(old) = slot.replace(Arc::new(detail)) {
                    this.stale.push(old.image.clone());
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_cartography(&mut self, cx: &mut Context<Self>) {
        if self.world_cartography.is_some()
            || self.world_cartography_loading
            || self.world_cartography_error.is_some()
        {
            return;
        }
        let Some(lib) = self.lib.clone() else { return };
        self.world_cartography_error = None;
        self.world_cartography_loading = true;
        cx.spawn(async move |this, cx| {
            let source = lib.clone();
            let result = cx
                .background_executor()
                .spawn(async move { super::world_cartography::Cartography::load(&source) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this
                    .lib
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &lib))
                {
                    return;
                }
                this.world_cartography_loading = false;
                match result {
                    Ok(map) => {
                        if let Some(w) = this.world.as_mut() {
                            w.map_center = (map.min + map.max) * 0.5;
                        }
                        this.world_cartography = Some(Arc::new(map));
                    }
                    Err(error) => this.world_cartography_error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn cartography_screen(
        &self,
        w: &WorldView,
        t: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .child(ui::display(t, tr("Map 2D"), 23.))
            .child(
                ui::button(
                    t,
                    "world-tilt",
                    if w.map_tilt && w.map_zoom >= 6. {
                        tr("Top view")
                    } else {
                        tr("Tilted view")
                    },
                    Variant::Secondary,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(w) = this.world.as_mut() {
                        w.map_tilt = !(w.map_tilt && w.map_zoom >= 6.);
                        if w.map_tilt {
                            w.map_zoom = w.map_zoom.max(18.);
                        }
                        cx.notify();
                    }
                })),
            )
            .child(
                ui::button(
                    t,
                    "world-cartography-back",
                    tr("View 3D"),
                    Variant::Secondary,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.close_cartography(window, cx)
                })),
            );
        let mut root = div()
            .track_focus(&w.focus)
            .flex()
            .flex_1()
            .min_h_0()
            .size_full()
            .flex_col()
            .gap(px(12.))
            .p(px(16.))
            .child(header)
            .child(self.world_search(w, t, window, cx));
        let Some(map) = self.world_cartography.clone() else {
            return root
                .child(
                    div().flex_1().flex().items_center().justify_center().child(
                        self.world_cartography_error
                            .clone()
                            .unwrap_or_else(|| tr("Reading map cartography…").into()),
                    ),
                )
                .into_any_element();
        };
        let (center, zoom, area) = (w.map_center, w.map_zoom, w.map_area.clone());
        let player = w.world_position().map(Vec3::truncate);
        let forward = -look_back(w.view.yaw, w.view.pitch)
            .truncate()
            .normalize_or_zero();
        let detail = w
            .map_detail
            .clone()
            .filter(|d| w.map_zoom >= 3. && d.view.tilted == (w.map_tilt && w.map_zoom >= 6.));
        let dpi = w.map_dpi.clone();
        let marker = t.accent;
        let marker_edge = t.bg_app;
        let map_surface = canvas(
            move |bounds, window, _| {
                area.set(bounds);
                dpi.set(window.scale_factor());
            },
            move |bounds, _, window, _| {
                let (layout, scale) = map.layout(bounds, center, zoom);
                let _ = window.paint_image(layout, Corners::default(), map.image.clone(), 0, false);
                let detail_frame = detail
                    .as_ref()
                    .and_then(|d| detail_layout(d, bounds, center, scale).map(|rect| (d, rect)));
                if let Some((d, rect)) = detail_frame {
                    let _ = window.paint_image(rect, Corners::default(), d.image.clone(), 0, false);
                }
                if let Some(player) = player {
                    let mut p = point(
                        layout.origin.x + px((player.x - map.min.x) * scale),
                        layout.origin.y + px((map.max.y - player.y) * scale),
                    );
                    if let Some((d, rect)) = detail_frame
                        && d.view.tilted
                    {
                        let projected = d.view.project(player.extend(0.));
                        p = rect.origin
                            + point(
                                rect.size.width * (projected.x / d.view.width as f32),
                                rect.size.height * (projected.y / d.view.height as f32),
                            );
                    }
                    paint_map_marker(window, p, forward, marker, marker_edge);
                }
            },
        )
        .size_full();
        root = root
            .child(
                div()
                    .id("world-cartographic-view")
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .bg(t.bg_raised)
                    .child(map_surface)
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, e: &gpui::MouseDownEvent, _, _| {
                            if let Some(w) = this.world.as_mut() {
                                w.drag = Some((e.position, 0.));
                            }
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                        let (Some(w), Some(map)) = (this.world.as_mut(), &this.world_cartography)
                        else {
                            return;
                        };
                        let Some((last, _)) = w.drag else {
                            return;
                        };
                        let delta = Vec2::new(
                            f32::from(e.position.x - last.x),
                            f32::from(e.position.y - last.y),
                        );
                        let (_, scale) = map.layout(w.map_area.get(), w.map_center, w.map_zoom);
                        w.map_center = (w.map_center + Vec2::new(-delta.x, delta.y) / scale)
                            .clamp(map.min, map.max);
                        w.drag = Some((e.position, 0.));
                        cx.notify();
                    }))
                    .on_mouse_up(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _: &gpui::MouseUpEvent, _, _| {
                            if let Some(w) = this.world.as_mut() {
                                w.drag = None;
                            }
                        }),
                    )
                    .on_mouse_up_out(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _: &gpui::MouseUpEvent, _, _| {
                            if let Some(w) = this.world.as_mut() {
                                w.drag = None;
                            }
                        }),
                    )
                    .on_scroll_wheel(cx.listener(|this, e: &gpui::ScrollWheelEvent, _, cx| {
                        let (Some(w), Some(map)) = (this.world.as_mut(), &this.world_cartography)
                        else {
                            return;
                        };
                        let area = w.map_area.get();
                        let before = map.coordinate(area, w.map_center, w.map_zoom, e.position);
                        w.map_zoom = (w.map_zoom
                            * (f32::from(e.delta.pixel_delta(px(22.)).y) * 0.004)
                                .clamp(-1., 1.)
                                .exp())
                        .clamp(1., 64.);
                        let after = map.coordinate(area, w.map_center, w.map_zoom, e.position);
                        w.map_center = (w.map_center + before - after).clamp(map.min, map.max);
                        cx.notify();
                    }))
                    .on_mouse_down(
                        gpui::MouseButton::Right,
                        cx.listener(|this, event: &gpui::MouseDownEvent, _, _| {
                            if let Some(w) = this.world.as_mut() {
                                w.travel_press = Some(event.position);
                            }
                        }),
                    )
                    .on_mouse_up_out(
                        gpui::MouseButton::Right,
                        cx.listener(|this, _: &gpui::MouseUpEvent, _, _| {
                            if let Some(w) = this.world.as_mut() {
                                w.travel_press = None;
                            }
                        }),
                    )
                    .on_mouse_up(
                        gpui::MouseButton::Right,
                        cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                            let position = event.position;
                            let (Some(w), Some(map)) =
                                (this.world.as_mut(), &this.world_cartography)
                            else {
                                return;
                            };
                            let Some(press) = w.travel_press.take() else {
                                return;
                            };
                            if w.drag.is_some()
                                || (position.x - press.x).abs() > px(5.)
                                || (position.y - press.y).abs() > px(5.)
                            {
                                return;
                            }
                            let area = w.map_area.get();
                            let (image, _) = map.layout(area, w.map_center, w.map_zoom);
                            if !image.contains(&position) {
                                return;
                            }
                            let (_, scale) = map.layout(area, w.map_center, w.map_zoom);
                            let tilted = w.map_tilt && w.map_zoom >= 6.;
                            let hit = w
                                .map_detail
                                .as_ref()
                                .filter(|d| w.map_zoom >= 3. && d.view.tilted == tilted)
                                .and_then(|d| {
                                    let rect = detail_layout(d, area, w.map_center, scale)?;
                                    if !rect.contains(&position) {
                                        return None;
                                    }
                                    let x = f32::from(position.x - rect.origin.x)
                                        / f32::from(rect.size.width)
                                        * d.view.width as f32;
                                    let y = f32::from(position.y - rect.origin.y)
                                        / f32::from(rect.size.height)
                                        * d.view.height as f32;
                                    Some(d.position(Vec2::new(x, y)))
                                });
                            let xy = hit.unwrap_or_else(|| {
                                Some(map.coordinate(area, w.map_center, w.map_zoom, position))
                            });
                            let Some(catalog) = &this.world_catalog else {
                                w.map_status = Some(tr("Indexing map destinations…").into());
                                cx.notify();
                                return;
                            };
                            let Some(center) = xy.and_then(|xy| {
                                (hit.is_some() || map.is_land(xy))
                                    .then(|| catalog.travel_point(xy))
                                    .flatten()
                            }) else {
                                w.map_status = Some(tr("No 3D coverage at this point.").into());
                                cx.notify();
                                return;
                            };
                            this.close_cartography(window, cx);
                            this.start_world(None, Some(WorldTravel { center }), cx);
                        }),
                    ),
            )
            .child(div().text_size(px(12.)).text_color(t.text_muted).child(
                w.map_status.clone().unwrap_or_else(|| {
                    tr("Left drag to pan · Scroll to zoom · Right-click to travel").into()
                }),
            ));
        root.into_any_element()
    }

    fn world_hud(&self, w: &WorldView, region: &Region, t: &Theme, cx: &mut Context<Self>) -> Div {
        let position = w.world_position().unwrap_or(region.origin);
        let region_name = w
            .tiled
            .as_ref()
            .and_then(|world| world.regions.get(&TileKey::at(position.truncate())))
            .map_or_else(|| region.name.clone(), |(_, region)| region.name.clone());
        let forward = -look_back(w.view.yaw, w.view.pitch)
            .truncate()
            .normalize_or_zero();
        let bearing = forward.x.atan2(forward.y).to_degrees().rem_euclid(360.);
        let direction =
            ["N", "NE", "E", "SE", "S", "SW", "W", "NW"][((bearing / 45.).round() as usize) % 8];
        let marker = t.accent;
        let marker_edge = t.bg_app;
        let detail = w.hud_detail.clone();
        let mini = self.world_cartography.as_ref().map(|map| {
            let map = map.clone();
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let center = bounds.center();
                    let layout = map.layout_at_scale(bounds, position.truncate(), 0.35);
                    let _ =
                        window.paint_image(layout, Corners::default(), map.image.clone(), 0, false);
                    if let Some(detail) = &detail
                        && let Some(rect) = detail_layout(detail, bounds, position.truncate(), 0.35)
                    {
                        let _ = window.paint_image(
                            rect,
                            Corners::default(),
                            detail.image.clone(),
                            0,
                            false,
                        );
                    }
                    paint_map_marker(window, center, forward, marker, marker_edge);
                },
            )
            .size_full()
        });
        div()
            .absolute()
            .bottom(px(14.))
            .left(px(14.))
            .w(px(188.))
            .rounded(px(6.))
            .border_1()
            .border_color(t.border_strong)
            .bg(t.bg_surface)
            .overflow_hidden()
            .child(
                div()
                    .id("world-hud-map")
                    .occlude()
                    .h(px(132.))
                    .overflow_hidden()
                    .cursor_pointer()
                    .bg(t.bg_raised)
                    .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_cartography(window, cx)
                    }))
                    .child(mini.map(IntoElement::into_any_element).unwrap_or_else(|| {
                        div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(ui::icon("icons/map.svg", 24., t.text_muted))
                            .into_any_element()
                    }))
                    .child(
                        div()
                            .absolute()
                            .top(px(6.))
                            .right(px(6.))
                            .px(px(5.))
                            .rounded(px(3.))
                            .bg(t.bg_surface)
                            .text_size(px(11.))
                            .child(tr("Map 2D")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .p(px(8.))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .gap(px(6.))
                            .child(div().flex_1().min_w_0().truncate().child(region_name))
                            .child(
                                ui::mono(
                                    t,
                                    format!(
                                        "{direction} {:03.0}°",
                                        bearing.round().rem_euclid(360.)
                                    ),
                                )
                                .text_color(t.accent),
                            ),
                    )
                    .child(
                        ui::mono(
                            t,
                            format!(
                                "X {:.0}  Y {:.0}  Z {:.0}",
                                position.x, position.y, position.z
                            ),
                        )
                        .text_size(px(11.))
                        .text_color(t.text_muted),
                    ),
            )
    }
    pub(super) fn world_screen(
        &self,
        t: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(w) = &self.world else {
            return empty(
                t,
                "icons/map.svg",
                tr("World map"),
                tr("Choose a game folder to view a map."),
            )
            .into_any_element();
        };
        if w.cartographic {
            return self.cartography_screen(w, t, window, cx);
        }
        let Some(region) = &w.region else {
            return if let Some(error) = &w.error {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .p(px(24.))
                    .child(div().text_color(t.danger).child(error.clone()))
                    .children(
                        self.world_catalog
                            .as_ref()
                            .map(|_| self.world_search(w, t, window, cx)),
                    )
                    .into_any_element()
            } else if let Some(previous) = &w.travel_frame {
                div()
                    .flex_1()
                    .size_full()
                    .relative()
                    .overflow_hidden()
                    .child(world_picture(Some(previous.clone()), None, [0.; 3]))
                    .child(travel_transition(t))
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .child(world_loading(t, w.progress))
                    .into_any_element()
            };
        };
        let opening = w
            .tiled
            .as_ref()
            .is_some_and(|tiled| !tiled.opening.is_empty());
        let frame = w
            .frame
            .as_ref()
            .filter(|_| !opening)
            .map(|(_, img)| img.clone())
            .or_else(|| w.travel_frame.clone());
        let bg = gpui::Rgba::from(t.bg_raised);
        let picture = world_picture(frame, Some(w.area.clone()), [bg.r, bg.g, bg.b]);
        let selected = w
            .selected
            .and_then(|i| self.assets().get(i as usize))
            .map(|a| a.name.clone());
        div().flex().flex_1().size_full().min_h_0().flex_col().gap(px(10.)).when(!w.viewport_expanded, |d| d.p(px(16.)))
            .children((!w.viewport_expanded).then(|| div().flex().items_center().gap(px(12.))
                .child(ui::display(t, tr("World map"), 23.))
                .child(ui::mono(t, region.name.clone()).text_color(t.text_muted))
                .child(div().text_size(px(12.)).child(trf("{} of {} placements · {} map files", &[&region.instances.len(), &region.total, &region.cells])))
                .child(div().text_size(px(12.)).text_color(t.text_muted).child(trf("{} terrain models · {} unique assets", &[&region.ground_count, &region.distinct])))
                .children(region.terrain.then(|| div().text_size(px(12.)).text_color(t.text_muted).child(tr("Approximate terrain"))))))
            .children((!w.viewport_expanded).then(|| self.world_search(w, t, window, cx)))
            .children(w.error.clone().map(|e| div().text_color(t.danger).child(e)))
            .child(div().id("world-viewport").track_focus(&w.focus).flex_1().min_h_0().relative().overflow_hidden().bg(t.bg_raised).child(picture)
                .children((!opening && w.frame.is_some()).then(|| self.world_hud(w, region, t, cx)))
                .children(((opening || w.frame.is_none()) && w.error.is_none()).then(|| {
                    if w.travel_frame.is_some() {
                        travel_transition(t)
                    } else {
                        div().absolute().inset_0().flex().items_center().justify_center().bg(t.bg_app)
                            .child(world_loading(t, w.progress))
                    }
                }))
                .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, e: &gpui::MouseDownEvent, win, cx| {
                    if let Some(w) = this.world.as_mut() {
                        win.focus(&w.focus);
                        w.drag = Some((e.position, 0.));
                        if w.focus_listeners.is_empty() {
                            w.focus_listeners.push(cx.on_blur(&w.focus, win, |this, _, _| {
                                if let Some(w) = this.world.as_mut() { w.stop_moving(); }
                            }));
                            w.focus_listeners.push(cx.observe_window_activation(win, |this, window, _| {
                                if !window.is_window_active() && let Some(w) = this.world.as_mut() {
                                    w.stop_moving();
                                }
                            }));
                        }
                    }
                }))
                .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, _| {
                    let Some(w) = this.world.as_mut() else { return };
                    let Some((last, distance)) = w.drag else { return };
                    if e.pressed_button != Some(gpui::MouseButton::Left) { w.drag = None; return; }
                    let dx = f32::from(e.position.x - last.x);
                    let dy = f32::from(e.position.y - last.y);
                    w.last_motion = Instant::now();
                    w.view.yaw -= dx * 0.004;
                    w.view.pitch = (w.view.pitch + dy * 0.004).clamp(-1.51, 1.51);
                    w.drag = Some((e.position, distance + dx.abs() + dy.abs()));
                }))
                .on_mouse_up(gpui::MouseButton::Left, cx.listener(|this, e: &gpui::MouseUpEvent, _, cx| {
                    let Some(w) = this.world.as_mut() else { return };
                    let Some((_, distance)) = w.drag.take() else { return };
                    if distance < 5. {
                        let picked = pick(w, e.position);
                        let selected = picked.as_ref().map(|(instance, _, _)| instance.id);
                        if let Some(viewer) = &w.viewer {
                            let lines = picked.map_or_else(Vec::new, |(instance, region, offset)| {
                                let eye = w.world_position().unwrap_or(region.origin)
                                    - if w.tiled.is_some() { Vec3::ZERO } else { region.origin };
                                selection_edges(instance, region, offset, eye)
                            });
                            viewer.lines(w.shown, Arc::new(lines));
                        }
                        w.selected = selected;
                        cx.notify();
                    }
                }))
                .on_scroll_wheel(cx.listener(|this, e: &gpui::ScrollWheelEvent, _, _| {
                    if let Some(w) = this.world.as_mut() {
                        let step = f32::from(e.delta.pixel_delta(px(20.)).y) * 0.17;
                        let back = look_back(w.view.yaw, w.view.pitch);
                        move_camera(&mut w.view, -back * step.clamp(-35., 35.));
                        w.last_motion = Instant::now();
                    }
                }))
                .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                    if let Some(w) = this.world.as_mut() && let Some(bit) = movement_key(&e.keystroke.key) {
                        if !e.keystroke.modifiers.control && !e.keystroke.modifiers.alt && !e.keystroke.modifiers.platform {
                            w.keys |= bit;
                            w.fast = e.keystroke.modifiers.shift;
                            cx.stop_propagation();
                        }
                    }
                }))
                .on_key_up(cx.listener(|this, e: &gpui::KeyUpEvent, _, cx| {
                    if let Some(w) = this.world.as_mut() && let Some(bit) = movement_key(&e.keystroke.key) {
                        w.keys &= !bit;
                        cx.stop_propagation();
                    }
                }))
                .on_modifiers_changed(cx.listener(|this, e: &gpui::ModifiersChangedEvent, _, _| {
                    if let Some(w) = this.world.as_mut() { w.fast = e.modifiers.shift; }
                })))
            .children((!w.viewport_expanded).then(|| div().flex().items_center().gap(px(12.))
                .child(div().flex_1().text_size(px(12.)).text_color(t.text_muted)
                    .child(tr("Drag to look · WASD to fly · Q/E for altitude · Shift to speed up · click a model to select")))
                .child(ui::button(t, "world-reset", tr("Reset view"), Variant::Secondary)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        if let Some(w) = this.world.as_mut()
                            && let Some(region) = &w.region
                        {
                            w.view = if w.tiled.is_some() {
                                tile_camera(region.origin, None)
                            } else {
                                overview(region)
                            };
                            w.stop_moving();
                            cx.notify();
                        }
                    })))
                .children(selected)
                .children(w.selected.map(|id| ui::button(t, "world-open", tr("Open asset"), Variant::Primary)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.screen = Screen::Browser;
                        this.reveal(id, cx);
                    }))))))
            .into_any_element()
    }
}

fn opening_tiles(focus: Vec2) -> Vec<TileKey> {
    let center = TileKey::at(focus);
    let mut tiles = Vec::with_capacity(9);
    for y in -1..=1 {
        for x in -1..=1 {
            tiles.push(TileKey(center.0 + x, center.1 + y));
        }
    }
    tiles.sort_by(|a, b| {
        a.center()
            .distance_squared(focus)
            .total_cmp(&b.center().distance_squared(focus))
    });
    tiles
}

fn coverage_tiles(eye: Vec2, focus: Vec2, velocity: Vec2) -> Vec<TileKey> {
    let mut tiles = Vec::with_capacity(12);
    let mut add = |point| {
        let key = TileKey::at(point);
        if !tiles.contains(&key) {
            tiles.push(key);
        }
    };
    let prediction = (velocity * 7.).clamp_length_max(TILE_SIDE * 2.5);
    for t in [0., 0.22, 0.44, 0.66, 0.85, 1.] {
        add(eye + prediction * t);
        add(focus + prediction * t);
    }
    for t in [0.25, 0.5, 0.75] {
        add(eye.lerp(focus, t));
    }
    tiles
}

fn desired_tiles(focus: Vec2, velocity: Vec2) -> Vec<TileKey> {
    let current = TileKey::at(focus);
    let prediction = focus + (velocity * 3.).clamp_length_max(TILE_SIDE * 1.5);
    let ahead = TileKey::at(prediction);
    let mut keys = Vec::with_capacity(25);
    for dy in -2..=2 {
        for dx in -2..=2 {
            keys.push(TileKey(ahead.0 + dx, ahead.1 + dy));
        }
    }
    if !keys.contains(&current) {
        keys.push(current);
    }
    keys.sort_by(|a, b| {
        let score = |key: TileKey| {
            if key == current {
                -1.
            } else {
                key.center().distance_squared(focus) * 0.43
                    + key.center().distance_squared(prediction) * 0.57
            }
        };
        score(*a).total_cmp(&score(*b))
    });
    keys.truncate(RESIDENT_TILES);
    keys
}

fn distant_tiles(focus: Vec2, direction: Vec2, near: &[TileKey]) -> Vec<TileKey> {
    let grid = TileKey::at(focus);
    let mut ring = Vec::with_capacity(64);
    for dy in -4..=4 {
        for dx in -4..=4 {
            let tile = TileKey(grid.0 + dx, grid.1 + dy);
            if !near.contains(&tile) {
                ring.push(tile);
            }
        }
    }
    ring.sort_by(|a, b| {
        let score = |key: TileKey| {
            let offset = key.center() - focus;
            offset.length() - offset.dot(direction) * 0.24
        };
        score(*a).total_cmp(&score(*b))
    });
    ring.truncate(DISTANT_TILES);
    ring
}

fn world_destinations(catalog: &WorldCatalog, query: &str) -> Vec<(String, WorldTravel)> {
    if let Some((_, center)) = catalog.position(query) {
        let name = format!("{:.0}, {:.0}", center.x, center.y);
        return vec![(name, WorldTravel { center })];
    }
    let query = query.trim().to_lowercase();
    catalog
        .destinations
        .iter()
        .filter(|destination| {
            query
                .split_whitespace()
                .all(|word| destination.path.contains(word))
        })
        .take(5)
        .map(|destination| {
            let label = if destination.path == destination.name {
                destination.name.clone()
            } else {
                format!("{} · {}", destination.name, destination.path)
            };
            (
                label,
                WorldTravel {
                    center: destination.position,
                },
            )
        })
        .collect()
}

fn movement_key(key: &str) -> Option<u8> {
    Some(match key {
        "w" | "up" => 1,
        "s" | "down" => 2,
        "a" | "left" => 4,
        "d" | "right" => 8,
        "q" => 16,
        "e" => 32,
        _ => return None,
    })
}

impl WorldView {
    fn world_position(&self) -> Option<Vec3> {
        let eye = Vec3::from(self.view.fly_eye?);
        if self.tiled.is_some() {
            Some(eye)
        } else {
            Some(eye + self.region.as_ref()?.origin)
        }
    }

    fn advance(&mut self, dt: f32) {
        let back = look_back(self.view.yaw, self.view.pitch);
        let right = Vec3::Z.cross(back).normalize_or_zero();
        let pair =
            |plus, minus| f32::from(self.keys & plus != 0) - f32::from(self.keys & minus != 0);
        let direction =
            (-back * pair(1, 2) + right * pair(8, 4) + Vec3::Z * pair(32, 16)).normalize_or_zero();
        let target = direction * if self.fast { 105. } else { 32. };
        self.velocity = self.velocity.lerp(target, 1. - (-24. * dt).exp());
        if self.velocity.length_squared() > 0.01 {
            move_camera(&mut self.view, self.velocity * dt);
            self.last_motion = Instant::now();
        } else {
            self.velocity = Vec3::ZERO;
        }
    }

    fn stop_moving(&mut self) {
        self.keys = 0;
        self.velocity = Vec3::ZERO;
        self.drag = None;
    }
}

fn viewport_size(width: f32, height: f32, moving: bool) -> (u32, u32) {
    if width < 1. || height < 1. {
        return (0, 0);
    }
    let (limit_w, limit_h) = if moving { (960., 540.) } else { (1800., 1200.) };
    let scale = 1.0_f32.min(limit_w / width).min(limit_h / height);
    (
        (width * scale).round().max(1.) as u32,
        (height * scale).round().max(1.) as u32,
    )
}

fn overview(region: &Region) -> View {
    let (center, radius) = region.bounds;
    let (yaw, pitch) = (-2.09, 0.64);
    let eye = center + look_back(yaw, pitch) * radius * 2.8;
    View {
        fly_eye: Some(eye.to_array()),
        yaw,
        pitch,
        shading: Shading::Textured,
        ..Default::default()
    }
}

fn detail_layout(
    detail: &CartographyDetail,
    viewport: Bounds<Pixels>,
    center: Vec2,
    scale: f32,
) -> Option<Bounds<Pixels>> {
    let view = detail.view;
    let factor = scale / view.scale;
    let width = view.width as f32 * factor;
    let height = view.height as f32 * factor;
    if width < 0.7 * f32::from(viewport.size.width)
        || width > 1.4 * f32::from(viewport.size.width)
        || height < 0.7 * f32::from(viewport.size.height)
        || height > 1.4 * f32::from(viewport.size.height)
    {
        return None;
    }
    let sample = view.project(center.extend(0.));
    let midpoint = viewport.center();
    Some(Bounds::new(
        midpoint - point(px(sample.x * factor), px(sample.y * factor)),
        size(px(width), px(height)),
    ))
}

fn paint_map_marker(
    window: &mut Window,
    origin: gpui::Point<Pixels>,
    forward: Vec2,
    color: gpui::Hsla,
    border: gpui::Hsla,
) {
    let forward = Vec2::new(forward.x, -forward.y);
    let side = forward.perp();
    for (radius, tint) in [(11., border), (8., color)] {
        let at = |p: Vec2| origin + point(px(p.x * radius), px(p.y * radius));
        let mut arrow = gpui::PathBuilder::fill();
        arrow.move_to(at(forward));
        arrow.line_to(at(-forward * 0.67 + side * 0.67));
        arrow.line_to(at(-forward * 0.33));
        arrow.line_to(at(-forward * 0.67 - side * 0.67));
        arrow.close();
        if let Ok(path) = arrow.build() {
            window.paint_path(path, tint);
        }
    }
}
fn look_back(yaw: f32, pitch: f32) -> Vec3 {
    Vec3::new(
        pitch.cos() * yaw.cos(),
        pitch.cos() * yaw.sin(),
        pitch.sin(),
    )
}

fn move_camera(view: &mut View, offset: Vec3) {
    if let Some(eye) = view.fly_eye.as_mut() {
        *eye = (Vec3::from(*eye) + offset).to_array();
    }
}

fn pick(world: &WorldView, p: gpui::Point<Pixels>) -> Option<(&Instance, &Region, Vec3)> {
    let (view, _) = world.frame.as_ref()?;
    let region = world.region.as_ref()?;
    let bounds = world.area.get().0;
    let x = 2. * f32::from(p.x - bounds.origin.x) / f32::from(bounds.size.width).max(1.) - 1.;
    let y = 1. - 2. * f32::from(p.y - bounds.origin.y) / f32::from(bounds.size.height).max(1.);
    let camera_bounds = world
        .tiled
        .as_ref()
        .map_or(region.camera_bounds, |_| chomp_render::WORLD_TILES_BOUNDS);
    let inverse = chomp_render::view_projection(camera_bounds, view).inverse();
    let point = |z| {
        let v = inverse * Vec4::new(x, y, z, 1.);
        v.truncate() / v.w
    };
    let eye = point(1.);
    let ray = (point(0.01) - eye).normalize_or_zero();
    if let Some(tiled) = &world.tiled {
        tiled
            .regions
            .values()
            .filter_map(|(_, region)| {
                intersect_instances(region, region.instances.iter(), eye - region.origin, ray)
                    .map(|(instance, hit)| (instance, region.as_ref(), region.origin, hit))
            })
            .min_by(|a, b| a.3.total_cmp(&b.3))
            .map(|(instance, region, offset, _)| (instance, region, offset))
    } else {
        intersect_instances(region, region.instances.iter(), eye, ray)
            .map(|(instance, _)| (instance, region.as_ref(), Vec3::ZERO))
    }
}

#[cfg(test)]
fn pick_ray(region: &Region, eye: Vec3, ray: Vec3) -> Option<u32> {
    intersect_instances(region, region.instances.iter(), eye, ray).map(|(instance, _)| instance.id)
}

fn selection_edges(instance: &Instance, region: &Region, offset: Vec3, eye: Vec3) -> Vec<[f32; 3]> {
    let transform = &instance.transform;
    let rotation = Quat::from_array(transform.rotation);
    let point = |id: u32| {
        (rotation
            * (Vec3::from(region.geometry.positions[id as usize]) * Vec3::from(transform.scale)))
            + Vec3::from(transform.translation)
            + offset
    };
    let mut edges = HashMap::<[u32; 2], (u8, bool)>::new();
    for ids in region.geometry.indices[instance.indices.clone()].chunks_exact(3) {
        let [a, b, c] = [point(ids[0]), point(ids[1]), point(ids[2])];
        let front = (b - a).cross(c - a).dot(eye - a) >= 0.;
        for (x, y) in [(ids[0], ids[1]), (ids[1], ids[2]), (ids[2], ids[0])] {
            let edge = edges.entry([x.min(y), x.max(y)]).or_default();
            edge.0 ^= 1;
            edge.1 |= front;
            if front {
                edge.0 |= 2;
            } else {
                edge.0 |= 4;
            }
        }
    }
    edges
        .into_iter()
        .filter(|(_, (faces, front))| (*faces & 6) == 6 || (*faces & 1 != 0 && *front))
        .flat_map(|(ids, _)| ids.map(|id| point(id).to_array()))
        .collect()
}
fn intersect_instances<'a>(
    region: &Region,
    instances: impl Iterator<Item = &'a Instance>,
    eye: Vec3,
    ray: Vec3,
) -> Option<(&'a Instance, f32)> {
    let mut best = f32::INFINITY;
    let mut hit = None;
    for i in instances {
        if i.visibility
            .is_some_and(|(point, reach)| eye.distance_squared(point) > reach * reach)
        {
            continue;
        }
        let delta = i.center - eye;
        let along = delta.dot(ray);
        let margin = i.radius * i.radius - (delta - ray * along).length_squared();
        if margin < 0. || along + margin.sqrt() <= 0. || along - margin.sqrt() >= best {
            continue;
        }
        let rotation = Quat::from_array(i.transform.rotation).conjugate();
        let scale = Vec3::from(i.transform.scale);
        let local_eye = (rotation * (eye - Vec3::from(i.transform.translation))) / scale;
        let local_ray = (rotation * ray) / scale;
        for triangle in region.geometry.indices[i.indices.clone()].chunks_exact(3) {
            let [a, b, c] = [triangle[0], triangle[1], triangle[2]]
                .map(|id| Vec3::from(region.geometry.positions[id as usize]));
            let edge = b - a;
            let other = c - a;
            let p = local_ray.cross(other);
            let det = edge.dot(p);
            if det.abs() <= 0.00001 {
                continue;
            }
            let origin = local_eye - a;
            let u = origin.dot(p) / det;
            let q = origin.cross(edge);
            let v = local_ray.dot(q) / det;
            let t = other.dot(q) / det;
            if u >= 0. && v >= 0. && u + v <= 1. && t > 0. && t < best {
                best = t;
                hit = Some(i);
            }
        }
    }
    hit.map(|id| (id, best))
}

#[cfg(test)]
#[test]
#[ignore = "requires a local RPF9 installation and a GPU"]
fn map_preview_from_install() {
    let install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    let index = chomp_vfs::index_with_saved_names(
        &install,
        &chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs()),
    );
    let lib = Library::build(install, index);
    let progress = AtomicU8::new(0);
    let (region, upload) = read_region(&lib, None, None, &progress).expect("a navigable region");
    assert_eq!(progress.load(Ordering::Relaxed), 90);
    assert!(region.cells > 1 && region.instances.len() > 79);
    assert!(region.geometry.positions.len() <= MAX_VERTICES + 30_000);
    let texture = Arc::downgrade(upload.textures.iter().flatten().next().unwrap());
    assert!(region.textures.sizes.iter().any(Option::is_some));
    assert!(region.terrain && region.ground_count > 0);
    assert!(region.textures.sources.iter().any(|(&id, source)| {
        source.hash == 0x0059_d7cb_ca9b_8015
            && source.kind == WorldTextureKind::Glyph
            && upload.textures[id as usize].as_ref().is_some_and(|image| {
                image.rgba.chunks_exact(4).any(|pixel| pixel[3] == 0)
                    && image.rgba.chunks_exact(4).any(|pixel| pixel[3] >= 192)
            })
    }));
    let contains = |name| {
        region
            .instances
            .iter()
            .any(|instance| lib.assets[instance.id as usize].name.as_ref() == name)
    };
    assert!(contains("prefab_am_billboard_l_09a"));
    assert!(!contains("prop_am_billboard_09a_batch_slod"));
    let billboard = region
        .instances
        .iter()
        .find(|i| lib.assets[i.id as usize].name.as_ref() == "ss_11_bbd_01a")
        .expect("billboard advertisement face");
    let vertex = region.geometry.indices[billboard.indices.start] as usize;
    let normal =
        Quat::from_array(billboard.transform.rotation) * Vec3::from(upload.normals[vertex]);
    let billboard_view = View {
        width: 1280,
        height: 720,
        fly_eye: Some((billboard.center + normal * 23.).to_array()),
        yaw: normal.y.atan2(normal.x),
        pitch: normal.z.asin(),
        ..overview(&region)
    };
    for hash in [0x067c_afb5_c115_6a02, 0xe4f0_7b9d_7b9c_9467] {
        assert!(
            region
                .textures
                .sources
                .values()
                .any(|source| source.hash == hash)
        );
    }
    assert_eq!(upload.instances.draws.len(), upload.parts.len());
    let view = View {
        width: 1280,
        height: 720,
        ..overview(&region)
    };
    let eye = Vec3::from(view.fly_eye.unwrap());
    let mut renderer = Viewer::new();
    let shown = renderer.show_world(upload);
    renderer.view(view);
    let start = Instant::now();
    let image = loop {
        assert!(
            start.elapsed() < Duration::from_secs(25),
            "renderer timed out"
        );
        assert!(renderer.error().is_none(), "{:?}", renderer.error());
        if let Some(frame) = renderer.take_frame().filter(|f| f.model == shown) {
            break image::RgbaImage::from_raw(frame.width, frame.height, frame.bgra).unwrap();
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        texture.upgrade().is_none(),
        "base texture pixels retained after upload"
    );
    assert!(image.pixels().any(|p| *p != *image.get_pixel(0, 0)));
    let target = region
        .instances
        .iter()
        .find_map(|instance| {
            let ray = (instance.center - eye).normalize();
            pick_ray(&region, eye, ray)
        })
        .expect("a model can be picked");
    assert!(
        is_model(&lib.assets[target as usize])
            || lib.assets[target as usize]
                .format
                .starts_with("resource 0x4 ")
    );
    println!(
        "{}: {} of {} models across {} map files, {} triangles, picked {}, {} textures",
        region.name,
        region.instances.len(),
        region.total,
        region.cells,
        region.geometry.indices.len() / 3,
        lib.assets[target as usize].name,
        region.textures.sizes.iter().flatten().count()
    );
    eprintln!(
        "unique models {} native terrain {} GPU vertices {}",
        region.distinct,
        region.ground_count,
        region.geometry.positions.len()
    );
    let mut gpu_times = Vec::new();
    for i in 0..16 {
        let moving = View {
            width: 960,
            height: 540,
            yaw: view.yaw + (i + 1) as f32 * 0.005,
            ..view
        };
        renderer.view(moving);
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            assert!(Instant::now() < deadline, "moving camera frame timed out");
            if let Some(frame) = renderer
                .take_frame()
                .filter(|f| f.model == shown && f.view == moving)
            {
                gpu_times.push(frame.ms);
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    gpu_times.sort_by(f32::total_cmp);
    println!(
        "moving camera, 960x540: median {:.1} ms, max {:.1} ms on render thread",
        gpu_times[8], gpu_times[15]
    );
    if let Some(path) = std::env::var_os("CHOMP_MAP_SCREENSHOT") {
        let mut image = image;
        for pixel in image.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        image.save(path).unwrap();
    }
    if let Some(path) = std::env::var_os("CHOMP_MAP_SIGN_SCREENSHOT") {
        let sign_view = View {
            fly_eye: Some([-31.57, -4.87, -3.30]),
            yaw: 1.66,
            pitch: -0.08,
            ..view
        };
        renderer.view(sign_view);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(Instant::now() < deadline, "sign camera frame timed out");
            if let Some(mut frame) = renderer
                .take_frame()
                .filter(|f| f.model == shown && f.view == sign_view)
            {
                for pixel in frame.bgra.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
                image::save_buffer(
                    path,
                    &frame.bgra,
                    frame.width,
                    frame.height,
                    image::ColorType::Rgba8,
                )
                .unwrap();
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    if let Some(path) = std::env::var_os("CHOMP_MAP_BILLBOARD_SCREENSHOT") {
        renderer.view(billboard_view);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(
                Instant::now() < deadline,
                "billboard camera frame timed out"
            );
            if let Some(mut frame) = renderer
                .take_frame()
                .filter(|f| f.model == shown && f.view == billboard_view)
            {
                for pixel in frame.bgra.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
                image::save_buffer(
                    path,
                    &frame.bgra,
                    frame.width,
                    frame.height,
                    image::ColorType::Rgba8,
                )
                .unwrap();
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    let roads: Vec<_> = region
        .instances
        .iter()
        .filter(|i| {
            let asset = &lib.assets[i.id as usize];
            asset.dir.contains("/map/terrain/")
                || asset.name.contains("road")
                || asset.name.contains("_rd_")
        })
        .collect();
    let street_point = [
        [0., -16.],
        [16., -16.],
        [-16., -16.],
        [0., -32.],
        [0., 16.],
        [30., 0.],
    ]
    .into_iter()
    .find_map(|[x, y]| {
        let start = Vec3::new(x, y, 48.);
        let (id, distance) =
            intersect_instances(&region, roads.iter().copied(), start, Vec3::NEG_Z)?;
        (distance > 30. && distance < 75.).then_some((id.id, start - Vec3::Z * (distance - 1.75)))
    });
    if let Some((id, point)) = street_point {
        println!(
            "street target {} at {point:?}",
            lib.assets[id as usize].name
        );
    }
    let street = View {
        width: 1280,
        height: 720,
        fly_eye: Some(street_point.map_or([8., -34., 1.75], |(_, p)| p.to_array())),
        yaw: -1.77,
        pitch: -0.06,
        ..view
    };
    renderer.view(street);
    let deadline = Instant::now() + Duration::from_secs(12);
    let street_frame = loop {
        assert!(Instant::now() < deadline, "street camera frame timed out");
        if let Some(frame) = renderer
            .take_frame()
            .filter(|f| f.model == shown && f.view == street)
        {
            break frame;
        }
        assert!(renderer.error().is_none(), "{:?}", renderer.error());
        std::thread::sleep(Duration::from_millis(2));
    };
    println!("street camera rendered in {:.1} ms", street_frame.ms);
    let eye = Vec3::from(street.fly_eye.unwrap());
    let active = HashSet::new();
    let detail = nearby_textures(&region.textures, eye, active, HashSet::new());
    let biggest = detail
        .changes
        .iter()
        .filter_map(|(_, image)| image.as_ref())
        .map(|image| image.width.max(image.height))
        .max()
        .unwrap_or(0);
    assert!(!detail.active.is_empty() && detail.active.len() <= NEAR_TEXTURES);
    assert!(biggest <= NEAR_TEXTURE_SIDE);
    let base_256 = region
        .textures
        .sizes
        .iter()
        .flatten()
        .filter(|&&size| size > BASE_TEXTURE_SIDE)
        .count();
    assert!(base_256 > 0);
    println!(
        "texture detail: {base_256} model textures above 128 px, {} nearby upgrades (max {biggest} px)",
        detail.active.len()
    );
    let wait_for_texture_frame = |renderer: &Viewer| {
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            assert!(
                Instant::now() < deadline,
                "texture update did not redraw the view"
            );
            if let Some(frame) = renderer
                .take_frame()
                .filter(|f| f.model == shown && f.view == street)
            {
                break frame;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let original = street_frame.bgra;
    renderer.world_textures(shown, detail.changes);
    let street_frame = wait_for_texture_frame(&renderer);
    assert_ne!(original, street_frame.bgra);
    let reset = nearby_textures(
        &region.textures,
        eye + Vec3::Z * 500.,
        detail.active,
        detail.unavailable,
    );
    assert!(reset.active.is_empty() && reset.changes.iter().all(|(_, img)| img.is_none()));
    renderer.world_textures(shown, reset.changes);
    let restored = wait_for_texture_frame(&renderer);
    assert_eq!(restored.bgra, original);
    if std::env::var_os("CHOMP_MAP_MEM_PROBE").is_some() {
        println!("SCENE_MEMORY_READY");
        std::thread::sleep(Duration::from_secs(4));
    }
    if let Some(path) = std::env::var_os("CHOMP_MAP_STREET_SCREENSHOT") {
        let mut image =
            image::RgbaImage::from_raw(street_frame.width, street_frame.height, street_frame.bgra)
                .unwrap();
        for pixel in image.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        image.save(path).unwrap();
    }
}

#[test]
#[ignore = "requires a local RPF9 installation and a GPU"]
fn map_streams_between_regions() {
    let install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    let index = chomp_vfs::index_with_saved_names(
        &install,
        &chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs()),
    );
    let lib = Arc::new(Library::build(install, index));
    let start = Instant::now();
    let catalog = Arc::new(WorldCatalog::load(&lib));
    println!(
        "catalog {} cells, {} destinations, {:.2}s",
        catalog.cells.len(),
        catalog.destinations.len(),
        start.elapsed().as_secs_f32()
    );
    assert!(catalog.cells.len() > 100);
    let first_point = catalog.starting_position(&lib).expect("a starting point");
    let key = TileKey::at(first_point.truncate());
    let position = |point| View {
        width: 960,
        height: 540,
        ..tile_camera(point, None)
    };
    let wait_frame = |viewer: &Viewer, scene, view| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(Instant::now() < deadline, "GPU timed out for {view:?}");
            assert!(viewer.error().is_none(), "{:?}", viewer.error());
            if let Some(frame) = viewer
                .take_frame()
                .filter(|f| f.model == scene && f.view == view)
            {
                assert!(
                    frame
                        .bgra
                        .chunks_exact(4)
                        .any(|pixel| pixel != &frame.bgra[..4])
                );
                break frame.ms;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let read = |point: Vec3, tile| read_tile(&lib, &catalog, tile, point.z, &AtomicU8::new(0));
    assert!(catalog.aliases.contains_key(&0x4cd1_92fb_6311_0661));
    println!("{} shared texture references", catalog.aliases.len());
    let wait_upload = |viewer: &Viewer, scene, tile: TileKey| {
        let deadline = Instant::now() + Duration::from_secs(12);
        while viewer.take_uploaded_tile() != Some((scene, tile.id())) {
            assert!(
                Instant::now() < deadline,
                "timed out uploading {tile:?}: {:?}",
                viewer.error()
            );
            std::thread::sleep(Duration::from_millis(3));
        }
    };
    let mut viewer = Viewer::new();
    let scene = viewer.show_world_tiles();
    let (first, upload) = read(first_point, key).expect("initial tile");
    println!(
        "FIRST {:?}: {} placements, {} vertices",
        key,
        first.instances.len(),
        first.geometry.positions.len()
    );
    let textured = upload
        .parts
        .iter()
        .filter(|&&(_, _, material)| {
            upload
                .textures
                .get(usize::from(material))
                .is_some_and(Option::is_some)
        })
        .count();
    println!(
        "starting tile: {textured}/{} draws with native textures",
        upload.parts.len()
    );
    assert!(textured > upload.parts.len() / 2);
    let mut residents = HashMap::from([(key, first)]);
    viewer.world_tile(scene, key.id(), Some(upload));
    viewer.view(position(first_point));
    wait_upload(&viewer, scene, key);
    wait_frame(&viewer, scene, position(first_point));

    let opening = opening_tiles(first_point.truncate());
    assert_eq!(opening.len(), 9);
    assert!(opening.contains(&key));
    let mut opened = HashSet::from([key]);
    let first_ring = Instant::now();
    for tile in opening.into_iter().filter(|tile| *tile != key) {
        if let Ok((_, upload)) = read_tile_detail(
            &lib,
            &catalog,
            tile,
            first_point.z,
            TileDetail::Far,
            &AtomicU8::new(0),
        ) {
            viewer.world_tile(scene, tile.id(), Some(upload));
            wait_upload(&viewer, scene, tile);
            opened.insert(tile);
        }
    }
    assert!(opened.len() >= 7, "too little initial coverage: {opened:?}");
    println!(
        "OPENING {} cells in {:.2}s after the center tile",
        opened.len(),
        first_ring.elapsed().as_secs_f32()
    );
    let eye = Vec3::from(position(first_point).fly_eye.unwrap()).truncate();
    let critical = coverage_tiles(eye, first_point.truncate(), Vec2::new(32., 0.));
    assert_eq!(critical.first(), Some(&TileKey::at(eye)));
    assert!(critical.contains(&TileKey::at(eye + Vec2::new(224., 0.))));
    assert!(critical.contains(&TileKey::at(first_point.truncate() + Vec2::new(224., 0.))));
    for tile in opened {
        if tile != key {
            viewer.world_tile(scene, tile.id(), None);
        }
    }

    let motion = Vec2::new(32., 0.);
    let wanted = desired_tiles(first_point.truncate(), motion);
    assert_eq!(wanted.len(), RESIDENT_TILES);
    assert_eq!(wanted[0], key);
    let mut frame_times = Vec::new();
    for tile in wanted.into_iter().skip(1) {
        let (index, source) = (catalog.clone(), lib.clone());
        let start = Instant::now();
        let task = std::thread::spawn(move || {
            read_tile(&source, &index, tile, first_point.z, &AtomicU8::new(0))
        });
        while !task.is_finished() {
            let time = start.elapsed().as_secs_f32();
            let view = View {
                yaw: -2.09 + (time * 1.3).sin() * 0.03,
                ..position(first_point)
            };
            viewer.view(view);
            frame_times.push(wait_frame(&viewer, scene, view));
            std::thread::sleep(Duration::from_millis(32));
        }
        if let Ok((region, upload)) = task.join().unwrap() {
            assert!(region.geometry.positions.len() <= TILE_VERTICES + 30_000);
            assert!(
                region
                    .instances
                    .iter()
                    .filter(|instance| instance.visibility.is_some())
                    .count()
                    <= TILE_GRASS_INSTANCES
            );
            println!(
                "TILE {tile:?}: {} placements, {} vertices in {:.2}s",
                region.instances.len(),
                region.geometry.positions.len(),
                start.elapsed().as_secs_f32()
            );
            viewer.world_tile(scene, tile.id(), Some(upload));
            let queued = Instant::now();
            let mut n = 0;
            loop {
                if viewer.take_uploaded_tile() == Some((scene, tile.id())) {
                    break;
                }
                let view = View {
                    yaw: -2.08 + (n % 14) as f32 * 0.001,
                    ..position(first_point)
                };
                viewer.view(view);
                frame_times.push(wait_frame(&viewer, scene, view));
                n += 1;
                assert!(queued.elapsed() < Duration::from_secs(12));
            }
            println!(
                "UPLOAD {tile:?}: {:.0}ms, {n} frames during upload",
                queued.elapsed().as_secs_f32() * 1000.
            );
            residents.insert(tile, region);
        }
        assert!(residents.len() <= RESIDENT_TILES);
    }
    assert!(residents.len() >= 6 && !frame_times.is_empty());
    frame_times.sort_unstable_by(f32::total_cmp);
    println!(
        "READY {} resident cells, {} frames during preparation, GPU frame median {:.1}ms, p95 {:.1}ms",
        residents.len(),
        frame_times.len(),
        frame_times[frame_times.len() / 2],
        frame_times[frame_times.len() * 95 / 100]
    );
    let near = desired_tiles(first_point.truncate(), motion);
    let ring = distant_tiles(first_point.truncate(), Vec2::X, &near);
    assert_eq!(ring.len(), DISTANT_TILES);
    assert!(ring.iter().all(|key| !near.contains(key)));
    let mut far_count = 0;
    for tile in ring {
        let Ok((region, upload)) = read_tile_detail(
            &lib,
            &catalog,
            tile,
            first_point.z,
            TileDetail::Far,
            &AtomicU8::new(0),
        ) else {
            continue;
        };
        assert!(region.geometry.positions.len() <= 102_000);
        assert!(
            upload
                .textures
                .iter()
                .flatten()
                .all(|image| image.width.max(image.height) <= 32)
        );
        assert!(
            region
                .instances
                .iter()
                .all(|instance| instance.visibility.is_none())
        );
        viewer.world_tile(scene, tile.id(), Some(upload));
        wait_upload(&viewer, scene, tile);
        far_count += 1;
    }
    assert!(far_count >= 12);
    println!("{far_count} distant cells uploaded with 32px textures");
    let next = residents
        .keys()
        .copied()
        .find(|other| other.0 == key.0 + 1 && other.1 == key.1)
        .or_else(|| residents.keys().copied().find(|other| *other != key))
        .expect("an adjacent tile");
    for step in 1..=12 {
        let xy = first_point
            .truncate()
            .lerp(next.center(), step as f32 / 12.);
        let view = position(xy.extend(first_point.z));
        viewer.view(view);
        wait_frame(&viewer, scene, view);
    }
    if let Some(path) = std::env::var_os("CHOMP_STREAM_SCREENSHOT") {
        let view = View {
            pitch: 0.55,
            ..position(next.center().extend(first_point.z))
        };
        viewer.view(view);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(mut frame) = viewer
                .take_frame()
                .filter(|f| f.model == scene && f.view == view)
            {
                for pixel in frame.bgra.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
                image::save_buffer(
                    path,
                    &frame.bgra,
                    frame.width,
                    frame.height,
                    image::ColorType::Rgba8,
                )
                .unwrap();
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let old = residents.remove(&key).unwrap();
    let weak = Arc::downgrade(&old.geometry);
    drop(old);
    viewer.world_tile(scene, key.id(), None);
    let destination = position(next.center().extend(first_point.z + 1.));
    viewer.view(destination);
    wait_frame(&viewer, scene, destination);
    assert!(weak.upgrade().is_none());

    let distant = catalog
        .destinations
        .iter()
        .filter(|d| d.path.contains("lowlands") || d.path.contains("north beaches"))
        .max_by(|a, b| {
            a.position
                .distance_squared(first_point)
                .total_cmp(&b.position.distance_squared(first_point))
        })
        .expect("a distant district");
    assert!(distant.position.distance(first_point) > 2000.);
    let query = format!("{:.2}, {:.2}", distant.position.x, distant.position.y);
    assert!(world_destinations(&catalog, &query).first().is_some());
    drop(residents);
    let start = Instant::now();
    viewer.retire();
    let mut viewer = Viewer::new();
    let scene = viewer.show_world_tiles();
    let key = TileKey::at(distant.position.truncate());
    let (_, upload) = read(distant.position, key).expect("destination tile");
    viewer.world_tile(scene, key.id(), Some(upload));
    let view = position(distant.position);
    viewer.view(view);
    wait_frame(&viewer, scene, view);
    println!(
        "FAST_TRAVEL {} ready in {:.2}s",
        distant.name,
        start.elapsed().as_secs_f32()
    );
    viewer.retire();
}
