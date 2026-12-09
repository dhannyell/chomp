//! Every part the game dresses its people in, by body rig and slot category:
//! what its shops and barbers can put on someone, not only what a character
//! wears somewhere in the story.
//!
//! A composition belongs to a ped whose catalog row names the body rig it is
//! built on (a shared fragment); a part fits a rig when a composition of that
//! rig wears it.

use crate::data::Library;
use chomp_vfs::characters::{Character, Worn, CATEGORY_BEARD, CATEGORY_HAIR};
use std::collections::HashMap;

/// One part a category offers.
#[derive(Clone)]
pub struct Piece {
    pub worn: Worn,
    /// Its finest drawable's name, and a short label made from it.
    pub name: String,
    pub label: String,
    /// One of the character's own compositions offers it.
    pub own: bool,
}

/// The parts of one slot category.
#[derive(Clone)]
pub struct Category {
    pub id: u32,
    pub label: String,
    pub pieces: Vec<Piece>,
}

#[derive(Default)]
pub struct Wardrobe {
    /// The body rig of each composition (entry) whose ped names one.
    rig_of: HashMap<u32, u64>,
    /// Each rig's categories.
    by_rig: HashMap<u64, Vec<Category>>,
}

impl Wardrobe {
    /// Reads every composition once, in parallel.
    pub fn build(lib: &Library) -> Self {
        use rayon::prelude::*;
        let comps: Vec<u32> = lib.assets.iter().enumerate().filter(|(_, a)| a.format.starts_with("resource 0x71 ")).map(|(k, _)| k as u32).collect();
        let read: Vec<(u32, Vec<Worn>)> = comps
            .par_iter()
            .filter_map(|&k| {
                let a = lib.assets.get(k as usize)?;
                let raw = chomp_vfs::read_stored(&lib.file_path(a), a.offset, a.stored).ok()?;
                let data = chomp_vfs::decode(&raw, a.size).ok()?;
                Some((k, chomp_vfs::characters::slot_options(&data)))
            })
            .collect();
        let mut rig_of = HashMap::new();
        for c in &lib.characters.list {
            let Some(ped) = c.ped.filter(|p| p.human && p.fragment != 0) else { continue };
            for &k in &c.compositions {
                rig_of.insert(k, ped.fragment);
            }
        }
        let mut worn_on: HashMap<u64, HashMap<u64, Worn>> = HashMap::new();
        for (k, options) in read {
            let Some(&rig) = rig_of.get(&k) else { continue };
            let parts = worn_on.entry(rig).or_default();
            for w in options {
                parts.entry(w.key).or_insert(w);
            }
        }
        let by_rig = worn_on.into_iter().map(|(rig, parts)| (rig, shelves(lib, parts.into_values()))).collect();
        Self { rig_of, by_rig }
    }

    /// The body rig a character is built on: its ped row's, else its
    /// compositions'.
    pub fn rig_of(&self, c: &Character) -> Option<u64> {
        c.ped.filter(|p| p.human && p.fragment != 0).map(|p| p.fragment).or_else(|| c.compositions.iter().find_map(|k| self.rig_of.get(k).copied()))
    }

    pub fn categories(&self, rig: u64) -> &[Category] {
        self.by_rig.get(&rig).map_or(&[], Vec::as_slice)
    }
}

/// Parts grouped by category: hair and beards first, then by name; in each,
/// by label.
pub fn shelves(lib: &Library, parts: impl IntoIterator<Item = Worn>) -> Vec<Category> {
    let mut by_category: HashMap<u32, Vec<(Worn, String)>> = HashMap::new();
    for w in parts {
        let Some(name) = lib.characters.entry(w.key).and_then(|(_, lods)| lods.first()).and_then(|&k| lib.assets.get(k as usize)).map(|a| a.name.to_string()) else {
            continue;
        };
        // The stand-in a slot switches to when other clothes hide it.
        if name.to_ascii_lowercase().contains("scextrahiddenpoly") {
            continue;
        }
        by_category.entry(w.category).or_default().push((w, name));
    }
    let mut out: Vec<Category> = by_category
        .into_iter()
        .map(|(id, parts)| {
            let name = chomp_vfs::characters::category_name(id, parts.iter().map(|p| p.1.as_str())).unwrap_or_else(|| common_start(parts.iter().map(|p| p.1.as_str())));
            let stem = stem(&name, parts.iter().map(|p| p.1.as_str()));
            let mut pieces: Vec<Piece> = parts.into_iter().map(|(worn, name)| Piece { label: crate::app::format_slot_label(&name, &stem), worn, name, own: false }).collect();
            pieces.sort_by(|a, b| a.label.cmp(&b.label).then(a.name.cmp(&b.name)));
            number_repeats(&mut pieces);
            Category { id, label: title(&name), pieces }
        })
        .collect();
    let rank = |c: &Category| match c.id {
        CATEGORY_HAIR => 0,
        CATEGORY_BEARD => 1,
        _ => 2,
    };
    out.sort_by(|a, b| rank(a).cmp(&rank(b)).then(a.label.cmp(&b.label)));
    out
}

/// The longest start of a word nearly all the names share (at least three
/// letters), for a category whose name its hash does not give away.
fn common_start<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let mut count: HashMap<&str, usize> = HashMap::new();
    let mut total = 0;
    for name in names {
        total += 1;
        let mut starts: Vec<&str> = name.split('_').filter(|w| w.len() >= 3 && w.bytes().all(|b| b.is_ascii_lowercase())).flat_map(|w| (3..=w.len()).map(move |n| &w[..n])).collect();
        starts.sort_unstable();
        starts.dedup();
        for s in starts {
            *count.entry(s).or_default() += 1;
        }
    }
    // Shared by four in five, longest first; ties to the commonest.
    count
        .into_iter()
        .filter(|(_, n)| *n * 5 >= total * 4)
        .max_by(|a, b| a.0.len().cmp(&b.0.len()).then(a.1.cmp(&b.1)).then(b.0.cmp(a.0)))
        .map_or_else(|| "?".into(), |(s, _)| s.to_string())
}

/// The form of a category's name the parts' words start with: the one most
/// of them use, the longer on a tie ("shoes" in "shoessneakers", "tanktop"
/// in "tanktopsports").
fn stem<'a>(name: &str, names: impl Iterator<Item = &'a str>) -> String {
    let names: Vec<&str> = names.collect();
    let forms = [Some(name), name.strip_suffix('s'), name.strip_suffix("es")];
    let uses = |f: &str| names.iter().filter(|n| n.split('_').any(|w| w.starts_with(f))).count();
    forms.into_iter().flatten().max_by(|a, b| uses(a).cmp(&uses(b)).then(a.len().cmp(&b.len()))).unwrap_or(name).to_string()
}

fn title(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// Same labels get a number each.
fn number_repeats(pieces: &mut [Piece]) {
    let mut count: HashMap<String, usize> = HashMap::new();
    for p in pieces.iter() {
        *count.entry(p.label.clone()).or_default() += 1;
    }
    let mut seen: HashMap<String, usize> = HashMap::new();
    for p in pieces.iter_mut() {
        if count[&p.label] > 1 {
            let n = seen.entry(p.label.clone()).or_default();
            *n += 1;
            p.label = format!("{} ({n})", p.label);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_category_without_a_known_name_takes_the_start_its_parts_share() {
        assert_eq!(common_start(["watchsports_a1_000", "watchsmart_a1_001", "x_watchdress_a1_000"].into_iter()), "watch");
    }

    #[test]
    fn the_stem_is_the_form_the_names_use() {
        assert_eq!(stem("hats", ["hatfedora_a1_000"].into_iter()), "hat");
        assert_eq!(stem("shoes", ["shoessneakers_a1_000"].into_iter()), "shoes");
        assert_eq!(stem("hair", ["hairbob_a1_000"].into_iter()), "hair");
        assert_eq!(stem("necklaces", ["necklacependant_a1_000"].into_iter()), "necklace");
        assert_eq!(stem("tanktops", ["tanktopsports_a1_000", "tanktopcasual_a1_000"].into_iter()), "tanktop");
    }
}
