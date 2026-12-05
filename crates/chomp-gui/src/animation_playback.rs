//! Background preparation and playback for a clip, skeleton and one-geometry mesh.
pub mod cutscene;
use crate::data::{Asset, Library};
use chomp_render::{Model, skin};
use chomp_vfs::{animation, mesh};
use glam::{Mat4, Quat, Vec3};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        mpsc::{self, Sender, TryRecvError},
    },
    time::{Duration, Instant},
};

const MAX_RESOURCE: u64 = 256 << 20;
/// An entry by its name's hash, shown as that number until a name is found.
fn reference(lib: &Library, hash: u64, dir: &str, format: &str) -> Option<u32> {
    let number = format!("{hash:016x}");
    lib.assets
        .iter()
        .position(|a| {
            a.dir.as_ref() == dir && a.format.contains(format) && (a.name.as_ref() == number || chomp_vfs::rpf9::hash64(&a.name) == hash)
        })
        .map(|i| i as u32)
}
pub fn human_reference(lib: &Library) -> Option<(u32, u32)> {
    Some((
        reference(lib, 0xc9888b65009b33b7, "packs.rpf/7966580c5fe53cbd", "fragment")?,
        reference(lib, 0x78189d0486205147, "packs.rpf/349c9e7328f87e97", "resource 0x4")?,
    ))
}
pub(crate) fn read(lib: &Library, a: &Asset) -> Result<Vec<u8>, String> {
    if a.stored > MAX_RESOURCE || a.size > MAX_RESOURCE {
        return Err("Resource is too large for animation preview".into());
    }
    let raw =
        chomp_vfs::read_stored(&lib.file_path(a), a.offset, a.stored).map_err(|e| e.to_string())?;
    chomp_vfs::decode(&raw, a.size).map_err(|e| e.0)
}
fn ptr(b: &[u8], at: usize) -> Option<usize> {
    let x = u64::from_le_bytes(b.get(at..at.checked_add(8)?)?.try_into().ok()?);
    x.checked_sub(0x5000_0000)
        .filter(|&v| v < 0x1000_0000 && v < b.len() as u64)
        .map(|v| v as usize)
}
pub(crate) fn skeleton(b: &[u8]) -> Result<Vec<animation::Bone>, String> {
    let drawable = ptr(b, 0x18);
    let mut attempts = Vec::new();
    if let Some(d) = drawable {
        if let Some(s) = d.checked_add(0x18).and_then(|at| ptr(b, at)) {
            attempts.push(s);
        }
        attempts.push(d);
    }
    attempts.push(0);
    for at in attempts {
        if let Ok(s) = animation::skeleton_at(b, at) {
            return Ok(s);
        }
    }
    Err("Selected skeleton does not contain a supported skeleton".into())
}
pub(crate) fn local(p: &[animation::LocalTransform]) -> Vec<Mat4> {
    p.iter()
        .map(|x| {
            Mat4::from_scale_rotation_translation(
                Vec3::from(x.scale),
                Quat::from_array(x.rotation),
                Vec3::from(x.translation),
            )
        })
        .collect()
}
struct Group {
    name: String,
    body: usize,
    members: Vec<usize>,
}
struct SkinPart {
    range: std::ops::Range<usize>,
    palette: Vec<Option<usize>>,
}
/// The skeleton and skinned model a clip plays on: the costly part to load,
/// the same for every clip, so it is kept between selections.
pub struct Rig {
    pub(crate) bones: Vec<animation::Bone>,
    parents: Vec<Option<usize>>,
    rest: Vec<Mat4>,
    parts: Vec<SkinPart>,
    pub(crate) model: Arc<Model>,
    joints: Vec<[u8; 8]>,
    weights: Vec<[u8; 8]>,
}
struct Prepared {
    clip: Vec<u8>,
    dict: animation::Dictionary,
    groups: Vec<Group>,
    rig: Arc<Rig>,
}
fn groups(d: &animation::Dictionary) -> Vec<Group> {
    let mut groups = Vec::new();
    for (i, a) in d.animations.iter().enumerate() {
        let Some(prefix) = a.name.strip_suffix("_0.anim") else {
            continue;
        };
        let members = d
            .animations
            .iter()
            .enumerate()
            .filter(|(_, x)| {
                x.name
                    .strip_suffix(".anim")
                    .and_then(|n| n.strip_prefix(prefix))
                    .is_some_and(|suffix| {
                        suffix.starts_with('_')
                            && suffix.len() > 1
                            && suffix[1..].bytes().all(|c| c.is_ascii_digit())
                    })
            })
            .map(|(j, _)| j)
            .collect();
        groups.push(Group {
            name: prefix.trim_start_matches("pack:/").to_owned(),
            body: i,
            members,
        });
    }
    if groups.is_empty() {
        for (i, a) in d.animations.iter().enumerate() {
            groups.push(Group {
                name: a.name.clone(),
                body: i,
                members: vec![i],
            });
        }
    }
    groups
}
fn asset(lib: &Library, id: u32) -> Result<&Asset, String> {
    lib.assets.get(id as usize).ok_or_else(|| "Selected asset no longer exists".to_owned())
}

/// The skeleton and model to use: the user's picks, and the human reference
/// for what was not picked.
pub(crate) fn rig_ids(lib: &Library, chosen: [Option<u32>; 2]) -> Result<[u32; 2], String> {
    if let [Some(skeleton), Some(model)] = chosen {
        return Ok([skeleton, model]);
    }
    let (skeleton, model) = human_reference(lib).ok_or("Human reference assets not found in this installation")?;
    Ok([chosen[0].unwrap_or(skeleton), chosen[1].unwrap_or(model)])
}

pub(crate) fn build_rig(lib: &Library, ids: [u32; 2]) -> Result<Rig, String> {
    let skeleton_data = read(lib, asset(lib, ids[0])?)?;
    let model_asset = asset(lib, ids[1])?;
    let bytes = read(lib, model_asset)?;
    let ttdb = lib.ttdb.unopened();
    let mut decoded = HashMap::new();
    let side = crate::app::model_texture_side(crate::settings::fidelity("model_fidelity"));
    let mut rig = prepare_rig(&skeleton_data, &bytes, model_asset.size as usize, |materials| {
        materials
            .iter()
            .map(|mat| crate::app::preview_color_texture(lib, &ttdb, mat, &mut decoded, side))
            .collect()
    })?;
    if human_reference(lib).is_some_and(|(_, model)| model == ids[1]) {
        for (name, dir) in [
            (0x748db300015aa1e2, "packs.rpf/747296615aa5be9d"),
            (0xf57ab0a24347706e, "packs.rpf/b8d65e5e2347505a"),
        ] {
            let id = reference(lib, name, dir, "resource 0x4").ok_or("Human reference assets not found in this installation")?;
            let a = asset(lib, id)?;
            let bytes = read(lib, a)?;
            let next = prepare_rig(&skeleton_data, &bytes, a.size as usize, |materials| {
                materials.iter().map(|mat| crate::app::preview_color_texture(lib, &ttdb, mat, &mut decoded, side)).collect()
            })?;
            merge_models(&mut rig, next)?;
        }
    }
    Ok(rig)
}

fn merge_models(base: &mut Rig, extra: Rig) -> Result<(), String> {
    let dst = Arc::get_mut(&mut base.model).ok_or("Reference model is already in use")?;
    let src = Arc::try_unwrap(extra.model).map_err(|_| "Reference model is already in use")?;
    let vertices = dst.positions.len();
    let index_offset = u32::try_from(dst.indices.len()).map_err(|_| "Model is too large")?;
    let vertex_offset = u32::try_from(vertices).map_err(|_| "Model is too large")?;
    let material_offset = u16::try_from(dst.textures.len()).map_err(|_| "Too many materials")?;
    if !src.tints.is_empty() {
        dst.tints.resize(dst.positions.len(), [255; 4]);
        dst.tints.extend(src.tints);
    }
    dst.positions.extend(src.positions);
    dst.normals.extend(src.normals);
    dst.uvs.extend(src.uvs);
    for i in src.indices { dst.indices.push(i.checked_add(vertex_offset).ok_or("Model is too large")?); }
    for (start, count, material) in src.parts {
        dst.parts.push((start.checked_add(index_offset).ok_or("Model is too large")?, count, material.checked_add(material_offset).ok_or("Too many materials")?));
    }
    dst.textures.extend(src.textures);
    base.joints.extend(extra.joints);
    base.weights.extend(extra.weights);
    base.parts.extend(extra.parts.into_iter().map(|p| SkinPart { range: (p.range.start + vertices)..(p.range.end + vertices), palette: p.palette }));
    Ok(())
}
fn prepare_clip(clip: Vec<u8>, rig: Arc<Rig>) -> Result<Prepared, String> {
    let dict = animation::dictionary(&clip)?;
    let groups = groups(&dict);
    if groups.is_empty() {
        return Err("No animations found in the selected dictionary".into());
    }
    Ok(Prepared { clip, dict, groups, rig })
}
fn prepare_rig<F>(
    skeleton_data: &[u8],
    bytes: &[u8],
    vsize: usize,
    textures_for: F,
) -> Result<Rig, String>
where
    F: FnOnce(&[mesh::Material]) -> Vec<Option<Arc<chomp_render::Image>>>,
{
    let bones = skeleton(skeleton_data)?;
    let drawables = mesh::find_drawables(&bytes, vsize);
    let &(d, _) = drawables
        .first()
        .ok_or("Selected model contains no supported drawable")?;
    let layouts = mesh::layout_in(&bytes, vsize, d)?;
    let m = mesh::drawable_in(&bytes, vsize, d)?;
    if m.positions.is_empty()
        || m.joints.len() != m.positions.len()
        || m.weights.len() != m.positions.len()
        || m.normals.len() != m.positions.len()
        || !m.weights.iter().any(|w| w.iter().any(|&v| v != 0))
    {
        return Err("Selected model has no supported skin weights".into());
    }
    if layouts.len() != m.parts.len() {
        return Err("The model geometry layout is inconsistent".into());
    }
    let mut parts = Vec::new();
    let mut start = 0usize;
    for (part, layout) in m.parts.iter().zip(&layouts) {
        let first = part.start as usize;
        let count = part.count as usize;
        let end = first.checked_add(count).ok_or("Invalid geometry indices")?;
        let indices = m
            .indices
            .get(first..end)
            .ok_or("Invalid geometry indices")?;
        let last = indices
            .iter()
            .copied()
            .max()
            .map_or(start, |i| i as usize + 1);
        if last < start
            || last > m.positions.len()
            || indices
                .iter()
                .any(|&i| (i as usize) < start || (i as usize) >= last)
        {
            return Err("Geometry vertices are not independent".into());
        }
        let hashes = animation::model_bone_palette(&bytes, layout.model)?;
        let mut palette = animation::resolve_bone_palette(&hashes, &bones);
        let mut used = vec![false; palette.len()];
        for (j, w) in m.joints[start..last].iter().zip(&m.weights[start..last]) {
            for k in 0..8 {
                if w[k] > 0 {
                    let i = j[k] as usize;
                    if i >= used.len() {
                        return Err("Vertex references a missing bone".into());
                    }
                    used[i] = true;
                }
            }
        }
        for (i, v) in palette.iter_mut().enumerate() {
            if v.is_none() {
                if used[i] {
                    return Err("The selected model and skeleton do not have matching bones".into());
                }
                *v = Some(0);
            }
        }
        parts.push(SkinPart {
            range: start..last,
            palette,
        });
        start = last;
    }
    if start != m.positions.len() {
        return Err("The model vertex ranges are incomplete".into());
    }
    let parents: Vec<_> = bones.iter().map(|b| b.parent).collect();
    let rest = skin::world_transforms(&local(&animation::bind_pose(&bones)), &parents)?;
    let textures = textures_for(&m.materials);
    let model = Arc::new(Model {
        tints: m.world_tints,
        normal_maps: Vec::new(),
        pbr_maps: Vec::new(),
        details: Vec::new(),
        positions: m.positions,
        normals: m.normals,
        uvs: m.uvs,
        indices: m.indices,
        parts: m
            .parts
            .iter()
            .map(|p| (p.start, p.count, p.shader))
            .collect(),
        textures,
    });
    Ok(Rig {
        bones,
        parents,
        rest,
        parts,
        model,
        joints: m.joints,
        weights: m.weights,
    })
}

pub struct Snapshot {
    pub pose: Option<Arc<skin::Deformed>>,
    pub name: String,
    pub time: f32,
    pub duration: f32,
    /// The clip being shown, of how many in the dictionary.
    pub index: usize,
    pub count: usize,
    pub error: Option<String>,
    /// Where a cutscene's camera looks from, when it has one.
    pub camera: Option<Shot>,
}
/// A camera: its place, the way it faces and its vertical field of view in degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shot {
    pub eye: [f32; 3],
    pub forward: [f32; 3],
    pub fov: f32,
}
pub enum Command {
    Pause(bool),
    Step(isize),
    /// To a fraction of the clip's length.
    Seek(f32),
}
pub struct Playback {
    tx: Sender<Command>,
    pub latest: Arc<Mutex<Snapshot>>,
    pub paused: bool,
}
impl Playback {
    pub fn toggle(&mut self) {
        self.paused = !self.paused;
        let _ = self.tx.send(Command::Pause(self.paused));
    }
    pub fn step(&self, by: isize) {
        let _ = self.tx.send(Command::Step(by));
    }
    pub fn seek(&self, fraction: f32) {
        let _ = self.tx.send(Command::Seek(fraction));
    }
}
impl Prepared {
    fn frame(&self, group: usize, time: f32) -> Result<skin::Deformed, String> {
        let group = &self.groups[group];
        let rig = &*self.rig;
        let mut pose = animation::bind_pose(&rig.bones);
        let mut matched = 0;
        for &i in &group.members {
            let a = &self.dict.animations[i];
            let at = if a.duration > 0. {
                ((time * (a.frames - 1) as f32 / a.duration).round() as usize)
                    .min(a.frames as usize - 1)
            } else {
                0
            };
            let f = animation::decode::frame(&self.clip, a, at)?;
            matched += animation::apply_frame(&rig.bones, &a.tracks, &f, &mut pose)?;
        }
        if matched == 0 {
            return Err("The animation does not match the selected skeleton".into());
        }
        rig.deform(&pose)
    }
}
impl Rig {
    /// The model skinned to a pose.
    pub(crate) fn deform(&self, pose: &[animation::LocalTransform]) -> Result<skin::Deformed, String> {
        let rig = self;
        let world = skin::world_transforms(&local(pose), &rig.parents)?;
        let mut result = skin::Deformed {
            positions: rig.model.positions.clone(),
            normals: rig.model.normals.clone(),
        };
        for part in &rig.parts {
            if part.palette.is_empty() {
                continue;
            }
            let matrices = skin::palette_matrices(&rig.rest, &world, &part.palette)?;
            let r = part.range.clone();
            let d = skin::deform(
                &rig.model.positions[r.clone()],
                &rig.model.normals[r.clone()],
                &rig.joints[r.clone()],
                &rig.weights[r.clone()],
                &matrices,
            )?;
            result.positions[r.clone()].copy_from_slice(&d.positions);
            result.normals[r].copy_from_slice(&d.normals);
        }
        Ok(result)
    }
}
/// Reads the clip and, unless `cached` is it already, the skeleton and model
/// it plays on; returns those too, to be kept for the next clip.
pub fn load(
    lib: &Library,
    clip: u32,
    chosen: [Option<u32>; 2],
    cached: Option<([u32; 2], Arc<Rig>)>,
) -> Result<(([u32; 2], Arc<Rig>), Arc<Model>, Playback), String> {
    let ids = rig_ids(lib, chosen)?;
    let rig = match cached {
        Some((had, rig)) if had == ids => rig,
        _ => Arc::new(build_rig(lib, ids)?),
    };
    let (model, player) = start(prepare_clip(read(lib, asset(lib, clip)?)?, rig.clone())?)?;
    Ok(((ids, rig), model, player))
}
fn start(p: Prepared) -> Result<(Arc<Model>, Playback), String> {
    let model = p.rig.model.clone();
    let (tx, rx) = mpsc::channel();
    let latest = Arc::new(Mutex::new(Snapshot {
        pose: None,
        name: String::new(),
        time: 0.,
        duration: 0.,
        index: 0,
        count: p.groups.len(),
        error: None,
        camera: None,
    }));
    let shared = latest.clone();
    std::thread::Builder::new()
        .name("chomp-animation".into())
        .spawn(move || {
            let mut group = 0;
            let mut playing = true;
            let mut elapsed = Duration::ZERO;
            let mut last = Instant::now();
            let mut rendered = Instant::now() - Duration::from_secs(1);
            let mut dirty = true;
            loop {
                loop {
                    match rx.try_recv() {
                        Ok(Command::Pause(pause)) => {
                            playing = !pause;
                            last = Instant::now();
                        }
                        Ok(Command::Seek(f)) => {
                            let length = p.dict.animations[p.groups[group].body].duration.max(0.001);
                            elapsed = Duration::from_secs_f32(length * f.clamp(0., 0.999));
                            last = Instant::now();
                            dirty = true;
                        }
                        Ok(Command::Step(by)) => {
                            group = (group as isize + by).rem_euclid(p.groups.len() as isize) as usize;
                            elapsed = Duration::ZERO;
                            last = Instant::now();
                            rendered = Instant::now() - Duration::from_secs(1);
                            dirty = true;
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => return,
                    }
                }
                let now = Instant::now();
                if playing {
                    elapsed += now.saturating_duration_since(last);
                }
                last = now;
                let body = &p.dict.animations[p.groups[group].body];
                let duration = body.duration.max(0.001);
                let time = (elapsed.as_secs_f32() % duration).min(duration);
                if (playing || dirty) && rendered.elapsed() >= Duration::from_millis(33) {
                    match p.frame(group, time) {
                        Ok(pose) => {
                            let mut s = shared.lock().unwrap();
                            s.pose = Some(Arc::new(pose));
                            s.name = p.groups[group].name.clone();
                            s.index = group;
                            s.time = time;
                            s.duration = duration;
                            s.error = None;
                        }
                        Err(e) => {
                            let mut s = shared.lock().unwrap();
                            s.index = group;
                            s.name = p.groups[group].name.clone();
                            s.error = Some(e);
                            playing = false;
                        }
                    }
                    rendered = now;
                    dirty = false;
                }
                std::thread::sleep(Duration::from_millis(if playing || dirty { 8 } else { 50 }));
            }
        })
        .map_err(|e| e.to_string())?;
    Ok((
        model,
        Playback {
            tx,
            latest,
            paused: false,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires local game installation"]
    fn playback_reads_real_install() {
        let root = std::env::var_os("CHOMP_GAME_ROOT").expect("CHOMP_GAME_ROOT");
        let install = chomp_vfs::open_install(root).unwrap();
        let caps = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
        let index = chomp_vfs::index_with_saved_names(&install, &caps);
        let lib = Library::build(install, index);
        let find = |name: &str, dir: &str| -> u32 {
            let (id, asset) = lib.assets.iter().enumerate().find(|(_, a)| a.name.as_ref() == name && a.dir.contains(dir)).expect(name);
            eprintln!("{name}: dir={} offset={:#x} stored={} size={} format={}", asset.dir, asset.offset, asset.stored, asset.size, asset.format);
            id as u32
        };
        let ids = [find("000355df", "clip_interaction_ped"), find("c9888b65009b33b7", "7966580c5fe53cbd"), find("78189d0486205147", "349c9e7328f87e97")];
        assert_eq!(human_reference(&lib), Some((ids[1], ids[2])));
        let rig = Arc::new(build_rig(&lib, rig_ids(&lib, [None; 2]).unwrap()).unwrap());
        let p = prepare_clip(read(&lib, asset(&lib, ids[0]).unwrap()).unwrap(), rig).unwrap();
        assert_eq!(p.rig.model.positions.len(), 5821 + 4103 + 8983);
        let first = p.frame(0, 0.).unwrap();
        let later = p.frame(0, 1.).unwrap();
        for range in [0..5821, 5821..9924, 9924..18907] {
            assert!(range.into_iter().any(|i| first.positions[i] != later.positions[i]));
        }
    }
    #[test]
    #[ignore = "requires locally extracted test resources"]
    fn playback_prepares_real_assets_and_updates_frames() {
        let dir = std::path::PathBuf::from(
            std::env::var_os("CHOMP_ANIM_FIXTURES").expect("CHOMP_ANIM_FIXTURES"),
        );
        let clip = std::fs::read(dir.join("clip_0.bin")).unwrap();
        let skeleton = std::fs::read(dir.join("skeleton_full.bin")).unwrap();
        let model = std::fs::read(dir.join("model_body.bin")).unwrap();
        let rig = prepare_rig(&skeleton, &model, 5499, |_| Vec::new()).unwrap();
        let p = prepare_clip(clip, Arc::new(rig)).unwrap();
        assert!(p.groups.len() >= 2);
        let group = p
            .groups
            .iter()
            .position(|g| g.name.contains("biped_q5@female@0@30"))
            .unwrap();
        let a = p.frame(group, 0.).unwrap();
        let b = p.frame(group, 65. / 30.).unwrap();
        assert_eq!(a.positions.len(), 5821);
        assert!(
            a.positions
                .iter()
                .zip(&b.positions)
                .any(|(x, y)| x.iter().zip(y).any(|(a, b)| (a - b).abs() > 0.01))
        );
        let (_, mut player) = start(p).unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while player.latest.lock().unwrap().pose.is_none() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(player.latest.lock().unwrap().pose.is_some());
        player.toggle();
        std::thread::sleep(Duration::from_millis(150));
        let paused_at = player.latest.lock().unwrap().time;
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(player.latest.lock().unwrap().time, paused_at);
        player.step(1);
        let until = Instant::now() + Duration::from_secs(10);
        while !player.latest.lock().unwrap().name.contains("female") && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(player.latest.lock().unwrap().name.contains("female"));
        player.toggle();
        std::thread::sleep(Duration::from_millis(150));
        assert!(player.latest.lock().unwrap().time > 0.0);
    }
}
