//! Names of the entries of an installed game, found in its own files.
//!
//! An index only has hashes. [`Job`] reads the game's text for the paths behind
//! them, puts together the ones written nowhere ([`crate::namegen`]) and keeps
//! both in the names folder, so it runs once per version of the game.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rayon::prelude::*;

use crate::{EntryEncoding, Index, Kind, Names, namegen, normalize_path, read_entry, rpf9};

/// Where the names are kept, next to the user's lists.
fn file() -> Option<PathBuf> {
    Some(Names::default_dirs().into_iter().next()?.join("harvest.txt"))
}

/// The files the names found are kept in, for clearing them.
pub fn kept_files() -> Vec<PathBuf> {
    [file(), checkpoint_file()].into_iter().flatten().flat_map(|f| [f.with_extension("part"), f]).collect()
}

/// Payloads read for names, at most.
const LIMIT: u64 = 4 << 20;

/// Formats seen to name nothing that others don't, though they are many of the
/// bytes: collision and navigation. Exact labels, so another version of a
/// format is still read.
const NAME_NOTHING: [&str; 7] = [
    "resource 0x6 v15",
    "resource 0x58 v10",
    "resource 0x6c v3",
    "resource · BVH v6",
    "resource · navmesh v1",
    "resource · navmesh v3",
    "resource · navmesh v6",
];

/// Formats that are mostly text; the words in the others are noise.
const TEXT: [&str; 4] = ["PSO", "XML", "RBF", "script"];

/// The printable text in `b`, and with `wide` the UTF-16 too.
fn printable_runs(b: &[u8], wide: bool, out: &mut HashSet<String>) {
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
    if !wide {
        return;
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

/// The identifiers in a file's strings, the stuff names are made of.
fn words_in(strings: &HashSet<String>, out: &mut HashSet<String>) {
    for s in strings {
        for w in s.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
            if (4..=48).contains(&w.len()) && w.bytes().filter(u8::is_ascii_alphabetic).count() >= 3 {
                out.insert(w.to_ascii_lowercase());
            }
        }
    }
}

/// The search for an installation's names, apart from its index.
pub struct Job {
    root: PathBuf,
    files: Vec<PathBuf>,
    entries: Vec<Entry>,
    /// The 64-bit hashes of every entry and nested archive, each once.
    hashes: Vec<u64>,
    /// Names known from before: lists, or another version of the game.
    known: Vec<String>,
    stamp: String,
}

struct Entry {
    file: u32,
    offset: u64,
    stored: u64,
    size: u64,
    text: bool,
    encoding: Option<std::sync::Arc<EntryEncoding>>,
}

/// How far a [`Job`] has got, and how to stop it.
#[derive(Default)]
pub struct Progress {
    pub cancelled: AtomicBool,
    per_mille: AtomicU64,
}

impl Progress {
    pub fn percent(&self) -> u64 {
        self.per_mille.load(Ordering::Relaxed) / 10
    }
}

impl Job {
    pub fn new(ix: &Index) -> Self {
        let mut hashes: Vec<u64> = ix.items.iter().filter_map(|i| i.hash64).chain(ix.archives.iter().filter_map(|a| a.hash64)).collect();
        hashes.sort_unstable();
        hashes.dedup();
        let mix = hashes.iter().fold(0u64, |a, h| a.rotate_left(5) ^ h);
        Job {
            root: ix.root.clone(),
            files: ix.files.clone(),
            entries: ix
                .items
                .iter()
                .filter(|i| i.size <= LIMIT && !matches!(i.kind, Kind::Archive | Kind::Video | Kind::Audio) && !NAME_NOTHING.contains(&i.format.as_str()))
                .map(|i| Entry {
                    file: i.file,
                    offset: i.offset,
                    stored: i.stored,
                    size: i.size,
                    text: TEXT.iter().any(|f| i.format.contains(f)),
                    encoding: i.encoding.clone(),
                })
                .collect(),
            known: ix.items.iter().filter(|i| i.hash64.is_some_and(|h| rpf9::hash64(&i.name) == h)).map(|i| i.name.clone()).collect(),
            stamp: format!("# chomp names v4 hashes={} mix={mix:016x}", hashes.len()),
            hashes,
        }
    }

    /// Whether the kept names are already of this game. `CHOMP_HARVEST=0`
    /// says so always.
    pub fn done(&self) -> bool {
        std::env::var("CHOMP_HARVEST").is_ok_and(|v| v == "0") || file().is_none_or(|f| stamped(&f, &self.stamp))
    }

    /// How many files and folders `names` name that had no name before.
    pub fn named_by(&self, names: &[String]) -> usize {
        let known: HashSet<&str> = self.known.iter().map(String::as_str).collect();
        names.iter().filter(|n| !known.contains(n.as_str())).count()
    }

    /// Finds the names and keeps them for the next time the game is opened.
    /// Returns them, or nothing if cancelled.
    pub fn run(&self, progress: &Progress) -> Option<Vec<String>> {
        // Half the cores, and behind everything else, as it takes minutes.
        let threads = std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).max(1));
        let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).start_handler(|_| lower_priority()).build();
        let names = match pool {
            Ok(pool) => pool.install(|| self.find(progress)),
            Err(_) => self.find(progress),
        }?;
        if let Some(f) = file() {
            let _ = save(&f, &self.stamp, &names);
        }
        Some(names)
    }

    fn find(&self, progress: &Progress) -> Option<Vec<String>> {
        const READING: u64 = 400;
        let mut at = Checkpoint::load(&self.stamp).unwrap_or_default();
        // Reading, part by part, the work kept after each.
        let parts: Vec<&[Entry]> = self.entries.chunks(self.entries.len().div_ceil(PARTS).max(1)).collect();
        let total = self.entries.iter().map(|e| e.stored).sum::<u64>().max(1);
        let read = AtomicU64::new(parts.iter().take(at.parts as usize).flat_map(|p| p.iter()).map(|e| e.stored).sum());
        let report = |bytes| {
            let read = read.fetch_add(bytes, Ordering::Relaxed) + bytes;
            progress.per_mille.store(read * READING / total, Ordering::Relaxed);
        };
        report(0);
        while (at.parts as usize) < parts.len() {
            let (names, words) = self.harvest(parts[at.parts as usize], at.parts == 0, &progress.cancelled, &report);
            if progress.cancelled.load(Ordering::Relaxed) {
                return None;
            }
            at.names.extend(names);
            at.words.extend(words);
            at.parts += 1;
            at.save(&self.stamp);
        }
        if at.steps == 0 {
            at.names.extend(self.known.iter().cloned());
        }
        let step = |done: u32| progress.per_mille.store(READING + (1000 - READING) * done as u64 / namegen::STEPS as u64, Ordering::Relaxed);
        step(at.steps);
        let words = std::mem::take(&mut at.words);
        let names = namegen::generate(self.hashes.clone(), std::mem::take(&mut at.names), &words, at.steps, &progress.cancelled, &mut |done, names| {
            step(done);
            if done < namegen::STEPS {
                Checkpoint::save_parts(&self.stamp, parts.len() as u32, done, names, &words);
            }
        })?;
        let mut names: Vec<String> = names.into_iter().collect();
        names.sort_unstable();
        Some(names)
    }

    /// Reads the game's own text in `entries`, and with `exe` the executable's:
    /// the paths whose hashes some entry has, and the words names are made of.
    fn harvest(&self, entries: &[Entry], exe: bool, cancelled: &AtomicBool, read: &(dyn Fn(u64) + Sync)) -> (HashSet<String>, HashSet<String>) {
        type Found = (HashSet<String>, HashSet<String>);
        // Only the names that hit an entry are kept, entry by entry: holding
        // every string of every payload took tens of GB with fully indexed archives.
        let hits = |strings: &HashSet<String>, keep: &mut HashSet<String>| {
            let mut c = Vec::new();
            for s in strings {
                path_candidates(s, &mut c);
                keep.extend(c.drain(..).filter(|p| self.hashes.binary_search(&rpf9::hash64(p)).is_ok()));
            }
        };
        let (mut keep, mut words) = entries
            .par_iter()
            .fold(Found::default, |(mut keep, mut words), e| {
                if cancelled.load(Ordering::Relaxed) {
                    return (keep, words);
                }
                let path = self.root.join(&self.files[e.file as usize]);
                if let Ok(data) = read_entry(&path, e.offset, e.stored, e.size, e.encoding.as_deref()) {
                    let mut s = HashSet::new();
                    printable_runs(&data, e.text, &mut s);
                    hits(&s, &mut keep);
                    if e.text {
                        words_in(&s, &mut words);
                    }
                }
                read(e.stored);
                (keep, words)
            })
            .reduce(Found::default, |mut a, b| {
                a.0.extend(b.0);
                a.1.extend(b.1);
                a
            });
        for e in std::fs::read_dir(&self.root).into_iter().flatten().flatten().filter(|_| exe) {
            let p = e.path();
            if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe"))
                && let Ok(b) = std::fs::read(&p)
            {
                let mut s = HashSet::new();
                printable_runs(&b, true, &mut s);
                hits(&s, &mut keep);
                words_in(&s, &mut words);
            }
        }
        (keep, words)
    }
}

/// Parts the reading is kept after: closing Chomp loses one part at most.
const PARTS: usize = 16;

/// Where a search that was stopped had got to, so it goes on from there.
#[derive(Default)]
struct Checkpoint {
    /// Parts of the reading done, then steps of [`namegen::generate`].
    parts: u32,
    steps: u32,
    names: HashSet<String>,
    words: HashSet<String>,
}

/// Between the names and the words of a [`Checkpoint`]; no path is written so.
const WORDS: &str = "# words";

fn checkpoint_file() -> Option<PathBuf> {
    // Not a `.txt`: every list in the folder is loaded as names.
    Some(file()?.with_file_name("harvest-progress.dat"))
}

impl Checkpoint {
    /// The one kept, if it is of the same game.
    fn load(stamp: &str) -> Option<Self> {
        Self::load_from(&checkpoint_file()?, stamp)
    }

    fn load_from(file: &Path, stamp: &str) -> Option<Self> {
        let text = std::fs::read_to_string(file).ok()?;
        let mut lines = text.lines();
        (lines.next()? == stamp).then_some(())?;
        let (parts, steps) = lines.next()?.strip_prefix("# at ")?.split_once(' ')?;
        let mut at = Checkpoint { parts: parts.parse().ok()?, steps: steps.parse().ok()?, ..Default::default() };
        for l in lines.by_ref() {
            if l == WORDS {
                break;
            }
            at.names.insert(l.to_string());
        }
        at.words.extend(lines.map(str::to_string));
        Some(at)
    }

    fn save(&self, stamp: &str) {
        Self::save_parts(stamp, self.parts, self.steps, &self.names, &self.words);
    }

    fn save_parts(stamp: &str, parts: u32, steps: u32, names: &HashSet<String>, words: &HashSet<String>) {
        if let Some(f) = checkpoint_file() {
            Self::save_to(&f, stamp, parts, steps, names, words);
        }
    }

    fn save_to(f: &Path, stamp: &str, parts: u32, steps: u32, names: &HashSet<String>, words: &HashSet<String>) {
        let mut text = format!("{stamp}\n# at {parts} {steps}\n");
        for n in names {
            text.push_str(n);
            text.push('\n');
        }
        text.push_str(WORDS);
        for w in words {
            text.push('\n');
            text.push_str(w);
        }
        let _ = write_whole(f, text.as_bytes());
    }
}

/// Whether the first line of `file` is `stamp`.
fn stamped(file: &Path, stamp: &str) -> bool {
    use std::io::{BufRead, BufReader};
    let Ok(f) = std::fs::File::open(file) else { return false };
    let mut first = String::new();
    BufReader::new(f).read_line(&mut first).is_ok() && first.trim_end() == stamp
}

/// Written whole or not at all: the stamp says the names are complete.
fn save(file: &Path, stamp: &str, names: &[String]) -> std::io::Result<()> {
    write_whole(file, format!("{stamp}\n{}\n", names.join("\n")).as_bytes())?;
    // The search is over: nothing to go on with.
    if let Some(f) = checkpoint_file() {
        let _ = std::fs::remove_file(f);
    }
    Ok(())
}

fn write_whole(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d)?;
    }
    let part = file.with_extension("part");
    std::fs::write(&part, bytes)?;
    std::fs::rename(&part, file)
}

/// Lets the other threads of the machine go first.
fn lower_priority() {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentThread() -> isize;
            fn SetThreadPriority(thread: isize, priority: i32) -> i32;
        }
        const LOWEST: i32 = -2;
        // SAFETY: the handle is of the calling thread and needs no closing.
        unsafe {
            SetThreadPriority(GetCurrentThread(), LOWEST);
        }
    }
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

    /// Names the entries with what their game's files tell, from the kept
    /// names or, the first time, by finding them.
    pub fn harvested_names(&mut self) {
        let job = Job::new(self);
        // Kept names were already applied as the index was read.
        if job.done() {
            return;
        }
        let mut names = Names::default();
        for n in job.run(&Progress::default()).unwrap_or_default() {
            names.add(&n);
        }
        self.apply_names(&names);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_names_under_their_stamp() {
        let dir = std::env::temp_dir().join(format!("chomp-names-test-{}", std::process::id()));
        let file = dir.join("harvest.txt");
        assert!(!stamped(&file, "# a"));
        save(&file, "# a", &["x/y".into(), "z".into()]).unwrap();
        assert!(stamped(&file, "# a") && !stamped(&file, "# b"));
        assert_eq!(Names::load(std::slice::from_ref(&dir)).len(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn goes_on_where_it_stopped() {
        let dir = std::env::temp_dir().join(format!("chomp-progress-test-{}", std::process::id()));
        let file = dir.join("harvest-progress.dat");
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<HashSet<String>>();
        Checkpoint::save_to(&file, "# a", 16, 3, &set(&["x/y", "z"]), &set(&["word_one"]));
        assert!(Checkpoint::load_from(&file, "# b").is_none());
        let at = Checkpoint::load_from(&file, "# a").unwrap();
        assert_eq!((at.parts, at.steps), (16, 3));
        assert_eq!((at.names, at.words), (set(&["x/y", "z"]), set(&["word_one"])));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn takes_paths_and_words_from_text() {
        let mut s = HashSet::new();
        printable_runs(b"\x01platform:/Data/Some_Thing.meta\0\x02", false, &mut s);
        let mut c = Vec::new();
        s.iter().for_each(|s| path_candidates(s, &mut c));
        for p in ["data/some_thing.meta", "some_thing.meta", "data", "data/some_thing"] {
            assert!(c.iter().any(|x| x == p), "{p}");
        }
        let mut w = HashSet::new();
        words_in(&s, &mut w);
        assert!(w.contains("some_thing"));
    }
}
