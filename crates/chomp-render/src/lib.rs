//! Chomp's 3D preview: a mesh drawn offscreen with wgpu and read back as a
//! BGRA picture, for a UI that shows pictures (GPUI has no surface to hand
//! out on Windows; see `spikes/viewport/RESULTS.md`).
//!
//! All GPU work happens on one thread of its own, which keeps the device and
//! the shown mesh's buffers. The UI sends the mesh once and then views
//! (size and camera); the thread draws only when something changed, keeps
//! the latest request when several arrive meanwhile, and leaves the newest
//! picture for the UI to take. The UI thread never waits on the GPU.

pub mod skin;

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3, Vec4};

/// What to draw: triangles over positions, with a normal and a texture
/// coordinate per position.
pub struct Model {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    /// Origin at the texture's top left; may be empty.
    pub uvs: Vec<[f32; 2]>,
    /// Three per triangle.
    pub indices: Vec<u32>,
    /// Ranges of `indices` drawn with one material each: (start, count, material).
    pub parts: Vec<(u32, u32, u16)>,
    /// Each material's color texture, by material number, when known.
    pub textures: Vec<Option<Arc<Image>>>,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct WorldTransform {
    pub translation: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
}

impl WorldTransform {
    pub const IDENTITY: Self = Self {
        translation: [0.; 3], rotation: [0., 0., 0., 1.], scale: [1.; 3],
    };
}

pub struct WorldInstances {
    pub transforms: Vec<WorldTransform>,
    pub tints: Vec<[u8; 4]>,
    /// One range into the transform buffer per part of the model.
    pub draws: Vec<WorldDraw>,
    pub bounds: (Vec3, f32),
    pub visibility_bounds: Option<(Vec3, Vec3)>,
}

pub struct WorldDraw {
    pub instances: std::ops::Range<u32>,
    pub vertices: std::ops::Range<u32>,
    /// Center and maximum draw distance, including the group's own radius.
    pub visibility: Option<(Vec3, f32)>,
    pub surface: WorldSurface,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WorldSurface {
    Solid,
    Cutout,
    Overlay,
    Coverage,
}

/// Geometry shared with the map's CPU hit testing.
pub struct WorldGeometry {
    pub positions: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
}

/// World scene data sent once and dropped after the GPU upload.
pub struct WorldUpload {
    pub geometry: Arc<WorldGeometry>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub parts: Vec<(u32, u32, u16)>,
    pub textures: Vec<Option<Arc<Image>>>,
    pub instances: WorldInstances,
}

/// A picture to put on the model: sRGB RGBA rows, tightly packed.
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// How the model is colored.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Shading {
    /// The materials' textures; plain where there is none.
    #[default]
    Textured,
    /// A tint per material.
    Materials,
    /// One color.
    Clay,
}

impl Model {
    /// Center and radius of the bounding sphere around the bounding box.
    pub fn sphere(&self) -> (Vec3, f32) {
        let mut lo = Vec3::splat(f32::MAX);
        let mut hi = Vec3::splat(f32::MIN);
        for p in &self.positions {
            let p = Vec3::from(*p);
            lo = lo.min(p);
            hi = hi.max(p);
        }
        if self.positions.is_empty() {
            return (Vec3::ZERO, 1.);
        }
        ((lo + hi) / 2., ((hi - lo).length() / 2.).max(1e-3))
    }
}

/// Where the camera is, orbiting the model (Z up), and the picture's size.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct View {
    /// In physical pixels.
    pub width: u32,
    pub height: u32,
    /// Around Z and above the horizon, in radians.
    pub yaw: f32,
    pub pitch: f32,
    /// 1 frames the whole model; smaller is closer.
    pub zoom: f32,
    /// Moves the point looked at, in model radii, along the screen's axes.
    pub pan: [f32; 2],
    /// sRGB, 0..1.
    pub background: [f32; 3],
    pub shading: Shading,
    /// World-space eye for free flight. None uses the orbit camera.
    pub fly_eye: Option<[f32; 3]>,
}

impl Default for View {
    fn default() -> Self {
        Self { width: 0, height: 0, yaw: -2.2, pitch: 0.35, zoom: 1., pan: [0., 0.], background: [0.1, 0.1, 0.1], shading: Shading::Textured, fly_eye: None }
    }
}

/// A finished picture: BGRA rows, tightly packed.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    /// The model it shows (what [`Viewer::show`] returned).
    pub model: u64,
    pub view: View,
    /// Time spent on the GPU thread for it.
    pub ms: f32,
}

enum Scene {
    Model(Arc<Model>),
    World(Option<Box<WorldUpload>>),
    Tiles,
}

enum Cmd {
    Show(u64, Scene),
    Pose(u64, Arc<skin::Deformed>),
    WorldTextures(u64, Option<u64>, Vec<(u16, Option<Arc<Image>>)>),
    Lines(u64, Arc<Vec<[f32; 3]>>),
    WorldTile(u64, u64, Option<Box<WorldUpload>>),
    Clear,
    View(View),
}

#[derive(Default)]
struct Shared {
    frame: Option<Frame>,
    error: Option<String>,
    uploaded_tile: Option<(u64, u64)>,
}

/// The handle the UI keeps. Dropping it stops the thread.
pub struct Viewer {
    thread: std::thread::JoinHandle<()>,
    tx: Sender<Cmd>,
    shared: Arc<Mutex<Shared>>,
    next: u64,
}

impl Default for Viewer {
    fn default() -> Self {
        Self::new()
    }
}

impl Viewer {
    pub fn new() -> Self {
        let (tx, rx) = channel();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let s = shared.clone();
        let thread = std::thread::Builder::new().name("chomp-render".into()).spawn(move || run(rx, s)).expect("render thread");
        Self { thread, tx, shared, next: 0 }
    }

    /// Releases the scene and waits for its renderer to exit.
    pub fn retire(self) {
        let Self { tx, thread, .. } = self;
        drop(tx);
        let _ = thread.join();
    }

    /// Hands the model to the GPU thread; returns its number, which frames
    /// showing it carry.
    pub fn show(&mut self, model: Arc<Model>) -> u64 {
        self.next += 1;
        let _ = self.tx.send(Cmd::Show(self.next, Scene::Model(model)));
        self.next
    }

    pub fn show_world(&mut self, upload: WorldUpload) -> u64 {
        self.next += 1;
        let _ = self.tx.send(Cmd::Show(self.next, Scene::World(Some(Box::new(upload)))));
        self.next
    }

    pub fn show_world_tiles(&mut self) -> u64 {
        self.next += 1;
        let _ = self.tx.send(Cmd::Show(self.next, Scene::Tiles));
        self.next
    }

    pub fn world_tile(&self, scene: u64, tile: u64, upload: Option<WorldUpload>) {
        let _ = self.tx.send(Cmd::WorldTile(scene, tile, upload.map(Box::new)));
    }

    pub fn take_uploaded_tile(&self) -> Option<(u64, u64)> {
        self.shared.lock().unwrap().uploaded_tile.take()
    }

    /// Replaces nearby materials independently of the geometry. None restores the base texture.
    pub fn world_textures(&self, model: u64, changes: Vec<(u16, Option<Arc<Image>>)>) {
        let _ = self.tx.send(Cmd::WorldTextures(model, None, changes));
    }

    pub fn world_tile_textures(&self, scene: u64, tile: u64, changes: Vec<(u16, Option<Arc<Image>>)>) {
        let _ = self.tx.send(Cmd::WorldTextures(scene, Some(tile), changes));
    }

    /// Updates vertices of the shown model without re-uploading materials or indices.
    /// Poses for an old model or with a different vertex count are ignored.
    pub fn pose(&self, model: u64, pose: Arc<skin::Deformed>) {
        let _ = self.tx.send(Cmd::Pose(model, pose));
    }

    /// Lines drawn over the shown model, as pairs of points; an empty list
    /// removes them. Lines for an old model are ignored, and showing another
    /// model drops them.
    pub fn lines(&self, model: u64, points: Arc<Vec<[f32; 3]>>) {
        let _ = self.tx.send(Cmd::Lines(model, points));
    }

    /// Frees the shown model.
    pub fn clear(&self) {
        let _ = self.tx.send(Cmd::Clear);
    }

    pub fn view(&self, v: View) {
        let _ = self.tx.send(Cmd::View(v));
    }

    /// The newest picture since the last call, if any.
    pub fn take_frame(&self) -> Option<Frame> {
        self.shared.lock().unwrap().frame.take()
    }

    /// Why nothing can be drawn (no GPU, ...).
    pub fn error(&self) -> Option<String> {
        self.shared.lock().unwrap().error.clone()
    }
}

fn run(rx: Receiver<Cmd>, shared: Arc<Mutex<Shared>>) {
    let mut gpu: Option<Gpu> = None;
    let mut model: Option<(u64, Scene)> = None;
    let mut view: Option<View> = None;
    let mut pending_tiles = std::collections::VecDeque::new();
    let mut building: Option<(u64, u64, std::thread::JoinHandle<Mesh>)> = None;
    let mut pending_pose: Option<Arc<skin::Deformed>> = None;
    let mut pending_textures = std::collections::BTreeMap::new();
    let mut drawn: Option<(u64, View)> = None;
    let mut lines: Arc<Vec<[f32; 3]>> = Default::default();
    let mut new_lines = false;
    loop {
        let first = if building.is_some() {
            match rx.recv_timeout(std::time::Duration::from_millis(4)) {
                Ok(cmd) => Some(cmd),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            }
        };
        for cmd in first.into_iter().chain(rx.try_iter()) {
            match cmd {
                Cmd::Show(id, scene) => {
                    model = Some((id, scene));
                    if let Some(g) = gpu.as_mut() {
                        g.mesh = None;
                        g.tiles.clear();
                    }
                    pending_tiles.clear();
                    drawn = None;
                    pending_pose = None;
                    pending_textures.clear();
                    lines = Default::default();
                    new_lines = true;
                }
                Cmd::Lines(id, points) => {
                    if model.as_ref().is_some_and(|(shown, _)| *shown == id) {
                        lines = points;
                        new_lines = true;
                        drawn = None;
                    }
                }
                Cmd::Pose(id, pose) => {
                    if model.as_ref().is_some_and(|(shown, scene)| *shown == id && matches!(scene, Scene::Model(m) if pose.positions.len() == m.positions.len() && pose.normals.len() == m.positions.len())) {
                        pending_pose = Some(pose);
                        drawn = None;
                    }
                }
                Cmd::WorldTextures(id, tile, changes) => {
                    if model.as_ref().is_some_and(|(shown, scene)| *shown == id
                        && matches!((tile, scene), (None, Scene::World(_)) | (Some(_), Scene::Tiles))) {
                        pending_textures.extend(changes.into_iter().map(|(mat, img)| ((tile, mat), img)));
                        drawn = None;
                    }
                }
                Cmd::WorldTile(scene, id, upload) => {
                    if model.as_ref().is_some_and(|(shown, model)| *shown == scene && matches!(model, Scene::Tiles)) {
                        pending_tiles.push_back((id, upload));
                        drawn = None;
                    }
                }
                Cmd::Clear => {
                    model = None;
                    pending_pose = None;
                    pending_textures.clear();
                    pending_tiles.clear();
                }
                Cmd::View(v) => view = Some(v),
            }
        }
        if building.as_ref().is_some_and(|(_, _, job)| job.is_finished()) {
            let (scene, tile, job) = building.take().unwrap();
            match job.join() {
                Ok(mesh) if model.as_ref().is_some_and(|(id, mode)| *id == scene && matches!(mode, Scene::Tiles)) => {
                    gpu.as_mut().unwrap().tiles.insert(tile, mesh);
                    shared.lock().unwrap().uploaded_tile = Some((scene, tile));
                    drawn = None;
                }
                Err(_) => {
                    shared.lock().unwrap().error = Some("Map tile upload failed.".into());
                }
                _ => {}
            }
        }
        let (Some((id, scene)), Some(v)) = (model.as_mut(), view) else {
            if let Some(g) = gpu.as_mut() {
                g.mesh = None;
                g.tiles.clear();
            }
            drawn = None;
            continue;
        };
        if v.width == 0 || v.height == 0 || (drawn == Some((*id, v)) && pending_tiles.is_empty()) {
            continue;
        }
        if gpu.is_none() {
            match Gpu::new() {
                Ok(g) => gpu = Some(g),
                Err(e) => {
                    shared.lock().unwrap().error = Some(e);
                    continue;
                }
            }
        }
        let g = gpu.as_mut().unwrap();
        if matches!(scene, Scene::Tiles) {
            while building.is_none() {
                let Some((tile, upload)) = pending_tiles.pop_front() else { break };
                if let Some(upload) = upload {
                    let uploader = g.uploader.clone();
                    let job = std::thread::spawn(move || uploader.make_mesh(UploadMesh {
                        positions: &upload.geometry.positions, normals: &upload.normals, uvs: &upload.uvs,
                        indices: &upload.geometry.indices, parts: &upload.parts, textures: &upload.textures,
                        sphere: upload.instances.bounds,
                    }, Some(&upload.instances), true));
                    building = Some((*id, tile, job));
                } else {
                    g.tiles.remove(&tile);
                }
            }
            if g.tiles.is_empty() {
                continue;
            }
        } else if g.mesh.as_ref().is_none_or(|(mid, _)| mid != id) {
            match scene {
                Scene::Model(m) => g.upload(*id, UploadMesh {
                    positions: &m.positions, normals: &m.normals, uvs: &m.uvs,
                    indices: &m.indices, parts: &m.parts, textures: &m.textures,
                    sphere: m.sphere(),
                }, None),
                Scene::Tiles => unreachable!(),
                Scene::World(pending) => {
                    let Some(w) = pending.take() else { continue };
                    g.upload(*id, UploadMesh {
                        positions: &w.geometry.positions, normals: &w.normals, uvs: &w.uvs,
                        indices: &w.geometry.indices, parts: &w.parts, textures: &w.textures,
                        sphere: w.instances.bounds,
                    }, Some(&w.instances));
                }
            }
            new_lines = true;
        }
        if std::mem::take(&mut new_lines) {
            g.set_lines(&lines);
        }
        if let (Scene::Model(m), Some(pose)) = (scene, pending_pose.take()) {
            g.update_pose(m, &pose);
        }
        for ((tile, material), image) in std::mem::take(&mut pending_textures) {
            g.world_texture(tile, material, image.as_deref());
        }
        let t = std::time::Instant::now();
        let bgra = g.draw(&v);
        drawn = Some((*id, v));
        shared.lock().unwrap().frame = Some(Frame { width: v.width, height: v.height, bgra, model: *id, view: v, ms: t.elapsed().as_secs_f32() * 1000. });
    }
    if let Some((_, _, job)) = building {
        let _ = job.join();
    }

}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Vertex {
    pos: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
    tint: [u8; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Uniforms {
    mvp: [[f32; 4]; 4],
    /// Toward the light, world space; w unused.
    light: [f32; 4],
    /// Toward the camera, world space.
    eye: [f32; 4],
    fog_color: [f32; 4],
    camera_position: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PartColor {
    /// rgb, and w = 1 to multiply by the texture.
    color: [f32; 4],
}

const SHADER: &str = r#"
struct U { mvp: mat4x4<f32>, light: vec4<f32>, eye: vec4<f32>, fog_color: vec4<f32>, camera_position: vec4<f32> };
@group(0) @binding(0) var<uniform> u: U;
@group(1) @binding(0) var<uniform> tint: vec4<f32>;
@group(1) @binding(1) var tex: texture_2d<f32>;
@group(1) @binding(2) var smp: sampler;
struct VOut { @builtin(position) pos: vec4<f32>, @location(0) n: vec3<f32>, @location(1) uv: vec2<f32>, @location(2) tint: vec3<f32>, @location(3) world: vec3<f32> };
fn rotate(q: vec4<f32>, v: vec3<f32>) -> vec3<f32> {
    let k = 2.0 * cross(q.xyz, v);
    return v + q.w * k + cross(q.xyz, k);
}
@vertex fn vs(
    @location(0) p: vec3<f32>, @location(1) n: vec3<f32>, @location(2) uv: vec2<f32>,
    @location(3) t: vec3<f32>, @location(4) r: vec4<f32>, @location(5) s: vec3<f32>,
    @location(6) tint: vec4<f32>,
) -> VOut {
    var o: VOut;
    o.world = t + rotate(r, p * s);
    o.pos = u.mvp * vec4<f32>(o.world, 1.0);
    o.n = rotate(r, n / s);
    o.uv = uv;
    o.tint = select(tint.rgb / 12.92, pow((tint.rgb + 0.055) / 1.055, vec3<f32>(2.4)), tint.rgb > vec3<f32>(0.04045));
    return o;
}
@vertex fn coverage(@location(0) p: vec3<f32>, @location(1) n: vec3<f32>, @location(2) uv: vec2<f32>, @location(3) t: vec3<f32>) -> VOut {
    let world = p + t;
    let pos = u.mvp * vec4<f32>(world, 1.0);
    return VOut(vec4<f32>(pos.xy, 0.0, pos.w), n, uv, vec3<f32>(1.0), world);
}
fn shaded(i: VOut, front: bool) -> vec4<f32> {
    var n = normalize(i.n);
    // Geometry seen from behind (single-sided planes) is lit as its front.
    if (!front) { n = -n; }
    let key = max(dot(n, u.light.xyz), 0.0);
    let fill = max(dot(n, u.eye.xyz), 0.0);
    // Sky above, ground below.
    let hemi = mix(vec3<f32>(0.10, 0.09, 0.08), vec3<f32>(0.20, 0.22, 0.26), n.z * 0.5 + 0.5);
    var alpha = 1.0;
    var albedo = tint.rgb;
    if (tint.w > 0.5) {
        let t = textureSample(tex, smp, i.uv);
        alpha = t.a;
        albedo = t.rgb;
    }
    let c = albedo * i.tint * (hemi + key * 0.75 + fill * 0.25);
    let distance = length(i.world.xy - u.camera_position.xy);
    let haze = smoothstep(240.0, 378.0, distance) * u.fog_color.w;
    return vec4<f32>(mix(c, u.fog_color.rgb, haze), alpha);

}
@fragment fn fs(i: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let c = shaded(i, front);
    if c.a < 0.35 { discard; }
    return vec4<f32>(c.rgb, 1.0);
}
@fragment fn solid(i: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    return vec4<f32>(shaded(i, front).rgb, 1.0);
}
@fragment fn overlay(i: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    return shaded(i, front);
}
"#;

/// Overlay lines, one flat color (linear values).
const LINE_SHADER: &str = r#"
struct U { mvp: mat4x4<f32>, light: vec4<f32>, eye: vec4<f32> };
@group(0) @binding(0) var<uniform> u: U;
@vertex fn vs(@location(0) p: vec3<f32>) -> @builtin(position) vec4<f32> { return u.mvp * vec4<f32>(p, 1.0); }
@fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(0.99, 0.53, 0.05, 1.0); }
"#;

const COLOR: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8UnormSrgb;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const SAMPLES: u32 = 4;

struct Target {
    w: u32,
    h: u32,
    padded: u32,
    msaa: wgpu::TextureView,
    resolve: wgpu::Texture,
    resolve_view: wgpu::TextureView,
    depth: wgpu::TextureView,
    readback: wgpu::Buffer,
}

struct Mesh {
    vertices: Vec<(u32, wgpu::Buffer)>,
    ibuf: wgpu::Buffer,
    instance_buffer: wgpu::Buffer,
    parts: Vec<DrawPart>,
    world_textures: std::collections::HashMap<u16, wgpu::BindGroup>,
    plain: wgpu::BindGroup,
    /// Overlay lines: their points and how many.

    sphere: (Vec3, f32),
    visibility_bounds: Option<(Vec3, Vec3)>,
}

struct DrawPart {
    start: u32,
    count: u32,
    tint: wgpu::BindGroup,
    textured: Option<wgpu::BindGroup>,
    material: u16,
    instances: std::ops::Range<u32>,
    surface: Option<WorldSurface>,
    visibility: Option<(Vec3, f32)>,
    page: usize,
}

fn surface_layer(surface: Option<WorldSurface>) -> u8 {
    match surface {
        Some(WorldSurface::Overlay) => 2,
        Some(WorldSurface::Coverage) => 1,
        _ => 0,
    }
}

pub const WORLD_TILES_BOUNDS: (Vec3, f32) = (Vec3::ZERO, 600.);

struct UploadMesh<'a> {
    positions: &'a [[f32; 3]],
    normals: &'a [[f32; 3]],
    uvs: &'a [[f32; 2]],
    indices: &'a [u32],
    parts: &'a [(u32, u32, u16)],
    textures: &'a [Option<Arc<Image>>],
    sphere: (Vec3, f32),
}

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    solid_pipeline: wgpu::RenderPipeline,
    cutout_pipeline: wgpu::RenderPipeline,
    overlay_pipeline: wgpu::RenderPipeline,
    coverage_pipeline: wgpu::RenderPipeline,
    line_pipeline: wgpu::RenderPipeline,
    lines: Option<(wgpu::Buffer, u32)>,
    uniform: wgpu::Buffer,
    globals: wgpu::BindGroup,
    uploader: MeshUploader,
    target: Option<Target>,
    mesh: Option<(u64, Mesh)>,
    tiles: std::collections::BTreeMap<u64, Mesh>,
}

#[derive(Clone)]
struct MeshUploader {
    device: wgpu::Device,
    queue: wgpu::Queue,
    tint_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    white: wgpu::TextureView,
}

impl MeshUploader {
    /// A part's look: a color, times the texture when one is given.
    fn tint(&self, color: [f32; 3], texture: Option<&wgpu::TextureView>) -> wgpu::BindGroup {
        use wgpu::util::DeviceExt;
        let buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("tint"),
            contents: bytemuck::bytes_of(&PartColor { color: [color[0], color[1], color[2], if texture.is_some() { 1. } else { 0. }] }),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.tint_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(texture.unwrap_or(&self.white)) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        })
    }

    fn make_mesh(&self, m: UploadMesh<'_>, world: Option<&WorldInstances>, streamed: bool) -> Mesh {
        const EMPTY: [Vertex; 1] = [Vertex { pos: [0.; 3], normal: [0.; 3], uv: [0.; 2], tint: [255; 4] }];
        use wgpu::util::DeviceExt;
        let per_page = (self.device.limits().max_buffer_size as usize / std::mem::size_of::<Vertex>()).min(4_000_000);
        let mut pages = vec![0..0];
        if let Some(world) = world {
            for draw in &world.draws {
                let start = draw.vertices.start as usize;
                let end = draw.vertices.end as usize;
                let current = pages.last_mut().unwrap();
                if end.saturating_sub(current.start) > per_page && current.end > current.start
                    && start >= current.end
                {
                    pages.push(start..end);
                } else {
                    current.end = current.end.max(end);
                }
            }
        } else {
            pages[0].end = m.positions.len();
        }
        let vertices: Vec<_> = pages.into_iter().map(|page| {
            let verts: Vec<Vertex> = page.clone().map(|i| Vertex {
                pos: m.positions[i],
                normal: m.normals.get(i).copied().unwrap_or([0., 0., 1.]),
                uv: m.uvs.get(i).copied().unwrap_or_default(),
                tint: world.and_then(|w| w.tints.get(i)).copied().unwrap_or([255; 4]),
            }).collect();
            let buffer = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("vertices"),
                contents: bytemuck::cast_slice(if verts.is_empty() { &EMPTY[..] } else { &verts[..] }),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            });
            (page.start as u32, buffer)
        }).collect();
        let ibuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("indices"),
            contents: bytemuck::cast_slice(if m.indices.is_empty() { &[0u32; 3] } else { &m.indices[..] }),
            usage: wgpu::BufferUsages::INDEX,
        });
        let identity = [WorldTransform::IDENTITY];
        let transforms = world.map_or(identity.as_slice(), |w| w.transforms.as_slice());
        let instance_buffer = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("instances"),
            contents: bytemuck::cast_slice(transforms),
            usage: wgpu::BufferUsages::VERTEX,
        });
        // One GPU texture per distinct picture.
        let mut uploaded = std::collections::HashMap::new();
        let mut batch_bytes = 0;
        let mut view_of = |img: &Arc<Image>| -> wgpu::TextureView {
            uploaded.entry(Arc::as_ptr(img))
                .or_insert_with(|| {
                    let view = upload_image(&self.device, &self.queue, img);
                    batch_bytes += img.rgba.len();
                    if streamed && batch_bytes >= 2 << 20 {
                        self.queue.submit([]);
                        batch_bytes = 0;
                    }
                    view
                }).clone()
        };
        let mut appearances = std::collections::HashMap::new();
        let mut parts: Vec<_> = m
            .parts
            .iter()
            .enumerate()
            .map(|(i, &(start, count, mat))| {
                let (tint, textured) = appearances.entry(mat).or_insert_with(|| {
                    let tex = m.textures.get(mat as usize).and_then(Option::as_ref).filter(|i| i.width > 0 && i.height > 0);
                    let textured = tex.map(|img| self.tint([1., 1., 1.], Some(&view_of(img))));
                    (self.tint(material_color(mat), None), textured)
                });
                let draw = world.and_then(|w| w.draws.get(i));
                DrawPart {
                    start, count, material: mat, tint: tint.clone(), textured: textured.clone(),
                    instances: draw.map_or(0..1, |d| d.instances.clone()),
                    surface: draw.map(|d| d.surface),
                    visibility: draw.and_then(|d| d.visibility),
                    page: draw.map_or(0, |d| vertices.partition_point(|(start, _)| *start <= d.vertices.start).saturating_sub(1)),
                }
            })
            .collect();
        if streamed && batch_bytes != 0 {
            self.queue.submit([]);
        }
        parts.sort_by_key(|p| surface_layer(p.surface));
        let plain = self.tint(CLAY, None);
        Mesh { vertices, ibuf, instance_buffer, parts, world_textures: Default::default(), plain, sphere: m.sphere, visibility_bounds: world.and_then(|world| world.visibility_bounds) }
    }

}

impl Drop for Gpu {
    fn drop(&mut self) {
        self.device.destroy();
    }
}

impl Gpu {
    fn new() -> Result<Self, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .map_err(|e| format!("no GPU adapter: {e}"))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("chomp-render"),
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .map_err(|e| format!("no GPU device: {e}"))?;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("mesh"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let uniform_layout = |vis| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: None,
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: vis,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                }],
            })
        };
        let global_layout = uniform_layout(wgpu::ShaderStages::VERTEX_FRAGMENT);
        let tint_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&global_layout), Some(&tint_layout)],
            ..Default::default()
        });
        let make_pipeline = |surface| {
            let coverage = surface == Some(WorldSurface::Coverage);
            let overlay = surface == Some(WorldSurface::Overlay);
            let fragment = match surface {
                Some(WorldSurface::Overlay) => "overlay",
                Some(WorldSurface::Solid | WorldSurface::Coverage) => "solid",
                Some(WorldSurface::Cutout) | None => "fs",
            };
            let mut color = wgpu::ColorTargetState::from(COLOR);
            if overlay { color.blend = Some(wgpu::BlendState::ALPHA_BLENDING); }
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mesh"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some(if coverage { "coverage" } else { "vs" }),
                compilation_options: Default::default(),
                buffers: &[
                    Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<Vertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2, 6 => Unorm8x4],
                    }),
                    Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<WorldTransform>() as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &wgpu::vertex_attr_array![3 => Float32x3, 4 => Float32x4, 5 => Float32x3],
                    }),
                ],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some(fragment),
                compilation_options: Default::default(),
                targets: &[Some(color)],
            }),
            primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(!coverage && !overlay),
                depth_compare: Some(match surface {
                    Some(WorldSurface::Coverage) => wgpu::CompareFunction::Equal,
                    Some(WorldSurface::Overlay) => wgpu::CompareFunction::GreaterEqual,
                    Some(_) => wgpu::CompareFunction::Greater,
                    None => wgpu::CompareFunction::Less,
                }),
                stencil: Default::default(),
                bias: if overlay {
                    wgpu::DepthBiasState { constant: 4, slope_scale: 1., clamp: 0. }
                } else { Default::default() },
            }),
            multisample: wgpu::MultisampleState { count: SAMPLES, ..Default::default() },
            multiview_mask: None,
            cache: None,
            })
        };
        let pipeline = make_pipeline(None);
        let solid_pipeline = make_pipeline(Some(WorldSurface::Solid));
        let cutout_pipeline = make_pipeline(Some(WorldSurface::Cutout));
        let overlay_pipeline = make_pipeline(Some(WorldSurface::Overlay));
        let coverage_pipeline = make_pipeline(Some(WorldSurface::Coverage));
        let line_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("lines"), source: wgpu::ShaderSource::Wgsl(LINE_SHADER.into()) });
        let line_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&global_layout)], ..Default::default() });
        let line_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("lines"),
            layout: Some(&line_layout),
            vertex: wgpu::VertexState {
                module: &line_shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout { array_stride: 12, step_mode: wgpu::VertexStepMode::Vertex, attributes: &wgpu::vertex_attr_array![0 => Float32x3] })],
            },
            fragment: Some(wgpu::FragmentState { module: &line_shader, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[Some(COLOR.into())] }),
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::LineList, ..Default::default() },
            // Hidden behind the model, drawn over the surfaces they lie on.
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState { count: SAMPLES, ..Default::default() },
            multiview_mask: None,
            cache: None,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("uniforms"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let globals = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &global_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() }],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("textures"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: 8,
            ..Default::default()
        });
        let white = upload_image(&device, &queue, &Image { width: 1, height: 1, rgba: vec![255; 4] });
        let uploader = MeshUploader { device: device.clone(), queue: queue.clone(), tint_layout, sampler, white };
        Ok(Self { device, queue, pipeline, solid_pipeline, cutout_pipeline, overlay_pipeline, coverage_pipeline, line_pipeline, lines: None, uniform, globals, uploader, target: None, mesh: None, tiles: Default::default() })
    }

    fn upload(&mut self, id: u64, m: UploadMesh<'_>, world: Option<&WorldInstances>) {
        self.mesh = None;
        self.mesh = Some((id, self.uploader.make_mesh(m, world, false)));
    }

    fn world_texture(&mut self, tile: Option<u64>, material: u16, image: Option<&Image>) {
        let texture = image.map(|img| {
            let view = upload_image(&self.device, &self.queue, img);
            self.uploader.tint([1., 1., 1.], Some(&view))
        });
        let mesh = match tile {
            Some(tile) => self.tiles.get_mut(&tile),
            None => self.mesh.as_mut().map(|(_, mesh)| mesh),
        };
        let Some(mesh) = mesh else { return };
        if let Some(texture) = texture {
            mesh.world_textures.insert(material, texture);
        } else {
            mesh.world_textures.remove(&material);
        }
    }

    fn set_lines(&mut self, points: &[[f32; 3]]) {
        use wgpu::util::DeviceExt;
        // As many as one buffer holds, in whole segments.
        let most = (self.device.limits().max_buffer_size / 12).min(u32::MAX as u64) as usize;
        let n = points.len().min(most) & !1;
        self.lines = (n > 0).then(|| {
            let buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("lines"), contents: bytemuck::cast_slice(&points[..n]), usage: wgpu::BufferUsages::VERTEX });
            (buf, n as u32)
        });
    }

    fn update_pose(&mut self, model: &Model, pose: &skin::Deformed) {
        let Some((_, mesh)) = self.mesh.as_mut() else { return };
        if pose.positions.is_empty() { return; }
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for p in &pose.positions {
            let p = Vec3::from(*p);
            lo = lo.min(p);
            hi = hi.max(p);
        }
        mesh.sphere.0 = (lo + hi) / 2.;
        let vertices: Vec<Vertex> = pose.positions.iter().enumerate().map(|(i, p)| Vertex {
            pos: *p,
            normal: pose.normals[i],
            uv: model.uvs.get(i).copied().unwrap_or_default(),
            tint: [255; 4],
        }).collect();
        self.queue.write_buffer(&mesh.vertices[0].1, 0, bytemuck::cast_slice(&vertices));
    }

    fn target(&mut self, w: u32, h: u32) {
        if self.target.as_ref().is_some_and(|t| t.w == w && t.h == h) {
            return;
        }
        let tex = |label, format, samples, usage| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let msaa = tex("msaa", COLOR, SAMPLES, wgpu::TextureUsages::RENDER_ATTACHMENT).create_view(&Default::default());
        let resolve = tex("resolve", COLOR, 1, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC);
        let depth = tex("depth", DEPTH, SAMPLES, wgpu::TextureUsages::RENDER_ATTACHMENT).create_view(&Default::default());
        let padded = (w * 4).div_ceil(256) * 256;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: padded as u64 * h as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let resolve_view = resolve.create_view(&Default::default());
        self.target = Some(Target { w, h, padded, msaa, resolve, resolve_view, depth, readback });
    }

    fn draw_mesh(&self, pass: &mut wgpu::RenderPass<'_>, mesh: &Mesh, v: &View, layer: u8) {
        let start = mesh.parts.partition_point(|part| surface_layer(part.surface) < layer);
        let end = mesh.parts.partition_point(|part| surface_layer(part.surface) <= layer);
        if start == end {
            return;
        }
        let mut page = usize::MAX;
        let eye = v.fly_eye.map(Vec3::from);
        pass.set_index_buffer(mesh.ibuf.slice(..), wgpu::IndexFormat::Uint32);
        pass.set_vertex_buffer(1, mesh.instance_buffer.slice(..));
        let mut current_surface = None;
        pass.set_pipeline(&self.pipeline);
        for part in &mesh.parts[start..end] {
            if let (Some(eye), Some((point, reach))) = (eye, part.visibility)
                && eye.distance_squared(point) > reach * reach
            {
                continue;
            }
            if page != part.page {
                page = part.page;
                pass.set_vertex_buffer(0, mesh.vertices[page].1.slice(..));
            }
            if part.surface != current_surface {
                current_surface = part.surface;
                pass.set_pipeline(match current_surface {
                    Some(WorldSurface::Solid) => &self.solid_pipeline,
                    Some(WorldSurface::Cutout) => &self.cutout_pipeline,
                    Some(WorldSurface::Overlay) => &self.overlay_pipeline,
                    Some(WorldSurface::Coverage) => &self.coverage_pipeline,
                    _ => &self.pipeline,
                });
            }
            let texture = mesh.world_textures.get(&part.material).or(part.textured.as_ref());
            let look = match (v.shading, texture) {
                (Shading::Textured, Some(t)) => t,
                (Shading::Materials, _) => &part.tint,
                (Shading::Textured, None) if part.material >= WORLD_BUILDING_MATERIAL => &part.tint,
                (Shading::Textured | Shading::Clay, _) => &mesh.plain,
            };
            pass.set_bind_group(1, look, &[]);
            pass.draw_indexed(part.start..part.start + part.count, -(mesh.vertices[page].0 as i32), part.instances.clone());
    }
    }

    fn draw(&mut self, v: &View) -> Vec<u8> {
        let (w, h) = (v.width, v.height);
        self.target(w, h);
        let main = self.mesh.as_ref().map(|(_, mesh)| mesh);
        let (cam, light, eye_dir) = camera(main.map_or(WORLD_TILES_BOUNDS, |mesh| mesh.sphere), v);
        let t = self.target.as_ref().unwrap();
        let lin = |c: f32| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
        let color = v.background.map(lin);
        let bg = color.map(f64::from);
        let u = Uniforms {
            mvp: cam.to_cols_array_2d(), light: light.extend(0.).to_array(), eye: eye_dir.extend(0.).to_array(),
            fog_color: Vec3::from(color).extend(f32::from(main.is_none())).to_array(),
            camera_position: Vec3::from(v.fly_eye.unwrap_or_default()).extend(0.).to_array(),
        };
        self.queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&u));
        let mut enc = self.device.create_command_encoder(&Default::default());
        // Reject tiles outside the view or entirely behind the distance fog.
        let clip_w = cam.row(3);
        let x = cam.row(0);
        let y = cam.row(1);
        let z = cam.row(2);
        let planes = [clip_w + x, clip_w - x, clip_w + y, clip_w - y, z, clip_w - z];
        let camera_xy = Vec3::from(v.fly_eye.unwrap_or_default()).truncate();
        let visible: Vec<_> = self.tiles.values().filter(|mesh| {
            let Some((lo, hi)) = mesh.visibility_bounds else { return true };
            if camera_xy.distance_squared(camera_xy.clamp(lo.truncate(), hi.truncate())) > 378.0f32.powi(2) {
                return false;
            }
            planes.iter().all(|plane| {
                let normal = plane.truncate();
                let positive = Vec3::select(normal.cmpge(Vec3::ZERO), hi, lo);
                normal.dot(positive) + plane.w >= 0.
            })
        }).collect();
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("mesh"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &t.msaa,
                    depth_slice: None,
                    resolve_target: Some(&t.resolve_view),
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: bg[0], g: bg[1], b: bg[2], a: 1.0 }),
                        store: wgpu::StoreOp::Discard,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &t.depth,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(if v.fly_eye.is_some() { 0.0 } else { 1.0 }), store: wgpu::StoreOp::Discard }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.globals, &[]);
            for layer in 0..=2 {
                for mesh in main.into_iter().chain(visible.iter().copied()) {
                    self.draw_mesh(&mut pass, mesh, v, layer);
                }
            }
            if let Some((points, n)) = self.lines.as_ref() {
                pass.set_pipeline(&self.line_pipeline);
                pass.set_bind_group(0, &self.globals, &[]);
                pass.set_vertex_buffer(0, points.slice(..));
                pass.draw(0..*n, 0..1);
            }
        }
        enc.copy_texture_to_buffer(
            t.resolve.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &t.readback,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(t.padded), rows_per_image: Some(h) },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        let frame_submission = self.queue.submit([enc.finish()]);
        let slice = t.readback.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| ());
        let _ = self.device.poll(wgpu::PollType::Wait {
            submission_index: Some(frame_submission),
            timeout: None,
        });
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        if let Ok(data) = slice.get_mapped_range() {
            for row in data.chunks(t.padded as usize).take(h as usize) {
                out.extend_from_slice(&row[..(w * 4) as usize]);
            }
        }
        t.readback.unmap();
        out.resize((w * h * 4) as usize, 0);
        out
    }
}

const CLAY: [f32; 3] = [0.62, 0.60, 0.57];

/// An sRGB texture with its mip chain (box-filtered on the CPU).
fn upload_image(device: &wgpu::Device, queue: &wgpu::Queue, img: &Image) -> wgpu::TextureView {
    let (w, h) = (img.width.max(1), img.height.max(1));
    let levels = 32 - w.max(h).leading_zeros();
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("texture"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let mut level = img.rgba.clone();
    level.resize((w * h * 4) as usize, 255);
    let (mut lw, mut lh) = (w, h);
    for mip in 0..levels {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: mip, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &level,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(lw * 4), rows_per_image: Some(lh) },
            wgpu::Extent3d { width: lw, height: lh, depth_or_array_layers: 1 },
        );
        if mip + 1 == levels {
            break;
        }
        let (nw, nh) = ((lw / 2).max(1), (lh / 2).max(1));
        let mut next = vec![0u8; (nw * nh * 4) as usize];
        for y in 0..nh {
            for x in 0..nw {
                for c in 0..4 {
                    let at = |xx: u32, yy: u32| level[((yy.min(lh - 1) * lw + xx.min(lw - 1)) * 4 + c) as usize] as u32;
                    let sum = at(2 * x, 2 * y) + at(2 * x + 1, 2 * y) + at(2 * x, 2 * y + 1) + at(2 * x + 1, 2 * y + 1);
                    next[((y * nw + x) * 4 + c) as usize] = (sum / 4) as u8;
                }
            }
        }
        level = next;
        (lw, lh) = (nw, nh);
    }
    tex.create_view(&Default::default())
}

/// A soft color per material number, clay-like.
/// Reserved material for the untextured terrain in the world viewer.
pub const WORLD_TERRAIN_MATERIAL: u16 = u16::MAX;
pub const WORLD_ROAD_MATERIAL: u16 = u16::MAX - 1;
pub const WORLD_PLANT_MATERIAL: u16 = u16::MAX - 2;
pub const WORLD_BUILDING_MATERIAL: u16 = u16::MAX - 3;

fn material_color(m: u16) -> [f32; 3] {
    match m {
        WORLD_TERRAIN_MATERIAL => return [0.28, 0.31, 0.26],
        WORLD_ROAD_MATERIAL => return [0.145, 0.15, 0.157],
        WORLD_PLANT_MATERIAL => return [0.11, 0.17, 0.075],
        WORLD_BUILDING_MATERIAL => return [0.48, 0.45, 0.40],
        _ => {}
    }
    // Golden-angle hues, low saturation.
    // HSL to RGB: f(n) = l - a * clamp(min(k - 3, 9 - k), -1, 1), k = (n + hue * 12) mod 12.
    let hue = (m as f32 * 0.618_034).fract();
    let (s, l) = (0.28f32, 0.58f32);
    let a = s * l.min(1. - l);
    let f = |n: f32| {
        let k = (n + hue * 12.) % 12.;
        l - a * (k - 3.).min(9. - k).clamp(-1., 1.)
    };
    [f(0.), f(8.), f(4.)]
}

/// The view-projection matrix, the light's direction and the camera's
/// direction (both toward them, world space).
pub fn view_projection(bounds: (Vec3, f32), view: &View) -> Mat4 {
    camera(bounds, view).0
}

fn camera((center, radius): (Vec3, f32), v: &View) -> (Mat4, Vec3, Vec3) {
    let fov = 40f32.to_radians();
    let dist = radius / (fov / 2.).sin() * v.zoom.max(0.01);
    let dir = Vec3::new(v.pitch.cos() * v.yaw.cos(), v.pitch.cos() * v.yaw.sin(), v.pitch.sin());
    let right = Vec3::Z.cross(dir).try_normalize().unwrap_or(Vec3::X);
    let up = dir.cross(right);
    let target = center + (right * v.pan[0] + up * v.pan[1]) * radius;
    let (eye, target, near, far) = if let Some(eye) = v.fly_eye {
        let eye = Vec3::from(eye);
        (eye, eye - dir, 0.15, (eye.distance(center) + radius * 2.).max(500.))
    } else {
        (target + dir * dist, target, (dist - radius * 1.5).max(radius * 0.002), dist + radius * 1.5)
    };
    let aspect = v.width as f32 / v.height.max(1) as f32;
    let proj = if v.fly_eye.is_some() {
        // Reverse Z spreads floating-point depth precision over the district.
        let f = (fov * 0.5).tan().recip();
        Mat4::from_cols(
            Vec4::new(f / aspect, 0., 0., 0.),
            Vec4::new(0., f, 0., 0.),
            Vec4::new(0., 0., near / (far - near), -1.),
            Vec4::new(0., 0., far * near / (far - near), 0.),
        )
    } else {
        glam::camera::rh::proj::directx::perspective(fov, aspect, near, far)
    };
    let view = glam::camera::rh::view::look_at_mat4(eye, target, up);
    // Key light from above, over the camera's left shoulder.
    let light = if v.fly_eye.is_some() {
        Vec3::new(-0.5, -0.4, 1.).normalize()
    } else {
        (dir + up * 0.8 - right * 0.6 + Vec3::Z * 0.4).normalize()
    };
    (proj * view, light, dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_frames_the_model() {
        let v = View { width: 100, height: 100, ..Default::default() };
        let (m, _, _) = camera((Vec3::new(10., 0., 0.), 2.), &v);
        let c = m.project_point3(Vec3::new(10., 0., 0.));
        assert!(c.x.abs() < 1e-4 && c.y.abs() < 1e-4 && (0. ..1.).contains(&c.z));
        // Every point of the sphere is on screen.
        for p in [Vec3::X, Vec3::NEG_X, Vec3::Y, Vec3::NEG_Y, Vec3::Z, Vec3::NEG_Z] {
            let c = m.project_point3(Vec3::new(10., 0., 0.) + p * 2.);
            assert!(c.x.abs() <= 1. && c.y.abs() <= 1. && (0. ..1.).contains(&c.z), "{p} -> {c}");
        }
    }

    #[test]
    fn material_colors_are_soft() {
        for m in 0..50 {
            let c = material_color(m);
            assert!(c.iter().all(|&x| (0.35..0.8).contains(&x)), "{m}: {c:?}");
        }
    }

    /// Draws a triangle on the GPU and reads it back (skipped without one).
    #[test]
    fn draws_offscreen() {
        let mut v = Viewer::new();
        let id = v.show(Arc::new(Model {
            positions: vec![[-1., 0., -1.], [1., 0., -1.], [0., 0., 1.]],
            normals: vec![[0., -1., 0.]; 3],
            uvs: Vec::new(),
            indices: vec![0, 1, 2],
            parts: vec![(0, 3, 0)],
            textures: Vec::new(),
        }));
        v.view(View { width: 64, height: 48, yaw: -std::f32::consts::FRAC_PI_2, pitch: 0., background: [0., 0., 0.], ..Default::default() });
        let t = std::time::Instant::now();
        let f = loop {
            if let Some(f) = v.take_frame() {
                break f;
            }
            if v.error().is_some() || t.elapsed().as_secs() > 20 {
                eprintln!("no GPU: {:?}", v.error());
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!((f.width, f.height, f.model), (64, 48, id));
        assert_eq!(f.bgra.len(), 64 * 48 * 4);
        let at = |x: usize, y: usize| &f.bgra[(y * 64 + x) * 4..][..4];
        assert!(at(32, 24).iter().take(3).any(|&c| c > 40), "center: {:?}", at(32, 24));
        assert_eq!(&at(1, 1)[..3], &[0, 0, 0]);
        v.pose(id, Arc::new(skin::Deformed {
            positions: vec![[-0.3, 0., -1.], [1.7, 0., -1.], [0.7, 0., 1.5]],
            normals: vec![[0., -1., 0.]; 3],
        }));
        let t = std::time::Instant::now();
        let moved = loop {
            if let Some(f) = v.take_frame() { break f; }
            assert!(t.elapsed().as_secs() <= 20, "pose was not rendered");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(moved.model, id);
        assert_ne!(moved.bgra, f.bgra, "pose should change the rendered picture");
        v.lines(id, Arc::new(vec![[-1., -0.5, 0.9], [1., -0.5, 0.9]]));
        let t = std::time::Instant::now();
        let lined = loop {
            if let Some(f) = v.take_frame() { break f; }
            assert!(t.elapsed().as_secs() <= 20, "lines were not rendered");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_ne!(lined.bgra, moved.bgra, "lines should change the rendered picture");
    }
}
