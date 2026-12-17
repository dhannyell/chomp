//! What an exported character takes from its outfit: the colours, metal and
//! grown hair the renderer works out as it draws, made into what a .glb holds.

use super::*;
use chomp_render::{DetailAtlas, GarmentRegions, HairStrand, Image, WorldTexture, WorldTextureData};

/// An export of a character as the preview shows it, not as its parts are
/// stored: the outfit it wears and whose it is.
pub(super) struct AsShown {
    pub character: usize,
    pub selected: Option<(u32, u32)>,
    pub parts: Vec<(Vec<u32>, Look)>,
}

/// What the preview does not draw of a picture, 0 to 1.
pub(super) const CUTOFF: f32 = 0.35;

fn texels(t: &WorldTexture) -> Option<&[u8]> {
    match &t.data {
        WorldTextureData::Rgba(rgba) if rgba.len() == t.width as usize * t.height as usize * 4 => Some(rgba),
        _ => None,
    }
}

/// A texture of a garment, where `uv` of the garment falls on it through its
/// own UV's rows, averaged over a texel of a picture of the garment `size`
/// large. `without` where there is none.
fn cloth_texture(atlas: Option<&DetailAtlas>, (layer, rows): (i32, [[f32; 3]; 2]), uv: [f32; 2], size: [f32; 2], without: [f32; 4]) -> [f32; 4] {
    let Some((atlas, layer)) = atlas.zip(usize::try_from(layer).ok()) else { return without };
    let step = |k: usize| rows[0][k].hypot(rows[1][k]) / size[k] * atlas.width as f32;
    let uv = rows.map(|r| r[0] * uv[0] + r[1] * uv[1] + r[2]);
    let level = step(0).max(step(1)).max(1.0).log2().min((atlas.mips.len() - 1) as f32);
    let at = |mip: usize| {
        let side = (atlas.width as usize >> mip).max(1);
        let plane = &atlas.mips[mip][layer * side * side * 4..];
        let [x, y] = uv.map(|c| c.rem_euclid(1.0) * side as f32 - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let texel = |i: f32, j: f32| {
            let [i, j] = [i, j].map(|c| (c as isize).rem_euclid(side as isize) as usize);
            let at = (j * side + i) * 4;
            std::array::from_fn::<f32, 4, _>(|c| f32::from(plane[at + c]) / 255.0)
        };
        let row = |j: f32| mix(texel(x0, j), texel(x0 + 1.0, j), fx);
        mix(row(y0), row(y0 + 1.0), fy)
    };
    let low = level as usize;
    mix(at(low), at((low + 1).min(atlas.mips.len() - 1)), level - low as f32)
}

fn mix<const N: usize>(a: [f32; N], b: [f32; N], t: f32) -> [f32; N] {
    std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t)
}

/// A tiling picture's red, green and blue at `uv`, between its texels.
fn smooth(texels: &[u8], width: usize, height: usize, uv: [f32; 2]) -> [f32; 3] {
    let (x, y) = (uv[0] * width as f32 - 0.5, uv[1] * height as f32 - 0.5);
    let at = |dx: isize, dy: isize| {
        let i = (x.floor() as isize + dx).rem_euclid(width as isize) as usize;
        let j = (y.floor() as isize + dy).rem_euclid(height as isize) as usize;
        std::array::from_fn::<f32, 3, _>(|c| f32::from(texels[(j * width + i) * 4 + c]) / 255.0)
    };
    let (fx, fy) = (x - x.floor(), y - y.floor());
    mix(mix(at(0, 0), at(1, 0), fx), mix(at(0, 1), at(1, 1), fx), fy)
}

/// The shade of a colour the threads' tone picks (`cloth_tone`).
fn cloth_tone(c: &[f32; 4], tone: f32) -> [f32; 3] {
    let [dark, plain, light] = chomp_vfs::palettes::tones([c[0], c[1], c[2]]);
    if tone < 0.5 { mix(dark, plain, 2.0 * tone) } else { mix(plain, light, 2.0 * tone - 1.0) }
}

/// The region an ID map's red names.
fn region(red: u8) -> usize {
    (usize::from(red) * 63 / 255).min(chomp_vfs::palettes::REGIONS - 1)
}

/// A garment's colours by region as one picture, by the renderer's rule
/// (`garment_cloth`), at most `side` wide: a weave finer than its texels is
/// averaged. `base` gives its alpha, `own` its wash, seams and mottle.
pub(super) fn garment_picture(garment: &GarmentRegions, own: Option<&WorldTexture>, base: Option<&Image>, side: u32) -> Option<Image> {
    use rayon::prelude::*;
    let map = &garment.id_map;
    let ids = texels(map)?;
    let (mut width, mut height) = (map.width, map.height);
    if garment.textures.is_some() {
        while width.max(height) * 2 <= side {
            (width, height) = (width * 2, height * 2);
        }
    }
    let size = [width as f32, height as f32];
    let own = own.and_then(|t| Some((t, texels(t)?)));
    let textures = garment.textures.as_deref();
    let srgb = |c: f32| if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    let mut rgba = vec![255u8; width as usize * height as usize * 4];
    rgba.par_chunks_exact_mut(width as usize * 4).enumerate().for_each(|(y, row)| {
        for (x, px) in row.chunks_exact_mut(4).enumerate() {
            let uv = [(x as f32 + 0.5) / size[0], (y as f32 + 0.5) / size[1]];
            let nearest = |w: u32, h: u32| ((uv[1] * h as f32) as usize * w as usize + (uv[0] * w as f32) as usize) * 4;
            let id = ids[nearest(map.width, map.height)];
            let r = &garment.regions[region(id)];
            let tone = cloth_texture(textures, r.threads, uv, size, [0.5; 4])[1];
            let mut colour = mix([tone; 3], cloth_tone(&r.colour, tone), r.colour[3]);
            let wear = &r.wear;
            let own = own.map(|(t, texels)| smooth(texels, t.width as usize, t.height as usize, uv));
            let mut faded = mix([tone; 3], cloth_tone(&wear.colour, tone), wear.colour[3]);
            for (&(layer, rows, turned, yarn), pale) in r.yarns.iter().zip(&wear.yarns).filter(|y| y.0.0 >= 0) {
                let mask = cloth_texture(textures, (layer, rows), uv, size, [0.0; 4]);
                colour = if r.printed {
                    let over = [0, 1, 2].map(|k| {
                        let ink = linear_part(mask[k]);
                        if tone < 0.5 { 2.0 * tone * ink } else { 1.0 - 2.0 * (1.0 - tone) * (1.0 - ink) }
                    });
                    mix(colour, over, (mask[3] * yarn[3]).clamp(0.0, 1.0))
                } else {
                    let shown = if turned { 1.0 - mask[0] } else { mask[0] };
                    faded = mix(faded, cloth_tone(pale, tone), pale[3] * shown);
                    mix(colour, cloth_tone(&yarn, tone), yarn[3] * shown)
                };
            }
            if let Some([red, g, b]) = own {
                if !r.printed && wear.colour[3] > 0.0 {
                    colour = mix(colour, faded, (red * wear.wash).clamp(0.0, 1.0));
                }
                let [seams, contrast, level] = wear.seams;
                let cut = 0.5 * (2.0 * g.min(1.0 - g)).powf(contrast);
                let g = linear_part(if g < 0.5 { cut } else { 1.0 - cut });
                let over = colour.map(|c| if c < level { c * g / level.max(1e-4) } else { 1.0 - (1.0 - c) * (1.0 - g) / (1.0 - level).max(1e-4) });
                colour = mix(colour, over, seams);
                let [mottle, level] = wear.mottle;
                colour = mix(colour, colour.map(|c| (c + 2.0 * (b - level)).clamp(0.0, 1.0)), mottle);
            }
            for k in 0..3 {
                px[k] = (srgb(colour[k].max(0.0)) * 255.0).round().min(255.0) as u8;
            }
            if let Some(base) = base {
                px[3] = base.rgba[nearest(base.width, base.height) + 3];
            }
        }
    });
    Some(Image { width, height, rgba })
}

/// Whether a plain character material's PBR map has metal in it.
pub(super) fn has_metal(map: &Image) -> bool {
    map.rgba.chunks_exact(4).filter(|p| p[0] > 127).count() * 16 > map.rgba.len() / 4
}

/// A plain character material's metal and roughness as glTF has them
/// (roughness in green, metal in blue), from its PBR map; a piece of
/// jewellery without one is metal all the same (see [`metal`]).
pub(super) fn metal_picture(map: Option<Image>, layer: u32) -> Option<Image> {
    match map {
        Some(mut map) if has_metal(&map) => {
            map.rgba.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&[0, p[1], p[0], 255]));
            Some(map)
        }
        None if JEWELLERY.contains(&layer) => Some(Image { width: 1, height: 1, rgba: vec![0, USUAL_ROUGHNESS, 255, 255] }),
        _ => None,
    }
}

/// A picture as PNG.
pub(super) fn png(image: &Image) -> Option<Vec<u8>> {
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_raw(image.width, image.height, image.rgba.clone())?)
        .write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(png.into_inner())
}

/// The hair of a character as the preview grows it, as ribbons: of its head's
/// a share of the strands, wider for it, as the renderer draws hair from
/// afar. Each
/// strand moves with the skin under its root: `joints` are `meshes`'s.
/// `skins` tells which meshes are the body's own;
/// `textures` are the meshes' colour pictures, one after the other;
/// `skin_moves`, where the body's shape took its skin.
pub(super) fn grown_hair(
    lib: &Library,
    parts: &[(Vec<u32>, Look)],
    meshes: &[chomp_vfs::mesh::Mesh],
    skins: &[bool],
    joints: &[Option<Vec<[u16; 8]>>],
    textures: &[Option<Arc<Image>>],
    skin_moves: &[([f32; 3], Option<glam::Mat4>)],
) -> Option<(chomp_vfs::mesh::Mesh, Vec<[u16; 8]>)> {
    /// The strands written: all that are drawn are millions of triangles.
    const WRITTEN: usize = 150_000;
    let (head, body) = character_grooms_split(lib, parts);
    let colours = groom_colours(lib, parts);
    let skin = parts.iter().any(|p| p.1.fur).then(|| Skin::of(meshes));
    let worn: Vec<_> = if skin.is_some() || head.is_empty() { Vec::new() } else { meshes.iter().map(|m| (m.positions.clone(), m.indices.clone())).collect() };
    let mut m = chomp_vfs::mesh::Mesh::default();
    let mut bones = Vec::new();
    for (head, body) in [(&head[..], &[][..]), (&[], &body[..])] {
        let Some((mut hair, grooms)) = gpu_hair_and_grooms(lib, head, body, &colours, HAIR_STRANDS, 0) else { continue };
        if let Some(skin) = &skin {
            skin.colour(&mut hair, &grooms, textures);
        }
        follow_skin(&mut hair, skin_moves);
        under_headwear(&mut hair, &worn, skins, &grooms);
        let all = hair.strands.len();
        hair.strands.truncate(WRITTEN);
        let widen = (all as f32 / hair.strands.len() as f32).sqrt();
        add_ribbons(&mut m, &mut bones, &hair, widen, meshes, joints)?;
    }
    m.parts = vec![chomp_vfs::mesh::Part { start: 0, count: m.indices.len() as u32, shader: 0, bones: 0 }];
    let mut strands = chomp_vfs::mesh::Material::default();
    strands.tint = Some([255; 3]);
    strands.double_sided = true;
    m.materials = vec![strands];
    (!m.indices.is_empty()).then_some((m, bones))
}

/// A strand's points without those that lie on the line between their
/// neighbours, but for what is far thinner than a hair is drawn.
fn bends(points: &[[f32; 4]]) -> Vec<[f32; 4]> {
    const OFF: f32 = 0.0001;
    let at = |k: usize| glam::Vec3::from_slice(&points[k][..3]);
    let mut kept = vec![points[0]];
    let mut from = 0;
    for next in 2..points.len() {
        let (a, along) = (at(from), at(next) - at(from));
        let far = (from + 1..next).any(|k| {
            let t = ((at(k) - a).dot(along) / along.length_squared().max(1e-12)).clamp(0.0, 1.0);
            at(k).distance(a + along * t) > OFF
        });
        if far {
            from = next - 1;
            kept.push(points[from]);
        }
    }
    kept.push(points[points.len() - 1]);
    kept
}

/// Adds `hair`'s strands to `m` as ribbons `widen` times as wide, with the
/// joints of their vertices.
fn add_ribbons(
    m: &mut chomp_vfs::mesh::Mesh,
    bones: &mut Vec<[u16; 8]>,
    hair: &chomp_render::Hair,
    widen: f32,
    meshes: &[chomp_vfs::mesh::Mesh],
    joints: &[Option<Vec<[u16; 8]>>],
) -> Option<()> {
    use rayon::prelude::*;
    // What skinned vertex each guide grows by.
    let vertices: Vec<(glam::Vec3, usize, usize)> = meshes.iter().enumerate().filter(|(k, _)| joints.get(*k).is_some_and(Option::is_some))
        .flat_map(|(k, m)| m.positions.iter().enumerate().map(move |(v, p)| (glam::Vec3::from(*p), k, v)))
        .filter(|&(_, k, v)| meshes[k].weights[v].iter().any(|&w| w > 0)).collect();
    let main = |s: &HairStrand| s.corners[(0..3).max_by(|&a, &b| s.weights[a].total_cmp(&s.weights[b])).unwrap_or(0)];
    let mut guides: Vec<(u32, u32)> = hair.strands.iter().map(|s| (s.groom, main(s))).collect();
    guides.sort_unstable();
    guides.dedup();
    let held: HashMap<(u32, u32), ([u16; 8], [u8; 8])> = guides.par_iter().filter_map(|&(groom, guide)| {
        let g = &hair.grooms[groom as usize];
        let [x, y, z, _] = *hair.guides.get((g.first + guide * g.per_guide) as usize)?;
        let root = glam::Vec3::new(x, y, z);
        let &(_, k, v) = vertices.iter().min_by(|a, b| a.0.distance_squared(root).total_cmp(&b.0.distance_squared(root)))?;
        Some(((groom, guide), (joints[k].as_ref()?[v], meshes[k].weights[v])))
    }).collect();
    let (per, points) = chomp_render::grow_hair(hair).ok()?;
    for (s, points) in hair.strands.iter().zip(points.chunks_exact(per)) {
        let g = &hair.grooms[s.groom as usize];
        // The tip repeats to the end.
        let n = (1..per).take_while(|&k| points[k] != points[k - 1]).count() + 1;
        if n < 2 {
            continue;
        }
        let points = bends(&points[..n]);
        let n = points.len();
        let at = |k: usize| glam::Vec3::from_slice(&points[k][..3]);
        let fibre = g.thickness[(s.shade & 3) as usize];
        let width = if fibre > 0.0 { fibre } else { g.width } * widen;
        let first = m.positions.len() as u32;
        let (joint, weight) = held.get(&(s.groom, main(s))).copied().unwrap_or_default();
        for k in 0..n {
            let along = at((k + 1).min(n - 1)) - at(k.saturating_sub(1));
            let out = (at(k) - glam::Vec3::from(g.centre)).normalize_or_zero();
            let side = along.cross(out).normalize_or_zero();
            let v = k as f32 / (n - 1) as f32;
            let half = width * 0.5 * (1.0 - 0.7 * v);
            let [r, green, b, _] = points[k][3].to_bits().to_le_bytes();
            for sign in [-1.0, 1.0] {
                m.positions.push((at(k) + side * sign * half).to_array());
                m.normals.push((out + side * sign * 0.42).normalize_or_zero().to_array());
                m.uvs.push([(sign + 1.0) * 0.5, v]);
                m.world_tints.push([r, green, b, 255]);
                m.weights.push(weight);
                bones.push(joint);
            }
        }
        for k in 0..n as u32 - 1 {
            let a = first + 2 * k;
            m.indices.extend([a, a + 1, a + 2, a + 1, a + 3, a + 2]);
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_garment_takes_its_regions_colours() {
        // Two regions: one plain, one with yarns of another colour.
        let id_map = Arc::new(WorldTexture::from_image(Image { width: 2, height: 1, rgba: vec![0, 0, 0, 255, 5, 0, 0, 255] }));
        assert_eq!((region(0), region(5), region(255)), (0, 1, 7));
        let mut regions = [chomp_render::GarmentRegion::default(); 8];
        regions[0].colour = linear(0xff10_2030);
        regions[1].colour = linear(0xff00_ff00);
        let rows = [[1., 0., 0.], [0., 1., 0.]];
        regions[1].yarns[2] = (0, rows, false, [0., 0., 1., 1.]);
        let textures = Some(Arc::new(DetailAtlas { width: 1, height: 1, layers: 1, mips: vec![vec![255, 0, 0, 255]] }));
        let mut garment = GarmentRegions { id_map, textures, regions };
        let base = Image { width: 1, height: 1, rgba: vec![9, 9, 9, 40] };
        let made = garment_picture(&garment, None, Some(&base), 2).unwrap();
        assert_eq!((made.width, made.height), (2, 1));
        // Its own colour where nothing is woven, the yarns' over the other.
        assert_eq!(made.rgba, [0x10, 0x20, 0x30, 40, 0, 0, 255, 40]);
        // Turned over, the mask hides them.
        garment.regions[1].yarns[2].2 = true;
        assert_eq!(garment_picture(&garment, None, Some(&base), 2).unwrap().rgba[4..], [0, 255, 0, 40]);
        // Threads of no tone leave a tenth of the colour.
        garment.regions[1].threads = (0, rows);
        let dark = garment_picture(&garment, None, None, 2).unwrap().rgba;
        assert_eq!(dark[4..], [0, 89, 0, 255]);
        // Its own detail: a seam darkens the cloth, red shows it washed out.
        garment.regions[1].threads.0 = -1;
        garment.regions[1].wear = chomp_render::GarmentWear { seams: [1.0, 1.0, linear_part(0.5)], mottle: [0.0, 0.5], wash: 1.0, colour: [0.0, 0.0, 1.0, 1.0], yarns: [[0.0; 4]; 4] };
        let own = |rgb: [u8; 3]| WorldTexture::from_image(Image { width: 1, height: 1, rgba: vec![rgb[0], rgb[1], rgb[2], 255] });
        let at = |rgb| garment_picture(&garment, Some(&own(rgb)), None, 2).unwrap().rgba[4..7].to_vec();
        let (plain, washed) = (at([0, 128, 128]), at([255, 128, 128]));
        assert!(plain[1] > 250 && plain[2] < 10, "{plain:?}");
        assert!(washed[2] > 250 && washed[1] < 10, "{washed:?}");
    }

    #[test]
    fn a_strand_keeps_its_bends() {
        let strand = [[0., 0., 0., 1.], [1., 0., 0., 2.], [2., 0., 0., 3.], [2., 1., 0., 4.], [2., 2., 0., 5.]];
        assert_eq!(bends(&strand), [strand[0], strand[2], strand[4]]);
        assert_eq!(bends(&strand[..2]), strand[..2]);
    }

    #[test]
    fn metal_is_told_from_the_rest() {
        let map = |r| Image { width: 1, height: 1, rgba: vec![r, 60, 7, 9] };
        assert_eq!(metal_picture(Some(map(255)), 0).unwrap().rgba, [0, 60, 255, 255]);
        assert!(metal_picture(Some(map(0)), 0).is_none());
        assert!(metal_picture(None, 0).is_none());
        assert_eq!(metal_picture(None, 8).unwrap().rgba, [0, USUAL_ROUGHNESS, 255, 255]);
    }
}
