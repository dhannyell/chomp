//! Clothing colours. Ped garments carry no colour texture: their hue comes
//! from palettes, which an outfit's slots name (see
//! [`crate::characters::Worn::palette`]). A garment's ID map splits it into
//! up to eight regions; a palette lists, per region, a preset, and its own
//! colours; a preset holds more colours and its fabric textures. A colour
//! parameter is a name, an ARGB value, a stop (`layer` in the data) and the
//! region it applies to (all when 0xff).
//!
//! The game's garment shader (`ped_standard_muv`) colours a texel from its
//! region's three main colours: the G channel of the region's fabric
//! texture picks a point on the c0, c1, c2 gradient, and c1's alpha mixes
//! that colour over the fabric's grey ([`Palettes::regions`]).

use crate::pso::{Document, Value};
use std::collections::HashMap;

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
/// Fabric base roughness per layer.
const FABRIC_ROUGHNESS: u32 = 0x2830_b00c;
const ALL: u8 = 0xff;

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

    /// Finds the closest-colour readable texture in the same body-part catalog as `hash`.
    pub fn resolve<F>(&self, hash: u64, mut is_readable: F) -> Option<SkinMatch>
    where
        F: FnMut(u64) -> bool,
    {
        let &(cat_idx, target_rgb) = self.by_hash.get(&hash)?;
        let mut best: Option<SkinMatch> = None;
        for &(cand_hash, cand_rgb) in &self.catalogs[cat_idx] {
            if !is_readable(cand_hash) {
                continue;
            }
            let dr = i32::from(target_rgb[0]) - i32::from(cand_rgb[0]);
            let dg = i32::from(target_rgb[1]) - i32::from(cand_rgb[1]);
            let db = i32::from(target_rgb[2]) - i32::from(cand_rgb[2]);
            let dist_sq = (dr * dr + dg * dg + db * db) as u32;
            if best.is_none_or(|b| dist_sq < b.distance_sq) {
                best = Some(SkinMatch { donor_hash: cand_hash, donor_rgb: cand_rgb, target_rgb, distance_sq: dist_sq });
                if dist_sq == 0 {
                    break;
                }
            }
        }
        best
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

/// One region of a garment: its three main colours, ARGB (0 where it has
/// none), and its fabric.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Region {
    pub stops: [u32; 3],
    pub fabric: Option<Fabric>,
}

/// Fabric weave texture and shading parameters resolved from a garment's palette/preset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fabric {
    pub weave_tex: u64,
    /// The texture's UV from the garment's: `u' = uv[0] · (u, v, 1)`,
    /// `v' = uv[1] · (u, v, 1)`.
    pub uv: [[f32; 3]; 2],
    pub roughness: f32,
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
                    }
                    None => {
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

    /// A palette's regions, in ID map order: each one's three main colours
    /// (ARGB, 0 where it has none) and fabric. None when no region has a
    /// colour.
    pub fn regions(&self, palette: u32) -> Option<[Region; REGIONS]> {
        let regions: [Region; REGIONS] = std::array::from_fn(|r| Region {
            stops: std::array::from_fn(|stop| self.argb(palette, r as u8, stop as u8).unwrap_or(0)),
            fabric: self.fabric_of(palette, r as u8),
        });
        regions.iter().any(|r| r.stops.iter().any(|&c| c != 0)).then_some(regions)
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
        let roughness = pick_f(FABRIC_ROUGHNESS).filter(|v| v.is_finite() && *v > 0.0).unwrap_or(0.88).clamp(0.72, 0.98);
        Some(Fabric { weave_tex, uv, roughness })
    }
}

// The character settings' tint palettes: entries of an id and a colour list.
const TINT_ID: u32 = 0x6677_1820;
const TINT_COLOURS: u32 = 0x0867_6a67;

/// The tint palettes a character's outfit slots name
/// ([`crate::characters::SlotTint`]): each a list of up to 256 ARGB
/// colours, which a slot indexes once per layer. A palette with no
/// colours tints nothing.
#[derive(Debug, Default)]
pub struct TintPalettes {
    palettes: HashMap<u32, Vec<u32>>,
}

impl TintPalettes {
    /// Reads a decoded PSO, when it holds tint palettes (its layout has a
    /// structure of an id and a colour list).
    pub fn parse(data: &[u8]) -> Option<Self> {
        let doc = Document::parse(data)?;
        let types: Vec<u32> = doc
            .structures
            .iter()
            .filter(|(_, s)| s.fields.iter().any(|f| f.name == TINT_ID) && s.fields.iter().any(|f| f.name == TINT_COLOURS))
            .map(|(&t, _)| t)
            .collect();
        if types.is_empty() {
            return None;
        }
        let mut out = TintPalettes::default();
        fn walk(v: &Value, types: &[u32], out: &mut HashMap<u32, Vec<u32>>) {
            match v {
                Value::Struct(t, fields) => {
                    if types.contains(t) {
                        if let Some(id) = v.get(TINT_ID).and_then(Value::int) {
                            let colours = v.get(TINT_COLOURS).map(Value::list).unwrap_or_default().iter().filter_map(|c| match c {
                                Value::Float(x) => Some(x.to_bits()),
                                Value::Int(i) => Some(*i as u32),
                                _ => None,
                            });
                            out.insert(id as u32, colours.collect());
                        }
                    }
                    fields.iter().for_each(|(_, x)| walk(x, types, out));
                }
                Value::List(l) => l.iter().for_each(|x| walk(x, types, out)),
                Value::Map(m) => m.iter().for_each(|(_, x)| walk(x, types, out)),
                _ => {}
            }
        }
        walk(&doc.root()?, &types, &mut out.palettes);
        (!out.palettes.is_empty()).then_some(out)
    }

    pub fn len(&self) -> usize {
        self.palettes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.palettes.is_empty()
    }

    /// A palette's colours (ARGB), in index order.
    pub fn colours(&self, palette: u32) -> Option<&[u32]> {
        self.palettes.get(&palette).map(Vec::as_slice)
    }

    /// The colour at `index` of a palette, RGB; none past its end or where
    /// the entry is transparent.
    pub fn colour(&self, palette: u32, index: u8) -> Option<[u8; 3]> {
        let argb = *self.palettes.get(&palette)?.get(index as usize)?;
        (argb >> 24 != 0).then(|| [(argb >> 16) as u8, (argb >> 8) as u8, argb as u8])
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

fn colour(v: &Value) -> Option<Colour> {
    let argb = match v.get(VALUE)? {
        Value::Float(x) => x.to_bits(),
        Value::Int(i) => *i as u32,
        _ => return None,
    };
    Some(Colour { name: v.get(NAME)?.int()? as u32, argb, layer: v.get(LAYER)?.int()? as u8, variant: v.get(VARIANT)?.int()? as u8 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(name: u32, argb: u32, layer: u8, variant: u8) -> Colour {
        Colour { name, argb, layer, variant }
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
    fn regions_read_each_regions_preset_and_own_stops() {
        let mut p = Palettes::default();
        p.presets.insert(7, vec![c(MAIN, 0xff10_2030, 0, ALL), c(MAIN, 0x8040_5060, 1, ALL), c(MAIN, 0xff70_8090, 2, ALL)]);
        p.presets.insert(8, vec![c(MAIN, 0xffaa_bbcc, 1, ALL)]);
        p.palettes.insert(1, (vec![7, 8, 7], vec![c(MAIN, 0xff00_00ff, 2, 2)]));
        let r = p.regions(1).unwrap();
        assert_eq!(r[0].stops, [0xff10_2030, 0x8040_5060, 0xff70_8090]);
        assert_eq!(r[1].stops, [0, 0xffaa_bbcc, 0]);
        // Region 2's own stop wins over its preset's.
        assert_eq!(r[2].stops, [0xff10_2030, 0x8040_5060, 0xff00_00ff]);
        // No preset: no colour.
        assert_eq!(r[3].stops, [0, 0, 0]);
        assert!(p.regions(2).is_none());
    }

    #[test]
    fn tint_index_reads_its_palette_entry() {
        let mut t = TintPalettes::default();
        t.palettes.insert(5, vec![0xff1f_1f1f, 0x00ff_0000, 0xffda_b7be]);
        t.palettes.insert(6, Vec::new());
        assert_eq!(t.colour(5, 0), Some([0x1f, 0x1f, 0x1f]));
        assert_eq!(t.colour(5, 1), None);
        assert_eq!(t.colour(5, 2), Some([0xda, 0xb7, 0xbe]));
        assert_eq!(t.colour(5, 3), None);
        assert_eq!(t.colour(6, 0), None);
        assert_eq!(t.colour(7, 0), None);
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
        let m = sc.resolve(0x1111, |h| h == 0x2222 || h == 0x3333).unwrap();
        assert_eq!(m.donor_hash, 0x3333);
        assert_eq!(m.distance_sq, 0);
        // When only 0x2222 is readable, it picks 0x2222 from catalog 0 (never crosses to catalog 1).
        let m2 = sc.resolve(0x1111, |h| h == 0x2222 || h == 0x4444).unwrap();
        assert_eq!(m2.donor_hash, 0x2222);
        assert!(m2.distance_sq > 0);
    }
}
