//! What the screens show, built from the installation's index (chomp-vfs).

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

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
    pub encoding: Option<std::sync::Arc<chomp_vfs::EntryEncoding>>,
    /// Top-level archive file (index into the install's archives).
    pub file: u32,
    pub format: SharedString,
    /// The format's family, an index into [`Library::families`].
    pub family: u16,
    pub modified: bool,
}

impl Asset {
    pub fn read(&self, file: &std::path::Path) -> Result<Vec<u8>, chomp_vfs::rpf9::Error> {
        chomp_vfs::read_entry(file, self.offset, self.stored, self.size, self.encoding.as_deref())
    }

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

/// A model a script places in the world.
#[derive(Clone, Debug)]
pub struct ScriptedPlacement {
    pub asset: u32,
    pub position: [f32; 3],
    /// The script that places it.
    pub script: u32,
    /// The animscene the script has it play, and which of its entities it is.
    pub scene: Option<(u32, u32)>,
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
    /// The textures each part is worn with; see [`Library::worn_textures`].
    worn_textures: std::sync::OnceLock<HashMap<u64, (u32, Vec<u64>)>>,
    /// The tint palettes' pictures (RGBA and width), by id; none where the
    /// game has no such palette.
    tint_palettes: std::sync::Mutex<HashMap<u32, Option<std::sync::Arc<(Vec<u8>, usize)>>>>,
    /// Ped body-part skin texture catalogs (`0x4eeb_5ccd` PSOs), loaded lazily
    /// when a character references a skin texture hash absent from TTDB.
    skin_catalogs: std::sync::OnceLock<chomp_vfs::palettes::SkinCatalogs>,
    decoration_atlases: std::sync::OnceLock<Option<HashMap<u32, (u32, Vec<chomp_vfs::characters::DecorationLayer>)>>>,
    /// Every part people can wear, by body rig, read when a character is first shown.
    wardrobe: std::sync::OnceLock<crate::wardrobe::Wardrobe>,
    /// The vehicles' colours, found when a vehicle is first shown.
    vehicle_looks: std::sync::OnceLock<chomp_vfs::vehicle_looks::VehicleLooks>,
    /// The finest level of detail of each model the vehicles' catalogs list,
    /// by the path hash of its plainest.
    vehicle_models: std::sync::OnceLock<HashMap<u64, u32>>,
    /// The hair colour documents, found when a character is first shown.
    hair_colours: std::sync::OnceLock<chomp_vfs::hair_colour::HairColours>,
    pub rigs: std::sync::OnceLock<Vec<(u32, std::collections::HashSet<u32>)>>,
    body_shapes: std::sync::OnceLock<BodyShapeResources>,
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
    /// What the model on screen was made from, for its other looks.
    pub model_textures: std::sync::Mutex<Option<crate::app::ModelTextures>>,
    /// The mod's pictures by texture hash: the 3D view shows these instead.
    pub mod_pictures: std::sync::Mutex<std::collections::HashMap<u64, std::path::PathBuf>>,
}

/// Metadata and compiled rig records used by character body shape previews.
pub struct BodyShapeResources {
    pub data: chomp_vfs::body_shape::ShapeData,
    records: HashMap<(String, String), Vec<u8>>,
}
impl BodyShapeResources {
    pub fn record(&self, entry: &chomp_vfs::body_shape::RigEntry) -> Option<&[u8]> {
        self.records.get(&(entry.dictionary.to_ascii_lowercase(), entry.path.clone())).map(Vec::as_slice)
    }
}

impl Library {
    pub fn file_path(&self, a: &Asset) -> std::path::PathBuf {
        self.install.root.join(&self.install.archives[a.file as usize])
    }

    /// What the files called by these hashes are called, where known.
    pub fn names_of(&self, (hashes, keys): &(HashSet<u32>, HashSet<u64>)) -> (HashMap<u32, SharedString>, HashMap<u64, SharedString>) {
        let mut out = (HashMap::new(), HashMap::new());
        for a in self.assets.iter().filter(|a| !is_hash_name(a)) {
            if let Some(h) = a.hash.filter(|h| hashes.contains(h)) {
                out.0.entry(h).or_insert_with(|| a.name.clone());
            }
            if let Some(h) = a.hash64.filter(|h| keys.contains(h)) {
                out.1.entry(h).or_insert_with(|| a.name.clone());
            }
        }
        out
    }

    /// The models the scripts place in the world (see
    /// [`chomp_vfs::script::Script::placements`]): those whose key is an
    /// asset's, a model or character before anything else of that key.
    pub fn scripted_placements(&self) -> Vec<ScriptedPlacement> {
        use rayon::prelude::*;
        let mut by_key: HashMap<u64, u32> = HashMap::new();
        for (id, a) in self.assets.iter().enumerate() {
            let Some(h) = a.hash64 else { continue };
            let rank = |a: &Asset| match a.kind { AssetKind::Character => 0, AssetKind::Model => 1, _ => 2 };
            by_key.entry(h).and_modify(|e| if rank(a) < rank(&self.assets[*e as usize]) { *e = id as u32 }).or_insert(id as u32);
        }
        let scripts: Vec<u32> = (0..self.assets.len() as u32).filter(|&i| self.assets[i as usize].format.contains("· script")).collect();
        let scenes: HashMap<u32, u32> = self.assets.iter().enumerate().filter(|(_, a)| a.format.contains("· animscene")).filter_map(|(i, a)| Some((a.hash?, i as u32))).collect();
        // Furthest a scene puts a model from where its script does.
        const SCENE_REACH: f32 = 5.;
        let mut out: Vec<ScriptedPlacement> = scripts.par_iter().flat_map_iter(|&id| {
            let a = &self.assets[id as usize];
            let found = a.read(&self.file_path(a)).ok().map(|b| {
                let Some(s) = chomp_vfs::script::Script::read(&b) else { return Vec::new() };
                let placed: Vec<_> = s.placements().into_iter().filter_map(|p| Some((p.model, *by_key.get(&p.model)?, p.position))).collect();
                if placed.is_empty() {
                    return Vec::new();
                }
                // Where the scenes it names put their models.
                let played: Vec<(u64, glam::Vec3, (u32, u32))> = s.hashes().iter().filter_map(|h| scenes.get(h)).filter_map(|&scene| {
                    let a = &self.assets[scene as usize];
                    let read = chomp_vfs::animscene::parse(&a.read(&self.file_path(a)).ok()?)?;
                    Some(read.entities.iter().filter_map(|e| Some((e.model?, read.opening(e.id)?.place.w_axis.truncate(), (scene, e.id)))).collect::<Vec<_>>())
                }).flatten().collect();
                placed.into_iter().map(|(model, asset, position)| {
                    let far = |at: &glam::Vec3| at.distance(glam::Vec3::from(position));
                    let scene = played.iter().filter(|(m, at, _)| *m == model && far(at) < SCENE_REACH).min_by(|a, b| far(&a.1).total_cmp(&far(&b.1))).map(|p| p.2);
                    ScriptedPlacement { asset, position, script: id, scene }
                }).collect::<Vec<_>>()
            });
            found.unwrap_or_default()
        }).collect();
        out.sort_by(|a, b| (a.script, a.asset).cmp(&(b.script, b.asset)).then(a.position[0].total_cmp(&b.position[0])));
        out.dedup_by(|a, b| a.asset == b.asset && a.position == b.position);
        out
    }

    /// The clothing palettes: the PSO whose layout is theirs. It is among
    /// the biggest, so the biggest are looked at first.
    pub fn palettes(&self) -> Option<&chomp_vfs::palettes::Palettes> {
        self.palettes
            .get_or_init(|| {
                let mut psos: Vec<&Asset> = self.assets.iter().filter(|a| a.kind == AssetKind::Data && a.format.contains("PSO")).collect();
                psos.sort_by_key(|a| std::cmp::Reverse(a.size));
                psos.into_iter().find_map(|a| {
                    chomp_vfs::palettes::Palettes::parse(&a.read(&self.file_path(a)).ok()?)
                })
            })
            .as_ref()
    }

    /// Each part's slot category and the first textures any composition puts
    /// on it, by the part's key: what is laid out for its UVs.
    pub fn worn_textures(&self) -> &HashMap<u64, (u32, Vec<u64>)> {
        use rayon::prelude::*;
        self.worn_textures.get_or_init(|| {
            let read: Vec<Vec<chomp_vfs::characters::Worn>> = self.assets.par_iter().filter(|a| a.format.starts_with("resource 0x71 ")).filter_map(|a| {
                let data = a.read(&self.file_path(a)).ok()?;
                let mut worn = chomp_vfs::characters::slot_options(&data);
                worn.extend(chomp_vfs::characters::outfit_with_decorations(&data, None).0);
                Some(worn)
            }).collect();
            // The tints they ask for sit in one dictionary, found by looking
            // through all: now, while nobody waits for it.
            if let Some(tint) = read.iter().flatten().find_map(|w| w.tint.as_ref()) {
                self.tint_palette(tint.palette);
            }
            let mut out: HashMap<u64, (u32, Vec<u64>)> = HashMap::new();
            for w in read.into_iter().flatten().filter(|w| !w.first_person) {
                let Some(&first) = w.textures.first().filter(|&&h| h != 0) else { continue };
                let textures = &mut out.entry(w.key).or_insert((w.category, Vec::new())).1;
                if !textures.contains(&first) {
                    textures.push(first);
                }
            }
            out
        })
    }

    /// A tint palette's picture: the texture its id names, wherever among
    /// the texture dictionaries it is. They sit together, so the others of
    /// the dictionary that has it are kept too.
    pub fn tint_palette(&self, id: u32) -> Option<std::sync::Arc<(Vec<u8>, usize)>> {
        use chomp_vfs::texture;
        use rayon::prelude::*;
        if let Some(known) = self.tint_palettes.lock().unwrap().get(&id) {
            return known.clone();
        }
        let found = self.assets.par_iter().filter(|a| a.format.contains("texture dictionary")).find_map_any(|a| {
            let data = a.read(&self.file_path(a)).ok()?;
            let textures = texture::dictionary(&data, a.size as usize).ok()?;
            let size = textures.iter().find(|t| t.hash == Some(id)).map(|t| (t.width, t.height, t.format))?;
            Some(textures.iter().filter(|t| (t.width, t.height, t.format) == size).filter_map(|t| {
                let codec = texture::Codec::of(t.format)?;
                let layout = texture::Layout::tiled(t, codec).ok()?;
                let rgba = texture::picture(data.get(t.data..)?, t, codec, &layout).ok()?;
                Some((t.hash?, std::sync::Arc::new((rgba, t.width as usize))))
            }).collect::<Vec<_>>())
        });
        let mut known = self.tint_palettes.lock().unwrap();
        for (hash, picture) in found.into_iter().flatten() {
            known.insert(hash, Some(picture));
        }
        known.entry(id).or_insert(None).clone()
    }

    /// Ped skin/body-part texture catalogs (`0x4eeb_5ccd` PSOs), parsed in
    /// parallel once on demand when a character has a missing/unreadable skin hash.
    pub fn skin_catalogs(&self) -> &chomp_vfs::palettes::SkinCatalogs {
        use rayon::prelude::*;
        self.skin_catalogs.get_or_init(|| {
            let psos: Vec<&Asset> = self.assets.iter()
                .filter(|a| a.kind == AssetKind::Data && a.format.contains("PSO") && a.size < 2_000_000)
                .collect();
            let stamp = skin_catalog_cache_stamp(self, &psos);
            let cache = skin_catalog_cache_file();
            if let (Some(stamp), Some(path)) = (&stamp, &cache)
                && let Some(catalogs) = load_skin_catalog_cache(path, stamp)
            {
                let mut out = chomp_vfs::palettes::SkinCatalogs::default();
                for catalog in catalogs {
                    out.add_catalog(catalog);
                }
                return out;
            }
            let parsed: Vec<Vec<(u64, [u8; 3])>> = psos
                .par_iter()
                .filter_map(|a| skin_catalog_from_asset(self, a))
                .collect();
            let mut out = chomp_vfs::palettes::SkinCatalogs::default();
            for catalog in &parsed {
                out.add_catalog(catalog.clone());
            }
            if let (Some(stamp), Some(path)) = (&stamp, &cache) {
                save_skin_catalog_cache(path, stamp, &parsed);
            }
            out
        })
    }

    /// Every part people can wear, by body rig and category.
    pub fn wardrobe(&self) -> &crate::wardrobe::Wardrobe {
        self.wardrobe.get_or_init(|| crate::wardrobe::Wardrobe::build(self))
    }

    /// Finds the decoration catalog by its metadata schema.
    pub fn decoration_atlases(&self) -> Option<&HashMap<u32, (u32, Vec<chomp_vfs::characters::DecorationLayer>)>> {
        self.decoration_atlases.get_or_init(|| {
            let mut candidates: Vec<_> = self.assets.iter()
                .filter(|asset| asset.kind == AssetKind::Data && asset.format.contains("PSO"))
                .collect();
            candidates.sort_by_key(|asset| std::cmp::Reverse(asset.size));
            candidates.into_iter().find_map(|asset| {
                let data = asset.read(&self.file_path(asset)).ok()?;
                chomp_vfs::characters::decoration_atlases(&data)
            })
        }).as_ref()
    }

    /// The looks of every vehicle: the metadata documents that list them,
    /// told apart from the others by their layout. They are among the
    /// biggest, so the biggest are looked at first.
    pub fn vehicle_looks(&self) -> &chomp_vfs::vehicle_looks::VehicleLooks {
        use rayon::prelude::*;
        self.vehicle_looks.get_or_init(|| {
            let mut docs: Vec<&Asset> = self.assets.iter().filter(|a| a.kind == AssetKind::Data && (a.format.contains("PSO") || a.format.starts_with("resource"))).collect();
            docs.sort_by_key(|a| std::cmp::Reverse(a.size));
            let mut looks = chomp_vfs::vehicle_looks::VehicleLooks::default();
            let mut of_looks: Vec<&Asset> = Vec::new();
            for a in docs {
                if looks.is_complete() {
                    break;
                }
                if a.read(&self.file_path(a)).is_ok_and(|data| looks.add(&data)) {
                    of_looks.push(a);
                }
            }
            // Most liveries are in small documents of their own, beside the
            // looks and of the same format.
            let liveries: Vec<_> = self.assets.par_iter().filter(|a| of_looks.iter().any(|d| d.file == a.file && d.dir == a.dir && d.format == a.format)).filter_map(|a| Some(chomp_vfs::vehicle_looks::liveries(&a.read(&self.file_path(a)).ok()?))).collect();
            for found in liveries {
                looks.add_liveries(found);
            }
            // One document, again among the biggest, places every sign.
            let mut docs: Vec<&Asset> = self.assets.iter().filter(|a| a.kind == AssetKind::Data && a.format.contains("PSO")).collect();
            docs.sort_by_key(|a| std::cmp::Reverse(a.size));
            let places = docs.par_iter().with_max_len(1).find_map_first(|a| {
                let found = chomp_vfs::vehicle_looks::sign_places(&a.read(&self.file_path(a)).ok()?);
                (!found.is_empty()).then_some(found)
            });
            if let Some(found) = places {
                looks.add_sign_places(found);
            }
            looks
        })
    }

    /// The asset of a model vehicles are put together from, in its finest
    /// level of detail.
    pub fn vehicle_model(&self, hash: u64) -> Option<u32> {
        use rayon::prelude::*;
        let models = self.vehicle_models.get_or_init(|| {
            let plain = self.vehicle_looks().models();
            let models = || self.assets.iter().enumerate().filter(|(_, a)| a.format.contains("fragment") || a.format.contains("drawable"));
            // A model is listed by a catalog of its own archive.
            let archives: std::collections::HashSet<u32> = models().filter(|(_, a)| a.hash64.is_some_and(|h| plain.contains(&h))).map(|(_, a)| a.archive).collect();
            let listed: Vec<(u64, u64)> = self.assets.par_iter()
                .filter(|a| a.kind == AssetKind::Data && a.format.contains("PSO") && archives.contains(&a.archive))
                .flat_map_iter(|a| a.read(&self.file_path(a)).map(|d| chomp_vfs::vehicles::finest(&d)).unwrap_or_default())
                .filter(|l| plain.contains(&l.0))
                .chain(plain.par_iter().map(|&h| (h, h)))
                .collect();
            let wanted: std::collections::HashSet<u64> = listed.iter().map(|l| l.1).collect();
            let assets: HashMap<u64, u32> = models().filter_map(|(k, a)| Some((a.hash64.filter(|h| wanted.contains(h))?, k as u32))).collect();
            let mut out = HashMap::new();
            for (name, finest) in &listed {
                if let Some(&k) = assets.get(finest) {
                    out.entry(*name).or_insert(k);
                }
            }
            out
        });
        models.get(&hash).copied()
    }

    /// The hair colours: the two RBF documents that define them, told apart
    /// from the others by what they hold. Both are large for RBF, so the
    /// biggest are looked at first.
    pub fn hair_colours(&self) -> &chomp_vfs::hair_colour::HairColours {
        self.hair_colours.get_or_init(|| {
            let mut docs: Vec<&Asset> = self.assets.iter().filter(|a| a.format.contains("RBF0")).collect();
            docs.sort_by_key(|a| std::cmp::Reverse(a.size));
            let mut colours = chomp_vfs::hair_colour::HairColours::default();
            for a in docs {
                if colours.is_complete() {
                    break;
                }
                if let Ok(data) = a.read(&self.file_path(a)) {
                    colours.add(&data);
                }
            }
            colours
        })
    }

    /// Load the body-shape documents and rig dictionaries once per installation.
    pub fn body_shapes(&self) -> &BodyShapeResources {
        use rayon::prelude::*;
        self.body_shapes.get_or_init(|| {
            // Wherever they are: what they hold says which they are.
            let docs: Vec<&Asset> = self.assets.iter().filter(|a| a.format.contains("PSO") || a.format.contains("RBF0")).collect();
            let mut data = chomp_vfs::body_shape::ShapeData::default();
            let matches: Vec<_> = docs.par_iter().filter_map(|a| {
                let bytes = a.read(&self.file_path(a)).ok()?;
                chomp_vfs::body_shape::may_define(&bytes).then_some(bytes)
            }).collect();
            for bytes in matches { data.add(&bytes); }
            let found: Vec<Vec<_>> = self.assets.par_iter().filter(|a| a.format.contains("rig v")).filter_map(|a| {
                let bytes = a.read(&self.file_path(a)).ok()?;
                let name = chomp_vfs::animation::dictionary(&bytes).ok()?.name.to_ascii_lowercase();
                Some(chomp_vfs::rig::dictionary(&bytes).into_iter().filter_map(|(path, range)| Some(((name.clone(), path), bytes.get(range)?.to_vec()))).collect())
            }).collect();
            let mut records = HashMap::new();
            for (at, record) in found.into_iter().flatten() {
                records.entry(at).or_insert(record);
            }
            BodyShapeResources { data, records }
        })
    }

    /// Reads what every character needs, so the first one opened need not
    /// wait for it.
    pub fn prepare_characters(&self) {
        self.palettes();
        self.decoration_atlases();
        self.skin_catalogs();
        self.worn_textures();
        self.hair_colours();
        self.body_shapes();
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
                    encoding: i.encoding,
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
        Self { install, assets, tree, bvh, characters, vehicles, grooms, assemblies, first_assembly, population_models, palettes: Default::default(), worn_textures: Default::default(), tint_palettes: Default::default(), skin_catalogs: Default::default(), decoration_atlases: Default::default(), wardrobe: Default::default(), vehicle_looks: Default::default(), vehicle_models: Default::default(), hair_colours: Default::default(), rigs: Default::default(), body_shapes: Default::default(), subtitle_files, text_tables, movie_subtitles: Default::default(), index_ms: ix.millis, indexed, families, kind_counts: by_kind, named, archive_search, format_search, ttdb, model_textures: Default::default(), mod_pictures: Default::default() }
    }
}

/// The skin catalog in `asset`, if it is one. The whole entry is read: a
/// PSO's layout cannot be relied on from its first bytes.
fn skin_catalog_from_asset(lib: &Library, asset: &Asset) -> Option<Vec<(u64, [u8; 3])>> {
    let data = asset.read(&lib.file_path(asset)).ok()?;
    chomp_vfs::palettes::SkinCatalogs::parse_catalog(&data)
}

fn skin_catalog_cache_file() -> Option<std::path::PathBuf> {
    Some(std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("chomp").join("skin-catalogs.bin"))
}

fn skin_catalog_cache_stamp(lib: &Library, psos: &[&Asset]) -> Option<String> {
    use std::time::UNIX_EPOCH;

    let mut hash = std::collections::hash_map::DefaultHasher::new();
    // Bump this when the cache contents or catalog parser changes.
    "chomp skin catalogs v2".hash(&mut hash);
    lib.install.root.hash(&mut hash);
    psos.len().hash(&mut hash);

    let mut files: Vec<u32> = psos.iter().map(|a| a.file).collect();
    files.sort_unstable();
    files.dedup();
    for file in files {
        let relative = lib.install.archives.get(file as usize)?;
        let path = lib.install.root.join(relative);
        let metadata = std::fs::metadata(&path).ok()?;
        metadata.len().hash(&mut hash);
        metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos().hash(&mut hash);
        relative.hash(&mut hash);
    }
    for asset in psos {
        asset.file.hash(&mut hash);
        asset.offset.hash(&mut hash);
        asset.stored.hash(&mut hash);
        asset.size.hash(&mut hash);
        asset.format.as_ref().hash(&mut hash);
    }
    Some(format!("chomp skin catalogs v2 {:016x}", hash.finish()))
}

fn load_skin_catalog_cache(path: &std::path::Path, stamp: &str) -> Option<Vec<Vec<(u64, [u8; 3])>>> {
    let bytes = std::fs::read(path).ok()?;
    let header_end = bytes.iter().position(|&b| b == b'\n')?;
    if &bytes[..header_end] != stamp.as_bytes() {
        return None;
    }
    let mut at = header_end + 1;
    let count = cache_u32(&bytes, &mut at)? as usize;
    if count > 100_000 {
        return None;
    }
    let mut catalogs = Vec::with_capacity(count);
    for _ in 0..count {
        let entries = cache_u32(&bytes, &mut at)? as usize;
        if entries > bytes.len().saturating_sub(at) / 11 {
            return None;
        }
        let mut catalog = Vec::with_capacity(entries);
        for _ in 0..entries {
            let hash = u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?);
            at += 8;
            let rgb = bytes.get(at..at + 3)?.try_into().ok()?;
            at += 3;
            catalog.push((hash, rgb));
        }
        catalogs.push(catalog);
    }
    (at == bytes.len()).then_some(catalogs)
}

fn cache_u32(bytes: &[u8], at: &mut usize) -> Option<u32> {
    let value = u32::from_le_bytes(bytes.get(*at..*at + 4)?.try_into().ok()?);
    *at += 4;
    Some(value)
}

fn save_skin_catalog_cache(path: &std::path::Path, stamp: &str, catalogs: &[Vec<(u64, [u8; 3])>]) {
    let Some(parent) = path.parent() else { return };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let mut bytes = stamp.as_bytes().to_vec();
    bytes.push(b'\n');
    bytes.extend_from_slice(&(catalogs.len() as u32).to_le_bytes());
    for catalog in catalogs {
        bytes.extend_from_slice(&(catalog.len() as u32).to_le_bytes());
        for &(hash, rgb) in catalog {
            bytes.extend_from_slice(&hash.to_le_bytes());
            bytes.extend_from_slice(&rgb);
        }
    }
    let _ = std::fs::write(path, bytes);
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
    if matches!(k, Kind::Data) && family(format) == "script" {
        return AssetKind::Script;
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
        assert_eq!(asset_kind(Kind::Data, "resource · script v4"), AssetKind::Script);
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
