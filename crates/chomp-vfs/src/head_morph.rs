//! Experimental decoding of the packed per-vertex head shape (resource 0x67).
use crate::mesh::Mesh;

/// Apply the shape to a compatible base head. Validate the whole input first,
/// so a missing or incompatible shape cannot partially alter the mesh.
pub fn apply(mesh: &mut Mesh, data: &[u8], virtual_size: usize) -> Result<(), &'static str> {
    let u32_at = |at: usize| -> Option<u32> { Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?)) };
    let physical = virtual_size & !15;
    let words = u32_at(0x78).ok_or("missing shape header")? as usize;
    let bytes = words.checked_mul(4).ok_or("invalid shape size")?;
    if bytes < 32 || (bytes - 32) % 8 != 0 || physical.checked_add(bytes).is_none_or(|end| end > data.len())
        || u32_at(0x88) != Some(0x6000_0000) || u32_at(physical) != Some(1) {
        return Err("unsupported shape format");
    }
    let count = (bytes - 32) / 8;
    if count != 8983 || mesh.morph_indices.len() != mesh.positions.len() || mesh.morph_indices.is_empty()
        || mesh.morph_indices.iter().any(|&i| i == 0 || usize::from(i) > count) {
        return Err("shape and vertex indices do not match");
    }
    let mut min = [0.0; 3];
    let mut scale = [0.0; 3];
    for k in 0..3 {
        min[k] = f32::from_bits(u32_at(physical + 4 + k * 4).ok_or("missing shape bounds")?);
        scale[k] = f32::from_bits(u32_at(physical + 16 + k * 4).ok_or("missing shape scale")?);
        if !min[k].is_finite() || !scale[k].is_finite() || scale[k] < 0.0 { return Err("invalid shape bounds"); }
    }
    let mut positions = mesh.positions.clone();
    for (p, &encoded) in positions.iter_mut().zip(&mesh.morph_indices) {
        let at = physical + 32 + (usize::from(encoded) - 1) * 8;
        let value = u64::from_le_bytes(data[at..at + 8].try_into().unwrap());
        let q = [(value >> 8) & 0xff_ffff, (value & 0xff) | ((value >> 24) & 0xff_ff00), value >> 48];
        for k in 0..3 {
            let delta = q[k] as f32 * scale[k] + min[k];
            if !delta.is_finite() || delta.abs() > 0.2 { return Err("unreasonable shape displacement"); }
            p[k] += delta;
        }
    }
    mesh.positions = positions;
    mesh.recalculate_normals();
    Ok(())
}
