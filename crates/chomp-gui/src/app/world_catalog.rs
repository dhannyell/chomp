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

pub(super) struct WorldCatalog {
    pub cells: Vec<CellBounds>,
    pub textures: Arc<chomp_vfs::ttdb::Database>,
    pub aliases: HashMap<u64, u64>,
    navigation: Vec<usize>,
    pub destinations: Vec<Destination>,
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
        && (navigable(a)
            || (world_ui::is_map(a) && terrain_path(&a.dir))
            || a.format.contains("heightmap"))
}
impl WorldCatalog {
    pub fn load(lib: &Library) -> Self {
        let candidates: Vec<_> = lib
            .assets
            .iter()
            .enumerate()
            .filter(|(_, asset)| spatial_asset(asset))
            .collect();
        let cached = cache_path(lib, &candidates);
        let cells = cached
            .as_deref()
            .and_then(|p| read_cache(p, lib))
            .unwrap_or_else(|| {
                let discover = || {
                    candidates
                        .par_iter()
                        .filter_map(|&(id, asset)| {
                            let data = decoded_resource(lib, asset).ok()?;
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
                        })
                        .collect::<Vec<_>>()
                };
                let workers = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
                let cells = match rayon::ThreadPoolBuilder::new().num_threads(workers).build() {
                    Ok(pool) => pool.install(discover),
                    Err(_) => discover(),
                };
                if let Some(path) = &cached
                    && !cells.is_empty()
                {
                    let _ = save_cache(path, &cells);
                }
                cells
            });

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
        let navigation = cells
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
        Self {
            cells,
            destinations,
            aliases,
            navigation,
            textures: Arc::new(lib.ttdb.unopened()),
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
            .join(format!("cells-v3-{:016x}.bin", stamp.finish())),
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
    Ok(())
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
        navigation: vec![0],
        textures: Arc::new(chomp_vfs::ttdb::Database::new(Path::new(""))),
        aliases: HashMap::new(),
        destinations: Vec::new(),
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
