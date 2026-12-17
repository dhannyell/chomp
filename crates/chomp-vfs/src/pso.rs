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
        "PSIN" => "instance data",
        "LSCH" => "structures (field layout)",
        "LENM" => "enums",
        "LSNS" => "names",
        "LGID" => "ids",
        "LRSC" => "resources",
        "CHKS" => "size and checksum",
        _ => "",
    }
}

// ---------------------------------------------------------------------------
// Reading the instance data by the layout the file carries.
//
// PSIN opens with one 16-byte descriptor per block (u32 type, u32 size, eight
// 0xaa bytes); the blocks follow, each on 16 bytes. LSCH lists the
// structures (32 bytes each, while bytes 16..24 are 0xaa: name, signature,
// flags, ..., size, field count in the high half of the last u32), then
// their fields (16 bytes: name, offset, type, subtype, aux, reference).
// Fields named 0x100 are the element types of the containers next to them.
// A pointer is a u64: the block (from 1) in its low 12 bits, the offset in
// that block from bit 20.

use std::collections::HashMap;

/// A field of a structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    pub name: u32,
    pub offset: u32,
    pub kind: u8,
    pub sub: u8,
    pub aux: u16,
    pub reference: u32,
}

/// Fields named so describe a container's elements.
pub const ELEMENT: u32 = 0x100;

/// A structure: its size and fields.
#[derive(Debug, Clone)]
pub struct Structure {
    pub size: u32,
    pub fields: Vec<Field>,
}

/// A decoded value. Names are the layout's hashes.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Int(u64),
    Float(f32),
    Struct(u32, Vec<(u32, Value)>),
    List(Vec<Value>),
    Map(Vec<(Value, Value)>),
    /// A bit set (type 0x65), its bytes, lowest bits first.
    Bytes(Vec<u8>),
    /// A string (type 0x44: pointer, u16 length, u16 capacity).
    Str(String),
    /// A vector (type 0x33): x, y, z and padding.
    Vector([f32; 4]),
    /// A matrix (type 0x36): four rows of four f32.
    Matrix([f32; 16]),
    /// A type this reader does not know, with its type byte.
    Unknown(u8),
}

impl Value {
    /// The named member of a structure.
    pub fn get(&self, name: u32) -> Option<&Value> {
        match self {
            Value::Struct(_, fields) => fields.iter().find(|f| f.0 == name).map(|f| &f.1),
            _ => None,
        }
    }
    pub fn int(&self) -> Option<u64> {
        match self {
            Value::Int(v) => Some(*v),
            _ => None,
        }
    }
    pub fn list(&self) -> &[Value] {
        match self {
            Value::List(v) => v,
            _ => &[],
        }
    }
    pub fn str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
    /// The value's 32 bits as a float: resident layouts mark floats with
    /// either type, so both integers and floats read through here.
    pub fn f32(&self) -> Option<f32> {
        match self {
            Value::Float(x) => Some(*x),
            Value::Int(v) => u32::try_from(*v).ok().map(f32::from_bits),
            _ => None,
        }
    }
    pub fn map(&self) -> &[(Value, Value)] {
        match self {
            Value::Map(v) => v,
            _ => &[],
        }
    }
    /// The structure's type name.
    pub fn type_name(&self) -> Option<u32> {
        match self {
            Value::Struct(n, _) => Some(*n),
            _ => None,
        }
    }
}

/// A PSO's blocks and layout.
pub struct Document<'a> {
    data: &'a [u8],
    /// (type, size, start) of each block.
    pub blocks: Vec<(u32, usize, usize)>,
    pub structures: HashMap<u32, Structure>,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// Bytes of a value of this type (containers count their header).
fn scalar_size(kind: u8) -> Option<usize> {
    Some(match kind {
        0x01 | 0x10 | 0x11 => 1,
        0x12 | 0x14 | 0x20 | 0x60 => 2,
        0x15 | 0x21 | 0x4a | 0x4d | 0x62 => 4,
        0x07 | 0x16 | 0x4f => 8,
        0x13 => 4,
        0x17 | 0x34 => 16,
        0x44 | 0x52 | 0x5c | 0x75 => 16,
        0x36 => 64,
        0x33 => 16,
        0x71 => 0x18,
        _ => return None,
    })
}

const DEPTH: usize = 64;

impl<'a> Document<'a> {
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        let sections = sections(data);
        let psin = sections.iter().find(|s| s.tag == "PSIN")?;
        let lsch = sections.iter().find(|s| s.tag == "LSCH")?;
        let mut blocks = Vec::new();
        let mut o = psin.offset + 8;
        while data.get(o + 8..o + 16)? == [0xaa; 8] {
            blocks.push((u32_at(data, o)?, u32_at(data, o + 4)? as usize, 0));
            o += 16;
        }
        for b in &mut blocks {
            o = o.next_multiple_of(16);
            b.2 = o;
            o += b.1;
        }
        if o > psin.offset + psin.size {
            return None;
        }
        let end = lsch.offset + lsch.size;
        let mut o = lsch.offset + 8;
        let mut heads = Vec::new();
        while o + 32 <= end && data[o + 16..o + 24] == [0xaa; 8] {
            heads.push((u32_at(data, o)?, u32_at(data, o + 24)?, u32_at(data, o + 28)? >> 16));
            o += 32;
        }
        let mut structures = HashMap::new();
        for (name, size, count) in heads {
            let mut fields = Vec::new();
            for _ in 0..count {
                if o + 16 > end {
                    return None;
                }
                fields.push(Field {
                    name: u32_at(data, o)?,
                    offset: u32_at(data, o + 4)?,
                    kind: data[o + 8],
                    sub: data[o + 9],
                    aux: u16_at(data, o + 10)?,
                    reference: u32_at(data, o + 12)?,
                });
                o += 16;
            }
            structures.insert(name, Structure { size, fields });
        }
        Some(Document { data, blocks, structures })
    }

    /// A resident PSO: the same blocks and layout inside a resource, laid
    /// out for memory. Its header holds the magic "0DRP" at 0x10, the number
    /// of structures at 0x20, pointers (virtual, from 0x5000_0000) to the
    /// structures at 0x28 and to the blocks at 0x38, and the number of
    /// blocks at 0x4c. A structure is 32 bytes (name, signature, flags,
    /// pointer to its fields at 0x10, size at 0x18, field count at 0x1e);
    /// a block 16 (type, size, pointer). Fields and in-data pointers are
    /// as above.
    pub fn resident(data: &'a [u8]) -> Option<Self> {
        Self::resident_tables(data, u32_at(data, 0x20)? as usize, None)
    }

    /// [`Self::resident`] with every structure of the layout. The u16 at
    /// 0x48 counts them all, the u32 at 0x20 only some (an animscene lists
    /// 108 and says 22); the full count is taken when the directory then
    /// ends where one of the other tables (pointers at 0x30, 0x38, 0x40)
    /// starts, or holds that many well-formed entries. Kept apart from `resident`: the readers built on it make up
    /// for missing structures themselves and pick their root by them.
    pub fn resident_all(data: &'a [u8]) -> Option<Self> {
        let (some, all) = (u32_at(data, 0x20)? as usize, u16_at(data, 0x48)? as usize);
        let directory = u64_at(data, 0x28)? & 0x0fff_ffff;
        let ends = directory + all as u64 * 32;
        let adjoins = [0x30, 0x38, 0x40].iter().any(|&o| u64_at(data, o).is_some_and(|p| p & 0x0fff_ffff == ends));
        // Or when every entry it counts is a structure whose fields lie in
        // the data (some directories are followed by something else).
        let entry = |k: usize| -> Option<bool> {
            let o = directory as usize + k * 32;
            let (fields, n) = (u64_at(data, o + 0x10)?, u16_at(data, o + 0x1e)? as usize);
            let start = (fields & 0x0fff_ffff) as usize;
            Some(u32_at(data, o)? != 0 && (n == 0 || fields >> 28 == 5 && start + n * 16 <= data.len()))
        };
        let whole = || (0..all).all(|k| entry(k) == Some(true));
        let count = if all > some && (adjoins || whole()) { all } else { some };
        Self::resident_tables(data, count, None)
    }

    /// Headerless RBM maps store their class count separately from the root ID.
    pub(crate) fn resident_map(data: &'a [u8], virtual_size: usize) -> Option<Self> {
        Self::resident_tables(data, u16_at(data, 0x48)? as usize, Some(virtual_size))
    }

    fn resident_tables(data: &'a [u8], count: usize, physical: Option<usize>) -> Option<Self> {
        let at = |p: u64| -> Option<usize> {
            let offset = (p & 0x0fff_ffff) as usize;
            match p >> 28 {
                5 => (offset < physical.unwrap_or(data.len()).min(data.len())).then_some(offset),
                6 => physical?.checked_add(offset).filter(|&o| o < data.len()),
                _ => None,
            }
        };
        if data.get(0x10..0x14)? != b"0DRP" {
            return None;
        }
        let directory = at(u64_at(data, 0x28)?)?;
        let table = at(u64_at(data, 0x38)?)?;
        let block_count = u16_at(data, 0x4c)? as usize;
        let mut blocks = Vec::with_capacity(block_count);
        for k in 0..block_count {
            let o = table + k * 16;
            let (kind, size) = (u32_at(data, o)?, u32_at(data, o + 4)? as usize);
            let start = if size == 0 && physical.is_some() { 0 } else { at(u64_at(data, o + 8)?)? };
            if start + size > data.len() {
                return None;
            }
            blocks.push((kind, size, start));
        }
        let mut structures = HashMap::new();
        for k in 0..count {
            let o = directory + k * 32;
            let (name, size, n) = (u32_at(data, o)?, u32_at(data, o + 0x18)?, u16_at(data, o + 0x1e)? as usize);
            // Structures without fields leave their pointer null.
            let f0 = if n == 0 { 0 } else { at(u64_at(data, o + 0x10)?)? };
            let mut fields = Vec::with_capacity(n);
            for i in 0..n {
                let f = f0 + i * 16;
                fields.push(Field { name: u32_at(data, f)?, offset: u32_at(data, f + 4)?, kind: *data.get(f + 8)?, sub: *data.get(f + 9)?, aux: u16_at(data, f + 10)?, reference: u32_at(data, f + 12)? });
            }
            structures.insert(name, Structure { size, fields });
        }
        Some(Document { data, blocks, structures })
    }

    /// The root: the last block holding exactly one named structure that no
    /// field refers to.
    pub fn root(&self) -> Option<Value> {
        let referred: std::collections::HashSet<u32> = self.structures.values().flat_map(|s| &s.fields).filter(|f| f.kind == 0x05).map(|f| f.reference).collect();
        let &(name, _, at) = self
            .blocks
            .iter()
            .rev()
            .find(|b| b.0 > 0xfff && !referred.contains(&b.0) && self.structures.get(&b.0).is_some_and(|s| s.size as usize == b.1))?;
        Some(self.structure(name, at, 0))
    }

    /// The root of a document whose objects reach each other through
    /// pointers (type 0x07), as animscenes do: of the blocks holding a single
    /// structure that no pointer aims at, the one with the most fields.
    /// Pointers are read from the structure blocks by their layouts and from
    /// pointer arrays (blocks of type 0x07); some small objects stay
    /// unaimed through paths this does not follow, hence the choice.
    pub fn pointer_root(&self) -> Option<Value> {
        let (name, at) = self.unaimed().into_iter().max_by_key(|(n, _)| self.structures.get(n).map(|s| (s.fields.len(), s.size)))?;
        Some(self.structure(name, at, 0))
    }

    /// The (type, start) of the blocks holding one structure that no
    /// pointer aims at.
    pub fn unaimed(&self) -> Vec<(u32, usize)> {
        let mut aimed = std::collections::HashSet::new();
        for &(kind, size, start) in &self.blocks {
            if kind == 0x07 {
                for k in 0..size / 8 {
                    if let Some(at) = u64_at(self.data, start + k * 8).and_then(|p| self.pointer(p)) {
                        aimed.insert(at);
                    }
                }
            } else if let Some(s) = self.structures.get(&kind).filter(|s| s.size > 0) {
                for k in 0..size / s.size as usize {
                    self.pointers_in(kind, start + k * s.size as usize, 0, &mut aimed);
                }
            }
        }
        self.blocks.iter().filter(|b| b.0 > 0xfff && !aimed.contains(&b.2) && self.structures.get(&b.0).is_some_and(|s| s.size as usize == b.1)).map(|b| (b.0, b.2)).collect()
    }

    /// Where the pointers of the structure `name` at `at` aim, its embedded
    /// structures and fixed arrays included.
    fn pointers_in(&self, name: u32, at: usize, depth: usize, out: &mut std::collections::HashSet<usize>) {
        let Some(s) = self.structures.get(&name) else { return };
        if depth > DEPTH {
            return;
        }
        for (i, f) in s.fields.iter().enumerate() {
            if f.name == ELEMENT {
                continue;
            }
            let here = at + f.offset as usize;
            match f.kind {
                0x07 => {
                    if let Some(p) = u64_at(self.data, here).and_then(|p| self.pointer(p)) {
                        out.insert(p);
                    }
                }
                0x05 => self.pointers_in(f.reference, here, depth + 1, out),
                // Lists and maps aim at their storage.
                0x52 | 0x5c | 0x71 | 0x75 => {
                    let slot = if f.kind == 0x52 { here } else { here + 8 };
                    if let Some(p) = u64_at(self.data, slot).and_then(|p| self.pointer(p)) {
                        out.insert(p);
                    }
                }
                0x50 => {
                    let Some(e) = s.fields.get(f.aux as usize) else { continue };
                    let size = self.size(e).max(1);
                    for k in 0..f.reference as usize {
                        match e.kind {
                            0x07 => {
                                if let Some(p) = u64_at(self.data, here + k * size).and_then(|p| self.pointer(p)) {
                                    out.insert(p);
                                }
                            }
                            0x05 => self.pointers_in(e.reference, here + k * size, depth + 1, out),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            let _ = i;
        }
    }

    /// The structure `name` read at byte `at`, for documents whose root the
    /// heuristic above does not find.
    pub fn structure_at(&self, name: u32, at: usize) -> Value {
        self.structure(name, at, 0)
    }

    /// A 16-byte string: a pointer, u16 length and u16 capacity, or for
    /// short ones the text itself, NUL-padded.
    fn string(&self, at: usize) -> Option<String> {
        let d = self.data;
        let raw = d.get(at..at + 16)?;
        let (len, cap) = (u16_at(d, at + 8)? as usize, u16_at(d, at + 10)? as usize);
        let pointed = (cap > len).then(|| self.pointer(u64_at(d, at)?)).flatten().and_then(|s| std::str::from_utf8(d.get(s..s + len)?).ok());
        if let Some(text) = pointed.filter(|t| !t.contains(' ')) {
            return Some(text.to_owned());
        }
        let end = raw.iter().position(|&b| b == 0).unwrap_or(16);
        Some(String::from_utf8_lossy(&raw[..end]).into_owned())
    }

    fn pointer(&self, p: u64) -> Option<usize> {
        let block = (p & 0xfff) as usize;
        let (_, size, start) = *self.blocks.get(block.checked_sub(1)?)?;
        let offset = (p >> 20) as usize;
        (offset <= size).then_some(start + offset)
    }

    fn size(&self, f: &Field) -> usize {
        match f.kind {
            0x65 => (f.aux as usize).div_ceil(32) * 4,
            0x05 => self.structures.get(&f.reference).map_or(16, |s| s.size as usize),
            k => scalar_size(k).unwrap_or(4),
        }
    }

    fn align(&self, f: &Field) -> usize {
        if f.kind == 0x65 {
            return 4;
        }
        self.size(f).clamp(1, 8).next_power_of_two().min(8)
    }

    /// Where a pair's value sits and how long the pair is.
    fn pair(&self, key: &Field, value: &Field) -> (usize, usize) {
        let at = self.size(key).next_multiple_of(self.align(value));
        // Pairs are padded to 8 bytes, but to 4 next to a bit set.
        let pad = if key.kind == 0x65 || value.kind == 0x65 { 4 } else { 8 };
        (at, (at + self.size(value)).next_multiple_of(pad))
    }

    fn structure(&self, name: u32, at: usize, depth: usize) -> Value {
        let Some(s) = self.structures.get(&name) else { return Value::Unknown(0x05) };
        let members = s.fields.iter().enumerate().filter(|(_, f)| f.name != ELEMENT).map(|(i, f)| (f.name, self.value(&s.fields, i, at + f.offset as usize, depth + 1))).collect();
        Value::Struct(name, members)
    }

    fn list(&self, fields: &[Field], element: usize, at: Option<usize>, count: usize, depth: usize) -> Option<Value> {
        let Some(at) = at else { return Some(Value::List(Vec::new())) };
        let size = self.size(fields.get(element)?).max(1);
        if at + size * count > self.data.len() {
            return None;
        }
        Some(Value::List((0..count).map(|k| self.value(fields, element, at + k * size, depth + 1)).collect()))
    }

    fn map(&self, fields: &[Field], reference: u32, start: Option<usize>, slots: impl Iterator<Item = usize>, depth: usize) -> Option<Value> {
        let (ki, vi) = ((reference & 0xffff) as usize, (reference >> 16) as usize);
        let (vat, _) = self.pair(fields.get(ki)?, fields.get(vi)?);
        let Some(start) = start else { return Some(Value::Map(Vec::new())) };
        Some(Value::Map(slots.map(|e| (self.value(fields, ki, start + e, depth + 1), self.value(fields, vi, start + e + vat, depth + 1))).collect()))
    }

    fn value(&self, fields: &[Field], i: usize, at: usize, depth: usize) -> Value {
        let f = fields[i];
        if depth > DEPTH {
            return Value::Unknown(f.kind);
        }
        self.read(fields, f, at, depth).unwrap_or(Value::Unknown(f.kind))
    }

    fn read(&self, fields: &[Field], f: Field, at: usize, depth: usize) -> Option<Value> {
        let d = self.data;
        Some(match f.kind {
            0x01 | 0x10 | 0x11 => Value::Int(*d.get(at)? as u64),
            0x12 | 0x14 | 0x20 | 0x60 => Value::Int(u16_at(d, at)? as u64),
            0x44 => Value::Str(self.string(at)?),
            0x33 => {
                let mut v = [0f32; 4];
                for (k, x) in v.iter_mut().enumerate() {
                    *x = f32::from_bits(u32_at(d, at + k * 4)?);
                }
                Value::Vector(v)
            }
            0x36 => {
                let mut m = [0f32; 16];
                for (k, v) in m.iter_mut().enumerate() {
                    *v = f32::from_bits(u32_at(d, at + k * 4)?);
                }
                Value::Matrix(m)
            }
            // Three rows of three, each padded to four.
            0x35 => {
                let mut m = [0f32; 16];
                for (k, v) in m[..12].iter_mut().enumerate() {
                    *v = f32::from_bits(u32_at(d, at + k * 4)?);
                }
                Value::Matrix(m)
            }
            0x21 | 0x4a | 0x4d | 0x62 => Value::Int(u32_at(d, at)? as u64),
            0x16 | 0x4f => Value::Int(u64_at(d, at)?),
            0x15 => Value::Float(f32::from_bits(u32_at(d, at)?)),
            // Bit sets, and vectors and pairs this reader keeps as bytes.
            0x13 | 0x17 | 0x34 | 0x65 => Value::Bytes(d.get(at..at + self.size(&f))?.to_vec()),
            // A pointer to a structure, whose type is its block's.
            0x07 => match u64_at(d, at)? {
                0 => Value::List(Vec::new()),
                p => {
                    let (kind, _, _) = *self.blocks.get(((p & 0xfff) as usize).checked_sub(1)?)?;
                    self.structure(kind, self.pointer(p)?, depth)
                }
            },
            0x05 => self.structure(f.reference, at, depth),
            0x5c => self.list(fields, f.aux as usize, self.pointer(u64_at(d, at + 8)?), u32_at(d, at)? as usize, depth)?,
            0x52 => self.list(fields, f.aux as usize, self.pointer(u64_at(d, at)?), u16_at(d, at + 8)? as usize, depth)?,
            0x50 => self.list(fields, f.aux as usize, Some(at), f.reference as usize, depth)?,
            0x71 => {
                let (key, value) = (fields.get((f.reference & 0xffff) as usize)?, fields.get((f.reference >> 16) as usize)?);
                let size = self.pair(key, value).1;
                let count = u16_at(d, at + 0x10)? as usize;
                let start = self.pointer(u64_at(d, at + 8)?);
                if start.is_some_and(|s| s + count * size > d.len()) {
                    return None;
                }
                self.map(fields, f.reference, start, (0..count).map(|k| k * size), depth)?
            }
            0x75 => {
                let (key, value) = (fields.get((f.reference & 0xffff) as usize)?, fields.get((f.reference >> 16) as usize)?);
                let size = self.pair(key, value).1;
                let groups = u32_at(d, at)? as usize;
                let start = self.pointer(u64_at(d, at + 8)?);
                let group = 16 + 16 * size;
                if start.is_some_and(|s| s + groups * group > d.len()) {
                    return None;
                }
                let slots: Vec<usize> = match start {
                    Some(s) => (0..groups).flat_map(|g| (0..16).map(move |k| (g, k))).filter(|&(g, k)| d[s + g * group + k] & 0x80 == 0).map(|(g, k)| g * group + 16 + k * size).collect(),
                    None => Vec::new(),
                };
                self.map(fields, f.reference, start, slots.into_iter(), depth)?
            }
            k => Value::Unknown(k),
        })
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

    #[test]
    fn reads_a_root_with_an_array_by_its_own_layout() {
        use super::{Document, Value};
        let le = |v: u32| v.to_le_bytes();
        let mut b = b"PSIN".to_vec();
        b.extend(88u32.to_be_bytes());
        // Two blocks: the array's u32s, then the root.
        for (t, n) in [(0x4au32, 8u32), (0xabcd_1234, 0x18)] {
            b.extend(le(t));
            b.extend(le(n));
            b.extend([0xaa; 8]);
        }
        b.resize(48, 0);
        b.extend(le(7));
        b.extend(le(9));
        b.resize(64, 0);
        b.extend(le(2)); // count
        b.extend(le(2)); // capacity
        b.extend(1u64.to_le_bytes()); // block 1, offset 0
        b.extend(le(5));
        b.resize(88, 0);
        b.extend(b"LSCH");
        b.extend(88u32.to_be_bytes());
        b.extend(le(0xabcd_1234));
        b.extend([0; 12]);
        b.extend([0xaa; 8]);
        b.extend(le(0x18));
        b.extend(le(3 << 16));
        for (name, offset, kind, aux) in [(0x100u32, 0u32, 0x4au8, 0u16), (0x1111_1111, 0, 0x5c, 0), (0x2222_2222, 0x10, 0x4a, 0)] {
            b.extend(le(name));
            b.extend(le(offset));
            b.extend([kind, 0]);
            b.extend(aux.to_le_bytes());
            b.extend(le(0));
        }
        let root = Document::parse(&b).unwrap().root().unwrap();
        assert_eq!(root.get(0x1111_1111), Some(&Value::List(vec![Value::Int(7), Value::Int(9)])));
        assert_eq!(root.get(0x2222_2222).and_then(Value::int), Some(5));
    }
}
