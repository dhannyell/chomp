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
//! sets of the body regions it hides in them. A vertex's region is a byte
//! of its own ([`crate::mesh::Mesh::regions`]).

use crate::pso::{Document, Value};
use crate::{Index, Kind};
use std::collections::{HashMap, HashSet};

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
}

#[derive(Debug, Default)]
pub struct Characters {
    pub list: Vec<Character>,
    /// Character of each entry that is one of their parts' drawables.
    by_item: HashMap<u32, u32>,
    /// Every catalog entry by its key: its name and drawables.
    by_key: HashMap<u64, (String, Vec<u32>)>,
}

impl Characters {
    /// The character an entry is a part of.
    pub fn of(&self, item: u32) -> Option<&Character> {
        self.by_item.get(&item).map(|&c| &self.list[c as usize])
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
    scan.finish(ix, found.into_iter().flatten().collect())
}

/// What finding characters needs while the catalogs are read.
pub(crate) struct Scan {
    drawables: HashMap<u64, u32>,
}

impl Scan {
    pub(crate) fn new(ix: &Index) -> Self {
        Self { drawables: ix.items.iter().enumerate().filter(|(_, i)| is_drawable(&i.format)).filter_map(|(k, i)| Some((i.hash64?, k as u32))).collect() }
    }

    /// The characters' entries in catalog `k`, whose root is `root`.
    pub(crate) fn file(&self, ix: &Index, k: u32, root: &Value) -> Vec<Entry> {
        let mut out = Vec::new();
        if reads(&ix.items[k as usize]) {
            entries(root, &self.drawables, &mut out);
        }
        out
    }

    /// The characters from the entries of every catalog, in catalog order.
    pub(crate) fn finish(&self, ix: &Index, found: Vec<Entry>) -> Characters {
        let named: Vec<(String, Entry)> = found.into_iter().map(|e| (ix.items[e.lods[0] as usize].name.clone(), e)).collect();
        let by_key = named.iter().filter(|(_, e)| e.key != 0).map(|(n, e)| (e.key, (n.clone(), e.lods.clone()))).collect();
        let mut out = group(named);
        out.by_key = by_key;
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
        out
    }
}

// Layouts the resident PSO uses but does not describe.
const OUTFIT: u32 = 0xa9d5_7751;
const MEMBER: u32 = 0x67e5_4cb2;
const ID: u32 = 1;
const MEMBERS: u32 = 2;
const STATE: u32 = 3;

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
    /// The group its regions are hidden by (0: none).
    pub group: u32,
    /// The regions it hides, per group: bit `b` of the set hides region `b + 1`.
    pub hides: Vec<(u32, [u8; 32])>,
    /// The colour palette its slot names (see [`crate::palettes`]); 0: none.
    pub palette: u32,
    /// Textures its record puts in place of the drawable's own (a skin's
    /// colour, normals), by hash.
    pub textures: Vec<u64>,
}

/// What a slot's record says, in one state.
#[derive(Default, Clone)]
struct Record {
    state: u32,
    key: u64,
    group: u32,
    hides: Vec<(u32, [u8; 32])>,
    textures: Vec<u64>,
}

/// The parts of a composition's default outfit, each once, in order.
pub fn outfit(data: &[u8]) -> Vec<Worn> {
    use crate::pso::{Field, Structure};
    let Some(mut doc) = Document::resident(data) else { return Vec::new() };
    let field = |name, offset, kind, aux, reference| Field { name, offset, kind, sub: 0, aux, reference };
    doc.structures.entry(OUTFIT).or_insert(Structure { size: 0x50, fields: vec![field(ID, 0, 0x4a, 0, 0), field(crate::pso::ELEMENT, 0, 0x05, 0, MEMBER), field(MEMBERS, 0x38, 0x5c, 1, 0)] });
    doc.structures.entry(MEMBER).or_insert(Structure { size: 8, fields: vec![field(ID, 0, 0x4a, 0, 0), field(STATE, 4, 0x4a, 0, 0)] });
    let Some(root) = doc.root() else { return Vec::new() };
    // Lists of lists of structures of one type, wherever the root keeps them.
    let mut slots: HashMap<u32, (u32, Vec<Record>, bool, u32)> = HashMap::new();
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
                        state: int(r, RECORD_STATE) as u32,
                        key: r.get(USE).map_or(0, |u| int(u, KEY)),
                        textures: r.get(USE).map_or_else(Vec::new, |u| TEXTURES.iter().map(|&f| int(u, f)).filter(|&t| t != 0).collect()),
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
                    })
                    .collect();
                // The slot's attributes: name -> values.
                let first_person = v.get(ATTRIBUTES).map(Value::map).unwrap_or_default().iter().any(|(k, values)| {
                    k.int() == Some(u64::from(IS_FP_ASSET)) && values.list().iter().any(|x| x.int() == Some(u64::from(TRUE)))
                });
                slots.insert(int(v, SLOT_ID) as u32, (int(v, OVERRIDES) as u32, records, first_person, int(v, PALETTE) as u32));
            }
            Some(OUTFIT) => outfits.push((int(v, ID) as u32, v.get(MEMBERS).map(Value::list).unwrap_or_default().iter().map(|m| (int(m, ID) as u32, int(m, STATE) as u32)).collect())),
            _ => {}
        }
    }
    let included: HashSet<u32> = outfits.iter().flat_map(|o| o.1.iter().map(|m| m.0)).collect();
    let Some(default) = outfits.iter().find(|o| !included.contains(&o.0)) else { return Vec::new() };
    let by_id: HashMap<u32, &[(u32, u32)]> = outfits.iter().map(|o| (o.0, o.1.as_slice())).collect();
    let mut worn: Vec<Worn> = Vec::new();
    let mut seen = HashSet::new();
    let mut stack: Vec<(u32, u32)> = default.1.iter().rev().copied().collect();
    while let Some((id, state)) = stack.pop() {
        if !seen.insert((id, state)) {
            continue;
        }
        if let Some(members) = by_id.get(&id) {
            stack.extend(members.iter().rev().copied());
            continue;
        }
        // The slot's record in that state; what it leaves out, the slot it
        // overrides gives.
        let mut got = Record::default();
        let mut got_fp = false;
        let mut palette = 0;
        let mut slot = id;
        for _ in 0..16 {
            let Some((overrides, records, fp, pal)) = slots.get(&slot) else { break };
            got_fp |= *fp;
            if palette == 0 {
                palette = *pal;
            }
            if let Some(r) = records.iter().find(|r| r.state == state) {
                if got.key == 0 {
                    got.key = r.key;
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
            }
            slot = *overrides;
        }
        if got.key != 0 && !worn.iter().any(|w| w.key == got.key) {
            worn.push(Worn { key: got.key, slot: id, state, first_person: got_fp, group: got.group, hides: got.hides, palette, textures: got.textures });
        }
    }
    worn
}

/// The regions hidden in each group by everything worn.
pub fn hidden(worn: &[Worn]) -> HashMap<u32, [u8; 32]> {
    let mut out: HashMap<u32, [u8; 32]> = HashMap::new();
    for (group, bits) in worn.iter().flat_map(|w| &w.hides) {
        let set = out.entry(*group).or_insert([0; 32]);
        set.iter_mut().zip(bits).for_each(|(a, b)| *a |= b);
    }
    out
}

// The slots' layout, as the resident PSO describes it.
const SLOT: u32 = 0xf795_e8ba;
const SLOT_ID: u32 = 0x6512_1749;
const OVERRIDES: u32 = 0x080e_ec39;
const RECORDS: u32 = 0xebac_f18c;
const RECORD_STATE: u32 = 0x3ead_dcd7;
const USE: u32 = 0xe7cb_9e1b;
const KEY: u32 = 0x41ac_f8eb;
const GROUP: u32 = 0x1d52_bc91;
const HIDES: u32 = 0x35ff_19d7;
const ATTRIBUTES: u32 = 0x12f8_5293;
const PALETTE: u32 = 0xe13e_baf8;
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
            out.list.push(Character { name, parts: Vec::new(), pool: false, compositions: Vec::new() });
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
    use super::*;

    fn entry(lod: u32, prefix: &str) -> Entry {
        Entry { key: lod as u64, lods: vec![lod], tags: [crate::rpf9::joaat(prefix), 7].into_iter().collect() }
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
}
