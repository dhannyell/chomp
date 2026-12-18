//! `CHOMP_GAME=<pasta> cargo run -p chomp-vfs --release --example names`: how many entries and
//! nested archives have names (the first time the index finds them and keeps them in
//! `%LOCALAPPDATA%\chomp\names\harvest.txt`).
fn main() {
    let inst = chomp_vfs::install_from_env().expect("game folder");
    let caps = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let ix = chomp_vfs::index(&inst, &caps);
    let hex = |n: &str| n.len() >= 8 && n.bytes().all(|b| b.is_ascii_hexdigit()) || n.starts_with('#');
    let named = ix.items.iter().filter(|i| !hex(&i.name)).count();
    let nested: Vec<_> = ix.archives.iter().filter(|a| a.parent.is_some()).collect();
    let nested_named = nested.iter().filter(|a| !hex(&a.name)).count();
    println!(
        "{named} of {} entries named; {nested_named} of {} nested archives; {:.0} ms",
        ix.items.len(),
        nested.len(),
        ix.millis
    );
    for a in nested.iter().filter(|a| hex(&a.name)).take(10) {
        println!("unnamed: {}", a.path);
    }
}
