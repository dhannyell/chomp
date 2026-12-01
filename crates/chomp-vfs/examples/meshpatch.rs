//! Writes the primitives of a binary glTF over the geometries of a drawable,
//! in place, and prints the VICTORY_FILE_PATCH-style spec of the patches:
//! `CHOMP_GAME=<folder> cargo run -p chomp-vfs --release --example meshpatch -- <out dir> <entry name>[:<drawable>] <glb | --empty>`
//!
//! `--empty` leaves each geometry one zero-area triangle, so it draws
//! nothing; without `:<drawable>` it empties every drawable of the entry.
//!
//! The glb's primitives go to the drawable's geometries in order (as the
//! `gltf` example writes them); joints are the drawable's bone numbers
//! (`b<n>` nodes). Nothing is written when any geometry or stream does not fit.
use chomp_vfs::gltf::Primitive;
use chomp_vfs::mesh::{self, NewGeometry};

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() != 3 {
        eprintln!("meshpatch <out dir> <entry name>[:<drawable>] <glb | --empty>");
        std::process::exit(2);
    }
    let out = std::path::PathBuf::from(&a[0]);
    let (name, which) = match a[1].split_once(':') {
        Some((n, k)) => (n, Some(k.parse::<usize>().expect("drawable number"))),
        None => (a[1].as_str(), None),
    };
    let empty = a[2] == "--empty";
    let prims = if empty { Vec::new() } else { chomp_vfs::gltf::read(&std::fs::read(&a[2]).expect("glb")).unwrap_or_else(|e| fail(&e)) };
    // MESHPATCH_OLD_UV=1: the glb's texture coordinates are replaced by the
    // old geometry's (see `fit_prims`), so the part's own textures land
    // roughly where they did.
    let old_uv = std::env::var_os("MESHPATCH_OLD_UV").is_some();
    let inst = chomp_vfs::install_from_env().expect("game folder");
    let caps = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let ix = chomp_vfs::index(&inst, &caps);
    let it = ix.items.iter().find(|it| it.name == name).unwrap_or_else(|| fail("no such entry"));
    let file = ix.root.join(&ix.files[it.file as usize]);
    let raw = chomp_vfs::read_stored(&file, it.offset, it.stored).unwrap();
    let (_, mut b) = chomp_vfs::repack::streams(&raw).unwrap_or_else(|| fail("the entry is not zlib streams"));
    let size = it.size as usize;
    let found = mesh::find_drawables(&b, size);
    let ats: Vec<usize> = match which {
        Some(k) => vec![found.get(k).unwrap_or_else(|| fail("no such drawable")).0],
        None if empty => found.iter().map(|d| d.0).collect(),
        None => vec![found.first().unwrap_or_else(|| fail("no drawable")).0],
    };
    let old = b.clone();
    for at in ats {
        let prims = if empty { empty_prims(&b, size, at) } else { fit_prims(&b, size, at, &prims, old_uv) };
        write_drawable(&mut b, size, at, prims);
    }
    let patches = chomp_vfs::repack::repack(&raw, &b, &file, it.offset).unwrap_or_else(|e| fail(&e));
    if patches.is_empty() {
        println!("nothing changed");
        return;
    }
    let spec = chomp_vfs::ttdb::write_patches(&patches, &out).unwrap_or_else(|e| fail(&e));
    std::fs::write(out.join("spec.txt"), &spec).unwrap();
    let changed = old.iter().zip(&b).filter(|(x, y)| x != y).count();
    println!("{} patches, {changed} bytes changed; spec in {}", patches.len(), out.join("spec.txt").display());
}

/// One triangle per geometry, its three corners on the geometry's first vertex.
fn empty_prims(b: &[u8], size: usize, at: usize) -> Vec<Primitive> {
    let m = mesh::drawable_in(b, size, at).unwrap_or_else(|e| fail(&e));
    m.parts
        .iter()
        .enumerate()
        .map(|(g, part)| {
            let first = m.indices[part.start as usize..(part.start + part.count) as usize].iter().copied().min().unwrap_or(0) as usize;
            let geometry = NewGeometry { positions: vec![m.positions[first]; 3], triangles: vec![[0, 1, 2]], ..Default::default() };
            Primitive { mesh: String::new(), material: format!("empty {g}"), geometry }
        })
        .collect()
}

/// With fewer primitives than geometries (or with `old_uv`), every triangle
/// of the primitives goes to the geometry of the old vertex nearest its
/// centre, so its skin and textures come from there; unused geometries are
/// emptied. With `old_uv` each corner takes the texture coordinates of the
/// nearest old vertex of that geometry, or, when the corners would land on
/// different islands of the texture, all three take the centre's.
fn fit_prims(b: &[u8], size: usize, at: usize, prims: &[Primitive], old_uv: bool) -> Vec<Primitive> {
    let mut out = empty_prims(b, size, at);
    if prims.len() >= out.len() && !old_uv {
        return prims.to_vec();
    }
    let m = mesh::drawable_in(b, size, at).unwrap_or_else(|e| fail(&e));
    // Each old vertex: position, geometry, index.
    let mut old: Vec<([f32; 3], usize, usize)> = Vec::new();
    for (g, part) in m.parts.iter().enumerate() {
        let mut seen = std::collections::BTreeSet::new();
        for &i in &m.indices[part.start as usize..(part.start + part.count) as usize] {
            if seen.insert(i) {
                old.push((m.positions[i as usize], g, i as usize));
            }
        }
    }
    let d2 = |a: [f32; 3], b: [f32; 3]| (0..3).map(|k| (a[k] - b[k]) * (a[k] - b[k])).sum::<f32>();
    let uv = |i: usize| m.uv_sets[0].get(i).copied().unwrap_or([0., 0.]);
    let duv = |a: usize, b: usize| ((uv(a)[0] - uv(b)[0]).powi(2) + (uv(a)[1] - uv(b)[1]).powi(2)).sqrt();
    // Each geometry's texture density: the median texture distance per unit
    // of distance along its edges. A CJ triangle whose corners lie further
    // apart in the texture than three times that spans more than one island.
    let density: Vec<f32> = m
        .parts
        .iter()
        .map(|part| {
            let idx = &m.indices[part.start as usize..(part.start + part.count) as usize];
            let mut r: Vec<f32> = idx
                .chunks_exact(3)
                .flat_map(|t| [(t[0], t[1]), (t[1], t[2]), (t[2], t[0])])
                .filter_map(|(a, b)| {
                    let d = d2(m.positions[a as usize], m.positions[b as usize]).sqrt();
                    (d > 1e-6).then(|| duv(a as usize, b as usize) / d)
                })
                .collect();
            r.sort_by(f32::total_cmp);
            r.get(r.len() / 2).copied().unwrap_or(0.)
        })
        .collect();
    let nearest = |p: [f32; 3], g: Option<usize>| {
        old.iter().filter(|o| g.is_none_or(|g| o.1 == g)).min_by(|a, b| d2(a.0, p).total_cmp(&d2(b.0, p))).copied().unwrap()
    };
    // The old triangles of each geometry.
    let tris: Vec<Vec<[usize; 3]>> = m
        .parts
        .iter()
        .map(|part| m.indices[part.start as usize..(part.start + part.count) as usize].chunks_exact(3).map(|t| [t[0] as usize, t[1] as usize, t[2] as usize]).collect())
        .collect();
    let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    // Barycentric coordinates of `p` projected onto the plane of `t`.
    let bary = |p: [f32; 3], t: [usize; 3]| {
        let [a, b, c] = t.map(|i| m.positions[i]);
        let (v0, v1, v2) = (sub(b, a), sub(c, a), sub(p, a));
        let (d00, d01, d11, d20, d21) = (dot(v0, v0), dot(v0, v1), dot(v1, v1), dot(v2, v0), dot(v2, v1));
        let den = d00 * d11 - d01 * d01;
        if den.abs() < 1e-14 {
            return [1., 0., 0.];
        }
        let v = (d11 * d20 - d01 * d21) / den;
        let w = (d00 * d21 - d01 * d20) / den;
        [1. - v - w, v, w]
    };
    let clamp = |w: [f32; 3]| {
        let w = w.map(|x| x.max(0.));
        let s = w[0] + w[1] + w[2];
        if s > 0. { w.map(|x| x / s) } else { [1. / 3.; 3] }
    };
    let at = |t: [usize; 3], w: [f32; 3]| {
        let mut q = [0f32; 3];
        for k in 0..3 {
            for (i, x) in t.iter().zip(w) {
                q[k] += m.positions[*i][k] * x;
            }
        }
        q
    };
    // The old triangle of geometry `g` nearest `p`, and the clamped
    // barycentric coordinates of the nearest point on it.
    let nearest_tri = |p: [f32; 3], g: usize| {
        tris[g]
            .iter()
            .map(|&t| {
                let w = clamp(bary(p, t));
                (d2(at(t, w), p), t, w)
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|x| (x.1, x.2))
            .unwrap()
    };
    let uv_of = |j: usize, t: [usize; 3], w: [f32; 3]| {
        let mut u = [0f32; 2];
        for (i, x) in t.iter().zip(w) {
            let q = m.uv_sets[j].get(*i).copied().unwrap_or([0., 0.]);
            u[0] += q[0] * x;
            u[1] += q[1] * x;
        }
        u
    };
    let mut split: Vec<Option<mesh::NewGeometry>> = vec![None; m.parts.len()];
    let (mut flat, mut total) = (0, 0);
    for p in prims {
        let s = &p.geometry;
        let mut maps: Vec<std::collections::HashMap<(u32, i64, i64), u32>> = vec![Default::default(); m.parts.len()];
        for t in &s.triangles {
            let c = [0, 1, 2].map(|k| t.iter().map(|&v| s.positions[v as usize][k]).sum::<f32>() / 3.);
            let g = nearest(c, None).1;
            // Each corner's texture coordinates (4 sets), from the nearest
            // point of the old surface.
            let mut uvs = [[[0f32; 2]; 4]; 3];
            if old_uv {
                for k in 0..3 {
                    let (ot, w) = nearest_tri(s.positions[t[k] as usize], g);
                    uvs[k] = [0, 1, 2, 3].map(|j| uv_of(j, ot, w));
                }
                let dist = |a: [f32; 2], b: [f32; 2]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt();
                let far = [(0, 1), (1, 2), (2, 0)].iter().any(|&(x, y)| {
                    let d = d2(s.positions[t[x] as usize], s.positions[t[y] as usize]).sqrt();
                    dist(uvs[x][0], uvs[y][0]) > 3. * density[g] * d + 0.01
                });
                total += 1;
                if far {
                    // Across islands: the old triangle at the centre, its
                    // texture mapping carried over the corners, shrunk
                    // around the centre to stay on its island.
                    flat += 1;
                    let (ot, wc) = nearest_tri(c, g);
                    for j in 0..4 {
                        let mid = uv_of(j, ot, wc);
                        let aff = [0, 1, 2].map(|k| uv_of(j, ot, bary(s.positions[t[k] as usize], ot)));
                        let reach = aff.iter().map(|u| dist(*u, mid)).fold(0f32, f32::max);
                        let f = if reach > 0.01 { 0.01 / reach } else { 1. };
                        for k in 0..3 {
                            uvs[k][j] = [mid[0] + (aff[k][0] - mid[0]) * f, mid[1] + (aff[k][1] - mid[1]) * f];
                        }
                    }
                }
            }
            let n = split[g].get_or_insert_with(Default::default);
            let map = &mut maps[g];
            let mut tri = [0u32; 3];
            for k in 0..3 {
                let v = t[k];
                let key = if old_uv { (v, (uvs[k][0][0] * 1e3).round() as i64, (uvs[k][0][1] * 1e3).round() as i64) } else { (v, 0, 0) };
                tri[k] = *map.entry(key).or_insert_with(|| {
                    let v = v as usize;
                    n.positions.push(s.positions[v]);
                    if s.normals.len() == s.positions.len() {
                        n.normals.push(s.normals[v]);
                    }
                    for j in 0..4 {
                        if old_uv {
                            n.uvs[j].push(uvs[k][j]);
                        } else if s.uvs[j].len() == s.positions.len() {
                            n.uvs[j].push(s.uvs[j][v]);
                        }
                    }
                    if s.joints.len() == s.positions.len() {
                        n.joints.push(s.joints[v]);
                        n.weights.push(s.weights[v]);
                    }
                    (n.positions.len() - 1) as u32
                });
            }
            n.triangles.push(tri);
        }
    }
    if old_uv {
        println!("{flat} of {total} triangles across texture islands, mapped from their centre");
    }
    for (g, n) in split.into_iter().enumerate() {
        if let Some(n) = n {
            println!("geometry {g}: {} triangles of the glb ({} before)", n.triangles.len(), m.parts[g].count / 3);
            out[g] = Primitive { mesh: String::new(), material: format!("split {g}"), geometry: n };
        }
    }
    out
}

fn write_drawable(b: &mut Vec<u8>, size: usize, at: usize, mut prims: Vec<Primitive>) {
    let layouts = mesh::layout_in(b, size, at).unwrap_or_else(|e| fail(&e));
    if prims.len() != layouts.len() {
        fail(&format!("the glb has {} primitives, the drawable {} geometries", prims.len(), layouts.len()));
    }
    for (g, (l, p)) in layouts.iter().zip(&mut prims).enumerate() {
        // Editors split vertices on tiny normal differences: when there is
        // no room, merge near-equal ones, a little more each time.
        let mut tries = [0., 0.1, 0.5, 2.].into_iter();
        let w = loop {
            let deg = tries.next().unwrap();
            let k = if deg > 0. { p.geometry.weld(deg) } else { 0 };
            if k > 0 {
                println!("geometry {g} ({}): {k} vertices merged within {deg} degrees", p.material);
            }
            let mut tried = b.clone();
            match mesh::write_geometry(&mut tried, size, l, &p.geometry) {
                Ok(w) => {
                    *b = tried;
                    break w;
                }
                Err(e) if !e.contains("room for") || deg >= 2. => fail(&format!("geometry {g} ({}): {e}", p.material)),
                Err(_) => {}
            }
        };
        println!("geometry {g} ({}): {} vertices (room {}), indices {} / {} bytes", p.material, w.vertices, w.room, w.index_bytes, w.index_room);
        if p.material.starts_with("empty") {
            // The old vertices and indices past the new ones are unused:
            // zeros compress to almost nothing, so the streams fit again.
            let total = u32::from_le_bytes(b[l.vertex_buffer + 8..l.vertex_buffer + 12].try_into().unwrap()) as usize * 4;
            let mut offs: Vec<(usize, bool)> = l.slots.iter().enumerate().filter(|x| *x.1 >> 7 != 0).map(|(k, &v)| ((v >> 9 << 2) as usize, k == 0 && v & 0x1ff == 0x42)).collect();
            offs.sort();
            for (k, &(off, _)) in offs.iter().enumerate() {
                // Packed positions keep a 32-byte header before their stream.
                let end = offs.get(k + 1).map_or(total, |&(o, packed)| if packed { o - 0x20 } else { o });
                let per = (end - off) / w.room.max(1);
                b[l.vertices + off + per * w.vertices..l.vertices + end].fill(0);
            }
            b[l.index + w.index_bytes..l.index + w.index_room].fill(0);
        }
    }
    // Decode what was written and compare it with the glb.
    let m = mesh::drawable_in(b, size, at).unwrap_or_else(|e| fail(&e));
    for (g, p) in prims.iter().enumerate() {
        let (part, e) = (m.parts[g], &p.geometry);
        let idx = &m.indices[part.start as usize..(part.start + part.count) as usize];
        let lo = idx.iter().copied().min().unwrap_or(0) as usize;
        let same_tris = idx.len() == 3 * e.triangles.len() && idx.chunks(3).zip(&e.triangles).all(|(t, u)| (0..3).all(|k| t[k] as usize - lo == u[k] as usize));
        let (mut pos, mut uv, mut nrm, mut skin) = (0f32, 0f32, 1f32, 0);
        for (i, q) in e.positions.iter().enumerate() {
            pos = pos.max((0..3).map(|k| (m.positions[lo + i][k] - q[k]).abs()).fold(0., f32::max));
            if let Some(u) = e.uvs[0].get(i) {
                uv = uv.max((0..2).map(|k| (m.uv_sets[0][lo + i][k] - u[k]).abs()).fold(0., f32::max));
            }
            if let Some(n) = e.normals.get(i) {
                nrm = nrm.min((0..3).map(|k| m.normals[lo + i][k] * n[k]).sum());
            }
            if let (Some(j), Some(w)) = (e.joints.get(i), e.weights.get(i)) {
                // Weight per bone, as a fraction of the vertex's total (the
                // game repeats bones and does not always add up to 255).
                let per_bone = |j: &[u8; 8], w: &[u8; 8]| {
                    let mut v = [0f32; 256];
                    let t: f32 = w.iter().map(|&x| x as f32).sum::<f32>().max(1.);
                    for k in 0..8 {
                        v[j[k] as usize] += w[k] as f32 / t;
                    }
                    v
                };
                let (x, y) = (per_bone(j, w), per_bone(&m.joints[lo + i], &m.weights[lo + i]));
                skin += x.iter().zip(&y).any(|(a, b)| (a - b).abs() > 2.5 / 255.) as usize;
            }
        }
        println!("  check {g}: triangles {}, position err {pos:.1e}, uv0 err {uv:.1e}, worst normal dot {nrm:.3}, skin differs on {skin} vertices", if same_tris { "same" } else { "DIFFERENT" });
    }
}

fn fail(e: &str) -> ! {
    eprintln!("{e}");
    std::process::exit(1)
}
