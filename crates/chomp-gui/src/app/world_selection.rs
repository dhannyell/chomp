//! The selected placement: its box, its outline and where it shows on screen.

use super::*;

/// A placement picked in the world, or from the scene tree.
pub(super) struct SelectedInstance {
    /// The model's entry.
    pub(super) asset: u32,
    /// The map file the placement was read from.
    pub(super) placement_asset: u32,
    /// Where it is in the game's world.
    pub(super) position: Vec3,
    pub(super) lod: u8,
    /// The tile it was read in (none for a map opened alone) and its place there.
    pub(super) tile: Option<TileKey>,
    pub(super) index: usize,
    /// In the scene's space: the box's center and eight corners.
    pub(super) center: Vec3,
    pub(super) radius: f32,
    pub(super) corners: [Vec3; 8],
    /// How many placements of the same model are loaded.
    pub(super) loaded: usize,
    /// The mesh's outline and box, in the scene's space.
    pub(super) outline: Arc<Vec<[f32; 3]>>,
}

/// The mesh's box in its own space.
pub(super) fn local_bounds(region: &Region, instance: &Instance) -> Option<(Vec3, Vec3)> {
    let mut bounds: Option<(Vec3, Vec3)> = None;
    for &id in region.geometry.indices.get(instance.indices.clone())? {
        let p = Vec3::from(*region.geometry.positions.get(id as usize)?);
        bounds = Some(bounds.map_or((p, p), |(lo, hi)| (lo.min(p), hi.max(p))));
    }
    bounds
}

/// The eight corners of a box placed in the scene; bit 0 of the index is X,
/// bit 1 Y and bit 2 Z.
pub(super) fn corners_of(bounds: (Vec3, Vec3), transform: &WorldTransform, offset: Vec3) -> [Vec3; 8] {
    let rotation = Quat::from_array(transform.rotation);
    let scale = Vec3::from(transform.scale);
    let (lo, hi) = bounds;
    std::array::from_fn(|i| {
        let pick = |bit: usize, a: f32, b: f32| if i >> bit & 1 == 0 { a } else { b };
        let local = Vec3::new(pick(0, lo.x, hi.x), pick(1, lo.y, hi.y), pick(2, lo.z, hi.z));
        rotation * (local * scale) + Vec3::from(transform.translation) + offset
    })
}

/// The twelve edges of the box, as pairs of points for the renderer's lines.
pub(super) fn box_edges(corners: &[Vec3; 8]) -> Vec<[f32; 3]> {
    let mut edges = Vec::with_capacity(24);
    for a in 0..8usize {
        for bit in 0..3 {
            let b = a | 1 << bit;
            if b != a {
                edges.push(corners[a].to_array());
                edges.push(corners[b].to_array());
            }
        }
    }
    edges
}

impl SelectedInstance {
    /// `offset` takes the placement into the scene's space; `eye` is there too.
    pub(super) fn new(
        tile: Option<TileKey>,
        index: usize,
        instance: &Instance,
        region: &Region,
        offset: Vec3,
        eye: Vec3,
        loaded: usize,
    ) -> Self {
        let (lo, hi) = local_bounds(region, instance).unwrap_or((Vec3::splat(-0.5), Vec3::splat(0.5)));
        let corners = corners_of((lo, hi), &instance.transform, offset);
        let center = corners.iter().fold(Vec3::ZERO, |sum, c| sum + *c) / 8.;
        let radius = corners.iter().map(|c| c.distance(center)).fold(0., f32::max).max(0.1);
        let mut lines = selection_edges(instance, region, offset, eye);
        lines.extend(box_edges(&corners));
        Self {
            asset: instance.id,
            placement_asset: instance.placement_asset,
            position: region.origin + Vec3::from(instance.transform.translation),
            lod: instance.lod,
            tile,
            index,
            center,
            radius,
            corners,
            loaded,
            outline: Arc::new(lines),
        }
    }

    /// The box the local view keeps, a little bigger than the mesh.
    pub(super) fn isolation_box(&self) -> ([f32; 3], [f32; 3]) {
        let (lo, hi) = self
            .corners
            .iter()
            .fold((Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)), |(lo, hi), c| (lo.min(*c), hi.max(*c)));
        let margin = Vec3::splat(0.05 + self.radius * 0.01);
        ((lo - margin).to_array(), (hi + margin).to_array())
    }

    /// Where the camera stands to see the whole placement, from where it looks.
    pub(super) fn framing_eye(&self, yaw: f32, pitch: f32) -> Vec3 {
        self.center + look_back(yaw, pitch) * (self.radius * 3.4).max(4.)
    }

    /// The point over the placement the label hangs from, on the screen of
    /// `viewport` pixels: none behind the camera.
    pub(super) fn label_anchor(&self, camera_bounds: (Vec3, f32), view: &View, viewport: gpui::Size<Pixels>) -> Option<Vec2> {
        let top = self.corners.iter().map(|c| c.z).fold(f32::NEG_INFINITY, f32::max);
        let clip = chomp_render::view_projection(camera_bounds, view) * Vec4::new(self.center.x, self.center.y, top, 1.);
        if clip.w <= 0.001 {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        if ndc.z < 0. || ndc.z > 1. || ndc.x.abs() > 1.2 || ndc.y.abs() > 1.2 {
            return None;
        }
        Some(Vec2::new(
            (ndc.x * 0.5 + 0.5) * f32::from(viewport.width),
            (0.5 - ndc.y * 0.5) * f32::from(viewport.height),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_placed_box_has_eight_corners_and_twelve_edges() {
        let transform = WorldTransform {
            translation: [10., 0., 0.],
            rotation: [0., 0., 0., 1.],
            scale: [2., 1., 1.],
            tint: [255; 4],
        };
        let corners = corners_of((Vec3::splat(-1.), Vec3::splat(1.)), &transform, Vec3::new(0., 5., 0.));
        assert_eq!(corners[0], Vec3::new(8., 4., -1.));
        assert_eq!(corners[7], Vec3::new(12., 6., 1.));
        let edges = box_edges(&corners);
        assert_eq!(edges.len(), 24);
        // Every edge runs along one axis.
        for pair in edges.chunks_exact(2) {
            let d = Vec3::from(pair[1]) - Vec3::from(pair[0]);
            assert_eq!((d.x != 0.) as u8 + (d.y != 0.) as u8 + (d.z != 0.) as u8, 1);
        }
    }
}
