//! PE locations for the TOC cipher already supported by the reader.

use std::ops::Range;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Profile {
    pub substitutions: usize,
    pub rounds: usize,
    pub forward: Option<usize>,
    pub directory: usize,
    pub records: usize,
    pub iv: usize,
    pub bootstrap: u32,
}

impl Profile {
    pub(super) fn encode(self) -> String {
        format!(
            "chomp-toc-3 {:x} {:x} {:x} {:x} {:x} {:x} {:x}\n",
            self.substitutions, self.rounds, self.directory, self.records, self.iv, self.bootstrap,
            self.forward.unwrap_or(0)
        )
    }

    pub(super) fn decode(s: &str) -> Option<Self> {
        let mut fields = s.split_ascii_whitespace();
        if fields.next()? != "chomp-toc-3" {
            return None;
        }
        let mut next = || usize::from_str_radix(fields.next()?, 16).ok();
        let profile = Self {
            substitutions: next()?,
            rounds: next()?,
            directory: next()?,
            records: next()?,
            iv: next()?,
            bootstrap: next()?.try_into().ok()?,
            forward: match next()? { 0 => None, rva => Some(rva) },
        };
        fields.next().is_none().then_some(profile)
    }
}

pub(super) struct Image<'a> {
    bytes: &'a [u8],
    pub base: u64,
    sections: Vec<Section>,
}

struct Section {
    rva: usize,
    disk: Range<usize>,
    executable: bool,
}

impl<'a> Image<'a> {
    pub(super) fn parse(bytes: &'a [u8]) -> Option<Self> {
        if bytes.get(..2)? != b"MZ" {
            return None;
        }
        let nt = u32_at(bytes, 0x3c)? as usize;
        let header = bytes.get(nt..nt.checked_add(24)?)?;
        if &header[..4] != b"PE\0\0" || u16_at(header, 4)? != 0x8664 {
            return None;
        }
        let count = usize::from(u16_at(header, 6)?);
        let opt_len = usize::from(u16_at(header, 20)?);
        let opt_start = nt + 24;
        let opt_end = opt_start.checked_add(opt_len)?;
        let opt = bytes.get(opt_start..opt_end)?;
        if u16_at(opt, 0)? != 0x20b || count == 0 {
            return None;
        }
        let base = u64::from_le_bytes(opt.get(24..32)?.try_into().ok()?);
        let mut sections = Vec::with_capacity(count);
        for entry in bytes
            .get(opt_end..opt_end.checked_add(40 * count)?)?
            .chunks_exact(40)
        {
            let rva = u32_at(entry, 12)? as usize;
            let size = u32_at(entry, 16)? as usize;
            let start = u32_at(entry, 20)? as usize;
            let end = start.checked_add(size)?;
            bytes.get(start..end)?;
            sections.push(Section {
                rva,
                disk: start..end,
                executable: u32_at(entry, 36)? & 0x2000_0000 != 0,
            });
        }
        Some(Self {
            bytes,
            base,
            sections,
        })
    }

    pub(super) fn data(&self, rva: usize, size: usize) -> Option<&'a [u8]> {
        self.sections
            .iter()
            .filter(|s| !s.executable)
            .find_map(|section| {
                let offset = rva.checked_sub(section.rva)?;
                let end = offset.checked_add(size)?;
                self.bytes[section.disk.clone()].get(offset..end)
            })
    }

    /// A table bank has sixteen byte permutations followed by the round tables.
    /// Some executables contain several banks with this layout.
    pub(super) fn table_banks(&self) -> Vec<usize> {
        const SUBSTITUTIONS: usize = 16 * 256;
        const BANK: usize = SUBSTITUTIONS + 16 * 1024;
        let mut banks = Vec::new();
        for section in self.sections.iter().filter(|s| !s.executable) {
            let bytes = &self.bytes[section.disk.clone()];
            let mut offset = section.rva.next_multiple_of(16) - section.rva;
            while let Some(bank) = bytes.get(offset..offset + BANK) {
                if bank[..SUBSTITUTIONS].chunks_exact(256).all(is_permutation) {
                    banks.push(section.rva + offset);
                    offset += SUBSTITUTIONS;
                } else {
                    offset += 16;
                }
            }
        }
        banks
    }

    /// Recognizes the instruction shapes used by this cipher implementation.
    /// Displacements and parameters come from the candidate PE.
    pub(super) fn profiles(&self) -> Vec<Profile> {
        let mut tables = Vec::new();
        let mut directories = Vec::new();
        let mut seeds = Vec::new();
        for s in self.sections.iter().filter(|s| s.executable) {
            let code = &self.bytes[s.disk.clone()];
            for (offset, x) in code.windows(28).enumerate() {
                let rva = s.rva + offset;
                if x[..6] == [0x0f, 0xb6, 0x01, 0x48, 0x8d, 0x3d]
                    && x[10..24]
                        == [
                            0x4c, 0x8b, 0xf2, 0x4d, 0x8d, 0x60, 0x14, 0x49, 0x8b, 0xf0, 0x0f, 0xb6,
                            0x9c, 0x38,
                        ]
                    && let Some(substitutions) =
                        relative(rva + 10, x, 6).and_then(|base| indexed(base, x, 24))
                    && let Some(rounds) = round_tables(code, offset, s.rva)
                    && self.data(substitutions, 4096).is_some()
                    && self.data(rounds, 16 * 1024).is_some()
                {
                    push_unique(&mut tables, (substitutions, rounds));
                }

                if x[..3] == [0x48, 0x8d, 0x05]
                    && x[7..13] == [0x48, 0x89, 0x01, 0xc7, 0x41, 0x08]
                    && x[17] == 0xc3
                    && let Some(directory) = relative(rva + 7, x, 3)
                    && let Some(records) = u32_at(x, 13).map(|n| n as usize)
                    && (2..=256).contains(&records)
                    && self.data(directory, records * 24).is_some_and(|d| {
                        d.chunks_exact(24)
                            .filter(|e| {
                                e[..4] == [0, 0, 0, 2]
                                    && e[16..24] == [0xf4, 0x10, 0, 0, 0, 0, 0, 0]
                            })
                            .take(2)
                            .count()
                            == 2
                    })
                {
                    push_unique(&mut directories, (directory, records));
                }

                if x[..3] == [0x4c, 0x8d, 0x0d]
                    && x[7] == 0xba
                    && x[12..21] == [0x66, 0x41, 0xb8, 0x10, 0, 0x48, 0x89, 0xcf, 0xe8]
                    && let (Some(iv), Some(bootstrap)) = (relative(rva + 7, x, 3), u32_at(x, 8))
                    && self.data(iv, 16).is_some()
                {
                    push_unique(&mut seeds, (iv, bootstrap));
                }
            }
        }
        let mut profiles = Vec::new();
        // A large or ambiguous match set is not useful for automatic discovery.
        if tables
            .len()
            .saturating_mul(directories.len())
            .saturating_mul(seeds.len())
            > 64
        {
            return profiles;
        }
        for (substitutions, rounds) in tables {
            for &(directory, records) in &directories {
                for &(iv, bootstrap) in &seeds {
                    profiles.push(Profile {
                        substitutions,
                        rounds,
                        forward: None,
                        directory,
                        records,
                        iv,
                        bootstrap,
                    });
                }
            }
        }
        profiles
    }
}

fn is_permutation(bytes: &[u8]) -> bool {
    let mut seen = [0u64; 4];
    for &byte in bytes {
        let bit = 1u64 << (byte % 64);
        let word = &mut seen[usize::from(byte / 64)];
        if *word & bit != 0 {
            return false;
        }
        *word |= bit;
    }
    true
}

fn round_tables(code: &[u8], offset: usize, section_rva: usize) -> Option<usize> {
    let tail = code.get(offset + 28..(offset + 512).min(code.len()))?;
    tail.windows(54).enumerate().find_map(|(at, x)| {
        if x[..3] != [0x4c, 0x8d, 0x3d]
            || x[7..14] != [0x48, 0xc1, 0xe8, 0x08, 0x0f, 0xb6, 0xd0]
            || x[30..34] != [0x41, 0x8b, 0xac, 0x97]
            || x[38..42] != [0x41, 0x33, 0xac, 0x8f]
            || x[46..50] != [0x41, 0x33, 0xac, 0x87]
        {
            return None;
        }
        let base = relative(section_rva + offset + 28 + at + 7, x, 3)?;
        let rounds = indexed(base, x, 50)?;
        (Some(rounds.checked_add(10 * 1024)?) == indexed(base, x, 34)
            && Some(rounds.checked_add(13 * 1024)?) == indexed(base, x, 42))
        .then_some(rounds)
    })
}

fn indexed(base: usize, bytes: &[u8], at: usize) -> Option<usize> {
    let disp = i32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?);
    base.checked_add_signed(disp as isize)
}

fn relative(next: usize, bytes: &[u8], at: usize) -> Option<usize> {
    indexed(next, bytes, at)
}

fn push_unique<T: Eq>(list: &mut Vec<T>, value: T) {
    if !list.contains(&value) {
        list.push(value);
    }
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}
