//! The text inside the entries, for searching by content: the localized
//! strings (with their keys), text and XML files, binary XML converted, and
//! the readable runs of other data. Built off the UI thread and kept on disk
//! per archive file (`%LOCALAPPDATA%\chomp\text`), so only a file that
//! changed is read again.
//!
//! The search is a case-insensitive (ASCII) substring match over every line
//! held in memory: all the words of the query in one line.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use rayon::prelude::*;

use crate::{EntryEncoding, Index, Kind, loctext, rbf, read_entry as read_payload};

const VERSION: u32 = 2;
/// Data payloads read for text, at most; the strings tables are read whole.
const LIMIT: u64 = 4 << 20;
const LOC_LIMIT: u64 = 64 << 20;
/// Longest line kept, in bytes, and most lines an entry gives.
const LINE: usize = 1000;
const LINES: usize = 200_000;

#[derive(Clone, Copy, PartialEq)]
enum Source {
    Strings,
    Data,
}

struct Entry {
    item: u32,
    offset: u64,
    stored: u64,
    size: u64,
    source: Source,
    encoding: Option<std::sync::Arc<EntryEncoding>>,
}

/// One archive file's share of the job.
struct Part {
    file: PathBuf,
    stamp: String,
    entries: Vec<Entry>,
}

/// What building the index needs of the catalog, so the catalog can go.
pub struct Job {
    parts: Vec<Part>,
    cache: Option<PathBuf>,
    /// Entries read so far (cached ones count at once), and in all.
    pub done: std::sync::Arc<AtomicUsize>,
    pub total: usize,
}

/// The languages of `data/lang/<language>_…` archives; `None` for another archive.
pub fn language_of(archive_path: &str) -> Option<&str> {
    let rest = &archive_path[archive_path.find("data/lang/")? + "data/lang/".len()..];
    let name = rest.split('/').next()?;
    Some(name.split('_').next().unwrap_or(name))
}

fn skipped_format(format: &str) -> bool {
    // Compiled resources are structures, not text (the strings tables aside).
    format.contains("resource") || format.contains("heightmap")
}

impl Job {
    /// `languages`: which `data/lang` languages to read ("american", "brazilian"…);
    /// empty reads all. The language is only read from the archive's path: when
    /// no archive is in one of `languages` (another layout, other names), all are read.
    pub fn new(ix: &Index, languages: &[String]) -> Self {
        let present: std::collections::HashSet<&str> = ix.archives.iter().filter_map(|a| language_of(&a.path)).collect();
        let languages: Vec<&String> = languages.iter().filter(|l| present.contains(l.as_str())).collect();
        let mut by_file: Vec<Vec<Entry>> = (0..ix.files.len()).map(|_| Vec::new()).collect();
        for (k, i) in ix.items.iter().enumerate() {
            let archive = &ix.archives[i.archive as usize].path;
            let strings = i.format.contains("localized text");
            if let Some(lang) = language_of(archive) {
                if !languages.is_empty() && !languages.iter().any(|l| *l == lang) {
                    continue;
                }
            }
            let source = if strings && i.size <= LOC_LIMIT {
                Source::Strings
            } else if matches!(i.kind, Kind::Data) && i.size <= LIMIT && !skipped_format(&i.format) {
                Source::Data
            } else {
                continue;
            };
            by_file[i.file as usize].push(Entry {
                item: k as u32, offset: i.offset, stored: i.stored, size: i.size, source, encoding: i.encoding.clone(),
            });
        }
        let parts: Vec<Part> = by_file
            .into_iter()
            .enumerate()
            .filter(|(_, e)| !e.is_empty())
            .map(|(f, entries)| {
                let file = ix.root.join(&ix.files[f]);
                let (len, modified) = std::fs::metadata(&file)
                    .map(|m| (m.len(), m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())))
                    .unwrap_or_default();
                let mix = entries.iter().fold(0u64, |a, e| a.rotate_left(7) ^ e.offset ^ (e.size << 1) ^ (e.source as u64));
                let stamp = format!(
                    "chomp text v{VERSION} file={} len={len} modified={modified} entries={} first={} mix={mix:016x}",
                    ix.files[f].display(),
                    entries.len(),
                    entries[0].item
                );
                Part { file, stamp, entries }
            })
            .collect();
        let total = parts.iter().map(|p| p.entries.len()).sum();
        let cache = std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("chomp").join("text"));
        Job { parts, cache, done: Default::default(), total }
    }

    /// The index, each file from its cache when the cache matches, else read (and cached).
    pub fn run(self) -> TextIndex {
        let done = &self.done;
        let cache = self.cache.as_deref();
        let parts: Vec<Vec<(u32, Vec<(u32, String)>)>> = self
            .parts
            .par_iter()
            .map(|p| {
                let at = cache.map(|d| d.join(cache_name(&p.file)));
                if let Some(rows) = at.as_deref().and_then(|f| load(f, &p.stamp)) {
                    done.fetch_add(p.entries.len(), Ordering::Relaxed);
                    return rows;
                }
                let rows: Vec<(u32, Vec<(u32, String)>)> = p
                    .entries
                    .par_iter()
                    .filter_map(|e| {
                        let lines = read_entry(&p.file, e);
                        done.fetch_add(1, Ordering::Relaxed);
                        (!lines.is_empty()).then_some((e.item, lines))
                    })
                    .collect();
                if let Some(f) = &at {
                    let _ = save(f, &p.stamp, &rows);
                }
                rows
            })
            .collect();
        let mut ix = TextIndex::default();
        let mut rows: Vec<(u32, Vec<(u32, String)>)> = parts.into_iter().flatten().collect();
        rows.sort_unstable_by_key(|r| r.0);
        for (item, lines) in rows {
            for (key, text) in lines {
                ix.push(item, key, &text);
            }
        }
        ix.lower = ix.text.to_ascii_lowercase();
        ix
    }
}

fn cache_name(file: &Path) -> String {
    let s: String = file.display().to_string().chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '_' }).collect();
    format!("{}.bin", s.trim_start_matches('_'))
}

/// The lines of one entry: (key, text), the key 0 outside the strings tables.
fn read_entry(file: &Path, e: &Entry) -> Vec<(u32, String)> {
    let Ok(b) = read_payload(file, e.offset, e.stored, e.size, e.encoding.as_deref()) else { return Vec::new() };
    if e.source == Source::Strings {
        if let Some(entries) = loctext::parse(&b) {
            return entries.into_iter().take(LINES).map(|x| (x.key, clip(&x.text.replace(['\n', '\r'], " ")))).filter(|l| !l.1.is_empty()).collect();
        }
    }
    text_of(&b).into_iter().take(LINES).map(|l| (0, l)).collect()
}

/// The text a payload carries: its lines when it is text (or binary XML),
/// else its readable runs when they make up a good part of it.
pub fn text_of(b: &[u8]) -> Vec<String> {
    if rbf::is_rbf(b) {
        return match rbf::to_xml(b) {
            Ok(x) => lines(x.as_bytes()),
            Err(_) => Vec::new(),
        };
    }
    if is_text(b) {
        return lines(b);
    }
    let s = String::from_utf8_lossy(b);
    let mut runs = Vec::new();
    let mut covered = 0;
    for run in s.split(|c: char| c.is_control() || c == '\u{fffd}') {
        let run = run.trim();
        if wordy(run) {
            covered += run.len();
            runs.push(clip(run));
        }
    }
    if b.is_empty() || covered * 100 < b.len() * 10 || runs.len() < 3 {
        return Vec::new();
    }
    runs
}

/// Whether the start of `b` reads as text.
pub fn is_text(b: &[u8]) -> bool {
    let b = b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(b);
    let head = &b[..b.len().min(4096)];
    let printable = head.iter().filter(|&&c| c >= 0x20 || c == b'\n' || c == b'\r' || c == b'\t').count();
    !head.is_empty() && printable * 100 >= head.len() * 97
}

fn lines(b: &[u8]) -> Vec<String> {
    let b = b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(b);
    String::from_utf8_lossy(b).lines().map(str::trim).filter(|l| !l.is_empty()).map(clip).collect()
}

fn clip(s: &str) -> String {
    let s = s.replace('\t', " ");
    if s.len() <= LINE {
        return s;
    }
    let mut end = LINE;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// Reads like words or a name, not like bytes that happen to be printable.
pub fn wordy(run: &str) -> bool {
    let n = run.chars().count();
    let letters: Vec<char> = run.chars().filter(|c| c.is_alphabetic()).collect();
    let mut distinct: Vec<char> = run.chars().collect();
    distinct.sort_unstable();
    distinct.dedup();
    if n < 4 || distinct.len() < 3 || letters.len() * 2 < n {
        return false;
    }
    let vowels = letters.iter().filter(|c| "aeiouyáéíóúâêôãõàAEIOUYÁÉÍÓÚÂÊÔÃÕÀ".contains(**c)).count();
    let plausible = (20..=70).contains(&(vowels * 100 / letters.len().max(1)));
    // Mixed case after the first letter ("HmHFjn") is how noise looks.
    let tail: Vec<char> = letters.iter().skip(1).copied().collect();
    let one_case = tail.iter().all(|c| c.is_lowercase()) || tail.iter().all(|c| c.is_uppercase());
    let separated = run.contains(|c: char| c.is_whitespace() || "_/.@:-".contains(c));
    plausible && (separated || (one_case && n >= 5))
}

fn load(file: &Path, stamp: &str) -> Option<Vec<(u32, Vec<(u32, String)>)>> {
    let b = std::fs::read(file).ok()?;
    let nl = b.iter().position(|&c| c == b'\n')?;
    if &b[..nl] != stamp.as_bytes() {
        return None;
    }
    let mut raw = Vec::new();
    flate2::read::ZlibDecoder::new(&b[nl + 1..]).read_to_end(&mut raw).ok()?;
    let mut o = 0;
    let u32_next = |o: &mut usize| -> Option<u32> {
        let v = u32::from_le_bytes(raw.get(*o..*o + 4)?.try_into().ok()?);
        *o += 4;
        Some(v)
    };
    let mut rows = Vec::new();
    while o < raw.len() {
        let item = u32_next(&mut o)?;
        let n = u32_next(&mut o)? as usize;
        let mut lines = Vec::with_capacity(n.min(LINES));
        for _ in 0..n {
            let key = u32_next(&mut o)?;
            let len = u32_next(&mut o)? as usize;
            let s = String::from_utf8(raw.get(o..o + len)?.to_vec()).ok()?;
            o += len;
            lines.push((key, s));
        }
        rows.push((item, lines));
    }
    Some(rows)
}

fn save(file: &Path, stamp: &str, rows: &[(u32, Vec<(u32, String)>)]) -> std::io::Result<()> {
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    for (item, lines) in rows {
        z.write_all(&item.to_le_bytes())?;
        z.write_all(&(lines.len() as u32).to_le_bytes())?;
        for (key, s) in lines {
            z.write_all(&key.to_le_bytes())?;
            z.write_all(&(s.len() as u32).to_le_bytes())?;
            z.write_all(s.as_bytes())?;
        }
    }
    let mut out = format!("{stamp}\n").into_bytes();
    out.extend(z.finish()?);
    // Written beside and renamed, so a reader never sees half a file.
    let tmp = file.with_extension("tmp");
    std::fs::write(&tmp, out)?;
    std::fs::rename(tmp, file)
}

/// Every line found, grouped by entry (in item order).
#[derive(Default)]
pub struct TextIndex {
    text: Vec<u8>,
    /// `text` with ASCII letters lowered: what the search reads.
    lower: Vec<u8>,
    /// Where each line starts in `text`; each ends with a `\n`.
    starts: Vec<u32>,
    items: Vec<u32>,
    keys: Vec<u32>,
}

/// One line the search found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Hit {
    pub item: u32,
    pub line: u32,
}

impl TextIndex {
    fn push(&mut self, item: u32, key: u32, line: &str) {
        self.starts.push(self.text.len() as u32);
        self.items.push(item);
        self.keys.push(key);
        self.text.extend(line.bytes().map(|c| if c == b'\n' { b' ' } else { c }));
        self.text.push(b'\n');
    }

    pub fn lines(&self) -> usize {
        self.starts.len()
    }

    /// Entries with at least one line.
    pub fn entries(&self) -> usize {
        self.items.windows(2).filter(|w| w[0] != w[1]).count() + usize::from(!self.items.is_empty())
    }

    pub fn bytes(&self) -> usize {
        self.text.len()
    }

    fn span(&self, line: usize) -> std::ops::Range<usize> {
        let start = self.starts[line] as usize;
        let end = self.starts.get(line + 1).map_or(self.text.len(), |&s| s as usize) - 1;
        start..end
    }

    pub fn line(&self, line: u32) -> &str {
        std::str::from_utf8(&self.text[self.span(line as usize)]).unwrap_or("")
    }

    /// The strings table key of the line, if it comes from one.
    pub fn key(&self, line: u32) -> Option<u32> {
        Some(self.keys[line as usize]).filter(|&k| k != 0)
    }

    pub fn item(&self, line: u32) -> u32 {
        self.items[line as usize]
    }

    /// The lines of `item`.
    pub fn lines_of(&self, item: u32) -> std::ops::Range<u32> {
        let a = self.items.partition_point(|&i| i < item);
        let b = self.items.partition_point(|&i| i <= item);
        a as u32..b as u32
    }

    /// The lines holding every word (ASCII case ignored), in order.
    pub fn search(&self, words: &[String]) -> Vec<Hit> {
        let words: Vec<Vec<u8>> = words.iter().map(|w| w.as_bytes().to_ascii_lowercase()).filter(|w| !w.is_empty()).collect();
        let Some(needle) = words.iter().max_by_key(|w| w.len()) else { return Vec::new() };
        let finder = memchr::memmem::Finder::new(needle);
        let others: Vec<memchr::memmem::Finder> = words.iter().filter(|w| *w != needle).map(|w| memchr::memmem::Finder::new(w)).collect();
        // Pieces of about 4 MB, cut at line ends, searched in parallel.
        let mut cuts = vec![0usize];
        let mut at = 0;
        while at < self.lower.len() {
            let next = (at + (4 << 20)).min(self.lower.len());
            let end = self.lower[next..].iter().position(|&c| c == b'\n').map_or(self.lower.len(), |p| next + p + 1);
            cuts.push(end);
            at = end;
        }
        let mut hits: Vec<Hit> = cuts
            .par_windows(2)
            .flat_map_iter(|w| {
                let (from, to) = (w[0], w[1]);
                let mut out = Vec::new();
                let mut last = usize::MAX;
                for p in finder.find_iter(&self.lower[from..to]) {
                    let line = self.starts.partition_point(|&s| s as usize <= from + p) - 1;
                    if line == last {
                        continue;
                    }
                    last = line;
                    let span = &self.lower[self.span(line)];
                    if others.iter().all(|f| f.find(span).is_some()) {
                        out.push(Hit { item: self.items[line], line: line as u32 });
                    }
                }
                out
            })
            .collect();
        hits.sort_unstable();
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(lines: &[(u32, u32, &str)]) -> TextIndex {
        let mut ix = TextIndex::default();
        for &(item, key, s) in lines {
            ix.push(item, key, s);
        }
        ix.lower = ix.text.to_ascii_lowercase();
        ix
    }

    #[test]
    fn every_word_in_one_line() {
        let ix = index(&[(3, 0x11, "Suspect is driving a bus in Peacock Bay."), (3, 0x12, "Peacock"), (9, 0, "<Item>bay suspect</Item>")]);
        assert_eq!(ix.search(&["peacock".into(), "SUSPECT".into()]), vec![Hit { item: 3, line: 0 }]);
        assert_eq!(ix.search(&["bay".into()]).len(), 2);
        assert_eq!(ix.key(0), Some(0x11));
        assert_eq!(ix.key(2), None);
        assert_eq!(ix.line(2), "<Item>bay suspect</Item>");
        assert_eq!(ix.lines_of(3), 0..2);
        assert_eq!(ix.entries(), 2);
        assert!(ix.search(&["nothing".into()]).is_empty());
    }

    #[test]
    fn languages_from_archive_paths() {
        assert_eq!(language_of("data.rpf/data/lang/brazilian_final"), Some("brazilian"));
        assert_eq!(language_of("pack/story000/story000.rpf/data/lang/american_story000"), Some("american"));
        assert_eq!(language_of("audio.rpf/sfx/core.policescanner"), None);
    }

    #[test]
    fn cache_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("x.bin");
        let rows = vec![(4u32, vec![(7u32, "Olá, mundo".to_string()), (0, "b".into())])];
        save(&f, "stamp", &rows).unwrap();
        assert_eq!(load(&f, "stamp"), Some(rows));
        assert_eq!(load(&f, "other"), None);
    }

    #[test]
    fn text_of_binaries_and_text() {
        assert_eq!(text_of(b"first line\r\n\r\n  second\n"), vec!["first line".to_string(), "second".into()]);
        assert!(text_of(&[0u8, 1, 2, 3, 4, 5]).is_empty());
    }
}
