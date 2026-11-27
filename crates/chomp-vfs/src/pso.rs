//! PSIN: RAGE's binary metadata (PSO, "parser structure object"), the
//! binary form of the game's .meta/.ymt files. A run of sections, each a
//! tag and a big-endian u32 size counting its 8-byte header:
//! - PSIN the instance data, opening with the root structure's name hash
//! - LSCH the structures' layouts, carried in the file
//! - LENM the enums, LSNS, LGID, LRSC (names and resources)
//! - CHKS the file size and a checksum
//!
//! Field names are hashes; without the names the data reads as numbers.

pub struct Section {
    pub tag: String,
    pub offset: usize,
    pub size: usize,
}

pub fn is_pso(b: &[u8]) -> bool {
    b.starts_with(b"PSIN")
}

/// The sections, as far as they chain.
pub fn sections(b: &[u8]) -> Vec<Section> {
    let mut out = Vec::new();
    let mut o = 0;
    while o + 8 <= b.len() {
        let tag = &b[o..o + 4];
        let size = u32::from_be_bytes(b[o + 4..o + 8].try_into().unwrap()) as usize;
        if !tag.iter().all(u8::is_ascii_alphanumeric) || size < 8 || o + size > b.len() {
            break;
        }
        out.push(Section { tag: String::from_utf8_lossy(tag).into_owned(), offset: o, size });
        o += size;
    }
    out
}

/// The root structure's name hash.
pub fn root(b: &[u8]) -> Option<u32> {
    is_pso(b).then(|| b.get(8..12)).flatten().map(|h| u32::from_be_bytes(h.try_into().unwrap()))
}

pub fn describe(tag: &str) -> &'static str {
    match tag {
        "PSIN" => "dados da instância",
        "LSCH" => "estruturas (layout dos campos)",
        "LENM" => "enums",
        "LSNS" => "nomes",
        "LGID" => "ids",
        "LRSC" => "recursos",
        "CHKS" => "tamanho e checksum",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn chains_sections() {
        let mut b = b"PSIN\x00\x00\x00\x10\xdf\xa8\xcc\x28\x00\x00\x00\x00".to_vec();
        b.extend(b"CHKS\x00\x00\x00\x08");
        let s = super::sections(&b);
        assert_eq!(s.iter().map(|s| (s.tag.as_str(), s.offset, s.size)).collect::<Vec<_>>(), [("PSIN", 0, 16), ("CHKS", 16, 8)]);
        assert_eq!(super::root(&b), Some(0xdfa8cc28));
    }
}
