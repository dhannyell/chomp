//! Names for entries whose path is written nowhere in the game.
//!
//! An index keeps only hashes, and the game's text spells out less than half of
//! the paths behind them. The rest mostly follow the same conventions as the
//! names that are known: the same endings on other stems, the next number of a
//! series, one tile further on a grid. This module puts such names together and
//! keeps the ones an entry's 64-bit hash confirms, so a wrong guess never shows.
//!
//! Nothing here lists names: the stems, words and numbers come from the
//! installed game, and a convention that a game doesn't follow finds nothing.
//! The conventions in the tables below that no known name shows were learned
//! from Ahmed Walid's GTA6-StringsDatabase (MIT).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

use rayon::prelude::*;

use crate::rpf9::PathHash;

/// What goes before or after a whole name.
const AFFIXES: &[(&str, &str)] = &[
    // Level of detail and quality variants.
    ("hi@", ""),
    ("", "+hi"),
    ("", "+lo"),
    ("", "_hd"),
    ("", "_lod"),
    ("", "_slod"),
    ("", "_children"),
    ("", "_slod_children"),
    ("", "_slod1_children"),
    ("", "_slod2_children"),
    ("", "_slod3_children"),
    // Physics, navigation and scenario data made for a model or place.
    ("collision_", ""),
    ("clothsim_", ""),
    ("cover_", ""),
    ("spr_", ""),
    ("", "_interior_bounds"),
    ("", "_terrain_occluders"),
    ("", "_tileinfofile"),
    ("", "_materiallistfile"),
    // Vehicle records.
    ("veh_ps_", ""),
    ("", "/lights"),
    ("", "/handlinginfo"),
    ("", "/vehicleinfo"),
    ("", "/vehicleinfostr"),
    ("", "/hullinfo"),
    // Text and speech tables of a mission.
    ("", "au"),
    ("", "_ai_main"),
    ("", "_convlist"),
];

/// The same, followed by a number that counts up: the text before the name,
/// the text between it and the number, and the number's digits.
const SERIES: &[(&str, &str, usize)] = &[
    ("", "", 1),
    ("", "_", 1),
    ("", "_", 2),
    ("", "_", 3),
    ("", "-", 1),
    ("", "_lod", 1),
    ("", "_slod", 1),
    ("", "_strm_", 1),
    ("", "_children", 1),
    ("", "_slod_children", 1),
    ("", "_slod1_children", 1),
    ("", "_slod2_children", 1),
    ("", "_slod3_children", 1),
    ("", "_milo__", 1),
    ("", "_grime_light", 2),
    ("veh_ps_", "_", 2),
    ("hi@", "_", 1),
    ("clothsim_", "", 1),
    ("clothsim_", "", 3),
    ("clothsim_", "_", 2),
    ("clothsim_", "_", 3),
];

/// What a map square's placement files are called between its name and number.
const PLACEMENT: &[&str] = &["_instances", "_placement_instances", "_placement_slod"];
const PLACEMENT_RANGE: &[&str] = &["", "_med", "_long", "_near", "_far", "_very_far", "_horizon"];
const PLACEMENT_LEVEL: &[&str] = &["", "_hd", "_lod"];

/// What follows a map square's name and the name of something placed in it.
const PLACED: &[&str] = &[
    "",
    "_lod",
    "_slod",
    "_milo_",
    "_milo__lodlights",
    "_milo__distlodlights",
    "_lodlights_small",
    "_lodlights_medium",
    "_lodlights_large",
    "_distlodlights_small",
    "_distlodlights_medium",
    "_distlodlights_large",
];

/// Blocks of a map square by detail: the level and its farthest draw distance.
const BLOCKS: &[(&str, u32)] = &[("_hd_", 500), ("_lod_", 1100), ("_slod1_", 2400), ("_slod2_", 2400), ("_slod3_", 0), ("_slod4_", 0)];
/// Draw distances that are the same for a whole block go farther.
const FAR_BLOCK: u32 = 20_000;

/// How far a series that doesn't start near zero is followed.
const LONG_SERIES: u32 = 4096;

/// How the numbers of a grid cell are written after the grid's name.
const CELLS: &[[&str; 3]] = &[["[", "][", "]"], ["_", "_", ""]];
/// Cells looked at on each side of a grid.
const GRID: u32 = 420;

/// Map layers drawn per square, and their two parts.
const MAP_LAYERS: &[&str] = &["terrain", "water", "buildings", "routes", "reflections"];
const MAP_PARTS: &[&str] = &["", "_std", "_ind"];

/// How many stems and endings a round joins.
const STEMS: usize = 700_000;
const ENDS: usize = 6_000;
/// Stems past the commonest ones are joined only with the commonest endings.
const MAIN_STEMS: usize = 250_000;
const MAIN_ENDS: usize = 1_000;
/// Numbers tried past the last one found of a series.
const GAP: u32 = 24;

/// The hashes looked for.
struct Wanted {
    /// Most guesses miss. A small table turns most of those down without
    /// leaving the cache, and a larger one nearly all the others.
    near: Vec<u64>,
    far: Vec<u64>,
    sorted: Vec<u64>,
}

impl Wanted {
    const NEAR: u32 = 22;
    const FAR: u32 = 27;

    fn new(mut hashes: Vec<u64>) -> Self {
        hashes.sort_unstable();
        hashes.dedup();
        let mut near = vec![0u64; 1 << (Self::NEAR - 6)];
        let mut far = vec![0u64; 1 << (Self::FAR - 6)];
        for &h in &hashes {
            let (n, f) = Self::places(h);
            near[n >> 6] |= 1 << (n & 63);
            far[f >> 6] |= 1 << (f & 63);
        }
        Self { near, far, sorted: hashes }
    }

    /// Bits of a hash in the two tables, from its two ends.
    #[inline]
    fn places(h: u64) -> (usize, usize) {
        ((h >> (64 - Self::NEAR)) as usize, (h & ((1 << Self::FAR) - 1)) as usize)
    }

    #[inline]
    fn has(&self, h: u64) -> bool {
        let (n, f) = Self::places(h);
        self.near[n >> 6] >> (n & 63) & 1 == 1 && self.far[f >> 6] >> (f & 63) & 1 == 1 && self.sorted.binary_search(&h).is_ok()
    }
}

/// A name being put together. Text up to a mark is hashed once and shared by
/// everything tried after it.
struct Guess<'a> {
    wanted: &'a Wanted,
    /// Zeros follow the text, as the hash of its last block wants.
    text: [u8; ROOM],
    len: usize,
    hash: PathHash,
    found: Vec<String>,
}

/// Longest name put together, with a block to spare.
const ROOM: usize = 256 + 16;

#[derive(Clone, Copy)]
struct Mark(usize, PathHash);

impl<'a> Guess<'a> {
    fn new(wanted: &'a Wanted) -> Self {
        Self { wanted, text: [0; ROOM], len: 0, hash: PathHash::default(), found: Vec::new() }
    }

    fn start(&mut self, parts: &[&str]) -> Mark {
        self.back(Mark(0, PathHash::default()));
        for p in parts {
            self.push(p);
        }
        self.mark()
    }

    #[inline]
    fn push(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }

    /// Adds text; what doesn't fit is left out, and no entry is called that.
    #[inline]
    fn bytes(&mut self, b: &[u8]) {
        let b = &b[..b.len().min(ROOM - 16 - self.len)];
        self.text[self.len..self.len + b.len()].copy_from_slice(b);
        self.len += b.len();
    }

    /// `n` with at least `digits` digits.
    #[inline]
    fn number(&mut self, n: u32, digits: usize) {
        let mut d = [b'0'; 10];
        let (mut i, mut n) = (10, n);
        while n > 0 || i == 10 {
            i -= 1;
            d[i] = b'0' + (n % 10) as u8;
            n /= 10;
        }
        self.bytes(&d[i.min(10 - digits.min(10))..]);
    }

    fn mark(&mut self) -> Mark {
        self.hash.advance(&self.text[..self.len]);
        Mark(self.len, self.hash)
    }

    #[inline]
    fn back(&mut self, m: Mark) {
        if self.len > m.0 {
            self.text[m.0..self.len].fill(0);
        }
        self.len = m.0;
        self.hash = m.1;
    }

    /// Keeps the text if an entry has its hash.
    #[inline]
    fn check(&mut self) -> bool {
        let hit = self.wanted.has(self.hash.finish_padded(&self.text, self.len));
        if hit {
            self.found.push(String::from_utf8_lossy(&self.text[..self.len]).into_owned());
        }
        hit
    }

    #[inline]
    fn check_with(&mut self, m: Mark, s: &str) -> bool {
        self.back(m);
        self.push(s);
        self.check()
    }

    /// Counts up from `m` until `GAP` numbers in a row find nothing.
    fn series(&mut self, m: Mark, digits: usize) {
        let (mut n, mut last) = (0, 0);
        while n <= last + GAP {
            self.back(m);
            self.number(n, digits);
            if self.check() {
                last = n;
            }
            n += 1;
        }
    }
}

/// Runs `f` over `list` on every core and gathers what it finds.
fn sweep<T: Sync>(wanted: &Wanted, cancelled: &AtomicBool, list: &[T], f: impl Fn(&mut Guess, &T) + Sync) -> Vec<String> {
    list.par_iter()
        .fold(
            || Guess::new(wanted),
            |mut g, x| {
                if !cancelled.load(Ordering::Relaxed) {
                    f(&mut g, x);
                }
                g
            },
        )
        .map(|g| g.found)
        .reduce(Vec::new, |mut a, b| {
            a.extend(b);
            a
        })
}

/// Where a name can be cut: before each separator but a leading one.
fn cuts(name: &str) -> impl Iterator<Item = usize> + '_ {
    name.bytes().enumerate().filter(|&(i, c)| i > 0 && matches!(c, b'_' | b'/' | b'@' | b'+' | b'[')).map(|(i, _)| i)
}

/// The spans of digits in a name.
fn digit_runs(name: &str) -> Vec<(usize, usize)> {
    let b = name.as_bytes();
    let (mut runs, mut i) = (Vec::new(), 0);
    while i < b.len() {
        let s = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i > s {
            runs.push((s, i));
        }
        i += 1;
    }
    runs
}

/// Parts of names by how many names have them, commonest first.
fn by_use<'a>(parts: impl Iterator<Item = &'a str>, most: usize) -> Vec<&'a str> {
    let mut uses: HashMap<&str, u32> = HashMap::new();
    for p in parts {
        *uses.entry(p).or_default() += 1;
    }
    let mut list: Vec<(&str, u32)> = uses.into_iter().collect();
    list.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    list.truncate(most);
    list.into_iter().map(|p| p.0).collect()
}

/// Map squares ("n09_w01") split at the separator, as names spell them.
fn squares<'a>(names: impl Iterator<Item = &'a str>) -> Vec<(&'a str, &'a str)> {
    let axis = |s: &str, a: u8, b: u8| {
        let s = s.as_bytes();
        s.len() == 3 && (s[0] == a || s[0] == b) && s[1..].iter().all(u8::is_ascii_digit)
    };
    let mut found = HashSet::new();
    for n in names {
        let mut parts = n.split('_');
        if let (Some(x), Some(y)) = (parts.next(), parts.next()) {
            if axis(x, b'n', b's') && axis(y, b'e', b'w') {
                found.insert((x, y));
            }
        }
    }
    let mut v: Vec<_> = found.into_iter().collect();
    v.sort_unstable();
    v
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Folders,
    Conventions,
    Grids,
    Joins,
    Numbers,
    Letters,
    Words,
    Squares,
    Blocks,
}

/// The cheap steps that find most come first, and again after the others,
/// whose finds give them more to work with.
const PLAN: [Step; 13] = [
        Step::Folders,
        Step::Conventions,
        Step::Grids,
        Step::Squares,
        Step::Conventions,
        Step::Joins,
        Step::Numbers,
        Step::Letters,
        Step::Words,
        Step::Conventions,
        Step::Blocks,
        Step::Numbers,
        Step::Conventions,
];

/// How many steps [`generate`] takes.
pub const STEPS: u32 = PLAN.len() as u32;

/// Finds names for the entries `hashes` identify, from the lowercase `names`
/// already known and the `words` the game's text holds, starting at step
/// `from`. Returns all the names, those given included, or nothing if cancelled.
/// `step_done` is told each step done and the names found so far, so the work
/// can go on from there another time.
pub fn generate(
    hashes: Vec<u64>,
    mut names: HashSet<String>,
    extra: &HashSet<String>,
    from: u32,
    cancelled: &AtomicBool,
    step_done: &mut dyn FnMut(u32, &HashSet<String>),
) -> Option<HashSet<String>> {
    let wanted = Wanted::new(hashes);
    let trace = std::env::var_os("CHOMP_NAME_TRACE").is_some();
    let t = std::time::Instant::now();
    for (i, step) in PLAN.into_iter().enumerate().skip(from as usize) {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        let found = match step {
            Step::Conventions => sweep(&wanted, cancelled, &bases(&names, extra), |g, n| conventions(g, n)),
            Step::Grids => {
                let mut f = grids(&wanted, cancelled, &bases(&names, extra), extra);
                f.extend(plain_numbers(&wanted, cancelled));
                f.extend(map_squares(&wanted, cancelled, &squares(names.iter().map(String::as_str))));
                f
            }
            Step::Joins => joins(&wanted, cancelled, &names),
            Step::Numbers => {
                let list: Vec<&String> = names.iter().collect();
                sweep(&wanted, cancelled, &list, |g, n| renumber(g, n))
            }
            Step::Words => other_words(&wanted, cancelled, &names),
            Step::Folders => folders(&wanted, cancelled, &names, extra),
            Step::Letters => letters(&wanted, cancelled, &names),
            Step::Squares => placed(&wanted, cancelled, &names, &bases(&names, extra)),
            Step::Blocks => blocks(&wanted, cancelled, &names),
        };
        let had = names.len();
        names.extend(found);
        if trace {
            eprintln!("{step:?}: +{} at {:.1} s", names.len() - had, t.elapsed().as_secs_f32());
        }
        // A step cut short is done again.
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        step_done(i as u32 + 1, &names);
    }
    Some(names)
}

/// Whole names, their stems and single words: what conventions attach to.
fn bases<'a>(names: &'a HashSet<String>, extra: &'a HashSet<String>) -> Vec<&'a str> {
    let mut b: HashSet<&str> = names.iter().chain(extra).map(String::as_str).collect();
    for n in names {
        b.extend(cuts(n).map(|i| &n[..i]));
        b.extend(n.split(['_', '/', '@', '.', '+', '[', ']']).filter(|w| !w.is_empty()));
    }
    b.into_iter().collect()
}

fn conventions(g: &mut Guess, name: &str) {
    for (before, after) in AFFIXES {
        g.start(&[before, name, after]);
        g.check();
    }
    for &(before, after, digits) in SERIES {
        let m = g.start(&[before, name, after]);
        g.series(m, digits);
    }
    // Several groups of children tell themselves apart with a letter.
    for level in ["_", "_slod_", "_slod1_"] {
        let m = g.start(&[name, level]);
        for c in b'a'..=b'j' {
            g.back(m);
            g.bytes(&[c]);
            g.push("_children");
            let m = g.mark();
            if g.check() {
                g.series(m, 1);
            }
        }
    }
    if name.len() <= 48 {
        for a in PLACEMENT {
            for b in PLACEMENT_RANGE {
                for c in PLACEMENT_LEVEL {
                    let m = g.start(&[name, a, b, c, "_"]);
                    g.series(m, 1);
                }
            }
        }
    }
}

/// Every known stem with every known ending.
fn joins(wanted: &Wanted, cancelled: &AtomicBool, names: &HashSet<String>) -> Vec<String> {
    let stems = by_use(names.iter().flat_map(|n| cuts(n).map(|i| &n[..i]).chain(std::iter::once(n.as_str()))), STEMS);
    let ends = by_use(names.iter().flat_map(|n| cuts(n).map(|i| &n[i..])), ENDS);
    let ranked: Vec<(usize, &str)> = stems.into_iter().enumerate().collect();
    sweep(wanted, cancelled, &ranked, |g, (rank, stem)| {
        let m = g.start(&[stem]);
        let most = if *rank < MAIN_STEMS { ENDS } else { MAIN_ENDS };
        for e in ends.iter().take(most) {
            g.check_with(m, e);
        }
    })
}

/// Every word in every folder.
fn folders(wanted: &Wanted, cancelled: &AtomicBool, names: &HashSet<String>, words: &HashSet<String>) -> Vec<String> {
    let folders = by_use(names.iter().filter_map(|n| n.rfind('/').map(|i| &n[..=i])), 2_000);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    sweep(wanted, cancelled, &folders, |g, folder| {
        let m = g.start(&[folder]);
        for w in &words {
            g.check_with(m, w);
        }
    })
}

/// Series counted with letters, and then numbers: "x_a", "x_zb7".
fn letters(wanted: &Wanted, cancelled: &AtomicBool, names: &HashSet<String>) -> Vec<String> {
    let stems: HashSet<&str> = names
        .iter()
        .filter_map(|n| {
            let (stem, end) = n.rsplit_once('_')?;
            let letters = end.trim_end_matches(|c: char| c.is_ascii_digit());
            ((1..=2).contains(&letters.len()) && letters.bytes().all(|c| c.is_ascii_lowercase())).then_some(stem)
        })
        .collect();
    let stems: Vec<&str> = stems.into_iter().collect();
    sweep(wanted, cancelled, &stems, |g, stem| {
        let m = g.start(&[stem, "_"]);
        let one = (b'a'..=b'z').map(|c| [c, 0]);
        let two = (b'a'..=b'z').flat_map(|a| (b'a'..=b'z').map(move |b| [a, b]));
        for pair in one.chain(two) {
            g.back(m);
            g.bytes(if pair[1] == 0 { &pair[..1] } else { &pair });
            let m = g.mark();
            g.check();
            g.series(m, 1);
        }
    })
}

/// The map squares and districts that have placement files.
fn places(names: &HashSet<String>) -> Vec<&str> {
    let mut stems: HashSet<&str> = HashSet::new();
    for n in names {
        if let Some(i) = PLACEMENT.iter().chain(&["_strm_", "_occl"]).filter_map(|p| n.find(p)).min() {
            stems.insert(&n[..i]);
        }
        // The catalog of a district places what spans several squares.
        let last = n.rsplit('/').next().unwrap_or(n);
        if let Some(district) = last.strip_suffix("_metadata") {
            stems.insert(last);
            stems.insert(district);
        }
    }
    let mut v: Vec<&str> = stems.into_iter().filter(|s| !s.is_empty() && s.len() <= 32).collect();
    v.sort_unstable();
    v
}

/// Things that stand in a map square, called by the square and their own name.
fn placed(wanted: &Wanted, cancelled: &AtomicBool, names: &HashSet<String>, bases: &[&str]) -> Vec<String> {
    let things: Vec<&str> = bases.iter().copied().filter(|b| (4..=48).contains(&b.len())).collect();
    // Terrain squares, called by their coordinates, hold only terrain.
    let terrain: HashSet<String> = squares(names.iter().map(String::as_str)).into_iter().map(|(x, y)| format!("{x}_{y}")).collect();
    let places: Vec<&str> = places(names).into_iter().filter(|p| p.len() <= 12 && !terrain.contains(*p)).collect();
    sweep(wanted, cancelled, &places, |g, place| {
        for (between, tell) in [("_", &["_lod", "_distlodlights_small"][..]), ("_interior_", &["_milo_"][..])] {
            let m = g.start(&[place, between]);
            for t in &things {
                g.back(m);
                g.push(t);
                let m = g.mark();
                // One of these is there whenever the rest are.
                let mut any = false;
                for after in tell {
                    any |= g.check_with(m, after);
                }
                if any {
                    for after in PLACED {
                        g.check_with(m, after);
                    }
                }
            }
        }
    })
}

/// The same names with one word changed for a common one.
fn other_words(wanted: &Wanted, cancelled: &AtomicBool, names: &HashSet<String>) -> Vec<String> {
    let common = by_use(names.iter().flat_map(|n| n.split('_')).filter(|w| !w.is_empty()), 250);
    let list: Vec<&String> = names.iter().collect();
    sweep(wanted, cancelled, &list, |g, n| {
        let mut at = 0;
        for part in n.split('_') {
            let end = at + part.len();
            let m = g.start(&[&n[..at]]);
            for w in &common {
                g.back(m);
                g.push(w);
                g.push(&n[end..]);
                g.check();
            }
            at = end + 1;
        }
    })
}

/// The same name with another number, or with a letter after one.
fn renumber(g: &mut Guess, name: &str) {
    for (s, e) in digit_runs(name) {
        let digits = e - s;
        let most = if digits >= 3 { 1000 } else { 130 };
        let m = g.start(&[&name[..s]]);
        for n in 0..most {
            g.back(m);
            g.number(n, digits);
            g.push(&name[e..]);
            g.check();
        }
        let m = g.start(&[&name[..e]]);
        let rest = &name[e..];
        // "02b" stands where "02" does, and the other way round.
        let b = rest.as_bytes();
        let letter = b.first().is_some_and(u8::is_ascii_lowercase) && b.get(1).is_none_or(|c| *c == b'_');
        let rest = if letter { &rest[1..] } else { rest };
        g.check_with(m, rest);
        for c in b'a'..=b'z' {
            g.back(m);
            g.bytes(&[c]);
            g.push(rest);
            g.check();
        }
    }
}

/// A grid: the text before its cells, and how they are written.
type Head = (String, [&'static str; 3]);

fn cell(g: &mut Guess, m: Mark, [a, b, c]: [&str; 3], x: u32, y: u32) -> bool {
    g.back(m);
    g.push(a);
    g.number(x, 1);
    g.push(b);
    g.number(y, 1);
    g.push(c);
    g.check()
}

/// Looks at few enough cells to ask it of every name.
fn sample(g: &mut Guess, m: Mark, form: [&str; 3]) {
    // Cells an odd step apart fall on every row and column.
    let _ = (1..6).any(|i| cell(g, m, form, i, i)) || (0..GRID * GRID).step_by(199).any(|i| cell(g, m, form, i / GRID, i % GRID));
}

/// The grids some cells belong to.
fn heads_of(cells: Vec<String>) -> HashSet<Head> {
    let mut heads = HashSet::new();
    for n in cells {
        for form in CELLS {
            let head = n.strip_suffix(form[2]).and_then(|t| t.rsplit_once(form[1])).and_then(|t| t.0.rsplit_once(form[0]));
            if let Some((h, _)) = head {
                heads.insert((h.to_string(), *form));
            }
        }
    }
    heads
}

/// Names that are a place on a grid. A thin sample of the cells tells which
/// names are grids; only those are gone through whole.
fn grids(wanted: &Wanted, cancelled: &AtomicBool, bases: &[&str], words: &HashSet<String>) -> Vec<String> {
    // A grid is called by a plain word or two.
    let plain: Vec<&str> = bases.iter().copied().filter(|b| b.len() <= 24 && b.bytes().all(|c| c.is_ascii_lowercase() || c == b'_')).collect();
    let heads = heads_of(sweep(wanted, cancelled, &plain, |g, b| {
        for form in CELLS {
            // A folder is in the plural, what it holds isn't.
            for b in [Some(*b), b.strip_suffix('s')].into_iter().flatten() {
                let m = g.start(&[b]);
                sample(g, m, *form);
            }
        }
        // A folder of tiles: "folder/tile_3_4".
        let m = g.start(&[b, "/tile"]);
        sample(g, m, CELLS[1]);
    }));
    let rows: Vec<(&Head, u32)> = heads.iter().flat_map(|h| (0..GRID).map(move |x| (h, x))).collect();
    let mut found = sweep(wanted, cancelled, &rows, |g, ((head, form), x)| {
        let m = g.start(&[head]);
        for y in 0..GRID {
            cell(g, m, *form, *x, y);
        }
    });
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let versions = states(wanted, cancelled, &words, &found);
    // The same states change the map's regions.
    let mut heads: HashSet<&str> = plain.iter().copied().collect();
    heads.extend(versions.iter().filter_map(|n| n.split_once('[')).filter_map(|n| n.0.rsplit_once('_')).map(|n| n.0));
    let heads: Vec<&str> = heads.into_iter().collect();
    found.extend(regions(wanted, cancelled, &heads));
    found.extend(long_series(wanted, cancelled, &plain));
    found.extend(versions);
    found
}

/// Cells have more versions, for other states of the map, with the state's
/// name in front. A state changes a few cells side by side, so some of every
/// few cells tell which words are states.
fn states(wanted: &Wanted, cancelled: &AtomicBool, words: &[&str], cells: &[String]) -> Vec<String> {
    let mut cells: Vec<&str> = cells.iter().filter(|c| c.ends_with(CELLS[0][2])).map(String::as_str).collect();
    cells.sort_unstable();
    let hits = sweep(wanted, cancelled, words, |g, w| {
        let m = g.start(&[w, "_"]);
        let _ = cells.iter().step_by(7).any(|c| g.check_with(m, c));
    });
    let states: HashSet<&str> = hits.iter().filter_map(|n| n.split_once('[')).filter_map(|n| n.0.rsplit_once('_')).map(|n| n.0).collect();
    let states: Vec<&str> = states.into_iter().collect();
    sweep(wanted, cancelled, &states, |g, s| {
        let m = g.start(&[s, "_"]);
        for c in &cells {
            g.check_with(m, c);
        }
    })
}

/// Series that start anywhere: a thin sample tells which names have one.
fn long_series(wanted: &Wanted, cancelled: &AtomicBool, bases: &[&str]) -> Vec<String> {
    let hits = sweep(wanted, cancelled, bases, |g, b| {
        for between in ["", "_", "-"] {
            let m = g.start(&[b, between]);
            let _ = (0..LONG_SERIES).step_by(13).any(|n| {
                g.back(m);
                g.number(n, 1);
                g.check()
            });
        }
    });
    let heads: HashSet<&str> = hits.iter().map(|n| n.trim_end_matches(|c: char| c.is_ascii_digit())).collect();
    let heads: Vec<&str> = heads.into_iter().collect();
    sweep(wanted, cancelled, &heads, |g, head| {
        let m = g.start(&[head]);
        for n in 0..LONG_SERIES {
            g.back(m);
            g.number(n, 1);
            g.check();
        }
    })
}

/// Regions around the map's middle; a negative coordinate has an "n".
fn regions(wanted: &Wanted, cancelled: &AtomicBool, bases: &[&str]) -> Vec<String> {
    const SIDE: i32 = 130;
    let signed = |g: &mut Guess, v: i32| {
        if v < 0 {
            g.push("n");
        }
        g.number(v.unsigned_abs(), 1);
    };
    let region = |g: &mut Guess, m: Mark, x: i32, y: i32| {
        g.back(m);
        signed(g, x);
        g.push("_");
        signed(g, y);
        g.push("_v0");
        g.check()
    };
    let hits = sweep(wanted, cancelled, bases, |g, b| {
        for kind in ["_region_", "_occ_region_", "_tide_region_"] {
            let m = g.start(&[b, kind]);
            let _ = (0..4 * SIDE * SIDE).step_by(31).any(|i| region(g, m, i / (2 * SIDE) - SIDE, i % (2 * SIDE) - SIDE));
        }
        if b.len() <= 12 {
            let m = g.start(&[b, "_regions_"]);
            for group in 0..12 {
                g.back(m);
                g.number(group, 1);
                g.push("_");
                let m = g.mark();
                let some = (0..1000).step_by(37).any(|n| {
                    g.back(m);
                    g.number(n, 1);
                    g.check()
                });
                for n in 0..if some { 1000 } else { 0 } {
                    g.back(m);
                    g.number(n, 1);
                    g.check();
                }
            }
        }
    });
    const CUT: &str = "_region_";
    let heads: HashSet<&str> = hits.iter().filter(|n| n.ends_with("_v0")).filter_map(|n| n.rfind(CUT).map(|i| &n[..i + CUT.len()])).collect();
    let rows: Vec<(&str, i32)> = heads.iter().flat_map(|h| (-SIDE..SIDE).map(move |x| (*h, x))).collect();
    let mut found = sweep(wanted, cancelled, &rows, |g, (h, x)| {
        let m = g.start(&[h]);
        for y in -SIDE..SIDE {
            region(g, m, *x, y);
        }
    });
    found.extend(hits);
    found
}

/// Some entries are called by a 32-bit number in decimal. There are few enough
/// of those to try them all.
fn plain_numbers(wanted: &Wanted, cancelled: &AtomicBool) -> Vec<String> {
    const EACH: u32 = 1 << 16;
    let high: Vec<u32> = (0..EACH).collect();
    sweep(wanted, cancelled, &high, |g, high| {
        for low in 0..EACH {
            g.start(&[]);
            g.number(high << 16 | low, 1);
            g.check();
        }
    })
}

/// The interface map's drawables, a layer of a square each.
fn map_squares(wanted: &Wanted, cancelled: &AtomicBool, squares: &[(&str, &str)]) -> Vec<String> {
    sweep(wanted, cancelled, squares, |g, (x, y)| {
        for layer in MAP_LAYERS {
            for part in MAP_PARTS {
                let m = g.start(&["minimap_", x, y, "_3d01_", layer, part]);
                g.check();
                g.series(m, 1);
            }
        }
    })
}

/// A place's contents split into blocks: the level of detail, the block's
/// number and the two draw distances it is for, the second never less than the
/// first. The blocks of a place are counted once for all levels, from the
/// finest down, so each number is in one name and the first one missing ends it.
fn blocks(wanted: &Wanted, cancelled: &AtomicBool, names: &HashSet<String>) -> Vec<String> {
    let mut stems: HashSet<String> = places(names).into_iter().map(str::to_string).collect();
    let more: Vec<String> = stems.iter().flat_map(|s| ["_placement", "_occl", "_spline_placement_placement"].map(|e| format!("{s}{e}"))).collect();
    stems.extend(more);
    let stems: Vec<String> = stems.into_iter().collect();
    sweep(wanted, cancelled, &stems, |g, stem| {
        let mut from = 0;
        for i in 0.. {
            // The first one is of the finest level; a district's catalog, which
            // only has what is seen from far, starts at a coarse one.
            let (from_here, to) = match i {
                0 if stem.ends_with("_metadata") => (3, BLOCKS.len()),
                0 => (0, 1),
                _ => (from, BLOCKS.len()),
            };
            match (from_here..to).find(|&l| !cancelled.load(Ordering::Relaxed) && block(g, stem, l, i)) {
                Some(level) => from = level,
                None => break,
            }
        }
    })
}

/// Finds block `i` of a place in a level of detail.
fn block(g: &mut Guess, stem: &str, level: usize, i: u32) -> bool {
    let (level, far) = BLOCKS[level];
    let m = g.start(&[stem, level]);
    g.back(m);
    g.number(i, 1);
    g.push("_");
    let m = g.mark();
    let mut pair = |near: u32, last: std::ops::RangeInclusive<u32>| {
        g.back(m);
        g.number(near, 1);
        g.push("_");
        let m = g.mark();
        last.into_iter().any(|last| {
            g.back(m);
            g.number(last, 1);
            g.check()
        })
    };
    (0..=FAR_BLOCK).any(|d| pair(d, d..=d)) || (1..far).any(|near| pair(near, near + 1..=near + near / 2 + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpf9::hash64;

    /// What the conventions and grids find of `hidden`, knowing the rest.
    fn find(known: &[&str], hidden: &[&str]) -> Vec<String> {
        let wanted = Wanted::new(hidden.iter().map(|n| hash64(n)).collect());
        let go = AtomicBool::new(false);
        let names: HashSet<String> = known.iter().map(|s| s.to_string()).collect();
        let none = HashSet::new();
        let bases = bases(&names, &none);
        let mut f = sweep(&wanted, &go, &bases, |g, n| {
            conventions(g, n);
            renumber(g, n);
        });
        f.extend(grids(&wanted, &go, &bases, &names));
        f.extend(map_squares(&wanted, &go, &squares(names.iter().map(String::as_str))));
        f.extend(joins(&wanted, &go, &names));
        f.sort();
        f.dedup();
        f
    }

    fn sorted(names: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = names.iter().map(|s| s.to_string()).collect();
        v.sort();
        v
    }

    #[test]
    fn follows_conventions_and_series() {
        let hidden = ["ab_01_instances_med_hd_7", "ab_01_slod1_children3", "collision_door_a", "door_a+hi", "car/lights", "hi@ab_01_9", "ab_77_x", "door_x"];
        assert_eq!(find(&["ab_01_x", "door_a", "car"], &hidden), sorted(&hidden));
    }

    #[test]
    fn walks_whole_grids() {
        // The first of each grid is one the sample looks at.
        let hidden = [
            "mesh[3][3]",
            "mesh[400][17]",
            "open_mesh[3][3]",
            "open_mesh[400][17]",
            "far_region_n130_n130_v0",
            "far_region_n4_12_v0",
            "minimap_n01w02_3d01_water_std4",
        ];
        assert_eq!(find(&["open", "mesh", "far", "n01_w02"], &hidden), sorted(&hidden));
    }

    #[test]
    fn keeps_only_what_an_entry_confirms() {
        assert!(find(&["ab_01_x", "door_a", "car"], &[]).is_empty());
    }

    #[test]
    fn writes_numbers_with_their_digits() {
        let w = Wanted::new(Vec::new());
        let mut g = Guess::new(&w);
        for (n, digits, s) in [(0, 1, "0"), (7, 3, "007"), (1204, 2, "1204"), (u32::MAX, 1, "4294967295")] {
            g.start(&[]);
            g.number(n, digits);
            assert_eq!(&g.text[..g.len], s.as_bytes());
        }
    }
}
