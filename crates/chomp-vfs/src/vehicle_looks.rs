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
//! - a recipe (`fc1c7000`) is how the game makes up looks beyond the
//!   presets: for each slot (`37a6f9ef`) the components it may hold and how
//!   often, after those of the recipes it starts from (`03ae1cb0`);
//! - the effect `6225734f` names a set of part numbers, with a priority;
//! - `501ff112` ties such a name to a colour group: the part's own, or one
//!   the vehicle's parts share (its primary paint); flags say which of the
//!   group's values it takes, and of two groups the higher priority counts;
//! - `c328e66e` gives a group its colour, `84f5099b` its specular colour by
//!   finish, `1f6c6730` its finish, `b94308f5` a whole material, the colour
//!   over it and its specular colour.
//!
//! Part numbers no preset mentions wear the material of a table for the
//! whole class of vehicle (`c643d0f4`), one material per number. The class
//! is one of the vehicle's tags (`e59aa857`), or, where none is, that of the
//! table the look's own materials agree with, or the one that the looks of
//! the vehicles with the same tag do. The tables name no colour;
//! these parts take the one looks most often give that material.
//!
//! A look may have two liveries over the parts in the shared paints (effect
//! `44cc9d8c`): one that covers the body, most often a wrap (one coat all
//! over), and one over it. A livery has up to two textures, the second over
//! the first. A repeated pattern is laid on the body's second set of
//! coordinates, whose scale is even; a drawing of the whole vehicle on its
//! third, where the parts lie side by side. The record does not say which a
//! texture is: the second is a drawing, and so is a first that neither
//! repeats nor has one over it. A texel's B
//! numbers its region (`16 · B`) and its G is the place along the region's
//! three coats, at 0, 1/2 and 1 (three lists of the record). Masks say which
//! regions cover the paint, and which only where the texel's R is past the
//! middle. The looks' own documents define some (record `d62c0436`, each
//! coat with its region, `ff` those not named); most are in a second set of
//! documents (record `b07176ab`, 32 coats in order: the first texture's
//! regions, then the second's).
//!
//! A material's surface holds its metalness and roughness at both ends of
//! the mask texture's range: the vehicle shaders take the metalness at the
//! mask's R and the roughness at its G.
//!
//! A look's signs (stickers, badges, plates; effect `86cdf3df`) are each a
//! design (`ed9cf5df`) and a place, by its id and that of its group. A
//! document of its own lists the places (`b0dd20cb`, `e2d9c73a`): the areas
//! it is on ([`crate::mesh::Mesh::sign_areas`]), a set of coordinates and a
//! frame in it. The shaders draw nothing outside the frame. A design's
//! texture is its colours, or how much of each of three it takes.
//!
//! Windows and lamps have numbers too ([`crate::mesh::Mesh::glass_at`]).
//! The effect `ec982b65` gives a group's glass a tint (`40f4fa58`): how much
//! of each colour it absorbs, in place of what the glass's palette says.
//! Black is no tint.
//!
//! A component also brings models (`77f2b89e`): the body itself, the wheels,
//! the brakes, a pickup's bed, a bumper. Each names the bone it sits on (its
//! JOAAT; of the body or of another part) and the bones whose geometry it
//! replaces. Those without a bone go to every place of their component
//! (effect `cffa35bd`): a bone each, turned and mirrored. An effect
//! (`6191ddc2`) chooses among a component's models by the tags the rest of
//! the look has (effect `b21fa2e2`): up to two tags ask for one, or for
//! none, in place of the usual.
//!
//! A component may name others to wear with it (effect `51aab7c1`, kind 5):
//! most colour the part it is, as the body's paint or in a material of
//! their own. A look that has another component in their slot
//! (`37a6f9ef`) wears that instead.

use crate::pso::{Document, Value};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, OnceLock};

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
const GLASS: u32 = 0xec98_2b65;
const TINT: u32 = 0x40f4_fa58;
const RECIPE: u32 = 0xfc1c_7000;
/// The same record in the documents of liveries.
const LISTED_LIVERY: u32 = 0xb071_76ab;

const SIGN: u32 = 0x86cd_f3df;
const FITTED: u32 = 0x77f2_b89e;
const PLACED: u32 = 0xcffa_35bd;
const CHOICE: u32 = 0x6191_ddc2;
const TAG: u32 = 0xb21f_a2e2;
const RELATION: u32 = 0x51aa_b7c1;
/// The kind of relation that names a component's company.
const BY_DEFAULT: u32 = 5;
const DESIGN: u32 = 0xed9c_f5df;
const SIGN_GROUP: u32 = 0xb0dd_20cb;

/// The vehicle's shared paints: primary, secondary and tertiary. Liveries
/// cover the parts in them.
const SHARED: [u32; 3] = [0x7ed7_6b9f, 0x4c44_0679, 0xa161_30b6];

/// The paint of a livery's coats that were not filled in.
const UNSET: u32 = 0x9872_324c;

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

/// What covers a part's paint: each layer over the ones before.
#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    pub layers: Vec<PatternLayer>,
    /// Where layers lie on both sets or fade, the triangles they cover:
    /// each corner's place on the whole's set, on the patterns' set, then
    /// along the fade.
    pub spread: Vec<[[f32; 5]; 3]>,
}

/// The sets of coordinates ([`crate::mesh::Mesh::uv_sets`]) of repeated
/// patterns and of drawings of the whole vehicle.
const PATTERN_SET: usize = 1;
const DRAWING_SET: usize = 2;

impl Pattern {
    /// The set of coordinates the whole is laid on.
    pub fn uv_set(&self) -> usize {
        self.layers.iter().map(|l| l.uv_set).max().unwrap_or(PATTERN_SET)
    }

    fn on_both_sets(&self) -> bool {
        self.layers.iter().any(|l| l.uv_set != self.uv_set())
    }

    /// The one its layers have, if any.
    pub fn fade(&self) -> Option<Fade> {
        self.layers.iter().find_map(|l| l.fade)
    }

    /// How often the whole repeats over the coordinates' range.
    pub fn tiling(&self) -> f32 {
        if self.fade().is_some() {
            return 1.0;
        }
        match &self.layers[..] {
            [first, rest @ ..] if rest.iter().all(|l| (l.tiling, l.uv_set) == (first.tiling, first.uv_set)) => first.tiling,
            _ => 1.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PatternLayer {
    /// A texture: R how far the coat covers the paint, G the place along the
    /// region's coats, B its region ([`region`]).
    pub texture: u64,
    /// The set of coordinates it lies on ([`crate::mesh::Mesh::uv_sets`]).
    pub uv_set: usize,
    /// How often it repeats over the coordinates' range.
    pub tiling: f32,
    /// What each region wears; none where what is below shows.
    pub coats: [Option<Coat>; 16],
    /// Its place along the coats is the vehicle's, not the texture's G.
    pub fade: Option<Fade>,
}

/// Coats that follow one another from the vehicle's rear to its front.
///
/// The shaders take a projection of the position, scaled and moved. How the
/// record gives these is inferred: of the readings tried only this one puts
/// every fade in the data on the vehicle, dark to its rear as the game's are.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fade {
    /// Per metre.
    pub scale: f32,
    pub offset: f32,
}

impl Fade {
    /// The place along the coats, 0 to 1, at `y` metres ahead of the origin.
    pub fn at(self, y: f32) -> f32 {
        0.5 + self.scale * (y + self.offset)
    }
}

/// What a livery's region wears.
#[derive(Debug, Clone, PartialEq)]
pub struct Coat {
    /// At 0, 1/2 and 1 of the texel's G.
    pub stops: [Surface; 3],
    /// It covers only where the texel's R is past the middle.
    pub raised: bool,
}

impl Coat {
    /// How far a texel's R lets the coat cover the paint, as the vehicle
    /// shaders read it.
    pub fn coverage(&self, r: u8) -> f32 {
        let r = f32::from(r) / 255.0;
        if self.raised { (r - 0.52) / 0.48 } else { (r - 0.1) * 2.5 }.clamp(0.0, 1.0)
    }
}

/// The region a livery texel's B numbers, as the vehicle shaders read it.
pub fn region(b: u8) -> usize {
    (usize::from(b) * 16 / 255).min(15)
}

/// A coat's colour, specular colour and material.
type Wear = (u32, u32, u32);

#[derive(Debug, Clone, PartialEq)]
struct Livery {
    /// From a document of liveries: the looks' own documents define only
    /// patterns.
    listed: bool,
    /// In order, the second over the first.
    layers: Vec<LiveryLayer>,
}

#[derive(Debug, Clone, PartialEq)]
struct LiveryLayer {
    second: bool,
    texture: u64,
    tiling: f32,
    /// The regions that cover the paint, a bit each.
    shown: u16,
    /// Those that do only where the texture's R is past the middle.
    raised: u16,
    /// By region: its three coats.
    coats: Vec<Option<[Wear; 3]>>,
    /// One coat everywhere.
    whole: bool,
    /// What region 0 follows in place of the texture's G.
    fade: Option<Fade>,
}

impl Livery {
    fn read(r: &Value) -> Self {
        // Both textures' regions: a list names the region of each coat, or
        // has one for each in order.
        let lists: [Vec<(u32, Wear)>; 3] = [0xd6e7_be1f, 0x984c_b76a, 0x877c_2010].map(|field| {
            let list = r.get(field).map(Value::list).unwrap_or_default();
            let ordered = r.type_name() == Some(LISTED_LIVERY);
            list.iter().enumerate().map(|(k, c)| {
                let region = if ordered { k as u32 } else { bits(c, 0x9150_1139) };
                (region, (bits(c, 0x328f_860c), bits(c, 0xdd22_2aef), bits(c, 0xdb0f_3f7c)))
            }).collect()
        });
        let coat = |region: u32| -> Option<[Wear; 3]> {
            let [a, b, c] = lists.each_ref().map(|l| l.iter().find(|c| c.0 == region).or_else(|| l.iter().find(|c| c.0 == 0xff)).map(|c| c.1));
            let coats = [a?, b?, c?];
            // A place along the region not filled in is like the nearest
            // that is.
            let set = |k: usize| Some(coats[k]).filter(|c| c.0 != UNSET);
            Some([set(0).or(set(1)).or(set(2))?, set(1).or(set(0)).or(set(2))?, set(2).or(set(1)).or(set(0))?])
        };
        let whole = lists.iter().all(|l| l.len() == 1 && l[0].0 == 0xff && l[0].1 == lists[0][0].1);
        let (shown, raised) = (bits(r, 0xc897_2740), bits(r, 0x3b97_f9da));
        // The mask says which regions have one. Tilted ones are left to the
        // texture: which way is not known.
        let fade = (bits(r, 0x4892_2a39) & 1 != 0).then(|| r.get(0x09bd_7c2c)).flatten().map(Value::list).unwrap_or_default().iter().find(|f| bits(f, 0x9150_1139) == 0).and_then(|f| {
            let [scale, offset, tilt, turn] = [0xea81_bf0f, 0xa707_329c, 0xd044_71fa, 0xbc8d_0f58].map(|n| f32::from_bits(bits(f, n)));
            (tilt == 0.0 && turn == 0.0 && scale.is_finite() && offset.is_finite()).then_some(Fade { scale, offset })
        });
        let layers = [(0x4363_c5d0, 0x8e53_dd5e), (0x8aa8_268c, 0x523d_6730)].into_iter().enumerate().filter_map(|(k, (texture, tiling))| {
            let half = |mask: u32| (mask >> (16 * k)) as u16;
            let texture = r.get(texture).and_then(Value::int).filter(|&t| t != 0)?;
            Some(LiveryLayer {
                second: k == 1,
                texture,
                tiling: f32::from_bits(bits(r, tiling)),
                shown: half(shown),
                raised: half(raised) & !half(shown),
                coats: if whole { vec![Some([lists[0][0].1; 3]); 16] } else { (0..16).map(|region| coat(16 * k as u32 + region)).collect() },
                whole: whole && half(shown) == u16::MAX,
                fade: fade.filter(|_| k == 0),
            })
        });
        Self { listed: r.type_name() == Some(LISTED_LIVERY), layers: layers.filter(|l| l.shown | l.raised != 0).collect() }
    }
}

/// A sign of a look.
#[derive(Debug, Clone, PartialEq)]
pub struct Sign {
    pub design: Design,
    pub place: Place,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Design {
    pub texture: u64,
    /// What the texture's R, G and B are amounts of (sRGB, and how far it
    /// covers); none where the texture is the picture itself.
    pub tints: Option<[[u8; 4]; 3]>,
}

/// Where a sign lies.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    /// The set of coordinates it lies on ([`crate::mesh::Mesh::uv_sets`]).
    pub uv_set: usize,
    /// Its middle on that set.
    pub middle: [f32; 2],
    /// How often it would fit along the set, across and down.
    pub scale: [f32; 2],
    /// Degrees.
    pub turn: f32,
    pub areas: Vec<u8>,
    /// The shaders draw two signs on an area, one over the other: its layer,
    /// then its priority on it. That the higher goes over is inferred.
    pub order: (bool, u8),
}

impl Place {
    fn read(r: &Value) -> Option<Self> {
        let half = |name| half(bits(r, name) as u16);
        let flags = bits(r, 0x80c8_8a97);
        let place = Self {
            uv_set: (bits(r, 0x4d76_3aa5) as usize).checked_sub(1).filter(|&k| k < 4)?,
            middle: [0x26ba_b388, 0x79dd_59cc].map(|n| 0.5 - half(n)),
            scale: [0x9d2f_f2b1, 0x8eed_562c].map(half),
            turn: half(0x8d55_9faf),
            areas: ids(r, 0x20b7_57b6).into_iter().filter_map(|a| u8::try_from(a).ok()).collect(),
            order: (flags & 1 != 0, (flags >> 8) as u8),
        };
        let finite = place.middle.iter().chain(&place.scale).chain([&place.turn]).all(|v| v.is_finite());
        (finite && place.scale.iter().all(|&s| s != 0.0)).then_some(place)
    }

    /// Where a point of the set is on the sign, 0 to 1 inside its frame.
    pub fn at(&self, uv: [f32; 2]) -> [f32; 2] {
        let (sin, cos) = self.turn.to_radians().sin_cos();
        let (u, v) = (uv[0] - self.middle[0], uv[1] - self.middle[1]);
        [(u * cos - v * sin) * self.scale[0] + 0.5, (u * sin + v * cos) * self.scale[1] + 0.5]
    }
}

/// A 16-bit float.
fn half(h: u16) -> f32 {
    let (sign, exponent, rest) = (if h >> 15 != 0 { -1.0 } else { 1.0 }, i32::from(h >> 10 & 31), f32::from(h & 1023) / 1024.0);
    sign * match exponent {
        0 => rest * 2f32.powi(-14),
        31 => f32::INFINITY,
        e => (1.0 + rest) * 2f32.powi(e - 15),
    }
}

/// The places of signs a document defines, by the ids of their group and of
/// their own; none in other documents.
pub fn sign_places(data: &[u8]) -> Vec<((u32, u32), Place)> {
    let Some(root) = Document::resident_all(data).or_else(|| Document::parse(data)).filter(|d| d.structures.contains_key(&SIGN_GROUP)).and_then(|d| d.root().or_else(|| d.pointer_root())) else { return Vec::new() };
    let mut groups = Vec::new();
    fn walk<'a>(v: &'a Value, out: &mut Vec<&'a Value>) {
        match v {
            Value::Struct(SIGN_GROUP, _) => out.push(v),
            Value::Struct(_, fields) => fields.iter().for_each(|f| walk(&f.1, out)),
            Value::List(list) => list.iter().for_each(|v| walk(v, out)),
            Value::Map(map) => map.iter().for_each(|e| walk(&e.1, out)),
            _ => {}
        }
    }
    walk(&root, &mut groups);
    let named = |v: &Value| bits(v, 0xacec_22be);
    groups.into_iter().flat_map(|g| {
        let places = g.get(0xc19c_0de4).map(Value::list).unwrap_or_default();
        places.iter().filter_map(move |p| Some(((named(g), named(p)), Place::read(p)?)))
    }).collect()
}

/// The liveries a document of them defines; none in other documents.
pub fn liveries(data: &[u8]) -> Liveries {
    fn walk(v: &Value, out: &mut Vec<(u32, Livery)>) {
        match v {
            Value::Struct(LISTED_LIVERY, _) => out.push((bits(v, ID), Livery::read(v))),
            Value::Struct(_, fields) => fields.iter().for_each(|f| walk(&f.1, out)),
            Value::List(list) => list.iter().for_each(|v| walk(v, out)),
            Value::Map(map) => map.iter().for_each(|e| walk(&e.1, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    if let Some(root) = Document::resident_all(data).filter(|d| d.structures.contains_key(&LISTED_LIVERY)).and_then(|d| d.pointer_root()) {
        walk(&root, &mut out);
    }
    Liveries(out)
}

/// What [`liveries`] finds, for [`VehicleLooks::add_liveries`].
#[derive(Debug, Default)]
pub struct Liveries(Vec<(u32, Livery)>);

/// Paint groups name a finish, not a surface: this is the surface of the
/// gloss paints the data gives to parts painted on their own.
const PAINT_METALNESS: [f32; 2] = [0.0, 0.0];
const PAINT_ROUGHNESS: [f32; 2] = [0.0, 0.12];

/// A look: what each part number wears, where the data says.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    pub id: u32,
    pub surfaces: Vec<Option<Surface>>,
    /// The share of red, green and blue each numbered glass absorbs, where
    /// the look says ([`crate::mesh::Mesh::glass_tints`]).
    pub glass: GlassTints,
    /// Each over the ones before.
    pub signs: Vec<Arc<Sign>>,
}

/// By the number of the glass; the shaders take a greater one for the last.
pub type GlassTints = [Option<[u8; 3]>; 16];

impl Look {
    pub fn surface(&self, slot: u16) -> Option<&Surface> {
        self.surfaces.get(slot as usize)?.as_ref()
    }
}

/// A model of a vehicle's look.
#[derive(Debug, Clone, PartialEq)]
pub struct Fitted {
    /// The path hash of its plainest level of detail.
    pub model: u64,
    pub at: Vec<Seat>,
    /// It goes to its component's places, as wheels and brakes do, whose
    /// models are of unit size: 1 across.
    pub placed: bool,
    /// The bones, by the JOAATs of their names, whose geometry it replaces.
    pub replaces: Vec<u32>,
}

/// Where a model sits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Seat {
    /// The JOAAT of a bone's name; 0 is the vehicle's origin.
    pub bone: u32,
    /// Half way round, to face the other side.
    pub turned: bool,
    /// Its other side's mirror image.
    pub mirrored: bool,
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
    /// A component to wear where the look has none for its slot.
    Default(u32),
    Parts { name: u32, priority: u32, slots: Vec<u8> },
    Link(u32, Link),
    Colour { group: u32, colour: u32 },
    /// By finish type.
    Specular { group: u32, colours: Vec<(u32, u32)> },
    Finish { group: u32, kind: u32 },
    Material { group: u32, material: u32, over: u32, specular: u32 },
    Glass { group: u32, tint: u32 },
    Sign { group: u32, place: u32, design: u32 },
    Placed(Seat),
    /// Which of these models shows: the usual one, and those two tags ask for.
    Choice { usual: u32, options: Vec<([u32; 2], u32)> },
    Tag(u32),
    /// `over`: the one on top; `bare`: the paint is not covered by the other.
    Livery { id: u32, over: bool, bare: bool },
}

/// What the game puts a look together from.
#[derive(Debug, Default)]
struct Recipe {
    /// Those it starts from; a later one's slot replaces an earlier one's.
    from: Vec<u32>,
    /// The components each slot may have, and how often.
    slots: Vec<(u32, Vec<(u32, f32)>)>,
}

/// Every vehicle's looks, from the documents given to [`Self::add`].
#[derive(Debug, Default)]
pub struct VehicleLooks {
    /// Each vehicle's presets: id and components.
    presets: HashMap<u32, Vec<(u32, Vec<u32>)>>,
    components: HashMap<u32, Vec<u32>>,
    /// The models each component brings, and each one's hash, bone and what
    /// it replaces.
    component_models: HashMap<u32, Vec<u32>>,
    models: HashMap<u32, (u64, u32, Vec<u32>)>,
    /// The slot each component goes in.
    component_slots: HashMap<u32, u32>,
    recipes: HashMap<u32, Recipe>,
    /// Each vehicle's own recipes.
    own_recipes: HashMap<u32, Vec<u32>>,
    /// See [`Self::made`].
    made: OnceLock<HashMap<u32, Vec<(u32, Vec<u32>)>>>,
    effects: HashMap<u32, Vec<Effect>>,
    /// Material: the layer wear lays bare, and its surface.
    materials: HashMap<u32, (u32, u32)>,
    surfaces: HashMap<u32, ([f32; 2], [f32; 2])>,
    layers: HashMap<u32, Paint>,
    colours: HashMap<u32, [u8; 3]>,
    tints: HashMap<u32, [u8; 3]>,
    /// Each vehicle's tags.
    tags: HashMap<u32, Vec<u32>>,
    /// A class of vehicle and its material for each part number.
    classes: Vec<(u32, Vec<u32>)>,
    /// See [`Self::tag_classes`].
    tag_classes: OnceLock<HashMap<u32, (usize, u32)>>,
    /// How often looks give a material each colour.
    given: HashMap<u32, BTreeMap<u32, usize>>,
    liveries: HashMap<u32, Livery>,
    designs: HashMap<u32, Design>,
    places: HashMap<(u32, u32), Place>,
    /// The textures of the liveries that are one coat all over, which tell
    /// nothing apart. As a first texture they stand for none.
    blank: HashSet<u64>,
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

    /// Adds the liveries of a document of them. Ids already defined keep
    /// their definition.
    pub fn add_liveries(&mut self, found: Liveries) {
        for (id, livery) in found.0 {
            self.liveries.entry(id).or_insert(livery);
        }
    }

    /// Adds what [`sign_places`] finds.
    pub fn add_sign_places(&mut self, found: Vec<((u32, u32), Place)>) {
        self.places.extend(found);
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
                self.component_slots.insert(id, bits(r, 0x37a6_f9ef));
                self.component_models.insert(id, ids(r, 0x7e5d_1612));
                self.components.insert(id, ids(r, 0x61e1_e572));
            }
            RECIPE => {
                let vehicle = bits(r, 0xfb1f_80ff);
                if vehicle != 0 {
                    self.own_recipes.entry(vehicle).or_default().push(id);
                }
                let slots = r.get(0x59a5_9c3e).map(Value::list).unwrap_or_default().iter().map(|s| {
                    let options = s.get(0xa12f_f3a2).map(Value::list).unwrap_or_default();
                    (bits(s, 0x37a6_f9ef), options.iter().map(|o| (bits(o, 0x8e66_12bf), f32::from_bits(bits(o, 0xdc73_2774)))).collect())
                });
                let recipe = Recipe { from: ids(r, 0x03ae_1cb0), slots: slots.collect() };
                self.recipes.insert(id, recipe);
            }
            FITTED => {
                let model = r.get(0x8605_bf0e).and_then(Value::int).unwrap_or(0);
                self.models.insert(id, (model, bits(r, 0x079b_aba7), ids(r, 0x2b49_0ab7)));
            }
            PLACED => if let Some(at) = r.get(0xa8f2_cfb7) {
                // An axis and the angle around it.
                let turn = match at.get(0xaec3_4eac) {
                    Some(Value::Bytes(b)) => b.get(12..16).map_or(0.0, |b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                    Some(Value::Vector(v)) => v[3],
                    _ => 0.0,
                };
                effect(Effect::Placed(Seat { bone: bits(at, 0xca4b_a271), turned: turn.abs() > 1.0, mirrored: bits(r, 0x5460_3423) != 0 }));
            },
            CHOICE => effect(Effect::Choice {
                usual: bits(r, 0x89f7_b2c6),
                options: r.get(0x9977_3916).map(Value::list).unwrap_or_default().iter().map(|o| ([bits(o, 0x3ffe_5fbc), bits(o, 0x295c_3278)], bits(o, 0x5899_4e97))).collect(),
            }),
            TAG => effect(Effect::Tag(bits(r, 0xc3af_d061))),
            RELATION if bits(r, 0x3165_b05d) == BY_DEFAULT => effect(Effect::Default(bits(r, 0x5eb5_e655))),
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
            GLASS => effect(Effect::Glass { group: bits(r, 0xca20_65a9), tint: bits(r, 0x1d74_b72b) }),
            TINT => {
                self.tints.insert(id, rgb(bits(r, 0xe953_fd29)));
            }
            SIGN => effect(Effect::Sign { group: bits(r, 0xb13f_2c2f), place: bits(r, 0x2f19_c989), design: bits(r, 0x22c1_0b34) }),
            DESIGN => {
                let texture = r.get(0x3950_a760).and_then(Value::int).unwrap_or(0);
                let tints = (bits(r, 0x54ec_9205) != 0).then(|| [0x9b5d_cd73, 0xb575_2ae0, 0x9e67_9616].map(|n| bits(r, n).to_le_bytes()));
                if texture != 0 {
                    self.designs.insert(id, Design { texture, tints });
                }
            }
            FINISH => effect(Effect::Finish { group: bits(r, 0xca20_65a9), kind: bits(r, 0xfe2c_f67c) }),
            GROUP_MATERIAL => {
                let (material, over) = (bits(r, 0x7a84_e7bf), bits(r, 0x2c89_a8d2));
                effect(Effect::Material { group: bits(r, 0xca20_65a9), material, over, specular: bits(r, 0xb2e1_5619) });
                *self.given.entry(material).or_default().entry(over).or_default() += 1;
            }
            VEHICLE => {
                self.tags.insert(bits(r, 0xec41_bd9c), ids(r, 0x48ae_a8be));
            }
            HAS_LIVERY => effect(Effect::Livery {
                id: bits(r, 0x5eb5_e655),
                over: bits(r, 0xb531_7599) != 0,
                bare: bits(r, 0x1c69_0582) != 0,
            }),
            LIVERY => {
                let livery = Livery::read(r);
                self.blank.extend(livery.layers.iter().filter(|l| l.whole).map(|l| l.texture));
                self.liveries.insert(id, livery);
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

    /// How many looks a vehicle has, by its name's JOAAT: its presets, then
    /// those only its recipes make.
    pub fn count(&self, vehicle: u32) -> usize {
        self.presets.get(&vehicle).map_or(0, Vec::len) + self.made(vehicle).len()
    }

    /// A vehicle's look number `n`, in the data's order.
    pub fn look(&self, vehicle: u32, n: usize) -> Option<Look> {
        let (mut look, materials) = self.named(vehicle, n)?;
        if let Some(class) = self.class_materials(vehicle, &materials) {
            self.clothe(&mut look.surfaces, class, &materials);
        }
        Some(look)
    }

    /// What a vehicle the data gives no look wears: the materials of its
    /// class alone. The class has its name, or is the one most of the
    /// vehicles listed with it (`beside`) have.
    pub fn class_look(&self, vehicle: u32, beside: &[u32]) -> Option<Look> {
        let own = self.classes.iter().map(|c| c.0).find(|&c| c == vehicle);
        let class = own.or_else(|| {
            let mut of: BTreeMap<u32, usize> = BTreeMap::new();
            for v in beside {
                let class = self.named(*v, 0).and_then(|(_, worn)| self.class(*v, &worn));
                if let Some(c) = class {
                    *of.entry(c).or_default() += 1;
                }
            }
            most_voted(&of)
        })?;
        let table = &self.classes.iter().find(|c| c.0 == class)?.1;
        let mut surfaces = vec![None; 256];
        self.clothe(&mut surfaces, table, &[]);
        Some(Look { id: class, surfaces, glass: Default::default(), signs: Vec::new() })
    }

    /// Gives the parts still bare what their class has there.
    fn clothe(&self, surfaces: &mut [Option<Surface>], class: &[u32], worn: &[Option<u32>]) {
        for (slot, (surface, &material)) in surfaces.iter_mut().zip(class).enumerate() {
            if surface.is_none() {
                *surface = self.usual(worn.get(slot).copied().flatten().unwrap_or(material));
            }
        }
    }

    /// The part of a look its effects name, and the material of each part.
    fn named(&self, vehicle: u32, n: usize) -> Option<(Look, Vec<Option<u32>>)> {
        let (id, components) = self.components_of(vehicle, n)?;
        self.worn(*id, components)
    }

    fn components_of(&self, vehicle: u32, n: usize) -> Option<&(u32, Vec<u32>)> {
        let presets = self.presets.get(&vehicle).map(Vec::as_slice).unwrap_or_default();
        presets.get(n).or_else(|| self.made(vehicle).get(n - presets.len()))
    }

    /// The looks of a vehicle its recipes make and no preset is: each paint
    /// and each livery once, on the preset nearest to it.
    fn made(&self, vehicle: u32) -> &[(u32, Vec<u32>)] {
        let all = self.made.get_or_init(|| self.own_recipes.par_iter().map(|(&v, _)| (v, self.make(v))).collect());
        all.get(&vehicle).map(Vec::as_slice).unwrap_or_default()
    }

    fn make(&self, vehicle: u32) -> Vec<(u32, Vec<u32>)> {
        let presets = self.presets.get(&vehicle).map(Vec::as_slice).unwrap_or_default();
        // What each slot may hold, and how often.
        let mut slots: BTreeMap<u32, Vec<(u32, f32)>> = BTreeMap::new();
        for &r in self.own_recipes.get(&vehicle).into_iter().flatten() {
            let mut of = BTreeMap::new();
            self.slots_of(r, 0, &mut of);
            for (slot, options) in of {
                let held = slots.entry(slot).or_default();
                for o in options.iter().filter(|o| o.1 > 0.0 && self.components.contains_key(&o.0)) {
                    match held.iter_mut().find(|h| h.0 == o.0) {
                        Some(h) => h.1 = h.1.max(o.1),
                        None => held.push(*o),
                    }
                }
            }
        }
        // Without a preset, what is most often in every slot.
        let usual: Vec<u32> = match presets {
            [] => slots.values().filter_map(|o| o.iter().rev().max_by(|a, b| a.1.total_cmp(&b.1))).map(|o| o.0).collect(),
            _ => Vec::new(),
        };
        let mut out = Vec::new();
        if !usual.is_empty() {
            out.push((usual[0], usual.clone()));
        }
        let bases: Vec<&Vec<u32>> = if presets.is_empty() { vec![&usual] } else { presets.iter().map(|p| &p.1).collect() };
        let slot = |c: &u32| self.component_slots.get(c).copied();
        // Each base without its drawings, and whether it had any.
        let plain: Vec<(Vec<u32>, bool)> = bases.iter().map(|b| {
            let rest: Vec<u32> = b.iter().copied().filter(|&c| !self.drawn_over(c)).collect();
            let drawn = rest.len() < b.len();
            (rest, drawn)
        }).collect();
        for (&at, options) in &slots {
            for &(option, _) in options.iter().filter(|o| self.paints_body(o.0)) {
                if bases.iter().any(|b| b.contains(&option)) {
                    continue;
                }
                // A paint goes without the drawing that would hide it.
                let over = self.drawn_over(option);
                let holds = |b: &[u32]| b.iter().any(|c| slot(c) == Some(at));
                let Some(k) = (0..bases.len()).min_by_key(|&k| (!over && plain[k].1, !holds(bases[k]))) else { continue };
                let base = if over { bases[k] } else { &plain[k].0 };
                let mut look: Vec<u32> = base.iter().copied().filter(|c| slot(c) != Some(at)).collect();
                look.push(option);
                out.push((option, look));
            }
        }
        out
    }

    /// Whether a component has a livery over the paint.
    fn drawn_over(&self, component: u32) -> bool {
        self.effects_of(&[component]).iter().any(|e| matches!(e, Effect::Livery { over: true, id, .. } if self.liveries.get(id).is_some_and(|l| !l.layers.is_empty())))
    }

    /// Whether a component changes the paint the parts share.
    fn paints_body(&self, component: u32) -> bool {
        self.effects_of(&[component]).iter().any(|e| match e {
            Effect::Livery { id, .. } => self.liveries.get(id).is_some_and(|l| !l.layers.is_empty()),
            Effect::Colour { group, .. } | Effect::Material { group, .. } => SHARED.contains(group),
            _ => false,
        })
    }

    /// What each slot of a recipe may hold.
    fn slots_of<'a>(&'a self, recipe: u32, depth: usize, out: &mut BTreeMap<u32, &'a [(u32, f32)]>) {
        let Some(r) = self.recipes.get(&recipe).filter(|_| depth < 16) else { return };
        for &f in &r.from {
            self.slots_of(f, depth + 1, out);
        }
        out.extend(r.slots.iter().filter(|s| !s.1.is_empty()).map(|s| (s.0, s.1.as_slice())));
    }

    /// What these components make the parts wear.
    fn worn(&self, id: u32, components: &[u32]) -> Option<(Look, Vec<Option<u32>>)> {
        let mut parts: Vec<(u32, u32, &[u8])> = Vec::new();
        let mut links: HashMap<u32, Vec<&Link>> = HashMap::new();
        let mut groups: HashMap<u32, Group> = HashMap::new();
        let (mut under, mut over, mut bare) = (None, None, false);
        let mut signs: Vec<Arc<Sign>> = Vec::new();
        for e in self.with_defaults(components).into_iter().flat_map(|c| c.1) {
            match e {
                Effect::Bundle(_) | Effect::Default(_) | Effect::Placed(_) | Effect::Choice { .. } | Effect::Tag(_) => {}
                // Some name one the data does not define, or that covers
                // nothing.
                Effect::Livery { id, over: top, bare: alone } => {
                    let livery = if *top { &mut over } else { &mut under };
                    *livery = self.liveries.get(id).filter(|l| !l.layers.is_empty()).or(*livery);
                    bare |= *top && *alone;
                }
                Effect::Sign { group, place, design } => {
                    if let (Some(place), Some(&design)) = (self.places.get(&(*group, *place)), self.designs.get(design)) {
                        let sign = Sign { design, place: place.clone() };
                        if !signs.iter().any(|s| **s == sign) {
                            signs.push(Arc::new(sign));
                        }
                    }
                }
                Effect::Parts { name, priority, slots } => parts.push((*priority, *name, slots)),
                Effect::Link(name, link) => links.entry(*name).or_default().push(link),
                Effect::Colour { group, colour } => groups.entry(*group).or_default().colour = self.layers.get(colour).copied().or_else(|| self.colours.get(colour).map(|&c| Paint::Colour(c))),
                Effect::Specular { group, colours } => groups.entry(*group).or_default().specular = Some(colours),
                Effect::Finish { group, kind } => groups.entry(*group).or_default().finish = Some(*kind),
                Effect::Glass { group, tint } => groups.entry(*group).or_default().glass = self.tints.get(tint).copied(),
                Effect::Material { group, material, over, specular } => {
                    let g = groups.entry(*group).or_default();
                    g.material = Some((*material, *over));
                    g.reflected = *specular;
                }
            }
        }
        let layers: Vec<(&Livery, &LiveryLayer)> = under.filter(|_| !bare).into_iter().chain(over).flat_map(|l: &Livery| l.layers.iter().map(move |k| (l, k))).collect();
        // A wrap is the parts' paint.
        let wrap = layers.iter().rposition(|l| l.1.whole);
        let wrapped = wrap.and_then(|k| self.coat(layers[k].1.coats[0]?[0]));
        // Only a fade tells a blank texture's place apart.
        let fades = |l: &LiveryLayer| l.fade.filter(|_| self.blank.contains(&l.texture));
        let told = |l: &&LiveryLayer| fades(l).is_some() || !self.blank.contains(&l.texture);
        let pattern: Vec<PatternLayer> = layers[wrap.map_or(0, |k| k + 1)..].iter().filter(|l| told(&l.1)).map(|(livery, l)| {
            let alone = livery.layers.iter().filter(told).count() == 1;
            let drawing = livery.listed && fades(l).is_none() && (l.second || l.tiling == 1.0 && alone);
            PatternLayer { fade: fades(l), ..self.layer(l, if drawing { DRAWING_SET } else { PATTERN_SET }) }
        }).filter(|l| l.coats.iter().any(Option::is_some)).collect();
        let pattern = (!pattern.is_empty()).then(|| Arc::new(Pattern { layers: pattern, spread: Vec::new() }));
        // The highest priority first; the order given settles the others.
        parts.sort_by_key(|p| std::cmp::Reverse(p.0));
        for l in links.values_mut() {
            l.sort_by_key(|l| std::cmp::Reverse(l.priority));
        }
        let mut surfaces = vec![None; 256];
        let mut materials = vec![None; 256];
        let mut glass = GlassTints::default();
        for (slot, surface) in surfaces.iter_mut().enumerate() {
            // The groups the part takes its values from, the first first.
            let worn: Vec<(&Link, &Group)> = parts
                .iter()
                .filter(|p| p.2.contains(&(slot as u8)))
                .filter_map(|p| links.get(&p.1))
                .flatten()
                .filter_map(|l| Some((*l, groups.get(&l.group)?)))
                .collect();
            if let Some(tint) = glass.get_mut(slot) {
                *tint = worn.iter().find_map(|w| w.1.glass).filter(|&t| t != [0; 3]);
            }
            materials[slot] = worn.iter().find_map(|(l, g)| g.material.filter(|_| l.material)).map(|m| m.0);
            // A shared paint a wrap covers needs no colour of its own.
            let covered = |l: &Link| wrapped.as_ref().filter(|_| SHARED.contains(&l.group)).map(|w| w.paint);
            let Some((at, paint)) = worn.iter().enumerate().find_map(|(k, (l, g))| Some((k, l.colour.then(|| self.paint(g).or_else(|| covered(l))).flatten()?))) else { continue };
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
                Some(g.specular?.iter().find(|c| c.0 == kind)?.1)
            });
            let specular = self.reflected(specular.or(material.map(|g| g.reflected)).unwrap_or(0));
            let mut own = Surface { paint, metalness, roughness, specular, pattern: None };
            if SHARED.contains(&worn[at].0.group) {
                if let Some(wrap) = &wrapped {
                    own = wrap.clone();
                }
                own.pattern = pattern.clone();
            }
            *surface = Some(own);
        }
        signs.sort_by_key(|s| s.place.order);
        Some((Look { id, surfaces, glass, signs }, materials))
    }

    /// What a livery's coat is made of.
    fn coat(&self, (paint, specular, material): Wear) -> Option<Surface> {
        let colour = |id| self.layers.get(&id).copied().or_else(|| self.colours.get(&id).map(|&c| Paint::Colour(c)));
        let (metalness, roughness) = self.materials.get(&material).and_then(|m| self.surfaces.get(&m.1)).copied().unwrap_or((PAINT_METALNESS, PAINT_ROUGHNESS));
        Some(Surface { paint: colour(paint)?, metalness, roughness, specular: self.reflected(specular), pattern: None })
    }

    /// A specular colour; black stands for none, as the shaders read it.
    fn reflected(&self, id: u32) -> Option<[u8; 3]> {
        let colour = self.colours.get(&id).copied().or_else(|| match self.layers.get(&id)? {
            Paint::Colour(c) => Some(*c),
            Paint::Palette { .. } => None,
        });
        colour.filter(|&c| c != [0; 3])
    }

    fn layer(&self, l: &LiveryLayer, uv_set: usize) -> PatternLayer {
        let coats = std::array::from_fn(|region| {
            let raised = l.raised >> region & 1 != 0;
            let [a, b, c] = l.coats[region].filter(|_| raised || l.shown >> region & 1 != 0)?.map(|w| self.coat(w));
            Some(Coat { stops: [a?, b?, c?], raised })
        });
        PatternLayer { texture: l.texture, uv_set, tiling: l.tiling, coats, fade: None }
    }

    /// The materials of the vehicle's class. Of a class's several tables,
    /// which differ little, the one nearest what the look wears.
    fn class_materials(&self, vehicle: u32, worn: &[Option<u32>]) -> Option<&[u32]> {
        let class = self.class(vehicle, worn)?;
        // The first of the nearest.
        let nearest = self.classes.iter().filter(|c| c.0 == class).rev().max_by_key(|c| agreeing(&c.1, worn));
        nearest.map(|c| c.1.as_slice())
    }

    /// The class of a vehicle: one of its tags, else that of the table its
    /// look agrees with the most, else what its tags mean elsewhere.
    fn class(&self, vehicle: u32, worn: &[Option<u32>]) -> Option<u32> {
        let tags = self.tags.get(&vehicle).map(Vec::as_slice).unwrap_or_default();
        if let Some(tagged) = self.classes.iter().find(|c| tags.contains(&c.0)) {
            return Some(tagged.0);
        }
        let mut most = BTreeMap::new();
        for (class, table) in &self.classes {
            let n = most.entry(*class).or_default();
            *n = agreeing(table, worn).max(*n);
        }
        most_voted(&most).or_else(|| {
            let mut known: Vec<_> = tags.iter().filter_map(|t| self.tag_classes().get(t)).collect();
            known.sort();
            Some(known.first()?.1)
        })
    }

    /// The tags that stand for a class without naming it, by what the looks
    /// of the vehicles with them wear that only that class has: how many
    /// vehicles have the tag, and the class.
    fn tag_classes(&self) -> &HashMap<u32, (usize, u32)> {
        self.tag_classes.get_or_init(|| {
            let mut votes: HashMap<u32, (usize, BTreeMap<u32, usize>)> = HashMap::new();
            let mut vehicles = 0;
            for (vehicle, tags) in &self.tags {
                if self.classes.iter().any(|c| tags.contains(&c.0)) {
                    continue;
                }
                let Some((_, worn)) = self.named(*vehicle, 0) else { continue };
                vehicles += 1;
                let mut own: BTreeMap<u32, usize> = BTreeMap::new();
                for (class, table) in &self.classes {
                    let only = |slot: usize, m: u32| !self.classes.iter().any(|o| o.0 != *class && o.1.get(slot) == Some(&m));
                    let n = table.iter().zip(&worn).enumerate().filter(|(slot, (m, w))| **w == Some(**m) && only(*slot, **m)).count();
                    let most = own.entry(*class).or_default();
                    *most = n.max(*most);
                }
                for tag in tags {
                    let of = votes.entry(*tag).or_default();
                    of.0 += 1;
                    for (class, n) in &own {
                        *of.1.entry(*class).or_default() += n;
                    }
                }
            }
            votes.into_iter().filter_map(|(tag, (of, votes))| {
                let class = most_voted(&votes)?;
                let (n, all) = (votes[&class], votes.values().sum::<usize>());
                // One most vehicles have tells nothing, nor do chance matches.
                (2 * n > all && n >= of && 2 * of < vehicles).then_some((tag, (of, class)))
            }).collect()
        })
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

    /// Every model a look may be made of, by path hash.
    pub fn models(&self) -> HashSet<u64> {
        self.models.values().map(|m| m.0).collect()
    }

    /// The models a vehicle's look number `n` is made of, its body's too.
    pub fn fitted(&self, vehicle: u32, n: usize) -> Vec<Fitted> {
        let Some((_, components)) = self.components_of(vehicle, n) else { return Vec::new() };
        let worn = self.with_defaults(components);
        let tags: HashSet<u32> = worn.iter().flat_map(|c| &c.1).filter_map(|e| if let Effect::Tag(t) = e { Some(*t) } else { None }).collect();
        let mut out = Vec::new();
        for (component, effects) in worn {
            let mut unseen = HashSet::new();
            let mut shown = HashSet::new();
            let mut places = Vec::new();
            for e in effects {
                match e {
                    Effect::Placed(seat) => places.push(*seat),
                    Effect::Choice { usual, options } => {
                        unseen.insert(*usual);
                        unseen.extend(options.iter().map(|o| o.1));
                        // The option that asks for the most.
                        let mut chosen = (0, *usual);
                        for (asks, model) in options {
                            let asked = asks.iter().filter(|&&t| t != 0).count();
                            if asked > chosen.0 && asks.iter().all(|t| *t == 0 || tags.contains(t)) {
                                chosen = (asked, *model);
                            }
                        }
                        shown.insert(chosen.1);
                    }
                    _ => {}
                }
            }
            for id in self.component_models.get(&component).into_iter().flatten().filter(|m| !unseen.contains(m) || shown.contains(m)) {
                let Some((model, bone, replaces)) = self.models.get(id) else { continue };
                let placed = *bone == 0 && !places.is_empty();
                let at = if placed { places.clone() } else { vec![Seat { bone: *bone, turned: false, mirrored: false }] };
                let fitted = Fitted { model: *model, at, placed, replaces: replaces.clone() };
                if !out.contains(&fitted) {
                    out.push(fitted);
                }
            }
        }
        out
    }

    /// What these components do, with those they bring, each once.
    fn effects_of(&self, components: &[u32]) -> Vec<&Effect> {
        self.with_brought(components).into_iter().flat_map(|c| c.1).collect()
    }

    /// As [`Self::with_brought`], and where they leave a slot empty, the
    /// components that those worn name for it.
    fn with_defaults(&self, components: &[u32]) -> Vec<(u32, Vec<&Effect>)> {
        let slot = |c: u32| self.component_slots.get(&c).copied().unwrap_or(0);
        let mut worn = self.with_brought(components);
        let mut at = 0;
        while let Some((_, effects)) = worn.get(at) {
            at += 1;
            let defaults: Vec<u32> = effects.iter().filter_map(|e| if let Effect::Default(c) = e { Some(*c) } else { None }).collect();
            for c in defaults {
                if !worn.iter().any(|w| w.0 == c || slot(c) != 0 && slot(w.0) == slot(c)) {
                    let more = self.with_brought(&[c]);
                    worn.extend(more);
                }
            }
        }
        worn
    }

    /// These components and those they bring, each once, and what each does.
    fn with_brought(&self, components: &[u32]) -> Vec<(u32, Vec<&Effect>)> {
        let mut seen = HashSet::new();
        let mut next: Vec<u32> = components.iter().rev().copied().collect();
        let mut out = Vec::new();
        while let Some(c) = next.pop() {
            if !seen.insert(c) {
                continue;
            }
            let effects: Vec<&Effect> = self.components.get(&c).into_iter().flatten().filter_map(|e| self.effects.get(e)).flatten().collect();
            for e in &effects {
                if let Effect::Bundle(more) = e {
                    next.extend(more.iter().rev());
                }
            }
            out.push((c, effects));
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

/// How many parts wear what the table gives them.
fn agreeing(table: &[u32], worn: &[Option<u32>]) -> usize {
    table.iter().zip(worn).filter(|(m, w)| **w == Some(**m)).count()
}

/// The class with the most votes; none when no one has, or several.
fn most_voted(votes: &BTreeMap<u32, usize>) -> Option<u32> {
    let most = *votes.values().max()?;
    let mut first = votes.iter().filter(|v| *v.1 == most);
    let class = *first.next()?.0;
    (most > 0 && first.next().is_none()).then_some(class)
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
    /// The specular colour that comes with the material.
    reflected: u32,
    glass: Option<[u8; 3]>,
}

/// Metres between a sign and what it lies on, for them not to flicker: the
/// shaders draw both at once.
const SIGN_LIFT: f32 = 0.0005;

/// A corner of a sign's triangle: its place on the sign, the triangle of the
/// vehicle it is on and its shares of that one's corners.
struct SignCorner {
    at: [f32; 2],
    of: [u32; 3],
    share: [f32; 3],
}

/// The part of a shape inside a sign's frame.
fn within_frame(mut shape: Vec<([f32; 2], [f32; 3])>) -> Vec<([f32; 2], [f32; 3])> {
    for (axis, past) in [(0, false), (0, true), (1, false), (1, true)] {
        let inside = |at: [f32; 2]| if past { 1.0 - at[axis] } else { at[axis] };
        let mut kept = Vec::with_capacity(shape.len() + 1);
        for (k, &a) in shape.iter().enumerate() {
            let b = shape[(k + 1) % shape.len()];
            let (da, db) = (inside(a.0), inside(b.0));
            if da >= 0.0 {
                kept.push(a);
            }
            if (da >= 0.0) != (db >= 0.0) {
                let t = da / (da - db);
                kept.push((std::array::from_fn(|c| a.0[c] + (b.0[c] - a.0[c]) * t), std::array::from_fn(|c| a.1[c] + (b.1[c] - a.1[c]) * t)));
            }
        }
        shape = kept;
    }
    shape
}

impl crate::mesh::Mesh {
    /// Dresses a vehicle's paint parts in `look`: triangles are gathered by
    /// what their part number wears, each surface with a material of its own
    /// ([`crate::mesh::Material::surface`]). Part numbers the look does not
    /// cover keep their material. A part's own vertex colour gives way to
    /// its surface's. The look's signs lie over the parts, as parts of
    /// their own at the end: returns the vertex each of their vertices, the
    /// last of the mesh, was made from.
    pub fn wear(&mut self, look: &Look) -> Vec<u32> {
        self.glass_tints = look.glass;
        let signs = self.sign_triangles(look);
        let mut materials: Vec<(u16, Surface, u16)> = Vec::new();
        let mut undrawn: HashMap<Option<u16>, Surface> = HashMap::new();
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
                let slot = self.vehicle_slots.get(t[0] as usize);
                let mut surface = slot.and_then(|&s| look.surface(s));
                // The drawings leave out some parts, gathered in a point of
                // their set: the patterns alone cover these.
                if let (Some(s), Some(p)) = (surface, surface.and_then(|s| s.pattern.as_ref())) && p.on_both_sets() && self.in_a_point(t) {
                    surface = Some(undrawn.entry(slot.copied()).or_insert_with(|| {
                        let layers = p.layers.iter().filter(|l| l.uv_set == PATTERN_SET).cloned().collect();
                        Surface { pattern: Some(Arc::new(Pattern { layers, spread: Vec::new() })), ..s.clone() }
                    }));
                }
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
        for (_, surface, at) in materials {
            let Some(p) = surface.pattern.as_ref().filter(|p| p.on_both_sets() || p.fade().is_some()) else { continue };
            let place = |i: u32| {
                let [w, l] = [p.uv_set(), PATTERN_SET].map(|k| self.uv_sets[k].get(i as usize).copied().unwrap_or_default());
                let ahead = self.positions.get(i as usize).map_or(0.0, |p| p[1]);
                [w[0], w[1], l[0], l[1], p.fade().map_or(0.0, |f| f.at(ahead))]
            };
            let covered = self.parts.iter().filter(|p| p.shader == at).flat_map(|p| self.indices[p.start as usize..(p.start + p.count) as usize].chunks_exact(3));
            let spread = covered.map(|t| [place(t[0]), place(t[1]), place(t[2])]).collect();
            let pattern = Some(Arc::new(Pattern { layers: p.layers.clone(), spread }));
            self.materials[at as usize].surface = Some(Surface { pattern, ..surface });
        }
        self.lay(signs)
    }

    /// Each sign's triangles: the share of its areas' inside its frame, each
    /// corner as its place on the sign, the triangle it is of and its place
    /// on it.
    fn sign_triangles(&self, look: &Look) -> Vec<(Arc<Sign>, (bool, u16), Vec<SignCorner>)> {
        let mut on: BTreeMap<u16, Vec<((bool, u16), [u32; 3])>> = BTreeMap::new();
        let used: HashSet<u16> = look.signs.iter().flat_map(|s| &s.place.areas).map(|&a| u16::from(a)).collect();
        for part in &self.parts {
            let Some(glass) = self.materials.get(part.shader as usize).map(|m| m.glass().is_some()) else { continue };
            for t in self.indices[part.start as usize..(part.start + part.count) as usize].chunks_exact(3) {
                if let Some(&area) = self.sign_areas.get(t[0] as usize).filter(|a| used.contains(a)) {
                    on.entry(area).or_default().push(((glass, part.bones), [t[0], t[1], t[2]]));
                }
            }
        }
        let mut out: Vec<(Arc<Sign>, (bool, u16), Vec<SignCorner>)> = Vec::new();
        for sign in &look.signs {
            let mut by_part: BTreeMap<(bool, u16), Vec<SignCorner>> = BTreeMap::new();
            let set = &self.uv_sets[sign.place.uv_set];
            for &(on, t) in sign.place.areas.iter().filter_map(|&a| on.get(&u16::from(a))).flatten() {
                let at = t.map(|i| sign.place.at(set.get(i as usize).copied().unwrap_or_default()));
                let area = (at[1][0] - at[0][0]) * (at[2][1] - at[0][1]) - (at[1][1] - at[0][1]) * (at[2][0] - at[0][0]);
                let outside = |c: usize| at.iter().all(|p| p[c] <= 0.0) || at.iter().all(|p| p[c] >= 1.0);
                if area.abs() < 1e-9 || outside(0) || outside(1) {
                    continue;
                }
                let whole = [0, 1, 2].map(|k| (at[k], std::array::from_fn(|j| if j == k { 1.0 } else { 0.0 })));
                let shape = within_frame(whole.to_vec());
                let list = by_part.entry(on).or_default();
                for k in 1..shape.len().saturating_sub(1) {
                    list.extend([shape[0], shape[k], shape[k + 1]].map(|(at, share)| SignCorner { at, of: t, share }));
                }
            }
            out.extend(by_part.into_iter().map(|(on, list)| (sign.clone(), on, list)));
        }
        out
    }

    fn lay(&mut self, signs: Vec<(Arc<Sign>, (bool, u16), Vec<SignCorner>)>) -> Vec<u32> {
        let n = self.positions.len();
        let mut made_from = Vec::new();
        if signs.is_empty() {
            return made_from;
        }
        self.normals.resize(n, [0.0, 0.0, 1.0]);
        self.uvs.resize(n, [0.0; 2]);
        for (sign, (glass, bones), corners) in signs {
            let start = self.indices.len() as u32;
            for c in &corners {
                let blend = |list: &[[f32; 3]]| -> [f32; 3] { std::array::from_fn(|k| (0..3).map(|j| c.share[j] * list.get(c.of[j] as usize).map_or(0.0, |v| v[k])).sum()) };
                let (p, normal) = (blend(&self.positions[..n]), blend(&self.normals));
                let long = normal.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
                let normal = normal.map(|x| x / long);
                self.indices.push(self.positions.len() as u32);
                self.positions.push(std::array::from_fn(|k| p[k] + normal[k] * SIGN_LIFT));
                self.normals.push(normal);
                self.uvs.push(c.at);
                made_from.push(c.of[0]);
            }
            let shader = self.materials.len() as u16;
            self.parts.push(crate::mesh::Part { start, count: corners.len() as u32, shader, bones });
            self.materials.push(crate::mesh::Material { sign: Some(sign), clear: glass, ..Default::default() });
        }
        fn follow<T: Copy>(list: &mut Vec<T>, n: usize, from: &[u32]) {
            if list.len() == n {
                list.extend(from.iter().map(|&i| list[i as usize]).collect::<Vec<_>>());
            }
        }
        let added = self.positions.len() - n;
        if !self.world_tints.is_empty() {
            self.world_tints.resize(n + added, [255; 4]);
        }
        follow(&mut self.joints, n, &made_from);
        follow(&mut self.weights, n, &made_from);
        follow(&mut self.morph_indices, n, &made_from);
        follow(&mut self.regions, n, &made_from);
        let at = self.uvs[n..].to_vec();
        for set in self.uv_sets.iter_mut().filter(|s| s.len() == n) {
            set.extend(&at);
        }
        made_from
    }

    /// True where a triangle has no area on the drawings' set.
    fn in_a_point(&self, t: &[u32]) -> bool {
        let at = |k: usize| self.uv_sets[DRAWING_SET].get(t[k] as usize).copied().unwrap_or_default();
        let (a, b, c) = (at(0), at(1), at(2));
        ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])).abs() < 1e-9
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
            rec(GROUP_MATERIAL, 33, vec![(0xca20_65a9, int(101)), (0x7a84_e7bf, int(70)), (0x2c89_a8d2, int(42)), (0xb2e1_5619, int(41))]),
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
        assert_eq!(look.surface(1), Some(&Surface { paint: Paint::Palette { row: 0xf7, layer: 2 }, metalness: [1.0; 2], roughness: [0.25, 0.5], specular: Some([0, 0x55, 0x8c]), pattern: None }));
        assert_eq!(look.surface(2), Some(&paint));
        assert_eq!(look.surface(3), None);
        assert_eq!(look.surface(crate::mesh::NO_VEHICLE_SLOT), None);
        assert!(l.look(7, 1).is_none());
    }

    /// A window wears the tint of the group its number is tied to; black is
    /// none.
    #[test]
    fn a_look_chooses_and_places_its_models() {
        let hash = |v: u64| Value::Int(v);
        let model = |id, path: u64, bone, replaces: &[u32]| rec(FITTED, id, vec![(0x8605_bf0e, hash(path)), (0x079b_aba7, int(bone)), (0x2b49_0ab7, list(replaces))]);
        let place = |id, bone, angle: f32, mirrored| {
            let turn = [0., 0., 1., angle].iter().flat_map(|f: &f32| f.to_le_bytes()).collect();
            rec(PLACED, id, vec![(0xa8f2_cfb7, Value::Struct(0, vec![(0xca4b_a271, int(bone)), (0xaec3_4eac, Value::Bytes(turn))])), (0x5460_3423, int(mirrored))])
        };
        let option = |a, b, shown| Value::Struct(0, vec![(0x3ffe_5fbc, int(a)), (0x295c_3278, int(b)), (0x5899_4e97, int(shown))]);
        let mut l = VehicleLooks::default();
        for r in [
            rec(PRESET, 1, vec![(0xfb1f_80ff, int(7)), (0xe89b_8540, list(&[10, 11]))]),
            // A part that replaces another, the usual one of a choice, and
            // two that tags ask for, of which the second asks for more.
            rec(COMPONENT, 10, vec![(0x7e5d_1612, list(&[20, 21, 22, 23])), (0x61e1_e572, list(&[40]))]),
            model(20, 200, 90, &[91]),
            model(21, 201, 0, &[]),
            model(22, 202, 0, &[]),
            model(23, 203, 0, &[]),
            rec(CHOICE, 40, vec![(0x89f7_b2c6, int(21)), (0x9977_3916, Value::List(vec![option(60, 0, 22), option(60, 61, 23), option(62, 0, 0)]))]),
            // A wheel, at its places.
            rec(COMPONENT, 11, vec![(0x7e5d_1612, list(&[24])), (0x61e1_e572, list(&[41, 42, 43, 44]))]),
            model(24, 204, 0, &[]),
            place(41, 70, 0., 0),
            place(42, 71, std::f32::consts::PI, 0),
            place(43, 72, 0., 1),
            rec(TAG, 44, vec![(0xc3af_d061, int(60))]),
        ] {
            l.record(&r);
        }
        let shown = |l: &VehicleLooks| l.fitted(7, 0).iter().map(|f| f.model).collect::<Vec<_>>();
        assert_eq!(shown(&l), [200, 202, 204]);
        let fitted = l.fitted(7, 0);
        assert_eq!((fitted[0].at[0].bone, &fitted[0].replaces[..], fitted[0].placed), (90, &[91][..], false));
        assert_eq!(fitted[2].at, [Seat { bone: 70, turned: false, mirrored: false }, Seat { bone: 71, turned: true, mirrored: false }, Seat { bone: 72, turned: false, mirrored: true }]);
        assert!(fitted[2].placed);
        l.record(&rec(TAG, 44, vec![(0xc3af_d061, int(61))]));
        assert_eq!(shown(&l), [200, 203, 204]);
        l.effects.remove(&44);
        assert_eq!(shown(&l), [200, 201, 204]);
        l.record(&rec(TAG, 44, vec![(0xc3af_d061, int(62))]));
        assert_eq!(shown(&l), [200, 204]);
    }

    #[test]
    fn a_part_brings_its_colour_where_the_look_has_none() {
        let mut l = VehicleLooks::default();
        let slotted = |id, slot, effects: &[u32]| rec(COMPONENT, id, vec![(0x37a6_f9ef, int(slot)), (0x61e1_e572, list(effects))]);
        let relation = |id, kind, to| rec(RELATION, id, vec![(0x3165_b05d, int(kind)), (0x5eb5_e655, int(to))]);
        for r in [
            rec(PRESET, 1, vec![(0xfb1f_80ff, int(7)), (0xe89b_8540, list(&[10]))]),
            rec(PRESET, 2, vec![(0xfb1f_80ff, int(7)), (0xe89b_8540, list(&[10, 12]))]),
            slotted(10, 80, &[20, 21, 22]),
            parts(20, 50, 0, &[3]),
            relation(21, 5, 11),
            // Another kind of relation brings nothing.
            relation(22, 3, 13),
            slotted(11, 81, &[23, 25]),
            slotted(12, 81, &[24, 25]),
            slotted(13, 82, &[24]),
            rec(BODY_COLOUR, 23, vec![(0xca20_65a9, int(100)), (0xc8d2_7281, int(40))]),
            rec(BODY_COLOUR, 24, vec![(0xca20_65a9, int(100)), (0xc8d2_7281, int(41))]),
            link(25, 50, 100, 0),
            rec(COLOUR, 40, vec![(0x8d7d_1121, int(0x0000_00ff))]),
            rec(COLOUR, 41, vec![(0x8d7d_1121, int(0x0000_ff00))]),
        ] {
            l.record(&r);
        }
        let paint = |n| l.look(7, n).unwrap().surface(3).unwrap().paint;
        assert_eq!((paint(0), paint(1)), (Paint::Colour([255, 0, 0]), Paint::Colour([0, 255, 0])));
    }

    #[test]
    fn tints_numbered_glass() {
        let mut l = looks();
        for r in [
            rec(COMPONENT, 12, vec![(0x61e1_e572, list(&[30, 40, 41, 42]))]),
            rec(GLASS, 40, vec![(0xca20_65a9, int(101)), (0x1d74_b72b, int(90))]),
            rec(GLASS, 41, vec![(0xca20_65a9, int(100)), (0x1d74_b72b, int(91))]),
            rec(TINT, 90, vec![(0xe953_fd29, int(0x0030_2010))]),
            rec(TINT, 91, vec![(0xe953_fd29, int(0))]),
        ] {
            l.record(&r);
        }
        let glass = l.look(7, 0).unwrap().glass;
        assert_eq!(glass[..4], [None, Some([0x10, 0x20, 0x30]), None, None]);
    }

    /// A tag means the class its vehicles' materials are of, for the one
    /// whose look says nothing; a vehicle without looks wears the class its
    /// neighbours have, or that of its name.
    #[test]
    fn tags_and_neighbours_tell_the_class() {
        let mut l = looks();
        l.record(&rec(MATERIAL, 71, vec![(0x2cc7_2f7c, int(80))]));
        l.record(&rec(CLASS_MATERIALS, 90, vec![(0x5aeb_d0e4, int(200)), (0xa2f0_7092, list(&[71, 70, 70, 70]))]));
        l.record(&rec(CLASS_MATERIALS, 91, vec![(0x5aeb_d0e4, int(201)), (0xa2f0_7092, list(&[0, 0, 0, 0]))]));
        for (vehicle, components, tag) in [(8, vec![], 5), (9, vec![], 6), (10, vec![], 6)] {
            l.record(&rec(PRESET, 100 + vehicle, vec![(0xfb1f_80ff, int(vehicle)), (0xe89b_8540, list(&components))]));
            l.record(&rec(VEHICLE, 0, vec![(0xec41_bd9c, int(vehicle)), (0x48ae_a8be, list(&[tag]))]));
        }
        l.record(&rec(PRESET, 111, vec![(0xfb1f_80ff, int(11)), (0xe89b_8540, list(&[]))]));
        l.record(&rec(VEHICLE, 0, vec![(0xec41_bd9c, int(11)), (0x48ae_a8be, list(&[6]))]));
        l.record(&rec(VEHICLE, 0, vec![(0xec41_bd9c, int(7)), (0x48ae_a8be, list(&[5]))]));
        // Parts 1 and 2 wear material 70, which only class 200 has there.
        assert!(l.look(8, 0).unwrap().surface(3).is_some());
        assert!(l.look(9, 0).unwrap().surface(3).is_none());
        assert_eq!(l.class_look(50, &[7, 9]).map(|k| k.id), Some(200));
        assert_eq!(l.class_look(201, &[7]).map(|k| k.id), Some(201));
        assert!(l.class_look(50, &[9]).is_none());
    }

    /// The class's table clothes the parts no effect names: by tag, or by
    /// agreeing with what the look wears.
    #[test]
    fn other_parts_wear_their_class() {
        let mut l = looks();
        l.record(&rec(MATERIAL, 71, vec![(0x2cc7_2f7c, int(80))]));
        l.record(&rec(CLASS_MATERIALS, 90, vec![(0x5aeb_d0e4, int(200)), (0xa2f0_7092, list(&[70, 71, 71, 71]))]));
        l.record(&rec(CLASS_MATERIALS, 91, vec![(0x5aeb_d0e4, int(201)), (0xa2f0_7092, list(&[71, 70, 71, 71, 70]))]));
        let own = l.look(7, 0).unwrap().surface(1).cloned().map(|s| Surface { specular: None, ..s });
        let look = l.look(7, 0).unwrap();
        // Material 71 has the surface of 70, so its usual colour too.
        assert_eq!((look.surface(3), look.surface(4), look.surface(5)), (own.as_ref(), own.as_ref(), None));
        l.record(&rec(VEHICLE, 0, vec![(0xec41_bd9c, int(7)), (0x48ae_a8be, list(&[5, 200]))]));
        let look = l.look(7, 0).unwrap();
        assert_eq!((look.surface(3), look.surface(4)), (own.as_ref(), None));
    }

    const LISTS: [u32; 3] = [0xd6e7_be1f, 0x984c_b76a, 0x877c_2010];

    fn coat(region: u32, colour: u32) -> Value {
        Value::Struct(2, vec![(0x9150_1139, int(region)), (0x328f_860c, int(colour)), (0xdb0f_3f7c, int(70))])
    }

    /// The looks, with part 5 in a shared paint (colour 40) under liveries
    /// 95 and, on top, 97.
    fn liveried(bare: u32, records: Vec<Value>) -> VehicleLooks {
        let mut l = looks();
        for r in [
            rec(COMPONENT, 12, vec![(0x61e1_e572, list(&[40, 41, 42, 43, 44, 45]))]),
            parts(40, 53, 9, &[5]),
            link(41, 53, SHARED[0], 0),
            rec(BODY_COLOUR, 42, vec![(0xca20_65a9, int(SHARED[0])), (0xc8d2_7281, int(40))]),
            rec(HAS_LIVERY, 43, vec![(0x5eb5_e655, int(95))]),
            rec(HAS_LIVERY, 44, vec![(0x5eb5_e655, int(96))]),
            rec(HAS_LIVERY, 45, vec![(0x5eb5_e655, int(97)), (0xb531_7599, int(1)), (0x1c69_0582, int(bare))]),
        ].into_iter().chain(records) {
            l.record(&r);
        }
        l
    }

    /// A recipe's paints and drawings the preset lacks are looks too: a
    /// drawing over the preset's paint, a paint without its drawing.
    #[test]
    fn recipes_make_further_looks() {
        let component = |id, slot, effect| rec(COMPONENT, id, vec![(0x37a6_f9ef, int(slot)), (0x61e1_e572, list(&[effect]))]);
        let slot = |slot, options: &[(u32, f32)]| {
            let options = options.iter().map(|o| Value::Struct(3, vec![(0x8e66_12bf, int(o.0)), (0xdc73_2774, Value::Float(o.1))]));
            Value::Struct(2, vec![(0x37a6_f9ef, int(slot)), (0xa12f_f3a2, Value::List(options.collect()))])
        };
        let colour = |id, c| rec(BODY_COLOUR, id, vec![(0xca20_65a9, int(SHARED[0])), (0xc8d2_7281, int(c))]);
        let drawing = |id, livery| rec(HAS_LIVERY, id, vec![(0x5eb5_e655, int(livery)), (0xb531_7599, int(1))]);
        let mut l = VehicleLooks::default();
        for r in [
            rec(PRESET, 1, vec![(0xfb1f_80ff, int(7)), (0xe89b_8540, list(&[10, 11, 12]))]),
            rec(COMPONENT, 10, vec![(0x61e1_e572, list(&[20, 21]))]),
            parts(20, 50, 1, &[0]),
            link(21, 50, SHARED[0], 0),
            component(11, 1, 30), component(12, 2, 32), component(13, 1, 31), component(14, 2, 33), component(15, 3, 20), component(16, 1, 30),
            colour(30, 40), colour(31, 41), drawing(32, 95), drawing(33, 96),
            rec(COLOUR, 40, vec![(0x8d7d_1121, int(0xff87_7c77))]),
            rec(COLOUR, 41, vec![(0x8d7d_1121, int(0xff8c_5500))]),
            livery(95, 8, 0b10, [0; 3].map(|_| vec![coat(0xff, 41)])),
            livery(96, 9, 0b10, [0; 3].map(|_| vec![coat(0xff, 41)])),
            // The vehicle's starts from a shared one. One option is never
            // taken, and one is no paint.
            rec(RECIPE, 60, vec![(0x59a5_9c3e, Value::List(vec![slot(1, &[(11, 1.0), (13, 1.0), (16, 0.0)])]))]),
            rec(RECIPE, 61, vec![(0xfb1f_80ff, int(7)), (0x03ae_1cb0, list(&[60])), (0x59a5_9c3e, Value::List(vec![slot(2, &[(12, 1.0), (14, 1.0)]), slot(3, &[(15, 1.0)])]))]),
        ] {
            l.record(&r);
        }
        let worn: Vec<_> = (0..l.count(7)).map(|n| {
            let s = l.look(7, n).unwrap().surface(0).unwrap().clone();
            (s.paint, s.pattern.map(|p| p.layers[0].texture))
        }).collect();
        assert_eq!(worn, [(PAINT, Some(8)), (OTHER, None), (PAINT, Some(9))]);
    }

    fn livery(id: u32, texture: u64, shown: u32, stops: [Vec<Value>; 3]) -> Value {
        let mut f = vec![(0x4363_c5d0, Value::Int(texture)), (0x8e53_dd5e, Value::Float(4.0)), (0xc897_2740, int(shown))];
        f.extend(LISTS.into_iter().zip(stops).map(|(n, c)| (n, Value::List(c))));
        rec(LIVERY, id, f)
    }

    const PAINT: Paint = Paint::Colour([0x77, 0x7c, 0x87]);
    const OTHER: Paint = Paint::Colour([0, 0x55, 0x8c]);

    /// A livery over every region is the paint; one over some of them leaves
    /// the paint in the others. Parts with their own colour keep it.
    #[test]
    fn a_livery_covers_the_shared_paint() {
        let whole = || livery(95, 8, u32::MAX, [0; 3].map(|_| vec![coat(0xff, 41)]));
        let wrap = liveried(0, vec![whole()]).look(7, 0).unwrap();
        let worn = wrap.surface(5).unwrap();
        assert_eq!((worn.paint, worn.metalness, &worn.pattern), (OTHER, [1.0; 2], &None));
        assert!(wrap.surface(1).unwrap().pattern.is_none());
        assert_eq!(liveried(1, vec![whole()]).look(7, 0).unwrap().surface(5).unwrap().paint, PAINT);

        let look = liveried(0, vec![livery(95, 9 << 40, 0b110, [vec![coat(0xff, 42), coat(1, 41)], vec![coat(0xff, 42), coat(1, 40)], vec![coat(0xff, 42)]])]).look(7, 0).unwrap();
        let worn = look.surface(5).unwrap();
        assert_eq!(worn.paint, PAINT);
        let [l] = &worn.pattern.as_ref().unwrap().layers[..] else { panic!() };
        assert_eq!((l.texture, l.tiling), (9 << 40, 4.0));
        assert!(l.coats[0].is_none() && l.coats[3].is_none());
        let palette = Paint::Palette { row: 0xf7, layer: 2 };
        assert_eq!(l.coats[1].as_ref().unwrap().stops.each_ref().map(|s| s.paint), [OTHER, PAINT, palette]);
        assert_eq!(l.coats[2].as_ref().unwrap().stops.each_ref().map(|s| s.paint), [palette; 3]);
        assert_eq!([8, 24, 40, 255].map(region), [0, 1, 2, 15]);

        // Coats not filled in follow those that are; a region without any
        // covers nothing.
        let unset = || coat(0xff, UNSET);
        let look = liveried(0, vec![livery(95, 9, 0b11, [vec![unset(), coat(1, 41)], vec![unset()], vec![unset()]])]).look(7, 0).unwrap();
        let p = look.surface(5).unwrap().pattern.clone().unwrap();
        assert!(p.layers[0].coats[0].is_none());
        assert_eq!(p.layers[0].coats[1].as_ref().unwrap().stops.each_ref().map(|s| s.paint), [OTHER; 3]);
    }

    /// The documents of liveries list both textures' regions in order. The
    /// second lies over the first, and both over a wrap.
    #[test]
    fn a_listed_livery_has_two_textures() {
        let coats = |k: u32| Value::List((0..32).map(|region| coat(0, if region == 17 && k == 1 { 41 } else { 40 })).collect());
        let listed = |first: u64| {
            let mut f = vec![(ID, int(97)), (0x4363_c5d0, Value::Int(first)), (0x8aa8_268c, Value::Int(11)), (0x8e53_dd5e, Value::Float(3.0)), (0x523d_6730, Value::Float(1.0)), (0xc897_2740, int(0x0002_0001)), (0x3b97_f9da, int(0x0006_0000))];
            f.extend(LISTS.into_iter().zip(0..).map(|(n, k)| (n, coats(k))));
            Livery::read(&Value::Struct(LISTED_LIVERY, f))
        };
        let wrap = livery(95, 8, u32::MAX, [0; 3].map(|_| vec![coat(0xff, 41)]));
        let worn = |first| {
            let mut l = liveried(0, vec![wrap.clone()]);
            l.add_liveries(Liveries(vec![(97, listed(first))]));
            l.look(7, 0).unwrap().surface(5).unwrap().clone()
        };
        let s = worn(10);
        assert_eq!(s.paint, OTHER);
        let p = s.pattern.as_ref().unwrap();
        assert_eq!((p.tiling(), p.uv_set(), p.layers.iter().map(|l| (l.texture, l.tiling, l.uv_set)).collect::<Vec<_>>()), (1.0, DRAWING_SET, vec![(10, 3.0, PATTERN_SET), (11, 1.0, DRAWING_SET)]));
        let [a, b] = [1, 2].map(|k| p.layers[1].coats[k].as_ref().unwrap());
        assert_eq!(a.stops.each_ref().map(|s| s.paint), [PAINT, OTHER, PAINT]);
        assert_eq!([a, b].map(|c| (c.raised, c.coverage(0), c.coverage(128), c.coverage(255))), [(false, 0.0, 1.0, 1.0), (true, 0.0, 0.0, 1.0)]);
        assert!(p.layers[1].coats[0].is_none());
        // The wraps' texture stands for none.
        assert_eq!(worn(8).pattern.unwrap().layers.len(), 1);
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

    /// A pattern under a drawing is placed by both sets of coordinates; a
    /// part the drawing leaves out has the pattern alone.
    #[test]
    fn spreads_a_pattern_under_a_drawing() {
        let layer = |uv_set| PatternLayer { texture: uv_set as u64, uv_set, tiling: 1.0, coats: Default::default(), fade: None };
        let pattern = Arc::new(Pattern { layers: vec![layer(PATTERN_SET), layer(DRAWING_SET)], spread: Vec::new() });
        let surface = Surface { paint: PAINT, metalness: [0.0; 2], roughness: [0.0; 2], specular: None, pattern: Some(pattern) };
        let corners = vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        let mut m = Mesh {
            positions: vec![[0.; 3]; 6],
            vehicle_slots: vec![0; 6],
            uv_sets: [vec![], [corners.clone(), corners.clone()].concat(), [corners, vec![[0.5, 0.5]; 3]].concat(), vec![]],
            indices: (0..6).collect(),
            materials: vec![Material { texture_parameters: vec![crate::mesh::VEHICLE_PALETTE], ..Default::default() }],
            parts: vec![Part { start: 0, count: 6, shader: 0, bones: 0 }],
            ..Default::default()
        };
        m.wear(&Look { id: 0, surfaces: vec![Some(surface)], glass: Default::default(), signs: Vec::new() });
        let worn: Vec<_> = m.parts.iter().map(|p| m.materials[p.shader as usize].surface.as_ref().unwrap().pattern.as_ref().unwrap()).collect();
        assert_eq!(worn.iter().map(|p| (p.uv_set(), p.layers.len(), p.spread.len())).collect::<Vec<_>>(), [(DRAWING_SET, 2, 1), (PATTERN_SET, 1, 0)]);
        assert_eq!(worn[0].spread[0][1], [1.0, 0.0, 1.0, 0.0, 0.0]);
    }

    /// Coats that follow the vehicle's length lie on a blank texture, which
    /// otherwise stands for none.
    #[test]
    fn a_fade_follows_the_vehicle() {
        let wrap = livery(95, 8, u32::MAX, [0; 3].map(|_| vec![coat(0xff, 41)]));
        let faded = |mask: u32, tilt: f32| {
            let mut r = livery(96, 8, 1, [vec![coat(0, 41)], vec![coat(0, 40)], vec![coat(0, 40)]]);
            let Value::Struct(_, fields) = &mut r else { unreachable!() };
            let fade = [(0x9150_1139, int(0)), (0xea81_bf0f, Value::Float(0.25)), (0xa707_329c, Value::Float(-1.0)), (0xd044_71fa, Value::Float(tilt))];
            fields.extend([(0x4892_2a39, int(mask)), (0x09bd_7c2c, Value::List(vec![Value::Struct(1, fade.to_vec())]))]);
            let mut l = liveried(0, vec![wrap.clone(), r]);
            l.record(&rec(HAS_LIVERY, 30, vec![(0x5eb5_e655, int(96))]));
            l.look(7, 0).unwrap().surface(5).unwrap().clone()
        };
        let s = faded(1, 0.0);
        let p = s.pattern.as_ref().unwrap();
        assert_eq!((p.uv_set(), p.fade()), (PATTERN_SET, Some(Fade { scale: 0.25, offset: -1.0 })));
        assert_eq!(p.layers[0].coats[0].as_ref().unwrap().stops.each_ref().map(|s| s.paint), [OTHER, PAINT, PAINT]);
        assert!(faded(1, 30.0).pattern.is_none() && faded(2, 0.0).pattern.is_none());
        let mut m = Mesh {
            positions: vec![[0.0, -1.0, 0.0], [0.0, 1.0, 0.0], [0.0, 3.0, 0.0]],
            vehicle_slots: vec![0; 3],
            indices: vec![0, 1, 2],
            materials: vec![Material { texture_parameters: vec![crate::mesh::VEHICLE_PALETTE], ..Default::default() }],
            parts: vec![Part { start: 0, count: 3, shader: 0, bones: 0 }],
            ..Default::default()
        };
        m.wear(&Look { id: 0, surfaces: vec![Some(s)], glass: Default::default(), signs: Vec::new() });
        let worn = m.materials[m.parts[0].shader as usize].surface.as_ref().unwrap().pattern.as_ref().unwrap();
        assert_eq!(worn.spread[0].map(|c| c[4]), [0.0, 0.5, 1.0]);
    }

    /// A sign is the share of its area inside its frame, over the part and
    /// apart from it.
    #[test]
    fn lays_signs_on_their_areas() {
        let half = |v: f32| int(match v { 2.0 => 0x4000, 90.0 => 0x55a0, 0.0 => 0, _ => unreachable!() });
        let fields = |turn| vec![(0x4d76_3aa5, int(3)), (0x9d2f_f2b1, half(2.0)), (0x8eed_562c, half(2.0)), (0x26ba_b388, half(0.0)), (0x79dd_59cc, half(0.0)), (0x8d55_9faf, half(turn)), (0x20b7_57b6, Value::List(vec![int(4)])), (0x80c8_8a97, int(0x0301))];
        let place = Place::read(&Value::Struct(1, fields(0.0))).unwrap();
        assert_eq!((place.uv_set, place.middle, place.areas.as_slice(), place.order), (2, [0.5; 2], &[4][..], (true, 3)));
        assert_eq!([place.at([0.25, 0.75]), place.at([0.5, 0.5])], [[0.0, 1.0], [0.5, 0.5]]);
        let turned = Place::read(&Value::Struct(1, fields(90.0))).unwrap().at([0.75, 0.5]);
        assert!((turned[0] - 0.5).abs() < 1e-5 && (turned[1] - 1.0).abs() < 1e-5);

        let square = vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let mut m = Mesh {
            positions: square.iter().map(|&[u, v]: &[f32; 2]| [u, v, 0.0]).collect(),
            normals: vec![[0.0, 0.0, 1.0]; 4],
            uvs: square.clone(),
            vehicle_slots: vec![0; 4],
            sign_areas: vec![4; 4],
            uv_sets: [vec![], vec![], square, vec![]],
            indices: vec![0, 1, 2, 0, 2, 3],
            materials: vec![Material { texture_parameters: vec![crate::mesh::VEHICLE_PALETTE], ..Default::default() }],
            parts: vec![Part { start: 0, count: 6, shader: 0, bones: 5 }],
            ..Default::default()
        };
        let sign = Arc::new(Sign { design: Design { texture: 1, tints: None }, place });
        let from = m.wear(&Look { id: 0, surfaces: Vec::new(), glass: Default::default(), signs: vec![sign.clone()] });
        assert_eq!(from.len(), m.positions.len() - 4);
        let part = m.parts.last().unwrap();
        assert_eq!((m.parts.len(), part.bones, m.materials[part.shader as usize].sign.as_ref()), (2, 5, Some(&sign)));
        let mut area = 0.0;
        for t in m.indices[part.start as usize..].chunks_exact(3) {
            let [a, b, c] = [t[0], t[1], t[2]].map(|i| m.positions[i as usize]);
            area += ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])) / 2.0;
            assert!([a, b, c].iter().all(|p| p[..2].iter().all(|x| (0.25..=0.75).contains(x)) && p[2] == SIGN_LIFT));
        }
        assert!((area - 0.25).abs() < 1e-5, "{area}");
    }

    #[test]
    fn rejects_other_documents() {
        assert!(!VehicleLooks::default().add(b"<?xml version=\"1.0\"?>"));
    }
}
