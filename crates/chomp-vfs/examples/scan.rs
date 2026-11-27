//! `CHOMP_GAME=<pasta> cargo run -p chomp-vfs --release --example scan`: indexes the
//! game folder in CHOMP_GAME and prints totals and the most common formats.

use std::collections::HashMap;

fn main() {
    let inst = &chomp_vfs::install_from_env().expect("game folder");
    let caps = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    println!("{} · {} archives · {} GB · {} capturas", inst.root.display(), inst.archives.len(), inst.bytes >> 30, caps.len());
    let ix = chomp_vfs::index_with_saved_names(inst, &caps);
    println!("{:.0} ms · {} archives ({} indexados) · {} entradas", ix.millis, ix.archives.len(), ix.indexed_archives(), ix.items.len());
    let mut formats: HashMap<&str, usize> = HashMap::new();
    for i in &ix.items {
        *formats.entry(i.format.as_str()).or_default() += 1;
    }
    let mut f: Vec<_> = formats.into_iter().collect();
    f.sort_by(|a, b| b.1.cmp(&a.1));
    for (k, n) in f.iter().take(30) {
        println!("{n:8} {k}");
    }
    for a in ix.archives.iter().filter(|a| a.depth == 0) {
        println!("{:40} {:6} {:?}", a.path, a.entries, a.status);
    }
}

