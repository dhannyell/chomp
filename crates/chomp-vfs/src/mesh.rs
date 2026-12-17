//! Drawables (RAGE `rmcDrawable`, resource type 2) and fragments (type 3):
//! their high detail models' geometries as one triangle list.
//!
//! The decoded resource is the virtual part (structures, pointers
//! 0x5xxxxxxx) followed by the physical part (vertex and index data,
//! 0x6xxxxxxx), which starts at the entry's size rounded down to 16.
//!
//! Fragment: 0x18 u64 its drawable.
//! Drawable: 0x10 u64 shader group, 0x50 u64 the high detail models,
//! {u64 list, u16 count}.
//! Shader group: 0x10 {u64 list of shaders, u16 count}.
//! Shader: 0x10 u64 its texture slots (u64 each, null when unused), 0x20
//! u64 its parameter table, whose byte 1 is the number of texture slots.
//! A slot points at a texture reference, whose 0x30 u64 points at {u64 ?,
//! u64 the texture's hash}: textures live in the texture database
//! ([`crate::ttdb`]), not in the drawable.
//! Model: 0x08 {u64 list of geometries, u16 count}, 0x18 u64 bounds,
//! 0x20 u64 the geometries' shader numbers (u16 each).
//! Geometry: 0x08 u64 vertex buffer, 0x40 u64 {u64 index buffer, u16
//! meshlets, u16 triangles, ...}.
//!
//! Vertex buffer: 0x18 u64 its data (physical). The data starts with 24
//! u32 stream slots, `offset << 7 | format` (offsets are multiples of 4, so
//! a format can take 9 bits), and the streams follow, one value per vertex
//! each:
//! - slot 0: positions. Format 0x63: f32 × 3. Format 0x42: 64 bits each,
//!   after a 32-byte header {f32 min[3], u32 axis order, f32 scale[3], f32}:
//!   the header's axes 0 and 1 take 24 bits, axis 2 takes 16, stored as two
//!   u32s {a1 & 0xff | a0 << 8} and {a1 >> 8 | a2 << 16}; a coordinate is
//!   `value * scale + min`, and the axis order says which header axis is
//!   x, y and z.
//! - slot 2: normals. Format 0x27: 10:10:10 unorm. Format 0x21 (most
//!   geometries): octahedral, in one of two precisions a vertex's bit 31
//!   picks ([`oct_decode`]).
//! - slots 3 and 4: texture coordinates, format 0x42 (f32 × 2) or 0x28
//!   (u16 × 2, taken as unorm).
//!
//! Index buffer: 0x18 u64 its data (physical): meshlets. {u32 count in the
//! low 16 bits, flags above; u32 triangles; u32 meshlet vertices}, then
//! 16 bytes per meshlet {u32 vertices - 1 (7 bits) | (triangles - 1) << 7
//! (7 bits) | ?; u16 first vertex; u16 first triangle; u32 ?; u32 ?}, then
//! every meshlet's triangles (u32: three 7-bit numbers into the meshlet's
//! vertices), then the meshlets' vertices (u16, into the vertex buffer).
//! Triangles wind counter-clockwise seen from outside.

/// The vertex slots that hold texture coordinates.
pub const UV_SLOTS: [usize; 4] = [3, 4, 14, 15];

/// The vehicle shaders' material palette: 128 × 256, shared by every
/// vehicle, one material's colour ramp per row (row 0 a debug pattern,
/// rows 1 to 32 black: the vehicle's own paints, filled per instance). It
/// is never a surface's texture: a vertex wears what its vehicle's look
/// gives the part number in the alpha of its colour (slot 1)
/// ([`Mesh::vehicle_slots`], [`crate::vehicle_looks`]). Its presence marks
/// the vehicle shaders.
pub const VEHICLE_PALETTE: u32 = 0x19df_25d7;

/// The glass shaders' palette, four rows: a vertex's glass is a column and a
/// blend of two rows ([`Mesh::glass_at`]), the first pair of rows giving how
/// much it scatters, the second how much it absorbs ([`Glass`]).
pub const GLASS_PALETTE: u32 = 0x2f46_46cf;

/// `standard_vehicle_glass`, its windscreen and its cracked glass.
const WINDOW_SHADERS: [u32; 3] = [0xfa9c_c069, 0x886e_660c, 0x4917_c9a9];

/// The ped garment shader's ID map: its R channel numbers the texel's
/// region, `min(7, 63 · R)` ([`crate::palettes::Region`]).
pub const GARMENT_ID_MAP: u32 = 0x8adb_8480;
/// A garment's own detail: R wash, G seams, B mottle.
pub const GARMENT_DETAIL: u32 = 0xc6f4_6e79;

/// Texture parameters whose sRGB textures are not a surface's base colour
/// (`VEHICLE_PALETTE` and `0xcc155f4b` livery/damage overlay on vehicle shaders).
pub const NOT_COLOUR: [u32; 2] = [VEHICLE_PALETTE, 0xcc15_5f4b];

const VIRTUAL: u64 = 0x5000_0000;
const PHYSICAL: u64 = 0x6000_0000;

#[derive(Default, Debug)]
pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    /// One per position: the given ones, or smooth ones from the faces
    /// when their format is not known.
    pub normals: Vec<[f32; 3]>,
    /// One per position, (0, 0) when the geometry has none.
    pub uvs: Vec<[f32; 2]>,
    pub world_tints: Vec<[u8; 4]>,
    pub terrain_weights: Vec<[u8; 4]>,
    /// Every texture coordinate set, by [`UV_SLOTS`], one per position
    /// ((0, 0) where a geometry lacks the set). The tangents follow the
    /// third (slot 14), the normal maps' set.
    pub uv_sets: [Vec<[f32; 2]>; 4],
    /// Three per triangle, into `positions`.
    pub indices: Vec<u32>,
    /// One per geometry, in order.
    pub parts: Vec<Part>,
    /// The drawable's shaders, by [`Part::shader`].
    pub materials: Vec<Material>,
    /// Skinning, one per position (all zero for a geometry without it): up
    /// to 8 bone numbers, into the geometry's own range of
    /// [`Part::bones`], and their weights, which add up to 255.
    pub joints: Vec<[u8; 8]>,
    pub weights: Vec<[u8; 8]>,
    /// Encoded head deformation index (slot 8, word 2, high 16 bits).
    pub morph_indices: Vec<u16>,
    /// The regions of each position (slot 13, format 0x26, its first two
    /// bytes; 0 when the geometry has none): the body region other clothes
    /// hide it by, and the one of itself it is left without by
    /// ([`crate::characters`]). A triangle's corners share them.
    pub regions: Vec<[u8; 2]>,
    /// One per position, up to the last geometry drawn with the vehicle
    /// shaders (empty when none is): the number of the vehicle part it is of
    /// (slot 1's alpha, see [`crate::vehicle_looks`]), or
    /// [`NO_VEHICLE_SLOT`].
    pub vehicle_slots: Vec<u16>,
    /// Per vertex of vehicle paint and windows, the number of the area signs
    /// are placed on (slot 12's alpha, slot 1's red, see [`crate::vehicle_looks::Sign`]).
    pub sign_areas: Vec<u16>,
    /// One per position, up to the last geometry of glass (empty when none
    /// is): where its glass is in the palette ([`GLASS_PALETTE`]), across
    /// and down (slot 12's R and G), then its number in the vehicle (slot
    /// 13's A for a window, slot 1's B for a lamp).
    pub glass_at: Vec<[u8; 3]>,
    /// The tints a look gives the glass, by number.
    pub glass_tints: crate::vehicle_looks::GlassTints,
}

/// What light loses in a material's glass. The shader passes on
/// `exp(-(scattering + absorption) * thickness)` of it, each factor times
/// the palette's colour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glass {
    pub palette: u64,
    /// Per metre, where the palette is white.
    pub scattering: [f32; 3],
    pub absorption: [f32; 3],
    /// Metres.
    pub thickness: f32,
}

impl Glass {
    /// The share of light that passes the glass, and the share it scatters,
    /// for a vertex's place in `palette` (RGBA, four rows). A `tint` stands
    /// for what the palette absorbs, and scatters nothing.
    pub fn light(&self, palette: &[u8], at: [u8; 3], tint: Option<[u8; 3]>) -> ([f32; 3], [f32; 3]) {
        let width = palette.len() / 16;
        if width == 0 {
            return ([1.0; 3], [0.0; 3]);
        }
        let along = |x: f32| {
            let x = (x - 0.5).clamp(0.0, (width - 1) as f32);
            (x as usize, (x as usize + 1).min(width - 1), x.fract())
        };
        let (left, right, across) = along(f32::from(at[0]) / 255.0 * width as f32);
        let down = f32::from(at[1]) / 255.0;
        let colour = |row: usize, c: usize| {
            let texel = |x: usize, y: usize| f32::from(palette[4 * (y * width + x) + c]) / 255.0;
            let blend = |y: usize| texel(left, y) * (1.0 - across) + texel(right, y) * across;
            blend(row) * (1.0 - down) + blend(row + 1) * down
        };
        let lost: [[f32; 2]; 3] = std::array::from_fn(|c| match tint {
            Some(tint) => [0.0, f32::from(tint[c]) / 255.0 * self.absorption[c]],
            None => [colour(0, c) * self.scattering[c], colour(2, c) * self.absorption[c]],
        });
        let passed = lost.map(|[s, a]| (-(s + a) * self.thickness).exp());
        let scattered = std::array::from_fn(|c| {
            let [s, a] = lost[c];
            if s + a > 0.0 { s / (s + a) * (1.0 - passed[c]) } else { 0.0 }
        });
        (passed, scattered)
    }
}

/// A vertex of no vehicle part.
pub const NO_VEHICLE_SLOT: u16 = u16::MAX;

#[derive(Debug, Clone, Default)]
pub struct Material {
    /// The textures' hashes, one per slot, 0 for an unused slot.
    pub textures: Vec<u64>,
    pub base_color_slots: Vec<usize>,
    /// The outfit's tint, where it colours the part through a mask.
    pub slot_paint: Option<std::sync::Arc<crate::palettes::SlotPaint>>,
    /// Resolved colour layers from the selected character outfit.
    pub decoration_atlases: Vec<crate::characters::DecorationLayer>,
    /// The triangles the decorations land on, each corner's colour-texture
    /// UV (set 0) then its decoration UV (set 1): the decoration atlases lay
    /// the body out on the second set, not on the colour texture's.
    pub decoration_uvs: Vec<[[f32; 2]; 6]>,
    pub render_bucket: u8,
    /// Draw both sides of generated strand ribbons in exported models.
    pub double_sided: bool,
    /// Not seen where its colour picture's alpha is low, in exported models.
    pub cutout: bool,
    /// Its indices are line segments (two each), not triangles: a groom's
    /// guide strands as they are stored.
    pub lines: bool,
    pub shader_hash: u32,
    pub texture_parameters: Vec<u32>,
    pub(crate) map_palette: Vec<[u8; 4]>,
    /// A colour for it when it has no colour texture (sRGB): a garment's
    /// palette hue, set by whoever assembles it.
    pub tint: Option<[u8; 3]>,
    /// What it wears, on a vehicle dressed in one of its looks
    /// ([`Mesh::wear`]).
    pub surface: Option<crate::vehicle_looks::Surface>,
    /// A sign laid over a vehicle's parts ([`Mesh::wear`]); `clear` where
    /// that is glass.
    pub sign: Option<std::sync::Arc<crate::vehicle_looks::Sign>>,
    /// Glass whose vertices' colour ([`Mesh::world_tints`]) is the light it
    /// passes, and its alpha what it does not scatter ([`Glass::light`]).
    pub clear: bool,
    /// The shader's numeric parameters: name hash and the raw 32-bit words
    /// of its value, from the constant buffer the drawable carries.
    pub constants: Vec<(u32, Vec<u32>)>,
}

/// How a material layers the game's shared detail atlas over its surface,
/// and how its mask texture (`speculartex2`) gates the vertex colour. The
/// parameter names are hashes the standard shader family shares.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Detail {
    /// Scale of the bump map's slope.
    pub bumpiness: f32,
    /// Detail normal strength and UV tiling; tiling (24, 24) turns detail off.
    pub normal_scale: f32,
    pub tiling: [f32; 2],
    /// Intensity and atlas level; negative takes them from the mask (R, G).
    pub intensity: f32,
    pub index: f32,
    /// UV rotation, degrees.
    pub rotation: f32,
    /// How the detail's blue channel brightens or darkens the albedo, and
    /// roughens (below 0.5) or smooths (above) the surface.
    pub albedo: f32,
    pub roughness: [f32; 2],
    /// The mask's alpha weight over the vertex colour, and how sharply it
    /// cuts toward `color`.
    pub vertex_mask: f32,
    pub vertex_contrast: f32,
    /// Linear-space target colour of that cut (the parameter is sRGB).
    pub color: [f32; 3],
    /// Atlas level for each of 16 mask levels: three 2-bit planes.
    pub levels: [u32; 3],
}

/// An emissive layer (`standard_emissive_layer` and variants): `emissivetex`
/// (`0x8e0d63ee`) tinted by `0x7ab0fd74` and scaled by `0x5eebed48` (nits).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Emissive {
    pub texture: u64,
    /// Linear RGB tint (defaults to `[1.0, 1.0, 1.0]`).
    pub color: [f32; 3],
    /// Native luminance in nits/cd/m² (e.g. 5000–15000 for neon signs).
    pub intensity: f32,
}

/// A dirt layer (`standard_dirt`): a colour texture on the second UV set,
/// blended in by its alpha and the material's dirt level.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dirt {
    pub texture: u64,
    pub level: f32,
    /// With `threshold`, the mask becomes (alpha - 1 + level) × contrast;
    /// otherwise alpha × level.
    pub contrast: f32,
    pub threshold: bool,
    pub uv_scale: [f32; 2],
    pub uv_offset: [f32; 2],
    /// Added roughness and removed metalness at full dirt.
    pub roughness: f32,
    pub metalness: f32,
    /// Overlay the dirt on a desaturated base rather than replace it.
    pub overlay: bool,
    pub blend: f32,
}

fn srgb_to_linear(c: f32) -> f32 {
    if c > 0.04045 { ((c + 0.055) / 1.055).powf(2.4) } else { c / 12.92 }
}

impl Material {
    /// The printed layer uses UV1. UV0 tiles the billboard backing.
    pub fn billboard_art(&self, asset_name: &str) -> Option<(u64, usize)> {
        if self.shader_hash != 0x5129_37b5 || !asset_name.contains("_bbd_") {
            return None;
        }
        let slot = self.texture_parameters.iter().position(|&name| name == 0x0df4_7048)?;
        let hash = *self.textures.get(slot)?;
        (hash != 0).then_some((hash, 1))
    }

    pub fn sign_glyph_atlas(&self) -> Option<(u64, usize)> {
        if self.render_bucket & 4 == 0 {
            return None;
        }
        // Detect SDF / sign glyph atlases by sampler parameter signature rather than shader hash.
        for (parameter, uv_set) in [(0xcdab_98a0, 2), (0x0dbc_5a4e, 0)] {
            if let Some(slot) = self.texture_parameters.iter().position(|&name| name == parameter)
                && let Some(&hash) = self.textures.get(slot)
                && hash != 0
            {
                return Some((hash, uv_set));
            }
        }
        None
    }

    /// Overhead cable / wire ribbon shader that expands zero-width vertex pairs in the vertex shader.
    pub fn is_cable(&self) -> bool {
        self.shader_hash == 0x0160_5013 || self.texture_parameters.contains(&0xa539_2933)
    }

    /// Distance-only instanced prop/grass batch LOD/SLOD or imposter shader.
    /// These are generated by the game alongside the HD props at the same
    /// coordinates and are only meant to draw beyond the HD prop's LOD range
    /// (or with a dedicated billboard/imposter vertex shader).
    pub fn is_batch_lod_or_imposter(&self) -> bool {
        matches!(
            self.shader_hash,
            0x6e52_34a1 // grass_imposter_slod
                | 0x6585_e65d // prop_batch_slod
                | 0xf3d0_a43a // prop_batch_slod_regiontint
                | 0xedbf_e4dd // prop_batch_slod_regiontint_cpv
                | 0x3203_6843 // prop_batch_lod
        )
    }

    /// Glass / translucent surface (`render_bucket & 2 != 0`, excluding overlays/decals/cables).
    pub fn is_translucent(&self) -> bool {
        !self.is_cable() && self.render_bucket & (4 | 8) == 0 && self.render_bucket & 2 != 0
    }

    /// A garment's own detail texture ([`GARMENT_DETAIL`]), when it has one.
    pub fn garment_detail(&self) -> Option<u64> {
        let slot = self.texture_parameters.iter().position(|&p| p == GARMENT_DETAIL)?;
        self.textures.get(slot).copied().filter(|&hash| hash != 0)
    }

    /// A garment's region ID map ([`GARMENT_ID_MAP`]), when it has one.
    pub fn garment_id_map(&self) -> Option<u64> {
        self.texture_parameters.iter().zip(&self.textures).find(|(p, h)| **p == GARMENT_ID_MAP && **h != 0).map(|(_, h)| *h)
    }

    /// Normal map texture hash from standard and multi-layer RAGE9 bump/normal sampler parameters.
    pub fn normal_map(&self) -> Option<u64> {
        self.normal_map_candidates().next()
    }

    /// Bound normal textures in material priority order.
    pub fn normal_map_candidates(&self) -> impl Iterator<Item = u64> + '_ {
        self.texture_parameters
            .iter()
            .zip(&self.textures)
            .filter_map(|(&parameter, &hash)| {
                (hash != 0 && matches!(parameter, 0x1e77_bf4c | 0xd7c3_8241 | 0x84c6_9350))
                    .then_some(hash)
            })
    }

    /// Drawn by a plain surface shader for characters, whose PBR map tells
    /// metal from the rest. Cloth shaders keep other things in theirs.
    pub fn is_plain_ped(&self) -> bool {
        matches!(
            self.shader_hash,
            0x7574_b09b // ped_standard
                | 0x1f74_7353 // ped_standard_alpha
                | 0x9c0a_0d55 // ped_standard_alpha_secmo
                | 0xa9df_b1e7 // ped_standard_cutout
                | 0x8115_3bcc // ped_standard_cutout_secmo
                | 0x84af_5c61 // ped_standard_secmo
        )
    }

    /// A numeric parameter's words.
    pub fn constant(&self, name: u32) -> Option<&[u32]> {
        self.constants.iter().find(|(n, _)| *n == name).map(|(_, v)| v.as_slice())
    }

    fn float(&self, name: u32, i: usize) -> Option<f32> {
        self.constant(name)?.get(i).map(|&w| f32::from_bits(w))
    }

    /// The mask that drives detail intensity (R), atlas level (G) and the
    /// vertex colour's weight (A).
    pub fn detail_mask(&self) -> Option<u64> {
        let slot = self.texture_parameters.iter().position(|&p| p == 0x739e_3d0d)?;
        self.textures.get(slot).copied().filter(|&h| h != 0)
    }

    /// The texture a vehicle shader takes its shade from: its G is where
    /// along a palette row's gradient the colour lies, its alpha the
    /// coverage of the cutout and glass shaders.
    pub fn vehicle_shade(&self) -> Option<u64> {
        let slot = self.texture_parameters.iter().position(|&p| p == 0x3463_94ea)?;
        self.textures.get(slot).copied().filter(|&h| h != 0)
    }

    /// The palette a vehicle shader reads ([`VEHICLE_PALETTE`]).
    pub fn vehicle_palette(&self) -> Option<u64> {
        let slot = self.texture_parameters.iter().position(|&p| p == VEHICLE_PALETTE)?;
        self.textures.get(slot).copied().filter(|&h| h != 0)
    }

    /// True for vehicle body/paint shaders that read their colour from `vehicle_slots`.
    pub fn is_vehicle_paint(&self) -> bool {
        self.texture_parameters.contains(&VEHICLE_PALETTE)
    }

    /// The glass of a shader that has one.
    pub fn glass(&self) -> Option<Glass> {
        let slot = self.texture_parameters.iter().position(|&p| p == GLASS_PALETTE)?;
        let palette = self.textures.get(slot).copied().filter(|&h| h != 0)?;
        let rgb = |name| {
            let c = self.constant(name)?;
            Some([*c.first()?, *c.get(1)?, *c.get(2)?].map(f32::from_bits))
        };
        let glass = Glass { palette, scattering: rgb(0x2054_b735)?, absorption: rgb(0x1c25_0a16)?, thickness: self.float(0x0f2e_7960, 0)? };
        let valid = |v: &f32| v.is_finite() && *v >= 0.0;
        (glass.scattering.iter().chain(&glass.absorption).all(valid) && valid(&glass.thickness)).then_some(glass)
    }

    /// True for a vehicle's helper geometry, never seen itself: the
    /// windscreen's rain mask (`0xbd71bdbf`), which is invisible on dry
    /// glass, and what keeps the water out of a boat
    /// (`vehicle_water_stencil`), which only marks pixels.
    pub fn is_unseen(&self) -> bool {
        matches!(self.shader_hash, 0xbd71_bdbf | 0xfc34_f08b)
    }

    /// The emissive layer (`emissivetex` `0x8e0d63ee`), for self-illuminated signs,
    /// screens, and glowing lamps.
    pub fn emissive(&self) -> Option<Emissive> {
        let slot = self.texture_parameters.iter().position(|&p| p == 0x8e0d_63ee)?;
        let texture = self.textures.get(slot).copied().filter(|&h| h != 0)?;
        let intensity = self.float(0x5eeb_ed48, 0).unwrap_or(5000.0);
        if !intensity.is_finite() || intensity <= 0.0 {
            return None;
        }
        let color = if let Some(c) = self.constant(0x7ab0_fd74)
            && c.len() >= 3
        {
            [
                f32::from_bits(c[0]).clamp(0.0, 4.0),
                f32::from_bits(c[1]).clamp(0.0, 4.0),
                f32::from_bits(c[2]).clamp(0.0, 4.0),
            ]
        } else {
            [1.0, 1.0, 1.0]
        };
        Some(Emissive { texture, color, intensity })
    }

    /// The dirt layer, for shaders that carry one.
    pub fn dirt(&self) -> Option<Dirt> {
        let level = self.float(0x3eec_fe54, 0)?;
        let slot = self.texture_parameters.iter().position(|&p| p == 0x0df4_7048)?;
        let texture = self.textures.get(slot).copied().filter(|&h| h != 0)?;
        let f = |name, i, default| self.float(name, i).unwrap_or(default);
        Some(Dirt {
            texture,
            level,
            contrast: f(0x2a81_4c6c, 0, 1.0),
            threshold: f(0x3ba2_82d1, 0, 0.0) != 0.0,
            uv_scale: [f(0xdc50_e20b, 0, 1.0), f(0xdc50_e20b, 1, 1.0)],
            uv_offset: [f(0x90f2_0d1d, 0, 0.0), f(0x90f2_0d1d, 1, 0.0)],
            roughness: f(0x67b3_7bf1, 0, 0.0),
            metalness: f(0xe10f_e286, 0, 0.0),
            overlay: f(0x4580_13dc, 0, 0.0) != 0.0,
            blend: f(0x3bb5_eb4c, 0, 1.0),
        })
    }

    /// Detail settings, for shaders that sample the detail atlas.
    pub fn detail(&self) -> Option<Detail> {
        if !self.texture_parameters.contains(&0x0cd2_7763) {
            return None;
        }
        let v = self.constant(0x6022_028b)?;
        let at = |i: usize| v.get(i).map_or(0.0, |&w| f32::from_bits(w));
        let f = |name, default| self.float(name, 0).unwrap_or(default);
        let color = self.constant(0xb1b1_6aaf).unwrap_or(&[]);
        let c = |i: usize| srgb_to_linear(color.get(i).map_or(1.0, |&w| f32::from_bits(w)));
        let levels = self.constant(0xa6b9_e97a).unwrap_or(&[]);
        let l = |i: usize, identity| levels.get(i).copied().unwrap_or(identity);
        Some(Detail {
            bumpiness: f(0xf671_2b81, 1.0),
            normal_scale: at(1),
            tiling: [at(2), at(3)],
            intensity: f(0x8fa9_9d25, -1.0),
            index: f(0x24ff_d0a6, -1.0),
            rotation: f(0x5698_ff22, 0.0),
            albedo: f(0xc21f_39d4, 0.0),
            roughness: [f(0xc510_1d8d, 0.0), f(0x7068_d742, 0.0)],
            vertex_mask: f(0x3819_99f3, 0.0),
            vertex_contrast: f(0x7351_1514, 0.0),
            color: [c(0), c(1), c(2)],
            levels: [l(0, 0xe4e4_e4e4), l(1, 0xffaa_5500), l(2, 0)],
        })
    }

    /// PBR material map (`speculartex`): `R` metalness, `G` roughness. The game's deferred
    /// pass samples only these two channels.
    pub fn pbr_map(&self) -> Option<u64> {
        self.texture_parameters
            .iter()
            .zip(&self.textures)
            .find_map(|(&parameter, &hash)| {
                (hash != 0 && matches!(parameter, 0xc6f4_6e79 | 0x4d56_d7fe)).then_some(hash)
            })
    }

    /// 4-layer splatted terrain diffuse + lookup mask textures, detected by sampler parameter signature.
    pub fn terrain_layer_textures(&self) -> Option<[u64; 5]> {
        const PARAMS: [u32; 5] = [
            0xce7b_968e,
            0xd883_aa9e,
            0x32b9_df09,
            0x3d10_f3b7,
            0xc075_f9b6,
        ];
        let mut hashes = [0u64; 5];
        for (dst, parameter) in hashes.iter_mut().zip(PARAMS) {
            let slot = self.texture_parameters.iter().position(|&p| p == parameter)?;
            let hash = *self.textures.get(slot)?;
            if hash == 0 {
                return None;
            }
            *dst = hash;
        }
        Some(hashes)
    }

    /// For the standard decal shaders, the scale of their opacity beyond the
    /// texture's and the vertex colour's alpha (the remaining factor is the
    /// draw's, not the material's).
    pub fn decal_alpha(&self) -> Option<f32> {
        const DECALS: [&str; 15] = [
            "standard_decal", "standard_decal_blend", "standard_decal_ground", "standard_decal_blend_ground",
            "standard_decal_hbb", "standard_decal_hbb_ground", "standard_pxm_decal", "standard_pxm_decal_ground",
            "standard_2lyr_decal", "standard_2lyr_decal_blend", "standard_2lyr_decal_ground",
            "standard_2lyr_decal_blend_ground", "standard_2lyr_decal_hbb_ground", "standard_2lyr_pxm_decal",
            "standard_2lyr_pxm_decal_ground",
        ];
        DECALS.iter().any(|name| crate::rpf9::joaat(name) == self.shader_hash).then_some(1.)
    }

    /// 4-layer material masks, layers 0 to 3: G roughness, B height, A tint
    /// mask.
    pub fn terrain_layer_masks(&self) -> Option<[u64; 4]> {
        const PARAMS: [u32; 4] = [0x3022_de38, 0x4211_0214, 0x0cd6_179f, 0x3ea3_7b39];
        let mut hashes = [0u64; 4];
        for (dst, parameter) in hashes.iter_mut().zip(PARAMS) {
            let slot = self.texture_parameters.iter().position(|&p| p == parameter)?;
            *dst = *self.textures.get(slot).filter(|&&h| h != 0)?;
        }
        Some(hashes)
    }

    /// How a 4-layer material blends by height, per layer.
    pub fn layer_heights(&self) -> LayerHeights {
        let vec4 = |name, default: f32| {
            self.constant(name).filter(|w| w.len() >= 4).map_or([default; 4], |w| std::array::from_fn(|i| f32::from_bits(w[i])))
        };
        LayerHeights {
            offset: vec4(0x0375_4af2, 0.),
            scale: vec4(0xb233_9a6c, 1.),
            sharpness: vec4(0xcbc6_c5b3, 0.5),
        }
    }

    /// 4-layer terrain normal map hashes (0 for any layer missing a normal map).
    pub fn terrain_layer_normals(&self) -> Option<[u64; 4]> {
        const PARAMS: [u32; 4] = [0x27db_d2be, 0x7e1f_7f44, 0x4c75_9bf1, 0xde84_c011];
        let mut hashes = [0u64; 4];
        let mut any = false;
        for (dst, parameter) in hashes.iter_mut().zip(PARAMS) {
            if let Some(slot) = self.texture_parameters.iter().position(|&p| p == parameter)
                && let Some(&hash) = self.textures.get(slot)
                && hash != 0
            {
                *dst = hash;
                any = true;
            }
        }
        any.then_some(hashes)
    }
}


/// A 4-layer material's height blend: each layer's mask height becomes
/// `max(0.01, (height - offset) * scale)`, weighs the layer, and the
/// weights sharpen by an exponent from `sharpness`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayerHeights {
    pub offset: [f32; 4],
    pub scale: [f32; 4],
    pub sharpness: [f32; 4],
}

#[derive(Debug, Clone, Copy)]
pub struct Part {
    /// First index in [`Mesh::indices`] and how many.
    pub start: u32,
    pub count: u32,
    /// The drawable's shader the geometry is drawn with.
    pub shader: u16,
    /// How many bone numbers the geometry's skinning uses (0 when unskinned).
    pub bones: u16,
}

impl Mesh {
    /// Rebuild smooth normals after changing vertex positions.
    pub fn recalculate_normals(&mut self) {
        self.normals.clear();
        let indices = self.indices.clone();
        face_normals(self, 0, &indices);
    }
    /// Drops the triangles in the regions `hidden` has bits for, by others
    /// and of itself (bit `b` hides region `b + 1`). Returns how many were
    /// dropped.
    pub fn hide_regions(&mut self, hidden: &[[u8; 32]; 2]) -> usize {
        let regions = &self.regions;
        // Bit b of the set hides region b + 1; region 0 is never hidden.
        let shown = |t: &[u32]| {
            regions.get(t[0] as usize).is_none_or(|r| {
                r.iter().zip(hidden).all(|(&r, set)| r == 0 || set[(r as usize - 1) / 8] >> ((r - 1) % 8) & 1 == 0)
            })
        };
        let mut kept = Vec::with_capacity(self.indices.len());
        let mut dropped = 0;
        for p in &mut self.parts {
            let (start, count) = (p.start as usize, p.count as usize);
            p.start = kept.len() as u32;
            for t in self.indices[start..start + count].chunks(3) {
                if shown(t) {
                    kept.extend_from_slice(t);
                } else {
                    dropped += 1;
                }
            }
            p.count = kept.len() as u32 - p.start;
        }
        self.indices = kept;
        if dropped > 0 {
            self.drop_unused_vertices();
        }
        dropped
    }

    /// Replaces the normals that point away from the faces around their
    /// vertex (more than ~75 degrees from the faces' area-weighted mean) with
    /// that mean. A few vertices in the game's models carry such normals;
    /// they show as dark spots under smooth shading. Returns how many changed.
    pub fn repair_normals(&mut self) -> usize {
        if self.normals.len() != self.positions.len() {
            return 0;
        }
        let mut acc = vec![[0f32; 3]; self.positions.len()];
        for t in self.indices.chunks(3) {
            let Some(&[a, b, c]) = t.iter().map(|&i| self.positions.get(i as usize)).collect::<Option<Vec<_>>>().as_deref() else { continue };
            let (u, w) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
            let x = [u[1] * w[2] - u[2] * w[1], u[2] * w[0] - u[0] * w[2], u[0] * w[1] - u[1] * w[0]];
            for &i in t {
                for k in 0..3 {
                    acc[i as usize][k] += x[k];
                }
            }
        }
        let mut changed = 0;
        for (n, a) in self.normals.iter_mut().zip(acc) {
            if a.iter().all(|&x| x == 0.) {
                continue;
            }
            let f = normalize(a);
            if n[0] * f[0] + n[1] * f[1] + n[2] * f[2] < 0.25 {
                *n = f;
                changed += 1;
            }
        }
        changed
    }

    /// Removes the vertices no triangle uses, keeping the others in order.
    pub fn drop_unused_vertices(&mut self) {
        let n = self.positions.len();
        let mut used = vec![false; n];
        for &i in &self.indices {
            if let Some(u) = used.get_mut(i as usize) {
                *u = true;
            }
        }
        let mut map = vec![0u32; n];
        let mut next = 0u32;
        for (i, &u) in used.iter().enumerate() {
            map[i] = next;
            next += u as u32;
        }
        fn keep<T>(v: &mut Vec<T>, used: &[bool]) {
            if v.len() == used.len() {
                let mut k = 0;
                v.retain(|_| (used[k], k += 1).0);
            }
        }
        keep(&mut self.positions, &used);
        keep(&mut self.normals, &used);
        keep(&mut self.world_tints, &used);
        keep(&mut self.uvs, &used);
        for s in &mut self.uv_sets {
            keep(s, &used);
        }
        keep(&mut self.joints, &used);
        keep(&mut self.weights, &used);
        keep(&mut self.morph_indices, &used);
        keep(&mut self.regions, &used);
        if !self.vehicle_slots.is_empty() {
            self.vehicle_slots.resize(n, NO_VEHICLE_SLOT);
        }
        keep(&mut self.vehicle_slots, &used);
        if !self.sign_areas.is_empty() {
            self.sign_areas.resize(n, NO_VEHICLE_SLOT);
        }
        keep(&mut self.sign_areas, &used);
        if !self.glass_at.is_empty() {
            self.glass_at.resize(n, [0; 3]);
        }
        keep(&mut self.glass_at, &used);
        for i in &mut self.indices {
            *i = map[*i as usize];
        }
    }

    pub fn bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        let mut it = self.positions.iter();
        let first = *it.next()?;
        Some(it.fold((first, first), |(mut lo, mut hi), p| {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
            (lo, hi)
        }))
    }

    /// Wavefront OBJ text (positions, texture coordinates, normals, faces).
    pub fn to_obj(&self) -> String {
        use std::fmt::Write;
        let mut s = String::new();
        for p in &self.positions {
            let _ = writeln!(s, "v {} {} {}", p[0], p[1], p[2]);
        }
        for t in &self.uvs {
            let _ = writeln!(s, "vt {} {}", t[0], 1.0 - t[1]);
        }
        for n in &self.normals {
            let _ = writeln!(s, "vn {} {} {}", n[0], n[1], n[2]);
        }
        let (t, n) = (!self.uvs.is_empty(), !self.normals.is_empty());
        for (k, part) in self.parts.iter().enumerate() {
            let _ = writeln!(s, "g part{k}_shader{}", part.shader);
            for f in self.indices[part.start as usize..(part.start + part.count) as usize].chunks(3) {
                s.push('f');
                for &i in f {
                    let i = i + 1;
                    let _ = match (t, n) {
                        (true, true) => write!(s, " {i}/{i}/{i}"),
                        (true, false) => write!(s, " {i}/{i}"),
                        (false, true) => write!(s, " {i}//{i}"),
                        _ => write!(s, " {i}"),
                    };
                }
                s.push('\n');
            }
        }
        s
    }
}

struct Res<'a> {
    b: &'a [u8],
    virt_end: usize,
    phys: usize,
}

impl Res<'_> {
    fn u16(&self, o: usize) -> Option<u16> {
        Some(u16::from_le_bytes(self.b.get(o..o + 2)?.try_into().ok()?))
    }
    fn u32(&self, o: usize) -> Option<u32> {
        Some(u32::from_le_bytes(self.b.get(o..o + 4)?.try_into().ok()?))
    }
    fn f32(&self, o: usize) -> Option<f32> {
        self.u32(o).map(f32::from_bits)
    }
    fn u64(&self, o: usize) -> Option<u64> {
        Some(u64::from_le_bytes(self.b.get(o..o + 8)?.try_into().ok()?))
    }
    /// The virtual pointer at `o`, as an offset.
    fn virt(&self, o: usize) -> Option<usize> {
        let p = self.u64(o)?;
        (p & 0xf000_0000 == VIRTUAL).then(|| (p - VIRTUAL) as usize).filter(|&x| x < self.virt_end)
    }
    /// The physical pointer at `o`, as an offset.
    fn phys(&self, o: usize) -> Option<usize> {
        let p = self.u64(o)?;
        (p & 0xf000_0000 == PHYSICAL).then(|| self.phys + (p - PHYSICAL) as usize).filter(|&x| x < self.b.len())
    }
    /// {u64 list, u16 count} at `o`: the list's pointers.
    fn list(&self, o: usize) -> Option<Vec<usize>> {
        let at = self.virt(o)?;
        let n = self.u16(o + 8)? as usize;
        (0..n).map(|i| self.virt(at + 8 * i)).collect()
    }
}

/// The high detail models of a decoded drawable, all in one mesh;
/// `virtual_size` is the entry's size.
pub fn drawable(b: &[u8], virtual_size: usize) -> Result<Mesh, String> {
    let r = Res { b, virt_end: virtual_size.min(b.len()), phys: virtual_size & !0xf };
    drawable_at(&r, 0)
}

/// A fragment's (resource type 3) main drawable (pointer at 0x18), as
/// [`drawable`] does.
pub fn fragment(b: &[u8], virtual_size: usize) -> Result<Mesh, String> {
    let r = Res { b, virt_end: virtual_size.min(b.len()), phys: virtual_size & !0xf };
    let d = r.virt(0x18).ok_or("fragment without a drawable")?;
    drawable_at(&r, d)
}

/// The detail levels a drawable (a fragment's main one when `fragment`) has
/// models for: 0 is the highest, up to 3.
pub fn drawable_levels(b: &[u8], virtual_size: usize, fragment: bool) -> Vec<usize> {
    let r = Res { b, virt_end: virtual_size.min(b.len()), phys: virtual_size & !0xf };
    let Some(at) = (if fragment { r.virt(0x18) } else { Some(0) }) else { return Vec::new() };
    (0..4).filter(|&level| r.virt(at + 0x50 + 8 * level).and_then(|l| r.list(l)).is_some_and(|models| !models.is_empty())).collect()
}

/// One detail level of a drawable, as [`drawable`] reads level 0.
pub fn drawable_level(b: &[u8], virtual_size: usize, fragment: bool, level: usize) -> Result<Mesh, String> {
    let r = Res { b, virt_end: virtual_size.min(b.len()), phys: virtual_size & !0xf };
    let at = if fragment { r.virt(0x18).ok_or("fragment without a drawable")? } else { 0 };
    drawable_lod(&r, at, 0x50 + 8 * level.min(3), false)
}

/// Where a geometry's data sits in the decoded resource.
#[derive(Debug, Clone)]
pub struct Layout {
    /// The drawable's offset and its u64 at 0x18 (a skeleton, when set).
    pub drawable: usize,
    pub skeleton: u64,
    /// The model containing this geometry and its bone palette.
    pub model: usize,
    /// The geometry, its vertex buffer, its index buffer reference
    /// ({u64 index buffer, u16 meshlets, u16 triangles, u32 meshlet
    /// vertices << 8}) and index buffer.
    pub geometry: usize,
    pub vertex_buffer: usize,
    pub index_ref: usize,
    pub index_buffer: usize,
    /// Vertex data (the 24 stream slots, then the streams) and index data.
    pub vertices: usize,
    pub index: usize,
    /// The slots' words, `offset << 7 | format`.
    pub slots: [u32; 24],
}

/// No bone, in what [`vertex_bones`] returns.
pub const NO_BONE: u16 = u16::MAX;

/// The bone of the skeleton each vertex of `mesh` follows, for the mesh of a
/// fragment's `layouts` as read: none when they do not match.
///
/// A fragment's vertices carry a number (the first 16 bits of stream 17).
/// With the top bit set it is a bone; without, a cell of the lattice that
/// dents, and the bone is the one the skinned vertices of that cell follow.
pub fn vertex_bones(b: &[u8], layouts: &[Layout], mesh: &Mesh) -> Vec<u16> {
    if mesh.parts.len() != layouts.len() {
        return Vec::new();
    }
    let mut out = vec![NO_BONE; mesh.positions.len()];
    let mut cells: Vec<(usize, u16)> = Vec::new();
    let mut votes: std::collections::HashMap<(u16, u16), usize> = Default::default();
    let mut base = 0;
    for (part, l) in mesh.parts.iter().zip(layouts) {
        let range = part.start as usize..(part.start + part.count) as usize;
        let end = mesh.indices.get(range).and_then(|i| i.iter().max()).map_or(base, |&v| v as usize + 1);
        let stream = stream_slot(l.slots[17]).filter(|s| s.1 == 0x42).map(|s| l.vertices + s.0);
        for v in base..end.min(out.len()) {
            let skinned = mesh.weights.get(v).filter(|w| w.iter().any(|&w| w > 0)).map(|w| {
                let k = (0..8).max_by_key(|&k| w[k]).unwrap_or(0);
                mesh.joints[v][k] as u16
            });
            let number = stream.map(|s| s + 8 * (v - base)).and_then(|at| Some(u16::from_le_bytes([*b.get(at)?, *b.get(at + 1)?])));
            match (number, skinned) {
                (Some(n), _) if n >> 15 == 1 => out[v] = n & 0x7fff,
                (Some(n), Some(bone)) => {
                    *votes.entry((n, bone)).or_default() += 1;
                    out[v] = bone;
                }
                (Some(n), None) => cells.push((v, n)),
                (None, bone) => out[v] = bone.unwrap_or(NO_BONE),
            }
        }
        base = end;
    }
    let mut of: std::collections::HashMap<u16, (usize, u16)> = Default::default();
    for ((cell, bone), n) in votes {
        let e = of.entry(cell).or_insert((n, bone));
        *e = (*e).max((n, bone));
    }
    for (v, cell) in cells {
        if let Some(&(_, bone)) = of.get(&cell) {
            out[v] = bone;
        }
    }
    out
}

/// Every high detail geometry's [`Layout`], for a drawable or a fragment.
pub fn layout(b: &[u8], virtual_size: usize, fragment: bool) -> Result<Vec<Layout>, String> {
    let r = Res { b, virt_end: virtual_size.min(b.len()), phys: virtual_size & !0xf };
    let d = if fragment { r.virt(0x18).ok_or("fragment without a drawable")? } else { 0 };
    layout_at(&r, d)
}

/// [`layout`] of the drawable at `at` (one of [`find_drawables`]).
pub fn layout_in(b: &[u8], virtual_size: usize, at: usize) -> Result<Vec<Layout>, String> {
    let r = Res { b, virt_end: virtual_size.min(b.len()), phys: virtual_size & !0xf };
    layout_at(&r, at)
}

fn layout_at(r: &Res, d: usize) -> Result<Vec<Layout>, String> {
    let models = r.virt(d + 0x50).and_then(|l| r.list(l)).ok_or("drawable without models")?;
    let mut out = Vec::new();
    for m in models {
        for at in r.list(m + 8).ok_or("invalid model")? {
            let vb = r.virt(at + 8).ok_or("geometry without a vertex buffer")?;
            let vertices = r.phys(vb + 0x18).ok_or("vertex data outside the physical part")?;
            let ibr = r.virt(at + 0x40).ok_or("geometry without an index buffer")?;
            let ib = r.virt(ibr).ok_or("geometry without an index buffer")?;
            let index = r.phys(ib + 0x18).ok_or("index data outside the physical part")?;
            let mut slots = [0u32; 24];
            for (k, s) in slots.iter_mut().enumerate() {
                *s = r.u32(vertices + 4 * k).unwrap_or(0);
            }
            out.push(Layout { drawable: d, model: m, skeleton: r.u64(d + 0x18).unwrap_or(0), geometry: at, vertex_buffer: vb, index_ref: ibr, index_buffer: ib, vertices, index, slots });
        }
    }
    Ok(out)
}

/// Offsets in the virtual part that something points at and that read as a
/// drawable with geometry: the drawables inside other resources
/// (dictionaries, peds), found by trying.
pub fn find_drawables(b: &[u8], virtual_size: usize) -> Vec<(usize, usize)> {
    let r = Res { b, virt_end: virtual_size.min(b.len()), phys: virtual_size & !0xf };
    let mut targets: Vec<usize> = (0..r.virt_end.saturating_sub(8)).step_by(8).filter_map(|o| r.virt(o)).filter(|t| t % 16 == 0).collect();
    targets.sort();
    targets.dedup();
    targets
        .into_iter()
        .filter_map(|t| {
            let m = std::panic::catch_unwind(|| drawable_at(&r, t)).ok()?.ok()?;
            (m.indices.len() >= 3).then_some((t, m.indices.len() / 3))
        })
        .collect()
}

/// The drawable at `at` of a decoded resource, as [`drawable`] does.
pub fn drawable_in(b: &[u8], virtual_size: usize, at: usize) -> Result<Mesh, String> {
    let r = Res { b, virt_end: virtual_size.min(b.len()), phys: virtual_size & !0xf };
    drawable_at(&r, at)
}

/// Maps a drawable dictionary's named members to their offsets without
/// decoding their vertex buffers.
pub fn named_drawables(b: &[u8], virtual_size: usize) -> Vec<(u32, usize)> {
    named_drawable_paths(b, virtual_size).into_iter()
        .map(|(name, at)| (crate::rpf9::joaat(name), at))
        .collect()
}

pub fn named_drawable_paths(b: &[u8], virtual_size: usize) -> Vec<(&str, usize)> {
    let r = Res { b, virt_end: virtual_size.min(b.len()), phys: virtual_size & !0xf };
    let mut targets: Vec<_> = (0..r.virt_end.saturating_sub(8)).step_by(8)
        .filter_map(|at| r.virt(at)).filter(|at| at % 16 == 0).collect();
    targets.sort_unstable();
    targets.dedup();
    targets.into_iter().filter_map(|at| {
        let offset = r.virt(at + 0xa8)?;
        let text = b.get(offset..r.virt_end.min(offset + 256))?;
        let name = std::str::from_utf8(text.get(..text.iter().position(|&c| c == 0)?)?).ok()?;
        let base = name.strip_suffix(".#dr")?;
        let base = base.rsplit(['/', '\\']).next()?;
        if base.is_empty() || !base.bytes().all(|b| b.is_ascii_graphic()) { return None; }
        if !(0x50..=0x68).step_by(8).any(|o| {
            r.virt(at + o).and_then(|list| r.list(list)).is_some_and(|models| !models.is_empty())
        }) { return None; }
        Some((base, at))
    }).collect()
}

/// Highest available geometry of a placed model or dictionary member.
/// A placement may refer to a drawable that has only lower detail arrays.
pub fn world_drawable(b: &[u8], virtual_size: usize, fragment: bool, member: Option<usize>) -> Result<Mesh, String> {
    world_drawable_budgeted(b, virtual_size, fragment, member, usize::MAX, usize::MAX, usize::MAX)
}

/// Uses the best geometry that fits the scene cap, preferring a lighter LOD
/// when the current model would consume a disproportionate share of a tile.
pub fn world_drawable_budgeted(
    b: &[u8],
    virtual_size: usize,
    fragment: bool,
    member: Option<usize>,
    preferred_vertices: usize,
    max_vertices: usize,
    max_indices: usize,
) -> Result<Mesh, String> {
    let mut lods = world_drawable_lods(b, virtual_size, fragment, member)?;
    let sizes = lods.iter().map(|m| (m.positions.len(), m.indices.len()));
    let pick = pick_world_lod(sizes, preferred_vertices, max_vertices, max_indices)
        .ok_or("drawable without supported models")?;
    Ok(lods.swap_remove(pick))
}

/// Every readable detail level of a map drawable, highest detail first.
/// Pair with [`pick_world_lod`] to choose one under a budget, so callers can
/// cache the decoded levels independently of the budget they were read for.
pub fn world_drawable_lods(
    b: &[u8],
    virtual_size: usize,
    fragment: bool,
    member: Option<usize>,
) -> Result<Vec<Mesh>, String> {
    let r = Res { b, virt_end: virtual_size.min(b.len()), phys: virtual_size & !0xf };
    let d = match (member, fragment) {
        (Some(d), _) => d,
        (None, true) => r.virt(0x18).ok_or("fragment without a drawable")?,
        (None, false) => 0,
    };
    let lods: Vec<Mesh> = (0x50..=0x68)
        .step_by(8)
        .filter_map(|o| drawable_lod(&r, d, o, true).ok())
        .filter(|mesh| !mesh.indices.is_empty())
        .collect();
    if lods.is_empty() {
        return Err("drawable without supported models".into());
    }
    Ok(lods)
}

/// Given each level's (vertices, indices), highest detail first: the first
/// level within `preferred_vertices`, else the smallest that fits the limits.
pub fn pick_world_lod(
    sizes: impl IntoIterator<Item = (usize, usize)>,
    preferred_vertices: usize,
    max_vertices: usize,
    max_indices: usize,
) -> Option<usize> {
    let mut fallback: Option<(usize, usize)> = None;
    for (i, (vertices, indices)) in sizes.into_iter().enumerate() {
        if indices > max_indices || vertices > max_vertices {
            continue;
        }
        if vertices <= preferred_vertices {
            return Some(i);
        }
        if fallback.is_none_or(|(_, smallest)| vertices < smallest) {
            fallback = Some((i, vertices));
        }
    }
    fallback.map(|(i, _)| i)
}

fn drawable_at(r: &Res, at: usize) -> Result<Mesh, String> {
    drawable_lod(r, at, 0x50, false)
}

fn drawable_lod(r: &Res, at: usize, lod: usize, map_materials: bool) -> Result<Mesh, String> {
    let models = r.virt(at + lod).and_then(|l| r.list(l)).ok_or("drawable without models")?;
    let mut mesh = Mesh { materials: materials(r, at), ..Default::default() };
    let mut last_err: Option<String> = None;
    for m in models {
        let Some(geoms) = r.list(m + 8) else {
            last_err = Some("invalid model".into());
            continue;
        };
        let shaders = r.virt(m + 0x20);
        for (g, at) in geoms.into_iter().enumerate() {
            let shader = shaders.and_then(|s| r.u16(s + 2 * g)).unwrap_or(0);
            if let Err(err) = geometry(r, at, shader, &mut mesh, map_materials) {
                last_err = Some(err);
            }
        }
    }
    if mesh.indices.is_empty() {
        return Err(last_err.unwrap_or_else(|| "drawable without supported models".into()));
    }
    Ok(mesh)
}

/// A sampler may point to a reference-only texture header. Its resident header
/// in the shader group's texture pointer table has the same 64-bit name hash.
fn palette_row<'a>(r: &Res<'a>, header: usize) -> Option<&'a [u8]> {
    let width = r.u16(header + 0x38)? as usize;
    if width == 0 || width > 8208 || r.u16(header + 0x3a)? != 1
        || !matches!(r.b.get(header + 0x3f), Some(28 | 29))
    {
        return None;
    }
    let bytes = r.phys(header + 0x18).or_else(|| r.virt(header + 0x18))?;
    let power = 1usize << width.ilog2();
    let row = 256usize.checked_shr((width - power) as u32)
        .filter(|&n| n > 0).unwrap_or(width).min(width);
    r.b.get(bytes..bytes + 4 * row)
}

fn material_palette<'a>(r: &Res<'a>, group: usize, header: usize) -> Option<&'a [u8]> {
    if let Some(row) = palette_row(r, header) {
        return Some(row);
    }
    let name_hash = |h| r.virt(h + 0x30).and_then(|name| r.u64(name + 8));
    let hash = name_hash(header).filter(|&hash| hash != 0)?;
    let table = r.virt(group + 0x30)?;
    for slot in (table..r.virt_end.saturating_sub(7)).step_by(8) {
        let candidate = r.virt(slot)?;
        if name_hash(candidate) == Some(hash)
            && let Some(row) = palette_row(r, candidate)
        {
            return Some(row);
        }
    }
    None
}

/// The shaders' texture hashes; empty when the drawable has none.
fn materials(r: &Res, at: usize) -> Vec<Material> {
    let Some(group) = r.virt(at + 0x10) else { return Vec::new() };
    let Some(shaders) = r.list(group + 0x10) else { return Vec::new() };
    shaders
        .into_iter()
        .map(|s| {
            let n = r.virt(s + 0x20).and_then(|t| r.b.get(t + 1)).copied().unwrap_or(0) as usize;
            let slots = r.virt(s + 0x10);
            let textures = (0..n)
                .map(|i| {
                    let slot = slots.and_then(|b| r.virt(b + 8 * i));
                    let name = slot.and_then(|t| r.virt(t + 0x30));
                    name.and_then(|n| r.u64(n + 8)).unwrap_or(0)
                })
                .collect();
            let mut texture_parameters = vec![0; n];
            if let Some(params) = r.virt(s + 0x20) {
                for i in 0..n {
                    let record = params + 8 + i * 8;
                    if let (Some(name), Some(slot)) = (r.u32(record), r.u32(record + 4))
                        && slot % 4 == 0 && let Some(entry) = texture_parameters.get_mut((slot / 4) as usize)
                    {
                        *entry = name;
                    }
                }
            }
            let base_color_slots = r.virt(s + 0x20).map(|params| {
                let mut base = Vec::new();
                for name in [0xc8e8_c282, 0x3463_94ea, 0x7d4f_12e2, 0x7485_dafb, 0x0df4_7048, crate::rpf9::joaat("diffusetexture_layer0"), crate::rpf9::joaat("diffusetexture_layer1"), crate::rpf9::joaat("diffusetexture_layer2"), crate::rpf9::joaat("diffusetexture_layer3"), crate::rpf9::joaat("diffusetexture"), crate::rpf9::joaat("layerdiffusetex"), crate::rpf9::joaat("interiorlayerdiffusemap")] {
                    base.extend((0..n).filter_map(|i| {
                        let record = params + 8 + i * 8;
                        let slot = r.u32(record + 4)?;
                        (r.u32(record)? == name && slot % 4 == 0 && slot / 4 < n as u32).then_some((slot / 4) as usize)
                    }));
                }
                base
            }).unwrap_or_default();
            let render_bucket = r.b.get(s + 0x3c).copied().unwrap_or(1);
            // Numeric parameters follow the textures in the table: {name,
            // u8 kind, u12 offset, u12 size}. Shader+0x08 points at one u64
            // per constant buffer (buffer `kind >> 2` for kinds ending in
            // binary 11), the buffers' data following.
            let mut constants = Vec::new();
            if let (Some(params), Some(cb)) = (r.virt(s + 0x20), r.virt(s + 0x08)) {
                let total = r.u32(params + 4).map_or(0, |w| (w & 0xff) as usize);
                for i in n..total.min(256) {
                    let record = params + 8 + i * 8;
                    let (Some(name), Some(v)) = (r.u32(record), r.u32(record + 4)) else { break };
                    if v & 3 != 3 {
                        continue;
                    }
                    let buffer = (v & 0xff) as usize >> 2;
                    let Some(data) = r.virt(cb + 8 * buffer).or((buffer == 0).then_some(cb + 8)) else { continue };
                    let (offset, size) = (((v >> 8) & 0xfff) as usize, (v >> 20) as usize);
                    let words: Option<Vec<u32>> = (0..size / 4).map(|k| r.u32(data + offset + 4 * k)).collect();
                    if let Some(words) = words {
                        constants.push((name, words));
                    }
                }
            }
            let map_palette = texture_parameters.iter().position(|&name| name == 0x2c8d_7182)
                .and_then(|slot| r.virt(slots? + 8 * slot))
                .and_then(|header| material_palette(r, group, header))
                .map(|row| row.chunks_exact(4).map(|p| {
                    if p[..3] == [255, 187, 255] { [255; 4] } else { [p[0], p[1], p[2], 255] }
                }).collect())
                .unwrap_or_default();
            Material { textures, base_color_slots, cutout: false, slot_paint: None, decoration_atlases: Vec::new(), decoration_uvs: Vec::new(), render_bucket, double_sided: false, lines: false, shader_hash: r.u32(s).unwrap_or(0), texture_parameters, map_palette, tint: None, surface: None, sign: None, clear: false, constants }
        })
        .collect()
}

fn geometry(r: &Res, at: usize, shader: u16, mesh: &mut Mesh, map_materials: bool) -> Result<(), String> {
    let vb = r.virt(at + 8).ok_or("geometry without a vertex buffer")?;
    let ibr = r.virt(at + 0x40).ok_or("geometry without an index buffer")?;
    let vdata = r.phys(vb + 0x18).ok_or("vertex data outside the physical part")?;
    let ib = r.virt(ibr).ok_or("geometry without an index buffer")?;
    let idata = r.phys(ib + 0x18).ok_or("index data outside the physical part")?;

    // Meshlets -> triangles of vertex-buffer numbers.
    let bad = || "invalid meshlets".to_string();
    let head = r.u32(idata).ok_or_else(bad)?;
    if head & 0x8000_0000 == 0 {
        return Err(bad());
    }
    let count = (head & 0xffff) as usize;
    let tris_total = r.u32(idata + 4).ok_or_else(bad)? as usize;
    let verts_total = r.u32(idata + 8).ok_or_else(bad)? as usize;
    let tri_at = idata + 12 + 16 * count;
    let vert_at = tri_at + 4 * tris_total;
    let mut local = Vec::with_capacity(3 * tris_total);
    // The first vertex and triangle are kept in 16 bits and grow: carry.
    let (mut v0, mut t0) = (0usize, 0usize);
    let grow = |prev: usize, low: u16| {
        let v = (prev & !0xffff) | low as usize;
        if v < prev { v + 0x1_0000 } else { v }
    };
    for k in 0..count {
        let d = idata + 12 + 16 * k;
        let w = r.u32(d).ok_or_else(bad)?;
        let (nv, nt) = ((w & 0x7f) as usize + 1, ((w >> 7) & 0x7f) as usize + 1);
        v0 = grow(v0, r.u16(d + 4).ok_or_else(bad)?);
        t0 = grow(t0, r.u16(d + 6).ok_or_else(bad)?);
        if v0 + nv > verts_total || t0 + nt > tris_total {
            return Err(bad());
        }
        for t in t0..t0 + nt {
            let p = r.u32(tri_at + 4 * t).ok_or_else(bad)?;
            for c in [p & 0x7f, (p >> 7) & 0x7f, (p >> 14) & 0x7f] {
                let c = c as usize;
                if c >= nv {
                    return Err(bad());
                }
                local.push(r.u16(vert_at + 2 * (v0 + c)).ok_or_else(bad)? as u32);
            }
        }
    }
    let nverts = local.iter().max().map_or(0, |&m| m as usize + 1);

    // Streams.
    let slot = |s: usize| r.u32(vdata + 4 * s).and_then(stream_slot).map(|(o, f)| (vdata + o, f));
    let (pos, fmt) = slot(0).ok_or("geometry without positions")?;
    let need = |at: usize, size: usize| if r.b.len() >= at + size * nverts { Ok(()) } else { Err("truncated vertex data".to_string()) };
    let base = mesh.positions.len() as u32;
    need(pos, if fmt == 0x63 { 12 } else { 8 })?;
    mesh.positions.extend(read_positions(r, pos, fmt, nverts)?);
    let start = mesh.indices.len() as u32;
    mesh.indices.extend(local.iter().map(|i| i + base));
    mesh.parts.push(Part { start, count: local.len() as u32, shader, bones: r.u16(at + 0x2c).unwrap_or(0) });

    // Normals: given (octahedral, 10:10:10 unorm or f32 × 3), else from the faces.
    match slot(2) {
        Some((at, 0x21)) if need(at, 4).is_ok() => {
            for i in 0..nverts {
                mesh.normals.push(oct_decode(r.u32(at + 4 * i).unwrap()));
            }
        }
        Some((at, 0x27)) if need(at, 4).is_ok() => {
            let un = |x: u32| (x & 0x3ff) as f32 / 1023. * 2. - 1.;
            for i in 0..nverts {
                let v = r.u32(at + 4 * i).unwrap();
                mesh.normals.push(normalize([un(v), un(v >> 10), un(v >> 20)]));
            }
        }
        Some((at, 0x63)) if need(at, 12).is_ok() => {
            for i in 0..nverts {
                let o = at + 12 * i;
                mesh.normals.push(normalize([r.f32(o).unwrap(), r.f32(o + 4).unwrap(), r.f32(o + 8).unwrap()]));
            }
        }
        _ => face_normals(mesh, base as usize, &local),
    }

    // Texture coordinates: the first of slots 3 and 4 in a known format.
    let uv = [3, 4].into_iter().filter_map(slot).find(|&(at, f)| match f {
        0x42 => need(at, 8).is_ok(),
        0x28 => need(at, 4).is_ok(),
        _ => false,
    });
    let read_uv = |uv: Option<(usize, u32)>, i: usize| match uv {
        Some((at, 0x42)) => [r.f32(at + 8 * i).unwrap(), r.f32(at + 8 * i + 4).unwrap()],
        // Signed fixed point, 13 fraction bits (-4..4, for tiling).
        Some((at, _)) => [r.u16(at + 4 * i).unwrap() as i16 as f32 / 8192., r.u16(at + 4 * i + 2).unwrap() as i16 as f32 / 8192.],
        None => [0., 0.],
    };
    for i in 0..nverts {
        mesh.uvs.push(read_uv(uv, i));
    }
    // Every set, for export.
    for (k, &s) in UV_SLOTS.iter().enumerate() {
        let set = slot(s).filter(|&(at, f)| match f {
            0x42 => need(at, 8).is_ok(),
            0x28 => need(at, 4).is_ok(),
            _ => false,
        });
        for i in 0..nverts {
            mesh.uv_sets[k].push(read_uv(set, i));
        }
    }

    let material = mesh.materials.get(shader as usize);
    let palette = material.map(|m| m.map_palette.as_slice()).unwrap_or_default();
    // The vehicle shaders colour a vertex by the slot its colour's alpha
    // names in the vehicle's tints.
    if material.is_some_and(|m| m.texture_parameters.contains(&VEHICLE_PALETTE))
        && let Some((at, 0x26)) = slot(1)
        && need(at, 4).is_ok()
    {
        mesh.vehicle_slots.resize(base as usize, NO_VEHICLE_SLOT);
        mesh.vehicle_slots.extend((0..nverts).map(|i| u16::from(r.b[at + 4 * i + 3])));
    }
    let area = match material {
        Some(m) if m.is_vehicle_paint() => Some((12, 3)),
        Some(m) if WINDOW_SHADERS.contains(&m.shader_hash) => Some((1, 0)),
        _ => None,
    };
    if let Some((from, byte)) = area
        && let Some((at, 0x26)) = slot(from)
        && need(at, 4).is_ok()
    {
        mesh.sign_areas.resize(base as usize, NO_VEHICLE_SLOT);
        mesh.sign_areas.extend((0..nverts).map(|i| u16::from(r.b[at + 4 * i + byte])));
    }
    if material.is_some_and(|m| m.texture_parameters.contains(&GLASS_PALETTE))
        && let Some((at, 0x26)) = slot(12)
        && need(at, 4).is_ok()
    {
        // Without the attribute the shader reads 1 for it.
        let windows = material.is_some_and(|m| WINDOW_SHADERS.contains(&m.shader_hash));
        let (from, byte) = if windows { (13, 3) } else { (1, 2) };
        let numbers = slot(from).filter(|&(at, format)| format == 0x26 && need(at, 4).is_ok());
        let number = |i: usize| numbers.map_or(255, |(at, _)| r.b[at + 4 * i + byte]);
        mesh.glass_at.resize(base as usize, [0; 3]);
        mesh.glass_at.extend((0..nverts).map(|i| [r.b[at + 4 * i], r.b[at + 4 * i + 1], number(i)]));
    }
    if map_materials || !palette.is_empty() || !mesh.world_tints.is_empty() {
        mesh.world_tints.resize(base as usize, [255; 4]);
        let layered_terrain = material.is_some_and(|m| {
            m.terrain_layer_textures().is_some()
                || matches!(m.shader_hash, 0x360e_396b | 0x61e0_9df7)
        });
        if map_materials && layered_terrain
            && let Some((at, 0x26)) = slot(12)
            && need(at, 4).is_ok()
        {
            mesh.terrain_weights.resize(base as usize, [0; 4]);
            mesh.terrain_weights.extend((0..nverts).map(|i| {
                r.u32(at + i * 4).unwrap().to_le_bytes()
            }));
        }
        let colors = slot(1).filter(|&(at, fmt)| fmt == 0x26 && need(at, 4).is_ok());
        // Channel R of slot 1 carries baked natural (sky) ambient occlusion on standard
        // world shaders; ignore all-zero streams so unbaked/special meshes never turn black.
        // Overlays carry opacity in alpha instead: the decal shaders scale
        // their texture's alpha by slot 1's A and a material constant.
        let overlay = map_materials && material.is_some_and(|m| m.render_bucket & 4 != 0);
        let decal_alpha = material.filter(|_| overlay).and_then(Material::decal_alpha);
        let use_natural_ao = map_materials && !layered_terrain && !overlay
            && colors.is_some_and(|(at, _)| (0..nverts).any(|i| r.b[at + 4 * i] > 0));
        mesh.world_tints.extend((0..nverts).map(|i| {
            let mut rgba = colors
                .and_then(|(at, _)| palette.get(r.b[at + 4 * i + 2] as usize))
                .copied()
                .unwrap_or([255; 4]);
            if use_natural_ao && let Some((at, _)) = colors {
                rgba[3] = r.b[at + 4 * i];
            }
            if overlay {
                let vertex = colors.map_or(1., |(at, _)| f32::from(r.b[at + 4 * i + 3]) / 255.);
                rgba[3] = decal_alpha.map_or(255, |scale| (vertex * scale * 255.).round().clamp(0., 255.) as u8);
            }
            rgba
        }));
    }

    // Skinning: weights in slots 6 and 7 (format 0x26, u8 x 4 each, largest
    // first), bone numbers in slots 8 and 9 (format 0x25, u8 x 4; or 0x8c,
    // u32 x 4, the number in each one's low 16 bits, the high 16 not
    // understood).
    let quad = |k: usize, f: u32, i: usize| -> Option<[u8; 4]> {
        let (at, g) = slot(k)?;
        match (g, f) {
            (0x26, 0x26) | (0x25, 0x25) => Some(r.u32(at + 4 * i)?.to_le_bytes()),
            (0x8c, 0x25) => {
                let mut q = [0u8; 4];
                for (j, x) in q.iter_mut().enumerate() {
                    *x = r.u32(at + 16 * i + 4 * j)? as u8;
                }
                Some(q)
            }
            _ => None,
        }
    };
    let skinned = quad(6, 0x26, 0).is_some() && quad(8, 0x25, 0).is_some();
    for i in 0..nverts {
        let (mut j, mut w) = ([0u8; 8], [0u8; 8]);
        if skinned {
            for (half, (wk, jk)) in [(6, 8), (7, 9)].into_iter().enumerate() {
                if let (Some(wq), Some(jq)) = (quad(wk, 0x26, i), quad(jk, 0x25, i)) {
                    w[4 * half..4 * half + 4].copy_from_slice(&wq);
                    j[4 * half..4 * half + 4].copy_from_slice(&jq);
                }
            }
        }
        mesh.joints.push(j);
        mesh.weights.push(w);
        let morph = slot(8).filter(|&(_, f)| f == 0x8c)
            .and_then(|(at, _)| r.u32(at + 16 * i + 8))
            .map_or(0, |v| (v >> 16) as u16);
        mesh.morph_indices.push(morph);
    }
    let region = slot(13).filter(|&(at, f)| f == 0x26 && need(at, 4).is_ok());
    for i in 0..nverts {
        mesh.regions.push(region.map_or([0; 2], |(at, _)| [0, 1].map(|k| (r.u32(at + 4 * i).unwrap_or(0) >> (8 * k)) as u8)));
    }
    Ok(())
}

/// Index data for `triangles` (vertex buffer numbers), in the layout the
/// module comment gives: meshlets of at most 128 vertices and 128
/// triangles, filled in order. The meshlet words the game uses for culling
/// (not understood yet) are left zero. Returns the data and the counts
/// {meshlets, triangles, meshlet vertices}.
pub fn meshlets(triangles: &[[u32; 3]]) -> (Vec<u8>, [u32; 3]) {
    struct M {
        verts: Vec<u32>,
        tris: Vec<u32>,
    }
    let mut ms: Vec<M> = Vec::new();
    for t in triangles {
        let fits = ms.last().is_some_and(|m| m.tris.len() < 128 && m.verts.len() + t.iter().filter(|v| !m.verts.contains(v)).count() <= 128);
        if !fits {
            ms.push(M { verts: Vec::new(), tris: Vec::new() });
        }
        let m = ms.last_mut().unwrap();
        let mut word = 0u32;
        for (k, v) in t.iter().enumerate() {
            let c = m.verts.iter().position(|x| x == v).unwrap_or_else(|| {
                m.verts.push(*v);
                m.verts.len() - 1
            });
            word |= (c as u32) << (7 * k);
        }
        m.tris.push(word);
    }
    let (tris, verts) = (ms.iter().map(|m| m.tris.len()).sum::<usize>(), ms.iter().map(|m| m.verts.len()).sum::<usize>());
    let mut out = Vec::with_capacity(12 + 16 * ms.len() + 4 * tris + 2 * verts);
    out.extend_from_slice(&(0x8000_0000 | ms.len() as u32).to_le_bytes());
    out.extend_from_slice(&(tris as u32).to_le_bytes());
    out.extend_from_slice(&(verts as u32).to_le_bytes());
    let (mut v0, mut t0) = (0usize, 0usize);
    for m in &ms {
        let w = (m.verts.len() as u32 - 1) | (m.tris.len() as u32 - 1) << 7;
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&(v0 as u16).to_le_bytes());
        out.extend_from_slice(&(t0 as u16).to_le_bytes());
        out.extend_from_slice(&[0; 8]);
        v0 += m.verts.len();
        t0 += m.tris.len();
    }
    for m in &ms {
        for w in &m.tris {
            out.extend_from_slice(&w.to_le_bytes());
        }
    }
    for m in &ms {
        for v in &m.verts {
            out.extend_from_slice(&(*v as u16).to_le_bytes());
        }
    }
    (out, [ms.len() as u32, tris as u32, verts as u32])
}

/// `n` positions of format `fmt` (0x42 quantized, 0x63 f32 x 3) at `pos`.
fn read_positions(r: &Res, pos: usize, fmt: u32, n: usize) -> Result<Vec<[f32; 3]>, String> {
    let mut out = Vec::with_capacity(n);
    match fmt {
        0x42 => {
            let q = Quantized::at(r, pos)?;
            for i in 0..n {
                out.push(q.decode(r.u64(pos + 8 * i).ok_or("truncated vertex data")?));
            }
        }
        0x63 => {
            for i in 0..n {
                let at = pos + 12 * i;
                out.push([r.f32(at).ok_or("truncated vertex data")?, r.f32(at + 4).unwrap_or(0.), r.f32(at + 8).unwrap_or(0.)]);
            }
        }
        f => return Err(format!("position format {f:#x} not supported yet")),
    }
    Ok(out)
}

/// The header before quantized positions (format 0x42): {f32 min[3], u32
/// axis order, f32 scale[3], f32}. Header axes 0 and 1 take 24 bits, axis
/// 2 takes 16; `axes[k]` is the coordinate header axis k holds.
struct Quantized {
    min: [f32; 3],
    scale: [f32; 3],
    axes: [usize; 3],
}

impl Quantized {
    const BITS: [u32; 3] = [24, 24, 16];

    fn at(r: &Res, pos: usize) -> Result<Quantized, String> {
        let h = pos.checked_sub(0x20).ok_or("invalid vertex data")?;
        let f = |o: usize| r.f32(h + o).unwrap_or(0.);
        let axes = match r.u32(h + 12).unwrap_or(2) {
            0 => [2, 1, 0],
            1 => [2, 0, 1],
            2 => [0, 1, 2],
            o => return Err(format!("position axis order {o} not supported yet")),
        };
        Ok(Quantized { min: [f(0), f(4), f(8)], scale: [f(16), f(20), f(24)], axes })
    }

    fn decode(&self, v: u64) -> [f32; 3] {
        // Two u32s: {h1 & 0xff | h0 << 8} and {h1 >> 8 | h2 << 16}.
        let h1 = (v & 0xff) | ((v >> 24) & 0xff_ff00);
        let q = [((v >> 8) & 0xff_ffff) as f32, h1 as f32, (v >> 48) as f32];
        let mut p = [0f32; 3];
        for k in 0..3 {
            p[self.axes[k]] = q[k] * self.scale[k] + self.min[k];
        }
        p
    }

    fn encode(&self, p: [f32; 3]) -> u64 {
        let mut q = [0u64; 3];
        for k in 0..3 {
            let top = ((1u64 << Self::BITS[k]) - 1) as f32;
            let x = if self.scale[k] != 0. { (p[self.axes[k]] - self.min[k]) / self.scale[k] } else { 0. };
            q[k] = x.round().clamp(0., top) as u64;
        }
        (q[1] & 0xff) | q[0] << 8 | (q[1] >> 8) << 32 | q[2] << 48
    }

    /// The same axis order, its range fitted to `points`.
    fn fitted(&self, points: &[[f32; 3]]) -> Quantized {
        let mut out = Quantized { min: [0.; 3], scale: [0.; 3], axes: self.axes };
        for k in 0..3 {
            let c = self.axes[k];
            let lo = points.iter().map(|p| p[c]).fold(f32::MAX, f32::min);
            let hi = points.iter().map(|p| p[c]).fold(f32::MIN, f32::max);
            let top = ((1u64 << Self::BITS[k]) - 1) as f32;
            out.min[k] = lo;
            out.scale[k] = if hi > lo { (hi - lo) / top } else { self.scale[k] };
        }
        out
    }
}

/// A geometry's new content for [`write_geometry`], in game coordinates
/// (Z up). Any of the vertex attributes but the positions may be empty:
/// the nearest old vertex's are kept. Weights add up to 255 per vertex.
#[derive(Default, Debug, Clone)]
pub struct NewGeometry {
    pub positions: Vec<[f32; 3]>,
    /// Texture coordinate sets, by [`UV_SLOTS`].
    pub uvs: [Vec<[f32; 2]>; 4],
    pub joints: Vec<[u8; 8]>,
    pub weights: Vec<[u8; 8]>,
    pub triangles: Vec<[u32; 3]>,
    /// Normals. The tangents are made from them and the texture
    /// coordinates.
    pub normals: Vec<[f32; 3]>,
}

impl NewGeometry {
    /// Merges vertices with the same position (to 0.1 mm), texture
    /// coordinates (to the game's 1/8192), skin, and normals within
    /// `max_degrees`: editors split vertices whose corners' normals differ
    /// in the last bits, and the geometry has no room for them. Returns how
    /// many were merged.
    pub fn weld(&mut self, max_degrees: f32) -> usize {
        use std::collections::HashMap;
        let n = self.positions.len();
        let cos = max_degrees.to_radians().cos();
        let q = |x: f32, step: f32| (x / step).round() as i64;
        let mut seen: HashMap<Vec<i64>, Vec<u32>> = HashMap::new();
        let mut map = vec![0u32; n];
        let mut keep: Vec<usize> = Vec::new();
        for i in 0..n {
            let mut key: Vec<i64> = self.positions[i].iter().map(|&x| q(x, 1e-4)).collect();
            for s in &self.uvs {
                if let Some(u) = s.get(i) {
                    key.extend(u.iter().map(|&x| q(x, 1. / 8192.)));
                }
            }
            if let (Some(j), Some(w)) = (self.joints.get(i), self.weights.get(i)) {
                key.extend(j.iter().zip(w).map(|(&j, &w)| (j as i64) << 8 | w as i64));
            }
            let bucket = seen.entry(key).or_default();
            let nrm = self.normals.get(i);
            let to = bucket.iter().copied().find(|&k| match (nrm, self.normals.get(keep[k as usize])) {
                (Some(a), Some(b)) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2] >= cos,
                _ => true,
            });
            map[i] = to.unwrap_or_else(|| {
                keep.push(i);
                bucket.push(keep.len() as u32 - 1);
                keep.len() as u32 - 1
            });
        }
        let merged = n - keep.len();
        if merged > 0 {
            fn pick<T: Copy>(v: &mut Vec<T>, keep: &[usize]) {
                if !v.is_empty() {
                    *v = keep.iter().map(|&i| v[i]).collect();
                }
            }
            pick(&mut self.positions, &keep);
            for s in &mut self.uvs {
                pick(s, &keep);
            }
            pick(&mut self.joints, &keep);
            pick(&mut self.weights, &keep);
            pick(&mut self.normals, &keep);
            for t in &mut self.triangles {
                *t = t.map(|v| map[v as usize]);
            }
            self.triangles.retain(|t| t[0] != t[1] && t[1] != t[2] && t[0] != t[2]);
        }
        merged
    }
}

/// A vertex buffer stream slot: its data's offset and its format, or `None`
/// when unused. A slot is `offset << 7 | format` with the offset a multiple
/// of 4, so the format takes 9 bits (0x8c, 0x84) and the offset is `>> 9 << 2`.
fn stream_slot(v: u32) -> Option<(usize, u32)> {
    (v >> 7 != 0).then(|| ((v >> 9 << 2) as usize, v & 0x1ff))
}

/// What [`write_geometry`] did.
#[derive(Debug, Clone)]
pub struct Written {
    /// Vertices written and the room there was.
    pub vertices: usize,
    pub room: usize,
    /// Index data bytes written and the room there was.
    pub index_bytes: usize,
    pub index_room: usize,
    /// The new geometry's bounds and the old one's (the drawable's bounds
    /// are not rewritten: a much bigger mesh may get culled).
    pub bounds: ([f32; 3], [f32; 3]),
    pub old_bounds: ([f32; 3], [f32; 3]),
}

/// Rewrites the geometry at `l` (one of [`layout_in`]) in place with `new`.
/// The vertex streams keep their places, so `new` can have at most as many
/// vertices as the old geometry has room for. Positions, the first texture
/// coordinates, normals, tangents and the skinning are written; every
/// other stream (colors and others not understood yet) gets the value of
/// the nearest old vertex. The meshlets are built
/// anew ([`meshlets`]) and must fit in the old index data.
pub fn write_geometry(b: &mut [u8], virtual_size: usize, l: &Layout, new: &NewGeometry) -> Result<Written, String> {
    let n = new.positions.len();
    if new.uvs.iter().any(|u| !u.is_empty() && u.len() != n) || (!new.normals.is_empty() && new.normals.len() != n) || new.joints.len() != new.weights.len() || (!new.joints.is_empty() && new.joints.len() != n) {
        return Err("vertex attributes of different lengths".into());
    }
    if let Some(t) = new.triangles.iter().flatten().find(|&&i| i as usize >= n) {
        return Err(format!("triangle vertex {t} out of range"));
    }
    let mut writes: Vec<(usize, Vec<u8>)> = Vec::new();
    let written;
    {
        let r = Res { b, virt_end: virtual_size.min(b.len()), phys: virtual_size & !0xf };
        let vd = l.vertices;
        // The vertex data's size: u32s, at 8 in the vertex buffer.
        let total = r.u32(l.vertex_buffer + 8).ok_or("invalid vertex buffer")? as usize * 4;
        // Streams in data order: (slot, offset, format).
        let mut streams: Vec<(usize, usize, u32)> = l.slots.iter().enumerate().filter_map(|(k, &v)| stream_slot(v).map(|(o, f)| (k, o, f))).collect();
        streams.sort_by_key(|s| s.1);
        let &(_, pos_off, pos_fmt) = streams.iter().find(|s| s.0 == 0).ok_or("geometry without positions")?;
        let pos_size = match pos_fmt {
            0x42 => 8,
            0x63 => 12,
            f => return Err(format!("position format {f:#x} not supported yet")),
        };
        let next = streams.iter().map(|s| s.1).find(|&o| o > pos_off).unwrap_or(total);
        let room = (next - pos_off) / pos_size;
        if n > room {
            return Err(format!("{n} vertices, room for {room}"));
        }
        // (slot, data offset, bytes per vertex, format).
        let sizes: Vec<(usize, usize, usize, u32)> = streams
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let end = streams.get(i + 1).map_or(total, |t| t.1);
                (s.0, vd + s.1, (end - s.1) / room, s.2)
            })
            .collect();
        let old = read_positions(&r, vd + pos_off, pos_fmt, room)?;
        let bounds_of = |ps: &[[f32; 3]]| {
            ps.iter().fold(([f32::MAX; 3], [f32::MIN; 3]), |(mut lo, mut hi), p| {
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
                (lo, hi)
            })
        };
        // The nearest old vertex of each new one.
        let grid = Grid::new(&old);
        // At a seam several old vertices share a place: take the one whose
        // texture coordinates and skinning match best.
        let old_uv: Vec<[f32; 2]> = match stream_slot(l.slots[3]).map(|(o, f)| (vd + o, f)) {
            Some((at, 0x28)) => (0..room).map(|i| [0, 2].map(|o| r.u16(at + 4 * i + o).unwrap_or(0) as i16 as f32 / 8192.)).collect(),
            Some((at, 0x42)) => (0..room).map(|i| [0, 4].map(|o| r.f32(at + 8 * i + o).unwrap_or(0.))).collect(),
            _ => Vec::new(),
        };
        let old_w: Vec<u32> = match l.slots[6] >> 7 {
            0 => Vec::new(),
            o => (0..room).map(|i| r.u32(vd + o as usize + 4 * i).unwrap_or(0)).collect(),
        };
        let old_n: Vec<[f32; 3]> = match l.slots[2] {
            v if stream_slot(v).is_some_and(|s| s.1 == 0x21) => (0..room).map(|i| oct_decode(r.u32(vd + (v >> 9 << 2) as usize + 4 * i).unwrap_or(0))).collect(),
            _ => Vec::new(),
        };
        let nearest: Vec<usize> = (0..n)
            .map(|i| {
                grid.nearest(&old, new.positions[i], |o| {
                    let nd = match (new.normals.get(i), old_n.get(o)) {
                        (Some(a), Some(b)) => 1. - (a[0] * b[0] + a[1] * b[1] + a[2] * b[2]),
                        _ => 0.,
                    };
                    let uv = match (new.uvs[0].get(i), old_uv.get(o)) {
                        (Some(a), Some(b)) => (a[0] - b[0]).abs() + (a[1] - b[1]).abs(),
                        _ => 0.,
                    };
                    let w = match (new.weights.get(i), old_w.get(o)) {
                        (Some(a), Some(&b)) => {
                            let mut a = *a;
                            a.sort_by(|x, y| y.cmp(x));
                            (a[..4] != b.to_le_bytes()) as u8 as f32
                        }
                        _ => 0.,
                    };
                    uv + w + nd
                })
            })
            .collect();
        let fmt_of = |slot: usize| stream_slot(l.slots[slot]).map_or(0, |s| s.1);
        let skin = fmt_of(6) == 0x26 && matches!(fmt_of(8), 0x25 | 0x8c) && !new.joints.is_empty();
        let bones = r.u16(l.geometry + 0x2c).unwrap_or(0);
        if skin && new.joints.iter().zip(&new.weights).any(|(j, w)| j.iter().zip(w).any(|(&j, &w)| w > 0 && j as u16 >= bones.max(1))) {
            return Err(format!("bone number past the geometry's {bones}"));
        }
        // Tangent frames: the stored tangent (slot 18 or 19) follows the
        // texture coordinates four slots before it (14 or 15) and gives a
        // handedness; the first set (slot 3) gives another.
        let frame = |k: usize| (new.normals.len() == n && new.uvs[k].len() == n).then(|| uv_tangents(&new.positions, &new.normals, &new.uvs[k], &new.triangles));
        let tangent_set = if fmt_of(19) == 0x27 && fmt_of(18) != 0x27 { 3 } else { 2 };
        let (frame0, frame2) = (frame(0), frame(tangent_set));
        for &(slot, at, size, fmt) in &sizes {
            if size == 0 {
                continue;
            }
            let mut data = vec![0u8; size * n];
            for i in 0..n {
                let src = at + size * nearest[i];
                data[size * i..size * (i + 1)].copy_from_slice(r.b.get(src..src + size).ok_or("truncated vertex data")?);
            }
            let put = |data: &mut [u8], i: usize, v: &[u8]| data[size * i..size * i + v.len()].copy_from_slice(v);
            match (slot, fmt) {
                (0, 0x42) => {
                    let q = Quantized::at(&r, vd + pos_off)?.fitted(&new.positions);
                    let h = vd + pos_off - 0x20;
                    let mut head = r.b[h..h + 0x20].to_vec();
                    for k in 0..3 {
                        head[4 * k..4 * k + 4].copy_from_slice(&q.min[k].to_le_bytes());
                        head[16 + 4 * k..20 + 4 * k].copy_from_slice(&q.scale[k].to_le_bytes());
                    }
                    writes.push((h, head));
                    for (i, p) in new.positions.iter().enumerate() {
                        put(&mut data, i, &q.encode(*p).to_le_bytes());
                    }
                }
                (0, _) => {
                    for (i, p) in new.positions.iter().enumerate() {
                        let v: Vec<u8> = p.iter().flat_map(|x| x.to_le_bytes()).collect();
                        put(&mut data, i, &v);
                    }
                }
                // Normal: octahedral in bits 0-19, as bit 31 says; bit 30 set
                // when slot 3's tangent frame is right-handed; bits 20-29 are not
                // understood and stay the nearest old vertex's, where they
                // mean the same.
                (2, 0x21) if new.normals.len() == n && size == 4 => {
                    for i in 0..n {
                        let old = u32::from_le_bytes(data[4 * i..4 * i + 4].try_into().unwrap());
                        let rest = if old & OCT_10_BITS != 0 { old & 0x7ff0_0000 } else { 0 };
                        let mut v = OCT_10_BITS | rest | oct_encode(new.normals[i]);
                        if let Some(f) = &frame0 {
                            v = v & !(1 << 30) | ((f[i][3] > 0.) as u32) << 30;
                        }
                        put(&mut data, i, &v.to_le_bytes());
                    }
                }
                // Tangent of slot 14's or 15's frame: 10:10:10 unorm, the
                // top 2 bits set when it is left-handed.
                (18 | 19, 0x27) if frame2.is_some() && size == 4 => {
                    let q = |c: f32| ((c.clamp(-1., 1.) + 1.) / 2. * 1023.).round() as u32;
                    for (i, t) in frame2.iter().flatten().enumerate() {
                        let left = if t[3] < 0. { 0xc000_0000 } else { 0 };
                        put(&mut data, i, &(left | q(t[0]) | q(t[1]) << 10 | q(t[2]) << 20).to_le_bytes());
                    }
                }
                (s, f) if UV_SLOTS.iter().position(|&u| u == s).is_some_and(|k| new.uvs[k].len() == n) => {
                    let k = UV_SLOTS.iter().position(|&u| u == s).unwrap();
                    for (i, uv) in new.uvs[k].iter().enumerate() {
                        match f {
                            0x42 => put(&mut data, i, &[uv[0].to_le_bytes(), uv[1].to_le_bytes()].concat()),
                            0x28 => {
                                // Signed fixed point, 13 fraction bits.
                                let fix = |x: f32| ((x * 8192.).round().clamp(-32768., 32767.) as i16).to_le_bytes();
                                put(&mut data, i, &[fix(uv[0]), fix(uv[1])].concat());
                            }
                            _ => {}
                        }
                    }
                }
                (6..=9, 0x25 | 0x26 | 0x8c) if skin && size == if fmt == 0x8c { 16 } else { 4 } => {
                    let half = if slot == 6 || slot == 8 { 0 } else { 4 };
                    for i in 0..n {
                        // Largest weight first, as the game stores them.
                        let mut pairs: Vec<(u8, u8)> = new.weights[i].iter().copied().zip(new.joints[i].iter().copied()).collect();
                        pairs.sort_by(|a, b| b.0.cmp(&a.0));
                        let q: Vec<u8> = pairs[half..half + 4].iter().map(|p| if slot <= 7 { p.0 } else if p.0 > 0 { p.1 } else { 0 }).collect();
                        if fmt == 0x8c {
                            // The bone number in each u32's low 16 bits.
                            for (k, &j) in q.iter().enumerate() {
                                put(&mut data[4 * k..], i, &[j, 0]);
                            }
                        } else {
                            put(&mut data, i, &q);
                        }
                    }
                }
                _ => {}
            }
            // The stream's unused room is zeroed: it compresses better, and
            // the new stream must not outgrow the old one.
            data.resize(size * room, 0);
            writes.push((at, data));
        }

        // Meshlets.
        let (idata, [nm, nt, nv]) = meshlets(&new.triangles);
        let count = (r.u32(l.index).ok_or("invalid meshlets")? & 0xffff) as usize;
        let old_len = 12 + 16 * count + 4 * r.u32(l.index + 4).unwrap_or(0) as usize + 2 * r.u32(l.index + 8).unwrap_or(0) as usize;
        let index_room = old_len.max(4 * r.u32(l.index_buffer + 8).unwrap_or(0) as usize);
        if idata.len() > index_room {
            return Err(format!("index data {} bytes, room for {index_room}", idata.len()));
        }
        if nm > 0xffff || nt > 0xffff || nv >= 1 << 24 {
            return Err("too many triangles".into());
        }
        let mut padded = idata.clone();
        padded.resize(old_len.max(idata.len()), 0);
        writes.push((l.index, padded));
        let ri = l.index_ref;
        let low = r.u32(ri + 12).unwrap_or(0) & 0xff;
        writes.push((ri + 8, (nm as u16).to_le_bytes().to_vec()));
        writes.push((ri + 10, (nt as u16).to_le_bytes().to_vec()));
        writes.push((ri + 12, (nv << 8 | low).to_le_bytes().to_vec()));
        writes.push((l.index_buffer + 8, ((idata.len().div_ceil(16) * 16 / 4) as u32).to_le_bytes().to_vec()));
        written = Written { vertices: n, room, index_bytes: idata.len(), index_room, bounds: bounds_of(&new.positions), old_bounds: bounds_of(&old) };
    }
    for (at, data) in writes {
        b.get_mut(at..at + data.len()).ok_or("write past the resource")?.copy_from_slice(&data);
    }
    Ok(written)
}

/// A uniform grid over points, for nearest-point queries.
struct Grid {
    lo: [f32; 3],
    cell: f32,
    dim: [usize; 3],
    cells: Vec<Vec<u32>>,
}

impl Grid {
    fn new(points: &[[f32; 3]]) -> Grid {
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for p in points {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        if points.is_empty() {
            (lo, hi) = ([0.; 3], [0.; 3]);
        }
        let ext = [0, 1, 2].map(|k| (hi[k] - lo[k]).max(1e-6));
        let largest = ext.iter().copied().fold(0., f32::max);
        let cell = ((ext[0] * ext[1] * ext[2]) / points.len().max(1) as f32).cbrt().max(largest / 128.).max(1e-6);
        let dim = [0, 1, 2].map(|k| (ext[k] / cell) as usize + 1);
        let mut g = Grid { lo, cell, dim, cells: vec![Vec::new(); dim[0] * dim[1] * dim[2]] };
        for (i, p) in points.iter().enumerate() {
            let c = g.cell_of(*p);
            g.cells[(c[2] * dim[1] + c[1]) * dim[0] + c[0]].push(i as u32);
        }
        g
    }

    fn cell_of(&self, p: [f32; 3]) -> [usize; 3] {
        [0, 1, 2].map(|k| (((p[k] - self.lo[k]) / self.cell).max(0.) as usize).min(self.dim[k] - 1))
    }

    /// The nearest point: rings of cells around `p`'s until one holds a
    /// point, then one more ring (a nearer point can sit just past it).
    /// Points at the same place (seams) are told apart by `tie`, lowest
    /// first.
    fn nearest(&self, points: &[[f32; 3]], p: [f32; 3], tie: impl Fn(usize) -> f32) -> usize {
        let c = self.cell_of(p);
        let d2 = |q: &[f32; 3]| (0..3).map(|k| (q[k] - p[k]) * (q[k] - p[k])).sum::<f32>();
        let (mut best, mut bd, mut bt) = (0usize, f32::MAX, f32::MAX);
        let mut found = None;
        for ring in 0..=self.dim.iter().copied().max().unwrap_or(1) {
            for z in c[2].saturating_sub(ring)..=(c[2] + ring).min(self.dim[2] - 1) {
                for y in c[1].saturating_sub(ring)..=(c[1] + ring).min(self.dim[1] - 1) {
                    for x in c[0].saturating_sub(ring)..=(c[0] + ring).min(self.dim[0] - 1) {
                        if [x.abs_diff(c[0]), y.abs_diff(c[1]), z.abs_diff(c[2])].into_iter().max() != Some(ring) {
                            continue;
                        }
                        for &i in &self.cells[(z * self.dim[1] + y) * self.dim[0] + x] {
                            let d = d2(&points[i as usize]);
                            let same = (d - bd).abs() <= 1e-12 + bd * 1e-6;
                            if d < bd && !same {
                                (best, bd, bt) = (i as usize, d, tie(i as usize));
                            } else if same {
                                let t = tie(i as usize);
                                if t < bt {
                                    (best, bd, bt) = (i as usize, d.min(bd), t);
                                }
                            }
                        }
                    }
                }
            }
            if bd < f32::MAX && found.is_none() {
                found = Some(ring);
            }
            if found.is_some_and(|f| ring > f) {
                break;
            }
        }
        best
    }
}

/// Set on a format 0x21 normal of 10-bit numbers.
const OCT_10_BITS: u32 = 1 << 31;

/// A normal in format 0x21: octahedral, x and y unorm, of 10 bits each where
/// bit 31 is set and of 8 where it is clear, as the game's shaders read it.
/// The bits above them are not understood.
fn oct_decode(v: u32) -> [f32; 3] {
    let bits = if v & OCT_10_BITS != 0 { 10 } else { 8 };
    let max = (1u32 << bits) - 1;
    let un = |v: u32| (v & max) as f32 / max as f32 * 2. - 1.;
    let (x, y) = (un(v), un(v >> bits));
    let z = 1. - x.abs() - y.abs();
    if z < 0. {
        normalize([(1. - y.abs()) * x.signum(), (1. - x.abs()) * y.signum(), z])
    } else {
        normalize([x, y, z])
    }
}

/// The low 20 bits of [`oct_decode`]'s 10-bit kind for `n`.
fn oct_encode(n: [f32; 3]) -> u32 {
    let s = n[0].abs() + n[1].abs() + n[2].abs();
    let (mut x, mut y) = if s > 1e-12 { (n[0] / s, n[1] / s) } else { (0., 0.) };
    if n[2] < 0. {
        (x, y) = ((1. - y.abs()) * x.signum(), (1. - x.abs()) * y.signum());
    }
    let q = |c: f32| ((c.clamp(-1., 1.) + 1.) / 2. * 1023.).round() as u32;
    q(x) | q(y) << 10
}

/// Per-vertex tangents from texture coordinates, made perpendicular to the
/// normals; w is 1 when (normal × tangent) points along the V direction,
/// else -1 (glTF's convention).
fn uv_tangents(positions: &[[f32; 3]], normals: &[[f32; 3]], uvs: &[[f32; 2]], triangles: &[[u32; 3]]) -> Vec<[f32; 4]> {
    let n = positions.len();
    let (mut tan, mut bit) = (vec![[0f32; 3]; n], vec![[0f32; 3]; n]);
    for t in triangles {
        let [i0, i1, i2] = t.map(|i| i as usize);
        let (p0, p1, p2) = (positions[i0], positions[i1], positions[i2]);
        let (t0, t1, t2) = (uvs[i0], uvs[i1], uvs[i2]);
        let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
        let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
        let (du1, dv1, du2, dv2) = (t1[0] - t0[0], t1[1] - t0[1], t2[0] - t0[0], t2[1] - t0[1]);
        let det = du1 * dv2 - du2 * dv1;
        if det.abs() < 1e-12 {
            continue;
        }
        let r = 1. / det;
        for i in [i0, i1, i2] {
            for k in 0..3 {
                tan[i][k] += (e1[k] * dv2 - e2[k] * dv1) * r;
                bit[i][k] += (e2[k] * du1 - e1[k] * du2) * r;
            }
        }
    }
    (0..n)
        .map(|i| {
            let nn = normals[i];
            let t = tan[i];
            let d = t[0] * nn[0] + t[1] * nn[1] + t[2] * nn[2];
            let mut t = [t[0] - nn[0] * d, t[1] - nn[1] * d, t[2] - nn[2] * d];
            if t[0] * t[0] + t[1] * t[1] + t[2] * t[2] < 1e-20 {
                // No texture direction here (flat texture coordinates): any
                // tangent perpendicular to the normal.
                let a = if nn[0].abs() < 0.9 { [1., 0., 0.] } else { [0., 1., 0.] };
                let d = a[0] * nn[0] + a[1] * nn[1] + a[2] * nn[2];
                t = [a[0] - nn[0] * d, a[1] - nn[1] * d, a[2] - nn[2] * d];
            }
            let t = normalize(t);
            let c = [nn[1] * t[2] - nn[2] * t[1], nn[2] * t[0] - nn[0] * t[2], nn[0] * t[1] - nn[1] * t[0]];
            let w = if c[0] * bit[i][0] + c[1] * bit[i][1] + c[2] * bit[i][2] < 0. { -1. } else { 1. };
            [t[0], t[1], t[2], w]
        })
        .collect()
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l > 1e-12 { [v[0] / l, v[1] / l, v[2] / l] } else { [0., 0., 1.] }
}

/// Smooth normals for the vertices from `base` on, from the faces around
/// each (weighted by area); `local` holds the triangles, numbered from `base`.
fn face_normals(mesh: &mut Mesh, base: usize, local: &[u32]) {
    let n = mesh.positions.len() - base;
    let mut acc = vec![[0f32; 3]; n];
    for f in local.chunks(3) {
        let p = |k: usize| mesh.positions[base + f[k] as usize];
        let (a, b, c) = (p(0), p(1), p(2));
        let (u, w) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
        let x = [u[1] * w[2] - u[2] * w[1], u[2] * w[0] - u[0] * w[2], u[0] * w[1] - u[1] * w[0]];
        for &i in f {
            for k in 0..3 {
                acc[i as usize][k] += x[k];
            }
        }
    }
    mesh.normals.extend(acc.into_iter().map(normalize));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A resource with one triangle, built field by field.
    fn triangle() -> Vec<u8> {
        let mut b = vec![0u8; 0x300 + 0x140];
        let mut put = |o: usize, v: &[u8]| b[o..o + v.len()].copy_from_slice(v);
        let ptr = |o: u64| (VIRTUAL + o).to_le_bytes();
        put(0x50, &ptr(0x100)); // models
        put(0x100, &ptr(0x110));
        put(0x108, &1u16.to_le_bytes());
        put(0x110, &ptr(0x120)); // model
        put(0x128, &ptr(0x160)); // geometries
        put(0x130, &1u16.to_le_bytes());
        put(0x140, &ptr(0x170)); // shader numbers
        put(0x170, &7u16.to_le_bytes());
        put(0x160, &ptr(0x180)); // geometry
        put(0x188, &ptr(0x200));
        put(0x1c0, &ptr(0x240));
        put(0x218, &PHYSICAL.to_le_bytes()); // vertex data
        put(0x240, &ptr(0x260));
        put(0x278, &(PHYSICAL + 0x100).to_le_bytes()); // index data
        let p = 0x300;
        put(p, &(0x80u32 << 7 | 0x42).to_le_bytes());
        put(p + 8, &(0x98u32 << 7 | 0x27).to_le_bytes());
        put(p + 12, &(0xa4u32 << 7 | 0x28).to_le_bytes());
        // Position header: min (1, 2, 3), axis order 2, scale (0.5, 0.5, 0.25).
        for (k, f) in [1f32, 2., 3.].into_iter().enumerate() {
            put(p + 0x60 + 4 * k, &f.to_le_bytes());
        }
        put(p + 0x6c, &2u32.to_le_bytes());
        for (k, f) in [0.5f32, 0.5, 0.25].into_iter().enumerate() {
            put(p + 0x70 + 4 * k, &f.to_le_bytes());
        }
        // (0, 0, 0), (a0 = 2, 0, 0), (0, a1 = 0x104, a2 = 8).
        put(p + 0x88, &(2u64 << 8).to_le_bytes());
        put(p + 0x90, &(0x04u64 | 0x01 << 32 | 8 << 48).to_le_bytes());
        for i in 0..3 {
            put(p + 0x98 + 4 * i, &0x3ff8_0200u32.to_le_bytes()); // +z
            put(p + 0xa4 + 4 * i, &(0x2000u32 << 16).to_le_bytes()); // (0, 1)
        }
        let q = p + 0x100;
        put(q, &0x8000_0001u32.to_le_bytes());
        put(q + 4, &1u32.to_le_bytes());
        put(q + 8, &3u32.to_le_bytes());
        put(q + 12, &2u32.to_le_bytes()); // 3 vertices, 1 triangle
        put(q + 28, &(2u32 | 1 << 7).to_le_bytes()); // corners 2, 1, 0
        for (i, v) in [0u16, 1, 2].into_iter().enumerate() {
            put(q + 32 + 2 * i, &v.to_le_bytes());
        }
        b
    }

    /// Glass that absorbs green and blue passes red light alone.
    #[test]
    fn vertices_tell_the_bone_they_follow() {
        // Two geometries: a skinned one (vertices 0 to 2), and one without
        // (3 to 5), each with its numbers.
        let layout = |at: u32| {
            let mut slots = [0; 24];
            slots[17] = at << 7 | 0x42;
            Layout { drawable: 0, skeleton: 0, model: 0, geometry: 0, vertex_buffer: 0, index_ref: 0, index_buffer: 0, vertices: 0, index: 0, slots }
        };
        let mut b = vec![0u8; 8];
        for number in [5u16, 5, 6, 0x8000 | 9, 5, 7] {
            b.extend(number.to_le_bytes());
            b.extend([0; 6]);
        }
        let joint = |j| [j, 0, 0, 0, 0, 0, 0, 0];
        let part = |start| Part { start, count: 3, shader: 0, bones: 0 };
        let mesh = Mesh {
            positions: vec![[0.; 3]; 6],
            indices: (0..6).collect(),
            parts: vec![part(0), part(3)],
            joints: [2, 2, 4, 0, 0, 0].map(joint).to_vec(),
            weights: [255, 255, 255, 0, 0, 0].map(joint).to_vec(),
            ..Default::default()
        };
        // A bone by its number, one by its cell, and a cell nothing tells of.
        assert_eq!(vertex_bones(&b, &[layout(8), layout(32)], &mesh), [2, 2, 4, 9, 2, NO_BONE]);
        assert!(vertex_bones(&b, &[layout(8)], &mesh).is_empty());
    }

    #[test]
    fn glass_passes_what_it_does_not_absorb() {
        let mut palette = vec![0u8; 4 * 2 * 4];
        palette[4 * 5..4 * 5 + 3].copy_from_slice(&[0, 255, 255]);
        let glass = Glass { palette: 1, scattering: [1.0; 3], absorption: [1500.0; 3], thickness: 0.002 };
        assert_eq!(glass.light(&palette, [63, 0, 0], None), ([1.0; 3], [0.0; 3]));
        let (passed, scattered) = glass.light(&palette, [255, 0, 0], None);
        assert_eq!((passed[0], scattered), (1.0, [0.0; 3]));
        assert!((passed[1] - (-3.0f32).exp()).abs() < 1e-5 && passed[1] == passed[2]);
        // Halfway to the pair's other row, the palette's colour halves.
        assert!((glass.light(&palette, [255, 128, 0], None).0[1] - (-1.5f32).exp()).abs() < 0.01);
        assert_eq!(glass.light(&[], [0; 3], None).0, [1.0; 3]);
        // A tint takes the palette's place.
        let passed = glass.light(&palette, [255, 0, 0], Some([255, 0, 0])).0;
        assert!((passed[0] - (-3.0f32).exp()).abs() < 1e-5 && passed[1..] == [1.0; 2]);
    }

    #[test]
    fn decodes_a_triangle() {
        let m = drawable(&triangle(), 0x30b).unwrap();
        assert_eq!(m.positions, vec![[1., 2., 3.], [2., 2., 3.], [1., 2. + 0x104 as f32 * 0.5, 5.]]);
        assert_eq!(m.indices, vec![2, 1, 0]);
        assert_eq!(m.parts.len(), 1);
        assert_eq!(m.parts[0].shader, 7);
        assert!(m.normals.iter().all(|n| n[2] > 0.99));
        assert_eq!(m.uvs[0], [0., 1.]);
    }

    #[test]
    fn rejects_junk() {
        assert!(drawable(&[0u8; 0x100], 0x100).is_err());
        assert!(fragment(&[0u8; 0x100], 0x100).is_err());
    }
    #[test]
    fn meshlets_round_trip() {
        // A strip of 300 triangles over 302 vertices: needs several meshlets.
        let tris: Vec<[u32; 3]> = (0..300u32).map(|i| [i, i + 1, i + 2]).collect();
        let (d, [n, t, v]) = meshlets(&tris);
        assert_eq!(t, 300);
        assert!(n >= 3);
        let u32_at = |o: usize| u32::from_le_bytes(d[o..o + 4].try_into().unwrap());
        assert_eq!(u32_at(0), 0x8000_0000 | n);
        let (tri_at, vert_at) = (12 + 16 * n as usize, 12 + 16 * n as usize + 4 * t as usize);
        assert_eq!(d.len(), vert_at + 2 * v as usize);
        let mut back = Vec::new();
        for k in 0..n as usize {
            let w = u32_at(12 + 16 * k);
            let (nv, nt) = ((w & 0x7f) as usize + 1, ((w >> 7) & 0x7f) as usize + 1);
            let v0 = u16::from_le_bytes(d[16 + 16 * k..18 + 16 * k].try_into().unwrap()) as usize;
            let t0 = u16::from_le_bytes(d[18 + 16 * k..20 + 16 * k].try_into().unwrap()) as usize;
            for t in t0..t0 + nt {
                let p = u32_at(tri_at + 4 * t);
                let c = [p & 0x7f, (p >> 7) & 0x7f, (p >> 14) & 0x7f].map(|c| {
                    assert!((c as usize) < nv);
                    u16::from_le_bytes(d[vert_at + 2 * (v0 + c as usize)..vert_at + 2 * (v0 + c as usize) + 2].try_into().unwrap()) as u32
                });
                back.push(c);
            }
        }
        assert_eq!(back, tris);
    }

    #[test]
    fn repairs_normals_that_face_away() {
        let mut m = Mesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            normals: vec![[0., 0., 1.], [0., 0., -1.], [0.3, 0., 0.95]],
            indices: vec![0, 1, 2],
            ..Default::default()
        };
        assert_eq!(m.repair_normals(), 1);
        assert_eq!(m.normals[1], [0., 0., 1.]);
        assert_eq!(m.normals[2], [0.3, 0., 0.95]);
    }

    #[test]
    fn normals_round_trip() {
        for n in [[0., 0., 1.], [0., 0., -1.], [0.6, -0.8, 0.], [0.3, 0.5, -0.81], [-0.7, -0.1, 0.7]] {
            let n = normalize(n);
            let d = oct_decode(OCT_10_BITS | oct_encode(n));
            assert!(n.iter().zip(&d).map(|(a, b)| a * b).sum::<f32>() > 0.999, "{n:?} -> {d:?}");
            assert_eq!(oct_encode(d), oct_encode(n));
        }
        // Bit 31 clear: 8-bit numbers, whatever the bits above them.
        assert!(oct_decode(0x7fff_8080)[2] > 0.999);
        assert!(oct_decode(0x1234_80ff)[0] > 0.999);
        assert!(oct_decode(0x4321_0080)[1] < -0.999);
    }

    #[test]
    fn weld_merges_split_corners() {
        // A quad whose shared corners were split with normals 0.5 degrees apart.
        let tilt = 0.5f32.to_radians();
        let mut g = NewGeometry {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 0., 0.], [1., 1., 0.], [0., 1., 0.]],
            normals: vec![[0., 0., 1.], [0., 0., 1.], [0., 0., 1.], [tilt.sin(), 0., tilt.cos()], [0., tilt.sin(), tilt.cos()], [0., 0., 1.]],
            triangles: vec![[0, 1, 2], [3, 4, 5]],
            ..Default::default()
        };
        let mut far = g.clone();
        assert_eq!(g.weld(1.), 2);
        assert_eq!(g.positions.len(), 4);
        assert_eq!(g.triangles, vec![[0, 1, 2], [0, 2, 3]]);
        assert_eq!(far.weld(0.1), 0);
    }

    #[test]
    fn positions_round_trip() {
        let pts = [[-1.5, 0.25, 3.], [2., -0.75, 0.5], [0.1, 0.2, 1.7]];
        for axes in [[0, 1, 2], [2, 1, 0], [2, 0, 1]] {
            let q = Quantized { min: [0.; 3], scale: [1.; 3], axes }.fitted(&pts);
            for p in pts {
                let d = q.decode(q.encode(p));
                assert!((0..3).all(|k| (d[k] - p[k]).abs() < 1e-3), "{p:?} -> {d:?}");
            }
        }
    }

    #[test]
    fn emissive_extracts_texture_color_and_intensity() {
        let mat = Material {
            cutout: false, slot_paint: None,
            decoration_atlases: Vec::new(),
            decoration_uvs: Vec::new(),
            double_sided: false,
            lines: false,
            sign: None,
            textures: vec![0x1111, 0x77ef_2b3d_b816_c966],
            texture_parameters: vec![0xc8e8_c282, 0x8e0d_63ee],
            constants: vec![
                (0x5eeb_ed48, vec![15000.0f32.to_bits()]),
                (0x7ab0_fd74, vec![0.42f32.to_bits(), 0.85f32.to_bits(), 1.0f32.to_bits()]),
            ],
            base_color_slots: vec![0],
            render_bucket: 1,
            shader_hash: 0xf119_f925,
            map_palette: Vec::new(),
            tint: None, surface: None, clear: false,
        };
        let em = mat.emissive().expect("emissive layer");
        assert_eq!(em.texture, 0x77ef_2b3d_b816_c966);
        assert!((em.intensity - 15000.0).abs() < 1e-3);
        assert!((em.color[0] - 0.42).abs() < 1e-3 && (em.color[2] - 1.0).abs() < 1e-3);
    }
}
