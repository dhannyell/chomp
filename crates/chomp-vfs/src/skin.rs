//! Which skeleton bone each of a skinned mesh's joint numbers means, and the
//! one skeleton an export needs for them.
//!
//! A vertex's joint numbers are local to its model. A model with a palette
//! (hashes of bone names) is looked up in a reference skeleton, in the one
//! the file itself carries, or in both together (accessories add bones of
//! their own to a character's). Fragments have no palette: their numbers
//! point into their own skeleton. A bone found nowhere gets a stand-in, so
//! that no weight is lost.

use crate::animation::{resolve_bone_palette, Bone};
use crate::mesh::Mesh;
use std::collections::HashMap;

/// Where one geometry's joint numbers point.
#[derive(Debug, Clone)]
pub enum Joints {
    /// Into the file's own skeleton, number for number.
    Own,
    /// Into this list of bone name hashes.
    Palette(Vec<u32>),
}

/// The skeleton built for an export, from the skeletons its meshes use.
#[derive(Debug, Default)]
pub struct Skeleton {
    pub bones: Vec<Bone>,
    /// How many bones are stand-ins.
    pub missing: usize,
    stand_ins: HashMap<String, usize>,
}

impl Skeleton {
    /// Adds the bones of `source` that are not here yet (by name) and
    /// returns where each of them is. Repeated names within `source` stay
    /// apart.
    fn merge(&mut self, source: &[Bone]) -> Vec<usize> {
        let before = self.bones.len();
        let mut known: HashMap<String, usize> = HashMap::new();
        for (i, bone) in self.bones.iter().enumerate() {
            known.entry(bone.name.clone()).or_insert(i);
        }
        let mut added = Vec::new();
        let at: Vec<usize> = source
            .iter()
            .enumerate()
            .map(|(i, bone)| {
                known.get(&bone.name).copied().unwrap_or_else(|| {
                    self.bones.push(bone.clone());
                    added.push(i);
                    self.bones.len() - 1
                })
            })
            .collect();
        for (k, i) in added.into_iter().enumerate() {
            self.bones[before + k].parent = source[i].parent.map(|p| at[p]);
        }
        at
    }

    /// A root bone for one no skeleton has, at `position`.
    fn stand_in(&mut self, name: String, position: [f32; 3]) -> usize {
        if let Some(&i) = self.stand_ins.get(&name) {
            return i;
        }
        self.bones.push(Bone { name: name.clone(), parent: None, rotation: [0., 0., 0., 1.], translation: position, scale: [1.; 3] });
        self.stand_ins.insert(name, self.bones.len() - 1);
        self.missing += 1;
        self.bones.len() - 1
    }

    /// The mesh's joint numbers as numbers into [`Skeleton::bones`], which
    /// grows as needed. `joints` has one entry for each of the mesh's parts;
    /// `own` is the file's skeleton and `reference` the one chosen for it.
    pub fn bind(&mut self, mesh: &Mesh, joints: &[Joints], own: Option<&[Bone]>, reference: Option<&[Bone]>) -> Result<Vec<[u16; 8]>, String> {
        if joints.len() != mesh.parts.len() {
            return Err("Inconsistent mesh layout".into());
        }
        let own = own.unwrap_or(&[]);
        let reference = reference.unwrap_or(&[]);
        // One choice of skeletons for the whole mesh: a single one when it
        // has every bone the palettes name.
        let wanted: Vec<u32> = joints.iter().filter_map(|j| match j { Joints::Palette(p) => Some(p), Joints::Own => None }).flatten().copied().collect();
        let found = |bones: &[Bone]| resolve_bone_palette(&wanted, bones).iter().flatten().count();
        let (in_reference, in_own) = (found(reference), found(own));
        let direct = joints.iter().any(|j| matches!(j, Joints::Own));
        let use_reference = !wanted.is_empty() && in_reference > 0 && (in_reference == wanted.len() || in_own < wanted.len());
        let use_own = direct || (in_own > 0 && !(use_reference && in_reference == wanted.len()));
        let reference_at = if use_reference { self.merge(reference) } else { Vec::new() };
        let own_at = if use_own { self.merge(own) } else { Vec::new() };

        let mut out: Vec<[u16; 8]> = vec![[0; 8]; mesh.positions.len()];
        let mut done = 0usize;
        for (part, kind) in mesh.parts.iter().zip(joints) {
            let end = (part.start as usize).checked_add(part.count as usize).ok_or("Invalid indices")?;
            let indices = mesh.indices.get(part.start as usize..end).ok_or("Invalid indices")?;
            let last = indices.iter().copied().max().map_or(done, |x| x as usize + 1);
            if last < done || last > mesh.positions.len() || indices.iter().any(|&x| (x as usize) < done) {
                return Err("Overlapping vertex ranges are not supported".into());
            }
            let (palette, own_palette, reference_palette) = match kind {
                Joints::Own => (None, Vec::new(), Vec::new()),
                Joints::Palette(p) => (Some(p), resolve_bone_palette(p, own), resolve_bone_palette(p, reference)),
            };
            let mut resolved: [Option<usize>; 256] = [None; 256];
            for v in done..last {
                for k in 0..8 {
                    if mesh.weights[v][k] == 0 {
                        continue;
                    }
                    let local = mesh.joints[v][k] as usize;
                    let bone = match resolved[local] {
                        Some(bone) => bone,
                        None => {
                            let hit = match palette {
                                None => own_at.get(local).copied(),
                                Some(_) => reference_palette
                                    .get(local)
                                    .copied()
                                    .flatten()
                                    .and_then(|i| reference_at.get(i))
                                    .or_else(|| own_palette.get(local).copied().flatten().and_then(|i| own_at.get(i)))
                                    .copied(),
                            };
                            let bone = hit.unwrap_or_else(|| {
                                // Its name says what is known about it; it
                                // sits where the vertices it moves are.
                                let name = match palette.and_then(|p| p.get(local)) {
                                    Some(hash) => format!("bone_{hash:08x}"),
                                    None => format!("b{local}"),
                                };
                                let at = weighted_mean(mesh, done..last, local);
                                self.stand_in(name, at)
                            });
                            resolved[local] = Some(bone);
                            bone
                        }
                    };
                    out[v][k] = u16::try_from(bone).map_err(|_| "Skeleton exceeds GLB joint limit")?;
                }
            }
            done = last;
        }
        if done != mesh.positions.len() {
            return Err("Incomplete vertex ranges".into());
        }
        Ok(out)
    }
}

impl Skeleton {
    /// Hangs each stand-in from the known bone that shares the most weight
    /// with it on the vertices it moves, where it is: it then follows that
    /// bone (a face bone follows the head) instead of floating at the root.
    /// `meshes` are the meshes with their joints as numbers into
    /// [`Skeleton::bones`].
    pub fn adopt_stand_ins(&mut self, meshes: &[(&Mesh, &[[u16; 8]])]) {
        use glam::{Mat4, Quat, Vec3};
        let n = self.bones.len();
        let stand_in: Vec<bool> = (0..n).map(|i| self.stand_ins.values().any(|&s| s == i)).collect();
        let mut shared: HashMap<(usize, usize), u64> = HashMap::new();
        for (mesh, joints) in meshes {
            for (j, w) in joints.iter().zip(&mesh.weights) {
                for a in 0..8 {
                    let s = j[a] as usize;
                    if w[a] == 0 || !stand_in.get(s).copied().unwrap_or(false) {
                        continue;
                    }
                    for b in 0..8 {
                        let k = j[b] as usize;
                        if w[b] > 0 && k < n && !stand_in[k] {
                            *shared.entry((s, k)).or_default() += u64::from(w[a].min(w[b]));
                        }
                    }
                }
            }
        }
        let mut parent: HashMap<usize, (usize, u64)> = HashMap::new();
        for (&(s, k), &x) in &shared {
            let e = parent.entry(s).or_insert((k, x));
            if x > e.1 || (x == e.1 && k < e.0) {
                *e = (k, x);
            }
        }
        if parent.is_empty() {
            return;
        }
        let local = |b: &Bone| Mat4::from_scale_rotation_translation(Vec3::from(b.scale), Quat::from_array(b.rotation), Vec3::from(b.translation));
        let mut world: Vec<Option<Mat4>> = vec![None; n];
        fn at(i: usize, bones: &[Bone], local: &dyn Fn(&Bone) -> Mat4, world: &mut [Option<Mat4>]) -> Mat4 {
            if let Some(m) = world[i] {
                return m;
            }
            let m = bones[i].parent.map_or(local(&bones[i]), |p| at(p, bones, local, world) * local(&bones[i]));
            world[i] = Some(m);
            m
        }
        for (s, (p, _)) in parent {
            let to = at(p, &self.bones, &local, &mut world).inverse() * local(&self.bones[s]);
            let (scale, rotation, translation) = to.to_scale_rotation_translation();
            let bone = &mut self.bones[s];
            (bone.parent, bone.scale, bone.rotation, bone.translation) = (Some(p), scale.into(), rotation.to_array(), translation.into());
        }
    }
}

/// Where the vertices of `range` that joint `local` moves are, by weight.
fn weighted_mean(mesh: &Mesh, range: std::ops::Range<usize>, local: usize) -> [f32; 3] {
    let (mut sum, mut total) = ([0f64; 3], 0f64);
    for v in range {
        for k in 0..8 {
            let w = f64::from(mesh.weights[v][k]);
            if w > 0. && mesh.joints[v][k] as usize == local {
                for c in 0..3 {
                    sum[c] += f64::from(mesh.positions[v][c]) * w;
                }
                total += w;
            }
        }
    }
    sum.map(|s| if total > 0. { (s / total) as f32 } else { 0. })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::Part;
    use crate::rpf9::joaat;

    fn bone(name: &str, parent: Option<usize>) -> Bone {
        Bone { name: name.into(), parent, rotation: [0., 0., 0., 1.], translation: [0.; 3], scale: [1.; 3] }
    }

    fn triangle(joints: [u8; 3]) -> Mesh {
        Mesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 3., 0.]],
            indices: vec![0, 1, 2],
            parts: vec![Part { start: 0, count: 3, shader: 0, bones: 3 }],
            joints: joints.iter().map(|&j| [j, 0, 0, 0, 0, 0, 0, 0]).collect(),
            weights: vec![[255, 0, 0, 0, 0, 0, 0, 0]; 3],
            ..Default::default()
        }
    }

    #[test]
    fn hangs_stand_ins_from_the_bone_they_share_vertices_with() {
        let mut head = bone("head", Some(0));
        head.translation = [0., 0., 1.5];
        let reference = [bone("root", None), head];
        let mut mesh = triangle([0, 1, 1]);
        mesh.weights = vec![[128, 127, 0, 0, 0, 0, 0, 0]; 3];
        for j in &mut mesh.joints {
            j[1] = 0;
        }
        let palette = Joints::Palette(vec![joaat("head"), joaat("lip")]);
        let mut skeleton = Skeleton::default();
        let at = skeleton.bind(&mesh, &[palette], None, Some(&reference)).unwrap();
        let lip = skeleton.bones.iter().position(|b| b.name.starts_with("bone_")).unwrap();
        assert_eq!(skeleton.bones[lip].parent, None);
        let before = skeleton.bones[lip].translation;
        skeleton.adopt_stand_ins(&[(&mesh, &at)]);
        assert_eq!(skeleton.bones[lip].parent, Some(1));
        let t = skeleton.bones[lip].translation;
        assert!((0..3).all(|c| (t[c] - (before[c] - [0., 0., 1.5][c])).abs() < 1e-5), "{t:?} {before:?}");
    }

    #[test]
    fn joins_the_reference_and_the_files_own_bones() {
        let reference = [bone("root", None), bone("neck", Some(0))];
        // The accessory's own bone, listed before its parent.
        let own = [bone("charm", Some(1)), bone("neck", None)];
        let palette = Joints::Palette(vec![joaat("neck"), joaat("charm"), joaat("gone")]);
        let mut skeleton = Skeleton::default();
        let at = skeleton.bind(&triangle([0, 1, 2]), &[palette], Some(&own), Some(&reference)).unwrap();
        let names: Vec<&str> = skeleton.bones.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names[..3], ["root", "neck", "charm"]);
        assert_eq!([at[0][0], at[1][0], at[2][0]], [1, 2, 3]);
        assert_eq!(skeleton.bones[2].parent, Some(1));
        // The bone no skeleton has stands where its vertex is.
        assert_eq!((skeleton.missing, skeleton.bones[3].translation), (1, [0., 3., 0.]));
    }

    #[test]
    fn takes_one_skeleton_when_it_has_every_bone() {
        let reference = [bone("root", None), bone("neck", Some(0))];
        let own = [bone("tarp", None)];
        let mut skeleton = Skeleton::default();
        let palette = Joints::Palette(vec![joaat("tarp"); 3]);
        skeleton.bind(&triangle([0, 1, 2]), &[palette], Some(&own), Some(&reference)).unwrap();
        assert_eq!((skeleton.bones.len(), skeleton.missing), (1, 0));
    }

    #[test]
    fn numbers_into_the_own_skeleton_keep_repeated_names_apart() {
        let own = [bone("wheel", None), bone("wheel", Some(0))];
        let mut skeleton = Skeleton::default();
        let at = skeleton.bind(&triangle([0, 1, 2]), &[Joints::Own], Some(&own), None).unwrap();
        assert_eq!([at[0][0], at[1][0], at[2][0]], [0, 1, 2]);
        assert_eq!((skeleton.bones.len(), skeleton.bones[2].name.as_str()), (3, "b2"));
    }
}
