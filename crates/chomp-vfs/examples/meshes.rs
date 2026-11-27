//! Decodes the drawables of the game folder in CHOMP_GAME into meshes and
//! reports failures: `meshes [format substring] [max entries] [name to export as OBJ]`.

use std::collections::BTreeMap;

fn main() {
    let inst = chomp_vfs::install_from_env().expect("game folder");
    let caps = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let ix = chomp_vfs::index(&inst, &caps);
    let args: Vec<String> = std::env::args().skip(1).collect();
    let want = args.first().map_or("drawable", |s| s.as_str());
    let max: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(usize::MAX);
    let export = args.get(2);
    let items: Vec<_> = ix.items.iter().filter(|i| i.format.contains(want) && export.is_none_or(|n| format!("{}/{}", ix.archives[i.archive as usize].path, i.name).contains(n.as_str()))).collect();
    let step = (items.len() / max.min(items.len()).max(1)).max(1);
    let (mut ok, mut verts, mut tris, mut right) = (0, 0usize, 0usize, 0usize);
    let mut errors: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let t = std::time::Instant::now();
    for i in items.iter().step_by(step) {
        let raw = chomp_vfs::read_stored(&ix.root.join(&ix.files[i.file as usize]), i.offset, i.stored).unwrap();
        let d = match chomp_vfs::decode(&raw, i.size) {
            Ok(d) => d,
            Err(e) => {
                errors.entry(e.0).or_insert((0, i.name.clone())).0 += 1;
                continue;
            }
        };
        let mesh = if i.format.contains("fragment") { chomp_vfs::mesh::fragment(&d, i.size as usize) } else { chomp_vfs::mesh::drawable(&d, i.size as usize) };
        match mesh {
            Ok(m) => {
                ok += 1;
                verts += m.positions.len();
                tris += m.indices.len() / 3;
                // Triangles with a right angle: many in made objects, few when axes are mixed up.
                for f in m.indices.chunks(3) {
                    let p = |k: usize| m.positions[f[k] as usize];
                    let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
                    let cos = |a: [f32; 3], b: [f32; 3]| {
                        let d = a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
                        d.abs() / ((a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt() * (b[0] * b[0] + b[1] * b[1] + b[2] * b[2]).sqrt() + 1e-20)
                    };
                    if (0..3).any(|k| cos(sub(p((k + 1) % 3), p(k)), sub(p((k + 2) % 3), p(k))) < 0.005) {
                        right += 1;
                    }
                }
                if let Some(n) = export {
                    let out = format!("{}.obj", n.replace('/', "_"));
                    std::fs::write(&out, m.to_obj()).unwrap();
                    println!("{} -> {out}: {} vertices, {} triangles, bounds {:?}", i.name, m.positions.len(), m.indices.len() / 3, m.bounds());
                    return;
                }
            }
            Err(e) => {
                let key: String = e.chars().filter(|c| !c.is_ascii_digit()).collect();
                errors.entry(key).or_insert((0, format!("{} ({e})", i.name))).0 += 1;
            }
        }
    }
    println!("{ok} ok, {verts} vertices, {tris} triangles ({:.1}% with a right angle) in {:.1} s", 100. * right as f64 / tris.max(1) as f64, t.elapsed().as_secs_f64());
    for (e, (n, first)) in errors {
        println!("{n:>6} {e}  e.g. {first}");
    }
}

