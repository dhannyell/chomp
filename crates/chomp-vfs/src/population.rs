//! Population profiles and the model compositions they reference.

use crate::pso::{Document, Value};
use crate::{Index, Names, rpf9};
use std::collections::{HashMap, HashSet};

const PATH: &str = "data/ai/poppedprofiles";
const ROOT: u32 = 0x0617_a7e1;
const PROFILES: u32 = 0xa840_7c78;
const PROFILE: u32 = 0x2b83_6cda;
const MODEL: u32 = 0x0aeb_2d86;
const OUTFIT_OPTIONS: u32 = 0x7835_5e6e;
const OUTFIT_TABLE: u32 = 0x2433_6034;
const OUTFIT_ROOT: u32 = 0x890a_ca98;
const OUTFIT_MODELS: u32 = 0xa0da_b8b2;
const OUTFIT_ALIAS: u32 = 0xfee1_82a6;
const WARDROBE_OUTFIT: u32 = 0xfc7e_aa76;

pub struct Profile {
    pub hash: u32,
    pub name: Option<String>,
    /// Explicit outfit options, in the order the profile lists them.
    pub outfits: Vec<u32>,
    pub outfit_options: usize,
}

pub struct ModelProfiles {
    pub composition: u32,
    pub hash64: u64,
    pub hash32: Option<u32>,
    pub profiles: Vec<Profile>,
}

fn outfit_aliases(ix: &Index) -> HashMap<u32, HashMap<u32, u32>> {
    let root = ix.items.iter().filter(|i| i.format.contains("PSO") && i.hash == Some(OUTFIT_TABLE)).find_map(|item| {
        let file = ix.root.join(&ix.files[item.file as usize]);
        let raw = crate::read_stored(&file, item.offset, item.stored).ok()?;
        let data = crate::decode(&raw, item.size).ok()?;
        Document::parse(&data)?.root().filter(|root| root.type_name() == Some(OUTFIT_ROOT))
    });
    let Some(root) = root else { return HashMap::new() };
    root.get(OUTFIT_MODELS).map(Value::map).unwrap_or_default().iter().filter_map(|(model, list)| {
        let model = model.int()? as u32;
        let aliases = list.list().iter().filter_map(|entry| {
            let alias = entry.get(OUTFIT_ALIAS)?.int()? as u32;
            let outfit = entry.get(WARDROBE_OUTFIT)?.int()? as u32;
            (alias != 0 && outfit != 0).then_some((alias, outfit))
        }).collect();
        Some((model, aliases))
    }).collect()
}

/// The resource index of each composition, with its profiles from the PSO.
pub fn find(ix: &Index) -> HashMap<u32, ModelProfiles> {
    let path_hash = rpf9::joaat(PATH);
    let path_hash64 = rpf9::hash64(PATH);
    let mut records = HashMap::<u64, Vec<(u32, Option<String>, Vec<u32>)>>::new();
    let mut seen = HashSet::new();
    let mut names = None;
    for item in ix.items.iter().filter(|item| {
        item.format.contains("PSO") && (item.name.eq_ignore_ascii_case(PATH)
            || item.hash == Some(path_hash) || item.hash64 == Some(path_hash64))
    }) {
        let file = ix.root.join(&ix.files[item.file as usize]);
        let Some(data) = crate::read_stored(&file, item.offset, item.stored).ok()
            .and_then(|raw| crate::decode(&raw, item.size).ok()) else { continue };
        let Some(root) = Document::parse(&data).and_then(|doc| doc.root()) else { continue };
        if root.type_name() != Some(ROOT) {
            continue;
        }
        let names = names.get_or_insert_with(|| Names::load(&Names::default_dirs()));
        for (key, entry) in root.get(PROFILES).map(Value::map).unwrap_or_default() {
            let Some(hash) = key.int().and_then(|n| u32::try_from(n).ok()).filter(|&n| n != 0) else { continue };
            let Some(model) = entry.get(MODEL).and_then(Value::int).filter(|&n| n != 0) else { continue };
            if entry.type_name() != Some(PROFILE) || !seen.insert((model, hash)) {
                continue;
            }
            let name = names.get(Some(hash), None).map(str::to_owned);
            let options = entry.get(OUTFIT_OPTIONS).map(Value::list).unwrap_or_default().iter()
                .filter_map(|option| option.int().and_then(|n| u32::try_from(n).ok())).collect();
            records.entry(model).or_default().push((hash, name, options));
        }
    }
    if records.is_empty() {
        return HashMap::new();
    }
    let aliases = outfit_aliases(ix);
    ix.items.iter().enumerate().filter_map(|(index, item)| {
        let hash64 = item.hash64?;
        if !item.format.starts_with("resource 0x71 ") {
            return None;
        }
        let model_aliases = item.hash.and_then(|hash| aliases.get(&hash));
        let mut profiles: Vec<_> = records.remove(&hash64)?.into_iter().map(|(hash, name, options)| {
            let mut added = HashSet::new();
            let outfits = options.iter().filter_map(|option| model_aliases?.get(option).copied())
                .filter(|outfit| added.insert(*outfit)).collect();
            Profile { hash, name, outfits, outfit_options: options.len() }
        }).collect();
        profiles.sort_unstable_by_key(|p| (p.outfits.is_empty(), p.hash));
        let composition = index as u32;
        Some((composition, ModelProfiles { composition, hash64, hash32: item.hash, profiles }))
    }).collect()
}
