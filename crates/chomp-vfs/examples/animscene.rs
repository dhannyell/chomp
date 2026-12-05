//! `CHOMP_GAME=<pasta> cargo run -p chomp-vfs --release --example animscene -- <folder> [n]`:
//! summarizes the animscenes whose archive path ends with `<folder>` (for example
//! `cinematic/animscene/air_cater`), naming what the index knows.
use std::collections::HashMap;

fn main() {
    let mut a = std::env::args().skip(1);
    let folder = a.next().expect("folder");
    let n: usize = a.next().map_or(3, |s| s.parse().unwrap());
    let inst = chomp_vfs::install_from_env().expect("game folder");
    let caps = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let ix = chomp_vfs::index_with_saved_names(&inst, &caps);
    let mut names: HashMap<u64, &str> = HashMap::new();
    for i in &ix.items {
        let n = i.name.rsplit('/').next().unwrap_or(&i.name);
        let n = n.rsplit_once('.').map_or(n, |s| s.0);
        names.insert(chomp_vfs::rpf9::joaat(n) as u64, n);
        names.insert(chomp_vfs::rpf9::hash64(n), n);
    }
    let name = |h: u64| names.get(&h).map_or(format!("{h:08x}"), |s| s.to_string());
    let mut scenes: Vec<_> = ix.items.iter().filter(|i| i.format.contains("animscene") && ix.archives[i.archive as usize].path.ends_with(&folder)).collect();
    scenes.sort_by_key(|i| std::cmp::Reverse(i.size));
    for i in scenes.into_iter().take(n) {
        let raw = chomp_vfs::read_stored(&ix.root.join(&ix.files[i.file as usize]), i.offset, i.stored).unwrap();
        let d = chomp_vfs::decode(&raw, i.size).unwrap();
        let Some(s) = chomp_vfs::animscene::parse(&d) else { println!("== {}: not read", i.name); continue };
        println!("== {} · {} entities · {} sections · {} events · {} clips · {:.1} s", i.name, s.entities.len(), s.sections.len(), s.all_events().len(), s.clips().len(), s.length());
        if !s.scenes.is_empty() {
            println!("  plays scenes: {}", s.scenes.iter().map(|&h| name(h as u64)).collect::<Vec<_>>().join(", "));
        }
        for e in &s.entities {
            println!("  entity {:<28} kind {:08x}{}", name(e.id as u64), e.kind, e.model.map(|m| format!(" model {}", name(m))).unwrap_or_default());
        }
        for p in &s.playback_lists {
            println!("  playback {:08x}: {}", p.id, p.sections.iter().map(|x| format!("{x:08x}")).collect::<Vec<_>>().join(" → "));
        }
        let mut events = s.all_events();
        events.sort_by(|a, b| a.1.start.total_cmp(&b.1.start));
        for (sec, e) in events.iter().filter(|(_, e)| !e.clips.is_empty()).take(25) {
            println!(
                "  {:7.2}–{:<7.2} section {sec:08x}  {:<20} kind {:08x}  {}",
                e.start,
                e.end,
                e.entity.map(|x| name(x as u64)).unwrap_or_default(),
                e.kind,
                e.clips.iter().map(|c| format!("{}/{:08x}", name(c.dictionary as u64), c.name)).collect::<Vec<_>>().join(", ")
            );
        }
    }
}
