//! A character's weight and muscle, as the game applies them: by bones.
//!
//! The outfit names records of a value database; each gives numbers the
//! rigs read ([`crate::characters::body_shapes`]). A metadata document maps
//! each drawable to rig sets and to records of its own (a T-shirt, that a
//! necklace lies over it), and the rig set document lists each set's rigs
//! ([`crate::rig`]) with their priority. Body rigs move the body skeleton.
//! A garment carries its own bones, each hung from a body bone; surface rigs
//! put them back on the changed body and shape rigs adjust them. A worn part
//! can bring rig sets and numbers of its own: a watch, which wrist it is on;
//! a garment, how a necklace lies over it.
//!
//! The mesh is never changed in the game's files, so this is for showing a
//! character, not for exporting it.
//!
//! Not done: joints are taken as straight (a character is shown at rest), so
//! what rigs do as they bend is left out.

use std::collections::{HashMap, HashSet};

use glam::{Mat4, Quat, Vec3};

use crate::animation::Bone;
use crate::pso::{self, Document, Value};
use crate::rig::{self, Rig};
use crate::rpf9::joaat;

const RIG_SETS: &str = "rage__crRigSetManager";
/// The value database's records, by id.
const VALUE_RECORDS: u32 = 0xf963_9b06;
/// A record's numbers: (name, vector).
const RECORD_NUMBERS: u32 = 0xf858_6c9e;
const NUMBER_NAME: u32 = 0xacec_22be;
const NUMBER_VALUE: u32 = 0xf4e5_3011;
/// Drawables (by 64-bit name hash) and what each brings.
const DRAWABLES: u32 = 0xd662_28be;
/// A drawable's hash lists, by kind; rig sets are among them.
const DRAWABLE_LISTS: u32 = 0xe665_7b17;

#[derive(Debug, Clone)]
pub struct RigEntry {
    /// The rig dictionary's entry name.
    pub dictionary: String,
    /// The rig's path, lowercase.
    pub path: String,
    pub priority: u32,
    /// Whether it belongs to the pose rather than to what deforms over it.
    pub pose: bool,
}

#[derive(Default)]
pub struct ShapeData {
    /// Rig sets by the JOAAT of their name.
    sets: HashMap<u32, Vec<RigEntry>>,
    /// Drawable hash to the hashes it lists: rig sets and value records.
    drawables: HashMap<u64, Vec<u32>>,
    /// Value record to (name hash, number).
    records: HashMap<u32, Vec<(u32, f32)>>,
}

/// Whether an entry's bytes may be one of the documents [`ShapeData::add`]
/// takes, without parsing them.
pub fn may_define(data: &[u8]) -> bool {
    if crate::rbf::is_rbf(data) {
        let head = &data[..data.len().min(64)];
        return head.windows(RIG_SETS.len()).any(|w| w == RIG_SETS.as_bytes());
    }
    let holds = |name: u32| {
        memchr::memmem::find(data, &name.to_le_bytes()).is_some() || memchr::memmem::find(data, &name.to_be_bytes()).is_some()
    };
    holds(DRAWABLE_LISTS) || (holds(RECORD_NUMBERS) && holds(VALUE_RECORDS))
}

fn document(data: &[u8]) -> Option<Value> {
    Document::parse(data).and_then(|d| d.root())
        .or_else(|| Document::resident(data).and_then(|d| d.root()))
        .or_else(|| Document::resident_all(data).and_then(|d| d.root()))
}

impl ShapeData {
    /// Takes in a document, when it is rig sets, a drawable map or a value
    /// database.
    pub fn add(&mut self, data: &[u8]) -> bool {
        if crate::rbf::is_rbf(data) {
            return self.add_sets(data);
        }
        if !pso::is_pso(data) && Document::resident(data).is_none() {
            return false;
        }
        let Some(root) = document(data) else { return false };
        let mut found = false;
        for (id, entry) in root.get(DRAWABLES).map(Value::map).unwrap_or_default() {
            let (Some(id), Some(lists)) = (id.int(), entry.get(DRAWABLE_LISTS)) else { continue };
            let all = lists.map().iter().flat_map(|(_, l)| l.list()).filter_map(|v| v.int().map(|x| x as u32));
            self.drawables.entry(id).or_default().extend(all);
            found = true;
        }
        for (id, record) in root.get(VALUE_RECORDS).map(Value::map).unwrap_or_default() {
            let (Some(id), Some(numbers)) = (id.int(), record.get(RECORD_NUMBERS)) else { continue };
            let numbers = numbers.list().iter().filter_map(|n| {
                let name = n.get(NUMBER_NAME)?.int()? as u32;
                let value = match n.get(NUMBER_VALUE)? {
                    Value::Bytes(b) => f32::from_le_bytes(b.get(..4)?.try_into().ok()?),
                    Value::Vector(v) => v[0],
                    Value::Float(f) => *f,
                    _ => return None,
                };
                Some((name, value))
            });
            self.records.insert(id as u32, numbers.collect());
            found = true;
        }
        found
    }

    fn add_sets(&mut self, data: &[u8]) -> bool {
        let Ok(root) = crate::rbf::tree(data) else { return false };
        if root.name != RIG_SETS {
            return false;
        }
        for item in root.child("RigSet").map(|s| s.children.as_slice()).unwrap_or_default() {
            let Some(key) = item.attribute("key") else { continue };
            let entries = item.child("Entries").map(|e| e.children.as_slice()).unwrap_or_default().iter().filter_map(|e| {
                let text = |name: &str| e.child(name).map(|c| c.attribute("value").map_or_else(|| c.text().into_owned(), str::to_owned));
                // "deformation" and its numbered passes move what is seen,
                // and "pose" some parts as a whole; other groups are
                // bounds, physics and other uses of the same rigs.
                let group = text("Group")?;
                if group != "deformation" && group != "pose" && !group.starts_with("deformation[") {
                    return None;
                }
                Some(RigEntry {
                    dictionary: text("Dictionary")?,
                    path: text("Rig")?.to_ascii_lowercase(),
                    priority: text("Priority").and_then(|p| p.parse().ok()).unwrap_or(0),
                    pose: group == "pose",
                })
            });
            self.sets.insert(joaat(key), entries.collect());
        }
        true
    }

    pub fn is_empty(&self) -> bool {
        self.sets.is_empty() || self.records.is_empty()
    }

    /// The numbers the outfit's records give: those of whole-body records
    /// first, then each region's over them.
    pub fn numbers(&self, records: &[(u32, bool)]) -> HashMap<u32, f32> {
        let mut out = HashMap::new();
        for whole in [true, false] {
            for (id, _) in records.iter().filter(|r| r.1 == whole) {
                out.extend(self.records.get(id).into_iter().flatten().copied());
            }
        }
        out
    }

    /// Adds the numbers of an outfit's records to `numbers`.
    pub fn add_numbers(&self, records: &[u32], numbers: &mut HashMap<u32, f32>) {
        numbers.extend(records.iter().filter_map(|id| self.records.get(id)).flatten().copied());
    }

    /// The numbers of the records a drawable lists.
    fn listed(&self, drawable: u64) -> impl Iterator<Item = (u32, f32)> + '_ {
        self.drawables.get(&drawable).into_iter().flatten().filter_map(|id| self.records.get(id)).flatten().copied()
    }

    /// Every hash a drawable lists: rig sets, value records, and the
    /// material its hair is made of ([`crate::hair_colour::HairColours::fibres`]).
    pub fn lists(&self, drawable: u64) -> &[u32] {
        self.drawables.get(&drawable).map_or(&[], Vec::as_slice)
    }

    /// What each drawable's rigs read, of what all of them list: a drawable
    /// tells the others about itself (how thick a shirt is, that a necklace
    /// goes over it), so each reads the nearest under it, or for what it does
    /// not list itself the outermost over it, never its own.
    fn told(&self, drawables: &[Wear]) -> Vec<HashMap<u32, f32>> {
        let mut out: Vec<&Wear> = drawables.iter().collect();
        out.sort_by_key(|d| d.layer);
        drawables.iter().map(|wear| {
            let own: HashSet<u32> = self.listed(wear.drawable).map(|(id, _)| id).collect();
            let (under, over): (Vec<&Wear>, Vec<&Wear>) = out.iter().copied().filter(|d| d.drawable != wear.drawable).partition(|d| d.layer < wear.layer);
            let mut told: HashMap<u32, f32> = over.iter().flat_map(|d| self.listed(d.drawable)).filter(|(id, _)| !own.contains(id)).collect();
            told.extend(under.iter().flat_map(|d| self.listed(d.drawable)));
            told
        }).collect()
    }

    /// The rigs of a drawable's rig sets and of those the part brings
    /// (`sets`), by priority, the pose's first. Coarser levels of
    /// detail of a rig ("LOD2_…", "…_LOD2_…") move the same bones again and
    /// are left out.
    pub fn rigs(&self, drawable: u64, sets: &[u32]) -> Vec<&RigEntry> {
        let mut out: Vec<&RigEntry> = self.drawables.get(&drawable).into_iter().flatten().chain(sets)
            .filter_map(|h| self.sets.get(h)).flatten()
            .filter(|e| {
                let name = e.path.rsplit('/').next().unwrap_or_default();
                !name.split('_').any(|word| word.strip_prefix("lod").is_some_and(|n| n.parse().is_ok_and(|n: u8| n != 0)))
            })
            .collect();
        out.sort_by(|a, b| (!a.pose, a.priority, &a.path).cmp(&(!b.pose, b.priority, &b.path)));
        out.dedup_by(|a, b| a.path == b.path);
        out
    }
}

/// A bone a drawable carries for itself, hung from a bone named by hash.
#[derive(Debug, Clone)]
pub struct OwnBone {
    pub name: u32,
    pub parent: u32,
    pub translation: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
}

/// The bones of the skeletons a drawable at `drawable` carries: several
/// 128-byte skeleton headers, one after another.
pub fn own_bones(b: &[u8], drawable: usize) -> Vec<OwnBone> {
    let pointer = |at: usize| -> Option<usize> {
        let x = u64::from_le_bytes(b.get(at..at.checked_add(8)?)?.try_into().ok()?);
        x.checked_sub(0x5000_0000).filter(|&v| v < b.len() as u64).map(|v| v as usize)
    };
    let hash = |at: usize| b.get(at..at + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()));
    let mut out = Vec::new();
    let Some(first) = pointer(drawable + 0x18) else { return out };
    for k in 0..16 {
        let header = first + 0x80 * k;
        let Ok(bones) = crate::animation::skeleton_at(b, header) else { break };
        let Some(array) = pointer(header + 0x28) else { break };
        for (i, bone) in bones.iter().enumerate() {
            let at = array + 80 * i;
            // Only a skeleton's root hangs from the body's bone its entries name.
            let parent = match bone.parent {
                Some(p) => bones.get(p).map(|p| joaat(&p.name)),
                None => hash(at + 0x2c),
            };
            let (Some(name), Some(parent)) = (hash(at + 0x1c), parent) else { continue };
            if name == joaat(&bone.name) && parent != 0 {
                out.push(OwnBone { name, parent, translation: bone.translation, rotation: bone.rotation, scale: bone.scale });
            }
        }
    }
    out
}

#[derive(Clone, Copy)]
struct Local {
    translation: [f32; 3],
    rotation: [f32; 4],
    scale: [f32; 3],
}

impl Local {
    fn channel(&self, kind: u16) -> Option<[f32; 4]> {
        let pad = |v: [f32; 3]| [v[0], v[1], v[2], 0.0];
        match kind {
            rig::TRANSLATION => Some(pad(self.translation)),
            rig::ROTATION => Some(self.rotation),
            rig::SCALE => Some(pad(self.scale)),
            _ => None,
        }
    }

    fn set(&mut self, kind: u16, v: [f32; 4]) {
        if v.iter().any(|x| !x.is_finite()) {
            return;
        }
        match kind {
            rig::TRANSLATION => self.translation = [v[0], v[1], v[2]],
            rig::ROTATION => self.rotation = v,
            rig::SCALE => self.scale = [v[0], v[1], v[2]],
            _ => {}
        }
    }

    fn matrix(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(Vec3::from(self.scale), Quat::from_array(self.rotation).normalize(), Vec3::from(self.translation))
    }
}

/// For each bone, by name hash: what takes a vertex from the mesh as stored
/// to its place on the shaped character.
pub type Moves = HashMap<u32, Mat4>;

#[derive(Default)]
pub struct Posed {
    /// The body skeleton's bones.
    pub body: Moves,
    /// Each drawable's own bones, in the order the drawables were given.
    pub own: Vec<Moves>,
}

/// A drawable to put on the body.
#[derive(Debug, Clone, Default)]
pub struct Wear {
    /// Its 64-bit name hash.
    pub drawable: u64,
    /// Rig sets its part brings besides ([`crate::characters::Worn::rig_sets`]).
    pub sets: Vec<u32>,
    pub bones: Vec<OwnBone>,
    /// How far out it is worn ([`crate::characters::layer`]).
    pub layer: u32,
}

/// Runs the rigs the drawables bring. `numbers` are the body's and the
/// outfit's. `record` finds a rig's bytes.
pub fn pose<'a>(
    data: &ShapeData,
    skeleton: &[Bone],
    drawables: &[Wear],
    numbers: &HashMap<u32, f32>,
    record: impl Fn(&RigEntry) -> Option<&'a [u8]>,
) -> Posed {
    let names: Vec<u32> = skeleton.iter().map(|b| joaat(&b.name)).collect();
    let rest: HashMap<u32, Local> = names.iter().zip(skeleton)
        .map(|(&n, b)| (n, Local { translation: b.translation, rotation: b.rotation, scale: b.scale }))
        .collect();
    let told = data.told(drawables);
    let parse = |entry: &RigEntry| Rig::parse(record(entry)?).filter(Rig::is_known);
    let run = |k: usize, rig: &Rig, own: &HashMap<u32, Local>, body: &HashMap<u32, Local>| {
        rig.run(|kind, id| {
            if kind == rig::NUMBER {
                return Some([numbers.get(&id).or_else(|| told[k].get(&id)).copied().unwrap_or(0.0), 0.0, 0.0, 0.0]);
            }
            own.get(&id).or_else(|| body.get(&id)).and_then(|l| l.channel(kind))
        })
    };

    // The body first: each rig once, whoever brings it. The pose's rigs
    // carry one skeleton's animation to another; at rest there is none.
    let mut body = rest.clone();
    let mut entries: Vec<(usize, &RigEntry)> = drawables.iter().enumerate().flat_map(|(k, d)| data.rigs(d.drawable, &d.sets).into_iter().map(move |e| (k, e))).filter(|(_, e)| !e.pose).collect();
    entries.sort_by(|(_, a), (_, b)| (a.priority, &a.path).cmp(&(b.priority, &b.path)));
    let mut seen = HashSet::new();
    for (k, entry) in entries.into_iter().filter(|(_, e)| seen.insert(e.path.clone())) {
        let Some(rig) = parse(entry).filter(|r| r.bones().all(|b| rest.contains_key(&b))) else { continue };
        for o in run(k, &rig, &HashMap::new(), &body).into_iter().flatten() {
            if let Some(local) = body.get_mut(&o.bone) {
                local.set(o.kind, o.value);
            }
        }
    }

    // Global transforms of the body, at rest and shaped.
    let globals = |locals: &HashMap<u32, Local>| {
        let mut out: Vec<Option<Mat4>> = vec![None; skeleton.len()];
        for i in 0..skeleton.len() {
            let mut chain = vec![i];
            while let Some(p) = skeleton[*chain.last().unwrap()].parent.filter(|&p| out[p].is_none() && chain.len() <= skeleton.len()) {
                chain.push(p);
            }
            for &k in chain.iter().rev() {
                let above = skeleton[k].parent.and_then(|p| out[p]).unwrap_or(Mat4::IDENTITY);
                out[k] = Some(above * locals[&names[k]].matrix());
            }
        }
        names.iter().copied().zip(out.into_iter().flatten()).collect::<HashMap<u32, Mat4>>()
    };
    let moved = |from: &HashMap<u32, Mat4>, to: &HashMap<u32, Mat4>| -> Moves { from.iter().filter_map(|(&n, &m)| Some((n, *to.get(&n)? * invert(m)?))).collect() };
    let (still, shaped) = (globals(&rest), globals(&body));
    let moves = moved(&still, &shaped);

    // The bones every drawable brings: one may hang from another's, as
    // glasses do from the ears the head carries.
    // Drawables share those of one name, as they share the body's: a shirt
    // pushes the bones of the necklace over it.
    let mut brought: HashMap<u32, Local> = HashMap::new();
    for b in drawables.iter().flat_map(|d| &d.bones).filter(|b| !still.contains_key(&b.name)) {
        brought.entry(b.name).or_insert(Local { translation: b.translation, rotation: b.rotation, scale: b.scale });
    }

    /// A drawable as its rigs run.
    struct Worn {
        /// The bones it brings, as stored. A bone the body skeleton also
        /// has stays the body's.
        bind: HashMap<u32, Local>,
        /// Where it puts bones of the body's that only it uses: a watch
        /// hangs from one that stands at the feet until its rig takes it
        /// to a wrist.
        placed: HashMap<u32, Local>,
        places: bool,
    }
    let mut worn: Vec<Worn> = drawables.iter().map(|wear| {
        let bind: HashMap<u32, Local> = wear.bones.iter().filter(|b| !still.contains_key(&b.name))
            .map(|b| (b.name, Local { translation: b.translation, rotation: b.rotation, scale: b.scale })).collect();
        Worn { bind, placed: body.clone(), places: false }
    }).collect();
    // All in one line by priority, not a drawable at a time: what is worn
    // under a garment is fitted to bones of that garment's, once they moved.
    let mut entries: Vec<(usize, &RigEntry)> = drawables.iter().enumerate().filter(|(_, wear)| !wear.bones.is_empty())
        .flat_map(|(k, wear)| data.rigs(wear.drawable, &wear.sets).into_iter().map(move |e| (k, e))).collect();
    entries.sort_by(|(_, a), (_, b)| (!a.pose, a.priority, &a.path).cmp(&(!b.pose, b.priority, &b.path)));
    let mut touched = HashSet::new();
    for (k, entry) in entries {
        let Some(rig) = parse(entry) else { continue };
        let w = &mut worn[k];
        let of_own = rig.bones().any(|b| w.bind.contains_key(&b));
        if entry.pose && !of_own {
            continue;
        }
        for o in run(k, &rig, &brought, &w.placed).into_iter().flatten() {
            if let Some(local) = brought.get_mut(&o.bone) {
                local.set(o.kind, o.value);
                touched.insert(o.bone);
            } else if of_own && let Some(local) = w.placed.get_mut(&o.bone) {
                local.set(o.kind, o.value);
                w.places = true;
            }
        }
    }

    let own = drawables.iter().zip(&worn).map(|(wear, Worn { bind, placed, places })| {
        if wear.bones.is_empty() {
            return Moves::new();
        }
        let locals: HashMap<u32, Local> = bind.iter().map(|(&b, &l)| (b, if touched.contains(&b) { brought[&b] } else { l })).collect();
        let on = if *places { globals(placed) } else { shaped.clone() };
        let parents: HashMap<u32, u32> = wear.bones.iter().map(|b| (b.name, b.parent)).collect();
        fn global(name: u32, locals: &HashMap<u32, Local>, parents: &HashMap<u32, u32>, body: &HashMap<u32, Mat4>, depth: usize) -> Option<Mat4> {
            if let Some(m) = body.get(&name) {
                return Some(*m);
            }
            if depth > 32 {
                return None;
            }
            Some(global(*parents.get(&name)?, locals, parents, body, depth + 1)? * locals.get(&name)?.matrix())
        }
        let mut out = if *places { moved(&still, &on) } else { Moves::new() };
        out.extend(wear.bones.iter().filter(|b| bind.contains_key(&b.name)).filter_map(|b| {
            let from = global(b.name, bind, &parents, &still, 0)?;
            let to = global(b.name, &locals, &parents, &on, 0)?;
            Some((b.name, to * invert(from)?))
        }));
        out
    }).collect();

    Posed { body: moves, own }
}

fn invert(m: Mat4) -> Option<Mat4> {
    (m.determinant().abs() > 1e-12).then(|| m.inverse())
}

/// Moves a mesh's skinned vertices. `palettes` holds each part's bone name
/// hashes. A bone with no move (none the rigs reach) keeps its share of a
/// vertex where it is. Returns how many moved.
pub fn apply(mesh: &mut crate::mesh::Mesh, palettes: &[Vec<u32>], own: &Moves, body: &Moves) -> usize {
    let moves = vertex_moves(mesh, palettes, own, body);
    let mut moved = 0;
    for (v, m) in moves.iter().enumerate() {
        let Some(m) = m else { continue };
        mesh.positions[v] = m.transform_point3(Vec3::from(mesh.positions[v])).to_array();
        // Normals take the inverse transpose, or a scaled bone tilts them.
        if let Some(n) = mesh.normals.get_mut(v) {
            let normal = glam::Mat3::from_mat4(*m).inverse().transpose();
            if normal.is_finite() {
                *n = (normal * Vec3::from(*n)).normalize_or_zero().to_array();
            }
        }
        moved += 1;
    }
    moved
}

/// What [`apply`] does to each vertex: its bones' moves blended by its
/// weights, None where none of its bones move (or the mesh's parts and
/// `palettes` differ).
pub fn vertex_moves(mesh: &crate::mesh::Mesh, palettes: &[Vec<u32>], own: &Moves, body: &Moves) -> Vec<Option<Mat4>> {
    let mut out = vec![None; mesh.positions.len()];
    if palettes.len() != mesh.parts.len() {
        return out;
    }
    let mut done = vec![false; mesh.positions.len()];
    for (part, palette) in mesh.parts.iter().zip(palettes) {
        let bones: Vec<Option<Mat4>> = palette.iter().map(|h| own.get(h).or_else(|| body.get(h)).copied()).collect();
        let range = part.start as usize..(part.start + part.count) as usize;
        for &v in mesh.indices.get(range).unwrap_or_default() {
            let v = v as usize;
            if done.get(v) != Some(&false) {
                continue;
            }
            done[v] = true;
            let (Some(joints), Some(weights)) = (mesh.joints.get(v), mesh.weights.get(v)) else { continue };
            let mut sum = Mat4::ZERO;
            let mut total = 0.0;
            let mut any = false;
            for k in 0..8 {
                if weights[k] == 0 {
                    continue;
                }
                let w = f32::from(weights[k]);
                let m = bones.get(joints[k] as usize).copied().flatten();
                any |= m.is_some();
                sum += m.unwrap_or(Mat4::IDENTITY) * w;
                total += w;
            }
            if any && total > 0.0 {
                out[v] = Some(sum * (1.0 / total));
            }
        }
    }
    out
}

/// The moves that take a skeleton from rest to `posed` (a local transform
/// per bone, as [`crate::animation::apply_frame`] leaves them), by bone
/// name hash.
pub fn pose_moves(skeleton: &[Bone], posed: &[crate::animation::LocalTransform]) -> Moves {
    let rest: Vec<Mat4> = skeleton.iter().map(|b| Local { translation: b.translation, rotation: b.rotation, scale: b.scale }.matrix()).collect();
    let now: Vec<Mat4> = posed.iter().map(|l| Local { translation: l.translation, rotation: l.rotation, scale: l.scale }.matrix()).collect();
    let globals = |locals: &[Mat4]| {
        let mut out: Vec<Option<Mat4>> = vec![None; skeleton.len()];
        for i in 0..skeleton.len() {
            let mut chain = vec![i];
            while let Some(p) = skeleton[*chain.last().unwrap()].parent.filter(|&p| out[p].is_none() && chain.len() <= skeleton.len()) {
                chain.push(p);
            }
            for &k in chain.iter().rev() {
                let above = skeleton[k].parent.and_then(|p| out[p]).unwrap_or(Mat4::IDENTITY);
                out[k] = Some(above * locals.get(k).copied().unwrap_or(Mat4::IDENTITY));
            }
        }
        out
    };
    let (still, moved) = (globals(&rest), globals(&now));
    let mut out: Moves = skeleton.iter().zip(still.iter().zip(&moved)).filter_map(|(b, (s, m))| Some((joaat(&b.name), (*m)? * invert((*s)?)?))).collect();
    // Palettes name the skeleton's root by tag 0, not by its name's hash.
    if let Some(root) = skeleton.iter().position(|b| b.parent.is_none()).and_then(|k| out.get(&joaat(&skeleton[k].name)).copied()) {
        out.entry(0).or_insert(root);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_numbers_override_whole_body_ones() {
        let mut data = ShapeData::default();
        data.records.insert(1, vec![(10, 1.0), (11, 0.5)]);
        data.records.insert(2, vec![(10, 0.25)]);
        let got = data.numbers(&[(2, false), (1, true)]);
        assert_eq!((got[&10], got[&11]), (0.25, 0.5));
    }

    #[test]
    fn drawables_are_told_of_the_others() {
        let mut data = ShapeData::default();
        data.records.insert(1, vec![(10, 0.666), (11, 1.0)]);
        data.records.insert(2, vec![(10, 0.333)]);
        data.drawables.insert(7, vec![1]);
        data.drawables.insert(8, vec![2]);
        let wear = |drawable, layer| Wear { drawable, sets: vec![], bones: vec![], layer };
        // In any order: a coat over both, a shirt, a vest under it, a chain.
        let got = data.told(&[wear(9, 70), wear(8, 65), wear(7, 54), wear(5, 9)]);
        assert_eq!((got[0][&10], got[0][&11]), (0.333, 1.0));
        assert_eq!((got[1][&10], got[1][&11]), (0.666, 1.0));
        assert!(got[2].is_empty());
        assert_eq!((got[3][&10], got[3][&11]), (0.333, 1.0));
    }

    #[test]
    fn coarse_levels_of_detail_are_left_out() {
        let mut data = ShapeData::default();
        let entry = |path: &str, priority| RigEntry { dictionary: String::new(), path: path.into(), priority, pose: false };
        data.sets.insert(5, vec![entry("a/lod0_body", 2), entry("a/lod2_body", 3), entry("a/heels_lod2_female", 4), entry("a/chest", 1)]);
        data.drawables.insert(9, vec![5, 6]);
        let got: Vec<&str> = data.rigs(9, &[]).iter().map(|e| e.path.as_str()).collect();
        assert_eq!(got, ["a/chest", "a/lod0_body"]);
    }

    #[test]
    fn vertices_follow_their_bones() {
        let mut mesh = crate::mesh::Mesh::default();
        mesh.positions = vec![[0.0; 3]; 3];
        mesh.indices = vec![0, 1, 2];
        mesh.parts = vec![crate::mesh::Part { start: 0, count: 3, shader: 0, bones: 2 }];
        mesh.joints = vec![[0, 1, 0, 0, 0, 0, 0, 0]; 3];
        mesh.weights = vec![[128, 127, 0, 0, 0, 0, 0, 0], [0, 255, 0, 0, 0, 0, 0, 0], [255, 0, 0, 0, 0, 0, 0, 0]];
        let body = Moves::from([(1, Mat4::from_translation(Vec3::X))]);
        // Bone 2 is unknown: its share stays put, and a vertex with only it stays.
        assert_eq!(apply(&mut mesh, &[vec![1, 2]], &Moves::new(), &body), 2);
        assert!((mesh.positions[0][0] - 128.0 / 255.0).abs() < 1e-6);
        assert_eq!(&mesh.positions[1..], [[0.0; 3], [1.0, 0.0, 0.0]]);
    }

    #[test]
    fn normals_stay_square_to_a_stretched_surface() {
        let mut mesh = crate::mesh::Mesh::default();
        mesh.positions = vec![[0.0; 3]; 3];
        mesh.normals = vec![[1.0, 1.0, 0.0]; 3];
        mesh.indices = vec![0, 1, 2];
        mesh.parts = vec![crate::mesh::Part { start: 0, count: 3, shader: 0, bones: 1 }];
        mesh.joints = vec![[0; 8]; 3];
        mesh.weights = vec![[255, 0, 0, 0, 0, 0, 0, 0]; 3];
        // Twice as wide in X: the surface x + y = 0 becomes x/2 + y = 0.
        let body = Moves::from([(1, Mat4::from_scale(Vec3::new(2.0, 1.0, 1.0)))]);
        apply(&mut mesh, &[vec![1]], &Moves::new(), &body);
        let want = Vec3::new(0.5, 1.0, 0.0).normalize();
        assert!(Vec3::from(mesh.normals[0]).distance(want) < 1e-5);
    }
}
