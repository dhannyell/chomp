use super::world_cartography::{CartographyDetail, DetailView};
use super::world_catalog::{
    CatalogInterior, DecodedLods, MeshLods, MeshReading, WorldCatalog, navigable, terrain_path,
};
use std::collections::BTreeMap;
use super::*;

#[path = "world_selection.rs"]
mod selection;
use chomp_render::{
    BcFormat, Shading, View, Viewer, WorldDraw, WorldGeometry, WorldInstances, WorldSurface,
    WorldTexture, WorldTextureData, WorldTransform, WorldUpload,
};
use glam::{Quat, Vec2, Vec3, Vec4};
use rayon::prelude::*;
use std::collections::{HashSet, VecDeque};
use std::sync::OnceLock;
use std::sync::atomic::AtomicU8;

/// Bounded worker pool for background map/mesh/texture decoding so streaming never saturates
/// all CPU cores or starves the UI and GPU render threads during flight.
pub(super) fn streaming_pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let threads = (cores / 2).clamp(2, 4);
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("chomp-stream-{i}"))
            .build()
            .expect("create streaming thread pool")
    })
}

const MAX_VERTICES: usize = 12_000_000;
const MAX_INDICES: usize = 42_000_000;
const MAX_INSTANCES: usize = 700_000;
const MAP_RADIUS: f32 = 180.;
const GRASS_DISTANCE: f32 = 85.;
const MAP_COLORS: usize = 12;

pub(super) const TILE_SIDE: f32 = 128.;
/// Exact 3×3 inner HD ring (`9`) + outer 5×5 Far ring (`16`) = 25 tiles matching the 5×5 GPU horizon mask.
pub(super) const RESIDENT_TILES: usize = 9;
pub(super) const DISTANT_TILES: usize = 16;
const TILE_VERTICES: usize = 1_050_000;
const TILE_INDICES: usize = 3_500_000;
const TILE_INSTANCES: usize = 140_000;
const TILE_GRASS_INSTANCES: usize = 80_000;

/// High bit marking GPU tile IDs reserved for on-demand MLO interiors.
pub(super) const INTERIOR_TILE_BIT: u64 = 1u64 << 63;
pub(super) const HORIZON_TILE_ID: u64 = u64::MAX;
pub(super) const INTERIOR_LOAD_DISTANCE: f32 = 32.;
pub(super) const INTERIOR_HUD_DISTANCE: f32 = 40.;
pub(super) const INTERIOR_EVICT_DISTANCE: f32 = 48.;
pub(super) const MAX_ACTIVE_INTERIORS: usize = 3;
const HORIZON_RADIUS: f32 = 12_000.;
const HORIZON_INNER_CUTOFF: f32 = 200.;
pub(super) const HORIZON_REFRESH_DISTANCE: f32 = 320.;

pub(super) fn interior_tile_id(index: usize) -> u64 {
    INTERIOR_TILE_BIT | (index as u64)
}

struct WorldMeshBuf {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
    parts: Vec<(u32, u32, u16)>,
    textures: Vec<Option<Arc<WorldTexture>>>,
    normal_maps: Vec<Option<Arc<WorldTexture>>>,
    pbr_maps: Vec<Option<Arc<WorldTexture>>>,
    details: Vec<Option<chomp_render::MaterialDetail>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct TileKey(pub(super) i32, pub(super) i32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum TileDetail {
    Near,
    Far,
}

impl TileKey {
    pub(super) fn at(position: Vec2) -> Self {
        let grid = (position / TILE_SIDE).floor();
        Self(grid.x as i32, grid.y as i32)
    }

    pub(super) fn center(self) -> Vec2 {
        Vec2::new(self.0 as f32 + 0.5, self.1 as f32 + 0.5) * TILE_SIDE
    }

    pub(super) fn id(self) -> u64 {
        // Bias X into 31 unsigned bits so bit 63 is always 0 and never collides with INTERIOR_TILE_BIT.
        let x = ((i64::from(self.0) + (1i64 << 30)) as u64) & 0x7fff_ffff;
        (x << 32) | u64::from(self.1 as u32)
    }
}

pub(super) fn is_map(a: &Asset) -> bool {
    a.format.starts_with("resource 0x49 ") || a.name.ends_with(".#map")
}

struct SelectedInstance {
    asset: u32,
    placement_asset: u32,
    position: Vec3,
    lod: u8,
    anchor: Vec2,
}

pub(super) struct Instance {
    pub(super) id: u32,
    pub(super) placement_asset: u32,
    #[allow(dead_code)]
    pub(super) lod: u8,
    pub(super) center: Vec3,
    pub(super) radius: f32,
    pub(super) indices: std::ops::Range<usize>,
    pub(super) transform: WorldTransform,
    pub(super) visibility: Option<(Vec3, f32)>,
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
    placement_asset: u32,
    lod: u8,
    grass: bool,
    transform: WorldTransform,
}

pub(super) struct Region {
    pub(super) name: SharedString,
    pub(super) geometry: Arc<WorldGeometry>,
    pub(super) textures: Arc<RegionTextures>,
    pub(super) instances: Vec<Instance>,
    pub(super) total: usize,
    pub(super) cells: usize,
    pub(super) bounds: (Vec3, f32),
    pub(super) origin: Vec3,
    pub(super) camera_bounds: (Vec3, f32),
    pub(super) ground_count: usize,
    pub(super) distinct: usize,
    pub(super) terrain: bool,
}

pub(super) struct RegionTextures {
    sizes: Vec<Option<u32>>,
    surfaces: Vec<TextureSurface>,
    sources: HashMap<u16, WorldTextureSource>,
    database: Arc<chomp_vfs::ttdb::Database>,
    #[cfg(test)]
    material_trace: Vec<String>,
    #[cfg(test)]
    probe_materials: std::collections::BTreeMap<usize, MaterialProbe>,
}

#[cfg(test)]
struct MaterialProbe {
    material: u16,
    shader: u32,
    slot: u16,
    uv: usize,
    surface: WorldSurface,
    candidates: Vec<(u32, u64)>,
    selected: Option<u64>,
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
    terrain_side: u32,
    normal_side: u32,
    pbr_side: u32,
    byte_limit: usize,
    normal_byte_limit: usize,
    pbr_byte_limit: usize,
    material_limit: usize,
    terrain_blend: Option<HashMap<[u64; 5], Option<u16>>>,
    terrain_lookup: Option<(u64, chomp_render::Image)>,
    terrain_dpm_blend: bool,
    terrain_gpu: bool,
    terrain_lookup_side: u32,
    terrain_layers: HashMap<u16, [Arc<WorldTexture>; 4]>,
    terrain_normals: HashMap<u16, [Option<Arc<WorldTexture>>; 4]>,
    terrain_images: HashMap<(u64, u32), Arc<WorldTexture>>,
    normal_cache: HashMap<u64, Option<Arc<WorldTexture>>>,
    pbr_cache: HashMap<u64, Option<Arc<WorldTexture>>>,
    predecoded_textures: HashMap<(u64, u32, WorldTextureKind), (Arc<WorldTexture>, u32)>,
    detail_limit: usize,
    database: Arc<chomp_vfs::ttdb::Database>,
    textures: HashMap<WorldTextureSource, Option<u16>>,
    shaders: HashMap<(ModelRef, u16), (u16, usize)>,
    bytes: usize,
    normal_bytes: usize,
    pbr_bytes: usize,
    extra_bytes: usize,
    sources: HashMap<u16, WorldTextureSource>,
    #[cfg(test)]
    chosen: HashMap<u16, (WorldTextureSource, u32)>,
}

impl WorldMaterials<'_> {
    fn decode_texture(
        &self,
        hash: u64,
        limit: u32,
        kind: WorldTextureKind,
    ) -> Option<(Arc<WorldTexture>, u32)> {
        if let Some(hit) = self.predecoded_textures.get(&(hash, limit, kind)) {
            return Some(hit.clone());
        }
        let (store, index) = self.database.find(hash)?;
        let (tex, level) = world_texture_gpu(hash, store, index, limit, kind)?;
        Some((Arc::new(tex), level))
    }

    fn load_normal_hash(&mut self, mut hash: u64, side: u32) -> Option<Arc<WorldTexture>> {
        if side == 0 || hash == 0 || self.normal_bytes >= self.normal_byte_limit {
            return None;
        }
        if let Some(alias) = self.aliases.and_then(|aliases| aliases.get(&hash)) {
            hash = *alias;
        }
        if let Some(cached) = self.normal_cache.get(&hash) {
            return cached.clone();
        }
        let loaded = (|| {
            let (tex, _) = self.decode_texture(hash, side, WorldTextureKind::Color)?;
            let sz = tex.byte_len();
            if self.normal_bytes.saturating_add(sz) > self.normal_byte_limit {
                return None;
            }
            self.normal_bytes += sz;
            Some(tex)
        })();
        self.normal_cache.insert(hash, loaded.clone());
        loaded
    }

    fn load_normal_map(&mut self, descriptor: &chomp_vfs::mesh::Material) -> Option<Arc<WorldTexture>> {
        let hash = descriptor.normal_map()?;
        self.load_normal_hash(hash, self.normal_side)
    }

    fn load_pbr_map(&mut self, descriptor: &chomp_vfs::mesh::Material) -> Option<Arc<WorldTexture>> {
        if self.pbr_side == 0 || self.pbr_bytes >= self.pbr_byte_limit {
            return None;
        }
        let hash = descriptor.pbr_map()?;
        self.load_linear_map(hash)
    }

    /// A data map (not colour) at the PBR maps' size, cached and counted
    /// against their budget.
    fn load_linear_map(&mut self, mut hash: u64) -> Option<Arc<WorldTexture>> {
        if self.pbr_side == 0 || self.pbr_bytes >= self.pbr_byte_limit {
            return None;
        }
        if let Some(alias) = self.aliases.and_then(|aliases| aliases.get(&hash)) {
            hash = *alias;
        }
        if let Some(cached) = self.pbr_cache.get(&hash) {
            return cached.clone();
        }
        let loaded = (|| {
            let (tex, _) = self.decode_texture(hash, self.pbr_side, WorldTextureKind::Color)?;
            let sz = tex.byte_len();
            if self.pbr_bytes.saturating_add(sz) > self.pbr_byte_limit {
                return None;
            }
            self.pbr_bytes += sz;
            Some(tex)
        })();
        self.pbr_cache.insert(hash, loaded.clone());
        loaded
    }

    /// The material's detail settings, with its mask when maps are loaded.
    fn load_detail(&mut self, descriptor: &chomp_vfs::mesh::Material) -> Option<chomp_render::MaterialDetail> {
        let d = descriptor.detail()?;
        let mask = descriptor.detail_mask().and_then(|hash| self.load_linear_map(hash));
        let dirt = descriptor.dirt().and_then(|dirt| Some((dirt, self.load_linear_map(dirt.texture)?)));
        Some(super::game_data::material_detail(&d, mask, dirt))
    }

    fn load_terrain_normals(
        &mut self,
        descriptor: &chomp_vfs::mesh::Material,
    ) -> Option<[Option<Arc<WorldTexture>>; 4]> {
        if self.normal_side == 0 || self.normal_bytes >= self.normal_byte_limit {
            return None;
        }
        let hashes = descriptor.terrain_layer_normals()?;
        let side = self.normal_side.min(self.terrain_side);
        let maps = hashes.map(|h| self.load_normal_hash(h, side));
        maps.iter().any(Option::is_some).then_some(maps)
    }

    fn material(
        &mut self,
        mesh: &mut WorldMeshBuf,
        id: ModelRef,
        shader: u16,
        descriptor: Option<&chomp_vfs::mesh::Material>,
        detail_side: Option<u32>,
        asset_name: &str,
        default_material: u16,
    ) -> (u16, usize) {
        if let Some(&cached) = self.shaders.get(&(id, shader)) {
            return cached;
        }
        let result = (|| {
            let fallback = (default_material, 0);
            let Some(descriptor) = descriptor else {
                return fallback;
            };
            if self.terrain_blend.is_some()
                && (self.terrain_dpm_blend || descriptor.shader_hash != 0x61e0_9df7)
                && let Some(hashes) = descriptor.terrain_layer_textures()
            {
                let hashes = hashes.map(|hash| self.aliases.and_then(|aliases| aliases.get(&hash)).copied().unwrap_or(hash));
                let cached = self.terrain_blend.as_ref().unwrap().get(&hashes).copied();
                let material = if let Some(hit) = cached {
                    hit
                } else {
                    let created = (|| {
                        let side = if self.terrain_gpu {
                            self.terrain_side
                        } else {
                            self.base_side.min(128)
                        };
                        if mesh.textures.len() >= self.material_limit {
                            return None;
                        }
                        if self.terrain_gpu {
                            let mut new = HashMap::new();
                            let mut used = self.bytes;
                            let mut images = Vec::with_capacity(5);
                            for (i, hash) in hashes.into_iter().enumerate() {
                                let limit = if i == 4 { self.terrain_lookup_side } else { side };
                                let key = (hash, limit);
                                let image = if let Some(picture) = self.terrain_images.get(&key).or_else(|| new.get(&key)) {
                                    picture.clone()
                                } else {
                                    let (picture, _) = self.decode_texture(hash, limit, WorldTextureKind::Color)?;
                                    used += picture.byte_len();
                                    if used > self.byte_limit {
                                        return None;
                                    }
                                    new.insert(key, picture.clone());
                                    picture
                                };
                                images.push(image);
                            }
                            let [base, layer1, layer2, layer3, lookup] = <[_; 5]>::try_from(images).ok()?;
                            let slot = mesh.textures.len() as u16;
                            self.bytes = used;
                            self.terrain_images.extend(new);
                            self.terrain_layers.insert(slot, [layer1, layer2, layer3, lookup]);
                            if let Some(tnorms) = self.load_terrain_normals(descriptor) {
                                self.terrain_normals.insert(slot, tnorms);
                            }
                            let blend = descriptor.terrain_layer_masks().and_then(|masks| {
                                let masks = masks.map(|hash| self.aliases.and_then(|aliases| aliases.get(&hash)).copied().unwrap_or(hash));
                                let atlas = layer_masks(&self.database, masks, side.min(LAYER_MASK_SIDE))?;
                                let bytes = atlas.mips.iter().map(Vec::len).sum::<usize>();
                                if self.bytes + bytes > self.byte_limit {
                                    return None;
                                }
                                self.bytes += bytes;
                                let heights = descriptor.layer_heights();
                                Some(chomp_render::LayerBlend {
                                    masks: Arc::new(atlas),
                                    height_offset: heights.offset,
                                    height_scale: heights.scale,
                                    sharpness: heights.sharpness,
                                })
                            });
                            mesh.textures.push(Some(base));
                            mesh.normal_maps.resize(mesh.textures.len(), None);
                            mesh.pbr_maps.resize(mesh.textures.len(), None);
                            mesh.details.resize(mesh.textures.len(), None);
                            if let Some(blend) = blend {
                                mesh.details[slot as usize] = Some(chomp_render::MaterialDetail { layers: Some(blend), ..Default::default() });
                            }
                            return Some(slot);
                        }
                        let bytes = (side * side * 4) as usize;
                        if self.byte_limit.saturating_sub(self.bytes) < bytes {
                            return None;
                        }
                        let lookup = hashes[4];
                        if self.terrain_lookup.as_ref().is_none_or(|(hash, _)| *hash != lookup) {
                            let (store, index) = self.database.find(lookup)?;
                            let (image, _) = world_texture(store, index, 2048, WorldTextureKind::Color)?;
                            self.terrain_lookup = Some((lookup, image));
                        }
                        let (_, mask) = self.terrain_lookup.as_ref()?;
                        let image = blend_terrain_layers(&self.database, hashes, mask, side)?;
                        let slot = mesh.textures.len() as u16;
                        self.bytes += bytes;
                        mesh.textures.push(Some(Arc::new(WorldTexture::from_image(image))));
                        mesh.normal_maps.resize(mesh.textures.len(), None);
                        mesh.pbr_maps.resize(mesh.textures.len(), None);
                        mesh.details.resize(mesh.textures.len(), None);
                        Some(slot)
                    })();
                    self.terrain_blend.as_mut().unwrap().insert(hashes, created);
                    created
                };
                if let Some(material) = material {
                    return (material, 0);
                }
            }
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
            let advert = descriptor.billboard_art(asset_name);
            let terrain_fallback = self
                .terrain_blend
                .is_none()
                .then(|| descriptor.terrain_layer_textures().map(|hashes| hashes[0]))
                .flatten();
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
                .chain(advert.map(|(hash, uv)| {
                    (
                        WorldTextureSource {
                            hash,
                            kind: WorldTextureKind::Color,
                        },
                        uv,
                    )
                }))
                .chain(terrain_fallback.map(|hash| {
                    (
                        WorldTextureSource {
                            hash,
                            kind: WorldTextureKind::Color,
                        },
                        0,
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
                let cached = self.textures.get(&source).copied();
                let number = if let Some(hit) = cached {
                    hit
                } else {
                    let created = (|| {
                        let room = self.byte_limit.saturating_sub(self.bytes);
                        if room < 256 || mesh.textures.len() >= self.material_limit {
                            return None;
                        }
                        let (store, index) = self.database.find(source.hash)?;
                        let t = store.texture(index);
                        let assigned_color = !descriptor.base_color_slots.is_empty() || advert.is_some();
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
                        if self.byte_limit != usize::MAX && self.bytes > self.byte_limit * 3 / 4 {
                            side = side.min(64);
                        }
                        while side > 16 && (side * side) as usize > room {
                            side /= 2;
                        }
                        let detail = detail_side.or_else(|| {
                            (self.base_side >= 64 && source.kind == WorldTextureKind::Glyph)
                                .then_some(LARGE_TEXTURE_SIDE)
                        }).filter(|&target| {
                            side == self.base_side
                                && self.extra_bytes + (target * target) as usize <= self.detail_limit
                        });
                        let (picture, _level) = detail
                            .and_then(|target| self.decode_texture(source.hash, target, source.kind))
                            .or_else(|| self.decode_texture(source.hash, side, source.kind))?;
                        let number = mesh.textures.len() as u16;
                        let pic_bytes = picture.byte_len();
                        if self.bytes.saturating_add(pic_bytes) > self.byte_limit {
                            let (small, _level) = self.decode_texture(source.hash, 64, source.kind)?;
                            let small_bytes = small.byte_len();
                            if self.bytes.saturating_add(small_bytes) > self.byte_limit {
                                return None;
                            }
                            self.bytes += small_bytes;
                            if t.width.max(t.height) > small.width.max(small.height) {
                                self.sources.insert(number, source);
                            }
                            #[cfg(test)]
                            self.chosen.insert(number, (source, _level));
                            mesh.textures.push(Some(small));
                            mesh.normal_maps.resize(mesh.textures.len(), None);
                            mesh.pbr_maps.resize(mesh.textures.len(), None);
                            mesh.details.resize(mesh.textures.len(), None);
                            return Some(number);
                        }
                        self.bytes += pic_bytes;
                        if picture.width.max(picture.height) > side {
                            self.extra_bytes += pic_bytes;
                        }
                        if t.width.max(t.height) > picture.width.max(picture.height) {
                            self.sources.insert(number, source);
                        }
                        #[cfg(test)]
                        self.chosen.insert(number, (source, _level));
                        mesh.textures.push(Some(picture));
                        let nm = self.load_normal_map(descriptor);
                        let pbr = self.load_pbr_map(descriptor);
                        mesh.normal_maps.resize(mesh.textures.len(), None);
                        mesh.pbr_maps.resize(mesh.textures.len(), None);
                        mesh.details.resize(mesh.textures.len(), None);
                        mesh.normal_maps[number as usize] = nm;
                        mesh.pbr_maps[number as usize] = pbr;
                        mesh.details[number as usize] = self.load_detail(descriptor);
                        Some(number)
                    })();
                    self.textures.insert(source, created);
                    created
                };
                if let Some(number) = number {
                    return (number, uv);
                }
            }
            fallback
        })();
        self.shaders.insert((id, shader), result);
        result
    }
}

/// Largest side of a 4-layer material's masks.
const LAYER_MASK_SIDE: u32 = 256;

/// A 4-layer material's masks (layers 0 to 3) as one linear array at
/// `side`, with box-filtered mips.
fn layer_masks(database: &chomp_vfs::ttdb::Database, hashes: [u64; 4], side: u32) -> Option<chomp_render::DetailAtlas> {
    let side = side.max(1);
    let mut level = Vec::with_capacity((side * side * 16) as usize);
    for hash in hashes {
        let (store, index) = database.find(hash)?;
        let (image, _) = world_texture(store, index, side, WorldTextureKind::Color)?;
        if image.width == 0 || image.height == 0 {
            return None;
        }
        for y in 0..side {
            for x in 0..side {
                let at = (((y * image.height / side) * image.width + x * image.width / side) * 4) as usize;
                level.extend_from_slice(&image.rgba[at..at + 4]);
            }
        }
    }
    let mut mips = vec![level];
    let mut size = side;
    while size > 1 {
        let half = size / 2;
        let above = mips.last().unwrap();
        let mut next = Vec::with_capacity((half * half * 16) as usize);
        for layer in 0..4 {
            let plane = &above[(layer * size * size * 4) as usize..];
            for y in 0..half {
                for x in 0..half {
                    for c in 0..4 {
                        let texel = |dx: u32, dy: u32| u32::from(plane[(((2 * y + dy) * size + 2 * x + dx) * 4 + c) as usize]);
                        next.push(((texel(0, 0) + texel(1, 0) + texel(0, 1) + texel(1, 1) + 2) / 4) as u8);
                    }
                }
            }
        }
        mips.push(next);
        size = half;
    }
    Some(chomp_render::DetailAtlas { width: side, height: side, layers: 4, mips })
}

fn blend_terrain_layers(
    database: &chomp_vfs::ttdb::Database,
    [layer0, layer1, layer2, layer3, _]: [u64; 5],
    mask: &chomp_render::Image,
    side: u32,
) -> Option<chomp_render::Image> {
    let decode = |hash, limit| {
        let (store, index) = database.find(hash)?;
        world_texture(store, index, limit, WorldTextureKind::Color).map(|(image, _)| image)
    };
    let layers = [
        decode(layer0, side)?,
        decode(layer1, side)?,
        decode(layer2, side)?,
        decode(layer3, side)?,
    ];
    let sample = |image: &chomp_render::Image, x: u32, y: u32| {
        let index = ((y * image.height / side) * image.width + x * image.width / side) as usize * 4;
        <[u8; 4]>::try_from(&image.rgba[index..index + 4]).unwrap()
    };
    let mut rgba = Vec::with_capacity((side * side * 4) as usize);
    for y in 0..side {
        for x in 0..side {
            let [r, g, b, _] = sample(mask, x, y);
            // The lookup's R, G and B weigh layers 0 to 2, what they leave layer 3.
            let sum = u32::from(r) + u32::from(g) + u32::from(b);
            let weights = [r.into(), g.into(), b.into(), 255u32.saturating_sub(sum)];
            let total = sum.max(255);
            let colors = layers.each_ref().map(|layer| sample(layer, x, y));
            for channel in 0..3 {
                let color: u32 = colors.iter().zip(weights)
                    .map(|(pixel, weight)| u32::from(pixel[channel]) * weight)
                    .sum();
                rgba.push(((color + total / 2) / total) as u8);
            }
            rgba.push(255);
        }
    }
    Some(chomp_render::Image { width: side, height: side, rgba })
}

const WORLD_TEXTURE_BYTES: usize = 160 << 20;
const TILE_TEXTURE_BYTES: usize = 64 << 20;
const TILE_PROP_TEXTURE_RESERVE: usize = 12 << 20;
const BASE_TEXTURE_SIDE: u32 = 128;
const FAR_GROUND_TEXTURE_SIDE: u32 = 64;
const FAR_GROUND_TEXTURE_BYTES: usize = 512 << 10;
/// LOD models share large texture atlases, one covering many buildings: at the
/// 32 px of other distant textures an atlas blurs into one flat grey.
const FAR_LOD_TEXTURE_SIDE: u32 = 256;
const FAR_LOD_TEXTURE_BYTES: usize = 4 << 20;
const LARGE_TEXTURE_SIDE: u32 = 512;
const BASE_EXTRA_BYTES: usize = 48 << 20;
pub(super) const NEAR_TEXTURE_SIDE: u32 = 1024;
const NEAR_TEXTURES: usize = 96;
pub(super) const NEAR_DISTANCE: f32 = 72.;

fn world_texture_gpu(
    hash: u64,
    store: &chomp_vfs::ttdb::Store,
    index: usize,
    limit: u32,
    kind: WorldTextureKind,
) -> Option<(WorldTexture, u32)> {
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
    if kind == WorldTextureKind::Color {
        let bc_format = match codec {
            texture::Codec::Bc1 => Some(BcFormat::Bc1),
            texture::Codec::Bc3 => Some(BcFormat::Bc3),
            texture::Codec::Bc4 => Some(BcFormat::Bc4),
            texture::Codec::Bc5 => Some(BcFormat::Bc5),
            texture::Codec::Bc7 => Some(BcFormat::Bc7),
            _ => None,
        };
        if let Some(format) = bc_format {
            for level in first..mips {
                let mip = texture::mip(&header, level);
                if mip.width.max(mip.height) <= 4
                    || mip.width < 4
                    || mip.height < 4
                    || mip.width % 4 != 0
                    || mip.height % 4 != 0
                {
                    continue;
                }
                if mip.width.max(mip.height) > limit.max(4) {
                    continue;
                }
                let Ok(layout) = texture::Layout::level(&header, codec, level) else {
                    continue;
                };
                let Some(end) = layout.data_end() else {
                    continue;
                };
                if end > (16 << 20) {
                    continue;
                }
                let Ok(raw) = store.pixels_prefix(index, end as u64) else {
                    continue;
                };
                if let Ok(chain) = texture::detile_mip_chain(&raw, &header, codec, level) {
                    return Some((
                        WorldTexture {
                            key: hash,
                            width: mip.width,
                            height: mip.height,
                            data: WorldTextureData::Bc { format, mips: chain },
                        },
                        level,
                    ));
                }
            }
        }
    }
    let (img, level) = world_texture(store, index, limit, kind)?;
    Some((
        WorldTexture {
            key: hash,
            width: img.width,
            height: img.height,
            data: WorldTextureData::Rgba(img.rgba),
        },
        level,
    ))
}

fn world_texture(
    store: &chomp_vfs::ttdb::Store,
    index: usize,
    limit: u32,
    kind: WorldTextureKind,
) -> Option<(chomp_render::Image, u32)> {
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
    (first..mips).find_map(|level| {
        decode_world_mip(store, index, limit, kind, &header, codec, level)
            .map(|image| (image, level))
    })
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
    let rgba = super::decode_texture_level(store, index, header, codec, level, &mip, 12 << 20)?;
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

/// A map entity at the first level below full detail (RAGE `LODTYPES_DEPTH_LOD`).
fn lod_level_entity(p: &chomp_vfs::world_map::Placement) -> bool {
    p.lod == 1 && p.kind == chomp_vfs::world_map::PlacementKind::Entity && p.entity_index != u32::MAX
}

/// Tests can restore the name-based admission order of nearby tiles.
fn legacy_map_order() -> bool {
    #[cfg(test)]
    return std::env::var_os("CHOMP_TEST_LEGACY_MAP_ORDER").is_some();
    #[cfg(not(test))]
    false
}

/// Multiplier on every LOD distance (`CHOMP_LOD_SCALE`, default 1).
fn lod_scale() -> f32 {
    static SCALE: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *SCALE.get_or_init(|| {
        std::env::var("CHOMP_LOD_SCALE")
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|s| (0.1..=10.).contains(s))
            .unwrap_or(1.)
    })
}

/// Tiles are read again once the camera moves this far from where they were read.
const LOD_REFRESH_NEAR: f32 = 32.;
const LOD_REFRESH_FAR: f32 = 128.;

/// Parents and children of the RAGE LOD hierarchy among the entities read for
/// a tile. A child's `parentIndex` points into a map the data does not name
/// for most maps, so a child is linked to the LOD entity of that index nearest
/// to it, within [`LOD_LINK_REACH`].
#[derive(Default)]
struct LodLinks {
    /// LOD entities by 32 m cell: (entity index, position, childLodDist).
    parents: HashMap<(i32, i32), Vec<(u32, Vec3, f32)>>,
    children: Vec<(u32, Vec3)>,
}

/// Children lie a median 0.06 m and nine in ten within 16 m of their parent.
const LOD_LINK_REACH: f32 = 32.;

fn lod_cell(position: Vec3) -> (i32, i32) {
    ((position.x / LOD_LINK_REACH).floor() as i32, (position.y / LOD_LINK_REACH).floor() as i32)
}

impl LodLinks {
    fn add(&mut self, entries: &[chomp_vfs::world_map::Placement]) {
        for p in entries {
            let position = Vec3::from(p.position);
            if lod_level_entity(p) && p.child_lod_dist > 0. {
                self.parents.entry(lod_cell(position)).or_default().push((p.entity_index, position, p.child_lod_dist));
            } else if p.lod == 0 && p.parent_index >= 0 && p.kind == chomp_vfs::world_map::PlacementKind::Entity {
                self.children.push((p.parent_index as u32, position));
            }
        }
    }

    fn parent(&self, index: u32, position: Vec3) -> Option<(Vec3, f32)> {
        let (x, y) = lod_cell(position);
        (-1..=1)
            .flat_map(|dx| (-1..=1).map(move |dy| (x + dx, y + dy)))
            .filter_map(|cell| self.parents.get(&cell))
            .flatten()
            .filter(|(i, p, _)| *i == index && p.truncate().distance(position.truncate()) <= LOD_LINK_REACH)
            .min_by(|a, b| {
                a.1.distance_squared(position).total_cmp(&b.1.distance_squared(position))
            })
            .map(|&(_, p, d)| (p, d))
    }

    fn link(self) -> LinkedLods {
        let with_children = self
            .children
            .iter()
            .filter_map(|&(index, position)| self.parent(index, position))
            .map(|(p, _)| p.to_array().map(f32::to_bits))
            .collect();
        LinkedLods { links: self, with_children }
    }
}

struct LinkedLods {
    links: LodLinks,
    /// Positions of LOD entities with at least one child linked to them.
    with_children: HashSet<[u32; 3]>,
}

/// Whether a tile read from `eye` keeps a placement, as the game decides:
/// Without `lods` (nearby tiles), full detail is kept and LOD entities are not.
/// - full detail linked to a parent: while the parent is within its
///   `childLodDist`, after which the parent stands in;
/// - a LOD entity with linked children: once the camera is beyond its
///   `childLodDist`, when its children are not drawn;
/// - an orphan (no parent by design): within its `lodDist` (the entity's, else
///   its archetype's), plus the refresh distance so it is in place on arrival;
/// - anything else (instanced batches, entities whose parent was not read): kept.
fn lod_rule_keeps(
    p: &chomp_vfs::world_map::Placement,
    eye: Vec3,
    lods: Option<&LinkedLods>,
    archetype_lod_dist: Option<f32>,
) -> Result<(), &'static str> {
    use chomp_vfs::world_map::PlacementKind;
    let scale = lod_scale();
    let position = Vec3::from(p.position);
    let distance = eye.distance(position);
    if lod_level_entity(p) {
        let has_children = lods.is_some_and(|lods| lods.with_children.contains(&p.position.map(f32::to_bits)));
        return if has_children && distance >= p.child_lod_dist * scale {
            Ok(())
        } else {
            Err("placement_lod_filter")
        };
    }
    if p.lod == 0
        && p.parent_index >= 0
        && let Some((parent, child_lod_dist)) = lods.and_then(|lods| lods.links.parent(p.parent_index as u32, position))
    {
        return if eye.distance(parent) < child_lod_dist * scale {
            Ok(())
        } else {
            Err("lod_parent_shown")
        };
    }
    if p.lod == 5 && p.kind == PlacementKind::Entity {
        let reach = if p.lod_dist > 0. { Some(p.lod_dist) } else { archetype_lod_dist };
        if let Some(reach) = reach
            && distance > reach * scale + LOD_REFRESH_NEAR
        {
            return Err("beyond_lod_distance");
        }
    }
    Ok(())
}

fn xy_distance_squared(center: Vec3, position: [f32; 3]) -> f32 {
    (Vec3::from(position) - center).truncate().length_squared()
}

fn structure_model(asset: &Asset) -> bool {
    asset.name.contains("_structure") || asset.name.contains("_build_")
        || asset.name.contains("_building_")
}

/// Silhouette share (see [`projected_coverage`]) from which a Near candidate
/// is admitted ahead of the rest of its tile.
const NEAR_PROMINENT_COVERAGE: f32 = 0.005;
/// Lower silhouette share that also admits a Near candidate early when all its
/// copies together stay within [`NEAR_CHEAP_VERTICES`].
const NEAR_CHEAP_COVERAGE: f32 = 0.001;
const NEAR_CHEAP_VERTICES: usize = 4096;

fn ground_model(asset: &Asset) -> bool {
    // Road meshes are named for their road; road cones and road debris are props.
    let scatter = ["prop_", "rock_", "veg_", "prefab_"].iter().any(|p| asset.name.starts_with(p));
    terrain_path(&asset.dir)
        || !scatter && (asset.name.contains("road") || asset.name.contains("_rd_"))
}

/// Share of the view a placed model's bounding box covers from `eye`: its
/// silhouette area over the squared distance, at most 1.
fn projected_coverage(eye: Vec3, bounds: (Vec3, Vec3), transform: WorldTransform) -> f32 {
    let (min, max) = bounds;
    let scale = Vec3::from(transform.scale);
    let rotation = Quat::from_array(transform.rotation);
    let center = rotation * ((min + max) * 0.5 * scale) + Vec3::from(transform.translation);
    let offset = eye - center;
    let size = (max - min) * scale.abs();
    let face_areas = Vec3::new(size.y * size.z, size.x * size.z, size.x * size.y);
    let direction = rotation.conjugate() * offset.normalize_or_zero();
    let area = if offset == Vec3::ZERO {
        face_areas.max_element()
    } else {
        face_areas.dot(direction.abs())
    };
    // The distance floor keeps a small prop beside the camera from taking over the tile.
    (area / offset.length_squared().max(16.0f32.powi(2))).min(1.)
}

/// Reads a map drawable's detail levels for the shared mesh cache.
fn decode_lods(
    data: &[u8],
    item: &Asset,
    member: Option<usize>,
    reading: MeshReading,
) -> Option<MeshLods> {
    let fragment = item.format.contains("fragment");
    let size = item.size as usize;
    let meshes = match reading {
        MeshReading::Whole => vec![chomp_vfs::mesh::world_drawable(data, size, fragment, member).ok()?],
        _ => chomp_vfs::mesh::world_drawable_lods(data, size, fragment, member).ok()?,
    };
    let sizes = meshes.iter().map(|m| (m.positions.len(), m.indices.len())).collect();
    let meshes = meshes
        .into_iter()
        .map(|mut mesh| {
            if reading == MeshReading::FarGroundLods && mesh.positions.len() > 1800 {
                simplify_distant_ground(&mut mesh);
            }
            Arc::new(mesh)
        })
        .collect();
    Some(Arc::new(DecodedLods { sizes, meshes }))
}

fn simplify_distant_ground(mesh: &mut chomp_vfs::mesh::Mesh) {
    use meshopt::{SimplifyOptions, VertexDataAdapter};

    let vertex_count = mesh.positions.len();
    let vertices = VertexDataAdapter::new(meshopt::typed_to_bytes(&mesh.positions), 12, 0)
        .expect("packed float3 positions");
    let mut indices = Vec::with_capacity(mesh.indices.len());
    for part in &mut mesh.parts {
        let start = part.start as usize;
        let input = &mesh.indices[start..start + part.count as usize];
        part.start = indices.len() as u32;
        let solid = mesh.materials.get(part.shader as usize)
            .is_some_and(|material| material.render_bucket & (4 | 8) == 0);
        if solid && input.len() > 96 {
            let output = meshopt::simplify(
                input, &vertices, input.len() / 6 * 3, 0.015,
                SimplifyOptions::LockBorder | SimplifyOptions::Sparse, None,
            );
            indices.extend(if output.is_empty() { input } else { &output });
        } else {
            indices.extend_from_slice(input);
        }
        part.count = indices.len() as u32 - part.start;
    }
    if indices.len() == mesh.indices.len() {
        return;
    }

    let mut used = vec![false; vertex_count];
    for &index in &indices {
        used[index as usize] = true;
    }
    let mut next = 0;
    let remap: Vec<_> = used.iter().map(|&keep| {
        let mapped = next;
        next += u32::from(keep);
        mapped
    }).collect();
    for index in &mut indices {
        *index = remap[*index as usize];
    }
    mesh.indices = indices;

    fn retain_used<T>(values: &mut Vec<T>, used: &[bool]) {
        let mut i = 0;
        values.retain(|_| {
            let keep = used[i];
            i += 1;
            keep
        });
    }
    retain_used(&mut mesh.positions, &used);
    retain_used(&mut mesh.normals, &used);
    retain_used(&mut mesh.uvs, &used);
    retain_used(&mut mesh.world_tints, &used);
    retain_used(&mut mesh.terrain_weights, &used);
    retain_used(&mut mesh.joints, &used);
    retain_used(&mut mesh.weights, &used);
    retain_used(&mut mesh.regions, &used);
    for uv in &mut mesh.uv_sets {
        retain_used(uv, &used);
    }
}

fn terrain_area(a: &Asset) -> &str {
    a.dir
        .rsplit_once('/')
        .map(|(parent, _)| parent)
        .unwrap_or(&a.dir)
}

pub(super) fn read_region(
    lib: &Library,
    requested: Option<u32>,
    stream: Option<(&WorldCatalog, Vec3)>,
    progress: &AtomicU8,
) -> Result<(Region, WorldUpload), String> {
    read_world_area(lib, requested, stream, None, None, progress)
}

fn read_world_area(
    lib: &Library,
    requested: Option<u32>,
    stream: Option<(&WorldCatalog, Vec3)>,
    tile: Option<(TileKey, TileDetail)>,
    eye: Option<Vec3>,
    progress: &AtomicU8,
) -> Result<(Region, WorldUpload), String> {
    let far = tile.is_some_and(|(_, detail)| detail == TileDetail::Far);
    let fidelity = settings::fidelity("map_fidelity");
    let complete = fidelity == settings::Fidelity::Complete;
    let (max_vertices, max_indices, max_instances) = if complete && !far {
        (usize::MAX, usize::MAX, usize::MAX)
    } else if far {
        if complete {
            (260_000, 900_000, 12_000)
        } else {
            (160_000, 560_000, 6_000)
        }
    } else if tile.is_some() {
        (TILE_VERTICES, TILE_INDICES, TILE_INSTANCES)
    } else {
        (MAX_VERTICES, MAX_INDICES, MAX_INSTANCES)
    };
    #[cfg(test)]
    let (max_vertices, max_indices) = if !far && std::env::var_os("CHOMP_TEST_LARGE_MAP_BUDGET").is_some() {
        (max_vertices.saturating_mul(2), max_indices.saturating_mul(2))
    } else {
        (max_vertices, max_indices)
    };
    let valid_map = |a: &Asset| is_map(a) && (complete || (a.stored <= 4 << 20 && a.size <= 4 << 20));
    let read = |a: &Asset| {
        chomp_vfs::world_map::placements(&decoded_resource(lib, a).ok()?, a.size as usize)
    };
    let seed = match requested {
        Some(id) => lib
            .assets
            .get(id as usize)
            .filter(|a| valid_map(a) || (tile.is_some() && a.format.contains("heightmap")))
            .and_then(|a| Some((id, a, if tile.is_some() { Vec::new() } else { read(a)? }))),
        None => lib
            .assets
            .iter()
            .enumerate()
            .filter(|(_, a)| valid_map(a) && navigable(a))
            .take(160)
            .find_map(|(id, a)| {
                let poses = read(a)?;
                (poses.iter().filter(|p| detailed(p)).count() >= 5).then_some((id as u32, a, poses))
            }),
    };
    let (seed_id, seed, seed_poses) = seed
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
        let data = decoded_resource(lib, a).ok()?;
        chomp_vfs::world_map::placements_near_filtered(
            &data,
            a.size as usize,
            center.to_array(),
            radius,
            !far || complete,
        )
    };
    // Tiles follow the game's own LOD rules from the camera they were read for:
    // see `lod_rule_keeps`.
    let lod_rule = stream
        .zip(eye)
        .filter(|_| tile.is_some() && !complete && !legacy_map_order())
        .map(|((catalog, _), eye)| (catalog, eye));
    // Every LOD entity and every full-detail entity naming a parent in the maps
    // read, wherever they are, so a child here finds a parent in another tile.
    let mut lod_links = LodLinks::default();
    let mut poses = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut cells = 0;
    let mut batches = 0;
    let mut add_cell = |cell, entries: Vec<chomp_vfs::world_map::Placement>, is_seed: bool| {
        let has_detail = entries.iter().any(detailed);
        let before = poses.len();
        if lod_rule.is_some() {
            lod_links.add(&entries);
        }
        for p in entries {
            if far && p.kind == chomp_vfs::world_map::PlacementKind::Grass {
                continue;
            }
            let distance = xy_distance_squared(center, p.position);
            if tile.is_some_and(|(tile, _)| tile != TileKey::at(Vec3::from(p.position).truncate()))
                || distance > radius * radius
                || (!detailed(&p) && (!is_seed || has_detail) && !(lod_rule.is_some() && lod_level_entity(&p)))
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
    add_cell((seed_id, seed), read_near(seed).unwrap_or(seed_poses), true);
    let district = seed
        .dir
        .rsplit_once('/')
        .map(|(parent, _)| parent)
        .unwrap_or(&seed.dir);
    let district_prefix = format!("{district}/");
    let same_archive = |(id, a): &(u32, &Asset)| *id != seed_id && a.file == seed.file && valid_map(a);
    let all_cells = || lib.assets.iter().enumerate().map(|(id, a)| (id as u32, a));
    let mut terrain_sectors = std::collections::HashSet::new();
    let spatial_cells = stream
        .map(|(catalog, _)| {
            catalog
                .cells
                .iter()
                .filter(|cell| {
                    cell.intersects(center, radius + if tile.is_some() { 96. } else { 0. })
                })
                .map(|cell| (cell.asset, &lib.assets[cell.asset as usize]))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut cells_to_read: Vec<_> = all_cells()
        .filter(same_archive)
        .filter(|(_, a)| {
            tile.is_none()
                && ((stream.is_none() && a.dir.starts_with(&district_prefix) && navigable(a))
                    || terrain_path(&a.dir) && a.dir.ends_with("_metadata"))
        })
        .collect();
    let nearby_districts: HashSet<_> = spatial_cells
        .iter()
        .copied()
        .filter(|(_, a)| navigable(a))
        .filter_map(|(_, a)| a.dir.rsplit_once('/').map(|(parent, _)| parent))
        .collect();
    if tile.is_some() {
        cells_to_read.extend(
            spatial_cells
                .iter()
                .copied()
                .filter(|(id, a)| *id != seed_id && valid_map(a)),
        );
    } else if stream.is_some() {
        // A batch's geometry can extend beyond the cell's entity bounds.
        cells_to_read.extend(all_cells().filter(same_archive).filter(|(_, a)| {
            navigable(a)
                && a.dir
                    .rsplit_once('/')
                    .is_some_and(|(parent, _)| nearby_districts.contains(parent))
        }));
    }
    let cell_count = cells_to_read.len().max(1);
    let read_done = std::sync::atomic::AtomicUsize::new(0);
    let decoded_cells: Vec<_> = streaming_pool().install(|| {
        cells_to_read
            .into_par_iter()
            .map(|cell| {
                let entries = read_near(cell.1);
                let done = read_done.fetch_add(1, Ordering::Relaxed) + 1;
                if done % 8 == 0 || done == cell_count {
                    progress.store(5 + (done * 17 / cell_count) as u8, Ordering::Relaxed);
                }
                (cell, entries)
            })
            .collect()
    });
    for (cell, entries) in decoded_cells {
        let Some(entries) = entries else {
            continue;
        };
        if terrain_path(&cell.1.dir) {
            let is_near = entries
                .iter()
                .any(|p| xy_distance_squared(center, p.position) <= (radius + 180.).powi(2));
            if !is_near {
                continue;
            }
            terrain_sectors.insert(terrain_area(cell.1));
        }
        add_cell(cell, entries, false);
    }
    for cell in all_cells().filter(same_archive).filter(|(_, a)| {
        tile.is_none()
            && a.dir.ends_with("_instance_placement")
            && terrain_sectors.contains(terrain_area(a))
    }) {
        if let Some(entries) = read_near(cell.1) {
            add_cell(cell, entries, false);
        }
    }
    if let Some((catalog, eye)) = lod_rule {
        let linked = lod_links.link();
        poses.retain(|(_, _, p)| {
            lod_rule_keeps(
                p,
                eye,
                // LOD models still render without their textures' detail
                // up close, so nearby tiles keep full detail.
                far.then_some(&linked),
                catalog.archetype_lod_dists.get(&p.name).copied(),
            )
            .is_ok()
        });
    }
    // MLO interior instances are streamed on demand via WorldCatalog::interiors.
    poses.retain(|(_, _, p)| p.kind != chomp_vfs::world_map::PlacementKind::Interior);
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
    if let Some((catalog, _)) = stream {
        catalog.find_unnamed_models(lib, &wanted32, &mut by_name);
    }

    let mut mesh = WorldMeshBuf {
        normal_maps: Vec::new(),
        pbr_maps: Vec::new(),
        details: Vec::new(),
        positions: Vec::new(),
        normals: Vec::new(),
        uvs: Vec::new(),
        indices: Vec::new(),
        parts: Vec::new(),
        textures: Vec::new(),
    };
    mesh.textures.resize(MAP_COLORS, None);
    mesh.normal_maps.resize(MAP_COLORS, None);
    mesh.pbr_maps.resize(MAP_COLORS, None);
    mesh.details.resize(MAP_COLORS, None);
    let high = fidelity.daylight();
    let low = fidelity == settings::Fidelity::Low;
    let tile_texture_bytes = if complete {
        usize::MAX
    } else if high {
        128 << 20
    } else if low {
        24 << 20
    } else {
        TILE_TEXTURE_BYTES
    };
    let mut materials = WorldMaterials {
        terrain_blend: (high || (!far && !low) || (!far && std::env::var_os("CHOMP_EXPERIMENTAL_TERRAIN_BLEND").is_some()))
            .then(HashMap::new),
        terrain_lookup: None,
        terrain_dpm_blend: high || (!far && !low) || std::env::var_os("CHOMP_EXPERIMENTAL_TERRAIN_DPM").is_some(),
        terrain_gpu: high || (!far && !low) || std::env::var_os("CHOMP_EXPERIMENTAL_TERRAIN_GPU").is_some(),
        terrain_lookup_side: if far { 128 } else { 2048 },
        terrain_layers: HashMap::new(),
        terrain_normals: HashMap::new(),
        terrain_images: HashMap::new(),
        normal_cache: HashMap::new(),
        pbr_cache: HashMap::new(),
        predecoded_textures: HashMap::new(),
        aliases: stream.map(|(catalog, _)| &catalog.aliases),
        base_side: if far {
            32
        } else if low {
            64
        } else if complete {
            512
        } else if high {
            256
        } else if tile.is_some() {
            128
        } else {
            BASE_TEXTURE_SIDE
        },
        terrain_side: if far {
            64
        } else if low {
            128
        } else if complete {
            1024
        } else if high {
            512
        } else {
            256
        },
        normal_side: if far || low {
            0
        } else if complete {
            512
        } else if high {
            256
        } else {
            128
        },
        pbr_side: if far || low {
            0
        } else if complete {
            256
        } else {
            128
        },
        database: stream.filter(|_| tile.is_some()).map_or_else(
            || Arc::new(lib.ttdb.unopened()),
            |(catalog, _)| catalog.textures.clone(),
        ),
        material_limit: if complete { chomp_render::WORLD_BUILDING_MATERIAL as usize } else { 4096 },
        byte_limit: if complete {
            usize::MAX
        } else if far {
            (2 << 20) + FAR_LOD_TEXTURE_BYTES
        } else if tile.is_some() {
            tile_texture_bytes
        } else {
            WORLD_TEXTURE_BYTES
        },
        normal_byte_limit: if complete {
            usize::MAX
        } else if far || low {
            0
        } else if high {
            48 << 20
        } else {
            24 << 20
        },
        pbr_byte_limit: if complete {
            usize::MAX
        } else if far || low {
            0
        } else if high {
            32 << 20
        } else {
            16 << 20
        },
        detail_limit: if complete {
            usize::MAX
        } else if far {
            FAR_GROUND_TEXTURE_BYTES + FAR_LOD_TEXTURE_BYTES
        } else if tile.is_some() {
            if high { 24 << 20 } else { 12 << 20 }
        } else {
            BASE_EXTRA_BYTES
        },
        textures: HashMap::new(),
        shaders: HashMap::new(),
        bytes: 0,
        normal_bytes: 0,
        pbr_bytes: 0,
        extra_bytes: 0,
        sources: HashMap::new(),
        #[cfg(test)]
        chosen: HashMap::new(),
    };
    let missing: std::collections::HashSet<_> = poses
        .iter()
        .filter_map(|(_, _, p)| {
            (!by_hash.contains_key(&p.model) && !by_name.contains_key(&p.name)).then_some(p.name)
        })
        .collect();
    let local_resource = |a: &Asset| {
        a.file == seed.file
            && (complete || (a.stored <= 64 << 20 && a.size <= 64 << 20))
            && (a.dir.starts_with(&district_prefix)
                || terrain_sectors.contains(terrain_area(a))
                || nearby_districts
                    .iter()
                    .any(|district| a.dir.starts_with(district)))
    };
    let mut aliases = std::collections::HashSet::new();
    if !missing.is_empty() {
        if let Some((catalog, _)) = stream {
            for &name in &missing {
                if let Some(&target) = catalog.archetype_aliases.get(&name)
                    && target != 0
                {
                    aliases.insert((name, target));
                }
            }
        }
        if stream.is_none() || aliases.len() < missing.len() {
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
        if let Some((catalog, _)) = stream
            && !catalog.dictionary_members.is_empty()
        {
            for &name in &dictionary_names {
                if let Some(entries) = catalog.dictionary_members.get(&name) {
                    for &(entry, offset) in entries {
                        for key in std::iter::once(name)
                            .chain(aliases_by_asset.get(&name).into_iter().flatten().copied())
                        {
                            dictionary_members.entry(key).or_default().push(ModelRef {
                                entry,
                                member: Some(offset),
                            });
                        }
                    }
                }
            }
        } else {
            for (id, a) in lib.assets.iter().enumerate().filter(|(_, a)| {
                a.file == seed.file
                    && a.format.starts_with("resource 0x4 ")
                    && (complete || (a.stored <= 64 << 20 && a.size <= 64 << 20))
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
    }
    let mut models = std::collections::BTreeMap::<ModelRef, Vec<MapCopy>>::new();
    let mut unresolved = 0;
    let mut lod_copies = 0;
    for (distance, (placement_asset, cell), placement) in poses {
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
            placement_asset,
            lod: placement.lod,
            grass: placement.kind == chomp_vfs::world_map::PlacementKind::Grass,
            transform: WorldTransform {
                translation: (Vec3::from(placement.position) - center).to_array(),
                rotation: Quat::from_array(placement.rotation).normalize().to_array(),
                scale: placement.scale,
                tint: placement.tint,
            },
        });
    }
    let mut models: Vec<_> = models.into_iter().collect();
    #[cfg(test)]
    let legacy_order = std::env::var_os("CHOMP_TEST_LEGACY_MAP_ORDER").is_some();
    #[cfg(not(test))]
    let legacy_order = false;
    models.sort_by(|(a, copies_a), (b, copies_b)| {
        let rank = |id: &ModelRef, copies: &[MapCopy]| {
            let asset = &lib.assets[id.entry as usize];
            let priority = if ground_model(asset) || (!far && legacy_order) {
                0
            } else if structure_model(asset) {
                1
            } else {
                2
            };
            // Ground scatter shares the grass placement format with plants.
            let debris = copies.iter().all(|copy| copy.grass)
                && !asset.name.starts_with("veg_grass_");
            (priority, debris, signage_lod(&asset.name))
        };
        rank(a, copies_a)
            .cmp(&rank(b, copies_b))
            .then_with(|| copies_a[0].distance.total_cmp(&copies_b[0].distance))
    });
    let mut instances = Vec::new();
    let mut texture_surfaces = Vec::new();
    let mut transforms = vec![WorldTransform::IDENTITY];
    let mut terrain_vertices = Vec::new();
    let mut tints = Vec::new();
    let mut draws = Vec::new();
    let mut ground_count = 0;
    let mut distinct = 0;
    let mut unreadable = 0;
    let mut budget = 0;
    let mut overlays_without_texture = 0;
    #[cfg(test)]
    let mut material_trace = Vec::new();
    #[cfg(test)]
    let mut probe_materials = std::collections::BTreeMap::new();
    #[cfg(test)]
    let tracing_materials = std::env::var_os("CHOMP_WATKINS_OUTPUT").is_some();
    let mut sign_anchors = Vec::new();
    let mut grass_instances: usize = 0;
    let model_count = models.len().max(1);
    // Pre-decode all uncached models in parallel, grouping dictionary members by entry so
    // each `.#dd` archive file is decompressed once across all worker threads.
    let base_preferred = if complete {
        if far { 0 } else { usize::MAX }
    } else if far {
        280
    } else {
        (max_vertices * 4 / model_count).max(2200)
    };
    // The cache keeps every detail level, so the level chosen for this tile's
    // budget never depends on which tile decoded the drawable first.
    let reading = |item: &Asset| {
        if tile.is_none() {
            MeshReading::Whole
        } else if far && ground_model(item) {
            MeshReading::FarGroundLods
        } else {
            MeshReading::Lods
        }
    };
    let pick = |item: &Asset, lods: &DecodedLods| {
        if tile.is_none() {
            return lods.meshes.first().cloned();
        }
        let ground = far && ground_model(item);
        let (v_lim, i_lim) = if ground && !complete {
            (80_000usize, 300_000usize)
        } else {
            (max_vertices, max_indices)
        };
        let scale = if ground { 2 } else { 1 };
        lods.pick(base_preferred, v_lim.saturating_mul(scale), i_lim.saturating_mul(scale))
    };
    let mut predecoded: HashMap<ModelRef, Arc<chomp_vfs::mesh::Mesh>> =
        HashMap::with_capacity(models.len());
    let mut to_decode_by_entry: BTreeMap<u32, Vec<Option<usize>>> = BTreeMap::new();
    {
        let mut cache_guard = stream.map(|(catalog, _)| catalog.mesh_cache.lock().unwrap());
        for (id, _) in &models {
            let item = &lib.assets[id.entry as usize];
            if let Some(cache) = cache_guard.as_mut()
                && let Some(hit) = cache.get((id.entry, id.member, reading(item)))
            {
                if let Some(mesh) = pick(item, &hit) {
                    predecoded.insert(*id, mesh);
                }
                continue;
            }
            if !complete && (item.stored > 64 << 20 || item.size > 64 << 20) {
                continue;
            }
            to_decode_by_entry
                .entry(id.entry)
                .or_default()
                .push(id.member);
        }
    }
    let decode_jobs: Vec<(u32, Vec<Option<usize>>)> = to_decode_by_entry
        .into_iter()
        .map(|(entry, mut members)| {
            members.sort_unstable();
            (entry, members)
        })
        .collect();
    let decode_done = std::sync::atomic::AtomicUsize::new(0);
    let decode_total = decode_jobs.len().max(1);
    let decoded_models: Vec<(ModelRef, MeshLods)> = streaming_pool().install(|| {
        decode_jobs
            .into_par_iter()
            .flat_map_iter(|(entry, members)| {
                let item = &lib.assets[entry as usize];
                let mut out = Vec::new();
                if let Ok(data) = decoded_resource(lib, item) {
                    for member in members {
                        if let Some(lods) = decode_lods(&data, item, member, reading(item)) {
                            out.push((ModelRef { entry, member }, lods));
                        }
                    }
                }
                let done = decode_done.fetch_add(1, Ordering::Relaxed) + 1;
                if done % 16 == 0 || done == decode_total {
                    progress.store(35 + (done * 25 / decode_total) as u8, Ordering::Relaxed);
                }
                out
            })
            .collect()
    });
    if let Some((catalog, _)) = stream {
        let mut cache = catalog.mesh_cache.lock().unwrap();
        for (id, lods) in &decoded_models {
            let item = &lib.assets[id.entry as usize];
            cache.insert((id.entry, id.member, reading(item)), lods.clone());
        }
    }
    predecoded.extend(decoded_models.into_iter().filter_map(|(id, lods)| {
        Some((id, pick(&lib.assets[id.entry as usize], &lods)?))
    }));
    // Near tiles admit what covers a real part of the view right after the
    // ground, largest first, so a building is not crowded out by the props
    // around it whatever its name says. The rest keep their order.
    if let Some(eye) = eye.filter(|_| !far && !complete && !legacy_order) {
        let eye = eye - center;
        let prominence = |id: &ModelRef, copies: &[MapCopy]| {
            let asset = &lib.assets[id.entry as usize];
            let mesh = predecoded.get(id)?;
            let cables = mesh.parts.iter().all(|part| {
                mesh.materials.get(part.shader as usize).is_some_and(|material| material.is_cable())
            });
            if ground_model(asset) || cables {
                return None;
            }
            let (min, max) = mesh.bounds()?;
            let coverage = copies
                .iter()
                .map(|copy| projected_coverage(eye, (Vec3::from(min), Vec3::from(max)), copy.transform))
                .fold(0., f32::max);
            // Small but visible detail (sign faces, railings) costs little, so it
            // joins the prominent models rather than wait behind the scatter.
            let cheap = mesh.positions.len() * copies.len() <= NEAR_CHEAP_VERTICES;
            (coverage >= NEAR_PROMINENT_COVERAGE || cheap && coverage >= NEAR_CHEAP_COVERAGE).then(|| {
                let debris = copies.iter().all(|copy| copy.grass) && !asset.name.starts_with("veg_grass_");
                (debris, signage_lod(&asset.name), coverage)
            })
        };
        let mut ranked: Vec<_> = std::mem::take(&mut models)
            .into_iter()
            .map(|(id, copies)| {
                let tier = if ground_model(&lib.assets[id.entry as usize]) {
                    0
                } else if prominence(&id, &copies).is_some() {
                    1
                } else {
                    2
                };
                (tier, prominence(&id, &copies), id, copies)
            })
            .collect();
        // Stable, so ground and the remaining candidates keep the order above.
        ranked.sort_by(|a, b| {
            a.0.cmp(&b.0).then_with(|| match (a.1, b.1) {
                (Some((da, sa, ca)), Some((db, sb, cb))) => {
                    (da, sa).cmp(&(db, sb)).then_with(|| cb.total_cmp(&ca)).then_with(|| a.2.cmp(&b.2))
                }
                _ => std::cmp::Ordering::Equal,
            })
        });
        models = ranked.into_iter().map(|(_, _, id, copies)| (id, copies)).collect();
    }
    if !far && !predecoded.is_empty() {
        // Pre-decode unique BC/RGBA textures for this tile in parallel across CPU cores so
        // Near tile streaming is not bottlenecked by single-threaded mip detiling.
        let alias_of = |h: u64| {
            materials
                .aliases
                .and_then(|map| map.get(&h))
                .copied()
                .unwrap_or(h)
        };
        let mut tex_jobs: HashSet<(u64, u32, WorldTextureKind)> = HashSet::new();
        for (id, _) in &models {
            let Some(part) = predecoded.get(id) else {
                continue;
            };
            let item = &lib.assets[id.entry as usize];
            let (min, max) = part.positions.iter().fold(
                (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                |(min, max), &p| (min.min(Vec3::from(p)), max.max(Vec3::from(p))),
            );
            let half_size = (max - min) * 0.5;
            let color_side = if !low && half_size.length_squared() >= 16. {
                LARGE_TEXTURE_SIDE
            } else {
                materials.base_side
            };
            let mut seen_shaders = HashSet::new();
            for piece in &part.parts {
                if !seen_shaders.insert(piece.shader) {
                    continue;
                }
                let Some(descriptor) = part.materials.get(piece.shader as usize) else {
                    continue;
                };
                if descriptor.render_bucket & 64 != 0 {
                    continue;
                }
                if materials.terrain_gpu
                    && materials.terrain_blend.is_some()
                    && (materials.terrain_dpm_blend || descriptor.shader_hash != 0x61e0_9df7)
                    && let Some(hashes) = descriptor.terrain_layer_textures()
                {
                    for (i, h) in hashes.into_iter().enumerate() {
                        let limit = if i == 4 {
                            materials.terrain_lookup_side
                        } else {
                            materials.terrain_side
                        };
                        tex_jobs.insert((alias_of(h), limit, WorldTextureKind::Color));
                    }
                    if materials.normal_side > 0
                        && let Some(nhashes) = descriptor.terrain_layer_normals()
                    {
                        let nside = materials.normal_side.min(materials.terrain_side);
                        for h in nhashes.into_iter().filter(|&h| h != 0) {
                            tex_jobs.insert((alias_of(h), nside, WorldTextureKind::Color));
                        }
                    }
                    continue;
                }
                if let Some((hash, _)) = descriptor.sign_glyph_atlas() {
                    let gside = if materials.base_side >= 64 {
                        LARGE_TEXTURE_SIDE
                    } else {
                        materials.base_side
                    };
                    tex_jobs.insert((alias_of(hash), gside, WorldTextureKind::Glyph));
                } else {
                    let advert = descriptor.billboard_art(&item.name).map(|(h, _)| h);
                    let slots = if descriptor.base_color_slots.is_empty() {
                        &descriptor.textures[..]
                    } else {
                        &[]
                    };
                    let first_color = advert.into_iter().chain(
                        descriptor
                            .base_color_slots
                            .iter()
                            .filter_map(|&i| descriptor.textures.get(i))
                            .chain(slots)
                            .copied(),
                    );
                    let assigned = !descriptor.base_color_slots.is_empty() || advert.is_some();
                    for raw_hash in first_color.filter(|&h| h != 0) {
                        let h = alias_of(raw_hash);
                        if let Some((store, idx)) = materials.database.find(h) {
                            let fmt = store.texture(idx).format;
                            if is_srgb(fmt)
                                || (assigned
                                    && matches!(
                                        fmt,
                                        28 | 71 | 74 | 75 | 77 | 87 | 88 | 91 | 93 | 98
                                    ))
                            {
                                tex_jobs.insert((h, color_side, WorldTextureKind::Color));
                                break;
                            }
                        }
                    }
                }
                if materials.normal_side > 0
                    && let Some(nh) = descriptor.normal_map()
                {
                    tex_jobs.insert((alias_of(nh), materials.normal_side, WorldTextureKind::Color));
                }
                if materials.pbr_side > 0
                    && let Some(ph) = descriptor.pbr_map()
                {
                    tex_jobs.insert((alias_of(ph), materials.pbr_side, WorldTextureKind::Color));
                }
                if materials.pbr_side > 0
                    && descriptor.detail().is_some()
                    && let Some(mh) = descriptor.detail_mask()
                {
                    tex_jobs.insert((alias_of(mh), materials.pbr_side, WorldTextureKind::Color));
                }
                if materials.pbr_side > 0
                    && descriptor.detail().is_some()
                    && let Some(dirt) = descriptor.dirt()
                {
                    tex_jobs.insert((alias_of(dirt.texture), materials.pbr_side, WorldTextureKind::Color));
                }
            }
        }
        let db = &materials.database;
        let decoded_textures: Vec<_> = streaming_pool().install(|| {
            tex_jobs
                .into_par_iter()
                .filter_map(|(hash, limit, kind)| {
                    let (store, idx) = db.find(hash)?;
                    let (tex, level) = world_texture_gpu(hash, store, idx, limit, kind)?;
                    Some(((hash, limit, kind), (Arc::new(tex), level)))
                })
                .collect()
        });
        materials.predecoded_textures = decoded_textures.into_iter().collect();
    }
    for (index, (id, mut copies)) in models.into_iter().enumerate() {
        if index % 16 == 0 {
            progress.store(60 + (index * 30 / model_count) as u8, Ordering::Relaxed);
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
        if tile.is_some() && !complete {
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
        let ground = far && ground_model(item);
        let (vertex_limit, index_limit) = if ground && !complete {
            (80_000usize, 300_000usize)
        } else {
            (max_vertices, max_indices)
        };
        let available = vertex_limit.saturating_sub(mesh.positions.len());
        let available_indices = index_limit.saturating_sub(mesh.indices.len());
        if available < 3 || available_indices < 3 {
            budget += copies.len();
            continue;
        }
        let Some(part) = predecoded.get(&id).cloned() else {
            unreadable += copies.len();
            continue;
        };
        if mesh.positions.len() + part.positions.len() > vertex_limit
            || mesh.indices.len() + part.indices.len() > index_limit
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
        #[cfg(test)]
        if tracing_materials && grass_accepted > 100 && tile.is_some_and(|(key, _)| key == TileKey::at(Vec2::new(-6466., 3304.))) {
            let sizes = copies.iter().filter(|copy| copy.grass).map(|copy| (max.z - min.z) * copy.transform.scale[2]);
            let (lo, hi, total) = sizes.fold((f32::INFINITY, 0f32, 0f32), |(lo, hi, sum), value| (lo.min(value), hi.max(value), sum + value));
            eprintln!("Grass {}: {grass_accepted} instances, local z range {min:?}..{max:?}, heights {lo:.3}..{hi:.3} mean {:.3} m", item.name, total / grass_accepted as f32);
        }
        let detail_side = if far {
            if ground && !low {
                Some(FAR_GROUND_TEXTURE_SIDE)
            } else if copies.iter().any(|copy| matches!(copy.lod, 1..=4)) {
                Some(FAR_LOD_TEXTURE_SIDE)
            } else {
                None
            }
        } else {
            (!low && half_size.length_squared() >= 16.).then_some(LARGE_TEXTURE_SIDE)
        };
        let default_material = if tile.is_none() {
            (id.entry % MAP_COLORS as u32) as u16
        } else if item.dir.contains("/vegetation/") || copies.iter().all(|copy| copy.grass) {
            chomp_render::WORLD_PLANT_MATERIAL
        } else if ground_model(item) {
            chomp_render::WORLD_ROAD_MATERIAL
        } else {
            chomp_render::WORLD_BUILDING_MATERIAL
        };
        if tile.is_some() && !far && !legacy_order && !complete {
            materials.byte_limit = if ground_model(item) || structure_model(item) {
                tile_texture_bytes - TILE_PROP_TEXTURE_RESERVE
            } else {
                tile_texture_bytes
            };
        }
        const PLANAR_UV_SET: usize = usize::MAX;
        let pieces: Vec<_> = part
            .parts
            .iter()
            .filter_map(|piece| {
                let descriptor = part.materials.get(piece.shader as usize);
                let bucket = descriptor.map_or(1, |m| m.render_bucket);
                // RAGE9 render_bucket bit 6 (0x40) marks water-surface scum/vegetation overlays
                // that require native water-surface blending; drawing them opaque occludes rivers.
                if bucket & 64 != 0 {
                    return None;
                }
                let (material, uv) = materials.material(
                    &mut mesh,
                    id,
                    piece.shader,
                    descriptor,
                    detail_side,
                    &item.name,
                    default_material,
                );
                let piece_indices =
                    &part.indices[piece.start as usize..(piece.start + piece.count) as usize];
                let is_layered = materials.terrain_layers.contains_key(&material);
                let uv = if (is_layered || descriptor.is_some_and(|m| m.shader_hash == 0x360e_396b))
                    && piece_indices
                        .iter()
                        .any(|&i| part.uv_sets[1][i as usize] != [0., 0.])
                {
                    1
                } else if is_layered && uv == 0 {
                    // Some 4-layer terrain shaders store macro [0..1] lookup UVs in uv_sets[0]
                    // without a secondary tiling UV channel; synthesize 4 m planar tiling UVs
                    // whenever UV density is macro-stretched (< 0.08 repeats/m on patches > 6 m).
                    let (mut p_lo, mut p_hi) = (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY));
                    let (mut u_lo, mut u_hi) = (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY));
                    for &i in piece_indices {
                        let p = part.positions[i as usize];
                        let q = Vec2::new(p[0], p[1]);
                        p_lo = p_lo.min(q);
                        p_hi = p_hi.max(q);
                        let t = Vec2::from_array(part.uvs[i as usize]);
                        u_lo = u_lo.min(t);
                        u_hi = u_hi.max(t);
                    }
                    let world_span = (p_hi.x - p_lo.x).max(p_hi.y - p_lo.y);
                    let uv_span = (u_hi.x - u_lo.x).max(u_hi.y - u_lo.y);
                    if world_span > 6.0 && uv_span < world_span * 0.08 {
                        PLANAR_UV_SET
                    } else {
                        uv
                    }
                } else {
                    uv
                };
                #[cfg(test)]
                if tracing_materials {
                    let indices = piece_indices;
                    let uv_values = if uv == 0 || uv >= part.uv_sets.len() {
                        &part.uvs
                    } else {
                        &part.uv_sets[uv]
                    };
                    let (lo, hi) = indices.iter().filter_map(|&i| uv_values.get(i as usize)).fold(
                        (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
                        |(lo, hi), &p| (lo.min(Vec2::from_array(p)), hi.max(Vec2::from_array(p))),
                    );
                    let source = materials.chosen.get(&material);
                    let picture = mesh.textures.get(material as usize).and_then(Option::as_ref);
                    let result = if picture.is_some() { "textured" } else if bucket & 4 != 0 { "dropped overlay" } else { "fallback tint" };
                    let slots = descriptor.map(|d| d.textures.iter().enumerate().filter(|(_, h)| **h != 0)
                        .map(|(i, h)| format!("{i}:{:08x}={h:016x}", d.texture_parameters.get(i).copied().unwrap_or(0)))
                        .collect::<Vec<_>>().join(",")).unwrap_or_default();
                    material_trace.push(format!(
                        "{}\t{}\t{}\t{:08x}\t{bucket}\t{}\t{result}\t{material}\t{}\t{}\t{}\t{uv}\t{:.3},{:.3}\t{:.3},{:.3}\t{slots}",
                        item.name, item.dir, piece.shader, descriptor.map_or(0, |d| d.shader_hash),
                        copies.len(),
                        source.map(|(s, _)| format!("{:016x}", s.hash)).unwrap_or_default(),
                        source.map(|(_, level)| level.to_string()).unwrap_or_default(),
                        picture.map(|p| format!("{}x{}", p.width, p.height)).unwrap_or_default(),
                        lo.x, lo.y, hi.x, hi.y,
                    ));
                }
                let surface = if descriptor.is_some_and(|m| m.is_cable()) {
                    WorldSurface::Cable
                } else if bucket & 4 != 0 {
                    if mesh
                        .textures
                        .get(material as usize)
                        .is_none_or(Option::is_none)
                    {
                        return None;
                    }
                    // A flat white ground decal depends on coverage inputs the viewer does not decode.
                    if descriptor.is_some_and(|m| m.shader_hash == 0xa36c_f645)
                        && mesh.textures[material as usize].as_ref().is_some_and(|image| {
                            image.width <= 4
                                && image.height <= 4
                                && matches!(&image.data, WorldTextureData::Rgba(rgba) if rgba.iter().all(|&channel| channel == 255))
                        })
                    {
                        return None;
                    }
                    if descriptor.is_some_and(|m| m.shader_hash == 0xa36c_f645) {
                        WorldSurface::GroundDecal
                    } else {
                        WorldSurface::Overlay
                    }
                } else if bucket & 8 != 0 {
                    WorldSurface::Cutout
                } else if descriptor.is_some_and(|m| m.is_translucent()) {
                    WorldSurface::Translucent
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
        mesh.positions.extend_from_slice(&part.positions);
        mesh.normals.extend_from_slice(&part.normals);
        let needs_uv_remap = pieces.iter().any(|(_, _, _, uv_set)| *uv_set != 0);
        if needs_uv_remap {
            let mut uvs = part.uvs.clone();
            for (piece, _, _, uv_set) in &pieces {
                if *uv_set == 0 {
                    continue;
                }
                let start = piece.start as usize;
                if *uv_set == PLANAR_UV_SET {
                    for &vertex in &part.indices[start..start + piece.count as usize] {
                        let p = part.positions[vertex as usize];
                        uvs[vertex as usize] = [p[0] * 0.25, p[1] * 0.25];
                    }
                } else {
                    for &vertex in &part.indices[start..start + piece.count as usize] {
                        uvs[vertex as usize] = part.uv_sets[*uv_set][vertex as usize];
                    }
                }
            }
            mesh.uvs.extend(uvs);
        } else {
            mesh.uvs.extend_from_slice(&part.uvs);
        }
        for (piece, material, _, _) in &pieces {
            // A dirt layer reads the second UV set through the same stream,
            // marked by weight alpha.
            let dirt = mesh.details.get(*material as usize).and_then(Option::as_ref).is_some_and(|d| d.dirt.is_some());
            if dirt && !materials.terrain_layers.contains_key(material) {
                terrain_vertices.resize(mesh.positions.len(), chomp_render::TerrainVertex::default());
                let start = piece.start as usize;
                for &vertex in &part.indices[start..start + piece.count as usize] {
                    let i = vertex as usize;
                    terrain_vertices[base as usize + i] = chomp_render::TerrainVertex {
                        lookup_uv: part.uv_sets[1].get(i).copied().unwrap_or([0., 0.]),
                        weights: [0, 0, 0, 255],
                    };
                }
                continue;
            }
            if !materials.terrain_layers.contains_key(material) {
                continue;
            }
            terrain_vertices.resize(mesh.positions.len(), chomp_render::TerrainVertex::default());
            let start = piece.start as usize;
            let piece_indices = &part.indices[start..start + piece.count as usize];
            let has_uv2 = piece_indices
                .iter()
                .any(|&v| part.uv_sets[2][v as usize] != [0., 0.]);
            for &vertex in piece_indices {
                let i = vertex as usize;
                let lookup_uv = if has_uv2 {
                    part.uv_sets[2][i]
                } else {
                    part.uvs[i]
                };
                terrain_vertices[base as usize + i] = chomp_render::TerrainVertex {
                    lookup_uv,
                    weights: part.terrain_weights.get(i).copied().unwrap_or([0; 4]),
                };
            }
        }
        tints.extend_from_slice(&part.world_tints);
        let vertices = base..mesh.positions.len() as u32;
        let start = mesh.indices.len();
        let parts: Vec<_> = pieces
            .into_iter()
            .map(|(piece, material, surface, _uv)| {
                let index = mesh.indices.len() as u32;
                #[cfg(test)]
                if tracing_materials {
                    let info = part.materials.get(piece.shader as usize);
                    probe_materials.insert(
                        index as usize,
                        MaterialProbe {
                            material,
                            slot: piece.shader,
                            shader: info.map_or(0, |m| m.shader_hash),
                            uv: _uv,
                            surface,
                            candidates: info
                                .map(|m| {
                                    m.texture_parameters
                                        .iter()
                                        .copied()
                                        .zip(m.textures.iter().copied())
                                        .collect()
                                })
                                .unwrap_or_default(),
                            selected: materials
                                .chosen
                                .get(&material)
                                .map(|(source, _)| source.hash),
                        },
                    );
                }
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
            std::collections::BTreeMap::<Option<(i32, i32)>, Vec<MapCopy>>::new();
        for copy in copies {
            let [x, y, _] = copy.transform.translation;
            let key = (copy.grass && !complete)
                .then(|| ((x / 24.).floor() as i32, (y / 24.).floor() as i32));
            groups.entry(key).or_default().push(copy);
        }
        for (tile, copies) in groups {
            let start = transforms.len() as u32;
            let end = start + copies.len() as u32;
            let visibility = tile.map(|(x, y)| {
                let z = copies[0].transform.translation[2];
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
            for copy in copies {
                let transform = copy.transform;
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
                    placement_asset: copy.placement_asset,
                    lod: copy.lod,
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
        normal_maps: mesh.normal_maps,
        pbr_maps: mesh.pbr_maps,
        details: mesh.details,
        terrain_layers: materials.terrain_layers,
        terrain_normals: materials.terrain_normals,
        terrain_vertices,
        instances: WorldInstances {
            transforms,
            tints,
            draws,
            bounds: camera_bounds,
            visibility_bounds: None,
            cast_shadows: true,
            clip_loaded_tiles: false,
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
                #[cfg(test)]
                material_trace,
                #[cfg(test)]
                probe_materials,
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
    mesh: &mut WorldMeshBuf,
    tile_assets: Option<&[(u32, &Asset)]>,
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
        .map(|(_, asset)| *asset)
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
        if mesh.positions.len() + width * height > max_vertices.saturating_add(30_000) {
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

pub(super) type TextureChange = (u16, Option<Arc<WorldTexture>>);

pub(super) struct DetailUpdate {
    pub(super) changes: Vec<TextureChange>,
    pub(super) active: HashSet<u16>,
    pub(super) unavailable: HashSet<u16>,
    #[cfg(test)]
    levels: HashMap<u16, u32>,
}

pub(super) fn nearby_textures(
    textures: &RegionTextures,
    eye: Vec3,
    active: HashSet<u16>,
    mut unavailable: HashSet<u16>,
    side: u32,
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
    #[cfg(test)]
    let mut levels = HashMap::new();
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
            let (hi, level) = world_texture_gpu(source.hash, store, index, side, source.kind)?;
            (hi.width.max(hi.height) > base).then_some((hi, level))
        };
        if let Some((image, _level)) = higher() {
            #[cfg(test)]
            levels.insert(id, _level);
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
        #[cfg(test)]
        levels,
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
pub(super) struct WorldTravel {
    pub(super) center: Vec3,
    pub(super) camera: Option<View>,
}

pub(super) struct ActiveInterior {
    pub(super) active_sets: HashSet<u32>,
    pub(super) rooms: Vec<chomp_vfs::world_map::MloRoomInfo>,
    pub(super) portals: Vec<chomp_vfs::world_map::MloPortalInfo>,
    pub(super) current_room: Option<usize>,
    pub(super) region: Option<Arc<Region>>,
    pub(super) dirty: bool,
}

impl ActiveInterior {
    pub(super) fn new(active_sets: HashSet<u32>) -> Self {
        Self {
            active_sets,
            rooms: Vec::new(),
            portals: Vec::new(),
            current_room: None,
            region: None,
            dirty: true,
        }
    }
}

pub(super) fn interior_local_eye(entry: &CatalogInterior, eye: Vec3) -> [f32; 3] {
    let pos = Vec3::from_array(entry.instance.position);
    let rot = Quat::from_array(entry.instance.rotation).normalize();
    let scale = Vec3::from_array(entry.instance.scale);
    let inv_scale = Vec3::new(
        if scale.x.abs() > 1e-5 { 1.0 / scale.x } else { 1.0 },
        if scale.y.abs() > 1e-5 { 1.0 / scale.y } else { 1.0 },
        if scale.z.abs() > 1e-5 { 1.0 / scale.z } else { 1.0 },
    );
    (rot.inverse() * (eye - pos) * inv_scale).to_array()
}

pub(super) fn interior_local_lights(tiled: &TiledWorld, eye: Vec3) -> ([[f32; 4]; 4], [[f32; 4]; 4]) {
    let mut lights = [[0.; 4]; 4];
    let mut colors = [[0.; 4]; 4];
    let Some(idx) = tiled.nearby_interior else {
        return (lights, colors);
    };
    let Some(active) = tiled.interiors.get(&idx) else {
        return (lights, colors);
    };
    if active.rooms.is_empty() {
        return (lights, colors);
    }
    let entry = &tiled.catalog.interiors[idx];
    let pos = Vec3::from_array(entry.instance.position);
    let rot = Quat::from_array(entry.instance.rotation).normalize();
    let scale = Vec3::from_array(entry.instance.scale);
    let skip_limbo = active.rooms.len() > 1;
    let mut candidates: Vec<(f32, [f32; 4])> = active
        .rooms
        .iter()
        .enumerate()
        .filter(|(i, _)| !(skip_limbo && *i == 0))
        .filter_map(|(_, r)| {
            let lo = Vec3::from_array(r.bb_min);
            let hi = Vec3::from_array(r.bb_max);
            if !lo.is_finite() || !hi.is_finite() || lo.cmpge(hi).any() {
                return None;
            }
            let local = Vec3::new(
                (lo.x + hi.x) * 0.5,
                (lo.y + hi.y) * 0.5,
                (hi.z - 0.5).max(lo.z + (hi.z - lo.z) * 0.75),
            );
            let world = pos + rot * (local * scale);
            let radius = (((hi - lo) * scale).length() * 0.75).clamp(6.0, 22.0);
            Some((world.distance_squared(eye), [world.x, world.y, world.z, radius]))
        })
        .collect();
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (slot, (_, light)) in candidates.into_iter().take(4).enumerate() {
        lights[slot] = light;
        colors[slot] = [1.0, 0.90, 0.74, 1.45];
    }
    (lights, colors)
}

/// Builds a 5x5 occupancy bitmask of currently resident world tiles centered on the camera's
/// tile so the GPU can discard any overlapping low-detail horizon geometry pixel-perfectly.
pub(super) fn horizon_tile_mask(tiled: Option<&TiledWorld>, eye: Option<Vec3>) -> [i32; 4] {
    let (Some(tiled), Some(eye)) = (tiled, eye) else {
        return [0, 0, TILE_SIDE as i32, 0];
    };
    let center = TileKey::at(eye.truncate());
    let mut mask = 0u32;
    for dy in -2..=2i32 {
        for dx in -2..=2i32 {
            if tiled
                .regions
                .contains_key(&TileKey(center.0 + dx, center.1 + dy))
            {
                let bit = ((dy + 2) * 5 + (dx + 2)) as u32;
                mask |= 1u32 << bit;
            }
        }
    }
    [center.0, center.1, TILE_SIDE as i32, mask as i32]
}

pub(super) struct InteriorLoadResult {
    pub(super) region: Region,
    pub(super) upload: WorldUpload,
    pub(super) rooms: Vec<chomp_vfs::world_map::MloRoomInfo>,
    pub(super) portals: Vec<chomp_vfs::world_map::MloPortalInfo>,
    pub(super) current_room: Option<usize>,
}

pub(super) const MAX_CONCURRENT_TILE_LOADS: usize = 2;

pub(super) struct TiledWorld {
    pub(super) catalog: Arc<WorldCatalog>,
    pub(super) regions: HashMap<TileKey, (TileDetail, Arc<Region>)>,
    pub(super) loading: HashSet<TileKey>,
    pub(super) uploading: Option<(TileKey, Option<(TileDetail, Arc<Region>)>)>,
    pub(super) ready_uploads: VecDeque<(TileKey, TileDetail, Arc<Region>, WorldUpload)>,
    pub(super) opening: Vec<TileKey>,
    pub(super) empty: HashSet<(TileKey, TileDetail)>,
    pub(super) next_probe: Instant,
    pub(super) interiors: HashMap<usize, ActiveInterior>,
    pub(super) interior_loading: Option<usize>,
    pub(super) interior_uploading: Option<(usize, Arc<Region>)>,
    pub(super) interior_empty: HashSet<usize>,
    pub(super) nearby_interior: Option<usize>,
    pub(super) horizon_center: Option<Vec2>,
    pub(super) horizon_loading: bool,
    pub(super) horizon_ready: bool,
    /// Camera position each resident tile was read for; tiles follow the LOD
    /// rules from there (see `lod_rule_keeps`).
    pub(super) read_from: HashMap<TileKey, Vec3>,
}

/// Loads a single MLO interior (`0xc0` base entities + active `entitySets`) on demand
/// with its own independent vertex/texture budget, room/portal culling, and global cross-archive model lookup.
pub(super) fn read_interior(
    lib: &Library,
    catalog: &WorldCatalog,
    entry: &CatalogInterior,
    active_sets: &HashSet<u32>,
    eye: Vec3,
    fidelity: settings::Fidelity,
) -> Result<InteriorLoadResult, String> {
    let typ_asset = lib
        .assets
        .get(entry.typ_asset as usize)
        .ok_or_else(|| "Missing interior archetype file.".to_string())?;
    let typ_data = decoded_resource(lib, typ_asset).map_err(|e| e.to_string())?;
    let (rooms, portals) = chomp_vfs::world_map::interior_rooms_and_portals(
        &typ_data,
        typ_asset.size as usize,
        &entry.instance,
    );
    let current_room =
        chomp_vfs::world_map::interior_room_at(&rooms, interior_local_eye(entry, eye));
    let room_filter = current_room
        .and_then(|room| chomp_vfs::world_map::visible_interior_entities(&rooms, &portals, room));
    let poses = chomp_vfs::world_map::interior_entities_filtered(
        &typ_data,
        typ_asset.size as usize,
        &entry.instance,
        active_sets,
        room_filter.as_ref().map(|(v, c)| (v, c)),
    );
    if poses.is_empty() {
        return Err("Interior has no placements.".into());
    }
    let center = entry.center;
    let complete = fidelity == settings::Fidelity::Complete;
    let high = fidelity.daylight();
    let low = fidelity == settings::Fidelity::Low;
    let (max_vertices, max_indices) = if complete {
        (usize::MAX, usize::MAX)
    } else if high {
        (600_000, 2_000_000)
    } else {
        (400_000, 1_400_000)
    };

    // Resolve child models globally across ALL archives (including shared prop packs).
    let mut wanted32 = HashSet::<u32>::new();
    let mut alias_targets = HashMap::<u32, Vec<u32>>::new();
    for p in &poses {
        if p.name != 0 {
            wanted32.insert(p.name);
            if let Some(&target) = catalog.archetype_aliases.get(&p.name)
                && target != 0
            {
                wanted32.insert(target);
                alias_targets.entry(target).or_default().push(p.name);
            }
        }
    }
    let mut by_name = HashMap::<u32, Vec<u32>>::new();
    for (id, a) in lib.assets.iter().enumerate().filter(|(_, a)| is_model(a)) {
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
    catalog.find_unnamed_models(lib, &wanted32, &mut by_name);
    let mut by_alias = HashMap::<u32, Vec<u32>>::new();
    for (target, sources) in &alias_targets {
        if let Some(ids) = by_name.get(target) {
            for &src in sources {
                by_alias.entry(src).or_default().extend_from_slice(ids);
            }
        }
    }

    // Any remaining unresolved child models may live in drawable dictionaries (resource 0x4).
    let missing_dict: HashSet<u32> = poses
        .iter()
        .filter_map(|p| {
            let found = by_name.contains_key(&p.name) || by_alias.contains_key(&p.name);
            if found {
                return None;
            }
            Some(p.name)
        })
        .flat_map(|n| {
            std::iter::once(n).chain(catalog.archetype_aliases.get(&n).copied())
        })
        .collect();
    let mut dictionary_members: HashMap<u32, Vec<ModelRef>> = HashMap::new();
    if !missing_dict.is_empty() {
        for &name in &missing_dict {
            if let Some(entries) = catalog.dictionary_members.get(&name) {
                for &(entry, offset) in entries {
                    for key in std::iter::once(name)
                        .chain(alias_targets.get(&name).into_iter().flatten().copied())
                    {
                        dictionary_members.entry(key).or_default().push(ModelRef {
                            entry,
                            member: Some(offset),
                        });
                    }
                }
            }
        }
    }

    let mut models = std::collections::BTreeMap::<ModelRef, Vec<MapCopy>>::new();
    for placement in &poses {
        let rank = |id: u32| {
            let asset = &lib.assets[id as usize];
            (
                asset.file != typ_asset.file,
                std::cmp::Reverse(common_path(&typ_asset.dir, &asset.dir)),
            )
        };
        let model = by_name
            .get(&placement.name)
            .or_else(|| by_alias.get(&placement.name))
            .and_then(|ids| ids.iter().copied().min_by_key(|&id| rank(id)))
            .map(|entry| ModelRef { entry, member: None })
            .or_else(|| {
                dictionary_members
                    .get(&placement.name)?
                    .iter()
                    .copied()
                    .min_by_key(|m| rank(m.entry))
            });
        let Some(id) = model else { continue };
        let pos = Vec3::from(placement.position);
        models.entry(id).or_default().push(MapCopy {
            distance: pos.distance_squared(center),
            placement_asset: entry.typ_asset,
            lod: placement.lod,
            grass: false,
            transform: WorldTransform {
                translation: (pos - center).to_array(),
                rotation: Quat::from_array(placement.rotation).normalize().to_array(),
                scale: placement.scale,
                tint: placement.tint,
            },
        });
    }
    if models.is_empty() {
        return Err("No interior models resolved.".into());
    }

    let mut mesh = WorldMeshBuf {
        positions: Vec::new(),
        normals: Vec::new(),
        uvs: Vec::new(),
        indices: Vec::new(),
        parts: Vec::new(),
        textures: Vec::new(),
        normal_maps: Vec::new(),
        pbr_maps: Vec::new(),
        details: Vec::new(),
    };
    mesh.textures.resize(MAP_COLORS, None);
    mesh.normal_maps.resize(MAP_COLORS, None);
    mesh.pbr_maps.resize(MAP_COLORS, None);
    mesh.details.resize(MAP_COLORS, None);
    let mut materials = WorldMaterials {
        aliases: Some(&catalog.aliases),
        base_side: if low { 128 } else if high { 256 } else { 128 },
        terrain_side: 128,
        normal_side: if low { 0 } else if high { 256 } else { 128 },
        pbr_side: if low { 0 } else { 128 },
        byte_limit: if complete { usize::MAX } else if high { 48 << 20 } else { 32 << 20 },
        normal_byte_limit: if complete { usize::MAX } else if low { 0 } else { 16 << 20 },
        pbr_byte_limit: if complete { usize::MAX } else if low { 0 } else { 12 << 20 },
        material_limit: if complete { chomp_render::WORLD_BUILDING_MATERIAL as usize } else { 2048 },
        terrain_blend: None,
        terrain_lookup: None,
        terrain_dpm_blend: false,
        terrain_gpu: false,
        terrain_lookup_side: 128,
        terrain_layers: HashMap::new(),
        terrain_normals: HashMap::new(),
        terrain_images: HashMap::new(),
        normal_cache: HashMap::new(),
        pbr_cache: HashMap::new(),
        predecoded_textures: HashMap::new(),
        detail_limit: if complete { usize::MAX } else { 12 << 20 },
        database: catalog.textures.clone(),
        textures: HashMap::new(),
        shaders: HashMap::new(),
        bytes: 0,
        normal_bytes: 0,
        pbr_bytes: 0,
        extra_bytes: 0,
        sources: HashMap::new(),
        #[cfg(test)]
        chosen: HashMap::new(),
    };

    let mut instances = Vec::new();
    let mut transforms = vec![WorldTransform::IDENTITY];
    let mut tints = Vec::new();
    let mut draws = Vec::new();
    let mut distinct = 0usize;

    for (id, copies) in models {
        let item = &lib.assets[id.entry as usize];
        let available = max_vertices.saturating_sub(mesh.positions.len());
        let available_indices = max_indices.saturating_sub(mesh.indices.len());
        if available < 3 || available_indices < 3 {
            break;
        }
        let cache_key = (id.entry, id.member, MeshReading::Lods);
        let cached = catalog.mesh_cache.lock().unwrap().get(cache_key);
        let lods = if let Some(hit) = cached {
            hit
        } else {
            if !complete && (item.stored > 64 << 20 || item.size > 64 << 20) {
                continue;
            }
            let Ok(data) = decoded_resource(lib, item) else {
                continue;
            };
            let Some(lods) = decode_lods(&data, item, id.member, MeshReading::Lods) else {
                continue;
            };
            catalog.mesh_cache.lock().unwrap().insert(cache_key, lods.clone());
            lods
        };
        let preferred = if complete { usize::MAX } else { 12_000 };
        let Some(part) = lods.pick(preferred, available, available_indices) else {
            continue;
        };
        if mesh.positions.len() + part.positions.len() > max_vertices
            || mesh.indices.len() + part.indices.len() > max_indices
        {
            continue;
        }
        let (min, max) = part.positions.iter().fold(
            (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(min, max), &p| (min.min(Vec3::from(p)), max.max(Vec3::from(p))),
        );
        let local_center = (min + max) * 0.5;
        let half_size = (max - min) * 0.5;
        let detail_side = (!low && half_size.length_squared() >= 9.).then_some(LARGE_TEXTURE_SIDE);
        let pieces: Vec<_> = part
            .parts
            .iter()
            .filter_map(|piece| {
                let descriptor = part.materials.get(piece.shader as usize);
                let bucket = descriptor.map_or(1, |m| m.render_bucket);
                if bucket & 64 != 0 {
                    return None;
                }
                let (material, uv) = materials.material(
                    &mut mesh,
                    id,
                    piece.shader,
                    descriptor,
                    detail_side,
                    &item.name,
                    chomp_render::WORLD_BUILDING_MATERIAL,
                );
                let surface = if descriptor.is_some_and(|m| m.is_cable()) {
                    WorldSurface::Cable
                } else if bucket & 4 != 0 {
                    if mesh.textures.get(material as usize).is_none_or(Option::is_none) {
                        return None;
                    }
                    WorldSurface::Overlay
                } else if bucket & 8 != 0 {
                    WorldSurface::Cutout
                } else if descriptor.is_some_and(|m| m.is_translucent()) {
                    WorldSurface::Translucent
                } else {
                    WorldSurface::Solid
                };
                Some((piece, material, surface, uv))
            })
            .collect();
        if pieces.is_empty() {
            continue;
        }
        let base = mesh.positions.len() as u32;
        mesh.positions.extend_from_slice(&part.positions);
        mesh.normals.extend_from_slice(&part.normals);
        let needs_uv_remap = pieces.iter().any(|(_, _, _, uv_set)| *uv_set != 0);
        if needs_uv_remap {
            let mut uvs = part.uvs.clone();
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
        } else {
            mesh.uvs.extend_from_slice(&part.uvs);
        }
        tints.extend_from_slice(&part.world_tints);
        let vertices = base..mesh.positions.len() as u32;
        let idx_start = mesh.indices.len();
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
        let indices = idx_start..mesh.indices.len();
        distinct += 1;
        let inst_start = transforms.len() as u32;
        let inst_end = inst_start + copies.len() as u32;
        for &(part_desc, surface) in &parts {
            mesh.parts.push(part_desc);
            draws.push(WorldDraw {
                instances: inst_start..inst_end,
                vertices: vertices.clone(),
                visibility: None,
                surface,
            });
        }
        for copy in copies {
            let mut transform = copy.transform;
            let orientation = Quat::from_array(transform.rotation);
            let scale = Vec3::from(transform.scale);
            let inst_center =
                Vec3::from(transform.translation) + orientation * (local_center * scale);
            instances.push(Instance {
                id: id.entry,
                placement_asset: copy.placement_asset,
                lod: copy.lod,
                center: inst_center,
                radius: (half_size * scale).length().max(0.1),
                indices: indices.clone(),
                transform,
                visibility: None,
            });
            transform.translation = (Vec3::from(transform.translation) + center).to_array();
            transforms.push(transform);
        }
    }
    if instances.is_empty() {
        return Err("Interior produced no drawable geometry.".into());
    }
    let geometry = Arc::new(WorldGeometry {
        positions: mesh.positions,
        indices: mesh.indices,
    });
    let texture_sizes = mesh
        .textures
        .iter()
        .map(|t| t.as_ref().map(|img| img.width.max(img.height)))
        .collect();
    let vis_lo = entry.world_min - Vec3::splat(6.);
    let vis_hi = entry.world_max + Vec3::splat(6.);
    let upload = WorldUpload {
        geometry: geometry.clone(),
        normals: mesh.normals,
        uvs: mesh.uvs,
        parts: mesh.parts,
        textures: mesh.textures,
        normal_maps: mesh.normal_maps,
        pbr_maps: mesh.pbr_maps,
        details: mesh.details,
        terrain_layers: HashMap::new(),
        terrain_normals: HashMap::new(),
        terrain_vertices: Vec::new(),
        instances: WorldInstances {
            transforms,
            tints,
            draws,
            bounds: (center, entry.radius),
            visibility_bounds: Some((vis_lo, vis_hi)),
            cast_shadows: true,
            clip_loaded_tiles: false,
        },
    };
    let region = Region {
        name: typ_asset.name.clone(),
        geometry,
        textures: Arc::new(RegionTextures {
            sizes: texture_sizes,
            surfaces: Vec::new(),
            sources: materials.sources,
            database: materials.database,
            #[cfg(test)]
            material_trace: Vec::new(),
            #[cfg(test)]
            probe_materials: std::collections::BTreeMap::new(),
        }),
        instances,
        total: poses.len(),
        cells: 1,
        bounds: (Vec3::ZERO, entry.radius),
        origin: center,
        camera_bounds: (Vec3::ZERO, entry.radius * 2.),
        ground_count: 0,
        distinct,
        terrain: false,
    };
    Ok(InteriorLoadResult {
        region,
        upload,
        rooms,
        portals,
        current_room,
    })
}

/// Builds the global low-detail SLOD horizon ring (`HORIZON_INNER_CUTOFF..HORIZON_RADIUS`)
/// around `center` from `.#map` files containing `lodLevel` in `1..=4 | 6` using native RAGE `lodDist` bands.
pub(super) fn read_horizon(
    lib: &Library,
    catalog: &WorldCatalog,
    center: Vec2,
    fidelity: settings::Fidelity,
) -> Result<WorldUpload, String> {
    if catalog.slod_cells.is_empty() || fidelity == settings::Fidelity::Low {
        return Err("No distant horizon data.".into());
    }
    let center3 = center.extend(0.);
    let cells: Vec<usize> = catalog
        .slod_cells
        .iter()
        .filter(|cell| cell.intersects(center3, HORIZON_RADIUS))
        .map(|cell| cell.asset as usize)
        .collect();
    if cells.is_empty() {
        return Err("No SLOD cells near camera.".into());
    }
    let mut poses = Vec::new();
    for asset_id in cells {
        let asset = &lib.assets[asset_id];
        let Ok(data) = decoded_resource(lib, asset) else {
            continue;
        };
        let Some(list) = chomp_vfs::world_map::slod_placements(&data, asset.size as usize) else {
            continue;
        };
        for p in list {
            let d2 = Vec2::new(p.position[0], p.position[1]).distance_squared(center);
            let (min_d, default_max, cap_max) = match p.lod {
                6 => (1500.0f32, 12_000.0f32, HORIZON_RADIUS),
                4 => (850.0, 6_000.0, HORIZON_RADIUS),
                3 => (420.0, 2_500.0, 5_000.0),
                2 => (260.0, 1_100.0, 1_800.0),
                _ => (HORIZON_INNER_CUTOFF, 480.0, 650.0),
            };
            let max_d = if p.lod_dist > min_d {
                p.lod_dist.min(cap_max)
            } else {
                default_max.min(cap_max)
            };
            if d2 >= min_d * min_d && d2 <= max_d * max_d {
                poses.push((d2, asset_id, p));
            }
        }
    }
    if poses.is_empty() {
        return Err("No distant SLOD placements in horizon ring.".into());
    }
    let mut wanted64 = HashSet::<u64>::new();
    let mut wanted32 = HashSet::<u32>::new();
    let mut alias_targets = HashMap::<u32, Vec<u32>>::new();
    for (_, _, p) in &poses {
        if p.model != 0 {
            wanted64.insert(p.model);
        }
        if p.name != 0 {
            wanted32.insert(p.name);
            if let Some(&target) = catalog.archetype_aliases.get(&p.name)
                && target != 0
            {
                wanted32.insert(target);
                alias_targets.entry(target).or_default().push(p.name);
            }
        }
    }
    let mut by_hash = HashMap::<u64, Vec<u32>>::new();
    let mut by_name = HashMap::<u32, Vec<u32>>::new();
    for (id, asset) in lib.assets.iter().enumerate().filter(|(_, a)| is_model(a)) {
        if let Some(h64) = asset.hash64
            && wanted64.contains(&h64)
        {
            by_hash.entry(h64).or_default().push(id as u32);
        }
        if let Some(h) = asset.hash {
            if wanted32.contains(&h) {
                by_name.entry(h).or_default().push(id as u32);
            }
        } else if !asset.name.as_bytes().iter().all(u8::is_ascii_hexdigit) {
            let base = asset.name.rsplit('/').next().unwrap_or(&asset.name);
            let h = chomp_vfs::rpf9::joaat(base.split(".#").next().unwrap_or(base));
            if wanted32.contains(&h) {
                by_name.entry(h).or_default().push(id as u32);
            }
        }
    }
    catalog.find_unnamed_models(lib, &wanted32, &mut by_name);
    let mut by_alias = HashMap::<u32, Vec<u32>>::new();
    for (target, sources) in &alias_targets {
        if let Some(ids) = by_name.get(target) {
            for &src in sources {
                by_alias.entry(src).or_default().extend_from_slice(ids);
            }
        }
    }

    let mut models = HashMap::<ModelRef, (u8, f32, Vec<WorldTransform>)>::new();
    for (d2, cell_id, placement) in poses {
        let cell = &lib.assets[cell_id];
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
            .map(|entry| ModelRef { entry, member: None })
            .or_else(|| {
                let alias = catalog.archetype_aliases.get(&placement.name).copied();
                catalog
                    .dictionary_members
                    .get(&placement.name)
                    .or_else(|| alias.and_then(|a| catalog.dictionary_members.get(&a)))
                    .and_then(|list| list.iter().copied().min_by_key(|&(id, _)| rank(id)))
                    .map(|(entry, offset)| ModelRef {
                        entry,
                        member: Some(offset),
                    })
            });
        let Some(id) = model else { continue };
        // Tier order with per-tier vertex reservations so no distance ring can starve another:
        // 0 = SLOD4 (1.5-12 km landmass), 1 = SLOD1 (200-1.6 km near city/terrain),
        // 2 = SLOD3 (850-10 km far towers), 3 = SLOD2 (420-4.5 km mid blocks), 4 = LOD (130-600 m).
        let tier = match placement.lod {
            6 => 0u8,
            2 => 1u8,
            4 => 2u8,
            3 => 3u8,
            _ => 4u8,
        };
        let entry = models.entry(id).or_insert_with(|| (tier, d2, Vec::new()));
        entry.0 = entry.0.min(tier);
        entry.1 = entry.1.min(d2);
        entry.2.push(WorldTransform {
            translation: placement.position,
            rotation: Quat::from_array(placement.rotation).normalize().to_array(),
            scale: placement.scale,
            tint: placement.tint,
        });
    }
    if models.is_empty() {
        return Err("No SLOD models resolved.".into());
    }
    let mut ordered: Vec<(u8, f32, ModelRef, Vec<WorldTransform>)> = models
        .into_iter()
        .map(|(id, (tier, min_d2, copies))| (tier, min_d2, id, copies))
        .collect();
    ordered.sort_by(|a, b| {
        a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)).then_with(|| a.2.cmp(&b.2))
    });

    const HORIZON_MAX_VERTICES: usize = 1_200_000;
    const HORIZON_MAX_INDICES: usize = 4_200_000;
    // Per-tier vertex caps ensure immediate mid-range SLOD1 (260..1600 m) AND far 12 km SLOD3/4 both fit.
    const TIER_VERTEX_CAPS: [usize; 5] = [220_000, 380_000, 220_000, 250_000, 130_000];
    let mut tier_verts = [0usize; 5];
    let mut mesh = WorldMeshBuf {
        positions: Vec::new(),
        normals: Vec::new(),
        uvs: Vec::new(),
        indices: Vec::new(),
        parts: Vec::new(),
        textures: Vec::new(),
        normal_maps: Vec::new(),
        pbr_maps: Vec::new(),
        details: Vec::new(),
    };
    mesh.textures.resize(MAP_COLORS, None);
    mesh.normal_maps.resize(MAP_COLORS, None);
    mesh.pbr_maps.resize(MAP_COLORS, None);
    mesh.details.resize(MAP_COLORS, None);

    let mut materials = WorldMaterials {
        aliases: Some(&catalog.aliases),
        // Distant LOD models share texture atlases that each cover many
        // buildings; below about 256 px an atlas averages out to flat grey.
        base_side: match fidelity {
            settings::Fidelity::Complete => 512,
            settings::Fidelity::High => 256,
            _ => 128,
        },
        terrain_side: 64,
        normal_side: 0,
        pbr_side: 0,
        byte_limit: match fidelity {
            settings::Fidelity::Complete => 192 << 20,
            settings::Fidelity::High => 64 << 20,
            _ => 32 << 20,
        },
        normal_byte_limit: 0,
        pbr_byte_limit: 0,
        material_limit: 1536,
        terrain_blend: None,
        terrain_lookup: None,
        terrain_dpm_blend: false,
        terrain_gpu: false,
        terrain_lookup_side: 64,
        terrain_layers: HashMap::new(),
        terrain_normals: HashMap::new(),
        terrain_images: HashMap::new(),
        normal_cache: HashMap::new(),
        pbr_cache: HashMap::new(),
        predecoded_textures: HashMap::new(),
        detail_limit: 0,
        database: catalog.textures.clone(),
        textures: HashMap::new(),
        shaders: HashMap::new(),
        bytes: 0,
        normal_bytes: 0,
        pbr_bytes: 0,
        extra_bytes: 0,
        sources: HashMap::new(),
        #[cfg(test)]
        chosen: HashMap::new(),
    };

    let mut transforms = vec![WorldTransform::IDENTITY];
    let mut tints = Vec::new();
    let mut draws = Vec::new();
    let mut total_instances = 0usize;
    let mut dict_bufs: HashMap<u32, Arc<Vec<u8>>> = HashMap::new();
    let mut dict_order: VecDeque<u32> = VecDeque::new();
    let mut dict_bytes = 0usize;
    const MAX_DICT_BUF_BYTES: usize = 96 << 20;

    for (tier, _, id, copies) in ordered {
        if total_instances >= 120_000 {
            break;
        }
        let tier_idx = (tier as usize).min(TIER_VERTEX_CAPS.len() - 1);
        let tier_room = TIER_VERTEX_CAPS[tier_idx].saturating_sub(tier_verts[tier_idx]);
        if tier_room < 3 {
            continue;
        }
        let item = &lib.assets[id.entry as usize];
        let available = HORIZON_MAX_VERTICES
            .saturating_sub(mesh.positions.len())
            .min(tier_room);
        let available_indices = HORIZON_MAX_INDICES.saturating_sub(mesh.indices.len());
        if available < 3 || available_indices < 3 {
            continue;
        }
        let cache_key = (id.entry, id.member, MeshReading::Lods);
        let cached = catalog.mesh_cache.lock().unwrap().get(cache_key);
        let lods = if let Some(hit) = cached {
            hit
        } else {
            if item.stored > 64 << 20 || item.size > 64 << 20 {
                continue;
            }
            let data: Arc<Vec<u8>> = if id.member.is_some() {
                if let Some(buf) = dict_bufs.get(&id.entry) {
                    buf.clone()
                } else {
                    let Ok(raw) = decoded_resource(lib, item) else {
                        continue;
                    };
                    let sz = raw.len();
                    let arc = Arc::new(raw);
                    if sz <= MAX_DICT_BUF_BYTES / 2 {
                        while dict_bytes + sz > MAX_DICT_BUF_BYTES
                            && let Some(old_id) = dict_order.pop_front()
                        {
                            if let Some(old) = dict_bufs.remove(&old_id) {
                                dict_bytes = dict_bytes.saturating_sub(old.len());
                            }
                        }
                        dict_bytes += sz;
                        dict_order.push_back(id.entry);
                        dict_bufs.insert(id.entry, arc.clone());
                    }
                    arc
                }
            } else {
                let Ok(raw) = decoded_resource(lib, item) else {
                    continue;
                };
                Arc::new(raw)
            };
            let Some(lods) = decode_lods(&data, item, id.member, MeshReading::Lods) else {
                continue;
            };
            catalog.mesh_cache.lock().unwrap().insert(cache_key, lods.clone());
            lods
        };
        let Some(part) = lods.pick(0, available, available_indices) else {
            continue;
        };
        if mesh.positions.len() + part.positions.len() > HORIZON_MAX_VERTICES
            || mesh.indices.len() + part.indices.len() > HORIZON_MAX_INDICES
            || tier_verts[tier_idx] + part.positions.len() > TIER_VERTEX_CAPS[tier_idx]
        {
            continue;
        }
        tier_verts[tier_idx] += part.positions.len();
        let default_mat = if terrain_path(&item.dir) {
            chomp_render::WORLD_TERRAIN_MATERIAL
        } else {
            chomp_render::WORLD_BUILDING_MATERIAL
        };
        let pieces: Vec<_> = part
            .parts
            .iter()
            .filter_map(|piece| {
                let descriptor = part.materials.get(piece.shader as usize);
                if descriptor.is_some_and(|m| m.is_cable()) {
                    return None;
                }
                let bucket = descriptor.map_or(1, |m| m.render_bucket);
                if bucket & (4 | 64) != 0 {
                    return None;
                }
                let (material, uv) = materials.material(
                    &mut mesh,
                    id,
                    piece.shader,
                    descriptor,
                    None,
                    &item.name,
                    default_mat,
                );
                let surface = if bucket & 8 != 0 {
                    WorldSurface::Cutout
                } else {
                    WorldSurface::Solid
                };
                Some((piece, material, surface, uv))
            })
            .collect();
        if pieces.is_empty() {
            continue;
        }
        let base = mesh.positions.len() as u32;
        mesh.positions.extend_from_slice(&part.positions);
        mesh.normals.extend_from_slice(&part.normals);
        let needs_uv_remap = pieces.iter().any(|(_, _, _, uv_set)| *uv_set != 0);
        if needs_uv_remap {
            let mut uvs = part.uvs.clone();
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
        } else {
            mesh.uvs.extend_from_slice(&part.uvs);
        }
        tints.extend_from_slice(&part.world_tints);
        let vertices = base..mesh.positions.len() as u32;
        let inst_start = transforms.len() as u32;
        let inst_end = inst_start + copies.len() as u32;
        total_instances += copies.len();
        transforms.extend(copies);
        for (piece, material, surface, _) in pieces {
            let index = mesh.indices.len() as u32;
            let offset = piece.start as usize;
            mesh.indices.extend(
                part.indices[offset..offset + piece.count as usize]
                    .iter()
                    .map(|i| i + base),
            );
            mesh.parts.push((index, piece.count, material));
            draws.push(WorldDraw {
                instances: inst_start..inst_end,
                vertices: vertices.clone(),
                visibility: None,
                surface,
            });
        }
    }
    if draws.is_empty() {
        return Err("Horizon produced no drawable geometry.".into());
    }
    Ok(WorldUpload {
        geometry: Arc::new(WorldGeometry {
            positions: mesh.positions,
            indices: mesh.indices,
        }),
        normals: mesh.normals,
        uvs: mesh.uvs,
        parts: mesh.parts,
        textures: mesh.textures,
        normal_maps: mesh.normal_maps,
        pbr_maps: mesh.pbr_maps,
        details: mesh.details,
        terrain_layers: HashMap::new(),
        terrain_normals: HashMap::new(),
        terrain_vertices: Vec::new(),
        instances: WorldInstances {
            transforms,
            tints,
            draws,
            bounds: (center3, HORIZON_RADIUS),
            visibility_bounds: None,
            cast_shadows: false,
            clip_loaded_tiles: true,
        },
    })
}

pub(super) fn read_tile(
    lib: &Library,
    catalog: &WorldCatalog,
    tile: TileKey,
    eye: Vec3,
    progress: &AtomicU8,
) -> Result<(Region, WorldUpload), String> {
    read_tile_detail(lib, catalog, tile, eye.z, eye, TileDetail::Near, progress)
}

pub(super) fn read_tile_detail(
    lib: &Library,
    catalog: &WorldCatalog,
    tile: TileKey,
    height: f32,
    eye: Vec3,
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
        Some(eye),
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

pub(super) fn tile_camera(point: Vec3, heading: Option<View>) -> View {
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

struct GpuiSurfaceTarget(gpui::WgpuSurfaceHandle);

impl chomp_render::SurfaceTarget for GpuiSurfaceTarget {
    fn device(&self) -> chomp_render::wgpu::Device {
        self.0.device().clone()
    }

    fn queue(&self) -> chomp_render::wgpu::Queue {
        self.0.queue().clone()
    }

    fn format(&self) -> chomp_render::wgpu::TextureFormat {
        self.0.format()
    }

    fn size(&self) -> (u32, u32) {
        self.0.size()
    }

    fn acquire_back_view(&self) -> Option<(chomp_render::wgpu::TextureView, (u32, u32))> {
        self.0.back_view_with_size()
    }

    fn is_present_pending(&self) -> bool {
        self.0.is_present_pending()
    }

    fn present(&self) {
        self.0.present();
    }

    fn is_closed(&self) -> bool {
        self.0.is_closed()
    }
}

const MINIMAP_WIDTH: f32 = 248.;
const MINIMAP_HEIGHT: f32 = 160.;
const MINIMAP_SCALE: f32 = 0.85;
const MINIMAP_OVERSCAN: f32 = 1.6;
const MAP_DETAIL_OVERSCAN: f32 = 1.25;
const MAP_TILT_COS: f32 = 0.867_819_2; // 0.52f32.cos(), matching DetailView::axes

pub(super) struct WorldView {
    pub(super) cartographic: bool,
    map_area: Rc<Cell<Bounds<Pixels>>>,
    map_status: Option<SharedString>,
    map_drag: Option<gpui::Point<Pixels>>,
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
    viewer_uses_surface: bool,
    surface: Option<gpui::WgpuSurfaceHandle>,
    surface_view: Option<View>,
    sent_surface_size: Option<(u32, u32)>,
    taa_settle: u8,
    taa_frame: u32,
    fps_ema: f32,
    ms_ema: f32,
    last_surface_frame: Option<Instant>,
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
    selected: Option<SelectedInstance>,
    detail_busy: bool,
    detail_last: Option<(Instant, Vec3, f32, f32)>,
    detail_active: HashMap<Option<TileKey>, HashSet<u16>>,
    detail_unavailable: HashMap<Option<TileKey>, HashSet<u16>>,
    detail_uploads: VecDeque<(Option<TileKey>, TextureChange)>,
    last_upload: Option<Instant>,
    hud_options_open: bool,
}

impl Chomp {
    /// Opens the world with the camera at `at`, a placement's position.
    pub(super) fn open_world_at(&mut self, at: [f32; 3], cx: &mut Context<Self>) {
        self.screen = Screen::World;
        if !self.assets_ready() {
            cx.notify();
            return;
        }
        self.start_world(None, Some(WorldTravel { center: Vec3::from(at), camera: None }), cx);
    }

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
        let surface = previous
            .as_ref()
            .and_then(|w| w.surface.as_ref())
            .filter(|s| !s.is_closed())
            .cloned();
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
                w.hud_options_open,
            )
        });
        let (search, search_caret, search_anchor, search_focus, focus, hud_options_open) = previous
            .unwrap_or_else(|| (String::new(), 0, None, cx.focus_handle(), cx.focus_handle(), false));
        let area = Rc::new(Cell::new((Bounds::default(), 1., [0.1; 3])));
        self.world = Some(WorldView {
            cartographic: false,
            map_area: Rc::new(Cell::new(Bounds::default())),
            map_status: None,
            map_drag: None,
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
            viewer_uses_surface: false,
            surface,
            surface_view: None,
            sent_surface_size: None,
            taa_settle: 0,
            taa_frame: 0,
            fps_ema: 0.0,
            ms_ema: 0.0,
            last_surface_frame: None,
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
            detail_busy: false,
            detail_last: None,
            detail_active: HashMap::new(),
            detail_unavailable: HashMap::new(),
            detail_uploads: VecDeque::new(),
            last_upload: None,
            hud_options_open,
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
                    read_tile(&lib, &catalog, tile, point, &progress)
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
                            w.progress = if tiled.is_some() { 92 } else { 98 };
                            let (mut viewer, uses_surface) = match w.surface.as_ref().filter(|s| !s.is_closed()) {
                                Some(handle) => (Viewer::new_surface(GpuiSurfaceTarget(handle.clone())), true),
                                None => (Viewer::new(), false),
                            };
                            w.viewer_uses_surface = uses_surface;
                            let region = Arc::new(region);
                            if let Some((catalog, key, point)) = tiled {
                                w.view = travel
                                    .and_then(|t| t.camera)
                                    .unwrap_or_else(|| tile_camera(point, None));
                                w.shown = viewer.show_world_tiles();
                                viewer.world_tile(w.shown, key.id(), Some(upload));
                                w.tiled = Some(TiledWorld {
                                    catalog: catalog.clone(),
                                    regions: [(key, (TileDetail::Near, region.clone()))].into(),
                                    loading: HashSet::new(),
                                    uploading: Some((key, None)),
                                    ready_uploads: VecDeque::new(),
                                    opening: opening_tiles(point.truncate()),
                                    empty: HashSet::new(),
                                    next_probe: Instant::now(),
                                    interiors: HashMap::new(),
                                    interior_loading: None,
                                    interior_uploading: None,
                                    interior_empty: HashSet::new(),
                                    nearby_interior: None,
                                    horizon_center: None,
                                    horizon_loading: false,
                                    horizon_ready: false,
                                    read_from: HashMap::new(),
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
                let surface_active = this
                    .read_with(cx, |this, _| {
                        this.world.as_ref().is_some_and(|w| w.surface.is_some())
                    })
                    .unwrap_or(false);
                cx.background_executor()
                    .timer(Duration::from_millis(if surface_active { 16 } else { 8 }))
                    .await;
                if !this
                    .update(cx, |this, cx| this.step_world_embedded(&area, true, cx))
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn prepare_world_surface(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen != Screen::World {
            return;
        }
        let Some(w) = self.world.as_mut() else {
            return;
        };
        if w.cartographic {
            return;
        }
        if w.surface.as_ref().is_none_or(|s| s.is_closed()) {
            w.surface = window.create_wgpu_surface(
                1280,
                720,
                chomp_render::wgpu::TextureFormat::Bgra8Unorm,
            );
        }
        if w.surface.is_some() && w.region.is_some() {
            let area = w.area.clone();
            self.step_world_embedded(&area, false, cx);
            if self.world.as_ref().is_some_and(|w| w.is_animating()) {
                window.request_animation_frame();
            }
        }
    }

    fn step_world_embedded(
        &mut self,
        area: &Rc<Cell<Area>>,
        from_timer: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if from_timer {
            self.update_cartography_detail(area, cx);
        }
        let Some(w) = self.world.as_mut().filter(|w| Rc::ptr_eq(&w.area, area)) else {
            return false;
        };
        if self.screen != Screen::World || w.cartographic {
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
        let surface_size = w.surface.as_ref().map(|s| s.size());
        let (width, height) = if w.viewer_uses_surface {
            let sw_w = (f32::from(b.size.width) * scale).round().max(0.) as u32;
            let sw_h = (f32::from(b.size.height) * scale).round().max(0.) as u32;
            surface_render_size(sw_w, sw_h, self.map_resolution)
        } else {
            viewport_size(
                f32::from(b.size.width) * scale,
                f32::from(b.size.height) * scale,
                now.saturating_duration_since(w.last_motion) < Duration::from_millis(140),
                self.map_resolution,
            )
        };
        let (local_lights, local_light_colors) =
            match (w.tiled.as_ref(), w.view.fly_eye.map(Vec3::from)) {
                (Some(tiled), Some(eye)) => interior_local_lights(tiled, eye),
                _ => ([[0.; 4]; 4], [[0.; 4]; 4]),
            };
        let horizon_tile_mask =
            horizon_tile_mask(w.tiled.as_ref(), w.view.fly_eye.map(Vec3::from));
        if let Some(sf) = viewer.take_surface_frame().filter(|f| f.model == w.shown) {
            let first_frame = w.surface_view.is_none();
            if self.map_aa == 1 && w.viewer_uses_surface && w.sent == Some(sf.view) {
                w.taa_settle = w.taa_settle.saturating_sub(1);
            }
            w.surface_view = Some(sf.view);
            let now_f = Instant::now();
            let frame_dt = w
                .last_surface_frame
                .replace(now_f)
                .map(|prev| (now_f - prev).as_secs_f32())
                .unwrap_or(0.0);
            if frame_dt > 0.0 && frame_dt < 0.25 {
                let inst_fps = 1.0 / frame_dt;
                let inst_ms = frame_dt * 1000.0;
                if w.fps_ema == 0.0 {
                    w.fps_ema = inst_fps;
                    w.ms_ema = inst_ms;
                } else {
                    w.fps_ema = w.fps_ema * 0.92 + inst_fps * 0.08;
                    w.ms_ema = w.ms_ema * 0.92 + inst_ms * 0.08;
                }
            } else if w.fps_ema == 0.0 {
                w.ms_ema = sf.ms;
                if sf.ms > 0.0 {
                    w.fps_ema = (1000.0 / sf.ms).min(240.0);
                }
            }
            if w.tiled
                .as_ref()
                .is_none_or(|tiled| tiled.opening.is_empty())
                && let Some(old) = w.travel_frame.take()
            {
                self.stale.push(old);
            }
            if from_timer && (first_frame || !w.is_animating()) {
                cx.notify();
            }
        }
        let game_weather = w.tiled.as_ref().and_then(|t| super::lighting::weather(&t.catalog.weathers, &self.map_weather_name));
        let mut v = View {
            width,
            height,
            background: bg,
            daylight: self.map_fidelity.daylight(),
            time_of_day: self.map_time_of_day,
            weather: game_weather.map_or(self.map_weather, |g| g.cloud_preset(self.map_hour)),
            water: self.map_water,
            shadows: self.map_shadows,
            gtao: self.map_gtao,
            clouds: self.map_clouds,
            msaa: self.map_aa == 2,
            taa: self.map_aa == 1,
            taa_frame: w.taa_frame,
            far_horizon: w.tiled.as_ref().is_some_and(|t| t.horizon_ready),
            local_lights,
            local_light_colors,
            horizon_tile_mask,
            lighting: game_weather.map(|g| g.lighting(self.map_hour)),
            water_optics: w.tiled.as_ref()
                .zip(self.lib.as_deref())
                .zip(w.view.fly_eye)
                .and_then(|((t, lib), eye)| t.catalog.water.optics(lib, Vec2::new(eye[0], eye[1])))
                .unwrap_or_default(),
            ..w.view
        };
        let surface_resized = w.viewer_uses_surface && w.sent_surface_size != surface_size;
        let base_changed = w
            .sent
            .is_none_or(|prev| View { taa_frame: v.taa_frame, ..prev } != v)
            || surface_resized;
        if self.map_aa == 1 && w.viewer_uses_surface && v.width > 0 && v.height > 0 {
            let in_flight = w.sent.is_some_and(|s| w.surface_view != Some(s));
            if base_changed {
                w.taa_settle = 12;
                w.taa_frame = w.taa_frame.wrapping_add(1);
                v.taa_frame = w.taa_frame;
            } else if w.taa_settle > 0 && !in_flight {
                w.taa_frame = w.taa_frame.wrapping_add(1);
                v.taa_frame = w.taa_frame;
            }
        } else {
            w.taa_settle = 0;
        }
        if w.sent != Some(v) || surface_resized {
            w.sent = Some(v);
            w.sent_surface_size = surface_size;
            if v.width > 0 && v.height > 0 {
                viewer.view(v);
            }
        }
        if let Some(mut f) = viewer.take_frame().filter(|f| f.model == w.shown) {
            for p in f.bgra.chunks_exact_mut(4) {
                p.swap(0, 2); // BGRA -> RGBA for wgpui RenderImage
            }
            if let Some(img) = image::RgbaImage::from_raw(f.width, f.height, f.bgra) {
                if let Some((_, old)) = w.frame.replace((
                    f.view,
                    Arc::new(RenderImage::new(vec![image::Frame::new(img)])),
                )) {
                    self.stale.push(old);
                }
                if w.tiled
                    .as_ref()
                    .is_none_or(|tiled| tiled.opening.is_empty())
                    && let Some(old) = w.travel_frame.take()
                {
                    self.stale.push(old);
                }
                if from_timer {
                    cx.notify();
                }
            }
        }
        if w.error.is_none()
            && let Some(error) = viewer.error()
        {
            w.error = Some(error.into());
            if from_timer {
                cx.notify();
            }
        }
        if let Some(tiled) = w.tiled.as_mut() {
            while let Some((scene, tile)) = viewer.take_uploaded_tile() {
                if scene != w.shown {
                    continue;
                }
                if self.map_aa == 1 && w.viewer_uses_surface {
                    w.taa_settle = 8;
                }
                if tile == HORIZON_TILE_ID {
                    tiled.horizon_ready = true;
                    if from_timer {
                        cx.notify();
                    }
                } else if tile & INTERIOR_TILE_BIT != 0 {
                    if let Some((idx, region)) = tiled.interior_uploading.take()
                        && interior_tile_id(idx) == tile
                        && let Some(active) = tiled.interiors.get_mut(&idx)
                    {
                        active.region = Some(region);
                        if from_timer {
                            cx.notify();
                        }
                    }
                } else if tiled.uploading.as_ref().is_some_and(|(key, _)| key.id() == tile) {
                    let (key, prepared) = tiled.uploading.take().unwrap();
                    if let Some((detail, region)) = prepared {
                        tiled.regions.insert(key, (detail, region));
                        w.detail_active.remove(&Some(key));
                        w.detail_unavailable.remove(&Some(key));
                        if detail == TileDetail::Near {
                            w.detail_last = None;
                        }
                    }
                    if let Some((next_key, next_detail, next_region, next_upload)) =
                        tiled.ready_uploads.pop_front()
                    {
                        viewer.world_tile(w.shown, next_key.id(), Some(next_upload));
                        tiled.uploading =
                            Some((next_key, Some((next_detail, next_region))));
                    }
                }
            }
        }
        if w.has_presented() {
            self.load_world_catalog(cx);
        }
        self.schedule_world_tile(now, cx);
        self.schedule_interiors(cx);
        self.schedule_horizon(cx);
        self.refresh_world_textures(now, cx);
        true
    }

    fn schedule_world_tile(&mut self, now: Instant, cx: &mut Context<Self>) {
        let (Some(w), Some(lib)) = (self.world.as_mut(), self.lib.clone()) else {
            return;
        };
        let Some(tiled) = w.tiled.as_mut() else {
            return;
        };
        if tiled.uploading.is_none()
            && let Some((next_key, next_detail, next_region, next_upload)) =
                tiled.ready_uploads.pop_front()
        {
            let viewer = w.viewer.as_ref().unwrap();
            viewer.world_tile(w.shown, next_key.id(), Some(next_upload));
            tiled.uploading = Some((next_key, Some((next_detail, next_region))));
        }
        if tiled.loading.len() >= MAX_CONCURRENT_TILE_LOADS
            || tiled.ready_uploads.len() >= MAX_CONCURRENT_TILE_LOADS
            || now < tiled.next_probe
        {
            return;
        }
        tiled.next_probe = now + Duration::from_millis(16);
        let Some(eye) = w.view.fly_eye.map(Vec3::from) else {
            return;
        };
        let eye_xy = eye.truncate();
        let eye_tile = TileKey::at(eye_xy);
        let height = w.region.as_ref().map_or(eye.z, |r| r.origin.z);
        let direction = look_back(w.view.yaw, w.view.pitch);
        let distance = if direction.z > 0.15 {
            ((eye.z - height) / direction.z).clamp(0., 80.)
        } else {
            0.
        };
        let focus = (eye - direction * distance).truncate();
        let focal_tile = TileKey::at(focus);
        if let Some((_, region)) = tiled.regions.get(&eye_tile).or_else(|| tiled.regions.get(&focal_tile)) {
            w.region = Some(region.clone());
        }
        let opening = !tiled.opening.is_empty();
        let critical = if !opening {
            coverage_tiles(eye_xy, focus, w.velocity.truncate())
        } else {
            tiled.opening.retain(|key| {
                !tiled.regions.contains_key(key)
                    && !(tiled.empty.contains(&(*key, TileDetail::Far))
                        && tiled.empty.contains(&(*key, TileDetail::Near)))
            });
            w.progress = w
                .progress
                .max(92 + (8 - tiled.opening.len().min(8)) as u8);
            if tiled.opening.is_empty() {
                if let Some(old) = w.travel_frame.take() {
                    self.stale.push(old);
                }
                cx.notify();
            }
            tiled.opening.clone()
        };
        let vel_xy = w.velocity.truncate();
        let mut near = desired_tiles(focus, vel_xy);
        if !near.contains(&eye_tile) {
            near.insert(0, eye_tile);
            near.truncate(RESIDENT_TILES);
        }
        if self.map_fidelity == settings::Fidelity::Complete {
            let half = Vec2::splat(TILE_SIDE * 0.5);
            near.retain(|key| {
                if *key == eye_tile || *key == focal_tile {
                    return true;
                }
                let center = key.center();
                eye_xy.distance_squared(eye_xy.clamp(center - half, center + half))
                    <= (TILE_SIDE * 1.25).powi(2)
            });
        }
        // Prioritize the tile under the camera first, then blend eye distance with forward
        // velocity prediction so fast flight upgrades tiles ahead before the camera enters them.
        let forward_target = eye_xy + (vel_xy * 2.5).clamp_length_max(TILE_SIDE * 1.4);
        near.sort_by(|a, b| {
            let score = |key: TileKey| {
                if key == eye_tile {
                    -1.
                } else {
                    let c = key.center();
                    c.distance_squared(eye_xy) * 0.55 + c.distance_squared(forward_target) * 0.45
                }
            };
            score(*a).total_cmp(&score(*b))
        });
        let far = distant_tiles(focus, -direction.truncate(), &near);
        let wanted =
            |key: &TileKey| near.contains(key) || far.contains(key) || critical.contains(key);
        tiled.empty.retain(|(key, _)| wanted(key));
        let in_flight = |key: &TileKey| {
            tiled.loading.contains(key)
                || tiled.uploading.as_ref().is_some_and(|(k, _)| k == key)
                || tiled.ready_uploads.iter().any(|(k, _, _, _)| k == key)
        };
        let opening_task = opening.then(|| {
            critical.iter().copied().find_map(|key| {
                if tiled.regions.contains_key(&key) || in_flight(&key) {
                    return None;
                }
                [TileDetail::Far, TileDetail::Near]
                    .into_iter()
                    .find(|detail| !tiled.empty.contains(&(key, *detail)))
                    .map(|detail| (key, detail))
            })
        }).flatten();
        let near_task = near.iter().copied().find(|key| {
            !in_flight(key)
                && !tiled.empty.contains(&(*key, TileDetail::Near))
                && tiled
                    .regions
                    .get(key)
                    .is_none_or(|(level, _)| *level == TileDetail::Far)
        });
        let coverage_task = (!opening).then(|| {
            critical.iter().copied().find_map(|key| {
                if tiled.regions.contains_key(&key) || near.contains(&key) || in_flight(&key) {
                    return None;
                }
                [TileDetail::Far, TileDetail::Near]
                    .into_iter()
                    .find(|detail| !tiled.empty.contains(&(key, *detail)))
                    .map(|detail| (key, detail))
            })
        }).flatten();
        let far_task = far.iter().copied().find(|key| {
            !in_flight(key)
                && !tiled.empty.contains(&(*key, TileDetail::Far))
                && !tiled.regions.contains_key(key)
        });
        let viewer = w.viewer.as_ref().unwrap();
        let dirty_far = far.iter().rev().copied().find(|key| {
            !in_flight(key)
                && !tiled.empty.contains(&(*key, TileDetail::Far))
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
        // Tiles read for a camera that has since moved away pick their LOD again.
        let lod_rule = self.map_fidelity != settings::Fidelity::Complete;
        let moved_from = |detail: TileDetail, reach: f32| {
            tiled.regions
                .iter()
                .filter(|(key, (level, _))| {
                    lod_rule
                        && *level == detail
                        && !in_flight(key)
                        && tiled.read_from.get(key).is_some_and(|from| from.distance(eye) > reach)
                })
                .map(|(&key, _)| key)
                .min_by(|a, b| {
                    a.center().distance_squared(eye_xy).total_cmp(&b.center().distance_squared(eye_xy))
                })
        };
        // Always prioritize upgrading nearby tiles directly to HD (`Near`) before streaming distant `Far` tiles.
        let task = opening_task
            .or_else(|| near_task.map(|key| (key, TileDetail::Near)))
            .or(coverage_task)
            .or_else(|| moved_from(TileDetail::Near, LOD_REFRESH_NEAR).map(|key| (key, TileDetail::Near)))
            .or_else(|| far_task.map(|key| (key, TileDetail::Far)))
            .or_else(|| dirty_far.map(|key| (key, TileDetail::Far)))
            .or_else(|| moved_from(TileDetail::Far, LOD_REFRESH_FAR).map(|key| (key, TileDetail::Far)));
        let Some((key, detail)) = task else { return };
        let needs_room = !tiled.regions.contains_key(&key)
            && tiled.regions.len() >= RESIDENT_TILES + DISTANT_TILES;
        let needs_near_slot = near_full
            && detail == TileDetail::Near
            && tiled
                .regions
                .get(&key)
                .is_none_or(|(level, _)| *level != TileDetail::Near);
        if needs_room || needs_near_slot {
            let key_dist = key.center().distance_squared(eye_xy);
            let pick = |allow_wanted: bool, allow_near_set: bool| {
                tiled
                    .regions
                    .iter()
                    .filter(|(old, (quality, _))| {
                        **old != eye_tile
                            && **old != focal_tile
                            && **old != key
                            && !in_flight(old)
                            && (!needs_near_slot || *quality == TileDetail::Near)
                            && (allow_wanted || !wanted(old))
                            && (allow_near_set || !near.contains(old))
                            && (!allow_near_set || old.center().distance_squared(eye_xy) > key_dist)
                    })
                    .map(|(&old, _)| old)
                    .max_by(|a, b| {
                        a.center()
                            .distance_squared(eye_xy)
                            .total_cmp(&b.center().distance_squared(eye_xy))
                    })
            };
            let Some(old) = pick(false, false)
                .or_else(|| pick(true, false))
                .or_else(|| pick(true, true))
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
            w.detail_active.remove(&Some(old));
            w.detail_unavailable.remove(&Some(old));
            viewer.world_tile(w.shown, old.id(), None);
        }
        tiled.loading.insert(key);
        tiled.read_from.insert(key, eye);
        let catalog = tiled.catalog.clone();
        let area = w.area.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    read_tile_detail(&lib, &catalog, key, height, eye, detail, &AtomicU8::new(0))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(w) = this.world.as_mut().filter(|w| Rc::ptr_eq(&w.area, &area)) else {
                    return;
                };
                let Some(tiled) = w.tiled.as_mut() else {
                    return;
                };
                tiled.loading.remove(&key);
                match result {
                    Ok((region, upload)) => {
                        let region = Arc::new(region);
                        if tiled.uploading.is_none() {
                            let viewer = w.viewer.as_ref().unwrap();
                            viewer.world_tile(w.shown, key.id(), Some(upload));
                            tiled.uploading = Some((key, Some((detail, region))));
                        } else {
                            tiled
                                .ready_uploads
                                .push_back((key, detail, region, upload));
                        }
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

    fn schedule_interiors(&mut self, cx: &mut Context<Self>) {
        let (Some(w), Some(lib)) = (self.world.as_mut(), self.lib.clone()) else {
            return;
        };
        let Some(tiled) = w.tiled.as_mut() else {
            return;
        };
        if !tiled.opening.is_empty() {
            return;
        }
        let Some(eye) = w.view.fly_eye.map(Vec3::from) else {
            return;
        };
        if tiled.catalog.interiors.is_empty() {
            return;
        }

        // Track the closest interior for HUD display and on-demand streaming.
        let mut nearby: Vec<(f32, usize)> = tiled
            .catalog
            .interiors
            .iter()
            .enumerate()
            .filter_map(|(i, entry)| {
                let d = entry.distance_to(eye);
                (d <= INTERIOR_HUD_DISTANCE).then_some((d, i))
            })
            .collect();
        nearby.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));

        let next_nearby = nearby.first().map(|&(_, i)| i);
        if tiled.nearby_interior != next_nearby {
            tiled.nearby_interior = next_nearby;
            cx.notify();
        }

        // Evict distant interiors to keep VRAM tight.
        let viewer = w.viewer.as_ref().unwrap();
        let to_evict: Vec<usize> = tiled
            .interiors
            .keys()
            .copied()
            .filter(|&idx| {
                tiled.catalog.interiors[idx].distance_to(eye) > INTERIOR_EVICT_DISTANCE
            })
            .collect();
        for idx in to_evict {
            tiled.interiors.remove(&idx);
            viewer.world_tile(w.shown, interior_tile_id(idx), None);
        }

        // Activate up to MAX_ACTIVE_INTERIORS within load radius.
        for &(dist, idx) in nearby.iter().take(MAX_ACTIVE_INTERIORS) {
            if dist > INTERIOR_LOAD_DISTANCE || tiled.interior_empty.contains(&idx) {
                continue;
            }
            if !tiled.interiors.contains_key(&idx) && tiled.interiors.len() < MAX_ACTIVE_INTERIORS {
                let defaults: HashSet<u32> = tiled.catalog.interiors[idx]
                    .instance
                    .default_entity_sets
                    .iter()
                    .copied()
                    .collect();
                tiled.interiors.insert(idx, ActiveInterior::new(defaults));
            }
        }

        // Trigger portal-culled refresh when camera moves between rooms in a multi-room interior.
        for (&idx, active) in tiled.interiors.iter_mut() {
            if active.rooms.len() > 2 && !active.dirty {
                let entry = &tiled.catalog.interiors[idx];
                let next_room = chomp_vfs::world_map::interior_room_at(
                    &active.rooms,
                    interior_local_eye(entry, eye),
                );
                if next_room != active.current_room {
                    active.current_room = next_room;
                    active.dirty = true;
                }
            }
        }

        if tiled.interior_loading.is_some() || tiled.interior_uploading.is_some() {
            return;
        }
        // Prefer loading the nearest dirty interior first.
        let next_dirty = tiled
            .nearby_interior
            .filter(|idx| tiled.interiors.get(idx).is_some_and(|a| a.dirty))
            .or_else(|| {
                tiled
                    .interiors
                    .iter()
                    .find_map(|(&idx, active)| active.dirty.then_some(idx))
            });
        let Some(idx) = next_dirty else { return };
        let active_sets = tiled.interiors[&idx].active_sets.clone();
        tiled.interiors.get_mut(&idx).unwrap().dirty = false;
        tiled.interior_loading = Some(idx);

        let catalog = tiled.catalog.clone();
        let entry = catalog.interiors[idx].clone();
        let area = w.area.clone();
        let fidelity = self.map_fidelity;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { read_interior(&lib, &catalog, &entry, &active_sets, eye, fidelity) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(w) = this.world.as_mut().filter(|w| Rc::ptr_eq(&w.area, &area)) else {
                    return;
                };
                let Some(tiled) = w.tiled.as_mut() else {
                    return;
                };
                tiled.interior_loading = None;
                match result {
                    Ok(loaded) => {
                        if let Some(active) = tiled.interiors.get_mut(&idx) {
                            active.rooms = loaded.rooms;
                            active.portals = loaded.portals;
                            active.current_room = loaded.current_room;
                            let viewer = w.viewer.as_ref().unwrap();
                            viewer.world_tile(w.shown, interior_tile_id(idx), Some(loaded.upload));
                            tiled.interior_uploading = Some((idx, Arc::new(loaded.region)));
                        }
                    }
                    Err(_) => {
                        if let Some(active) = tiled.interiors.get(&idx) {
                            if active.active_sets.is_empty() && tiled.catalog.interiors[idx].entity_sets.is_empty() {
                                tiled.interior_empty.insert(idx);
                            }
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn schedule_horizon(&mut self, cx: &mut Context<Self>) {
        let (Some(w), Some(lib)) = (self.world.as_mut(), self.lib.clone()) else {
            return;
        };
        let Some(tiled) = w.tiled.as_mut() else {
            return;
        };
        if !tiled.opening.is_empty()
            || tiled.horizon_loading
            || tiled.catalog.slod_cells.is_empty()
            || self.map_fidelity == settings::Fidelity::Low
        {
            return;
        }
        let Some(eye) = w.view.fly_eye.map(Vec3::from) else {
            return;
        };
        let center = eye.truncate();
        if let Some(prev) = tiled.horizon_center
            && prev.distance_squared(center) < HORIZON_REFRESH_DISTANCE * HORIZON_REFRESH_DISTANCE
        {
            return;
        }
        tiled.horizon_loading = true;
        tiled.horizon_center = Some(center);
        let catalog = tiled.catalog.clone();
        let area = w.area.clone();
        let fidelity = self.map_fidelity;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { read_horizon(&lib, &catalog, center, fidelity) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(w) = this.world.as_mut().filter(|w| Rc::ptr_eq(&w.area, &area)) else {
                    return;
                };
                let Some(tiled) = w.tiled.as_mut() else {
                    return;
                };
                tiled.horizon_loading = false;
                match result {
                    Ok(upload) => {
                        let viewer = w.viewer.as_ref().unwrap();
                        viewer.world_tile(w.shown, HORIZON_TILE_ID, Some(upload));
                    }
                    Err(_) => {
                        tiled.horizon_ready = false;
                        let viewer = w.viewer.as_ref().unwrap();
                        viewer.world_tile(w.shown, HORIZON_TILE_ID, None);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Sets the timecycle clock, to the quarter hour.
    fn set_map_hour(&mut self, hour: f32, cx: &mut Context<Self>) {
        let hour = ((hour * 4.).round() / 4.).rem_euclid(24.);
        if self.map_hour != hour {
            self.map_hour = hour;
            cx.notify();
        }
    }

    fn set_map_fidelity(&mut self, value: settings::Fidelity, cx: &mut Context<Self>) {
        if self.map_fidelity == value {
            return;
        }
        if settings::set_fidelity("map_fidelity", value).is_err() {
            return;
        }
        self.map_fidelity = value;
        let travel = self.world.as_ref().and_then(|w| {
            let center = w.world_position()?;
            let camera = w.tiled.as_ref().map(|_| w.view);
            Some(WorldTravel { center, camera })
        });
        if travel.is_some() {
            self.start_world(None, travel, cx);
        } else {
            self.world = None;
            cx.notify();
        }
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
                    let catalog = Arc::new(catalog);
                    this.world_catalog = Some(catalog);
                    this.world_catalog_loading = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn refresh_world_textures(&mut self, now: Instant, cx: &mut Context<Self>) {
        let Some(w) = self.world.as_mut() else { return };
        if !w.detail_uploads.is_empty() {
            if w.last_upload
                .is_none_or(|then| now.duration_since(then) >= Duration::from_millis(16))
                && let Some(viewer) = &w.viewer
            {
                let mut per_tile: HashMap<Option<TileKey>, Vec<TextureChange>> = HashMap::new();
                let count = w.detail_uploads.len().min(6);
                for _ in 0..count {
                    if let Some((tile_key, change)) = w.detail_uploads.pop_front() {
                        per_tile.entry(tile_key).or_default().push(change);
                    }
                }
                for (tile_key, changes) in per_tile {
                    if let Some(tile) = tile_key {
                        if w.tiled
                            .as_ref()
                            .is_some_and(|t| t.regions.contains_key(&tile))
                        {
                            viewer.world_tile_textures(w.shown, tile.id(), changes);
                            if self.map_aa == 1 && w.viewer_uses_surface {
                                w.taa_settle = 8;
                            }
                        }
                    } else {
                        viewer.world_textures(w.shown, changes);
                        if self.map_aa == 1 && w.viewer_uses_surface {
                            w.taa_settle = 8;
                        }
                    }
                }
                w.last_upload = Some(now);
            }
            return;
        }
        let Some(eye) = w.view.fly_eye.map(Vec3::from) else {
            return;
        };
        let yaw = w.view.yaw;
        let pitch = w.view.pitch;
        if w.detail_busy
            || w.frame.is_none()
            || w.detail_last.is_some_and(|(then, prev_eye, prev_yaw, prev_pitch)| {
                now.duration_since(then) < Duration::from_millis(200)
                    || (eye.distance_squared(prev_eye) < 9.
                        && (yaw - prev_yaw).abs() < 0.25
                        && (pitch - prev_pitch).abs() < 0.25)
            })
        {
            return;
        }
        // Collect all loaded Near tiles whose bounding square is within NEAR_DISTANCE of the camera,
        // or the single non-tiled region when viewing a standalone map asset.
        let mut targets: Vec<(Option<TileKey>, Vec3, Arc<RegionTextures>)> = Vec::new();
        if let Some(tiled) = &w.tiled {
            let eye_xy = eye.truncate();
            let half = Vec2::splat(TILE_SIDE * 0.5);
            let reach = NEAR_DISTANCE + 24.;
            for (&key, (detail, region)) in &tiled.regions {
                if *detail != TileDetail::Near {
                    continue;
                }
                let center = key.center();
                let d2 = eye_xy.distance_squared(eye_xy.clamp(center - half, center + half));
                if d2 <= reach * reach {
                    targets.push((Some(key), region.origin, region.textures.clone()));
                }
            }
            // Evict HD texture overrides from far-away Near tiles to keep VRAM bounded.
            let target_keys: HashSet<Option<TileKey>> = targets.iter().map(|(k, _, _)| *k).collect();
            let stale_keys: Vec<Option<TileKey>> = w
                .detail_active
                .keys()
                .copied()
                .filter(|k| !target_keys.contains(k))
                .collect();
            for stale in stale_keys {
                if let Some(old_active) = w.detail_active.remove(&stale)
                    && let (Some(viewer), Some(tile)) = (&w.viewer, stale)
                    && tiled.regions.contains_key(&tile)
                {
                    let reset = old_active.into_iter().map(|id| (id, None)).collect();
                    viewer.world_tile_textures(w.shown, tile.id(), reset);
                }
                w.detail_unavailable.remove(&stale);
            }
            targets.sort_by(|a, b| {
                a.1.truncate()
                    .distance_squared(eye_xy)
                    .total_cmp(&b.1.truncate().distance_squared(eye_xy))
            });
        } else if let Some(region) = &w.region {
            targets.push((None, Vec3::ZERO, region.textures.clone()));
        }
        if targets.is_empty() {
            return;
        }
        w.detail_busy = true;
        w.detail_last = Some((now, eye, yaw, pitch));
        let area = w.area.clone();
        let side = match self.map_fidelity {
            settings::Fidelity::Low => 256,
            settings::Fidelity::Balanced => NEAR_TEXTURE_SIDE,
            settings::Fidelity::High | settings::Fidelity::Complete => 2048,
        };
        let jobs: Vec<_> = targets
            .into_iter()
            .map(|(key, origin, textures)| {
                let active = w.detail_active.get(&key).cloned().unwrap_or_default();
                let unavailable = w.detail_unavailable.get(&key).cloned().unwrap_or_default();
                (key, origin, textures, active, unavailable)
            })
            .collect();
        cx.spawn(async move |this, cx| {
            let results = cx
                .background_executor()
                .spawn(async move {
                    jobs.into_iter()
                        .map(|(key, origin, textures, active, unavailable)| {
                            let update = nearby_textures(&textures, eye - origin, active, unavailable, side);
                            (key, textures, update)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, _| {
                let Some(w) = this.world.as_mut().filter(|w| Rc::ptr_eq(&w.area, &area)) else {
                    return;
                };
                w.detail_busy = false;
                if this.screen != Screen::World
                    || w.view
                        .fly_eye
                        .map(Vec3::from)
                        .is_none_or(|current| current.distance_squared(eye) > 256.)
                {
                    w.detail_last = None;
                    return;
                }
                for (key, original_textures, update) in results {
                    let still_same = match key {
                        Some(tile) => w.tiled.as_ref().is_some_and(|t| {
                            t.regions
                                .get(&tile)
                                .is_some_and(|(_, r)| Arc::ptr_eq(&r.textures, &original_textures))
                        }),
                        None => w
                            .region
                            .as_ref()
                            .is_some_and(|r| Arc::ptr_eq(&r.textures, &original_textures)),
                    };
                    if !still_same {
                        continue;
                    }
                    w.detail_unavailable.insert(key, update.unavailable);
                    w.detail_active.insert(key, update.active);
                    for change in update.changes {
                        w.detail_uploads.push_back((key, change));
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn focus_world_search(&self, window: &mut Window, cx: &mut App) -> bool {
        let Some(w) = self
            .world
            .as_ref()
            .filter(|w| self.world_catalog.is_some() && (w.region.is_some() || w.error.is_some()))
        else {
            return false;
        };
        window.focus(&w.search_focus, cx);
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
                        this.focus_world_search(window, cx);
                        cx.notify();
                    }))
                    .on_key_down(cx.listener(Self::world_search_key))
                    .on_action(cx.listener(|this, _: &Open, window, cx| {
                        cx.stop_propagation();
                        let Some(w) = this.world.as_ref() else { return };
                        if let Some((_, travel)) = this.world_catalog.as_ref().and_then(|catalog| {
                            world_destinations(catalog, &w.search).into_iter().next()
                        }) {
                            window.focus(&w.focus, cx);
                            this.close_cartography(window, cx);
                            this.start_world(None, Some(travel), cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &Escape, window, cx| {
                        cx.stop_propagation();
                        if let Some(w) = &this.world {
                            window.focus(&w.focus, cx);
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
                                window.focus(&focus, cx);
                                this.close_cartography(window, cx);
                                this.start_world(None, Some(travel), cx);
                            }))
                    }),
            )
    }

    pub(super) fn toggle_world_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(w) = self.world.as_ref() else { return };
        if !self.world_fullscreen && (w.cartographic || w.region.is_none()) {
            return;
        }
        self.world_fullscreen = !self.world_fullscreen;
        if window.is_fullscreen() != self.world_fullscreen {
            window.toggle_fullscreen();
        }
        window.focus(&w.focus, cx);
        cx.notify();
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
        w.map_drag = None;
        w.map_status = None;
        w.travel_press = None;
        if let Some(map) = &self.world_cartography
            && w.map_center == Vec2::ZERO
        {
            w.map_center = (map.min + map.max) * 0.5;
        }
        window.focus(&w.focus, cx);
        self.load_cartography(cx);
        cx.notify();
    }

    pub(super) fn close_cartography(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(w) = self.world.as_mut().filter(|w| w.cartographic) else {
            return;
        };
        w.cartographic = false;
        w.drag = None;
        w.map_drag = None;
        window.focus(&w.focus, cx);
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
        let (center, scale, width, height, dpi, tilted, min_shift) = if cartographic {
            let bounds = w.map_area.get();
            if w.map_zoom < 3. || bounds.size.width <= px(1.) || bounds.size.height <= px(1.) {
                return;
            }
            let (_, scale) = map.layout(bounds, w.map_center, w.map_zoom);
            let min_shift = if w.map_drag.is_some() { 64. } else { 12. };
            (
                w.map_center,
                scale,
                f32::from(bounds.size.width) * MAP_DETAIL_OVERSCAN,
                f32::from(bounds.size.height) * MAP_DETAIL_OVERSCAN,
                w.map_dpi.get(),
                w.map_tilt && w.map_zoom >= 6.,
                min_shift,
            )
        } else {
            if w.tiled.as_ref().is_some_and(|t| !t.opening.is_empty()) || !w.has_presented() {
                return;
            }
            let Some(position) = w.world_position() else {
                return;
            };
            (
                position.truncate(),
                MINIMAP_SCALE,
                MINIMAP_WIDTH * MINIMAP_OVERSCAN,
                MINIMAP_HEIGHT * MINIMAP_OVERSCAN,
                w.area.get().1.clamp(1., 2.),
                false,
                28.,
            )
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
                && old.view.center.distance(center) * scale < min_shift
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
                        let map = Arc::new(map);
                        if let Some(w) = this.world.as_mut() {
                            w.map_center = (map.min + map.max) * 0.5;
                        }
                        this.world_cartography = Some(map);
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
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        ui::button(
                            t,
                            "world-interiors-pins",
                            tr("Interiors"),
                            if self.map_show_interiors {
                                Variant::Primary
                            } else {
                                Variant::Secondary
                            },
                        )
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.map_show_interiors = !this.map_show_interiors;
                            cx.notify();
                        })),
                    )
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
                    ),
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
        let interior_pins: Vec<Vec2> = if self.map_show_interiors {
            self.world_catalog
                .as_ref()
                .map(|cat| cat.interiors.iter().map(|i| i.center.truncate()).collect())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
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
                for pin in &interior_pins {
                    let p = point(
                        layout.origin.x + px((pin.x - map.min.x) * scale),
                        layout.origin.y + px((map.max.y - pin.y) * scale),
                    );
                    if bounds.contains(&p) {
                        window.paint_quad(gpui::fill(
                            Bounds {
                                origin: p - point(px(3.), px(3.)),
                                size: gpui::size(px(6.), px(6.)),
                            },
                            marker,
                        ));
                    }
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
                    paint_map_marker(window, p, forward, marker, marker_edge, 1.0);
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
                        cx.listener(|this, e: &gpui::MouseDownEvent, window, cx| {
                            if let Some(w) = this.world.as_mut() {
                                window.focus(&w.focus, cx);
                                w.map_drag = Some(e.position);
                                cx.stop_propagation();
                            }
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                        let (Some(w), Some(map)) = (this.world.as_mut(), &this.world_cartography)
                        else {
                            return;
                        };
                        let Some(last) = w.map_drag else {
                            return;
                        };
                        if e.pressed_button != Some(gpui::MouseButton::Left) {
                            w.map_drag = None;
                            return;
                        }
                        let delta = Vec2::new(
                            f32::from(e.position.x - last.x),
                            f32::from(e.position.y - last.y),
                        );
                        let (_, scale) = map.layout(w.map_area.get(), w.map_center, w.map_zoom);
                        let tilted = w.map_tilt && w.map_zoom >= 6.;
                        w.map_center = (w.map_center + map_pan_delta(delta, scale, tilted))
                            .clamp(map.min, map.max);
                        w.map_drag = Some(e.position);
                        cx.notify();
                    }))
                    .on_mouse_up(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _: &gpui::MouseUpEvent, _, _| {
                            if let Some(w) = this.world.as_mut() {
                                w.map_drag = None;
                            }
                        }),
                    )
                    .on_mouse_up_out(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _: &gpui::MouseUpEvent, _, _| {
                            if let Some(w) = this.world.as_mut() {
                                w.map_drag = None;
                            }
                        }),
                    )
                    .on_scroll_wheel(cx.listener(|this, e: &gpui::ScrollWheelEvent, _, cx| {
                        let (Some(w), Some(map)) = (this.world.as_mut(), &this.world_cartography)
                        else {
                            return;
                        };
                        let area = w.map_area.get();
                        let old_tilted = w.map_tilt && w.map_zoom >= 6.;
                        let before = map_screen_to_world(
                            map,
                            area,
                            w.map_center,
                            w.map_zoom,
                            old_tilted,
                            e.position,
                        );
                        w.map_zoom = (w.map_zoom
                            * (f32::from(e.delta.pixel_delta(px(22.)).y) * 0.004)
                                .clamp(-1., 1.)
                                .exp())
                        .clamp(1., 64.);
                        let new_tilted = w.map_tilt && w.map_zoom >= 6.;
                        let after = map_screen_to_world(
                            map,
                            area,
                            w.map_center,
                            w.map_zoom,
                            new_tilted,
                            e.position,
                        );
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
                            if w.map_drag.is_some()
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
                            if let Some(w) = this.world.as_mut() {
                                w.cartographic = false;
                                w.drag = None;
                                w.map_drag = None;
                                window.focus(&w.focus, cx);
                            }
                            this.start_world(None, Some(WorldTravel { center, camera: None }), cx);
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
                    let layout = map.layout_at_scale(bounds, position.truncate(), MINIMAP_SCALE);
                    let _ =
                        window.paint_image(layout, Corners::default(), map.image.clone(), 0, false);
                    if let Some(detail) = &detail
                        && let Some(rect) =
                            detail_layout(detail, bounds, position.truncate(), MINIMAP_SCALE)
                    {
                        let _ = window.paint_image(
                            rect,
                            Corners::default(),
                            detail.image.clone(),
                            0,
                            false,
                        );
                    }
                    paint_map_marker(window, center, forward, marker, marker_edge, 0.85);
                },
            )
            .size_full()
        });
        div()
            .absolute()
            .bottom(px(14.))
            .left(px(14.))
            .w(px(MINIMAP_WIDTH))
            .rounded(px(6.))
            .border_1()
            .border_color(t.border_strong)
            .bg(t.bg_surface)
            .overflow_hidden()
            .child(
                div()
                    .id("world-hud-map")
                    .occlude()
                    .h(px(MINIMAP_HEIGHT))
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
    fn world_hud_options(&self, w: &WorldView, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let nearby = w.tiled.as_ref().and_then(|tiled| {
            let idx = tiled.nearby_interior?;
            let entry = tiled.catalog.interiors.get(idx)?;
            let active = tiled.interiors.get(&idx);
            let dist = w
                .view
                .fly_eye
                .map(|eye| entry.distance_to(Vec3::from(eye)))
                .unwrap_or(0.);
            Some((idx, entry, active, dist))
        });
        let interior_label = |entry: &CatalogInterior| -> String {
            interior_label(self.lib.as_deref(), entry)
        };

        if !w.hud_options_open {
            return div()
                .id("world-hud-options-toggle")
                .occlude()
                .absolute()
                .top(px(14.))
                .right(px(14.))
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(10.))
                .py(px(6.))
                .rounded(px(6.))
                .border_1()
                .border_color(t.border_strong)
                .bg(t.bg_surface.opacity(0.9))
                .cursor_pointer()
                .hover(|el| el.bg(t.bg_raised))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(w) = this.world.as_mut() {
                        w.hud_options_open = true;
                        cx.notify();
                    }
                }))
                .child(ui::icon("icons/layers.svg", 14., t.text_muted))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(t.text)
                        .child(self.map_fidelity.label()),
                )
                .children(nearby.as_ref().map(|(_, _, _, _)| {
                    div()
                        .w(px(6.))
                        .h(px(6.))
                        .rounded(px(3.))
                        .bg(t.accent)
                }))
                .child(ui::icon("icons/chevron-down.svg", 12., t.text_muted));
        }

        let fidelity_row = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(t.text_muted)
                    .child(tr("Detail level")),
            )
            .child(
                div()
                    .flex()
                    .gap(px(2.))
                    .p(px(2.))
                    .rounded(px(4.))
                    .bg(t.bg_app)
                    .children(settings::Fidelity::MAP.into_iter().enumerate().map(|(i, level)| {
                        let active = level == self.map_fidelity;
                        div()
                            .id(("hud-fidelity", i))
                            .flex_1()
                            .py(px(4.))
                            .px(px(6.))
                            .rounded(px(3.))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.))
                            .bg(if active { t.accent } else { gpui::transparent_black() })
                            .text_color(if active { t.text_on_light } else { t.text_muted })
                            .hover(|el| if active { el } else { el.bg(t.bg_raised).text_color(t.text) })
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.set_map_fidelity(level, cx);
                            }))
                            .child(level.label())
                    })),
            );

        let time_presets = [
            (0u8, tr("Noon")),
            (1u8, tr("Morning")),
            (2u8, tr("Golden")),
            (3u8, tr("Dusk")),
        ];
        let preset_time_row = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pt(px(8.))
            .border_t_1()
            .border_color(t.border)
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(t.text_muted)
                    .child(tr("Time of day")),
            )
            .child(
                div()
                    .flex()
                    .gap(px(2.))
                    .p(px(2.))
                    .rounded(px(4.))
                    .bg(t.bg_app)
                    .children(time_presets.into_iter().map(|(tod, label)| {
                        let active = tod == self.map_time_of_day;
                        div()
                            .id(("hud-tod", tod as usize))
                            .flex_1()
                            .py(px(4.))
                            .px(px(4.))
                            .rounded(px(3.))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.))
                            .bg(if active { t.accent } else { gpui::transparent_black() })
                            .text_color(if active { t.text_on_light } else { t.text_muted })
                            .hover(|el| if active { el } else { el.bg(t.bg_raised).text_color(t.text) })
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if this.map_time_of_day != tod {
                                    this.map_time_of_day = tod;
                                    if let Some(w) = this.world.as_mut() {
                                        w.view.time_of_day = tod;
                                    }
                                    cx.notify();
                                }
                            }))
                            .child(label)
                    })),
            );

        let weather_presets = [
            (0u8, tr("Clear sky")),
            (1u8, tr("Cloudy")),
            (2u8, tr("Overcast")),
        ];
        let preset_weather_row = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pt(px(8.))
            .border_t_1()
            .border_color(t.border)
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(t.text_muted)
                    .child(tr("Weather")),
            )
            .child(
                div()
                    .flex()
                    .gap(px(2.))
                    .p(px(2.))
                    .rounded(px(4.))
                    .bg(t.bg_app)
                    .children(weather_presets.into_iter().map(|(weather, label)| {
                        let active = weather == self.map_weather;
                        div()
                            .id(("hud-weather", weather as usize))
                            .flex_1()
                            .py(px(4.))
                            .px(px(4.))
                            .rounded(px(3.))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.))
                            .bg(if active { t.accent } else { gpui::transparent_black() })
                            .text_color(if active { t.text_on_light } else { t.text_muted })
                            .hover(|el| if active { el } else { el.bg(t.bg_raised).text_color(t.text) })
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if this.map_weather != weather {
                                    this.map_weather = weather;
                                    if let Some(w) = this.world.as_mut() {
                                        w.view.weather = weather;
                                    }
                                    cx.notify();
                                }
                            }))
                            .child(label)
                    })),
            );

        // With the game's timecycles: any clock hour, and every weather the
        // game defines.
        let game_catalog = self
            .world
            .as_ref()
            .and_then(|w| w.tiled.as_ref())
            .map(|t| t.catalog.clone())
            .filter(|c| !c.weathers.is_empty());
        let section = |title: SharedString| {
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .pt(px(8.))
                .border_t_1()
                .border_color(t.border)
                .child(div().text_size(px(11.)).text_color(t.text_muted).child(title))
        };
        let chip = |id: (&'static str, usize), active: bool, label: SharedString| {
            div()
                .id(id)
                .py(px(4.))
                .px(px(6.))
                .rounded(px(3.))
                .cursor_pointer()
                .text_size(px(11.))
                .bg(if active { t.accent } else { gpui::transparent_black() })
                .text_color(if active { t.text_on_light } else { t.text_muted })
                .hover(move |el| if active { el } else { el.bg(t.bg_raised).text_color(t.text) })
                .child(label)
        };
        let (time_row, weather_row) = match &game_catalog {
            None => (preset_time_row, preset_weather_row),
            Some(catalog) => {
                let hour = self.map_hour;
                let clock: SharedString = format!("{:02}:{:02}", hour as u32, ((hour.fract() * 60.).round() as u32).min(59)).into();
                let bar = self.map_hour_bar.clone();
                let hour_at = std::rc::Rc::new(move |x: Pixels| {
                    let b = bar.get();
                    let w = f32::from(b.size.width);
                    (w > 0.).then(|| (f32::from(x - b.origin.x) / w).clamp(0., 1.) * 24.)
                });
                let hour_at_drag = hour_at.clone();
                let slider = div()
                    .id("hud-hour")
                    .relative()
                    .flex_1()
                    .h(px(8.))
                    .rounded(px(4.))
                    .bg(t.bg_raised)
                    .cursor_pointer()
                    .child(div().absolute().left_0().top_0().h_full().rounded(px(4.)).bg(t.accent).w(relative(hour / 24.)))
                    .child({
                        let bar = self.map_hour_bar.clone();
                        canvas(move |b, _, _| bar.set(b), |_, _, _, _| ()).absolute().size_full()
                    })
                    .on_mouse_down(gpui::MouseButton::Left, cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                        if let Some(h) = hour_at(e.position.x) {
                            this.set_map_hour(h, cx);
                        }
                    }))
                    .on_mouse_move(cx.listener(move |this, e: &gpui::MouseMoveEvent, _, cx| {
                        if e.pressed_button == Some(gpui::MouseButton::Left)
                            && let Some(h) = hour_at_drag(e.position.x)
                        {
                            this.set_map_hour(h, cx);
                        }
                    }));
                let presets = [(tr("Morning"), 9.), (tr("Noon"), 13.), (tr("Golden"), 19.), (tr("Dusk"), 20.), (tr("Night"), 0.)];
                let time = section(tr("Time of day").into())
                    .child(div().flex().items_center().gap(px(10.)).child(slider).child(ui::mono(t, clock).text_size(px(11.)).text_color(t.text)))
                    .child(div().flex().flex_wrap().gap(px(2.)).children(presets.into_iter().enumerate().map(|(i, (label, at))| {
                        chip(("hud-hour-preset", i), hour == at, label.into())
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_map_hour(at, cx)))
                    })));
                let weather = section(tr("Weather").into()).child(div().flex().flex_wrap().gap(px(2.)).children(
                    catalog.weathers.iter().enumerate().map(|(i, w)| {
                        let name = w.name.clone();
                        chip(("hud-game-weather", i), w.name.eq_ignore_ascii_case(&self.map_weather_name), w.label().into())
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.map_weather_name = name.clone();
                                cx.notify();
                            }))
                    }),
                ));
                (time, weather)
            }
        };

        let water_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .pt(px(8.))
            .border_t_1()
            .border_color(t.border)
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(t.text_muted)
                    .child(tr("Water")),
            )
            .child(
                div()
                    .flex()
                    .gap(px(2.))
                    .p(px(2.))
                    .rounded(px(4.))
                    .bg(t.bg_app)
                    .children([(true, tr("On")), (false, tr("Off"))].into_iter().enumerate().map(|(i, (enabled, label))| {
                        let active = enabled == self.map_water;
                        div()
                            .id(("hud-water", i))
                            .py(px(3.))
                            .px(px(10.))
                            .rounded(px(3.))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.))
                            .bg(if active { t.accent } else { gpui::transparent_black() })
                            .text_color(if active { t.text_on_light } else { t.text_muted })
                            .hover(|el| if active { el } else { el.bg(t.bg_raised).text_color(t.text) })
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if this.map_water != enabled {
                                    this.map_water = enabled;
                                    let _ = settings::set_bool_opt("map_water", enabled);
                                    if let Some(w) = this.world.as_mut() {
                                        w.view.water = enabled;
                                    }
                                    cx.notify();
                                }
                            }))
                            .child(label)
                    })),
            );

        let active_res = w
            .sent
            .as_ref()
            .or(w.surface_view.as_ref())
            .filter(|v| v.width > 0 && v.height > 0)
            .map(|v| format!("{}×{}", v.width, v.height));

        let graphics_section = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pt(px(8.))
            .border_t_1()
            .border_color(t.border)
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(t.text)
                    .child(tr("Graphics")),
            )
            // Resolution scaling mode
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(t.text_muted)
                                    .child(tr("Resolution")),
                            )
                            .children(active_res.map(|res| {
                                ui::mono(t, res)
                                    .text_size(px(11.))
                                    .text_color(t.text_muted)
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(2.))
                            .p(px(2.))
                            .rounded(px(4.))
                            .bg(t.bg_app)
                            .children(
                                [
                                    (0u8, tr("Native")),
                                    (1u8, tr("720p")),
                                    (2u8, tr("1080p")),
                                    (3u8, tr("1440p")),
                                    (4u8, tr("4K")),
                                ]
                                .into_iter()
                                .map(|(mode, label)| {
                                    let active = mode == self.map_resolution;
                                    div()
                                        .id(("hud-res", mode as usize))
                                        .flex_1()
                                        .py(px(3.))
                                        .px(px(6.))
                                        .rounded(px(3.))
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(11.))
                                        .bg(if active { t.accent } else { gpui::transparent_black() })
                                        .text_color(if active { t.text_on_light } else { t.text_muted })
                                        .hover(|el| if active { el } else { el.bg(t.bg_raised).text_color(t.text) })
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            if this.map_resolution != mode {
                                                this.map_resolution = mode;
                                                let _ = settings::set_u8_opt("map_resolution", mode);
                                                cx.notify();
                                            }
                                        }))
                                        .child(label)
                                }),
                            ),
                    ),
            )
            // Anti-aliasing mode
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(t.text_muted)
                            .child(tr("Anti-aliasing")),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(2.))
                            .p(px(2.))
                            .rounded(px(4.))
                            .bg(t.bg_app)
                            .children(
                                [(0u8, tr("Off")), (1u8, tr("TAA")), (2u8, tr("MSAA 4x"))]
                                    .into_iter()
                                    .map(|(mode, label)| {
                                        let active = mode == self.map_aa;
                                        div()
                                            .id(("hud-aa", mode as usize))
                                            .py(px(3.))
                                            .px(px(8.))
                                            .rounded(px(3.))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(11.))
                                            .bg(if active { t.accent } else { gpui::transparent_black() })
                                            .text_color(if active { t.text_on_light } else { t.text_muted })
                                            .hover(|el| if active { el } else { el.bg(t.bg_raised).text_color(t.text) })
                                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                if this.map_aa != mode {
                                                    this.map_aa = mode;
                                                    let _ = settings::set_u8_opt("map_aa", mode);
                                                    if let Some(w) = this.world.as_mut() {
                                                        w.view.msaa = mode == 2;
                                                        w.view.taa = mode == 1;
                                                        w.taa_settle = if mode == 1 && w.viewer_uses_surface { 8 } else { 0 };
                                                    }
                                                    cx.notify();
                                                }
                                            }))
                                            .child(label)
                                    }),
                            ),
                    ),
            )
            // Shadow quality
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(t.text_muted)
                            .child(tr("Shadows")),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(2.))
                            .p(px(2.))
                            .rounded(px(4.))
                            .bg(t.bg_app)
                            .children(
                                [
                                    (0u8, tr("Off")),
                                    (1u8, tr("Medium")),
                                    (2u8, tr("High")),
                                ]
                                .into_iter()
                                .map(|(level, label)| {
                                    let active = level == self.map_shadows;
                                    div()
                                        .id(("hud-shadows", level as usize))
                                        .py(px(3.))
                                        .px(px(7.))
                                        .rounded(px(3.))
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(11.))
                                        .bg(if active { t.accent } else { gpui::transparent_black() })
                                        .text_color(if active { t.text_on_light } else { t.text_muted })
                                        .hover(|el| if active { el } else { el.bg(t.bg_raised).text_color(t.text) })
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            if this.map_shadows != level {
                                                this.map_shadows = level;
                                                let _ = settings::set_u8_opt("map_shadows", level);
                                                if let Some(w) = this.world.as_mut() {
                                                    w.view.shadows = level;
                                                }
                                                cx.notify();
                                            }
                                        }))
                                        .child(label)
                                }),
                            ),
                    ),
            )
            // Ambient occlusion (GTAO)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(t.text_muted)
                            .child(tr("Ambient occlusion")),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(2.))
                            .p(px(2.))
                            .rounded(px(4.))
                            .bg(t.bg_app)
                            .children(
                                [(true, tr("On")), (false, tr("Off"))]
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, (enabled, label))| {
                                        let active = enabled == self.map_gtao;
                                        div()
                                            .id(("hud-gtao", i))
                                            .py(px(3.))
                                            .px(px(9.))
                                            .rounded(px(3.))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(11.))
                                            .bg(if active { t.accent } else { gpui::transparent_black() })
                                            .text_color(if active { t.text_on_light } else { t.text_muted })
                                            .hover(|el| if active { el } else { el.bg(t.bg_raised).text_color(t.text) })
                                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                if this.map_gtao != enabled {
                                                    this.map_gtao = enabled;
                                                    let _ = settings::set_bool_opt("map_gtao", enabled);
                                                    if let Some(w) = this.world.as_mut() {
                                                        w.view.gtao = enabled;
                                                    }
                                                    cx.notify();
                                                }
                                            }))
                                            .child(label)
                                    }),
                            ),
                    ),
            )
            // Volumetric clouds
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(t.text_muted)
                            .child(tr("Clouds")),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(2.))
                            .p(px(2.))
                            .rounded(px(4.))
                            .bg(t.bg_app)
                            .children(
                                [(true, tr("On")), (false, tr("Off"))]
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, (enabled, label))| {
                                        let active = enabled == self.map_clouds;
                                        div()
                                            .id(("hud-clouds", i))
                                            .py(px(3.))
                                            .px(px(9.))
                                            .rounded(px(3.))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(11.))
                                            .bg(if active { t.accent } else { gpui::transparent_black() })
                                            .text_color(if active { t.text_on_light } else { t.text_muted })
                                            .hover(|el| if active { el } else { el.bg(t.bg_raised).text_color(t.text) })
                                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                if this.map_clouds != enabled {
                                                    this.map_clouds = enabled;
                                                    let _ = settings::set_bool_opt("map_clouds", enabled);
                                                    if let Some(w) = this.world.as_mut() {
                                                        w.view.clouds = enabled;
                                                    }
                                                    cx.notify();
                                                }
                                            }))
                                            .child(label)
                                    }),
                            ),
                    ),
            )
            // VSync (applied immediately in native window; next restart in main wgpui window)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(t.text_muted)
                            .child(tr("VSync")),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(2.))
                            .p(px(2.))
                            .rounded(px(4.))
                            .bg(t.bg_app)
                            .children(
                                [(true, tr("On")), (false, tr("Off"))]
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, (enabled, label))| {
                                        let active = enabled == self.map_vsync;
                                        div()
                                            .id(("hud-vsync", i))
                                            .py(px(3.))
                                            .px(px(9.))
                                            .rounded(px(3.))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(11.))
                                            .bg(if active { t.accent } else { gpui::transparent_black() })
                                            .text_color(if active { t.text_on_light } else { t.text_muted })
                                            .hover(|el| if active { el } else { el.bg(t.bg_raised).text_color(t.text) })
                                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                if this.map_vsync != enabled {
                                                    this.map_vsync = enabled;
                                                    let _ = settings::set_bool_opt("map_vsync", enabled);
                                                    cx.notify();
                                                }
                                            }))
                                            .child(label)
                                    }),
                            ),
                    ),
            );

        let interior_section = if let Some((idx, entry, active, dist)) = nearby {
            let status_badge = if dist <= 0.5 {
                tr("Inside").to_string()
            } else {
                format!("{dist:.0} m")
            };
            let active_sets = active.map(|a| &a.active_sets);
            let defaults: Vec<u32> = entry.instance.default_entity_sets.clone();
            let all_sets: Vec<u32> = entry.entity_sets.iter().map(|s| s.name).collect();
            let loading_this = w
                .tiled
                .as_ref()
                .is_some_and(|tiled| tiled.interior_loading == Some(idx));

            let mut sec = div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .pt(px(8.))
                .border_t_1()
                .border_color(t.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(t.text_muted)
                                .child(tr("Interior")),
                        )
                        .child(
                            ui::mono(
                                t,
                                if loading_this {
                                    tr("Loading…").to_string()
                                } else {
                                    status_badge
                                },
                            )
                            .text_size(px(11.))
                            .text_color(t.accent),
                        ),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(t.text)
                        .truncate()
                        .child(interior_label(entry)),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(t.text_faint)
                        .child(trf("{} base entities", &[&entry.base_entity_count])),
                );

            if entry.entity_sets.is_empty() {
                sec = sec.child(
                    div()
                        .text_size(px(11.))
                        .text_color(t.text_muted)
                        .child(tr("No optional entity sets in this interior.")),
                );
            } else {
                let quick_btn = |id: &'static str, label: &'static str| {
                    div()
                        .id(id)
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(3.))
                        .bg(t.bg_raised)
                        .hover(|el| el.bg(t.icon_disc))
                        .cursor_pointer()
                        .text_size(px(11.))
                        .text_color(t.text_muted)
                        .child(label)
                };
                sec = sec
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .mt(px(2.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(t.text_muted)
                                    .child(tr("Entity sets")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(4.))
                                    .child(quick_btn("hud-es-defaults", tr("Defaults")).on_click(
                                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            if let Some(tiled) = this.world.as_mut().and_then(|w| w.tiled.as_mut()) {
                                                let slot = tiled.interiors.entry(idx).or_insert_with(|| ActiveInterior::new(HashSet::new()));
                                                slot.active_sets = defaults.iter().copied().collect();
                                                slot.dirty = true;
                                                tiled.interior_empty.remove(&idx);
                                                cx.notify();
                                            }
                                        }),
                                    ))
                                    .child(quick_btn("hud-es-all", tr("All")).on_click(
                                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            if let Some(tiled) = this.world.as_mut().and_then(|w| w.tiled.as_mut()) {
                                                let slot = tiled.interiors.entry(idx).or_insert_with(|| ActiveInterior::new(HashSet::new()));
                                                slot.active_sets = all_sets.iter().copied().collect();
                                                slot.dirty = true;
                                                tiled.interior_empty.remove(&idx);
                                                cx.notify();
                                            }
                                        }),
                                    ))
                                    .child(quick_btn("hud-es-none", tr("Clear")).on_click(
                                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            if let Some(tiled) = this.world.as_mut().and_then(|w| w.tiled.as_mut()) {
                                                let slot = tiled.interiors.entry(idx).or_insert_with(|| ActiveInterior::new(HashSet::new()));
                                                slot.active_sets.clear();
                                                slot.dirty = true;
                                                tiled.interior_empty.remove(&idx);
                                                cx.notify();
                                            }
                                        }),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .id("world-hud-entity-sets")
                            .max_h(px(210.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .children(entry.entity_sets.iter().enumerate().map(|(si, set)| {
                                let set_hash = set.name;
                                let enabled = active_sets.is_some_and(|s| s.contains(&set_hash));
                                let is_default = entry.instance.default_entity_sets.contains(&set_hash);
                                let name_str = if is_default {
                                    format!("0x{set_hash:08x} · {}", tr("default"))
                                } else {
                                    format!("0x{set_hash:08x}")
                                };
                                div()
                                    .id(("hud-es-row", si))
                                    .flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .px(px(6.))
                                    .py(px(4.))
                                    .rounded(px(4.))
                                    .cursor_pointer()
                                    .bg(if enabled { t.bg_raised } else { gpui::transparent_black() })
                                    .hover(|el| el.bg(t.bg_raised))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        if let Some(tiled) = this.world.as_mut().and_then(|w| w.tiled.as_mut()) {
                                            let slot = tiled.interiors.entry(idx).or_insert_with(|| {
                                                ActiveInterior::new(
                                                    tiled.catalog.interiors[idx]
                                                        .instance
                                                        .default_entity_sets
                                                        .iter()
                                                        .copied()
                                                        .collect(),
                                                )
                                            });
                                            if !slot.active_sets.remove(&set_hash) {
                                                slot.active_sets.insert(set_hash);
                                            }
                                            slot.dirty = true;
                                            tiled.interior_empty.remove(&idx);
                                            cx.notify();
                                        }
                                    }))
                                    .child(
                                        div()
                                            .w(px(14.))
                                            .h(px(14.))
                                            .rounded(px(3.))
                                            .border_1()
                                            .border_color(if enabled { t.accent } else { t.border_strong })
                                            .bg(if enabled { t.accent } else { gpui::transparent_black() })
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .children(enabled.then(|| ui::icon("icons/check.svg", 10., t.text_on_light))),
                                    )
                                    .child(
                                        ui::mono(t, name_str)
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(11.))
                                            .text_color(if enabled { t.text } else { t.text_muted }),
                                    )
                                    .child(
                                        ui::mono(t, format!("{}", set.entity_count))
                                            .text_size(px(11.))
                                            .text_color(t.text_faint),
                                    )
                            })),
                    );
            }
            sec
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .pt(px(8.))
                .border_t_1()
                .border_color(t.border)
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(t.text_muted)
                        .child(tr("Entity sets")),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(t.text_faint)
                        .child(tr("Approach or enter an interior to inspect entity sets.")),
                )
        };

        div()
            .id("world-hud-options-panel")
            .occlude()
            .absolute()
            .top(px(14.))
            .right(px(14.))
            .w(px(284.))
            .rounded(px(6.))
            .border_1()
            .border_color(t.border_strong)
            .bg(t.bg_surface.opacity(0.95))
            .p(px(10.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(ui::icon("icons/layers.svg", 14., t.accent))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(t.text)
                                    .child(tr("Map options")),
                            ),
                    )
                    .child(
                        div()
                            .id("world-hud-options-close")
                            .p(px(3.))
                            .rounded(px(3.))
                            .cursor_pointer()
                            .hover(|el| el.bg(t.bg_raised))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                if let Some(w) = this.world.as_mut() {
                                    w.hud_options_open = false;
                                    cx.notify();
                                }
                            }))
                            .child(ui::icon("icons/win-close.svg", 11., t.text_muted)),
                    ),
            )
            .child(fidelity_row)
            .child(time_row)
            .child(weather_row)
            .child(water_row)
            .child(graphics_section)
            .child(interior_section)
    }

    pub(super) fn dismiss_world_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(world) = self.world.as_mut() else { return false };
        if world.selected.take().is_none() {
            return false;
        }
        if let Some(viewer) = &world.viewer {
            viewer.lines(world.shown, Arc::new(Vec::new()));
        }
        cx.notify();
        true
    }

    fn world_selection_panel(&self, world: &WorldView, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let selection = world.selected.as_ref()?;
        let id = selection.asset;
        let asset = self.assets().get(id as usize)?;
        let [x, y, z] = selection.position.to_array();
        let bounds = world.area.get().0;
        let [left, top, width, height] = selection::panel_rect(selection.anchor, bounds.size);
        Some(div().id("world-selection-panel").occlude().absolute()
            .left(px(left)).top(px(top)).w(px(width)).max_h(px(height))
            .overflow_y_scroll().flex().flex_col().gap(px(8.)).p(px(12.))
            .border_1().border_color(t.border_strong).rounded(px(3.))
            .bg(t.bg_surface.opacity(0.96))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
            .child(div().flex().items_center().gap(px(8.))
                .child(ui::display(t, asset.name.clone(), 15.).flex_1().min_w_0().truncate())
                .child(ui::button(t, "close-world-selection", tr("Close"), Variant::Ghost)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.dismiss_world_selection(cx);
                        if let Some(world) = &this.world { window.focus(&world.focus, cx); }
                    }))))
            .child(div().flex().items_center().gap(px(8.))
                .child(ui::kind_tag(t, asset.kind))
                .child(div().text_size(px(11.)).text_color(t.text_muted)
                    .child(trf("Placement LOD {}", &[&selection.lod]))))
            .child(ui::mono(t, trf("Model archive: {}", &[&asset.dir])).text_size(px(11.)).text_color(t.text_muted).truncate())
            .children(self.assets().get(selection.placement_asset as usize).map(|source| {
                div().flex().flex_col().gap(px(2.))
                    .child(div().text_size(px(11.)).text_color(t.text_muted).child(tr("Placement source")))
                    .child(ui::mono(t, source.name.clone()).text_size(px(12.)).truncate())
                    .child(ui::mono(t, source.dir.clone()).text_size(px(11.)).text_color(t.text_muted).truncate())
            }))
            .child(ui::mono(t, format!("X {x:.1}  Y {y:.1}  Z {z:.1}")).text_size(px(12.)))
            .child(ui::button(t, "world-selection-open", tr("Open in search"), Variant::Secondary)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.screen = Screen::Browser;
                    this.came_from_world = true;
                    this.reveal(id, cx);
                    window.focus(&this.list_focus, cx);
                })))
            .into_any_element())
    }

    pub(super) fn world_screen(
        &self,
        t: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.assets_ready() && self.world.is_none() {
            return empty(
                t,
                "icons/map.svg",
                tr("World map"),
                tr("Choose a game folder to view a map."),
            )
            .into_any_element();
        }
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
        let presented = w.has_presented();
        let bg = gpui::Rgba::from(t.bg_raised);
        let viewport_content = if w.viewer_uses_surface
            && let Some(surface) = &w.surface
        {
            let area = w.area.clone();
            let bg_arr = [bg.r, bg.g, bg.b];
            div()
                .size_full()
                .relative()
                .child(
                    gpui::wgpu_surface(surface.clone())
                        .keep_frame_on_resize(true)
                        .size_full(),
                )
                .child(
                    canvas(
                        move |b, window, _| {
                            area.set((b, window.scale_factor(), bg_arr));
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
                .into_any_element()
        } else {
            let frame = w
                .frame
                .as_ref()
                .filter(|_| !opening)
                .map(|(_, img)| img.clone())
                .or_else(|| w.travel_frame.clone());
            world_picture(frame, Some(w.area.clone()), [bg.r, bg.g, bg.b]).into_any_element()
        };
        div().flex().flex_1().size_full().min_h_0().flex_col().gap(px(10.)).when(!self.world_fullscreen, |d| d.p(px(16.)))
            .children((!self.world_fullscreen).then(|| div().flex().items_center().gap(px(12.))
                .child(ui::display(t, tr("World map"), 23.))
                .child(ui::mono(t, region.name.clone()).text_color(t.text_muted))
                .child(div().text_size(px(12.)).child(trf("{} of {} placements · {} map files", &[&region.instances.len(), &region.total, &region.cells])))
                .child(div().text_size(px(12.)).text_color(t.text_muted).child(trf("{} terrain models · {} unique assets", &[&region.ground_count, &region.distinct])))
                .children(region.terrain.then(|| div().text_size(px(12.)).text_color(t.text_muted).child(tr("Approximate terrain"))))
                .children((w.viewer_uses_surface && presented).then(|| {
                    let fps = w.fps_ema.round().max(0.) as u32;
                    let ms = w.ms_ema;
                    div()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(t.border)
                        .bg(t.bg_app)
                        .child(
                            ui::mono(t, trf("{} FPS · {} ms", &[&fps, &format!("{ms:.1}")]))
                                .text_size(px(11.))
                                .text_color(t.accent),
                        )
                }))))
            .children((!self.world_fullscreen).then(|| self.world_search(w, t, window, cx)))
            .children((!self.world_fullscreen).then_some(w.error.clone()).flatten()
                .map(|e| div().text_color(t.danger).child(e)))
            .child(div().id("world-viewport").track_focus(&w.focus).flex_1().min_h_0().relative().overflow_hidden().bg(t.bg_raised).child(viewport_content)
                .children((!opening && presented).then(|| self.world_hud(w, region, t, cx)))
                .children((!opening && presented && !w.hud_options_open)
                    .then(|| self.world_selection_panel(w, t, cx)).flatten())
                .children((!opening && presented).then(|| self.world_hud_options(w, t, cx)))
                .children(((opening || !presented) && w.error.is_none()).then(|| {
                    if w.travel_frame.is_some() {
                        travel_transition(t)
                    } else {
                        div().absolute().inset_0().flex().items_center().justify_center().bg(t.bg_app)
                            .child(world_loading(t, w.progress))
                    }
                }))
                .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, e: &gpui::MouseDownEvent, win, cx| {
                    if let Some(w) = this.world.as_mut() {
                        win.focus(&w.focus, cx);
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
                .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                    let Some(w) = this.world.as_mut() else { return };
                    let Some((last, distance)) = w.drag else { return };
                    if e.pressed_button != Some(gpui::MouseButton::Left) { w.drag = None; return; }
                    let dx = f32::from(e.position.x - last.x);
                    let dy = f32::from(e.position.y - last.y);
                    w.last_motion = Instant::now();
                    w.view.yaw -= dx * 0.004;
                    w.view.pitch = (w.view.pitch + dy * 0.004).clamp(-1.51, 1.51);
                    w.drag = Some((e.position, distance + dx.abs() + dy.abs()));
                    if w.surface.is_some() {
                        cx.notify();
                    }
                }))
                .on_mouse_up(gpui::MouseButton::Left, cx.listener(|this, e: &gpui::MouseUpEvent, _, cx| {
                    let Some(w) = this.world.as_mut() else { return };
                    let Some((_, distance)) = w.drag.take() else { return };
                    if distance < 5. {
                        let picked = pick(w, e.position);
                        let anchor = selection::viewport_anchor(w.area.get().0, e.position);
                        let selected = picked.as_ref().map(|(instance, region, _)| SelectedInstance {
                            asset: instance.id,
                            placement_asset: instance.placement_asset,
                            position: region.origin + Vec3::from(instance.transform.translation),
                            lod: instance.lod,
                            anchor,
                        });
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
                .on_scroll_wheel(cx.listener(|this, e: &gpui::ScrollWheelEvent, _, cx| {
                    if let Some(w) = this.world.as_mut() {
                        let step = f32::from(e.delta.pixel_delta(px(20.)).y) * 0.17;
                        let back = look_back(w.view.yaw, w.view.pitch);
                        move_camera(&mut w.view, -back * step.clamp(-35., 35.));
                        w.last_motion = Instant::now();
                        if w.surface.is_some() {
                            cx.notify();
                        }
                    }
                }))
                .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                    if let Some(w) = this.world.as_mut() && let Some(bit) = movement_key(&e.keystroke.key) {
                        if !e.keystroke.modifiers.control && !e.keystroke.modifiers.alt && !e.keystroke.modifiers.platform {
                            w.keys |= bit;
                            w.fast = e.keystroke.modifiers.shift;
                            if w.surface.is_some() {
                                cx.notify();
                            }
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
            .children((!self.world_fullscreen).then(|| div().flex().items_center().gap(px(12.))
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
                    })))))
            .into_any_element()
    }
}

pub(super) fn interior_label(lib: Option<&Library>, entry: &CatalogInterior) -> String {
    let raw = lib
        .and_then(|lib| lib.assets.get(entry.typ_asset as usize))
        .map(|a| a.name.as_ref())
        .unwrap_or("");
    let trimmed = raw.split(".#").next().unwrap_or(raw);
    if !trimmed.is_empty() {
        trimmed.replace('_', " ")
    } else {
        format!("0x{:08x}", entry.instance.name)
    }
}

pub(super) fn opening_tiles(focus: Vec2) -> Vec<TileKey> {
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

pub(super) fn coverage_tiles(eye: Vec2, focus: Vec2, velocity: Vec2) -> Vec<TileKey> {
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

pub(super) fn desired_tiles(focus: Vec2, velocity: Vec2) -> Vec<TileKey> {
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

pub(super) fn distant_tiles(focus: Vec2, direction: Vec2, near: &[TileKey]) -> Vec<TileKey> {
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

pub(super) fn world_destinations(catalog: &WorldCatalog, query: &str) -> Vec<(String, WorldTravel)> {
    if let Some((_, center)) = catalog.position(query) {
        let name = format!("{:.0}, {:.0}", center.x, center.y);
        return vec![(name, WorldTravel { center, camera: None })];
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
                    camera: None,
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
    fn has_presented(&self) -> bool {
        self.surface_view.is_some() || self.frame.is_some()
    }

    fn latest_view(&self) -> Option<&View> {
        self.surface_view
            .as_ref()
            .or_else(|| self.frame.as_ref().map(|(v, _)| v))
    }

    fn is_animating(&self) -> bool {
        self.keys != 0
            || self.velocity.length_squared() > 0.01
            || self.drag.is_some()
            || self.taa_settle > 0
    }

    fn world_position(&self) -> Option<Vec3> {
        let eye = Vec3::from(self.view.fly_eye?);
        if self.tiled.is_some() {
            Some(eye)
        } else if let Some(region) = &self.region {
            Some(eye + region.origin)
        } else {
            Some(eye)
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

fn resolution_target_box(resolution_mode: u8) -> Option<(f32, f32)> {
    match resolution_mode {
        1 => Some((1280.0, 720.0)),
        2 => Some((1920.0, 1080.0)),
        3 => Some((2560.0, 1440.0)),
        4 => Some((3840.0, 2160.0)),
        _ => None,
    }
}

fn scale_to_box(w: f32, h: f32, target_w: f32, target_h: f32) -> (u32, u32) {
    let scale = (target_w / w).min(target_h / h);
    (
        ((w * scale).round() as u32).max(1),
        ((h * scale).round() as u32).max(1),
    )
}

fn surface_render_size(sw_w: u32, sw_h: u32, resolution_mode: u8) -> (u32, u32) {
    if sw_w == 0 || sw_h == 0 {
        return (0, 0);
    }
    let Some((target_w, target_h)) = resolution_target_box(resolution_mode) else {
        return (sw_w, sw_h);
    };
    scale_to_box(sw_w as f32, sw_h as f32, target_w, target_h)
}

fn viewport_size(width: f32, height: f32, moving: bool, resolution_mode: u8) -> (u32, u32) {
    if width < 1. || height < 1. {
        return (0, 0);
    }
    if resolution_mode == 0 {
        let (limit_w, limit_h) = if moving { (960., 540.) } else { (1800., 1200.) };
        let scale = 1.0_f32.min(limit_w / width).min(limit_h / height);
        return (
            (width * scale).round().max(1.) as u32,
            (height * scale).round().max(1.) as u32,
        );
    }
    if resolution_mode == 1 && moving {
        let scale = 1.0_f32.min(854.0 / width).min(480.0 / height);
        return (
            (width * scale).round().max(1.) as u32,
            (height * scale).round().max(1.) as u32,
        );
    }
    let Some((target_w, target_h)) = resolution_target_box(resolution_mode) else {
        return (width.round().max(1.) as u32, height.round().max(1.) as u32);
    };
    scale_to_box(width, height, target_w, target_h)
}

pub(super) fn overview(region: &Region) -> View {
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

fn map_pan_delta(delta: Vec2, scale: f32, tilted: bool) -> Vec2 {
    let scale = scale.max(1e-6);
    let y_scale = if tilted { scale * MAP_TILT_COS } else { scale };
    Vec2::new(-delta.x / scale, delta.y / y_scale)
}

fn map_screen_to_world(
    map: &super::world_cartography::Cartography,
    area: Bounds<Pixels>,
    center: Vec2,
    zoom: f32,
    tilted: bool,
    position: gpui::Point<Pixels>,
) -> Vec2 {
    let (_, scale) = map.layout(area, center, zoom);
    let mid = area.center();
    let offset = Vec2::new(
        f32::from(position.x - mid.x),
        f32::from(position.y - mid.y),
    );
    let y_scale = if tilted { scale * MAP_TILT_COS } else { scale };
    Vec2::new(center.x + offset.x / scale, center.y - offset.y / y_scale)
}

fn detail_view_layout(
    view: DetailView,
    viewport: Bounds<Pixels>,
    center: Vec2,
    scale: f32,
) -> Option<Bounds<Pixels>> {
    let factor = scale / view.scale;
    let width = view.width as f32 * factor;
    let height = view.height as f32 * factor;
    if width < 0.65 * f32::from(viewport.size.width)
        || width > 2.4 * f32::from(viewport.size.width)
        || height < 0.65 * f32::from(viewport.size.height)
        || height > 2.4 * f32::from(viewport.size.height)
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

fn detail_layout(
    detail: &CartographyDetail,
    viewport: Bounds<Pixels>,
    center: Vec2,
    scale: f32,
) -> Option<Bounds<Pixels>> {
    detail_view_layout(detail.view, viewport, center, scale)
}

fn paint_map_marker(
    window: &mut Window,
    origin: gpui::Point<Pixels>,
    forward: Vec2,
    color: gpui::Hsla,
    border: gpui::Hsla,
    scale: f32,
) {
    let forward = Vec2::new(forward.x, -forward.y);
    let side = forward.perp();
    for (radius, tint) in [(11. * scale, border), (8. * scale, color)] {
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
pub(super) fn look_back(yaw: f32, pitch: f32) -> Vec3 {
    Vec3::new(
        pitch.cos() * yaw.cos(),
        pitch.cos() * yaw.sin(),
        pitch.sin(),
    )
}

pub(super) fn move_camera(view: &mut View, offset: Vec3) {
    if let Some(eye) = view.fly_eye.as_mut() {
        *eye = (Vec3::from(*eye) + offset).to_array();
    }
}

pub(super) fn pick_world_ray<'a>(
    camera_bounds: (Vec3, f32),
    view: &View,
    ndc: Vec2,
    region: &'a Region,
    tiled: Option<&'a TiledWorld>,
) -> Option<(&'a Instance, &'a Region, Vec3)> {
    let inverse = chomp_render::view_projection(camera_bounds, view).inverse();
    let point = |z| {
        let v = inverse * Vec4::new(ndc.x, ndc.y, z, 1.);
        v.truncate() / v.w
    };
    let eye = point(1.);
    let ray = (point(0.01) - eye).normalize_or_zero();
    if let Some(tiled) = tiled {
        tiled
            .regions
            .values()
            .map(|(_, region)| region)
            .chain(tiled.interiors.values().filter_map(|i| i.region.as_ref()))
            .filter_map(|region| {
                intersect_instances(region, region.instances.iter(), eye - region.origin, ray)
                    .map(|(instance, hit)| (instance, region.as_ref(), region.origin, hit))
            })
            .min_by(|a, b| a.3.total_cmp(&b.3))
            .map(|(instance, region, offset, _)| (instance, region, offset))
    } else {
        intersect_instances(region, region.instances.iter(), eye, ray)
            .map(|(instance, _)| (instance, region, Vec3::ZERO))
    }
}

fn pick(world: &WorldView, p: gpui::Point<Pixels>) -> Option<(&Instance, &Region, Vec3)> {
    let view = world.latest_view()?;
    let region = world.region.as_ref()?;
    let bounds = world.area.get().0;
    let x = 2. * f32::from(p.x - bounds.origin.x) / f32::from(bounds.size.width).max(1.) - 1.;
    let y = 1. - 2. * f32::from(p.y - bounds.origin.y) / f32::from(bounds.size.height).max(1.);
    let camera_bounds = world
        .tiled
        .as_ref()
        .map_or(region.camera_bounds, |_| chomp_render::WORLD_TILES_BOUNDS);
    pick_world_ray(camera_bounds, view, Vec2::new(x, y), region, world.tiled.as_ref())
}

#[cfg(test)]
fn pick_ray(region: &Region, eye: Vec3, ray: Vec3) -> Option<u32> {
    intersect_instances(region, region.instances.iter(), eye, ray).map(|(instance, _)| instance.id)
}

pub(super) fn selection_edges(instance: &Instance, region: &Region, offset: Vec3, eye: Vec3) -> Vec<[f32; 3]> {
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
pub(super) fn intersect_instances<'a>(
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
fn map_pan_and_overscanned_minimap_detail_layout_work() {
    let flat = map_pan_delta(Vec2::new(40., 20.), 2.0, false);
    assert!((flat - Vec2::new(-20., 10.)).length() < 1e-5);

    let tilted = map_pan_delta(Vec2::new(40., 20.), 2.0, true);
    assert!((tilted.x + 20.).abs() < 1e-5);
    assert!((tilted.y - 10. / 0.52f32.cos()).abs() < 1e-4);

    let viewport = Bounds::new(point(px(0.), px(0.)), size(px(MINIMAP_WIDTH), px(MINIMAP_HEIGHT)));
    let overscan_w = (MINIMAP_WIDTH * MINIMAP_OVERSCAN).round() as u32;
    let overscan_h = (MINIMAP_HEIGHT * MINIMAP_OVERSCAN).round() as u32;
    let view = DetailView {
        center: Vec2::new(100., 200.),
        scale: MINIMAP_SCALE,
        width: overscan_w,
        height: overscan_h,
        tilted: false,
    };
    let rect = detail_view_layout(view, viewport, Vec2::new(110., 190.), MINIMAP_SCALE)
        .expect("overscanned minimap detail must be accepted by detail_view_layout");
    assert!((f32::from(rect.size.width) - overscan_w as f32).abs() < 0.5);
    assert!((f32::from(rect.size.height) - overscan_h as f32).abs() < 0.5);
    // Detail at wildly mismatched scale is still rejected.
    assert!(detail_view_layout(view, viewport, Vec2::new(100., 200.), MINIMAP_SCALE * 4.0).is_none());
}

#[cfg(test)]
#[test]
fn projected_coverage_favors_large_geometry_and_accounts_for_placement() {
    let eye = Vec3::ZERO;
    let small = (Vec3::splat(-0.5), Vec3::splat(0.5));
    let facade = (Vec3::new(-36., -21., -16.), Vec3::new(36., 21., 17.));
    let distant = WorldTransform {
        translation: [203., 0., 0.],
        ..WorldTransform::IDENTITY
    };
    let farther = WorldTransform { translation: [406., 0., 0.], ..distant };
    let scaled = WorldTransform { scale: [2.; 3], ..distant };
    let coverage = projected_coverage(eye, facade, distant);
    assert!(coverage > projected_coverage(eye, small, WorldTransform::IDENTITY));
    assert!(coverage > projected_coverage(eye, facade, farther));
    assert!(coverage < projected_coverage(eye, facade, scaled));
}

#[test]
fn surface_render_size_scales_and_preserves_aspect_ratio() {
    // Zero dimensions stay zero.
    assert_eq!(surface_render_size(0, 1080, 0), (0, 0));
    assert_eq!(surface_render_size(1920, 0, 4), (0, 0));

    // Mode 0 (Native) returns exact physical viewport dimensions.
    assert_eq!(surface_render_size(1920, 1080, 0), (1920, 1080));
    assert_eq!(surface_render_size(2560, 1440, 0), (2560, 1440));

    // Downscaling (upscaled to surface on presentation): 1440p monitor -> 720p render target.
    assert_eq!(surface_render_size(2560, 1440, 1), (1280, 720));
    // Exact 1080p match.
    assert_eq!(surface_render_size(1920, 1080, 2), (1920, 1080));
    // Supersampling: 1080p monitor -> 1440p and 4K render targets.
    assert_eq!(surface_render_size(1920, 1080, 3), (2560, 1440));
    assert_eq!(surface_render_size(1920, 1080, 4), (3840, 2160));
    // Supersampling: 720p window -> 1080p and 4K render targets.
    assert_eq!(surface_render_size(1280, 720, 2), (1920, 1080));
    assert_eq!(surface_render_size(1280, 720, 4), (3840, 2160));

    // Non-16:9 viewports preserve exact aspect ratio inside the target box.
    // 16:10 (1600x1000) fitted to 1080p (1920x1080) -> height-limited (1728x1080).
    let (w16_10, h16_10) = surface_render_size(1600, 1000, 2);
    assert_eq!((w16_10, h16_10), (1728, 1080));
    assert!((w16_10 as f32 / h16_10 as f32 - 1.6).abs() < 0.005);

    // 21:9 (2560x1080) fitted to 720p (1280x720) -> width-limited (1280x540).
    let (w21_9, h21_9) = surface_render_size(2560, 1080, 1);
    assert_eq!((w21_9, h21_9), (1280, 540));
    assert!((w21_9 as f32 / h21_9 as f32 - (2560.0 / 1080.0)).abs() < 0.005);

    // 21:9 (2560x1080) supersampled to 4K (3840x2160) -> width-limited (3840x1620).
    assert_eq!(surface_render_size(2560, 1080, 4), (3840, 1620));

    // CPU-readback fallback viewport_size handles modes 0..=4 cleanly.
    assert_eq!(viewport_size(1920.0, 1080.0, false, 0), (1800, 1013));
    assert_eq!(viewport_size(1920.0, 1080.0, false, 1), (1280, 720));
    assert_eq!(viewport_size(1920.0, 1080.0, false, 2), (1920, 1080));
    assert_eq!(viewport_size(1920.0, 1080.0, false, 3), (2560, 1440));
    assert_eq!(viewport_size(1920.0, 1080.0, false, 4), (3840, 2160));
}

#[cfg(test)]
#[test]
fn lod_rule_follows_parent_and_orphan_distances() {
    use chomp_vfs::world_map::{Placement, PlacementKind};
    let place = |position: [f32; 3], lod: u8, parent_index: i16, entity_index: u32, child_lod_dist: f32| Placement {
        model: 0, name: 1, position, rotation: [0., 0., 0., 1.], scale: [1.; 3], lod,
        lod_dist: 0., child_lod_dist, parent_index, entity_index, kind: PlacementKind::Entity, tint: [255; 4],
    };
    let parent = place([100., 0., 0.], 1, -1, 7, 60.);
    let child = place([102., 0., 0.], 0, 7, 0, 0.);
    let mut links = LodLinks::default();
    links.add(&[place([100., 0., 0.], 1, -1, 7, 60.), place([102., 0., 0.], 0, 7, 0, 0.)]);
    let linked = links.link();
    let near = Vec3::new(60., 0., 0.);
    let far = Vec3::new(-100., 0., 0.);
    assert!(lod_rule_keeps(&child, near, Some(&linked), None).is_ok());
    assert!(lod_rule_keeps(&parent, near, Some(&linked), None).is_err());
    assert!(lod_rule_keeps(&child, far, Some(&linked), None).is_err());
    assert!(lod_rule_keeps(&parent, far, Some(&linked), None).is_ok());
    // Nearby tiles keep full detail and leave LOD entities out.
    assert!(lod_rule_keeps(&child, far, None, None).is_ok());
    assert!(lod_rule_keeps(&parent, far, None, None).is_err());
    // An orphan is drawn within its archetype's distance (plus the refresh margin).
    let orphan = place([0., 0., 0.], 5, -1, 0, 0.);
    assert!(lod_rule_keeps(&orphan, Vec3::new(100., 0., 0.), None, Some(80.)).is_ok());
    assert!(lod_rule_keeps(&orphan, Vec3::new(130., 0., 0.), None, Some(80.)).is_err());
    assert!(lod_rule_keeps(&orphan, Vec3::new(130., 0., 0.), None, None).is_ok());
}

#[cfg(test)]
#[test]
fn tile_and_interior_ids_never_collide() {
    for &(x, y) in &[(-51, 25), (-1, -1), (0, 0), (51, -25), (-10000, 10000), (10000, -10000)] {
        let id = TileKey(x, y).id();
        assert_eq!(id & INTERIOR_TILE_BIT, 0, "TileKey({x}, {y}) collided with INTERIOR_TILE_BIT");
    }
    assert_ne!(TileKey(-51, 25).id(), TileKey(51, 25).id());
    assert_ne!(TileKey(-51, 25).id(), TileKey(-51, -25).id());
    assert_ne!(interior_tile_id(0) & INTERIOR_TILE_BIT, 0);
    assert_ne!(interior_tile_id(42), TileKey(-51, 25).id());
    assert_ne!(HORIZON_TILE_ID, TileKey(-51, 25).id());
    assert_ne!(HORIZON_TILE_ID, interior_tile_id(0));
    assert_ne!(HORIZON_TILE_ID, interior_tile_id(10_000));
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
                matches!(&image.data, WorldTextureData::Rgba(rgba) if rgba.chunks_exact(4).any(|pixel| pixel[3] == 0)
                    && rgba.chunks_exact(4).any(|pixel| pixel[3] >= 192))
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
    let detail = nearby_textures(&region.textures, eye, active, HashSet::new(), NEAR_TEXTURE_SIDE);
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
        NEAR_TEXTURE_SIDE,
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
    let first_point = if let Ok(name) = std::env::var("CHOMP_TERRAIN_STREAM_DESTINATION") {
        catalog.destinations.iter().find(|entry| entry.name == name)
            .expect("an exact destination name").position + Vec3::Z * 60.
    } else {
        catalog.starting_position(&lib).expect("a starting point")
    };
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
    let read = |point: Vec3, tile| read_tile(&lib, &catalog, tile, point, &AtomicU8::new(0));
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
            first_point,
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
            read_tile(&source, &index, tile, first_point, &AtomicU8::new(0))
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
        "READY {} resident cells, {} frames during preparation, GPU frame median {:.1}ms, p95 {:.1}ms, p99 {:.1}ms",
        residents.len(),
        frame_times.len(),
        frame_times[frame_times.len() / 2],
        frame_times[frame_times.len() * 95 / 100],
        frame_times[frame_times.len() * 99 / 100]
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
            first_point,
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
                .all(|image| image.width.max(image.height) <= FAR_GROUND_TEXTURE_SIDE)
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
    println!("{far_count} distant cells uploaded with terrain textures up to {FAR_GROUND_TEXTURE_SIDE}px");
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

#[test]
#[ignore = "requires local RPF9 files, a GPU and CHOMP_WATKINS_OUTPUT"]
fn watkins_rendering_baseline() {
    use std::fmt::Write as _;
    let output = std::path::PathBuf::from(std::env::var_os("CHOMP_WATKINS_OUTPUT").unwrap());
    std::fs::create_dir_all(&output).unwrap();
    let install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    let index = chomp_vfs::index_with_saved_names(
        &install,
        &chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs()),
    );
    let lib = Library::build(install, index);
    let catalog = WorldCatalog::load(&lib);

    // Matches the HUD coordinates in the reference capture. Heading is clockwise from north.
    let overhead = std::env::var_os("CHOMP_TERRAIN_OVERHEAD").is_some();
    let heading = std::env::var("CHOMP_CAPTURE_HEADING").ok().and_then(|s| s.parse::<f32>().ok()).unwrap_or(191.);
    let eye = if let Ok(position) = std::env::var("CHOMP_CAPTURE_EYE") {
        let coordinates = position.split(',').map(|s| s.trim().parse::<f32>().unwrap()).collect::<Vec<_>>();
        Vec3::from_array(coordinates.try_into().expect("three coordinates"))
    } else if let Ok(destination) = std::env::var("CHOMP_TERRAIN_DESTINATION") {
        if destination == "list" {
            for entry in &catalog.destinations {
                println!("DESTINATION {} | {} | {:?}", entry.name, entry.path, entry.position);
            }
            return;
        }
        let entry = catalog.destinations.iter()
            .find(|entry| entry.name == destination)
            .expect("an exact destination name");
        entry.position + Vec3::Z * if overhead { 120. } else { 10. }
    } else if std::env::var_os("CHOMP_TERRAIN_OTHER_REGION").is_some() {
        let start = catalog.starting_position(&lib).expect("a starting point");
        start + Vec3::Z * 10.
    } else {
        Vec3::new(-6466., 3304., 10.)
    };
    let capture_horizon = std::env::var_os("CHOMP_CAPTURE_HORIZON").is_some();
    let capture_pitch = std::env::var("CHOMP_CAPTURE_PITCH")
        .ok()
        .and_then(|s| s.parse::<f32>().ok())
        .unwrap_or(if overhead { 1.05 } else { 0.035 });
    let capture_weather = std::env::var("CHOMP_CAPTURE_WEATHER")
        .ok()
        .and_then(|s| s.parse::<u8>().ok())
        .unwrap_or(0);
    let capture_tod = std::env::var("CHOMP_CAPTURE_TIME_OF_DAY")
        .ok()
        .and_then(|s| s.parse::<u8>().ok())
        .unwrap_or(0);
    let capture_msaa = std::env::var("CHOMP_CAPTURE_MSAA")
        .ok()
        .map(|s| s != "0" && s != "false")
        .unwrap_or(true);
    let center = TileKey::at(eye.truncate());
    let loaded_keys = opening_tiles(eye.truncate());
    let mut capture_mask = 0u32;
    for key in &loaded_keys {
        let dx = key.0 - center.0;
        let dy = key.1 - center.1;
        if (-2..=2).contains(&dx) && (-2..=2).contains(&dy) {
            capture_mask |= 1u32 << ((dy + 2) * 5 + (dx + 2));
        }
    }
    let view = View {
        width: 1920,
        height: 1080,
        yaw: (270.0f32 - heading).to_radians(),
        pitch: capture_pitch,
        background: [0.153, 0.157, 0.204],
        daylight: std::env::var_os("CHOMP_CAPTURE_DAYLIGHT").is_some(),
        time_of_day: capture_tod,
        weather: capture_weather,
        msaa: capture_msaa,
        far_horizon: capture_horizon,
        fly_eye: Some(eye.to_array()),
        horizon_tile_mask: if capture_horizon {
            [center.0, center.1, TILE_SIDE as i32, capture_mask as i32]
        } else {
            [0, 0, TILE_SIDE as i32, 0]
        },
        ..View::default()
    };
    let mut viewer = Viewer::new();
    let scene = viewer.show_world_tiles();
    viewer.view(view);
    let mut materials = String::from(
        "tile_x\ttile_y\tasset\tarchive\tmaterial_slot\tshader_hash\tbucket\tinstances\tresult\trender_material\ttexture_hash\tmip\tdecoded_size\tuv_set\tuv_min\tuv_max\tcandidate_slots\n",
    );
    let mut upgrades =
        String::from("tile_x\ttile_y\trender_material\ttexture_hash\tmip\tdecoded_size\n");
    let mut samples = String::from(
        "sample\tpixel_x\tpixel_y\ttile_x\ttile_y\tasset\tmaterial_slot\tshader_hash\tsurface\trender_material\ttexture_hash\tuv_set\tu\tv\tdistance\ttextures\n",
    );
    let sample_pixels = [
        ("asphalt-left", 1050, 930),
        ("dust-patch", 904, 758),
        ("road-center-strip", 832, 692),
        ("far-lane-patch", 1640, 842),
        ("asphalt-right", 1600, 975),
        ("asphalt-middle", 1340, 875),
        ("white-patch", 245, 766),
        ("white-patch-left", 100, 848),
        ("thin-road-mark", 1064, 1016),
        ("dry-ground", 1420, 641),
        ("watkins-sign", 451, 516),
    ];
    let mut exported_textures = HashSet::new();
    let mut tiles = Vec::new();
    let mut build_times = Vec::new();
    for key in opening_tiles(eye.truncate()) {
        let start = Instant::now();
        let (region, upload) = read_tile(&lib, &catalog, key, eye, &AtomicU8::new(0))
            .unwrap_or_else(|error| panic!("tile {key:?}: {error}"));
        build_times.push(start.elapsed().as_millis());
        let mut count = 0;
        for line in &region.textures.material_trace {
            writeln!(materials, "{}\t{}\t{line}", key.0, key.1).unwrap();
            count += 1;
        }
        println!(
            "Watkins {key:?}: {} placements, {} material rows",
            region.instances.len(),
            count
        );
        watkins_material_samples(
            &lib,
            &catalog,
            &region,
            &upload,
            &view,
            key,
            &sample_pixels,
            &output,
            &mut samples,
            &mut exported_textures,
        );
        viewer.world_tile(scene, key.id(), Some(upload));
        let deadline = Instant::now() + Duration::from_secs(30);
        while viewer.take_uploaded_tile() != Some((scene, key.id())) {
            assert!(
                Instant::now() < deadline && viewer.error().is_none(),
                "{:?}",
                viewer.error()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        tiles.push((key, region));
    }
    if capture_horizon {
        let hstart = Instant::now();
        let horizon_origin = if let Ok(off) = std::env::var("CHOMP_CAPTURE_HORIZON_OFFSET") {
            let parts: Vec<f32> = off.split(',').filter_map(|s| s.trim().parse().ok()).collect();
            if parts.len() == 2 {
                eye.truncate() + Vec2::new(parts[0], parts[1])
            } else {
                eye.truncate()
            }
        } else {
            eye.truncate()
        };
        match read_horizon(&lib, &catalog, horizon_origin, settings::fidelity("map_fidelity")) {
            Ok(upload) => {
                println!(
                    "Horizon built in {} ms: {} verts, {} indices, {} draws",
                    hstart.elapsed().as_millis(),
                    upload.geometry.positions.len(),
                    upload.geometry.indices.len(),
                    upload.instances.draws.len(),
                );
                viewer.world_tile(scene, HORIZON_TILE_ID, Some(upload));
                let deadline = Instant::now() + Duration::from_secs(30);
                while viewer.take_uploaded_tile() != Some((scene, HORIZON_TILE_ID)) {
                    assert!(
                        Instant::now() < deadline && viewer.error().is_none(),
                        "{:?}",
                        viewer.error()
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            Err(err) => println!("Horizon unavailable: {err}"),
        }
    }
    let capture = |revision: f32, name: &str| {
        // Pan is ignored by the fly camera. This value forces a fresh draw.
        let request = View {
            pan: [revision, 0.],
            ..view
        };
        viewer.view(request);
        let start = Instant::now();
        loop {
            assert!(
                start.elapsed() < Duration::from_secs(25) && viewer.error().is_none(),
                "{:?}",
                viewer.error()
            );
            if let Some(frame) = viewer
                .take_frame()
                .filter(|f| f.model == scene && f.view == request)
            {
                assert!(frame.bgra.chunks_exact(4).any(|p| p != &frame.bgra[..4]));
                let mut rgba = frame.bgra;
                for pixel in rgba.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
                image::RgbaImage::from_raw(frame.width, frame.height, rgba)
                    .unwrap()
                    .save(output.join(name))
                    .unwrap();
                return frame.ms;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let base_ms = capture(1., "watkins-base.png");
    let (_, focal) = tiles.iter().find(|(key, _)| *key == center).unwrap();
    let detail = nearby_textures(
        &focal.textures,
        eye - focal.origin,
        HashSet::new(),
        HashSet::new(),
        NEAR_TEXTURE_SIDE,
    );
    for (id, picture) in &detail.changes {
        if let Some(picture) = picture {
            let source = focal.textures.sources[id];
            writeln!(
                upgrades,
                "{}\t{}\t{}\t{:016x}\t{}\t{}x{}",
                center.0,
                center.1,
                id,
                source.hash,
                detail.levels[id],
                picture.width,
                picture.height
            )
            .unwrap();
        }
    }
    let update_count = detail.changes.len();
    viewer.world_tile_textures(scene, center.id(), detail.changes);
    let refined_ms = capture(2., "watkins-near.png");
    if std::env::var_os("CHOMP_TERRAIN_CAPTURE_LOD").is_some() {
        let (_, far_upload) = read_tile_detail(
            &lib, &catalog, center, eye.z, eye, TileDetail::Far, &AtomicU8::new(0),
        ).expect("the reference tile has distant geometry");
        if settings::fidelity("map_fidelity").daylight() {
            eprintln!("Distant terrain has {} layered materials", far_upload.terrain_layers.len());
        } else {
            assert!(far_upload.terrain_layers.is_empty() && far_upload.terrain_vertices.is_empty());
        }
        viewer.world_tile(scene, center.id(), Some(far_upload));
        let deadline = Instant::now() + Duration::from_secs(30);
        while viewer.take_uploaded_tile() != Some((scene, center.id())) {
            assert!(Instant::now() < deadline && viewer.error().is_none(), "{:?}", viewer.error());
            std::thread::sleep(Duration::from_millis(5));
        }
        capture(3., "terrain-center-far.png");
    }
    std::fs::write(output.join("materials.tsv"), materials).unwrap();
    std::fs::write(output.join("nearby-upgrades.tsv"), upgrades).unwrap();
    std::fs::write(output.join("pixels.tsv"), samples).unwrap();
    let summary = format!(
        "Eye: {eye:?}\nHeading: {heading} degrees\nPitch: {:.3} rad\nFrame: {} x {}\nLighting: current renderer, fixed world light\nTile build times (ms): {build_times:?}\nNearby upgrades: {update_count}\nBase GPU-thread frame (ms): {base_ms:.2}\nRefined GPU-thread frame (ms): {refined_ms:.2}\n",
        view.pitch, view.width, view.height,
    );
    std::fs::write(output.join("capture.txt"), &summary).unwrap();
    println!("{summary}");
}

/// Fixed-camera frame benchmark. All tiles and the horizon are resident
/// before timing, so no decoding competes with the frames being measured.
///
/// CHOMP_BENCH_SCENE: north_beach (default) or nm2; or CHOMP_CAPTURE_EYE=x,y,z
/// with CHOMP_CAPTURE_HEADING (degrees clockwise from north).
/// CHOMP_BENCH_PITCH (radians, default 0.035), CHOMP_BENCH_FRAMES (default 240),
/// CHOMP_BENCH_OUTPUT (folder for frame-times.tsv and frame.png).
/// Set CHOMP_GPU_TIMER=1 for GPU timestamps; otherwise only thread time is reported.
#[test]
#[ignore = "requires local RPF9 files and a GPU"]
fn map_frame_benchmark() {
    let env_f32 = |name: &str| std::env::var(name).ok().and_then(|s| s.trim().parse::<f32>().ok());
    let scene_name = std::env::var("CHOMP_BENCH_SCENE").unwrap_or_else(|_| "north_beach".into());
    let (eye, heading) = if let Ok(position) = std::env::var("CHOMP_CAPTURE_EYE") {
        let c: Vec<f32> = position.split(',').map(|s| s.trim().parse().unwrap()).collect();
        (Vec3::from_array(c.try_into().expect("three coordinates")), env_f32("CHOMP_CAPTURE_HEADING").unwrap_or(0.))
    } else {
        match scene_name.as_str() {
            "north_beach" => (Vec3::new(1502., 1538., 9.), 253.),
            "nm2" => (Vec3::new(-237., 1034., 5.), 172.),
            other => panic!("unknown CHOMP_BENCH_SCENE {other}"),
        }
    };
    let pitch = env_f32("CHOMP_BENCH_PITCH").unwrap_or(0.035);
    let frames = std::env::var("CHOMP_BENCH_FRAMES").ok().and_then(|s| s.parse().ok()).unwrap_or(240usize);
    let output = std::env::var_os("CHOMP_BENCH_OUTPUT").map(std::path::PathBuf::from);
    let time_of_day = std::env::var("CHOMP_CAPTURE_TIME_OF_DAY").ok().and_then(|s| s.parse().ok()).unwrap_or(0u8);
    let weather = std::env::var("CHOMP_CAPTURE_WEATHER").ok().and_then(|s| s.parse().ok()).unwrap_or(0u8);
    let anti_aliasing = std::env::var("CHOMP_BENCH_AA").unwrap_or_else(|_| "msaa".into());
    // `CHOMP_CAPTURE_HOUR` and `CHOMP_CAPTURE_WEATHER_NAME` pick any clock
    // hour and game weather; the preset indices above stand in for them.
    let hour = env_f32("CHOMP_CAPTURE_HOUR").unwrap_or(super::lighting::PRESET_HOURS[usize::from(time_of_day.min(3))]);
    let weather_name = std::env::var("CHOMP_CAPTURE_WEATHER_NAME")
        .unwrap_or_else(|_| super::lighting::PRESET_WEATHERS[usize::from(weather.min(2))].to_string());

    let install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    let index = chomp_vfs::index_with_saved_names(
        &install,
        &chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs()),
    );
    let lib = Library::build(install, index);
    let catalog = WorldCatalog::load(&lib);
    let game_weather = super::lighting::weather(&catalog.weathers, &weather_name);

    let center = TileKey::at(eye.truncate());
    let near = opening_tiles(eye.truncate());
    let mut near_mask = 0u32;
    for key in &near {
        let (dx, dy) = (key.0 - center.0, key.1 - center.1);
        if (-2..=2).contains(&dx) && (-2..=2).contains(&dy) {
            near_mask |= 1u32 << ((dy + 2) * 5 + (dx + 2));
        }
    }
    let yaw = (270.0f32 - heading).to_radians();
    let view = View {
        width: 1920,
        height: 1080,
        yaw,
        pitch,
        background: [0.153, 0.157, 0.204],
        daylight: true,
        far_horizon: true,
        water: true,
        shadows: 2,
        gtao: true,
        clouds: true,
        // `CHOMP_BENCH_AA`: msaa (default), taa or off.
        msaa: anti_aliasing == "msaa",
        taa: anti_aliasing == "taa",
        fly_eye: Some(eye.to_array()),
        horizon_tile_mask: [center.0, center.1, TILE_SIDE as i32, near_mask as i32],
        time_of_day,
        weather: game_weather.map_or(weather, |g| g.cloud_preset(hour)),
        lighting: game_weather.map(|g| g.lighting(hour)),
        water_optics: catalog.water.optics(&lib, eye.truncate()).unwrap_or_default(),
        ..View::default()
    };

    let mut viewer = Viewer::new();
    let scene = viewer.show_world_tiles();
    viewer.view(view);
    let wait_upload = |id: u64| {
        let deadline = Instant::now() + Duration::from_secs(60);
        while viewer.take_uploaded_tile() != Some((scene, id)) {
            assert!(Instant::now() < deadline && viewer.error().is_none(), "{:?}", viewer.error());
            std::thread::sleep(Duration::from_millis(3));
        }
    };
    let mut loaded = 0;
    for key in &near {
        if let Ok((_, upload)) = read_tile(&lib, &catalog, *key, eye, &AtomicU8::new(0)) {
            viewer.world_tile(scene, key.id(), Some(upload));
            wait_upload(key.id());
            loaded += 1;
        }
    }
    let ring = distant_tiles(eye.truncate(), Vec2::new(heading.to_radians().sin(), heading.to_radians().cos()), &near);
    let mut distant = 0;
    for key in &ring {
        if let Ok((_, upload)) = read_tile_detail(
            &lib, &catalog, *key, eye.z, eye, TileDetail::Far, &AtomicU8::new(0),
        ) {
            viewer.world_tile(scene, key.id(), Some(upload));
            wait_upload(key.id());
            distant += 1;
        }
    }
    let horizon = read_horizon(&lib, &catalog, eye.truncate(), settings::fidelity("map_fidelity"));
    let has_horizon = horizon.is_ok();
    if let Ok(upload) = horizon {
        viewer.world_tile(scene, HORIZON_TILE_ID, Some(upload));
        wait_upload(HORIZON_TILE_ID);
    }

    let frame = |revision: f32| {
        // Pan is ignored by the fly camera; it only forces a fresh draw.
        let request = View { pan: [revision, 0.], ..view };
        viewer.view(request);
        let start = Instant::now();
        loop {
            assert!(start.elapsed() < Duration::from_secs(25) && viewer.error().is_none(), "{:?}", viewer.error());
            if let Some(f) = viewer.take_frame().filter(|f| f.model == scene && f.view == request) {
                return f;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let first = frame(1.);
    if let Some(dir) = &output {
        std::fs::create_dir_all(dir).unwrap();
        let mut rgba = first.bgra.clone();
        for pixel in rgba.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        image::RgbaImage::from_raw(first.width, first.height, rgba).unwrap().save(dir.join("frame.png")).unwrap();
    }
    for i in 0..30 {
        frame(2. + i as f32);
    }
    let mut thread_ms = Vec::with_capacity(frames);
    let mut gpu_ms = Vec::with_capacity(frames);
    for i in 0..frames {
        let f = frame(100. + i as f32);
        thread_ms.push(f.ms);
        if let Some(ms) = f.gpu_ms {
            gpu_ms.push(ms);
        }
    }
    if let Some(dir) = &output {
        let mut tsv = String::from("frame\tthread_ms\tgpu_ms\n");
        for (i, ms) in thread_ms.iter().enumerate() {
            let gpu = gpu_ms.get(i).map(|v| format!("{v:.4}")).unwrap_or_default();
            tsv.push_str(&format!("{i}\t{ms:.4}\t{gpu}\n"));
        }
        std::fs::write(dir.join("frame-times.tsv"), tsv).unwrap();
    }
    let stats = |values: &mut Vec<f32>| {
        values.sort_unstable_by(f32::total_cmp);
        let at = |q: usize| values[(values.len() * q / 100).min(values.len() - 1)];
        format!("median {:.2}ms p95 {:.2}ms p99 {:.2}ms", at(50), at(95), at(99))
    };
    let gpu = if gpu_ms.is_empty() { "unavailable".to_owned() } else { stats(&mut gpu_ms) };
    println!(
        "BENCH {scene_name} eye={eye:?} heading={heading} pitch={pitch} near={loaded} far={distant} horizon={has_horizon} frames={frames} ground_cull={}",
        std::env::var_os("CHOMP_EXPERIMENTAL_GROUND_BACKFACE_CULL").is_some(),
    );
    println!("BENCH gpu {gpu}");
    println!("BENCH thread {}", stats(&mut thread_ms));
}

#[cfg(test)]
fn watkins_material_samples(
    lib: &Library,
    catalog: &WorldCatalog,
    region: &Region,
    upload: &WorldUpload,
    view: &View,
    key: TileKey,
    pixels: &[(&str, u32, u32)],
    output: &std::path::Path,
    report: &mut String,
    exported: &mut HashSet<u64>,
) {
    use std::fmt::Write as _;
    let inverse = chomp_render::view_projection(chomp_render::WORLD_TILES_BOUNDS, view).inverse();
    let probe_dir = output.join("textures");
    std::fs::create_dir_all(&probe_dir).unwrap();
    for &(label, x, y) in pixels {
        let nx = 2. * (x as f32 + 0.5) / view.width as f32 - 1.;
        let ny = 1. - 2. * (y as f32 + 0.5) / view.height as f32;
        let unproject = |z| {
            let p = inverse * Vec4::new(nx, ny, z, 1.);
            p.truncate() / p.w - region.origin
        };
        let eye = unproject(1.);
        let ray = (unproject(0.01) - eye).normalize();
        let mut hits = Vec::new();
        for instance in &region.instances {
            let delta = instance.center - eye;
            let along = delta.dot(ray);
            if along < -instance.radius
                || (delta - along * ray).length_squared() > instance.radius.powi(2)
                || instance
                    .visibility
                    .is_some_and(|(p, r)| eye.distance_squared(p) > r * r)
            {
                continue;
            }
            let rotation = Quat::from_array(instance.transform.rotation).conjugate();
            let scale = Vec3::from(instance.transform.scale);
            let origin = (rotation * (eye - Vec3::from(instance.transform.translation))) / scale;
            let ray_local = rotation * ray / scale;
            for (&start, material) in region
                .textures
                .probe_materials
                .range(instance.indices.clone())
            {
                let end = region
                    .textures
                    .probe_materials
                    .range((start + 1)..instance.indices.end)
                    .next()
                    .map_or(instance.indices.end, |(&i, _)| i);
                let nearest = region.geometry.indices[start..end]
                    .chunks_exact(3)
                    .filter_map(|triangle| {
                        let ids = [triangle[0], triangle[1], triangle[2]].map(|i| i as usize);
                        let [a, b, c] = ids.map(|i| Vec3::from(region.geometry.positions[i]));
                        let edge = b - a;
                        let other = c - a;
                        let p = ray_local.cross(other);
                        let det = edge.dot(p);
                        if det.abs() < 0.00001 {
                            return None;
                        }
                        let q = (origin - a).cross(edge);
                        let u = (origin - a).dot(p) / det;
                        let v = ray_local.dot(q) / det;
                        let t = other.dot(q) / det;
                        if u < 0. || v < 0. || u + v > 1. || t <= 0. {
                            return None;
                        }
                        let [a, b, c] = ids.map(|i| Vec2::from_array(upload.uvs[i]));
                        Some((t, a + (b - a) * u + (c - a) * v))
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0));
                if let Some((distance, uv)) = nearest {
                    hits.push((distance, uv, instance.id, material));
                }
            }
        }
        hits.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (distance, uv, id, material) in hits.into_iter().take(5) {
            let asset = &lib.assets[id as usize];
            let surface = match material.surface {
                WorldSurface::Solid => "solid",
                WorldSurface::Cutout => "cutout",
                WorldSurface::Cable => "cable",
                WorldSurface::Overlay => "overlay",
                WorldSurface::GroundDecal => "ground decal",
                WorldSurface::Translucent => "translucent",
                WorldSurface::Coverage => "coverage",
            };
            let mut slots = Vec::new();
            for &(parameter, raw_hash) in &material.candidates {
                if raw_hash == 0 {
                    continue;
                }
                let hash = catalog.aliases.get(&raw_hash).copied().unwrap_or(raw_hash);
                let Some((store, index)) = region.textures.database.find(hash) else {
                    slots.push(format!("{parameter:08x}={hash:016x}/missing"));
                    continue;
                };
                let header = store.texture(index);
                slots.push(format!(
                    "{parameter:08x}={hash:016x}/{}x{}/format{}",
                    header.width, header.height, header.format
                ));
                if exported.insert(hash)
                    && let Some((image, _)) =
                        world_texture(store, index, 512, WorldTextureKind::Color)
                {
                    image::RgbaImage::from_raw(image.width, image.height, image.rgba)
                        .unwrap()
                        .save(probe_dir.join(format!("{hash:016x}.png")))
                        .unwrap();
                }
            }
            writeln!(report,
                "{label}\t{x}\t{y}\t{}\t{}\t{}\t{}\t{:08x}\t{surface}\t{}\t{}\t{}\t{:.5}\t{:.5}\t{distance:.4}\t{}",
                key.0, key.1, asset.name, material.slot, material.shader, material.material,
                material.selected.map(|h| format!("{h:016x}")).unwrap_or_default(), material.uv,
                uv.x, uv.y, slots.join(","),
            ).unwrap();
        }
    }
}

