//! The characters found in the game's part catalogs:
//! `CHOMP_GAME=<folder> cargo run -p chomp-vfs --release --example characters [name prefix]`
fn main() {
    let filter = std::env::args().nth(1).unwrap_or_default();
    let inst = chomp_vfs::install_from_env().expect("game folder");
    let caps = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let ix = chomp_vfs::index_with_saved_names(&inst, &caps);
    let t = std::time::Instant::now();
    let found = chomp_vfs::characters::find(&ix);
    let parts: usize = found.list.iter().map(|c| c.parts.len()).sum();
    println!("{} characters, {parts} parts, in {:.1} s", found.len(), t.elapsed().as_secs_f32());
    for c in found.list.iter().filter(|c| c.name.starts_with(&filter)) {
        let mut kinds: Vec<&str> = c.parts.iter().map(|p| p.kind.as_str()).collect();
        kinds.dedup();
        println!("{} ({} parts): {}", c.name, c.parts.len(), kinds.join(" "));
    }
}
