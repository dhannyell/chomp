//! `CHOMP_GAME=<pasta> cargo run -p chomp-vfs --release --example names`: how many entries and
//! nested archives have names (the index harvests and caches them in
//! `%LOCALAPPDATA%\chomp\names\harvest.txt`).
fn main() {
    let inst = chomp_vfs::install_from_env().expect("pasta do jogo");
    let caps = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let ix = chomp_vfs::index(&inst, &caps);
    let hex = |n: &str| n.len() >= 8 && n.bytes().all(|b| b.is_ascii_hexdigit()) || n.starts_with('#');
    let named = ix.items.iter().filter(|i| !hex(&i.name)).count();
    let nested: Vec<_> = ix.archives.iter().filter(|a| a.parent.is_some()).collect();
    let nested_named = nested.iter().filter(|a| !hex(&a.name)).count();
    println!(
        "{named} de {} entradas com nome; {nested_named} de {} archives aninhados; {:.0} ms",
        ix.items.len(),
        nested.len(),
        ix.millis
    );
    for a in nested.iter().filter(|a| hex(&a.name)).take(10) {
        println!("sem nome: {}", a.path);
    }
}
