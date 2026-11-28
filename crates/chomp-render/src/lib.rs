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
use glam::{Mat4, Vec3};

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
}

impl Default for View {
    fn default() -> Self {
        Self { width: 0, height: 0, yaw: -2.2, pitch: 0.35, zoom: 1., pan: [0., 0.], background: [0.1, 0.1, 0.1], shading: Shading::Textured }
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

enum Cmd {
    Show(u64, Arc<Model>),
    Pose(u64, Arc<skin::Deformed>),
    Lines(u64, Arc<Vec<[f32; 3]>>),
    Clear,
    View(View),
}

#[derive(Default)]
struct Shared {
    frame: Option<Frame>,
    error: Option<String>,
}

/// The handle the UI keeps. Dropping it stops the thread.
pub struct Viewer {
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
        std::thread::Builder::new().name("chomp-render".into()).spawn(move || run(rx, s)).expect("render thread");
        Self { tx, shared, next: 0 }
    }

    /// Hands the model to the GPU thread; returns its number, which frames
    /// showing it carry.
    pub fn show(&mut self, model: Arc<Model>) -> u64 {
        self.next += 1;
        let _ = self.tx.send(Cmd::Show(self.next, model));
        self.next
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
    let mut model: Option<(u64, Arc<Model>)> = None;
    let mut view: Option<View> = None;
    let mut pending_pose: Option<Arc<skin::Deformed>> = None;
    let mut drawn: Option<(u64, View)> = None;
    let mut lines: Arc<Vec<[f32; 3]>> = Default::default();
    let mut new_lines = false;
    while let Ok(first) = rx.recv() {
        for cmd in std::iter::once(first).chain(rx.try_iter()) {
            match cmd {
                Cmd::Show(id, m) => {
                    model = Some((id, m));
                    pending_pose = None;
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
                    if model.as_ref().is_some_and(|(shown, m)| *shown == id && pose.positions.len() == m.positions.len() && pose.normals.len() == m.positions.len()) {
                        pending_pose = Some(pose);
                        drawn = None;
                    }
                }
                Cmd::Clear => { model = None; pending_pose = None; },
                Cmd::View(v) => view = Some(v),
            }
        }
        let (Some((id, m)), Some(v)) = (model.as_ref(), view) else {
            if let Some(g) = gpu.as_mut() {
                g.mesh = None;
            }
            drawn = None;
            continue;
        };
        if v.width == 0 || v.height == 0 || drawn == Some((*id, v)) {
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
        if g.mesh.as_ref().is_none_or(|(mid, _)| mid != id) {
            g.upload(*id, m);
            new_lines = true;
        }
        if std::mem::take(&mut new_lines) {
            g.set_lines(&lines);
        }
        if let Some(pose) = pending_pose.take() {
            g.update_pose(m, &pose);
        }
        let t = std::time::Instant::now();
        let bgra = g.draw(m, &v);
        drawn = Some((*id, v));
        shared.lock().unwrap().frame = Some(Frame { width: v.width, height: v.height, bgra, model: *id, view: v, ms: t.elapsed().as_secs_f32() * 1000. });
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Vertex {
    pos: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Uniforms {
    mvp: [[f32; 4]; 4],
    /// Toward the light, world space; w unused.
    light: [f32; 4],
    /// Toward the camera, world space.
    eye: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PartColor {
    /// rgb, and w = 1 to multiply by the texture.
    color: [f32; 4],
}

const SHADER: &str = r#"
struct U { mvp: mat4x4<f32>, light: vec4<f32>, eye: vec4<f32> };
@group(0) @binding(0) var<uniform> u: U;
@group(1) @binding(0) var<uniform> tint: vec4<f32>;
@group(1) @binding(1) var tex: texture_2d<f32>;
@group(1) @binding(2) var smp: sampler;
struct VOut { @builtin(position) pos: vec4<f32>, @location(0) n: vec3<f32>, @location(1) uv: vec2<f32> };
@vertex fn vs(@location(0) p: vec3<f32>, @location(1) n: vec3<f32>, @location(2) uv: vec2<f32>) -> VOut {
    var o: VOut;
    o.pos = u.mvp * vec4<f32>(p, 1.0);
    o.n = n;
    o.uv = uv;
    return o;
}
@fragment fn fs(i: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    var n = normalize(i.n);
    // Geometry seen from behind (single-sided planes) is lit as its front.
    if (!front) { n = -n; }
    let key = max(dot(n, u.light.xyz), 0.0);
    let fill = max(dot(n, u.eye.xyz), 0.0);
    // Sky above, ground below.
    let hemi = mix(vec3<f32>(0.10, 0.09, 0.08), vec3<f32>(0.20, 0.22, 0.26), n.z * 0.5 + 0.5);
    var albedo = tint.rgb;
    if (tint.w > 0.5) {
        let t = textureSample(tex, smp, i.uv);
        // Cut-out transparency (leaves, fences, decals).
        if (t.a < 0.35) { discard; }
        albedo = t.rgb;
    }
    let c = albedo * (hemi + key * 0.75 + fill * 0.25);
    return vec4<f32>(c, 1.0);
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
    vbuf: wgpu::Buffer,
    ibuf: wgpu::Buffer,
    /// (start, count, its tint, its texture if it has one)
    parts: Vec<(u32, u32, wgpu::BindGroup, Option<wgpu::BindGroup>)>,
    plain: wgpu::BindGroup,
    /// Overlay lines: their points and how many.
    lines: Option<(wgpu::Buffer, u32)>,
    sphere: (Vec3, f32),
}

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    line_pipeline: wgpu::RenderPipeline,
    uniform: wgpu::Buffer,
    globals: wgpu::BindGroup,
    tint_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// 1×1 white, for parts drawn without a texture.
    white: wgpu::TextureView,
    target: Option<Target>,
    mesh: Option<(u64, Mesh)>,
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
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mesh"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Vertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2],
                })],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(COLOR.into())],
            }),
            primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState { count: SAMPLES, ..Default::default() },
            multiview_mask: None,
            cache: None,
        });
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
        Ok(Self { device, queue, pipeline, line_pipeline, uniform, globals, tint_layout, sampler, white, target: None, mesh: None })
    }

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

    fn upload(&mut self, id: u64, m: &Model) {
        const EMPTY: [Vertex; 1] = [Vertex { pos: [0.; 3], normal: [0.; 3], uv: [0.; 2] }];
        use wgpu::util::DeviceExt;
        self.mesh = None; // free the previous buffers first
        let verts: Vec<Vertex> = m
            .positions
            .iter()
            .enumerate()
            .map(|(i, p)| Vertex { pos: *p, normal: m.normals.get(i).copied().unwrap_or([0., 0., 1.]), uv: m.uvs.get(i).copied().unwrap_or_default() })
            .collect();
        let vbuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("vertices"),
            contents: bytemuck::cast_slice(if verts.is_empty() { &EMPTY[..] } else { &verts[..] }),
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        });
        let ibuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("indices"),
            contents: bytemuck::cast_slice(if m.indices.is_empty() { &[0u32; 3] } else { &m.indices[..] }),
            usage: wgpu::BufferUsages::INDEX,
        });
        // One GPU texture per distinct picture.
        let mut uploaded: Vec<(*const Image, wgpu::TextureView)> = Vec::new();
        let mut view_of = |img: &Arc<Image>| -> wgpu::TextureView {
            if let Some((_, v)) = uploaded.iter().find(|(p, _)| *p == Arc::as_ptr(img)) {
                return v.clone();
            }
            let v = upload_image(&self.device, &self.queue, img);
            uploaded.push((Arc::as_ptr(img), v.clone()));
            v
        };
        let parts = m
            .parts
            .iter()
            .map(|&(s, c, mat)| {
                let tex = m.textures.get(mat as usize).cloned().flatten().filter(|i| i.width > 0 && i.height > 0);
                let textured = tex.map(|img| self.tint([1., 1., 1.], Some(&view_of(&img))));
                (s, c, self.tint(material_color(mat), None), textured)
            })
            .collect();
        let plain = self.tint(CLAY, None);
        self.mesh = Some((id, Mesh { vbuf, ibuf, parts, plain, lines: None, sphere: m.sphere() }));
    }

    fn set_lines(&mut self, points: &[[f32; 3]]) {
        use wgpu::util::DeviceExt;
        let Some((_, mesh)) = self.mesh.as_mut() else { return };
        // As many as one buffer holds, in whole segments.
        let most = (self.device.limits().max_buffer_size / 12).min(u32::MAX as u64) as usize;
        let n = points.len().min(most) & !1;
        mesh.lines = (n > 0).then(|| {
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
        }).collect();
        self.queue.write_buffer(&mesh.vbuf, 0, bytemuck::cast_slice(&vertices));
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

    fn draw(&mut self, _m: &Model, v: &View) -> Vec<u8> {
        let (w, h) = (v.width, v.height);
        self.target(w, h);
        let (_, mesh) = self.mesh.as_ref().expect("uploaded");
        let (cam, light, eye_dir) = camera(mesh.sphere, v);
        let u = Uniforms { mvp: cam.to_cols_array_2d(), light: light.extend(0.).to_array(), eye: eye_dir.extend(0.).to_array() };
        self.queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&u));
        let t = self.target.as_ref().unwrap();
        let lin = |c: f32| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
        let bg = v.background.map(|c| lin(c) as f64);
        let mut enc = self.device.create_command_encoder(&Default::default());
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
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.globals, &[]);
            pass.set_vertex_buffer(0, mesh.vbuf.slice(..));
            pass.set_index_buffer(mesh.ibuf.slice(..), wgpu::IndexFormat::Uint32);
            for (start, count, tint, textured) in &mesh.parts {
                let look = match (v.shading, textured) {
                    (Shading::Textured, Some(t)) => t,
                    (Shading::Materials, _) => tint,
                    (Shading::Textured | Shading::Clay, _) => &mesh.plain,
                };
                pass.set_bind_group(1, look, &[]);
                pass.draw_indexed(*start..start + count, 0, 0..1);
            }
            if let Some((points, n)) = &mesh.lines {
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
        self.queue.submit([enc.finish()]);
        let slice = t.readback.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| ());
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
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
fn material_color(m: u16) -> [f32; 3] {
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
fn camera((center, radius): (Vec3, f32), v: &View) -> (Mat4, Vec3, Vec3) {
    let fov = 40f32.to_radians();
    let dist = radius / (fov / 2.).sin() * v.zoom.max(0.01);
    let dir = Vec3::new(v.pitch.cos() * v.yaw.cos(), v.pitch.cos() * v.yaw.sin(), v.pitch.sin());
    let right = Vec3::Z.cross(dir).try_normalize().unwrap_or(Vec3::X);
    let up = dir.cross(right);
    let target = center + (right * v.pan[0] + up * v.pan[1]) * radius;
    let eye = target + dir * dist;
    let near = (dist - radius * 1.5).max(radius * 0.002);
    let far = dist + radius * 1.5;
    let proj = glam::camera::rh::proj::directx::perspective(fov, v.width as f32 / v.height.max(1) as f32, near, far);
    let view = glam::camera::rh::view::look_at_mat4(eye, target, up);
    // Key light from above, over the camera's left shoulder.
    let light = (dir + up * 0.8 - right * 0.6 + Vec3::Z * 0.4).normalize();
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
