//! Which entries cite which. The game's data names other entries by the
//! index's 64-bit path hash: map metadata (resource 0x49) its drawables,
//! collision and children, archetype sets (0x4a) each archetype's drawable,
//! textures and collision, PSO metadata its assets, and so on. Scanning
//! every data payload for those hashes gives, for any entry, where it is
//! used and what it uses, names or not.
//!
//! A full scan reads every data payload up to 4 MB (some 35 s cold), so the
//! result is cached beside the names, keyed by the index it was built from.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::PathBuf;

use rayon::prelude::*;

use crate::{EntryEncoding, Index, Kind, read_entry};

/// What a scan needs of the index, so the index itself can go.
pub struct Job {
    root: PathBuf,
    files: Vec<PathBuf>,
    items: Vec<Entry>,
    stamp: String,
}

struct Entry {
    hash: Option<u64>,
    file: u32,
    offset: u64,
    stored: u64,
    size: u64,
    scan: bool,
    encoding: Option<std::sync::Arc<EntryEncoding>>,
}

/// Payloads read for references, at most.
const LIMIT: u64 = 4 << 20;

impl Job {
    pub fn new(ix: &Index) -> Self {
        let items: Vec<_> = ix.items.iter().map(|i| Entry {
            hash: i.hash64, file: i.file, offset: i.offset, stored: i.stored, size: i.size,
            scan: matches!(i.kind, Kind::Data) && i.size <= LIMIT,
            encoding: i.encoding.clone(),
        }).collect();
        let mix = items.iter().fold(0u64, |a, i| a.rotate_left(5) ^ i.hash.unwrap_or(0) ^ i.offset);
        Job {
            root: ix.root.clone(),
            files: ix.files.clone(),
            stamp: format!("chomp refs v3 items={} files={} mix={mix:016x}", items.len(), ix.files.len()),
            items,
        }
    }

    /// The references, from the cache when it matches, else scanned (and cached).
    pub fn run(self) -> Refs {
        let file = cache_file();
        if let Some(pairs) = file.as_ref().and_then(|f| load(f, &self.stamp)) {
            return Refs::new(self.items.len(), pairs);
        }
        let pairs = self.scan();
        if let Some(f) = &file {
            let _ = save(f, &self.stamp, &pairs);
        }
        Refs::new(self.items.len(), pairs)
    }

    /// (citing entry, cited entry) pairs.
    fn scan(&self) -> Vec<(u32, u32)> {
        let by64: HashMap<u64, u32> = self.items.iter().enumerate().filter_map(|(k, i)| Some((i.hash?, k as u32))).collect();
        self.items
            .par_iter()
            .enumerate()
            .filter(|(_, i)| i.scan)
            .flat_map_iter(|(k, i)| {
                let mut out = Vec::new();
                let path = self.root.join(&self.files[i.file as usize]);
                let Ok(d) = read_entry(&path, i.offset, i.stored, i.size, i.encoding.as_deref()) else { return out };
                let mut seen = HashSet::new();
                // Hashes sit 4-aligned at least; small values are counts and offsets.
                for w in d.windows(8).step_by(4) {
                    let v = u64::from_le_bytes(w.try_into().unwrap());
                    if v > u32::MAX as u64 {
                        if let Some(&t) = by64.get(&v) {
                            if t != k as u32 && seen.insert(t) {
                                out.push((k as u32, t));
                            }
                        }
                    }
                }
                out
            })
            .collect()
    }
}

fn cache_file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("chomp").join("refs.bin"))
}

fn load(file: &PathBuf, stamp: &str) -> Option<Vec<(u32, u32)>> {
    let b = std::fs::read(file).ok()?;
    let nl = b.iter().position(|&c| c == b'\n')?;
    if &b[..nl] != stamp.as_bytes() {
        return None;
    }
    let mut raw = Vec::new();
    flate2::read::ZlibDecoder::new(&b[nl + 1..]).read_to_end(&mut raw).ok()?;
    Some(raw.chunks_exact(8).map(|c| (u32::from_le_bytes(c[..4].try_into().unwrap()), u32::from_le_bytes(c[4..].try_into().unwrap()))).collect())
}

fn save(file: &PathBuf, stamp: &str, pairs: &[(u32, u32)]) -> std::io::Result<()> {
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    for &(a, b) in pairs {
        z.write_all(&a.to_le_bytes())?;
        z.write_all(&b.to_le_bytes())?;
    }
    let mut out = format!("{stamp}\n").into_bytes();
    out.extend(z.finish()?);
    std::fs::write(file, out)
}

/// Both directions, by item index.
pub struct Refs {
    uses_at: Vec<u32>,
    uses: Vec<u32>,
    used_at: Vec<u32>,
    used: Vec<u32>,
}

/// Compressed rows: `at[i]..at[i + 1]` of `to` are item i's.
fn rows(n: usize, pairs: &[(u32, u32)], key: impl Fn(&(u32, u32)) -> (u32, u32)) -> (Vec<u32>, Vec<u32>) {
    let mut at = vec![0u32; n + 1];
    for p in pairs {
        let (k, _) = key(p);
        if (k as usize) < n {
            at[k as usize + 1] += 1;
        }
    }
    for i in 0..n {
        at[i + 1] += at[i];
    }
    let mut fill = at.clone();
    let mut to = vec![0u32; at[n] as usize];
    for p in pairs {
        let (k, v) = key(p);
        if (k as usize) < n {
            to[fill[k as usize] as usize] = v;
            fill[k as usize] += 1;
        }
    }
    (at, to)
}

impl Refs {
    pub fn new(n: usize, pairs: Vec<(u32, u32)>) -> Self {
        let (uses_at, uses) = rows(n, &pairs, |&(a, b)| (a, b));
        let (used_at, used) = rows(n, &pairs, |&(a, b)| (b, a));
        Refs { uses_at, uses, used_at, used }
    }

    /// The entries `item` cites.
    pub fn uses(&self, item: u32) -> &[u32] {
        let i = item as usize;
        self.uses_at.get(i + 1).map_or(&[], |&e| &self.uses[self.uses_at[i] as usize..e as usize])
    }

    /// The entries citing `item`.
    pub fn used_by(&self, item: u32) -> &[u32] {
        let i = item as usize;
        self.used_at.get(i + 1).map_or(&[], |&e| &self.used[self.used_at[i] as usize..e as usize])
    }

    pub fn len(&self) -> usize {
        self.uses.len()
    }

    pub fn is_empty(&self) -> bool {
        self.uses.is_empty()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn both_directions() {
        let r = super::Refs::new(4, vec![(0, 2), (1, 2), (0, 3)]);
        assert_eq!(r.uses(0), [2, 3]);
        assert_eq!(r.used_by(2), [0, 1]);
        assert!(r.used_by(0).is_empty());
        assert!(r.uses(9).is_empty());
    }
}
