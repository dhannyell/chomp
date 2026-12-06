//! Local map placements from self-describing resident RPF9 metadata.

use crate::pso::Document;
use glam::{Mat3, Quat, Vec3};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PlacementKind {
    Entity,
    Interior,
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
    /// Native RAGE `lodDist` in meters (0.0 when absent or batch-instanced).
    pub lod_dist: f32,
    /// Distance from this entity within which its children replace it (0.0 when absent).
    pub child_lod_dist: f32,
    /// Index of this entity's lower-detail parent among the entities of its
    /// parent map (-1 when none). Most maps do not name that map.
    pub parent_index: i16,
    /// Index among the map's entities, which children's `parent_index` refers to
    /// (`u32::MAX` for instanced placements).
    pub entity_index: u32,
    pub kind: PlacementKind,
    /// Per-instance linear tint/AO: RGB sRGB color multiplier (255 = neutral), A natural AO (255 = full sky).
    pub tint: [u8; 4],
}

#[derive(Clone, Debug)]
pub struct MloEntitySetInfo {
    pub name: u32,
    pub entity_count: usize,
}

#[derive(Clone, Debug)]
pub struct MloArchetypeInfo {
    pub model: u64,
    pub name: u32,
    pub bb_min: [f32; 3],
    pub bb_max: [f32; 3],
    pub bs_center: [f32; 3],
    pub bs_radius: f32,
    pub base_entity_count: usize,
    pub entity_sets: Vec<MloEntitySetInfo>,
}

#[derive(Clone, Debug)]
pub struct MloInstance {
    pub model: u64,
    pub name: u32,
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    pub default_entity_sets: Vec<u32>,
}

#[derive(Clone, Debug)]
pub struct MloRoomInfo {
    pub bb_min: [f32; 3],
    pub bb_max: [f32; 3],
    pub attached_objects: Vec<u32>,
}

#[derive(Clone, Debug)]
pub struct MloPortalInfo {
    pub room_from: i32,
    pub room_to: i32,
    pub flags: u32,
    pub corners: [[f32; 3]; 4],
    pub attached_objects: Vec<u32>,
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
const INTERIOR_INSTANCE: u32 = 0x09cc_28be;
const INTERIOR_TYPE: u32 = 0x1050_6455;
const INTERIOR_ROOM: u32 = 0x0b18_11f1; // CMloRoomDef
const INTERIOR_PORTAL: u32 = 0x9950_72ca; // CMloPortalDef
const INTERIOR_ENTITY_SET: u32 = 0xd6a7_99f9; // CMloEntitySet
const MAP_TYPES: u32 = 0xd98b_b561;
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
        Self::read_root(data, virtual_size, MAP)
    }

    fn read_root(data: &'a [u8], virtual_size: usize, root_type: u32) -> Option<Self> {
        let physical = virtual_size & !0xf;
        let doc = Document::resident_map(data, physical)?;
        let root_id = (u32_at(data, 0x20)? as usize).checked_sub(1)?;
        let &(kind, size, start) = doc.blocks.get(root_id)?;
        if kind != root_type {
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
        let Some((_, refs)) = self.array(self.root, 0xd0, 8) else {
            return Vec::new();
        };
        if !self.field(MAP, 0xd0, 0x52) {
            return Vec::new();
        }
        self.entity_refs(refs).collect()
    }

    fn entity_refs<'b>(&'b self, refs: &'b [u8]) -> impl Iterator<Item = Placement> + 'b {
        refs.chunks_exact(8).enumerate().filter_map(|(index, slot)| {
            let (class, record) = self.resolve(u64_at(slot, 0)?)?;
            let mut pose = self.entity(class, record)?;
            pose.entity_index = index as u32;
            Some(pose)
        })
    }

    fn entity(&self, class: u32, record: &[u8]) -> Option<Placement> {
        let kind = match class {
            ENTITY => PlacementKind::Entity,
            INTERIOR_INSTANCE => PlacementKind::Interior,
            _ => return None,
        };
        let model = match kind {
            PlacementKind::Interior if self.field(class, 0x20, 0x4f) => u64_at(record, 0x20)?,
            PlacementKind::Entity => u64_at(record, 0x08)?,
            _ => return None,
        };
        if ![(0x10, 0x34), (0x38, 0x32), (0x44, 0x4a), (0x54, 0x21), (0x58, 0x21), (0x7e, 0x60)]
            .iter().all(|&(offset, kind)| self.field(class, offset, kind))
        {
            return None;
        }
        // RAGE stores CEntityDef quaternions inverted (-x, -y, -z, w) in both CMapData and CMapTypes,
        // whereas CMloInstanceDef stores its orientation directly (+x, +y, +z, w).
        let direct_quat = kind == PlacementKind::Interior;
        let (rx, ry, rz, rw) = (
            f32_at(record, 0x10)?,
            f32_at(record, 0x14)?,
            f32_at(record, 0x18)?,
            f32_at(record, 0x1c)?,
        );
        let rotation = if direct_quat {
            [rx, ry, rz, rw]
        } else {
            [-rx, -ry, -rz, rw]
        };
        let distance = |offset| {
            if self.field(class, offset, 0x21) {
                f32_at(record, offset as usize).filter(|&d| d > 0.0 && d <= 50_000.0).unwrap_or(0.0)
            } else {
                0.0
            }
        };
        let (lod_dist, child_lod_dist) = (distance(0x60), distance(0x64));
        let parent_index = if self.field(class, 0x5c, 0x12) {
            u16_at(record, 0x5c).map_or(-1, |v| v as i16)
        } else {
            -1
        };
        let pose = Placement {
            model, kind,
            name: u32_at(record, 0x44)?,
            position: vec3_at(record, 0x38)?.to_array(),
            rotation,
            scale: [f32_at(record, 0x54)?, f32_at(record, 0x54)?, f32_at(record, 0x58)?],
            lod: *record.get(0x7e)?,
            lod_dist,
            child_lod_dist,
            parent_index,
            entity_index: u32::MAX,
            tint: [255; 4],
        };
        (pose.scale.iter().all(|s| (0.001..=100.).contains(s))
            && (Quat::from_array(pose.rotation).length_squared() - 1.).abs() < 0.01)
            .then_some(pose)
    }

    fn batches(&self, center: Vec3, radius: f32, grass: bool, out: &mut Vec<Placement>) {
        self.batch_records(|class, record, array, stride, kind| {
            if grass || kind != PlacementKind::Grass {
                self.batch(class, record, array, stride, kind, center, radius, out)
            }
        });
    }

    fn batch_records(&self, mut visit: impl FnMut(u32, &[u8], usize, usize, PlacementKind)) {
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
                        visit(class, record, array, item_size, kind);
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
                            visit(class, record, array, item_size, kind);
                        }
                    }
                }
            }
        }
    }

    fn batch(
        &self,
        class: u32,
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
        // Both prop and grass batch records inherit from CEntityDef (0x00..0x80),
        // carrying their native lod level (0x7e) and draw/child LOD distances (0x60, 0x64).
        let lod = if self.field(class, 0x7e, 0x60) {
            record.get(0x7e).copied().unwrap_or(5)
        } else {
            5
        };
        let distance = |offset| {
            if self.field(class, offset, 0x21) {
                f32_at(record, offset as usize)
                    .filter(|&d| d > 0.0 && d <= 50_000.0)
                    .unwrap_or(0.0)
            } else {
                0.0
            }
        };
        let (lod_dist, child_lod_dist) = (distance(0x60), distance(0x64));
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
            if let Some((pos, rotation, scale, tint)) = pose.filter(|(p, _, _, _)| near(*p)) {
                out.push(Placement {
                    model,
                    name,
                    position: pos.to_array(),
                    rotation: rotation.to_array(),
                    scale: scale.to_array(),
                    lod,
                    lod_dist,
                    child_lod_dist,
                    parent_index: -1,
                    entity_index: u32::MAX,
                    kind,
                    tint,
                });
            }
        }
    }
}

fn prop_pose(item: &[u8]) -> Option<(Vec3, Quat, Vec3, [u8; 4])> {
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
    let ao = item.get(62).copied().filter(|&b| b != 0).unwrap_or(255);
    Some((pos, Quat::from_mat3(&basis).normalize(), scale, [255, 255, 255, ao]))
}

fn grass_pose(
    item: &[u8],
    lo: Vec3,
    hi: Vec3,
    min_scale: f32,
    max_scale: f32,
) -> Option<(Vec3, Quat, Vec3, [u8; 4])> {
    let pos = Vec3::new(
        u16_at(item, 0)? as f32,
        u16_at(item, 2)? as f32,
        u16_at(item, 4)? as f32,
    );
    let pos = lo + (hi - lo) * (pos / 65535.);
    let b6 = *item.get(6)?;
    let b7 = *item.get(7)?;
    let normal = if b6 == 0 && b7 == 0 {
        Vec3::Z
    } else {
        let nx = f32::from(b6) / 127.5 - 1.0;
        let ny = f32::from(b7) / 127.5 - 1.0;
        let xy2 = nx * nx + ny * ny;
        if xy2 < 0.99 {
            Vec3::new(nx, ny, (1.0 - xy2).sqrt()).normalize()
        } else {
            Vec3::new(nx, ny, 0.1).normalize()
        }
    };
    let yaw = (f32::from(*item.get(13)?) / 255.0) * std::f32::consts::TAU;
    let rotation = (Quat::from_rotation_arc(Vec3::Z, normal) * Quat::from_rotation_z(yaw)).normalize();
    let (r, g, b) = (*item.get(8)?, *item.get(9)?, *item.get(10)?);
    let tint = if r == 0 && g == 0 && b == 0 {
        [255, 255, 255, 255]
    } else {
        // RAGE grass instances store raw ground albedo RGB; lift luminance and keep
        // most of the ground hue so grass clumps blend seamlessly into the terrain.
        let peak = f32::from(r.max(g).max(b)).max(64.0);
        let lift = (196.0 / peak).clamp(1.0, 1.65);
        let blend = |c: u8| -> u8 {
            let lifted = (f32::from(c) * lift).min(255.0);
            (84.0 + lifted * 0.64).round().clamp(0.0, 255.0) as u8
        };
        [blend(r), blend(g), blend(b), 255]
    };
    let scale = min_scale + (max_scale - min_scale) * f32::from(*item.get(11)?) / 255.;
    Some((pos, rotation, Vec3::splat(scale), tint))
}

/// `(archetype name, lodDist)` for every archetype of a resident type file.
pub fn archetype_lod_dists(data: &[u8], virtual_size: usize) -> Vec<(u32, f32)> {
    const BASE: u32 = 0x82d6_fc83;
    let Some(doc) = Document::resident_map(data, virtual_size & !0xf) else {
        return Vec::new();
    };
    let Some(schema) = doc.structures.get(&BASE) else {
        return Vec::new();
    };
    let size = schema.size as usize;
    let has = |offset, kind| schema.fields.iter().any(|f| f.offset == offset && f.kind == kind);
    if !(0x8c..=1024).contains(&size) || !has(0x38, 0x21) || !has(0x78, 0x4a) {
        return Vec::new();
    }
    doc.blocks
        .iter()
        .filter(|&&(kind, _, _)| kind == BASE)
        .flat_map(|&(_, bytes, start)| {
            data[start..start + bytes].chunks_exact(size).filter_map(|record| {
                let name = u32_at(record, 0x78)?;
                let distance = f32_at(record, 0x38).filter(|d| (0.0..=50_000.0).contains(d) && *d > 0.0)?;
                (name != 0).then_some((name, distance))
            })
        })
        .collect()
}

pub fn placements(data: &[u8], virtual_size: usize) -> Option<Vec<Placement>> {
    let result = Map::read(data, virtual_size)?.entities();
    (!result.is_empty()).then_some(result)
}

/// Low-detail / horizon entity placements (`lodLevel` in `1..=4 | 6`, including SLOD4) from a map file.
pub fn slod_placements(data: &[u8], virtual_size: usize) -> Option<Vec<Placement>> {
    let result: Vec<_> = Map::read(data, virtual_size)?
        .entities()
        .into_iter()
        .filter(|p| p.kind == PlacementKind::Entity && matches!(p.lod, 1..=4 | 6))
        .collect();
    (!result.is_empty()).then_some(result)
}

/// Bounds of distant LOD/SLOD entities (`lodLevel` in `1..=4 | 6`) in a map file, if any.
pub fn slod_bounds(data: &[u8], virtual_size: usize) -> Option<([f32; 3], [f32; 3])> {
    let map = Map::read(data, virtual_size)?;
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    let mut count = 0usize;
    for entity in map
        .entities()
        .into_iter()
        .filter(|p| p.kind == PlacementKind::Entity && matches!(p.lod, 1..=4 | 6))
    {
        let p = Vec3::from(entity.position);
        if p.is_finite() {
            lo = lo.min(p);
            hi = hi.max(p);
            count += 1;
        }
    }
    (count > 0 && lo.cmple(hi).all()).then_some((lo.to_array(), hi.to_array()))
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
    map.batch_records(|_class, record, array, stride, kind| {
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

fn visit_entity_sets<'a>(doc: &'a Map<'a>, record: &[u8], mut visit: impl FnMut(&'a [u8])) {
    if !doc.field(INTERIOR_TYPE, 0xf0, 0x52) {
        return;
    }
    let set_stride = doc
        .doc
        .structures
        .get(&INTERIOR_ENTITY_SET)
        .map(|s| s.size as usize)
        .filter(|&s| s >= 0x28)
        .unwrap_or(0x28);
    if let Some((class, sets)) = doc.array(record, 0xf0, set_stride)
        && class == INTERIOR_ENTITY_SET
    {
        for set_rec in sets.chunks_exact(set_stride) {
            visit(set_rec);
        }
    } else if let Some((_, refs)) = doc.array(record, 0xf0, 8) {
        for slot in refs.chunks_exact(8) {
            let Some((class, set_rec)) = u64_at(slot, 0).and_then(|p| doc.resolve(p)) else {
                continue;
            };
            if class == INTERIOR_ENTITY_SET
                && let Some(set_rec) = set_rec.get(..set_stride)
            {
                visit(set_rec);
            }
        }
    }
}

/// RPF9-generic MLO interior archetypes (`CMloArchetypeDef`) defined in a resident type file.
pub fn mlo_archetypes(data: &[u8], virtual_size: usize) -> Vec<MloArchetypeInfo> {
    let Some(doc) = Map::read_root(data, virtual_size, MAP_TYPES) else {
        return Vec::new();
    };
    let Some(schema) = doc.doc.structures.get(&INTERIOR_TYPE) else {
        return Vec::new();
    };
    let stride = schema.size as usize;
    if stride < 0xd0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for &(_, size, start) in doc.doc.blocks.iter().filter(|block| block.0 == INTERIOR_TYPE) {
        for record in data[start..start + size].chunks_exact(stride) {
            let model = u64_at(record, 0x08).unwrap_or(0);
            let name = u32_at(record, 0x74).unwrap_or(0);
            if model == 0 && name == 0 {
                continue;
            }
            let bb_min = vec3_at(record, 0x40).unwrap_or(Vec3::ZERO).to_array();
            let bb_max = vec3_at(record, 0x4c).unwrap_or(Vec3::ZERO).to_array();
            let bs_center = vec3_at(record, 0x58).unwrap_or(Vec3::ZERO).to_array();
            let bs_radius = f32_at(record, 0x64).unwrap_or(0.0);
            let base_entity_count = if doc.field(INTERIOR_TYPE, 0xc0, 0x52) {
                doc.array(record, 0xc0, 8)
                    .map(|(_, refs)| refs.len() / 8)
                    .unwrap_or(0)
            } else {
                0
            };
            let mut entity_sets = Vec::new();
            visit_entity_sets(&doc, record, |set_rec| {
                let Some(set_name) = u32_at(set_rec, 0x00).filter(|&n| n != 0) else {
                    return;
                };
                let entity_count = doc
                    .array(set_rec, 0x18, 8)
                    .map(|(_, refs)| refs.len() / 8)
                    .unwrap_or(0);
                entity_sets.push(MloEntitySetInfo {
                    name: set_name,
                    entity_count,
                });
            });
            out.push(MloArchetypeInfo {
                model,
                name,
                bb_min,
                bb_max,
                bs_center,
                bs_radius,
                base_entity_count,
                entity_sets,
            });
        }
    }
    out
}

/// Placed MLO interior instances (`CMloInstanceDef`) with their default active entity sets.
pub fn mlo_instances(data: &[u8], virtual_size: usize) -> Vec<MloInstance> {
    let Some(map) = Map::read(data, virtual_size) else {
        return Vec::new();
    };
    if !map.field(MAP, 0xd0, 0x52) {
        return Vec::new();
    }
    let Some((_, refs)) = map.array(map.root, 0xd0, 8) else {
        return Vec::new();
    };
    let has_default_sets = map.field(INTERIOR_INSTANCE, 0xa0, 0x52);
    let mut out = Vec::new();
    for slot in refs.chunks_exact(8) {
        let Some((class, record)) = u64_at(slot, 0).and_then(|p| map.resolve(p)) else {
            continue;
        };
        if class != INTERIOR_INSTANCE {
            continue;
        }
        let Some(pose) = map.entity(class, record) else {
            continue;
        };
        let mut default_entity_sets = Vec::new();
        if has_default_sets
            && let Some((_, set_bytes)) = map.array(record, 0xa0, 4)
        {
            for chunk in set_bytes.chunks_exact(4) {
                if let Some(hash) = u32_at(chunk, 0).filter(|&h| h != 0) {
                    default_entity_sets.push(hash);
                }
            }
        }
        out.push(MloInstance {
            model: pose.model,
            name: pose.name,
            position: pose.position,
            rotation: pose.rotation,
            scale: pose.scale,
            default_entity_sets,
        });
    }
    out
}

fn visit_struct_array<'a>(
    doc: &'a Map<'a>,
    record: &[u8],
    offset: usize,
    item_class: u32,
    min_stride: usize,
    mut visit: impl FnMut(&'a [u8]),
) {
    if !doc.field(INTERIOR_TYPE, offset as u32, 0x52) {
        return;
    }
    let stride = doc
        .doc
        .structures
        .get(&item_class)
        .map(|s| s.size as usize)
        .filter(|&s| s >= min_stride)
        .unwrap_or(min_stride);
    if let Some((class, items)) = doc.array(record, offset, stride)
        && class == item_class
    {
        for rec in items.chunks_exact(stride) {
            visit(rec);
        }
    } else if let Some((_, refs)) = doc.array(record, offset, 8) {
        for slot in refs.chunks_exact(8) {
            let Some((class, rec)) = u64_at(slot, 0).and_then(|p| doc.resolve(p)) else {
                continue;
            };
            if class == item_class
                && let Some(rec) = rec.get(..stride)
            {
                visit(rec);
            }
        }
    }
}

/// Reads `CMloRoomDef` (`0xd0`) and `CMloPortalDef` (`0xe0`) arrays for an MLO interior archetype.
pub fn interior_rooms_and_portals(
    data: &[u8],
    virtual_size: usize,
    instance: &MloInstance,
) -> (Vec<MloRoomInfo>, Vec<MloPortalInfo>) {
    let Some(doc) = Map::read_root(data, virtual_size, MAP_TYPES) else {
        return (Vec::new(), Vec::new());
    };
    let Some(schema) = doc.doc.structures.get(&INTERIOR_TYPE) else {
        return (Vec::new(), Vec::new());
    };
    let stride = schema.size as usize;
    if stride < 0xf0 {
        return (Vec::new(), Vec::new());
    }
    let mut rooms = Vec::new();
    let mut portals = Vec::new();
    for &(_, size, start) in doc.doc.blocks.iter().filter(|block| block.0 == INTERIOR_TYPE) {
        for record in data[start..start + size].chunks_exact(stride) {
            let model = u64_at(record, 0x08).unwrap_or(0);
            let name = u32_at(record, 0x74).unwrap_or(0);
            let matches = (instance.model != 0 && model == instance.model)
                || (instance.name != 0 && name == instance.name);
            if !matches {
                continue;
            }
            visit_struct_array(&doc, record, 0xd0, INTERIOR_ROOM, 0x60, |rec| {
                let bb_min = vec3_at(rec, 0x10).unwrap_or(Vec3::ZERO).to_array();
                let bb_max = vec3_at(rec, 0x20).unwrap_or(Vec3::ZERO).to_array();
                let mut attached_objects = Vec::new();
                if let Some((_, bytes)) = doc.array(rec, 0x50, 4) {
                    attached_objects.extend(
                        bytes
                            .chunks_exact(4)
                            .filter_map(|c| u32_at(c, 0)),
                    );
                }
                rooms.push(MloRoomInfo {
                    bb_min,
                    bb_max,
                    attached_objects,
                });
            });
            visit_struct_array(&doc, record, 0xe0, INTERIOR_PORTAL, 0x58, |rec| {
                let room_from = u32_at(rec, 0x08).unwrap_or(0) as i32;
                let room_to = u32_at(rec, 0x0c).unwrap_or(0) as i32;
                let flags = u32_at(rec, 0x10).unwrap_or(0);
                let mut corners = [[0.0; 3]; 4];
                if let Some((_, bytes)) = doc.array(rec, 0x38, 16) {
                    for (dst, chunk) in corners.iter_mut().zip(bytes.chunks_exact(16)) {
                        if let Some(v) = vec3_at(chunk, 0) {
                            *dst = v.to_array();
                        }
                    }
                }
                let mut attached_objects = Vec::new();
                if let Some((_, bytes)) = doc.array(rec, 0x48, 4) {
                    attached_objects.extend(
                        bytes
                            .chunks_exact(4)
                            .filter_map(|c| u32_at(c, 0)),
                    );
                }
                portals.push(MloPortalInfo {
                    room_from,
                    room_to,
                    flags,
                    corners,
                    attached_objects,
                });
            });
            break;
        }
    }
    (rooms, portals)
}

/// Computes the camera's current room index inside a multi-room MLO (in local interior coordinates).
/// Room 0 is the shared limbo/exterior shell; specific interior rooms start at index 1.
pub fn interior_room_at(rooms: &[MloRoomInfo], local_eye: [f32; 3]) -> Option<usize> {
    if rooms.len() <= 2 {
        return None;
    }
    let eye = Vec3::from_array(local_eye);
    let mut best: Option<(usize, f32)> = None;
    for (idx, room) in rooms.iter().enumerate().skip(1) {
        let lo = Vec3::from_array(room.bb_min);
        let hi = Vec3::from_array(room.bb_max);
        if lo.cmple(hi).all() && eye.cmpge(lo - Vec3::splat(0.35)).all() && eye.cmple(hi + Vec3::splat(0.35)).all() {
            let vol = (hi - lo).max(Vec3::splat(0.01)).element_product();
            if best.is_none_or(|(_, best_vol)| vol < best_vol) {
                best = Some((idx, vol));
            }
        }
    }
    best.map(|(idx, _)| idx)
}

/// Returns `(visible_base_indices, claimed_base_indices)` for a multi-room MLO via 2-hop portal
/// traversal from `current_room` (always including room 0 / shared shell).
/// Returns `None` when the interior is small (`rooms.len() <= 2`) or no room owns entities.
pub fn visible_interior_entities(
    rooms: &[MloRoomInfo],
    portals: &[MloPortalInfo],
    current_room: usize,
) -> Option<(std::collections::HashSet<u32>, std::collections::HashSet<u32>)> {
    if rooms.len() <= 2 || current_room >= rooms.len() {
        return None;
    }
    let mut claimed = std::collections::HashSet::new();
    for room in rooms {
        claimed.extend(room.attached_objects.iter().copied());
    }
    for portal in portals {
        claimed.extend(portal.attached_objects.iter().copied());
    }
    if claimed.is_empty() {
        return None;
    }
    let mut visible_rooms = std::collections::HashSet::new();
    visible_rooms.insert(0usize);
    visible_rooms.insert(current_room);
    // 2-hop portal graph expansion so adjoining rooms and doorways stay populated.
    let mut frontier = vec![current_room];
    for _ in 0..2 {
        let mut next = Vec::new();
        for &room in &frontier {
            for portal in portals {
                let neighbor = if portal.room_from == room as i32 && portal.room_to >= 0 {
                    Some(portal.room_to as usize)
                } else if portal.room_to == room as i32 && portal.room_from >= 0 {
                    Some(portal.room_from as usize)
                } else {
                    None
                };
                if let Some(n) = neighbor
                    && n < rooms.len()
                    && visible_rooms.insert(n)
                {
                    next.push(n);
                }
            }
        }
        if next.is_empty() {
            break;
        }
        frontier = next;
    }
    let mut visible = std::collections::HashSet::new();
    for &r in &visible_rooms {
        visible.extend(rooms[r].attached_objects.iter().copied());
    }
    for portal in portals {
        let from_vis = portal.room_from >= 0 && visible_rooms.contains(&(portal.room_from as usize));
        let to_vis = portal.room_to >= 0 && visible_rooms.contains(&(portal.room_to as usize));
        if from_vis || to_vis {
            visible.extend(portal.attached_objects.iter().copied());
        }
    }
    Some((visible, claimed))
}

/// Expands base entities (`0xc0`) and active `entitySets` (`0xf0`) of a placed MLO interior into world space.
pub fn interior_entities_with_sets(
    data: &[u8],
    virtual_size: usize,
    instance: &MloInstance,
    active_sets: &std::collections::HashSet<u32>,
) -> Vec<Placement> {
    interior_entities_filtered(data, virtual_size, instance, active_sets, None)
}

/// Like [`interior_entities_with_sets`], optionally filtering base entities (`0xc0`) by a
/// `(visible, claimed)` index pair produced by [`visible_interior_entities`]. Any base entity
/// not claimed by any room/portal is always kept so outer shells never vanish.
pub fn interior_entities_filtered(
    data: &[u8],
    virtual_size: usize,
    instance: &MloInstance,
    active_sets: &std::collections::HashSet<u32>,
    room_filter: Option<(&std::collections::HashSet<u32>, &std::collections::HashSet<u32>)>,
) -> Vec<Placement> {
    let Some(doc) = Map::read_root(data, virtual_size, MAP_TYPES) else {
        return Vec::new();
    };
    let Some(schema) = doc.doc.structures.get(&INTERIOR_TYPE) else {
        return Vec::new();
    };
    let stride = schema.size as usize;
    if stride < 0xd0 || !doc.field(INTERIOR_TYPE, 0xc0, 0x52) {
        return Vec::new();
    }
    let parent_pos = Vec3::from_array(instance.position);
    let parent_rotation = Quat::from_array(instance.rotation);
    let parent_scale = Vec3::from_array(instance.scale);
    let transform = |mut child: Placement| {
        child.position =
            (parent_pos + parent_rotation * (Vec3::from_array(child.position) * parent_scale))
                .to_array();
        child.rotation = (parent_rotation * Quat::from_array(child.rotation))
            .normalize()
            .to_array();
        child.scale = (parent_scale * Vec3::from_array(child.scale)).to_array();
        child
    };
    let mut result = Vec::new();
    for &(_, size, start) in doc.doc.blocks.iter().filter(|block| block.0 == INTERIOR_TYPE) {
        for record in data[start..start + size].chunks_exact(stride) {
            let model = u64_at(record, 0x08).unwrap_or(0);
            let name = u32_at(record, 0x74).unwrap_or(0);
            let matches = (instance.model != 0 && model == instance.model)
                || (instance.name != 0 && name == instance.name);
            if !matches {
                continue;
            }
            if let Some((_, refs)) = doc.array(record, 0xc0, 8) {
                for (index, slot) in refs.chunks_exact(8).enumerate() {
                    if let Some((visible, claimed)) = room_filter {
                        let idx = index as u32;
                        if claimed.contains(&idx) && !visible.contains(&idx) {
                            continue;
                        }
                    }
                    if let Some((class, entity_rec)) = u64_at(slot, 0).and_then(|p| doc.resolve(p))
                        && let Some(child) = doc.entity(class, entity_rec)
                        && child.kind == PlacementKind::Entity
                    {
                        result.push(transform(child));
                    }
                }
            }
            if !active_sets.is_empty() {
                visit_entity_sets(&doc, record, |set_rec| {
                    let Some(set_name) = u32_at(set_rec, 0x00) else {
                        return;
                    };
                    if !active_sets.contains(&set_name) {
                        return;
                    }
                    if let Some((_, refs)) = doc.array(set_rec, 0x18, 8) {
                        result.extend(
                            doc.entity_refs(refs)
                                .filter(|child| child.kind == PlacementKind::Entity)
                                .map(&transform),
                        );
                    }
                });
            }
        }
    }
    result
}

/// Default entities stored in the definition of a placed interior.
pub fn interior_entities(
    data: &[u8],
    virtual_size: usize,
    instances: &[&Placement],
) -> Vec<Placement> {
    let Some(doc) = Map::read_root(data, virtual_size, MAP_TYPES) else { return Vec::new() };
    let Some(schema) = doc.doc.structures.get(&INTERIOR_TYPE) else { return Vec::new() };
    let stride = schema.size as usize;
    if stride < 0xd0 || !doc.field(INTERIOR_TYPE, 0xc0, 0x52) {
        return Vec::new();
    }
    let mut result = Vec::new();
    for &(_, size, start) in doc.doc.blocks.iter().filter(|block| block.0 == INTERIOR_TYPE) {
        for record in data[start..start + size].chunks_exact(stride) {
            let Some(model) = u64_at(record, 0x08).filter(|&model| model != 0) else { continue };
            let Some((_, refs)) = doc.array(record, 0xc0, 8) else { continue };
            for &instance in instances.iter().filter(|instance| instance.model == model) {
                let parent_rotation = Quat::from_array(instance.rotation);
                let parent_scale = Vec3::from_array(instance.scale);
                result.extend(doc.entity_refs(refs).filter(|child| child.kind == PlacementKind::Entity).map(|mut child| {
                    child.position = (Vec3::from_array(instance.position)
                        + parent_rotation * (Vec3::from_array(child.position) * parent_scale)).to_array();
                    child.rotation = (parent_rotation * Quat::from_array(child.rotation)).normalize().to_array();
                    child.scale = (parent_scale * Vec3::from_array(child.scale)).to_array();
                    child
                }));
            }
        }
    }
    result
}

/// All `(archetype_name, asset_name, asset_path_hash)` of a resident type file
/// where `asset_name != 0`; the path hash is 0 when absent.
pub fn all_archetype_assets(data: &[u8], virtual_size: usize) -> Vec<(u32, u32, u64)> {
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
                    // The asset's path hash, which finds its drawable when the
                    // archive does not name it.
                    let path = u64_at(record, 0x08).unwrap_or(0);
                    (name != 0 && asset != 0).then_some((name, asset, path))
                })
        })
        .collect()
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

/// `CExtensionDefLightEffect` — entity or archetype extension carrying `CLightAttr` emitters.
const LIGHT_EFFECT_EXT: u32 = 0x2792_2c43;
/// `CLightAttr` — native RAGE9 light emitter (position, RGB, intensity, falloff, timeFlags, cone).
const LIGHT_ATTR: u32 = 0xf54b_227b;

/// Native light emitter parsed from `CExtensionDefLightEffect` (`0x27922c43`) /
/// `CLightAttr` (`0xf54b227b`) in map, interior, or archetype type resources.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightEmitter {
    /// World-space position (for placed entities) or entity-local position (for archetypes).
    pub position: [f32; 3],
    /// Normalized light direction (used for spot lights).
    pub direction: [f32; 3],
    /// Linear RGB color (decoded from sRGB u8 at `+0x288..0x28b`).
    pub color: [f32; 3],
    /// Native intensity (`+0x138`).
    pub intensity: f32,
    /// Falloff radius in meters (`+0x148`).
    pub falloff: f32,
    /// Falloff exponent (`+0x14c`).
    pub falloff_exponent: f32,
    /// 24-bit hour bitmask (`+0x144`): bit `h` = active at hour `h` (`0..23`).
    pub time_flags: u32,
    /// Light type (`+0x291`): `1` = point, `2` = spot, `4` = capsule/tube.
    pub light_type: u8,
    /// Spot cone outer angle in degrees (`+0x1bc`).
    pub cone_outer_deg: f32,
}

impl LightEmitter {
    /// Returns `true` when this emitter is scheduled to be on at `hour` (`0.0..24.0`).
    pub fn is_active_at_hour(&self, hour: f32) -> bool {
        if self.time_flags == 0 {
            return false;
        }
        let h = (hour.rem_euclid(24.0) as u32) % 24;
        (self.time_flags & (1u32 << h)) != 0
    }

    /// Transforms an entity-local emitter into parent/world space.
    pub fn transform(&self, pos: [f32; 3], rot: [f32; 4], scale: [f32; 3]) -> Self {
        let p = Vec3::from_array(pos);
        let q = Quat::from_array(rot).normalize();
        let s = Vec3::from_array(scale);
        let world_pos = p + q * (Vec3::from_array(self.position) * s);
        let world_dir = (q * Vec3::from_array(self.direction)).normalize_or_zero();
        let avg_scale = ((s.x.abs() + s.y.abs() + s.z.abs()) / 3.0).clamp(0.25, 8.0);
        Self {
            position: world_pos.to_array(),
            direction: world_dir.to_array(),
            falloff: self.falloff * avg_scale,
            ..*self
        }
    }
}

fn srgb_u8_to_linear(v: u8) -> f32 {
    let s = f32::from(v) / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

fn parse_light_attr(rec: &[u8]) -> Option<LightEmitter> {
    if rec.len() < 0x292 {
        return None;
    }
    let pos = Vec3::new(f32_at(rec, 0x120)?, f32_at(rec, 0x124)?, f32_at(rec, 0x128)?);
    let intensity = f32_at(rec, 0x138)?;
    let time_flags = u32_at(rec, 0x144)?;
    let falloff = f32_at(rec, 0x148)?;
    let falloff_exponent = f32_at(rec, 0x14c).unwrap_or(8.0);
    if !pos.is_finite() || !intensity.is_finite() || !falloff.is_finite()
        || intensity <= 0.0 || falloff <= 0.05
    {
        return None;
    }
    let dir = Vec3::new(
        f32_at(rec, 0x1a0).unwrap_or(0.0),
        f32_at(rec, 0x1a4).unwrap_or(0.0),
        f32_at(rec, 0x1a8).unwrap_or(-1.0),
    )
    .normalize_or_zero();
    let cone_outer_deg = f32_at(rec, 0x1bc).unwrap_or(65.0).clamp(5.0, 89.0);
    let color = [
        srgb_u8_to_linear(rec[0x288]),
        srgb_u8_to_linear(rec[0x289]),
        srgb_u8_to_linear(rec[0x28a]),
    ];
    let light_type = rec[0x291];
    Some(LightEmitter {
        position: pos.to_array(),
        direction: dir.to_array(),
        color,
        intensity,
        falloff,
        falloff_exponent: falloff_exponent.clamp(0.5, 64.0),
        time_flags,
        light_type,
        cone_outer_deg,
    })
}

fn parse_extension_lights(doc: &Map, rec: &[u8], ext_offset: usize) -> Vec<LightEmitter> {
    let Some((_, refs)) = doc.array(rec, ext_offset, 8) else {
        return Vec::new();
    };
    let stride = doc
        .doc
        .structures
        .get(&LIGHT_ATTR)
        .map(|s| s.size as usize)
        .filter(|&s| s >= 0x292)
        .unwrap_or(672);
    let mut out = Vec::new();
    for slot in refs.chunks_exact(8) {
        let Some((class, ext_rec)) = u64_at(slot, 0).and_then(|p| doc.resolve(p)) else {
            continue;
        };
        if class != LIGHT_EFFECT_EXT {
            continue;
        }
        if let Some((_, lbytes)) = doc.array(ext_rec, 0x20, stride) {
            for lrec in lbytes.chunks_exact(stride) {
                if let Some(em) = parse_light_attr(lrec) {
                    out.push(em);
                }
            }
        }
    }
    out
}

/// All native light emitters attached to `CBaseArchetypeDef` (`0x82d6fc83`) records
/// inside a resident `#typ` resource, keyed by archetype name hash.
pub fn archetype_lights(data: &[u8], virtual_size: usize) -> Vec<(u32, Vec<LightEmitter>)> {
    const BASE: u32 = 0x82d6_fc83;
    let Some(doc) = Map::read_root(data, virtual_size, MAP_TYPES) else {
        return Vec::new();
    };
    let Some(schema) = doc.doc.structures.get(&BASE) else {
        return Vec::new();
    };
    let stride = schema.size as usize;
    if stride < 0xa0 || !doc.doc.structures.contains_key(&LIGHT_ATTR) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for &(_, size, start) in doc.doc.blocks.iter().filter(|b| b.0 == BASE) {
        for rec in data[start..start + size].chunks_exact(stride) {
            let name = u32_at(rec, 0x78)
                .filter(|&n| n != 0)
                .or_else(|| u32_at(rec, 0x74))
                .unwrap_or(0);
            if name == 0 {
                continue;
            }
            let lights = parse_extension_lights(&doc, rec, 0x90);
            if !lights.is_empty() {
                out.push((name, lights));
            }
        }
    }
    out
}

/// Native light emitters inside a placed MLO interior (entity overrides + archetype templates),
/// transformed into world space and respecting `active_sets` and `room_filter`.
pub fn interior_lights_filtered(
    data: &[u8],
    virtual_size: usize,
    instance: &MloInstance,
    active_sets: &std::collections::HashSet<u32>,
    room_filter: Option<(&std::collections::HashSet<u32>, &std::collections::HashSet<u32>)>,
    arch_lights: &std::collections::HashMap<u32, Vec<LightEmitter>>,
) -> Vec<LightEmitter> {
    let Some(doc) = Map::read_root(data, virtual_size, MAP_TYPES) else {
        return Vec::new();
    };
    let Some(schema) = doc.doc.structures.get(&INTERIOR_TYPE) else {
        return Vec::new();
    };
    let stride = schema.size as usize;
    if stride < 0xd0 || !doc.field(INTERIOR_TYPE, 0xc0, 0x52) {
        return Vec::new();
    }
    let parent_pos = Vec3::from_array(instance.position);
    let parent_rot = Quat::from_array(instance.rotation).normalize();
    let parent_scale = Vec3::from_array(instance.scale);
    let mut result = Vec::new();

    let mut emit_for_entity = |entity_rec: &[u8], child: &Placement| {
        let world_pos =
            (parent_pos + parent_rot * (Vec3::from_array(child.position) * parent_scale)).to_array();
        let world_rot = (parent_rot * Quat::from_array(child.rotation)).normalize().to_array();
        let world_scale = (parent_scale * Vec3::from_array(child.scale)).to_array();
        let own = parse_extension_lights(&doc, entity_rec, 0x28);
        if !own.is_empty() {
            for l in own {
                result.push(l.transform(world_pos, world_rot, world_scale));
            }
        } else if let Some(templates) = arch_lights.get(&child.name) {
            for l in templates {
                result.push(l.transform(world_pos, world_rot, world_scale));
            }
        }
    };

    for &(_, size, start) in doc.doc.blocks.iter().filter(|block| block.0 == INTERIOR_TYPE) {
        for record in data[start..start + size].chunks_exact(stride) {
            let model = u64_at(record, 0x08).unwrap_or(0);
            let name = u32_at(record, 0x74).unwrap_or(0);
            let matches = (instance.model != 0 && model == instance.model)
                || (instance.name != 0 && name == instance.name);
            if !matches {
                continue;
            }
            if let Some((_, refs)) = doc.array(record, 0xc0, 8) {
                for (index, slot) in refs.chunks_exact(8).enumerate() {
                    if let Some((visible, claimed)) = room_filter {
                        let idx = index as u32;
                        if claimed.contains(&idx) && !visible.contains(&idx) {
                            continue;
                        }
                    }
                    if let Some((class, entity_rec)) = u64_at(slot, 0).and_then(|p| doc.resolve(p))
                        && let Some(child) = doc.entity(class, entity_rec)
                        && child.kind == PlacementKind::Entity
                    {
                        emit_for_entity(entity_rec, &child);
                    }
                }
            }
            if !active_sets.is_empty() {
                visit_entity_sets(&doc, record, |set_rec| {
                    let Some(set_name) = u32_at(set_rec, 0x00) else {
                        return;
                    };
                    if !active_sets.contains(&set_name) {
                        return;
                    }
                    if let Some((_, refs)) = doc.array(set_rec, 0x18, 8) {
                        for slot in refs.chunks_exact(8) {
                            if let Some((class, entity_rec)) =
                                u64_at(slot, 0).and_then(|p| doc.resolve(p))
                                && let Some(child) = doc.entity(class, entity_rec)
                                && child.kind == PlacementKind::Entity
                            {
                                emit_for_entity(entity_rec, &child);
                            }
                        }
                    }
                });
            }
        }
    }
    result
}

/// Native light emitters placed in an exterior `#map` resource (entity overrides + archetype templates).
pub fn map_lights(
    data: &[u8],
    virtual_size: usize,
    arch_lights: &std::collections::HashMap<u32, Vec<LightEmitter>>,
) -> Vec<LightEmitter> {
    let Some(map) = Map::read(data, virtual_size) else {
        return Vec::new();
    };
    if !map.field(MAP, 0xd0, 0x52) {
        return Vec::new();
    }
    let Some((_, refs)) = map.array(map.root, 0xd0, 8) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for slot in refs.chunks_exact(8) {
        let Some((class, rec)) = u64_at(slot, 0).and_then(|p| map.resolve(p)) else {
            continue;
        };
        let Some(ent) = map.entity(class, rec) else {
            continue;
        };
        if ent.kind != PlacementKind::Entity || !matches!(ent.lod, 0 | 5) {
            continue;
        }
        let own = parse_extension_lights(&map, rec, 0x28);
        if !own.is_empty() {
            for l in own {
                out.push(l.transform(ent.position, ent.rotation, ent.scale));
            }
        } else if let Some(templates) = arch_lights.get(&ent.name) {
            for l in templates {
                out.push(l.transform(ent.position, ent.rotation, ent.scale));
            }
        }
    }
    out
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
        let (pos, rotation, scale, tint) = prop_pose(&bytes).unwrap();
        assert_eq!(pos, Vec3::new(12., -5., 7.));
        assert_eq!(scale, Vec3::new(2., 3., 4.));
        assert_eq!(tint, [255, 255, 255, 255]);
        assert!((rotation * (Vec3::X * scale)).abs_diff_eq(Vec3::Y * 2., 0.0001));
    }

    #[test]
    fn grass_coordinates_stay_inside_the_batch_box() {
        let mut bytes = [0; 16];
        bytes[2..4].copy_from_slice(&u16::MAX.to_le_bytes());
        bytes[6] = 128;
        bytes[7] = 128;
        bytes[8] = 90;
        bytes[9] = 130;
        bytes[10] = 60;
        bytes[11] = 255;
        bytes[13] = 64; // ~90 deg yaw
        let (pos, rot, scale, tint) = grass_pose(
            &bytes,
            Vec3::new(10., 20., 30.),
            Vec3::new(14., 27., 32.),
            0.5,
            1.5,
        )
        .unwrap();
        assert_eq!(pos, Vec3::new(10., 27., 30.));
        assert_eq!(scale, Vec3::splat(1.5));
        assert!(tint[1] > tint[0] && tint[0] > tint[2] && tint[3] == 255);
        assert!((rot * Vec3::Z).z > 0.99);
        assert!((rot * Vec3::X).y > 0.95);
    }

    #[test]
    fn interior_room_and_portal_visibility_keeps_neighbors_and_culls_far_rooms() {
        let rooms = vec![
            MloRoomInfo {
                bb_min: [-20., -20., -20.],
                bb_max: [20., 20., 20.],
                attached_objects: vec![0],
            },
            MloRoomInfo {
                bb_min: [0., 0., 0.],
                bb_max: [5., 5., 3.],
                attached_objects: vec![1, 2],
            },
            MloRoomInfo {
                bb_min: [5., 0., 0.],
                bb_max: [10., 5., 3.],
                attached_objects: vec![3],
            },
            MloRoomInfo {
                bb_min: [10., 0., 0.],
                bb_max: [15., 5., 3.],
                attached_objects: vec![4],
            },
            MloRoomInfo {
                bb_min: [15., 0., 0.],
                bb_max: [20., 5., 3.],
                attached_objects: vec![5],
            },
        ];
        let portals = vec![
            MloPortalInfo {
                room_from: 1,
                room_to: 2,
                flags: 0,
                corners: [[0.; 3]; 4],
                attached_objects: vec![10],
            },
            MloPortalInfo {
                room_from: 2,
                room_to: 3,
                flags: 0,
                corners: [[0.; 3]; 4],
                attached_objects: vec![11],
            },
            MloPortalInfo {
                room_from: 3,
                room_to: 4,
                flags: 0,
                corners: [[0.; 3]; 4],
                attached_objects: vec![12],
            },
        ];
        let room = interior_room_at(&rooms, [2.0, 2.0, 1.5]).unwrap();
        assert_eq!(room, 1);
        let (visible, claimed) = visible_interior_entities(&rooms, &portals, room).unwrap();
        assert!(visible.contains(&0)); // room 0 always visible
        assert!(visible.contains(&1)); // current room 1
        assert!(visible.contains(&3)); // 1-hop neighbor room 2
        assert!(visible.contains(&4)); // 2-hop neighbor room 3
        assert!(visible.contains(&10)); // portal 1-2
        assert!(visible.contains(&11)); // portal 2-3
        assert!(claimed.contains(&5) && !visible.contains(&5)); // 3-hop room 4 culled!
    }

    #[test]
    fn slod_helpers_ignore_invalid_and_missing_maps() {
        assert!(slod_placements(&[0; 64], 64).is_none());
        assert!(slod_bounds(&[0; 64], 64).is_none());
    }

    #[test]
    fn light_emitter_time_flags_and_transform() {
        let night_only = LightEmitter {
            position: [0.0, 0.0, -1.0],
            direction: [0.0, 0.0, -1.0],
            color: [1.0, 0.8, 0.5],
            intensity: 30.0,
            falloff: 5.0,
            falloff_exponent: 8.0,
            time_flags: 0x00e0_007f, // 21:00..06:59
            light_type: 2,
            cone_outer_deg: 65.0,
        };
        assert!(!night_only.is_active_at_hour(14.0));
        assert!(!night_only.is_active_at_hour(20.5));
        assert!(night_only.is_active_at_hour(21.0));
        assert!(night_only.is_active_at_hour(2.5));
        assert!(night_only.is_active_at_hour(6.9));
        assert!(!night_only.is_active_at_hour(7.0));

        let always_on = LightEmitter { time_flags: 0x00ff_ffff, ..night_only };
        assert!(always_on.is_active_at_hour(14.0));
        let script_only = LightEmitter { time_flags: 0, ..night_only };
        assert!(!script_only.is_active_at_hour(0.0));

        let world = night_only.transform([10.0, 20.0, 5.0], [0.0, 0.0, 0.0, 1.0], [1.0, 1.0, 1.0]);
        assert!((world.position[0] - 10.0).abs() < 1e-4);
        assert!((world.position[1] - 20.0).abs() < 1e-4);
        assert!((world.position[2] - 4.0).abs() < 1e-4);
    }
}
