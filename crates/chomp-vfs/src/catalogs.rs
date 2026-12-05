//! The catalogs: the small PSO files characters and vehicles are both
//! found in, read once for both.

use crate::characters::Characters;
use crate::pso::{Document, Value};
use crate::vehicles::Vehicle;
use crate::{Count, Index, Item};
use rayon::prelude::*;

/// Whether this entry is read as a catalog: the vehicles take the larger
/// ones, so their test covers the characters' too.
pub fn reads(i: &Item) -> bool {
    crate::vehicles::reads(i)
}

/// Reads each catalog once, adding its stored bytes to `count`, and hands its
/// index and root to `f`; the results come in catalog order.
pub(crate) fn each<T: Send>(ix: &Index, count: &Count, f: impl Fn(u32, &Value) -> T + Sync) -> Vec<T> {
    ix.items
        .par_iter()
        .enumerate()
        .filter(|(_, i)| reads(i))
        .filter_map(|(k, i)| {
            let file = ix.root.join(&ix.files[i.file as usize]);
            let data = crate::read_stored(&file, i.offset, i.stored).ok().and_then(|raw| crate::decode(&raw, i.size).ok());
            count.add(i.stored);
            let root = data.as_deref().and_then(Document::parse).and_then(|d| d.root())?;
            Some(f(k as u32, &root))
        })
        .collect()
}

/// The characters and vehicles of the installation, reading each catalog
/// once and adding its stored bytes to `count`.
pub fn find(ix: &Index, count: &Count) -> (Characters, Vec<Vehicle>) {
    let (characters, vehicles) = rayon::join(|| crate::characters::Scan::new(ix), || crate::vehicles::Scan::new(ix));
    let found = each(ix, count, |k, root| (characters.file(ix, k, root), vehicles.file(ix, k, root)));
    let (entries, listed): (Vec<_>, Vec<_>) = found.into_iter().unzip();
    (characters.finish(ix, entries.into_iter().flatten().collect()), crate::vehicles::finish(listed.into_iter().flatten().collect()))
}
