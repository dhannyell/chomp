//! `peek <format substring> [n]`: hex of the first decoded bytes of matching entries, and marker counts.
fn main() {
    let inst = chomp_vfs::install_from_env().expect("pasta do jogo");
    let caps = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let ix = chomp_vfs::index(&inst, &caps);
    let want = std::env::args().nth(1).unwrap();
    let show: usize = std::env::args().nth(2).and_then(|s| s.parse().ok()).unwrap_or(3);
    let mut marks = std::collections::BTreeMap::<String, usize>::new();
    let mut shown = 0;
    for i in ix.items.iter().filter(|i| i.format.contains(&want)) {
        let raw = chomp_vfs::read_stored(&ix.root.join(&ix.files[i.file as usize]), i.offset, i.stored).unwrap();
        let d = chomp_vfs::decode(&raw, i.size).unwrap();
        for m in ["TTPF", "ETPF", "RDS5", "FPTT", "FPTE", "5SDR", "DDS ", "BC1", "BC7"] {
            if d.windows(4.min(m.len())).any(|w| w == &m.as_bytes()[..w.len()]) { *marks.entry(m.into()).or_default() += 1; }
        }
        if shown < show {
            shown += 1;
            println!("== {} {} size {}", ix.archives[i.archive as usize].path, i.name, i.size);
            for (r, c) in d[..d.len().min(256)].chunks(16).enumerate() {
                let a: String = c.iter().map(|&b| if (32..127).contains(&b) { b as char } else { '.' }).collect();
                println!("{:04x} {} {a}", r * 16, c.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" "));
            }
        }
    }
    println!("{marks:?}");
}
