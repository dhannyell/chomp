//! Plays an animscene: each of its peds on a copy of the reference rig, put
//! in place by its mover, and seen through the scene's cameras.
use super::{Command, Playback, Rig, Shot, Snapshot, asset, build_rig, read, rig_ids};
use crate::data::Library;
use chomp_render::{Model, skin};
use chomp_vfs::{
    animation::{self, root},
    animscene::{self, Cue},
};
use glam::{Quat, Vec3};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        mpsc::{self, TryRecvError},
    },
    time::{Duration, Instant},
};

/// A clip dictionary or one of its parts, read.
struct Source {
    dict: animation::Dictionary,
    bytes: Vec<u8>,
}

/// What the scene plays and where its animations are, read as they are needed.
struct Scene {
    lib: Arc<Library>,
    rig: Arc<Rig>,
    /// Entity ids of the peds shown, in the order of their model copies.
    peds: Vec<u32>,
    cameras: HashSet<u32>,
    cues: Vec<Cue>,
    /// Section starts, in scene seconds.
    sections: Vec<f32>,
    length: f32,
    /// Dictionaries and parts by the joaat of their names.
    entries: HashMap<u32, u32>,
    sources: HashMap<u32, Option<Arc<Source>>>,
    /// Where each animation of a dictionary is: the source's name.
    found: HashMap<(u32, u32), Option<u32>>,
}

fn is_clips(format: &str) -> bool {
    format.contains("clip dictionary") || format.starts_with("resource 0x4e")
}

impl Scene {
    fn source(&mut self, name: u32, part: bool) -> Option<Arc<Source>> {
        if let Some(s) = self.sources.get(&name) {
            return s.clone();
        }
        let loaded = self.entries.get(&name).and_then(|&id| {
            let bytes = read(&self.lib, asset(&self.lib, id).ok()?).ok()?;
            let dict = if part { animation::part(&bytes) } else { animation::dictionary(&bytes) }.ok()?;
            Some(Arc::new(Source { dict, bytes }))
        });
        self.sources.insert(name, loaded.clone());
        loaded
    }

    /// The clip a cue plays, from its dictionary.
    fn clip(&mut self, cue: &Cue) -> Option<(Arc<Source>, usize)> {
        let source = self.source(cue.clip.dictionary, false)?;
        let i = source.dict.clips.iter().position(|c| c.key == cue.clip.name)?;
        Some((source, i))
    }

    /// The animation filed under `key`, in a dictionary or one of its parts.
    fn animation(&mut self, dictionary: u32, key: u32) -> Option<(Arc<Source>, usize)> {
        let at = match self.found.get(&(dictionary, key)) {
            Some(&at) => at,
            None => {
                let parts: Vec<u32> = self.source(dictionary, false)?.dict.parts.iter().filter(|p| !p.resident).map(|p| p.name).collect();
                let mut at = None;
                for (name, part) in std::iter::once((dictionary, false)).chain(parts.into_iter().map(|p| (p, true))) {
                    if self.source(name, part).is_some_and(|s| s.dict.animations.iter().any(|a| a.key == key)) {
                        at = Some(name);
                        break;
                    }
                }
                self.found.insert((dictionary, key), at);
                at
            }
        }?;
        let source = self.sources.get(&at)?.clone()?;
        let i = source.dict.animations.iter().position(|a| a.key == key)?;
        Some((source, i))
    }

    /// One frame of what a cue plays at scene time `t`.
    fn sample(&mut self, cue: &Cue, t: f32) -> Option<(Arc<Source>, usize, animation::decode::Frame)> {
        let (clips, c) = self.clip(cue)?;
        let (key, at) = clips.dict.clips[c].at(cue.clip_time(t)?)?;
        let (source, i) = self.animation(cue.clip.dictionary, key)?;
        let a = &source.dict.animations[i];
        let last = a.frames.max(1) as usize - 1;
        let frame = if a.duration > 0. { ((at * last as f32 / a.duration).round() as usize).min(last) } else { 0 };
        let f = animation::decode::frame(&source.bytes, a, frame).ok()?;
        Some((source, i, f))
    }

    /// The cues an entity plays at `t` (a ped's body and face, say).
    fn playing(&self, entity: u32, t: f32) -> Vec<Cue> {
        self.cues.iter().filter(|c| c.entity == entity && c.clip_time(t).is_some()).copied().collect()
    }

    fn camera(&mut self, t: f32) -> Option<Shot> {
        let cue = *self.cues.iter().filter(|c| self.cameras.contains(&c.entity) && c.clip_time(t).is_some()).last()?;
        let (source, i, f) = self.sample(&cue, t)?;
        let tracks = &source.dict.animations[i].tracks;
        let eye = root::vec3(tracks, &f, root::CAMERA_TRANSLATION)?;
        let [x, y, z, w] = root::value(tracks, &f, root::CAMERA_ROTATION)?;
        let forward = Quat::from_xyzw(x, y, z, w).normalize() * Vec3::Y;
        let fov = root::scalar(tracks, &f, root::CAMERA_FOV).filter(|f| (1. ..170.).contains(f)).unwrap_or(40.);
        Some(Shot { eye, forward: forward.to_array(), fov })
    }

    /// Every ped posed at `t`, in one model's vertices; peds not in the scene
    /// at `t` are folded away.
    fn frame(&mut self, t: f32) -> Result<skin::Deformed, String> {
        let per = self.rig.model.positions.len();
        let mut out = skin::Deformed { positions: Vec::with_capacity(per * self.peds.len()), normals: Vec::with_capacity(per * self.peds.len()) };
        let mut shown = 0;
        for ped in self.peds.clone() {
            match self.pose(&self.playing(ped, t), t) {
                Some(d) => {
                    out.positions.extend(d.positions);
                    out.normals.extend(d.normals);
                    shown += 1;
                }
                None => {
                    out.positions.extend(std::iter::repeat_n([0., 0., -1.0e4], per));
                    out.normals.extend(std::iter::repeat_n([0., 0., 1.], per));
                }
            }
        }
        if shown == 0 && self.cues.iter().any(|c| self.peds.contains(&c.entity) && c.clip_time(t).is_some()) {
            return Err("The cutscene's animations could not be read".into());
        }
        Ok(out)
    }

    /// A ped skinned to its cues at `t` and put in place by its mover.
    fn pose(&mut self, cues: &[Cue], t: f32) -> Option<skin::Deformed> {
        let mut pose = animation::bind_pose(&self.rig.bones);
        let (mut matched, mut at, mut turn) = (0, None, None);
        for cue in cues {
            let Some((source, i, f)) = self.sample(cue, t) else { continue };
            let tracks = &source.dict.animations[i].tracks;
            matched += animation::apply_frame(&self.rig.bones, tracks, &f, &mut pose).unwrap_or(0);
            at = at.or_else(|| root::vec3(tracks, &f, root::MOVER_TRANSLATION).map(Vec3::from));
            turn = turn.or_else(|| root::value(tracks, &f, root::MOVER_ROTATION).map(|[x, y, z, w]| Quat::from_xyzw(x, y, z, w).normalize()));
        }
        if matched == 0 {
            return None;
        }
        let mut d = self.rig.deform(&pose).ok()?;
        let (at, turn) = (at.unwrap_or(Vec3::ZERO), turn.unwrap_or(Quat::IDENTITY));
        for p in &mut d.positions {
            *p = (turn * Vec3::from(*p) + at).to_array();
        }
        for n in &mut d.normals {
            *n = (turn * Vec3::from(*n)).to_array();
        }
        Some(d)
    }
}

/// `count` copies of a model, one after the other.
fn copies(m: &Model, count: usize) -> Result<Model, String> {
    let vertices = u32::try_from(m.positions.len()).map_err(|_| "Model is too large")?;
    let indices = u32::try_from(m.indices.len()).map_err(|_| "Model is too large")?;
    let mut out = Model {
        hair: None,
        tints: Vec::new(),
        normal_maps: m.normal_maps.clone(),
        pbr_maps: m.pbr_maps.clone(),
        details: m.details.clone(),
        positions: Vec::new(),
        normals: Vec::new(),
        uvs: Vec::new(),
        indices: Vec::new(),
        parts: Vec::new(),
        textures: m.textures.clone(),
    };
    for k in 0..count as u32 {
        out.tints.extend_from_slice(&m.tints);
        out.positions.extend_from_slice(&m.positions);
        out.normals.extend_from_slice(&m.normals);
        out.uvs.extend_from_slice(&m.uvs);
        let base = k.checked_mul(vertices).ok_or("Model is too large")?;
        out.indices.extend(m.indices.iter().map(|i| i + base));
        let first = k.checked_mul(indices).ok_or("Model is too large")?;
        out.parts.extend(m.parts.iter().map(|&(start, n, material)| (start + first, n, material)));
    }
    Ok(out)
}

/// Reads an animscene and starts playing it; the reference rig is read
/// unless `cached` is it already, and returned to be kept.
pub fn load(
    lib: Arc<Library>,
    scene: u32,
    cached: Option<([u32; 2], Arc<Rig>)>,
) -> Result<(([u32; 2], Arc<Rig>), Arc<Model>, Playback), String> {
    let s = animscene::parse(&read(&lib, asset(&lib, scene)?)?).ok_or("Not a readable animscene")?;
    let cues = s.cues();
    let kind: HashMap<u32, u32> = s.entities.iter().map(|e| (e.id, e.kind)).collect();
    let mut peds: Vec<u32> = Vec::new();
    for c in &cues {
        if kind.get(&c.entity) == Some(&animscene::PED) && !peds.contains(&c.entity) {
            peds.push(c.entity);
        }
    }
    let cameras: HashSet<u32> = cues.iter().map(|c| c.entity).filter(|e| kind.get(e) == Some(&animscene::CAMERA)).collect();
    if peds.is_empty() && cameras.is_empty() {
        return Err("This animscene plays no ped or camera clips".into());
    }
    let ids = rig_ids(&lib, [None; 2])?;
    let rig = match cached {
        Some((had, rig)) if had == ids => rig,
        _ => Arc::new(build_rig(&lib, ids)?),
    };
    let wanted: HashSet<u32> = cues.iter().map(|c| c.clip.dictionary).collect();
    let mut entries = HashMap::new();
    for (i, a) in lib.assets.iter().enumerate() {
        if is_clips(&a.format) {
            entries.entry(chomp_vfs::rpf9::joaat(&a.name)).or_insert(i as u32);
        }
    }
    if !wanted.iter().any(|d| entries.contains_key(d)) {
        return Err("The cutscene's clip dictionaries are not in this installation".into());
    }
    let model = Arc::new(copies(&rig.model, peds.len().max(1))?);
    let sequence = s.sequence();
    let scene = Scene {
        lib,
        rig: rig.clone(),
        peds,
        cameras,
        cues,
        sections: sequence.iter().map(|&(_, at)| at).collect(),
        length: s.length().max(0.001),
        entries,
        sources: HashMap::new(),
        found: HashMap::new(),
    };
    Ok(((ids, rig), model, start(scene)?))
}

fn start(mut p: Scene) -> Result<Playback, String> {
    let (tx, rx) = mpsc::channel();
    let count = p.sections.len().max(1);
    let latest = Arc::new(Mutex::new(Snapshot { pose: None, name: String::new(), time: 0., duration: p.length, index: 0, count, error: None, camera: None }));
    let shared = latest.clone();
    std::thread::Builder::new()
        .name("chomp-cutscene".into())
        .spawn(move || {
            let mut playing = true;
            let mut time = 0f32;
            let mut last = Instant::now();
            let mut rendered = Instant::now() - Duration::from_secs(1);
            let mut dirty = true;
            let section = |p: &Scene, t: f32| p.sections.iter().rposition(|&s| s <= t).unwrap_or(0);
            loop {
                loop {
                    match rx.try_recv() {
                        Ok(Command::Pause(pause)) => {
                            playing = !pause;
                            last = Instant::now();
                        }
                        Ok(Command::Seek(f)) => {
                            time = p.length * f.clamp(0., 0.999);
                            dirty = true;
                        }
                        Ok(Command::Step(by)) => {
                            let i = (section(&p, time) as isize + by).clamp(0, count as isize - 1) as usize;
                            time = p.sections.get(i).copied().unwrap_or(0.);
                            last = Instant::now();
                            dirty = true;
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => return,
                    }
                }
                let now = Instant::now();
                if playing {
                    time = (time + now.saturating_duration_since(last).as_secs_f32()) % p.length;
                }
                last = now;
                if (playing || dirty) && rendered.elapsed() >= Duration::from_millis(33) {
                    let pose = p.frame(time);
                    let camera = p.camera(time);
                    let index = section(&p, time);
                    let mut s = shared.lock().unwrap();
                    s.time = time;
                    s.index = index;
                    s.name = format!("{} ped(s) · {} camera(s)", p.peds.len(), p.cameras.len());
                    match pose {
                        Ok(pose) => {
                            s.pose = Some(Arc::new(pose));
                            s.camera = camera.or(s.camera);
                            s.error = None;
                        }
                        Err(e) => {
                            s.error = Some(e);
                            playing = false;
                        }
                    }
                    drop(s);
                    rendered = now;
                    dirty = false;
                }
                std::thread::sleep(Duration::from_millis(if playing || dirty { 8 } else { 50 }));
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(Playback { tx, latest, paused: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_offset_indices_and_parts() {
        let m = Model {
            hair: None,
            tints: Vec::new(),
            normal_maps: Vec::new(),
            pbr_maps: Vec::new(),
            details: Vec::new(),
            positions: vec![[0.; 3]; 3],
            normals: vec![[0., 0., 1.]; 3],
            uvs: vec![[0.; 2]; 3],
            indices: vec![0, 1, 2],
            parts: vec![(0, 3, 0)],
            textures: Vec::new(),
        };
        let c = copies(&m, 2).unwrap();
        assert_eq!(c.indices, [0, 1, 2, 3, 4, 5]);
        assert_eq!(c.parts, [(0, 3, 0), (3, 3, 0)]);
        assert_eq!(c.positions.len(), 6);
    }

    /// `CHOMP_GAME_ROOT=<game> CHOMP_CUTSCENE=5f7fb431 cargo test -p chomp-gui --release -- --ignored plays_a_cutscene --nocapture`
    #[test]
    #[ignore = "requires local game installation"]
    fn plays_a_cutscene() {
        let root = std::env::var_os("CHOMP_GAME_ROOT").expect("CHOMP_GAME_ROOT");
        let name = std::env::var("CHOMP_CUTSCENE").unwrap_or_else(|_| "5f7fb431".into());
        let install = chomp_vfs::open_install(root).unwrap();
        let caps = chomp_vfs::Captures::load(&chomp_vfs::Captures::default_dirs());
        let index = chomp_vfs::index_with_saved_names(&install, &caps);
        let lib = Arc::new(Library::build(install, index));
        let id = lib.assets.iter().position(|a| a.name.as_ref() == name && a.format.contains("animscene")).expect("scene") as u32;
        let ((_, rig), model, player) = load(lib, id, None).unwrap();
        assert_eq!(model.positions.len() % rig.model.positions.len(), 0);
        let until = Instant::now() + Duration::from_secs(30);
        while player.latest.lock().unwrap().pose.is_none() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        let s = player.latest.lock().unwrap();
        assert!(s.error.is_none(), "{:?}", s.error);
        let pose = s.pose.as_ref().expect("a pose");
        let placed = pose.positions.iter().filter(|p| p[2] > -1.0e3).count();
        println!("{} of {} vertices placed, camera {:?}, {:.1} s", placed, pose.positions.len(), s.camera, s.duration);
        assert!(placed > 0);
    }
}
