//! Decodes every readable entry of the game folder in CHOMP_GAME and reports
//! failures and throughput: `CHOMP_GAME=<pasta> cargo run -p chomp-vfs --release --example decode`.

use std::time::Instant;

fn main() {
    let inst = chomp_vfs::install_from_env().expect("game folder");
    let caps = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let ix = chomp_vfs::index(&inst, &caps);
    let limit: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(64 << 20);
    let t = Instant::now();
    let (mut ok, mut bad, mut bytes) = (0, 0, 0u64);
    for i in ix.items.iter().filter(|i| i.stored <= limit && i.format.starts_with("zlib")) {
        let path = ix.root.join(&ix.files[i.file as usize]);
        let raw = chomp_vfs::read_stored(&path, i.offset, i.stored).unwrap();
        match chomp_vfs::decode(&raw, i.size) {
            Ok(d) => {
                ok += 1;
                bytes += d.len() as u64;
            }
            Err(e) => {
                bad += 1;
                if bad <= 10 {
                    println!("{} {} {}: {e}", ix.archives[i.archive as usize].path, i.name, i.format);
                }
            }
        }
    }
    let s = t.elapsed().as_secs_f64();
    println!("{ok} ok, {bad} failures, {} MB in {s:.1} s ({:.0} MB/s)", bytes >> 20, bytes as f64 / 1048576. / s);
}
