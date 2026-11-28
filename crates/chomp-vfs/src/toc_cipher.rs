//! Offline TOC reader for the supported RPF9 cipher. The lookup tables
//! and schedules are read from the user's local executable at index time.

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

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

pub(crate) struct Cipher {
    substitutions: Box<[u8; 4096]>,
    tables: Vec<[u32; 256]>,
    schedules: HashMap<u32, Schedule>,
    iv: [u8; BLOCK],
    bootstrap: u32,
}

impl Cipher {
    pub(crate) fn load(install: &Install) -> (Option<Self>, TocProfile) {
        let mut paths = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&install.root) {
            paths.extend(entries.flatten().map(|entry| entry.path()).filter(|path| {
                path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            }));
        }
        paths.sort_unstable();
        let mut status = TocProfile::MissingExecutable;
        for executable in paths.into_iter().filter(|path| path.is_file()) {
            match Self::load_from(&executable, install) {
                Ok((cipher, source)) => return (Some(cipher), source),
                Err(TocProfile::SamplesRejected) => status = TocProfile::SamplesRejected,
                Err(other) if status == TocProfile::MissingExecutable => status = other,
                Err(_) => {}
            }
        }
        (None, status)
    }

    fn load_from(executable: &Path, install: &Install) -> Result<(Self, TocProfile), TocProfile> {
        let bytes = std::fs::read(executable).map_err(|_| TocProfile::Unrecognized)?;
        let image = Image::parse(&bytes).ok_or(TocProfile::Unrecognized)?;
        let hash = Sha256::digest(&bytes);
        let path = cache_path(&hash);
        if let Some(path) = &path
            && let Ok(data) = std::fs::read_to_string(path)
            && let Some(profile) = Profile::decode(&data)
            && let Some(cipher) = Self::from_profile(&image, profile)
            && cipher.validates(install)
        {
            return Ok((cipher, TocProfile::Cached));
        }

        let mut outcome = TocProfile::Unrecognized;
        for profile in image.profiles() {
            let Some(cipher) = Self::from_profile(&image, profile) else {
                continue;
            };
            outcome = TocProfile::SamplesRejected;
            if cipher.validates(install) {
                if let Some(path) = path.as_ref().filter(|p| {
                    p.parent()
                        .is_some_and(|p| std::fs::create_dir_all(p).is_ok())
                }) {
                    let _ = std::fs::write(path, profile.encode());
                }
                return Ok((cipher, TocProfile::Discovered));
            }
        }
        Err(outcome)
    }

    fn from_profile(image: &Image<'_>, profile: Profile) -> Option<Self> {
        if !(2..=256).contains(&profile.records) {
            return None;
        }
        let substitutions = image.data(profile.substitutions, 4096)?.try_into().ok()?;
        let mut tables = Vec::with_capacity(16);
        for table in image.data(profile.rounds, 16 * 1024)?.chunks_exact(1024) {
            tables.push(std::array::from_fn(|i| u32_at(table, 4 * i)));
        }

        let mut schedules = HashMap::new();
        for entry in image
            .data(profile.directory, profile.records * KEY_RECORD_SIZE)?
            .chunks_exact(KEY_RECORD_SIZE)
        {
            if u32_at(entry, 0) != 0x0200_0000 || u64_at(entry, 16) != 0x10f4 {
                continue;
            }
            let rva = usize::try_from(u64_at(entry, 8).checked_sub(image.base)?).ok()?;
            let context = image.data(rva.checked_add(4)?, SCHEDULE_SIZE)?;
            let schedule = Schedule {
                words: std::array::from_fn(|i| u32_at(context, 4 * i)),
                final_substitutions: Box::new(context[0xf0..].try_into().ok()?),
            };
            schedules.insert(u32_at(entry, 4), schedule);
        }
        if !schedules.contains_key(&profile.bootstrap) {
            return None;
        }
        let iv = image.data(profile.iv, BLOCK)?.try_into().ok()?;
        Some(Self {
            substitutions: Box::new(substitutions),
            tables,
            schedules,
            iv,
            bootstrap: profile.bootstrap,
        })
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
        let word = |i: usize| {
            u32::from_be_bytes(std::array::from_fn(|j| {
                let byte = 4 * i + j;
                self.substitutions[256 * byte + input[byte] as usize]
            })) ^ schedule.words[i]
        };
        let byte = |word: u32, shift: u32| ((word >> (8 * shift)) & 255) as usize;
        let [mut a, mut b, mut c, mut d] = [word(0), word(1), word(2), word(3)];
        let t = &self.tables;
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
