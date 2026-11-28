//! CPU skinning utilities for animated meshes.
//!
//! Joint indices address the supplied palette, not the entire skeleton.
use glam::{Mat3, Mat4, Vec3};

/// A deformed copy of the input vertex positions and normals.
pub struct Deformed {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
}

/// Compose local transforms through a hierarchy, allowing parents to appear in any order.
pub fn world_transforms(local: &[Mat4], parents: &[Option<usize>]) -> Result<Vec<Mat4>, String> {
    if local.len() != parents.len() {
        return Err("bone and parent counts differ".into());
    }
    let mut state = vec![0u8; local.len()];
    let mut world = vec![Mat4::IDENTITY; local.len()];
    for i in 0..local.len() {
        let mut path = Vec::new();
        let mut cursor = Some(i);
        while let Some(k) = cursor {
            if k >= local.len() {
                return Err("bone parent outside skeleton".into());
            }
            if state[k] == 2 {
                break;
            }
            if state[k] == 1 {
                return Err("cyclic bone hierarchy".into());
            }
            if !local[k].is_finite() {
                return Err("invalid local transform".into());
            }
            state[k] = 1;
            path.push(k);
            cursor = parents[k];
        }
        while let Some(k) = path.pop() {
            world[k] = match parents[k] {
                Some(parent) => world[parent] * local[k],
                None => local[k],
            };
            if !world[k].is_finite() {
                return Err("invalid world transform".into());
            }
            state[k] = 2;
        }
    }
    Ok(world)
}

/// Combine animated bone transforms with the inverse rest transforms in palette order.
/// Unknown palette entries are rejected so a model cannot silently use another bone.
pub fn palette_matrices(
    rest_world: &[Mat4],
    pose_world: &[Mat4],
    palette: &[Option<usize>],
) -> Result<Vec<Mat4>, String> {
    if rest_world.len() != pose_world.len() {
        return Err("rest and pose skeleton lengths differ".into());
    }
    palette
        .iter()
        .map(|entry| {
            let i = entry.ok_or("bone palette contains an unknown or ambiguous bone")?;
            let bind = *rest_world.get(i).ok_or("bone index outside skeleton")?;
            let pose = *pose_world.get(i).ok_or("bone index outside pose")?;
            let determinant = bind.determinant();
            if !bind.is_finite()
                || !pose.is_finite()
                || !determinant.is_finite()
                || determinant.abs() < 1e-10
            {
                return Err("invalid bone transform".into());
            }
            Ok(pose * bind.inverse())
        })
        .collect()
}

/// Apply up to eight palette influences to each vertex. Empty weights leave a vertex unchanged.
/// The caller supplies one geometry's palette, matching its local joint indices.
pub fn deform(
    positions: &[[f32; 3]],
    normals: &[[f32; 3]],
    joints: &[[u8; 8]],
    weights: &[[u8; 8]],
    matrices: &[Mat4],
) -> Result<Deformed, String> {
    let n = positions.len();
    if normals.len() != n || joints.len() != n || weights.len() != n {
        return Err("vertex attribute counts differ".into());
    }
    let normal_matrices: Vec<Mat3> = matrices
        .iter()
        .map(|m| {
            let basis = Mat3::from_mat4(*m);
            let det = basis.determinant();
            if !m.is_finite() || !det.is_finite() || det.abs() < 1e-10 {
                return Err("invalid skinning matrix".into());
            }
            Ok(basis.inverse().transpose())
        })
        .collect::<Result<_, String>>()?;
    let mut out = Deformed {
        positions: Vec::with_capacity(n),
        normals: Vec::with_capacity(n),
    };
    for i in 0..n {
        let p = Vec3::from(positions[i]);
        let normal = Vec3::from(normals[i]);
        if !p.is_finite() || !normal.is_finite() {
            return Err("invalid vertex".into());
        }
        let total: u32 = weights[i].iter().map(|&w| w as u32).sum();
        if total == 0 {
            out.positions.push(positions[i]);
            out.normals.push(normals[i]);
            continue;
        }
        let mut result = Vec3::ZERO;
        let mut result_normal = Vec3::ZERO;
        for k in 0..8 {
            let weight = weights[i][k];
            if weight == 0 {
                continue;
            }
            let j = joints[i][k] as usize;
            let mat = matrices.get(j).ok_or("vertex joint outside bone palette")?;
            let nm = normal_matrices
                .get(j)
                .ok_or("vertex joint outside bone palette")?;
            let f = weight as f32 / total as f32;
            result += mat.transform_point3(p) * f;
            result_normal += (*nm * normal) * f;
        }
        if !result.is_finite() || !result_normal.is_finite() {
            return Err("invalid deformed vertex".into());
        }
        out.positions.push(result.to_array());
        out.normals
            .push(result_normal.try_normalize().unwrap_or(normal).to_array());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn skin_blends_two_bones_and_preserves_unweighted_vertices() {
        let positions = [[1., 0., 0.], [2., 0., 0.]];
        let normals = [[0., 0., 1.]; 2];
        let joints = [[0, 1, 0, 0, 0, 0, 0, 0], [0; 8]];
        let weights = [[128, 127, 0, 0, 0, 0, 0, 0], [0; 8]];
        let m = [
            Mat4::IDENTITY,
            Mat4::from_translation(Vec3::new(2., 0., 0.)),
        ];
        let result = deform(&positions, &normals, &joints, &weights, &m).unwrap();
        assert!((result.positions[0][0] - (1. + 254. / 255.)).abs() < 1e-6);
        assert_eq!(result.positions[1], positions[1]);
        assert_eq!(result.normals, normals);
    }
    #[test]
    fn skin_rejects_unmapped_and_invalid_indices() {
        assert!(palette_matrices(&[Mat4::IDENTITY], &[Mat4::IDENTITY], &[None]).is_err());
        assert!(
            deform(
                &[[0.; 3]],
                &[[0., 0., 1.]],
                &[[2; 8]],
                &[[1; 8]],
                &[Mat4::IDENTITY]
            )
            .is_err()
        );
    }
    #[test]
    fn composes_out_of_order_hierarchy_and_rejects_cycles() {
        let local = [
            Mat4::from_translation(Vec3::Y),
            Mat4::from_translation(Vec3::X),
        ];
        let world = world_transforms(&local, &[Some(1), None]).unwrap();
        assert_eq!(world[0].transform_point3(Vec3::ZERO), Vec3::new(1., 1., 0.));
        assert!(world_transforms(&local, &[Some(1), Some(0)]).is_err());
        assert!(world_transforms(&local, &[Some(2), None]).is_err());
    }
    #[test]
    fn rest_pose_gives_identity() {
        let rest = Mat4::from_translation(Vec3::new(2., 3., 4.));
        let m = palette_matrices(&[rest], &[rest], &[Some(0)]).unwrap()[0];
        assert!((m.transform_point3(Vec3::ONE) - Vec3::ONE).length() < 1e-6);
    }
}
