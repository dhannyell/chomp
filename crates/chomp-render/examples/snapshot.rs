//! Renders the first model of the game folder in CHOMP_GAME whose
//! "archive/name" contains the argument (the biggest of them) to a PNG: `snapshot <name> [out.png]`.

use std::sync::Arc;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let want = args.first().expect("snapshot <name> [out.png]");
    let out = args.get(1).map_or("snapshot.png", |s| s.as_str());
    let inst = chomp_vfs::install_from_env().expect("game folder");
    let caps = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let ix = chomp_vfs::index(&inst, &caps);
    let i = ix
        .items
        .iter()
        .filter(|i| (i.format.contains("drawable") || i.format.contains("fragment")) && format!("{}/{}", ix.archives[i.archive as usize].path, i.name).contains(want.as_str()))
        .max_by_key(|i| i.size)
        .expect("no such model");
    let raw = chomp_vfs::read_stored(&ix.root.join(&ix.files[i.file as usize]), i.offset, i.stored).unwrap();
    let d = chomp_vfs::decode(&raw, i.size).map_err(|e| e.0).unwrap();
    let m = if i.format.contains("fragment") { chomp_vfs::mesh::fragment(&d, i.size as usize) } else { chomp_vfs::mesh::drawable(&d, i.size as usize) }.unwrap();
    let model = chomp_render::Model {
        positions: m.positions,
        normals: m.normals,
        indices: m.indices,
        parts: m.parts.iter().map(|p| (p.start, p.count, p.shader)).collect(),
    };
    let mut v = chomp_render::Viewer::new();
    v.show(Arc::new(model));
    v.view(chomp_render::View { width: 960, height: 640, ..Default::default() });
    let f = loop {
        if let Some(f) = v.take_frame() {
            break f;
        }
        if let Some(e) = v.error() {
            panic!("{e}");
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let mut rgba = f.bgra;
    for p in rgba.chunks_mut(4) {
        p.swap(0, 2);
    }
    image::RgbaImage::from_raw(f.width, f.height, rgba).unwrap().save(out).unwrap();
    println!("{} -> {out} in {:.1} ms", i.name, f.ms);
}
