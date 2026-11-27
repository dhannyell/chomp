//! Formats per top-level archive: `CHOMP_GAME=<pasta> cargo run -p chomp-vfs --release --example formats [archive]`.
use std::collections::BTreeMap;
fn main() {
    let inst = chomp_vfs::install_from_env().expect("pasta do jogo");
    let caps = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let ix = chomp_vfs::index(&inst, &caps);
    let only = std::env::args().nth(1);
    let mut m: BTreeMap<(String, String), (usize, u64)> = BTreeMap::new();
    for i in &ix.items {
        let top = ix.files[i.file as usize].to_string_lossy().to_string();
        if only.as_ref().is_some_and(|o| !top.contains(o.as_str())) { continue; }
        let e = m.entry((top, i.format.clone())).or_default();
        e.0 += 1; e.1 += i.size;
    }
    for ((a, f), (n, b)) in m { println!("{a:30} {f:30} {n:6} {:8} KB", b >> 10); }
}
