//! `CHOMP_GAME=<pasta> cargo run -p chomp-vfs --release --example bink`: counts the Bink 2
//! revisions (4th byte of "KB2?") and shows a few headers.

use std::collections::BTreeMap;

fn main() {
    let inst = &chomp_vfs::install_from_env().expect("game folder");
    let caps = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let ix = chomp_vfs::index(inst, &caps);
    let mut revs: BTreeMap<u8, (usize, u64)> = BTreeMap::new();
    let mut shown = 0;
    let mut alpha = 0usize;
    for i in ix.items.iter().filter(|i| i.format == "Bink 2") {
        let path = inst.root.join(&inst.archives[i.file as usize]);
        let Ok(h) = chomp_vfs::read_stored(&path, i.offset, i.stored.min(64)) else { continue };
        if h.len() < 44 {
            continue;
        }
        let u = |o: usize| u32::from_le_bytes(h[o..o + 4].try_into().unwrap());
        if u(36) & 0x100000 != 0 {
            alpha += 1;
        }
        let e = revs.entry(h[3]).or_default();
        e.0 += 1;
        e.1 += i.size;
        if shown < 12 {
            shown += 1;
            println!(
                "KB2{} {:>9} B  {}x{}  {} frames  {}/{} fps  audio {}  {}/{}",
                h[3] as char, u(4) + 8, u(20), u(24), u(8), u(28), u(32), u(40),
                ix.archives[i.archive as usize].path, i.name
            );
        }
    }
    // `-- <pasta>`: writes the smallest video of each revision (and with audio) there.
    if let Some(out) = std::env::args().nth(1) {
        let mut best: BTreeMap<(u8, bool), &chomp_vfs::Item> = BTreeMap::new();
        for i in ix.items.iter().filter(|i| i.format == "Bink 2") {
            let path = inst.root.join(&inst.archives[i.file as usize]);
            let Ok(h) = chomp_vfs::read_stored(&path, i.offset, 64) else { continue };
            let audio = u32::from_le_bytes(h[40..44].try_into().unwrap()) > 0;
            // CHOMP_BINK_SAMPLE=n: the start (4 MB) of every n-th video, for decoder tests.
            if let Some(n) = std::env::var("CHOMP_BINK_SAMPLE").ok().and_then(|v| v.parse::<usize>().ok()) {
                static SEEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % n == 0 {
                    let want = i.size.min(4 << 20);
                    let raw = chomp_vfs::read_stored(&path, i.offset, i.stored.min(want + want / 4 + 4096)).unwrap();
                    let data = chomp_vfs::decode(&raw, want).unwrap();
                    std::fs::create_dir_all(format!("{out}/sample")).unwrap();
                    std::fs::write(format!("{out}/sample/KB2{}_a{}_{}.bk2", h[3] as char, audio as u8, i.name), &data).unwrap();
                }
                continue;
            }
            // CHOMP_BINK_NAMES=a,b: those entries too, whatever their size.
            if std::env::var("CHOMP_BINK_NAMES").is_ok_and(|v| v.split(',').any(|n| n == i.name)) {
                let path = inst.root.join(&inst.archives[i.file as usize]);
                let data = chomp_vfs::decode(&chomp_vfs::read_stored(&path, i.offset, i.stored).unwrap(), i.size).unwrap();
                std::fs::write(format!("{out}/KB2{}_{}.bk2", h[3] as char, i.name), &data).unwrap();
                continue;
            }
            let e = best.entry((h[3], audio)).or_insert(i);
            if i.size < e.size {
                *e = i;
            }
        }
        std::fs::create_dir_all(&out).unwrap();
        for ((r, audio), i) in best {
            let path = inst.root.join(&inst.archives[i.file as usize]);
            let raw = chomp_vfs::read_stored(&path, i.offset, i.stored).unwrap();
            let data = chomp_vfs::decode(&raw, i.size).unwrap();
            let name = format!("{out}/KB2{}_{}_{}.bk2", r as char, if audio { "audio" } else { "mute" }, i.name);
            std::fs::write(&name, &data).unwrap();
            println!("escrito {name} ({} KB)", data.len() >> 10);
        }
    }
    // CHOMP_BINK_TOP=n: the n biggest videos.
    if let Some(n) = std::env::var("CHOMP_BINK_TOP").ok().and_then(|v| v.parse::<usize>().ok()) {
        let mut v: Vec<_> = ix.items.iter().filter(|i| i.format == "Bink 2").collect();
        v.sort_by(|a, b| b.size.cmp(&a.size));
        for i in v.into_iter().take(n) {
            let path = inst.root.join(&inst.archives[i.file as usize]);
            let Ok(h) = chomp_vfs::read_stored(&path, i.offset, 64) else { continue };
            let u = |o: usize| u32::from_le_bytes(h[o..o + 4].try_into().unwrap());
            println!(
                "{:>6} MB  {}x{}  {:>6.1} s  audio {}  alpha {}  {}/{}",
                i.size >> 20, u(20), u(24), u(8) as f64 * u(32) as f64 / u(28) as f64, u(40),
                u(36) & 0x100000 != 0, ix.archives[i.archive as usize].path, i.name
            );
        }
    }
    println!("--- with alpha: {alpha}");
    println!("--- revisions");
    for (r, (n, b)) in revs {
        println!("KB2{} ({:#04x}): {n} videos, {} MB", r as char, r, b >> 20);
    }
}
