//! Local map placements from self-describing resident RPF9 metadata.

use crate::pso::Document;
use glam::{Mat3, Quat, Vec3};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PlacementKind {
    Entity,
    Prop,
    Grass,
}

pub struct Placement {
    pub model: u64,
    pub name: u32,
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    pub lod: u8,
    pub kind: PlacementKind,
}

fn word<const N: usize>(b: &[u8], at: usize) -> Option<[u8; N]> {
    b.get(at..at.checked_add(N)?)?.try_into().ok()
}
fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    word(b, at).map(u16::from_le_bytes)
}
fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    word(b, at).map(u32::from_le_bytes)
}
fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    word(b, at).map(u64::from_le_bytes)
}
fn f32_at(b: &[u8], at: usize) -> Option<f32> {
    let value = f32::from_bits(u32_at(b, at)?);
    value.is_finite().then_some(value)
}
fn vec3_at(b: &[u8], at: usize) -> Option<Vec3> {
    Some(Vec3::new(
        f32_at(b, at)?,
        f32_at(b, at + 4)?,
        f32_at(b, at + 8)?,
    ))
}

const MAP: u32 = 0xd359_3fa6; // CMapData
const ENTITY: u32 = 0xce50_1483; // CEntityDef
const BATCHES: u32 = 0xf14a_15be; // rage__fwInstancedMapData
const PROP: u32 = 0xba04_9770;
const GRASS: u32 = 0x7c47_5b5d;

struct Map<'a> {
    data: &'a [u8],
    doc: Document<'a>,
    root: &'a [u8],
    physical: usize,
}

impl<'a> Map<'a> {
    fn read(data: &'a [u8], virtual_size: usize) -> Option<Self> {
        let physical = virtual_size & !0xf;
        let doc = Document::resident_map(data, physical)?;
        let root_id = (u32_at(data, 0x20)? as usize).checked_sub(1)?;
        let &(kind, size, start) = doc.blocks.get(root_id)?;
        if kind != MAP {
            return None;
        }
        Some(Self {
            data,
            doc,
            root: data.get(start..start.checked_add(size)?)?,
            physical,
        })
    }

    fn field(&self, class: u32, offset: u32, kind: u8) -> bool {
        self.doc.structures.get(&class).is_some_and(|s| {
            s.fields
                .iter()
                .any(|f| f.offset == offset && f.kind == kind)
        })
    }

    fn resolve(&self, pointer: u64) -> Option<(u32, &'a [u8])> {
        if pointer & 0xff000 != 0 {
            return None;
        }
        let id = ((pointer & 0xfff) as usize).checked_sub(1)?;
        let &(class, len, start) = self.doc.blocks.get(id)?;
        let offset = usize::try_from(pointer >> 20).ok()?;
        if offset >= len {
            return None;
        }
        Some((
            class,
            self.data
                .get(start.checked_add(offset)?..start.checked_add(len)?)?,
        ))
    }

    fn array(&self, header: &[u8], at: usize, stride: usize) -> Option<(u32, &'a [u8])> {
        let count = u16_at(header, at + 8)? as usize;
        if count == 0 || count > u16_at(header, at + 10)? as usize {
            return None;
        }
        let pointer = u64_at(header, at)?;
        let (class, bytes) = self.resolve(pointer).or_else(|| {
            let offset = (pointer & 0x0fff_ffff) as usize;
            (pointer >> 28 == 6)
                .then_some((0, self.data.get(self.physical.checked_add(offset)?..)?))
        })?;
        Some((class, bytes.get(..count.checked_mul(stride)?)?))
    }

    fn entities(&self) -> Vec<Placement> {
        if !self.field(MAP, 0xd0, 0x52)
            || !self.field(ENTITY, 0x10, 0x34)
            || !self.field(ENTITY, 0x38, 0x32)
            || !self.field(ENTITY, 0x44, 0x4a)
            || !self.field(ENTITY, 0x54, 0x21)
            || !self.field(ENTITY, 0x58, 0x21)
            || !self.field(ENTITY, 0x7e, 0x60)
        {
            return Vec::new();
        }
        let Some((_, refs)) = self.array(self.root, 0xd0, 8) else {
            return Vec::new();
        };
        refs.chunks_exact(8)
            .filter_map(|slot| {
                let (class, record) = self.resolve(u64_at(slot, 0)?)?;
                if class != ENTITY {
                    return None;
                }
                let pose = Placement {
                    model: u64_at(record, 0x08)?,
                    name: u32_at(record, 0x44)?,
                    position: vec3_at(record, 0x38)?.to_array(),
                    rotation: [
                        -f32_at(record, 0x10)?,
                        -f32_at(record, 0x14)?,
                        -f32_at(record, 0x18)?,
                        f32_at(record, 0x1c)?,
                    ],
                    scale: [
                        f32_at(record, 0x54)?,
                        f32_at(record, 0x54)?,
                        f32_at(record, 0x58)?,
                    ],
                    lod: *record.get(0x7e)?,
                    kind: PlacementKind::Entity,
                };
                (pose.scale.iter().all(|s| (0.001..=100.).contains(s))
                    && (Quat::from_array(pose.rotation).length_squared() - 1.).abs() < 0.01)
                    .then_some(pose)
            })
            .collect()
    }

    fn batches(&self, center: Vec3, radius: f32, grass: bool, out: &mut Vec<Placement>) {
        self.batch_records(|record, array, stride, kind| {
            if grass || kind != PlacementKind::Grass {
                self.batch(record, array, stride, kind, center, radius, out)
            }
        });
    }

    fn batch_records(&self, mut visit: impl FnMut(&[u8], usize, usize, PlacementKind)) {
        if !self.doc.structures.get(&MAP).is_some_and(|s| {
            s.fields
                .iter()
                .any(|f| f.offset == 0x140 && f.reference == BATCHES)
        }) {
            return;
        }
        let Some(batches) = self.root.get(0x140..) else {
            return;
        };
        for (class, record_size, array, item_size, kind) in [
            (PROP, 368, 0x90, 64, PlacementKind::Prop),
            (GRASS, 416, 0x178, 16, PlacementKind::Grass),
        ] {
            for slot in [8, 0x18] {
                // Lists may be inline structures or references in the system page.
                if let Some((c, records)) = self.array(batches, slot, record_size)
                    && c == class
                {
                    for record in records.chunks_exact(record_size) {
                        visit(record, array, item_size, kind);
                    }
                } else if let Some((_, records)) = self.array(batches, slot, 8) {
                    for reference in records.chunks_exact(8) {
                        let Some((c, record)) = u64_at(reference, 0).and_then(|p| self.resolve(p))
                        else {
                            continue;
                        };
                        if c == class
                            && let Some(record) = record.get(..record_size)
                        {
                            visit(record, array, item_size, kind);
                        }
                    }
                }
            }
        }
    }

    fn batch(
        &self,
        record: &[u8],
        array: usize,
        item_size: usize,
        kind: PlacementKind,
        center: Vec3,
        radius: f32,
        out: &mut Vec<Placement>,
    ) {
        let Some(name) = u32_at(record, 0x44).filter(|&name| name != 0) else {
            return;
        };
        let model = u64_at(record, 8).unwrap_or(0);
        let Some((_, items)) = self.array(record, array, item_size) else {
            return;
        };
        let near = |p: Vec3| (p - center).truncate().length_squared() <= radius * radius;
        let bounds = if kind == PlacementKind::Grass {
            let (Some(lo), Some(hi)) = (vec3_at(record, 0x80), vec3_at(record, 0x90)) else {
                return;
            };
            if !hi.cmpge(lo).all() || !near(center.clamp(lo, hi)) {
                return;
            }
            let (mut a, mut b) = (
                f32_at(record, 0xa0).unwrap_or(1.),
                f32_at(record, 0xa4).unwrap_or(1.),
            );
            if !(0.01..=10.).contains(&a) || !(a..=10.).contains(&b) {
                a = 1.;
                b = 1.;
            }
            Some((lo, hi, a, b))
        } else {
            None
        };
        for item in items.chunks_exact(item_size) {
            let pose = if let Some((lo, hi, a, b)) = bounds {
                grass_pose(item, lo, hi, a, b)
            } else {
                prop_pose(item)
            };
            if let Some((pos, rotation, scale)) = pose.filter(|(p, _, _)| near(*p)) {
                out.push(Placement {
                    model,
                    name,
                    position: pos.to_array(),
                    rotation: rotation.to_array(),
                    scale: scale.to_array(),
                    lod: 5,
                    kind,
                });
            }
        }
    }
}

fn prop_pose(item: &[u8]) -> Option<(Vec3, Quat, Vec3)> {
    let r = [vec3_at(item, 0)?, vec3_at(item, 16)?, vec3_at(item, 32)?];
    let pos = Vec3::new(f32_at(item, 12)?, f32_at(item, 28)?, f32_at(item, 44)?);
    let columns = Mat3::from_cols(r[0], r[1], r[2]).transpose();
    let mut scale = Vec3::new(
        columns.x_axis.length(),
        columns.y_axis.length(),
        columns.z_axis.length(),
    );
    if !scale.to_array().iter().all(|s| (0.001..=100.).contains(s)) {
        return None;
    }
    if columns.determinant() < 0. {
        scale.x = -scale.x;
    }
    let basis = Mat3::from_cols(
        columns.x_axis / scale.x,
        columns.y_axis / scale.y,
        columns.z_axis / scale.z,
    );
    if (basis.determinant() - 1.).abs() > 0.01 {
        return None;
    }
    Some((pos, Quat::from_mat3(&basis).normalize(), scale))
}

fn grass_pose(
    item: &[u8],
    lo: Vec3,
    hi: Vec3,
    min_scale: f32,
    max_scale: f32,
) -> Option<(Vec3, Quat, Vec3)> {
    let pos = Vec3::new(
        u16_at(item, 0)? as f32,
        u16_at(item, 2)? as f32,
        u16_at(item, 4)? as f32,
    );
    let pos = lo + (hi - lo) * (pos / 65535.);
    let scale = min_scale + (max_scale - min_scale) * f32::from(*item.get(11)?) / 255.;
    Some((pos, Quat::IDENTITY, Vec3::splat(scale)))
}

pub fn placements(data: &[u8], virtual_size: usize) -> Option<Vec<Placement>> {
    let result = Map::read(data, virtual_size)?.entities();
    (!result.is_empty()).then_some(result)
}

pub fn placements_near(
    data: &[u8],
    virtual_size: usize,
    center: [f32; 3],
    radius: f32,
) -> Option<Vec<Placement>> {
    placements_near_filtered(data, virtual_size, center, radius, true)
}

pub fn placements_near_filtered(
    data: &[u8],
    virtual_size: usize,
    center: [f32; 3],
    radius: f32,
    grass: bool,
) -> Option<Vec<Placement>> {
    let map = Map::read(data, virtual_size)?;
    let center = Vec3::from(center);
    let mut result = map.entities();
    map.batches(center, radius, grass, &mut result);
    (!result.is_empty()).then_some(result)
}

/// Bounds of the entities and the instance batches, without expanding each batch.
pub fn placement_bounds(data: &[u8], virtual_size: usize) -> Option<([f32; 3], [f32; 3])> {
    let map = Map::read(data, virtual_size)?;
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    let mut include = |point: Vec3| {
        if point.is_finite() {
            lo = lo.min(point);
            hi = hi.max(point);
        }
    };
    for entity in map
        .entities()
        .into_iter()
        .filter(|p| matches!(p.lod, 0 | 5))
    {
        include(Vec3::from(entity.position));
    }
    map.batch_records(|record, array, stride, kind| {
        if kind == PlacementKind::Grass {
            if let (Some(min), Some(max)) = (vec3_at(record, 0x80), vec3_at(record, 0x90)) {
                include(min);
                include(max);
            }
        } else if let Some((_, items)) = map.array(record, array, stride) {
            for item in items.chunks_exact(stride) {
                if let (Some(x), Some(y), Some(z)) =
                    (f32_at(item, 12), f32_at(item, 28), f32_at(item, 44))
                {
                    include(Vec3::new(x, y, z));
                }
            }
        }
    });
    lo.cmple(hi).all().then_some((lo.to_array(), hi.to_array()))
}

/// Looks up the asset name bound to an archetype in a resident type file.
pub fn archetype_assets(
    data: &[u8],
    virtual_size: usize,
    names: &std::collections::HashSet<u32>,
) -> Vec<(u32, u32)> {
    const BASE: u32 = 0x82d6_fc83;
    let Some(doc) = Document::resident_map(data, virtual_size & !0xf) else {
        return Vec::new();
    };
    let Some(schema) = doc.structures.get(&BASE) else {
        return Vec::new();
    };
    let size = schema.size as usize;
    if !(0x8c..=1024).contains(&size) {
        return Vec::new();
    }
    doc.blocks
        .iter()
        .filter(|&&(kind, _, _)| kind == BASE)
        .flat_map(|&(_, bytes, start)| {
            data[start..start + bytes]
                .chunks_exact(size)
                .filter_map(|record| {
                    let name = u32_at(record, 0x74)?;
                    let asset = u32_at(record, 0x88)?;
                    (asset != 0 && names.contains(&name)).then_some((name, asset))
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prop_instance_uses_matrix_rows_and_world_translation() {
        let rows = [[0.0_f32, -3., 0., 12.], [2., 0., 0., -5.], [0., 0., 4., 7.]];
        let bytes: Vec<_> = rows
            .into_iter()
            .flatten()
            .flat_map(f32::to_le_bytes)
            .collect();
        let (pos, rotation, scale) = prop_pose(&bytes).unwrap();
        assert_eq!(pos, Vec3::new(12., -5., 7.));
        assert_eq!(scale, Vec3::new(2., 3., 4.));
        assert!((rotation * (Vec3::X * scale)).abs_diff_eq(Vec3::Y * 2., 0.0001));
    }

    #[test]
    fn grass_coordinates_stay_inside_the_batch_box() {
        let mut bytes = [0; 16];
        bytes[2..4].copy_from_slice(&u16::MAX.to_le_bytes());
        bytes[11] = 255;
        let (pos, _, scale) = grass_pose(
            &bytes,
            Vec3::new(10., 20., 30.),
            Vec3::new(14., 27., 32.),
            0.5,
            1.5,
        )
        .unwrap();
        assert_eq!(pos, Vec3::new(10., 27., 30.));
        assert_eq!(scale, Vec3::splat(1.5));
    }
}
