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
    if mesh.uvs.len() == n {
        buf.clear();
        for &[u, v] in &mesh.uvs {
            f32s(&mut buf, u);
            f32s(&mut buf, v);
        }
        let a = add(&mut bin, &buf, format!("\"componentType\":5126,\"count\":{n},\"type\":\"VEC2\""));
        let _ = write!(attrs, ",\"TEXCOORD_0\":{a}");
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
}
