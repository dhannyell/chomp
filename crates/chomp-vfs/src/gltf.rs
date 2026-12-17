//! A [`Mesh`] as binary glTF 2.0 (.glb), for Blender and other tools.
//!
//! The game is Z-up and glTF is Y-up: (x, y, z) becomes (x, z, -y). Each
//! geometry is one primitive. A skinned mesh gets a skin of joints `b0`,
//! `b1`, ... named by the game's bone numbers, under a root `skeleton`;
//! each joint sits where the vertices it moves are (their weighted mean),
//! since the drawable carries no bind pose. The bone numbers survive the
//! round trip as the joints' names (and Blender's vertex group names).

use crate::mesh::Mesh;
use std::fmt::Write;

fn y_up(p: [f32; 3]) -> [f32; 3] {
    [p[0], p[2], -p[1]]
}

/// Repair imported normals that point away from every incident face in a
/// locally smooth patch. Leave hard edges, seams and ambiguous corners alone.
fn export_normals(mesh: &Mesh) -> Vec<[f32; 3]> {
    use glam::Vec3;

    let mut area_sum = vec![Vec3::ZERO; mesh.positions.len()];
    let mut incident = vec![0u32; mesh.positions.len()];
    let mut opposed = vec![true; mesh.positions.len()];
    let mut faces = Vec::with_capacity(mesh.indices.len() / 3);

    for triangle in mesh.indices.chunks_exact(3) {
        let ids = [triangle[0], triangle[1], triangle[2]].map(|i| i as usize);
        let [a, b, c] = ids.map(|i| Vec3::from(mesh.positions[i]));
        let cross = (b - a).cross(c - a);
        let Some(normal) = cross.try_normalize() else { continue };
        faces.push((ids, normal));
        for i in ids {
            area_sum[i] += cross;
            incident[i] += 1;
            opposed[i] &= normal.dot(Vec3::from(mesh.normals[i])) < 0.;
        }
    }

    let reference: Vec<_> = area_sum.into_iter().map(Vec3::normalize_or_zero).collect();
    for (ids, normal) in faces {
        for i in ids {
            let agreement = if incident[i] == 2 { 0.95 } else { 0.7 };
            opposed[i] &= normal.dot(reference[i]) > agreement;
        }
    }
    mesh.normals.iter().enumerate().map(|(i, &original)| {
        if incident[i] >= 2 && opposed[i] {
            reference[i].to_array()
        } else {
            original
        }
    }).collect()
}

/// Assemble pieces in selection order. The first piece owns coincident
/// surfaces. Match oriented triangles at 10 micrometre precision.
pub fn assemble(pieces: Vec<Mesh>) -> Result<Mesh, String> {
    use std::collections::HashSet;
    let face_key = |positions: &[[f32; 3]], triangle: &[u32]| {
        let point = |i: u32| positions[i as usize].map(|x| (f64::from(x) * 100_000.).round() as i64);
        let [a, b, c] = [point(triangle[0]), point(triangle[1]), point(triangle[2])];
        [[a, b, c], [b, c, a], [c, a, b]].into_iter().min().unwrap()
    };
    let mut out = Mesh::default();
    let mut occupied = HashSet::new();
    for piece in pieces {
        let vertex_base = u32::try_from(out.positions.len()).map_err(|_| "Too many vertices")?;
        let shader_base = u16::try_from(out.materials.len()).map_err(|_| "Too many materials")?;
        let mut added = HashSet::new();
        for mut part in piece.parts {
            let indices = &piece.indices[part.start as usize..(part.start + part.count) as usize];
            part.start = u32::try_from(out.indices.len()).map_err(|_| "Too many indices")?;
            for triangle in indices.chunks_exact(3) {
                let key = face_key(&piece.positions, triangle);
                if !occupied.contains(&key) {
                    added.insert(key);
                    for &index in triangle {
                        out.indices.push(vertex_base.checked_add(index).ok_or("Too many vertices")?);
                    }
                }
            }
            part.count = u32::try_from(out.indices.len()).map_err(|_| "Too many indices")? - part.start;
            if part.count > 0 {
                part.shader = shader_base.checked_add(part.shader).ok_or("Too many materials")?;
                out.parts.push(part);
            }
        }
        occupied.extend(added);
        out.regions.resize(out.positions.len(), [0; 2]);
        out.regions.extend(piece.regions);
        if !out.world_tints.is_empty() || !piece.world_tints.is_empty() {
            out.world_tints.resize(out.positions.len(), [255; 4]);
            out.world_tints.extend(piece.world_tints);
        }
        if !out.glass_at.is_empty() || !piece.glass_at.is_empty() {
            out.glass_at.resize(out.positions.len(), [0; 3]);
            out.glass_at.extend(piece.glass_at);
        }
        out.positions.extend(piece.positions);
        out.regions.resize(out.positions.len(), [0; 2]);
        if !out.world_tints.is_empty() {
            out.world_tints.resize(out.positions.len(), [255; 4]);
        }
        out.normals.extend(piece.normals);
        out.uvs.extend(piece.uvs);
        for (out, input) in out.uv_sets.iter_mut().zip(piece.uv_sets) {
            out.extend(input);
        }
        out.joints.extend(piece.joints);
        out.weights.extend(piece.weights);
        out.morph_indices.extend(piece.morph_indices);
        let slots = out.parts.iter().map(|p| usize::from(p.shader) + 1).max().unwrap_or(0);
        out.materials.extend(piece.materials);
        out.materials.resize_with(slots.max(out.materials.len()), Default::default);
    }
    Ok(out)
}

/// The .glb bytes of `mesh`, its mesh and node named `name`.
pub fn glb(mesh: &Mesh, name: &str) -> Vec<u8> {
    glb_textured(mesh, name, &[])
}

/// Exports optional PNG base-color images indexed by shader.
pub fn glb_textured(mesh: &Mesh, name: &str, textures: &[Option<Vec<u8>>]) -> Vec<u8> {
    glb_with_skeleton(mesh, name, textures, None)
}

/// Export with a validated skeleton and globally remapped joints.
pub fn glb_with_skeleton(mesh: &Mesh, name: &str, textures: &[Option<Vec<u8>>], skeleton: Option<&[crate::animation::Bone]>) -> Vec<u8> {
    glb_with_joints(mesh, name, textures, skeleton, None)
}

/// Export with skeleton indices remapped to 16-bit joint indices.
pub fn glb_with_joints(mesh: &Mesh, name: &str, textures: &[Option<Vec<u8>>], skeleton: Option<&[crate::animation::Bone]>, mapped: Option<&[[u16; 8]]>) -> Vec<u8> {
    glb_scene(&[Object { name, mesh, textures, joints: mapped }], skeleton)
}

/// One mesh of a scene, with its own node.
pub struct Object<'a> {
    pub name: &'a str,
    pub mesh: &'a Mesh,
    /// PNG base-color images, indexed by shader.
    pub textures: &'a [Option<Vec<u8>>],
    /// The mesh's joint numbers as numbers into the scene's skeleton.
    pub joints: Option<&'a [[u16; 8]]>,
}

pub fn srgb_to_linear(c: u8) -> f32 {
    let c = f32::from(c) / 255.;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

pub fn linear_to_srgb(c: f32) -> u8 {
    let c = if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (c.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Thin glass as the colour and opacity that, blended over what is behind,
/// let `passed` of its light through (per colour, linear) and add what is
/// `scattered`. Both its faces reflect a little of it even when clear.
/// Blending lights the colour even over the dark, which a filter does not:
/// the fainter the tint, the less of it is kept.
fn pane(passed: [f32; 3], scattered: f32) -> [f32; 4] {
    const REFLECTED: f32 = 0.08;
    let passed = passed.map(|c| c * (1.0 - REFLECTED));
    let behind = passed.into_iter().fold(1.0, f32::min);
    let opacity = 1.0 - behind;
    let most = passed.into_iter().fold(0.0, f32::max);
    let tinted = if most > 0.0 { (most - behind) / most } else { 0.0 };
    let [r, g, b] = passed.map(|c| (((c - behind) * tinted + scattered) / opacity).min(1.0));
    [r, g, b, opacity]
}

fn is_skinned(mesh: &Mesh) -> bool {
    mesh.weights.len() == mesh.positions.len() && mesh.weights.iter().any(|w| w.iter().any(|&x| x != 0))
}

/// A vertex's weights as glTF wants them: no joint twice, adding up to one,
/// joint 0 where there is no weight.
fn tidy_weights(joints: &mut [u16; 8], weights: &mut [u8; 8]) {
    let total: u32 = weights.iter().map(|&x| u32::from(x)).sum();
    if total == 0 {
        // A vertex left unskinned goes to joint 0.
        (*joints, *weights) = ([0; 8], [255, 0, 0, 0, 0, 0, 0, 0]);
        return;
    }
    let repeated = (1..8).any(|k| weights[k] > 0 && (0..k).any(|i| weights[i] > 0 && joints[i] == joints[k]));
    for k in 0..8 {
        if weights[k] == 0 {
            joints[k] = 0;
        }
    }
    if total == 255 && !repeated {
        return;
    }
    let mut pairs: Vec<(f32, u16)> = Vec::new();
    for k in 0..8 {
        if weights[k] > 0 {
            match pairs.iter_mut().find(|p| p.1 == joints[k]) {
                Some(p) => p.0 += f32::from(weights[k]),
                None => pairs.push((f32::from(weights[k]), joints[k])),
            }
        }
    }
    pairs.sort_by(|a, b| b.0.total_cmp(&a.0));
    (*joints, *weights) = quantize_weights(&pairs);
}

/// The bones that move vertices and the bones above them, with the skins'
/// joints renumbered into that list. The rig's other bones (helpers such as
/// aim directions or look targets, metres away from the body) move nothing,
/// and would only clutter the skeleton in a modelling program.
fn keep_moving_bones(bones: &[crate::animation::Bone], skins: &mut [Option<(Vec<[u16; 8]>, Vec<[u8; 8]>)>]) -> Vec<crate::animation::Bone> {
    let mut keep = vec![false; bones.len()];
    for (joints, weights) in skins.iter().flatten() {
        for (j, w) in joints.iter().zip(weights) {
            for k in 0..8 {
                if w[k] > 0 {
                    let mut at = Some(j[k] as usize);
                    while let Some(i) = at.filter(|&i| i < bones.len()) {
                        keep[i] = true;
                        at = bones[i].parent;
                    }
                }
            }
        }
    }
    let mut number = vec![0u16; bones.len()];
    let mut out = Vec::new();
    for (i, bone) in bones.iter().enumerate() {
        if keep[i] {
            number[i] = out.len() as u16;
            out.push(bone.clone());
        }
    }
    for bone in &mut out {
        bone.parent = bone.parent.map(|p| number[p] as usize);
    }
    for (joints, weights) in skins.iter_mut().flatten() {
        for (j, w) in joints.iter_mut().zip(weights.iter()) {
            for k in 0..8 {
                j[k] = if w[k] > 0 { number.get(j[k] as usize).copied().unwrap_or(0) } else { 0 };
            }
        }
    }
    out
}

/// The .glb bytes of several meshes sharing a skeleton. Without one, joints
/// named by number are placed where the vertices they move are.
pub fn glb_scene(objects: &[Object], skeleton: Option<&[crate::animation::Bone]>) -> Vec<u8> {
    glb_scene_with_normals(objects, skeleton, &[])
}

/// Export tangent-space PNG normal maps, indexed by object and shader.
pub fn glb_scene_with_normals(
    objects: &[Object],
    skeleton: Option<&[crate::animation::Bone]>,
    normal_maps: &[Vec<Option<Vec<u8>>>],
) -> Vec<u8> {
    glb_scene_with_material_maps(objects, skeleton, normal_maps, &[], &[])
}

/// PNG normal, metallic-roughness and specular colour maps, indexed by object
/// and shader. White in the last reflects all light head-on.
pub fn glb_scene_with_material_maps(
    objects: &[Object],
    skeleton: Option<&[crate::animation::Bone]>,
    normal_maps: &[Vec<Option<Vec<u8>>>],
    roughness_maps: &[Vec<Option<Vec<u8>>>],
    specular_maps: &[Vec<Option<Vec<u8>>>],
) -> Vec<u8> {
    let objects: Vec<_> = objects.iter().enumerate().filter(|(_, o)| !o.mesh.parts.is_empty()).collect();
    let mut bin: Vec<u8> = Vec::new();
    let mut views = String::new();
    let mut accessors = String::new();
    let mut nviews = 0;
    // Appends a buffer view (4-aligned) and an accessor over it; returns the accessor's number.
    let mut add = |bin: &mut Vec<u8>, data: &[u8], acc: String| -> usize {
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let _ = write!(views, "{}{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}}", if nviews > 0 { "," } else { "" }, bin.len(), data.len());
        bin.extend_from_slice(data);
        let _ = write!(accessors, "{}{{\"bufferView\":{nviews},{acc}}}", if nviews > 0 { "," } else { "" });
        nviews += 1;
        nviews - 1
    };
    let f32s = |v: &mut Vec<u8>, x: f32| v.extend_from_slice(&x.to_le_bytes());

    // The skinned objects' joints and weights.
    let skins: Vec<Option<(Vec<[u16; 8]>, Vec<[u8; 8]>)>> = objects
        .iter()
        .map(|(_, o)| {
            is_skinned(o.mesh).then(|| {
                let mut weights = o.mesh.weights.clone();
                let mut joints: Vec<[u16; 8]> = o.joints.map_or_else(|| o.mesh.joints.iter().map(|j| j.map(u16::from)).collect(), |j| j.to_vec());
                for (j, w) in joints.iter_mut().zip(weights.iter_mut()) {
                    tidy_weights(j, w);
                }
                (joints, weights)
            })
        })
        .collect();
    let skinned = skins.iter().any(Option::is_some);
    let mut skins = skins;
    let kept = skeleton.filter(|_| skinned).map(|bones| keep_moving_bones(bones, &mut skins));
    let skeleton = kept.as_deref().or(skeleton);
    let joints_used = match skeleton {
        _ if !skinned => 0,
        Some(bones) => bones.len(),
        None => {
            let weighted = skins.iter().flatten().flat_map(|(j, w)| j.iter().zip(w)).flat_map(|(j, w)| j.iter().zip(w).filter(|x| *x.1 > 0).map(|x| *x.0 as usize + 1)).max().unwrap_or(1);
            weighted.max(objects.iter().flat_map(|(_, o)| &o.mesh.parts).map(|p| p.bones as usize).max().unwrap_or(0))
        }
    };

    let mut meshes = Vec::new();
    let mut materials: Vec<String> = Vec::new();
    let mut uses_clearcoat = false;
    let mut uses_specular = false;
    let mut uses_transform = false;
    // Each image once, however many materials use it; materials name them.
    let mut pictures: Vec<&Vec<u8>> = Vec::new();
    for ((object_index, object), skin) in objects.iter().zip(&skins) {
        let mesh = object.mesh;
        let n = mesh.positions.len();
        // Positions, with bounds (glTF needs them).
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        let mut buf = Vec::with_capacity(12 * n);
        for &p in &mesh.positions {
            let p = y_up(p);
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
                f32s(&mut buf, p[k]);
            }
        }
        if n == 0 {
            (lo, hi) = ([0.; 3], [0.; 3]);
        }
        let pos = add(&mut bin, &buf, format!("\"componentType\":5126,\"count\":{n},\"type\":\"VEC3\",\"min\":[{},{},{}],\"max\":[{},{},{}]", lo[0], lo[1], lo[2], hi[0], hi[1], hi[2]));
        let mut attrs = format!("\"POSITION\":{pos}");
        if mesh.normals.len() == n {
            buf.clear();
            for v in export_normals(mesh) {
                for x in y_up(v) {
                    f32s(&mut buf, x);
                }
            }
            let a = add(&mut bin, &buf, format!("\"componentType\":5126,\"count\":{n},\"type\":\"VEC3\""));
            let _ = write!(attrs, ",\"NORMAL\":{a}");
        }
        // Texture coordinates: every set ([`crate::mesh::UV_SLOTS`]) when
        // the mesh has them, so that they come back from Blender in order;
        // else the one set.
        let sets: Vec<&Vec<[f32; 2]>> = if mesh.uv_sets.iter().all(|s| s.len() == n) && n > 0 { mesh.uv_sets.iter().collect() } else if mesh.uvs.len() == n { vec![&mesh.uvs] } else { Vec::new() };
        let has_uvs = !sets.is_empty();
        for (k, set) in sets.into_iter().enumerate() {
            buf.clear();
            for &[u, v] in set {
                f32s(&mut buf, u);
                f32s(&mut buf, v);
            }
            let a = add(&mut bin, &buf, format!("\"componentType\":5126,\"count\":{n},\"type\":\"VEC2\""));
            let _ = write!(attrs, ",\"TEXCOORD_{k}\":{a}");
        }
        // Per-vertex colour (e.g. vehicle paint / wheel tints) in linear space per glTF 2.0.
        if mesh.world_tints.len() == n && (mesh.world_tints.iter().any(|&c| c != [255; 4]) || mesh.materials.iter().any(|m| m.clear)) {
            buf.clear();
            let mut glass = vec![false; n];
            for p in mesh.parts.iter().filter(|p| mesh.materials.get(p.shader as usize).is_some_and(|m| m.clear && m.sign.is_none())) {
                for &v in &mesh.indices[p.start as usize..(p.start + p.count) as usize] {
                    glass[v as usize] = true;
                }
            }
            for (&[r, g, b, a], glass) in mesh.world_tints.iter().zip(glass) {
                let colour = [r, g, b].map(srgb_to_linear);
                let a = f32::from(a) / 255.0;
                let [r, g, b, a] = if glass { pane(colour, 1.0 - a) } else { [colour[0], colour[1], colour[2], a] };
                for x in [r, g, b, a] {
                    f32s(&mut buf, x);
                }
            }
            let a = add(&mut bin, &buf, format!("\"componentType\":5126,\"count\":{n},\"type\":\"VEC4\""));
            let _ = write!(attrs, ",\"COLOR_0\":{a}");
        }
        // Skin: two sets of four joints and weights.
        if let Some((joints, weights)) = skin {
            for set in 0..2 {
                let jb: Vec<u8> = joints.iter().flat_map(|j| j[4 * set..4 * set + 4].iter().flat_map(|v| v.to_le_bytes())).collect();
                let a = add(&mut bin, &jb, format!("\"componentType\":5123,\"count\":{n},\"type\":\"VEC4\""));
                let _ = write!(attrs, ",\"JOINTS_{set}\":{a}");
                let wb: Vec<u8> = weights.iter().flat_map(|w| w[4 * set..4 * set + 4].to_vec()).collect();
                let a = add(&mut bin, &wb, format!("\"componentType\":5121,\"normalized\":true,\"count\":{n},\"type\":\"VEC4\""));
                let _ = write!(attrs, ",\"WEIGHTS_{set}\":{a}");
            }
        }
        // One primitive per geometry, sharing the vertices.
        let mut prims = String::new();
        let mut shaders: Vec<(u16, usize)> = Vec::new();
        for part in &mesh.parts {
            let ib: Vec<u8> = mesh.indices[part.start as usize..(part.start + part.count) as usize].iter().flat_map(|i| i.to_le_bytes()).collect();
            let a = add(&mut bin, &ib, format!("\"componentType\":5125,\"count\":{},\"type\":\"SCALAR\"", part.count));
            let m = shaders.iter().find(|s| s.0 == part.shader).map(|s| s.1).unwrap_or_else(|| {
                let texture = object.textures.get(part.shader as usize).and_then(|x| x.as_ref());
                let mut picture_index = |png| {
                    pictures.iter().position(|&p| p == png).unwrap_or_else(|| {
                        pictures.push(png);
                        pictures.len() - 1
                    })
                };
                let index = texture.map(&mut picture_index);
                let normal = normal_maps.get(*object_index)
                    .and_then(|maps| maps.get(part.shader as usize))
                    .and_then(Option::as_ref)
                    .filter(|_| has_uvs && mesh.normals.len() == n)
                    .map(&mut picture_index);
                let roughness_index = roughness_maps.get(*object_index)
                    .and_then(|maps| maps.get(part.shader as usize))
                    .and_then(Option::as_ref)
                    .filter(|_| has_uvs)
                    .map(&mut picture_index);
                let specular_index = specular_maps.get(*object_index)
                    .and_then(|maps| maps.get(part.shader as usize))
                    .and_then(Option::as_ref)
                    .filter(|_| has_uvs)
                    .map(picture_index);
                // A livery's pictures lie on a set of their own.
                let tiled = mesh.materials.get(part.shader as usize).and_then(|m| m.surface.as_ref()?.pattern.as_ref()).map_or_else(String::new, |p| {
                    uses_transform = true;
                    format!(",\"texCoord\":{1},\"extensions\":{{\"KHR_texture_transform\":{{\"scale\":[{0},{0}]}}}}", p.tiling(), p.uv_set())
                });
                let roughness_map = roughness_index.map_or_else(String::new, |i| {
                    format!(",\"metallicRoughnessTexture\":{{\"index\":{i}{tiled}}}")
                });
                let normal = normal.map_or_else(String::new, |i| format!(",\"normalTexture\":{{\"index\":{i}}}"));
                let mat = object.mesh.materials.get(part.shader as usize);
                let tint = mat.and_then(|m| m.tint);
                let translucent = mat.is_some_and(|m| m.render_bucket == 2);
                let vehicle_paint = mat.is_some_and(|m| m.is_vehicle_paint());
                let surface = mat.and_then(|m| m.surface.as_ref());
                let (metallic, roughness) = if surface.is_some() && roughness_index.is_some() {
                    // The map carries the surface's range already.
                    (1.0f32, 1.0f32)
                } else if let Some(s) = surface {
                    // glTF's metals reflect their own colour only.
                    (if s.specular.is_some() { 0.0 } else { (s.metalness[0] + s.metalness[1]) / 2.0 }, (s.roughness[0] + s.roughness[1]) / 2.0)
                } else if vehicle_paint {
                    (0.35f32, 0.22f32)
                } else if translucent {
                    (0.0f32, 0.1f32)
                } else if roughness_index.is_some() {
                    (1.0f32, 1.0f32)
                } else {
                    (0.0f32, 0.85f32)
                };
                let sign = mat.is_some_and(|m| m.sign.is_some());
                let cutout = mat.is_some_and(|m| m.cutout);
                let alpha_mode = if translucent || sign { ",\"alphaMode\":\"BLEND\"" } else if cutout { ",\"alphaMode\":\"MASK\",\"alphaCutoff\":0.35" } else { "" };
                let clear = !sign && mat.is_some_and(|m| m.clear);
                let color = match (index, tint) {
                    // Its vertices carry how much of it is seen ([`pane`]).
                    _ if clear => format!(",\"pbrMetallicRoughness\":{{\"metallicFactor\":0,\"roughnessFactor\":{roughness}}},\"alphaMode\":\"BLEND\""),
                    (Some(i), _) if translucent => format!(
                        ",\"pbrMetallicRoughness\":{{\"baseColorTexture\":{{\"index\":{i}{tiled}}},\"baseColorFactor\":[1,1,1,0.5],\"metallicFactor\":{metallic},\"roughnessFactor\":{roughness}{roughness_map}}}{alpha_mode}"
                    ),
                    (Some(i), _) => format!(
                        ",\"pbrMetallicRoughness\":{{\"baseColorTexture\":{{\"index\":{i}{tiled}}},\"metallicFactor\":{metallic},\"roughnessFactor\":{roughness}{roughness_map}}}{alpha_mode}"
                    ),
                    // glTF factors are linear; the tint is sRGB.
                    (None, Some(rgb)) => {
                        let [r, g, b] = rgb.map(srgb_to_linear);
                        let alpha = if translucent { 0.35f32 } else { 1.0f32 };
                        format!(
                            ",\"pbrMetallicRoughness\":{{\"baseColorFactor\":[{r:.4},{g:.4},{b:.4},{alpha}],\"metallicFactor\":{metallic},\"roughnessFactor\":{roughness}{roughness_map}}}{alpha_mode}"
                        )
                    }
                    (None, None) if translucent => format!(
                        ",\"pbrMetallicRoughness\":{{\"baseColorFactor\":[0.16,0.20,0.24,0.35],\"metallicFactor\":{metallic},\"roughnessFactor\":{roughness}{roughness_map}}}{alpha_mode}"
                    ),
                    (None, None) if vehicle_paint => format!(
                        ",\"pbrMetallicRoughness\":{{\"baseColorFactor\":[1,1,1,1],\"metallicFactor\":{metallic},\"roughnessFactor\":{roughness}{roughness_map}}}"
                    ),
                    (None, None) if roughness_index.is_some() => format!(
                        ",\"pbrMetallicRoughness\":{{\"metallicFactor\":1,\"roughnessFactor\":1{roughness_map}}}"
                    ),
                    (None, None) => String::new(),
                };
                let sides = if mat.is_some_and(|m| m.double_sided) { ",\"doubleSided\":true" } else { "" };
                let coat = if clear {
                    String::new()
                } else if let Some(i) = specular_index {
                    uses_specular = true;
                    format!(r#","extensions":{{"KHR_materials_specular":{{"specularColorFactor":[25,25,25],"specularColorTexture":{{"index":{i}{tiled}}}}}}}"#)
                } else if let Some(rgb) = surface.filter(|s| s.pattern.is_none()).and_then(|s| s.specular) {
                    // The colour reflected head-on: glTF's is 0.04 times its factor.
                    uses_specular = true;
                    let [r, g, b] = rgb.map(|c| srgb_to_linear(c) / 0.04);
                    format!(r#","extensions":{{"KHR_materials_specular":{{"specularColorFactor":[{r:.4},{g:.4},{b:.4}]}}}}"#)
                } else if vehicle_paint && surface.is_none() && !translucent {
                    uses_clearcoat = true;
                    // Studio preview coat weight at the exported base roughness (0.22).
                    r#","extensions":{"KHR_materials_clearcoat":{"clearcoatFactor":0.394,"clearcoatRoughnessFactor":0.08}}"#.to_string()
                } else {
                    String::new()
                };
                materials.push(format!("{{\"name\":\"shader{}\"{color}{normal}{sides}{coat}}}", part.shader));
                shaders.push((part.shader, materials.len() - 1));
                materials.len() - 1
            });
            // Line segments (glTF mode 1) for strand guides; triangles otherwise.
            let mode = if mesh.materials.get(part.shader as usize).is_some_and(|m| m.lines) { ",\"mode\":1" } else { "" };
            let _ = write!(prims, "{}{{\"attributes\":{{{attrs}}},\"indices\":{a},\"material\":{m}{mode}}}", if prims.is_empty() { "" } else { "," });
        }
        let name = object.name.replace(['"', '\\'], "_");
        meshes.push(format!("{{\"name\":\"{name}\",\"primitives\":[{prims}]}}"));
    }

    // Nodes: one per object, then the skeleton's root, then the joints.
    let root = objects.len();
    let node_of = |joint: usize| (root + 1 + joint).to_string();
    let mut skin_json = String::new();
    let mut joint_nodes = String::new();
    if skinned {
        let mut buf = Vec::new();
        if let Some(bones) = skeleton {
            use glam::{Mat4, Quat, Vec3};
            let axis = Mat4::from_rotation_x(-std::f32::consts::FRAC_PI_2);
            let local: Vec<Mat4> = bones.iter().map(|b| axis * Mat4::from_scale_rotation_translation(Vec3::from(b.scale), Quat::from_array(b.rotation), Vec3::from(b.translation)) * axis.inverse()).collect();
            fn world(i: usize, bones: &[crate::animation::Bone], local: &[Mat4], done: &mut [Option<Mat4>]) -> Mat4 {
                if let Some(m) = done[i] { return m; }
                let m = bones[i].parent.map_or(local[i], |p| world(p, bones, local, done) * local[i]);
                done[i] = Some(m); m
            }
            let mut transforms = vec![None; bones.len()];
            for i in 0..bones.len() {
                for v in world(i, bones, &local, &mut transforms).inverse().to_cols_array() { f32s(&mut buf, v); }
            }
            for (k, bone) in bones.iter().enumerate() {
                let (scale, rot, trans) = local[k].to_scale_rotation_translation();
                let children: Vec<String> = bones.iter().enumerate().filter_map(|(i, b)| (b.parent == Some(k)).then(|| node_of(i))).collect();
                let name = bone.name.replace(['"', '\\'], "_");
                // glTF has no empty lists.
                let children = if children.is_empty() { String::new() } else { format!(",\"children\":[{}]", children.join(",")) };
                let _ = write!(joint_nodes, ",{{\"name\":\"{}\",\"translation\":[{},{},{}],\"rotation\":[{},{},{},{}],\"scale\":[{},{},{}]{children}}}", name, trans.x, trans.y, trans.z, rot.x, rot.y, rot.z, rot.w, scale.x, scale.y, scale.z);
            }
        } else {
            // Joint positions: the weighted mean of the vertices each one moves.
            let mut sum = vec![([0f64; 3], 0f64); joints_used];
            for ((_, object), skin) in objects.iter().zip(&skins) {
                let Some((joints, weights)) = skin else { continue };
                for ((p, j), w) in object.mesh.positions.iter().zip(joints).zip(weights) {
                    let p = y_up(*p);
                    for k in 0..8 {
                        if w[k] > 0 {
                            let e = &mut sum[j[k] as usize];
                            let f = w[k] as f64;
                            for c in 0..3 {
                                e.0[c] += p[c] as f64 * f;
                            }
                            e.1 += f;
                        }
                    }
                }
            }
            let at: Vec<[f32; 3]> = sum.iter().map(|(s, w)| if *w > 0. { [(s[0] / w) as f32, (s[1] / w) as f32, (s[2] / w) as f32] } else { [0.; 3] }).collect();
            for p in &at {
                for x in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., -p[0], -p[1], -p[2], 1.] {
                    f32s(&mut buf, x);
                }
            }
            for (k, p) in at.iter().enumerate() {
                let _ = write!(joint_nodes, ",{{\"name\":\"b{k}\",\"translation\":[{},{},{}]}}", p[0], p[1], p[2]);
            }
        }
        let ibm = add(&mut bin, &buf, format!("\"componentType\":5126,\"count\":{joints_used},\"type\":\"MAT4\""));
        let list: Vec<String> = (0..joints_used).map(node_of).collect();
        skin_json = format!(",\"skins\":[{{\"inverseBindMatrices\":{ibm},\"skeleton\":{root},\"joints\":[{}]}}]", list.join(","));
    }

    drop(add);
    let mut images = Vec::new();
    for png in pictures {
        while bin.len() % 4 != 0 { bin.push(0); }
        let view = nviews;
        let _ = write!(views, ",{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}}}", bin.len(), png.len());
        bin.extend_from_slice(png);
        nviews += 1;
        images.push(format!("{{\"bufferView\":{view},\"mimeType\":\"image/png\"}}"));
    }
    let texture_json = if images.is_empty() { String::new() } else {
        let items: Vec<String> = (0..images.len()).map(|i| format!("{{\"source\":{i}}}")).collect();
        format!(",\"images\":[{}],\"textures\":[{}]", images.join(","), items.join(","))
    };
    let mut nodes: Vec<String> = objects
        .iter()
        .zip(&skins)
        .enumerate()
        .map(|(i, (o, skin))| {
            let name = o.1.name.replace(['"', '\\'], "_");
            let skin = if skin.is_some() { ",\"skin\":0" } else { "" };
            format!("{{\"name\":\"{name}\",\"mesh\":{i}{skin}}}")
        })
        .collect();
    let mut roots: Vec<String> = (0..objects.len()).map(|i| i.to_string()).collect();
    if skinned {
        let children: Vec<String> = (0..joints_used).filter(|&k| skeleton.is_none_or(|bones| bones[k].parent.is_none())).map(node_of).collect();
        nodes.push(format!("{{\"name\":\"skeleton\",\"children\":[{}]}}{joint_nodes}", children.join(",")));
        roots.push(root.to_string());
    }
    while bin.len() % 4 != 0 {
        bin.push(0);
    }
    let materials = if materials.is_empty() { String::new() } else { format!(",\"materials\":[{}]", materials.join(",")) };
    let used: Vec<String> = [(uses_clearcoat, "KHR_materials_clearcoat"), (uses_specular, "KHR_materials_specular"), (uses_transform, "KHR_texture_transform")]
        .into_iter()
        .filter_map(|(used, name)| used.then(|| format!("\"{name}\"")))
        .collect();
    let extensions = if used.is_empty() { String::new() } else { format!(",\"extensionsUsed\":[{}]", used.join(",")) };
    let json = format!(
        "{{\"asset\":{{\"version\":\"2.0\",\"generator\":\"Chomp\"}},\"scene\":0,\"scenes\":[{{\"nodes\":[{}]}}],\"nodes\":[{}],\"meshes\":[{}]{materials}{skin_json}{texture_json}{extensions},\"buffers\":[{{\"byteLength\":{}}}],\"bufferViews\":[{views}],\"accessors\":[{accessors}]}}",
        roots.join(","),
        nodes.join(","),
        meshes.join(","),
        bin.len()
    );
    let mut js = json.into_bytes();
    while js.len() % 4 != 0 {
        js.push(b' ');
    }
    let mut out = Vec::with_capacity(28 + js.len() + bin.len());
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&((28 + js.len() + bin.len()) as u32).to_le_bytes());
    out.extend_from_slice(&(js.len() as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&js);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(b"BIN\0");
    out.extend_from_slice(&bin);
    out
}

// ---------------------------------------------------------------------------
// Reading: .glb back into geometries for [`crate::mesh::write_geometry`].

use crate::mesh::{NewGeometry, UV_SLOTS};

/// One primitive of a .glb's meshes, in game coordinates (Z up).
#[derive(Debug, Clone)]
pub struct Primitive {
    /// The mesh's and the material's names ("" when none).
    pub mesh: String,
    pub material: String,
    pub geometry: NewGeometry,
}

/// Every triangle primitive of a .glb file. Positions and normals go back
/// to Z up; TEXCOORD_0..3 become the texture coordinate sets
/// ([`UV_SLOTS`]); joints become bone numbers through the joints' names
/// (`b<number>`, as [`glb`] writes them, which Blender keeps as vertex
/// group names), the eight largest weights kept and made to add up to 255.
/// A primitive's vertices are only those its triangles use. The node
/// transforms of unskinned meshes are applied (glTF ignores a skinned
/// mesh's).
pub fn read(glb: &[u8]) -> Result<Vec<Primitive>, String> {
    let u32_at = |o: usize| glb.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    if glb.get(..4) != Some(b"glTF") {
        return Err("not a .glb file (only binary glTF is read)".into());
    }
    let (mut json, mut bin) = (None, None);
    let mut at = 12;
    while let (Some(len), Some(kind)) = (u32_at(at), u32_at(at + 4)) {
        let body = glb.get(at + 8..at + 8 + len as usize).ok_or("truncated .glb")?;
        match &kind.to_le_bytes() {
            b"JSON" => json = Some(body),
            b"BIN\0" => bin = Some(body),
            _ => {}
        }
        at += 8 + len as usize;
    }
    let doc = Json::parse(std::str::from_utf8(json.ok_or("no JSON chunk")?).map_err(|e| e.to_string())?)?;
    let bin = bin.unwrap_or(&[]);
    let arr = |v: &Json, k: &str| v.get(k).and_then(Json::array).map(|a| a.to_vec()).unwrap_or_default();
    let nodes = arr(&doc, "nodes");
    let views = arr(&doc, "bufferViews");
    let accessors = arr(&doc, "accessors");
    let meshes = arr(&doc, "meshes");
    let skins = arr(&doc, "skins");
    let materials = arr(&doc, "materials");
    if arr(&doc, "buffers").iter().any(|b| b.get("uri").is_some()) {
        return Err("external buffers are not read: export as .glb".into());
    }

    // An accessor as rows of f32 (normalized integers mapped to 0..1).
    let read_acc = |i: usize| -> Result<Vec<f32>, String> {
        let a = accessors.get(i).ok_or("bad accessor")?;
        let count = a.num("count").ok_or("accessor without count")? as usize;
        let width = match a.get("type").and_then(Json::str) {
            Some("SCALAR") => 1,
            Some("VEC2") => 2,
            Some("VEC3") => 3,
            Some("VEC4") => 4,
            Some("MAT4") => 16,
            t => return Err(format!("accessor type {t:?} not read")),
        };
        let ct = a.num("componentType").ok_or("accessor without componentType")? as u32;
        let norm = matches!(a.get("normalized"), Some(Json::Bool(true)));
        let size = match ct {
            5120 | 5121 => 1,
            5122 | 5123 => 2,
            5125 | 5126 => 4,
            c => return Err(format!("component type {c} not read")),
        };
        let mut out = vec![0f32; count * width];
        let Some(v) = a.num("bufferView") else { return Ok(out) };
        let view = views.get(v as usize).ok_or("bad buffer view")?;
        let base = view.num("byteOffset").unwrap_or(0.) as usize + a.num("byteOffset").unwrap_or(0.) as usize;
        let stride = view.num("byteStride").map_or(size * width, |s| s as usize);
        for r in 0..count {
            for c in 0..width {
                let o = base + r * stride + c * size;
                let b = bin.get(o..o + size).ok_or("accessor past the buffer")?;
                out[r * width + c] = match ct {
                    5126 => f32::from_le_bytes(b.try_into().unwrap()),
                    5125 => u32::from_le_bytes(b.try_into().unwrap()) as f32,
                    5123 => {
                        let x = u16::from_le_bytes(b.try_into().unwrap()) as f32;
                        if norm { x / 65535. } else { x }
                    }
                    5122 => {
                        let x = i16::from_le_bytes(b.try_into().unwrap()) as f32;
                        if norm { (x / 32767.).max(-1.) } else { x }
                    }
                    5121 => {
                        if norm { b[0] as f32 / 255. } else { b[0] as f32 }
                    }
                    _ => {
                        let x = b[0] as i8 as f32;
                        if norm { (x / 127.).max(-1.) } else { x }
                    }
                };
            }
        }
        Ok(out)
    };

    // World matrices (column-major), by node.
    let mut parent = vec![None; nodes.len()];
    for (i, n) in nodes.iter().enumerate() {
        for c in arr(n, "children") {
            if let Some(p) = c.as_num().and_then(|c| parent.get_mut(c as usize)) {
                *p = Some(i);
            }
        }
    }
    let local = |n: &Json| -> [f32; 16] {
        if let Some(m) = n.get("matrix").and_then(Json::array) {
            let mut out = [0f32; 16];
            for (k, x) in m.iter().take(16).enumerate() {
                out[k] = x.as_num().unwrap_or(0.) as f32;
            }
            return out;
        }
        let v = |k: &str, d: &[f32]| -> Vec<f32> { n.get(k).and_then(Json::array).map(|a| a.iter().map(|x| x.as_num().unwrap_or(0.) as f32).collect()).unwrap_or(d.to_vec()) };
        let (t, r, s) = (v("translation", &[0., 0., 0.]), v("rotation", &[0., 0., 0., 1.]), v("scale", &[1., 1., 1.]));
        let (x, y, z, w) = (r[0], r[1], r[2], r[3]);
        // Columns of the rotation.
        let rot = [
            [1. - 2. * (y * y + z * z), 2. * (x * y + z * w), 2. * (x * z - y * w)],
            [2. * (x * y - z * w), 1. - 2. * (x * x + z * z), 2. * (y * z + x * w)],
            [2. * (x * z + y * w), 2. * (y * z - x * w), 1. - 2. * (x * x + y * y)],
        ];
        let mut m = [0f32; 16];
        for c in 0..3 {
            for r2 in 0..3 {
                m[4 * c + r2] = rot[c][r2] * s[c];
            }
        }
        m[12..15].copy_from_slice(&t[..3]);
        m[15] = 1.;
        m
    };
    let mul = |a: &[f32; 16], b: &[f32; 16]| {
        let mut m = [0f32; 16];
        for c in 0..4 {
            for r2 in 0..4 {
                m[4 * c + r2] = (0..4).map(|k| a[4 * k + r2] * b[4 * c + k]).sum();
            }
        }
        m
    };
    let world = |mut i: usize| {
        let mut m = local(&nodes[i]);
        let mut guard = 0;
        while let Some(p) = parent[i] {
            m = mul(&local(&nodes[p]), &m);
            i = p;
            guard += 1;
            if guard > nodes.len() {
                break;
            }
        }
        m
    };
    let z_up = |p: [f32; 3]| [p[0], -p[2], p[1]];

    let mut out = Vec::new();
    for (ni, node) in nodes.iter().enumerate() {
        let Some(mi) = node.num("mesh") else { continue };
        let mesh = meshes.get(mi as usize).ok_or("bad mesh")?;
        let mesh_name = mesh.get("name").and_then(Json::str).unwrap_or("").to_string();
        // Bone numbers of the skin's joints, from their names.
        let skin = node.num("skin").and_then(|s| skins.get(s as usize));
        let bones: Vec<Option<u8>> = skin
            .map(|s| {
                arr(s, "joints")
                    .iter()
                    .map(|j| j.as_num().and_then(|j| nodes.get(j as usize)).and_then(|n| n.get("name")).and_then(Json::str).and_then(|n| n.strip_prefix('b')).and_then(|n| n.parse().ok()))
                    .collect()
            })
            .unwrap_or_default();
        let m = if skin.is_some() { None } else { Some(world(ni)) };
        let tf = |p: [f32; 3], w: f32| match &m {
            Some(m) => [0, 1, 2].map(|r2| m[r2] * p[0] + m[4 + r2] * p[1] + m[8 + r2] * p[2] + m[12 + r2] * w),
            None => p,
        };
        for prim in arr(mesh, "primitives") {
            if prim.num("mode").is_some_and(|m| m != 4.) {
                continue;
            }
            let attrs = prim.get("attributes").ok_or("primitive without attributes")?;
            let attr = |k: &str| attrs.get(k).and_then(Json::as_num).map(|i| read_acc(i as usize)).transpose();
            let pos = attr("POSITION")?.ok_or("primitive without positions")?;
            let nv = pos.len() / 3;
            let idx: Vec<u32> = match prim.num("indices") {
                Some(i) => read_acc(i as usize)?.into_iter().map(|x| x as u32).collect(),
                None => (0..nv as u32).collect(),
            };
            if idx.iter().any(|&i| i as usize >= nv) {
                return Err("index past the vertices".into());
            }
            // The vertices the triangles use, numbered in order of first use.
            let mut map = vec![u32::MAX; nv];
            let mut used = Vec::new();
            let triangles: Vec<[u32; 3]> = idx
                .chunks_exact(3)
                .map(|t| {
                    [0, 1, 2].map(|k| {
                        let v = t[k] as usize;
                        if map[v] == u32::MAX {
                            map[v] = used.len() as u32;
                            used.push(v);
                        }
                        map[v]
                    })
                })
                .collect();
            let mut g = NewGeometry { triangles, ..Default::default() };
            g.positions = used.iter().map(|&v| z_up(tf([pos[3 * v], pos[3 * v + 1], pos[3 * v + 2]], 1.))).collect();
            if let Some(nrm) = attr("NORMAL")? {
                g.normals = used
                    .iter()
                    .map(|&v| {
                        let n = z_up(tf([nrm[3 * v], nrm[3 * v + 1], nrm[3 * v + 2]], 0.));
                        let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-12);
                        n.map(|x| x / l)
                    })
                    .collect();
            }
            for k in 0..UV_SLOTS.len() {
                if let Some(uv) = attr(&format!("TEXCOORD_{k}"))? {
                    g.uvs[k] = used.iter().map(|&v| [uv[2 * v], uv[2 * v + 1]]).collect();
                }
            }
            // Skinning: up to two sets of four.
            let mut sets = Vec::new();
            for s in 0..2 {
                if let (Some(j), Some(w)) = (attr(&format!("JOINTS_{s}"))?, attr(&format!("WEIGHTS_{s}"))?) {
                    sets.push((j, w));
                }
            }
            if !sets.is_empty() {
                for &v in &used {
                    let mut pairs: Vec<(f32, u8)> = Vec::new();
                    for (j, w) in &sets {
                        for c in 0..4 {
                            let wt = w[4 * v + c];
                            if wt <= 0. {
                                continue;
                            }
                            let ji = j[4 * v + c] as usize;
                            let b = bones.get(ji).copied().flatten().ok_or_else(|| format!("joint {ji} is not named b<number>"))?;
                            match pairs.iter_mut().find(|p| p.1 == b) {
                                Some(p) => p.0 += wt,
                                None => pairs.push((wt, b)),
                            }
                        }
                    }
                    pairs.sort_by(|a, b| b.0.total_cmp(&a.0));
                    pairs.truncate(8);
                    let (jw, ww) = quantize_weights(&pairs);
                    g.joints.push(jw);
                    g.weights.push(ww);
                }
            }
            let material = prim.num("material").and_then(|m| materials.get(m as usize)).and_then(|m| m.get("name")).and_then(Json::str).unwrap_or("").to_string();
            out.push(Primitive { mesh: mesh_name.clone(), material, geometry: g });
        }
    }
    Ok(out)
}

/// Weights (largest first) as bytes adding up to 255, rounded by largest
/// remainder; all zero when there is no weight.
fn quantize_weights<J: Copy + Default>(pairs: &[(f32, J)]) -> ([J; 8], [u8; 8]) {
    let (mut j, mut w) = ([J::default(); 8], [0u8; 8]);
    let sum: f32 = pairs.iter().map(|p| p.0).sum();
    if sum <= 0. {
        return (j, w);
    }
    let exact: Vec<f32> = pairs.iter().map(|p| p.0 / sum * 255.).collect();
    let mut q: Vec<u32> = exact.iter().map(|x| x.floor() as u32).collect();
    let left = 255u32.saturating_sub(q.iter().sum::<u32>()) as usize;
    let mut order: Vec<usize> = (0..q.len()).collect();
    order.sort_by(|&a, &b| (exact[b] - exact[b].floor()).total_cmp(&(exact[a] - exact[a].floor())));
    for &k in order.iter().cycle().take(left) {
        q[k] += 1;
    }
    let mut kept: Vec<(u32, J)> = q.into_iter().zip(pairs.iter().map(|p| p.1)).filter(|p| p.0 > 0).collect();
    kept.sort_by(|a, b| b.0.cmp(&a.0));
    for (k, (x, b)) in kept.into_iter().enumerate() {
        w[k] = x as u8;
        j[k] = b;
    }
    (j, w)
}

/// Just enough JSON for glTF.
#[derive(Debug, Clone)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, k: &str) -> Option<&Json> {
        match self {
            Json::Obj(m) => m.iter().find(|e| e.0 == k).map(|e| &e.1),
            _ => None,
        }
    }
    fn num(&self, k: &str) -> Option<f64> {
        self.get(k).and_then(Json::as_num)
    }
    fn as_num(&self) -> Option<f64> {
        match self {
            Json::Num(x) => Some(*x),
            _ => None,
        }
    }
    fn str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    fn array(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }

    fn parse(s: &str) -> Result<Json, String> {
        let b = s.as_bytes();
        let mut at = 0;
        let v = Self::value(b, &mut at, 0)?;
        Self::ws(b, &mut at);
        if at != b.len() {
            return Err(format!("JSON: trailing data at {at}"));
        }
        Ok(v)
    }

    fn ws(b: &[u8], at: &mut usize) {
        while *at < b.len() && b[*at].is_ascii_whitespace() {
            *at += 1;
        }
    }

    fn value(b: &[u8], at: &mut usize, depth: usize) -> Result<Json, String> {
        let err = |at: usize| format!("JSON: unexpected input at {at}");
        if depth > 128 {
            return Err("JSON: too deep".into());
        }
        Self::ws(b, at);
        match b.get(*at) {
            Some(b'{') => {
                *at += 1;
                let mut m = Vec::new();
                loop {
                    Self::ws(b, at);
                    if b.get(*at) == Some(&b'}') {
                        *at += 1;
                        return Ok(Json::Obj(m));
                    }
                    if !m.is_empty() {
                        if b.get(*at) != Some(&b',') {
                            return Err(err(*at));
                        }
                        *at += 1;
                        Self::ws(b, at);
                    }
                    let Json::Str(k) = Self::value(b, at, depth + 1)? else { return Err(err(*at)) };
                    Self::ws(b, at);
                    if b.get(*at) != Some(&b':') {
                        return Err(err(*at));
                    }
                    *at += 1;
                    m.push((k, Self::value(b, at, depth + 1)?));
                }
            }
            Some(b'[') => {
                *at += 1;
                let mut a = Vec::new();
                loop {
                    Self::ws(b, at);
                    if b.get(*at) == Some(&b']') {
                        *at += 1;
                        return Ok(Json::Arr(a));
                    }
                    if !a.is_empty() {
                        if b.get(*at) != Some(&b',') {
                            return Err(err(*at));
                        }
                        *at += 1;
                    }
                    a.push(Self::value(b, at, depth + 1)?);
                }
            }
            Some(b'"') => {
                *at += 1;
                let mut s = String::new();
                loop {
                    let c = *b.get(*at).ok_or("JSON: unterminated string")?;
                    match c {
                        b'"' => {
                            *at += 1;
                            return Ok(Json::Str(s));
                        }
                        b'\\' => {
                            let e = *b.get(*at + 1).ok_or("JSON: bad escape")?;
                            *at += 2;
                            match e {
                                b'n' => s.push('\n'),
                                b't' => s.push('\t'),
                                b'r' => s.push('\r'),
                                b'b' => s.push('\u{8}'),
                                b'f' => s.push('\u{c}'),
                                b'u' => {
                                    let h = std::str::from_utf8(b.get(*at..*at + 4).ok_or("JSON: bad escape")?).map_err(|e| e.to_string())?;
                                    *at += 4;
                                    s.push(char::from_u32(u32::from_str_radix(h, 16).map_err(|e| e.to_string())?).unwrap_or('\u{fffd}'));
                                }
                                c => s.push(c as char),
                            }
                        }
                        _ => {
                            // A run without quotes or escapes, as is.
                            let start = *at;
                            while *at < b.len() && b[*at] != b'"' && b[*at] != b'\\' {
                                *at += 1;
                            }
                            s.push_str(std::str::from_utf8(&b[start..*at]).map_err(|e| e.to_string())?);
                        }
                    }
                }
            }
            Some(b't') if b[*at..].starts_with(b"true") => {
                *at += 4;
                Ok(Json::Bool(true))
            }
            Some(b'f') if b[*at..].starts_with(b"false") => {
                *at += 5;
                Ok(Json::Bool(false))
            }
            Some(b'n') if b[*at..].starts_with(b"null") => {
                *at += 4;
                Ok(Json::Null)
            }
            Some(c) if *c == b'-' || c.is_ascii_digit() => {
                let start = *at;
                while *at < b.len() && matches!(b[*at], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                    *at += 1;
                }
                std::str::from_utf8(&b[start..*at]).ok().and_then(|t| t.parse().ok()).map(Json::Num).ok_or_else(|| err(start))
            }
            _ => Err(err(*at)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::Part;

    #[test]
    fn assembly_keeps_the_first_surface_and_preserves_opposite_winding() {
        let piece = |indices: Vec<u32>, offset: f32| Mesh {
            positions: vec![[offset, 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            parts: vec![Part { start: 0, count: indices.len() as u32, shader: 0, bones: 0 }],
            indices,
            materials: vec![Default::default()],
            ..Default::default()
        };
        let mesh = assemble(vec![
            piece(vec![0, 1, 2], 0.),
            piece(vec![1, 2, 0, 0, 2, 1], 0.000001),
        ]).unwrap();
        assert_eq!(mesh.indices, [0, 1, 2, 3, 5, 4]);
        assert_eq!(mesh.positions.len(), 6);
        assert_eq!(mesh.parts[1].shader, 1);
    }

    #[test]
    fn repairs_only_normals_opposed_to_the_surrounding_surface() {
        let mesh = Mesh {
            positions: vec![
                [0., 0., 0.], [1., 0., 0.], [0., 1., 0.],
                [-1., 0., 0.], [0., -1., 0.], [1., 0., 0.],
            ],
            normals: vec![[0., 0., -1.], [0., 0., -1.], [0., 0., -1.], [0., 0., 1.], [0., 0., 1.], [0., 0., 1.]],
            indices: vec![0, 1, 2, 0, 2, 3, 0, 3, 4, 0, 4, 5],
            ..Default::default()
        };
        let normals = export_normals(&mesh);
        assert_eq!(normals[0], [0., 0., 1.]);
        assert_eq!(normals[2], [0., 0., 1.]);
        assert_eq!(normals[1], mesh.normals[1]);
        assert_eq!(normals[3..], mesh.normals[3..]);
    }

    #[test]
    fn writes_a_skinned_triangle() {
        let mesh = Mesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 0., 1.]],
            normals: vec![[0., -1., 0.]; 3],
            uvs: vec![[0., 0.]; 3],
            indices: vec![0, 1, 2],
            parts: vec![Part { start: 0, count: 3, shader: 0, bones: 2 }],
            joints: vec![[0, 1, 0, 0, 0, 0, 0, 0]; 3],
            weights: vec![[200, 55, 0, 0, 0, 0, 0, 0]; 3],
            ..Default::default()
        };
        let g = glb(&mesh, "tri");
        assert_eq!(&g[..4], b"glTF");
        assert_eq!(u32::from_le_bytes(g[8..12].try_into().unwrap()) as usize, g.len());
        let jl = u32::from_le_bytes(g[12..16].try_into().unwrap()) as usize;
        let json = std::str::from_utf8(&g[20..20 + jl]).unwrap();
        assert!(json.contains("\"JOINTS_1\"") && json.contains("\"name\":\"b1\"") && json.contains("\"skins\""));
    }

    #[test]
    fn reads_back_what_it_writes() {
        let mesh = Mesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 2., 1.], [5., 5., 5.]],
            normals: vec![[0., -1., 0.]; 4],
            uvs: vec![[0., 0.], [1., 0.], [0., 1.], [0., 0.]],
            indices: vec![0, 1, 2],
            parts: vec![Part { start: 0, count: 3, shader: 7, bones: 3 }],
            joints: vec![[0, 2, 0, 0, 0, 0, 0, 0], [1, 0, 0, 0, 0, 0, 0, 0], [2, 1, 0, 0, 0, 0, 0, 0], [0; 8]],
            weights: vec![[200, 55, 0, 0, 0, 0, 0, 0], [255, 0, 0, 0, 0, 0, 0, 0], [128, 127, 0, 0, 0, 0, 0, 0], [0; 8]],
            ..Default::default()
        };
        let prims = read(&glb(&mesh, "tri")).unwrap();
        assert_eq!(prims.len(), 1);
        let g = &prims[0].geometry;
        assert_eq!(prims[0].material, "shader7");
        // The unused fourth vertex is dropped.
        assert_eq!(g.triangles, vec![[0, 1, 2]]);
        for (a, b) in g.positions.iter().zip(&mesh.positions) {
            assert!((0..3).all(|k| (a[k] - b[k]).abs() < 1e-6), "{a:?} {b:?}");
        }
        assert!((g.normals[0][1] + 1.).abs() < 1e-6);
        assert_eq!(&g.uvs[0][..], &mesh.uvs[..3]);
        assert_eq!(&g.joints[..], &mesh.joints[..3]);
        assert_eq!(&g.weights[..], &mesh.weights[..3]);
    }

    #[test]
    fn preserves_joint_indices_above_255() {
        let mesh = Mesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            indices: vec![0, 1, 2],
            parts: vec![Part { start: 0, count: 3, shader: 0, bones: 1 }],
            joints: vec![[0; 8]; 3],
            weights: vec![[255, 0, 0, 0, 0, 0, 0, 0]; 3],
            ..Default::default()
        };
        // A chain, so every bone is above bone 300; bone 301 moves nothing.
        let bones: Vec<_> = (0..302).map(|i| crate::animation::Bone {
            name: format!("bone{i}"), parent: (i > 0).then(|| if i == 301 { 0 } else { i - 1 }),
            rotation: [0., 0., 0., 1.], translation: [0.; 3], scale: [1.; 3],
        }).collect();
        let joints = vec![[300, 0, 0, 0, 0, 0, 0, 0]; 3];
        let glb = glb_with_joints(&mesh, "tri", &[], Some(&bones), Some(&joints));
        let json_len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
        let json = std::str::from_utf8(&glb[20..20 + json_len]).unwrap();
        assert!(json.contains("\"componentType\":5123"));
        assert!(json.contains("\"name\":\"bone300\""));
        assert!(!json.contains("\"name\":\"bone301\""));
        assert!(glb[28 + json_len..].windows(8).any(|v| v == [44, 1, 0, 0, 0, 0, 0, 0]));
    }

    #[test]
    fn tidies_short_and_repeated_weights() {
        let (mut j, mut w) = ([7, 9, 7, 3, 0, 0, 0, 0], [100, 80, 40, 7, 0, 0, 0, 0]);
        tidy_weights(&mut j, &mut w);
        assert_eq!(w.iter().map(|&x| u32::from(x)).sum::<u32>(), 255);
        assert_eq!((&j[..3], w[3]), (&[7u16, 9, 3][..], 0));
    }

    #[test]
    fn exports_normal_maps_for_the_original_object_index() {
        let mesh = Mesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            normals: vec![[0., 0., 1.]; 3],
            uvs: vec![[0., 0.], [1., 0.], [0., 1.]],
            indices: vec![0, 1, 2],
            parts: vec![Part { start: 0, count: 3, shader: 0, bones: 0 }],
            materials: vec![crate::mesh::Material { double_sided: true, ..Default::default() }],
            ..Default::default()
        };
        let empty = Mesh::default();
        let color = [Some(vec![1, 2, 3])];
        let objects = [
            Object { name: "empty", mesh: &empty, textures: &[], joints: None },
            Object { name: "triangle", mesh: &mesh, textures: &color, joints: None },
        ];
        let normals = [vec![], vec![Some(vec![4, 5, 6])]];
        let glb = glb_scene_with_normals(&objects, None, &normals);
        let len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
        let json = std::str::from_utf8(&glb[20..20 + len]).unwrap();
        assert!(json.contains(r#""baseColorTexture":{"index":0}"#));
        assert!(json.contains(r#""normalTexture":{"index":1}"#));
        assert!(json.contains(r#""doubleSided":true"#));
    }

    #[test]
    fn writes_several_objects_over_one_skeleton() {
        let mesh = Mesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            indices: vec![0, 1, 2],
            parts: vec![Part { start: 0, count: 3, shader: 0, bones: 1 }],
            joints: vec![[0; 8]; 3],
            weights: vec![[255, 0, 0, 0, 0, 0, 0, 0]; 3],
            ..Default::default()
        };
        let png = [Some(vec![1u8, 2, 3, 4])];
        let bones = [crate::animation::Bone { name: "root".into(), parent: None, rotation: [0., 0., 0., 1.], translation: [0.; 3], scale: [1.; 3] }];
        let objects = ["a", "b"].map(|name| Object { name, mesh: &mesh, textures: &png, joints: None });
        let g = glb_scene(&objects, Some(&bones));
        let len = u32::from_le_bytes(g[12..16].try_into().unwrap()) as usize;
        let doc = Json::parse(std::str::from_utf8(&g[20..20 + len]).unwrap().trim_end()).unwrap();
        let count = |k: &str| doc.get(k).and_then(Json::array).unwrap().len();
        // Two meshes, their nodes, the skeleton's root and its one bone; the
        // shared picture once.
        assert_eq!((count("meshes"), count("nodes"), count("materials"), count("images")), (2, 4, 2, 1));
        assert_eq!(read(&g).unwrap_err(), "joint 0 is not named b<number>");
    }

    #[test]
    fn glass_blends_to_what_it_lets_through() {
        let over = |[r, g, b, a]: [f32; 4], behind: f32| [r, g, b].map(|c| c * a + behind * (1.0 - a));
        // Over white, what passes is seen.
        let seen = over(super::pane([1.0, 0.0, 0.0], 0.0), 1.0);
        assert!((seen[0] - 0.92).abs() < 1e-5 && seen[1].abs() < 1e-5);
        // A faint tint does not glow over the dark.
        assert!(over(super::pane([0.86, 0.89, 0.89], 0.0), 0.0).iter().all(|&c| c < 0.002));
        assert_eq!(super::pane([1.0; 3], 0.0)[..3], [0.0; 3]);
        assert!((super::pane([1.0; 3], 0.0)[3] - 0.08).abs() < 1e-5);
        // What is scattered is seen over anything.
        assert!((over(super::pane([0.5; 3], 0.2), 0.0)[0] - 0.2).abs() < 1e-5);
    }

    #[test]
    fn weights_add_up() {
        let (j, w) = quantize_weights(&[(0.5, 3), (0.3, 9), (0.2, 1)]);
        assert_eq!(w.iter().map(|&x| x as u32).sum::<u32>(), 255);
        assert_eq!((j[0], j[1], j[2]), (3, 9, 1));
    }
}
