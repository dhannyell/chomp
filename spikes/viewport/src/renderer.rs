//! wgpu side of the spike: a grid of colored cubes drawn either into an
//! offscreen texture that is read back to the CPU (mode A) or straight into a
//! surface (mode B).

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Time spent in each step of a mode B frame: sum and worst since the last report.
pub const PHASES: [&str; 5] = ["setpos", "configure", "acquire", "submit", "present"];
#[derive(Default, Clone, Copy)]
pub struct Phase {
    pub sum: Duration,
    pub worst: Duration,
    pub count: u32,
}
#[derive(Default)]
pub struct Phases(pub [Phase; 5], pub [Duration; 5]);
impl Phases {
    pub fn add(&mut self, i: usize, d: Duration) {
        let p = &mut self.0[i];
        p.sum += d;
        p.worst = p.worst.max(d);
        p.count += 1;
        self.1[i] += d;
    }
}

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Vertex {
    pos: [f32; 3],
    col: [f32; 3],
}

const SHADER: &str = r#"
struct U { mvp: mat4x4<f32> };
@group(0) @binding(0) var<uniform> u: U;
struct VOut { @builtin(position) pos: vec4<f32>, @location(0) col: vec3<f32> };
@vertex fn vs(@location(0) p: vec3<f32>, @location(1) c: vec3<f32>, @location(2) o: vec3<f32>) -> VOut {
    var out: VOut;
    out.pos = u.mvp * vec4<f32>(p + o, 1.0);
    out.col = c;
    return out;
}
@fragment fn fs(i: VOut) -> @location(0) vec4<f32> { return vec4<f32>(i.col, 1.0); }
"#;

const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
pub const OFFSCREEN: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

fn cube() -> (Vec<Vertex>, Vec<u16>) {
    // 6 faces, 4 vertices each, one flat color per face.
    let faces: [([f32; 3], [f32; 3], [f32; 3], [f32; 3]); 6] = [
        ([1., 0., 0.], [0., 1., 0.], [0., 0., 1.], [0.90, 0.25, 0.25]),
        ([-1., 0., 0.], [0., 0., 1.], [0., 1., 0.], [0.25, 0.80, 0.80]),
        ([0., 1., 0.], [0., 0., 1.], [1., 0., 0.], [0.30, 0.85, 0.30]),
        ([0., -1., 0.], [1., 0., 0.], [0., 0., 1.], [0.85, 0.30, 0.85]),
        ([0., 0., 1.], [1., 0., 0.], [0., 1., 0.], [0.30, 0.40, 0.95]),
        ([0., 0., -1.], [0., 1., 0.], [1., 0., 0.], [0.95, 0.85, 0.25]),
    ];
    let mut v = Vec::new();
    let mut i = Vec::new();
    for (n, a, b, c) in faces {
        let n = Vec3::from(n);
        let a = Vec3::from(a);
        let b = Vec3::from(b);
        let base = v.len() as u16;
        for (sa, sb) in [(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)] {
            let p = n + a * sa + b * sb;
            v.push(Vertex { pos: p.to_array(), col: c });
        }
        i.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    (v, i)
}

struct Offscreen {
    w: u32,
    h: u32,
    padded: u32,
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    readback: wgpu::Buffer,
}

const FREE: u8 = 0;
const IN_FLIGHT: u8 = 1;
const READY: u8 = 2;

/// One readback buffer of the ring and where it stands.
struct Slot {
    buf: wgpu::Buffer,
    state: std::sync::Arc<std::sync::atomic::AtomicU8>,
    seq: u64,
    /// Size of the frame this slot holds (at most the ring's capacity).
    w: u32,
    h: u32,
}

/// Mode A, pipelined: one render target and SLOTS readback buffers. The GPU
/// runs the copies in queue order, so the target can be reused right away.
struct Ring {
    /// Capacity: the target and the buffers fit any frame up to this size,
    /// so resizing below it keeps the frames in flight.
    w: u32,
    h: u32,
    padded: u32,
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    slots: Vec<Slot>,
    seq: u64,
}

pub const SLOTS: usize = 3;

/// A frame that finished its trip back to the CPU.
pub struct Readback {
    pub w: u32,
    pub h: u32,
    pub bgra: Vec<u8>,
    /// Frames submitted after this one, at the time it was picked up.
    pub lag: u64,
}

pub struct Renderer {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    shader: wgpu::ShaderModule,
    layout: wgpu::PipelineLayout,
    uniform: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    vbuf: wgpu::Buffer,
    ibuf: wgpu::Buffer,
    index_count: u32,
    inst_buf: wgpu::Buffer,
    pub instances: u32,
    pub radius: f32,
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    depth: Option<(u32, u32, wgpu::TextureView)>,
    offscreen: Option<Offscreen>,
    ring: Option<Ring>,
}

impl Renderer {
    pub fn new(instances: u32) -> Self {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
        desc.backends = wgpu::Backends::DX12;
        let instance = wgpu::Instance::new(desc);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .expect("no adapter");
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .expect("no device");
        use wgpu::util::DeviceExt;
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("cube"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bgl)],
            ..Default::default()
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() }],
        });
        let (verts, idx) = cube();
        let vbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&verts),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let ibuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&idx),
            usage: wgpu::BufferUsages::INDEX,
        });
        // Cubes on a grid of side k, 3 units apart, centered on the origin.
        let instances = instances.max(1);
        let k = (instances as f32).cbrt().ceil() as u32;
        let half = (k as f32 - 1.0) * 1.5;
        let mut offsets: Vec<[f32; 3]> = Vec::with_capacity(instances as usize);
        'grid: for x in 0..k {
            for y in 0..k {
                for z in 0..k {
                    if offsets.len() as u32 == instances {
                        break 'grid;
                    }
                    offsets.push([x as f32 * 3.0 - half, y as f32 * 3.0 - half, z as f32 * 3.0 - half]);
                }
            }
        }
        let inst_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&offsets),
            usage: wgpu::BufferUsages::VERTEX,
        });
        Self {
            instance,
            adapter,
            device,
            queue,
            shader,
            layout,
            uniform,
            bind_group,
            vbuf,
            ibuf,
            index_count: idx.len() as u32,
            inst_buf,
            instances,
            radius: half * 1.8 + 2.0,
            pipelines: HashMap::new(),
            depth: None,
            offscreen: None,
            ring: None,
        }
    }

    pub fn triangles(&self) -> u64 {
        self.instances as u64 * self.index_count as u64 / 3
    }

    fn pipeline(&mut self, format: wgpu::TextureFormat) -> &wgpu::RenderPipeline {
        let (device, shader, layout) = (&self.device, &self.shader, &self.layout);
        self.pipelines.entry(format).or_insert_with(|| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("cube"),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[
                        Some(wgpu::VertexBufferLayout {
                            array_stride: std::mem::size_of::<Vertex>() as u64,
                            step_mode: wgpu::VertexStepMode::Vertex,
                            attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3],
                        }),
                        Some(wgpu::VertexBufferLayout {
                            array_stride: 12,
                            step_mode: wgpu::VertexStepMode::Instance,
                            attributes: &wgpu::vertex_attr_array![2 => Float32x3],
                        }),
                    ],
                },
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(format.into())],
                }),
                primitive: wgpu::PrimitiveState { cull_mode: Some(wgpu::Face::Back), ..Default::default() },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::Less),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        })
    }

    fn depth_view(&mut self, w: u32, h: u32) -> wgpu::TextureView {
        if !matches!(&self.depth, Some((dw, dh, _)) if *dw == w && *dh == h) {
            let t = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("depth"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            self.depth = Some((w, h, t.create_view(&Default::default())));
        }
        self.depth.as_ref().unwrap().2.clone()
    }

    pub fn mvp(&self, yaw: f32, pitch: f32, zoom: f32, w: u32, h: u32) -> Mat4 {
        let d = self.radius * zoom;
        let eye = Vec3::new(d * pitch.cos() * yaw.sin(), d * pitch.sin(), d * pitch.cos() * yaw.cos());
        let proj = glam::camera::rh::proj::directx::perspective(45f32.to_radians(), w as f32 / h.max(1) as f32, 0.1, d * 4.0);
        proj * glam::camera::rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y)
    }

    fn encode(&mut self, view: &wgpu::TextureView, format: wgpu::TextureFormat, w: u32, h: u32, mvp: Mat4) -> wgpu::CommandEncoder {
        self.encode_rect(view, format, (w, h), (w, h), mvp)
    }

    /// Draw into the top-left `vw`x`vh` of a `tw`x`th` target.
    fn encode_rect(&mut self, view: &wgpu::TextureView, format: wgpu::TextureFormat, (tw, th): (u32, u32), (vw, vh): (u32, u32), mvp: Mat4) -> wgpu::CommandEncoder {
        let (w, h) = (tw, th);
        self.queue.write_buffer(&self.uniform, 0, bytemuck::cast_slice(&mvp.to_cols_array()));
        let depth = self.depth_view(w, h);
        self.pipeline(format);
        let pipeline = &self.pipelines[&format];
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.08, g: 0.09, b: 0.11, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_viewport(0.0, 0.0, vw as f32, vh as f32, 0.0, 1.0);
            pass.set_scissor_rect(0, 0, vw, vh);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.set_vertex_buffer(0, self.vbuf.slice(..));
            pass.set_vertex_buffer(1, self.inst_buf.slice(..));
            pass.set_index_buffer(self.ibuf.slice(..), wgpu::IndexFormat::Uint16);
            pass.draw_indexed(0..self.index_count, 0, 0..self.instances);
        }
        enc
    }

    /// Mode A: draw offscreen and read the pixels back, tightly packed BGRA.
    pub fn render_offscreen(&mut self, w: u32, h: u32, mvp: Mat4) -> Vec<u8> {
        if !matches!(&self.offscreen, Some(o) if o.w == w && o.h == h) {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("offscreen"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: OFFSCREEN,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let padded = (w * 4).div_ceil(256) * 256;
            let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("readback"),
                size: padded as u64 * h as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let view = texture.create_view(&Default::default());
            self.offscreen = Some(Offscreen { w, h, padded, view, texture, readback });
        }
        let view = self.offscreen.as_ref().unwrap().view.clone();
        let mut enc = self.encode(&view, OFFSCREEN, w, h, mvp);
        let o = self.offscreen.as_ref().unwrap();
        enc.copy_texture_to_buffer(
            o.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &o.readback,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(o.padded), rows_per_image: Some(h) },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit([enc.finish()]);
        let slice = o.readback.slice(..);
        slice.map_async(wgpu::MapMode::Read, |r| r.expect("map"));
        self.device.poll(wgpu::PollType::wait_indefinitely()).expect("poll");
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        {
            let data = slice.get_mapped_range().expect("mapped");
            for row in data.chunks(o.padded as usize) {
                out.extend_from_slice(&row[..(w * 4) as usize]);
            }
        }
        o.readback.unmap();
        out
    }

    /// Mode A, pipelined: never waits for the GPU. Picks up the newest frame
    /// whose copy has finished (if any), then submits this frame into a free
    /// slot (or skips drawing when all are in flight).
    pub fn render_offscreen_async(&mut self, w: u32, h: u32, mvp: Mat4) -> (Option<Readback>, bool) {
        use std::sync::atomic::Ordering::{Acquire, Release};
        let _ = self.device.poll(wgpu::PollType::Poll);
        if !matches!(&self.ring, Some(r) if w <= r.w && h <= r.h) {
            let grow = |n: u32, old: u32| n.max(old).div_ceil(256) * 256;
            let (w, h) = self.ring.as_ref().map_or((grow(w, 0), grow(h, 0)), |r| (grow(w, r.w), grow(h, r.h)));
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("ring target"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: OFFSCREEN,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let padded = (w * 4).div_ceil(256) * 256;
            let slots = (0..SLOTS)
                .map(|_| Slot {
                    buf: self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("ring readback"),
                        size: padded as u64 * h as u64,
                        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    }),
                    state: Default::default(),
                    seq: 0,
                    w: 0,
                    h: 0,
                })
                .collect();
            let view = texture.create_view(&Default::default());
            let seq = self.ring.as_ref().map_or(0, |r| r.seq);
            self.ring = Some(Ring { w, h, padded, view, texture, slots, seq });
        }
        let ring = self.ring.as_mut().unwrap();
        // Newest finished frame; older finished ones are dropped unseen.
        let newest = (0..ring.slots.len())
            .filter(|&i| ring.slots[i].state.load(Acquire) == READY)
            .max_by_key(|&i| ring.slots[i].seq);
        let mut out = None;
        if let Some(i) = newest {
            let s = &ring.slots[i];
            let (fw, fh) = (s.w, s.h);
            let mut bgra = Vec::with_capacity((fw * fh * 4) as usize);
            {
                let data = s.buf.slice(..).get_mapped_range().expect("mapped");
                for row in data.chunks(ring.padded as usize).take(fh as usize) {
                    bgra.extend_from_slice(&row[..(fw * 4) as usize]);
                }
            }
            out = Some(Readback { w: fw, h: fh, bgra, lag: ring.seq - s.seq });
        }
        for s in &ring.slots {
            if s.state.load(Acquire) == READY {
                s.buf.unmap();
                s.state.store(FREE, Release);
            }
        }
        let Some(i) = ring.slots.iter().position(|s| s.state.load(Acquire) == FREE) else {
            return (out, false);
        };
        ring.seq += 1;
        ring.slots[i].seq = ring.seq;
        ring.slots[i].w = w;
        ring.slots[i].h = h;
        ring.slots[i].state.store(IN_FLIGHT, Release);
        let (view, texture, buf, state, padded, cap) = (
            ring.view.clone(),
            ring.texture.clone(),
            ring.slots[i].buf.clone(),
            ring.slots[i].state.clone(),
            ring.padded,
            (ring.w, ring.h),
        );
        let mut enc = self.encode_rect(&view, OFFSCREEN, cap, (w, h), mvp);
        enc.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(h) },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit([enc.finish()]);
        buf.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            state.store(if r.is_ok() { READY } else { FREE }, Release);
        });
        (out, true)
    }

    /// Mode B: draw into a surface's current texture and present.
    /// The surface may differ from the viewport's size while resizing is
    /// debounced: draw at the surface's own size (the compositor stretches).
    pub fn render_surface(&mut self, surface: &wgpu::Surface<'static>, format: wgpu::TextureFormat, cam: (f32, f32, f32), ph: &mut Phases) -> bool {
        let t = Instant::now();
        let frame = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            _ => return false,
        };
        ph.add(2, t.elapsed());
        let t = Instant::now();
        let (w, h) = (frame.texture.width(), frame.texture.height());
        let mvp = self.mvp(cam.0, cam.1, cam.2, w, h);
        let view = frame.texture.create_view(&Default::default());
        let enc = self.encode(&view, format, w, h, mvp);
        self.queue.submit([enc.finish()]);
        ph.add(3, t.elapsed());
        let t = Instant::now();
        self.queue.present(frame);
        ph.add(4, t.elapsed());
        true
    }
}
