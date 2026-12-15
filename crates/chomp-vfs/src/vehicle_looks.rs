//! The looks a vehicle comes in: the colour and the material of each part.
//!
//! A vehicle's paint vertices carry a part number ([`crate::mesh::Mesh::vehicle_slots`]),
//! and its looks say what each number wears. They are in two resident PSOs
//! listing records keyed by a 32-bit id (field `e6e17f14`), which refer to
//! each other across both documents; records of different types may share an
//! id, so a reference is followed by type and id:
//! - a preset (`51019114`) is one look of a vehicle (`fb1f80ff`, its name's
//!   JOAAT): a list of components (`0caef606`), each a list of effects,
//!   one of which (`f5e9d7df`) brings further components;
//! - the effect `6225734f` names a set of part numbers, with a priority;
//! - `501ff112` ties such a name to a colour group: the part's own, or one
//!   the vehicle's parts share (its primary paint); flags say which of the
//!   group's values it takes, and of two groups the higher priority counts;
//! - `c328e66e` gives a group its colour, `84f5099b` its specular colour by
//!   finish, `1f6c6730` its finish, `b94308f5` a whole material and the
//!   colour over it.
//!
//! Part numbers no preset mentions wear the material of a table for the
//! whole class of vehicle (`c643d0f4`), one material per number. The class
//! is one of the vehicle's tags (`e59aa857`), or, where none is, that of the
//! table the look's own materials agree with. The tables name no colour;
//! these parts take the one looks most often give that material.
//!
//! A look may have a livery (effect `44cc9d8c`, record `d62c0436`): a tiled
//! texture, laid over the body on its second set of coordinates, whose B
//! numbers each texel's region (`16 · B`). For each of the shared paints a
//! list says what the regions wear, `ff` those it does not name; a mask says
//! which of them cover the paint. Most are a wrap: one coat all over.
//!
//! A material's surface holds its metalness and roughness at both ends of
//! the mask texture's range: the vehicle shaders take the metalness at the
//! mask's R and the roughness at its G.

use crate::pso::{Document, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

const ID: u32 = 0xe6e1_7f14;
const PRESET: u32 = 0x5101_9114;
const COMPONENT: u32 = 0x0cae_f606;
const BUNDLE: u32 = 0xf5e9_d7df;
const PARTS: u32 = 0x6225_734f;
const LINK: u32 = 0x501f_f112;
const BODY_COLOUR: u32 = 0xc328_e66e;
const SPECULAR: u32 = 0x84f5_099b;
const FINISH: u32 = 0x1f6c_6730;
const GROUP_MATERIAL: u32 = 0xb943_08f5;
const MATERIAL: u32 = 0x9e4d_e959;
const SURFACE: u32 = 0x307f_162c;
const LAYER: u32 = 0xf137_9639;
const COLOUR: u32 = 0xe50e_fcde;
const VEHICLE: u32 = 0xe59a_a857;
const CLASS_MATERIALS: u32 = 0xc643_d0f4;
const HAS_LIVERY: u32 = 0x44cc_9d8c;
const LIVERY: u32 = 0xd62c_0436;

/// The vehicle's shared paints (primary, secondary and tertiary), each with
/// the livery field that says what it wears by region.
const SHARED: [(u32, u32); 3] = [(0x7ed7_6b9f, 0xd6e7_be1f), (0x4c44_0679, 0x984c_b76a), (0xa161_30b6, 0x877c_2010)];

/// A part's colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Paint {
    /// sRGB.
    Colour([u8; 3]),
    /// A gradient: the palette texture's row `row`, array layer `layer`,
    /// along the G of the material's shade texture.
    Palette { row: u8, layer: u8 },
}

/// What one part wears.
#[derive(Debug, Clone, PartialEq)]
pub struct Surface {
    pub paint: Paint,
    /// At 0 and at 1 of the mask's R.
    pub metalness: [f32; 2],
    /// At 0 and at 1 of the mask's G.
    pub roughness: [f32; 2],
    /// What the surface reflects head-on (sRGB): metallic and pearl paint.
    pub specular: Option<[u8; 3]>,
    /// What covers it in places.
    pub pattern: Option<Arc<Pattern>>,
}

/// A livery over a part's paint, on the part's second set of coordinates
/// ([`crate::mesh::Mesh::uv_sets`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    /// A texture: R how far the coat covers the paint (all from 1/2 up), G
    /// where along a palette's gradient it is, B its region ([`region`]).
    pub texture: u64,
    /// How often it repeats over the coordinates' range.
    pub tiling: f32,
    /// What each region wears; none where the part's own paint shows.
    pub coats: [Option<Surface>; 16],
}

/// The region a livery texel's B numbers, as the vehicle shaders read it.
pub fn region(b: u8) -> usize {
    (usize::from(b) * 16 / 255).min(15)
}

/// How far a livery texel's R lets the coat cover the paint, as the vehicle
/// shaders read it.
pub fn coverage(r: u8) -> f32 {
    ((f32::from(r) / 255.0 - 0.1) * 2.5).clamp(0.0, 1.0)
}

#[derive(Debug)]
struct Livery {
    texture: u64,
    tiling: f32,
    /// The regions that cover the paint, a bit each.
    shown: u32,
    /// By [`SHARED`] paint: region (0xff: the others), colour, specular
    /// colour and material.
    coats: [Vec<(u32, u32, u32, u32)>; 3],
}

/// Paint groups name a finish, not a surface: this is the surface of the
/// gloss paints the data gives to parts painted on their own.
const PAINT_METALNESS: [f32; 2] = [0.0, 0.0];
const PAINT_ROUGHNESS: [f32; 2] = [0.0, 0.12];

/// A look: what each part number wears, where the data says.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    pub id: u32,
    pub surfaces: Vec<Option<Surface>>,
}

impl Look {
    pub fn surface(&self, slot: u16) -> Option<&Surface> {
        self.surfaces.get(slot as usize)?.as_ref()
    }
}

#[derive(Debug)]
struct Link {
    group: u32,
    priority: u32,
    colour: bool,
    specular: bool,
    finish: bool,
    material: bool,
}

#[derive(Debug)]
enum Effect {
    Bundle(Vec<u32>),
    Parts { name: u32, priority: u32, slots: Vec<u8> },
    Link(u32, Link),
    Colour { group: u32, colour: u32 },
    /// By finish type.
    Specular { group: u32, colours: Vec<(u32, u32)> },
    Finish { group: u32, kind: u32 },
    Material { group: u32, material: u32, over: u32 },
    Livery(u32),
}

/// Every vehicle's looks, from the documents given to [`Self::add`].
#[derive(Debug, Default)]
pub struct VehicleLooks {
    /// Each vehicle's presets: id and components.
    presets: HashMap<u32, Vec<(u32, Vec<u32>)>>,
    components: HashMap<u32, Vec<u32>>,
    effects: HashMap<u32, Vec<Effect>>,
    /// Material: the layer wear lays bare, and its surface.
    materials: HashMap<u32, (u32, u32)>,
    surfaces: HashMap<u32, ([f32; 2], [f32; 2])>,
    layers: HashMap<u32, Paint>,
    colours: HashMap<u32, [u8; 3]>,
    /// Each vehicle's tags.
    tags: HashMap<u32, Vec<u32>>,
    /// A class of vehicle and its material for each part number.
    classes: Vec<(u32, Vec<u32>)>,
    /// How often looks give a material each colour.
    given: HashMap<u32, BTreeMap<u32, usize>>,
    liveries: HashMap<u32, Livery>,
}

fn bits(v: &Value, name: u32) -> u32 {
    match v.get(name) {
        Some(Value::Int(x)) => *x as u32,
        Some(Value::Float(x)) => x.to_bits(),
        _ => 0,
    }
}

fn ids(v: &Value, name: u32) -> Vec<u32> {
    v.get(name).map(Value::list).unwrap_or_default().iter().filter_map(|x| x.int().map(|x| x as u32)).collect()
}

/// The low byte is red.
fn rgb(word: u32) -> [u8; 3] {
    let [r, g, b, _] = word.to_le_bytes();
    [r, g, b]
}

impl VehicleLooks {
    /// Reads a document's records. False when it is not one of these.
    pub fn add(&mut self, data: &[u8]) -> bool {
        // Told from the other documents by its layout's types, without
        // decoding it.
        let Some(doc) = Document::resident_all(data) else { return false };
        if !doc.structures.contains_key(&COMPONENT) || !(doc.structures.contains_key(&PRESET) || doc.structures.contains_key(&LAYER)) {
            return false;
        }
        let Some(Value::Struct(_, fields)) = doc.pointer_root() else { return false };
        let before = self.components.len() + self.presets.len() + self.layers.len();
        for record in fields.iter().flat_map(|(_, v)| v.list()) {
            self.record(record);
        }
        self.components.len() + self.presets.len() + self.layers.len() > before
    }

    /// True when every kind of record has been seen.
    pub fn is_complete(&self) -> bool {
        !(self.presets.is_empty() || self.components.is_empty() || self.effects.is_empty() || self.materials.is_empty() || self.surfaces.is_empty() || self.layers.is_empty() || self.colours.is_empty())
    }

    fn record(&mut self, r: &Value) {
        let Some(kind) = r.type_name() else { return };
        let id = bits(r, ID);
        let mut effect = |e| self.effects.entry(id).or_default().push(e);
        match kind {
            PRESET => self.presets.entry(bits(r, 0xfb1f_80ff)).or_default().push((id, ids(r, 0xe89b_8540))),
            COMPONENT => {
                self.components.insert(id, ids(r, 0x61e1_e572));
            }
            BUNDLE => effect(Effect::Bundle(ids(r, 0xbf34_0aab))),
            PARTS => effect(Effect::Parts {
                name: bits(r, 0x662d_9b79),
                priority: priority(r),
                slots: ids(r, 0xe9bf_9f2d).into_iter().filter_map(|s| u8::try_from(s).ok()).collect(),
            }),
            LINK => effect(Effect::Link(bits(r, 0x662d_9b79), Link {
                group: bits(r, 0x178c_c382),
                priority: priority(r),
                colour: bits(r, 0xc8d2_7281) != 0,
                specular: bits(r, 0xa1f6_0489) != 0,
                finish: bits(r, 0xdb4b_dec4) != 0,
                material: bits(r, 0x7a84_e7bf) != 0,
            })),
            BODY_COLOUR => effect(Effect::Colour { group: bits(r, 0xca20_65a9), colour: bits(r, 0xc8d2_7281) }),
            SPECULAR => effect(Effect::Specular {
                group: bits(r, 0xca20_65a9),
                colours: r.get(0x413f_da43).map(Value::list).unwrap_or_default().iter().map(|e| (bits(e, 0xfe2c_f67c), bits(e, 0xa1f6_0489))).collect(),
            }),
            FINISH => effect(Effect::Finish { group: bits(r, 0xca20_65a9), kind: bits(r, 0xfe2c_f67c) }),
            GROUP_MATERIAL => {
                let (material, over) = (bits(r, 0x7a84_e7bf), bits(r, 0x2c89_a8d2));
                effect(Effect::Material { group: bits(r, 0xca20_65a9), material, over });
                *self.given.entry(material).or_default().entry(over).or_default() += 1;
            }
            VEHICLE => {
                self.tags.insert(bits(r, 0xec41_bd9c), ids(r, 0x48ae_a8be));
            }
            HAS_LIVERY => effect(Effect::Livery(bits(r, 0x5eb5_e655))),
            LIVERY => {
                self.liveries.insert(id, Livery {
                    texture: r.get(0x4363_c5d0).and_then(Value::int).unwrap_or(0),
                    tiling: f32::from_bits(bits(r, 0x8e53_dd5e)),
                    shown: bits(r, 0xc897_2740),
                    coats: SHARED.map(|(_, field)| {
                        r.get(field).map(Value::list).unwrap_or_default().iter().map(|c| (bits(c, 0x9150_1139), bits(c, 0x328f_860c), bits(c, 0xdd22_2aef), bits(c, 0xdb0f_3f7c))).collect()
                    }),
                });
            }
            CLASS_MATERIALS => self.classes.push((bits(r, 0x5aeb_d0e4), ids(r, 0xa2f0_7092))),
            MATERIAL => {
                self.materials.insert(id, (bits(r, 0x5cff_e5e0), bits(r, 0x2cc7_2f7c)));
            }
            SURFACE => {
                let f = |name| f32::from_bits(bits(r, name)).clamp(0.0, 1.0);
                self.surfaces.insert(id, ([f(0xf763_652d), f(0x09dd_33c1)], [f(0xe4be_3b70), f(0x26e5_d460)]));
            }
            LAYER => {
                // The shader reads the palette only where the layer's own
                // colour is black.
                let colour = rgb(bits(r, 0x5bdc_13e3));
                let row = bits(r, 0x9bdd_4c51);
                let paint = match (colour, u8::try_from(row)) {
                    ([0, 0, 0], Ok(row)) => Paint::Palette { row, layer: bits(r, 0x0971_4f5c) as u8 },
                    _ => Paint::Colour(colour),
                };
                self.layers.insert(id, paint);
            }
            COLOUR => {
                self.colours.insert(id, rgb(bits(r, 0x8d7d_1121)));
            }
            _ => {}
        }
    }

    /// How many looks a vehicle has, by its name's JOAAT.
    pub fn count(&self, vehicle: u32) -> usize {
        self.presets.get(&vehicle).map_or(0, Vec::len)
    }

    /// A vehicle's look number `n`, in the data's order.
    pub fn look(&self, vehicle: u32, n: usize) -> Option<Look> {
        let (id, components) = self.presets.get(&vehicle)?.get(n)?;
        let mut parts: Vec<(u32, u32, &[u8])> = Vec::new();
        let mut links: HashMap<u32, Vec<&Link>> = HashMap::new();
        let mut groups: HashMap<u32, Group> = HashMap::new();
        let mut livery = None;
        for e in self.effects_of(components) {
            match e {
                Effect::Bundle(_) => {}
                // The others name one the data does not define, or that
                // covers nothing.
                Effect::Livery(id) => livery = self.liveries.get(id).filter(|l| l.shown != 0).or(livery),
                Effect::Parts { name, priority, slots } => parts.push((*priority, *name, slots)),
                Effect::Link(name, link) => links.entry(*name).or_default().push(link),
                Effect::Colour { group, colour } => groups.entry(*group).or_default().colour = self.layers.get(colour).copied().or_else(|| self.colours.get(colour).map(|&c| Paint::Colour(c))),
                Effect::Specular { group, colours } => groups.entry(*group).or_default().specular = Some(colours),
                Effect::Finish { group, kind } => groups.entry(*group).or_default().finish = Some(*kind),
                Effect::Material { group, material, over } => groups.entry(*group).or_default().material = Some((*material, *over)),
            }
        }
        let coats: Option<[[Option<Surface>; 16]; 3]> = livery.map(|l| std::array::from_fn(|k| self.coats(l, k)));
        // The highest priority first; the order given settles the others.
        parts.sort_by_key(|p| std::cmp::Reverse(p.0));
        for l in links.values_mut() {
            l.sort_by_key(|l| std::cmp::Reverse(l.priority));
        }
        let mut surfaces = vec![None; 256];
        let mut materials = vec![None; 256];
        for (slot, surface) in surfaces.iter_mut().enumerate() {
            // The groups the part takes its values from, the first first.
            let worn: Vec<(&Link, &Group)> = parts
                .iter()
                .filter(|p| p.2.contains(&(slot as u8)))
                .filter_map(|p| links.get(&p.1))
                .flatten()
                .filter_map(|l| Some((*l, groups.get(&l.group)?)))
                .collect();
            materials[slot] = worn.iter().find_map(|(l, g)| g.material.filter(|_| l.material)).map(|m| m.0);
            let Some((at, paint)) = worn.iter().enumerate().find_map(|(k, (l, g))| Some((k, l.colour.then(|| self.paint(g)).flatten()?))) else { continue };
            let from = worn[at].1;
            // Where the coloured group names no material the paint's own
            // surface is meant, not that of the group it paints over.
            let material = if worn[at].0.material { Some(from) } else { worn.iter().find(|(l, g)| l.material && g.material.is_some()).map(|w| w.1) };
            let (metalness, roughness) = material
                .and_then(|g| g.material)
                .and_then(|(m, _)| self.surfaces.get(&self.materials.get(&m)?.1))
                .copied()
                .unwrap_or((PAINT_METALNESS, PAINT_ROUGHNESS));
            let specular = worn.iter().find(|(l, _)| l.specular).and_then(|(_, g)| {
                let kind = worn.iter().find(|(l, _)| l.finish)?.1.finish?;
                let colour = g.specular?.iter().find(|c| c.0 == kind)?.1;
                self.colours.get(&colour).copied().or_else(|| match self.layers.get(&colour)? {
                    Paint::Colour(c) => Some(*c),
                    Paint::Palette { .. } => None,
                })
            });
            let mut own = Surface { paint, metalness, roughness, specular, pattern: None };
            let shared = SHARED.iter().position(|s| s.0 == worn[at].0.group);
            if let (Some(l), Some(coats), Some(k)) = (livery, &coats, shared) {
                match &coats[k] {
                    // A wrap is the part's paint.
                    [Some(first), rest @ ..] if rest.iter().all(|c| c.as_ref() == Some(first)) => own = first.clone(),
                    coats if coats.iter().all(Option::is_none) => {}
                    coats => own.pattern = Some(Arc::new(Pattern { texture: l.texture, tiling: l.tiling, coats: coats.clone() })),
                }
            }
            *surface = Some(own);
        }
        if let Some(class) = self.class_materials(vehicle, &materials) {
            for (slot, &material) in class.iter().enumerate().take(surfaces.len()) {
                if surfaces[slot].is_none() {
                    surfaces[slot] = self.usual(materials[slot].unwrap_or(material));
                }
            }
        }
        Some(Look { id: *id, surfaces })
    }

    /// What each region of a livery wears over shared paint `k`.
    fn coats(&self, livery: &Livery, k: usize) -> [Option<Surface>; 16] {
        let colour = |id| self.layers.get(&id).copied().or_else(|| self.colours.get(&id).map(|&c| Paint::Colour(c)));
        let coat = |region: u32| {
            let &(_, paint, specular, material) = livery.coats[k].iter().find(|c| c.0 == region)?;
            let (metalness, roughness) = self.materials.get(&material).and_then(|m| self.surfaces.get(&m.1)).copied().unwrap_or((PAINT_METALNESS, PAINT_ROUGHNESS));
            let specular = match colour(specular) {
                Some(Paint::Colour(c)) => Some(c),
                _ => None,
            };
            Some(Surface { paint: colour(paint)?, metalness, roughness, specular, pattern: None })
        };
        std::array::from_fn(|region| {
            (livery.shown >> region & 1 != 0).then(|| coat(region as u32).or_else(|| coat(0xff))).flatten()
        })
    }

    /// The materials of the vehicle's class. Of a class's several tables,
    /// which differ little, the one nearest what the look wears.
    fn class_materials(&self, vehicle: u32, worn: &[Option<u32>]) -> Option<&[u32]> {
        let tags = self.tags.get(&vehicle).map(Vec::as_slice).unwrap_or_default();
        let agreeing = |table: &[u32]| table.iter().zip(worn).filter(|(m, w)| **w == Some(**m)).count();
        let tagged = self.classes.iter().any(|c| tags.contains(&c.0));
        let of: Vec<(usize, &(u32, Vec<u32>))> = self.classes.iter().filter(|c| !tagged || tags.contains(&c.0)).map(|c| (agreeing(&c.1), c)).collect();
        let most = of.iter().map(|c| c.0).max()?;
        let mut best = of.iter().filter(|c| c.0 == most).map(|c| c.1);
        let first = best.next()?;
        (tagged || most > 0 && best.all(|c| c.0 == first.0)).then_some(&first.1)
    }

    /// A material in the colour looks most often give it; for one no look
    /// uses, the one they give those with the same surface. Where none
    /// stands out (tyres come in many), what is under the material's paint.
    fn usual(&self, material: u32) -> Option<Surface> {
        let surface = |m: &u32| self.surfaces.get(&self.materials.get(m)?.1).copied();
        let own = surface(&material)?;
        let colour = |id: &u32| self.layers.get(id).copied().or_else(|| self.colours.get(id).map(|&c| Paint::Colour(c)));
        let most = |given: &BTreeMap<u32, usize>| {
            let known: Vec<_> = given.iter().filter_map(|(id, n)| Some((*n, colour(id)?))).collect();
            let top = known.iter().map(|c| c.0).max()?;
            let mut first = known.iter().filter(|c| c.0 == top);
            let paint = first.next()?.1;
            first.next().is_none().then_some(paint)
        };
        let paint = match self.given.get(&material) {
            Some(given) => most(given),
            None => {
                let mut all = BTreeMap::new();
                for (id, n) in self.given.iter().filter(|(m, _)| surface(m) == Some(own)).flat_map(|(_, g)| g) {
                    *all.entry(*id).or_default() += n;
                }
                most(&all)
            }
        };
        let paint = paint.or_else(|| colour(&self.materials.get(&material)?.0))?;
        Some(Surface { paint, metalness: own.0, roughness: own.1, specular: None, pattern: None })
    }

    /// What these components do, with those they bring, each once.
    fn effects_of(&self, components: &[u32]) -> Vec<&Effect> {
        let mut seen = std::collections::HashSet::new();
        let mut next: Vec<u32> = components.iter().rev().copied().collect();
        let mut out = Vec::new();
        while let Some(c) = next.pop() {
            if !seen.insert(c) {
                continue;
            }
            for e in self.components.get(&c).into_iter().flatten().filter_map(|e| self.effects.get(e)).flatten() {
                if let Effect::Bundle(more) = e {
                    next.extend(more.iter().rev());
                }
                out.push(e);
            }
        }
        out
    }

    /// A group's colour: its own, else the one over its material. (The
    /// material's own layer, `5cffe5e0`, is what wear lays bare.)
    fn paint(&self, g: &Group) -> Option<Paint> {
        g.colour.or_else(|| {
            let (_, over) = g.material?;
            self.layers.get(&over).copied().or_else(|| self.colours.get(&over).map(|&c| Paint::Colour(c)))
        })
    }
}

/// A priority; some layouts keep it as a float's bits, which order alike.
fn priority(r: &Value) -> u32 {
    bits(r, 0x1470_edc0)
}

#[derive(Default)]
struct Group<'a> {
    colour: Option<Paint>,
    specular: Option<&'a [(u32, u32)]>,
    finish: Option<u32>,
    material: Option<(u32, u32)>,
}

impl crate::mesh::Mesh {
    /// Dresses a vehicle's paint parts in `look`: triangles are gathered by
    /// what their part number wears, each surface with a material of its own
    /// ([`crate::mesh::Material::surface`]). Part numbers the look does not
    /// cover keep their material. A part's own vertex colour gives way to
    /// its surface's.
    pub fn wear(&mut self, look: &Look) {
        let mut materials: Vec<(u16, Surface, u16)> = Vec::new();
        let mut parts = Vec::with_capacity(self.parts.len());
        for part in &self.parts {
            let range = part.start as usize..(part.start + part.count) as usize;
            let paint = self.materials.get(part.shader as usize).is_some_and(|m| m.is_vehicle_paint());
            let Some(indices) = self.indices.get(range.clone()).filter(|_| paint) else {
                parts.push(*part);
                continue;
            };
            let mut groups: Vec<(u16, Vec<u32>)> = Vec::new();
            for t in indices.chunks_exact(3) {
                // A part number is the same over a triangle.
                let surface = self.vehicle_slots.get(t[0] as usize).and_then(|&s| look.surface(s));
                let shader = match surface {
                    None => part.shader,
                    Some(s) => match materials.iter().find(|m| m.0 == part.shader && m.1 == *s) {
                        Some(m) => m.2,
                        None => {
                            let mut m = self.materials[part.shader as usize].clone();
                            m.surface = Some(s.clone());
                            self.materials.push(m);
                            let new = self.materials.len() as u16 - 1;
                            materials.push((part.shader, s.clone(), new));
                            new
                        }
                    },
                };
                match groups.iter_mut().find(|g| g.0 == shader) {
                    Some(g) => g.1.extend(t),
                    None => groups.push((shader, t.to_vec())),
                }
            }
            let mut start = part.start;
            for (shader, list) in groups {
                let count = list.len() as u32;
                self.indices[start as usize..(start + count) as usize].copy_from_slice(&list);
                parts.push(crate::mesh::Part { start, count, shader, bones: part.bones });
                start += count;
            }
        }
        for part in parts.iter().filter(|p| self.materials.get(p.shader as usize).is_some_and(|m| m.surface.is_some())) {
            for &i in &self.indices[part.start as usize..(part.start + part.count) as usize] {
                if let Some(t) = self.world_tints.get_mut(i as usize) {
                    *t = [255; 4];
                }
            }
        }
        self.parts = parts;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::{Material, Mesh, Part};

    fn rec(kind: u32, id: u32, mut fields: Vec<(u32, Value)>) -> Value {
        fields.push((ID, Value::Int(id as u64)));
        Value::Struct(kind, fields)
    }
    fn int(v: u32) -> Value {
        Value::Int(v as u64)
    }
    fn list(v: &[u32]) -> Value {
        Value::List(v.iter().map(|&x| int(x)).collect())
    }
    fn link(id: u32, name: u32, group: u32, priority: u32) -> Value {
        let mut f = vec![(0x662d_9b79, int(name)), (0x178c_c382, int(group)), (0x1470_edc0, int(priority))];
        f.extend([0xc8d2_7281, 0xa1f6_0489, 0xdb4b_dec4, 0x7a84_e7bf].map(|n| (n, int(1))));
        rec(LINK, id, f)
    }
    fn parts(id: u32, name: u32, priority: u32, slots: &[u32]) -> Value {
        rec(PARTS, id, vec![(0x662d_9b79, int(name)), (0x1470_edc0, int(priority)), (0xe9bf_9f2d, list(slots))])
    }

    /// One vehicle (7) whose body (parts 0 to 2) wears the shared paint
    /// (group 100), but part 1 wears its own material (group 101); part 2
    /// has its own too, under the shared paint.
    fn looks() -> VehicleLooks {
        let mut l = VehicleLooks::default();
        for r in [
            rec(PRESET, 1, vec![(0xfb1f_80ff, int(7)), (0xe89b_8540, list(&[10, 11]))]),
            rec(COMPONENT, 10, vec![(0x61e1_e572, list(&[20, 21, 22, 23, 24, 25, 26, 31, 32, 33, 34]))]),
            parts(20, 50, 1, &[0, 1, 2]),
            parts(21, 51, 2, &[1]),
            parts(22, 52, 2, &[2]),
            link(23, 50, 100, 0),
            link(24, 51, 101, 0),
            link(25, 52, 101, 0),
            link(26, 52, 100, 1),
            // A bundle that brings component 12, and itself.
            rec(COMPONENT, 11, vec![(0x61e1_e572, list(&[27]))]),
            rec(BUNDLE, 27, vec![(0xbf34_0aab, list(&[11, 12]))]),
            rec(COMPONENT, 12, vec![(0x61e1_e572, list(&[30]))]),
            rec(BODY_COLOUR, 30, vec![(0xca20_65a9, int(100)), (0xc8d2_7281, int(40))]),
            rec(FINISH, 31, vec![(0xca20_65a9, int(100)), (0xfe2c_f67c, int(60))]),
            rec(SPECULAR, 32, vec![
                (0xca20_65a9, int(100)),
                (0x413f_da43, Value::List(vec![
                    Value::Struct(1, vec![(0xfe2c_f67c, int(61)), (0xa1f6_0489, int(40))]),
                    Value::Struct(1, vec![(0xfe2c_f67c, int(60)), (0xa1f6_0489, int(41))]),
                ])),
            ]),
            rec(GROUP_MATERIAL, 33, vec![(0xca20_65a9, int(101)), (0x7a84_e7bf, int(70)), (0x2c89_a8d2, int(42))]),
            rec(LAYER, 40, vec![(0x5bdc_13e3, int(0xff87_7c77)), (0x9bdd_4c51, int(0xffff))]),
            rec(COLOUR, 41, vec![(0x8d7d_1121, int(0xff8c_5500))]),
            rec(LAYER, 42, vec![(0x5bdc_13e3, int(0xff00_0000)), (0x9bdd_4c51, int(0xf7)), (0x0971_4f5c, int(2))]),
            rec(MATERIAL, 70, vec![(0x2cc7_2f7c, int(80))]),
            rec(SURFACE, 80, vec![(0xf763_652d, Value::Float(1.0)), (0x09dd_33c1, Value::Float(1.0)), (0xe4be_3b70, Value::Float(0.25)), (0x26e5_d460, Value::Float(0.5))]),
        ] {
            l.record(&r);
        }
        l
    }

    #[test]
    fn resolves_each_parts_surface() {
        let l = looks();
        assert!(l.is_complete());
        assert_eq!((l.count(7), l.count(8)), (1, 0));
        let look = l.look(7, 0).unwrap();
        let paint = Surface { paint: Paint::Colour([0x77, 0x7c, 0x87]), metalness: PAINT_METALNESS, roughness: PAINT_ROUGHNESS, specular: Some([0, 0x55, 0x8c]), pattern: None };
        assert_eq!(look.surface(0), Some(&paint));
        assert_eq!(look.surface(1), Some(&Surface { paint: Paint::Palette { row: 0xf7, layer: 2 }, metalness: [1.0; 2], roughness: [0.25, 0.5], specular: None, pattern: None }));
        assert_eq!(look.surface(2), Some(&paint));
        assert_eq!(look.surface(3), None);
        assert_eq!(look.surface(crate::mesh::NO_VEHICLE_SLOT), None);
        assert!(l.look(7, 1).is_none());
    }

    /// The class's table clothes the parts no effect names: by tag, or by
    /// agreeing with what the look wears.
    #[test]
    fn other_parts_wear_their_class() {
        let mut l = looks();
        l.record(&rec(MATERIAL, 71, vec![(0x2cc7_2f7c, int(80))]));
        l.record(&rec(CLASS_MATERIALS, 90, vec![(0x5aeb_d0e4, int(200)), (0xa2f0_7092, list(&[70, 71, 71, 71]))]));
        l.record(&rec(CLASS_MATERIALS, 91, vec![(0x5aeb_d0e4, int(201)), (0xa2f0_7092, list(&[71, 70, 71, 71, 70]))]));
        let own = l.look(7, 0).unwrap().surface(1).cloned();
        let look = l.look(7, 0).unwrap();
        // Material 71 has the surface of 70, so its usual colour too.
        assert_eq!((look.surface(3), look.surface(4), look.surface(5)), (own.as_ref(), own.as_ref(), None));
        l.record(&rec(VEHICLE, 0, vec![(0xec41_bd9c, int(7)), (0x48ae_a8be, list(&[5, 200]))]));
        let look = l.look(7, 0).unwrap();
        assert_eq!((look.surface(3), look.surface(4)), (own.as_ref(), None));
    }

    /// A livery over every region is the paint; one over some of them leaves
    /// the paint in the others. Parts with their own colour keep it.
    #[test]
    fn a_livery_covers_the_shared_paint() {
        let coat = |region, colour| Value::Struct(2, vec![(0x9150_1139, int(region)), (0x328f_860c, int(colour)), (0xdb0f_3f7c, int(70))]);
        let with = |shown, coats| {
            let mut l = looks();
            for r in [
                rec(COMPONENT, 12, vec![(0x61e1_e572, list(&[40, 41, 42, 43, 44]))]),
                parts(40, 53, 9, &[5]),
                link(41, 53, SHARED[0].0, 0),
                rec(BODY_COLOUR, 42, vec![(0xca20_65a9, int(SHARED[0].0)), (0xc8d2_7281, int(40))]),
                rec(HAS_LIVERY, 43, vec![(0x5eb5_e655, int(95))]),
                rec(HAS_LIVERY, 44, vec![(0x5eb5_e655, int(96))]),
                rec(LIVERY, 95, vec![(0x4363_c5d0, Value::Int(9 << 40)), (0x8e53_dd5e, Value::Float(4.0)), (0xc897_2740, int(shown)), (SHARED[0].1, Value::List(coats))]),
            ] {
                l.record(&r);
            }
            l.look(7, 0).unwrap()
        };
        let wrap = with(u32::MAX, vec![coat(0xff, 41)]);
        let worn = wrap.surface(5).unwrap();
        assert_eq!((worn.paint, worn.metalness, &worn.pattern), (Paint::Colour([0, 0x55, 0x8c]), [1.0; 2], &None));
        assert!(wrap.surface(1).unwrap().pattern.is_none());
        let look = with(0b110, vec![coat(0xff, 42), coat(1, 41)]);
        let worn = look.surface(5).unwrap();
        assert_eq!(worn.paint, Paint::Colour([0x77, 0x7c, 0x87]));
        let p = worn.pattern.as_ref().unwrap();
        assert_eq!((p.texture, p.tiling), (9 << 40, 4.0));
        assert!(p.coats[0].is_none() && p.coats[3].is_none());
        assert_eq!(p.coats[1].as_ref().unwrap().paint, Paint::Colour([0, 0x55, 0x8c]));
        assert_eq!(p.coats[2].as_ref().unwrap().paint, Paint::Palette { row: 0xf7, layer: 2 });
        assert_eq!([8, 24, 40, 255].map(region), [0, 1, 2, 15]);
        assert_eq!((coverage(0), coverage(128)), (0.0, 1.0));
    }

    #[test]
    fn splits_a_mesh_by_what_its_parts_wear() {
        let plain = Material::default();
        let paint = Material { texture_parameters: vec![crate::mesh::VEHICLE_PALETTE], ..Default::default() };
        let mut m = Mesh {
            positions: vec![[0.; 3]; 4],
            vehicle_slots: vec![0, 1, 2, 9],
            indices: vec![0, 0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 3, 0, 0, 0],
            materials: vec![paint, plain],
            parts: vec![Part { start: 0, count: 12, shader: 0, bones: 0 }, Part { start: 12, count: 3, shader: 1, bones: 0 }],
            ..Default::default()
        };
        m.wear(&looks().look(7, 0).unwrap());
        let got: Vec<_> = m.parts.iter().map(|p| (p.start, p.count, p.shader)).collect();
        assert_eq!(got, [(0, 6, 2), (6, 3, 3), (9, 3, 0), (12, 3, 1)]);
        assert_eq!(m.indices, [0, 0, 0, 2, 2, 2, 1, 1, 1, 3, 3, 3, 0, 0, 0]);
        assert_eq!(m.materials[3].surface.as_ref().unwrap().metalness, [1.0; 2]);
        assert!(m.materials[0].surface.is_none());
    }

    #[test]
    fn rejects_other_documents() {
        assert!(!VehicleLooks::default().add(b"<?xml version=\"1.0\"?>"));
    }
}
