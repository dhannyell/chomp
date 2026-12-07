//! Where the models stand in the world: for each drawable or fragment, how
//! many placements the map files give it, and where the first one is. A map
//! (resource 0x49) places an archetype by its name hash. That finds the
//! model by the name the index gives it (the hash of its base name) or, for
//! entries the index only knows by path hash, through the archetype sets
//! (resource 0x4a), which give each archetype's drawable path.
//!
//! Counted: the entity and interior placements of every map file. Not
//! counted: the entities inside interiors (they come from the archetype
//! sets), instanced props and grass batches, and models in a drawable
//! dictionary reached through an archetype, which no entry stands for alone.
//!
//! Reading every map is slow cold, so the result is cached beside the
//! relations, keyed by the index it was built from.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;

use rayon::prelude::*;

use crate::world_map::{PlacementKind, all_archetype_assets, placements};
use crate::{EntryEncoding, Index, read_entry};

/// Maps bigger than this are not read.
const LIMIT: u64 = 64 << 20;
/// Archetype sets bigger than this are not read.
const TYPES_LIMIT: u64 = 8 << 20;

/// What a scan needs of one index entry.
struct Entry {
    hash64: Option<u64>,
    /// The name hashes the entry can be placed by (0 when absent).
    names: [u32; 2],
    file: u32,
    offset: u64,
    stored: u64,
    size: u64,
    encoding: Option<std::sync::Arc<EntryEncoding>>,
    map: bool,
    types: bool,
    model: bool,
}

/// What a scan needs of the index, so the index itself can go.
pub struct Job {
    root: PathBuf,
    files: Vec<PathBuf>,
    items: Vec<Entry>,
    stamp: String,
}

/// A map file by its format or its name.
fn is_map(format: &str, name: &str) -> bool {
    format.starts_with("resource 0x49 ") || name.ends_with(".#map")
}

/// An archetype set, small enough to read.
fn is_types(format: &str, size: u64, stored: u64) -> bool {
    format.starts_with("resource 0x4a") && size <= TYPES_LIMIT && stored <= TYPES_LIMIT
}

/// The hash a map places an entry by: that of its base name, without a
/// `.#` suffix. None for entries the index names only by their hash.
fn name_hash(name: &str) -> Option<u32> {
    if name.is_empty() || name.as_bytes().iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let base = name.rsplit('/').next().unwrap_or(name);
    Some(crate::rpf9::joaat(base.split(".#").next().unwrap_or(base)))
}

/// A drawable, a fragment or a dictionary of them.
fn is_model(format: &str) -> bool {
    format.contains("drawable") || format.contains("fragment")
}

impl Job {
    pub fn new(ix: &Index) -> Self {
        let items: Vec<Entry> = ix
            .items
            .iter()
            .map(|i| Entry {
                hash64: i.hash64,
                names: [i.hash.unwrap_or(0), name_hash(&i.name).unwrap_or(0)],
                file: i.file,
                offset: i.offset,
                stored: i.stored,
                size: i.size,
                encoding: i.encoding.clone(),
                map: is_map(&i.format, &i.name) && i.size <= LIMIT,
                types: is_types(&i.format, i.size, i.stored),
                model: is_model(&i.format),
            })
            .collect();
        let mix = items.iter().fold(0u64, |a, i| a.rotate_left(5) ^ i.hash64.unwrap_or(0) ^ i.offset);
        let maps = items.iter().filter(|i| i.map).count();
        Job {
            root: ix.root.clone(),
            files: ix.files.clone(),
            stamp: format!("chomp world v3 items={} files={} maps={maps} mix={mix:016x}", items.len(), ix.files.len()),
            items,
        }
    }

    /// The counts, from the cache when it matches, else scanned (and cached).
    pub fn run(self) -> WorldCounts {
        let file = cache_file();
        if let Some(rows) = file.as_ref().and_then(|f| load(f, &self.stamp)) {
            return WorldCounts::new(self.items.len(), rows);
        }
        let rows = self.scan();
        if let Some(f) = &file {
            let _ = save(f, &self.stamp, &rows);
        }
        WorldCounts::new(self.items.len(), rows)
    }

    fn scan(&self) -> Vec<Row> {
        // Each archetype's drawable alias and path hash, from the archetype sets.
        let sets: Vec<Vec<(u32, u32, u64)>> = self
            .items
            .par_iter()
            .filter(|i| i.types)
            .map(|i| {
                let path = self.root.join(&self.files[i.file as usize]);
                let Ok(d) = read_entry(&path, i.offset, i.stored, i.size, i.encoding.as_deref()) else { return Vec::new() };
                all_archetype_assets(&d, i.size as usize)
            })
            .collect();
        let (mut alias, mut paths) = (HashMap::new(), HashMap::new());
        for (name, asset, path) in sets.into_iter().flatten() {
            alias.entry(name).or_insert(asset);
            if path != 0 {
                paths.entry(name).or_insert(path);
            }
        }
        let lookup = Lookup::new(self.items.iter().enumerate().filter(|(_, i)| i.model).map(|(k, i)| (k as u32, i.hash64, i.names)), alias, paths);
        // Per map, in the index's order, so "first" does not depend on threads.
        let maps: Vec<Vec<Row>> = self
            .items
            .par_iter()
            .filter(|i| i.map)
            .map(|i| {
                let path = self.root.join(&self.files[i.file as usize]);
                let Ok(d) = read_entry(&path, i.offset, i.stored, i.size, i.encoding.as_deref()) else { return Vec::new() };
                let Some(list) = placements(&d, i.size as usize) else { return Vec::new() };
                tally(&lookup, list.iter().filter(|p| matches!(p.kind, PlacementKind::Entity | PlacementKind::Interior)).map(|p| (p.model, p.name, p.position)))
            })
            .collect();
        merge(maps)
    }
}

/// An entry's count and where its first placement is.
type Row = (u32, u32, [f32; 3]);

/// Which entries a placement's model or archetype name stands for.
pub struct Lookup {
    by64: HashMap<u64, Vec<u32>>,
    by32: HashMap<u32, Vec<u32>>,
    /// Archetype name to the name of the drawable it uses.
    alias: HashMap<u32, u32>,
    /// Archetype name to its drawable's path hash.
    paths: HashMap<u32, u64>,
}

impl Lookup {
    /// From (entry, path hash, name hashes) of the models, and the archetype
    /// sets' aliases and drawable paths.
    pub fn new(models: impl IntoIterator<Item = (u32, Option<u64>, [u32; 2])>, alias: HashMap<u32, u32>, paths: HashMap<u32, u64>) -> Self {
        let (mut by64, mut by32) = (HashMap::<u64, Vec<u32>>::new(), HashMap::<u32, Vec<u32>>::new());
        for (k, h64, names) in models {
            if let Some(h) = h64.filter(|&h| h != 0) {
                by64.entry(h).or_default().push(k);
            }
            for h in names.into_iter().filter(|&h| h != 0) {
                let v = by32.entry(h).or_default();
                if !v.contains(&k) {
                    v.push(k);
                }
            }
        }
        Lookup { by64, by32, alias, paths }
    }

    /// What a placement stands for: the entries of its model's path hash,
    /// else of its archetype's name, its alias, or its drawable's path.
    fn find(&self, model: u64, name: u32) -> &[u32] {
        let by_name = |n: &u32| self.by32.get(n);
        self.by64
            .get(&model)
            .or_else(|| by_name(&name))
            .or_else(|| self.alias.get(&name).and_then(by_name))
            .or_else(|| self.paths.get(&name).and_then(|p| self.by64.get(p)))
            .map_or(&[], Vec::as_slice)
    }
}

/// One map's placements as (entry, count, first position), by entry.
pub fn tally(lookup: &Lookup, placed: impl Iterator<Item = (u64, u32, [f32; 3])>) -> Vec<Row> {
    let mut seen: HashMap<u32, (u32, [f32; 3])> = HashMap::new();
    let mut order = Vec::new();
    for (model, name, at) in placed {
        for &k in lookup.find(model, name) {
            let e = seen.entry(k).or_insert_with(|| {
                order.push(k);
                (0, at)
            });
            e.0 += 1;
        }
    }
    order.into_iter().map(|k| (k, seen[&k].0, seen[&k].1)).collect()
}

/// Every map's rows in one: counts add up, the first position is the first map's.
fn merge(maps: Vec<Vec<Row>>) -> Vec<Row> {
    let mut all: HashMap<u32, (u32, [f32; 3])> = HashMap::new();
    for rows in maps {
        for (k, n, at) in rows {
            let e = all.entry(k).or_insert((0, at));
            e.0 += n;
        }
    }
    let mut out: Vec<Row> = all.into_iter().map(|(k, (n, at))| (k, n, at)).collect();
    out.sort_unstable_by_key(|r| r.0);
    out
}

fn cache_file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("chomp").join("world.bin"))
}

fn load(file: &PathBuf, stamp: &str) -> Option<Vec<Row>> {
    let b = std::fs::read(file).ok()?;
    let nl = b.iter().position(|&c| c == b'\n')?;
    if &b[..nl] != stamp.as_bytes() {
        return None;
    }
    let mut raw = Vec::new();
    flate2::read::ZlibDecoder::new(&b[nl + 1..]).read_to_end(&mut raw).ok()?;
    decode_rows(&raw)
}

fn decode_rows(raw: &[u8]) -> Option<Vec<Row>> {
    if raw.len() % 20 != 0 {
        return None;
    }
    let f = |c: &[u8]| f32::from_le_bytes(c.try_into().unwrap());
    Some(raw.chunks_exact(20).map(|c| (u32::from_le_bytes(c[..4].try_into().unwrap()), u32::from_le_bytes(c[4..8].try_into().unwrap()), [f(&c[8..12]), f(&c[12..16]), f(&c[16..20])])).collect())
}

fn encode_rows(rows: &[Row]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rows.len() * 20);
    for &(k, n, at) in rows {
        out.extend(k.to_le_bytes());
        out.extend(n.to_le_bytes());
        for v in at {
            out.extend(v.to_le_bytes());
        }
    }
    out
}

fn save(file: &PathBuf, stamp: &str, rows: &[Row]) -> std::io::Result<()> {
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    z.write_all(&encode_rows(rows))?;
    let mut out = format!("{stamp}\n").into_bytes();
    out.extend(z.finish()?);
    std::fs::write(file, out)
}

/// Placements per entry, by item index.
pub struct WorldCounts {
    count: Vec<u32>,
    first: HashMap<u32, [f32; 3]>,
    /// Entries with at least one placement.
    placed: usize,
}

impl WorldCounts {
    fn new(n: usize, rows: Vec<Row>) -> Self {
        let mut count = vec![0u32; n];
        let mut first = HashMap::with_capacity(rows.len());
        for (k, c, at) in rows {
            if let Some(slot) = count.get_mut(k as usize) {
                *slot = c;
                first.insert(k, at);
            }
        }
        let placed = first.len();
        WorldCounts { count, first, placed }
    }

    /// How many placements `item` has.
    pub fn count(&self, item: u32) -> u32 {
        self.count.get(item as usize).copied().unwrap_or(0)
    }

    /// Where the first of them is.
    pub fn first(&self, item: u32) -> Option<[f32; 3]> {
        self.first.get(&item).copied()
    }

    /// How many entries are placed at all.
    pub fn placed(&self) -> usize {
        self.placed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup() -> Lookup {
        // Entry 0 has a path hash; 1 and 2 share a name hash; 3 has the same path as 0;
        // 4 is only known by path, which archetype 50 gives; archetype 60 is an alias of 7's name.
        Lookup::new(
            [(0, Some(100), [7, 0]), (1, None, [8, 0]), (2, None, [0, 8]), (3, Some(100), [0, 0]), (4, Some(400), [0, 0])],
            HashMap::from([(60, 7)]),
            HashMap::from([(50, 400)]),
        )
    }

    #[test]
    fn path_hash_first_then_name() {
        let l = lookup();
        assert_eq!(l.find(100, 8), [0, 3]);
        assert_eq!(l.find(0, 8), [1, 2]);
        assert_eq!(l.find(999, 7), [0]);
        assert!(l.find(999, 0).is_empty());
        // Through the archetype sets: by path when no entry has the name, or by alias.
        assert_eq!(l.find(999, 50), [4]);
        assert_eq!(l.find(999, 60), [0]);
        assert!(l.find(999, 61).is_empty());
    }

    #[test]
    fn counts_and_first_position() {
        let l = lookup();
        let rows = tally(&l, [(100, 0, [1., 2., 3.]), (100, 0, [4., 5., 6.]), (0, 8, [7., 8., 9.])].into_iter());
        assert_eq!(rows, vec![(0, 2, [1., 2., 3.]), (3, 2, [1., 2., 3.]), (1, 1, [7., 8., 9.]), (2, 1, [7., 8., 9.])]);
    }

    #[test]
    fn maps_add_up_and_the_first_one_places() {
        let merged = merge(vec![vec![(5, 2, [1., 1., 1.])], vec![(5, 3, [9., 9., 9.]), (6, 1, [2., 2., 2.])]]);
        assert_eq!(merged, vec![(5, 5, [1., 1., 1.]), (6, 1, [2., 2., 2.])]);
        let w = WorldCounts::new(8, merged);
        assert_eq!((w.count(5), w.count(6), w.count(7), w.count(99)), (5, 1, 0, 0));
        assert_eq!((w.first(6), w.first(7), w.placed()), (Some([2., 2., 2.]), None, 2));
    }

    #[test]
    fn names_hash_like_the_maps() {
        assert_eq!(name_hash("a/b/prop_bench_01"), Some(crate::rpf9::joaat("prop_bench_01")));
        assert_eq!(name_hash("prop_bench_01.#dd"), Some(crate::rpf9::joaat("prop_bench_01")));
        assert_eq!(name_hash("98531060a2a91c59"), None);
        assert_eq!(name_hash(""), None);
    }

    #[test]
    fn rows_survive_the_cache_format() {
        let rows = vec![(1, 4, [0.5, -2., 3.25]), (9, 1, [0., 0., 0.])];
        assert_eq!(decode_rows(&encode_rows(&rows)), Some(rows));
        assert_eq!(decode_rows(&[0; 7]), None);
    }

    #[test]
    fn finds_maps_and_models() {
        assert!(is_map("resource 0x49 v2", "x"));
        assert!(is_map("binary", "a/b.ymap.#map"));
        assert!(!is_map("resource · drawable v1", "a"));
        assert!(is_model("resource · fragment v1") && !is_model("XML"));
    }
}
