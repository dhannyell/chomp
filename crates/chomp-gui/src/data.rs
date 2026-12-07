//! What the screens show, built from the installation's index (chomp-vfs).

use std::collections::HashMap;

use gpui::SharedString;

use chomp_vfs::{Index, Install, Kind, Status};

use crate::i18n::dec;
use crate::theme::AssetKind;

#[derive(Clone)]
pub struct Asset {
    pub name: SharedString,
    pub hash: Option<u32>,
    pub hash64: Option<u64>,
    /// Present when lowercasing changes the display name.
    lower_name: Option<Box<str>>,
    format_id: u32,
    /// Archive path the entry sits in ("levels.rpf/1a2b3c4d").
    pub dir: SharedString,
    pub archive: u32,
    pub kind: AssetKind,
    pub size: u64,
    pub stored: u64,
    pub offset: u64,
    /// Top-level archive file (index into the install's archives).
    pub file: u32,
    pub format: SharedString,
    /// The format's family, an index into [`Library::families`].
    pub family: u16,
    pub modified: bool,
}

impl Asset {
    pub fn sort_name(&self) -> &str {
        self.lower_name.as_deref().unwrap_or(&self.name)
    }
}

/// A short name for what a format is, for tags and filters: "XML",
/// "drawable", "resource 0x49", "binary". In English; the screens show it
/// in the interface's language.
pub fn family(format: &str) -> String {
    let f = format.strip_prefix("zlib · ").unwrap_or(format);
    // Resources drop their version: "resource · drawable v1" -> "drawable".
    let unversioned = |s: &str| match s.rsplit_once(" v") {
        Some((head, v)) if !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()) => head.to_string(),
        _ => s.to_string(),
    };
    if let Some(r) = f.strip_prefix("resource · ") {
        return unversioned(r);
    }
    if f.starts_with("resource ") {
        return unversioned(f);
    }
    match f {
        "audio" => "AWC audio".into(),
        "RBF0" => "binary XML".into(),
        "?" => "binary".into(),
        _ if f.len() == 8 && f.chars().all(|c| c.is_ascii_hexdigit()) => "binary".into(),
        _ => f.into(),
    }
}

/// The word a family goes by in the search ("format:clip-dictionary").
pub fn slug(family: &str) -> String {
    family.to_lowercase().replace(' ', "-")
}

pub struct Family {
    pub name: SharedString,
    pub slug: String,
    pub kind: AssetKind,
    pub count: usize,
}

/// Archive tree: one node per archive, nested ones under their parent.
pub struct Tree {
    pub nodes: Vec<Node>,
    pub roots: Vec<u32>,
}

pub struct Node {
    pub name: SharedString,
    pub depth: u32,
    pub children: Vec<u32>,
    pub entries: u32,
    pub bytes: u64,
    pub indexed: bool,
    pub error: Option<SharedString>,
    /// Last node of this subtree (ids are depth-first, so a subtree is a range).
    pub last: u32,
}

/// Everything the app knows about one installation.
pub struct Library {
    pub install: Install,
    pub assets: Vec<Asset>,
    pub tree: Tree,
    /// The videos' subtitle containers, and the localized text tables by path hash.
    pub subtitle_files: Vec<u32>,
    pub text_tables: std::collections::HashMap<u64, Vec<u32>>,
    /// The containers by video name, read when the first video asks.
    pub movie_subtitles: std::sync::OnceLock<std::collections::HashMap<String, chomp_vfs::subtitles::Movie>>,
    /// Each model and the BVH built over it (the same path hash), both ways.
    pub bvh: std::collections::HashMap<u32, u32>,
    /// Characters found in the part catalogs, by entry.
    pub characters: chomp_vfs::characters::Characters,
    /// Vehicles found in the category catalogs.
    pub vehicles: Vec<chomp_vfs::vehicles::Vehicle>,
    /// The strand hair (grooms) of each model that has some, by entry.
    pub grooms: std::collections::HashMap<u32, Vec<u32>>,
    /// What the game puts together from several entries; each is also an
    /// asset, from `first_assembly` on.
    pub assemblies: Vec<chomp_vfs::assembly::Assembly>,
    pub first_assembly: u32,
    pub population_models: std::collections::HashMap<u32, chomp_vfs::population::ModelProfiles>,
    /// Every rig (fragment) and the JOAATs of its bones' names, read once
    /// when a character is first exported.
    /// The clothing palettes, found when a character is first shown.
    palettes: std::sync::OnceLock<Option<chomp_vfs::palettes::Palettes>>,
    /// Ped body-part skin texture catalogs (`0x4eeb_5ccd` PSOs), loaded lazily
    /// when a character references a skin texture hash absent from TTDB.
    skin_catalogs: std::sync::OnceLock<chomp_vfs::palettes::SkinCatalogs>,
    decoration_atlases: std::sync::OnceLock<Option<HashMap<u32, (u32, Vec<u64>)>>>,
    /// The vehicles' colours, found when a vehicle is first shown.
    recipe_tints: std::sync::OnceLock<Option<chomp_vfs::recipe_tints::RecipeTints>>,
    pub rigs: std::sync::OnceLock<Vec<(u32, std::collections::HashSet<u32>)>>,
    pub index_ms: f64,
    pub indexed: usize,
    /// Format families, most common first.
    pub families: Vec<Family>,
    /// Entries per type, most common first, types with none left out.
    pub kind_counts: Vec<(AssetKind, usize)>,
    /// Entries (assembly rows aside) whose name is known, not just a hash.
    pub named: usize,
    archive_search: Vec<Box<str>>,
    format_search: Vec<Box<str>>,
    /// The models' textures, outside the archives.
    pub ttdb: chomp_vfs::ttdb::Database,
    /// The mod's pictures by texture hash: the 3D view shows these instead.
    pub mod_pictures: std::sync::Mutex<std::collections::HashMap<u64, std::path::PathBuf>>,
}

impl Library {
    pub fn file_path(&self, a: &Asset) -> std::path::PathBuf {
        self.install.root.join(&self.install.archives[a.file as usize])
    }

    /// The clothing palettes: the PSO whose layout is theirs. It is among
    /// the biggest, so the biggest are looked at first.
    pub fn palettes(&self) -> Option<&chomp_vfs::palettes::Palettes> {
        self.palettes
            .get_or_init(|| {
                let mut psos: Vec<&Asset> = self.assets.iter().filter(|a| a.kind == AssetKind::Data && a.format.contains("PSO")).collect();
                psos.sort_by_key(|a| std::cmp::Reverse(a.size));
                psos.into_iter().find_map(|a| {
                    let raw = chomp_vfs::read_stored(&self.file_path(a), a.offset, a.stored).ok()?;
                    chomp_vfs::palettes::Palettes::parse(&chomp_vfs::decode(&raw, a.size).ok()?)
                })
            })
            .as_ref()
    }

    /// Ped skin/body-part texture catalogs (`0x4eeb_5ccd` PSOs), parsed in
    /// parallel once on demand when a character has a missing/unreadable skin hash.
    pub fn skin_catalogs(&self) -> &chomp_vfs::palettes::SkinCatalogs {
        use rayon::prelude::*;
        self.skin_catalogs.get_or_init(|| {
            let psos: Vec<&Asset> = self.assets.iter()
                .filter(|a| a.kind == AssetKind::Data && a.format.contains("PSO") && a.size < 2_000_000)
                .collect();
            let parsed: Vec<Vec<(u64, [u8; 3])>> = psos
                .par_iter()
                .filter_map(|a| {
                    let raw = chomp_vfs::read_stored(&self.file_path(a), a.offset, a.stored).ok()?;
                    let data = chomp_vfs::decode(&raw, a.size).ok()?;
                    chomp_vfs::palettes::SkinCatalogs::parse_catalog(&data)
                })
                .collect();
            let mut out = chomp_vfs::palettes::SkinCatalogs::default();
            for cat in parsed {
                out.add_catalog(cat);
            }
            out
        })
    }

    /// Finds the decoration catalog by its metadata schema.
    pub fn decoration_atlases(&self) -> Option<&HashMap<u32, (u32, Vec<u64>)>> {
        self.decoration_atlases.get_or_init(|| {
            let mut candidates: Vec<_> = self.assets.iter()
                .filter(|asset| asset.kind == AssetKind::Data && asset.format.contains("PSO"))
                .collect();
            candidates.sort_by_key(|asset| std::cmp::Reverse(asset.size));
            candidates.into_iter().find_map(|asset| {
                let raw = chomp_vfs::read_stored(&self.file_path(asset), asset.offset, asset.stored).ok()?;
                let data = chomp_vfs::decode(&raw, asset.size).ok()?;
                chomp_vfs::characters::decoration_atlases(&data)
            })
        }).as_ref()
    }

    /// The vehicles' colours: the XML document that is theirs. It is among
    /// the biggest, so the biggest are looked at first.
    pub fn recipe_tints(&self) -> Option<&chomp_vfs::recipe_tints::RecipeTints> {
        self.recipe_tints
            .get_or_init(|| {
                let mut docs: Vec<&Asset> = self.assets.iter().filter(|a| a.kind == AssetKind::Data && a.format.contains("XML")).collect();
                docs.sort_by_key(|a| std::cmp::Reverse(a.size));
                docs.into_iter().find_map(|a| {
                    let raw = chomp_vfs::read_stored(&self.file_path(a), a.offset, a.stored).ok()?;
                    chomp_vfs::recipe_tints::RecipeTints::parse(&chomp_vfs::decode(&raw, a.size).ok()?)
                })
            })
            .as_ref()
    }

    /// The assembly an asset stands for.
    pub fn assembly(&self, id: u32) -> Option<&chomp_vfs::assembly::Assembly> {
        self.assemblies.get(id.checked_sub(self.first_assembly)? as usize)
    }

    /// The vehicle an assembly entry stands for.
    pub fn vehicle_of(&self, id: u32) -> Option<&chomp_vfs::vehicles::Vehicle> {
        match self.assembly(id).map(|a| a.source) {
            Some(chomp_vfs::assembly::Source::Vehicle(v)) => self.vehicles.get(v as usize),
            _ => None,
        }
    }

    /// The high-level family of a vehicle assembly, derived from its catalog PSO name.
    pub fn vehicle_family(&self, id: u32) -> Option<chomp_vfs::vehicles::VehicleFamily> {
        let v = self.vehicle_of(id)?;
        let cat = self.assets.get(v.catalog as usize).map(|a| a.name.as_ref()).unwrap_or_default();
        Some(chomp_vfs::vehicles::VehicleFamily::from_catalog(cat))
    }

    /// The character an entry is a part, a composition or the assembly of.
    pub fn character_of(&self, id: u32) -> Option<&chomp_vfs::characters::Character> {
        match self.assembly(id).map(|a| a.source) {
            Some(chomp_vfs::assembly::Source::Character(c)) => self.characters.list.get(c as usize),
            Some(chomp_vfs::assembly::Source::Vehicle(_)) => None,
            None => self.characters.of(id),
        }
    }

    pub fn population_models(&self, id: u32) -> impl Iterator<Item = &chomp_vfs::population::ModelProfiles> {
        std::iter::once(id)
            .chain(self.assembly(id).into_iter().flat_map(|a| a.plans.iter().copied()))
            .filter_map(|entry| self.population_models.get(&entry))
    }

    /// Character group & optional animal class for a Character assembly.
    pub fn character_group(&self, id: u32) -> Option<(chomp_vfs::characters::CharacterGroup, Option<chomp_vfs::characters::AnimalClass>)> {
        let asm = self.assembly(id)?;
        if !matches!(asm.source, chomp_vfs::assembly::Source::Character(_)) {
            return None;
        }
        let in_pop = self.population_models(id).next().is_some();
        Some(chomp_vfs::characters::classify(&asm.name, in_pop))
    }

    pub fn matches_words(&self, id: u32, asset: &Asset, words: &[String]) -> bool {
        let name = asset.sort_name();
        let archive = &self.archive_search[asset.archive as usize];
        let format = &self.format_search[asset.format_id as usize];
        words.iter().all(|word| {
            let word = word.as_str();
            let hash = word.strip_prefix("0x").unwrap_or(word);
            let hash32 = (hash.len() == 8).then(|| u32::from_str_radix(hash, 16).ok()).flatten();
            name.contains(word) || archive.contains(word) || format.contains(word)
                || self.assembly(id).and_then(|a| a.ped).is_some_and(|ped| hash32 == Some(ped.hash))
                || ((asset.kind == AssetKind::Character || format.starts_with("resource 0x71 "))
                    && self.population_models(id).any(|model| {
                        (hash.len() == 16 && u64::from_str_radix(hash, 16) == Ok(model.hash64))
                            || hash32.is_some_and(|h| model.hash32 == Some(h))
                            || model.profiles.iter().any(|profile| hash32 == Some(profile.hash)
                                || profile.name.as_ref().is_some_and(|s| s.to_ascii_lowercase().contains(word)))
                    }))
        })
    }

    #[cfg(test)]
    pub fn build(install: Install, ix: Index) -> Self {
        Self::build_with(install, ix, &chomp_vfs::Count::default())
    }

    /// [`Library::build`], counting in `count` the bytes of the catalogs it reads.
    pub fn build_with(install: Install, ix: Index, count: &chomp_vfs::Count) -> Self {
        let read = |reads: fn(&chomp_vfs::Item) -> bool| ix.items.iter().filter(|i| reads(i)).map(|i| i.stored).sum::<u64>();
        count.total.fetch_add(read(chomp_vfs::catalogs::reads) + read(chomp_vfs::groom::reads), std::sync::atomic::Ordering::Relaxed);
        let tree = tree(&ix);
        let indexed = ix.indexed_archives();
        let archive_labels: Vec<SharedString> = ix.archives.iter().map(|a| a.path.clone().into()).collect();
        let archive_search = archive_labels.iter().map(|path| path.to_lowercase().into_boxed_str()).collect();
        let bvh = bvh_links(&ix);
        let ((mut characters, vehicles), grooms) = rayon::join(|| chomp_vfs::catalogs::find(&ix, count), || chomp_vfs::groom::links_with(&ix, count));
        characters.add_ped_catalog(&ix);
        let population_models = chomp_vfs::population::find(&ix);
        characters.add_population_models(&ix, &population_models);
        let (subtitle_files, text_tables) = subtitle_sources(&ix);
        let mut formats = HashMap::new();
        let mut format_search = Vec::new();
        let mut assets = ix
            .items
            .into_iter()
            .map(|i| {
                let (format, format_id) = formats.entry(i.format).or_insert_with_key(|label| {
                    let translated = crate::i18n::tr_label_in(crate::i18n::Lang::Pt, label);
                    let id = format_search.len() as u32;
                    format_search.push(format!("{label} {translated}").to_lowercase().into_boxed_str());
                    (SharedString::from(label.clone()), id)
                });
                let lower = i.name.to_lowercase();
                let lower_name = (lower != i.name).then(|| lower.into_boxed_str());
                Asset {
                    name: i.name.into(),
                    hash: i.hash,
                    hash64: i.hash64,
                    lower_name,
                    format_id: *format_id,
                    dir: archive_labels[i.archive as usize].clone(),
                    archive: i.archive,
                    kind: asset_kind(i.kind, format),
                    size: i.size,
                    stored: i.stored,
                    offset: i.offset,
                    file: i.file,
                    format: format.clone(),
                    family: 0,
                    modified: false,
                }
            })
            .collect::<Vec<_>>();
        // Each assembly is a row of its own, filed beside its anchor entry.
        let mut assemblies = chomp_vfs::assembly::find(&characters, &vehicles);
        assemblies.retain(|a| a.anchor().is_some_and(|k| (k as usize) < assets.len()));
        let first_assembly = assets.len() as u32;
        for a in &assemblies {
            let Some(anchor) = a.anchor().and_then(|k| assets.get(k as usize)) else { continue };
            let label = format!("assembly · {}", a.kind());
            let (format, format_id) = formats.entry(label).or_insert_with_key(|label| {
                let translated = crate::i18n::tr_label_in(crate::i18n::Lang::Pt, label);
                let id = format_search.len() as u32;
                format_search.push(format!("{label} {translated}").to_lowercase().into_boxed_str());
                (SharedString::from(label.clone()), id)
            });
            let lower = a.name.to_lowercase();
            let kind = match a.source {
                chomp_vfs::assembly::Source::Vehicle(_) => AssetKind::Vehicle,
                chomp_vfs::assembly::Source::Character(_) => AssetKind::Character,
            };
            let row = Asset {
                name: a.name.clone().into(),
                lower_name: (lower != a.name).then(|| lower.into_boxed_str()),
                format_id: *format_id,
                format: format.clone(),
                kind,
                family: 0,
                modified: false,
                ..anchor.clone()
            };
            assets.push(row);
        }
        // Families: one name per distinct format, counted, most common first.
        let mut by_format: std::collections::HashMap<SharedString, usize> = Default::default();
        let mut by_name: std::collections::HashMap<String, usize> = Default::default();
        let mut families: Vec<Family> = Vec::new();
        let mut of_asset = Vec::with_capacity(assets.len());
        for a in &assets {
            let f = *by_format.entry(a.format.clone()).or_insert_with(|| {
                let name = family(&a.format);
                *by_name.entry(name.clone()).or_insert_with(|| {
                    families.push(Family { slug: slug(&name), name: name.into(), kind: a.kind, count: 0 });
                    families.len() - 1
                })
            });
            families[f].count += 1;
            of_asset.push(f);
        }
        let mut order: Vec<usize> = (0..families.len()).collect();
        order.sort_by(|&x, &y| families[y].count.cmp(&families[x].count).then(families[x].name.cmp(&families[y].name)));
        let mut rank = vec![0u16; families.len()];
        for (r, &f) in order.iter().enumerate() {
            rank[f] = r as u16;
        }
        for (a, f) in assets.iter_mut().zip(of_asset) {
            a.family = rank[f];
        }
        let mut slots: Vec<Option<Family>> = families.into_iter().map(Some).collect();
        let families = order.iter().map(|&f| slots[f].take().unwrap()).collect();
        let ttdb = chomp_vfs::ttdb::Database::new(&install.root);
        let mut by_kind: Vec<(AssetKind, usize)> = Vec::new();
        for a in &assets {
            match by_kind.iter_mut().find(|(k, _)| *k == a.kind) {
                Some((_, n)) => *n += 1,
                None => by_kind.push((a.kind, 1)),
            }
        }
        by_kind.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let named = assets[..first_assembly as usize].iter().filter(|a| !is_hash_name(a)).count();
        Self { install, assets, tree, bvh, characters, vehicles, grooms, assemblies, first_assembly, population_models, palettes: Default::default(), skin_catalogs: Default::default(), decoration_atlases: Default::default(), recipe_tints: Default::default(), rigs: Default::default(), subtitle_files, text_tables, movie_subtitles: Default::default(), index_ms: ix.millis, indexed, families, kind_counts: by_kind, named, archive_search, format_search, ttdb, mod_pictures: Default::default() }
    }
}

/// Whether an entry shows as its hash: the index names those with the hash in
/// lowercase hex, or "#row" when it has none.
pub fn is_hash_name(a: &Asset) -> bool {
    let hex = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    match (a.hash, a.hash64) {
        (Some(_), _) => hex(&a.name, 8),
        (None, Some(_)) => hex(&a.name, 16),
        (None, None) => a.name.starts_with('#'),
    }
}

fn subtitle_sources(ix: &Index) -> (Vec<u32>, std::collections::HashMap<u64, Vec<u32>>) {
    let mut files = Vec::new();
    let mut tables: std::collections::HashMap<u64, Vec<u32>> = Default::default();
    for (id, i) in ix.items.iter().enumerate() {
        let archive = &ix.archives[i.archive as usize].path;
        if archive.ends_with("moviesubs") && i.format.contains("RBF0") {
            files.push(id as u32);
        } else if let Some(hash) = i.hash64
            && chomp_vfs::subtitles::language(archive).is_some()
        {
            tables.entry(hash).or_default().push(id as u32);
        }
    }
    (files, tables)
}

fn bvh_links(ix: &Index) -> std::collections::HashMap<u32, u32> {
    let mut models = std::collections::HashMap::new();
    for (id, i) in ix.items.iter().enumerate() {
        if let Some(hash) = i.hash64
            && (i.format.contains("drawable") || i.format.contains("fragment"))
        {
            models.entry(hash).or_insert(id as u32);
        }
    }
    let mut links = std::collections::HashMap::new();
    for (id, i) in ix.items.iter().enumerate() {
        if i.format.contains("BVH v6")
            && let Some(&model) = i.hash64.and_then(|h| models.get(&h))
        {
            links.insert(id as u32, model);
            links.entry(model).or_insert(id as u32);
        }
    }
    links
}

fn asset_kind(k: Kind, format: &str) -> AssetKind {
    if matches!(k, Kind::Data) && format.contains("clip dictionary") && family(format) == "clip dictionary" {
        return AssetKind::Animation;
    }
    match k {
        Kind::Archive => AssetKind::Archive,
        Kind::Video => AssetKind::Video,
        Kind::Texture => AssetKind::Texture,
        Kind::Model => AssetKind::Model,
        Kind::Audio => AssetKind::Audio,
        Kind::Data => AssetKind::Data,
    }
}

fn tree(ix: &Index) -> Tree {
    // chomp-vfs lists archives depth-first, each after its parent.
    let mut nodes: Vec<Node> = ix
        .archives
        .iter()
        .map(|a| Node {
            // "pack/story000/story000.rpf" shows as its file name.
            name: a.name.rsplit('/').next().unwrap_or(&a.name).to_string().into(),
            depth: a.depth,
            children: Vec::new(),
            entries: a.entries,
            bytes: a.bytes,
            indexed: matches!(a.status, Status::Ok),
            error: match &a.status {
                Status::Error(e) => Some(crate::i18n::tr_error(e).into()),
                _ => None,
            },
            last: 0,
        })
        .collect();
    let mut roots = Vec::new();
    for (i, a) in ix.archives.iter().enumerate() {
        match a.parent {
            Some(p) => nodes[p as usize].children.push(i as u32),
            None => roots.push(i as u32),
        }
    }
    for i in (0..nodes.len()).rev() {
        nodes[i].last = nodes[i].children.last().map_or(i as u32, |&c| nodes[c as usize].last);
    }
    Tree { nodes, roots }
}

pub fn human_size(b: u64) -> String {
    const K: u64 = 1024;
    if b >= K * K * K {
        format!("{} GB", dec(b as f64 / (K * K * K) as f64, 1))
    } else if b >= K * K {
        format!("{} MB", dec(b as f64 / (K * K) as f64, 1))
    } else {
        format!("{} KB", b.div_ceil(K))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn animation_kind_uses_indexed_format() {
        use super::{asset_kind, AssetKind, Kind};
        assert_eq!(asset_kind(Kind::Data, "resource · clip dictionary v1"), AssetKind::Animation);
        assert_eq!(asset_kind(Kind::Data, "zlib · resource · clip dictionary v2"), AssetKind::Animation);
        assert_eq!(asset_kind(Kind::Data, "resource · drawable v1"), AssetKind::Data);
        assert_eq!(asset_kind(Kind::Model, "resource · clip dictionary v1"), AssetKind::Model);
    }

    #[test]
    fn families() {
        for (f, want) in [
            ("resource · clip dictionary v1", "clip dictionary"),
            ("resource 0x49 v3", "resource 0x49"),
            ("zlib · XML", "XML"),
            ("zlib · RBF0", "binary XML"),
            ("zlib · 01000102", "binary"),
            ("audio", "AWC audio"),
            ("RPF9", "RPF9"),
            ("zlib · PSIN", "PSIN"),
        ] {
            assert_eq!(super::family(f), want);
        }
        assert_eq!(super::slug("binary XML"), "binary-xml");
    }
}
