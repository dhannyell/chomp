//! Reuses payload format detection while the archive and its TOCs are unchanged.

use std::collections::hash_map::DefaultHasher;
use std::fs::{self, File, Metadata};
use std::hash::{Hash, Hasher};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::{Captures, Kind, sniff};

const VERSION: u64 = 1;
const RECORD: usize = 18;
const CACHE_LIMIT: u64 = 128 << 20;

fn stamp(metadata: &Metadata) -> Option<(u64, std::time::SystemTime)> {
    Some((metadata.len(), metadata.modified().ok()?))
}

pub(super) fn capture_stamp(captures: &Captures) -> Option<u64> {
    let mut entries: Vec<_> = captures.by_header.iter().collect();
    entries.sort_unstable_by_key(|(header, _)| *header);
    let mut hash = DefaultHasher::new();
    for (header, path) in entries {
        header.hash(&mut hash);
        path.hash(&mut hash);
        stamp(&fs::metadata(path).ok()?)?.hash(&mut hash);
    }
    Some(hash.finish())
}

#[derive(Default)]
enum Contents {
    Read {
        bytes: Vec<u8>,
        cursor: usize,
    },
    Write(BufWriter<tempfile::NamedTempFile>),
    #[default]
    Off,
}

#[derive(Default)]
pub(super) struct Cache {
    path: PathBuf,
    contents: Contents,
}

impl Cache {
    pub(super) fn open(path: &Path, metadata: &Metadata, captures: Option<u64>) -> Self {
        let Some((base, captures, file_stamp)) = std::env::var_os("LOCALAPPDATA")
            .zip(captures)
            .zip(stamp(metadata))
            .map(|((base, captures), file_stamp)| (base, captures, file_stamp))
        else {
            return Self::default();
        };
        let mut name = DefaultHasher::new();
        path.hash(&mut name);
        let path = PathBuf::from(base)
            .join("chomp")
            .join("formats")
            .join(format!("{:016x}.bin", name.finish()));
        let mut fingerprint = DefaultHasher::new();
        (VERSION, captures, file_stamp).hash(&mut fingerprint);
        let key = fingerprint.finish().to_le_bytes();
        let contents = fs::metadata(&path)
            .ok()
            .filter(|m| m.len() <= CACHE_LIMIT)
            .and_then(|_| fs::read(&path).ok())
            .filter(|bytes| bytes.starts_with(&key))
            .map(|bytes| Contents::Read {
                bytes,
                cursor: key.len(),
            })
            .unwrap_or_else(|| writer(&path, &key));
        Self { path, contents }
    }

    pub(super) fn classify(&mut self, file: &File, offset: u64, size: u64) -> (Kind, String, bool) {
        if let Contents::Read { bytes, cursor } = &mut self.contents {
            if let Some((kind, format, end)) = record(bytes, *cursor, offset, size) {
                *cursor = end;
                return (kind, format.to_owned(), kind == Kind::Archive);
            }
            self.contents = writer(&self.path, &bytes[..*cursor]);
        }

        let (kind, format, nested) = sniff(file, offset, size);
        if let Contents::Write(writer) = &mut self.contents {
            let saved = u8::try_from(format.len()).ok().is_some_and(|len| {
                let mut header = [0; RECORD];
                header[..8].copy_from_slice(&offset.to_le_bytes());
                header[8..16].copy_from_slice(&size.to_le_bytes());
                header[16] = kind as u8;
                header[17] = len;
                writer
                    .write_all(&header)
                    .and_then(|()| writer.write_all(format.as_bytes()))
                    .is_ok()
            });
            if !saved || (size >= 4 && format == "empty") {
                self.contents = Contents::Off;
            }
        }
        (kind, format, nested)
    }

    pub(super) fn finish(self) {
        if let Contents::Write(writer) = self.contents
            && let Ok(file) = writer.into_inner()
        {
            let _ = file.persist(self.path);
        }
    }
}

fn writer(path: &Path, prefix: &[u8]) -> Contents {
    let Some(dir) = path.parent() else {
        return Contents::Off;
    };
    let Some(file) = fs::create_dir_all(dir)
        .ok()
        .and_then(|()| tempfile::NamedTempFile::new_in(dir).ok())
    else {
        return Contents::Off;
    };
    let mut writer = BufWriter::new(file);
    if writer.write_all(prefix).is_err() {
        return Contents::Off;
    }
    Contents::Write(writer)
}

fn record(bytes: &[u8], cursor: usize, offset: u64, size: u64) -> Option<(Kind, &str, usize)> {
    let start = cursor.checked_add(RECORD)?;
    let header = bytes.get(cursor..start)?;
    if header[..8] != offset.to_le_bytes() || header[8..16] != size.to_le_bytes() {
        return None;
    }
    let kind = *[
        Kind::Archive,
        Kind::Video,
        Kind::Texture,
        Kind::Model,
        Kind::Audio,
        Kind::Data,
    ]
    .get(header[16] as usize)?;
    let end = start.checked_add(header[17] as usize)?;
    Some((kind, std::str::from_utf8(bytes.get(start..end)?).ok()?, end))
}
