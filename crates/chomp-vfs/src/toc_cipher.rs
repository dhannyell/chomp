//! Offline TOC reader for the supported RPF9 cipher. The lookup tables
//! and schedules are read from the user's local executable at index time.

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sha2::{Digest, Sha256};

use crate::EntryEncoding;
use crate::rpf9::{self, HEADER, Header, Row};
use crate::toc_profile::{Image, Profile};
use crate::{Install, TocProfile, read_exact_at, read_toc};

const KEY_RECORD_SIZE: usize = 24;
const SCHEDULE_SIZE: usize = 0x10f0;
const BLOCK: usize = 16;

struct Schedule {
    words: [u32; 56],
    final_substitutions: Box<[u8; 4096]>,
}

struct Tables {
    substitutions: Box<[u8; 4096]>,
    rounds: Vec<[u32; 256]>,
}

impl Tables {
    fn load(image: &Image<'_>, substitutions: usize, rounds: usize) -> Option<Self> {
        Some(Self {
            substitutions: Box::new(image.data(substitutions, 4096)?.try_into().ok()?),
            rounds: image.data(rounds, 16 * 1024)?.chunks_exact(1024)
                .map(|table| std::array::from_fn(|i| u32_at(table, 4 * i)))
                .collect(),
        })
    }

    fn initial_words(&self, input: [u8; BLOCK], schedule: &Schedule) -> [u32; 4] {
        std::array::from_fn(|column| {
            u32::from_be_bytes(std::array::from_fn(|row| {
                let i = 4 * column + row;
                self.substitutions[256 * i + input[i] as usize]
            })) ^ schedule.words[column]
        })
    }
}

pub(crate) struct PayloadCipher {
    tables: Tables,
    schedules: Arc<HashMap<u32, Schedule>>,
}

impl PayloadCipher {
    pub(crate) fn apply(
        &self, key: u32, iv: [u8; BLOCK], [head, encrypted, skip, tail]: [u64; 4],
        data: &mut [u8], payload_len: usize,
    ) -> Option<()> {
        let schedule = self.schedules.get(&key)?;
        let iv = u128::from_be_bytes(iv);
        let prefix = data.len() as u64;
        let mut span = |start: u64, end: u64| {
            let mut at = start;
            let end = end.min(data.len() as u64);
            while at < end {
                let block = at / BLOCK as u64;
                let keystream = self.block(iv.wrapping_add(block.into()).to_be_bytes(), schedule);
                let block_start = block * BLOCK as u64;
                let stop = end.min(block_start + BLOCK as u64);
                for i in at..stop {
                    data[i as usize] ^= keystream[(i - block_start) as usize];
                }
                at = stop;
            }
        };
        let len = payload_len as u64;
        let head = head.min(len);
        let tail_start = len.saturating_sub(tail).max(head);
        span(0, head);
        let mut at = head;
        while encrypted > 0 && at < tail_start.min(prefix) {
            let end = at.saturating_add(encrypted);
            span(at, end.min(tail_start));
            at = end.saturating_add(skip);
        }
        span(tail_start, len);
        Some(())
    }

    fn block(&self, input: [u8; BLOCK], schedule: &Schedule) -> [u8; BLOCK] {
        let mut words = self.tables.initial_words(input, schedule);
        let byte = |word: u32, row: usize| ((word >> (24 - 8 * row)) & 255) as usize;
        for keys in schedule.words[4..].chunks_exact(4) {
            words = std::array::from_fn(|column| {
                let mut word = keys[column];
                for row in 0..4 {
                    let table = &self.tables.rounds[(4 * column + 5 * row) % 16];
                    word ^= table[byte(words[(column + row) % 4], row)];
                }
                word
            });
        }
        std::array::from_fn(|i| {
            let (column, row) = (i / 4, i % 4);
            schedule.final_substitutions[256 * i + byte(words[(column + row) % 4], row)]
        })
    }
}

pub(crate) struct Cipher {
    tables: Tables,
    schedules: HashMap<u32, Schedule>,
    pub(crate) payload: Option<Arc<PayloadCipher>>,
    iv: [u8; BLOCK],
    bootstrap: u32,
}

impl Cipher {
    pub(crate) fn load(install: &Install) -> (Option<Self>, TocProfile) {
        let mut status = TocProfile::MissingExecutable;
        let mut toc_only = None;
        let mut folders = std::collections::VecDeque::from([install.root.clone()]);
        while let Some(folder) = folders.pop_front() {
            let Ok(entries) = std::fs::read_dir(folder) else { continue };
            let mut entries: Vec<_> = entries.flatten().collect();
            entries.sort_unstable_by_key(|entry| entry.file_name());
            for entry in entries {
                let Ok(kind) = entry.file_type() else { continue };
                let path = entry.path();
                if kind.is_dir() {
                    folders.push_back(path);
                } else if kind.is_file() && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe")) {
                    match Self::load_from(&path, install) {
                        Ok((cipher, source)) if cipher.payload.is_some() => return (Some(cipher), source),
                        Ok(found) => {
                            toc_only.get_or_insert(found);
                        }
                        Err(TocProfile::SamplesRejected) => status = TocProfile::SamplesRejected,
                        Err(other) if status == TocProfile::MissingExecutable => status = other,
                        Err(_) => {}
                    }
                }
            }
        }
        toc_only.map_or((None, status), |(cipher, source)| (Some(cipher), source))
    }

    fn load_from(executable: &Path, install: &Install) -> Result<(Self, TocProfile), TocProfile> {
        let bytes = std::fs::read(executable).map_err(|_| TocProfile::Unrecognized)?;
        let image = Image::parse(&bytes).ok_or(TocProfile::Unrecognized)?;
        let hash = Sha256::digest(&bytes);
        let path = cache_path(&hash);
        if let Some(path) = &path
            && let Ok(data) = std::fs::read_to_string(path)
            && let Some(mut profile) = Profile::decode(&data)
            && let Some((mut cipher, schedules)) = Self::from_profile(&image, profile)
            && cipher.validates(install)
        {
            if cipher.payload.is_none()
                && let Some((rva, payload)) = cipher.discover_payload(&image, install, schedules)
            {
                profile.forward = Some(rva);
                cipher.payload = Some(payload);
                save_profile(Some(path), profile);
            }
            return Ok((cipher, TocProfile::Cached));
        }

        let mut outcome = TocProfile::Unrecognized;
        for mut profile in image.profiles() {
            let Some((mut cipher, schedules)) = Self::from_profile(&image, profile) else {
                continue;
            };
            outcome = TocProfile::SamplesRejected;
            if cipher.validates(install) {
                if let Some((rva, payload)) = cipher.discover_payload(&image, install, schedules) {
                    profile.forward = Some(rva);
                    cipher.payload = Some(payload);
                }
                save_profile(path.as_deref(), profile);
                return Ok((cipher, TocProfile::Discovered));
            }
        }
        Err(outcome)
    }

    fn from_profile(image: &Image<'_>, profile: Profile) -> Option<(Self, Arc<HashMap<u32, Schedule>>)> {
        if !(2..=256).contains(&profile.records) {
            return None;
        }
        let tables = Tables::load(image, profile.substitutions, profile.rounds)?;

        let mut schedules = HashMap::new();
        let mut forward_schedules = HashMap::new();
        for entry in image
            .data(profile.directory, profile.records * KEY_RECORD_SIZE)?
            .chunks_exact(KEY_RECORD_SIZE)
        {
            if u32_at(entry, 0) != 0x0200_0000 || u64_at(entry, 16) != 0x10f4 {
                continue;
            }
            let rva = usize::try_from(u64_at(entry, 8).checked_sub(image.base)?).ok()?;
            let context = image.data(rva, SCHEDULE_SIZE + 4)?;
            let target = match u32_at(context, 0) {
                0x4e3b_9b8e => &mut schedules,
                0x2718_ce5d => &mut forward_schedules,
                _ => continue,
            };
            let context = &context[4..];
            let schedule = Schedule {
                words: std::array::from_fn(|i| u32_at(context, 4 * i)),
                final_substitutions: Box::new(context[0xf0..].try_into().ok()?),
            };
            target.insert(u32_at(entry, 4), schedule);
        }
        if !schedules.contains_key(&profile.bootstrap) {
            return None;
        }
        let iv = image.data(profile.iv, BLOCK)?.try_into().ok()?;
        let forward_schedules = Arc::new(forward_schedules);
        let payload = profile.forward
            .and_then(|rva| Tables::load(image, rva, rva.checked_add(4096)?))
            .map(|tables| Arc::new(PayloadCipher { tables, schedules: forward_schedules.clone() }));
        Some((Self {
            tables,
            schedules,
            payload,
            iv,
            bootstrap: profile.bootstrap,
        }, forward_schedules))
    }

    fn discover_payload(
        &self, image: &Image<'_>, install: &Install, schedules: Arc<HashMap<u32, Schedule>>,
    ) -> Option<(usize, Arc<PayloadCipher>)> {
        if schedules.is_empty() {
            return None;
        }
        let banks: Vec<_> = image.table_banks().into_iter().filter_map(|rva| {
            let tables = Tables::load(image, rva, rva.checked_add(4096)?)?;
            Some((rva, Arc::new(PayloadCipher { tables, schedules: schedules.clone() })))
        }).collect();
        if banks.is_empty() {
            return None;
        }
        install.archives.iter().find_map(|path| {
            let file = File::open(install.root.join(path)).ok()?;
            self.verify_payload_bank(&file, 0, file.metadata().ok()?.len(), crate::MAX_DEPTH, &banks)
        })
    }

    fn verify_payload_bank(
        &self, file: &File, base: u64, len: u64, depth: u32, banks: &[(usize, Arc<PayloadCipher>)],
    ) -> Option<(usize, Arc<PayloadCipher>)> {
        let mut h = [0; HEADER];
        if len < HEADER as u64 || !read_exact_at(file, &mut h, base) || !rpf9::is_rpf9(&h) {
            return None;
        }
        let unsigned = rpf9::is_unsigned(&h);
        let n = if unsigned { rpf9::index_size(&h) } else { Self::encrypted_len(&h)? };
        let mut toc = read_toc(file, base, len, n)?;
        if !unsigned {
            self.decrypt(&mut toc, &h)?;
        }
        let rows = rpf9::parse(&toc).ok()?;
        let entries = rows.iter().filter(|row| {
            row.has_location && row.offset >= rpf9::index_size(&h) as u64
                && row.offset.checked_add(row.stored).is_some_and(|end| end <= len)
        });
        for row in entries.clone().filter(|r| r.file_cipher.is_some() && r.chunk_table.is_some()) {
            for (rva, cipher) in banks {
                if EntryEncoding::validates_cipher(row, &toc, file, base + row.offset, cipher) {
                    return Some((*rva, cipher.clone()));
                }
            }
        }
        if depth == 0 {
            return None;
        }
        entries.filter(|r| r.file_cipher.is_none() && r.chunk_table.is_none() && !r.raw_deflate)
            .find_map(|r| self.verify_payload_bank(file, base + r.offset, r.stored, depth - 1, banks))
    }

    fn validates(&self, install: &Install) -> bool {
        let mut roots = Vec::new();
        let mut nested = false;
        for path in &install.archives {
            let Ok(file) = File::open(install.root.join(path)) else {
                continue;
            };
            let Ok(metadata) = file.metadata() else {
                continue;
            };
            let Some((salt, rows)) = self.sample(&file, 0, metadata.len()) else {
                continue;
            };
            if !roots.contains(&salt) {
                roots.push(salt);
            }
            if !nested {
                nested = rows
                    .iter()
                    .filter(|row| row.has_location && row.stored >= HEADER as u64)
                    .take(256)
                    .any(|row| {
                        self.sample(&file, row.offset, row.stored)
                            .is_some_and(|(child, _)| child != salt)
                    });
            }
            if roots.len() >= 2 && nested {
                return true;
            }
        }
        false
    }

    fn sample(&self, file: &File, base: u64, bytes: u64) -> Option<(u64, Vec<Row>)> {
        let mut h = [0u8; HEADER];
        if bytes < HEADER as u64 || !read_exact_at(file, &mut h, base) || !rpf9::is_rpf9(&h) {
            return None;
        }
        let n = Self::encrypted_len(&h)?;
        if n > 4 * 1024 * 1024 || rpf9::index_size(&h) as u64 > bytes {
            return None;
        }
        let mut toc = read_toc(file, base, bytes, n)?;
        self.decrypt(&mut toc, &h)?;
        // The first descriptor pair also tests the initial IV: other checks
        // can succeed even if only the first CBC block was decoded incorrectly.
        if toc[HEADER..HEADER + BLOCK] != [1, 0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0, 24, 0, 0, 0] {
            return None;
        }
        let rows = rpf9::parse(&toc).ok()?;
        let mut payloads = rows.iter().filter(|row| row.has_location && row.stored > 0);
        if !payloads.clone().any(|row| row.hash.is_some())
            || !payloads.all(|row| {
                row.offset >= rpf9::index_size(&h) as u64
                    && row
                        .offset
                        .checked_add(row.stored)
                        .is_some_and(|end| end <= bytes)
            })
        {
            return None;
        }
        Some((rpf9::salt(&h), rows))
    }
    fn layout(h: &Header) -> Option<(usize, usize, usize)> {
        if h[46] != 9 {
            return None;
        }
        let parameters = rpf9::parameters_offset(h);
        let directory = rpf9::signed_directory(h)?;
        let body_start = directory.checked_sub(u32_at(h, 48) as usize)?;
        let limit = rpf9::index_limit(h);
        if parameters.checked_add(22)? > body_start
            || body_start > directory
            || directory > limit
            || limit > rpf9::index_size(h)
            || !body_start.is_multiple_of(BLOCK)
            || !limit.is_multiple_of(BLOCK)
        {
            return None;
        }
        Some((parameters, body_start, limit))
    }

    pub(crate) fn encrypted_len(h: &Header) -> Option<usize> {
        Self::layout(h).map(|(_, _, limit)| limit)
    }

    /// Decrypts the prefix containing the TOC parameters and then the index
    /// directory and columns. Bytes after the declared index limit are unused here.
    pub(crate) fn decrypt(&self, data: &mut [u8], header: &Header) -> Option<()> {
        let (parameters, body_start, limit) = Self::layout(header)?;
        if data.len() != limit {
            return None;
        }
        let (prefix, directory) = data[HEADER..].split_at_mut(body_start - HEADER);
        self.cbc(prefix, self.schedules.get(&self.bootstrap)?, self.iv);
        let parameters = &prefix[parameters - HEADER..];
        if parameters[4..6] != [16, 0] {
            return None;
        }
        let body_key = self.schedules.get(&u32_at(parameters, 0))?;
        let body_iv = parameters[6..22].try_into().ok()?;
        self.cbc(directory, body_key, body_iv);
        Some(())
    }
    fn cbc(&self, data: &mut [u8], schedule: &Schedule, mut iv: [u8; BLOCK]) {
        for chunk in data.chunks_exact_mut(BLOCK) {
            let ciphertext: [u8; BLOCK] = chunk.try_into().unwrap();
            let decoded = self.block(ciphertext, schedule);
            for (out, (byte, previous)) in chunk.iter_mut().zip(decoded.into_iter().zip(iv)) {
                *out = byte ^ previous;
            }
            iv = ciphertext;
        }
    }

    fn block(&self, input: [u8; BLOCK], schedule: &Schedule) -> [u8; BLOCK] {
        let byte = |word: u32, shift: u32| ((word >> (8 * shift)) & 255) as usize;
        let [mut a, mut b, mut c, mut d] = self.tables.initial_words(input, schedule);
        let t = &self.tables.rounds;
        for k in schedule.words[4..].chunks_exact(4) {
            [a, b, c, d] = [
                t[10][byte(c, 1)] ^ t[13][byte(d, 2)] ^ t[0][byte(a, 3)] ^ t[7][byte(b, 0)] ^ k[0],
                t[1][byte(a, 2)] ^ t[14][byte(d, 1)] ^ t[4][byte(b, 3)] ^ t[11][byte(c, 0)] ^ k[1],
                t[5][byte(b, 2)] ^ t[2][byte(a, 1)] ^ t[8][byte(c, 3)] ^ t[15][byte(d, 0)] ^ k[2],
                t[9][byte(c, 2)] ^ t[6][byte(b, 1)] ^ t[12][byte(d, 3)] ^ t[3][byte(a, 0)] ^ k[3],
            ];
        }
        let selected = [
            byte(a, 3),
            byte(d, 2),
            byte(c, 1),
            byte(b, 0),
            byte(b, 3),
            byte(a, 2),
            byte(d, 1),
            byte(c, 0),
            byte(c, 3),
            byte(b, 2),
            byte(a, 1),
            byte(d, 0),
            byte(d, 3),
            byte(c, 2),
            byte(b, 1),
            byte(a, 0),
        ];
        std::array::from_fn(|i| schedule.final_substitutions[256 * i + selected[i]])
    }
}

fn save_profile(path: Option<&Path>, profile: Profile) {
    if let Some(path) = path.filter(|p| p.parent().is_some_and(|p| std::fs::create_dir_all(p).is_ok())) {
        let _ = std::fs::write(path, profile.encode());
    }
}

fn cache_path(hash: &[u8]) -> Option<PathBuf> {
    use std::fmt::Write as _;
    let root = if let Some(custom) = std::env::var_os("CHOMP_CIPHER_CACHE") {
        if custom.is_empty() {
            return None;
        }
        PathBuf::from(custom)
    } else {
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
            .join("chomp")
            .join("cipher-profiles")
    };
    let mut file = String::with_capacity(68);
    for byte in hash {
        write!(file, "{byte:02x}").ok()?;
    }
    file.push_str(".txt");
    Some(root.join(file))
}
fn u32_at(b: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(b[offset..offset + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(b[offset..offset + 8].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a local game installation"]
    fn decrypts_local_archive_samples() {
        let root = std::env::var_os("CHOMP_GAME_ROOT").expect("CHOMP_GAME_ROOT");
        let install = crate::open_install(root).unwrap();
        let (cipher, _) = Cipher::load(&install);
        assert!(cipher.expect("supported executable").validates(&install));
    }

    #[test]
    #[ignore = "requires local executable, archives and an empty cipher cache"]
    fn discovers_local_executable_without_profile() {
        let root = std::env::var_os("CHOMP_GAME_ROOT").expect("CHOMP_GAME_ROOT");
        let executable = std::env::var_os("CHOMP_TEST_EXECUTABLE").expect("CHOMP_TEST_EXECUTABLE");
        let install = crate::open_install(root).unwrap();
        let (cipher, source) = Cipher::load_from(Path::new(&executable), &install).ok().expect("discovery must validate");
        assert_eq!(source, TocProfile::Discovered);
        assert!(cipher.validates(&install));
        let (_, source) = Cipher::load_from(Path::new(&executable), &install).ok().expect("cached profile must validate");
        assert_eq!(source, TocProfile::Cached);
        if let Some(invalid) = std::env::var_os("CHOMP_TEST_INVALID_EXECUTABLE") {
            assert!(Cipher::load_from(Path::new(&invalid), &install).is_err());
        }
    }

    #[test]
    #[ignore = "requires the local Xbox 1.0.2.1 executable and archives"]
    fn discovers_relocated_payload_tables() {
        let root = std::env::var_os("CHOMP_GAME_ROOT").unwrap();
        let executable = std::env::var_os("CHOMP_TEST_EXECUTABLE").unwrap();
        let install = crate::open_install(root).unwrap();
        let mut bytes = std::fs::read(executable).unwrap();
        let image = Image::parse(&bytes).unwrap();
        let (cipher, schedules) = image.profiles().into_iter()
            .filter_map(|p| Cipher::from_profile(&image, p))
            .find(|(cipher, _)| cipher.validates(&install)).unwrap();
        let (original, _) = cipher.discover_payload(&image, &install, schedules.clone()).unwrap();
        const BANK_SIZE: usize = 4096 + 16 * 1024;
        let table = image.data(original, BANK_SIZE).unwrap();
        let original_at = table.as_ptr() as usize - bytes.as_ptr() as usize;
        let table = table.to_vec();

        // Place the bank past the original image data in a new read-only PE section.
        let nt = u32_at(&bytes, 0x3c) as usize;
        let count = u16::from_le_bytes(bytes[nt + 6..nt + 8].try_into().unwrap());
        let opt = u16::from_le_bytes(bytes[nt + 20..nt + 22].try_into().unwrap()) as usize;
        let section = nt + 24 + opt + usize::from(count) * 40;
        let end = bytes.len();
        let relocated = u32_at(&bytes, nt + 24 + 56);
        bytes[nt + 6..nt + 8].copy_from_slice(&(count + 1).to_le_bytes());
        bytes[original_at..original_at + BANK_SIZE].fill(0);
        bytes[section..section + 40].fill(0);
        bytes[section + 12..section + 16].copy_from_slice(&relocated.to_le_bytes());
        bytes[section + 16..section + 20].copy_from_slice(&(BANK_SIZE as u32).to_le_bytes());
        bytes[section + 20..section + 24].copy_from_slice(&(end as u32).to_le_bytes());
        bytes.extend_from_slice(&table);

        let image = Image::parse(&bytes).unwrap();
        assert_ne!(original, relocated as usize);
        let (detected, _) = cipher.discover_payload(&image, &install, schedules).unwrap();
        assert_eq!(detected, relocated as usize);
    }

    #[test]
    fn locates_parameters_and_body_in_signed_layouts() {
        for (count, prefix_len, body_span, limit, expected) in [
            (4u16, 0x150u32, 0x10u32, 0x340u32, (0x60, 0x1a0, 0x340)),
            (5, 0x48d0, 0x4790, 0x43f20, (0x70, 0x1b0, 0x43f20)),
            (6, 0x6640, 0x2f0, 0x5b230, (0x70, 0x63c0, 0x5b230)),
        ] {
            let mut h = [0; HEADER];
            h[4..8].copy_from_slice(&limit.to_le_bytes());
            h[8..12].copy_from_slice(&limit.to_le_bytes());
            h[26..28].copy_from_slice(&count.to_le_bytes());
            h[28..32].copy_from_slice(&prefix_len.to_le_bytes());
            h[45] = 1;
            h[46] = 9;
            h[48..52].copy_from_slice(&body_span.to_le_bytes());
            assert_eq!(Cipher::layout(&h), Some(expected));

            h[48..52].copy_from_slice(&u32::MAX.to_le_bytes());
            assert!(Cipher::layout(&h).is_none());
        }
    }
}
