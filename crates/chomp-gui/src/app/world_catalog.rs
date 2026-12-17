use super::*;
use glam::{Vec2, Vec3};
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};

pub(super) struct CellBounds {
    pub asset: u32,
    min: Vec3,
    max: Vec3,
}

impl CellBounds {
    pub fn position(&self) -> Vec3 {
        self.min * 0.5 + self.max * 0.5
    }

    pub fn intersects(&self, point: Vec3, radius: f32) -> bool {
        point.truncate().distance_squared(
            point
                .truncate()
                .clamp(self.min.truncate(), self.max.truncate()),
        ) <= radius * radius
    }
}

pub(super) struct Destination {
    pub name: String,
    pub path: String,
    pub position: Vec3,
}

#[derive(Clone, Debug)]
pub(super) struct CatalogInterior {
    pub instance: chomp_vfs::world_map::MloInstance,
    pub typ_asset: u32,
    pub world_min: Vec3,
    pub world_max: Vec3,
    pub center: Vec3,
    pub radius: f32,
    pub base_entity_count: usize,
    pub entity_sets: Vec<chomp_vfs::world_map::MloEntitySetInfo>,
}

impl CatalogInterior {
    pub fn distance_to(&self, point: Vec3) -> f32 {
        point.distance(point.clamp(self.world_min, self.world_max))
    }
}

/// How a cached drawable was read. Every reading keeps all of its detail
/// levels, so a hit returns the same mesh a fresh decode would for any budget.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum MeshReading {
    /// All levels, as read by tiles, interiors and the horizon.
    Lods,
    /// All levels, simplified for distant terrain and roads.
    FarGroundLods,
    /// The unbudgeted whole drawable.
    Whole,
}

pub(super) type MeshKey = (u32, Option<usize>, MeshReading);
/// Decoded detail levels, highest first. sizes holds each level's vertex and
/// index counts as read, which choose the level; meshes may be simplified.
pub(super) struct DecodedLods {
    pub sizes: Vec<(usize, usize)>,
    pub meshes: Vec<Arc<chomp_vfs::mesh::Mesh>>,
}

impl DecodedLods {
    pub fn pick(&self, preferred: usize, vertices: usize, indices: usize) -> Option<Arc<chomp_vfs::mesh::Mesh>> {
        chomp_vfs::mesh::pick_world_lod(self.sizes.iter().copied(), preferred, vertices, indices)
            .map(|i| self.meshes[i].clone())
    }
}

pub(super) type MeshLods = Arc<DecodedLods>;

pub(super) struct DecodedMeshCache {
    map: HashMap<MeshKey, MeshLods>,
    order: std::collections::VecDeque<MeshKey>,
    bytes: usize,
}

impl DecodedMeshCache {
    const MAX_BYTES: usize = 64 << 20;
    const MAX_ENTRIES: usize = 1024;

    pub fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: std::collections::VecDeque::new(),
            bytes: 0,
        }
    }

    pub fn get(&self, key: MeshKey) -> Option<MeshLods> {
        self.map.get(&key).cloned()
    }

    pub fn insert(&mut self, key: MeshKey, mesh: MeshLods) {
        if self.map.contains_key(&key) {
            return;
        }
        let size = lods_approx_bytes(&mesh);
        if size > Self::MAX_BYTES / 4 {
            return;
        }
        while (self.bytes + size > Self::MAX_BYTES || self.map.len() >= Self::MAX_ENTRIES)
            && let Some(old_key) = self.order.pop_front()
        {
            if let Some(old) = self.map.remove(&old_key) {
                self.bytes = self.bytes.saturating_sub(lods_approx_bytes(&old));
            }
        }
        self.bytes += size;
        self.order.push_back(key);
        self.map.insert(key, mesh);
    }
}

fn lods_approx_bytes(lods: &DecodedLods) -> usize {
    lods.meshes.iter().map(|mesh| mesh_approx_bytes(mesh)).sum()
}

fn mesh_approx_bytes(mesh: &chomp_vfs::mesh::Mesh) -> usize {
    mesh.positions.len() * 12
        + mesh.normals.len() * 12
        + mesh.uvs.len() * 8
        + mesh.uv_sets.iter().map(|s| s.len() * 8).sum::<usize>()
        + mesh.world_tints.len() * 4
        + mesh.terrain_weights.len() * 4
        + mesh.indices.len() * 4
        + 512
}

pub(super) struct WorldCatalog {
    pub cells: Vec<CellBounds>,
    pub slod_cells: Vec<CellBounds>,
    pub textures: Arc<chomp_vfs::ttdb::Database>,
    pub aliases: HashMap<u64, u64>,
    pub archetype_aliases: HashMap<u32, u32>,
    /// The path hash of each archetype's drawable, by archetype name and by
    /// asset name: it finds drawables the archives list without a name.
    pub archetype_models: HashMap<u32, u64>,
    /// Each archetype's own `lodDist`: how far its entities are drawn when the
    /// entity does not override it.
    pub archetype_lod_dists: HashMap<u32, f32>,
    /// Native light emitters (`CLightAttr`) attached to prop/lamp archetypes in `#typ` resources.
    pub archetype_lights: HashMap<u32, Vec<chomp_vfs::world_map::LightEmitter>>,
    /// The game's weathers with their timecycles; empty without them.
    pub weathers: Vec<super::lighting::Weather>,
    /// The game's water fog atlas, decoded tile by tile as the camera visits.
    pub water: super::water::WaterAtlas,
    pub dictionary_members: HashMap<u32, Vec<(u32, usize)>>,
    pub interiors: Vec<CatalogInterior>,
    pub mesh_cache: std::sync::Mutex<DecodedMeshCache>,
    navigation: Vec<usize>,
    pub destinations: Vec<Destination>,
    /// What the World leaves out of the tiles it reads; see [`WorldFilter`].
    pub filter: std::sync::RwLock<WorldFilter>,
}

/// What the layers and the scene tree hide. A tile read leaves these out, so a
/// change shows once the tiles are read again.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub(super) struct WorldFilter {
    /// Placements read from these map files.
    pub files: HashSet<u32>,
    pub terrain: bool,
    pub objects: bool,
}

pub(super) fn terrain_path(path: &str) -> bool {
    path.split('/')
        .any(|part| part.eq_ignore_ascii_case("terrain"))
}

pub(super) fn navigable(a: &Asset) -> bool {
    world_ui::is_map(a)
        && !terrain_path(&a.dir)
        && !a.dir.contains("occl")
        && !a.dir.contains("slod")
}

fn spatial_asset(a: &Asset) -> bool {
    a.size <= 4 << 20
        && a.stored <= 4 << 20
        && ((world_ui::is_map(a) && !a.dir.contains("slod"))
            || a.format.contains("heightmap"))
}

fn slod_asset(a: &Asset) -> bool {
    a.size <= 4 << 20 && a.stored <= 4 << 20 && world_ui::is_map(a)
}

fn is_dict_asset(a: &Asset) -> bool {
    a.format.starts_with("resource 0x4 ") && a.size <= 64 << 20 && a.stored <= 64 << 20
}
fn discover_world_cells(lib: &Library) -> (Vec<CellBounds>, Vec<CellBounds>) {
    let cell_candidates: Vec<_> = lib
        .assets
        .iter()
        .enumerate()
        .filter(|(_, asset)| spatial_asset(asset))
        .collect();
    let slod_candidates: Vec<_> = lib
        .assets
        .iter()
        .enumerate()
        .filter(|(_, asset)| slod_asset(asset))
        .collect();

    let cells_cache = cache_path(lib, &cell_candidates);
    let mut cells = cells_cache.as_deref().and_then(|p| {
        let hit = read_cache(p, lib)?;
        if let Some(dir) = p.parent() {
            prune_stale_cache(dir, "cells-", "cells-v4-");
        }
        Some(hit)
    });

    let slods_cache = if slod_candidates.is_empty() {
        None
    } else {
        cache_path_named(lib, &slod_candidates, "slods-v4")
    };
    let mut slod_cells = if slod_candidates.is_empty() {
        Some(Vec::new())
    } else {
        slods_cache.as_deref().and_then(|p| {
            let hit = read_cell_cache(p, lib, slod_asset)?;
            if let Some(dir) = p.parent() {
                prune_stale_cache(dir, "slods-", "slods-v4-");
            }
            Some(hit)
        })
    };

    if cells.is_some() && slod_cells.is_some() {
        return (cells.unwrap(), slod_cells.unwrap());
    }

    let need_cells = cells.is_none();
    let need_slods = slod_cells.is_none();
    let combined: Vec<_> = lib
        .assets
        .iter()
        .enumerate()
        .filter(|(_, asset)| {
            (need_cells && spatial_asset(asset)) || (need_slods && slod_asset(asset))
        })
        .collect();

    let scan = || {
        combined
            .par_iter()
            .filter_map(|&(id, asset)| {
                let data = decoded_resource(lib, asset).ok()?;
                let want_cell = need_cells && spatial_asset(asset);
                let want_slod = need_slods && slod_asset(asset);
                let cell = want_cell.then(|| {
                    let (min, max) = if asset.format.contains("heightmap") {
                        let height = chomp_vfs::pamh::parse(&data).ok()?;
                        (height.min, height.max)
                    } else {
                        chomp_vfs::world_map::placement_bounds(&data, asset.size as usize)?
                    };
                    let (min, max) = (Vec3::from(min), Vec3::from(max));
                    valid_bounds(min, max).then_some(CellBounds {
                        asset: id as u32,
                        min,
                        max,
                    })
                }).flatten();
                let slod = want_slod.then(|| {
                    let (min, max) = chomp_vfs::world_map::slod_bounds(&data, asset.size as usize)?;
                    let (min, max) = (Vec3::from(min), Vec3::from(max));
                    valid_bounds(min, max).then_some(CellBounds {
                        asset: id as u32,
                        min,
                        max,
                    })
                }).flatten();
                (cell.is_some() || slod.is_some()).then_some((cell, slod))
            })
            .collect::<Vec<_>>()
    };

    let workers = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
    let pairs = match rayon::ThreadPoolBuilder::new().num_threads(workers).build() {
        Ok(pool) => pool.install(scan),
        Err(_) => scan(),
    };

    let mut discovered_cells = Vec::new();
    let mut discovered_slods = Vec::new();
    for (c, s) in pairs {
        if let Some(c) = c {
            discovered_cells.push(c);
        }
        if let Some(s) = s {
            discovered_slods.push(s);
        }
    }

    if need_cells {
        if let Some(path) = &cells_cache
            && !discovered_cells.is_empty()
        {
            let _ = save_cache(path, &discovered_cells);
        }
        cells = Some(discovered_cells);
    }
    if need_slods {
        if let Some(path) = &slods_cache
            && !discovered_slods.is_empty()
        {
            let _ = save_cell_cache(path, &discovered_slods, "slods-", "slods-v4-");
        }
        slod_cells = Some(discovered_slods);
    }

    (cells.unwrap_or_default(), slod_cells.unwrap_or_default())
}

impl WorldCatalog {
    pub fn load(lib: &Library) -> Self {
        let (cells, slod_cells) = discover_world_cells(lib);

        let mut districts = BTreeMap::<&str, Vec<&CellBounds>>::new();
        for cell in &cells {
            let path = &lib.assets[cell.asset as usize].dir;
            let asset = &lib.assets[cell.asset as usize];
            if !navigable(asset) {
                continue;
            }
            let path = path
                .split_once("/environment/")
                .map_or(path.as_ref(), |(_, rest)| rest);
            let Some((parent, _)) = path.rsplit_once('/') else {
                continue;
            };
            districts.entry(parent).or_default().push(cell);
        }
        let destinations = districts
            .into_iter()
            .filter_map(|(path, cells)| {
                let center = cells.iter().map(|c| c.position()).sum::<Vec3>() / cells.len() as f32;
                let cell = cells.iter().min_by(|a, b| {
                    a.position()
                        .distance_squared(center)
                        .total_cmp(&b.position().distance_squared(center))
                })?;
                let name = path.rsplit('/').next()?.replace('_', " ");
                Some(Destination {
                    name,
                    path: path.replace('_', " "),
                    position: cell.position(),
                })
            })
            .collect();
        let navigation: Vec<usize> = cells
            .iter()
            .enumerate()
            .filter_map(|(i, cell)| navigable(&lib.assets[cell.asset as usize]).then_some(i))
            .collect();
        let mut aliases = HashMap::new();
        for asset in lib.assets.iter().filter(|a| {
            matches!(a.format.as_ref(), "EDUP" | "zlib · EDUP")
                && a.size <= 4 << 20
                && a.stored <= 4 << 20
        }) {
            let Ok(data) = decoded_resource(lib, asset) else {
                continue;
            };
            let Some(table) = data.strip_prefix(b"EDUP") else {
                continue;
            };
            let Some(count) = table
                .get(..4)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
            else {
                continue;
            };
            let Some(end) = count.checked_mul(16).and_then(|n| n.checked_add(4)) else {
                continue;
            };
            let Some(records) = table.get(4..end) else {
                continue;
            };
            for record in records.chunks_exact(16) {
                let key = u64::from_le_bytes(record[..8].try_into().unwrap());
                let target = u64::from_le_bytes(record[8..].try_into().unwrap());
                if key != 0 && target != 0 && key != target {
                    aliases.insert(key, target);
                }
            }
        }
        let (interiors, archetype_aliases, archetype_models) = load_mlo_catalog(lib, &cells, &navigation);
        let dictionary_members = load_dictionary_members(lib);
        let archetype_lod_dists = load_archetype_lod_dists(lib);
        let archetype_lights = load_archetype_lights(lib);
        let text = super::game_data::TextFiles::load(lib);
        let weathers = super::lighting::load_weathers(&text);
        let water = super::water::WaterAtlas::load(lib, &text);
        super::game_data::ensure_detail_atlas(lib);
        Self {
            cells,
            slod_cells,
            destinations,
            aliases,
            archetype_aliases,
            archetype_models,
            archetype_lod_dists,
            archetype_lights,
            weathers,
            water,
            dictionary_members,
            interiors,
            mesh_cache: std::sync::Mutex::new(DecodedMeshCache::new()),
            navigation,
            textures: Arc::new(lib.ttdb.unopened()),
            filter: Default::default(),
        }
    }

    /// Adds to `by_name` the models among `wanted` that the archives list only
    /// by path hash: their archetype gives that hash where no name matches.
    pub fn find_unnamed_models(
        &self,
        lib: &Library,
        wanted: &HashSet<u32>,
        by_name: &mut HashMap<u32, Vec<u32>>,
    ) {
        let mut names_by_path = HashMap::<u64, Vec<u32>>::new();
        for &name in wanted.iter().filter(|name| !by_name.contains_key(name)) {
            if let Some(&path) = self.archetype_models.get(&name) {
                names_by_path.entry(path).or_default().push(name);
            }
        }
        if names_by_path.is_empty() {
            return;
        }
        for (id, a) in lib.assets.iter().enumerate().filter(|(_, a)| is_model(a)) {
            if let Some(names) = a.hash64.and_then(|h| names_by_path.get(&h)) {
                for &name in names {
                    by_name.entry(name).or_default().push(id as u32);
                }
            }
        }
    }

    pub fn starting_position(&self, lib: &Library) -> Option<Vec3> {
        self.navigation
            .iter()
            .map(|&i| &self.cells[i])
            .take(160)
            .find_map(|cell| {
                let asset = &lib.assets[cell.asset as usize];
                let data = decoded_resource(lib, asset).ok()?;
                let poses = chomp_vfs::world_map::placements(&data, asset.size as usize)?;
                if poses.iter().filter(|p| matches!(p.lod, 0 | 5)).count() < 5 {
                    return None;
                }
                let (lo, hi) = poses.iter().map(|pose| Vec3::from(pose.position)).fold(
                    (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                    |(lo, hi), p| (lo.min(p), hi.max(p)),
                );
                Some((lo + hi) * 0.5)
            })
            .or_else(|| self.navigation.first().map(|&i| self.cells[i].position()))
    }

    pub fn tile_seed(&self, lib: &Library, position: Vec3, radius: f32) -> Option<u32> {
        self.nearest(position.truncate())
            .map(|cell| cell.asset)
            .or_else(|| {
                self.cells
                    .iter()
                    .find(|cell| {
                        cell.intersects(position, radius)
                            && world_ui::is_map(&lib.assets[cell.asset as usize])
                    })
                    .or_else(|| {
                        self.cells
                            .iter()
                            .find(|cell| cell.intersects(position, radius))
                    })
                    .map(|cell| cell.asset)
            })
    }

    pub fn nearest(&self, xy: Vec2) -> Option<&CellBounds> {
        self.navigation
            .iter()
            .map(|&i| &self.cells[i])
            .filter(|cell| cell.intersects(xy.extend(0.), 120.))
            .min_by(|a, b| {
                a.position()
                    .truncate()
                    .distance_squared(xy)
                    .total_cmp(&b.position().truncate().distance_squared(xy))
            })
    }

    pub fn travel_point(&self, xy: Vec2) -> Option<Vec3> {
        if !xy.is_finite() {
            return None;
        }
        let nearest = self.nearest(xy);
        if let Some(cell) = nearest.filter(|cell| cell.intersects(xy.extend(0.), 0.)) {
            return Some(xy.extend(cell.position().z));
        }
        let ground = self
            .cells
            .iter()
            .filter(|cell| {
                // A coarse world elevation map is a rendering fallback, not a destination.
                (cell.max - cell.min).truncate().max_element() <= 2048.
                    && cell.intersects(xy.extend(0.), 0.)
            })
            .min_by(|a, b| {
                a.position()
                    .truncate()
                    .distance_squared(xy)
                    .total_cmp(&b.position().truncate().distance_squared(xy))
            });
        if let Some(cell) = ground {
            return Some(xy.extend(cell.position().z));
        }
        let cell = nearest.or_else(|| {
            self.navigation
                .iter()
                .map(|&i| &self.cells[i])
                .filter(|cell| cell.intersects(xy.extend(0.), 500.))
                .min_by(|a, b| {
                    let distance = |c: &CellBounds| {
                        xy.distance_squared(xy.clamp(c.min.truncate(), c.max.truncate()))
                    };
                    distance(a).total_cmp(&distance(b))
                })
        })?;
        Some(
            xy.clamp(cell.min.truncate(), cell.max.truncate())
                .extend(cell.position().z),
        )
    }

    pub fn position(&self, input: &str) -> Option<(u32, Vec3)> {
        let mut coords = input
            .trim()
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty());
        let xy = Vec2::new(coords.next()?.parse().ok()?, coords.next()?.parse().ok()?);
        if !xy.is_finite() || coords.next().is_some() {
            return None;
        }
        let point = self.travel_point(xy)?;
        let cell = self.nearest(point.truncate())?;
        Some((cell.asset, point))
    }
}

fn is_type_asset(a: &Asset) -> bool {
    a.format.starts_with("resource 0x4a") && a.size <= 8 << 20 && a.stored <= 8 << 20
}

fn transform_aabb(
    bb_min: Vec3,
    bb_max: Vec3,
    pos: Vec3,
    rot: glam::Quat,
    scale: Vec3,
) -> (Vec3, Vec3) {
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for &x in &[bb_min.x, bb_max.x] {
        for &y in &[bb_min.y, bb_max.y] {
            for &z in &[bb_min.z, bb_max.z] {
                let p = pos + rot * (Vec3::new(x, y, z) * scale);
                lo = lo.min(p);
                hi = hi.max(p);
            }
        }
    }
    (lo, hi)
}

fn load_mlo_catalog(
    lib: &Library,
    cells: &[CellBounds],
    navigation: &[usize],
) -> MloCatalog {
    let typ_candidates: Vec<(usize, &Asset)> = lib
        .assets
        .iter()
        .enumerate()
        .filter(|(_, a)| is_type_asset(a))
        .collect();
    if typ_candidates.is_empty() {
        return (Vec::new(), HashMap::new(), HashMap::new());
    }
    let map_assets: Vec<usize> = navigation
        .iter()
        .map(|&i| cells[i].asset as usize)
        .collect();
    let cache_file = mlo_cache_path(lib, &typ_candidates, map_assets.len());
    if let Some(path) = cache_file.as_deref()
        && let Some(cached) = read_mlo_cache(path, lib)
    {
        if let Some(dir) = path.parent() {
            prune_stale_cache(dir, "mlos-", "mlos-v3-");
        }
        return cached;
    }

    let discover = || {
        let typ_results: Vec<_> = typ_candidates
            .par_iter()
            .filter_map(|&(id, asset)| {
                let data = decoded_resource(lib, asset).ok()?;
                let archs = chomp_vfs::world_map::mlo_archetypes(&data, asset.size as usize);
                let aliases = chomp_vfs::world_map::all_archetype_assets(&data, asset.size as usize);
                (!archs.is_empty() || !aliases.is_empty()).then_some((id as u32, archs, aliases))
            })
            .collect();

        let mut by_model = HashMap::<u64, (u32, chomp_vfs::world_map::MloArchetypeInfo)>::new();
        let mut by_name = HashMap::<u32, (u32, chomp_vfs::world_map::MloArchetypeInfo)>::new();
        let mut archetype_aliases = HashMap::<u32, u32>::new();
        let mut archetype_models = HashMap::<u32, u64>::new();
        for (typ_id, archs, aliases) in typ_results {
            for (name, asset, path) in aliases {
                archetype_aliases.entry(name).or_insert(asset);
                if path != 0 {
                    archetype_models.entry(name).or_insert(path);
                    archetype_models.entry(asset).or_insert(path);
                }
            }
            for arch in archs {
                if arch.model != 0 {
                    by_model.entry(arch.model).or_insert_with(|| (typ_id, arch.clone()));
                }
                if arch.name != 0 {
                    by_name.entry(arch.name).or_insert((typ_id, arch));
                }
            }
        }

        if by_model.is_empty() && by_name.is_empty() {
            return (Vec::new(), archetype_aliases, archetype_models);
        }

        let instances: Vec<chomp_vfs::world_map::MloInstance> = map_assets
            .par_iter()
            .flat_map(|&asset_id| {
                let asset = &lib.assets[asset_id];
                let Ok(data) = decoded_resource(lib, asset) else {
                    return Vec::new();
                };
                chomp_vfs::world_map::mlo_instances(&data, asset.size as usize)
            })
            .collect();

        let mut seen = std::collections::HashSet::<(u64, u32, i32, i32, i32)>::new();
        let mut interiors = Vec::new();
        for inst in instances {
            let Some((typ_asset, arch)) = (inst.model != 0)
                .then(|| by_model.get(&inst.model))
                .flatten()
                .or_else(|| (inst.name != 0).then(|| by_name.get(&inst.name)).flatten())
            else {
                continue;
            };
            let key = (
                inst.model,
                inst.name,
                (inst.position[0] * 10.0).round() as i32,
                (inst.position[1] * 10.0).round() as i32,
                (inst.position[2] * 10.0).round() as i32,
            );
            if !seen.insert(key) {
                continue;
            }
            let pos = Vec3::from_array(inst.position);
            let rot = glam::Quat::from_array(inst.rotation);
            let scale = Vec3::from_array(inst.scale);
            let bb_min = Vec3::from_array(arch.bb_min);
            let bb_max = Vec3::from_array(arch.bb_max);
            let (world_min, world_max) = if bb_min.cmplt(bb_max).any() && valid_bounds(bb_min, bb_max) {
                transform_aabb(bb_min, bb_max, pos, rot, scale)
            } else {
                let r = arch.bs_radius.clamp(8.0, 200.0);
                let c = pos + rot * (Vec3::from_array(arch.bs_center) * scale);
                (c - Vec3::splat(r), c + Vec3::splat(r))
            };
            if !valid_bounds(world_min, world_max) {
                continue;
            }
            let center = (world_min + world_max) * 0.5;
            let radius = ((world_max - world_min).length() * 0.5).max(4.0);
            interiors.push(CatalogInterior {
                instance: inst,
                typ_asset: *typ_asset,
                world_min,
                world_max,
                center,
                radius,
                base_entity_count: arch.base_entity_count,
                entity_sets: arch.entity_sets.clone(),
            });
        }
        (interiors, archetype_aliases, archetype_models)
    };

    let workers = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
    let (interiors, archetype_aliases, archetype_models) = match rayon::ThreadPoolBuilder::new().num_threads(workers).build() {
        Ok(pool) => pool.install(discover),
        Err(_) => discover(),
    };
    if let Some(path) = &cache_file
        && (!interiors.is_empty() || !archetype_aliases.is_empty())
    {
        let _ = save_mlo_cache(path, &interiors, &archetype_aliases, &archetype_models);
    }
    (interiors, archetype_aliases, archetype_models)
}

fn mlo_cache_path(
    lib: &Library,
    typ_candidates: &[(usize, &Asset)],
    map_count: usize,
) -> Option<PathBuf> {
    let mut stamp = DefaultHasher::new();
    lib.install.root.hash(&mut stamp);
    map_count.hash(&mut stamp);
    for &(id, asset) in typ_candidates {
        (id, asset.file, asset.offset, asset.stored, asset.size).hash(&mut stamp);
    }
    let mut files: Vec<_> = typ_candidates.iter().map(|(_, a)| a.file).collect();
    files.sort_unstable();
    files.dedup();
    for id in files {
        let file = &lib.install.archives[id as usize];
        file.hash(&mut stamp);
        let meta = lib.install.root.join(file).metadata().ok()?;
        (meta.len(), meta.modified().ok()?).hash(&mut stamp);
    }
    Some(
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
            .join("chomp")
            .join("map")
            .join(format!("mlos-v3-{:016x}.bin", stamp.finish())),
    )
}

fn save_mlo_cache(
    path: &Path,
    interiors: &[CatalogInterior],
    archetype_aliases: &HashMap<u32, u32>,
    archetype_models: &HashMap<u32, u64>,
) -> std::io::Result<()> {
    std::fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut f = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
    f.write_all(b"MLO2")?;
    f.write_all(&(archetype_aliases.len() as u32).to_le_bytes())?;
    for (&k, &v) in archetype_aliases {
        f.write_all(&k.to_le_bytes())?;
        f.write_all(&v.to_le_bytes())?;
    }
    f.write_all(&(archetype_models.len() as u32).to_le_bytes())?;
    for (&k, &v) in archetype_models {
        f.write_all(&k.to_le_bytes())?;
        f.write_all(&v.to_le_bytes())?;
    }
    f.write_all(&(interiors.len() as u32).to_le_bytes())?;
    for entry in interiors {
        f.write_all(&entry.typ_asset.to_le_bytes())?;
        f.write_all(&entry.instance.model.to_le_bytes())?;
        f.write_all(&entry.instance.name.to_le_bytes())?;
        for v in entry.instance.position {
            f.write_all(&v.to_le_bytes())?;
        }
        for v in entry.instance.rotation {
            f.write_all(&v.to_le_bytes())?;
        }
        for v in entry.instance.scale {
            f.write_all(&v.to_le_bytes())?;
        }
        for v in entry.world_min.to_array() {
            f.write_all(&v.to_le_bytes())?;
        }
        for v in entry.world_max.to_array() {
            f.write_all(&v.to_le_bytes())?;
        }
        f.write_all(&(entry.base_entity_count as u32).to_le_bytes())?;
        f.write_all(&(entry.instance.default_entity_sets.len() as u32).to_le_bytes())?;
        for &set in &entry.instance.default_entity_sets {
            f.write_all(&set.to_le_bytes())?;
        }
        f.write_all(&(entry.entity_sets.len() as u32).to_le_bytes())?;
        for set in &entry.entity_sets {
            f.write_all(&set.name.to_le_bytes())?;
            f.write_all(&(set.entity_count as u32).to_le_bytes())?;
        }
    }
    f.into_inner()
        .map_err(|err| err.into_error())?
        .sync_all()?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        if !path.is_file() {
            return Err(err);
        }
    }
    if let Some(dir) = path.parent() {
        prune_stale_cache(dir, "mlos-", "mlos-v3-");
    }
    Ok(())
}

type MloCatalog = (Vec<CatalogInterior>, HashMap<u32, u32>, HashMap<u32, u64>);

fn read_mlo_cache(path: &Path, lib: &Library) -> Option<MloCatalog> {
    if path.metadata().ok()?.len() > 32 << 20 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.get(..4)? != b"MLO2" {
        return None;
    }
    let mut cur = 4usize;
    let take_u32 = |c: &mut usize| -> Option<u32> {
        let v = u32::from_le_bytes(bytes.get(*c..*c + 4)?.try_into().ok()?);
        *c += 4;
        Some(v)
    };
    let take_u64 = |c: &mut usize| -> Option<u64> {
        let v = u64::from_le_bytes(bytes.get(*c..*c + 8)?.try_into().ok()?);
        *c += 8;
        Some(v)
    };
    let take_f32 = |c: &mut usize| -> Option<f32> {
        let v = f32::from_bits(take_u32(c)?);
        v.is_finite().then_some(v)
    };
    let alias_count = take_u32(&mut cur)? as usize;
    let mut aliases = HashMap::with_capacity(alias_count.min(200_000));
    for _ in 0..alias_count {
        let k = take_u32(&mut cur)?;
        let v = take_u32(&mut cur)?;
        aliases.insert(k, v);
    }
    let model_count = take_u32(&mut cur)? as usize;
    let mut models = HashMap::with_capacity(model_count.min(400_000));
    for _ in 0..model_count {
        let k = take_u32(&mut cur)?;
        let v = take_u64(&mut cur)?;
        models.insert(k, v);
    }
    let interior_count = take_u32(&mut cur)? as usize;
    let mut interiors = Vec::with_capacity(interior_count.min(20_000));
    for _ in 0..interior_count {
        let typ_asset = take_u32(&mut cur)?;
        if !lib.assets.get(typ_asset as usize).is_some_and(is_type_asset) {
            return None;
        }
        let model = take_u64(&mut cur)?;
        let name = take_u32(&mut cur)?;
        let position = [take_f32(&mut cur)?, take_f32(&mut cur)?, take_f32(&mut cur)?];
        let rotation = [
            take_f32(&mut cur)?,
            take_f32(&mut cur)?,
            take_f32(&mut cur)?,
            take_f32(&mut cur)?,
        ];
        let scale = [take_f32(&mut cur)?, take_f32(&mut cur)?, take_f32(&mut cur)?];
        let world_min = Vec3::new(take_f32(&mut cur)?, take_f32(&mut cur)?, take_f32(&mut cur)?);
        let world_max = Vec3::new(take_f32(&mut cur)?, take_f32(&mut cur)?, take_f32(&mut cur)?);
        if !valid_bounds(world_min, world_max) {
            return None;
        }
        let base_entity_count = take_u32(&mut cur)? as usize;
        let def_count = take_u32(&mut cur)? as usize;
        let mut default_entity_sets = Vec::with_capacity(def_count.min(128));
        for _ in 0..def_count {
            default_entity_sets.push(take_u32(&mut cur)?);
        }
        let set_count = take_u32(&mut cur)? as usize;
        let mut entity_sets = Vec::with_capacity(set_count.min(256));
        for _ in 0..set_count {
            let sname = take_u32(&mut cur)?;
            let count = take_u32(&mut cur)? as usize;
            entity_sets.push(chomp_vfs::world_map::MloEntitySetInfo {
                name: sname,
                entity_count: count,
            });
        }
        let center = (world_min + world_max) * 0.5;
        let radius = ((world_max - world_min).length() * 0.5).max(4.0);
        interiors.push(CatalogInterior {
            instance: chomp_vfs::world_map::MloInstance {
                model,
                name,
                position,
                rotation,
                scale,
                default_entity_sets,
            },
            typ_asset,
            world_min,
            world_max,
            center,
            radius,
            base_entity_count,
            entity_sets,
        });
    }
    (cur == bytes.len()).then_some((interiors, aliases, models))
}

fn valid_bounds(min: Vec3, max: Vec3) -> bool {
    min.is_finite() && max.is_finite() && min.cmple(max).all()
}

fn cache_path(lib: &Library, candidates: &[(usize, &Asset)]) -> Option<PathBuf> {
    let mut stamp = DefaultHasher::new();
    lib.install.root.hash(&mut stamp);
    for &(id, asset) in candidates {
        (
            id,
            asset.file,
            asset.offset,
            asset.stored,
            asset.size,
            &*asset.dir,
        )
            .hash(&mut stamp);
    }
    let mut files: Vec<_> = candidates.iter().map(|(_, asset)| asset.file).collect();
    files.sort_unstable();
    files.dedup();
    for id in files {
        let file = &lib.install.archives[id as usize];
        file.hash(&mut stamp);
        let meta = lib.install.root.join(file).metadata().ok()?;
        (meta.len(), meta.modified().ok()?).hash(&mut stamp);
    }
    Some(
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
            .join("chomp")
            .join("map")
            .join(format!("cells-v4-{:016x}.bin", stamp.finish())),
    )
}

fn read_cache(path: &Path, lib: &Library) -> Option<Vec<CellBounds>> {
    if path.metadata().ok()?.len() > 16 << 20 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() || !bytes.len().is_multiple_of(28) {
        return None;
    }
    bytes
        .chunks_exact(28)
        .map(|row| {
            let field = |i: usize| u32::from_le_bytes(row[i * 4..i * 4 + 4].try_into().unwrap());
            let asset = field(0);
            let vector =
                |i| Vec3::from_array(std::array::from_fn(|j| f32::from_bits(field(i + j))));
            let (min, max) = (vector(1), vector(4));
            (valid_bounds(min, max) && lib.assets.get(asset as usize).is_some_and(spatial_asset))
                .then_some(CellBounds { asset, min, max })
        })
        .collect()
}

fn save_cache(path: &Path, cells: &[CellBounds]) -> std::io::Result<()> {
    std::fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
    for cell in cells {
        file.write_all(&cell.asset.to_le_bytes())?;
        for n in cell.min.to_array().into_iter().chain(cell.max.to_array()) {
            file.write_all(&n.to_le_bytes())?;
        }
    }
    file.into_inner()
        .map_err(|err| err.into_error())?
        .sync_all()?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        if !path.is_file() {
            return Err(err);
        }
    }
    if let Some(dir) = path.parent() {
        prune_stale_cache(dir, "cells-", "cells-v4-");
    }
    Ok(())
}

fn load_dictionary_members(lib: &Library) -> HashMap<u32, Vec<(u32, usize)>> {
    let candidates: Vec<_> = lib
        .assets
        .iter()
        .enumerate()
        .filter(|(_, asset)| is_dict_asset(asset))
        .collect();
    if candidates.is_empty() {
        return HashMap::new();
    }
    let cached = cache_path_named(lib, &candidates, "dicts-v1");
    if let Some(path) = cached.as_deref()
        && let Some(hit) = read_dict_cache(path, lib)
    {
        if let Some(dir) = path.parent() {
            prune_stale_cache(dir, "dicts-", "dicts-v1-");
        }
        return hit;
    }
    let scan = || {
        candidates
            .par_iter()
            .filter_map(|&(id, asset)| {
                let data = decoded_resource(lib, asset).ok()?;
                let members = chomp_vfs::mesh::named_drawables(&data, asset.size as usize);
                (!members.is_empty()).then_some((id as u32, members))
            })
            .collect::<Vec<_>>()
    };
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
    let rows = match rayon::ThreadPoolBuilder::new().num_threads(workers).build() {
        Ok(pool) => pool.install(scan),
        Err(_) => scan(),
    };
    let mut map: HashMap<u32, Vec<(u32, usize)>> = HashMap::new();
    for (asset_id, members) in rows {
        for (name, offset) in members {
            map.entry(name).or_default().push((asset_id, offset));
        }
    }
    if let Some(path) = &cached
        && !map.is_empty()
    {
        let _ = save_dict_cache(path, &map);
    }
    map
}

fn load_archetype_lod_dists(lib: &Library) -> HashMap<u32, f32> {
    let candidates: Vec<_> = lib.assets.iter().enumerate().filter(|(_, a)| is_type_asset(a)).collect();
    if candidates.is_empty() {
        return HashMap::new();
    }
    let cached = cache_path_named(lib, &candidates, "lods-v1");
    if let Some(bytes) = cached.as_deref().and_then(|path| std::fs::read(path).ok())
        && let Some(body) = bytes.strip_prefix(b"LD01")
        && body.len().is_multiple_of(8)
    {
        return body
            .chunks_exact(8)
            .map(|row| {
                let name = u32::from_le_bytes(row[..4].try_into().unwrap());
                (name, f32::from_le_bytes(row[4..].try_into().unwrap()))
            })
            .collect();
    }
    let scan = || {
        candidates
            .par_iter()
            .flat_map_iter(|&(_, asset)| {
                decoded_resource(lib, asset)
                    .map(|data| chomp_vfs::world_map::archetype_lod_dists(&data, asset.size as usize))
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
    };
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
    let rows = match rayon::ThreadPoolBuilder::new().num_threads(workers).build() {
        Ok(pool) => pool.install(scan),
        Err(_) => scan(),
    };
    let mut map = HashMap::with_capacity(rows.len());
    for (name, distance) in rows {
        // Type files can repeat an archetype; keep the longest reach.
        map.entry(name).and_modify(|d: &mut f32| *d = d.max(distance)).or_insert(distance);
    }
    if let Some(path) = &cached
        && !map.is_empty()
    {
        let mut bytes = b"LD01".to_vec();
        for (name, distance) in &map {
            bytes.extend_from_slice(&name.to_le_bytes());
            bytes.extend_from_slice(&distance.to_le_bytes());
        }
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        if std::fs::create_dir_all(path.parent().unwrap()).is_ok()
            && std::fs::write(&tmp, bytes).is_ok()
            && std::fs::rename(&tmp, path).is_err()
        {
            let _ = std::fs::remove_file(&tmp);
        }
        if let Some(dir) = path.parent() {
            prune_stale_cache(dir, "lods-", "lods-v1-");
        }
    }
    map
}

fn load_archetype_lights(lib: &Library) -> HashMap<u32, Vec<chomp_vfs::world_map::LightEmitter>> {
    use chomp_vfs::world_map::LightEmitter;
    const REC_BYTES: usize = 60;
    let candidates: Vec<_> = lib.assets.iter().enumerate().filter(|(_, a)| is_type_asset(a)).collect();
    if candidates.is_empty() {
        return HashMap::new();
    }
    let cached = cache_path_named(lib, &candidates, "lights-v1");
    if let Some(bytes) = cached.as_deref().and_then(|path| std::fs::read(path).ok())
        && let Some(mut body) = bytes.strip_prefix(b"LT01")
    {
        let mut map = HashMap::new();
        let mut ok = true;
        while body.len() >= 6 {
            let name = u32::from_le_bytes(body[..4].try_into().unwrap());
            let count = u16::from_le_bytes(body[4..6].try_into().unwrap()) as usize;
            body = &body[6..];
            let need = count * REC_BYTES;
            if body.len() < need {
                ok = false;
                break;
            }
            let mut list = Vec::with_capacity(count);
            for rec in body[..need].chunks_exact(REC_BYTES) {
                let f = |o: usize| f32::from_le_bytes(rec[o..o + 4].try_into().unwrap());
                list.push(LightEmitter {
                    position: [f(0), f(4), f(8)],
                    direction: [f(12), f(16), f(20)],
                    color: [f(24), f(28), f(32)],
                    intensity: f(36),
                    falloff: f(40),
                    falloff_exponent: f(44),
                    time_flags: u32::from_le_bytes(rec[48..52].try_into().unwrap()),
                    cone_outer_deg: f(52),
                    light_type: rec[56],
                });
            }
            body = &body[need..];
            map.insert(name, list);
        }
        if ok && body.is_empty() {
            return map;
        }
    }
    let scan = || {
        candidates
            .par_iter()
            .flat_map_iter(|&(_, asset)| {
                decoded_resource(lib, asset)
                    .map(|data| chomp_vfs::world_map::archetype_lights(&data, asset.size as usize))
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
    };
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
    let rows = match rayon::ThreadPoolBuilder::new().num_threads(workers).build() {
        Ok(pool) => pool.install(scan),
        Err(_) => scan(),
    };
    let mut map: HashMap<u32, Vec<LightEmitter>> = HashMap::with_capacity(rows.len());
    for (name, lights) in rows {
        map.entry(name).or_insert(lights);
    }
    if let Some(path) = &cached
        && !map.is_empty()
    {
        let mut bytes = b"LT01".to_vec();
        for (&name, list) in &map {
            let count = list.len().min(u16::MAX as usize);
            bytes.extend_from_slice(&name.to_le_bytes());
            bytes.extend_from_slice(&(count as u16).to_le_bytes());
            for em in list.iter().take(count) {
                for v in em.position { bytes.extend_from_slice(&v.to_le_bytes()); }
                for v in em.direction { bytes.extend_from_slice(&v.to_le_bytes()); }
                for v in em.color { bytes.extend_from_slice(&v.to_le_bytes()); }
                bytes.extend_from_slice(&em.intensity.to_le_bytes());
                bytes.extend_from_slice(&em.falloff.to_le_bytes());
                bytes.extend_from_slice(&em.falloff_exponent.to_le_bytes());
                bytes.extend_from_slice(&em.time_flags.to_le_bytes());
                bytes.extend_from_slice(&em.cone_outer_deg.to_le_bytes());
                bytes.extend_from_slice(&[em.light_type, 0, 0, 0]);
            }
        }
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        if std::fs::create_dir_all(path.parent().unwrap()).is_ok()
            && std::fs::write(&tmp, bytes).is_ok()
            && std::fs::rename(&tmp, path).is_err()
        {
            let _ = std::fs::remove_file(&tmp);
        }
        if let Some(dir) = path.parent() {
            prune_stale_cache(dir, "lights-", "lights-v1-");
        }
    }
    map
}

fn read_dict_cache(path: &Path, lib: &Library) -> Option<HashMap<u32, Vec<(u32, usize)>>> {
    if path.metadata().ok()?.len() > 64 << 20 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.get(..4)? != b"DD01" {
        return None;
    }
    let body = &bytes[4..];
    if !body.len().is_multiple_of(12) {
        return None;
    }
    let mut map: HashMap<u32, Vec<(u32, usize)>> = HashMap::with_capacity(body.len() / 24);
    for row in body.chunks_exact(12) {
        let name = u32::from_le_bytes(row[0..4].try_into().unwrap());
        let asset = u32::from_le_bytes(row[4..8].try_into().unwrap());
        let offset = u32::from_le_bytes(row[8..12].try_into().unwrap()) as usize;
        if !lib.assets.get(asset as usize).is_some_and(is_dict_asset) {
            return None;
        }
        map.entry(name).or_default().push((asset, offset));
    }
    Some(map)
}

fn save_dict_cache(path: &Path, map: &HashMap<u32, Vec<(u32, usize)>>) -> std::io::Result<()> {
    std::fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
    file.write_all(b"DD01")?;
    for (&name, entries) in map {
        for &(asset, offset) in entries {
            if let Ok(off) = u32::try_from(offset) {
                file.write_all(&name.to_le_bytes())?;
                file.write_all(&asset.to_le_bytes())?;
                file.write_all(&off.to_le_bytes())?;
            }
        }
    }
    file.into_inner()
        .map_err(|err| err.into_error())?
        .sync_all()?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        if !path.is_file() {
            return Err(err);
        }
    }
    if let Some(dir) = path.parent() {
        prune_stale_cache(dir, "dicts-", "dicts-v1-");
    }
    Ok(())
}

fn cache_path_named(lib: &Library, candidates: &[(usize, &Asset)], prefix: &str) -> Option<PathBuf> {
    let mut stamp = DefaultHasher::new();
    lib.install.root.hash(&mut stamp);
    for &(id, asset) in candidates {
        (id, asset.file, asset.offset, asset.stored, asset.size, &*asset.dir).hash(&mut stamp);
    }
    let mut files: Vec<_> = candidates.iter().map(|(_, asset)| asset.file).collect();
    files.sort_unstable();
    files.dedup();
    for id in files {
        let file = &lib.install.archives[id as usize];
        file.hash(&mut stamp);
        let meta = lib.install.root.join(file).metadata().ok()?;
        (meta.len(), meta.modified().ok()?).hash(&mut stamp);
    }
    Some(
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
            .join("chomp")
            .join("map")
            .join(format!("{prefix}-{:016x}.bin", stamp.finish())),
    )
}

fn read_cell_cache(
    path: &Path,
    lib: &Library,
    valid_asset: impl Fn(&Asset) -> bool,
) -> Option<Vec<CellBounds>> {
    if path.metadata().ok()?.len() > 16 << 20 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() || !bytes.len().is_multiple_of(28) {
        return None;
    }
    bytes
        .chunks_exact(28)
        .map(|row| {
            let field = |i: usize| u32::from_le_bytes(row[i * 4..i * 4 + 4].try_into().unwrap());
            let asset = field(0);
            let vector =
                |i| Vec3::from_array(std::array::from_fn(|j| f32::from_bits(field(i + j))));
            let (min, max) = (vector(1), vector(4));
            (valid_bounds(min, max) && lib.assets.get(asset as usize).is_some_and(&valid_asset))
                .then_some(CellBounds { asset, min, max })
        })
        .collect()
}

fn save_cell_cache(
    path: &Path,
    cells: &[CellBounds],
    family_prefix: &str,
    current_prefix: &str,
) -> std::io::Result<()> {
    std::fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
    for cell in cells {
        file.write_all(&cell.asset.to_le_bytes())?;
        for n in cell.min.to_array().into_iter().chain(cell.max.to_array()) {
            file.write_all(&n.to_le_bytes())?;
        }
    }
    file.into_inner()
        .map_err(|err| err.into_error())?
        .sync_all()?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        if !path.is_file() {
            return Err(err);
        }
    }
    if let Some(dir) = path.parent() {
        prune_stale_cache(dir, family_prefix, current_prefix);
    }
    Ok(())
}

/// Removes cache files belonging to older schema versions in `dir` while keeping `current_prefix`.
fn prune_stale_cache(dir: &Path, family_prefix: &str, current_prefix: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with(family_prefix) && !name.starts_with(current_prefix) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The regenerable files outside the cache folders: references and the names
/// Chomp found (the user's own name lists stay).
fn loose_caches(root: &std::path::Path) -> Vec<PathBuf> {
    let mut v = vec![root.join("refs.bin")];
    v.extend(chomp_vfs::harvest::kept_files());
    v
}

/// Clears all regenerable caches (`map/`, `formats/`, `text/`, `refs.bin`, the
/// names found) under `%LOCALAPPDATA%\chomp` without touching user settings,
/// mods, the user's name lists, or TOC/cipher profiles.
pub(super) fn clear_all_caches() -> (usize, u64) {
    let Some(base) = std::env::var_os("LOCALAPPDATA") else {
        return (0, 0);
    };
    let root = PathBuf::from(base).join("chomp");
    let mut files = 0usize;
    let mut bytes = 0u64;
    for dir_name in ["map", "formats", "text"] {
        let dir = root.join(dir_name);
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if let Ok(meta) = entry.metadata()
                    && meta.is_file()
                    && std::fs::remove_file(&path).is_ok()
                {
                    files += 1;
                    bytes = bytes.saturating_add(meta.len());
                }
            }
        }
    }
    for file in loose_caches(&root) {
        if let Ok(meta) = std::fs::metadata(&file)
            && meta.is_file()
            && std::fs::remove_file(&file).is_ok()
        {
            files += 1;
            bytes = bytes.saturating_add(meta.len());
        }
    }
    (files, bytes)
}

/// Where the app keeps its settings and caches: `%LOCALAPPDATA%\chomp`.
pub(super) fn data_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("chomp"))
}

/// The files and bytes [`clear_all_caches`] would remove.
pub(super) fn cache_usage() -> (usize, u64) {
    let Some(root) = data_dir() else { return (0, 0) };
    let (mut files, mut bytes) = (0usize, 0u64);
    let mut count = |meta: std::fs::Metadata| {
        if meta.is_file() {
            files += 1;
            bytes = bytes.saturating_add(meta.len());
        }
    };
    for dir_name in ["map", "formats", "text"] {
        if let Ok(entries) = std::fs::read_dir(root.join(dir_name)) {
            entries.flatten().filter_map(|e| e.metadata().ok()).for_each(&mut count);
        }
    }
    for file in loose_caches(&root) {
        if let Ok(meta) = std::fs::metadata(file) {
            count(meta);
        }
    }
    (files, bytes)
}

#[test]
fn prune_stale_cache_removes_old_versions_only() {
    let dir = std::env::temp_dir().join(format!("chomp-prune-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for name in [
        "cells-v3-1111.bin",
        "cells-v4-2222.bin",
        "mlos-v1-3333.bin",
        "mlos-v2-4444.bin",
        "other.bin",
    ] {
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    prune_stale_cache(&dir, "cells-", "cells-v4-");
    prune_stale_cache(&dir, "mlos-", "mlos-v2-");
    assert!(!dir.join("cells-v3-1111.bin").exists());
    assert!(dir.join("cells-v4-2222.bin").exists());
    assert!(!dir.join("mlos-v1-3333.bin").exists());
    assert!(dir.join("mlos-v2-4444.bin").exists());
    assert!(dir.join("other.bin").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn travel_resolves_inside_and_nearby_cells_and_rejects_unknown_points() {
    let catalog = WorldCatalog {
        cells: vec![
            CellBounds {
                asset: 0,
                min: Vec3::new(100., 200., 10.),
                max: Vec3::new(250., 350., 24.),
            },
            CellBounds {
                asset: 1,
                min: Vec3::new(1000., 1000., 20.),
                max: Vec3::new(1150., 1150., 34.),
            },
            CellBounds {
                asset: 2,
                min: Vec3::new(-10000., -10000., 0.),
                max: Vec3::new(10000., 10000., 200.),
            },
        ],
        slod_cells: Vec::new(),
        navigation: vec![0],
        textures: Arc::new(chomp_vfs::ttdb::Database::new(Path::new(""))),
        aliases: HashMap::new(),
        archetype_aliases: HashMap::new(),
        archetype_lod_dists: HashMap::new(),
        archetype_lights: HashMap::new(),
        weathers: Vec::new(),
        water: Default::default(),
        dictionary_members: HashMap::new(),
        archetype_models: HashMap::new(),
        interiors: Vec::new(),
        mesh_cache: std::sync::Mutex::new(DecodedMeshCache::new()),
        destinations: Vec::new(),
        filter: Default::default(),
    };
    assert_eq!(
        catalog.travel_point(Vec2::new(125., 250.)),
        Some(Vec3::new(125., 250., 17.))
    );
    assert_eq!(
        catalog.travel_point(Vec2::new(600., 230.)),
        Some(Vec3::new(250., 230., 17.))
    );
    assert_eq!(
        catalog.travel_point(Vec2::new(1050., 1050.)),
        Some(Vec3::new(1050., 1050., 27.))
    );
    assert_eq!(catalog.travel_point(Vec2::new(-700., -700.)), None);
}
