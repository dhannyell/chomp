//! How much of what is worn under a garment is seen through it, over every
//! character and outfit: a rule for clothes is judged by the whole, not by
//! the few one looks at.

use super::*;
use chomp_vfs::mesh::Mesh;
use glam::Vec3;
use rayon::prelude::*;
use std::sync::Mutex;

use cloth_seen::PIXEL;

/// How far under what is seen a garment that should be over it counts.
const DEEP: f32 = 0.03;
/// As stored, and as shown.
pub const WAYS: usize = 2;

/// Milliseconds spent on holding clothes.
static HELD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Off unless a test asks: then the figures of each outfit go here.
static FIGURES: Mutex<Option<Vec<[Figure; WAYS]>>> = Mutex::new(None);

#[derive(Clone, Copy, Default, Debug)]
pub struct Figure {
    /// Square centimetres seen, over all views, of what should be under.
    through: f32,
    /// Square centimetres seen of cloth pulled out of shape.
    torn: f32,
}

/// Where `layers` are seen over those that cover them, from around. What
/// is over most of where the two meet (a holster on a vest) is worn so.
fn through(meshes: &[Mesh], layers: &[u32], covers: &[Vec<u32>]) -> f32 {
    let garments: Vec<usize> = (0..meshes.len()).filter(|&k| layers[k] != 0 && !(8..=16).contains(&layers[k])).collect();
    let counts: Vec<HashMap<(u32, u32), [u32; 2]>> = (0..cloth_seen::VIEWS).into_par_iter().map(|view| {
        let way = cloth_seen::view(view);
        // By pixel, what is hit: how far and which.
        let Some(frame) = cloth_seen::Frame::of(garments.iter().flat_map(|&g| &meshes[g].positions).map(|&p| Vec3::from(p)), way.0) else { return HashMap::new() };
        let mut hits: Vec<Vec<(f32, u32)>> = vec![Vec::new(); frame.size()];
        for &g in &garments {
            let m = &meshes[g];
            cloth_seen::raster(&m.positions, &m.normals, &m.indices, way, &frame, |at, d, _| hits[at].push((d, g as u32)));
        }
        // By what is under and what covers it: how often that is seen over
        // it, and how often it is under.
        let mut counts: HashMap<(u32, u32), [u32; 2]> = HashMap::new();
        for hits in hits.iter().filter(|h| !h.is_empty()) {
            let &(near, seen) = hits.iter().min_by(|a, b| a.0.total_cmp(&b.0)).unwrap();
            let mut others: Vec<u32> = hits.iter().filter(|h| h.1 != seen && h.0 - near < DEEP).map(|h| h.1).collect();
            others.sort_unstable();
            others.dedup();
            for g in others {
                if layers[g as usize] > layers[seen as usize] && covers[g as usize].contains(&layers[seen as usize]) {
                    counts.entry((seen, g)).or_default()[0] += 1;
                } else if layers[seen as usize] > layers[g as usize] && covers[seen as usize].contains(&layers[g as usize]) {
                    counts.entry((g, seen)).or_default()[1] += 1;
                }
            }
        }
        counts
    }).collect();
    let mut whole: HashMap<(u32, u32), [u32; 2]> = HashMap::new();
    for (pair, [over, under]) in counts.into_iter().flatten() {
        let sum = whole.entry(pair).or_default();
        *sum = [sum[0] + over, sum[1] + under];
    }
    whole.values().filter(|[over, under]| over < under).map(|c| c[0] as f32).sum::<f32>() * (PIXEL * 100.).powi(2)
}

/// What is seen of cloth pulled out of shape.
fn torn(before: &[Vec<[f32; 3]>], meshes: &[Mesh]) -> f32 {
    let bad: Vec<Vec<bool>> = meshes.iter().zip(before).map(|(m, b)| cloth_seen::torn(b, &m.positions, &m.indices)).collect();
    let seen: usize = (0..cloth_seen::VIEWS).into_par_iter().map(|k| {
        let way = cloth_seen::view(k);
        let Some(frame) = cloth_seen::Frame::of(meshes.iter().flat_map(|m| &m.positions).map(|&p| Vec3::from(p)), way.0) else { return 0 };
        let mut near = vec![(f32::MAX, false); frame.size()];
        for (m, bad) in meshes.iter().zip(&bad) {
            cloth_seen::raster(&m.positions, &m.normals, &m.indices, way, &frame, |at, d, face| if d < near[at].0 { near[at] = (d, bad[face]) });
        }
        near.iter().filter(|n| n.1).count()
    }).sum();
    seen as f32 * (PIXEL * 100.).powi(2)
}

/// Takes the outfit's figures instead of its model, when asked to.
pub fn measure(meshes: &mut [Mesh], layers: &[u32], covers: &[Vec<u32>]) -> bool {
    if FIGURES.lock().unwrap().is_none() {
        return false;
    }
    let before: Vec<Vec<[f32; 3]>> = meshes.iter().map(|m| m.positions.clone()).collect();
    let figures = std::array::from_fn(|way| {
        for (m, p) in meshes.iter_mut().zip(&before) {
            m.positions.clone_from(p);
        }
        if way > 0 {
            let t = std::time::Instant::now();
            hold_layers(meshes, layers, covers);
            HELD.fetch_add(t.elapsed().as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
        }
        Figure { through: through(meshes, layers, covers), torn: torn(&before, meshes) }
    });
    FIGURES.lock().unwrap().as_mut().unwrap().push(figures);
    true
}

#[test]
#[ignore = "requires a local game installation"]
fn clothes_across_characters() {
    // CHOMP_EVERY: one outfit in so many; CHOMP_OUT: where the figures go.
    let install = chomp_vfs::open_install(std::env::var_os("CHOMP_GAME_ROOT").unwrap()).unwrap();
    let captures = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
    let index = chomp_vfs::index_with_saved_names(&install, &captures);
    let lib = Library::build(install, index);
    lib.prepare_characters();
    let every: usize = std::env::var("CHOMP_EVERY").ok().and_then(|n| n.parse().ok()).unwrap_or(1);
    let started = std::time::Instant::now();
    let mut seen = HashSet::new();
    let mut todo = Vec::new();
    let mut characters = 0;
    for row in lib.first_assembly as usize..lib.assets.len() {
        let Some(c) = lib.character_of(row as u32) else { continue };
        characters += 1;
        let outfits: Vec<_> = build_character_variants(&lib, row as u32).map(|v| v.options.iter().map(|o| o.outfit).collect()).unwrap_or_else(|| vec![None]);
        for (k, outfit) in outfits.into_iter().enumerate() {
            todo.push((row as u32, c, k, outfit));
        }
    }
    println!("{characters} characters, {} outfits, {:.0} s", todo.len(), started.elapsed().as_secs_f32());
    let mut kept = ModelTextures::new(&lib);
    let mut lines = String::new();
    let mut total = [Figure::default(); WAYS];
    for (n, (row, c, k, outfit)) in todo.into_iter().enumerate() {
        if n % every != 0 {
            continue;
        }
        let parts = character_parts_for_selection(&lib, &mut kept, c, outfit, &HashMap::new());
        // What is worn over and under what, whoever wears it.
        let mut worn: Vec<String> = parts.iter().filter(|p| p.1.layer != 0 && !(8..=16).contains(&p.1.layer)).map(|p| format!("{:?}{:?}", p.0, p.1.hidden)).collect();
        worn.sort();
        if worn.len() < 2 || !seen.insert(worn) {
            continue;
        }
        *FIGURES.lock().unwrap() = Some(Vec::new());
        let _ = parts_model_posed(&lib, &mut kept, &parts, None, Some((c, outfit)), None);
        for figures in FIGURES.lock().unwrap().take().unwrap() {
            lines += &format!("{}:{k}", lib.assets[row as usize].name);
            for (total, f) in total.iter_mut().zip(figures) {
                lines += &format!("\t{:.2}\t{:.2}", f.through, f.torn);
                total.through += f.through;
                total.torn += f.torn;
            }
            lines.push('\n');
        }
        if seen.len() % 100 == 0 {
            println!("{} measured, {n} looked at, {:.0} s: {total:?}", seen.len(), started.elapsed().as_secs_f32());
            std::fs::write(std::env::var_os("CHOMP_OUT").unwrap(), &lines).unwrap();
        }
    }
    println!("{} measured, {HELD:?} ms held, {:.0} s: {total:?}", seen.len(), started.elapsed().as_secs_f32());
    std::fs::write(std::env::var_os("CHOMP_OUT").unwrap(), &lines).unwrap();
}
