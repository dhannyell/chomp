//! Chomp's view of a game installation: opens the folder the user chose,
//! reads its RPF9 archives (nested ones too) and lists every entry with its
//! size and type.
//!
//! Signed archive indexes can be supplied as captures or decrypted using
//! cipher material read from the user's local executable.
pub mod animation;
pub mod animscene;
pub mod assembly;
pub mod awc;
pub mod body_shape;
pub mod bvh;
pub mod catalogs;
pub mod characters;
pub mod collision;
pub mod dds;
mod payload_cache;
mod entry_payload;
pub mod encode;
pub mod gltf;
pub mod groom;
pub mod hair_colour;
pub mod loctext;
pub mod mesh;
pub mod head_morph;
pub mod ogg;
pub mod ttdb;
pub mod palettes;
pub mod pamh;
pub mod population;
pub mod pso;
pub mod rbf;
pub mod rig;
pub mod script;
pub mod world_map;
pub mod worldpos;
pub mod refs;
pub mod repack;
pub mod subtitles;
pub mod rpf9;
pub mod skin;
pub mod textindex;
pub mod timecycle;
pub mod vehicle_looks;
pub mod vehicles;
pub mod texture;
mod toc_cipher;
mod toc_profile;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use rayon::prelude::*;

use rpf9::{HEADER, Header};
use toc_cipher::Cipher;
pub use entry_payload::{EntryEncoding, read_entry, read_entry_preview};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TocProfile { Cached, Discovered, MissingExecutable, Unrecognized, SamplesRejected }

#[cfg(windows)]
fn read_at(f: &File, buf: &mut [u8], off: u64) -> std::io::Result<usize> {
    use std::os::windows::fs::FileExt;
    f.seek_read(buf, off)
}
#[cfg(not(windows))]
fn read_at(f: &File, buf: &mut [u8], off: u64) -> std::io::Result<usize> {
    use std::os::unix::fs::FileExt;
    f.read_at(buf, off)
}

fn read_exact_at(f: &File, buf: &mut [u8], off: u64) -> bool {
    let mut done = 0;
    while done < buf.len() {
        match read_at(f, &mut buf[done..], off + done as u64) {
            Ok(0) | Err(_) => return false,
            Ok(n) => done += n,
        }
    }
    true
}

// ------------------------------------------------------------ installations

#[derive(Clone, Debug)]
pub struct Install {
    pub root: PathBuf,
    /// The platform the files are for, as the game's own manifest names it
    /// (see [`Build`]); "PC" when no manifest says otherwise.
    pub build: Build,
    /// Archive files at any depth, relative to the root.
    pub archives: Vec<PathBuf>,
    pub bytes: u64,
}

fn looks_like_install(dir: &Path) -> bool {
    dir.join("common.rpf").is_file() && dir.join("levels.rpf").is_file()
}

/// Opens the game folder the user chose. Nothing else on the computer is
/// read: only this folder and the archives below it.
pub fn open_install(dir: impl AsRef<Path>) -> Result<Install, String> {
    let d = dir.as_ref().to_path_buf();
    if !d.is_dir() {
        return Err(format!("{} is not a folder", d.display()));
    }
    if !looks_like_install(&d) {
        return Err(format!("{} has no common.rpf and levels.rpf", d.display()));
    }
    let build = Build::detect(&d);
    let mut archives = Vec::new();
    let mut bytes = 0;
    collect_rpfs(&d, &d, &mut archives, &mut bytes);
    archives.sort();
    Ok(Install { root: d, build, archives, bytes })
}

/// Which platform and version the installation's files are, read from the
/// package manifest the folder ships with: GDK's `MicrosoftGame.config`
/// (device family and identity version), PlayStation's `sce_sys/param.json`,
/// else the executable's version resource.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Build {
    pub platform: String,
    pub version: Option<String>,
}

impl Build {
    pub fn detect(dir: &Path) -> Build {
        if let Some(text) = read_ci(dir, "microsoftgame.config") {
            let family = attr(&text, "Executable", "TargetDeviceFamily");
            let platform = match family.as_deref().map(str::to_ascii_lowercase).as_deref() {
                Some("scarlett") => "Xbox Series X|S".to_string(),
                Some("xboxone") => "Xbox One".to_string(),
                Some("pc") | None => "PC".to_string(),
                Some(_) => family.unwrap_or_default(),
            };
            return Build { platform, version: attr(&text, "Identity", "Version") };
        }
        if let Ok(text) = std::fs::read_to_string(dir.join("sce_sys").join("param.json")) {
            let version = json_str(&text, "contentVersion").or_else(|| json_str(&text, "masterVersion"));
            return Build { platform: "PlayStation 5".into(), version };
        }
        let version = std::fs::read_dir(dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")))
            .find_map(|p| exe_version(&p));
        Build { platform: "PC".into(), version }
    }

    /// "<platform> · <version>", or the platform alone.
    pub fn label(&self) -> String {
        match &self.version {
            Some(v) => format!("{} · {v}", self.platform),
            None => self.platform.clone(),
        }
    }
}

/// A file in `dir` by name, any case.
fn read_ci(dir: &Path, name: &str) -> Option<String> {
    let rd = std::fs::read_dir(dir).ok()?;
    let p = rd.flatten().map(|e| e.path()).find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name)))?;
    let b = std::fs::read(p).ok()?;
    let b = b.strip_prefix(b"\xef\xbb\xbf".as_slice()).unwrap_or(&b);
    Some(String::from_utf8_lossy(b).into_owned())
}

/// `key="value"` inside the first `<tag ...>` of an XML text.
fn attr(xml: &str, tag: &str, key: &str) -> Option<String> {
    let start = xml.find(&format!("<{tag} "))?;
    let el = &xml[start..start + xml[start..].find('>')?];
    let k = el.find(&format!(" {key}=\""))? + key.len() + 3;
    let v = &el[k..k + el[k..].find('"')?];
    (!v.is_empty()).then(|| v.to_string())
}

/// A top-level `"key": "value"` of a JSON text (enough for param.json).
fn json_str(json: &str, key: &str) -> Option<String> {
    let at = json.find(&format!("\"{key}\""))? + key.len() + 2;
    let rest = json[at..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    Some(rest[..rest.find('"')?].to_string())
}

/// The file version in a Windows executable's version resource.
fn exe_version(p: &Path) -> Option<String> {
    let b = std::fs::read(p).ok()?;
    // VS_FIXEDFILEINFO starts with its signature, then the struct version.
    let sig = 0xfeef_04bdu32.to_le_bytes();
    let at = b.windows(4).rposition(|w| w == sig)?;
    let f = b.get(at + 8..at + 16)?;
    let w = |o: usize| u16::from_le_bytes([f[o], f[o + 1]]);
    Some(format!("{}.{}.{}.{}", w(2), w(0), w(6), w(4)))
}

/// The folder in `CHOMP_GAME`, for the examples and development runs.
pub fn install_from_env() -> Result<Install, String> {
    let d = std::env::var("CHOMP_GAME").map_err(|_| "set CHOMP_GAME to the game folder".to_string())?;
    open_install(d)
}

fn collect_rpfs(root: &Path, dir: &Path, out: &mut Vec<PathBuf>, bytes: &mut u64) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(t) = e.file_type() else { continue };
        if t.is_dir() {
            collect_rpfs(root, &p, out, bytes);
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("rpf")) {
            *bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
            out.push(p.strip_prefix(root).unwrap_or(&p).to_path_buf());
        }
    }
}

// ------------------------------------------------------------ captures

/// Plaintext indexes by header.
#[derive(Default)]
pub struct Captures {
    by_header: HashMap<Header, PathBuf>,
}

impl Captures {
    pub fn default_dirs() -> Vec<PathBuf> {
        if let Ok(v) = std::env::var("CHOMP_TOC") {
            return v.split(';').filter(|s| !s.is_empty()).map(PathBuf::from).collect();
        }
        std::env::var_os("LOCALAPPDATA").map(|l| vec![PathBuf::from(l).join("chomp").join("toc")]).unwrap_or_default()
    }

    pub fn load(dirs: &[PathBuf]) -> Self {
        Self::load_with(dirs, &Count::default())
    }

    /// [`Captures::load`], counting the files in `count` as it opens them.
    pub fn load_with(dirs: &[PathBuf], count: &Count) -> Self {
        let mut files = Vec::new();
        for d in dirs {
            let Ok(rd) = std::fs::read_dir(d) else { continue };
            for e in rd.flatten() {
                let name = e.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("toc_") && name.ends_with(".bin") {
                    files.push(e.path());
                }
            }
        }
        count.total.fetch_add(files.len() as u64, Ordering::Relaxed);
        let mut by_header = HashMap::new();
        for p in files {
            let mut h = [0u8; HEADER];
            if File::open(&p).and_then(|mut f| f.read_exact(&mut h)).is_ok() && rpf9::is_rpf9(&h) {
                by_header.entry(h).or_insert(p);
            }
            count.add(1);
        }
        Self { by_header }
    }

    pub fn len(&self) -> usize {
        self.by_header.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_header.is_empty()
    }

    fn index_for(&self, h: &Header) -> Option<Vec<u8>> {
        std::fs::read(self.by_header.get(h)?).ok()
    }
}

// ------------------------------------------------------------ names

/// Paths by the index's hashes. The index keeps only hashes of each entry's
/// path; the names come from lists of paths (one per line; `device:/` and
/// backslashes accepted) in the `CHOMP_NAMES` dirs or `%LOCALAPPDATA%\chomp\names`.
#[derive(Default)]
pub struct Names {
    by32: HashMap<u32, Box<str>>,
    by64: HashMap<u64, Box<str>>,
}

impl Names {
    pub fn default_dirs() -> Vec<PathBuf> {
        if let Ok(v) = std::env::var("CHOMP_NAMES") {
            return v.split(';').filter(|s| !s.is_empty()).map(PathBuf::from).collect();
        }
        std::env::var_os("LOCALAPPDATA").map(|l| vec![PathBuf::from(l).join("chomp").join("names")]).unwrap_or_default()
    }

    pub fn load(dirs: &[PathBuf]) -> Self {
        Self::load_with(dirs, &Count::default())
    }

    /// [`Names::load`], counting the bytes of the lists in `count` as it reads them.
    pub fn load_with(dirs: &[PathBuf], count: &Count) -> Self {
        let mut files = Vec::new();
        for d in dirs {
            let Ok(rd) = std::fs::read_dir(d) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("txt")) {
                    count.total.fetch_add(e.metadata().map_or(0, |m| m.len()), Ordering::Relaxed);
                    files.push(p);
                }
            }
        }
        let mut n = Self::default();
        for p in files {
            let Ok(t) = std::fs::read_to_string(&p) else { continue };
            let mut pending = 0u64;
            for l in t.split_inclusive('\n') {
                n.add(l);
                pending += l.len() as u64;
                if pending >= 1 << 20 {
                    count.add(pending);
                    pending = 0;
                }
            }
            count.add(pending);
        }
        count.finish();
        n
    }

    /// Adds one path; returns it normalized, or `None` if empty.
    pub fn add(&mut self, line: &str) -> Option<String> {
        let p = normalize_path(line)?;
        self.by32.entry(rpf9::joaat(&p)).or_insert_with(|| p.clone().into());
        self.by64.entry(rpf9::hash64(&p)).or_insert_with(|| p.clone().into());
        Some(p)
    }

    pub fn len(&self) -> usize {
        self.by64.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by64.is_empty()
    }

    /// The path with these hashes; both must agree when both are known.
    pub fn get(&self, hash: Option<u32>, hash64: Option<u64>) -> Option<&str> {
        let ok = |p: &str| hash.is_none_or(|h| rpf9::joaat(p) == h) && hash64.is_none_or(|h| rpf9::hash64(p) == h);
        let a = hash64.and_then(|h| self.by64.get(&h)).map(|p| &**p).filter(|p| ok(p));
        a.or_else(|| hash.and_then(|h| self.by32.get(&h)).map(|p| &**p).filter(|p| ok(p)))
    }
}

/// `platform:/Data\X.meta` -> `data/x.meta`, the form the index hashes.
pub fn normalize_path(line: &str) -> Option<String> {
    let l = line.trim().trim_start_matches('\u{feff}');
    if l.is_empty() || l.starts_with('#') {
        return None;
    }
    let l = l.replace('\\', "/");
    let l = match l.find(":/") {
        Some(i) if i > 1 => &l[i + 2..],
        _ => &l[..],
    };
    let l = l.trim_start_matches('/');
    (!l.is_empty()).then(|| l.to_ascii_lowercase())
}

// ------------------------------------------------------------ the index

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
#[repr(u8)]
pub enum Kind {
    Archive,
    Video,
    Texture,
    Model,
    Audio,
    Data,
}

#[derive(Clone, Debug)]
pub enum Status {
    Ok,
    /// No plaintext index for this archive yet.
    NoIndex,
    Error(String),
}

#[derive(Clone, Debug)]
pub struct ArchiveNode {
    /// "levels.rpf" or the entry's name inside its parent.
    pub name: String,
    /// "levels.rpf/12a4f0c3" (display path).
    pub path: String,
    pub parent: Option<u32>,
    pub depth: u32,
    /// Bytes this archive takes.
    pub bytes: u64,
    pub entries: u32,
    pub status: Status,
    /// Name hashes of the entry this archive is, inside its parent.
    pub hash: Option<u32>,
    pub hash64: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct Item {
    /// The entry's path when known, else its hash in hex.
    pub name: String,
    pub hash: Option<u32>,
    pub hash64: Option<u64>,
    /// Archive the entry sits in (index into `Index::archives`).
    pub archive: u32,
    /// Top-level archive file, relative to the installation root.
    pub file: u32,
    /// Payload offset in that file.
    pub offset: u64,
    pub stored: u64,
    pub size: u64,
    pub kind: Kind,
    /// What the payload says it is: container and inner magic.
    pub format: String,
    pub encoding: Option<std::sync::Arc<EntryEncoding>>,
}

impl Item {
    pub fn read(&self, file: &Path) -> Result<Vec<u8>, rpf9::Error> {
        read_entry(file, self.offset, self.stored, self.size, self.encoding.as_deref())
    }
}

pub struct Index {
    pub root: PathBuf,
    pub files: Vec<PathBuf>,
    pub archives: Vec<ArchiveNode>,
    pub items: Vec<Item>,
    pub captures: usize,
    pub millis: f64,
}

impl Index {
    pub fn indexed_archives(&self) -> usize {
        self.archives.iter().filter(|a| matches!(a.status, Status::Ok)).count()
    }
}

/// Opens every archive of the installation and lists its entries, nested
/// archives included. Top-level files are read in parallel.
pub fn index(install: &Install, captures: &Captures) -> Index {
    let t = Instant::now();
    let mut ix = index_with_saved_names(install, captures);
    ix.harvested_names();
    ix.millis = t.elapsed().as_secs_f64() * 1000.;
    ix
}

/// Opens the installation using available name dictionaries. Suitable for
/// interactive loading, where generating a dictionary would delay browsing.
pub fn index_with_saved_names(install: &Install, captures: &Captures) -> Index {
    index_cancellable(install, captures, &AtomicBool::new(false)).expect("uncancelled index")
}

/// Returns no catalog if cancellation is requested while reading the archives.
pub fn index_cancellable(install: &Install, captures: &Captures, cancelled: &AtomicBool) -> Option<Index> {
    index_with_progress(install, captures, cancelled, &IndexProgress::default())
}

/// The bytes of the archives whose formats an earlier index kept; those read
/// far faster. Whether each still holds is only known as it is read.
pub fn cached_bytes(install: &Install) -> u64 {
    install
        .archives
        .iter()
        .map(|rel| install.root.join(rel))
        .filter(|path| payload_cache::file_for(path).is_some_and(|f| f.is_file()))
        .map(|path| std::fs::metadata(path).map_or(0, |m| m.len()))
        .sum()
}

/// How far opening an installation has got; read from another thread.
#[derive(Default)]
pub struct IndexProgress {
    /// The step under way, a [`Stage`] as a number.
    pub stage: std::sync::atomic::AtomicU8,
    /// Captured indexes looked at, in files.
    pub captures: Count,
    /// Name lists read, in bytes.
    pub names: Count,
    /// Bytes read so far: each entry's stored size as it is classified, and
    /// the rest of an archive (its index, padding) once it is finished.
    pub bytes_done: std::sync::atomic::AtomicU64,
    /// Top-level archives that have been fully read.
    pub archives_done: std::sync::atomic::AtomicUsize,
    /// Catalog files read while the library is put together, in bytes.
    pub catalog: Count,
}

/// The steps of opening an installation, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    /// Finding the archives.
    Opening = 0,
    /// Loading captured indexes and name lists.
    Preparing = 1,
    /// Reading every archive.
    Archives = 2,
    /// Building what the archives hold into a library.
    Catalog = 3,
}

impl IndexProgress {
    pub fn stage(&self) -> Stage {
        match self.stage.load(Ordering::Relaxed) {
            0 => Stage::Opening,
            1 => Stage::Preparing,
            2 => Stage::Archives,
            _ => Stage::Catalog,
        }
    }

    pub fn set_stage(&self, stage: Stage) {
        self.stage.fetch_max(stage as u8, Ordering::Relaxed);
    }
}

/// Work done out of a total, both growing from another thread.
#[derive(Default)]
pub struct Count {
    pub done: AtomicU64,
    pub total: AtomicU64,
}

impl Count {
    pub fn add(&self, n: u64) {
        self.done.fetch_add(n, Ordering::Relaxed);
    }

    /// Done over total, or `None` while the total is unknown or nothing.
    pub fn fraction(&self) -> Option<f32> {
        let total = self.total.load(Ordering::Relaxed);
        (total > 0).then(|| (self.done.load(Ordering::Relaxed) as f64 / total as f64).clamp(0., 1.) as f32)
    }

    /// Done and total as they are, for a count that is complete.
    pub fn finish(&self) {
        self.done.store(self.total.load(Ordering::Relaxed), Ordering::Relaxed);
    }
}

/// `index_cancellable` that reports its progress as it reads.
pub fn index_with_progress(install: &Install, captures: &Captures, cancelled: &AtomicBool, progress: &IndexProgress) -> Option<Index> {
    if cancelled.load(Ordering::Relaxed) {
        return None;
    }
    let t = Instant::now();
    progress.set_stage(Stage::Preparing);
    let names = Names::load_with(&Names::default_dirs(), &progress.names);
    let (cipher, _) = Cipher::load(install);
    if cancelled.load(Ordering::Relaxed) { return None; }
    let capture_stamp = payload_cache::capture_stamp(captures);
    progress.set_stage(Stage::Archives);
    let parts: Vec<(Vec<ArchiveNode>, Vec<Item>)> = install
        .archives
        .par_iter()
        .enumerate()
        .map(|(fi, rel)| {
            if cancelled.load(Ordering::Relaxed) {
                return (Vec::new(), Vec::new());
            }
            let mut w = Walker { captures, names: &names, cipher: cipher.as_ref(), cancelled, formats: Default::default(), file: fi as u32, archives: Vec::new(), items: Vec::new(), progress, reported: 0, pending: 0 };
            let name = rel.to_string_lossy().replace('\\', "/");
            let path = install.root.join(rel);
            match File::open(&path) {
                Ok(f) => {
                    let metadata = f.metadata().ok();
                    if let Some(m) = &metadata {
                        w.formats = payload_cache::Cache::open(&path, m, capture_stamp);
                    }
                    w.archive(&f, 0, metadata.map_or(0, |m| m.len()), name.clone(), name, None, 0);
                    if !cancelled.load(Ordering::Relaxed) && w.archives.iter().all(|a| matches!(a.status, Status::Ok)) {
                        w.formats.finish();
                    }
                }
                Err(e) => w.archives.push(ArchiveNode {
                    name: name.clone(),
                    path: name,
                    parent: None,
                    depth: 0,
                    bytes: 0,
                    entries: 0,
                    status: Status::Error(e.to_string()),
                    hash: None,
                    hash64: None,
                }),
            }
            // Whatever the entries didn't account for counts once the archive is done.
            let whole = w.archives.first().map_or(0, |a| a.bytes);
            progress.bytes_done.fetch_add(w.pending + whole.saturating_sub(w.reported + w.pending), Ordering::Relaxed);
            progress.archives_done.fetch_add(1, Ordering::Relaxed);
            (w.archives, w.items)
        })
        .collect();
    if cancelled.load(Ordering::Relaxed) {
        return None;
    }
    let mut archives = Vec::new();
    let mut items = Vec::new();
    for (a, mut it) in parts {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        let shift = archives.len() as u32;
        archives.extend(a.into_iter().map(|mut n| {
            n.parent = n.parent.map(|p| p + shift);
            n
        }));
        for i in &mut it {
            i.archive += shift;
        }
        items.append(&mut it);
    }
    Some(Index {
        root: install.root.clone(),
        files: install.archives.clone(),
        archives,
        items,
        captures: captures.len(),
        millis: t.elapsed().as_secs_f64() * 1000.,
    })
}

struct Walker<'a> {
    captures: &'a Captures,
    cipher: Option<&'a Cipher>,
    names: &'a Names,
    cancelled: &'a AtomicBool,
    formats: payload_cache::Cache,
    file: u32,
    archives: Vec<ArchiveNode>,
    items: Vec<Item>,
    progress: &'a IndexProgress,
    /// Entry bytes already added to `progress`, and those still to add.
    reported: u64,
    pending: u64,
}

/// How many entry bytes a walker gathers before adding them to the progress.
const PROGRESS_STEP: u64 = 64 << 20;

const MAX_DEPTH: u32 = 6;

impl Walker<'_> {
    #[allow(clippy::too_many_arguments)]
    fn archive(&mut self, f: &File, base: u64, bytes: u64, name: String, path: String, parent: Option<u32>, depth: u32) {
        if self.cancelled.load(Ordering::Relaxed) {
            return;
        }
        let me = self.archives.len() as u32;
        self.archives.push(ArchiveNode { name, path: path.clone(), parent, depth, bytes, entries: 0, status: Status::Ok, hash: None, hash64: None });
        let mut h = [0u8; HEADER];
        if !read_exact_at(f, &mut h, base) || !rpf9::is_rpf9(&h) {
            self.archives[me as usize].status = Status::Error("not RPF9".into());
            return;
        }
        let toc = if rpf9::is_unsigned(&h) {
            read_toc(f, base, bytes, rpf9::index_size(&h))
        } else {
            self.captures.index_for(&h).or_else(|| {
                let cipher = self.cipher?;
                let mut toc = read_toc(f, base, bytes, Cipher::encrypted_len(&h)?)?;
                cipher.decrypt(&mut toc, &h)?;
                Some(toc)
            })
        };
        let Some(toc) = toc else {
            self.archives[me as usize].status = Status::NoIndex;
            return;
        };
        let rows = match rpf9::parse(&toc) {
            Ok(r) => r,
            Err(e) => {
                self.archives[me as usize].status = Status::Error(e.0);
                return;
            }
        };
        self.archives[me as usize].entries = rows.len() as u32;
        for (i, r) in rows.iter().enumerate() {
            if self.cancelled.load(Ordering::Relaxed) {
                return;
            }
            if !r.has_location {
                continue;
            }
            let name = match (self.names.get(r.hash, r.hash64), r.hash, r.hash64) {
                (Some(n), _, _) => n.to_string(),
                (None, Some(h), _) => format!("{h:08x}"),
                (None, None, Some(h)) => format!("{h:016x}"),
                (None, None, None) => format!("#{i}"),
            };
            let at = base + r.offset;
            let encoding = EntryEncoding::from_row(r, &toc, self.cipher.and_then(|c| c.payload.as_ref()));
            let encoded_stream = r.file_cipher.is_some() || (r.raw_deflate && r.chunk_table.is_none());
            let (mut kind, mut format, nested) = match encoding.as_ref().filter(|_| encoded_stream) {
                Some(encoding) => encoding.classify(f, at, r.stored),
                None => self.formats.classify(f, at, r.stored),
            };
            if r.tag != 0 && format.ends_with("00000000") {
                (kind, format) = resource(r.tag, r.flags);
            }
            // Only descend into archives fully contained within their parent.
            let inside = r.offset > 0 && r.offset.checked_add(r.stored).is_some_and(|e| e <= bytes);
            if nested && inside && depth < MAX_DEPTH && !self.cancelled.load(Ordering::Relaxed) {
                // A nested archive's bytes are counted through its own entries.
                let child = self.archives.len();
                self.archive(f, at, r.stored, name.clone(), format!("{path}/{name}"), Some(me), depth + 1);
                if let Some(node) = self.archives.get_mut(child) {
                    node.hash = r.hash;
                    node.hash64 = r.hash64;
                }
            } else {
                self.pending += r.stored;
                if self.pending >= PROGRESS_STEP {
                    self.progress.bytes_done.fetch_add(self.pending, Ordering::Relaxed);
                    self.reported += self.pending;
                    self.pending = 0;
                }
            }
            let size = if encoded_stream { r.decoded_size } else { r.size };
            self.items.push(Item { name, hash: r.hash, hash64: r.hash64, archive: me, file: self.file, offset: at, stored: r.stored, size, kind, format, encoding });
        }
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires a local game installation"]
fn indexes_signed_archive_without_captures() {
    let root = std::env::var_os("CHOMP_GAME_ROOT").expect("CHOMP_GAME_ROOT");
    let install = open_install(root).unwrap();
    let (cipher, _) = Cipher::load(&install);
    let captures = Captures::default();
    let names = Names::default();
    let cancelled = AtomicBool::new(false);
    let mut walker = Walker { captures: &captures, names: &names, cipher: cipher.as_ref(), cancelled: &cancelled, formats: Default::default(), file: 0, archives: Vec::new(), items: Vec::new(), progress: &IndexProgress::default(), reported: 0, pending: 0 };
    let file = File::open(install.root.join("anim.rpf")).unwrap();
    let len = file.metadata().unwrap().len();
    walker.archive(&file, 0, len, "anim.rpf".into(), "anim.rpf".into(), None, MAX_DEPTH);
    assert!(matches!(walker.archives[0].status, Status::Ok));
    assert!(walker.archives[0].entries > 0);
}

fn read_toc(f: &File, base: u64, bytes: u64, len: usize) -> Option<Vec<u8>> {
    if len < HEADER || len as u64 > bytes {
        return None;
    }
    let mut data = Vec::new();
    data.try_reserve_exact(len).ok()?;
    data.resize(len, 0);
    read_exact_at(f, &mut data, base).then_some(data)
}

/// Reads the start of a payload and says what it is. Returns (kind, format,
/// is a nested archive).
/// Compiled resources (the compact location's type and version): pointer-
/// relocated structures, so they open with zeros where the vtable goes.
/// Names only where the contents and folders agree on them.
fn resource(tag: u32, flags: u32) -> (Kind, String) {
    let (kind, what) = match tag {
        0x02 => (Kind::Model, "drawable"),
        0x03 => (Kind::Model, "fragment"),
        0x05 => (Kind::Texture, "texture dictionary"),
        0x0f..=0x11 => (Kind::Data, "BVH"),
        0x43 => (Kind::Data, "clip dictionary"),
        0x46 => (Kind::Data, "motion"),
        0x4f | 0x64 | 0x73 => (Kind::Data, "navmesh"),
        0x57 => (Kind::Data, "animscene"),
        0x59 => (Kind::Data, "script"),
        0x66 => (Kind::Data, "motion matcher"),
        0x6d => (Kind::Data, "rig"),
        0x6f => (Kind::Data, "localized text"),
        _ => (Kind::Data, ""),
    };
    let v = flags & 0xf;
    if what.is_empty() {
        (kind, format!("resource {tag:#x} v{v}"))
    } else {
        (kind, format!("resource · {what} v{v}"))
    }
}

fn is_zlib(b: &[u8]) -> bool {
    b.len() >= 2 && b[0] & 15 == 8 && b[0] >> 4 <= 7 && u16::from_be_bytes([b[0], b[1]]) % 31 == 0
}

/// Where the payload starts: the archives with the compact location column
/// put 16 zero bytes before their zlib streams.
fn payload_start(b: &[u8]) -> usize {
    if b.len() > 18 && b[..16].iter().all(|&x| x == 0) && is_zlib(&b[16..]) {
        16
    } else {
        0
    }
}

fn sniff(f: &File, at: u64, stored: u64) -> (Kind, String, bool) {
    let mut buf = [0u8; 512];
    let n = (stored as usize).min(buf.len());
    if n < 4 || !read_exact_at(f, &mut buf[..n], at) {
        return (Kind::Data, "empty".into(), false);
    }
    sniff_bytes(&buf[..n])
}

fn sniff_bytes(b: &[u8]) -> (Kind, String, bool) {
    let b = &b[payload_start(b)..];
    if rpf9::is_rpf9(b) {
        return (Kind::Archive, "RPF9".into(), true);
    }
    if b.starts_with(b"KB2") {
        return (Kind::Video, "Bink 2".into(), false);
    }
    if b.starts_with(b"SGD5") {
        return (Kind::Data, "SGD5".into(), false);
    }
    if b.starts_with(b"\x78") && is_zlib(b) {
        let mut out = [0u8; 64];
        let mut z = flate2::Decompress::new(true);
        let _ = z.decompress(b, &mut out, flate2::FlushDecompress::None);
        let m = z.total_out() as usize;
        let (kind, what) = inner(&out[..m]);
        return (kind, format!("zlib · {what}"), false);
    }
    let (kind, what) = inner(b);
    (kind, what, false)
}

fn inner(b: &[u8]) -> (Kind, String) {
    let starts = |m: &[u8]| b.len() >= m.len() && &b[..m.len()] == m;
    let tag = |s: &str| s.to_string();
    if starts(b"RDS5") {
        // Resource store; the texture marker follows the store header.
        let tex = b.windows(4).any(|w| w == b"ETPF" || w == b"TTPF");
        return if tex { (Kind::Texture, tag("RDS5 texture")) } else { (Kind::Model, tag("RDS5")) };
    }
    if starts(b"TTPF") || starts(b"ETPF") {
        return (Kind::Texture, String::from_utf8_lossy(&b[..4]).into_owned());
    }
    if starts(b"GFX") || starts(b"CFX") {
        return (Kind::Data, tag("Scaleform GFX"));
    }
    if starts(b"PSIN") {
        return (Kind::Data, tag("PSO metadata"));
    }
    if starts(b"PAMH") {
        return (Kind::Data, tag("heightmap"));
    }
    if starts(b"RBF0") {
        return (Kind::Data, tag("RBF0"));
    }
    // "<" alone also starts compressed data: the head must read as text.
    let texty = || b.len() >= 8 && b[..b.len().min(64)].iter().all(|&c| c >= 0x20 || c == b'\n' || c == b'\r' || c == b'\t');
    if starts(b"<?xml") || starts(b"\xef\xbb\xbf<") || (starts(b"<") && texty()) {
        return (Kind::Data, tag("XML"));
    }
    if starts(b"ADAT") || starts(b"TADA") {
        return (Kind::Audio, tag("audio"));
    }
    // Plain text that is not XML (the 4-letter rule below would take its first word for a magic).
    if texty() {
        return (Kind::Data, tag(if starts(b"{") || starts(b"[") { "JSON" } else { "text" }));
    }
    if b.len() >= 4 && b[..4].iter().all(|c| c.is_ascii_alphanumeric()) {
        return (Kind::Data, String::from_utf8_lossy(&b[..4]).into_owned());
    }
    if b.len() >= 4 {
        return (Kind::Data, format!("{:02x}{:02x}{:02x}{:02x}", b[0], b[1], b[2], b[3]));
    }
    (Kind::Data, tag("?"))
}

// ------------------------------------------------------------ reading entries

/// The payload as stored: `stored` bytes at `offset` of the top-level file.
pub fn read_stored(file: &Path, offset: u64, stored: u64) -> std::io::Result<Vec<u8>> {
    let f = File::open(file)?;
    let mut buf = vec![0u8; stored as usize];
    if !read_exact_at(&f, &mut buf, offset) {
        return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "payload past the end of the file"));
    }
    Ok(buf)
}

/// Decodes a stored payload into its `size` bytes. Compressed entries are a
/// run of chunks of at most 64 KiB once decoded, each a zlib stream or a
/// literal block, each padded to 16 bytes. Anything else is stored as is.
pub fn decode(raw: &[u8], size: u64) -> Result<Vec<u8>, rpf9::Error> {
    decode_chunks(raw, size, false)
}

/// [`decode`]; with `prefix`, only the first `size` bytes are wanted and
/// `raw` may stop in the middle of a chunk.
fn decode_chunks(raw: &[u8], size: u64, prefix: bool) -> Result<Vec<u8>, rpf9::Error> {
    let fail = |s: String| Err(rpf9::Error(s));
    let zlib_at = is_zlib;
    if payload_start(raw) == 16 {
        let mut out = decode_streams(&raw[16..], size)?;
        if prefix {
            out.truncate(size as usize);
        }
        return Ok(out);
    }
    if !zlib_at(raw) {
        let n = (size as usize).min(raw.len());
        return Ok(raw[..n].to_vec());
    }
    const CHUNK: usize = 65536;
    let size = size as usize;
    let mut out = Vec::with_capacity(size);
    let mut at = 0usize;
    while out.len() < size {
        if at >= raw.len() {
            if prefix && !out.is_empty() {
                return Ok(out);
            }
            return fail(format!("end at +{at:#x}: {} bytes expanded, {size} expected", out.len()));
        }
        let before = out.len();
        let used = if zlib_at(&raw[at..]) {
            let mut z = flate2::Decompress::new(true);
            out.reserve(CHUNK + 1);
            loop {
                let room = (before + CHUNK + 1).min(out.capacity());
                let (i0, o0) = (z.total_in(), z.total_out());
                let in_at = at + i0 as usize;
                let st = z.decompress_vec(&raw[in_at..], &mut out, flate2::FlushDecompress::Finish);
                match st {
                    Ok(flate2::Status::StreamEnd) => break,
                    Ok(_) if prefix && out.len() >= size => {
                        out.truncate(size);
                        return Ok(out);
                    }
                    // Out of input mid-stream: more calls would change nothing.
                    Ok(_) if z.total_in() == i0 && z.total_out() == o0 && out.len() < out.capacity() => {
                        if prefix && !out.is_empty() {
                            return Ok(out);
                        }
                        return fail(format!("block +{at:#x}: zlib stream does not end"));
                    }
                    Ok(_) if out.len() - before > CHUNK || out.len() >= room && z.total_in() as usize + at >= raw.len() => {
                        return fail(format!("block +{at:#x}: zlib stream does not end"));
                    }
                    Ok(_) => out.reserve(CHUNK),
                    Err(e) => return fail(format!("block +{at:#x}: {e}")),
                }
            }
            z.total_in() as usize
        } else {
            if at == 0 {
                return fail("literal block at the start".into());
            }
            let n = CHUNK.min(size - out.len()).min(raw.len() - at);
            out.extend_from_slice(&raw[at..at + n]);
            n
        };
        if prefix && (out.len() >= size || at + used >= raw.len()) {
            out.truncate(size);
            return Ok(out);
        }
        let n = out.len() - before;
        if n == 0 || n > CHUNK || (out.len() < size && n != CHUNK) {
            return fail(format!("block +{at:#x}: {n} bytes expanded"));
        }
        at += (used + 15) & !15;
    }
    if out.len() != size {
        return fail(format!("{} bytes expanded, {size} expected", out.len()));
    }
    Ok(out)
}

/// The compact-location payloads: zlib streams of any length one after
/// another, each 16-aligned. The size field is not always the decoded size,
/// so the streams decide.
fn decode_streams(raw: &[u8], size: u64) -> Result<Vec<u8>, rpf9::Error> {
    let mut out = Vec::with_capacity(size as usize);
    let mut at = 0usize;
    while at < raw.len() && is_zlib(&raw[at..]) {
        let mut z = flate2::Decompress::new(true);
        loop {
            out.reserve(65536);
            let (i0, o0) = (z.total_in(), z.total_out());
            match z.decompress_vec(&raw[at + i0 as usize..], &mut out, flate2::FlushDecompress::None) {
                Ok(flate2::Status::StreamEnd) => break,
                // Out of input mid-stream: a preview reads only the start.
                Ok(_) if z.total_in() == i0 && z.total_out() == o0 => {
                    if out.is_empty() {
                        return Err(rpf9::Error(format!("block +{at:#x}: zlib stream does not end")));
                    }
                    return Ok(out);
                }
                Ok(_) => {}
                Err(e) => return Err(rpf9::Error(format!("block +{at:#x}: {e}"))),
            }
        }
        at += (z.total_in() as usize + 15) & !15;
    }
    if out.is_empty() {
        return Err(rpf9::Error("no zlib stream".into()));
    }
    Ok(out)
}

/// File extension for an extracted payload, from its format.
pub fn extension(format: &str) -> &'static str {
    let f = format.trim_start_matches("zlib · ");
    match f {
        "RPF9" => "rpf",
        "Bink 2" => "bk2",
        "XML" => "xml",
        "Scaleform GFX" => "gfx",
        "RBF0" => "rbf",
        "SGD5" => "sgd",
        "audio" => "awc",
        "PSO metadata" => "pso",
        _ if f.starts_with("RDS5") || f == "TTPF" || f == "ETPF" => "rsc",
        _ => "bin",
    }
}

// ------------------------------------------------------------ harvested names

/// Cache of the names [`harvest_names`] found, next to the user's lists.
fn harvest_file() -> Option<PathBuf> {
    Some(Names::default_dirs().into_iter().next()?.join("harvest.txt"))
}

/// What the cache was built from: entries and archive files.
fn harvest_stamp(ix: &Index) -> String {
    format!("# chomp harvest v3 items={} files={}", ix.items.len(), ix.files.len())
}

fn printable_runs(b: &[u8], out: &mut HashSet<String>) {
    let ok = |c: u8| c.is_ascii_alphanumeric() || b"_-./\\:%@ ".contains(&c);
    let mut push = |s: &str| {
        let s = s.trim();
        if (3..=240).contains(&s.len()) {
            out.insert(s.to_string());
        }
    };
    let mut i = 0;
    while i < b.len() {
        let s = i;
        while i < b.len() && ok(b[i]) {
            i += 1;
        }
        if i - s >= 3 {
            push(std::str::from_utf8(&b[s..i]).unwrap_or(""));
        }
        i += 1;
    }
    // UTF-16LE.
    for start in 0..2 {
        let mut cur = String::new();
        let mut i = start;
        while i + 1 < b.len() {
            if b[i + 1] == 0 && ok(b[i]) {
                cur.push(b[i] as char);
            } else {
                if cur.len() >= 3 {
                    push(&cur);
                }
                cur.clear();
            }
            i += 2;
        }
    }
}

/// A string's pieces as paths: each piece, its tails after `/`, the folders
/// above it, and the name without its extension.
fn path_candidates(s: &str, out: &mut Vec<String>) {
    for piece in s.split([' ', '"', '\'', '<', '>', '=', ',', ';']) {
        let Some(p) = normalize_path(piece) else { continue };
        let mut rest = p.as_str();
        loop {
            out.push(rest.to_string());
            match rest.find('/') {
                Some(i) => rest = &rest[i + 1..],
                None => break,
            }
        }
        let mut d = p.as_str();
        while let Some(i) = d.rfind('/') {
            d = &d[..i];
            out.push(d.to_string());
        }
        if let Some(i) = p.rfind('.') {
            out.push(p[..i].to_string());
        }
    }
}

/// Reads the game's own text (the executable and every small payload) and
/// returns the paths whose hashes some entry of `ix` has. Nested archives'
/// names are mostly found this way; a few seconds on a warm disk.
pub fn harvest_names(ix: &Index) -> Vec<String> {
    let want64: HashSet<u64> = ix.items.iter().filter_map(|i| i.hash64).collect();
    // Only the names that hit an entry are kept, entry by entry: holding
    // every string of every payload took tens of GB with fully indexed archives.
    let hits = |strings: HashSet<String>, keep: &mut HashSet<String>| {
        let mut c = Vec::new();
        for s in strings {
            c.clear();
            path_candidates(&s, &mut c);
            for p in c.drain(..) {
                // Every row has the 64-bit hash; the 32-bit one alone admits junk.
                if want64.contains(&rpf9::hash64(&p)) {
                    keep.insert(p);
                }
            }
        }
    };
    const LIMIT: u64 = 4 << 20;
    let mut keep: HashSet<String> = ix
        .items
        .par_iter()
        .filter(|i| i.size <= LIMIT && !matches!(i.kind, Kind::Archive | Kind::Video | Kind::Audio))
        .fold(HashSet::new, |mut keep, i| {
            let path = ix.root.join(&ix.files[i.file as usize]);
            if let Ok(data) = i.read(&path) {
                let mut s = HashSet::new();
                printable_runs(&data, &mut s);
                hits(s, &mut keep);
            }
            keep
        })
        .reduce(HashSet::new, |mut a, b| {
            a.extend(b);
            a
        });
    if let Ok(rd) = std::fs::read_dir(&ix.root) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")) {
                if let Ok(b) = std::fs::read(&p) {
                    let mut s = HashSet::new();
                    printable_runs(&b, &mut s);
                    hits(s, &mut keep);
                }
            }
        }
    }
    let mut keep: Vec<String> = keep.into_iter().collect();
    keep.sort();
    keep
}

impl Index {
    /// Names entries and nested archives whose hashes `names` knows.
    pub fn apply_names(&mut self, names: &Names) {
        for i in &mut self.items {
            if let Some(n) = names.get(i.hash, i.hash64) {
                i.name = n.to_string();
            }
        }
        // Parents come before their children, so their paths are final.
        for a in 0..self.archives.len() {
            let Some(p) = self.archives[a].parent else { continue };
            if let Some(n) = names.get(self.archives[a].hash, self.archives[a].hash64) {
                self.archives[a].name = n.to_string();
            }
            self.archives[a].path = format!("{}/{}", self.archives[p as usize].path, self.archives[a].name);
        }
    }

    /// Fills in names from the cached harvest, harvesting (and caching) when
    /// the cache is missing or was built from other files. `CHOMP_HARVEST=0` skips it.
    pub fn harvested_names(&mut self) {
        if std::env::var("CHOMP_HARVEST").is_ok_and(|v| v == "0") {
            return;
        }
        let Some(file) = harvest_file() else { return };
        let stamp = harvest_stamp(self);
        let cached = std::fs::read_to_string(&file).ok().filter(|t| t.lines().next() == Some(stamp.as_str()));
        let text = match cached {
            Some(t) => t,
            None => {
                let t = format!("{stamp}\n{}\n", harvest_names(self).join("\n"));
                if let Some(d) = file.parent() {
                    let _ = std::fs::create_dir_all(d);
                }
                let _ = std::fs::write(&file, &t);
                t
            }
        };
        let mut names = Names::default();
        text.lines().for_each(|l| {
            names.add(l);
        });
        self.apply_names(&names);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_manifests() {
        let x = r#"<Game><Identity Name="A" Version="1.0.2.1" /><ExecutableList><Executable Name="g.exe" TargetDeviceFamily="Scarlett" /></ExecutableList></Game>"#;
        assert_eq!(super::attr(x, "Identity", "Version").as_deref(), Some("1.0.2.1"));
        assert_eq!(super::attr(x, "Executable", "TargetDeviceFamily").as_deref(), Some("Scarlett"));
        assert_eq!(super::json_str(r#"{ "contentVersion" : "01.002.000" }"#, "contentVersion").as_deref(), Some("01.002.000"));
    }

    use std::io::Write;

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    /// Compact-location payload: 16 zero bytes, then 16-aligned zlib streams.
    #[test]
    fn decodes_compact_streams() {
        let a: Vec<u8> = (0..100_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let b: Vec<u8> = (0..300u32).map(|i| (i % 13) as u8).collect();
        let mut raw = vec![0u8; 16];
        for part in [&a, &b] {
            raw.extend(zlib(part));
            raw.resize((raw.len() + 15) & !15, 0);
        }
        raw.extend([0u8; 32]);
        let out = super::decode(&raw, 12345).unwrap();
        assert_eq!(out, [a, b].concat());
    }
}
