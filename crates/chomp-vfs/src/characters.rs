//! Characters, found in the game's own data: nothing here names one.
//!
//! The parts of characters are listed in catalogs, PSO metadata whose maps
//! hold, per part, the 64-bit hashes of its drawables (its levels of detail)
//! and lists of tags. A part's name starts with the name of the character it
//! belongs to, and one of its tags is the JOAAT of a prefix of that name
//! ("cs_danny_head" for "cs_danny_head_mr1_lat_000_m_full"). From that
//! prefix the character is:
//! - the prefix and the numbers after it, when numbers follow
//!   ("player_story000" + "_01");
//! - else the prefix without its last word, when that word ends prefixes of
//!   other characters too, so names a kind of part ("cs_danny" + "head");
//! - else the prefix itself ("crm_dog_boxer"), unless the prefix without
//!   its last word is a character by the rules above (a kind of part only
//!   one character has).
//!
//! A part's kind is the word after the character's name.
//!
//! Bare skin (arms and hands, legs and feet) is shared by everyone of a body
//! type: parts tagged "skin" and "bodyparts" that are no one's, named
//! "<kind>_<body type>_..." ("hand_mr1_000_nude_cull"). A character's body
//! type is the word after the kind in its own parts' names; each such kind
//! it lacks is added, in its plainest ("nude") variant.
//!
//! A character may also have a composition: a resource named the JOAAT of
//! its name, a resident PSO whose root holds slots and outfits. A slot
//! (`f795e8ba`) has an id, the id of the slot it overrides, and records
//! (`37e52277`) of a state and the catalog key of a part. An outfit lists
//! (state, id) pairs whose ids are slots or other outfits. The default
//! outfit is the first that no other outfit includes; a slot gives the part
//! of its record in the asked state, else the part its overridden slot
//! gives. See [`outfit`].
//!
//! Clothes hide what is under them: a record also names its part's group
//! (the bare feet, the hands, a full-body suit) and maps groups to 256-bit
//! sets of the body regions it hides in them. A part can also be left
//! without regions of itself. A vertex has a region for each
//! ([`crate::mesh::Mesh::regions`]).

use crate::pso::{Document, Value};
use crate::{Index, Kind};
use std::collections::{HashMap, HashSet};

const PED_CATALOG: u32 = 0x0160_bc2b;
const PED_CATALOG_ROOT: u32 = 0xdd77_771e;
const PED_LIST: u32 = 0x5a24_736f;
const PED_ID: u32 = 0xacec_22be;
const PED_MODEL: u32 = 0xe91f_a78e;
const PED_FRAGMENT: u32 = 0x9312_4ebd;
const PED_SUPER_LOD_TYPE: u32 = 0x33c6_0b50;

/// High-level character group derived from the game's naming conventions and `poppedprofiles`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CharacterGroup {
    Player,
    Story,
    Animals,
    Population,
    Parts,
    Other,
}

impl CharacterGroup {
    pub const ALL: [Self; 6] = [
        Self::Player,
        Self::Story,
        Self::Animals,
        Self::Population,
        Self::Parts,
        Self::Other,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Player => "Playable",
            Self::Story => "Story & missions",
            Self::Animals => "Animals",
            Self::Population => "Population",
            Self::Parts => "Parts & heads",
            Self::Other => "Uncategorized",
        }
    }
}

/// Biological class of an animal character, derived from the `cr<x>_` prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnimalClass {
    Birds,
    Mammals,
    Fish,
    Reptiles,
    Amphibians,
    Crustaceans,
    Insects,
}

impl AnimalClass {
    pub const ALL: [Self; 7] = [
        Self::Birds,
        Self::Mammals,
        Self::Fish,
        Self::Reptiles,
        Self::Amphibians,
        Self::Crustaceans,
        Self::Insects,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Birds => "Birds",
            Self::Mammals => "Mammals",
            Self::Fish => "Fish",
            Self::Reptiles => "Reptiles",
            Self::Amphibians => "Amphibians",
            Self::Crustaceans => "Crustaceans",
            Self::Insects => "Insects",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        let l = name.to_ascii_lowercase();
        if l.starts_with("crb_") {
            Some(Self::Birds)
        } else if l.starts_with("crm_") {
            Some(Self::Mammals)
        } else if l.starts_with("crf_") {
            Some(Self::Fish)
        } else if l.starts_with("crr_") {
            Some(Self::Reptiles)
        } else if l.starts_with("cra_") {
            Some(Self::Amphibians)
        } else if l.starts_with("crc_") {
            Some(Self::Crustaceans)
        } else if l.starts_with("cri_") {
            Some(Self::Insects)
        } else {
            None
        }
    }
}

/// Classifies a character assembly by naming convention and presence in `poppedprofiles`.
pub fn classify(name: &str, in_population: bool) -> (CharacterGroup, Option<AnimalClass>) {
    let l = name.to_ascii_lowercase();
    if l.starts_with("player_") {
        return (CharacterGroup::Player, None);
    }
    if let Some(cls) = AnimalClass::from_name(&l) {
        return (CharacterGroup::Animals, Some(cls));
    }
    if l.starts_with("cs_") || l.starts_with("ex_") || l.starts_with("u_m_") || l.starts_with("u_f_") {
        return (CharacterGroup::Story, None);
    }
    if l.starts_with("head_") || matches!(l.as_str(), "head" | "eyes" | "teeth" | "gore" | "gorehinv" | "canvas") {
        return (CharacterGroup::Parts, None);
    }
    if in_population || l.starts_with("a_m_") || l.starts_with("a_f_") || l.starts_with("g_m_") || l.starts_with("g_f_") || l.starts_with("ag_") || l.starts_with("s_m_") || l.starts_with("s_f_") {
        return (CharacterGroup::Population, None);
    }
    (CharacterGroup::Other, None)
}

/// A part of a character: one drawable per level of detail.
#[derive(Debug, Clone)]
pub struct Part {
    /// The entries (index items) of its levels of detail, finest first.
    pub lods: Vec<u32>,
    /// The word after the character's name ("head", "pantsjeans").
    pub kind: String,
    /// Shared by everyone of the character's body type (bare skin).
    pub shared: bool,
}

#[derive(Debug, Clone)]
pub struct Character {
    pub name: String,
    pub parts: Vec<Part>,
    /// A name that is also a kind of other characters' parts ("head"):
    /// a shared pool of parts, not someone.
    pub pool: bool,
    /// Resources named as it is (index items), one of which may be its
    /// composition.
    pub compositions: Vec<u32>,
    pub ped: Option<PedRecord>,
}

#[derive(Debug, Clone, Copy)]
pub struct PedRecord {
    pub hash: u32,
    pub catalog: u32,
    pub human: bool,
    /// The fragment (rig) its row names: a human's is the body rig it shares.
    pub fragment: u64,
}

#[derive(Debug, Default)]
pub struct Characters {
    pub list: Vec<Character>,
    /// Character of each entry that is one of their parts' drawables.
    by_item: HashMap<u32, u32>,
    /// Every catalog entry by its key: its name and drawables.
    by_key: HashMap<u64, (String, Vec<u32>)>,
    /// Every catalog entry's tags, by its key.
    tags_by_key: HashMap<u64, Vec<u32>>,
    /// The collision volumes (fragments) of parts, by the tag that names
    /// them in a part's tags.
    bounds: HashMap<u32, u32>,
    /// Every drawable by its 64-bit name hash.
    drawables: HashMap<u64, u32>,
}

impl Characters {
    /// The character an entry is a part of.
    pub fn of(&self, item: u32) -> Option<&Character> {
        self.by_item.get(&item).map(|&c| &self.list[c as usize])
    }

    /// A catalog entry's tags (JOAATs), by its key.
    pub fn tags(&self, key: u64) -> &[u32] {
        self.tags_by_key.get(&key).map_or(&[], Vec::as_slice)
    }

    /// The fragments holding a catalog entry's collision volumes (what
    /// strand hair rests against): those its tags name.
    pub fn bounds(&self, key: u64) -> Vec<u32> {
        self.tags(key).iter().filter_map(|t| self.bounds.get(t).copied()).collect()
    }

    /// A drawable by its 64-bit name hash, as [`Worn::cut`] names it.
    pub fn drawable(&self, hash: u64) -> Option<u32> {
        self.drawables.get(&hash).copied()
    }

    /// A catalog entry's name and drawables, by its key.
    pub fn entry(&self, key: u64) -> Option<(&str, &[u32])> {
        self.by_key.get(&key).map(|(n, l)| (n.as_str(), l.as_slice()))
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Indexes the ped catalog independently of references from population profiles.
    pub fn add_ped_catalog(&mut self, ix: &Index) {
        let human_lod = crate::rpf9::joaat("slod_human") as u64;
        let Some((catalog, rows)) = ix.items.iter().enumerate()
            .filter(|(_, item)| item.hash == Some(PED_CATALOG) && item.format.contains("PSO"))
            .find_map(|(index, item)| {
                let file = ix.root.join(&ix.files[item.file as usize]);
                let data = item.read(&file).ok()?;
                let root = Document::parse(&data)?.root()?;
                (root.type_name() == Some(PED_CATALOG_ROOT)).then_some(())?;
                let rows = root.get(PED_LIST)?.list().iter().filter_map(|row| {
                    let id = u32::try_from(row.get(PED_ID)?.int()?).ok()?;
                    let model = row.get(PED_MODEL).and_then(Value::int).filter(|&hash| hash != 0);
                    let fragment = row.get(PED_FRAGMENT).and_then(Value::int).filter(|&hash| hash != 0);
                    let human = row.get(PED_SUPER_LOD_TYPE).and_then(Value::int) == Some(human_lod);
                    Some((id, model, fragment, human))
                }).collect::<Vec<_>>();
                (!rows.is_empty()).then_some((index as u32, rows))
            }) else { return };

        let models: HashSet<_> = rows.iter().filter_map(|&(_, model, _, _)| model).collect();
        let mut plans = HashMap::new();
        let mut fragments = HashMap::new();
        for (id, item) in ix.items.iter().enumerate() {
            let Some(hash) = item.hash64.filter(|hash| models.contains(hash)) else { continue };
            if item.format.starts_with("resource 0x71 ") {
                plans.entry(hash).or_insert(id as u32);
            } else if item.format.starts_with("resource · fragment ") {
                fragments.entry(hash).or_insert(id as u32);
            }
        }
        let mut by_name: HashMap<_, _> = self.list.iter().enumerate().filter(|(_, c)| !c.pool)
            .map(|(index, c)| (crate::rpf9::joaat(&c.name), index)).collect();
        let catalog_ids: HashSet<_> = rows.iter().map(|&(hash, _, _, _)| hash).collect();
        let mut seen = HashSet::new();
        for (hash, model, fragment, human) in rows {
            if !seen.insert(hash) {
                continue;
            }
            let plan = model.and_then(|id| plans.get(&id).copied());
            // A human ped can reference the shared body rig in this field.
            // Only use the fragment as geometry when it is the ped's own model.
            let own_fragment = model.filter(|&id| Some(id) == fragment)
                .and_then(|id| fragments.get(&id).copied());
            let named_entry = plan.into_iter().chain(own_fragment)
                .map(|id| &ix.items[id as usize].name)
                .find(|name| !name.bytes().all(|c| c.is_ascii_hexdigit()));
            let existing = by_name.remove(&hash).or_else(|| {
                let name_hash = crate::rpf9::joaat(named_entry?);
                (!catalog_ids.contains(&name_hash)).then(|| by_name.remove(&name_hash)).flatten()
            });
            let index = existing.unwrap_or_else(|| {
                let name = named_entry.cloned().unwrap_or_else(|| format!("ped_{hash:08x}"));
                self.list.push(Character { name, parts: Vec::new(), pool: false, compositions: Vec::new(), ped: None });
                self.list.len() - 1
            });
            let composed_parts = if let Some(plan) = plan.filter(|_| !human) {
                let item = &ix.items[plan as usize];
                let file = ix.root.join(&ix.files[item.file as usize]);
                item.read(&file).ok()
                    .map_or_else(Vec::new, |data| self.outfit_parts(&data))
            } else {
                Vec::new()
            };
            let character = &mut self.list[index];
            character.ped = Some(PedRecord { hash, catalog, human, fragment: fragment.unwrap_or(0) });
            if let Some(plan) = plan {
                character.compositions.retain(|&id| id != plan);
                character.compositions.insert(0, plan);
                self.by_item.entry(plan).or_insert(index as u32);
            }
            if !composed_parts.is_empty() {
                for &lod in composed_parts.iter().flat_map(|part| &part.lods) {
                    self.by_item.entry(lod).or_insert(index as u32);
                }
                character.parts = composed_parts;
            } else if let Some(fragment) = own_fragment.filter(|_| character.parts.is_empty()) {
                character.parts.push(Part { lods: vec![fragment], kind: String::new(), shared: false });
                self.by_item.entry(fragment).or_insert(index as u32);
            }
        }
    }

    fn outfit_parts(&self, data: &[u8]) -> Vec<Part> {
        outfit(data).into_iter().filter(|part| !part.first_person).filter_map(|part| {
            let (_, lods) = self.entry(part.key)?;
            Some(Part { lods: lods.to_vec(), kind: String::new(), shared: false })
        }).collect()
    }

    /// Gives profile-backed human compositions their own assembly when the
    /// part catalogs did not identify them by name.
    pub fn add_population_models(&mut self, ix: &Index, models: &HashMap<u32, crate::population::ModelProfiles>) {
        let mut ids: Vec<_> = models.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            if self.by_item.contains_key(&id) {
                continue;
            }
            let item = &ix.items[id as usize];
            let file = ix.root.join(&ix.files[item.file as usize]);
            let Some(data) = item.read(&file).ok() else { continue };
            if Document::resident(&data).and_then(|doc| doc.root()).and_then(|root| root.type_name()) != Some(0x8dcb_4cf5) {
                continue;
            }
            let parts = self.outfit_parts(&data);
            if parts.is_empty() {
                continue;
            }
            let model = &models[&id];
            let name = if item.name.bytes().all(|c| c.is_ascii_hexdigit()) {
                model.hash32.map_or_else(|| format!("ped_{:016x}", model.hash64), |h| format!("ped_{h:08x}"))
            } else {
                item.name.clone()
            };
            self.by_item.insert(id, self.list.len() as u32);
            self.list.push(Character { name, parts, pool: false, compositions: vec![id], ped: None });
        }
    }
}

/// Catalogs are small; payloads above this are not read.
const LIMIT: u64 = 4 << 20;

/// A catalog entry: its drawables and tags.
pub(crate) struct Entry {
    key: u64,
    lods: Vec<u32>,
    tags: HashSet<u32>,
}

/// Every integer in lists that are values of maps: the tags.
fn tags(v: &Value, out: &mut HashSet<u32>) {
    for (_, value) in v.map() {
        for t in value.list() {
            if let Some(t) = t.int().filter(|&t| t <= u32::MAX as u64) {
                out.insert(t as u32);
            }
        }
    }
}

/// The entries of maps whose values hold drawable hashes.
fn entries(v: &Value, drawables: &HashMap<u64, u32>, out: &mut Vec<Entry>) {
    match v {
        Value::Struct(_, fields) => fields.iter().for_each(|(_, x)| entries(x, drawables, out)),
        Value::List(l) => l.iter().for_each(|x| entries(x, drawables, out)),
        Value::Map(m) => {
            for (k, value) in m {
                if let Value::Struct(_, fields) = value {
                    let lods: Vec<u32> = fields.iter().filter_map(|(_, x)| drawables.get(&x.int()?).copied()).collect();
                    if !lods.is_empty() {
                        let mut t = HashSet::new();
                        fields.iter().for_each(|(_, x)| tags(x, &mut t));
                        if !t.is_empty() {
                            out.push(Entry { key: k.int().unwrap_or(0), lods, tags: t });
                            continue;
                        }
                    }
                }
                entries(value, drawables, out);
            }
        }
        _ => {}
    }
}

fn is_drawable(format: &str) -> bool {
    format.contains("resource 0x4 ")
}

/// A name the index made from a hash, not one the game gave.
fn unnamed(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether [`find`] looks at this entry.
fn reads(i: &crate::Item) -> bool {
    matches!(i.kind, Kind::Data) && i.format.contains("PSO") && i.size <= LIMIT
}

/// Reads every catalog of the installation.
pub fn find(ix: &Index) -> Characters {
    let scan = Scan::new(ix);
    let found = crate::catalogs::each(ix, &crate::Count::default(), |k, root| scan.file(ix, k, root));
    scan.finish(ix, found)
}

/// What finding characters needs while the catalogs are read.
pub(crate) struct Scan {
    drawables: HashMap<u64, u32>,
    fragments: HashMap<u64, u32>,
}

/// What one catalog gives: part entries, and collision volumes by tag.
#[derive(Default)]
pub(crate) struct Found {
    entries: Vec<Entry>,
    bounds: Vec<(u32, u32)>,
}

/// Maps whose values each name a fragment: collision volumes by tag.
fn bounds(v: &Value, fragments: &HashMap<u64, u32>, out: &mut Vec<(u32, u32)>) {
    match v {
        Value::Struct(_, fields) => fields.iter().for_each(|(_, x)| bounds(x, fragments, out)),
        Value::List(l) => l.iter().for_each(|x| bounds(x, fragments, out)),
        Value::Map(m) => {
            for (k, value) in m {
                let Value::Struct(_, fields) = value else { continue };
                let Some(tag) = k.int().filter(|&t| t <= u32::MAX as u64) else { continue };
                if let Some(&f) = fields.iter().find_map(|(_, x)| fragments.get(&x.int()?)) {
                    out.push((tag as u32, f));
                }
            }
        }
        _ => {}
    }
}

impl Scan {
    pub(crate) fn new(ix: &Index) -> Self {
        let of = |pick: &dyn Fn(&str) -> bool| ix.items.iter().enumerate().filter(|(_, i)| pick(&i.format)).filter_map(|(k, i)| Some((i.hash64?, k as u32))).collect();
        Self { drawables: of(&is_drawable), fragments: of(&|f: &str| f.contains("fragment")) }
    }

    /// The characters' entries in catalog `k`, whose root is `root`.
    pub(crate) fn file(&self, ix: &Index, k: u32, root: &Value) -> Found {
        let mut out = Found::default();
        if reads(&ix.items[k as usize]) {
            entries(root, &self.drawables, &mut out.entries);
            bounds(root, &self.fragments, &mut out.bounds);
        }
        out
    }

    /// The characters from the entries of every catalog, in catalog order.
    pub(crate) fn finish(&self, ix: &Index, found: Vec<Found>) -> Characters {
        let bounds: HashMap<u32, u32> = found.iter().flat_map(|f| f.bounds.iter().copied()).collect();
        let found: Vec<Entry> = found.into_iter().flat_map(|f| f.entries).collect();
        let named: Vec<(String, Entry)> = found.into_iter().map(|e| (ix.items[e.lods[0] as usize].name.clone(), e)).collect();
        let by_key = named.iter().filter(|(_, e)| e.key != 0).map(|(n, e)| (e.key, (n.clone(), e.lods.clone()))).collect();
        let tags_by_key = named.iter().filter(|(_, e)| e.key != 0).map(|(_, e)| {
            let mut t: Vec<u32> = e.tags.iter().copied().collect();
            t.sort_unstable();
            (e.key, t)
        }).collect();
        let mut out = group(named);
        out.bounds = bounds;
        out.drawables.clone_from(&self.drawables);
        out.by_key = by_key;
        out.tags_by_key = tags_by_key;
        let by_hash: HashMap<u32, usize> = out.list.iter().enumerate().filter(|(_, c)| !c.pool).map(|(k, c)| (crate::rpf9::joaat(&c.name), k)).collect();
        for (k, i) in ix.items.iter().enumerate() {
            if let Some(&c) = i.hash.and_then(|h| by_hash.get(&h)) {
                if i.format.starts_with("resource ") && !is_drawable(&i.format) {
                    out.list[c].compositions.push(k as u32);
                    // Found by its composition too, not only by its parts.
                    out.by_item.entry(k as u32).or_insert(c as u32);
                }
            }
        }
        out.link_wearers(ix);
        out
    }
}

impl Characters {
    /// Gives each set of parts with no composition of its own (a cutscene
    /// character's clothes, named apart from who wears them) the
    /// compositions that wear two or more of them, those wearing the most
    /// first. Compositions are found as those the named ones are: resources
    /// of the same layout.
    fn link_wearers(&mut self, ix: &Index) {
        use rayon::prelude::*;
        let orphans: Vec<usize> = (0..self.list.len()).filter(|&c| !self.list[c].pool && self.list[c].compositions.is_empty()).collect();
        let read = |i: &crate::Item| i.read(&ix.root.join(&ix.files[i.file as usize])).ok();
        // The layouts of named compositions that do dress someone.
        let named: Vec<&crate::Item> = self.list.iter().flat_map(|c| &c.compositions).map(|&k| &ix.items[k as usize]).collect();
        let layouts: HashSet<&str> = named.par_iter()
            .filter(|i| read(i).is_some_and(|data| !outfit(&data).is_empty()))
            .map(|i| i.format.as_str())
            .collect();
        if orphans.is_empty() || layouts.is_empty() {
            return;
        }
        let mut owner: HashMap<u32, usize> = HashMap::new();
        for &c in &orphans {
            for &lod in self.list[c].parts.iter().filter(|p| !p.shared).flat_map(|p| &p.lods) {
                owner.insert(lod, c);
            }
        }
        // Each composition with the orphans it wears parts of, and how many.
        let worn: Vec<(u32, HashMap<usize, usize>)> = ix.items.par_iter().enumerate()
            .filter(|(_, i)| layouts.contains(i.format.as_str()))
            .filter_map(|(k, i)| {
                let data = read(i)?;
                let mut counts: HashMap<usize, usize> = HashMap::new();
                let mut seen = HashSet::new();
                for w in outfit(&data) {
                    let Some((_, lods)) = self.entry(w.key) else { continue };
                    if let Some(&c) = lods.iter().find_map(|l| owner.get(l)) {
                        if seen.insert(w.key) {
                            *counts.entry(c).or_default() += 1;
                        }
                    }
                }
                (!counts.is_empty()).then_some((k as u32, counts))
            })
            .collect();
        let mut wearers: HashMap<usize, Vec<(usize, u32)>> = HashMap::new();
        for (k, counts) in worn {
            for (c, n) in counts.into_iter().filter(|&(_, n)| n >= 2) {
                wearers.entry(c).or_default().push((n, k));
            }
        }
        for (c, mut list) in wearers {
            list.sort_by_key(|&(n, k)| (std::cmp::Reverse(n), k));
            self.list[c].compositions = list.into_iter().map(|(_, k)| k).collect();
        }
    }
}

// Layouts the resident PSO uses but does not describe.
const OUTFIT: u32 = 0xa9d5_7751;
/// Slot attribute of a hair colour: the category coloured, then the preset.
const HAIR_COLOUR_PRESET: u32 = 0xb28c_2b3f;
/// A body shape slot's value record: one region's, or the whole body's.
const SHAPE_REGION: u32 = 0x6b3f_b5a6;
const SHAPE_WHOLE: u32 = 0x3631_3cc7;
/// `rigsets`: the rigs that put a part in its place, by rig set name.
const RIG_SETS: u32 = 0xa2c6_e7b9;
/// `animblackboardpresets`: value records for the rigs while it is worn.
const BLACKBOARD_PRESETS: u32 = 0x179c_8d5c;
/// The length preset a slot trims its hair by.
const LENGTH_PRESET: u32 = 0x81e3_31b5;
const MEMBER: u32 = 0x67e5_4cb2;
const ID: u32 = 1;
const MEMBERS: u32 = 2;
const STATE: u32 = 3;

/// Component slot category JOAAT for head hair (`joaat("hair")`).
pub const CATEGORY_HAIR: u32 = 0x864b_03ae;
/// Component slot category JOAAT for facial hair / beard (`joaat("beard")`).
pub const CATEGORY_BEARD: u32 = 0x44d2_709f;

/// A part an outfit wears.
#[derive(Debug, Clone, PartialEq)]
pub struct Worn {
    /// Its catalog key.
    pub key: u64,
    /// The outfit's slot it is worn in, and the slot's state.
    pub slot: u32,
    pub state: u32,
    /// Whether the slot is for the first-person view only (attribute
    /// `isfpasset`): a stand-in body seen from the camera, drawn instead
    /// of the full one.
    pub first_person: bool,
    /// The group its regions are hidden by (0: none): how far out it is
    /// worn ([`layer`]).
    pub group: u32,
    /// The same part divided into those regions (its own drawable is whole),
    /// drawn in its place when something worn hides some; 0: none.
    pub cut: u64,
    /// The regions it hides, per group: bit `b` of the set hides region `b + 1`.
    pub hides: Vec<(u32, [u8; 32])>,
    /// The colour palette its slot names (see [`crate::palettes`]); 0: none.
    pub palette: u32,
    /// The tint its slot names: a palette (see
    /// [`crate::palettes::SlotPaint`]) and an index into it per layer. None when the slot names no tint palette.
    pub tint: Option<SlotTint>,
    /// The slot category that decoration presets target.
    pub category: u32,
    /// Textures its record puts in place of the drawable's own (a skin's
    /// colour, normals), by hash.
    pub textures: Vec<u64>,
    /// The rig sets it brings besides its drawable's (see
    /// [`crate::body_shape`]): which wrist a watch is on.
    pub rig_sets: Vec<u32>,
    /// The value records it gives the rigs (see [`crate::body_shape`]):
    /// what a garment says of how others sit on it.
    pub numbers: Vec<u32>,
    /// The length preset its slot trims its hair by
    /// ([`crate::hair_colour::HairColours::length_map`]); 0: none.
    pub length_preset: u32,
}

/// A slot's tint: its palette and the colour index of each of three layers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotTint {
    pub palette: u32,
    pub indices: [u8; 3],
}

fn slot_tint(v: &Value) -> Option<SlotTint> {
    let int = |n: u32| v.get(n).and_then(Value::int).unwrap_or(0);
    let palette = int(TINT_PALETTE) as u32;
    (palette != 0).then(|| SlotTint { palette, indices: TINT_INDICES.map(|n| int(n) as u8) })
}

/// What a slot's record says, in one state.
#[derive(Default, Clone)]
struct Record {
    state: u32,
    key: u64,
    cut: u64,
    group: u32,
    hides: Vec<(u32, [u8; 32])>,
    textures: Vec<u64>,
    triggered_states: Vec<u32>,
    rig_sets: Vec<u32>,
    numbers: Vec<u32>,
    length_preset: u32,
}

/// The drawable divided into regions that a record's use of a part names.
fn cut(u: &Value) -> u64 {
    u.get(VARIANTS).map(Value::map).unwrap_or_default().iter()
        .find(|(k, _)| k.int() == Some(u64::from(CUT)))
        .and_then(|(_, v)| v.get(VARIANT_DRAWABLE)?.int()).unwrap_or(0)
}

/// The names an attribute of a slot or of its record lists.
fn attribute(v: &Value, name: u32) -> Vec<u32> {
    v.get(ATTRIBUTES).map(Value::map).unwrap_or_default().iter()
        .find(|(k, _)| k.int() == Some(u64::from(name)))
        .into_iter().flat_map(|(_, values)| values.list())
        .filter_map(|x| x.int().map(|n| n as u32)).filter(|&n| n != 0).collect()
}

/// The parts of a composition's default outfit, each once, in order.
pub fn outfit(data: &[u8]) -> Vec<Worn> {
    outfit_with_decorations(data, None).0
}

/// Resolves the exact outfit in this composition. An unknown ID has no parts.
pub fn outfit_by_id(data: &[u8], id: u32) -> Vec<Worn> {
    outfit_with_decorations(data, Some(id)).0
}

/// Lists every top-level outfit ID declared inside a `0x71` composition.
pub fn outfit_ids(data: &[u8]) -> Vec<u32> {
    use crate::pso::{Field, Structure};
    let Some(mut doc) = Document::resident(data) else { return Vec::new() };
    let field = |name, offset, kind, aux, reference| Field { name, offset, kind, sub: 0, aux, reference };
    doc.structures.entry(OUTFIT).or_insert(Structure { size: 0x50, fields: vec![field(ID, 0, 0x4a, 0, 0), field(crate::pso::ELEMENT, 0, 0x05, 0, MEMBER), field(MEMBERS, 0x38, 0x5c, 1, 0)] });
    doc.structures.entry(MEMBER).or_insert(Structure { size: 8, fields: vec![field(ID, 0, 0x4a, 0, 0), field(STATE, 4, 0x4a, 0, 0)] });
    add_implicit_outfit_layout(&mut doc);
    let Some(root) = doc.root() else { return Vec::new() };
    let mut outfits: Vec<(u32, Vec<u32>)> = Vec::new();
    fn walk<'v>(v: &'v Value, out: &mut Vec<&'v Value>) {
        match v {
            Value::Struct(..) => out.push(v),
            Value::List(l) => l.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
        if let Value::Struct(_, fields) = v {
            fields.iter().for_each(|(_, x)| if !matches!(x, Value::Struct(..)) { walk(x, out) });
        }
    }
    let mut all = Vec::new();
    walk(&root, &mut all);
    let int = |v: &Value, k: u32| v.get(k).and_then(Value::int).unwrap_or(0);
    for v in all {
        if v.type_name() == Some(OUTFIT) {
            let id = int(v, ID) as u32;
            let members: Vec<u32> = v.get(MEMBERS).map(Value::list).unwrap_or_default().iter().map(|m| int(m, ID) as u32).collect();
            if id != 0 && !members.is_empty() {
                outfits.push((id, members));
            }
        }
    }
    let included: HashSet<u32> = outfits.iter().flat_map(|o| o.1.iter().copied()).collect();
    let mut seen = HashSet::new();
    let mut top: Vec<u32> = outfits
        .iter()
        .filter(|o| !included.contains(&o.0))
        .map(|o| o.0)
        .filter(|&id| seen.insert(id))
        .collect();
    // If all outfits reference each other, fall back to listing every distinct outfit ID.
    if top.is_empty() {
        for (id, _) in outfits {
            if seen.insert(id) {
                top.push(id);
            }
        }
    }
    top
}

/// The selected drawables and the decoration presets of the same outfit.
pub fn outfit_with_decorations(data: &[u8], requested: Option<u32>) -> (Vec<Worn>, Vec<u32>) {
    let (worn, decorations, ..) = resolve_outfit(data, requested);
    (worn, decorations)
}

/// The hair colour preset (see [`crate::hair_colour`]) the outfit gives each
/// kind of hair, by the slot category it colours. The default outfit when
/// `requested` is none.
pub fn hair_presets(data: &[u8], requested: Option<u32>) -> HashMap<u32, u32> {
    resolve_outfit(data, requested).2
}

/// The preset of `category`'s hair among an outfit's [`hair_presets`]. Most
/// outfits that show body hair colour it as the brows; for one that does not
/// say, that is our guess, then the beard's.
pub fn hair_preset(presets: &HashMap<u32, u32>, category: u32) -> Option<u32> {
    use crate::rpf9::joaat;
    let like: &[&str] = if category == joaat("bodyhair") { &["brows", "beard"] } else { &[] };
    presets.get(&category).or_else(|| like.iter().find_map(|kind| presets.get(&joaat(kind)))).copied()
}

/// The value records (see [`crate::body_shape`]) that give the outfit its
/// body's shape, each with whether it is for the whole body rather than one
/// region. The default outfit when `requested` is none.
pub fn body_shapes(data: &[u8], requested: Option<u32>) -> Vec<(u32, bool)> {
    resolve_outfit(data, requested).3
}

#[allow(clippy::type_complexity)]
fn resolve_outfit(data: &[u8], requested: Option<u32>) -> (Vec<Worn>, Vec<u32>, HashMap<u32, u32>, Vec<(u32, bool)>) {
    use crate::pso::{Field, Structure};
    let Some(mut doc) = Document::resident(data) else { return Default::default() };
    let field = |name, offset, kind, aux, reference| Field { name, offset, kind, sub: 0, aux, reference };
    doc.structures.entry(OUTFIT).or_insert(Structure { size: 0x50, fields: vec![field(ID, 0, 0x4a, 0, 0), field(crate::pso::ELEMENT, 0, 0x05, 0, MEMBER), field(MEMBERS, 0x38, 0x5c, 1, 0)] });
    doc.structures.entry(MEMBER).or_insert(Structure { size: 8, fields: vec![field(ID, 0, 0x4a, 0, 0), field(STATE, 4, 0x4a, 0, 0)] });
    add_implicit_outfit_layout(&mut doc);
    let Some(root) = doc.root() else { return Default::default() };
    // Lists of lists of structures of one type, wherever the root keeps them.
    struct Slot {
        overrides: u32,
        records: Vec<Record>,
        first_person: bool,
        palette: u32,
        tint: Option<SlotTint>,
        category: u32,
        decorations: Vec<u32>,
        /// The category it colours and the preset, when it is a hair colour.
        hair: Option<(u32, u32)>,
        shape: Option<(u32, bool)>,
        rig_sets: Vec<u32>,
        numbers: Vec<u32>,
        length_preset: u32,
    }
    let mut slots: HashMap<u32, Slot> = HashMap::new();
    let mut outfits: Vec<(u32, Vec<(u32, u32)>)> = Vec::new();
    fn walk<'v>(v: &'v Value, out: &mut Vec<&'v Value>) {
        match v {
            Value::Struct(..) => out.push(v),
            Value::List(l) => l.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
        if let Value::Struct(_, fields) = v {
            fields.iter().for_each(|(_, x)| if !matches!(x, Value::Struct(..)) { walk(x, out) });
        }
    }
    let mut all = Vec::new();
    walk(&root, &mut all);
    let int = |v: &Value, n: u32| v.get(n).and_then(Value::int).unwrap_or(0);
    for v in all {
        match v.type_name() {
            Some(SLOT) => {
                let records = v
                    .get(RECORDS)
                    .map(Value::list)
                    .unwrap_or_default()
                    .iter()
                    .map(|r| Record {
                        rig_sets: attribute(r, RIG_SETS),
                        numbers: attribute(r, BLACKBOARD_PRESETS),
                        length_preset: attribute(r, LENGTH_PRESET).first().copied().unwrap_or(0),
                        state: int(r, RECORD_STATE) as u32,
                        key: r.get(USE).map_or(0, |u| int(u, KEY)),
                        cut: r.get(USE).map_or(0, cut),
                        textures: r.get(USE).map_or_else(Vec::new, |u| {
                            let slots = TEXTURES.map(|field| int(u, field));
                            let count = slots.iter().rposition(|&hash| hash != 0).map_or(0, |index| index + 1);
                            slots[..count].to_vec()
                        }),
                        group: int(r, GROUP) as u32,
                        hides: r
                            .get(HIDES)
                            .map(Value::map)
                            .unwrap_or_default()
                            .iter()
                            .filter_map(|(k, bits)| match bits {
                                Value::Bytes(b) => Some((k.int()? as u32, b.as_slice().try_into().ok()?)),
                                _ => None,
                            })
                            .collect(),
                        triggered_states: r
                            .get(TRIGGERED_STATES)
                            .map(Value::list)
                            .unwrap_or_default()
                            .iter()
                            .filter_map(|s| s.int().map(|v| v as u32))
                            .filter(|&s| s != 0)
                            .collect(),
                    })
                    .collect();
                // The slot's attributes: name -> values.
                let first_person = v.get(ATTRIBUTES).map(Value::map).unwrap_or_default().iter().any(|(k, values)| {
                    k.int() == Some(u64::from(IS_FP_ASSET)) && values.list().iter().any(|x| x.int() == Some(u64::from(TRUE)))
                });
                let decorations = v.get(ATTRIBUTES).map(Value::map).unwrap_or_default().iter()
                    .find(|(k, _)| k.int() == Some(0xd9f1_087b)) // decorationpresets
                    .into_iter().flat_map(|(_, values)| values.list())
                    .filter_map(|value| value.int().and_then(|n| u32::try_from(n).ok()))
                    .filter(|&n| n != 0).collect();
                let hair = v.get(ATTRIBUTES).map(Value::map).unwrap_or_default().iter()
                    .find(|(k, _)| k.int() == Some(u64::from(HAIR_COLOUR_PRESET)))
                    .and_then(|(_, values)| match values.list() {
                        [target, preset, ..] => Some((target.int()? as u32, preset.int()? as u32)),
                        _ => None,
                    });
                let shape = v.get(ATTRIBUTES).map(Value::map).unwrap_or_default().iter()
                    .find_map(|(k, values)| {
                        let whole = match k.int().map(|k| k as u32) {
                            Some(SHAPE_REGION) => false,
                            Some(SHAPE_WHOLE) => true,
                            _ => return None,
                        };
                        Some((values.list().first()?.int()? as u32, whole))
                    });
                slots.insert(int(v, SLOT_ID) as u32, Slot {
                    shape,
                    hair,
                    rig_sets: attribute(v, RIG_SETS),
                    numbers: attribute(v, BLACKBOARD_PRESETS),
                    length_preset: attribute(v, LENGTH_PRESET).first().copied().unwrap_or(0),
                    overrides: int(v, OVERRIDES) as u32,
                    records,
                    first_person,
                    palette: int(v, PALETTE) as u32,
                    tint: slot_tint(v),
                    category: int(v, DECORATION_CATEGORY) as u32,
                    decorations,
                });
            }
            Some(OUTFIT) => outfits.push((int(v, ID) as u32, v.get(MEMBERS).map(Value::list).unwrap_or_default().iter().map(|m| (int(m, ID) as u32, int(m, STATE) as u32)).collect())),
            _ => {}
        }
    }
    let selected = if let Some(id) = requested {
        outfits.iter().find(|o| o.0 == id)
    } else {
        let included: HashSet<u32> = outfits.iter().flat_map(|o| o.1.iter().map(|m| m.0)).collect();
        outfits.iter().find(|o| !included.contains(&o.0))
    };
    let Some(selected) = selected else { return Default::default() };
    let by_id: HashMap<u32, &[(u32, u32)]> = outfits.iter().map(|o| (o.0, o.1.as_slice())).collect();
    let mut worn: Vec<Worn> = Vec::new();
    let mut decorations = Vec::new();
    let mut hair = HashMap::new();
    let mut shapes = Vec::new();
    let mut seen = HashSet::new();
    let mut stack: Vec<(u32, u32)> = selected.1.iter().rev().copied().collect();
    let resolve_state = |slot_id: u32, state: u32| -> (Record, bool, u32, Option<SlotTint>, u32, Option<&Vec<u32>>, Vec<u32>) {
        let mut got = Record::default();
        let mut got_fp = false;
        let mut palette = 0;
        let mut tint = None;
        let mut category = 0;
        let mut selected_decorations = None;
        let mut triggered = Vec::new();
        let mut slot = slot_id;
        for _ in 0..16 {
            let Some(entry) = slots.get(&slot) else { break };
            got_fp |= entry.first_person;
            if palette == 0 {
                palette = entry.palette;
            }
            if tint.is_none() {
                tint = entry.tint;
            }
            if category == 0 {
                category = entry.category;
            }
            if selected_decorations.is_none() && !entry.decorations.is_empty() {
                selected_decorations = Some(&entry.decorations);
            }
            if let Some(r) = entry.records.iter().find(|r| r.state == state) {
                if got.key == 0 {
                    got.key = r.key;
                    got.cut = r.cut;
                }
                if got.group == 0 {
                    got.group = r.group;
                }
                if got.hides.is_empty() {
                    got.hides = r.hides.clone();
                }
                if got.textures.is_empty() {
                    got.textures = r.textures.clone();
                }
                if got.rig_sets.is_empty() {
                    got.rig_sets = r.rig_sets.clone();
                }
                if got.numbers.is_empty() {
                    got.numbers = r.numbers.clone();
                }
                if got.length_preset == 0 {
                    got.length_preset = r.length_preset;
                }
                triggered.extend(r.triggered_states.iter().copied());
            }
            if got.rig_sets.is_empty() {
                got.rig_sets = entry.rig_sets.clone();
            }
            if got.numbers.is_empty() {
                got.numbers = entry.numbers.clone();
            }
            if got.length_preset == 0 {
                got.length_preset = entry.length_preset;
            }
            slot = entry.overrides;
        }
        (got, got_fp, palette, tint, category, selected_decorations, triggered)
    };
    let mut triggered_states: HashSet<u32> = HashSet::new();
    while let Some((id, state)) = stack.pop() {
        if !seen.insert((id, state)) {
            continue;
        }
        if let Some(members) = by_id.get(&id) {
            stack.extend(members.iter().rev().copied());
            continue;
        }
        // A colour slot wears nothing: it names a preset for another category.
        let mut slot = id;
        for _ in 0..16 {
            let Some(entry) = slots.get(&slot) else { break };
            if let Some((target, preset)) = entry.hair {
                hair.entry(target).or_insert(preset);
                break;
            }
            slot = entry.overrides;
        }
        // Nor does a body shape slot: it names a value record.
        let mut slot = id;
        for _ in 0..16 {
            let Some(entry) = slots.get(&slot) else { break };
            if let Some(shape) = entry.shape {
                if !shapes.contains(&shape) {
                    shapes.push(shape);
                }
                break;
            }
            slot = entry.overrides;
        }
        // The slot's record in that state; what it leaves out, the slot it
        // overrides gives.
        let (got, got_fp, palette, tint, category, selected_decorations, triggered) = resolve_state(id, state);
        if !got_fp {
            triggered_states.extend(triggered);
            if let Some(presets) = selected_decorations {
                for &preset in presets {
                    if !decorations.contains(&preset) {
                        decorations.push(preset);
                    }
                }
            }
        }
        if got.key != 0 && !worn.iter().any(|w| w.key == got.key) {
            worn.push(Worn { key: got.key, slot: id, state, first_person: got_fp, group: got.group, cut: got.cut, hides: got.hides, palette, tint, category, textures: got.textures, rig_sets: got.rig_sets, numbers: got.numbers, length_preset: got.length_preset });
        }
    }
    // Apply clothing-triggered state transitions (`0x8369_8d93`): e.g. pants/shorts
    // broadcast a state that switches underlying genitals & genital hair slots to
    // their hidden placeholder record (`scextrahiddenpoly`).
    if !triggered_states.is_empty() {
        for w in &mut worn {
            if w.first_person {
                continue;
            }
            let mut matched_state = None;
            let mut slot = w.slot;
            'walk: for _ in 0..16 {
                let Some(entry) = slots.get(&slot) else { break };
                for r in &entry.records {
                    if r.state != w.state && r.key != 0 && triggered_states.contains(&r.state) {
                        matched_state = Some(r.state);
                        break 'walk;
                    }
                }
                slot = entry.overrides;
            }
            if let Some(new_state) = matched_state {
                let (got, _, _, _, _, _, _) = resolve_state(w.slot, new_state);
                if got.key != 0 {
                    w.key = got.key;
                    w.cut = got.cut;
                    w.state = new_state;
                    if got.group != 0 {
                        w.group = got.group;
                    }
                    if !got.hides.is_empty() {
                        w.hides = got.hides;
                    }
                    if !got.textures.is_empty() {
                        w.textures = got.textures;
                    }
                }
            }
        }
    }
    (worn, decorations, hair, shapes)
}

/// Lists every distinct non-first-person part of `wanted_category` (e.g.
/// [`CATEGORY_HAIR`] or [`CATEGORY_BEARD`]) declared by any slot in a `0x71`
/// composition, including barbershop/wardrobe slots not referenced by the
/// default outfit.
pub fn category_options(data: &[u8], wanted_category: u32) -> Vec<Worn> {
    slot_options(data).into_iter().filter(|w| w.category == wanted_category).collect()
}

/// Every distinct non-first-person part any slot of a `0x71` composition
/// declares, of every category, in its default state.
pub fn slot_options(data: &[u8]) -> Vec<Worn> {
    use crate::pso::{Field, Structure};
    const DEFAULT_STATE: u32 = 0x44e2_1c90;
    let Some(mut doc) = Document::resident(data) else { return Vec::new() };
    let field = |name, offset, kind, aux, reference| Field { name, offset, kind, sub: 0, aux, reference };
    doc.structures.entry(OUTFIT).or_insert(Structure { size: 0x50, fields: vec![field(ID, 0, 0x4a, 0, 0), field(crate::pso::ELEMENT, 0, 0x05, 0, MEMBER), field(MEMBERS, 0x38, 0x5c, 1, 0)] });
    doc.structures.entry(MEMBER).or_insert(Structure { size: 8, fields: vec![field(ID, 0, 0x4a, 0, 0), field(STATE, 4, 0x4a, 0, 0)] });
    add_implicit_outfit_layout(&mut doc);
    let Some(root) = doc.root() else { return Vec::new() };
    struct Slot {
        overrides: u32,
        records: Vec<Record>,
        first_person: bool,
        palette: u32,
        tint: Option<SlotTint>,
        category: u32,
        rig_sets: Vec<u32>,
        numbers: Vec<u32>,
        length_preset: u32,
    }
    fn walk<'v>(v: &'v Value, out: &mut Vec<&'v Value>) {
        match v {
            Value::Struct(..) => out.push(v),
            Value::List(l) => l.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
        if let Value::Struct(_, fields) = v {
            fields.iter().for_each(|(_, x)| if !matches!(x, Value::Struct(..)) { walk(x, out) });
        }
    }
    let mut all = Vec::new();
    walk(&root, &mut all);
    let int = |v: &Value, n: u32| v.get(n).and_then(Value::int).unwrap_or(0);
    let mut slot_order: Vec<u32> = Vec::new();
    let mut slots: HashMap<u32, Slot> = HashMap::new();
    for v in all {
        if v.type_name() != Some(SLOT) {
            continue;
        }
        let records = v
            .get(RECORDS)
            .map(Value::list)
            .unwrap_or_default()
            .iter()
            .map(|r| Record {
                state: int(r, RECORD_STATE) as u32,
                key: r.get(USE).map_or(0, |u| int(u, KEY)),
                cut: r.get(USE).map_or(0, cut),
                textures: r.get(USE).map_or_else(Vec::new, |u| {
                    let s = TEXTURES.map(|field| int(u, field));
                    let count = s.iter().rposition(|&hash| hash != 0).map_or(0, |index| index + 1);
                    s[..count].to_vec()
                }),
                group: int(r, GROUP) as u32,
                hides: r
                    .get(HIDES)
                    .map(Value::map)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|(k, bits)| match bits {
                        Value::Bytes(b) => Some((k.int()? as u32, b.as_slice().try_into().ok()?)),
                        _ => None,
                    })
                    .collect(),
                triggered_states: Vec::new(),
                rig_sets: attribute(r, RIG_SETS),
                numbers: attribute(r, BLACKBOARD_PRESETS),
                length_preset: attribute(r, LENGTH_PRESET).first().copied().unwrap_or(0),
            })
            .collect();
        let first_person = v.get(ATTRIBUTES).map(Value::map).unwrap_or_default().iter().any(|(k, values)| {
            k.int() == Some(u64::from(IS_FP_ASSET)) && values.list().iter().any(|x| x.int() == Some(u64::from(TRUE)))
        });
        let id = int(v, SLOT_ID) as u32;
        if !slots.contains_key(&id) {
            slot_order.push(id);
        }
        slots.insert(id, Slot {
            overrides: int(v, OVERRIDES) as u32,
            records,
            first_person,
            palette: int(v, PALETTE) as u32,
            tint: slot_tint(v),
            category: int(v, DECORATION_CATEGORY) as u32,
            rig_sets: attribute(v, RIG_SETS),
            numbers: attribute(v, BLACKBOARD_PRESETS),
            length_preset: attribute(v, LENGTH_PRESET).first().copied().unwrap_or(0),
        });
    }
    let mut seen_keys = HashSet::new();
    let mut out = Vec::new();
    for id in slot_order {
        let mut got = Record::default();
        let mut got_fp = false;
        let mut palette = 0;
        let mut tint = None;
        let mut category = 0;
        let mut slot = id;
        for _ in 0..16 {
            let Some(entry) = slots.get(&slot) else { break };
            got_fp |= entry.first_person;
            if palette == 0 {
                palette = entry.palette;
            }
            if tint.is_none() {
                tint = entry.tint;
            }
            if category == 0 {
                category = entry.category;
            }
            let rec = entry
                .records
                .iter()
                .find(|r| r.state == DEFAULT_STATE && r.key != 0)
                .or_else(|| entry.records.iter().find(|r| r.key != 0));
            if let Some(r) = rec {
                if got.key == 0 {
                    got.key = r.key;
                    got.cut = r.cut;
                    got.state = r.state;
                }
                if got.group == 0 {
                    got.group = r.group;
                }
                if got.hides.is_empty() {
                    got.hides = r.hides.clone();
                }
                if got.textures.is_empty() {
                    got.textures = r.textures.clone();
                }
                if got.rig_sets.is_empty() {
                    got.rig_sets = r.rig_sets.clone();
                }
                if got.numbers.is_empty() {
                    got.numbers = r.numbers.clone();
                }
                if got.length_preset == 0 {
                    got.length_preset = r.length_preset;
                }
            }
            if got.rig_sets.is_empty() {
                got.rig_sets = entry.rig_sets.clone();
            }
            if got.numbers.is_empty() {
                got.numbers = entry.numbers.clone();
            }
            if got.length_preset == 0 {
                got.length_preset = entry.length_preset;
            }
            slot = entry.overrides;
        }
        if !got_fp && got.key != 0 && seen_keys.insert(got.key) {
            out.push(Worn {
                key: got.key,
                slot: id,
                state: got.state,
                first_person: false,
                group: got.group,
                cut: got.cut,
                hides: got.hides,
                palette,
                tint,
                category,
                textures: got.textures,
                rig_sets: got.rig_sets,
                numbers: got.numbers,
                length_preset: got.length_preset,
            });
        }
    }
    out
}

/// A slot category's name, read off its parts' names: the start of one of
/// their words (or its plural) whose JOAAT is the category's.
pub fn category_name<'a>(category: u32, names: impl IntoIterator<Item = &'a str>) -> Option<String> {
    for name in names {
        for word in name.split('_') {
            for n in (1..=word.len()).rev() {
                let Some(stem) = word.get(..n) else { continue };
                for candidate in [stem.to_string(), format!("{stem}s"), format!("{stem}es")] {
                    if crate::rpf9::joaat(&candidate) == category {
                        return Some(candidate);
                    }
                }
            }
        }
    }
    None
}

/// One picture of a decoration (a tattoo, a scar, make-up) on a body part.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecorationLayer {
    pub texture: u64,
    /// The colours of a texture that is a mask (one not stored in sRGB): its
    /// ink, then what its R and its B lay over it. RGBA, none where A is 0.
    pub colours: [[u8; 4]; 3],
    pub opacity: f32,
    /// Where in the picture a point of the part's decoration UVs falls:
    /// `[a, b, c]` for `a*u + b*v + c`, for U and for V. Outside the picture
    /// there is nothing.
    pub place: [[f32; 3]; 2],
}

impl DecorationLayer {
    /// Where in the picture the decoration UV (`u`, `v`) falls, if it does.
    pub fn at(&self, u: f32, v: f32) -> Option<[f32; 2]> {
        let at = self.place.map(|[a, b, c]| a * u + b * v + c);
        at.iter().all(|x| (0.0..=1.0).contains(x)).then_some(at)
    }

    /// How many times larger the part is than the picture on it.
    pub fn scale(&self) -> f32 {
        let [[a, b, _], [c, d, _]] = self.place;
        (a * d - b * c).abs().sqrt()
    }

    /// A texel's colour and coverage. `mask` is for a texture not in sRGB.
    pub fn colour(&self, texel: [u8; 4], mask: bool) -> [u8; 4] {
        let [ink, over_r, over_b] = self.colours;
        let mut out = [texel[0], texel[1], texel[2]];
        if mask && ink[3] != 0 {
            out = [ink[0], ink[1], ink[2]];
            for (over, t) in [(over_r, texel[0]), (over_b, texel[2])] {
                let t = f32::from(t) / 255.0 * f32::from(over[3]) / 255.0;
                out = std::array::from_fn(|c| (f32::from(out[c]) + (f32::from(over[c]) - f32::from(out[c])) * t).round() as u8);
            }
        }
        [out[0], out[1], out[2], (f32::from(texel[3]) * self.opacity.clamp(0.0, 1.0)).round() as u8]
    }
}

/// A colour from hue, saturation and value, each over 0..=255. The catalog
/// keeps inks so: greys have neither hue nor saturation.
fn from_hsv(h: u8, s: u8, v: u8) -> [u8; 3] {
    let (h, s, v) = (f32::from(h) / 255.0 * 6.0, f32::from(s) / 255.0, f32::from(v));
    [5.0, 3.0, 1.0].map(|n: f32| {
        let k = (n + h) % 6.0;
        (v * (1.0 - s * k.min(4.0 - k).clamp(0.0, 1.0))).round() as u8
    })
}

/// Direct-UV colour layers from the decoration preset catalog, by preset ID.
/// The target category is shared with the drawable slots in a composition.
pub fn decoration_atlases(data: &[u8]) -> Option<HashMap<u32, (u32, Vec<DecorationLayer>)>> {
    // A texture's place: points are rows, times the matrix.
    let matrix = |v: Option<&Value>| match v {
        Some(Value::Matrix(m)) => [[m[0], m[4], m[8]], [m[1], m[5], m[9]]],
        _ => [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
    };
    let bits = |v: &Value| match v {
        Value::Float(x) => x.to_bits(),
        v => v.int().unwrap_or(0) as u32,
    };
    let document = Document::parse(data)?;
    if !document.structures.contains_key(&0x40e7_9f52)
        || !document.structures.contains_key(&0x77f0_121d)
    {
        return None;
    }
    let root = document.root()?;
    let mut atlases = HashMap::new();
    for preset in root.get(0xfef7_2e2a)?.list() {
        let Some(id) = preset.get(0xacec_22be).and_then(Value::int) else { continue };
        let Some(category) = preset.get(DECORATION_CATEGORY).and_then(Value::int) else { continue };
        // Projected decals name a projection drawable and need a separate bake.
        if preset.get(0x50c3_948e).and_then(Value::int).unwrap_or(0) != 0 {
            continue;
        }
        let Some(layers) = preset.get(0xef88_8d7e) else { continue };
        // The preset's stretch of the part's UVs, in which its layers lie.
        let region = matrix(preset.get(0x6e82_49bf));
        let textures: Vec<DecorationLayer> = layers.list().iter().filter_map(|layer| {
            // Mode zero uses ordinary source-over. Other modes need the shader's
            // multiply, screen or overlay operations and are not baked here.
            match layer.get(0x4b62_1302)? {
                Value::Bytes(mode) if mode.as_slice() == [0; 4] => {}
                Value::Int(0) => {}
                _ => return None,
            }
            let texture = layer.get(0x5ada_ff50)?.list().first()?.int().filter(|&hash| hash != 0)?;
            let colours = layer.get(0x0d23_ee2d).map(Value::list).unwrap_or_default();
            let place = matrix(layer.get(0x8b42_4621)).map(|[a, b, c]| {
                let [x, y] = region;
                [a * x[0] + b * y[0], a * x[1] + b * y[1], a * x[2] + b * y[2] + c]
            });
            Some(DecorationLayer {
                texture,
                colours: std::array::from_fn(|k| {
                    let [h, s, v, a] = colours.get(k).map_or(0, bits).to_le_bytes();
                    let [r, g, b] = from_hsv(h, s, v);
                    [r, g, b, a]
                }),
                opacity: layer.get(0xc88b_9e6d).map_or(1.0, |v| f32::from_bits(bits(v))),
                place,
            })
        }).collect();
        if !textures.is_empty() {
            atlases.insert(id as u32, (category as u32, textures));
        }
    }
    (!atlases.is_empty()).then_some(atlases)
}

/// Some compositions only describe the two lists that wrap their slots and outfits.
/// Their other layouts match the ones embedded in fully described compositions.
fn add_implicit_outfit_layout(doc: &mut Document<'_>) {
    use crate::pso::{ELEMENT, Field, Structure};
    let field = |name, offset, kind, aux, reference| Field { name, offset, kind, sub: 0, aux, reference };
    // No composition describes this one, whatever else it describes.
    doc.structures.entry(VARIANT).or_insert(Structure { size: 0x10, fields: vec![field(VARIANT_DRAWABLE, 8, 0x4f, 0, 0)] });

    const ROOT: u32 = 0x8dcb_4cf5;
    const SLOT_LIST: u32 = 0x60bc_b6f3;
    const OUTFIT_LIST: u32 = 0x4c70_a132;
    const RECORD: u32 = 0x37e5_2277;
    const DRAWABLE_USE: u32 = 0x147f_dab5;
    if doc.structures.contains_key(&ROOT)
        || !doc.structures.contains_key(&SLOT_LIST)
        || !doc.structures.contains_key(&OUTFIT_LIST)
        || !doc.blocks.iter().any(|&(kind, size, _)| kind == ROOT && size == 0xc0)
    {
        return;
    }

    for (name, size, fields) in [
        (ROOT, 0xc0, vec![
            field(ELEMENT, 0, 0x05, 0, SLOT_LIST),
            field(0x0526_9a03, 0, 0x50, 0, 2),
            field(ELEMENT, 0, 0x05, 0, OUTFIT_LIST),
            field(0x9bcf_5f90, 0x60, 0x50, 2, 2),
        ]),
        (SLOT, 0x58, vec![
            field(SLOT_ID, 0, 0x4a, 0, 0),
            field(OVERRIDES, 4, 0x4a, 0, 0),
            field(ELEMENT, 0, 0x05, 0, RECORD),
            field(RECORDS, 8, 0x5c, 2, 0),
            field(DECORATION_CATEGORY, 0x18, 0x4a, 0, 0),
            field(TINT_PALETTE, 0x1c, 0x4a, 0, 0),
            field(TINT_INDICES[0], 0x20, 0x11, 0, 0),
            field(TINT_INDICES[1], 0x21, 0x11, 0, 0),
            field(TINT_INDICES[2], 0x22, 0x11, 0, 0),
            field(PALETTE, 0x24, 0x4a, 0, 0),
            field(ELEMENT, 0, 0x4a, 0, 0),
            field(ELEMENT, 0, 0x4a, 0, 0),
            field(ELEMENT, 0, 0x5c, 11, 0),
            field(ATTRIBUTES, 0x28, 0x71, 0, 0x000c_000a),
        ]),
        (RECORD, 0xb8, vec![
            field(RECORD_STATE, 0, 0x4a, 0, 0),
            field(USE, 8, 0x05, 0, DRAWABLE_USE),
            field(GROUP, 0x40, 0x4a, 0, 0),
            field(ELEMENT, 0, 0x4a, 0, 0),
            field(TRIGGERED_STATES, 0x48, 0x5c, 3, 0),
            field(ELEMENT, 0, 0x4a, 0, 0),
            field(ELEMENT, 0, 0x65, 256, 0),
            field(HIDES, 0x58, 0x71, 0, 0x0006_0005),
            field(ELEMENT, 0, 0x4a, 0, 0),
            field(ELEMENT, 0, 0x4a, 0, 0),
            field(ELEMENT, 0, 0x5c, 9, 0),
            field(ATTRIBUTES, 0xa0, 0x71, 0, 0x000a_0008),
        ]),
        (DRAWABLE_USE, 0x38, vec![
            field(KEY, 0, 0x4f, 0, 0),
            field(TEXTURES[0], 8, 0x4f, 0, 0),
            field(TEXTURES[1], 0x10, 0x4f, 0, 0),
            field(TEXTURES[2], 0x18, 0x4f, 0, 0),
            field(ELEMENT, 0, 0x4a, 0, 0),
            field(ELEMENT, 0, 0x07, 0, 0),
            field(VARIANTS, 0x20, 0x71, 0, 0x0005_0004),
        ]),
    ] {
        doc.structures.entry(name).or_insert(Structure { size, fields });
    }
}

/// For each part worn, the regions it is drawn without: those the others
/// hide in its group, and those of itself ([`crate::mesh::Mesh::regions`]).
/// None: it is whole.
pub fn hidden(worn: &[Worn]) -> Vec<Option<[[u8; 32]; 2]>> {
    let mut groups: HashMap<u32, [u8; 32]> = HashMap::new();
    for (group, bits) in worn.iter().flat_map(|w| &w.hides).filter(|(group, _)| *group != SELF) {
        let set = groups.entry(*group).or_insert([0; 32]);
        set.iter_mut().zip(bits).for_each(|(a, b)| *a |= b);
    }
    worn.iter().map(|w| {
        let others = groups.get(&w.group).copied().filter(|_| w.group != 0).unwrap_or_default();
        let own = w.hides.iter().find(|(group, _)| *group == SELF).map_or([0; 32], |(_, bits)| *bits);
        Some([others, own]).filter(|sets| sets.iter().flatten().any(|&b| b != 0))
    }).collect()
}

// The slots' layout, as the resident PSO describes it.
const SLOT: u32 = 0xf795_e8ba;
const SLOT_ID: u32 = 0x6512_1749;
const OVERRIDES: u32 = 0x080e_ec39;
const RECORDS: u32 = 0xebac_f18c;
const RECORD_STATE: u32 = 0x3ead_dcd7;
const USE: u32 = 0xe7cb_9e1b;
const KEY: u32 = 0x41ac_f8eb;
/// What else a part is drawn as, by use.
const VARIANTS: u32 = 0xb70a_22c1;
/// The use of a part divided into regions, and the structure that names it.
const CUT: u32 = 0x46e1_a048;
const VARIANT: u32 = 0x3d78_0b74;
/// Our name for that structure's drawable: the game's is not in the files.
const VARIANT_DRAWABLE: u32 = 1;
const GROUP: u32 = 0x1d52_bc91;
const TRIGGERED_STATES: u32 = 0x8369_8d93;
const HIDES: u32 = 0x35ff_19d7;
/// How far out parts of a group are worn. The groups are named "layer_0"
/// (a head) to "layer_110" (glasses) and on, inner ones first.
pub fn layer(group: u32) -> Option<u32> {
    static LAYERS: std::sync::LazyLock<HashMap<u32, u32>> = std::sync::LazyLock::new(|| (0..256).map(|n| (crate::rpf9::joaat(&format!("layer_{n}")), n)).collect());
    LAYERS.get(&group).copied()
}

/// joaat("self"): the group of what a part hides of itself, such as all
/// but one of the necklaces modelled together.
const SELF: u32 = 0x2758_22c4;
const ATTRIBUTES: u32 = 0x12f8_5293;
const PALETTE: u32 = 0xe13e_baf8;
const DECORATION_CATEGORY: u32 = 0xb536_67be;
const TINT_PALETTE: u32 = 0x5ecf_9331;
const TINT_INDICES: [u32; 3] = [0xc4d7_5d79, 0xf4fb_3dec, 0xab5d_2a85];
/// A record's textures for its drawable: colour, normals, and a third.
const TEXTURES: [u32; 3] = [0xead7_33fc, 0xd689_b17f, 0x9d10_00d8];
/// joaat("isfpasset") and joaat("true"), an attribute and its value.
const IS_FP_ASSET: u32 = 0x8617_a3cf;
const TRUE: u32 = 0xb2f3_5c25;

/// Groups named entries into characters.
fn group(mut named: Vec<(String, Entry)>) -> Characters {
    named.sort_by(|a, b| a.0.cmp(&b.0));
    named.dedup_by(|a, b| a.1.lods[0] == b.1.lods[0]);
    // Each name's words and how many of them make the tagged prefix.
    let rows: Vec<(Vec<&str>, usize, &Entry)> = named
        .iter()
        .filter(|(name, _)| !unnamed(name))
        .filter_map(|(name, e)| {
            let words: Vec<&str> = name.split('_').collect();
            let n = (1..=words.len()).rev().find(|&n| e.tags.contains(&crate::rpf9::joaat(&words[..n].join("_"))))?;
            Some((words, n, e))
        })
        .collect();
    // For each last word of a prefix, the different stems it follows.
    let mut stems: HashMap<&str, HashSet<String>> = HashMap::new();
    for (words, n, _) in &rows {
        if *n >= 2 {
            stems.entry(words[n - 1]).or_default().insert(words[..n - 1].join("_"));
        }
    }
    // Where each character's name ends, by the rules above; then a part of
    // a kind no one else has joins the character its stem names.
    let ends: Vec<usize> = rows
        .iter()
        .map(|(words, n, _)| {
            let mut end = *n;
            while end < words.len() && words[end].bytes().all(|b| b.is_ascii_digit()) {
                end += 1;
            }
            if end == *n && *n >= 2 && stems.get(words[n - 1]).is_some_and(|s| s.len() >= 2) {
                end = n - 1;
            }
            end
        })
        .collect();
    let known: HashSet<String> = rows.iter().zip(&ends).filter(|((_, n, _), end)| **end != *n).map(|((words, _, _), &end)| words[..end].join("_")).collect();
    let mut by_name: HashMap<String, usize> = HashMap::new();
    let mut out = Characters::default();
    for ((words, n, e), mut end) in rows.into_iter().zip(ends) {
        if end == n && n >= 2 && known.contains(&words[..n - 1].join("_")) {
            end = n - 1;
        }
        let name = words[..end].join("_");
        let kind = words.get(end).copied().unwrap_or_default().to_string();
        let c = *by_name.entry(name.clone()).or_insert_with(|| {
            out.list.push(Character { name, parts: Vec::new(), pool: false, compositions: Vec::new(), ped: None });
            out.list.len() - 1
        });
        for &l in &e.lods {
            out.by_item.insert(l, c as u32);
        }
        out.list[c].parts.push(Part { lods: e.lods.clone(), kind, shared: false });
    }
    add_skin(&mut out, &named);
    let kinds: HashSet<String> = out.list.iter().flat_map(|c| c.parts.iter().map(|p| p.kind.clone())).collect();
    for c in &mut out.list {
        c.pool = kinds.contains(&c.name);
    }
    out
}

/// Adds to each character the shared bare skin of its body type.
fn add_skin(out: &mut Characters, named: &[(String, Entry)]) {
    let (skin, body) = (crate::rpf9::joaat("skin"), crate::rpf9::joaat("bodyparts"));
    // Body type -> kind -> (plainness, name, drawables) of the plainest variant.
    let mut shared: HashMap<&str, HashMap<&str, (usize, &str, &[u32])>> = HashMap::new();
    for (name, e) in named {
        if unnamed(name) || !(e.tags.contains(&skin) && e.tags.contains(&body)) || out.by_item.contains_key(&e.lods[0]) {
            continue;
        }
        let words: Vec<&str> = name.split('_').collect();
        let (Some(&kind), Some(&rig)) = (words.first(), words.get(1)) else { continue };
        if !words.contains(&"nude") {
            continue;
        }
        let rank = (words.len(), name.as_str(), e.lods.as_slice());
        let best = shared.entry(rig).or_default().entry(kind).or_insert(rank);
        if (rank.0, rank.1) < (best.0, best.1) {
            *best = rank;
        }
    }
    let by_lod: HashMap<u32, &str> = named.iter().map(|(n, e)| (e.lods[0], n.as_str())).collect();
    for (c, character) in out.list.iter_mut().enumerate() {
        // The body type: the word most often after the kind in its parts' names.
        let mut rigs: HashMap<&str, usize> = HashMap::new();
        for p in &character.parts {
            let Some(name) = by_lod.get(&p.lods[0]) else { continue };
            let rest = &name[character.name.len()..];
            if let Some(rig) = rest.trim_start_matches('_').strip_prefix(p.kind.as_str()).and_then(|r| r.trim_start_matches('_').split('_').next()) {
                *rigs.entry(rig).or_default() += 1;
            }
        }
        let Some(rig) = rigs.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0))).map(|x| x.0) else { continue };
        let Some(kinds) = shared.get(rig) else { continue };
        let mut add: Vec<(&str, &[u32])> = kinds.iter().filter(|(k, _)| !character.parts.iter().any(|p| p.kind == **k)).map(|(k, v)| (*k, v.2)).collect();
        add.sort();
        for (kind, lods) in add {
            character.parts.push(Part { lods: lods.to_vec(), kind: kind.to_string(), shared: true });
            for &l in lods {
                out.by_item.entry(l).or_insert(c as u32);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn category_names_come_from_part_names_checked_by_hash() {
        let hats = crate::rpf9::joaat("hats");
        assert_eq!(category_name(hats, ["x_hatfedora_a1_000", "hatbucket_b1_000"]).as_deref(), Some("hats"));
        assert_eq!(category_name(crate::rpf9::joaat("hair"), ["hairbob_a1_000"]).as_deref(), Some("hair"));
        assert_eq!(category_name(hats, ["shoes_a1_000"]), None);
    }

    use super::*;

    fn entry(lod: u32, prefix: &str) -> Entry {
        Entry { key: lod as u64, lods: vec![lod], tags: [crate::rpf9::joaat(prefix), 7].into_iter().collect() }
    }

    #[test]
    fn groups_are_numbered_layers() {
        assert_eq!(layer(crate::rpf9::joaat("layer_54")), Some(54));
        assert_eq!(layer(SELF), None);
    }

    #[test]
    fn groups_parts_by_the_tagged_prefix_of_their_names() {
        let c = group(vec![
            ("cs_danny_head_mr1_000_full".into(), entry(1, "cs_danny_head")),
            ("cs_danny_pantsjeans_mr1_000_full".into(), entry(2, "cs_danny_pantsjeans")),
            ("cs_iris_head_fr1_000_full".into(), entry(3, "cs_iris_head")),
            ("player_story_01_hairbob_mr1_000_full".into(), entry(4, "player_story")),
            ("player_story_00_hairbob_fr1_000_full".into(), entry(5, "player_story")),
            ("crm_dog_boxer_m_00".into(), entry(6, "crm_dog_boxer")),
            ("crm_dog_boxer_f_00".into(), entry(7, "crm_dog_boxer")),
            ("head_mr1_000".into(), entry(10, "head")),
            ("0123456789abcdef".into(), entry(8, "0123456789abcdef")),
            ("untagged_part".into(), Entry { key: 9, lods: vec![9], tags: [7].into_iter().collect() }),
        ]);
        let mut names: Vec<(&str, Vec<&str>)> = c.list.iter().map(|c| (c.name.as_str(), c.parts.iter().map(|p| p.kind.as_str()).collect())).collect();
        names.sort();
        assert_eq!(
            names,
            [
                ("crm_dog_boxer", vec!["f", "m"]),
                ("cs_danny", vec!["head", "pantsjeans"]),
                ("cs_iris", vec!["head"]),
                ("head", vec!["mr1"]),
                ("player_story_00", vec!["hairbob"]),
                ("player_story_01", vec!["hairbob"]),
            ]
        );
        assert_eq!(c.of(2).map(|c| c.name.as_str()), Some("cs_danny"));
        assert!(c.of(8).is_none() && c.of(9).is_none());
        assert!(c.of(10).unwrap().pool && !c.of(1).unwrap().pool);
    }

    #[test]
    fn inks_are_kept_as_hue_saturation_and_value() {
        assert_eq!(super::from_hsv(0, 0, 0xe6), [0xe6; 3]);
        assert_eq!(super::from_hsv(0, 255, 255), [255, 0, 0]);
        assert_eq!(super::from_hsv(85, 255, 200), [0, 200, 0]);
        let [r, g, b] = super::from_hsv(0x82, 0x89, 0x43);
        assert!(r < g && g.abs_diff(b) < 4);
    }

    #[test]
    fn a_decoration_is_placed_and_takes_its_ink() {
        let layer = super::DecorationLayer {
            texture: 1,
            colours: [[10, 20, 30, 255], [200, 0, 0, 255], [0; 4]],
            opacity: 0.5,
            place: [[2.0, 0.0, -0.5], [0.0, 2.0, 0.0]],
        };
        assert_eq!(layer.at(0.5, 0.25), Some([0.5, 0.5]));
        assert_eq!(layer.at(0.1, 0.25), None);
        assert_eq!(layer.scale(), 2.0);
        // A mask gives where, not what colour; a picture keeps its own.
        assert_eq!(layer.colour([0, 128, 255, 200], true), [10, 20, 30, 100]);
        assert_eq!(layer.colour([255, 128, 0, 255], true)[..3], [200, 0, 0]);
        assert_eq!(layer.colour([0, 128, 0, 200], false), [0, 128, 0, 100]);
    }
}
