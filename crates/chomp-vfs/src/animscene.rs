//! Animscenes: how a scripted or cinematic scene is put together. The
//! in-engine cutscenes are animscenes (`anim/cinematic/animscene/<mission>`,
//! version 0x7a) whose clips live in the clip dictionaries of
//! `anim/cinematic/anim/<mission>`.
//!
//! An animscene is a resident PSO ([`crate::pso::Document::resident_all`]):
//! its layout travels with it, names are joaat hashes and objects point at
//! each other, so the root is found by [`Document::pointer_root`]. Field
//! names that a joaat of a plain word gives are spelled out below; the rest
//! are named for what the data shows. The class names are not known, so
//! entity and event kinds stay hashes.
//!
//! What a scene holds:
//! - entities (by id, the joaat of names such as `lucia`): peds, props,
//!   cameras, audio… Models are hash64 of their entry names.
//! - sections (by id), each a list of events; an event may group more
//!   events. An event names the entity it acts on, when it starts and ends
//!   (seconds into its section; a grouped event's times count from its
//!   group's start) and the clips it plays from which point: a clip is the
//!   joaat of its dictionary's name and the joaat of the clip's name in it
//!   (`cin@air_cater_ext_p1a1_t05` / `rs_camera_8`). Cameras are entities
//!   named like their clip. A section may instead list other sections,
//!   which then play together.
//! - placements: an entity has a matrix, and so has an event that plays
//!   clips. A ped stands at its clip's facing, then its mover, then the
//!   event's matrix, the entity's and the scene's origin, in that order
//!   ([`Scene::opening`]). The sections keep each entity's resulting place
//!   and rotation, which this matches.
//! - playback lists: the sections that play one after the other.
//! - the scene's origin (a 4×4 matrix) and, for a scene made of scenes, the
//!   joaat of the animscenes it plays.

use glam::{Mat4, Vec4};

use crate::pso::{Document, Value};

// Names a joaat of a word gives.
const ENTITIES: u32 = 0xccab_9307; // "entities"
const SECTIONS: u32 = 0x32c6_9aae; // "sections"
const EVENTS: u32 = 0xdb01_2f3b; // "events"
const ENTITY: u32 = 0x3950_39a9; // "entity"
const MATRIX: u32 = 0x31e3_ad46; // "matrix"
const FILEPATH: u32 = 0xd34b_f206; // "filepath"
const VERSION: u32 = 0x68c2_7e33; // "version"

// Names known by what they hold.
/// The scene's origin: a structure holding [`MATRIX`].
const ORIGIN: u32 = 0xa176_f880;
/// The scene's editor data: folders and the animscenes it plays.
const EDITOR: u32 = 0x6c60_e551;
/// In the editor data, the animscenes played, each a structure with [`FILEPATH`].
const SCENES: u32 = 0xa9ac_d016;
const PLAYBACK_LISTS: u32 = 0xa60b_9780;
/// An event's group of events.
const GROUP: u32 = 0x8809_5688;
/// An entity reference: a structure whose one field is the entity's id.
const ENTITY_ID: u32 = 0xc3c9_224b;
/// When an event starts and ends; a missing start is 0.
const START: u32 = 0x929d_b78d;
const END: u32 = 0x2b30_c60b;
/// Where in its clips an event starts playing, in seconds.
const CLIP_OFFSET: u32 = 0x6b2e_466b;
/// A section's sections, which play together.
const CHILDREN: u32 = 0x379a_4935;
/// A clip: its dictionary's and its own joaat.
const CLIP_DICTIONARY: u32 = 0x25de_16df;
const CLIP_NAME: u32 = 0x24fc_8f24;
/// A ped's or prop's model, hash64 of its entry name.
const MODEL: u32 = 0x8a94_4233;
/// Times by section id that some entities carry.
const MARKERS: u32 = 0x8b37_02ed;
/// Where an entity is put in the scene, and where an event puts it: each a
/// structure holding [`MATRIX`].
const PLACE: u32 = 0x03ef_d81f;
const MARKER_TIME: u32 = 0x9132_2c71;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scene {
    pub version: Option<u32>,
    /// Row-major: three axes then the translation, each four f32.
    pub origin: Option<[f32; 16]>,
    pub entities: Vec<Entity>,
    pub sections: Vec<Section>,
    pub playback_lists: Vec<PlaybackList>,
    /// The joaat of the animscenes this one plays.
    pub scenes: Vec<u32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entity {
    /// The joaat of the entity's name.
    pub id: u32,
    /// The entity's class (its structure's name hash).
    pub kind: u32,
    /// hash64 of the model's entry name.
    pub model: Option<u64>,
    /// Times by section id.
    pub markers: Vec<(u32, f32)>,
    /// Where it is put in the scene, laid out as [`Scene::origin`].
    pub place: Option<[f32; 16]>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Section {
    pub id: u32,
    pub kind: u32,
    pub events: Vec<Event>,
    /// The ids of the sections it plays together, for a section made of them.
    pub children: Vec<u32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Event {
    /// The event's class (its structure's name hash).
    pub kind: u32,
    /// The id of the entity it acts on.
    pub entity: Option<u32>,
    /// Seconds into the section.
    pub start: f32,
    pub end: f32,
    /// Seconds into the clips where it starts playing them.
    pub clip_offset: f32,
    /// The clips it plays, in field order.
    pub clips: Vec<Clip>,
    /// Where it puts the entity, laid out as [`Scene::origin`].
    pub place: Option<[f32; 16]>,
    /// The events it groups.
    pub children: Vec<Event>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Clip {
    /// joaat of the clip dictionary's entry name.
    pub dictionary: u32,
    /// joaat of the clip's name in the dictionary.
    pub name: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaybackList {
    pub id: u32,
    /// Section ids, in playing order.
    pub sections: Vec<u32>,
}

/// A clip an entity plays over a stretch of the scene.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cue {
    pub entity: u32,
    /// Scene seconds.
    pub start: f32,
    pub end: f32,
    pub clip: Clip,
    /// Seconds into the clip at `start`.
    pub offset: f32,
}

/// How an entity is when the scene opens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Opening {
    pub clip: Clip,
    /// Seconds into the clip.
    pub offset: f32,
    /// From where the clip's mover moves to the world.
    pub place: Mat4,
}

impl Cue {
    /// Seconds into the clip at scene time `t`, while the cue plays.
    pub fn clip_time(&self, t: f32) -> Option<f32> {
        (self.start <= t && t < self.end).then(|| self.offset + t - self.start)
    }
}

/// Entity kinds (class name hashes).
pub const PED: u32 = 0x64d9_7283;
pub const CAMERA: u32 = 0x5287_c842;
pub const PROP: u32 = 0x44de_e094;

/// Reads a decoded animscene; `None` when it is not one.
pub fn parse(data: &[u8]) -> Option<Scene> {
    let doc = Document::resident_all(data)?;
    let root = doc.pointer_root()?;
    root.get(ENTITIES)?;
    Some(Scene {
        version: root.get(VERSION).and_then(Value::int).map(|v| v as u32),
        origin: root.get(ORIGIN).and_then(matrix),
        entities: root.get(ENTITIES).map_or(&[][..], Value::map).iter().filter_map(|(k, v)| entity(k.int()? as u32, v)).collect(),
        sections: root
            .get(SECTIONS)
            .map_or(&[][..], Value::map)
            .iter()
            .filter_map(|(k, v)| {
                Some(Section {
                    id: k.int()? as u32,
                    kind: v.type_name()?,
                    events: events(v, 0., 0),
                    children: v.get(CHILDREN).map_or(&[][..], Value::list).iter().filter_map(|c| c.int().map(|c| c as u32)).collect(),
                })
            })
            .collect(),
        playback_lists: root
            .get(PLAYBACK_LISTS)
            .map_or(&[][..], Value::map)
            .iter()
            .filter_map(|(k, v)| Some(PlaybackList { id: k.int()? as u32, sections: v.get(SECTIONS)?.list().iter().filter_map(|s| s.int().map(|s| s as u32)).collect() }))
            .collect(),
        scenes: root.get(EDITOR).and_then(|e| e.get(SCENES)).map_or(&[][..], Value::map).iter().filter_map(|(_, v)| v.get(FILEPATH)?.int().map(|h| h as u32)).collect(),
    })
}

/// The matrix a structure holds.
fn matrix(v: &Value) -> Option<[f32; 16]> {
    match v.get(MATRIX)? {
        Value::Matrix(m) => Some(*m),
        _ => None,
    }
}

/// A stored matrix as glam has it: its axes and translation are the columns.
/// The fourth of each is padding. None where it does not rotate.
fn transform(m: &[f32; 16]) -> Option<Mat4> {
    let c = |k: usize, w: f32| Vec4::new(m[4 * k], m[4 * k + 1], m[4 * k + 2], w);
    let m = Mat4::from_cols(c(0, 0.), c(1, 0.), c(2, 0.), c(3, 1.));
    (m.is_finite() && m.determinant().abs() > 1e-6).then_some(m)
}

fn entity(id: u32, v: &Value) -> Option<Entity> {
    Some(Entity {
        id,
        kind: v.type_name()?,
        model: v.get(MODEL).and_then(Value::int),
        markers: v.get(MARKERS).map_or(&[][..], Value::map).iter().filter_map(|(k, t)| Some((k.int()? as u32, t.get(MARKER_TIME)?.f32()?))).collect(),
        place: v.get(PLACE).and_then(matrix),
    })
}

/// The events of a section or group (a structure holding a list of them),
/// their times counted from `base`.
fn events(holder: &Value, base: f32, depth: usize) -> Vec<Event> {
    if depth > 16 {
        return Vec::new();
    }
    let list = holder.get(EVENTS).map(|e| e.get(EVENTS).unwrap_or(e));
    list.map_or(&[][..], Value::list).iter().filter_map(|e| event(e, base, depth)).collect()
}

fn event(v: &Value, base: f32, depth: usize) -> Option<Event> {
    let Value::Struct(kind, fields) = v else { return None };
    let start = base + v.get(START).and_then(Value::f32).unwrap_or(0.);
    let mut clips = Vec::new();
    for (_, f) in fields {
        collect_clips(f, &mut clips, 0);
    }
    Some(Event {
        kind: *kind,
        entity: v.get(ENTITY).and_then(|e| e.get(ENTITY_ID)).and_then(Value::int).map(|i| i as u32).filter(|&i| i != 0),
        start,
        end: base + v.get(END).and_then(Value::f32).unwrap_or(0.),
        clip_offset: v.get(CLIP_OFFSET).and_then(Value::f32).unwrap_or(0.),
        clips,
        place: v.get(PLACE).and_then(matrix),
        children: v.get(GROUP).map(|g| events(g, start, depth + 1)).unwrap_or_default(),
    })
}

/// Clips anywhere under an event's field, short of nested events.
fn collect_clips(v: &Value, out: &mut Vec<Clip>, depth: usize) {
    if depth > 8 {
        return;
    }
    match v {
        Value::Struct(_, fields) => {
            if let (Some(d), Some(n)) = (v.get(CLIP_DICTIONARY).and_then(Value::int), v.get(CLIP_NAME).and_then(Value::int)) {
                if d != 0 && n != 0 {
                    out.push(Clip { dictionary: d as u32, name: n as u32 });
                }
                return;
            }
            for (k, f) in fields {
                if *k != GROUP && *k != EVENTS {
                    collect_clips(f, out, depth + 1);
                }
            }
        }
        Value::List(l) => l.iter().for_each(|x| collect_clips(x, out, depth + 1)),
        Value::Map(m) => m.iter().for_each(|(_, x)| collect_clips(x, out, depth + 1)),
        _ => {}
    }
}

impl Scene {
    /// Every event, groups flattened, with the id of its section.
    pub fn all_events(&self) -> Vec<(u32, &Event)> {
        fn push<'a>(section: u32, e: &'a Event, out: &mut Vec<(u32, &'a Event)>) {
            out.push((section, e));
            for c in &e.children {
                push(section, c, out);
            }
        }
        let mut out = Vec::new();
        for s in &self.sections {
            for e in &s.events {
                push(s.id, e, &mut out);
            }
        }
        out
    }

    /// Distinct clips the scene plays.
    pub fn clips(&self) -> Vec<Clip> {
        let mut seen = std::collections::HashSet::new();
        self.all_events().into_iter().flat_map(|(_, e)| e.clips.iter().copied()).filter(|c| seen.insert(*c)).collect()
    }

    /// The section with this id.
    pub fn section(&self, id: u32) -> Option<&Section> {
        self.sections.iter().find(|s| s.id == id)
    }

    /// How long a section plays: until its last event, or its sections' last.
    pub fn section_length(&self, id: u32) -> f32 {
        self.played(id).iter().flat_map(|s| s.events.iter()).map(|e| e.end.max(e.start)).fold(0., f32::max)
    }

    /// The sections that play for a section: itself, and those it lists.
    pub fn played(&self, id: u32) -> Vec<&Section> {
        let Some(s) = self.section(id) else { return Vec::new() };
        std::iter::once(s).chain(s.children.iter().filter_map(|&c| self.section(c)).filter(|c| c.id != id)).collect()
    }

    /// The sections played one after the other, with when each starts: the
    /// first playback list, or every section that no other lists.
    pub fn sequence(&self) -> Vec<(u32, f32)> {
        let order: Vec<u32> = match self.playback_lists.first() {
            Some(p) => p.sections.clone(),
            None => {
                let listed: std::collections::HashSet<u32> = self.sections.iter().flat_map(|s| s.children.iter().copied()).collect();
                self.sections.iter().map(|s| s.id).filter(|id| !listed.contains(id)).collect()
            }
        };
        let mut at = 0.;
        order
            .into_iter()
            .map(|id| {
                let start = at;
                at += self.section_length(id);
                (id, start)
            })
            .collect()
    }

    /// Every clip the scene plays, at scene times, in playing order.
    pub fn cues(&self) -> Vec<Cue> {
        let mut out = Vec::new();
        for (id, at) in self.sequence() {
            for section in self.played(id) {
                fn push(e: &Event, at: f32, out: &mut Vec<Cue>) {
                    if let (Some(entity), Some(&clip)) = (e.entity, e.clips.first()) {
                        if e.end > e.start {
                            out.push(Cue { entity, start: at + e.start, end: at + e.end, clip, offset: e.clip_offset });
                        }
                    }
                    for c in &e.children {
                        push(c, at, out);
                    }
                }
                for e in &section.events {
                    push(e, at, &mut out);
                }
            }
        }
        out.sort_by(|a, b| a.start.total_cmp(&b.start));
        out
    }

    /// The first clip `entity` plays, and where the scene puts it then.
    pub fn opening(&self, entity: u32) -> Option<Opening> {
        fn first<'a>(events: &'a [Event], entity: u32, best: &mut Option<&'a Event>) {
            for e in events {
                if e.entity == Some(entity) && !e.clips.is_empty() && e.end > e.start && best.is_none_or(|b| e.start < b.start) {
                    *best = Some(e);
                }
                first(&e.children, entity, best);
            }
        }
        let event = self.sequence().into_iter().find_map(|(id, _)| {
            let mut best = None;
            for s in self.played(id) {
                first(&s.events, entity, &mut best);
            }
            best
        })?;
        let own = self.entities.iter().find(|e| e.id == entity)?;
        let at = |m: &Option<[f32; 16]>| m.as_ref().and_then(transform).unwrap_or(Mat4::IDENTITY);
        Some(Opening { clip: event.clips[0], offset: event.clip_offset, place: at(&self.origin) * at(&own.place) * at(&event.place) })
    }

    /// How long the scene plays, in seconds.
    pub fn length(&self) -> f32 {
        self.sequence().last().map_or(0., |&(id, start)| start + self.section_length(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_the_joaat_of_their_words() {
        for (hash, word) in [(ENTITIES, "entities"), (SECTIONS, "sections"), (EVENTS, "events"), (ENTITY, "entity"), (MATRIX, "matrix"), (FILEPATH, "filepath"), (VERSION, "version")] {
            assert_eq!(crate::rpf9::joaat(word), hash, "{word}");
        }
    }

    #[test]
    fn opens_where_event_entity_and_origin_put_it() {
        let at = |x: f32, y: f32, z: f32| Some([1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., x, y, z, 0.]);
        let clip = |name| Clip { dictionary: 1, name };
        let event = |start, name| Event { entity: Some(7), start, end: start + 1., clips: vec![clip(name)], place: at(0., 0., 2.), ..Event::default() };
        let mut s = Scene {
            // A quarter turn about z, then a move.
            origin: Some([0., 1., 0., 0., -1., 0., 0., 0., 0., 0., 1., 0., 10., 0., 0., 0.]),
            entities: vec![Entity { id: 7, place: at(3., 0., 0.), ..Entity::default() }],
            sections: vec![Section { id: 1, events: vec![event(1., 5), event(0., 4)], ..Section::default() }],
            ..Scene::default()
        };
        let o = s.opening(7).unwrap();
        assert_eq!(o.clip, clip(4));
        assert!(o.place.transform_point3(glam::Vec3::ZERO).abs_diff_eq(glam::vec3(10., 3., 2.), 1e-5));
        assert!(s.opening(8).is_none());
        // Without matrices it stands at the world's origin.
        s.origin = None;
        s.entities[0].place = None;
        s.sections[0].events.iter_mut().for_each(|e| e.place = None);
        assert_eq!(s.opening(7).unwrap().place, Mat4::IDENTITY);
    }

    #[test]
    fn rejects_what_is_not_an_animscene() {
        assert_eq!(parse(&[0u8; 0x100]), None);
    }

    /// `CHOMP_ANIMSCENE=<decoded .bin> cargo test -p chomp-vfs --release -- --ignored reads_a_scene --nocapture`
    #[test]
    #[ignore]
    fn reads_a_scene() {
        let b = std::fs::read(std::env::var("CHOMP_ANIMSCENE").expect("CHOMP_ANIMSCENE")).unwrap();
        let s = parse(&b).expect("animscene");
        assert!(!s.entities.is_empty() && !s.sections.is_empty());
        println!("{} entities, {} sections, {} events, {} clips, {:.1} s", s.entities.len(), s.sections.len(), s.all_events().len(), s.clips().len(), s.length());
    }
}
