//! Exports the drawables of the entries named on the command line (drawables,
//! drawable dictionaries, fragments) to binary glTF:
//! `CHOMP_GAME=<folder> cargo run -p chomp-vfs --release --example gltf -- <out dir> <entry name>...`
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let out = std::path::PathBuf::from(a.first().expect("gltf <out dir> <entry name>..."));
    std::fs::create_dir_all(&out).unwrap();
    let inst = chomp_vfs::install_from_env().expect("game folder");
    let caps = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let ix = chomp_vfs::index(&inst, &caps);
    for it in ix.items.iter().filter(|it| a[1..].iter().any(|n| &it.name == n)) {
        let raw = chomp_vfs::read_stored(&ix.root.join(&ix.files[it.file as usize]), it.offset, it.stored).unwrap();
        let Ok(b) = chomp_vfs::decode(&raw, it.size) else { continue };
        let found = chomp_vfs::mesh::find_drawables(&b, it.size as usize);
        for (k, &(at, _)) in found.iter().enumerate() {
            let m = match chomp_vfs::mesh::drawable_in(&b, it.size as usize, at) {
                Ok(m) => m,
                Err(e) => {
                    println!("{} @{at:#x}: {e}", it.name);
                    continue;
                }
            };
            let name = if found.len() > 1 { format!("{}_{k}", it.name) } else { it.name.clone() };
            let p = out.join(format!("{name}.glb"));
            std::fs::write(&p, chomp_vfs::gltf::glb(&m, &name)).unwrap();
            let skinned = m.weights.iter().filter(|w| w.iter().any(|&x| x > 0)).count();
            println!("{} -> {} ({} vertices, {} skinned, {} triangles)", it.name, p.display(), m.positions.len(), skinned, m.indices.len() / 3);
        }
    }
}
