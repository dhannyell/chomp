//! Clothing colours. Ped garments carry no colour texture: their hue comes
//! from palettes, which an outfit's slots name (see
//! [`crate::characters::Worn::palette`]). A garment's ID map splits it into
//! up to eight regions; a palette lists, per region, a preset, and its own
//! colours; a preset holds more colours and its fabric textures. A colour
//! parameter is a name, a value packed as the shader unpacks it (red in the
//! low byte, alpha in the high one; kept here as ARGB), a stop (`layer` in
//! the data) and the region it applies to (all when 0xff).
//!
//! The game's garment shader (`ped_standard_muv`) draws each region as cloth
//! ([`Palettes::regions`]): a preset names the cloth it is made of, whose two
//! small tiling textures are its threads (R roughness, G tone, and their
//! normal map). The tone picks a point between a dark, the plain and a light
//! shade of the region's colour ([`tones`]); up to four layers of yarns of
//! other colours, or a print, go over it.

use crate::pso::{Document, Value};
use std::collections::{HashMap, HashSet};

// The layout the palette PSO describes.
const PRESETS: u32 = 0x4a1e_bc36;
const COLOURS: u32 = 0xfc24_d9c5;
const FLOATS: u32 = 0x1652_fce8;
/// Whole-number parameters, laid out as the floats.
const INTS: u32 = 0x9f6b_5b03;
const TEXTURES: u32 = 0x0f20_8402;
const NAME: u32 = 0xacec_22be;
const VALUE: u32 = 0xf4e5_3011;
const LAYER: u32 = 0x3dbc_f2f4;
const VARIANT: u32 = 0xaade_b53e;
/// The garment's main colours, by layer (0-3).
const MAIN: u32 = 0xf574_261b;
/// Tileable fabric weave/knit/rib texture per layer (0-2).
const WEAVE_TEX: u32 = 0xd2b5_98e5;
// A fabric texture's UV transform, per texture layer (as the game builds
// it for `ped_standard_muv`): flips, then scale, offset, and a rotation
// about the centre. Two-component ones hold U at layer 2k and V at 2k + 1.
/// Bit 0 flips V, bit 1 flips U.
const FABRIC_UV_FLAGS: u32 = 0x5930_3da7;
const FABRIC_UV_SCALE: u32 = 0x5bb2_0a63;
const FABRIC_UV_OFFSET: u32 = 0xb364_3800;
/// Radians.
const FABRIC_UV_ROTATION: u32 = 0x3c72_fd1c;
const ALL: u8 = 0xff;

/// The cloth a preset is made of, whose parameters it takes unless it has
/// its own.
const CLOTH: u32 = 0x03e5_2760;
/// A cloth's threads: R roughness, G tone.
const THREAD_TEX: u32 = 0xc380_e141;
/// Their normal map.
const THREAD_NORMAL: u32 = 0x1b68_9ba7;
/// How often both repeat, along U and V alike.
const THREAD_SCALE: u32 = 0x01ae_45d3;
/// Their turn in radians, and offset (U at layer 0, V at 1).
const THREAD_ROTATION: u32 = 0x8bbc_e09b;
const THREAD_OFFSET: u32 = 0x9dfe_6abf;
/// How strong the normal map is (1 unless given; below 0 turns it inside
/// out).
const THREAD_RELIEF: u32 = 0x545a_21f2;
/// What the threads' roughness is multiplied by.
const THREAD_ROUGHNESS: u32 = 0xba09_f178;
/// How much of a metal a cloth is, unless its flags (bit 16) leave it to
/// the threads' B.
const CLOTH_METALNESS: u32 = 0x6c75_b6b2;
const CLOTH_FLAGS: [u32; 2] = [0x521a_cac3, 0x424e_c6e2];
/// Per yarn layer, its colour and how much of it there is. Its mask is the
/// layer of [`WEAVE_TEX`]; bit 2 of its UV flags turns the mask over.
const YARN_COLOUR: u32 = 0x587b_7f6d;
const YARN_AMOUNT: u32 = 0x568f_d269;
/// How a garment's own detail texture (R wash, G seams, B mottle) marks its
/// cloth ([`Wear`]): of a new garment at layer 0, of a worn out one at 1.
const SEAMS: u32 = 0x5864_5355;
/// Its square is the strength.
const MOTTLE: u32 = 0x2830_b00c;
const WASH: u32 = 0x8dff_d2cd;
const SEAM_CONTRAST: u32 = 0xfb7f_02d8;
/// The G and B that mark nothing, the first sRGB.
const SEAM_LEVEL: u32 = 0x8d9c_4984;
const MOTTLE_LEVEL: u32 = 0x7d57_8005;
/// The stop of the washed out main colour, and the first of its yarns'.
const WASHED: u8 = 2;
/// How worn garments are shown, 0 to 1: the game has a number for each
/// person, which its files do not tell.
const WORN: f32 = 0.0;
/// A printed picture, in place of the yarns in the garments whose flags
/// (bit 0) say so; it lies as the first yarn layer.
const PRINT_TEX: u32 = 0xf4f6_bfcc;
const FLAGS: u32 = 0xc897_af02;

/// Ped texture catalog PSO root map (`Struct(0x2868_9f25)` values keyed by 64-bit texture hash).
const SKIN_CATALOG_MAP: u32 = 0x4eeb_5ccd;
/// Packed ABGR mean skin colour (`0xaa_bb_gg_rr`, stored in `f32` bits) on each catalog entry.
const SKIN_ABGR: u32 = 0x8e92_61bb;

/// Closest readable donor texture in the same ped body-part skin catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkinMatch {
    pub donor_hash: u64,
    pub donor_rgb: [u8; 3],
    pub target_rgb: [u8; 3],
    pub distance_sq: u32,
}

/// Ped skin/body-part texture catalogs parsed from `0x4eeb_5ccd` PSOs.
///
/// Each catalog groups textures that share a body-part UV layout (e.g. upper
/// body, lower body, face), pairing each 64-bit texture hash with its ABGR
/// colour (`0x8e92_61bb`). When a variant's hash is absent from TTDB,
/// [`SkinCatalogs::resolve`] locates the closest-colour readable texture from
/// the same catalog.
#[derive(Debug, Default)]
pub struct SkinCatalogs {
    catalogs: Vec<Vec<(u64, [u8; 3])>>,
    by_hash: HashMap<u64, (usize, [u8; 3])>,
}

impl SkinCatalogs {
    /// Parses a single decoded PSO if it is a ped skin texture catalog.
    pub fn parse_catalog(data: &[u8]) -> Option<Vec<(u64, [u8; 3])>> {
        let doc = Document::parse(data)?;
        let fits = doc.structures.values().any(|s| s.fields.iter().any(|f| f.name == SKIN_CATALOG_MAP));
        if !fits {
            return None;
        }
        let root = doc.root()?;
        let Value::Map(ms) = root.get(SKIN_CATALOG_MAP)? else { return None };
        let mut out = Vec::with_capacity(ms.len());
        for (k, v) in ms {
            let Some(hash) = k.int() else { continue };
            let bits = match v.get(SKIN_ABGR) {
                Some(Value::Float(x)) => x.to_bits(),
                Some(Value::Int(i)) => *i as u32,
                _ => continue,
            };
            if bits >> 24 == 0 {
                continue;
            }
            let rgb = [(bits & 0xff) as u8, ((bits >> 8) & 0xff) as u8, ((bits >> 16) & 0xff) as u8];
            out.push((hash, rgb));
        }
        (!out.is_empty()).then_some(out)
    }

    /// Registers one parsed catalog.
    pub fn add_catalog(&mut self, entries: Vec<(u64, [u8; 3])>) {
        if entries.is_empty() {
            return;
        }
        let idx = self.catalogs.len();
        for &(hash, rgb) in &entries {
            self.by_hash.entry(hash).or_insert((idx, rgb));
        }
        self.catalogs.push(entries);
    }

    /// Returns the catalog's packed colour for `hash`, if present.
    pub fn colour(&self, hash: u64) -> Option<[u8; 3]> {
        self.by_hash.get(&hash).map(|&(_, rgb)| rgb)
    }

    /// Finds the closest-colour readable texture in the same body-part
    /// catalog as `hash`. A catalog mixes layouts (the plain body, one with
    /// wounds, a close-up hand), so of those of about the same colour the
    /// least unlike the part's own textures are kept, and of them the one with
    /// the fewest marks is taken: freckles and scars are another person's.
    /// `judge` gives a texture's unlikeness and its marks.
    pub fn resolve(&self, hash: u64, mut is_readable: impl FnMut(u64) -> bool, mut judge: impl FnMut(u64) -> (f32, f32)) -> Option<SkinMatch> {
        /// Colours this close are the same skin: some five levels a channel.
        const SAME_SKIN: u32 = 75;
        let &(cat_idx, target_rgb) = self.by_hash.get(&hash)?;
        let mut found: Vec<SkinMatch> = self.catalogs[cat_idx].iter().filter(|c| is_readable(c.0)).map(|&(donor_hash, donor_rgb)| {
            let distance_sq = (0..3).map(|c| u32::from(target_rgb[c].abs_diff(donor_rgb[c])).pow(2)).sum();
            SkinMatch { donor_hash, donor_rgb, target_rgb, distance_sq }
        }).collect();
        found.sort_by_key(|m| m.distance_sq);
        let close = found.first()?.distance_sq.max(SAME_SKIN);
        found.truncate(found.partition_point(|m| m.distance_sq <= close));
        if found.len() == 1 {
            return found.pop();
        }
        // Other layouts are far off; freckles or hair move it a little.
        let found: Vec<((f32, f32), SkinMatch)> = found.into_iter().map(|m| (judge(m.donor_hash), m)).collect();
        let least = found.iter().map(|x| x.0.0).fold(f32::MAX, f32::min);
        found.into_iter().filter(|x| x.0.0 <= least * 1.5).min_by(|a, b| a.0.1.total_cmp(&b.0.1)).map(|x| x.1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colour {
    pub name: u32,
    pub argb: u32,
    pub layer: u8,
    pub variant: u8,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloatParam {
    pub name: u32,
    pub value: f32,
    pub layer: u8,
    pub variant: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TexParam {
    pub name: u32,
    pub hash: u64,
    pub layer: u8,
    pub variant: u8,
}

/// How many regions a garment's ID map tells apart.
pub const REGIONS: usize = 8;

/// One region of a garment, as its shader draws it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Region {
    /// ARGB, 0 for none.
    pub colour: u32,
    pub threads: Option<Threads>,
    pub yarns: [Option<Yarns>; YARNS],
    pub print: Option<Print>,
    pub wear: Wear,
}

/// How the garment's own detail texture marks a region.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Wear {
    /// How much its G, with what contrast, darkens or lightens the cloth
    /// away from a level (linear).
    pub seams: f32,
    pub contrast: f32,
    pub seam_level: f32,
    /// How much its B does, added, away from a level.
    pub mottle: f32,
    pub mottle_level: f32,
    /// How much its R shows the cloth's washed out colours: the region's
    /// and its yarns', ARGB, 0 for none.
    pub wash: f32,
    pub colour: u32,
    pub yarns: [u32; YARNS],
}

/// How many yarn layers go over a region's colour.
pub const YARNS: usize = 4;

/// The threads of a region's cloth.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Threads {
    /// R roughness, G tone.
    pub texture: u64,
    pub normal: u64,
    /// The textures' UV from the garment's, as [`Fabric::uv`].
    pub uv: [[f32; 3]; 2],
    pub relief: f32,
    pub roughness: f32,
    /// How much of a metal it is; none leaves it to the texture's B.
    pub metalness: Option<f32>,
}

/// Yarns of another colour over a region's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Yarns {
    /// R: where they show.
    pub mask: u64,
    pub uv: [[f32; 3]; 2],
    pub inverted: bool,
    /// ARGB.
    pub colour: u32,
    pub amount: f32,
}

/// A picture printed on a region.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Print {
    pub texture: u64,
    pub uv: [[f32; 3]; 2],
    pub amount: f32,
}

/// A colour's dark, plain and light shades, between which the tone of the
/// threads picks: a tenth as bright; as it is; and 45% of the way to full
/// brightness at 55% of its saturation. All linear.
pub fn tones(c: [f32; 3]) -> [[f32; 3]; 3] {
    let value = c[0].max(c[1]).max(c[2]);
    let light = 0.55 * value + 0.45;
    [c.map(|x| 0.1 * x), c, c.map(|x| if value > 0.0 { light * (1.0 - 0.55 * (1.0 - x / value)) } else { light })]
}

/// Fabric weave texture and shading parameters resolved from a garment's palette/preset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fabric {
    pub weave_tex: u64,
    /// The texture's UV from the garment's: `u' = uv[0] · (u, v, 1)`,
    /// `v' = uv[1] · (u, v, 1)`.
    pub uv: [[f32; 3]; 2],
}

impl Fabric {
    /// How many times the texture repeats along U and V.
    pub fn tiling(&self) -> [f32; 2] {
        [self.uv[0][0].hypot(self.uv[1][0]), self.uv[0][1].hypot(self.uv[1][1])]
    }
}

/// A fabric UV transform from its parts, composed in the game's order:
/// flips, scale, offset, then rotation about (0.5, 0.5).
pub fn fabric_uv(flags: u32, scale: [f32; 2], offset: [f32; 2], rotation: f32) -> [[f32; 3]; 2] {
    let fu = if flags & 2 != 0 { -1.0 } else { 1.0 };
    let fv = if flags & 1 != 0 { -1.0 } else { 1.0 };
    let (su, sv) = (fu * scale[0], fv * scale[1]);
    let (ou, ov) = (offset[0] - 0.5, offset[1] - 0.5);
    let (sin, cos) = rotation.sin_cos();
    [
        [su * cos, sv * sin, ou * cos + ov * sin + 0.5],
        [-su * sin, sv * cos, -ou * sin + ov * cos + 0.5],
    ]
}

#[derive(Debug, Default)]
pub struct Palettes {
    /// Each palette's presets (by variant) and own colours.
    palettes: HashMap<u32, (Vec<u32>, Vec<Colour>)>,
    /// Each preset's colours.
    presets: HashMap<u32, Vec<Colour>>,
    /// Per-palette and per-preset float parameters (scale, roughness, etc.).
    palette_floats: HashMap<u32, Vec<FloatParam>>,
    preset_floats: HashMap<u32, Vec<FloatParam>>,
    /// Per-palette and per-preset texture parameters (fabric weave/knit/rib).
    palette_textures: HashMap<u32, Vec<TexParam>>,
    preset_textures: HashMap<u32, Vec<TexParam>>,
    /// Each preset's cloth, and the cloths' parameters.
    cloth_of: HashMap<u32, u32>,
    cloth_floats: HashMap<u32, Vec<FloatParam>>,
    cloth_textures: HashMap<u32, Vec<TexParam>>,
    /// The palettes whose garments are printed on.
    printed: HashSet<u32>,
}

impl Palettes {
    /// Reads a decoded PSO, when it is the palettes' (its layout has a
    /// structure with presets and colours).
    pub fn parse(data: &[u8]) -> Option<Self> {
        let doc = Document::parse(data)?;
        let fits = doc.structures.values().any(|s| s.fields.iter().any(|f| f.name == PRESETS) && s.fields.iter().any(|f| f.name == COLOURS));
        if !fits {
            return None;
        }
        let Value::Struct(_, maps) = doc.root()? else { return None };
        let mut out = Palettes::default();
        for (_, map) in &maps {
            for (key, v) in map.map() {
                let Some(key) = key.int() else { continue };
                let colours = v.get(COLOURS).map(Value::list).unwrap_or_default().iter().filter_map(colour).collect();
                let floats: Vec<FloatParam> = [FLOATS, INTS].iter().flat_map(|&l| v.get(l).map(Value::list).unwrap_or_default()).filter_map(float_param).collect();
                let textures: Vec<TexParam> = v.get(TEXTURES).map(Value::list).unwrap_or_default().iter().filter_map(tex_param).collect();
                match v.get(PRESETS) {
                    Some(p) => {
                        let presets = p.list().iter().map(|x| x.int().unwrap_or(0) as u32).collect();
                        out.palettes.insert(key as u32, (presets, colours));
                        if !floats.is_empty() {
                            out.palette_floats.insert(key as u32, floats);
                        }
                        if !textures.is_empty() {
                            out.palette_textures.insert(key as u32, textures);
                        }
                        if matches!(v.get(FLAGS), Some(Value::Bytes(b)) if b.first().is_some_and(|b| b & 1 != 0)) {
                            out.printed.insert(key as u32);
                        }
                    }
                    // A cloth: parameters and textures without colours.
                    None if v.get(COLOURS).is_none() => {
                        out.cloth_floats.insert(key as u32, floats);
                        out.cloth_textures.insert(key as u32, textures);
                    }
                    None => {
                        if let Some(cloth) = v.get(CLOTH).and_then(Value::int).filter(|&c| c != 0) {
                            out.cloth_of.insert(key as u32, cloth as u32);
                        }
                        out.presets.insert(key as u32, colours);
                        if !floats.is_empty() {
                            out.preset_floats.insert(key as u32, floats);
                        }
                        if !textures.is_empty() {
                            out.preset_textures.insert(key as u32, textures);
                        }
                    }
                }
            }
        }
        (!out.palettes.is_empty()).then_some(out)
    }

    pub fn len(&self) -> usize {
        self.palettes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.palettes.is_empty()
    }

    /// A main colour of a palette's region, ARGB: its own for the region,
    /// then its own for all regions, then the region's preset's. A
    /// transparent entry is no colour.
    pub fn argb(&self, palette: u32, region: u8, stop: u8) -> Option<u32> {
        let (presets, own) = self.palettes.get(&palette)?;
        let pick = |list: &[Colour], v: u8| list.iter().find(|c| c.name == MAIN && c.layer == stop && c.variant == v && c.argb >> 24 != 0).map(|c| c.argb);
        let preset = presets.get(region as usize).and_then(|p| self.presets.get(p));
        pick(own, region)
            .or_else(|| pick(own, ALL))
            .or_else(|| preset.and_then(|p| pick(p, region).or_else(|| pick(p, ALL))))
    }

    /// [`Palettes::argb`] as RGB.
    pub fn colour(&self, palette: u32, region: u8, stop: u8) -> Option<[u8; 3]> {
        let argb = self.argb(palette, region, stop)?;
        Some([(argb >> 16) as u8, (argb >> 8) as u8, argb as u8])
    }

    /// One hue for a whole garment, where its regions cannot be drawn:
    /// region 0's first stop.
    pub fn tint(&self, palette: u32) -> Option<[u8; 3]> {
        self.colour(palette, 0, 0)
    }

    /// A palette's regions, in ID map order. None when no region has a
    /// colour.
    pub fn regions(&self, palette: u32) -> Option<[Region; REGIONS]> {
        let regions: [Region; REGIONS] = std::array::from_fn(|r| {
            let r = r as u8;
            let print = self.print_of(palette, r);
            Region {
                colour: self.argb(palette, r, 0).unwrap_or(0),
                threads: self.threads_of(palette, r),
                yarns: std::array::from_fn(|k| if print.is_some() { None } else { self.yarns_of(palette, r, k as u8) }),
                print,
                wear: self.wear_of(palette, r),
            }
        });
        regions.iter().any(|r| r.colour != 0).then_some(regions)
    }

    /// A region's parameter: the palette's own for the region, then for all
    /// regions, then those of the region's preset, then those of the cloth
    /// the preset is made of.
    fn pick<P, T>(&self, palette: u32, region: u8, [own, presets, cloths]: [&HashMap<u32, Vec<P>>; 3], is: impl Fn(&P, u8) -> Option<T>) -> Option<T> {
        let preset = self.palettes.get(&palette)?.0.get(region as usize).copied();
        let cloth = preset.and_then(|p| self.cloth_of.get(&p)).copied();
        [own.get(&palette), preset.and_then(|p| presets.get(&p)), cloth.and_then(|c| cloths.get(&c))]
            .into_iter()
            .flatten()
            .find_map(|list| [region, ALL].into_iter().find_map(|v| list.iter().find_map(|p| is(p, v))))
    }

    fn texture(&self, palette: u32, region: u8, name: u32, layer: u8) -> Option<u64> {
        self.pick(palette, region, [&self.palette_textures, &self.preset_textures, &self.cloth_textures], |t, v| {
            (t.name == name && (t.layer == layer || t.layer == ALL) && t.variant == v && t.hash != 0).then_some(t.hash)
        })
    }

    fn float(&self, palette: u32, region: u8, name: u32, layer: u8) -> Option<f32> {
        self.pick(palette, region, [&self.palette_floats, &self.preset_floats, &self.cloth_floats], |f, v| {
            (f.name == name && (f.layer == layer || f.layer == ALL) && f.variant == v).then_some(f.value)
        })
    }

    /// [`Palettes::float`] where it is a number to reckon with.
    fn number(&self, palette: u32, region: u8, name: u32, layer: u8, else_: f32) -> f32 {
        self.float(palette, region, name, layer).filter(|v| v.is_finite()).unwrap_or(else_)
    }

    /// The UV transform of a region's yarn layer, and whether its mask is
    /// turned over.
    fn yarn_uv(&self, palette: u32, region: u8, k: u8) -> ([[f32; 3]; 2], bool) {
        let flags = self.float(palette, region, FABRIC_UV_FLAGS, k).map_or(0, f32::to_bits);
        let pair = |name, else_| [0, 1].map(|c| self.number(palette, region, name, 2 * k + c, else_));
        let rotation = self.number(palette, region, FABRIC_UV_ROTATION, k, 0.0);
        (fabric_uv(flags, pair(FABRIC_UV_SCALE, 1.0), pair(FABRIC_UV_OFFSET, 0.0), rotation), flags & 4 != 0)
    }

    fn threads_of(&self, palette: u32, region: u8) -> Option<Threads> {
        let n = |name, layer, else_| self.number(palette, region, name, layer, else_);
        let scale = n(THREAD_SCALE, 0, 1.0);
        Some(Threads {
            texture: self.texture(palette, region, THREAD_TEX, 0)?,
            normal: self.texture(palette, region, THREAD_NORMAL, 0).unwrap_or(0),
            uv: fabric_uv(0, [scale; 2], [n(THREAD_OFFSET, 0, 0.0), n(THREAD_OFFSET, 1, 0.0)], n(THREAD_ROTATION, 0, 0.0)),
            relief: n(THREAD_RELIEF, 0, 1.0),
            roughness: n(THREAD_ROUGHNESS, 0, 1.0),
            metalness: CLOTH_FLAGS.iter().all(|&f| self.float(palette, region, f, 0).map_or(0, f32::to_bits) & 1 << 16 == 0).then(|| n(CLOTH_METALNESS, 0, 0.0)),
        })
    }

    fn wear_of(&self, palette: u32, region: u8) -> Wear {
        let n = |name, else_| self.number(palette, region, name, 0, else_);
        let worn = |name| {
            let [new, old] = [0, 1].map(|k| self.number(palette, region, name, k, 0.0));
            new + (old - new) * WORN
        };
        let level = n(SEAM_LEVEL, 0.5);
        Wear {
            seams: worn(SEAMS),
            contrast: n(SEAM_CONTRAST, 1.0),
            seam_level: if level <= 0.04045 { level / 12.92 } else { ((level + 0.055) / 1.055).powf(2.4) },
            mottle: worn(MOTTLE).powi(2),
            mottle_level: n(MOTTLE_LEVEL, 0.5),
            wash: worn(WASH),
            colour: self.argb(palette, region, WASHED).unwrap_or(0),
            yarns: std::array::from_fn(|k| self.yarn_colour(palette, region, (YARNS + k) as u8).unwrap_or(0)),
        }
    }

    fn yarn_colour(&self, palette: u32, region: u8, k: u8) -> Option<u32> {
        let (presets, own) = self.palettes.get(&palette)?;
        let preset = presets.get(region as usize).and_then(|p| self.presets.get(p));
        [Some(own), preset].into_iter().flatten()
            .find_map(|list| [region, ALL].into_iter().find_map(|v| list.iter().find(|c| c.name == YARN_COLOUR && (c.layer == k || c.layer == ALL) && c.variant == v)))
            .map(|c| c.argb)
            .filter(|c| c >> 24 != 0)
    }

    fn yarns_of(&self, palette: u32, region: u8, k: u8) -> Option<Yarns> {
        let colour = self.yarn_colour(palette, region, k)?;
        let amount = self.number(palette, region, YARN_AMOUNT, k, 1.0);
        if amount == 0.0 {
            return None;
        }
        let (uv, inverted) = self.yarn_uv(palette, region, k);
        Some(Yarns { mask: self.texture(palette, region, WEAVE_TEX, k)?, uv, inverted, colour, amount })
    }

    fn print_of(&self, palette: u32, region: u8) -> Option<Print> {
        if !self.printed.contains(&palette) {
            return None;
        }
        Some(Print {
            texture: self.texture(palette, region, PRINT_TEX, 0)?,
            uv: self.yarn_uv(palette, region, 0).0,
            amount: self.number(palette, region, YARN_AMOUNT, 0, 1.0),
        })
    }

    /// The fabric weave texture and shading parameters of region 0.
    pub fn fabric(&self, palette: u32) -> Option<Fabric> {
        self.fabric_of(palette, 0)
    }

    /// A region's fabric: the palette's own for the region, then for all
    /// regions, then the region's preset's.
    pub fn fabric_of(&self, palette: u32, region: u8) -> Option<Fabric> {
        let (presets, _) = self.palettes.get(&palette)?;
        let preset_id = presets.get(region as usize).copied();
        let pick_tex = |list: &[TexParam], v: u8| {
            list.iter()
                .find(|t| t.name == WEAVE_TEX && t.layer == 0 && t.variant == v && t.hash != 0)
                .map(|t| t.hash)
        };
        let own_t = self.palette_textures.get(&palette).map(Vec::as_slice).unwrap_or(&[]);
        let pre_t = preset_id.and_then(|p| self.preset_textures.get(&p)).map(Vec::as_slice).unwrap_or(&[]);
        let weave_tex = pick_tex(own_t, region)
            .or_else(|| pick_tex(own_t, ALL))
            .or_else(|| pick_tex(pre_t, region))
            .or_else(|| pick_tex(pre_t, ALL))?;
        let pick_at = |name: u32, layer: u8| {
            let find = |list: &[FloatParam], v: u8| {
                list.iter()
                    .find(|f| f.name == name && (f.layer == layer || f.layer == ALL) && f.variant == v)
                    .map(|f| f.value)
            };
            let own_f = self.palette_floats.get(&palette).map(Vec::as_slice).unwrap_or(&[]);
            let pre_f = preset_id.and_then(|p| self.preset_floats.get(&p)).map(Vec::as_slice).unwrap_or(&[]);
            find(own_f, region)
                .or_else(|| find(own_f, ALL))
                .or_else(|| find(pre_f, region))
                .or_else(|| find(pre_f, ALL))
        };
        let pick_f = |name: u32| pick_at(name, 0);
        // Layer 0's transform; a part it lacks leaves the UV as it is.
        let finite = |v: f32| v.is_finite().then_some(v);
        let flags = pick_f(FABRIC_UV_FLAGS).map_or(0, f32::to_bits);
        let scale = [0, 1].map(|l| pick_at(FABRIC_UV_SCALE, l).and_then(finite).unwrap_or(1.0));
        let offset = [0, 1].map(|l| pick_at(FABRIC_UV_OFFSET, l).and_then(finite).unwrap_or(0.0));
        let rotation = pick_f(FABRIC_UV_ROTATION).and_then(finite).unwrap_or(0.0);
        let uv = fabric_uv(flags, scale, offset, rotation);
        Some(Fabric { weave_tex, uv })
    }
}

/// A slot's tint ([`crate::characters::SlotTint`]) ready to draw: a mask
/// the outfit puts in place of the part's colour texture, and the palette
/// rows its layers take.
///
/// A tint palette is a texture named by its id, each row a colour from its
/// shade to its highlight. As the game's tinting ped shaders read them: the
/// mask's G picks the point along a row; R mixes the second layer's row over
/// the first's, then B the third's. Index 255 is no layer.
#[derive(Debug, Clone, PartialEq)]
pub struct SlotPaint {
    pub mask: u64,
    /// The outfit chose these colours; where no index is given, a part that
    /// has colours of its own keeps them.
    pub chosen: bool,
    /// Linear RGB, shade to highlight.
    rows: [Option<Vec<[f32; 3]>>; 3],
}

impl SlotPaint {
    /// A number for what it paints: the same for the same mask and colours.
    pub fn key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::hash::DefaultHasher::new();
        (self.mask, self.chosen).hash(&mut hasher);
        for row in &self.rows {
            row.as_ref().map(|row| row.iter().map(|rgb| rgb.map(f32::to_bits)).collect::<Vec<_>>()).hash(&mut hasher);
        }
        hasher.finish()
    }

    /// From the palette's picture (sRGB, RGBA, `width` texels a row). None
    /// when no layer has a row in it.
    pub fn new(mask: u64, rgba: &[u8], width: usize, indices: [u8; 3]) -> Option<Self> {
        let linear = |c: u8| {
            let c = f32::from(c) / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        let rows = indices.map(|i| {
            let start = width * 4 * usize::from(i);
            let row = rgba.get(start..start + width * 4).filter(|r| i != 255 && !r.is_empty())?;
            Some(row.chunks_exact(4).map(|t| [linear(t[0]), linear(t[1]), linear(t[2])]).collect())
        });
        rows.iter().any(Option::is_some).then(|| SlotPaint { mask, chosen: indices.iter().any(|&i| i != 0), rows })
    }

    /// A mask texel's colour, sRGB, with the mask's alpha.
    pub fn colour(&self, texel: [u8; 4]) -> [u8; 4] {
        let [r, g, b] = [0, 1, 2].map(|c| f32::from(texel[c]) / 255.0);
        let at = |row: &Vec<[f32; 3]>| {
            let x = (g * row.len() as f32 - 0.5).clamp(0.0, (row.len() - 1) as f32);
            let (low, part) = (x as usize, x.fract());
            let high = (low + 1).min(row.len() - 1);
            std::array::from_fn::<f32, 3, _>(|c| row[low][c] + (row[high][c] - row[low][c]) * part)
        };
        let mix = |a: [f32; 3], b: [f32; 3], t: f32| std::array::from_fn::<f32, 3, _>(|c| a[c] + (b[c] - a[c]) * t);
        let mut out = self.rows[0].as_ref().map_or([g; 3], at);
        if let Some(row) = &self.rows[1] {
            out = mix(out, at(row), r);
        }
        if let Some(row) = &self.rows[2] {
            out = mix(out, at(row), b);
        }
        let srgb = |c: f32| if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
        let [r, g, b] = out.map(|c| (srgb(c) * 255.0).round() as u8);
        [r, g, b, texel[3]]
    }
}

fn float_param(v: &Value) -> Option<FloatParam> {
    let value = match v.get(VALUE)? {
        Value::Float(x) => *x,
        Value::Int(i) => f32::from_bits(*i as u32),
        _ => return None,
    };
    Some(FloatParam { name: v.get(NAME)?.int()? as u32, value, layer: v.get(LAYER)?.int()? as u8, variant: v.get(VARIANT)?.int()? as u8 })
}

fn tex_param(v: &Value) -> Option<TexParam> {
    let hash = v.get(VALUE)?.int()?;
    Some(TexParam { name: v.get(NAME)?.int()? as u32, hash, layer: v.get(LAYER)?.int()? as u8, variant: v.get(VARIANT)?.int()? as u8 })
}

/// A packed colour with its red and blue exchanged.
fn argb_of(abgr: u32) -> u32 {
    abgr & 0xff00_ff00 | abgr << 16 & 0x00ff_0000 | abgr >> 16 & 0xff
}

fn colour(v: &Value) -> Option<Colour> {
    let abgr = match v.get(VALUE)? {
        Value::Float(x) => x.to_bits(),
        Value::Int(i) => *i as u32,
        _ => return None,
    };
    let argb = argb_of(abgr);
    Some(Colour { name: v.get(NAME)?.int()? as u32, argb, layer: v.get(LAYER)?.int()? as u8, variant: v.get(VARIANT)?.int()? as u8 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(name: u32, argb: u32, layer: u8, variant: u8) -> Colour {
        Colour { name, argb, layer, variant }
    }

    #[test]
    fn colours_hold_red_in_their_low_byte() {
        assert_eq!(argb_of(0x8011_2233), 0x8033_2211);
    }

    #[test]
    fn own_colours_win_over_the_preset() {
        let mut p = Palettes::default();
        p.presets.insert(7, vec![c(MAIN, 0xff00_00ff, 0, ALL)]);
        p.presets.insert(8, vec![c(MAIN, 0xff00_ff00, 0, ALL)]);
        p.palettes.insert(1, (vec![7, 8], vec![c(MAIN, 0xffff_0000, 0, 1), c(MAIN, 0x0012_3456, 0, 0)]));
        // Variant 1 has its own; variant 0's own is transparent, so its preset.
        assert_eq!(p.colour(1, 1, 0), Some([0xff, 0, 0]));
        assert_eq!(p.colour(1, 0, 0), Some([0, 0, 0xff]));
        assert_eq!(p.colour(1, 0, 1), None);
        assert_eq!(p.colour(2, 0, 0), None);
    }

    #[test]
    fn fabric_uv_flips_scales_offsets_then_turns_about_the_centre() {
        let at = |m: [[f32; 3]; 2], u: f32, v: f32| [m[0][0] * u + m[0][1] * v + m[0][2], m[1][0] * u + m[1][1] * v + m[1][2]];
        let near = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 1e-5 && (a[1] - b[1]).abs() < 1e-5;
        assert!(near(at(fabric_uv(0, [1., 1.], [0., 0.], 0.), 0.3, 0.7), [0.3, 0.7]));
        assert!(near(at(fabric_uv(0, [40., 20.], [0.5, 0.25], 0.), 0.1, 0.1), [4.5, 2.25]));
        // Flags: bit 0 flips V, bit 1 flips U.
        assert!(near(at(fabric_uv(1, [1., 1.], [0., 0.], 0.), 0.3, 0.7), [0.3, -0.7]));
        assert!(near(at(fabric_uv(2, [1., 1.], [0., 0.], 0.), 0.3, 0.7), [-0.3, 0.7]));
        // A quarter turn about (0.5, 0.5): (1, 0.5) goes to (0.5, 0).
        assert!(near(at(fabric_uv(0, [1., 1.], [0., 0.], std::f32::consts::FRAC_PI_2), 1.0, 0.5), [0.5, 0.0]));
    }

    #[test]
    fn regions_are_the_cloth_their_preset_is_made_of() {
        let f = |name, value, layer, variant| FloatParam { name, value, layer, variant };
        let t = |name, hash, layer| TexParam { name, hash, layer, variant: ALL };
        let mut p = Palettes::default();
        p.presets.insert(7, vec![c(MAIN, 0xff10_2030, 0, ALL), c(YARN_COLOUR, 0xff11_1111, 1, ALL), c(YARN_COLOUR, 0x0022_2222, 2, ALL)]);
        p.cloth_of.insert(7, 70);
        p.cloth_floats.insert(70, vec![f(THREAD_SCALE, 100.0, ALL, ALL), f(THREAD_ROUGHNESS, 0.5, ALL, ALL)]);
        p.cloth_textures.insert(70, vec![t(THREAD_TEX, 700, ALL), t(THREAD_NORMAL, 701, ALL)]);
        p.preset_floats.insert(7, vec![f(THREAD_SCALE, 150.0, ALL, ALL), f(YARN_AMOUNT, 0.25, 1, ALL), f(FABRIC_UV_SCALE, 9.0, 2, ALL)]);
        p.preset_textures.insert(7, vec![t(WEAVE_TEX, 1, 0), t(WEAVE_TEX, 2, 1), t(WEAVE_TEX, 3, 2)]);
        p.palettes.insert(1, (vec![7, 7], vec![c(MAIN, 0xff00_00ff, 0, 1)]));
        p.palette_floats.insert(1, vec![f(THREAD_RELIEF, 2.0, ALL, 1)]);
        let r = p.regions(1).unwrap();
        assert_eq!((r[0].colour, r[1].colour, r[2].colour), (0xff10_2030, 0xff00_00ff, 0));
        // The preset's scale wins over its cloth's, whose other numbers stay.
        let threads = r[0].threads.unwrap();
        assert_eq!((threads.texture, threads.normal, threads.uv[0][0], threads.roughness, threads.relief), (700, 701, 150.0, 0.5, 1.0));
        assert_eq!(r[1].threads.unwrap().relief, 2.0);
        assert!(r[2].threads.is_none());
        // Layer 0 has no colour and layer 2's does not show.
        let yarns = r[0].yarns;
        assert_eq!(yarns.map(|y| y.is_some()), [false, true, false, false]);
        assert_eq!(yarns[1].map(|y| (y.mask, y.colour, y.amount, y.uv[0][0], y.uv[1][1])), Some((2, 0xff11_1111, 0.25, 9.0, 1.0)));
        // A print takes the place of the yarns where the palette is printed.
        p.palette_textures.insert(1, vec![t(PRINT_TEX, 5, ALL)]);
        assert!(p.regions(1).unwrap()[0].print.is_none());
        p.printed.insert(1);
        let r = p.regions(1).unwrap();
        assert_eq!((r[0].print.map(|p| p.texture), r[0].yarns), (Some(5), [None; YARNS]));
        assert!(p.regions(2).is_none());
    }

    #[test]
    fn tones_go_from_a_tenth_to_a_pale_shade() {
        let near = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-6);
        let [dark, plain, light] = tones([0.5, 0.25, 0.0]);
        assert!(near(dark, [0.05, 0.025, 0.0]) && near(plain, [0.5, 0.25, 0.0]));
        // 0.55 · 0.5 + 0.45 as bright, 0.55 as saturated.
        assert!(near(light, [0.725, 0.725 * 0.725, 0.725 * 0.45]));
        assert!(near(tones([0.0; 3])[2], [0.45; 3]));
    }

    #[test]
    fn slot_paint_mixes_its_layers_through_the_mask() {
        // Two texels a row: black to white, plain red, plain blue.
        let palette = [0, 0, 0, 255, 255, 255, 255, 255, 255, 0, 0, 255, 255, 0, 0, 255, 0, 0, 255, 255, 0, 0, 255, 255];
        let p = SlotPaint::new(7, &palette, 2, [0, 1, 2]).unwrap();
        assert!(p.chosen);
        assert_eq!(p.colour([0, 0, 0, 9]), [0, 0, 0, 9]);
        assert_eq!(p.colour([0, 255, 0, 255]), [255, 255, 255, 255]);
        assert_eq!(p.colour([255, 255, 0, 255]), [255, 0, 0, 255]);
        assert_eq!(p.colour([255, 255, 255, 255]), [0, 0, 255, 255]);
        // 255 is no layer, and no row past the palette's end.
        let p = SlotPaint::new(7, &palette, 2, [1, 255, 9]).unwrap();
        assert_eq!(p.colour([255, 0, 255, 255]), [255, 0, 0, 255]);
        assert!(SlotPaint::new(7, &palette, 2, [255; 3]).is_none());
        assert!(!SlotPaint::new(7, &palette, 2, [0; 3]).unwrap().chosen);
    }

    #[test]
    fn skin_catalog_resolves_closest_readable_donor_within_same_catalog() {
        let mut sc = SkinCatalogs::default();
        sc.add_catalog(vec![
            (0x1111, [155, 121, 98]),
            (0x2222, [190, 150, 130]),
            (0x3333, [155, 121, 98]),
        ]);
        sc.add_catalog(vec![
            (0x4444, [155, 121, 98]),
        ]);
        // Only 0x2222 and 0x3333 are readable in TTDB; 0x3333 is an exact match in catalog 0.
        let m = sc.resolve(0x1111, |h| h == 0x2222 || h == 0x3333, |_| (0.0, 0.0)).unwrap();
        assert_eq!(m.donor_hash, 0x3333);
        assert_eq!(m.distance_sq, 0);
        // When only 0x2222 is readable, it picks 0x2222 from catalog 0 (never crosses to catalog 1).
        let m2 = sc.resolve(0x1111, |h| h == 0x2222 || h == 0x4444, |_| (0.0, 0.0)).unwrap();
        assert_eq!(m2.donor_hash, 0x2222);
        assert!(m2.distance_sq > 0);
    }

    #[test]
    fn a_skin_donor_is_laid_out_alike_and_has_the_fewest_marks() {
        let mut sc = SkinCatalogs::default();
        sc.add_catalog(vec![(1, [100; 3]), (2, [100; 3]), (3, [102; 3]), (4, [104; 3]), (5, [200; 3])]);
        // 2 is another layout, 3 freckled, 4 plain, and 5 another skin.
        let judge = |h| [(9.0, 0.0), (1.0, 0.5), (1.2, 0.1), (0.0, 0.0)][h as usize - 2];
        assert_eq!(sc.resolve(1, |h| h != 1, judge).unwrap().donor_hash, 4);
    }
}
