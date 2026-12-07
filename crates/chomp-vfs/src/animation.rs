//! Readers for decoded RAGE animation dictionaries and skeletons.
//!
//! These structures use virtual pointers into the decoded resource. Reject
//! malformed offsets and cycles rather than trusting game-provided lengths.
use std::collections::HashSet;

#[path = "animation_decode.rs"]
pub mod decode;

const BASE: u64 = 0x5000_0000;
const MAX_ITEMS: usize = 65_536;

struct Reader<'a>(&'a [u8]);
impl Reader<'_> {
    fn bytes(&self, at: usize, n: usize) -> Result<&[u8], String> {
        let end = at.checked_add(n).ok_or("offset overflow")?;
        self.0
            .get(at..end)
            .ok_or_else(|| "truncated resource".into())
    }
    fn u16(&self, at: usize) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.bytes(at, 2)?.try_into().unwrap()))
    }
    fn i16(&self, at: usize) -> Result<i16, String> {
        Ok(i16::from_le_bytes(self.bytes(at, 2)?.try_into().unwrap()))
    }
    fn u32(&self, at: usize) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.bytes(at, 4)?.try_into().unwrap()))
    }
    fn f32(&self, at: usize) -> Result<f32, String> {
        Ok(f32::from_bits(self.u32(at)?))
    }
    fn ptr(&self, at: usize) -> Result<Option<usize>, String> {
        let p = u64::from_le_bytes(self.bytes(at, 8)?.try_into().unwrap());
        if p == 0 {
            return Ok(None);
        }
        let off = p
            .checked_sub(BASE)
            .filter(|&x| x < 0x1000_0000 && x < self.0.len() as u64)
            .ok_or("invalid virtual pointer")?;
        Ok(Some(off as usize))
    }
    fn required(&self, at: usize) -> Result<usize, String> {
        self.ptr(at)?.ok_or_else(|| "missing pointer".into())
    }
    fn string(&self, at: usize) -> Result<String, String> {
        let tail = self.0.get(at..).ok_or("invalid string pointer")?;
        let n = tail
            .iter()
            .take(4096)
            .position(|&x| x == 0)
            .ok_or("unterminated string")?;
        Ok(std::str::from_utf8(&tail[..n])
            .map_err(|_| "invalid string")?
            .to_owned())
    }
    fn array(&self, at: usize, stride: usize) -> Result<(usize, usize), String> {
        let count = self.u16(at + 8)? as usize;
        if count > MAX_ITEMS {
            return Err("too many items".into());
        }
        if count == 0 {
            return Ok((0, 0));
        }
        let start = self.required(at)?;
        self.bytes(start, count.checked_mul(stride).ok_or("array overflow")?)?;
        Ok((start, count))
    }
}

#[derive(Clone, Debug)]
pub struct Track {
    pub bone: u32,
    pub kind: u32,
    pub flags: u32,
}
#[derive(Clone, Debug)]
pub struct Animation {
    /// The key the dictionary files it under, which clips name it by.
    pub key: u32,
    pub name: String,
    pub frames: u16,
    pub duration: f32,
    pub tracks: Vec<Track>,
    pub sequence_frames: Vec<u16>,
    sequence_offsets: Vec<usize>,
}
#[derive(Clone, Debug)]
pub struct Dictionary {
    pub name: String,
    /// The animations held here; a split dictionary keeps the rest in its
    /// [`Self::parts`].
    pub animations: Vec<Animation>,
    /// The clips, by name: each plays stretches of animations.
    pub clips: Vec<Clip>,
    /// The animation sets the clips draw on, in order. Cinematic
    /// dictionaries hold the first and leave the others to resources named
    /// `<dictionary>-<index>` (read them with [`part`]).
    pub parts: Vec<Part>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    /// joaat of the part's name, `<dictionary>-<index>`.
    pub name: u32,
    /// Held in this resource, not in one of its own.
    pub resident: bool,
}

/// A clip: stretches of animations played one after the other.
#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    /// joaat of the name without `pack:/` and `.clip`, the key it is filed under.
    pub key: u32,
    pub name: String,
    /// Seconds.
    pub duration: f32,
    pub segments: Vec<Segment>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Segment {
    /// The [`Animation::key`] it plays, in this dictionary or one of its parts.
    pub animation: u32,
    /// Seconds into the animation.
    pub start: f32,
    pub end: f32,
    pub rate: f32,
}

impl Clip {
    /// The animation and the seconds into it that the clip plays at `t`
    /// seconds; past the end, the last segment's last moment.
    pub fn at(&self, t: f32) -> Option<(u32, f32)> {
        let mut left = t.max(0.);
        for (i, s) in self.segments.iter().enumerate() {
            let rate = if s.rate > 0. { s.rate } else { 1. };
            let length = (s.end - s.start).max(0.) / rate;
            if left < length || i + 1 == self.segments.len() {
                return Some((s.animation, (s.start + left.min(length) * rate).min(s.end)));
            }
            left -= length;
        }
        None
    }
}

/// Tracks on the root (bone hash 0) that place a ped or a camera in the scene.
pub mod root {
    /// A ped's mover: where it stands and which way it faces.
    pub const MOVER_TRANSLATION: u32 = 0x7e58_c0a0;
    pub const MOVER_ROTATION: u32 = 0xbd8d_191d;
    /// The rotation peds and props alike carry.
    pub const MOVER_FACING: u32 = 0x103c_a38a;
    /// A camera's place, rotation and vertical field of view in degrees.
    pub const CAMERA_TRANSLATION: u32 = 0x6dde_f121;
    pub const CAMERA_ROTATION: u32 = 0xd9ad_1a74;
    pub const CAMERA_FOV: u32 = 0x4a5a_04f4;

    /// The value of a root track in a decoded frame.
    pub fn value(tracks: &[super::Track], frame: &super::decode::Frame, kind: u32) -> Option<[f32; 4]> {
        let (_, v) = tracks.iter().zip(&frame.values).find(|(t, _)| t.bone == 0 && t.kind == kind)?;
        let mut out = [0.; 4];
        for (o, x) in out.iter_mut().zip(v) {
            *o = (*x)?;
        }
        Some(out)
    }
    /// Like [`value`], for three components.
    pub fn vec3(tracks: &[super::Track], frame: &super::decode::Frame, kind: u32) -> Option<[f32; 3]> {
        let (_, v) = tracks.iter().zip(&frame.values).find(|(t, _)| t.bone == 0 && t.kind == kind)?;
        Some([v[0]?, v[1]?, v[2]?])
    }
    /// Like [`value`], for one component.
    pub fn scalar(tracks: &[super::Track], frame: &super::decode::Frame, kind: u32) -> Option<f32> {
        let (_, v) = tracks.iter().zip(&frame.values).find(|(t, _)| t.bone == 0 && t.kind == kind)?;
        v[0]
    }
}

/// Parse a complete decoded clip resource: its resident animations, its
/// clips and the parts it is split into.
pub fn dictionary(bytes: &[u8]) -> Result<Dictionary, String> {
    let r = Reader(bytes);
    let name = r.string(r.required(0x38)?)?;
    let (dicts, n) = r.array(0x70, 16)?;
    let mut animations = Vec::new();
    let mut parts = Vec::with_capacity(n);
    for d in 0..n {
        let resident = r.ptr(dicts + d * 16)?;
        parts.push(Part { name: r.u32(dicts + d * 16 + 8)?, resident: resident.is_some() });
        if let Some(dict) = resident {
            animations.extend(animations_at(&r, dict)?);
        }
    }
    animations.sort_by(|a, b| a.name.cmp(&b.name));
    let clips = clips(&r).unwrap_or_default();
    Ok(Dictionary { name, animations, clips, parts })
}

/// Parse one part of a split dictionary (`<dictionary>-<index>`, resource
/// type 0x4e): an animation set on its own, which clips of the dictionary
/// it belongs to play.
pub fn part(bytes: &[u8]) -> Result<Dictionary, String> {
    let r = Reader(bytes);
    let name = r.string(r.required(0x38)?)?;
    let mut animations = animations_at(&r, 0)?;
    animations.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Dictionary { name, animations, clips: Vec::new(), parts: Vec::new() })
}

/// The clips: a map like the animations' (table at 0x48, buckets at 0x50,
/// count at 0x58). A clip has its name at 0x28, its length at 0x78 and its
/// segments at 0x68 (count at 0x70), 24 bytes each: a pointer to the
/// stretch (animation key at 8, start, end and rate at 0x28) and its
/// length. Clips laid out otherwise are left out.
fn clips(r: &Reader) -> Result<Vec<Clip>, String> {
    let mut out = Vec::new();
    for (key, at) in map_nodes(r, 0)? {
        let Ok(clip) = clip(r, key, at) else { continue };
        out.push(clip);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

fn clip(r: &Reader, key: u32, at: usize) -> Result<Clip, String> {
    let name = r.string(r.required(at + 0x28)?)?;
    let name = name.strip_prefix("pack:/").unwrap_or(&name);
    let name = name.strip_suffix(".clip").unwrap_or(name).to_owned();
    let duration = r.f32(at + 0x78)?;
    let (list, n) = r.array(at + 0x68, 24)?;
    let mut segments = Vec::with_capacity(n);
    for k in 0..n {
        let s = r.required(list + k * 24)?;
        segments.push(Segment { animation: r.u32(s + 0x08)?, start: r.f32(s + 0x28)?, end: r.f32(s + 0x2c)?, rate: r.f32(s + 0x30)? });
    }
    if segments.is_empty() || !duration.is_finite() {
        return Err("not a clip of animations".into());
    }
    Ok(Clip { key, name, duration, segments })
}

/// The (key, value) of a map at `map` + 0x48: a bucket table, each bucket a
/// chain of 24-byte nodes (u32 key, value pointer at 8, next at 16).
fn map_nodes(r: &Reader, map: usize) -> Result<Vec<(u32, usize)>, String> {
    let buckets = r.u32(map + 0x50)? as usize;
    let expected = r.u32(map + 0x58)? as usize;
    if buckets > MAX_ITEMS || expected > MAX_ITEMS {
        return Err("map too large".into());
    }
    if expected == 0 {
        return Ok(Vec::new());
    }
    let table = r.required(map + 0x48)?;
    r.bytes(table, buckets.checked_mul(8).ok_or("bucket overflow")?)?;
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(expected);
    for i in 0..buckets {
        let mut node = r.ptr(table + i * 8)?;
        while let Some(at) = node {
            if !seen.insert(at) || seen.len() > expected {
                return Err("cyclic map".into());
            }
            out.push((r.u32(at)?, r.required(at + 8)?));
            node = r.ptr(at + 16)?;
        }
    }
    if out.len() != expected {
        return Err("incomplete map".into());
    }
    Ok(out)
}

/// The animations of the set at `dict`: a map of animations by key.
fn animations_at(r: &Reader, dict: usize) -> Result<Vec<Animation>, String> {
    let mut animations = Vec::new();
    for (key, a) in map_nodes(r, dict)? {
        let frames = r.u16(a + 0x24)?;
        let duration = r.f32(a + 0x28)?;
        if frames == 0 || !duration.is_finite() || duration < 0.0 {
            return Err("invalid animation timing".into());
        }
        let name = r.string(r.required(a + 0x30)?)?;
        let (track_table, track_count) = r.array(a + 0x60, 12)?;
        let mut tracks = Vec::with_capacity(track_count);
        for t in 0..track_count {
            let p = track_table + t * 12;
            tracks.push(Track {
                bone: r.u32(p)?,
                kind: r.u32(p + 4)?,
                flags: r.u32(p + 8)?,
            });
        }
        let (seqs, seq_count) = r.array(a + 0x50, 8)?;
        let mut sequence_frames = Vec::with_capacity(seq_count);
        let mut sequence_offsets = Vec::with_capacity(seq_count);
        for s in 0..seq_count {
            let seq = r.required(seqs + 8 * s)?;
            r.bytes(seq, 32)?;
            let count = r.u16(seq + 0x16)?;
            if count == 0 {
                return Err("empty sequence".into());
            }
            sequence_frames.push(count);
            sequence_offsets.push(seq);
        }
        if seq_count > 0 {
            let total = sequence_frames
                .iter()
                .map(|&v| v as usize)
                .sum::<usize>()
                .checked_sub(seq_count - 1)
                .ok_or("invalid sequence count")?;
            if total != frames as usize {
                return Err("sequence frame count mismatch".into());
            }
        }
        animations.push(Animation {
            key,
            name,
            frames,
            duration,
            tracks,
            sequence_frames,
            sequence_offsets,
        });
    }
    Ok(animations)
}

#[derive(Clone, Debug)]
pub struct Bone {
    pub name: String,
    pub parent: Option<usize>,
    pub rotation: [f32; 4],
    pub translation: [f32; 3],
    pub scale: [f32; 3],
}
/// Parse a skeleton at a known virtual-resource offset.
pub fn skeleton_at(bytes: &[u8], at: usize) -> Result<Vec<Bone>, String> {
    let r = Reader(bytes);
    r.bytes(at, 0x70)?;
    let count = r.u16(at + 0x6c)? as usize;
    if count == 0 || count > 8192 {
        return Err("invalid bone count".into());
    }
    let base = r.required(at + 0x28)?;
    r.bytes(base, count.checked_mul(80).ok_or("bone array overflow")?)?;
    let mut bones = Vec::with_capacity(count);
    for i in 0..count {
        let p = base + i * 80;
        if r.u16(p + 0x48)? as usize != i {
            return Err("bone index mismatch".into());
        }
        let parent = r.i16(p + 0x46)?;
        if parent < -1 || parent >= count as i16 || parent == i as i16 {
            return Err("invalid bone parent".into());
        }
        let rotation = [r.f32(p)?, r.f32(p + 4)?, r.f32(p + 8)?, r.f32(p + 12)?];
        let translation = [r.f32(p + 16)?, r.f32(p + 20)?, r.f32(p + 24)?];
        let scale = [r.f32(p + 32)?, r.f32(p + 36)?, r.f32(p + 40)?];
        if rotation
            .iter()
            .chain(&translation)
            .chain(&scale)
            .any(|x| !x.is_finite())
        {
            return Err("invalid bone transform".into());
        }
        let q = rotation.iter().map(|x| x * x).sum::<f32>();
        if (q - 1.0).abs() > 0.01 {
            return Err("invalid bone rotation".into());
        }
        let name = r.string(r.required(p + 0x30)?)?;
        bones.push(Bone {
            name,
            parent: (parent >= 0).then_some(parent as usize),
            rotation,
            translation,
            scale,
        });
    }
    let mut states = vec![0u8; count];
    for i in 0..count {
        let mut next = Some(i);
        let mut path = Vec::new();
        while let Some(k) = next {
            if states[k] == 2 {
                break;
            }
            if states[k] == 1 {
                return Err("cyclic skeleton".into());
            }
            states[k] = 1;
            path.push(k);
            next = bones[k].parent;
        }
        for k in path {
            states[k] = 2;
        }
    }
    Ok(bones)
}

/// A bone's translation, rotation and scale relative to its parent.
#[derive(Clone, Debug)]
pub struct LocalTransform {
    pub translation: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
}

/// Start a pose from the skeleton's reference transforms.
pub fn bind_pose(bones: &[Bone]) -> Vec<LocalTransform> {
    bones
        .iter()
        .map(|b| LocalTransform {
            translation: b.translation,
            rotation: b.rotation,
            scale: b.scale,
        })
        .collect()
}

/// Apply one decoded frame to a pose, matching tracks to bones by name hash.
/// Unknown or ambiguous bones are ignored. Call `bind_pose` for each new frame.
/// Returns the number of matched translation or rotation tracks.
pub fn apply_frame(
    bones: &[Bone],
    tracks: &[Track],
    frame: &decode::Frame,
    pose: &mut [LocalTransform],
) -> Result<usize, String> {
    use std::collections::HashMap;
    if bones.len() != pose.len() || tracks.len() != frame.values.len() {
        return Err("pose or track counts differ".into());
    }
    let mut lookup = HashMap::with_capacity(bones.len());
    for (i, bone) in bones.iter().enumerate() {
        let h = crate::rpf9::joaat(&bone.name);
        lookup.entry(h).and_modify(|v| *v = None).or_insert(Some(i));
    }
    let mut result = pose.to_vec();
    let mut applied = 0;
    for (track, values) in tracks.iter().zip(&frame.values) {
        let Some(i) = lookup.get(&track.bone).copied().flatten() else {
            continue;
        };
        match track.kind {
            0x98e1750c => {
                if values.iter().all(Option::is_none) {
                    continue;
                }
                let [Some(x), Some(y), Some(z), Some(w)] = *values else {
                    return Err("incomplete rotation track".into());
                };
                let mut q = [x, y, z, w];
                let norm = q.iter().map(|x| x * x).sum::<f32>().sqrt();
                if !norm.is_finite() || norm < 1e-8 {
                    return Err("invalid rotation track".into());
                }
                for v in &mut q {
                    *v /= norm;
                }
                // The root track carries movement relative to its reference rotation.
                if bones[i].name.eq_ignore_ascii_case("skel_root") {
                    let [x, y, z, w] = bones[i].rotation;
                    let [a, b, c, d] = q;
                    q = [
                        w * a + x * d + y * c - z * b,
                        w * b - x * c + y * d + z * a,
                        w * c + x * b - y * a + z * d,
                        w * d - x * a - y * b - z * c,
                    ];
                }
                result[i].rotation = q;
                applied += 1;
            }
            0xf791a95f => {
                if values[..3].iter().all(Option::is_none) {
                    continue;
                }
                let [Some(x), Some(y), Some(z), _] = *values else {
                    return Err("incomplete translation track".into());
                };
                if ![x, y, z].iter().all(|v| v.is_finite()) {
                    return Err("invalid translation track".into());
                }
                result[i].translation = [x, y, z];
                applied += 1;
            }
            _ => {}
        }
    }
    pose.clone_from_slice(&result);
    Ok(applied)
}

/// Hashes in a model's palette, in the order used by its vertex joint indices.
pub fn model_bone_palette(bytes: &[u8], model: usize) -> Result<Vec<u32>, String> {
    let r = Reader(bytes);
    r.bytes(model, 0x30)?;
    let count = r.u16(model + 0x14)? as usize;
    if count > 256 {
        return Err("bone palette too large".into());
    }
    if count == 0 {
        return Ok(Vec::new());
    }
    let table = r.required(model + 0x28)?;
    r.bytes(table, count * 4)?;
    (0..count).map(|i| r.u32(table + i * 4)).collect()
}

/// Map palette entries to skeleton indices. Missing or ambiguous hashes stay unset.
pub fn resolve_bone_palette(palette: &[u32], bones: &[Bone]) -> Vec<Option<usize>> {
    use std::collections::HashMap;
    let mut lookup = HashMap::with_capacity(bones.len());
    for (i, bone) in bones.iter().enumerate() {
        let h = crate::rpf9::joaat(&bone.name);
        lookup.entry(h).and_modify(|v| *v = None).or_insert(Some(i));
    }
    palette
        .iter()
        .map(|h| lookup.get(h).copied().flatten())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn put16(b: &mut [u8], at: usize, v: u16) {
        b[at..at + 2].copy_from_slice(&v.to_le_bytes());
    }
    fn put32(b: &mut [u8], at: usize, v: u32) {
        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn ptr(b: &mut [u8], at: usize, v: usize) {
        b[at..at + 8].copy_from_slice(&(BASE + v as u64).to_le_bytes());
    }
    fn sample() -> Vec<u8> {
        let mut b = vec![0; 0x500];
        ptr(&mut b, 0x38, 0x400);
        b[0x400..0x404].copy_from_slice(b"set\0");
        ptr(&mut b, 0x70, 0x100);
        put16(&mut b, 0x78, 1);
        ptr(&mut b, 0x100, 0x120);
        ptr(&mut b, 0x168, 0x1a0);
        put32(&mut b, 0x170, 1);
        put32(&mut b, 0x178, 1);
        ptr(&mut b, 0x1a0, 0x1b0);
        ptr(&mut b, 0x1b8, 0x200);
        put16(&mut b, 0x224, 5);
        put32(&mut b, 0x228, 1f32.to_bits());
        ptr(&mut b, 0x230, 0x410);
        b[0x410..0x41a].copy_from_slice(b"test.anim\0");
        ptr(&mut b, 0x250, 0x300);
        put16(&mut b, 0x258, 2);
        ptr(&mut b, 0x300, 0x320);
        ptr(&mut b, 0x308, 0x350);
        put16(&mut b, 0x336, 3);
        put16(&mut b, 0x366, 3);
        ptr(&mut b, 0x260, 0x380);
        put16(&mut b, 0x268, 1);
        put32(&mut b, 0x380, 0x1234);
        put32(&mut b, 0x384, 0x5678);
        b
    }
    #[test]
    fn reads_animation_sequences_and_rejects_cycle() {
        let mut b = sample();
        let d = dictionary(&b).unwrap();
        assert_eq!(d.name, "set");
        assert_eq!(d.animations.len(), 1);
        assert_eq!(d.animations[0].sequence_frames, [3, 3]);
        assert_eq!(d.animations[0].tracks[0].bone, 0x1234);
        ptr(&mut b, 0x1c0, 0x1b0);
        assert!(dictionary(&b).is_err());
    }
    #[test]
    fn reads_parts_and_clip_segments() {
        let mut b = sample();
        b.resize(0x600, 0);
        // A second set left to its own resource.
        put16(&mut b, 0x78, 2);
        put32(&mut b, 0x118, 0xabcd);
        // One clip, filed under 0x77, playing 0.25..1 s of animation 0x5678.
        ptr(&mut b, 0x48, 0x440);
        put32(&mut b, 0x50, 1);
        put32(&mut b, 0x58, 1);
        ptr(&mut b, 0x440, 0x448);
        put32(&mut b, 0x448, 0x77);
        ptr(&mut b, 0x450, 0x480);
        ptr(&mut b, 0x480 + 0x28, 0x5a0);
        b[0x5a0..0x5ad].copy_from_slice(b"pack:/c.clip ");
        ptr(&mut b, 0x480 + 0x68, 0x540);
        put16(&mut b, 0x480 + 0x70, 1);
        put32(&mut b, 0x480 + 0x78, 0.75f32.to_bits());
        ptr(&mut b, 0x540, 0x560);
        put32(&mut b, 0x568, 0x5678);
        for (at, v) in [(0x588, 0.25f32), (0x58c, 1.), (0x590, 1.)] {
            put32(&mut b, at, v.to_bits());
        }
        let d = dictionary(&b).unwrap();
        assert_eq!(d.parts, [Part { name: 0, resident: true }, Part { name: 0xabcd, resident: false }]);
        assert_eq!(d.animations.len(), 1);
        assert_eq!(d.clips, [Clip { key: 0x77, name: "c".into(), duration: 0.75, segments: vec![Segment { animation: 0x5678, start: 0.25, end: 1., rate: 1. }] }]);
    }
    #[test]
    fn rejects_inconsistent_or_truncated_animation() {
        let mut b = sample();
        put16(&mut b, 0x366, 2);
        assert!(dictionary(&b).is_err());
        assert!(dictionary(&b[..0x100]).is_err());
    }
    #[test]
    fn reads_bone_hierarchy_and_rejects_cycle() {
        let mut b = vec![0u8; 0x300];
        ptr(&mut b, 0x28, 0x80);
        put16(&mut b, 0x6c, 2);
        for i in 0..2 {
            let at = 0x80 + i * 80;
            put32(&mut b, at + 12, 1f32.to_bits());
            for axis in 0..3 {
                put32(&mut b, at + 32 + axis * 4, 1f32.to_bits());
            }
            ptr(&mut b, at + 0x30, 0x200 + i * 16);
            put16(&mut b, at + 0x48, i as u16);
        }
        b[0x200..0x205].copy_from_slice(b"root\0");
        b[0x210..0x216].copy_from_slice(b"child\0");
        put16(&mut b, 0x80 + 0x46, u16::MAX);
        put16(&mut b, 0x80 + 80 + 0x46, 0);
        let bones = skeleton_at(&b, 0).unwrap();
        assert_eq!(bones[0].name, "root");
        assert_eq!(bones[1].parent, Some(0));
        put16(&mut b, 0x80 + 0x46, 1);
        assert!(skeleton_at(&b, 0).is_err());
    }
    #[test]
    fn reads_palette_and_keeps_missing_or_ambiguous_bones_unset() {
        let mut b = vec![0; 0x100];
        put16(&mut b, 0x14, 2);
        ptr(&mut b, 0x28, 0x80);
        put32(&mut b, 0x80, crate::rpf9::joaat("SKEL_ROOT"));
        put32(&mut b, 0x84, 123);
        let palette = model_bone_palette(&b, 0).unwrap();
        let bone = Bone {
            name: "SKEL_ROOT".into(),
            parent: None,
            rotation: [0., 0., 0., 1.],
            translation: [0.; 3],
            scale: [1.; 3],
        };
        assert_eq!(
            resolve_bone_palette(&palette, &[bone.clone()]),
            vec![Some(0), None]
        );
        assert_eq!(
            resolve_bone_palette(&palette, &[bone.clone(), bone]),
            vec![None, None]
        );
        assert!(model_bone_palette(&b[..0x82], 0).is_err());
    }
    #[test]
    fn applies_frame_to_named_bones_and_preserves_bind_root_rotation() {
        let bones = vec![Bone {
            name: "SKEL_ROOT".into(),
            parent: None,
            rotation: [0., 0., 1., 0.],
            translation: [0.; 3],
            scale: [1.; 3],
        }];
        let tracks = vec![
            Track {
                bone: crate::rpf9::joaat("SKEL_ROOT"),
                kind: 0x98e1750c,
                flags: 0,
            },
            Track {
                bone: crate::rpf9::joaat("SKEL_ROOT"),
                kind: 0xf791a95f,
                flags: 0,
            },
        ];
        let frame = decode::Frame {
            values: vec![
                [Some(0.), Some(0.), Some(0.), Some(1.)],
                [Some(1.), Some(2.), Some(3.), None],
            ],
        };
        let mut pose = bind_pose(&bones);
        assert_eq!(apply_frame(&bones, &tracks, &frame, &mut pose).unwrap(), 2);
        assert_eq!(pose[0].rotation, bones[0].rotation);
        assert_eq!(pose[0].translation, [1., 2., 3.]);
        let mut broken = frame.clone();
        broken.values[0][0] = None;
        assert!(apply_frame(&bones, &tracks, &broken, &mut pose).is_err());
        assert_eq!(pose[0].translation, [1., 2., 3.]);
    }
    #[test]
    fn rejects_bad_skeleton_pointer() {
        let mut b = vec![0; 0x70];
        b[0x6c] = 1;
        assert!(skeleton_at(&b, 0).is_err());
    }
}
