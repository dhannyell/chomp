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

/// The .glb bytes of `mesh`, its mesh and node named `name`.
pub fn glb(mesh: &Mesh, name: &str) -> Vec<u8> {
    let n = mesh.positions.len();
    let skinned = mesh.weights.len() == n && mesh.weights.iter().any(|w| w.iter().any(|&x| x != 0));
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
        for &v in &mesh.normals {
            for x in y_up(v) {
                f32s(&mut buf, x);
            }
        }
        let a = add(&mut bin, &buf, format!("\"componentType\":5126,\"count\":{n},\"type\":\"VEC3\""));
        let _ = write!(attrs, ",\"NORMAL\":{a}");
    }
    // Texture coordinates: every set ([`crate::mesh::UV_SLOTS`]) when the
    // mesh has them, so that they come back from Blender in order; else the
    // one set.
    let sets: Vec<&Vec<[f32; 2]>> = if mesh.uv_sets.iter().all(|s| s.len() == n) && n > 0 { mesh.uv_sets.iter().collect() } else if mesh.uvs.len() == n { vec![&mesh.uvs] } else { Vec::new() };
    for (k, set) in sets.into_iter().enumerate() {
        buf.clear();
        for &[u, v] in set {
            f32s(&mut buf, u);
            f32s(&mut buf, v);
        }
        let a = add(&mut bin, &buf, format!("\"componentType\":5126,\"count\":{n},\"type\":\"VEC2\""));
        let _ = write!(attrs, ",\"TEXCOORD_{k}\":{a}");
    }

    // Skin: two sets of four joints and weights.
    let mut joints_used = 0usize;
    let mut skin_json = String::new();
    let mut joint_nodes = String::new();
    if skinned {
        let mut weights = mesh.weights.clone();
        let mut joints = mesh.joints.clone();
        for (w, j) in weights.iter_mut().zip(joints.iter_mut()) {
            // glTF wants weights that add up to one: a vertex left unskinned goes to joint 0.
            if w.iter().all(|&x| x == 0) {
                *w = [255, 0, 0, 0, 0, 0, 0, 0];
                *j = [0; 8];
            }
            for k in 0..8 {
                if w[k] == 0 {
                    j[k] = 0;
                }
            }
        }
        joints_used = joints.iter().zip(&weights).flat_map(|(j, w)| j.iter().zip(w).filter(|x| *x.1 > 0).map(|x| *x.0 as usize + 1)).max().unwrap_or(1);
        joints_used = joints_used.max(mesh.parts.iter().map(|p| p.bones as usize).max().unwrap_or(0));
        for set in 0..2 {
            let jb: Vec<u8> = joints.iter().flat_map(|j| j[4 * set..4 * set + 4].to_vec()).collect();
            let a = add(&mut bin, &jb, format!("\"componentType\":5121,\"count\":{n},\"type\":\"VEC4\""));
            let _ = write!(attrs, ",\"JOINTS_{set}\":{a}");
            let wb: Vec<u8> = weights.iter().flat_map(|w| w[4 * set..4 * set + 4].to_vec()).collect();
            let a = add(&mut bin, &wb, format!("\"componentType\":5121,\"normalized\":true,\"count\":{n},\"type\":\"VEC4\""));
            let _ = write!(attrs, ",\"WEIGHTS_{set}\":{a}");
        }
        // Joint positions: the weighted mean of the vertices each one moves.
        let mut sum = vec![([0f64; 3], 0f64); joints_used];
        for ((p, j), w) in mesh.positions.iter().zip(&joints).zip(&weights) {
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
        let at: Vec<[f32; 3]> = sum.iter().map(|(s, w)| if *w > 0. { [(s[0] / w) as f32, (s[1] / w) as f32, (s[2] / w) as f32] } else { [0.; 3] }).collect();
        buf.clear();
        for p in &at {
            for x in [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., -p[0], -p[1], -p[2], 1.] {
                f32s(&mut buf, x);
            }
        }
        let ibm = add(&mut bin, &buf, format!("\"componentType\":5126,\"count\":{joints_used},\"type\":\"MAT4\""));
        // Nodes: 0 the mesh, 1 the root, 2.. the joints.
        let list: Vec<String> = (0..joints_used).map(|k| (k + 2).to_string()).collect();
        skin_json = format!(",\"skins\":[{{\"inverseBindMatrices\":{ibm},\"skeleton\":1,\"joints\":[{}]}}]", list.join(","));
        for (k, p) in at.iter().enumerate() {
            let _ = write!(joint_nodes, ",{{\"name\":\"b{k}\",\"translation\":[{},{},{}]}}", p[0], p[1], p[2]);
        }
    }

    // One primitive per geometry, sharing the vertices.
    let mut prims = String::new();
    let mut materials = String::new();
    let mut shaders: Vec<u16> = Vec::new();
    for part in &mesh.parts {
        let ib: Vec<u8> = mesh.indices[part.start as usize..(part.start + part.count) as usize].iter().flat_map(|i| i.to_le_bytes()).collect();
        let a = add(&mut bin, &ib, format!("\"componentType\":5125,\"count\":{},\"type\":\"SCALAR\"", part.count));
        let m = shaders.iter().position(|&s| s == part.shader).unwrap_or_else(|| {
            shaders.push(part.shader);
            let _ = write!(materials, "{}{{\"name\":\"shader{}\"}}", if shaders.len() > 1 { "," } else { "" }, part.shader);
            shaders.len() - 1
        });
        let _ = write!(prims, "{}{{\"attributes\":{{{attrs}}},\"indices\":{a},\"material\":{m}}}", if prims.is_empty() { "" } else { "," });
    }

    let name = name.replace(['"', '\\'], "_");
    let nodes = if skinned {
        let children: Vec<String> = (0..joints_used).map(|k| (k + 2).to_string()).collect();
        format!("{{\"name\":\"{name}\",\"mesh\":0,\"skin\":0}},{{\"name\":\"skeleton\",\"children\":[{}]}}{joint_nodes}", children.join(","))
    } else {
        format!("{{\"name\":\"{name}\",\"mesh\":0}}")
    };
    let roots = if skinned { "[0,1]" } else { "[0]" };
    while bin.len() % 4 != 0 {
        bin.push(0);
    }
    let json = format!(
        "{{\"asset\":{{\"version\":\"2.0\",\"generator\":\"Chomp\"}},\"scene\":0,\"scenes\":[{{\"nodes\":{roots}}}],\"nodes\":[{nodes}],\"meshes\":[{{\"name\":\"{name}\",\"primitives\":[{prims}]}}],\"materials\":[{materials}]{skin_json},\"buffers\":[{{\"byteLength\":{}}}],\"bufferViews\":[{views}],\"accessors\":[{accessors}]}}",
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
fn quantize_weights(pairs: &[(f32, u8)]) -> ([u8; 8], [u8; 8]) {
    let (mut j, mut w) = ([0u8; 8], [0u8; 8]);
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
    let mut kept: Vec<(u32, u8)> = q.into_iter().zip(pairs.iter().map(|p| p.1)).filter(|p| p.0 > 0).collect();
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
    fn weights_add_up() {
        let (j, w) = quantize_weights(&[(0.5, 3), (0.3, 9), (0.2, 1)]);
        assert_eq!(w.iter().map(|&x| x as u32).sum::<u32>(), 255);
        assert_eq!((j[0], j[1], j[2]), (3, 9, 1));
    }
}
