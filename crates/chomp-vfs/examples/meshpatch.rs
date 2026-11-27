//! Writes the primitives of a binary glTF over the geometries of a drawable,
//! in place, and prints the VICTORY_FILE_PATCH-style spec of the patches:
//! `CHOMP_GAME=<folder> cargo run -p chomp-vfs --release --example meshpatch -- <out dir> <entry name>[:<drawable>] <glb>`
//!
//! The glb's primitives go to the drawable's geometries in order (as the
//! `gltf` example writes them); joints are the drawable's bone numbers
//! (`b<n>` nodes). Nothing is written when any geometry or stream does not fit.
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() != 3 {
        eprintln!("meshpatch <out dir> <entry name>[:<drawable>] <glb>");
        std::process::exit(2);
    }
    let out = std::path::PathBuf::from(&a[0]);
    let (name, which) = match a[1].split_once(':') {
        Some((n, k)) => (n, k.parse::<usize>().expect("drawable number")),
        None => (a[1].as_str(), 0),
    };
    let mut prims = chomp_vfs::gltf::read(&std::fs::read(&a[2]).expect("glb")).unwrap_or_else(|e| fail(&e));
    let inst = chomp_vfs::install_from_env().expect("game folder");
    let caps = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let ix = chomp_vfs::index(&inst, &caps);
    let it = ix.items.iter().find(|it| it.name == name).unwrap_or_else(|| fail("no such entry"));
    let file = ix.root.join(&ix.files[it.file as usize]);
    let raw = chomp_vfs::read_stored(&file, it.offset, it.stored).unwrap();
    let (_, mut b) = chomp_vfs::repack::streams(&raw).unwrap_or_else(|| fail("the entry is not zlib streams"));
    let size = it.size as usize;
    let &(at, _) = chomp_vfs::mesh::find_drawables(&b, size).get(which).unwrap_or_else(|| fail("no such drawable"));
    let layouts = chomp_vfs::mesh::layout_in(&b, size, at).unwrap_or_else(|e| fail(&e));
    if prims.len() != layouts.len() {
        fail(&format!("the glb has {} primitives, the drawable {} geometries", prims.len(), layouts.len()));
    }
    let old = b.clone();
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
            match chomp_vfs::mesh::write_geometry(&mut tried, size, l, &p.geometry) {
                Ok(w) => {
                    b = tried;
                    break w;
                }
                Err(e) if !e.contains("room for") || deg >= 2. => fail(&format!("geometry {g} ({}): {e}", p.material)),
                Err(_) => {}
            }
        };
        println!("geometry {g} ({}): {} vertices (room {}), indices {} / {} bytes", p.material, w.vertices, w.room, w.index_bytes, w.index_room);
    }
    // Decode what was written and compare it with the glb.
    let m = chomp_vfs::mesh::drawable_in(&b, size, at).unwrap_or_else(|e| fail(&e));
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

fn fail(e: &str) -> ! {
    eprintln!("{e}");
    std::process::exit(1)
}
