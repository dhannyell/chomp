//! Chomp's 3D preview: a mesh drawn offscreen with wgpu and read back as a
//! BGRA picture, for a UI that shows pictures (GPUI has no surface to hand
//! out on Windows; see `spikes/viewport/RESULTS.md`).
//!
//! All GPU work happens on one thread of its own, which keeps the device and
//! the shown mesh's buffers. The UI sends the mesh once and then views
//! (size and camera); the thread draws only when something changed, keeps
//! the latest request when several arrive meanwhile, and leaves the newest
//! picture for the UI to take. The UI thread never waits on the GPU.

pub mod atmosphere;
pub mod skin;

pub use wgpu;

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, Weak};

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3, Vec4};
use rayon::prelude::*;

/// Strand hair the GPU grows from its guides, as the game does: each
/// strand follows the guides it blends once, when uploaded, and every frame
/// each of its segments widens into a ribbon. No triangle
/// is stored, and fewer strands, wider, are drawn the farther it is.
/// Ribbons lie across their strand on the surface it grows from.
pub struct Hair {
    /// Every groom's guides' points, guide after guide. w: how far
    /// it is kept from straying there, 1 wholly.
    pub guides: Vec<[f32; 4]>,
    pub grooms: Vec<HairGroom>,
    /// In an order where any first share of them is spread over the whole
    /// groom, which is what is drawn from afar.
    pub strands: Vec<HairStrand>,
    /// The 64 places strays pick their directions from, two in each.
    pub places: [[f32; 4]; 32],
    /// The material the strands are shaded with.
    pub material: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct HairGroom {
    /// Where its first guide's points start in [`Hair::guides`], and how
    /// many points each guide has.
    pub first: u32,
    pub per_guide: u32,
    /// Bit 0: a strand's gradient spreads over its own length, else over
    /// `longest`. Bit 1: steps under a millimetre are kept (guides drawn
    /// as they are stored).
    pub flags: u32,
    pub longest: f32,
    /// The middle its strands grow away from, and their width at the root.
    pub centre: [f32; 3],
    pub width: f32,
    /// How far strands are lifted off the skin, away from `centre`.
    pub lift: f32,
    /// How much of a clump's width is left past its roots, across the hair
    /// and along it.
    pub pressed: [f32; 2],
    pub _pad: u32,
    /// The clump profile's 16 bytes.
    pub profile: [u32; 4],
    /// Four gradients of 16 sRGB colours each, as 0xBBGGRR.
    pub gradient: [u32; 64],
    /// The root width and roughness of the strands taking each gradient,
    /// from their fibre: 0 where it is not known (`width` then, and the
    /// material's own roughness).
    pub thickness: [f32; 4],
    pub roughness: [f32; 4],
    /// How thick each fibre is along its strand, root to tip, in 16 even
    /// steps of 63 for its width above (at most 126: never a NaN's bits).
    pub taper: [[u32; 4]; 4],
    /// How its loose strands, then its clumped ones, stray from the guides:
    /// drift per length run, where the rest sets in, how far it wanders and
    /// how often, how wide it winds and its turns per metre, 0, 0.
    pub stray: [[f32; 8]; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct HairStrand {
    pub groom: u32,
    /// The three guides it blends, by number within its groom.
    pub corners: [u32; 3],
    pub weights: [f32; 3],
    /// The most it may run.
    pub length: f32,
    /// A clumped strand's place on its clump's disc, and the clump's radius
    /// (0: not clumped).
    pub clump: [f32; 3],
    /// Bits 0-1: which of the groom's four gradients it takes. Bit 2: the
    /// gradient is multiplied by the sRGB colour in bits 8-31 (red low),
    /// as fur takes the colour of the skin under its root.
    pub shade: u32,
    /// Which way it drifts and what seeds the rest of its straying.
    pub drift: [f32; 2],
    pub seed: u32,
    pub _pad: u32,
}

impl HairStrand {
    /// `shade` with gradient `gradient`, multiplied by `tint` when given.
    pub fn shade_of(gradient: u8, tint: Option<[u8; 3]>) -> u32 {
        let base = u32::from(gradient & 3);
        tint.map_or(base, |[r, g, b]| base | 4 | u32::from(r) << 8 | u32::from(g) << 16 | u32::from(b) << 24)
    }
}

/// Hair in a world scene: drawn with `material`, once per instance in
/// `instances`.
pub struct WorldHair {
    pub hair: Arc<Hair>,
    pub material: u16,
    pub instances: std::ops::Range<u32>,
}

/// The most points a strand of [`Hair`] keeps.
pub const HAIR_POINTS: usize = 128;
/// Within this many metres every strand is drawn; beyond, a share falling
/// with the square of the distance (as the area a head covers does).
const HAIR_FULL_DETAIL: f32 = 3.;
/// The fewest strands drawn of a head, however far.
const HAIR_FEWEST: u32 = 1500;

fn storage_entry(binding: u32, visibility: wgpu::ShaderStages, read_only: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding, visibility,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only }, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

fn hair_grow_pipeline(device: &wgpu::Device) -> (wgpu::ComputePipeline, wgpu::BindGroupLayout) {
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("hair grow"),
        entries: &[
            storage_entry(0, wgpu::ShaderStages::COMPUTE, true),
            storage_entry(1, wgpu::ShaderStages::COMPUTE, true),
            storage_entry(2, wgpu::ShaderStages::COMPUTE, true),
            storage_entry(3, wgpu::ShaderStages::COMPUTE, false),
            storage_entry(4, wgpu::ShaderStages::COMPUTE, false),
            wgpu::BindGroupLayoutEntry {
                binding: 5, visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                count: None,
            },
        ],
    });
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("hair grow"),
        source: wgpu::ShaderSource::Wgsl(HAIR_GROW.into()),
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("hair grow"), bind_group_layouts: &[Some(&layout)], ..Default::default()
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("hair grow"), layout: Some(&pipeline_layout), module: &module,
        entry_point: Some("grow"), compilation_options: Default::default(), cache: None,
    });
    (pipeline, layout)
}

/// The two triangles of every segment `strands` have, strand after strand,
/// over two vertices per point (`points` a strand), and where each strand's
/// end. Most strands stop well short of the most points one has: walked as
/// [`HAIR_GROW`] does, to not draw what is past their tips.
fn ribbon_indices(hair: &Hair, strands: usize, points: usize) -> (Vec<u32>, Vec<u32>) {
    let segments: Vec<u32> = hair.strands[..strands].par_iter().map(|s| {
        let g = &hair.grooms[s.groom as usize];
        let at = |p: usize| (0..3).fold(Vec3::ZERO, |sum, k| {
            let [x, y, z, _] = hair.guides[(g.first + s.corners[k] * g.per_guide) as usize + p];
            sum + s.weights[k] * Vec3::new(x, y, z)
        });
        let (mut used, mut n, mut prev) = (0f32, 0, at(0));
        for p in 1..(g.per_guide as usize).min(points) {
            let here = at(p);
            let go = here.distance(prev).max(f32::EPSILON).min((s.length - used).max(0.));
            if go > if g.flags & 2 != 0 { 0. } else { 1. / 1024. } {
                used += go;
                n += 1;
            }
            prev = here;
        }
        n
    }).collect();
    let mut indices = Vec::with_capacity(segments.iter().sum::<u32>() as usize * 6);
    let ends = segments.iter().enumerate().map(|(k, &n)| {
        let first = (k * points * 2) as u32;
        indices.extend((0..n).flat_map(|p| [0, 1, 2, 2, 1, 3].map(|c| first + 2 * p + c)));
        indices.len() as u32
    }).collect();
    (indices, ends)
}

struct Grown {
    /// [`ribbon_indices`].
    indices: wgpu::Buffer,
    ends: Vec<u32>,
    points: wgpu::Buffer,
    widths: wgpu::Buffer,
    draw: wgpu::Buffer,
    strands: u32,
    points_per: usize,
}

/// Grows `hair`'s strands into new buffers (readable back when `readable`).
fn grow_hair_on(device: &wgpu::Device, queue: &wgpu::Queue, pipeline: &wgpu::ComputePipeline, layout: &wgpu::BindGroupLayout, hair: &Hair, readable: bool) -> Option<Grown> {
    use wgpu::util::DeviceExt;
    if hair.strands.is_empty() || hair.grooms.is_empty() {
        return None;
    }
    let points = hair.grooms.iter().map(|g| g.per_guide as usize).max().unwrap_or(0).clamp(2, HAIR_POINTS);
    // As many strands as one buffer of their points holds.
    let room = device.limits().max_storage_buffer_binding_size as usize / (points * 16);
    let strands = hair.strands.len().min(room) as u32;
    let storage = |label, bytes: &[u8]| device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(label), contents: bytes, usage: wgpu::BufferUsages::STORAGE,
    });
    let grooms = storage("hair grooms", bytemuck::cast_slice(&hair.grooms));
    let strand_buf = storage("hair strands", bytemuck::cast_slice(&hair.strands[..strands as usize]));
    // The places strays pick from go last.
    let guides = [&hair.guides[..], &hair.places].concat();
    let guides = storage("hair guides", bytemuck::cast_slice(&guides));
    let extra = if readable { wgpu::BufferUsages::COPY_SRC } else { wgpu::BufferUsages::empty() };
    let grown = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("hair points"), size: (strands as usize * points * 16) as u64,
        usage: wgpu::BufferUsages::STORAGE | extra, mapped_at_creation: false,
    });
    let widths = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("hair widths"), size: strands as u64 * 48,
        usage: wgpu::BufferUsages::STORAGE, mapped_at_creation: false,
    });
    let draw = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("hair draw"),
        contents: bytemuck::bytes_of(&HairDraw { points: points as u32, strands, widen: 1., _pad: 0 }),
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
    });
    fn entry(binding: u32, buffer: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
        wgpu::BindGroupEntry { binding, resource: buffer.as_entire_binding() }
    }
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("hair grow"), layout,
        entries: &[entry(0, &grooms), entry(1, &strand_buf), entry(2, &guides), entry(3, &grown), entry(4, &widths), entry(5, &draw)],
    });
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_compute_pass(&Default::default());
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(strands.div_ceil(64), 1, 1);
    }
    queue.submit([enc.finish()]);
    let (indices, ends) = ribbon_indices(hair, strands as usize, points);
    let indices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("hair ribbons"), contents: bytemuck::cast_slice(if indices.is_empty() { &[0; 3][..] } else { &indices }), usage: wgpu::BufferUsages::INDEX,
    });
    Some(Grown { indices, ends, points: grown, widths, draw, strands, points_per: points })
}

/// `hair`'s strands as the GPU grows them: per strand, its points (past the
/// tip repeating it) with the packed colour and place along it in w. For
/// checking against the CPU.
pub fn grow_hair(hair: &Hair) -> Result<(usize, Vec<[f32; 4]>), String> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).map_err(|e| e.to_string())?;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { required_limits: adapter.limits(), ..Default::default() })).map_err(|e| e.to_string())?;
    let (pipeline, layout) = hair_grow_pipeline(&device);
    let grown = grow_hair_on(&device, &queue, &pipeline, &layout, hair, true).ok_or("no strands")?;
    let size = grown.points.size();
    let read = device.create_buffer(&wgpu::BufferDescriptor { label: None, size, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_buffer(&grown.points, 0, &read, 0, size);
    queue.submit([enc.finish()]);
    read.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| e.to_string())?;
    let view = read.slice(..).get_mapped_range().map_err(|e| format!("{e:?}"))?;
    let out = bytemuck::cast_slice(&view).to_vec();
    Ok((grown.points_per, out))
}

/// Each strand follows the guides it blends, as `groom::follow` does on the
/// CPU: step by step no further than its length left (steps under a
/// millimetre dropped), off its clump's middle by what the profile leaves,
/// repeats dropped. Each point keeps its gradient colour and how far along
/// the strand it is; points past the tip repeat it.
const HAIR_GROW: &str = r#"
struct Groom { first: u32, per_guide: u32, flags: u32, longest: f32, centre: vec3<f32>, width: f32, lift: f32, px: f32, py: f32, q: u32, profile: vec4<u32>, gradient: array<vec4<u32>, 16>, thickness: vec4<f32>, roughness: vec4<f32>, taper: array<vec4<u32>, 4>, stray: array<vec4<f32>, 4> };
struct Strand { groom: u32, c0: u32, c1: u32, c2: u32, w0: f32, w1: f32, w2: f32, length: f32, cx: f32, cy: f32, cr: f32, shade: u32, dx: f32, dy: f32, seed: u32, pad: u32 };
struct Draw { points: u32, strands: u32, widen: f32, pad: u32 };
@group(0) @binding(0) var<storage, read> grooms: array<Groom>;
@group(0) @binding(1) var<storage, read> strands: array<Strand>;
@group(0) @binding(2) var<storage, read> guides: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read_write> grown: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read_write> widths: array<vec4<f32>>;
@group(0) @binding(5) var<uniform> draw: Draw;

fn guide_at(g: Groom, s: Strand, p: u32) -> vec3<f32> {
    let n = g.per_guide;
    return s.w0 * guides[g.first + s.c0 * n + p].xyz
        + s.w1 * guides[g.first + s.c1 * n + p].xyz
        + s.w2 * guides[g.first + s.c2 * n + p].xyz;
}
fn unit(v: vec3<f32>) -> vec3<f32> {
    let l = length(v);
    return select(vec3<f32>(0.0, 0.0, 1.0), v / l, l > 1e-9);
}
fn profile_byte(g: Groom, i: u32) -> f32 {
    return f32((g.profile[i / 4u] >> (8u * (i % 4u))) & 255u);
}
fn profile_at(g: Groom, t: f32) -> f32 {
    let f = 15.0 * clamp(t, 0.0, 1.0);
    let i = min(u32(f), 15u);
    let j = min(i + 1u, 15u);
    return profile_byte(g, i) + (f - f32(i)) * (profile_byte(g, j) - profile_byte(g, i));
}
fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(c / 12.92, pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c > vec3<f32>(0.04045));
}
fn to_srgb(c: vec3<f32>) -> vec3<f32> {
    return select(c * 12.92, 1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - 0.055, c > vec3<f32>(0.0031308));
}
fn stop(g: Groom, k: u32) -> vec3<f32> {
    let e = g.gradient[k / 4u][k % 4u];
    return to_linear(vec3<f32>(f32(e & 255u), f32((e >> 8u) & 255u), f32((e >> 16u) & 255u)) / 255.0);
}
fn colour(g: Groom, shade: u32, t: f32) -> vec3<f32> {
    let f = clamp(t, 0.0, 1.0) * 15.0;
    let i = min(u32(f), 14u);
    let row = (shade & 3u) * 16u;
    var c = mix(stop(g, row + i), stop(g, row + i + 1u), f - f32(i));
    if ((shade & 4u) != 0u) {
        c *= to_linear(vec3<f32>(f32((shade >> 8u) & 255u), f32((shade >> 16u) & 255u), f32(shade >> 24u)) / 255.0);
    }
    return to_srgb(c);
}

// The game's generator: a state's next output, 24 bits.
fn roll(seed: u32) -> u32 {
    let s = seed * 747796405u + 2891336453u;
    let w = ((s >> ((s >> 28u) + 4u)) ^ s) * 277803737u;
    return ((w >> 22u) ^ w) & 16777215u;
}
fn place(seed: u32) -> vec2<f32> {
    let k = roll(seed) & 63u;
    let two = guides[arrayLength(&guides) - 32u + k / 2u];
    return select(two.xy, two.zw, (k & 1u) != 0u);
}
// `Stray::aside` on the CPU.
fn aside(a: vec4<f32>, b: vec4<f32>, seed: u32, run: f32) -> vec2<f32> {
    var out = vec2<f32>(0.0);
    if (a.z != 0.0 && a.w != 0.0) {
        let at = 4.0 * run * a.w;
        out = mix(place(seed + u32(at)), place(seed + u32(at) + 1u), fract(at)) * a.z;
    }
    if (b.x != 0.0 && b.y != 0.0) {
        let turn = fract(f32(roll(seed)) / 16777216.0 + b.y * run) * 6.2831853;
        out += vec2<f32>(sin(turn), cos(turn)) * b.x;
    }
    return out * select(1.0, clamp(2.0 * run / a.y - 1.0, 0.0, 1.0), a.y != 0.0);
}

@compute @workgroup_size(64)
fn grow(@builtin(global_invocation_id) id: vec3<u32>) {
    let k = id.x;
    if (k >= draw.strands) { return; }
    let s = strands[k];
    let g = grooms[s.groom];
    let n = min(g.per_guide, 128u);
    var pts: array<vec3<f32>, 128>;
    var along: array<f32, 128>;
    var prev = guide_at(g, s, 0u);
    pts[0] = prev;
    along[0] = 0.0;
    var used = 0.0;
    let keep_small = (g.flags & 2u) != 0u;
    let kind = select(0u, 2u, s.cr > 0.0);
    let stray = g.stray[kind];
    let wind = g.stray[kind + 1u];
    var across = vec3<f32>(0.0);
    var side_a = vec3<f32>(0.0);
    var side_b = vec3<f32>(0.0);
    var free: array<f32, 128>;
    for (var p = 1u; p < n; p++) {
        let here = guide_at(g, s, p);
        free[p] = 1.0 - s.w0 * guides[g.first + s.c0 * n + p].w - s.w1 * guides[g.first + s.c1 * n + p].w - s.w2 * guides[g.first + s.c2 * n + p].w;
        let step = here - prev;
        let span = max(length(step), 1.1920929e-7);
        var go = min(span, max(s.length - used, 0.0));
        if (!keep_small && go <= 1.0 / 1024.0) { go = 0.0; }
        used += go;
        var dir = step / span;
        if (p == 1u) {
            across = unit(cross(dir, select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), abs(dir.y) < 0.9)));
            side_a = cross(dir, across);
            side_b = across;
        }
        let binormal = unit(cross(dir, across));
        across = cross(binormal, dir);
        if (stray.x != 0.0 && go > 0.0) {
            dir = unit(dir * span + (s.dx * binormal + s.dy * across) * stray.x * go * free[p]);
        }
        pts[p] = pts[p - 1u] + dir * go;
        along[p] = used;
        prev = here;
    }
    if (s.cr > 0.0) {
        // `skin_axes` on the CPU.
        let way = unit(guide_at(g, s, 1u) - guide_at(g, s, 0u));
        let r0 = guides[g.first + s.c0 * n].xyz;
        let edge = guides[g.first + s.c1 * n].xyz - r0;
        let flat_up = cross(edge, guides[g.first + s.c2 * n].xyz - r0);
        let area = length(flat_up);
        let known = area >= 1e-12;
        let up = select(way, flat_up / area * select(1.0, -1.0, dot(flat_up, way) < 0.0), known);
        let lean = cross(way, up);
        let other = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), abs(way.y) < 0.9);
        let u = unit(select(select(cross(way, other), edge, known), lean, length(lean) > 0.0447));
        let v = cross(up, u);
        for (var p = 0u; p < n; p++) {
            let t = select(0.0, along[p] / s.length, s.length > 0.0);
            let off = select(s.cx * g.px * u + s.cy * g.py * v, s.cx * u + s.cy * v, p == 0u);
            pts[p] += off * s.cr * (1.0 - profile_at(g, t) / 255.0);
        }
    }
    if (stray.z != 0.0 || wind.x != 0.0) {
        for (var p = 1u; p < n; p++) {
            if (along[p] > 0.0) {
                let off = aside(stray, wind, s.seed, along[p]) * free[p];
                pts[p] += off.x * side_a + off.y * side_b;
            }
        }
    }
    // Repeats dropped, as the CPU's `dedup`.
    var m = 0u;
    for (var p = 1u; p < n; p++) {
        if (any(pts[p] != pts[m])) {
            m += 1u;
            pts[m] = pts[p];
        }
    }
    // How far along its gradient each point is.
    var far = 0.0;
    along[0] = 0.0;
    for (var p = 1u; p <= m; p++) {
        far += distance(pts[p - 1u], pts[p]);
        along[p] = far;
    }
    let span = select(g.longest, far, (g.flags & 1u) != 0u || g.longest <= 0.0);
    let base = k * draw.points;
    for (var p = 0u; p < draw.points; p++) {
        let q = min(p, m);
        var here = pts[q];
        here += g.lift * unit(here - g.centre);
        let t = select(0.0, min(along[q] / span, 1.0), span > 0.0);
        let packed = pack4x8unorm(vec4<f32>(colour(g, s.shade, t), t));
        grown[base + p] = vec4<f32>(here, bitcast<f32>(packed));
    }
    let fibre = s.shade & 3u;
    let width = select(g.width, g.thickness[fibre], g.thickness[fibre] > 0.0);
    widths[3u * k] = vec4<f32>(g.centre, select(0.0, width, m > 0u));
    // The skin it grows from: the triangle of its guides' roots.
    let root = guides[g.first + s.c0 * g.per_guide].xyz;
    let flat_normal = cross(guides[g.first + s.c1 * g.per_guide].xyz - root, guides[g.first + s.c2 * g.per_guide].xyz - root);
    let size = length(flat_normal);
    let facing = select(1.0, -1.0, dot(flat_normal, root - g.centre) < 0.0);
    widths[3u * k + 2u] = bitcast<vec4<f32>>(g.taper[fibre]);
    widths[3u * k + 1u] = vec4<f32>(g.roughness[fibre], select(vec3<f32>(0.0), flat_normal / size * facing, size > 1e-12));
}
"#;

/// What to draw: triangles over positions, with a normal and a texture
/// coordinate per position.
pub struct Model {
    /// Strand hair, drawn on the GPU.
    pub hair: Option<Arc<Hair>>,
    /// Optional per-vertex sRGB palette colour; missing entries use white.
    pub tints: Vec<[u8; 4]>,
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
    pub normal_maps: Vec<Option<Arc<Image>>>,
    /// Each material's `speculartex` (R metalness, G roughness), by material number.
    pub pbr_maps: Vec<Option<Arc<Image>>>,
    /// Each material's detail settings, by material number.
    pub details: Vec<Option<MaterialDetail>>,
}

/// How a material layers the shared detail atlas (see [`set_detail_atlas`])
/// over its surface, with its mask (R intensity, G atlas level, A vertex
/// colour weight). Mirrors the standard shader family's parameters.
#[derive(Clone, Default)]
pub struct MaterialDetail {
    pub bumpiness: f32,
    pub normal_scale: f32,
    /// (24, 24) turns detail off.
    pub tiling: [f32; 2],
    /// Negative takes the value from the mask.
    pub intensity: f32,
    pub index: f32,
    /// Degrees.
    pub rotation: f32,
    pub albedo: f32,
    pub roughness: [f32; 2],
    pub vertex_mask: f32,
    pub vertex_contrast: f32,
    /// Linear.
    pub color: [f32; 3],
    /// Atlas level per mask level: three 2-bit planes.
    pub levels: [u32; 3],
    /// Linear RGBA; none reads as (0, 0, 0.5, 1).
    pub mask: Option<Arc<WorldTexture>>,
    pub dirt: Option<MaterialDirt>,
    /// Optional HDR emissive layer (`emissivetex` + tint + strength).
    pub emissive: Option<MaterialEmissive>,
    /// True for glass/headlight lenses drawn in the translucent pass in model preview.
    pub translucent: bool,
    /// Glass whose light is known: each vertex's tint is what passes it, its
    /// alpha what it does not scatter. It filters what is behind it.
    pub glass: bool,
    /// Drawn over the model's opaque surfaces, by its texture's alpha;
    /// over its glass where `glass` is set too.
    pub sign: bool,
    /// A 4-layer material's height blend.
    pub layers: Option<LayerBlend>,
    /// Ped subsurface scattering strength (e.g. `0.55` from ped skin shaders).
    pub subsurface: f32,
    /// Disables automotive studio clearcoat and softens specular for organic/cloth character materials.
    pub no_clearcoat: bool,
    /// Strand-hair shading (root-to-tip darkening along `uv.y` and soft matte specular).
    pub is_hair: bool,
    /// A ped garment coloured by region, as the game's `ped_standard_muv` does.
    pub garment: Option<GarmentRegions>,
    /// A vehicle part's surface, as its look gives it.
    pub surface: Option<SurfaceRange>,
    /// A liveried vehicle part's specular colour where it varies, sRGB,
    /// multiplied by its alpha: how far it takes the place of the surface's
    /// own reflectance. Goes with `surface`.
    pub specular_map: Option<Arc<WorldTexture>>,
}

/// A vehicle part's metalness and roughness at both ends of the range its
/// mask covers (the PBR map: R metalness, G roughness, B occlusion), as the
/// vehicle shaders read them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceRange {
    pub metalness: [f32; 2],
    pub roughness: [f32; 2],
    /// Linear RGB reflected head-on: it takes the place of the surface's own
    /// reflectance, and what it reflects the diffuse light loses.
    pub specular: Option<[f32; 3]>,
}

/// A ped garment drawn by region (the game's `ped_standard_muv`): its ID
/// map's R numbers each texel's region (`min(7, 63 · R)`).
#[derive(Clone)]
pub struct GarmentRegions {
    /// Linear RGBA.
    pub id_map: Arc<WorldTexture>,
    /// The textures the regions are drawn with, as stored, one array layer
    /// each.
    pub textures: Option<Arc<DetailAtlas>>,
    pub regions: [GarmentRegion; 8],
}

/// What a garment region is drawn with. A texture is a layer of
/// [`GarmentRegions::textures`] (none: negative) with its UV from the
/// garment's (`u' = uv[0] · (u, v, 1)`, `v'` likewise).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GarmentRegion {
    /// Linear RGB, and how much of it goes over the threads' bare tone.
    pub colour: [f32; 4],
    /// The cloth's threads: R roughness, G tone; their normal map lies alike.
    pub threads: (i32, [[f32; 3]; 2]),
    pub normal: i32,
    /// How strong the normal map is.
    pub relief: f32,
    /// What the threads' roughness is multiplied by.
    pub roughness: f32,
    /// How much of a metal it is, unless the threads' B says.
    pub metalness: Option<f32>,
    /// Yarns over the region's colour, where R shows them: the texture,
    /// whether it is turned over, and the yarns' linear colour with their
    /// amount.
    pub yarns: [(i32, [[f32; 3]; 2], bool, [f32; 4]); 4],
    /// Whether the first of the yarns' textures is a picture printed on the
    /// region instead, with its amount in the last of its colour.
    pub printed: bool,
    pub wear: GarmentWear,
}

/// How a garment's own detail texture (the material's PBR slot: R wash, G
/// seams, B mottle) marks a region.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GarmentWear {
    /// Strength, contrast and linear level of G.
    pub seams: [f32; 3],
    /// Strength and level of B.
    pub mottle: [f32; 2],
    /// How much R shows the washed out colours: the region's and its
    /// yarns', linear with their amounts.
    pub wash: f32,
    pub colour: [f32; 4],
    pub yarns: [[f32; 4]; 4],
}

impl Default for GarmentRegion {
    fn default() -> Self {
        Self {
            colour: [0.; 4],
            threads: (-1, [[0.; 3]; 2]),
            normal: -1,
            relief: 1.,
            roughness: 1.,
            metalness: Some(0.),
            yarns: [(-1, [[0.; 3]; 2], false, [0.; 4]); 4],
            printed: false,
            wear: GarmentWear::default(),
        }
    }
}

/// Self-illuminated surface layer (`standard_emissive_layer` and variants).
#[derive(Clone)]
pub struct MaterialEmissive {
    /// sRGB emissive texture.
    pub texture: Arc<WorldTexture>,
    /// Linear RGB tint.
    pub color: [f32; 3],
    /// Calibrated HDR radiance multiplier.
    pub strength: f32,
}

/// How a 4-layer material weighs its layers by height: the layers' masks
/// (G roughness, B height, A tint mask) as array layers 0 to 3, and per
/// layer the height offset, scale and blend sharpness.
#[derive(Clone)]
pub struct LayerBlend {
    pub masks: Arc<DetailAtlas>,
    pub height_offset: [f32; 4],
    pub height_scale: [f32; 4],
    pub sharpness: [f32; 4],
}

/// A dirt layer on the second UV set (the world's `lookup_uv` stream).
#[derive(Clone)]
pub struct MaterialDirt {
    /// sRGB colour, alpha the dirt mask.
    pub texture: Arc<WorldTexture>,
    pub level: f32,
    pub contrast: f32,
    pub threshold: bool,
    pub uv_scale: [f32; 2],
    pub uv_offset: [f32; 2],
    pub roughness: f32,
    pub metalness: f32,
    pub overlay: bool,
    pub blend: f32,
}

/// The game's shared detail atlas: linear RGBA8 layers with their mips,
/// `mips[level]` holding every layer of that level one after another.
pub struct DetailAtlas {
    pub width: u32,
    pub height: u32,
    pub layers: u32,
    pub mips: Vec<Vec<u8>>,
}

static DETAIL_ATLAS: Mutex<Option<Arc<DetailAtlas>>> = Mutex::new(None);

/// Sets the detail atlas every viewer samples; materials built afterwards
/// use it.
pub fn set_detail_atlas(atlas: Arc<DetailAtlas>) {
    *DETAIL_ATLAS.lock().unwrap() = Some(atlas);
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default, PartialEq)]
struct DetailU {
    a: [f32; 4],
    b: [f32; 4],
    c: [f32; 4],
    d: [f32; 4],
    levels: [u32; 4],
    /// Dirt: level, contrast, threshold, blend; UV scale and offset;
    /// roughness, metalness, overlay, 1 when present.
    e: [f32; 4],
    f: [f32; 4],
    g: [f32; 4],
    /// Layer blend: height offsets, scales, exponents; 1 when present.
    h: [f32; 4],
    i: [f32; 4],
    j: [f32; 4],
    k: [f32; 4],
    /// Emissive: linear RGB tint in XYZ, calibrated HDR strength in W (`> 0` enables).
    emissive: [f32; 4],
    /// A vehicle surface: metalness and roughness ranges; the specular
    /// colour with 1 in W when there is a surface, 2 when it has that colour,
    /// 3 when a map gives it.
    surface: [f32; 4],
    surface_specular: [f32; 4],
    /// Garment regions: x = 1 when present.
    garment: [f32; 4],
}

impl DetailU {
    fn of(m: &MaterialDetail) -> Self {
        let has_detail = m.bumpiness != 0.0 || m.normal_scale != 0.0 || (m.tiling != [0.0, 0.0] && m.albedo >= 0.0);
        Self {
            a: [m.normal_scale, m.tiling[0], m.tiling[1], m.intensity],
            b: [m.index, m.rotation, m.albedo, f32::from(u8::from(has_detail))],
            c: [m.roughness[0], m.roughness[1], m.vertex_mask, m.vertex_contrast],
            d: [m.color[0], m.color[1], m.color[2], m.bumpiness],
            levels: [m.levels[0], m.levels[1], m.levels[2], 0],
            e: m.dirt.as_ref().map_or([0.; 4], |d| [d.level, d.contrast, f32::from(u8::from(d.threshold)), d.blend]),
            f: m.dirt.as_ref().map_or([0.; 4], |d| [d.uv_scale[0], d.uv_scale[1], d.uv_offset[0], d.uv_offset[1]]),
            g: m.dirt.as_ref().map_or([0.; 4], |d| [d.roughness, d.metalness, f32::from(u8::from(d.overlay)), 1.0]),
            h: m.layers.as_ref().map_or([0.; 4], |l| l.height_offset),
            i: m.layers.as_ref().map_or([1.; 4], |l| l.height_scale),
            // The game's exponent: 20 at sharpness 0.2 and below, 1 at 0.77.
            j: m.layers.as_ref().map_or([1.; 4], |l| l.sharpness.map(|s| 20. - 19. * ((s - 0.2) * 1.7544).clamp(0., 1.))),
            k: [
                f32::from(u8::from(m.layers.is_some())),
                m.subsurface,
                f32::from(u8::from(m.no_clearcoat)),
                f32::from(u8::from(m.is_hair)),
            ],
            emissive: m.emissive.as_ref().map_or([0.; 4], |e| [e.color[0], e.color[1], e.color[2], e.strength]),
            surface: m.surface.map_or([0.; 4], |s| [s.metalness[0], s.metalness[1], s.roughness[0], s.roughness[1]]),
            surface_specular: m.surface.map_or([0.; 4], |s| match s.specular {
                _ if m.specular_map.is_some() => [0., 0., 0., 3.],
                Some([r, g, b]) => [r, g, b, 2.],
                None => [0., 0., 0., 1.],
            }),
            garment: [f32::from(u8::from(m.garment.is_some())), 0., 0., 0.],
        }
    }
}

/// How many vectors describe a garment region to the shader.
const REGION_VECTORS: usize = 24;

/// A garment's regions as `garment_cloth` reads them. Per region: the
/// threads' UV rows, with their layer and their normal map's in W; relief,
/// roughness, 1 for a print and metalness (< 0: the
/// threads' B); the colour; the yarns' colours; and the
/// yarns' UV rows, with the layer and 1 for a turned mask in W; then the
/// seams with the wash, the mottle, and the washed out colours.
fn garment_vectors(g: &GarmentRegions) -> [[f32; 4]; 8 * REGION_VECTORS] {
    let mut out = [[0.; 4]; 8 * REGION_VECTORS];
    let with = |row: [f32; 3], w: f32| [row[0], row[1], row[2], w];
    for (r, v) in g.regions.iter().zip(out.chunks_exact_mut(REGION_VECTORS)) {
        let (threads, uv) = r.threads;
        v[0] = with(uv[0], threads as f32);
        v[1] = with(uv[1], r.normal as f32);
        v[2] = [r.relief, r.roughness, f32::from(u8::from(r.printed)), r.metalness.unwrap_or(-1.)];
        v[3] = r.colour;
        for (k, &(layer, uv, turned, colour)) in r.yarns.iter().enumerate() {
            v[4 + k] = colour;
            v[8 + 2 * k] = with(uv[0], layer as f32);
            v[9 + 2 * k] = with(uv[1], f32::from(u8::from(turned)));
        }
        v[16] = with(r.wear.seams, r.wear.wash);
        v[17] = [r.wear.mottle[0], r.wear.mottle[1], 0., 0.];
        v[18] = r.wear.colour;
        v[19..23].copy_from_slice(&r.wear.yarns);
    }
    out
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct WorldTransform {
    pub translation: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    pub tint: [u8; 4],
}

impl WorldTransform {
    pub const IDENTITY: Self = Self {
        translation: [0.; 3], rotation: [0., 0., 0., 1.], scale: [1.; 3], tint: [255; 4],
    };
}

pub struct WorldInstances {
    pub transforms: Vec<WorldTransform>,
    pub tints: Vec<[u8; 4]>,
    /// One range into the transform buffer per part of the model.
    pub draws: Vec<WorldDraw>,
    pub bounds: (Vec3, f32),
    pub visibility_bounds: Option<(Vec3, Vec3)>,
    pub cast_shadows: bool,
    /// Discards fragments inside loaded world tiles described by [`View::horizon_tile_mask`].
    pub clip_loaded_tiles: bool,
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
    Cable,
    Overlay,
    GroundDecal,
    Translucent,
    /// Translucent glass/lenses in standalone Model Preview (Standard-Z `LessEqual`).
    ModelTranslucent,
    /// A model's glass in two draws: what it lets through, then what it adds.
    ModelGlassFilter,
    ModelGlassShine,
    /// A picture over a model's opaque surfaces.
    ModelSign,
    Coverage,
    /// Strand hair in standalone Model Preview: each strand covers a share
    /// of a pixel's samples, as the game's strand renderer weights strands
    /// thinner than a pixel by their coverage.
    ModelHair,
}

/// Geometry shared with the map's CPU hit testing.
pub struct WorldGeometry {
    pub positions: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Pod, Zeroable)]
pub struct TerrainVertex {
    pub lookup_uv: [f32; 2],
    pub weights: [u8; 4],
}

/// Block-compressed texture formats supported directly on the GPU.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BcFormat {
    Bc1,
    Bc3,
    Bc4,
    Bc5,
    Bc7,
}

/// Pixel payload for a world texture: either uncompressed RGBA8 or native GPU BCn mips.
pub enum WorldTextureData {
    Rgba(Vec<u8>),
    Bc {
        format: BcFormat,
        /// `(width, height, detiled_bytes)` from the top uploaded mip down to 1×1.
        mips: Vec<(u32, u32, Vec<u8>)>,
    },
}

/// Texture uploaded by the world viewer, optionally keyed for global cross-tile GPU caching.
pub struct WorldTexture {
    /// Non-zero stable cache key (e.g. texture archive hash/id) for cross-tile GPU reuse.
    pub key: u64,
    pub width: u32,
    pub height: u32,
    pub data: WorldTextureData,
}

impl WorldTexture {
    pub fn from_image(image: Image) -> Self {
        Self {
            key: 0,
            width: image.width,
            height: image.height,
            data: WorldTextureData::Rgba(image.rgba),
        }
    }

    pub fn byte_len(&self) -> usize {
        match &self.data {
            WorldTextureData::Rgba(rgba) => rgba.len(),
            WorldTextureData::Bc { mips, .. } => mips.iter().map(|(_, _, b)| b.len()).sum(),
        }
    }
}

/// World scene data sent once and dropped after the GPU upload.
pub struct WorldUpload {
    pub geometry: Arc<WorldGeometry>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub parts: Vec<(u32, u32, u16)>,
    pub textures: Vec<Option<Arc<WorldTexture>>>,
    pub normal_maps: Vec<Option<Arc<WorldTexture>>>,
    pub pbr_maps: Vec<Option<Arc<WorldTexture>>>,
    pub details: Vec<Option<MaterialDetail>>,
    pub instances: WorldInstances,
    /// Extra textures for layered materials: three color layers, then the lookup.
    pub terrain_layers: std::collections::HashMap<u16, [Arc<WorldTexture>; 4]>,
    /// Optional 4 normal maps for layered terrain materials (layers 0..3).
    pub terrain_normals: std::collections::HashMap<u16, [Option<Arc<WorldTexture>>; 4]>,
    pub terrain_vertices: Vec<TerrainVertex>,
    pub hair: Vec<WorldHair>,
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
    /// Triangle edges over a dark, hidden-line fill.
    Wireframe,
    /// The surface normal as RGB (X, Y, Z in world space).
    Normals,
    /// The raw vertex colour, without textures or lighting.
    VertexColor,
    /// Texture coordinates as red and green over a checker.
    Uv,
    /// As `Textured`, in sunlight: cast shadows, occlusion, light scattered
    /// in skin and the filmic curve. Only a lone model is lit so.
    Realistic,
}

impl Shading {
    /// The mode the mesh shader draws instead of lighting: 0 for none.
    fn debug_code(self) -> f32 {
        match self {
            Shading::Textured | Shading::Materials | Shading::Clay | Shading::Realistic => 0.,
            Shading::Normals => 1.,
            Shading::VertexColor => 2.,
            Shading::Uv => 3.,
            Shading::Wireframe => 4.,
        }
    }

    /// Whether it draws the materials' textures.
    fn textured(self) -> bool {
        matches!(self, Shading::Textured | Shading::Realistic)
    }
}

/// Each triangle edge once, as pairs of points, for drawing a wireframe.
pub fn wire_edges(positions: &[[f32; 3]], indices: &[u32]) -> Vec<[f32; 3]> {
    let mut seen = std::collections::HashSet::with_capacity(indices.len());
    let mut out = Vec::with_capacity(indices.len() * 2);
    for tri in indices.chunks_exact(3) {
        for k in 0..3 {
            let (a, b) = (tri[k], tri[(k + 1) % 3]);
            let (Some(pa), Some(pb)) = (positions.get(a as usize), positions.get(b as usize)) else { continue };
            if a != b && seen.insert((a.min(b), a.max(b))) {
                out.push(*pa);
                out.push(*pb);
            }
        }
    }
    out
}

/// A grid on the floor under these points (Z up), as line segments of
/// `[x, y, z, alpha]`: lines 1, 2 or 5 times a power of ten apart, about
/// ten cells to the edge, fading out towards it.
pub fn floor_grid(positions: &[[f32; 3]]) -> Vec<[f32; 4]> {
    if positions.is_empty() {
        return Vec::new();
    }
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for p in positions {
        let p = Vec3::from(*p);
        lo = lo.min(p);
        hi = hi.max(p);
    }
    let center = (lo + hi) / 2.;
    let reach = ((hi - lo).length() * 0.9).max(1e-3);
    let raw = reach / 10.;
    let pow = 10f32.powf(raw.log10().floor());
    let step = [1., 2., 5., 10.].into_iter().map(|k| k * pow).find(|s| *s >= raw * 0.999).unwrap_or(raw);
    let n = (reach / step).ceil() as i32;
    let (cx, cy) = ((center.x / step).round() * step, (center.y / step).round() * step);
    let fade = |x: f32, y: f32| {
        let d = ((x - center.x).powi(2) + (y - center.y).powi(2)).sqrt() / reach;
        (1. - d).clamp(0., 1.).powf(1.6)
    };
    const SEGMENTS: i32 = 24;
    let mut out = Vec::with_capacity(((2 * n + 1) * 2 * SEGMENTS * 2) as usize);
    for i in -n..=n {
        let along = i as f32 * step;
        let weight = if i == 0 { 1.8 } else { 1. };
        for axis in 0..2 {
            for s in 0..SEGMENTS {
                let t0 = -reach + 2. * reach * s as f32 / SEGMENTS as f32;
                let t1 = -reach + 2. * reach * (s + 1) as f32 / SEGMENTS as f32;
                for t in [t0, t1] {
                    let (x, y) = if axis == 0 { (cx + along, cy + t) } else { (cx + t, cy + along) };
                    out.push([x, y, lo.z, weight * fade(x, y)]);
                }
            }
        }
    }
    out
}

impl Model {
    /// Center and radius of the bounding sphere around the bounding box.
    pub fn sphere(&self) -> (Vec3, f32) {
        let mut lo = Vec3::splat(f32::MAX);
        let mut hi = Vec3::splat(f32::MIN);
        let guides = self.hair.iter().flat_map(|h| h.guides.iter().map(|g| [g[0], g[1], g[2]]));
        for p in self.positions.iter().copied().chain(guides) {
            let p = Vec3::from(p);
            lo = lo.min(p);
            hi = hi.max(p);
        }
        if lo.x > hi.x {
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
    /// Daylight sky and atmospheric haze for outdoor world views.
    pub daylight: bool,
    /// Daylight sun/sky preset: 0 = Noon, 1 = Morning, 2 = Golden Hour, 3 = Dusk.
    pub time_of_day: u8,
    /// Extends far clip, tile range, and atmospheric fog for distant SLOD horizons.
    pub far_horizon: bool,
    /// Renders the global sea-level ocean surface.
    pub water: bool,
    /// Atmosphere/cloud coverage preset: 0 = Clear, 1 = Cloudy, 2 = Overcast.
    pub weather: u8,
    /// Sun shadow quality: 0 = Off, 1 = Medium (2 cascades), 2 = High (3 cascades + foliage).
    pub shadows: u8,
    /// Screen-space ambient occlusion (GTAO).
    pub gtao: bool,
    /// Volumetric sky clouds.
    pub clouds: bool,
    /// 4x multisample anti-aliasing (false uses 1x for lower VRAM and higher FPS).
    pub msaa: bool,
    /// Temporal anti-aliasing + temporal upscaling (disables MSAA when enabled).
    pub taa: bool,
    /// Temporal frame counter incremented by interactive viewers for jitter progression.
    pub taa_frame: u32,
    /// Up to [`MAX_LOCAL_LIGHTS`] active local lights: XYZ world position, W = radius (<= 0 stops).
    pub local_lights: [[f32; 4]; MAX_LOCAL_LIGHTS],
    /// Linear RGB color in XYZ and intensity in W for each local light.
    pub local_light_colors: [[f32; 4]; MAX_LOCAL_LIGHTS],
    /// Normalized direction in XYZ and cos(outer_angle) in W (`< -1.5` = omnidirectional point light).
    pub local_light_dirs: [[f32; 4]; MAX_LOCAL_LIGHTS],
    /// World-space eye for free flight. None uses the orbit camera.
    pub fly_eye: Option<[f32; 3]>,
    /// Vertical field of view in radians; 0 is the usual 40°.
    pub fov: f32,
    /// A model seen from this place, facing along -(yaw, pitch) like free
    /// flight but with the model views' depth: a cutscene's camera. Ignored
    /// in free flight.
    pub look_from: Option<[f32; 3]>,
    /// 5x5 occupancy mask of loaded world tiles `[center_tx, center_ty, tile_side, mask_bits]`
    /// used to discard overlapping low-detail horizon fragments.
    pub horizon_tile_mask: [i32; 4],
    /// Sun, sky and exposure from the game's timecycle for free flight in
    /// daylight; None keeps the `time_of_day` and `weather` presets.
    pub lighting: Option<Lighting>,
    /// The sea where the camera is.
    pub water_optics: WaterOptics,
    /// Draws only what lies inside this box, as `(min, max)` in world space:
    /// a local view of one thing, the rest of the scene left out.
    pub isolate: Option<([f32; 3], [f32; 3])>,
    /// Streamed scenes to leave out, as [`HIDE_INTERIORS`] and [`HIDE_HORIZON`] bits.
    pub hidden_scenes: u8,
    /// A grid on the floor under a model, fading towards its edge.
    pub floor_grid: bool,
}

/// The id of the distant-horizon scene among the streamed ones.
pub const HORIZON_SCENE: u64 = u64::MAX;
/// Set on the ids of interior scenes.
pub const INTERIOR_SCENE_BIT: u64 = 1 << 63;
pub const HIDE_INTERIORS: u8 = 1;
pub const HIDE_HORIZON: u8 = 2;

/// How sea water dims and colours what is seen through it, per metre.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct WaterOptics {
    pub extinction: [f32; 3],
    pub scattering: [f32; 3],
}

impl Default for WaterOptics {
    /// Leonida's coastal bays, from the game's water fog atlas.
    fn default() -> Self {
        Self { extinction: [0.051, 0.0275, 0.0295], scattering: [0.0029, 0.0040, 0.0035] }
    }
}

/// How brightly water glows with the light it scatters back up.
const WATER_GLOW: f32 = 0.9;

/// The sea at `env_params.y` over the scene behind it: what lies under the
/// water dimmed over its true distance below the surface and replaced by
/// the water's own scattered light, then the mirrored sky and sun.
const WATER_OVER: &str = r#"
// The game's water phase function: Henyey-Greenstein with the timecycle's
// asymmetry per channel, summed over three octaves of halving asymmetry
// and weight (1, 1/2, 1/4) for light scattered more than once.
fn water_hg(g: vec3<f32>, c: f32) -> vec3<f32> {
    let gg = g * g;
    let denom = max(vec3<f32>(1.0) + gg - 2.0 * g * c, vec3<f32>(1e-4));
    return (vec3<f32>(1.0) - gg) / (12.566371 * denom * sqrt(denom));
}

fn water_phase(g: vec3<f32>, c: f32) -> vec3<f32> {
    return water_hg(g, c) + 0.5 * water_hg(g * 0.5, c) + 0.25 * water_hg(g * 0.25, c);
}

// Light the water scatters up towards the eye per unit albedo, deep water
// lit by the sun refracted through the surface and by the sky above.
fn water_inscatter(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>) -> vec3<f32> {
    let eta = 1.0 / 1.333;
    let down_v = refract(-v, n, eta);
    // Sky light from the upper hemisphere: the octave phase integrates to 7/4.
    var light = u.sky_ambient.rgb * 0.875;
    if (l.z > 0.0) {
        let down_l = refract(-l, n, eta);
        let ndotl = max(dot(n, l), 1e-3);
        let enter = 1.0 - (0.02 + 0.98 * pow(1.0 - ndotl, 5.0));
        let mu_v = max(-down_v.z, 1e-3);
        let mu_l = max(-down_l.z, 1e-3);
        let phase = water_phase(u.water_phase.rgb, dot(down_l, -down_v));
        light += u.sun_color.rgb * 3.14159265 * enter * phase / (1.0 + mu_v / mu_l);
    }
    return light;
}

fn water_normal(p: vec2<f32>, t: f32) -> vec3<f32> {
    let f_lo = 1.0 - smoothstep(140.0, 900.0, t);
    let f_mid = 1.0 - smoothstep(45.0, 260.0, t);
    let f_hi = 1.0 - smoothstep(15.0, 95.0, t);
    var g = vec2<f32>(0.0);
    // Five non-collinear wave octaves break up reflections naturally without parallel striping.
    g += vec2<f32>( 0.85,  0.52) * sin(dot(p, vec2<f32>( 0.85,  0.52)) * 0.72) * (0.022 * f_lo);
    g += vec2<f32>(-0.48,  0.88) * sin(dot(p, vec2<f32>(-0.48,  0.88)) * 1.15) * (0.020 * f_lo);
    g += vec2<f32>( 0.25, -0.97) * sin(dot(p, vec2<f32>( 0.25, -0.97)) * 2.10) * (0.018 * f_mid);
    g += vec2<f32>(-0.92, -0.39) * sin(dot(p, vec2<f32>(-0.92, -0.39)) * 3.45) * (0.015 * f_mid);
    g += vec2<f32>( 0.62, -0.78) * sin(dot(p, vec2<f32>( 0.62, -0.78)) * 5.80) * (0.012 * f_hi);
    return normalize(vec3<f32>(g.x, g.y, 1.0));
}

fn water_ssr(surface: vec3<f32>, refl_dir: vec3<f32>, cam: vec3<f32>, level: f32, uv: vec2<f32>) -> vec4<f32> {
    let dims = ssr_dims();
    let fdims = vec2<f32>(dims);
    let ign = fract(52.9829189 * fract(dot(uv * fdims, vec2<f32>(0.06711056, 0.00583715))));
    var prev_t = 0.0;
    var hit_t = -1.0;
    var hit_uv = vec2<f32>(0.0);
    // 16 exponential steps from ~0.08 m to ~440 m with 3-step binary refinement on hit.
    for (var i = 0; i < 16; i = i + 1) {
        let u0 = (f32(i) + 0.25 + 0.75 * ign) / 16.0;
        let step_t = 0.08 + 440.0 * (u0 * u0 * u0);
        let march_p = surface + refl_dir * step_t;
        let clip = u.mvp * vec4<f32>(march_p, 1.0);
        if (clip.w <= 1e-4) { break; }
        let ndc = clip.xy / clip.w;
        let suv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
        if (any(suv < vec2<f32>(0.0)) || any(suv > vec2<f32>(1.0))) { break; }
        let spx = clamp(vec2<i32>(suv * fdims), vec2<i32>(0), dims - vec2<i32>(1));
        let sd = ssr_depth(spx);
        if (sd > 1e-6) {
            let hit_w = reconstruct_world((vec2<f32>(spx) + 0.5) / fdims, sd);
            let ray_d = length(march_p - cam);
            let scene_d = length(hit_w - cam);
            let thick = max(0.65, (step_t - prev_t) * 1.75);
            if (ray_d >= scene_d && (ray_d - scene_d) < thick && hit_w.z >= level - 0.15) {
                var lo = prev_t;
                var hi = step_t;
                hit_t = step_t;
                hit_uv = suv;
                for (var b = 0; b < 3; b = b + 1) {
                    let mid = 0.5 * (lo + hi);
                    let mp = surface + refl_dir * mid;
                    let mc = u.mvp * vec4<f32>(mp, 1.0);
                    if (mc.w <= 1e-4) { break; }
                    let mndc = mc.xy / mc.w;
                    let muv = vec2<f32>(mndc.x * 0.5 + 0.5, 0.5 - mndc.y * 0.5);
                    if (any(muv < vec2<f32>(0.0)) || any(muv > vec2<f32>(1.0))) { break; }
                    let mpx = clamp(vec2<i32>(muv * fdims), vec2<i32>(0), dims - vec2<i32>(1));
                    let md = ssr_depth(mpx);
                    if (md > 1e-6) {
                        let mw = reconstruct_world((vec2<f32>(mpx) + 0.5) / fdims, md);
                        if (length(mp - cam) >= length(mw - cam) && mw.z >= level - 0.15) {
                            hi = mid;
                            hit_t = mid;
                            hit_uv = muv;
                        } else {
                            lo = mid;
                        }
                    } else {
                        lo = mid;
                    }
                }
                break;
            }
        }
        prev_t = step_t;
    }
    if (hit_t < 0.0) { return vec4<f32>(0.0); }
    let edge = smoothstep(0.0, 0.07, hit_uv.x) * smoothstep(1.0, 0.93, hit_uv.x)
        * smoothstep(0.0, 0.10, hit_uv.y) * smoothstep(1.0, 0.90, hit_uv.y);
    let dist_fade = 1.0 - smoothstep(300.0, 440.0, hit_t);
    let raw = ssr_color(hit_uv);
    let safe = select(vec3<f32>(0.0), raw, all(raw >= vec3<f32>(0.0)) && all(raw < vec3<f32>(65504.0)));
    return vec4<f32>(safe, edge * dist_fade);
}

fn water_over(color: vec3<f32>, uv: vec2<f32>, d: f32, do_ssr: bool) -> vec3<f32> {
    let cam = u.camera_position.xyz;
    let level = u.env_params.y;
    if (u.env_params.z < 0.5 || u.eye.w <= 0.5 || cam.z <= level) { return color; }
    let ray = normalize(reconstruct_world(uv, 0.5) - cam);
    if (ray.z >= -1e-5) { return color; }
    let t = (level - cam.z) / ray.z;
    var scene = 1e7;
    if (d > 1e-6) { scene = length(reconstruct_world(uv, d) - cam); }
    if (t >= scene) { return color; }
    let surface = cam + ray * t;
    let p = surface.xy;
    let v = -ray;
    let n = water_normal(p, t);
    let l = normalize(u.light.xyz);
    let ndotv = max(dot(n, v), 0.001);
    let fresnel = 0.02 + 0.98 * pow(1.0 - ndotv, 5.0);
    let refl = reflect(-v, n);
    // Shores, buildings and boats hide part of the sky the water would mirror;
    // the timecycle's water_reflection_color_mult is 0.5.
    let sky_refl = mix(u.fog_color.rgb * 0.85, u.sky_zenith.rgb * 1.1, smoothstep(0.0, 0.55, max(refl.z, 0.0))) * u.water_surface.x;
    var env_refl = sky_refl;
    if (do_ssr && t < 380.0) {
        let ssr_n = normalize(mix(vec3<f32>(0.0, 0.0, 1.0), n, 0.65));
        let ssr_dir = reflect(-v, ssr_n);
        let ssr_ray = normalize(vec3<f32>(ssr_dir.x, ssr_dir.y, max(ssr_dir.z, 0.015)));
        let ssr = water_ssr(surface, ssr_ray, cam, level, uv);
        env_refl = mix(sky_refl, ssr.rgb * 0.88, ssr.a);
    }
    let spec = pow(max(dot(n, normalize(v + l)), 0.0), 180.0) * 1.35 * max(dot(n, l), 0.0);
    // As the game's water fog: extinction never below scattering, and the
    // water's colour their ratio.
    let extinction = max(max(u.water_extinction.rgb, u.water_scattering.rgb), vec3<f32>(1e-4));
    let albedo = clamp(u.water_scattering.rgb / extinction, vec3<f32>(0.0), vec3<f32>(1.0));
    var glow: vec3<f32>;
    if (u.water_surface.w > 0.5) {
        glow = albedo * water_inscatter(n, v, l);
    } else {
        glow = albedo * (u.sky_zenith.rgb * 0.8 + u.sun_color.rgb * max(l.z, 0.0)) * u.water_scattering.w;
    }
    let through = exp(-extinction * (scene - t));
    var opacity = 1.0 - through;
    if (u.water_surface.w > 0.5) {
        opacity = clamp(opacity * u.water_surface.y + u.water_surface.z, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    let below = color * (1.0 - opacity) + glow * opacity;
    let lit = mix(below, env_refl, fresnel) + u.sun_color.rgb * spec;
    let far = max(u.sun_color.w, 378.0);
    let water_dist = length(p - cam.xy);
    var haze = smoothstep(240.0, far, water_dist);
    if (far > 1000.0) {
        let k = 2.35 / max(far - 360.0, 1.0);
        haze = max(1.0 - exp(-max(water_dist - 360.0, 0.0) * k), smoothstep(far * 0.72, far, water_dist) * 0.92);
    }
    return mix(lit, u.fog_color.rgb, clamp(haze, 0.0, 0.94));
}
"#;

/// Outdoor light ready for display (exposure applied), linear RGB.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Lighting {
    /// Towards the sun, or the moon at night (Z up).
    pub direction: [f32; 3],
    /// Direct light on a surface facing it.
    pub direct: [f32; 3],
    pub zenith: [f32; 3],
    pub horizon: [f32; 3],
    /// Mean sky radiance, the diffuse light on an upward surface.
    pub ambient: [f32; 3],
    /// The game's filmic tonemap curve (Hable's): A to F, then the white point.
    pub filmic: [f32; 7],
    /// How the sea's water lights up and mirrors at this hour.
    pub water: WaterLight,
    /// Continuous cloud cover from the timecycle (`0.0` clear .. `1.0` overcast).
    pub cloud_cover: f32,
    /// Atmospheric height fog from the timecycle: `[density, height, falloff]`.
    pub fog: [f32; 3],
}

/// The timecycle's water: how the light it scatters is spread and how much
/// of the sky its surface mirrors.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct WaterLight {
    /// Per channel scale of the water fog atlas's extinction and scattering.
    pub extinction: [f32; 3],
    pub scattering: [f32; 3],
    /// Henyey-Greenstein asymmetry of its scattering per channel.
    pub phase: [f32; 3],
    /// Multiplier of the mirrored light.
    pub reflection: f32,
    /// Multiplier and offset of the opacity of the water over what lies below.
    pub fog_opacity: [f32; 2],
}

impl Default for View {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            yaw: -2.2,
            pitch: 0.35,
            zoom: 1.,
            pan: [0., 0.],
            background: [0.1, 0.1, 0.1],
            shading: Shading::Textured,
            daylight: false,
            time_of_day: 0,
            far_horizon: false,
            water: true,
            weather: 0,
            shadows: 2,
            gtao: true,
            clouds: true,
            msaa: true,
            taa: false,
            taa_frame: 0,
            local_lights: [[0.; 4]; MAX_LOCAL_LIGHTS],
            local_light_colors: [[0.; 4]; MAX_LOCAL_LIGHTS],
            local_light_dirs: [[0., 0., -1., -2.]; MAX_LOCAL_LIGHTS],
            fly_eye: None,
            fov: 0.,
            look_from: None,
            horizon_tile_mask: [0, 0, 128, 0],
            lighting: None,
            water_optics: WaterOptics::default(),
            isolate: None,
            hidden_scenes: 0,
            floor_grid: false,
        }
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
    /// GPU execution time of the frame's commands, from timestamp queries.
    /// None when the adapter cannot time command encoders.
    pub gpu_ms: Option<f32>,
    /// How many passes it blends: a realistic model at rest is drawn again
    /// up to [`STILL_PASSES`] times, each frame smoother than the last.
    pub passes: u32,
}

/// Zero-copy GPU surface target (for example, `wgpui::WgpuSurfaceHandle`).
pub trait SurfaceTarget: Send + 'static {
    fn device(&self) -> wgpu::Device;
    fn queue(&self) -> wgpu::Queue;
    fn format(&self) -> wgpu::TextureFormat;
    fn size(&self) -> (u32, u32);
    fn acquire_back_view(&self) -> Option<(wgpu::TextureView, (u32, u32))>;
    fn is_present_pending(&self) -> bool {
        false
    }
    fn present(&self);
    fn is_closed(&self) -> bool;
}

/// Telemetry for the latest frame rendered directly into a [`SurfaceTarget`].
/// Maximum number of active local point/spot lights evaluated per frame.
pub const MAX_LOCAL_LIGHTS: usize = 24;

#[derive(Clone, Copy)]
pub struct SurfaceFrameStats {
    pub model: u64,
    pub view: View,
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
    WorldTextures(u64, Option<u64>, Vec<(u16, Option<Arc<WorldTexture>>)>),
    Lines(u64, Arc<Vec<[f32; 3]>>),
    WorldTile(u64, u64, Option<Box<WorldUpload>>),
    Clear,
    Prepare,
    View(View),
}

#[derive(Default)]
struct Shared {
    frame: Option<Frame>,
    surface_frame: Option<SurfaceFrameStats>,
    error: Option<String>,
    uploaded_tiles: std::collections::VecDeque<(u64, u64)>,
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
        let thread = std::thread::Builder::new().name("chomp-render".into()).spawn(move || run(rx, s, None)).expect("render thread");
        Self { thread, tx, shared, next: 0 }
    }

    /// Creates a viewer that renders directly into a shared-device [`SurfaceTarget`]
    /// with zero readback and zero device destruction on drop.
    pub fn new_surface(target: impl SurfaceTarget) -> Self {
        let (tx, rx) = channel();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let s = shared.clone();
        let target: Box<dyn SurfaceTarget> = Box::new(target);
        let thread = std::thread::Builder::new()
            .name("chomp-render-surface".into())
            .spawn(move || run(rx, s, Some(target)))
            .expect("render surface thread");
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
        self.shared.lock().unwrap().uploaded_tiles.pop_front()
    }

    /// Replaces nearby materials independently of the geometry. None restores the base texture.
    pub fn world_textures(&self, model: u64, changes: Vec<(u16, Option<Arc<WorldTexture>>)>) {
        let _ = self.tx.send(Cmd::WorldTextures(model, None, changes));
    }

    pub fn world_tile_textures(&self, scene: u64, tile: u64, changes: Vec<(u16, Option<Arc<WorldTexture>>)>) {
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

    /// Readies the GPU before there is a model, so the first need not wait.
    pub fn prepare(&self) {
        let _ = self.tx.send(Cmd::Prepare);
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

    /// The latest presented surface frame telemetry since the last call, if any.
    pub fn take_surface_frame(&self) -> Option<SurfaceFrameStats> {
        self.shared.lock().unwrap().surface_frame.take()
    }

    /// Why nothing can be drawn (no GPU, ...).
    pub fn error(&self) -> Option<String> {
        self.shared.lock().unwrap().error.clone()
    }
}

/// A realistic model seen from a camera at rest, drawn over and over and
/// averaged, as the game blends each frame with those before it: strands and
/// threads thinner than a pixel merge instead of standing out one by one.
struct Still {
    passes: u32,
    /// The passes' sum, in linear light: blue, green, red.
    sum: Vec<f32>,
}

/// How many passes a picture at rest blends.
pub const STILL_PASSES: u32 = 16;

impl Still {
    fn new(bgra: &[u8]) -> Self {
        let mut still = Still { passes: 0, sum: vec![0.; bgra.len() / 4 * 3] };
        still.add(bgra);
        still
    }

    fn add(&mut self, bgra: &[u8]) {
        static LINEAR: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
        let linear = LINEAR.get_or_init(|| std::array::from_fn(|i| {
            let c = i as f32 / 255.;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        }));
        self.passes += 1;
        self.sum.par_chunks_exact_mut(3).zip(bgra.par_chunks_exact(4)).with_min_len(1 << 14).for_each(|(sum, p)| {
            (0..3).for_each(|k| sum[k] += linear[p[k] as usize]);
        });
    }

    fn picture(&self) -> Vec<u8> {
        // A power per channel takes longer than drawing the passes.
        static SRGB: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
        let srgb = SRGB.get_or_init(|| (0..=u16::MAX).map(|i| {
            let c = f32::from(i) / 65535.;
            let c = if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1. / 2.4) - 0.055 };
            (c * 255.).round() as u8
        }).collect());
        let scale = 65535. / self.passes as f32;
        let mut out = vec![255u8; self.sum.len() / 3 * 4];
        out.par_chunks_exact_mut(4).zip(self.sum.par_chunks_exact(3)).with_min_len(1 << 14).for_each(|(p, sum)| {
            for k in 0..3 {
                p[k] = srgb[((sum[k] * scale + 0.5) as usize).min(65535)];
            }
        });
        out
    }
}

fn run(rx: Receiver<Cmd>, shared: Arc<Mutex<Shared>>, target: Option<Box<dyn SurfaceTarget>>) {
    const MAX_CONCURRENT_MESH_UPLOADS: usize = 2;
    let mut gpu: Option<Gpu> = None;
    let mut model: Option<(u64, Scene)> = None;
    let mut view: Option<View> = None;
    let mut pending_tiles = std::collections::VecDeque::new();
    let mut building: Vec<(u64, u64, std::thread::JoinHandle<Mesh>)> = Vec::new();
    let mut pending_pose: Option<Arc<skin::Deformed>> = None;
    let mut pending_textures = std::collections::BTreeMap::new();
    let mut drawn: Option<(u64, View)> = None;
    let mut drawn_surface_size: Option<(u32, u32)> = None;
    let mut lines: Arc<Vec<[f32; 3]>> = Default::default();
    let mut new_lines = false;
    // The model whose edges the GPU holds, and whether they follow a pose.
    let mut wired: Option<u64> = None;
    let mut surface_retry = false;
    let mut prepare = false;
    let mut still: Option<Still> = None;
    loop {
        if target.as_ref().is_some_and(|t| t.is_closed()) {
            break;
        }
        let first = if surface_retry {
            surface_retry = false;
            match rx.recv_timeout(std::time::Duration::from_millis(1)) {
                Ok(cmd) => Some(cmd),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else if !building.is_empty() {
            match rx.recv_timeout(std::time::Duration::from_millis(4)) {
                Ok(cmd) => Some(cmd),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else if still.as_ref().is_some_and(|s| s.passes < STILL_PASSES) {
            match rx.try_recv() {
                Ok(cmd) => Some(cmd),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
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
                    let of_model = matches!(scene, Scene::Model(_));
                    model = Some((id, scene));
                    if let Some(g) = gpu.as_mut() {
                        if !of_model {
                            g.mesh = None;
                        }
                        g.tiles.clear();
                        g.sun_cached_clip = [None; 3];
                        g.reset_taa();
                    }
                    pending_tiles.clear();
                    drawn = None;
                    pending_pose = None;
                    pending_textures.clear();
                    lines = Default::default();
                    new_lines = true;
                    wired = None;
                    if let Some(g) = gpu.as_mut() {
                        g.wire = None;
                        g.floor = None;
                    }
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
                        && matches!((tile, scene), (None, Scene::World(_) | Scene::Model(_)) | (Some(_), Scene::Tiles))) {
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
                Cmd::Prepare => prepare = true,
            }
        }
        // A failure is told when there is something to draw.
        if std::mem::take(&mut prepare) && gpu.is_none() && target.is_none() {
            gpu = Gpu::new().ok();
        }
        let mut idx = 0;
        while idx < building.len() {
            if building[idx].2.is_finished() {
                let (scene, tile, job) = building.swap_remove(idx);
                match job.join() {
                    Ok(mesh) if model.as_ref().is_some_and(|(id, mode)| *id == scene && matches!(mode, Scene::Tiles)) => {
                        let gpu = gpu.as_mut().unwrap();
                        gpu.tiles.insert(tile, mesh);
                        gpu.sun_cached_clip = [None; 3];
                        shared.lock().unwrap().uploaded_tiles.push_back((scene, tile));
                        drawn = None;
                    }
                    Err(_) => {
                        shared.lock().unwrap().error = Some("Map tile upload failed.".into());
                    }
                    _ => {}
                }
            } else {
                idx += 1;
            }
        }
        let (Some((id, scene)), Some(v)) = (model.as_mut(), view) else {
            if let Some(g) = gpu.as_mut() {
                g.mesh = None;
                g.tiles.clear();
                g.sun_cached_clip = [None; 3];
                g.reset_taa();
            }
            drawn = None;
            drawn_surface_size = None;
            still = None;
            continue;
        };
        let surface_resized = target
            .as_deref()
            .is_some_and(|t| drawn_surface_size != Some(t.size()));
        if v.width == 0
            || v.height == 0
            || (drawn == Some((*id, v)) && pending_tiles.is_empty() && !surface_resized)
        {
            if drawn == Some((*id, v)) && let Some(s) = still.as_mut().filter(|s| s.passes < STILL_PASSES) && let Some(g) = gpu.as_mut() {
                let start = std::time::Instant::now();
                g.pass = s.passes;
                let (width, height, bgra, gpu_ms) = g.draw(&v);
                g.pass = 0;
                s.add(&bgra);
                // Each twice as smooth as the last.
                if s.passes.is_power_of_two() || s.passes == STILL_PASSES {
                    let ms = start.elapsed().as_secs_f32() * 1000.;
                    shared.lock().unwrap().frame = Some(Frame { width, height, bgra: s.picture(), model: *id, view: v, ms, gpu_ms, passes: s.passes });
                }
            }
            continue;
        }
        if gpu.is_none() {
            let init = if let Some(t) = target.as_deref() {
                if t.is_closed() {
                    break;
                }
                let device = t.device();
                let queue = t.queue();
                let bc_supported = device.features().contains(wgpu::Features::TEXTURE_COMPRESSION_BC);
                Gpu::new_with_device(device, queue, bc_supported, t.format(), false)
            } else {
                Gpu::new()
            };
            match init {
                Ok(g) => gpu = Some(g),
                Err(e) => {
                    shared.lock().unwrap().error = Some(e);
                    continue;
                }
            }
        }
        let g = gpu.as_mut().unwrap();
        if matches!(scene, Scene::Tiles) {
            while building.len() < MAX_CONCURRENT_MESH_UPLOADS {
                let Some(&(tile, _)) = pending_tiles.front() else { break };
                if building.iter().any(|(_, active_tile, _)| *active_tile == tile) {
                    break;
                }
                let (tile, upload) = pending_tiles.pop_front().unwrap();
                if let Some(upload) = upload {
                    let uploader = g.uploader.clone();
                    let job = std::thread::spawn(move || uploader.make_mesh(UploadMesh {
                        tints: &upload.instances.tints, positions: &upload.geometry.positions, normals: &upload.normals, uvs: &upload.uvs,
                        indices: &upload.geometry.indices, parts: &upload.parts,
                        textures: TextureSource::World(&upload.textures),
                        sphere: upload.instances.bounds,
                        normal_maps: TextureSource::World(&upload.normal_maps),
                        pbr_maps: TextureSource::World(&upload.pbr_maps), details: &upload.details,
                        terrain_layers: Some(&upload.terrain_layers),
                        terrain_normals: Some(&upload.terrain_normals),
                        terrain_vertices: &upload.terrain_vertices,
                        hair: upload.hair.iter().map(|h| (h.hair.clone(), h.material, h.instances.clone())).collect(),
                    }, Some(&upload.instances), true));
                    building.push((*id, tile, job));
                } else if g.tiles.remove(&tile).is_some() {
                    g.sun_cached_clip = [None; 3];
                }
            }
            if g.tiles.is_empty() {
                continue;
            }
        } else if g.mesh.as_ref().is_none_or(|(mid, _)| mid != id) {
            match scene {
                Scene::Model(m) => {
                    g.set_floor(&floor_grid(&m.positions));
                    g.upload(*id, UploadMesh {
                        tints: &m.tints, positions: &m.positions, normals: &m.normals, uvs: &m.uvs,
                        indices: &m.indices, parts: &m.parts, textures: TextureSource::Images(&m.textures),
                        sphere: m.sphere(),
                        normal_maps: TextureSource::Images(&m.normal_maps),
                        pbr_maps: TextureSource::Images(&m.pbr_maps), details: &m.details,
                        terrain_layers: None,
                        terrain_normals: None,
                        terrain_vertices: &[],
                        hair: m.hair.iter().map(|h| (h.clone(), h.material, 0..1)).collect(),
                    }, None)
                }
                Scene::Tiles => unreachable!(),
                Scene::World(pending) => {
                    let Some(w) = pending.take() else { continue };
                    g.upload(*id, UploadMesh {
                        tints: &w.instances.tints, positions: &w.geometry.positions, normals: &w.normals, uvs: &w.uvs,
                        indices: &w.geometry.indices, parts: &w.parts, textures: TextureSource::World(&w.textures),
                        sphere: w.instances.bounds,
                        normal_maps: TextureSource::World(&w.normal_maps),
                        pbr_maps: TextureSource::World(&w.pbr_maps), details: &w.details,
                        terrain_layers: Some(&w.terrain_layers),
                        terrain_normals: Some(&w.terrain_normals),
                        terrain_vertices: &w.terrain_vertices,
                        hair: w.hair.iter().map(|h| (h.hair.clone(), h.material, h.instances.clone())).collect(),
                    }, Some(&w.instances));
                }
            }
            new_lines = true;
        }
        if std::mem::take(&mut new_lines) {
            g.set_lines(&lines);
        }
        if let (Scene::Model(m), Some(pose)) = (&*scene, pending_pose.take()) {
            g.update_pose(m, &pose);
            if wired == Some(*id) {
                g.set_wire(&wire_edges(&pose.positions, &m.indices));
            }
        }
        match (&*scene, v.shading == Shading::Wireframe) {
            (Scene::Model(m), true) if wired != Some(*id) => {
                g.set_wire(&wire_edges(&m.positions, &m.indices));
                wired = Some(*id);
            }
            (_, false) if wired.is_some() => {
                g.wire = None;
                wired = None;
            }
            _ => {}
        }
        for ((tile, material), image) in std::mem::take(&mut pending_textures) {
            g.world_texture(tile, material, image.as_deref());
        }
        if let Some(t) = target.as_deref() {
            if t.is_closed() {
                break;
            }
            if t.is_present_pending() {
                surface_retry = true;
                continue;
            }
            let Some((out_view, (sw_w, sw_h))) = t.acquire_back_view() else {
                surface_retry = true;
                continue;
            };
            if sw_w == 0 || sw_h == 0 {
                surface_retry = true;
                continue;
            }
            let start = std::time::Instant::now();
            let mut enc = g.device.create_command_encoder(&Default::default());
            g.encode_frame(&v, &out_view, (sw_w, sw_h), &mut enc);
            g.queue.submit([enc.finish()]);
            t.present();
            drawn = Some((*id, v));
            drawn_surface_size = Some((sw_w, sw_h));
            shared.lock().unwrap().surface_frame = Some(SurfaceFrameStats {
                model: *id,
                view: v,
                ms: start.elapsed().as_secs_f32() * 1000.,
            });
        } else {
            let start = std::time::Instant::now();
            let (fw, fh, bgra, gpu_ms) = g.draw(&v);
            drawn = Some((*id, v));
            still = (v.shading == Shading::Realistic && v.fly_eye.is_none() && matches!(scene, Scene::Model(_))).then(|| Still::new(&bgra));
            shared.lock().unwrap().frame = Some(Frame {
                width: fw,
                height: fh,
                bgra,
                model: *id,
                view: v,
                ms: start.elapsed().as_secs_f32() * 1000.,
                gpu_ms,
                passes: 1,
            });
        }
    }
    for (_, _, job) in building {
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
    inv_mvp: [[f32; 4]; 4],
    /// Light direction in XYZ and tangent of the vertical half-FOV in W.
    light: [f32; 4],
    /// Eye direction in XYZ and daylight flag in W.
    eye: [f32; 4],
    fog_color: [f32; 4],
    camera_position: [f32; 4],
    /// HDR sun radiance in RGB and far fog distance in W.
    sun_color: [f32; 4],
    /// Sky zenith RGB and ACES exposure in W.
    sky_zenith: [f32; 4],
    sun_clip: [[[f32; 4]; 4]; 3],
    /// [cascade_index_or_unused, width, time_of_day, texel_size]
    sun_params: [f32; 4],
    /// [weather, water_level, water_enabled, unused]
    env_params: [f32; 4],
    local_lights: [[f32; 4]; MAX_LOCAL_LIGHTS],
    local_light_colors: [[f32; 4]; MAX_LOCAL_LIGHTS],
    local_light_dirs: [[f32; 4]; MAX_LOCAL_LIGHTS],
    /// [center_tx, center_ty, tile_side, 25-bit occupancy mask] for horizon tile clipping.
    horizon_clip: [i32; 4],
    /// Mean sky radiance for timecycle lighting (`sun_params.z` < 0).
    sky_ambient: [f32; 4],
    /// Sea water extinction per metre in RGB.
    water_extinction: [f32; 4],
    /// Sea water scattering per metre in RGB, brightness of its glow in W.
    water_scattering: [f32; 4],
    /// Filmic curve A, B, C, D.
    filmic_a: [f32; 4],
    /// Filmic curve E, F, white point, and 1 when it replaces ACES.
    filmic_b: [f32; 4],
    /// The water's Henyey-Greenstein asymmetry per channel in RGB.
    water_phase: [f32; 4],
    /// Reflection colour multiplier, surface fog opacity multiplier and
    /// offset, and 1 when the timecycle gives them.
    water_surface: [f32; 4],
    /// The debug view code (see [`Shading`]) in X.
    debug: [f32; 4],
    /// Lower corner of the isolated box, and 1 in W when there is one.
    isolate_min: [f32; 4],
    isolate_max: [f32; 4],
    /// Timecycle exponential height fog: `[density, height, falloff, enabled]`.
    fog_params: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct TaaUniforms {
    prev_vp: [[f32; 4]; 4],
    /// `[jx / w, -jy / h, out_w, out_h]`
    jitter_uv: [f32; 4],
    /// `[blend_alpha, valid_flag, rcas_strength, reverse_z]`
    params: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PartColor {
    /// rgb, and w = 1 to multiply by the texture.
    color: [f32; 4],
}

const SHADER: &str = r#"
struct U {
    mvp: mat4x4<f32>,
    inv_mvp: mat4x4<f32>,
    light: vec4<f32>,
    eye: vec4<f32>,
    fog_color: vec4<f32>,
    camera_position: vec4<f32>,
    sun_color: vec4<f32>,
    sky_zenith: vec4<f32>,
    sun_clip: array<mat4x4<f32>, 3>,
    sun_params: vec4<f32>,
    env_params: vec4<f32>,
    local_lights: array<vec4<f32>, 24>,
    local_light_colors: array<vec4<f32>, 24>,
    local_light_dirs: array<vec4<f32>, 24>,
    horizon_clip: vec4<i32>,
    sky_ambient: vec4<f32>,
    water_extinction: vec4<f32>,
    water_scattering: vec4<f32>,
    filmic_a: vec4<f32>,
    filmic_b: vec4<f32>,
    water_phase: vec4<f32>,
    water_surface: vec4<f32>,
    debug: vec4<f32>,
    isolate_min: vec4<f32>,
    isolate_max: vec4<f32>,
    fog_params: vec4<f32>,
};
@group(0) @binding(0) var<uniform> u: U;
@group(1) @binding(0) var<uniform> tint: vec4<f32>;
@group(1) @binding(1) var tex: texture_2d<f32>;
@group(1) @binding(2) var smp: sampler;
@group(1) @binding(3) var layer1: texture_2d<f32>;
@group(1) @binding(4) var layer2: texture_2d<f32>;
@group(1) @binding(5) var layer3: texture_2d<f32>;
@group(1) @binding(6) var layer_lookup: texture_2d<f32>;
@group(1) @binding(7) var tnorm0: texture_2d<f32>;
@group(1) @binding(8) var tnorm1: texture_2d<f32>;
@group(1) @binding(9) var tnorm2: texture_2d<f32>;
@group(1) @binding(10) var tnorm3: texture_2d<f32>;
// The game's shared detail atlas and how this material uses it; `layer3`
// holds the material's detail mask outside terrain.
struct DetailU {
    // normal scale, tiling u, tiling v, intensity (< 0: the mask's R)
    a: vec4<f32>,
    // atlas level (< 0: the mask's G through `levels`), rotation in degrees,
    // albedo, 1 when the material has detail settings
    b: vec4<f32>,
    // roughness below / above mid detail, vertex colour mask, contrast
    c: vec4<f32>,
    // linear colour the contrast cuts toward, bumpiness
    d: vec4<f32>,
    levels: vec4<u32>,
    // dirt (on `layer_lookup`, second UV set): level, contrast, threshold,
    // blend; UV scale and offset; roughness, metalness, overlay, present
    e: vec4<f32>,
    f: vec4<f32>,
    g: vec4<f32>,
    // 4-layer height blend: per layer height offset, scale, exponent; x = 1
    // when `layer_masks` holds the layers' masks
    h: vec4<f32>,
    i: vec4<f32>,
    j: vec4<f32>,
    k: vec4<f32>,
    emissive: vec4<f32>,
    // A vehicle surface: metalness and roughness ranges; its specular colour
    // with 1 in W when there is a surface, 2 when it has that colour.
    surface: vec4<f32>,
    surface_specular: vec4<f32>,
    // Garment regions (`ped_standard_muv`): x = 1 when present.
    garment: vec4<f32>,
}
@group(1) @binding(11) var detail_atlas: texture_2d_array<f32>;
@group(1) @binding(12) var<uniform> detail: DetailU;
// 4-layer masks, array layer per layer: G roughness, B height, A tint mask.
@group(1) @binding(13) var layer_masks: texture_2d_array<f32>;
// A garment's region ID map (R); garments keep their cloths' textures in
// `layer_masks`, and how each region uses them in `garment_regions`.
// For a vehicle's livery, its specular colour.
@group(1) @binding(14) var garment_id: texture_2d<f32>;
// 24 vectors per region, as `garment_vectors` lays them out.
@group(1) @binding(15) var<uniform> garment_regions: array<vec4<f32>, 192>;
@group(2) @binding(0) var sun_depth: texture_depth_2d_array;
@group(2) @binding(1) var sun_sampler: sampler_comparison;
struct VOut { @builtin(position) pos: vec4<f32>, @location(0) n: vec3<f32>, @location(1) uv: vec2<f32>, @location(2) tint: vec3<f32>, @location(3) world: vec3<f32>, @location(4) weights: vec4<f32>, @location(5) lookup_uv: vec2<f32>, @location(6) ao: f32, @location(7) strand: vec3<f32> };
fn rotate(q: vec4<f32>, v: vec3<f32>) -> vec3<f32> {
    let k = 2.0 * cross(q.xyz, v);
    return v + q.w * k + cross(q.xyz, k);
}
fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(c / 12.92, pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c > vec3<f32>(0.04045));
}
@vertex fn vs(
    @location(0) p: vec3<f32>, @location(1) n: vec3<f32>, @location(2) uv: vec2<f32>,
    @location(3) t: vec3<f32>, @location(4) r: vec4<f32>, @location(5) s: vec3<f32>,
    @location(6) tint: vec4<f32>, @location(9) inst_tint: vec4<f32>,
) -> VOut {
    return transform_vertex(p, n, uv, t, r, s, tint, inst_tint, uv, vec4<f32>(0.0));
}
@vertex fn terrain_vs(
    @location(0) p: vec3<f32>, @location(1) n: vec3<f32>, @location(2) uv: vec2<f32>,
    @location(3) t: vec3<f32>, @location(4) r: vec4<f32>, @location(5) s: vec3<f32>,
    @location(6) tint: vec4<f32>, @location(7) lookup_uv: vec2<f32>, @location(8) weights: vec4<f32>,
    @location(9) inst_tint: vec4<f32>,
) -> VOut {
    return transform_vertex(p, n, uv, t, r, s, tint, inst_tint, lookup_uv, weights);
}
fn transform_vertex(
    p: vec3<f32>, n: vec3<f32>, uv: vec2<f32>, t: vec3<f32>, r: vec4<f32>,
    s: vec3<f32>, tint: vec4<f32>, inst_tint: vec4<f32>, lookup_uv: vec2<f32>, weights: vec4<f32>,
) -> VOut {
    var o: VOut;
    o.world = t + rotate(r, p * s);
    o.pos = u.mvp * vec4<f32>(o.world, 1.0);
    o.n = rotate(r, n / s);
    o.uv = uv;
    o.weights = weights;
    o.lookup_uv = lookup_uv;
    o.tint = srgb_to_linear(tint.rgb) * srgb_to_linear(inst_tint.rgb);
    o.ao = tint.a * inst_tint.a;
    return o;
}
@vertex fn cable_vs(
    @location(0) p: vec3<f32>, @location(1) tangent_raw: vec3<f32>, @location(2) uv: vec2<f32>,
    @location(3) t: vec3<f32>, @location(4) r: vec4<f32>, @location(5) s: vec3<f32>,
    @location(6) tint: vec4<f32>, @location(9) inst_tint: vec4<f32>,
) -> VOut {
    let center = t + rotate(r, p * s);
    let world_tangent = rotate(r, tangent_raw * s);
    let tan_len = length(world_tangent);
    let tangent = select(vec3<f32>(1.0, 0.0, 0.0), world_tangent / tan_len, tan_len > 1e-5);
    let to_cam = u.camera_position.xyz - center;
    let dist = max(length(to_cam), 0.1);
    let view_dir = to_cam / dist;
    let side_raw = cross(tangent, view_dir);
    let side_len = length(side_raw);
    let side = select(vec3<f32>(0.0, 0.0, 1.0), side_raw / side_len, side_len > 1e-5);
    let pixel_world = dist * u.light.w * 2.0 / max(u.camera_position.w, 1.0);
    let half_width = max(0.015, pixel_world * 0.75);
    let side_sign = select(-1.0, 1.0, uv.x >= 0.0);
    var o: VOut;
    o.world = center + side * (side_sign * half_width);
    o.pos = u.mvp * vec4<f32>(o.world, 1.0);
    o.n = normalize(view_dir + vec3<f32>(0.0, 0.0, 0.5));
    o.uv = uv;
    o.weights = vec4<f32>(0.0);
    o.lookup_uv = uv;
    o.tint = srgb_to_linear(tint.rgb) * srgb_to_linear(inst_tint.rgb);
    o.ao = tint.a * inst_tint.a;
    return o;
}
@vertex fn coverage(@location(0) p: vec3<f32>, @location(1) n: vec3<f32>, @location(2) uv: vec2<f32>, @location(3) t: vec3<f32>) -> VOut {
    let world = p + t;
    let pos = u.mvp * vec4<f32>(world, 1.0);
    return VOut(vec4<f32>(pos.xy, 0.0, pos.w), n, uv, vec3<f32>(1.0), world, vec4<f32>(0.0), uv, 1.0, vec3<f32>(0.0));
}
@vertex fn sun_depth_vs(
    @location(0) p: vec3<f32>, @location(3) t: vec3<f32>,
    @location(4) r: vec4<f32>, @location(5) s: vec3<f32>,
) -> @builtin(position) vec4<f32> {
    return u.mvp * vec4<f32>(t + rotate(r, p * s), 1.0);
}
struct SunCutoutOut { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };
@vertex fn sun_cutout_vs(
    @location(0) p: vec3<f32>, @location(2) uv: vec2<f32>,
    @location(3) t: vec3<f32>, @location(4) r: vec4<f32>, @location(5) s: vec3<f32>,
) -> SunCutoutOut {
    return SunCutoutOut(u.mvp * vec4<f32>(t + rotate(r, p * s), 1.0), uv);
}
@fragment fn sun_cutout_fs(i: SunCutoutOut) {
    if (tint.w > 0.5 && textureSample(tex, smp, i.uv).a < 0.35) { discard; }
}

const POISSON: array<vec2<f32>, 9> = array<vec2<f32>, 9>(
    vec2<f32>(-0.613, 0.542),
    vec2<f32>(0.295, 0.722),
    vec2<f32>(0.781, 0.088),
    vec2<f32>(0.421, -0.640),
    vec2<f32>(-0.312, -0.788),
    vec2<f32>(-0.842, -0.214),
    vec2<f32>(0.032, 0.055),
    vec2<f32>(0.184, -0.210),
    vec2<f32>(-0.241, 0.289),
);

fn sample_cascade_pcf(uv: vec2<f32>, layer: i32, cmp_z: f32, angle: f32, spread: f32) -> f32 {
    let cs = cos(angle);
    let sn = sin(angle);
    var acc = 0.0;
    for (var k = 0; k < 5; k = k + 1) {
        let p = POISSON[k];
        let rot = vec2<f32>(p.x * cs - p.y * sn, p.x * sn + p.y * cs) * spread;
        acc += textureSampleCompareLevel(sun_depth, sun_sampler, uv + rot, layer, cmp_z);
    }
    return acc / 5.0;
}

fn sun_visibility(world: vec3<f32>, normal: vec3<f32>, frag_xy: vec2<f32>) -> f32 {
    if (u.sun_params.y < 0.5) {
        return 1.0;
    }
    let angle = fract(52.9829189 * fract(dot(frag_xy, vec2<f32>(0.06711056, 0.00583715)))) * 6.2831853;
    let texel = u.sun_params.w;
    let sun_dir = normalize(u.light.xyz);
    let ndotl = clamp(dot(normal, sun_dir), 0.06, 1.0);
    let sin_theta = sqrt(max(1.0 - ndotl * ndotl, 0.0));
    let slope = clamp(sin_theta / ndotl, 0.0, 4.5);

    let c0 = u.sun_clip[0] * vec4<f32>(world + normal * (0.045 + 0.085 * sin_theta), 1.0);
    let uv0 = c0.xy * vec2<f32>(0.5, -0.5) + 0.5;
    if (c0.z >= 0.0 && c0.z <= 1.0 && uv0.x > 0.02 && uv0.x < 0.98 && uv0.y > 0.02 && uv0.y < 0.98) {
        return sample_cascade_pcf(uv0, 0, c0.z - (0.00050 + 0.00055 * slope), angle, texel * 1.45);
    }

    let c1 = u.sun_clip[1] * vec4<f32>(world + normal * (0.14 + 0.28 * sin_theta), 1.0);
    let uv1 = c1.xy * vec2<f32>(0.5, -0.5) + 0.5;
    if (c1.z >= 0.0 && c1.z <= 1.0 && uv1.x > 0.02 && uv1.x < 0.98 && uv1.y > 0.02 && uv1.y < 0.98) {
        return sample_cascade_pcf(uv1, 1, c1.z - (0.00100 + 0.00095 * slope), angle, texel * 1.30);
    }

    if (u.sun_params.y < 1.5) {
        return 1.0;
    }
    let c2 = u.sun_clip[2] * vec4<f32>(world + normal * (0.38 + 0.72 * sin_theta), 1.0);
    let uv2 = c2.xy * vec2<f32>(0.5, -0.5) + 0.5;
    let inside = 1.0 - smoothstep(0.41, 0.49, max(abs(uv2.x - 0.5), abs(uv2.y - 0.5)));
    if (inside <= 0.0 || c2.z < 0.0 || c2.z > 1.0) { return 1.0; }
    let lit = sample_cascade_pcf(uv2, 2, c2.z - (0.00180 + 0.00145 * slope), angle, texel * 1.15);
    return mix(1.0, lit, inside);
}

const SUN_MAP_SIDE: u32 = 1024u;
// The share of the sun a point of a lone model gets: its shadow softens with
// the distance to what casts it. `debug.z` is half the side of what the
// shadow map covers, `debug.w` its depth, both in world units.
// Hair, drawn many times over, takes fewer samples of a shadow of one softness.
fn model_sun(world: vec3<f32>, normal: vec3<f32>, frag_xy: vec2<f32>, is_hair: bool) -> f32 {
    let lift = select(0.0, 0.0006 * u.debug.w, is_hair);
    let side = 2.0 * u.debug.z;
    let texel = side / f32(SUN_MAP_SIDE);
    let ndotl = clamp(dot(normal, u.light.xyz), 0.0, 1.0);
    let p = world + normal * (texel * (1.0 + 2.0 * sqrt(1.0 - ndotl * ndotl)) + lift) + u.light.xyz * texel;
    let clip = u.sun_clip[0] * vec4<f32>(p, 1.0);
    let uv = clip.xy * vec2<f32>(0.5, -0.5) + 0.5;
    let edge = max(abs(uv.x - 0.5), abs(uv.y - 0.5));
    if (edge >= 0.495) { return 1.0; }
    let widest = 0.004 * u.debug.w;
    // Another turn for each pass of a still picture (`Gpu::pass`).
    let turn = (fract(52.9829189 * fract(dot(frag_xy, vec2<f32>(0.06711056, 0.00583715)))) + u.isolate_max.w * 0.618034) * 6.2831853;
    if (is_hair) {
        var lit = 0.0;
        for (var k = 0; k < 3; k = k + 1) {
            let a = turn + f32(k) * 2.0943951;
            lit += textureSampleCompareLevel(sun_depth, sun_sampler, uv + vec2<f32>(cos(a), sin(a)) * max(widest * 0.3, texel) / side, 0, clip.z);
        }
        return lit / 3.0;
    }
    var above = 0.0;
    var found = 0.0;
    for (var k = 0; k < 8; k = k + 1) {
        let a = turn + f32(k) * 2.3999632;
        let o = vec2<f32>(cos(a), sin(a)) * sqrt((f32(k) + 0.5) / 8.0) * widest / side;
        let z = textureLoad(sun_depth, clamp(vec2<i32>((uv + o) * f32(SUN_MAP_SIDE)), vec2<i32>(0), vec2<i32>(i32(SUN_MAP_SIDE) - 1)), 0, 0);
        // Reached aside, a surface facing the light aslant is not over itself.
        let gap = (clip.z - z) * u.debug.w - length(o) * side * 0.5;
        if (gap > 0.0) { above += gap; found += 1.0; }
    }
    let reach = clamp(above / max(found, 1.0) * 0.07, texel * 1.2, widest);
    var lit = 0.0;
    for (var k = 0; k < 16; k = k + 1) {
        let a = turn + f32(k) * 2.3999632;
        let o = vec2<f32>(cos(a), sin(a)) * sqrt((f32(k) + 0.5) / 16.0) * reach;
        lit += textureSampleCompareLevel(sun_depth, sun_sampler, uv + o / side, 0, clip.z - length(o) * 0.5 / u.debug.w);
    }
    return mix(lit / 16.0, 1.0, smoothstep(0.45, 0.495, edge));
}

fn filmic(x: vec3<f32>) -> vec3<f32> {
    return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn is_horizon_clipped(world: vec3<f32>) -> bool {
    let mask = bitcast<u32>(u.horizon_clip.w);
    if (mask == 0u) {
        return false;
    }
    let tile_side = max(f32(u.horizon_clip.z), 1.0);
    let tx = i32(floor(world.x / tile_side)) - u.horizon_clip.x;
    let ty = i32(floor(world.y / tile_side)) - u.horizon_clip.y;
    if (tx >= -2 && tx <= 2 && ty >= -2 && ty <= 2) {
        let bit = u32((ty + 2) * 5 + (tx + 2));
        return (mask & (1u << bit)) != 0u;
    }
    return false;
}

fn rotate_turns(v: vec2<f32>, turns: f32) -> vec2<f32> {
    let angle = fract(turns) * 6.2831853;
    let s = sin(angle);
    let c = cos(angle);
    return vec2<f32>(c * v.x - s * v.y, s * v.x + c * v.y);
}

// What the standard deferred pass takes from the detail mask and atlas:
// the detail slope (xy) and value (z, 0.5 is neutral), and the vertex
// colour's weight (w) and its cut toward the material colour (returned
// apart by `detail_vertex_cut`).
fn detail_sample(uv: vec2<f32>, tx: vec2<f32>, ty: vec2<f32>) -> vec4<f32> {
    let m = textureSampleGrad(layer3, smp, uv, tx, ty);
    var slope = vec2<f32>(0.0);
    var value = 0.5;
    let on = !(detail.a.y == 24.0 && detail.a.z == 24.0);
    if (on) {
        let intensity = select(m.r, detail.a.w, detail.a.w >= 0.0);
        let turns = detail.b.y / 360.0;
        let duv = rotate_turns(uv, turns) * detail.a.yz;
        let gx = rotate_turns(tx, turns) * detail.a.yz;
        let gy = rotate_turns(ty, turns) * detail.a.yz;
        var layer = i32(detail.b.x);
        if (detail.b.x < 0.0) {
            let shift = min(u32(m.g * 16.0), 15u) * 2u;
            layer = i32(((detail.levels.x >> shift) & 3u)
                | (((detail.levels.y >> shift) & 3u) << 2u)
                | (((detail.levels.z >> shift) & 3u) << 4u));
        }
        layer = clamp(layer, 0, i32(textureNumLayers(detail_atlas)) - 1);
        let d = textureSampleGrad(detail_atlas, smp, duv, layer, gx, gy).rgb;
        slope = (d.rg * 2.0 - 1.0) * detail.a.x * intensity;
        value = (d.b - 0.5) * intensity + 0.5;
    }
    let weight = 1.0 - detail.c.z * (1.0 - m.a);
    return vec4<f32>(slope, value, weight);
}

fn smooth01(x: f32) -> f32 {
    let t = clamp(x, 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn perturb_normal(
    n: vec3<f32>,
    rg: vec2<f32>,
    px: vec3<f32>,
    py: vec3<f32>,
    tx: vec2<f32>,
    ty: vec2<f32>,
) -> vec3<f32> {
    let determinant = tx.x * ty.y - tx.y * ty.x;
    let raw_t = (px * ty.y - py * tx.y) * sign(determinant);
    let raw_b = (py * tx.x - px * ty.x) * sign(determinant);
    let tangent = raw_t - n * dot(n, raw_t);
    let tangent_length = length(tangent);
    if (abs(determinant) > 1e-12 && tangent_length > 1e-10) {
        let t = tangent / tangent_length;
        let b = cross(n, t);
        let handedness = select(-1.0, 1.0, dot(b, raw_b) >= 0.0);
        let z = sqrt(max(0.0, 1.0 - dot(rg, rg)));
        return normalize(t * rg.x + b * (rg.y * handedness) + n * z);
    }
    return n;
}

fn sample_sky_env(dir: vec3<f32>, roughness: f32, skylight: vec3<f32>) -> vec3<f32> {
    let horizon = u.fog_color.rgb * 0.78;
    let zenith = u.sky_zenith.rgb * 1.05;
    let ground = max(hemisphere_skylight(vec3<f32>(0.0, 0.0, -1.0)), vec3<f32>(0.06, 0.07, 0.08));
    let upper = mix(horizon, zenith, smoothstep(0.0, 0.55, dir.z));
    let sharp = mix(upper, ground, smoothstep(0.05, 0.35, -dir.z));
    return mix(sharp, skylight, roughness * roughness);
}

// What a vehicle mirrors in the model preview: a dark floor, a dim room,
// a soft box overhead and a strip along either side. Rough surfaces see
// their edges blurred.
fn vehicle_studio(dir: vec3<f32>, roughness: f32) -> vec3<f32> {
    let blur = 0.04 + roughness * 0.6;
    let room = mix(vec3<f32>(0.025, 0.025, 0.028), vec3<f32>(0.16, 0.17, 0.19), smoothstep(-blur, 0.25 + blur, dir.z));
    let top = smoothstep(0.80 - blur, 0.80 + blur, dir.z);
    let strip = smoothstep(0.10 - blur, 0.10 + blur, dir.z) * (1.0 - smoothstep(0.34 - blur, 0.34 + blur, dir.z));
    let side = smoothstep(0.35 - blur, 0.75 + blur, abs(dir.x));
    // Spread wider, the same light is dimmer.
    return room + (vec3<f32>(1.5, 1.52, 1.56) * top + vec3<f32>(0.75, 0.78, 0.82) * strip * side) / (1.0 + 2.0 * roughness);
}

fn ggx_specular(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, roughness: f32, f0: vec3<f32>) -> vec3<f32> {
    let ndotl = max(dot(n, l), 0.0);
    if (ndotl <= 0.0) { return vec3<f32>(0.0); }
    let ndotv = max(dot(n, v), 0.001);
    let h = normalize(v + l);
    let ndoth = max(dot(n, h), 0.0);
    let vdoth = max(dot(v, h), 0.0);
    let a = roughness * roughness;
    let a2 = a * a;
    let denom = ndoth * ndoth * (a2 - 1.0) + 1.0;
    // Matches the un-normalized Lambertian diffuse convention (multiplied by PI).
    let d_pi = a2 / max(denom * denom, 1e-5);
    let k = (roughness + 1.0) * (roughness + 1.0) * 0.125;
    let gv = ndotv / (ndotv * (1.0 - k) + k);
    let gl = ndotl / (ndotl * (1.0 - k) + k);
    let fresnel = f0 + (1.0 - f0) * pow(1.0 - vdoth, 5.0);
    let spec = (d_pi * gv * gl) * fresnel / max(4.0 * ndotv * ndotl, 0.001);
    return min(spec, vec3<f32>(6.0)) * ndotl;
}

fn hemisphere_skylight(n: vec3<f32>) -> vec3<f32> {
    if (u.sun_params.z < 0.0) {
        // Timecycle lighting: the sky's mean radiance from above, light
        // bounced off ground of albedo 0.2 from below.
        let sky = u.sky_ambient.rgb;
        let ground = (u.sun_color.rgb * max(u.light.z, 0.0) + sky) * 0.2;
        return mix(ground, sky, n.z * 0.5 + 0.5);
    }
    let dusk = smoothstep(1.5, 3.0, u.sun_params.z);
    let g = mix(vec3<f32>(0.18, 0.17, 0.16), vec3<f32>(0.10, 0.09, 0.12), dusk);
    let s = mix(vec3<f32>(0.38, 0.46, 0.60), vec3<f32>(0.16, 0.20, 0.36), dusk);
    return mix(g, s, n.z * 0.5 + 0.5);
}

fn distance_haze(world: vec3<f32>) -> f32 {
    let distance = length(world.xy - u.camera_position.xy);
    let weather = clamp(u.env_params.x, 0.0, 2.0);
    let far = max(u.sun_color.w, 378.0);
    if (u.fog_params.w > 0.5 && u.fog_params.x > 0.0) {
        // Analytical exponential height fog from the timecycle's `local_atmosphere_fog_*`.
        let dist3 = length(world - u.camera_position.xyz);
        let h0 = u.fog_params.y;
        let falloff = max(u.fog_params.z, 1.0);
        let a0 = max(u.camera_position.z - h0, 0.0) / falloff;
        let a1 = max(world.z - h0, 0.0) / falloff;
        let da = a1 - a0;
        var avg_scale = exp(-0.5 * (a0 + a1));
        if (abs(da) > 1e-3) {
            avg_scale = (exp(-a0) - exp(-a1)) / da;
        }
        let tau = u.fog_params.x * avg_scale * dist3;
        let height_fog = 1.0 - exp(-tau);
        let far_cap = select(smoothstep(far * 0.72, far, distance) * 0.92, smoothstep(far * 0.65, far, distance), far <= 1000.0);
        return clamp(max(height_fog, far_cap), 0.0, 0.94) * u.fog_color.w;
    }
    var base = 0.0;
    if (far > 1000.0) {
        // Gentle exponential aerial perspective for long 10+ km horizons so 1-6 km
        // skyline buildings stay crisp while smoothly dissolving into the far horizon.
        let near = mix(360.0, 150.0, weather * 0.5);
        let d = max(distance - near, 0.0);
        let k = mix(2.35, 3.6, weather * 0.5) / max(far - near, 1.0);
        let exp_haze = 1.0 - exp(-d * k);
        let far_cap = smoothstep(far * 0.72, far, distance);
        base = max(exp_haze, far_cap * 0.92);
    } else {
        let near = mix(240.0, 115.0, weather * 0.5);
        base = smoothstep(near, far, distance);
    }
    let overcast_haze = weather * 0.12 * smoothstep(45.0, 320.0, distance);
    return clamp(base + overcast_haze, 0.0, 0.94) * u.fog_color.w;
}

struct Cloth {
    albedo: vec3<f32>,
    roughness: f32,
    metalness: f32,
    // the threads' normal, along the garment's U and V
    slope: vec2<f32>,
}

// Threads are read a mip sharper than the screen has pixels for: a whole
// garment's weave would be gone, where it shows in the game (which draws at a
// lower resolution and puts its frames together).
const CLOTH_SHARPNESS: f32 = 0.5;
// Lit realistically, their relief and the yarns are as sharp as a photo of the
// game measures. The threads' tone is not: it would only draw moiré.
const REALISTIC_CLOTH_SHARPNESS: f32 = 0.28;

// A cloth texture under a UV transform given by its rows; none is `without`.
fn cloth_texture(row_u: vec4<f32>, row_v: vec4<f32>, layer: f32, uv: vec2<f32>, tx: vec2<f32>, ty: vec2<f32>, sharpness: f32, without: vec4<f32>) -> vec4<f32> {
    if (layer < 0.0) {
        return without;
    }
    let at = vec2<f32>(dot(row_u.xyz, vec3<f32>(uv, 1.0)), dot(row_v.xyz, vec3<f32>(uv, 1.0)));
    let dx = vec2<f32>(dot(row_u.xy, tx), dot(row_v.xy, tx));
    let dy = vec2<f32>(dot(row_u.xy, ty), dot(row_v.xy, ty));
    return textureSampleGrad(layer_masks, smp, at, i32(layer), dx * sharpness, dy * sharpness);
}

// The shade of a colour the threads' tone picks: from a tenth as bright,
// through the colour itself, to a pale one (`palettes::tones`).
fn cloth_tone(c: vec3<f32>, tone: f32) -> vec3<f32> {
    let value = max(c.r, max(c.g, c.b));
    let pale = (0.55 * value + 0.45) * (1.0 - 0.55 * (1.0 - c / max(value, 1e-6)));
    return select(mix(c, pale, 2.0 * tone - 1.0), mix(0.1 * c, c, 2.0 * tone), tone < 0.5);
}

// The game's `ped_standard_muv`: the ID map's region, its colour in the tone
// of its cloth's threads, and the yarns of other colours, or the print, over
// it.
// `own` is the garment's own detail texture, none where its A is 0.
fn garment_cloth(uv: vec2<f32>, tx: vec2<f32>, ty: vec2<f32>, own_detail: vec4<f32>) -> Cloth {
    // Region numbers must not be filtered: read the nearest texel.
    let size = vec2<i32>(textureDimensions(garment_id, 0));
    let at = clamp(vec2<i32>(floor(fract(uv) * vec2<f32>(size))), vec2<i32>(0), size - 1);
    let r = 24u * min(7u, u32(63.0 * textureLoad(garment_id, at, 0).r));
    let u_row = garment_regions[r];
    let v_row = garment_regions[r + 1u];
    let how = garment_regions[r + 2u];
    let sharpness = select(CLOTH_SHARPNESS, REALISTIC_CLOTH_SHARPNESS, u.debug.y > 0.5);
    let threads = cloth_texture(u_row, v_row, u_row.w, uv, tx, ty, CLOTH_SHARPNESS, vec4<f32>(0.85, 0.5, 0.0, 1.0));
    let bump = cloth_texture(u_row, v_row, v_row.w, uv, tx, ty, sharpness, vec4<f32>(0.5)).rg * 2.0 - 1.0;
    let tone = threads.g;
    let own = garment_regions[r + 3u];
    var colour = mix(vec3<f32>(tone), cloth_tone(own.rgb, tone), own.a);
    if (how.z > 0.5) {
        let amount = garment_regions[r + 4u].a;
        let print = cloth_texture(garment_regions[r + 8u], garment_regions[r + 9u], garment_regions[r + 8u].w, uv, tx, ty, 1.0, vec4<f32>(0.0));
        let ink = srgb_to_linear(print.rgb);
        // The threads' tone overlaid with the picture.
        let over = select(1.0 - 2.0 * (1.0 - tone) * (1.0 - ink), 2.0 * tone * ink, tone < 0.5);
        colour = mix(colour, over, clamp(print.a * amount, 0.0, 1.0));
    } else {
        let washed = garment_regions[r + 18u];
        let wash = select(0.0, clamp(own_detail.r * garment_regions[r + 16u].w, 0.0, 1.0), own_detail.a > 0.0 && washed.a > 0.0);
        var faded = mix(vec3<f32>(tone), cloth_tone(washed.rgb, tone), washed.a);
        for (var k = 0u; k < 4u; k++) {
            let yarn = garment_regions[r + 4u + k];
            let row = garment_regions[r + 8u + 2u * k];
            if (yarn.a == 0.0 || row.w < 0.0) {
                continue;
            }
            let other = garment_regions[r + 9u + 2u * k];
            let mask = cloth_texture(row, other, row.w, uv, tx, ty, sharpness, vec4<f32>(0.0)).r;
            let shown = select(mask, 1.0 - mask, other.w > 0.5);
            colour = mix(colour, cloth_tone(yarn.rgb, tone), yarn.a * shown);
            let pale = garment_regions[r + 19u + k];
            faded = mix(faded, cloth_tone(pale.rgb, tone), pale.a * shown);
        }
        colour = mix(colour, faded, wash);
    }
    if (own_detail.a > 0.0) {
        let seams = garment_regions[r + 16u];
        let mottle = garment_regions[r + 17u];
        let g = own_detail.g;
        let cut = 0.5 * pow(2.0 * min(g, 1.0 - g), seams.y);
        let level = srgb_to_linear(vec3<f32>(select(1.0 - cut, cut, g < 0.5))).r;
        let over = select(1.0 - (1.0 - colour) * (1.0 - level) / max(1.0 - seams.z, 1e-4), colour * level / max(seams.z, 1e-4), colour < vec3<f32>(seams.z));
        colour = mix(colour, over, seams.x);
        colour = mix(colour, clamp(colour + 2.0 * (own_detail.b - mottle.y), vec3<f32>(0.0), vec3<f32>(1.0)), mottle.x);
    }
    // The normal map lies turned as its UVs are.
    let along_u = u_row.xy / max(length(u_row.xy), 1e-6);
    let along_v = v_row.xy / max(length(v_row.xy), 1e-6);
    let slope = (along_u * bump.x + along_v * bump.y) * how.x;
    return Cloth(max(colour, vec3<f32>(0.0)), clamp(threads.r * how.y, 0.04, 1.0), select(how.w, threads.b, how.w < 0.0), slope);
}

// The direction to the camera. `camera_position` is only where it is in
// flight; the projection tells it around a model too (the point of w 0).
fn to_eye(world: vec3<f32>) -> vec3<f32> {
    let eye = u.inv_mvp * vec4<f32>(0.0, 0.0, 1.0, 0.0);
    return normalize(eye.xyz / eye.w - world);
}

fn shaded(i: VOut, front: bool, cutout_cutoff: f32) -> vec4<f32> {
    if (u.isolate_min.w > 0.5 && (any(i.world < u.isolate_min.xyz) || any(i.world > u.isolate_max.xyz))) { discard; }
    let geom_n = normalize(i.n);
    // Geometry seen from behind (single-sided planes) is lit as its front.
    let face_n = select(-geom_n, geom_n, front);
    if (u.debug.x > 0.5) {
        // A debug view: the value itself, as the picture should show it.
        var shown = vec3<f32>(0.0);
        if (u.debug.x < 1.5) {
            shown = face_n * 0.5 + 0.5;
        } else if (u.debug.x < 2.5) {
            return vec4<f32>(i.tint, 1.0);
        } else if (u.debug.x < 3.5) {
            let cell = vec2<i32>(floor(i.uv * 8.0));
            let shade = select(0.62, 1.0, ((cell.x + cell.y) & 1) == 0);
            shown = vec3<f32>(fract(i.uv), 0.30) * shade;
        } else {
            // The fill that hides the edges behind it.
            shown = vec3<f32>(0.075, 0.082, 0.10) + 0.05 * max(dot(face_n, normalize(vec3<f32>(0.3, 0.5, 0.8))), 0.0);
        }
        return vec4<f32>(srgb_to_linear(shown), 1.0);
    }
    var n = face_n;
    let px = dpdx(i.world);
    let py = dpdy(i.world);
    let tx = dpdx(i.uv);
    let ty = dpdy(i.uv);
    let ltx = dpdx(i.lookup_uv);
    let lty = dpdy(i.lookup_uv);

    let to_cam = u.camera_position.xyz - i.world;
    let cam_dist_sq = dot(to_cam, to_cam);

    var alpha = 1.0;
    var dirt_amount = 0.0;
    var dirt_color = vec3<f32>(0.0);
    var albedo = tint.rgb;
    var vertex_color = i.tint;
    var roughness = 0.80;
    var spec_f0 = 0.04;
    var metalness = 0.0;
    var surface_ao = 1.0;
    var sss = 0.0;

    var cloth = Cloth(vec3<f32>(0.0), 1.0, 0.0, vec2<f32>(0.0));
    if (tint.w == 2.0 || tint.w == 5.0) {
        // The lookup's (or the vertex's) R, G and B weigh layers 0 to 2,
        // what they leave layer 3.
        let lookup = textureSampleGrad(layer_lookup, smp, i.lookup_uv, ltx, lty).rgb;
        let mixed = mix(lookup, i.weights.rgb, i.weights.a);
        var weights = vec4<f32>(clamp(mixed, vec3<f32>(0.0), vec3<f32>(1.0)), clamp(1.0 - dot(mixed, vec3<f32>(1.0)), 0.0, 1.0));
        var layer_rough = vec4<f32>(0.84);
        if (detail.k.x > 0.5) {
            // Height blend: each layer's mask height raises its weight, the
            // weights sharpen against the highest.
            let m0 = textureSampleGrad(layer_masks, smp, i.uv, 0, tx, ty);
            let m1 = textureSampleGrad(layer_masks, smp, i.uv, 1, tx, ty);
            let m2 = textureSampleGrad(layer_masks, smp, i.uv, 2, tx, ty);
            let m3 = textureSampleGrad(layer_masks, smp, i.uv, 3, tx, ty);
            let heights = vec4<f32>(m0.b, m1.b, m2.b, m3.b);
            let h = clamp(max(vec4<f32>(0.01), (heights - detail.h) * detail.i) * weights, vec4<f32>(0.0), vec4<f32>(1.0));
            let highest = max(max(max(h.x, h.y), max(h.z, h.w)), 1e-4);
            let p = exp2(log2(max(h / highest, vec4<f32>(1e-20))) * detail.j) - 0.001;
            weights = clamp(p / max(dot(p, vec4<f32>(1.0)) - 0.001, 1e-4), vec4<f32>(0.0), vec4<f32>(1.0));
            layer_rough = vec4<f32>(m0.g, m1.g, m2.g, m3.g);
        }
        let total_w = max(dot(weights, vec4<f32>(1.0)), 0.001);
        albedo = (
            textureSampleGrad(tex, smp, i.uv, tx, ty).rgb * weights.x
            + textureSampleGrad(layer1, smp, i.uv, tx, ty).rgb * weights.y
            + textureSampleGrad(layer2, smp, i.uv, tx, ty).rgb * weights.z
            + textureSampleGrad(layer3, smp, i.uv, tx, ty).rgb * weights.w
        ) / total_w;
        vertex_color = vec3<f32>(1.0);
        roughness = dot(weights, layer_rough) / total_w;
        spec_f0 = 0.032;
        if (tint.w == 5.0 && cam_dist_sq < 25600.0) {
            let n0 = textureSampleGrad(tnorm0, smp, i.uv, tx, ty).rg * 2.0 - 1.0;
            let n1 = textureSampleGrad(tnorm1, smp, i.uv, tx, ty).rg * 2.0 - 1.0;
            let n2 = textureSampleGrad(tnorm2, smp, i.uv, tx, ty).rg * 2.0 - 1.0;
            let n3 = textureSampleGrad(tnorm3, smp, i.uv, tx, ty).rg * 2.0 - 1.0;
            let blended_rg = (n0 * weights.x + n1 * weights.y + n2 * weights.z + n3 * weights.w) / total_w;
            n = perturb_normal(n, blended_rg, px, py, tx, ty);
        }
    } else if (tint.w > 0.5) {
        let t = textureSampleGrad(tex, smp, i.uv, tx, ty);
        alpha = t.a;
        if (cutout_cutoff > 0.0 && u.eye.w > 0.5) {
            // Preserve foliage card coverage at mid/far range against mipmap alpha erosion.
            let cov_boost = 1.0 + smoothstep(6.0, 55.0, sqrt(cam_dist_sq)) * 0.55;
            alpha = clamp(alpha * cov_boost, 0.0, 1.0);
        }
        if (cutout_cutoff > 0.0 && alpha <= cutout_cutoff) {
            return vec4<f32>(0.0, 0.0, 0.0, alpha);
        }
        albedo = t.rgb;
        if (detail.garment.x > 0.5) {
            // Its own detail texture comes as a map of surface values does.
            var own_detail = vec4<f32>(0.0);
            if (tint.w == 4.0) {
                own_detail = vec4<f32>(textureSampleGrad(layer2, smp, i.uv, tx, ty).rgb, 1.0);
            }
            cloth = garment_cloth(i.uv, tx, ty, own_detail);
            albedo = cloth.albedo;
            roughness = cloth.roughness;
            metalness = cloth.metalness;
            vertex_color = vec3<f32>(1.0);
        }
        var detail_value = 0.5;
        // Dirt needs the second UV set, which the terrain vertex stream
        // carries and marks with weight alpha.
        if (detail.g.w > 0.5 && i.weights.a > 0.5) {
            let scale = detail.f.xy;
            let duv = vec2<f32>(scale.x * i.lookup_uv.x + detail.f.z, detail.f.w + 1.0 - scale.y * (1.0 - i.lookup_uv.y));
            let dt = textureSampleGrad(layer_lookup, smp, duv, ltx * scale, lty * scale);
            var amount = dt.a * detail.e.x;
            if (detail.e.z > 0.5) {
                amount = clamp((dt.a - 1.0 + detail.e.x) * detail.e.y, 0.0, 1.0);
            }
            dirt_amount = amount;
            dirt_color = dt.rgb;
        }
        if (tint.w == 3.0 || tint.w == 4.0) {
            var rg = textureSampleGrad(layer1, smp, i.uv, tx, ty).rg * 2.0 - 1.0;
            if (detail.b.w > 0.5) {
                let ds = detail_sample(i.uv, tx, ty);
                // The bump and detail slopes combine as the game does, then
                // the material's bumpiness scales the sum.
                rg = (rg * (1.0 - dot(rg, ds.xy) * 0.5) + ds.xy) * detail.d.w;
                detail_value = ds.z;
                albedo *= 1.0 + detail.b.z * (2.0 * clamp(ds.z, 0.0, 1.0) - 1.0);
                let weight = ds.w + detail.c.w * (smooth01(2.0 * ds.w) - ds.w);
                vertex_color = mix(vec3<f32>(1.0), vertex_color, weight);
                vertex_color = mix(vertex_color, detail.d.rgb, detail.c.w * smooth01(2.0 * ds.w - 1.0));
            }
            n = perturb_normal(n, rg + cloth.slope, px, py, tx, ty);
        } else if (detail.garment.x > 0.5) {
            n = perturb_normal(n, cloth.slope, px, py, tx, ty);
        }
        if (tint.w == 4.0 && detail.garment.x < 0.5) {
            let pbr = textureSampleGrad(layer2, smp, i.uv, tx, ty);
            // The game's deferred pass reads only RG of speculartex:
            // R is metalness, G is roughness. Dielectric F0 stays 0.04.
            // Detail roughens where its value is low and smooths where high.
            let rough = pbr.g + detail.c.x * clamp(1.0 - 2.0 * detail_value, 0.0, 1.0)
                + 0.5 * detail.c.y * clamp(2.0 * detail_value - 1.0, 0.0, 1.0);
            roughness = clamp(rough + detail.g.x * dirt_amount, 0.04, 1.0);
            if (cutout_cutoff > 0.0) {
                sss = pbr.r;
            } else {
                metalness = clamp(pbr.r - detail.g.y * dirt_amount, 0.0, 1.0);
            }
            if (detail.surface_specular.w > 0.5) {
                metalness = mix(detail.surface.x, detail.surface.y, pbr.r);
                roughness = clamp(mix(detail.surface.z, detail.surface.w, pbr.g), 0.04, 1.0);
                surface_ao = pbr.b;
            }
        }
    }
    // A hair strand of a known fibre is as rough as that fibre.
    let fibre_roughness = select(0.0, i.weights.y, detail.k.w > 0.5);
    if (fibre_roughness > 0.0) {
        roughness = fibre_roughness;
    }

    var base_color = albedo * vertex_color;
    if (dirt_amount > 0.0) {
        let weight = detail.e.w * dirt_amount;
        var c = dirt_color;
        if (detail.g.z > 0.5) {
            // Overlay the dirt on the base, desaturated as much as it is dirty.
            let base = mix(base_color, vec3<f32>(dot(base_color, vec3<f32>(0.2126, 0.7152, 0.0722))), weight);
            c = select(1.0 - 2.0 * (1.0 - c) * (1.0 - base), 2.0 * c * base, c < vec3<f32>(0.5));
        }
        base_color = mix(base_color, c, weight);
    }
    // A vehicle's occlusion is its mask's alone.
    let ao = select(mix(0.28, 1.0, clamp(i.ao, 0.0, 1.0)), surface_ao, detail.surface_specular.w > 0.5);
    var c: vec3<f32>;
    if (u.eye.w > 0.5) {
        let is_foliage = cutout_cutoff > 0.0;
        let l = normalize(u.light.xyz);
        let v = normalize(select(vec3<f32>(0.0, 0.0, 1.0), to_cam, cam_dist_sq > 1e-6));
        // Soften per-card foliage normals toward the canopy/sky axis so adjacent
        // leaves and grass blades blend into a cohesive, dense volume.
        let shade_n = select(n, normalize(mix(n, vec3<f32>(0.0, 0.0, 1.0), 0.48)), is_foliage);
        let ndotl_raw = max(dot(shade_n, l), 0.0);
        let ndotl = select(ndotl_raw, clamp((dot(shade_n, l) + 0.22) / 1.22, 0.0, 1.0), is_foliage);
        let ndotv = max(dot(n, v), 0.001);
        let sun_vis = sun_visibility(i.world, face_n, i.pos.xy);
        let sun_color = u.sun_color.rgb * sun_vis;
        let skylight = hemisphere_skylight(shade_n);

        let smoothness = 1.0 - roughness;
        let f0 = mix(vec3<f32>(spec_f0), base_color, metalness);
        let f_env = f0 + (max(vec3<f32>(smoothness), f0) - f0) * pow(1.0 - ndotv, 5.0);
        let ibl_weight = mix(smoothness * smoothness, smoothness * 0.85, metalness);
        let kd = (1.0 - f_env * ibl_weight) * (1.0 - metalness);

        let diffuse_direct = kd * base_color * ndotl * sun_color;
        let spec_direct = ggx_specular(n, v, l, roughness, f0) * sun_color * select(1.0, 0.45, is_foliage);
        let ambient_diff = skylight * ao * kd * base_color;
        let refl = reflect(-v, n);
        let env_spec = sample_sky_env(refl, roughness, skylight) * f_env * ao * ibl_weight;

        var sss_light = vec3<f32>(0.0);
        if (is_foliage) {
            let foliage_sss = max(sss, 0.24);
            let back = pow(max(dot(v, -l), 0.0), 3.0);
            let wrap = max(dot(-shade_n, l) * 0.5 + 0.5, 0.0);
            let foliage_vis = mix(0.12, 1.0, sun_vis);
            let sss_tint = base_color * vec3<f32>(1.12, 1.10, 0.68);
            sss_light = sss_tint * u.sun_color.rgb * (back * 0.36 + wrap * 0.12) * foliage_sss * foliage_vis * ao;
        }
        var local_light = vec3<f32>(0.0);
        for (var li = 0; li < 24; li = li + 1) {
            let lp = u.local_lights[li];
            if (lp.w <= 0.0) {
                break;
            }
            let to_light = lp.xyz - i.world;
            let d2 = dot(to_light, to_light);
            let r2 = lp.w * lp.w;
            if (d2 < r2 && d2 > 1e-5) {
                let d = sqrt(d2);
                let norm_d = d / lp.w;
                let window = pow(max(1.0 - norm_d * norm_d, 0.0), 2.0);
                let att = window / (1.0 + 0.35 * d2);
                let l_dir = to_light / d;
                let ld = u.local_light_dirs[li];
                var spot = 1.0;
                if (ld.w > -1.5) {
                    let cos_theta = dot(-l_dir, ld.xyz);
                    let cos_inner = mix(ld.w, 1.0, 0.35);
                    spot = smoothstep(ld.w, cos_inner, cos_theta);
                }
                if (spot > 1e-4) {
                    let l_ndotl = max(dot(shade_n, l_dir), 0.0);
                    let lc = u.local_light_colors[li];
                    let radiance = lc.rgb * (lc.w * att * spot);
                    let l_diff = kd * base_color * l_ndotl;
                    let l_spec = ggx_specular(n, v, l_dir, roughness, f0) * select(1.0, 0.35, is_foliage);
                    local_light += (l_diff + l_spec) * radiance;
                }
            }
        }
        c = ambient_diff + env_spec + diffuse_direct + spec_direct + sss_light + local_light;
    } else {
        // Studio PBR lighting for Model Preview (key + fill + studio IBL + automotive clearcoat).
        let is_character = detail.k.z > 0.5;
        let is_hair = detail.k.w > 0.5;
        let skin_sss = clamp(detail.k.y, 0.0, 1.0);
        let is_skin = is_character && skin_sss > 0.1;
        let eff_metalness = select(metalness, select(metalness, 0.0, metalness < 0.45), is_character);
        // Cloth/fabric stays matte (~0.88), skin stays natural matte-satin (~0.64+), hair stays soft (~0.88).
        let char_min_rough = select(select(0.88, 0.64, is_skin), 0.88, is_hair);
        let eff_roughness = select(roughness, max(roughness, char_min_rough), is_character);
        let eff_f0 = select(spec_f0, select(0.024, 0.028, is_skin), is_character);
        // The base colour is the data's, root to tip: nothing is added to it here.
        var strand_base = base_color;
        // Ped cloth (`0xd5ed50f4`) carries its palette preset's tileable fabric weave (`0xd2b598e5`, R channel) in `layer3`.
        // A garment drawn by region has its fabric in its albedo already.
        let is_garment = detail.garment.x > 0.5;
        let is_cloth_weave = is_character && !is_skin && !is_hair && ((detail.b.w < 0.5 && detail.a.y > 0.5) || is_garment);
        if (is_cloth_weave && !is_garment) {
            let wuv = i.uv * detail.a.yz;
            let uv_foot = max(length(tx * detail.a.y), length(ty * detail.a.z));
            // `uv_foot` is the pixel's footprint in weave tiles (256 texels): the
            // weave is gone before its threads shrink to a pixel, where the
            // derivative bump below only draws moiré.
            let weave_fade = 1.0 - smoothstep(0.0015, 0.005, uv_foot);
            if (weave_fade > 0.01) {
                let weave = textureSampleGrad(layer3, smp, wuv, tx * detail.a.y, ty * detail.a.z);
                let h = weave.r;
                // Thread/rib contrast on albedo + micro-bump from weave height derivatives, faded cleanly at distance.
                let albedo_mod = mix(1.0, clamp(0.84 + h * 0.32, 0.78, 1.16), weave_fade);
                strand_base *= albedo_mod;
                let gx = dpdx(h) * 2.2 * weave_fade;
                let gy = dpdy(h) * 2.2 * weave_fade;
                n = perturb_normal(n, clamp(vec2<f32>(gx, gy), vec2<f32>(-0.42), vec2<f32>(0.42)), px, py, tx, ty);
            }
        }
        let v = to_eye(i.world);
        let l_key = normalize(u.light.xyz);
        let l_fill = normalize(u.eye.xyz);
        let ndotv = max(dot(n, v), 0.001);
        var f0 = mix(vec3<f32>(eff_f0), strand_base, eff_metalness);
        var kd = (vec3<f32>(1.0) - f0) * (1.0 - eff_metalness);
        // A vehicle's specular colour replaces both, as its shaders do.
        if (detail.surface_specular.w > 2.5) {
            let own = textureSampleGrad(garment_id, smp, i.uv, tx, ty);
            f0 = f0 * (1.0 - own.a) + own.rgb;
            kd = mix(kd, vec3<f32>(1.0 - max(f0.r, max(f0.g, f0.b))), own.a);
        } else if (detail.surface_specular.w > 1.5) {
            f0 = detail.surface_specular.rgb;
            kd = vec3<f32>(1.0 - max(f0.r, max(f0.g, f0.b)));
        }
        let key_ndotl = max(dot(n, l_key), 0.0);
        let fill_ndotl = max(dot(n, l_fill), 0.0);
        let hemi = mix(vec3<f32>(0.11, 0.11, 0.12), vec3<f32>(0.32, 0.34, 0.38), n.z * 0.5 + 0.5);
        let refl = reflect(-v, n);
        let studio_up = smoothstep(-0.15, 0.85, refl.z);
        let studio_band = exp(-abs(refl.z - 0.18) * 6.0) * 0.55;
        let is_vehicle = detail.surface_specular.w > 0.5;
        var studio_env = mix(
            mix(vec3<f32>(0.08, 0.08, 0.09), vec3<f32>(0.42, 0.44, 0.48), studio_up) + vec3<f32>(studio_band),
            hemi,
            eff_roughness * eff_roughness,
        );
        if (is_vehicle) {
            studio_env = vehicle_studio(refl, eff_roughness);
        }
        let fresnel_env = f0 + (max(vec3<f32>(1.0 - eff_roughness), f0) - f0) * pow(1.0 - ndotv, 5.0);
        // A vehicle's lights leave its white paint short of clipping.
        let light_scale = select(1.0, 0.62, is_vehicle);
        let diff = kd * strand_base * light_scale * (hemi * ao + key_ndotl * vec3<f32>(1.05, 1.02, 0.98) + fill_ndotl * vec3<f32>(0.36, 0.40, 0.46));
        var sss_scatter = vec3<f32>(0.0);
        if (skin_sss > 0.05) {
            let wrap = skin_sss * 0.52;
            let wrap_key = clamp((dot(n, l_key) + wrap) / (1.0 + wrap), 0.0, 1.0);
            let sss_band = max(wrap_key - key_ndotl, 0.0);
            let rim_sss = pow(1.0 - ndotv, 3.0) * (0.12 + 0.25 * wrap_key) * skin_sss;
            sss_scatter = strand_base * vec3<f32>(1.0, 0.38, 0.24) * (sss_band * skin_sss * 0.60 + rim_sss * 0.35);
        }
        let spec_scale = select(1.0, select(select(0.18, 0.22, is_skin), 0.08, is_hair), is_character);
        let env_scale = select(1.0, select(select(0.18, 0.22, is_skin), 0.06, is_hair), is_character);
        let spec_key = ggx_specular(n, v, l_key, eff_roughness, f0) * vec3<f32>(1.45, 1.40, 1.32) * spec_scale;
        let spec_fill = ggx_specular(n, v, l_fill, max(eff_roughness, 0.22), f0) * vec3<f32>(0.45, 0.50, 0.58) * spec_scale * select(1.0, 0.0, is_vehicle);
        // Kajiya-Kay / Marschner-inspired dual-lobe anisotropic hair sheen + backlit rim transmission.
        var hair_sheen = vec3<f32>(0.0);
        var hair_glint = 0.0;
        var hair_colour_sheen = vec3<f32>(0.0);
        if (is_hair) {
            // Reconstruct world-space strand tangent (root->tip along uv.y) from screen-space derivatives.
            let det = tx.x * ty.y - tx.y * ty.x;
            let raw_b = (py * tx.x - px * ty.x) * select(-1.0, 1.0, det >= 0.0);
            let b_len = length(raw_b);
            let known = length(i.strand);
            let strand_t = select(select(normalize(cross(n, vec3<f32>(1.0, 0.0, 0.0))), raw_b / max(b_len, 1e-6), b_len > 1e-8), i.strand / max(known, 1e-6), known > 0.1);
            let h_vec = normalize(v + l_key);
            // Primary lobe (R): shifted toward root, crisp neutral-warm anisotropic highlight along locks.
            let t_r = normalize(strand_t - 0.08 * n);
            let tdoth_r = dot(t_r, h_vec);
            let sin_r = sqrt(max(1.0 - tdoth_r * tdoth_r, 0.0));
            // A known fibre's roughness sets how broad its lobes are (a
            // lobe of width b is about pow(sin, 2 / b^2)), keeping the light
            // they reflect; else they are those of a medium gloss hair.
            let b_r = fibre_roughness * HAIR_LOBE_WIDTH;
            let n_r = select(48.0, 2.0 / max(b_r * b_r, 1e-3), fibre_roughness > 0.0);
            let n_trt = select(14.0, 0.5 / max(b_r * b_r, 1e-3), fibre_roughness > 0.0);
            let lobe_r = pow(sin_r, n_r) * 0.62 * sqrt(n_r / 48.0);
            // Secondary lobe (TRT): shifted toward tip, warm melanin-tinted sheen.
            let t_trt = normalize(strand_t + 0.14 * n);
            let tdoth_trt = dot(t_trt, h_vec);
            let sin_trt = sqrt(max(1.0 - tdoth_trt * tdoth_trt, 0.0));
            let lobe_trt = pow(sin_trt, n_trt) * 0.88 * sqrt(n_trt / 14.0);
            // Backlit grazing rim transmission (TT) for sunlit hair silhouette.
            let rim_tt = pow(1.0 - ndotv, 2.4) * (0.30 + 0.70 * max(dot(n, l_key) * 0.5 + 0.5, 0.0));
            let tip_w = mix(0.20, 1.0, clamp(i.uv.y, 0.0, 1.0));
            // The sheen follows the strand's colour: only the primary lobe keeps a
            // little of its own, or dark hair would turn the colour of the light.
            let warm_tint = strand_base * 0.7;
            hair_colour_sheen = warm_tint * (lobe_r + lobe_trt + rim_tt * 0.58) * tip_w * ao;
            hair_sheen = vec3<f32>(0.42, 0.37, 0.31) * lobe_r * 0.08 * tip_w * ao + hair_colour_sheen;
            // Light off a fibre's outside (Marschner's R), which keeps the
            // light's colour: most of what dark hair sends back.
            let across_l = l_key - strand_t * dot(strand_t, l_key);
            let across_v = v - strand_t * dot(strand_t, v);
            let cos_l = length(across_l);
            let around = clamp(dot(across_l, across_v) / max(cos_l * length(across_v), 1e-4), -1.0, 1.0);
            let wide = sqrt(2.0 / n_r);
            let off_peak = (0.5 * dot(strand_t, l_key + v) - 0.04) / wide;
            let bounce = 0.046 + 0.954 * pow(1.0 - sqrt(clamp(0.5 + 0.5 * dot(v, l_key), 0.0, 1.0)), 5.0);
            hair_glint = 3.1415927 * exp(-0.5 * off_peak * off_peak) / (wide * 2.5066283) * 0.25 * sqrt(0.5 + 0.5 * around) * bounce * cos_l * ao;
        }
        var env_spec = studio_env * fresnel_env * ao * env_scale;
        // Clearcoat sheen on smooth/glossy surfaces (lacquered trim), disabled on characters. A vehicle's
        // surface is already that of its lacquer.
        let coat_w = select(smoothstep(0.38, 0.10, eff_roughness) * 0.65, 0.0, is_character || is_vehicle);
        if (coat_w > 0.01) {
            let coat_f = 0.04 + 0.96 * pow(1.0 - ndotv, 5.0);
            let coat_spec = ggx_specular(n, v, l_key, 0.08, vec3<f32>(0.04)) * 1.4;
            let coat_env = (mix(vec3<f32>(0.06), vec3<f32>(0.55, 0.58, 0.64), studio_up) + vec3<f32>(studio_band * 1.3)) * coat_f;
            env_spec += (coat_spec + coat_env) * coat_w * ao;
        }
        // Soft Charlie/velvet sheen at grazing angles on cloth/fabric (matches Xbox ped cloth shader).
        var cloth_sheen = vec3<f32>(0.0);
        if (is_cloth_weave) {
            let grazing = pow(1.0 - ndotv, 3.0);
            cloth_sheen = (strand_base * 0.65 + vec3<f32>(0.08)) * grazing * (0.12 + 0.20 * key_ndotl) * ao;
        }
        c = diff + sss_scatter + hair_sheen + cloth_sheen + spec_key + spec_fill + env_spec;
        if (is_garment) {
            // White cloth nears full white without reaching it: clipped, its
            // weave and folds would be gone.
            let over = max(c - vec3<f32>(0.55), vec3<f32>(0.0));
            c = min(c, vec3<f32>(0.55)) + 0.45 * (1.0 - exp(-over / 0.45));
        }
        if (u.debug.y > 0.5) {
            // A sunny day around the model.
            let sun = vec3<f32>(2.95, 2.75, 2.45);
            let vis = model_sun(i.world, select(face_n, n, is_hair), i.pos.xy, is_hair);
            // The game lights strands by the skin they grow from, not each as
            // a fibre of its own: neighbours shade alike and blend into a mass.
            var round = n;
            if (is_hair && i.weights.z > 2.0) {
                let e = i.weights.zw - 4.0;
                let z = 1.0 - abs(e.x) - abs(e.y);
                let t = max(-z, 0.0);
                round = normalize(vec3<f32>(e - t * select(vec2<f32>(-1.0), vec2<f32>(1.0), e >= vec2<f32>(0.0)), z));
            }
            let sky = mix(vec3<f32>(0.30, 0.26, 0.22), vec3<f32>(0.56, 0.66, 0.84), smoothstep(-0.6, 0.9, round.z));
            let facing = dot(round, l_key);
            // Light leaves skin some way from where it went in, red the farthest:
            // it passes the edge of a shadow and goes round to the dark side.
            let far = vec3<f32>(0.24, 0.11, 0.07) * skin_sss;
            var through = clamp((vec3<f32>(facing) + far) / ((1.0 + far) * (1.0 + far)), vec3<f32>(0.0), vec3<f32>(1.0));
            var sun_in = mix(vec3<f32>(vis), pow(vec3<f32>(vis), vec3<f32>(0.7, 0.97, 1.05)), skin_sss);
            if (is_hair) {
                // Strands under others still get what those let through and scatter.
                through = vec3<f32>(clamp((facing + 0.45) / 1.45, 0.0, 1.0));
                sun_in = vec3<f32>(mix(0.22, 1.0, vis));
            }
            // The surface is as rough as its texture says; cloth, whose
            // shaders keep other things there, is matt.
            let rough = select(roughness, max(roughness, select(select(0.55, 0.82, is_cloth_weave), 0.36, is_skin)), is_character && !is_hair);
            let open = ao * mix(0.72, 1.0, vis);
            c = kd * strand_base * (sky * open + sun * through * sun_in + fill_ndotl * vec3<f32>(0.16, 0.17, 0.19) * ao);
            if (is_hair) {
                let lit = vis * select(1.0, clamp(facing, 0.0, 1.0), i.weights.z > 2.0);
                c += (hair_colour_sheen * 0.75 + hair_glint) * sun * lit + 0.046 * sky * ao * mix(0.4, 1.0, vis);
            } else {
                let f = vec3<f32>(f0 * select(1.0, 0.65, is_cloth_weave));
                var shine = ggx_specular(n, v, l_key, rough, f);
                if (is_skin) {
                    // The oily film over it is smoother.
                    shine = mix(shine, ggx_specular(n, v, l_key, rough * 0.62, f), 0.22);
                }
                let around = select(mix(vec3<f32>(0.20, 0.18, 0.16), vec3<f32>(0.62, 0.74, 0.95), smoothstep(-0.25, 0.7, refl.z)), studio_env * 1.4, is_vehicle);
                let edge = f + (max(vec3<f32>(1.0 - rough), f) - f) * pow(1.0 - ndotv, 5.0);
                c += shine * sun * vis + around * edge * open * select(1.0, 0.6, is_character) + cloth_sheen * mix(0.4, 1.0, vis);
            }
            // Lower for a person: white cloth would lose its weave to the curve.
            c = filmic(c * select(0.5, 0.32, is_character));
        }
    }
    if (detail.emissive.w > 0.0 && tint.w != 2.0 && tint.w != 5.0) {
        let em_tex = textureSampleGrad(tnorm0, smp, i.uv, tx, ty).rgb;
        c += em_tex * detail.emissive.rgb * detail.emissive.w;
    }

    let haze = distance_haze(i.world);
    let view_ray = normalize(select(vec3<f32>(0.0, 0.0, 1.0), i.world - u.camera_position.xyz, cam_dist_sq > 1e-6));
    let sun_scatter = pow(max(dot(view_ray, normalize(u.light.xyz)), 0.0), 8.0) * 0.14 * (1.0 - clamp(u.env_params.x * 0.4, 0.0, 0.8));
    let fog_rgb = u.fog_color.rgb + u.sun_color.rgb * sun_scatter * f32(u.eye.w > 0.5);
    return vec4<f32>(mix(c, fog_rgb, haze), alpha);
}

@fragment fn fs(i: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let c = shaded(i, front, 0.35);
    if c.a < 0.35 || is_horizon_clipped(i.world) { discard; }
    return vec4<f32>(c.rgb, 1.0);
}
@fragment fn model_sign(i: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    return shaded(i, front, 0.002);
}
@fragment fn cutout(i: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let c = shaded(i, front, 0.025);
    if c.a <= 0.025 || is_horizon_clipped(i.world) { discard; }
    return vec4<f32>(c.rgb, smoothstep(0.025, 0.50, c.a));
}
@fragment fn cutout_1x(i: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let c = shaded(i, front, 0.18);
    if is_horizon_clipped(i.world) { discard; }
    // Subtle IGN-dithered alpha fringe lets TAA resolve soft, thick foliage edges.
    let ign = fract(52.9829189 * fract(dot(i.pos.xy, vec2<f32>(0.06711056, 0.00583715))));
    if c.a < mix(0.20, 0.36, ign) { discard; }
    return vec4<f32>(c.rgb, 1.0);
}
struct HairOut {
    @location(0) color: vec4<f32>,
    @builtin(sample_mask) mask: u32,
}
// A ribbon stands for a strand thinner than itself: it covers that share
// of the pixel's samples, picked anew per pixel and depth, so strands that
// cross blend as the game's coverage-weighted strands do instead of
// stacking into an opaque sheet. One sample (no MSAA) dithers instead.
@fragment fn hair_fs(i: VOut, @builtin(front_facing) front: bool) -> HairOut {
    return hair_cover(i, front, 1.0);
}
fn hair_cover(i: VOut, front: bool, share: f32) -> HairOut {
    let along = clamp(i.uv.y, 0.0, 1.0);
    // A strand of known width covers just that; one of unknown, less.
    let cover = select(HAIR_COVER * (1.0 - 0.65 * along), 1.0, i.weights.y > 0.0) * share;
    var h = bitcast<u32>(i.pos.z) ^ (u32(i.pos.x) * 0x8da6b343u) ^ (u32(i.pos.y) * 0xd8163841u) ^ (u32(u.isolate_max.w) * 0x9e3779b9u);
    h = (h ^ (h >> 16u)) * 0x7feb352du;
    h = (h ^ (h >> 15u)) * 0x846ca68bu;
    h = h ^ (h >> 16u);
    let want = cover * 4.0 + f32(h & 0xffu) / 256.0;
    let n = min(u32(want), 4u);
    // n samples of 4, from a random first one.
    let first = (h >> 8u) & 3u;
    let run = (1u << n) - 1u;
    var mask = ((run << first) | (run >> (4u - first))) & 0xfu;
    if (n == 0u) { mask = 0u; }
    // Before it is shaded: most of a thin strand is not.
    if (mask == 0u) { discard; }
    let c = shaded(i, front, 0.0);
    return HairOut(vec4<f32>(c.rgb, 1.0), mask);
}
const HAIR_COVER: f32 = 0.65;
// The primary lobe's width per unit of fibre roughness: a medium gloss
// fibre (0.55) keeps the lobe of 48 the hair shading is tuned with.
const HAIR_LOBE_WIDTH: f32 = 0.37;
struct HairDraw { points: u32, strands: u32, widen: f32, pad: u32 };
@group(3) @binding(0) var<storage, read> hair_points: array<vec4<f32>>;
@group(3) @binding(1) var<uniform> hair_draw: HairDraw;
// Per strand, three each: the middle it grows away from and its width,
// then its fibre's roughness (0: not known) and the normal of the skin it
// grows from (0: not known), then its fibre's taper ([`HairGroom::taper`]).
@group(3) @binding(2) var<storage, read> hair_strands: array<vec4<f32>>;
fn taper_at(taper: vec4<u32>, k: u32) -> f32 {
    return f32((taper[k / 4u] >> (8u * (k % 4u))) & 255u) / 63.0;
}
// One side of a strand's ribbon at one of its points: the next segment
// shares it ([`ribbon_indices`]).
@vertex fn hair_vs(
    @builtin(vertex_index) index: u32,
    @location(3) t: vec3<f32>, @location(4) r: vec4<f32>, @location(5) s: vec3<f32>,
    @location(9) inst_tint: vec4<f32>,
) -> VOut {
    let points = hair_draw.points;
    let strand = index / (2u * points);
    let point = index / 2u % points;
    let sgn = select(-1.0, 1.0, (index & 1u) != 0u);
    let first = strand * points;
    let here = hair_points[first + point];
    let packed = unpack4x8unorm(bitcast<u32>(here.w));
    let info = hair_strands[3u * strand];
    let fibre_roughness = hair_strands[3u * strand + 1u].x;
    let center = t + rotate(r, here.xyz * s);
    // Where the strand runs at this point: from the one before to the one
    // after, so light slides along a lock instead of jumping at its bends.
    let run = rotate(r, (hair_points[first + min(point + 1u, points - 1u)].xyz - hair_points[first + max(point, 1u) - 1u].xyz) * s);
    let run_len = length(run);
    let tangent = select(vec3<f32>(0.0, 0.0, 1.0), run / run_len, run_len > 1e-7);
    let view_dir = to_eye(center);
    // A ribbon always turned to the camera, as the game's.
    let away = rotate(r, here.xyz - info.xyz);
    let side_raw = cross(tangent, view_dir);
    let side_len = length(side_raw);
    let side = select(vec3<f32>(1.0, 0.0, 0.0), side_raw / side_len, side_len > 1e-6);
    let v = packed.a;
    let taper = bitcast<vec4<u32>>(hair_strands[3u * strand + 2u]);
    let step = 15.0 * clamp(v, 0.0, 1.0);
    let thick = mix(taper_at(taper, u32(step)), taper_at(taper, min(u32(step) + 1u, 15u)), fract(step));
    let half = select(0.0, info.w * 0.5 * select(1.0 - 0.7 * v, thick, fibre_roughness > 0.0) * hair_draw.widen, run_len > 1e-7);
    // A strand thinner than a pixel is drawn a pixel wide, covering only
    // its share of it, so far hair keeps its density instead of breaking
    // into the few samples its sliver happens to hit.
    let depth = (u.mvp * vec4<f32>(center, 1.0)).w;
    let pixel = max(depth, 1e-4) * u.light.w * 2.0 / max(u.camera_position.w, 1.0);
    let drawn = max(half, 0.5 * pixel);
    // Lit as a round fibre leaning away from the middle it grows from.
    let out_raw = away - tangent * dot(away, tangent);
    let out_len = length(out_raw);
    let out = select(view_dir, out_raw / out_len, out_len > 1e-6);
    var o: VOut;
    // Raised by its drawn half width, so one widened to a pixel does not
    // sink into the skin it lies on.
    let width = select(0.0, drawn, half > 0.0);
    o.world = center + out * width + side * (sgn * width);
    o.pos = u.mvp * vec4<f32>(o.world, 1.0);
    o.n = normalize(out + sgn * 0.42 * side);
    o.uv = vec2<f32>((sgn + 1.0) * 0.5, v);
    // x: the share of its drawn width the strand covers.
    // y: its fibre's roughness (0: not known).
    // zw: the normal it is lit by, octahedral, plus 4: its skin's.
    let skin = hair_strands[3u * strand + 1u].yzw;
    let lit = select(out, rotate(r, skin), dot(skin, skin) > 0.5);
    let oct = lit.xy / (abs(lit.x) + abs(lit.y) + abs(lit.z));
    let turned = (1.0 - abs(oct.yx)) * select(vec2<f32>(-1.0), vec2<f32>(1.0), oct >= vec2<f32>(0.0));
    o.weights = vec4<f32>(select(1.0, half / drawn, drawn > 0.0), fibre_roughness, select(turned, oct, lit.z >= 0.0) + 4.0);
    o.lookup_uv = o.uv;
    o.strand = tangent;
    o.tint = srgb_to_linear(packed.rgb) * srgb_to_linear(inst_tint.rgb);
    o.ao = inst_tint.a;
    return o;
}
// A strand segment as the light sees it. One thinner than a texel of the
// shadow map is drawn that wide, and only its share of the strands is, so
// hair shades what is under it by how dense it is.
@vertex fn hair_shadow_vs(
    @builtin(vertex_index) index: u32,
    @location(3) t: vec3<f32>, @location(4) r: vec4<f32>, @location(5) s: vec3<f32>,
) -> @builtin(position) vec4<f32> {
    let points = hair_draw.points;
    let strand = index / (2u * points);
    let point = index / 2u % points;
    let first = strand * points;
    let sgn = select(-1.0, 1.0, (index & 1u) != 0u);
    let half = hair_strands[3u * strand].w * 0.5 * hair_draw.widen;
    let drawn = max(half, u.debug.z / f32(SUN_MAP_SIDE));
    if (f32((strand * 2654435769u) >> 8u) / 16777216.0 >= half / drawn) {
        return vec4<f32>(2.0, 2.0, 2.0, 1.0);
    }
    let center = t + rotate(r, hair_points[first + point].xyz * s);
    let run = rotate(r, (hair_points[first + min(point + 1u, points - 1u)].xyz - hair_points[first + max(point, 1u) - 1u].xyz) * s);
    let side = cross(run, u.light.xyz);
    let len = length(side);
    let across = select(vec3<f32>(0.0), side / len, len > 1e-9);
    return u.mvp * vec4<f32>(center + across * (sgn * drawn), 1.0);
}
// Either side of a strand ribbon may face the camera; both are lit as its
// outside.
@fragment fn hair_strand_fs(i: VOut) -> HairOut {
    return hair_cover(i, true, i.weights.x);
}
// No `discard` in `solid` so DX12/Vulkan/Metal keep hardware Early-Z active for all opaque world geometry.
@fragment fn solid(i: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let c = shaded(i, front, 0.0);
    return vec4<f32>(c.rgb, 1.0);
}
// Horizon-only opaque entry point that clips pixels overlapping the 5x5 resident tile ring.
@fragment fn solid_horizon(i: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let c = shaded(i, front, 0.0);
    if is_horizon_clipped(i.world) { discard; }
    return vec4<f32>(c.rgb, 1.0);
}
@fragment fn cable_fs(i: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let c = shaded(i, front, 0.0);
    if (tint.w < 0.5) {
        let dark = vec3<f32>(0.055, 0.058, 0.062);
        return vec4<f32>(mix(dark, u.fog_color.rgb, distance_haze(i.world)), 1.0);
    }
    return vec4<f32>(c.rgb, 1.0);
}
// Overlays carry opacity in vertex alpha, not occlusion.
@fragment fn ground_decal(i: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    var lit = i;
    lit.ao = 1.0;
    let c = shaded(lit, front, 0.0);
    // The native shader also multiplies by an external coverage factor.
    return vec4<f32>(c.rgb, c.a * 0.24);
}
@fragment fn overlay(i: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    var lit = i;
    lit.ao = 1.0;
    let c = shaded(lit, front, 0.0);
    return vec4<f32>(c.rgb, c.a * clamp(i.ao, 0.0, 1.0));
}
struct GlassLight {
    /// Reflected by its surface.
    mirrored: vec3<f32>,
    highlight: vec3<f32>,
    fresnel: f32,
    /// Falling on it.
    light: vec3<f32>,
    albedo: vec3<f32>,
    alpha: f32,
};
fn glass_light(i: VOut, front: bool) -> GlassLight {
    if (u.isolate_min.w > 0.5 && (any(i.world < u.isolate_min.xyz) || any(i.world > u.isolate_max.xyz))) { discard; }
    var n = normalize(i.n);
    if (!front) { n = -n; }
    let px = dpdx(i.world);
    let py = dpdy(i.world);
    let tx = dpdx(i.uv);
    let ty = dpdy(i.uv);
    var albedo = tint.rgb;
    var tex_alpha = 0.38;
    var roughness = 0.14;
    if (tint.w > 0.5) {
        let t = textureSample(tex, smp, i.uv);
        albedo = t.rgb;
        tex_alpha = select(t.a, 0.36, t.a > 0.98);
        if (tint.w == 3.0 || tint.w == 4.0) {
            let rg = textureSample(layer1, smp, i.uv).rg * 2.0 - 1.0;
            n = perturb_normal(n, rg, px, py, tx, ty);
        }
        if (tint.w == 4.0) {
            let pbr = textureSample(layer2, smp, i.uv);
            roughness = clamp(pbr.g * 0.45, 0.06, 0.45);
        }
    }
    let v = to_eye(i.world);
    let l = normalize(u.light.xyz);
    let ndotv = max(dot(n, v), 0.001);
    let fresnel = 0.06 + 0.94 * pow(1.0 - ndotv, 5.0);
    let ao = mix(0.35, 1.0, clamp(i.ao, 0.0, 1.0));
    let skylight = select(vec3<f32>(0.24, 0.26, 0.30), hemisphere_skylight(n), u.eye.w > 0.5);
    let refl = reflect(-v, n);
    let studio_refl = mix(vec3<f32>(0.08, 0.09, 0.10), vec3<f32>(0.55, 0.58, 0.64), smoothstep(-0.1, 0.8, refl.z));
    let env_sky = select(studio_refl, sample_sky_env(refl, roughness, skylight), u.eye.w > 0.5);
    let sun_vis = select(1.0, sun_visibility(i.world, normalize(i.n), i.pos.xy), u.eye.w > 0.5);
    let light_rgb = select(vec3<f32>(1.15, 1.12, 1.08), u.sun_color.rgb, u.eye.w > 0.5);
    let sun_spec = ggx_specular(n, v, l, roughness, vec3<f32>(0.08)) * light_rgb * sun_vis;
    let light = skylight * ao + max(dot(n, l), 0.0) * 0.5 * u.sun_color.rgb * sun_vis;
    return GlassLight(env_sky * 1.15, sun_spec, fresnel, light, albedo, tex_alpha);
}
@fragment fn translucent(i: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let g = glass_light(i, front);
    let rgb = mix(g.albedo * i.tint * g.light, g.mirrored, clamp(g.fresnel * 1.15, 0.10, 0.88)) + g.highlight;
    let alpha = clamp(max(g.alpha, g.fresnel * 0.80), 0.14, 0.94);
    return vec4<f32>(mix(rgb, u.fog_color.rgb, distance_haze(i.world)), alpha);
}
// What is behind glass, through it.
@fragment fn glass_filter(i: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    if (u.isolate_min.w > 0.5 && (any(i.world < u.isolate_min.xyz) || any(i.world > u.isolate_max.xyz))) { discard; }
    let n = normalize(i.n);
    let mirrored = 0.04 + 0.96 * pow(1.0 - max(abs(dot(n, to_eye(i.world))), 0.001), 5.0);
    return vec4<f32>(i.tint * (1.0 - mirrored), 1.0);
}
// What glass adds: its reflection, and the light it scatters.
@fragment fn glass_shine(i: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    var lit = i;
    lit.ao = 1.0;
    let g = glass_light(lit, front);
    let scattered = clamp(1.0 - i.ao, 0.0, 1.0);
    return vec4<f32>(g.mirrored * (g.fresnel - 0.02) + g.highlight + g.light * scattered, 1.0);
}
"#;

const SKY_SHADER: &str = r#"
struct U {
    mvp: mat4x4<f32>,
    inv_mvp: mat4x4<f32>,
    light: vec4<f32>,
    eye: vec4<f32>,
    fog_color: vec4<f32>,
    camera_position: vec4<f32>,
    sun_color: vec4<f32>,
    sky_zenith: vec4<f32>,
    sun_clip: array<mat4x4<f32>, 3>,
    sun_params: vec4<f32>,
    env_params: vec4<f32>,
    local_lights: array<vec4<f32>, 24>,
    local_light_colors: array<vec4<f32>, 24>,
    local_light_dirs: array<vec4<f32>, 24>,
    horizon_clip: vec4<i32>,
    sky_ambient: vec4<f32>,
    water_extinction: vec4<f32>,
    water_scattering: vec4<f32>,
    filmic_a: vec4<f32>,
    filmic_b: vec4<f32>,
    water_phase: vec4<f32>,
    water_surface: vec4<f32>,
};
@group(0) @binding(0) var<uniform> u: U;
struct SkyVertex { @builtin(position) pos: vec4<f32>, @location(0) ndc: vec2<f32> };
@vertex fn vs(@builtin(vertex_index) index: u32) -> SkyVertex {
    let p = array(vec2<f32>(-1.0,-1.0), vec2<f32>(3.0,-1.0), vec2<f32>(-1.0,3.0))[index];
    return SkyVertex(vec4<f32>(p, 0.0, 1.0), p);
}
fn cloud_hash3(p: vec3<i32>) -> f32 {
    var x = bitcast<u32>(p.x) * 374761393u + bitcast<u32>(p.y) * 668265263u + bitcast<u32>(p.z) * 2147483647u;
    x = (x ^ (x >> 13u)) * 1274126177u;
    x = x ^ (x >> 16u);
    return f32(x & 0x00ffffffu) * (1.0 / 16777216.0);
}
fn cloud_noise3(p: vec3<f32>) -> f32 {
    let i = vec3<i32>(floor(p));
    let f = p - floor(p);
    let q = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    let n000 = cloud_hash3(i + vec3<i32>(0, 0, 0));
    let n100 = cloud_hash3(i + vec3<i32>(1, 0, 0));
    let n010 = cloud_hash3(i + vec3<i32>(0, 1, 0));
    let n110 = cloud_hash3(i + vec3<i32>(1, 1, 0));
    let n001 = cloud_hash3(i + vec3<i32>(0, 0, 1));
    let n101 = cloud_hash3(i + vec3<i32>(1, 0, 1));
    let n011 = cloud_hash3(i + vec3<i32>(0, 1, 1));
    let n111 = cloud_hash3(i + vec3<i32>(1, 1, 1));
    let nx00 = mix(n000, n100, q.x);
    let nx10 = mix(n010, n110, q.x);
    let nx01 = mix(n001, n101, q.x);
    let nx11 = mix(n011, n111, q.x);
    return mix(mix(nx00, nx10, q.y), mix(nx01, nx11, q.y), q.z);
}
fn cloud_fbm3(p_in: vec3<f32>, octaves: i32) -> f32 {
    var p = p_in;
    var acc = 0.0;
    var amp = 0.54;
    var norm = 0.0;
    for (var k = 0; k < 4; k = k + 1) {
        if (k >= octaves) { break; }
        let n = cloud_noise3(p);
        // Sculpted cumulus billow: rounded cauliflower domes rather than blurry haze.
        let billow = 1.0 - abs(n * 2.0 - 1.0);
        acc += amp * mix(n, billow * billow, 0.42);
        norm += amp;
        let rx = p.x * 0.80 - p.y * 0.60;
        let ry = p.x * 0.60 + p.y * 0.80;
        p = vec3<f32>(rx, ry, p.z * 0.94 + p.x * 0.22) * 2.08 + vec3<f32>(19.7, -13.1, 7.3);
        amp *= 0.47;
    }
    return acc / max(norm, 1e-4);
}
fn cloud_ign(p: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715))));
}
fn cloud_density(world_p: vec3<f32>, h_frac: f32, cover: f32, detail_aa: f32) -> f32 {
    // Cumulus vertical profile: flat-ish base, rounded dome top.
    let height_profile = smoothstep(0.0, 0.20, h_frac) * smoothstep(1.0, 0.22, h_frac);
    if (height_profile <= 0.001) { return 0.0; }
    let base_p = vec3<f32>(world_p.x * 0.00038, world_p.y * 0.00038, world_p.z * 0.00055);
    let shape = cloud_fbm3(base_p + vec3<f32>(3.1, -1.7, 0.4), 3);
    // Respect continuous cloud_cover: clear (0.0) stays cloudless, sunny (~0.2)
    // shows sparse high fair-weather cumulus, overcast (0.7+) forms a dense deck.
    let coverage = mix(0.78, 0.30, pow(cover, 0.75));
    let softness = mix(0.14, 0.24, cover);
    var d = smoothstep(coverage, coverage + softness, shape) * height_profile;
    if (detail_aa > 0.01 && d > 0.004) {
        let e1 = cloud_noise3(base_p * 3.8 + vec3<f32>(11.3, 5.9, -4.1));
        let e2 = cloud_noise3(base_p * 7.6 + vec3<f32>(-6.7, 14.2, 3.3));
        let erode = e1 * 0.65 + e2 * 0.35;
        let erode_strength = mix(0.24, 0.30, cover) * detail_aa;
        let edge_factor = clamp(1.0 - d * 0.65, 0.22, 1.0);
        d = clamp((d - (1.0 - erode) * erode_strength * edge_factor) * (1.0 + 0.28 * detail_aa), 0.0, 1.0);
    }
    return d;
}
fn cloud_shadow_sample(world_p: vec3<f32>, h_frac: f32, cover: f32) -> f32 {
    let height_profile = smoothstep(0.0, 0.20, h_frac) * smoothstep(1.0, 0.22, h_frac);
    if (height_profile <= 0.001) { return 0.0; }
    let base_p = vec3<f32>(world_p.x * 0.00038, world_p.y * 0.00038, world_p.z * 0.00055);
    let raw = cloud_fbm3(base_p + vec3<f32>(3.1, -1.7, 0.4), 2);
    let coverage = mix(0.74, 0.28, pow(cover, 0.75));
    return smoothstep(coverage, coverage + 0.20, raw) * height_profile;
}
fn hg_phase(cos_theta: f32, g: f32) -> f32 {
    let g2 = g * g;
    let denom = max(1.0 + g2 - 2.0 * g * cos_theta, 0.05);
    return (1.0 - g2) / (4.0 * 3.14159265 * pow(denom, 1.5));
}
@fragment fn fs(v: SkyVertex) -> @location(0) vec4<f32> {
    let pt = u.inv_mvp * vec4<f32>(v.ndc, 0.5, 1.0);
    let ray = normalize(pt.xyz / pt.w - u.camera_position.xyz);
    let horizon = u.fog_color.rgb;
    let zenith = u.sky_zenith.rgb;
    var sky = mix(horizon, zenith, smoothstep(0.0, 0.52, ray.z));
    let sun_dir = normalize(u.light.xyz);
    let sun_cos = max(dot(ray, sun_dir), 0.0);
    let weather = clamp(u.env_params.x, 0.0, 2.0);
    let sun_att = 1.0 - weather * 0.35;
    let mie = pow(sun_cos, 14.0) * 0.18 + pow(sun_cos, 96.0) * 0.45;
    let disc = smoothstep(0.9994, 0.9998, sun_cos) * 3.5 * (1.0 - smoothstep(1.0, 2.0, weather));
    sky += u.sun_color.rgb * (mie * sun_att + disc) * smoothstep(-0.08, 0.12, ray.z);
    if (u.sun_params.x > 0.5 && ray.z > 0.015) {
        let cover = clamp(weather * 0.5, 0.0, 1.0);
        // Subtle high-altitude cirrus wisps (~8 km) via single-plane projection.
        if (cover > 0.04 && cover < 0.90) {
            let t_cirrus = 8000.0 / max(ray.z, 0.08);
            let cp = (u.camera_position.xy + ray.xy * t_cirrus) * vec2<f32>(0.000032, 0.000052);
            let c0 = cloud_noise3(vec3<f32>(cp, 1.7));
            let c1 = cloud_noise3(vec3<f32>(cp * 1.9 + vec2<f32>(5.3, -3.1), 4.2));
            let hi_fade = smoothstep(0.20, 0.45, ray.z);
            let wisp = smoothstep(0.60, 0.88, c0 * (1.0 - 0.25 * hi_fade) + c1 * (0.25 * hi_fade));
            let cirrus_alpha = wisp * 0.14 * smoothstep(0.08, 0.28, ray.z) * exp(-t_cirrus * 0.000025) * (1.0 - smoothstep(0.55, 0.90, cover));
            let cirrus_col = u.sun_color.rgb * 0.30 + zenith * 0.55 + horizon * 0.35;
            sky = mix(sky, cirrus_col, cirrus_alpha);
        }
        if (cover > 0.24) {
            // Remap cumulus coverage smoothly above fair-weather sunny (0.20) so
            // sunny skies stay crisp with cirrus wisps instead of grazing dithered slices.
            let c_cover = clamp((cover - 0.24) / 0.76, 0.0, 1.0);
            // Raymarch a curved 3D volumetric cumulus slab (1.6 km .. 3.2 km altitude)
            // with per-pixel IGN jitter to eliminate slicing bands.
            let planet_r = 95000.0;
            let cloud_lo = 1600.0;
            let cloud_hi = 3200.0;
            let cam_alt = max(u.camera_position.z, 0.0);
            let r0 = planet_r + cam_alt;
            let b = r0 * ray.z;
            let r_lo = planet_r + cloud_lo;
            let r_hi = planet_r + cloud_hi;
            let t_enter = max(0.0, -b + sqrt(max(b * b + (r_lo * r_lo - r0 * r0), 0.0)));
            let t_exit_raw = -b + sqrt(max(b * b + (r_hi * r_hi - r0 * r0), 0.0));
            let t_exit = min(t_exit_raw, min(t_enter + 7500.0, 32000.0));
            if (t_exit > t_enter + 20.0) {
                let steps = 32;
                let dt = (t_exit - t_enter) / f32(steps);
                let jitter = cloud_ign(v.pos.xy);
                let detail_aa = 1.0 - smoothstep(180.0, 650.0, dt);
                let phase = mix(hg_phase(dot(ray, sun_dir), 0.65), hg_phase(dot(ray, sun_dir), -0.22), 0.30);
                let phase_boost = 0.75 + clamp(phase * 3.4, 0.0, 2.6);
                let sigma = mix(0.0042, 0.0062, c_cover);
                let amb_bot = zenith * 0.25 + horizon * 0.32;
                let amb_top = zenith * 0.88 + horizon * 0.52;
                var trans = 1.0;
                var light_acc = vec3<f32>(0.0);
                for (var s = 0; s < 32; s = s + 1) {
                    if (trans < 0.02) { break; }
                    let t = t_enter + (f32(s) + jitter) * dt;
                    let wp = u.camera_position.xyz + ray * t;
                    let alt = length(vec3<f32>(wp.x - u.camera_position.x, wp.y - u.camera_position.y, r0 + ray.z * t)) - planet_r;
                    let h_frac = clamp((alt - cloud_lo) / (cloud_hi - cloud_lo), 0.0, 1.0);
                    let d = cloud_density(wp, h_frac, c_cover, detail_aa);
                    if (d > 0.003) {
                        let sp = wp + sun_dir * 340.0;
                        let hs = clamp(h_frac + sun_dir.z * (340.0 / (cloud_hi - cloud_lo)), 0.0, 1.0);
                        let sun_od = (cloud_shadow_sample(sp, hs, c_cover) * 520.0 + d * 180.0 * (1.0 - h_frac)) * sigma * 1.4;
                        let direct_att = max(exp(-sun_od * 1.35), exp(-sun_od * 0.25) * 0.34);
                        let powder = mix(0.68, 1.0, 1.0 - exp(-d * dt * sigma * 3.2));
                        let sun_lit = u.sun_color.rgb * direct_att * powder * phase_boost * (0.95 - weather * 0.14);
                        let ambient = mix(amb_bot, amb_top, smoothstep(0.05, 0.85, h_frac));
                        let step_trans = exp(-d * dt * sigma);
                        light_acc += trans * (sun_lit + ambient) * (1.0 - step_trans);
                        trans *= step_trans;
                    }
                }
                let cloud_alpha = (1.0 - trans) * smoothstep(0.015, 0.14, ray.z);
                let aerial = exp(-t_enter * 0.000045);
                let cloud_rgb = mix(horizon * cloud_alpha, light_acc, aerial);
                sky = sky * (1.0 - cloud_alpha) + cloud_rgb;
            }
        }
    }
    let ground = vec3<f32>(0.10, 0.12, 0.13);
    return vec4<f32>(mix(sky, ground, smoothstep(0.08, 0.35, -ray.z)), 1.0);
}
"#;


const POST_SHADER: &str = r#"
struct U {
    mvp: mat4x4<f32>,
    inv_mvp: mat4x4<f32>,
    light: vec4<f32>,
    eye: vec4<f32>,
    fog_color: vec4<f32>,
    camera_position: vec4<f32>,
    sun_color: vec4<f32>,
    sky_zenith: vec4<f32>,
    sun_clip: array<mat4x4<f32>, 3>,
    sun_params: vec4<f32>,
    env_params: vec4<f32>,
    local_lights: array<vec4<f32>, 24>,
    local_light_colors: array<vec4<f32>, 24>,
    local_light_dirs: array<vec4<f32>, 24>,
    horizon_clip: vec4<i32>,
    sky_ambient: vec4<f32>,
    water_extinction: vec4<f32>,
    water_scattering: vec4<f32>,
    filmic_a: vec4<f32>,
    filmic_b: vec4<f32>,
    water_phase: vec4<f32>,
    water_surface: vec4<f32>,
    debug: vec4<f32>,
};
@group(0) @binding(0) var<uniform> u: U;
@group(1) @binding(0) var hdr_tex: texture_2d<f32>;
@group(1) @binding(1) var bloom_tex: texture_2d<f32>;
@group(1) @binding(2) var depth_msaa: texture_depth_multisampled_2d;
@group(1) @binding(3) var post_smp: sampler;

struct PostVertex { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };
@vertex fn vs(@builtin(vertex_index) index: u32) -> PostVertex {
    let p = array(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0))[index];
    return PostVertex(vec4<f32>(p, 0.0, 1.0), p * vec2<f32>(0.5, -0.5) + 0.5);
}

const BLUR_OFFSETS: array<f32, 5> = array<f32, 5>(-2.0, -1.0, 0.0, 1.0, 2.0);
const BLUR_WEIGHTS: array<f32, 5> = array<f32, 5>(0.06136, 0.24477, 0.38774, 0.24477, 0.06136);

@fragment fn bloom_extract_fs(v: PostVertex) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(textureDimensions(hdr_tex));
    let dx = 1.0 / max(dims.x, 1.0);
    var acc = vec3<f32>(0.0);
    for (var k = 0; k < 5; k = k + 1) {
        let s = textureSample(hdr_tex, post_smp, clamp(v.uv + vec2<f32>(BLUR_OFFSETS[k] * dx * 2.0, 0.0), vec2<f32>(0.001), vec2<f32>(0.999))).rgb;
        let lum = dot(s, vec3<f32>(0.2126, 0.7152, 0.0722));
        let weight = smoothstep(1.10, 2.10, lum);
        acc += s * weight * BLUR_WEIGHTS[k];
    }
    return vec4<f32>(acc, 1.0);
}

@fragment fn bloom_blur_fs(v: PostVertex) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(textureDimensions(bloom_tex));
    let dy = 1.0 / max(dims.y, 1.0);
    var acc = vec3<f32>(0.0);
    for (var k = 0; k < 5; k = k + 1) {
        let s = textureSample(bloom_tex, post_smp, clamp(v.uv + vec2<f32>(0.0, BLUR_OFFSETS[k] * dy * 1.5), vec2<f32>(0.001), vec2<f32>(0.999))).rgb;
        acc += s * BLUR_WEIGHTS[k];
    }
    return vec4<f32>(acc, 1.0);
}

fn reconstruct_world(uv: vec2<f32>, d: f32) -> vec3<f32> {
    let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let clip = u.inv_mvp * vec4<f32>(ndc, d, 1.0);
    return clip.xyz / clip.w;
}

fn load_world(px: vec2<i32>, dims: vec2<i32>, fallback: vec3<f32>) -> vec3<f32> {
    let cpx = clamp(px, vec2<i32>(0), dims - vec2<i32>(1));
    let d = textureLoad(depth_msaa, cpx, 0);
    if (d <= 1e-6) { return fallback; }
    let uv = (vec2<f32>(cpx) + 0.5) / vec2<f32>(dims);
    return reconstruct_world(uv, d);
}

fn ssr_dims() -> vec2<i32> { return vec2<i32>(textureDimensions(depth_msaa)); }
fn ssr_depth(px: vec2<i32>) -> f32 { return textureLoad(depth_msaa, px, 0); }
fn ssr_color(uv: vec2<f32>) -> vec3<f32> { return textureSampleLevel(hdr_tex, post_smp, uv, 0.0).rgb; }

fn aces_filmic(x: vec3<f32>) -> vec3<f32> {
    if (u.filmic_b.w > 0.5) { return game_filmic(x); }
    return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn hable(x: vec3<f32>) -> vec3<f32> {
    let a = u.filmic_a.x; let b = u.filmic_a.y; let c = u.filmic_a.z; let d = u.filmic_a.w;
    let e = u.filmic_b.x; let f = u.filmic_b.y;
    return (x * (a * x + c * b) + d * e) / (x * (a * x + b) + d * f) - e / f;
}

// The game's tonemap (PS_SimpleTonemap): Hable's curve over its white point,
// then gamma 2.2 for the display. Returned linear for the sRGB encoding that
// follows, so the display gets the game's gamma-2.2 value.
fn game_filmic(x: vec3<f32>) -> vec3<f32> {
    let w = vec3<f32>(u.filmic_b.z);
    let mapped = clamp(hable(max(x, vec3<f32>(0.0))) / hable(w), vec3<f32>(0.0), vec3<f32>(1.0));
    let display = pow(mapped, vec3<f32>(1.0 / 2.2));
    return select(pow((display + 0.055) / 1.055, vec3<f32>(2.4)), display / 12.92, display <= vec3<f32>(0.04045));
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let x = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let lo = x * 12.92;
    let hi = 1.055 * pow(x, vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, x <= vec3<f32>(0.0031308));
}

fn encode_output(c: vec3<f32>) -> vec4<f32> {
    return vec4<f32>(c, 1.0); // encode_output
}

// How open a lone model's surface is to the light from all around, from the
// depth about it (nearest is 0). Its reach follows the model's size.
fn model_occlusion(uv: vec2<f32>) -> f32 {
    if (u.debug.y < 0.5) { return 1.0; }
    let dims = vec2<i32>(textureDimensions(depth_msaa));
    let size = vec2<f32>(dims);
    let px = clamp(vec2<i32>(uv * size), vec2<i32>(0), dims - vec2<i32>(1));
    let d = textureLoad(depth_msaa, px, 0);
    if (d >= 1.0) { return 1.0; }
    let at = reconstruct_world((vec2<f32>(px) + 0.5) / size, d);
    let eye = u.inv_mvp * vec4<f32>(0.0, 0.0, 1.0, 0.0);
    let to_eye = normalize(eye.xyz / eye.w - at);
    // The side of each pair of neighbours nearer in depth is the same surface.
    let r = load_world(px + vec2<i32>(1, 0), dims, at) - at;
    let l = at - load_world(px - vec2<i32>(1, 0), dims, at);
    let b = load_world(px + vec2<i32>(0, 1), dims, at) - at;
    let t = at - load_world(px - vec2<i32>(0, 1), dims, at);
    let across = cross(select(l, r, dot(r, r) < dot(l, l)), select(t, b, dot(b, b) < dot(t, t)));
    if (dot(across, across) < 1e-20) { return 1.0; }
    var n = normalize(across);
    if (dot(n, to_eye) < 0.0) { n = -n; }
    let reach = 0.016 * u.debug.w;
    let w = (u.mvp * vec4<f32>(at, 1.0)).w;
    let radius = clamp(reach / (w * u.light.w * 2.0) * size.y, 3.0, 0.2 * size.y);
    let turn = fract(52.9829189 * fract(dot(vec2<f32>(px), vec2<f32>(0.06711056, 0.00583715)))) * 6.2831853;
    var shut = 0.0;
    for (var k = 0; k < 20; k = k + 1) {
        let a = turn + f32(k) * 2.3999632;
        let spx = px + vec2<i32>(vec2<f32>(cos(a), sin(a)) * radius * (f32(k) + 0.7) / 20.0);
        if (any(spx < vec2<i32>(0)) || any(spx >= dims)) { continue; }
        let sd = textureLoad(depth_msaa, spx, 0);
        if (sd >= 1.0) { continue; }
        let to = reconstruct_world((vec2<f32>(spx) + 0.5) / size, sd) - at;
        let far = length(to);
        shut += max(dot(n, to) / max(far, 1e-6) - 0.12, 0.0) * (1.0 - smoothstep(0.5 * reach, reach, far));
    }
    return clamp(1.0 - shut / 20.0 * 1.9, 0.35, 1.0);
}

@fragment fn post_fs(v: PostVertex) -> @location(0) vec4<f32> {
    let hdr_dims = vec2<f32>(textureDimensions(hdr_tex));
    let uv_step = vec2<f32>(abs(dpdx(v.uv.x)), abs(dpdy(v.uv.y)));
    let ratio = hdr_dims * uv_step;
    var hdr: vec3<f32>;
    if (ratio.x > 1.05 || ratio.y > 1.05) {
        let o0 = vec2<f32>( 0.125, -0.375) * uv_step;
        let o1 = vec2<f32>(-0.125,  0.375) * uv_step;
        let o2 = vec2<f32>( 0.375,  0.125) * uv_step;
        let o3 = vec2<f32>(-0.375, -0.125) * uv_step;
        hdr = (
            textureSampleLevel(hdr_tex, post_smp, v.uv + o0, 0.0).rgb +
            textureSampleLevel(hdr_tex, post_smp, v.uv + o1, 0.0).rgb +
            textureSampleLevel(hdr_tex, post_smp, v.uv + o2, 0.0).rgb +
            textureSampleLevel(hdr_tex, post_smp, v.uv + o3, 0.0).rgb
        ) * 0.25;
    } else {
        hdr = textureSampleLevel(hdr_tex, post_smp, v.uv, 0.0).rgb;
    }
    if (u.eye.w <= 0.5) {
        return encode_output(hdr * model_occlusion(v.uv));
    }
    let dims = vec2<i32>(textureDimensions(depth_msaa));
    let px = clamp(vec2<i32>(v.uv * vec2<f32>(dims)), vec2<i32>(0), dims - vec2<i32>(1));
    let d = textureLoad(depth_msaa, px, 0);
    var color = hdr;
    if (u.env_params.w > 0.5 && d > 1e-6) {
        let center_uv = (vec2<f32>(px) + 0.5) / vec2<f32>(dims);
        let p_c = reconstruct_world(center_uv, d);
        let cam_dist = length(u.camera_position.xyz - p_c);
        let distance_fade = smoothstep(125.0, 65.0, cam_dist);
        if (distance_fade > 0.005) {
            let p_r = load_world(px + vec2<i32>(1, 0), dims, p_c);
            let p_d = load_world(px + vec2<i32>(0, 1), dims, p_c);
            var n = cross(p_r - p_c, p_c - p_d);
            let nl = length(n);
            if (nl > 1e-6) {
                n = n / nl;
                let view_vec = normalize(u.camera_position.xyz - p_c);
                if (dot(n, view_vec) < 0.0) { n = -n; }
                let px_radius = clamp((1.20 / max(cam_dist * u.light.w * 2.0, 0.25)) * f32(dims.y), 2.5, 18.0);
                let jitter = fract(52.9829189 * fract(dot(vec2<f32>(px), vec2<f32>(0.06711056, 0.00583715))));
                let base_angle = jitter * 6.2831853;
                var occ = 0.0;
                for (var dir_i = 0; dir_i < 4; dir_i = dir_i + 1) {
                    let ang = base_angle + f32(dir_i) * 1.5707963;
                    let scale = select(1.0, 0.45, (dir_i & 1) == 0);
                    let spx = clamp(px + vec2<i32>(vec2<f32>(cos(ang), sin(ang)) * (px_radius * scale)), vec2<i32>(0), dims - vec2<i32>(1));
                    let sd = textureLoad(depth_msaa, spx, 0);
                    if (sd > 1e-6) {
                        let suv = (vec2<f32>(spx) + 0.5) / vec2<f32>(dims);
                        let p_s = reconstruct_world(suv, sd);
                        let delta = p_s - p_c;
                        let dist = length(delta);
                        if (dist > 0.03 && dist < 2.2) {
                            let horizon = max(dot(n, delta / dist) - 0.14, 0.0);
                            let falloff = 1.0 - smoothstep(0.65, 2.2, dist);
                            occ += horizon * falloff;
                        }
                    }
                }
                let gtao = clamp(1.0 - (occ / 4.0) * 1.30 * distance_fade, 0.45, 1.0);
                color *= mix(1.0, gtao, 0.70);
            }
        }
    }
    color = water_over(color, (vec2<f32>(px) + 0.5) / vec2<f32>(dims), d, true);
    let bloom = textureSample(bloom_tex, post_smp, v.uv).rgb;
    color += bloom * 0.15;
    color *= u.sky_zenith.w;
    return encode_output(aces_filmic(color));
}
"#;

const TAA_SHADER: &str = r#"
struct U {
    mvp: mat4x4<f32>,
    inv_mvp: mat4x4<f32>,
    light: vec4<f32>,
    eye: vec4<f32>,
    fog_color: vec4<f32>,
    camera_position: vec4<f32>,
    sun_color: vec4<f32>,
    sky_zenith: vec4<f32>,
    sun_clip: array<mat4x4<f32>, 3>,
    sun_params: vec4<f32>,
    env_params: vec4<f32>,
    local_lights: array<vec4<f32>, 24>,
    local_light_colors: array<vec4<f32>, 24>,
    local_light_dirs: array<vec4<f32>, 24>,
    horizon_clip: vec4<i32>,
    sky_ambient: vec4<f32>,
    water_extinction: vec4<f32>,
    water_scattering: vec4<f32>,
    filmic_a: vec4<f32>,
    filmic_b: vec4<f32>,
    water_phase: vec4<f32>,
    water_surface: vec4<f32>,
};
struct TaaU {
    prev_vp: mat4x4<f32>,
    jitter_uv: vec4<f32>,
    params: vec4<f32>,
};
@group(0) @binding(0) var<uniform> u: U;
@group(1) @binding(0) var<uniform> taa: TaaU;
@group(1) @binding(1) var hdr_tex: texture_2d<f32>;
@group(1) @binding(2) var depth_tex: texture_depth_2d;
@group(1) @binding(3) var history_tex: texture_2d<f32>;
@group(1) @binding(4) var taa_smp: sampler;
@group(1) @binding(5) var bloom_tex: texture_2d<f32>;

struct PostVertex { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };
@vertex fn vs(@builtin(vertex_index) index: u32) -> PostVertex {
    let p = array(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0))[index];
    return PostVertex(vec4<f32>(p, 0.0, 1.0), p * vec2<f32>(0.5, -0.5) + 0.5);
}

fn reconstruct_world(uv: vec2<f32>, d: f32) -> vec3<f32> {
    let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let clip = u.inv_mvp * vec4<f32>(ndc, d, 1.0);
    return clip.xyz / clip.w;
}

fn load_world(px: vec2<i32>, dims: vec2<i32>, fallback: vec3<f32>) -> vec3<f32> {
    let cpx = clamp(px, vec2<i32>(0), dims - vec2<i32>(1));
    let d = textureLoad(depth_tex, cpx, 0);
    if (d <= 1e-6) { return fallback; }
    let uv = (vec2<f32>(cpx) + 0.5) / vec2<f32>(dims);
    return reconstruct_world(uv, d);
}

fn ssr_dims() -> vec2<i32> { return vec2<i32>(textureDimensions(depth_tex)); }
fn ssr_depth(px: vec2<i32>) -> f32 { return textureLoad(depth_tex, px, 0); }
fn ssr_color(uv: vec2<f32>) -> vec3<f32> { return textureSampleLevel(hdr_tex, taa_smp, uv, 0.0).rgb; }

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn tonemap_karis(c: vec3<f32>) -> vec3<f32> {
    let s = max(c, vec3<f32>(0.0));
    return s / (1.0 + luma(s));
}

fn untonemap_karis(c: vec3<f32>) -> vec3<f32> {
    let s = max(c, vec3<f32>(0.0));
    return s / max(1.0 - luma(s), 1e-4);
}

fn rgb_to_ycocg(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        dot(c, vec3<f32>( 0.25, 0.50,  0.25)),
        dot(c, vec3<f32>( 0.50, 0.00, -0.50)),
        dot(c, vec3<f32>(-0.25, 0.50, -0.25)),
    );
}

fn ycocg_to_rgb(c: vec3<f32>) -> vec3<f32> {
    let tmp = c.x - c.z;
    return vec3<f32>(tmp + c.y, c.x + c.z, tmp - c.y);
}

fn sample_history_catmull_rom(uv: vec2<f32>) -> vec3<f32> {
    let tex_size = vec2<f32>(textureDimensions(history_tex));
    let inv_size = 1.0 / tex_size;
    let sample_pos = uv * tex_size;
    let tc1 = floor(sample_pos - 0.5) + 0.5;
    let f = sample_pos - tc1;
    let f2 = f * f;
    let f3 = f2 * f;

    let w0 = f2 - 0.5 * (f3 + f);
    let w1 = 1.5 * f3 - 2.5 * f2 + 1.0;
    let w3 = 0.5 * (f3 - f2);
    let w2 = 1.0 - w0 - w1 - w3;

    let w12 = w1 + w2;
    let offset12 = w2 / max(w12, vec2<f32>(1e-5));

    let tc0 = (tc1 - 1.0) * inv_size;
    let tc3 = (tc1 + 2.0) * inv_size;
    let tc12 = (tc1 + offset12) * inv_size;

    let c0 = textureSampleLevel(history_tex, taa_smp, clamp(vec2<f32>(tc12.x, tc0.y), vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb;
    let c1 = textureSampleLevel(history_tex, taa_smp, clamp(vec2<f32>(tc0.x, tc12.y), vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb;
    let c2 = textureSampleLevel(history_tex, taa_smp, clamp(vec2<f32>(tc12.x, tc12.y), vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb;
    let c3 = textureSampleLevel(history_tex, taa_smp, clamp(vec2<f32>(tc3.x, tc12.y), vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb;
    let c4 = textureSampleLevel(history_tex, taa_smp, clamp(vec2<f32>(tc12.x, tc3.y), vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb;

    let wt0 = w12.x * w0.y;
    let wt1 = w0.x * w12.y;
    let wt2 = w12.x * w12.y;
    let wt3 = w3.x * w12.y;
    let wt4 = w12.x * w3.y;
    let total_w = wt0 + wt1 + wt2 + wt3 + wt4;

    let result = (c0 * wt0 + c1 * wt1 + c2 * wt2 + c3 * wt3 + c4 * wt4) / max(total_w, 1e-5);
    return max(result, vec3<f32>(0.0));
}

fn aces_filmic(x: vec3<f32>) -> vec3<f32> {
    if (u.filmic_b.w > 0.5) { return game_filmic(x); }
    return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn hable(x: vec3<f32>) -> vec3<f32> {
    let a = u.filmic_a.x; let b = u.filmic_a.y; let c = u.filmic_a.z; let d = u.filmic_a.w;
    let e = u.filmic_b.x; let f = u.filmic_b.y;
    return (x * (a * x + c * b) + d * e) / (x * (a * x + b) + d * f) - e / f;
}

// The game's tonemap (PS_SimpleTonemap): Hable's curve over its white point,
// then gamma 2.2 for the display. Returned linear for the sRGB encoding that
// follows, so the display gets the game's gamma-2.2 value.
fn game_filmic(x: vec3<f32>) -> vec3<f32> {
    let w = vec3<f32>(u.filmic_b.z);
    let mapped = clamp(hable(max(x, vec3<f32>(0.0))) / hable(w), vec3<f32>(0.0), vec3<f32>(1.0));
    let display = pow(mapped, vec3<f32>(1.0 / 2.2));
    return select(pow((display + 0.055) / 1.055, vec3<f32>(2.4)), display / 12.92, display <= vec3<f32>(0.04045));
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let x = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let lo = x * 12.92;
    let hi = 1.055 * pow(x, vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, x <= vec3<f32>(0.0031308));
}

fn encode_output(c: vec3<f32>) -> vec4<f32> {
    return vec4<f32>(c, 1.0); // encode_output
}

@fragment fn taa_resolve_fs(v: PostVertex) -> @location(0) vec4<f32> {
    let curr_uv = clamp(v.uv + taa.jitter_uv.xy, vec2<f32>(0.0), vec2<f32>(1.0));
    let raw_hdr = textureSampleLevel(hdr_tex, taa_smp, curr_uv, 0.0).rgb;
    let hdr = select(vec3<f32>(0.0), raw_hdr, all(raw_hdr >= vec3<f32>(0.0)) && all(raw_hdr < vec3<f32>(65504.0)));
    let dims = vec2<i32>(textureDimensions(depth_tex));
    let px = clamp(vec2<i32>(curr_uv * vec2<f32>(dims)), vec2<i32>(0), dims - vec2<i32>(1));
    let d = textureLoad(depth_tex, px, 0);
    var gtao_mul = 1.0;
    if (u.eye.w > 0.5 && u.env_params.w > 0.5 && d > 1e-6) {
        let center_uv = (vec2<f32>(px) + 0.5) / vec2<f32>(dims);
        let p_c = reconstruct_world(center_uv, d);
        let cam_dist = length(u.camera_position.xyz - p_c);
        let distance_fade = smoothstep(125.0, 65.0, cam_dist);
        if (distance_fade > 0.005) {
            let p_r = load_world(px + vec2<i32>(1, 0), dims, p_c);
            let p_d = load_world(px + vec2<i32>(0, 1), dims, p_c);
            var n = cross(p_r - p_c, p_c - p_d);
            let nl = length(n);
            if (nl > 1e-6) {
                n = n / nl;
                let view_vec = normalize(u.camera_position.xyz - p_c);
                if (dot(n, view_vec) < 0.0) { n = -n; }
                let px_radius = clamp((1.20 / max(cam_dist * u.light.w * 2.0, 0.25)) * f32(dims.y), 2.5, 18.0);
                let jitter = fract(52.9829189 * fract(dot(vec2<f32>(px), vec2<f32>(0.06711056, 0.00583715))));
                let base_angle = jitter * 6.2831853;
                var occ = 0.0;
                for (var dir_i = 0; dir_i < 4; dir_i = dir_i + 1) {
                    let ang = base_angle + f32(dir_i) * 1.5707963;
                    let scale = select(1.0, 0.45, (dir_i & 1) == 0);
                    let spx = clamp(px + vec2<i32>(vec2<f32>(cos(ang), sin(ang)) * (px_radius * scale)), vec2<i32>(0), dims - vec2<i32>(1));
                    let sd = textureLoad(depth_tex, spx, 0);
                    if (sd > 1e-6) {
                        let suv = (vec2<f32>(spx) + 0.5) / vec2<f32>(dims);
                        let p_s = reconstruct_world(suv, sd);
                        let delta = p_s - p_c;
                        let dist = length(delta);
                        if (dist > 0.03 && dist < 2.2) {
                            let horizon = max(dot(n, delta / dist) - 0.14, 0.0);
                            let falloff = 1.0 - smoothstep(0.65, 2.2, dist);
                            occ += horizon * falloff;
                        }
                    }
                }
                let gtao = clamp(1.0 - (occ / 4.0) * 1.30 * distance_fade, 0.45, 1.0);
                gtao_mul = mix(1.0, gtao, 0.70);
            }
        }
    }
    let curr_color = max(water_over(hdr * gtao_mul, (vec2<f32>(px) + 0.5) / vec2<f32>(dims), d, true), vec3<f32>(0.0));
    if (taa.params.y < 0.5) {
        return vec4<f32>(curr_color, 1.0);
    }

    let reverse_z = taa.params.w > 0.5;
    var best_d = d;
    var best_px = px;
    for (var dy = -1; dy <= 1; dy = dy + 1) {
        for (var dx = -1; dx <= 1; dx = dx + 1) {
            let npx = clamp(px + vec2<i32>(dx, dy), vec2<i32>(0), dims - vec2<i32>(1));
            let nd = textureLoad(depth_tex, npx, 0);
            let closer = (reverse_z && nd > best_d) || (!reverse_z && nd < best_d);
            if (closer) {
                best_d = nd;
                best_px = npx;
            }
        }
    }

    let best_uv = (vec2<f32>(best_px) + 0.5) / vec2<f32>(dims);
    let world_pos = reconstruct_world(best_uv, best_d);
    let prev_clip = taa.prev_vp * vec4<f32>(world_pos, 1.0);
    if (prev_clip.w <= 1e-6) {
        return vec4<f32>(curr_color, 1.0);
    }
    let prev_ndc = prev_clip.xy / prev_clip.w;
    let prev_best_uv = vec2<f32>(prev_ndc.x * 0.5 + 0.5, 0.5 - prev_ndc.y * 0.5);
    let curr_best_uv = best_uv - taa.jitter_uv.xy;
    let prev_uv = v.uv - (curr_best_uv - prev_best_uv);
    if (any(prev_uv < vec2<f32>(0.0)) || any(prev_uv > vec2<f32>(1.0))) {
        return vec4<f32>(curr_color, 1.0);
    }

    let hist = sample_history_catmull_rom(prev_uv);
    let center_px = clamp(vec2<i32>(round(curr_uv * vec2<f32>(dims) - 0.5)), vec2<i32>(0), dims - vec2<i32>(1));
    var m1 = vec3<f32>(0.0);
    var m2 = vec3<f32>(0.0);
    for (var dy = -1; dy <= 1; dy = dy + 1) {
        for (var dx = -1; dx <= 1; dx = dx + 1) {
            let npx = clamp(center_px + vec2<i32>(dx, dy), vec2<i32>(0), dims - vec2<i32>(1));
            let raw_s = textureLoad(hdr_tex, npx, 0).rgb;
            let safe_s = select(vec3<f32>(0.0), raw_s, all(raw_s >= vec3<f32>(0.0)) && all(raw_s < vec3<f32>(65504.0)));
            // The neighbourhood the history is clamped to sees the water too,
            // or it would pull the history back to the sea floor.
            let wet = water_over(safe_s * gtao_mul, (vec2<f32>(npx) + 0.5) / vec2<f32>(dims), textureLoad(depth_tex, npx, 0), false);
            let sy = rgb_to_ycocg(tonemap_karis(max(wet, vec3<f32>(0.0))));
            m1 += sy;
            m2 += sy * sy;
        }
    }
    m1 /= 9.0;
    let sigma = sqrt(max(m2 / 9.0 - m1 * m1, vec3<f32>(0.0)));
    let curr_tm = tonemap_karis(curr_color);
    let curr_ycocg = rgb_to_ycocg(curr_tm);
    // Keep the clamp box wide enough to contain the center SSR reflection so
    // TAA preserves reflected buildings/trees without pulling them back to sky.
    let bmin = min(m1 - 1.25 * sigma, curr_ycocg - vec3<f32>(0.015));
    let bmax = max(m1 + 1.25 * sigma, curr_ycocg + vec3<f32>(0.015));

    let hist_ycocg = rgb_to_ycocg(tonemap_karis(hist));
    let clamped_hist_tm = ycocg_to_rgb(clamp(hist_ycocg, bmin, bmax));
    let blended_tm = mix(clamped_hist_tm, curr_tm, taa.params.x);
    let result = untonemap_karis(blended_tm);
    let valid_res = all(result >= vec3<f32>(0.0)) && all(result < vec3<f32>(65504.0));
    return vec4<f32>(max(select(curr_color, result, valid_res), vec3<f32>(0.0)), 1.0);
}

@fragment fn taa_present_fs(v: PostVertex) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(history_tex));
    let px = clamp(vec2<i32>(v.pos.xy), vec2<i32>(0), dims - vec2<i32>(1));
    let c = max(textureLoad(history_tex, px, 0).rgb, vec3<f32>(0.0));
    if (u.eye.w <= 0.5) {
        return encode_output(c);
    }
    let n = max(textureLoad(history_tex, clamp(px + vec2<i32>(0, -1), vec2<i32>(0), dims - vec2<i32>(1)), 0).rgb, vec3<f32>(0.0));
    let s = max(textureLoad(history_tex, clamp(px + vec2<i32>(0,  1), vec2<i32>(0), dims - vec2<i32>(1)), 0).rgb, vec3<f32>(0.0));
    let w_tap = max(textureLoad(history_tex, clamp(px + vec2<i32>(-1, 0), vec2<i32>(0), dims - vec2<i32>(1)), 0).rgb, vec3<f32>(0.0));
    let e_tap = max(textureLoad(history_tex, clamp(px + vec2<i32>( 1, 0), vec2<i32>(0), dims - vec2<i32>(1)), 0).rgb, vec3<f32>(0.0));
    let bloom = textureSampleLevel(bloom_tex, taa_smp, v.uv, 0.0).rgb * 0.15;
    let exp = u.sky_zenith.w;
    let tc = aces_filmic((c + bloom) * exp);
    let tn = aces_filmic((n + bloom) * exp);
    let ts = aces_filmic((s + bloom) * exp);
    let tw = aces_filmic((w_tap + bloom) * exp);
    let te = aces_filmic((e_tap + bloom) * exp);
    let mn4 = min(min(tn, ts), min(tw, te));
    let mx4 = max(max(tn, ts), max(tw, te));
    let hit_min = min(mn4, tc) / max(4.0 * mx4, vec3<f32>(1e-5));
    let hit_max = (1.0 - max(mx4, tc)) / min(4.0 * mn4 - 4.0, vec3<f32>(-1e-5));
    let lobe_rgb = max(-hit_min, hit_max);
    let lobe = max(lobe_rgb.r, max(lobe_rgb.g, lobe_rgb.b));
    let w = clamp(lobe, -0.18, 0.0) * taa.params.z;
    let sharpened = clamp((tc + w * (tn + ts + tw + te)) / max(1.0 + 4.0 * w, 1e-4), vec3<f32>(0.0), vec3<f32>(1.0));
    return encode_output(sharpened);
}
"#;

/// Overlay lines, one flat color (linear values).
const LINE_SHADER: &str = r#"
struct U { mvp: mat4x4<f32>, light: vec4<f32>, eye: vec4<f32> };
@group(0) @binding(0) var<uniform> u: U;
@vertex fn vs(@location(0) p: vec3<f32>) -> @builtin(position) vec4<f32> { return u.mvp * vec4<f32>(p, 1.0); }
@fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(0.99, 0.53, 0.05, 1.0); }
// Edges lie on the surface they outline: pulled toward the eye.
@vertex fn vs_wire(@location(0) p: vec3<f32>) -> @builtin(position) vec4<f32> {
    let c = u.mvp * vec4<f32>(p, 1.0);
    return vec4<f32>(c.xy, c.z - 0.0006 * c.w, c.w);
}
@fragment fn fs_wire() -> @location(0) vec4<f32> { return vec4<f32>(0.18, 0.62, 0.55, 1.0); }
// The floor grid: a faint line whose opacity rides in the vertex's w.
struct GridOut { @builtin(position) pos: vec4<f32>, @location(0) alpha: f32 };
@vertex fn vs_grid(@location(0) p: vec4<f32>) -> GridOut {
    var o: GridOut;
    o.pos = u.mvp * vec4<f32>(p.xyz, 1.0);
    o.alpha = p.w;
    return o;
}
@fragment fn fs_grid(i: GridOut) -> @location(0) vec4<f32> { return vec4<f32>(0.33, 0.35, 0.47, 0.17 * i.alpha); }
"#;

const COLOR: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8UnormSrgb;
const HDR_COLOR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const SAMPLES: u32 = 4;
const SUN_MAP_SIZE: u32 = 1024;
const SUN_RANGES: [f32; 3] = [22., 75., 210.];

struct Target {
    target_gen: u64,
    w: u32,
    h: u32,
    samples: u32,
    padded: u32,
    msaa: Option<wgpu::TextureView>,
    hdr_resolve: wgpu::TextureView,
    bloom_a: wgpu::TextureView,
    bloom_b: wgpu::TextureView,
    bloom_extract_bg: wgpu::BindGroup,
    bloom_blur_bg: wgpu::BindGroup,
    post_bg: wgpu::BindGroup,
    resolve: Option<wgpu::Texture>,
    resolve_view: Option<wgpu::TextureView>,
    depth: wgpu::TextureView,
    readback: Option<wgpu::Buffer>,
}

struct TaaTarget {
    w: u32,
    h: u32,
    _hist: [wgpu::Texture; 2],
    hist_views: [wgpu::TextureView; 2],
    read_idx: usize,
    taa_uniform: wgpu::Buffer,
    resolve_bgs: [wgpu::BindGroup; 2],
    present_bgs: [wgpu::BindGroup; 2],
    bound_target_gen: u64,
}

struct Mesh {
    vertices: Vec<(u32, wgpu::Buffer, Option<wgpu::Buffer>)>,
    ibuf: wgpu::Buffer,
    instance_buffer: wgpu::Buffer,
    parts: Vec<DrawPart>,
    layer_ranges: [std::ops::Range<usize>; 3],
    world_textures: std::collections::HashMap<u16, (wgpu::BindGroup, Arc<wgpu::TextureView>)>,
    part_normals: std::collections::HashMap<u16, Arc<wgpu::TextureView>>,
    part_pbrs: std::collections::HashMap<u16, Arc<wgpu::TextureView>>,
    part_details: std::collections::HashMap<u16, (DetailU, Option<Arc<wgpu::TextureView>>, Option<Arc<wgpu::TextureView>>, Option<Arc<wgpu::TextureView>>)>,
    /// Strong references keeping globally cached TextureViews alive while this mesh is resident.
    _texture_refs: Vec<Arc<wgpu::TextureView>>,
    plain: wgpu::BindGroup,
    sphere: (Vec3, f32),
    visibility_bounds: Option<(Vec3, Vec3)>,
    cast_shadows: bool,
    clip_loaded_tiles: bool,
    /// Contiguous index ranges covering all baked static Solid geometry for 1-draw shadow passes.
    baked_solid_shadows: Vec<(usize, std::ops::Range<u32>, u32)>,
    hair: Vec<HairGpu>,
}

/// [`Hair`] on the GPU: its grown points and how to draw them.
struct HairGpu {
    /// The triangles of its strands, and where each strand's end.
    indices: wgpu::Buffer,
    ends: Vec<u32>,
    /// Points, strand widths, and what to draw this frame (group 3).
    group: wgpu::BindGroup,
    draw: wgpu::Buffer,
    look: wgpu::BindGroup,
    /// Its own copies' transforms.
    instances: wgpu::Buffer,
    copies: u32,
    /// Where each copy is, to draw fewer strands of far ones.
    places: Vec<Vec3>,
    strands: u32,
    points: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct HairDraw {
    points: u32,
    strands: u32,
    widen: f32,
    _pad: u32,
}

struct DrawPart {
    start: u32,
    count: u32,
    tint: wgpu::BindGroup,
    textured: Option<wgpu::BindGroup>,
    layered_terrain: bool,
    material: u16,
    instances: std::ops::Range<u32>,
    surface: Option<WorldSurface>,
    visibility: Option<(Vec3, f32)>,
    bounds: Option<(Vec3, Vec3)>,
    page: usize,
    baked_solid: bool,
}

#[derive(Default)]
struct FrameProfileStats {
    draws: [u32; 3],
    culled: u32,
    tris: u64,
    pipe_switches: u32,
    bg_switches: u32,
    shadow_cascades: u32,
}

fn profile_render_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("CHOMP_PROFILE_RENDER").is_some())
}

fn instanced_aabb(llo: Vec3, lhi: Vec3, transforms: &[WorldTransform]) -> Option<(Vec3, Vec3)> {
    if !llo.is_finite() || !lhi.is_finite() || transforms.is_empty() {
        return None;
    }
    let local_center = (llo + lhi) * 0.5;
    let local_half = (lhi - llo) * 0.5;
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for t in transforms {
        let q = glam::Quat::from_array(t.rotation);
        let scale = Vec3::from(t.scale);
        let trans = Vec3::from(t.translation);
        let scaled_half = (local_half * scale).abs();
        let center = trans + q * (local_center * scale);
        let ext = (q * Vec3::X).abs() * scaled_half.x
            + (q * Vec3::Y).abs() * scaled_half.y
            + (q * Vec3::Z).abs() * scaled_half.z;
        lo = lo.min(center - ext);
        hi = hi.max(center + ext);
    }
    (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
}

fn surface_layer(surface: Option<WorldSurface>) -> u8 {
    match surface {
        Some(WorldSurface::Overlay | WorldSurface::GroundDecal | WorldSurface::Translucent) => 2,
        Some(WorldSurface::Coverage) => 1,
        _ => 0,
    }
}

pub const WORLD_TILES_BOUNDS: (Vec3, f32) = (Vec3::ZERO, 600.);

enum TextureSource<'a> {
    Images(&'a [Option<Arc<Image>>]),
    World(&'a [Option<Arc<WorldTexture>>]),
}

struct UploadMesh<'a> {
    tints: &'a [[u8; 4]],
    positions: &'a [[f32; 3]],
    normals: &'a [[f32; 3]],
    uvs: &'a [[f32; 2]],
    indices: &'a [u32],
    parts: &'a [(u32, u32, u16)],
    textures: TextureSource<'a>,
    normal_maps: TextureSource<'a>,
    pbr_maps: TextureSource<'a>,
    details: &'a [Option<MaterialDetail>],
    terrain_layers: Option<&'a std::collections::HashMap<u16, [Arc<WorldTexture>; 4]>>,
    terrain_normals: Option<&'a std::collections::HashMap<u16, [Option<Arc<WorldTexture>>; 4]>>,
    terrain_vertices: &'a [TerrainVertex],
    sphere: (Vec3, f32),
    /// Hair, its material and its instances.
    hair: Vec<(Arc<Hair>, u16, std::ops::Range<u32>)>,
}

struct SampledPipelines {
    pipeline: wgpu::RenderPipeline,
    solid_pipeline: wgpu::RenderPipeline,
    horizon_solid_pipeline: wgpu::RenderPipeline,
    terrain_pipeline: wgpu::RenderPipeline,
    cutout_pipeline: wgpu::RenderPipeline,
    cable_pipeline: wgpu::RenderPipeline,
    overlay_pipeline: wgpu::RenderPipeline,
    ground_decal_pipeline: wgpu::RenderPipeline,
    translucent_pipeline: wgpu::RenderPipeline,
    model_translucent_pipeline: wgpu::RenderPipeline,
    glass_filter_pipeline: wgpu::RenderPipeline,
    glass_shine_pipeline: wgpu::RenderPipeline,
    sign_pipeline: wgpu::RenderPipeline,
    coverage_pipeline: wgpu::RenderPipeline,
    hair_pipeline: wgpu::RenderPipeline,
    hair_strands_pipeline: wgpu::RenderPipeline,
    hair_strands_reversed_pipeline: wgpu::RenderPipeline,
    line_pipeline: wgpu::RenderPipeline,
    wire_pipeline: wgpu::RenderPipeline,
    grid_pipeline: wgpu::RenderPipeline,
    sky_pipeline: wgpu::RenderPipeline,
    bloom_extract_pipeline: wgpu::RenderPipeline,
    bloom_blur_pipeline: wgpu::RenderPipeline,
    post_pipeline: wgpu::RenderPipeline,
    post_layout: wgpu::BindGroupLayout,
}

/// Timestamp queries around an offscreen frame.
struct GpuTimer {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    read: wgpu::Buffer,
    period_ns: f32,
}

/// Frame timing is opt-in (CHOMP_GPU_TIMER=1) so normal sessions keep the
/// device features and command streams they had before.
fn gpu_timer_requested() -> bool {
    std::env::var_os("CHOMP_GPU_TIMER").is_some_and(|v| v != "0")
}

impl GpuTimer {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Self> {
        if !gpu_timer_requested() {
            return None;
        }
        let needed = wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
        if !device.features().contains(needed) {
            return None;
        }
        let buffer = |label, usage| device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label), size: 16, usage, mapped_at_creation: false,
        });
        Some(Self {
            queries: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("frame timer"), ty: wgpu::QueryType::Timestamp, count: 2,
            }),
            resolve: buffer("frame timer resolve", wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC),
            read: buffer("frame timer read", wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST),
            period_ns: queue.get_timestamp_period(),
        })
    }
}

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    owns_device: bool,
    timer: Option<GpuTimer>,
    msaa_4x: SampledPipelines,
    msaa_1x: SampledPipelines,
    post_sampler: wgpu::Sampler,
    taa_resolve_layout: wgpu::BindGroupLayout,
    taa_present_layout: wgpu::BindGroupLayout,
    taa_resolve_pipeline: wgpu::RenderPipeline,
    taa_present_pipeline: wgpu::RenderPipeline,
    sun_pipeline: wgpu::RenderPipeline,
    sun_cutout_pipeline: wgpu::RenderPipeline,
    hair_shadow_pipeline: wgpu::RenderPipeline,
    sun_depth_layers: [wgpu::TextureView; 3],
    sun_map: wgpu::BindGroup,
    sun_uniforms: [wgpu::Buffer; 3],
    sun_globals: [wgpu::BindGroup; 3],
    sun_cached_clip: [Option<Mat4>; 3],
    sun_cached_shadows: u8,
    lines: Option<(wgpu::Buffer, u32)>,
    /// The shown model's edges, in wireframe.
    wire: Option<(wgpu::Buffer, u32)>,
    /// The floor grid under the shown model, `[x, y, z, alpha]` per point.
    floor: Option<(wgpu::Buffer, u32)>,
    uniform: wgpu::Buffer,
    globals: wgpu::BindGroup,
    horizon_uniform: wgpu::Buffer,
    horizon_globals: wgpu::BindGroup,
    interior_uniform: wgpu::Buffer,
    interior_globals: wgpu::BindGroup,
    uploader: MeshUploader,
    target_gen: u64,
    target: Option<Target>,
    taa: Option<TaaTarget>,
    taa_prev_vp: Option<Mat4>,
    taa_prev_eye: Option<Vec3>,
    taa_prev_key: Option<(u32, u32, u32, u32, bool, u8, u8, bool, bool, bool, u8)>,
    taa_jitter_index: u32,
    taa_valid_frames: u32,
    /// Which pass of a still picture is drawn ([`Still`]): 0 for the first,
    /// then each a share of a pixel aside, with other random choices.
    pass: u32,
    /// The shadow map of the model in sunlight drawn last: its view, and
    /// half its width and its depth.
    model_sun: Option<(Mat4, f32, f32)>,
    mesh: Option<(u64, Mesh)>,
    tiles: std::collections::BTreeMap<u64, Mesh>,
}

type TextureCache = Arc<Mutex<std::collections::HashMap<(u64, u32, u32, bool), Weak<wgpu::TextureView>>>>;

/// The pictures on the GPU by where they are in memory, so the next model
/// uploads only those the one before it did not have.
type ImageCache = Arc<Mutex<std::collections::HashMap<(usize, bool), (Weak<Image>, Weak<wgpu::TextureView>)>>>;

#[derive(Clone)]
struct MeshUploader {
    device: wgpu::Device,
    queue: wgpu::Queue,
    tint_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    white: Arc<wgpu::TextureView>,
    flat_normal: Arc<wgpu::TextureView>,
    neutral_pbr: Arc<wgpu::TextureView>,
    /// What a material without a detail mask reads: no detail, full vertex colour.
    neutral_mask: Arc<wgpu::TextureView>,
    /// The detail atlas on this device, by the address of what it came from.
    atlas: Arc<Mutex<Option<(usize, Arc<wgpu::TextureView>)>>>,
    empty_atlas: Arc<wgpu::TextureView>,
    /// What a material that is no garment has for its regions.
    no_regions: wgpu::Buffer,
    /// 4-layer masks by the address of what they came from.
    layer_masks: Arc<Mutex<std::collections::HashMap<usize, (std::sync::Weak<DetailAtlas>, Weak<wgpu::TextureView>)>>>,
    bc_supported: bool,
    cache: TextureCache,
    images: ImageCache,
    hair_grow: wgpu::ComputePipeline,
    hair_grow_layout: wgpu::BindGroupLayout,
    hair_draw_layout: wgpu::BindGroupLayout,
}

impl MeshUploader {
    /// Grows `hair`'s strands on the GPU and readies them to draw with
    /// `look`, once per transform in `copies`.
    fn make_hair(&self, hair: &Hair, look: wgpu::BindGroup, copies: &[WorldTransform]) -> Option<HairGpu> {
        use wgpu::util::DeviceExt;
        if copies.is_empty() {
            return None;
        }
        let Grown { indices, ends, points: grown, widths, draw, strands, points_per: points } = grow_hair_on(&self.device, &self.queue, &self.hair_grow, &self.hair_grow_layout, hair, false)?;
        fn entry(binding: u32, buffer: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
            wgpu::BindGroupEntry { binding, resource: buffer.as_entire_binding() }
        }
        let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("hair"), layout: &self.hair_draw_layout,
            entries: &[entry(0, &grown), entry(1, &draw), entry(2, &widths)],
        });
        let instances = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("hair instances"), contents: bytemuck::cast_slice(copies), usage: wgpu::BufferUsages::VERTEX,
        });
        Some(HairGpu {
            indices, ends, group, draw, look, instances, copies: copies.len() as u32,
            places: copies.iter().map(|t| Vec3::from(t.translation)).collect(),
            strands, points: points as u32,
        })
    }

    /// A part's look: a color, times the texture when one is given.
    fn tint(&self, color: [f32; 3], texture: Option<&wgpu::TextureView>) -> wgpu::BindGroup {
        self.material(color, texture, None, None, None, None, None, None, None, None)
    }

    /// A 4-layer material's masks on this device, uploaded once while used.
    fn layer_masks_view(&self, masks: &Arc<DetailAtlas>) -> Arc<wgpu::TextureView> {
        let key = Arc::as_ptr(masks) as usize;
        let mut held = self.layer_masks.lock().unwrap();
        if let Some((source, view)) = held.get(&key)
            && source.upgrade().is_some_and(|s| Arc::ptr_eq(&s, masks))
            && let Some(view) = view.upgrade()
        {
            return view;
        }
        let view = Arc::new(upload_atlas(&self.device, &self.queue, masks));
        if held.len() > 512 {
            held.retain(|_, (source, view)| source.strong_count() > 0 && view.strong_count() > 0);
        }
        held.insert(key, (Arc::downgrade(masks), Arc::downgrade(&view)));
        view
    }

    /// The detail atlas as this device holds it, uploading it the first time.
    fn atlas_view(&self) -> Arc<wgpu::TextureView> {
        let Some(atlas) = DETAIL_ATLAS.lock().unwrap().clone() else { return self.empty_atlas.clone() };
        let key = Arc::as_ptr(&atlas) as usize;
        let mut held = self.atlas.lock().unwrap();
        if let Some((k, view)) = held.as_ref() && *k == key {
            return view.clone();
        }
        let view = Arc::new(upload_atlas(&self.device, &self.queue, &atlas));
        *held = Some((key, view.clone()));
        view
    }

    fn material(
        &self,
        color: [f32; 3],
        texture: Option<&wgpu::TextureView>,
        layers: Option<&[Arc<wgpu::TextureView>; 4]>,
        terrain_normals: Option<&[Arc<wgpu::TextureView>; 4]>,
        normal_map: Option<&wgpu::TextureView>,
        pbr_map: Option<&wgpu::TextureView>,
        detail: Option<(&DetailU, Option<&wgpu::TextureView>, Option<&wgpu::TextureView>, Option<&wgpu::TextureView>)>,
        layer_masks: Option<&wgpu::TextureView>,
        garment_id: Option<&wgpu::TextureView>,
        garment: Option<&GarmentRegions>,
    ) -> wgpu::BindGroup {
        use wgpu::util::DeviceExt;
        let regions = garment.map(|g| self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("garment regions"),
            contents: bytemuck::bytes_of(&garment_vectors(g)),
            usage: wgpu::BufferUsages::UNIFORM,
        }));
        let detail_buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("detail"),
            contents: bytemuck::bytes_of(&detail.map_or(DetailU::default(), |(d, _, _, _)| *d)),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let atlas = self.atlas_view();
        let mask = detail.and_then(|(_, m, _, _)| m).unwrap_or(&self.neutral_mask);
        let dirt = detail.and_then(|(_, _, d, _)| d).unwrap_or(&self.white);
        let emissive = detail.and_then(|(_, _, _, e)| e);
        let mode = if layers.is_some() {
            if terrain_normals.is_some() { 5. } else { 2. }
        } else if pbr_map.is_some() {
            4.
        } else if normal_map.is_some() {
            3.
        } else if texture.is_some() {
            1.
        } else {
            0.
        };
        let buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("tint"),
            contents: bytemuck::bytes_of(&PartColor { color: [color[0], color[1], color[2], mode] }),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let tn = |idx: usize| -> &wgpu::TextureView {
            terrain_normals.map_or(&self.flat_normal, |v| &v[idx])
        };
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.tint_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(texture.unwrap_or(&self.white)) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(layers.map_or(normal_map.unwrap_or(&self.flat_normal), |views| &views[0])) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(layers.map_or(pbr_map.unwrap_or(&self.neutral_pbr), |views| &views[1])) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(layers.map_or(mask, |views| &views[2])) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(layers.map_or(dirt, |views| &views[3])) },
                wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::TextureView(layers.map_or(emissive.unwrap_or(&self.flat_normal), |_| tn(0))) },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(tn(1)) },
                wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::TextureView(tn(2)) },
                wgpu::BindGroupEntry { binding: 10, resource: wgpu::BindingResource::TextureView(tn(3)) },
                wgpu::BindGroupEntry { binding: 11, resource: wgpu::BindingResource::TextureView(&atlas) },
                wgpu::BindGroupEntry { binding: 12, resource: detail_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 13, resource: wgpu::BindingResource::TextureView(layer_masks.unwrap_or(&self.empty_atlas)) },
                wgpu::BindGroupEntry { binding: 14, resource: wgpu::BindingResource::TextureView(garment_id.unwrap_or(&self.white)) },
                wgpu::BindGroupEntry { binding: 15, resource: regions.as_ref().unwrap_or(&self.no_regions).as_entire_binding() },
            ],
        })
    }

    /// A picture on this device, and whether it was not there yet.
    fn image_view(&self, img: &Arc<Image>, srgb: bool) -> (Arc<wgpu::TextureView>, bool) {
        let key = (Arc::as_ptr(img) as usize, srgb);
        let kept = self.images.lock().unwrap().get(&key)
            .and_then(|(of, view)| of.upgrade().filter(|of| Arc::ptr_eq(of, img)).and(view.upgrade()));
        if let Some(view) = kept {
            return (view, false);
        }
        let view = Arc::new(upload_pixels(&self.device, &self.queue, img, srgb));
        let mut images = self.images.lock().unwrap();
        images.retain(|_, (_, view)| view.strong_count() > 0);
        images.insert(key, (Arc::downgrade(img), Arc::downgrade(&view)));
        (view, true)
    }

    fn upload_cached_world_texture(&self, tex: &WorldTexture, srgb: bool) -> (Arc<wgpu::TextureView>, usize) {
        if tex.key != 0 {
            let key = (tex.key, tex.width, tex.height, srgb);
            if let Some(hit) = self.cache.lock().unwrap().get(&key).and_then(Weak::upgrade) {
                return (hit, 0);
            }
            let view = Arc::new(upload_world_texture(&self.device, &self.queue, tex, srgb, self.bc_supported, &self.white));
            let mut cache = self.cache.lock().unwrap();
            if cache.len() > 2048 {
                cache.retain(|_, v| v.strong_count() > 0);
            }
            cache.insert(key, Arc::downgrade(&view));
            return (view, tex.byte_len());
        }
        let view = Arc::new(upload_world_texture(&self.device, &self.queue, tex, srgb, self.bc_supported, &self.white));
        (view, tex.byte_len())
    }

    fn make_mesh(&self, m: UploadMesh<'_>, world: Option<&WorldInstances>, streamed: bool) -> Mesh {
        const EMPTY: [Vertex; 1] = [Vertex { pos: [0.; 3], normal: [0.; 3], uv: [0.; 2], tint: [255; 4] }];
        use wgpu::util::DeviceExt;
        let per_page = (self.device.limits().max_buffer_size as usize / std::mem::size_of::<Vertex>()).min(4_000_000);
        // One GPU texture per distinct picture (plus global cross-tile cache for keyed world textures).
        let mut uploaded_img: std::collections::HashMap<(*const Image, bool), Arc<wgpu::TextureView>> = std::collections::HashMap::new();
        let mut uploaded_world: std::collections::HashMap<(*const WorldTexture, bool), Arc<wgpu::TextureView>> = std::collections::HashMap::new();
        let mut texture_refs: Vec<Arc<wgpu::TextureView>> = Vec::new();
        let mut part_normals: std::collections::HashMap<u16, Arc<wgpu::TextureView>> = std::collections::HashMap::new();
        let mut part_pbrs: std::collections::HashMap<u16, Arc<wgpu::TextureView>> = std::collections::HashMap::new();
        let mut part_details: std::collections::HashMap<u16, (DetailU, Option<Arc<wgpu::TextureView>>, Option<Arc<wgpu::TextureView>>, Option<Arc<wgpu::TextureView>>)> = std::collections::HashMap::new();
        let batch_bytes = std::cell::Cell::new(0usize);
        // A model's pictures go up side by side: their mips take the time.
        let _early: Vec<Arc<wgpu::TextureView>> = if streamed {
            Vec::new()
        } else {
            let mut pictures: Vec<(&Arc<Image>, bool)> = Vec::new();
            for (source, srgb) in [(&m.textures, true), (&m.normal_maps, false), (&m.pbr_maps, false)] {
                let TextureSource::Images(list) = source else { continue };
                for img in m.parts.iter().filter_map(|p| list.get(p.2 as usize)?.as_ref()) {
                    if img.width > 0 && img.height > 0 && !pictures.iter().any(|(i, s)| *s == srgb && Arc::ptr_eq(i, img)) {
                        pictures.push((img, srgb));
                    }
                }
            }
            pictures.par_iter().map(|(img, srgb)| self.image_view(img, *srgb).0).collect()
        };
        let mut view_of_img = |img: &Arc<Image>, srgb: bool| -> Arc<wgpu::TextureView> {
            uploaded_img.entry((Arc::as_ptr(img), srgb))
                .or_insert_with(|| {
                    let (view, new) = self.image_view(img, srgb);
                    if !new {
                        return view;
                    }
                    let total = batch_bytes.get() + img.rgba.len();
                    if streamed && total >= 2 << 20 {
                        self.queue.submit([]);
                        batch_bytes.set(0);
                    } else {
                        batch_bytes.set(total);
                    }
                    view
                }).clone()
        };
        let mut view_of_world = |tex: &Arc<WorldTexture>, srgb: bool| -> Arc<wgpu::TextureView> {
            uploaded_world.entry((Arc::as_ptr(tex), srgb))
                .or_insert_with(|| {
                    let (view, bytes) = self.upload_cached_world_texture(tex, srgb);
                    texture_refs.push(view.clone());
                    let total = batch_bytes.get() + bytes;
                    if streamed && total >= 2 << 20 {
                        self.queue.submit([]);
                        batch_bytes.set(0);
                    } else {
                        batch_bytes.set(total);
                    }
                    view
                }).clone()
        };
        let mut appearances = std::collections::HashMap::new();
        for mat in m.parts.iter().map(|p| p.2).chain(m.hair.iter().map(|h| h.1)) {
            appearances.entry(mat).or_insert_with(|| {
                let base = match m.textures {
                    TextureSource::Images(list) => list
                        .get(mat as usize)
                        .and_then(Option::as_ref)
                        .filter(|i| i.width > 0 && i.height > 0)
                        .map(|img| view_of_img(img, true)),
                    TextureSource::World(list) => list
                        .get(mat as usize)
                        .and_then(Option::as_ref)
                        .filter(|i| i.width > 0 && i.height > 0)
                        .map(|tex| view_of_world(tex, true)),
                };
                let textured = base.map(|base| {
                    let layers = m.terrain_layers.and_then(|layers| layers.get(&mat)).map(|layers| {
                        std::array::from_fn(|i| view_of_world(&layers[i], i != 3))
                    });
                    let terrain_normals = if layers.is_some() {
                        m.terrain_normals.and_then(|map| map.get(&mat)).map(|normals| {
                            std::array::from_fn(|i| {
                                normals[i]
                                    .as_ref()
                                    .filter(|tex| tex.width > 0 && tex.height > 0)
                                    .map(|tex| view_of_world(tex, false))
                                    .unwrap_or_else(|| self.flat_normal.clone())
                            })
                        })
                    } else {
                        None
                    };
                    let normal_map = if layers.is_none() {
                        match m.normal_maps {
                            TextureSource::Images(list) => list
                                .get(mat as usize)
                                .and_then(Option::as_ref)
                                .filter(|image| image.width > 0 && image.height > 0)
                                .map(|image| view_of_img(image, false)),
                            TextureSource::World(list) => list
                                .get(mat as usize)
                                .and_then(Option::as_ref)
                                .filter(|tex| tex.width > 0 && tex.height > 0)
                                .map(|tex| view_of_world(tex, false)),
                        }
                    } else {
                        None
                    };
                    let pbr_map = if layers.is_none() {
                        match m.pbr_maps {
                            TextureSource::Images(list) => list
                                .get(mat as usize)
                                .and_then(Option::as_ref)
                                .filter(|image| image.width > 0 && image.height > 0)
                                .map(|image| view_of_img(image, false)),
                            TextureSource::World(list) => list
                                .get(mat as usize)
                                .and_then(Option::as_ref)
                                .filter(|tex| tex.width > 0 && tex.height > 0)
                                .map(|tex| view_of_world(tex, false)),
                        }
                    } else {
                        None
                    };
                    if let Some(nm) = &normal_map {
                        part_normals.insert(mat, nm.clone());
                    }
                    if let Some(pm) = &pbr_map {
                        part_pbrs.insert(mat, pm.clone());
                    }
                    let garment = layers.is_none()
                        .then(|| m.details.get(mat as usize).and_then(Option::as_ref).and_then(|d| d.garment.as_ref()))
                        .flatten()
                        .filter(|g| g.id_map.width > 0 && g.id_map.height > 0);
                    let specular = m.details.get(mat as usize).and_then(Option::as_ref).and_then(|d| d.specular_map.as_ref());
                    let garment_id = garment.map(|g| view_of_world(&g.id_map, false)).or_else(|| specular.map(|s| view_of_world(s, true)));
                    let layer_masks = layers.as_ref()
                        .and(m.details.get(mat as usize).and_then(Option::as_ref))
                        .and_then(|d| d.layers.as_ref())
                        .map(|l| self.layer_masks_view(&l.masks))
                        .or_else(|| garment.and_then(|g| g.textures.as_ref()).map(|f| self.layer_masks_view(f)));
                    let detail = if layers.is_some() {
                        m.details.get(mat as usize).and_then(Option::as_ref)
                            .filter(|d| d.layers.is_some())
                            .map(|d| (DetailU::of(d), None, None, None))
                    } else {
                        m.details.get(mat as usize).and_then(Option::as_ref).map(|d| {
                            let mask = d.mask.as_ref()
                                .filter(|tex| tex.width > 0 && tex.height > 0)
                                .map(|tex| view_of_world(tex, false));
                            let dirt = d.dirt.as_ref()
                                .filter(|dirt| dirt.texture.width > 0 && dirt.texture.height > 0)
                                .map(|dirt| view_of_world(&dirt.texture, true));
                            let emissive = d.emissive.as_ref()
                                .filter(|e| e.texture.width > 0 && e.texture.height > 0)
                                .map(|e| view_of_world(&e.texture, true));
                            (DetailU::of(d), mask, dirt, emissive)
                        })
                    };
                    if let Some(d) = &detail && layers.is_none() {
                        part_details.insert(mat, d.clone());
                    }
                    self.material(
                        [1., 1., 1.],
                        Some(&base),
                        layers.as_ref(),
                        terrain_normals.as_ref(),
                        normal_map.as_deref(),
                        pbr_map.as_deref(),
                        detail.as_ref().map(|(d, m, dirt, em)| (d, m.as_deref(), dirt.as_deref(), em.as_deref())),
                        layer_masks.as_deref(),
                        garment_id.as_deref(),
                        garment,
                    )
                });
                (self.tint(material_color(mat), None), textured)
            });
        }
        if streamed && batch_bytes.get() != 0 {
            self.queue.submit([]);
        }

        let Some(world) = world else {
            // Standalone model preview path: preserve 1:1 vertex layout for live skinning (`update_pose`).
            let verts: Vec<Vertex> = (0..m.positions.len()).map(|i| Vertex {
                pos: m.positions[i],
                normal: m.normals.get(i).copied().unwrap_or([0., 0., 1.]),
                uv: m.uvs.get(i).copied().unwrap_or_default(),
                tint: m.tints.get(i).copied().unwrap_or([255; 4]),
            }).collect();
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
            let instance_buffer = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("instances"),
                contents: bytemuck::cast_slice(&[WorldTransform::IDENTITY]),
                usage: wgpu::BufferUsages::VERTEX,
            });
            let mut solid_parts = Vec::with_capacity(m.parts.len());
            let mut trans_parts = Vec::new();
            let (mut signs, mut on_glass) = (Vec::new(), Vec::new());
            for &(start, count, mat) in m.parts {
                let (tint, textured) = &appearances[&mat];
                let detail = m.details.get(mat as usize).and_then(Option::as_ref);
                let is_trans = detail.is_some_and(|d| d.translucent);
                let is_hair = detail.is_some_and(|d| d.is_hair);
                let is_sign = detail.is_some_and(|d| d.sign);
                let part = DrawPart {
                    start, count, material: mat, tint: tint.clone(), textured: textured.clone(),
                    layered_terrain: false, instances: 0..1,
                    surface: if is_sign { Some(WorldSurface::ModelSign) } else if is_trans { Some(WorldSurface::ModelTranslucent) } else if is_hair { Some(WorldSurface::ModelHair) } else { None },
                    visibility: None, bounds: None, page: 0, baked_solid: false,
                };
                if is_sign && detail.is_some_and(|d| d.glass) {
                    on_glass.push(part);
                } else if detail.is_some_and(|d| d.glass) {
                    trans_parts.push(DrawPart { surface: Some(WorldSurface::ModelGlassFilter), tint: part.tint.clone(), textured: part.textured.clone(), instances: 0..1, visibility: None, bounds: None, ..part });
                    trans_parts.push(DrawPart { surface: Some(WorldSurface::ModelGlassShine), ..part });
                } else if is_sign {
                    signs.push(part);
                } else if is_trans {
                    trans_parts.push(part);
                } else {
                    solid_parts.push(part);
                }
            }
            let solid_end = solid_parts.len();
            // Glass goes over what is behind it.
            solid_parts.extend(signs);
            solid_parts.extend(trans_parts);
            solid_parts.extend(on_glass);
            let n_parts = solid_parts.len();
            let parts = solid_parts;
            let plain = self.tint(CLAY, None);
            texture_refs.extend(uploaded_img.into_values());
            return Mesh {
                vertices: vec![(0, vbuf, None)], ibuf, instance_buffer, parts,
                layer_ranges: [0..solid_end, solid_end..solid_end, solid_end..n_parts],
                world_textures: Default::default(), part_normals, part_pbrs, part_details,
                _texture_refs: texture_refs, plain, sphere: m.sphere,
                visibility_bounds: None, cast_shadows: true, clip_loaded_tiles: false,
                baked_solid_shadows: Vec::new(),
                hair: m.hair.iter().filter_map(|(h, mat, _)| {
                    let (tint, textured) = &appearances[mat];
                    self.make_hair(h, textured.as_ref().unwrap_or(tint).clone(), &[WorldTransform::IDENTITY])
                }).collect(),
            };
        };

        // World tile / horizon path:
        // 1) Bake single-instance static Solid/Cutout draws into tile space and batch all draws
        //    sharing (surface, layered_terrain, material) into ONE draw call, plus record a
        //    single contiguous index range per page for 1-draw static Solid shadow passes.
        // 2) Merge repeated multi-instance layer-0 draws sharing the exact same batch key.
        let has_terrain = !m.terrain_vertices.is_empty();
        let make_page_bufs = |verts: &[Vertex], tverts: &[TerrainVertex]| -> (u32, wgpu::Buffer, Option<wgpu::Buffer>) {
            let vbuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("vertices"),
                contents: bytemuck::cast_slice(if verts.is_empty() { &EMPTY[..] } else { verts }),
                usage: wgpu::BufferUsages::VERTEX,
            });
            let tbuf = has_terrain.then(|| {
                let fallback = [TerrainVertex::default()];
                self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("terrain vertices"),
                    contents: bytemuck::cast_slice(if tverts.is_empty() { &fallback[..] } else { tverts }),
                    usage: wgpu::BufferUsages::VERTEX,
                })
            });
            (0u32, vbuf, tbuf)
        };
        let mut vertices: Vec<(u32, wgpu::Buffer, Option<wgpu::Buffer>)> = Vec::new();
        let mut gpu_indices: Vec<u32> = Vec::with_capacity(m.indices.len());
        let mut parts: Vec<DrawPart> = Vec::new();
        let mut baked_solid_shadows: Vec<(usize, std::ops::Range<u32>, u32)> = Vec::new();
        let mut transforms = world.transforms.clone();
        let baked_inst_idx = transforms.len() as u32;
        transforms.push(WorldTransform::IDENTITY);

        // Bucket Stage A draws by (surface, terrain, spatial_cell, material).
        // Normal 128m tiles use cell (0, 0) for maximum batching; the 360-degree 12km horizon
        // buckets into 1024m spatial cells so per-part frustum culling rejects ~75% of offscreen horizon.
        let mut baked_groups: std::collections::BTreeMap<(u8, bool, i32, i32, u16), Vec<usize>> = std::collections::BTreeMap::new();
        #[allow(clippy::type_complexity)]
        let mut unbaked_layer0: std::collections::BTreeMap<(u8, bool, u16, u32, u32, Option<[u32; 4]>), Vec<usize>> = std::collections::BTreeMap::new();
        let mut unbaked_other: Vec<usize> = Vec::new();

        for (i, &(_, count, mat)) in m.parts.iter().enumerate() {
            if count == 0 {
                continue;
            }
            let Some(draw) = world.draws.get(i) else { continue };
            let layer = surface_layer(Some(draw.surface));
            let layered_terrain = m.terrain_layers.is_some_and(|layers| layers.contains_key(&mat))
                || (draw.surface == WorldSurface::Solid && uses_second_uv(&m, mat));
            if layer == 0 {
                let is_bakeable = matches!(draw.surface, WorldSurface::Solid | WorldSurface::Cutout)
                    && draw.visibility.is_none()
                    && draw.instances.len() == 1
                    && world.transforms.get(draw.instances.start as usize).is_some_and(|t| {
                        t.tint == [255; 4]
                            && t.scale.iter().all(|c| c.is_finite() && c.abs() > 1e-6)
                    });
                if is_bakeable {
                    let s_ord = if draw.surface == WorldSurface::Solid { 0u8 } else { 1u8 };
                    let (cx, cy) = if world.clip_loaded_tiles {
                        let tr = world.transforms[draw.instances.start as usize].translation;
                        ((tr[0] / 1024.0).floor() as i32, (tr[1] / 1024.0).floor() as i32)
                    } else {
                        (0, 0)
                    };
                    baked_groups.entry((s_ord, layered_terrain, cx, cy, mat)).or_default().push(i);
                } else {
                    let s_ord = match draw.surface {
                        WorldSurface::Solid => 0u8,
                        WorldSurface::Cutout => 1,
                        WorldSurface::Cable => 2,
                        _ => 3,
                    };
                    let vis_key = draw.visibility.map(|(p, r)| [p.x.to_bits(), p.y.to_bits(), p.z.to_bits(), r.to_bits()]);
                    unbaked_layer0
                        .entry((s_ord, layered_terrain, mat, draw.instances.start, draw.instances.end, vis_key))
                        .or_default()
                        .push(i);
                }
            } else {
                unbaked_other.push(i);
            }
        }

        // Stage A: Emit baked single-instance static geometry grouped by (Solid|Cutout, terrain, material).
        if !baked_groups.is_empty() {
            let mut baked_verts: Vec<Vertex> = Vec::new();
            let mut baked_terrain: Vec<TerrainVertex> = Vec::new();
            let mut primary_remap: Vec<(u32, u32)> = vec![(u32::MAX, u32::MAX); m.positions.len()];
            let mut overflow_remap: std::collections::HashMap<(u32, u32), u32> = std::collections::HashMap::new();
            let mut cur_solid_start: Option<u32> = None;
            let mut cur_solid_end: u32 = 0;

            let flush_baked = |
                vertices: &mut Vec<(u32, wgpu::Buffer, Option<wgpu::Buffer>)>,
                baked_verts: &mut Vec<Vertex>,
                baked_terrain: &mut Vec<TerrainVertex>,
                primary_remap: &mut Vec<(u32, u32)>,
                overflow_remap: &mut std::collections::HashMap<(u32, u32), u32>,
                baked_solid_shadows: &mut Vec<(usize, std::ops::Range<u32>, u32)>,
                cur_solid_start: &mut Option<u32>,
                cur_solid_end: &mut u32,
            | {
                let page_idx = vertices.len();
                vertices.push(make_page_bufs(baked_verts, baked_terrain));
                if let Some(s) = cur_solid_start.take()
                    && *cur_solid_end > s
                {
                    baked_solid_shadows.push((page_idx, s..*cur_solid_end, baked_inst_idx));
                }
                *cur_solid_end = 0;
                baked_verts.clear();
                baked_terrain.clear();
                primary_remap.fill((u32::MAX, u32::MAX));
                overflow_remap.clear();
            };

            for ((s_ord, layered_terrain, _, _, mat), part_ids) in baked_groups {
                let surface = if s_ord == 0 { WorldSurface::Solid } else { WorldSurface::Cutout };
                // Estimate upper bound on new vertices for this group; flush page if needed.
                let group_indices_est: usize = part_ids.iter().map(|&pi| m.parts[pi].1 as usize).sum();
                if !baked_verts.is_empty() && baked_verts.len() + group_indices_est > per_page {
                    flush_baked(
                        &mut vertices, &mut baked_verts, &mut baked_terrain,
                        &mut primary_remap, &mut overflow_remap,
                        &mut baked_solid_shadows, &mut cur_solid_start, &mut cur_solid_end,
                    );
                }
                let page_idx = vertices.len();
                let idx_start = gpu_indices.len() as u32;
                let mut part_lo = Vec3::splat(f32::INFINITY);
                let mut part_hi = Vec3::splat(f32::NEG_INFINITY);
                for pi in part_ids {
                    let (start, count, _) = m.parts[pi];
                    let inst_idx = world.draws[pi].instances.start;
                    let t = &world.transforms[inst_idx as usize];
                    let q = glam::Quat::from_array(t.rotation);
                    let trans = Vec3::from(t.translation);
                    let scale = Vec3::from(t.scale);
                    let inv_scale = Vec3::new(1.0 / scale.x, 1.0 / scale.y, 1.0 / scale.z);
                    let slice = &m.indices[start as usize..(start + count) as usize];
                    for &orig_v in slice {
                        let slot = &mut primary_remap[orig_v as usize];
                        let mapped = if slot.0 == inst_idx {
                            slot.1
                        } else if slot.0 == u32::MAX {
                            let new_v = baked_verts.len() as u32;
                            let p = Vec3::from(m.positions[orig_v as usize]);
                            let wp = trans + q * (p * scale);
                            let n = Vec3::from(m.normals.get(orig_v as usize).copied().unwrap_or([0., 0., 1.]));
                            baked_verts.push(Vertex {
                                pos: wp.to_array(),
                                normal: (q * (n * inv_scale)).to_array(),
                                uv: m.uvs.get(orig_v as usize).copied().unwrap_or_default(),
                                tint: m.tints.get(orig_v as usize).copied().unwrap_or([255; 4]),
                            });
                            if has_terrain {
                                baked_terrain.push(m.terrain_vertices.get(orig_v as usize).copied().unwrap_or_default());
                            }
                            *slot = (inst_idx, new_v);
                            new_v
                        } else {
                            *overflow_remap.entry((orig_v, inst_idx)).or_insert_with(|| {
                                let new_v = baked_verts.len() as u32;
                                let p = Vec3::from(m.positions[orig_v as usize]);
                                let wp = trans + q * (p * scale);
                                let n = Vec3::from(m.normals.get(orig_v as usize).copied().unwrap_or([0., 0., 1.]));
                                baked_verts.push(Vertex {
                                    pos: wp.to_array(),
                                    normal: (q * (n * inv_scale)).to_array(),
                                    uv: m.uvs.get(orig_v as usize).copied().unwrap_or_default(),
                                    tint: m.tints.get(orig_v as usize).copied().unwrap_or([255; 4]),
                                });
                                if has_terrain {
                                    baked_terrain.push(m.terrain_vertices.get(orig_v as usize).copied().unwrap_or_default());
                                }
                                new_v
                            })
                        };
                        let wp = Vec3::from(baked_verts[mapped as usize].pos);
                        part_lo = part_lo.min(wp);
                        part_hi = part_hi.max(wp);
                        gpu_indices.push(mapped);
                    }
                }
                let idx_end = gpu_indices.len() as u32;
                let idx_count = idx_end - idx_start;
                if idx_count > 0 {
                    if s_ord == 0 {
                        cur_solid_start.get_or_insert(idx_start);
                        cur_solid_end = idx_end;
                    }
                    let (tint, textured) = &appearances[&mat];
                    parts.push(DrawPart {
                        start: idx_start,
                        count: idx_count,
                        material: mat,
                        tint: tint.clone(),
                        textured: textured.clone(),
                        layered_terrain,
                        instances: baked_inst_idx..baked_inst_idx + 1,
                        surface: Some(surface),
                        visibility: None,
                        bounds: part_lo.is_finite().then_some((part_lo, part_hi)),
                        page: page_idx,
                        baked_solid: s_ord == 0,
                    });
                }
            }
            if !baked_verts.is_empty() {
                flush_baked(
                    &mut vertices, &mut baked_verts, &mut baked_terrain,
                    &mut primary_remap, &mut overflow_remap,
                    &mut baked_solid_shadows, &mut cur_solid_start, &mut cur_solid_end,
                );
            }
        }

        // Stage B: Emit remaining non-baked draws with compacted vertices and merged layer-0 batches.
        if !unbaked_layer0.is_empty() || !unbaked_other.is_empty() {
            let mut uverts: Vec<Vertex> = Vec::new();
            let mut uterrain: Vec<TerrainVertex> = Vec::new();
            let mut remap: Vec<u32> = vec![u32::MAX; m.positions.len()];
            let flush_unbaked = |
                vertices: &mut Vec<(u32, wgpu::Buffer, Option<wgpu::Buffer>)>,
                uverts: &mut Vec<Vertex>,
                uterrain: &mut Vec<TerrainVertex>,
                remap: &mut Vec<u32>,
            | {
                vertices.push(make_page_bufs(uverts, uterrain));
                uverts.clear();
                uterrain.clear();
                remap.fill(u32::MAX);
            };
            let push_indices = |
                orig_slice: &[u32],
                uverts: &mut Vec<Vertex>,
                uterrain: &mut Vec<TerrainVertex>,
                remap: &mut Vec<u32>,
                gpu_indices: &mut Vec<u32>,
                local_lo: &mut Vec3,
                local_hi: &mut Vec3,
            | {
                for &orig_v in orig_slice {
                    let pos = m.positions[orig_v as usize];
                    let p = Vec3::from(pos);
                    *local_lo = local_lo.min(p);
                    *local_hi = local_hi.max(p);
                    let slot = &mut remap[orig_v as usize];
                    let mapped = if *slot != u32::MAX {
                        *slot
                    } else {
                        let new_v = uverts.len() as u32;
                        uverts.push(Vertex {
                            pos,
                            normal: m.normals.get(orig_v as usize).copied().unwrap_or([0., 0., 1.]),
                            uv: m.uvs.get(orig_v as usize).copied().unwrap_or_default(),
                            tint: m.tints.get(orig_v as usize).copied().unwrap_or([255; 4]),
                        });
                        if has_terrain {
                            uterrain.push(m.terrain_vertices.get(orig_v as usize).copied().unwrap_or_default());
                        }
                        *slot = new_v;
                        new_v
                    };
                    gpu_indices.push(mapped);
                }
            };

            for ((_, layered_terrain, mat, inst_start, inst_end, _), part_ids) in unbaked_layer0 {
                let first = &world.draws[part_ids[0]];
                let group_est: usize = part_ids.iter().map(|&pi| m.parts[pi].1 as usize).sum();
                if !uverts.is_empty() && uverts.len() + group_est > per_page {
                    flush_unbaked(&mut vertices, &mut uverts, &mut uterrain, &mut remap);
                }
                let page_idx = vertices.len();
                let idx_start = gpu_indices.len() as u32;
                let mut local_lo = Vec3::splat(f32::INFINITY);
                let mut local_hi = Vec3::splat(f32::NEG_INFINITY);
                for pi in part_ids {
                    let (start, count, _) = m.parts[pi];
                    push_indices(
                        &m.indices[start as usize..(start + count) as usize],
                        &mut uverts, &mut uterrain, &mut remap, &mut gpu_indices,
                        &mut local_lo, &mut local_hi,
                    );
                }
                let idx_count = gpu_indices.len() as u32 - idx_start;
                if idx_count > 0 {
                    let (tint, textured) = &appearances[&mat];
                    let bounds = instanced_aabb(local_lo, local_hi, &transforms[inst_start as usize..inst_end as usize]);
                    parts.push(DrawPart {
                        start: idx_start,
                        count: idx_count,
                        material: mat,
                        tint: tint.clone(),
                        textured: textured.clone(),
                        layered_terrain,
                        instances: inst_start..inst_end,
                        surface: Some(first.surface),
                        visibility: first.visibility,
                        bounds,
                        page: page_idx,
                        baked_solid: false,
                    });
                }
            }

            // Preserve authored draw order for layer 1 & layer 2 (overlays, decals, translucent),
            // merging adjacent identical draws seamlessly.
            for pi in unbaked_other {
                let (start, count, mat) = m.parts[pi];
                let draw = &world.draws[pi];
                if !uverts.is_empty() && uverts.len() + count as usize > per_page {
                    flush_unbaked(&mut vertices, &mut uverts, &mut uterrain, &mut remap);
                }
                let page_idx = vertices.len();
                let idx_start = gpu_indices.len() as u32;
                let mut local_lo = Vec3::splat(f32::INFINITY);
                let mut local_hi = Vec3::splat(f32::NEG_INFINITY);
                push_indices(
                    &m.indices[start as usize..(start + count) as usize],
                    &mut uverts, &mut uterrain, &mut remap, &mut gpu_indices,
                    &mut local_lo, &mut local_hi,
                );
                let idx_count = gpu_indices.len() as u32 - idx_start;
                if idx_count == 0 {
                    continue;
                }
                let bounds = if draw.surface == WorldSurface::Coverage {
                    None
                } else {
                    instanced_aabb(local_lo, local_hi, &transforms[draw.instances.start as usize..draw.instances.end as usize])
                };
                let layered_terrain = m.terrain_layers.is_some_and(|layers| layers.contains_key(&mat))
                    || (draw.surface == WorldSurface::Solid && uses_second_uv(&m, mat));
                if let Some(prev) = parts.last_mut()
                    && prev.start + prev.count == idx_start
                    && prev.page == page_idx
                    && prev.material == mat
                    && prev.surface == Some(draw.surface)
                    && prev.layered_terrain == layered_terrain
                    && prev.instances == draw.instances
                    && prev.visibility == draw.visibility
                {
                    prev.count += idx_count;
                    prev.bounds = match (prev.bounds, bounds) {
                        (Some((a_lo, a_hi)), Some((b_lo, b_hi))) => Some((a_lo.min(b_lo), a_hi.max(b_hi))),
                        _ => None,
                    };
                } else {
                    let (tint, textured) = &appearances[&mat];
                    parts.push(DrawPart {
                        start: idx_start,
                        count: idx_count,
                        material: mat,
                        tint: tint.clone(),
                        textured: textured.clone(),
                        layered_terrain,
                        instances: draw.instances.clone(),
                        surface: Some(draw.surface),
                        visibility: draw.visibility,
                        bounds,
                        page: page_idx,
                        baked_solid: false,
                    });
                }
            }
            if !uverts.is_empty() {
                flush_unbaked(&mut vertices, &mut uverts, &mut uterrain, &mut remap);
            }
        }

        if vertices.is_empty() {
            vertices.push(make_page_bufs(&[], &[]));
        }
        let ibuf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("indices"),
            contents: bytemuck::cast_slice(if gpu_indices.is_empty() { &[0u32; 3] } else { &gpu_indices[..] }),
            usage: wgpu::BufferUsages::INDEX,
        });
        let instance_buffer = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("instances"),
            contents: bytemuck::cast_slice(&transforms),
            usage: wgpu::BufferUsages::VERTEX,
        });
        parts.sort_by_key(|p| {
            let layer = surface_layer(p.surface);
            if layer == 0 {
                let surface_order = match p.surface {
                    Some(WorldSurface::Solid) => 0u8,
                    Some(WorldSurface::Cutout) => 1,
                    Some(WorldSurface::Cable) => 2,
                    _ => 3,
                };
                (layer, surface_order, u8::from(!p.baked_solid), u8::from(p.layered_terrain), p.page, p.material)
            } else {
                // Preserve authored overlay/decal/translucent draw order.
                (layer, 0, 0, 0, 0, 0)
            }
        });
        let l0_end = parts.partition_point(|p| surface_layer(p.surface) == 0);
        let l1_end = parts.partition_point(|p| surface_layer(p.surface) <= 1);
        let layer_ranges = [0..l0_end, l0_end..l1_end, l1_end..parts.len()];
        texture_refs.extend(uploaded_img.into_values());
        let plain = self.tint(CLAY, None);
        Mesh {
            vertices, ibuf, instance_buffer, parts,
            layer_ranges,
            world_textures: Default::default(),
            part_normals,
            part_pbrs,
            part_details,
            _texture_refs: texture_refs,
            plain,
            sphere: m.sphere,
            visibility_bounds: world.visibility_bounds,
            cast_shadows: world.cast_shadows,
            clip_loaded_tiles: world.clip_loaded_tiles,
            baked_solid_shadows,
            hair: m.hair.iter().filter_map(|(h, mat, range)| {
                let (tint, textured) = &appearances[mat];
                let copies = world.transforms.get(range.start as usize..range.end as usize)?;
                self.make_hair(h, textured.as_ref().unwrap_or(tint).clone(), copies)
            }).collect(),
        }
    }

}

impl Drop for Gpu {
    fn drop(&mut self) {
        if self.owns_device {
            self.device.destroy();
        }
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
        let bc_features = adapter.features() & wgpu::Features::TEXTURE_COMPRESSION_BC;
        let bc_supported = bc_features.contains(wgpu::Features::TEXTURE_COMPRESSION_BC);
        let timer_features = if gpu_timer_requested() {
            adapter.features()
                & (wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS)
        } else {
            wgpu::Features::empty()
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("chomp-render"),
            required_features: bc_features | timer_features,
            required_limits: adapter.limits(),
            ..Default::default()
        }))
        .map_err(|e| format!("no GPU device: {e}"))?;
        Self::new_with_device(device, queue, bc_supported, COLOR, true)
    }

    fn new_with_device(
        device: wgpu::Device,
        queue: wgpu::Queue,
        bc_supported: bool,
        output_format: wgpu::TextureFormat,
        owns_device: bool,
    ) -> Result<Self, String> {
        // Building every pipeline compiles dozens of shaders. Several renderers
        // doing it at once on D3D12 can exhaust the shader compiler's memory
        // (E_OUTOFMEMORY) or stall it, so setups take turns.
        static SETUP: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _setup = SETUP.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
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
        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let tint_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                tex_entry(1),
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
                tex_entry(3),
                tex_entry(4),
                tex_entry(5),
                tex_entry(6),
                tex_entry(7),
                tex_entry(8),
                tex_entry(9),
                tex_entry(10),
                wgpu::BindGroupLayoutEntry {
                    binding: 11,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 12,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                tex_entry(14),
                wgpu::BindGroupLayoutEntry {
                    binding: 15,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 13,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let sun_map_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sun shadow map"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0, visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1, visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison), count: None,
                },
            ],
        });
        let sun_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("sun shadow depth"),
            size: wgpu::Extent3d { width: SUN_MAP_SIZE, height: SUN_MAP_SIZE, depth_or_array_layers: 3 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: DEPTH,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let sun_depth_array = sun_texture.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        let sun_depth_layers: [wgpu::TextureView; 3] = std::array::from_fn(|layer| {
            sun_texture.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_array_layer: layer as u32,
                array_layer_count: Some(1),
                ..Default::default()
            })
        });
        let sun_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            compare: Some(wgpu::CompareFunction::LessEqual),
            min_filter: wgpu::FilterMode::Linear, mag_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let sun_map = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sun shadow map"), layout: &sun_map_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&sun_depth_array) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sun_sampler) },
            ],
        });
        let sun_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sun depth"), bind_group_layouts: &[Some(&global_layout)], ..Default::default()
        });
        let sun_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("sun depth"), layout: Some(&sun_layout),
            vertex: wgpu::VertexState {
                module: &shader, entry_point: Some("sun_depth_vs"), compilation_options: Default::default(),
                buffers: &[
                    Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<Vertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x3],
                    }),
                    Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<WorldTransform>() as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &wgpu::vertex_attr_array![3 => Float32x3, 4 => Float32x4, 5 => Float32x3],
                    }),
                ],
            },
            fragment: None,
            primitive: Default::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH, depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: Default::default(),
                bias: wgpu::DepthBiasState { constant: 2, slope_scale: 2.2, clamp: 0.0 },
            }),
            multisample: Default::default(), multiview_mask: None, cache: None,
        });
        let sun_cutout_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sun cutout depth"),
            bind_group_layouts: &[Some(&global_layout), Some(&tint_layout)],
            ..Default::default()
        });
        let sun_cutout_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("sun cutout depth"), layout: Some(&sun_cutout_layout),
            vertex: wgpu::VertexState {
                module: &shader, entry_point: Some("sun_cutout_vs"), compilation_options: Default::default(),
                buffers: &[
                    Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<Vertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2, 6 => Unorm8x4],
                    }),
                    Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<WorldTransform>() as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &wgpu::vertex_attr_array![3 => Float32x3, 4 => Float32x4, 5 => Float32x3, 9 => Unorm8x4],
                    }),
                ],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("sun_cutout_fs"),
                compilation_options: Default::default(),
                targets: &[],
            }),
            primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH, depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: Default::default(),
                bias: wgpu::DepthBiasState { constant: 2, slope_scale: 2.2, clamp: 0.0 },
            }),
            multisample: Default::default(), multiview_mask: None, cache: None,
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&global_layout), Some(&tint_layout), Some(&sun_map_layout)],
            ..Default::default()
        });
        let hair_draw_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hair draw"),
            entries: &[
                storage_entry(0, wgpu::ShaderStages::VERTEX, true),
                wgpu::BindGroupLayoutEntry {
                    binding: 1, visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                storage_entry(2, wgpu::ShaderStages::VERTEX, true),
            ],
        });
        let hair_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("hair strands"),
            bind_group_layouts: &[Some(&global_layout), Some(&tint_layout), Some(&sun_map_layout), Some(&hair_draw_layout)],
            ..Default::default()
        });
        let hair_shadow_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("hair shadow"),
            bind_group_layouts: &[Some(&global_layout), None, None, Some(&hair_draw_layout)],
            ..Default::default()
        });
        let hair_shadow_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("hair shadow"),
            layout: Some(&hair_shadow_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("hair_shadow_vs"),
                compilation_options: Default::default(),
                buffers: &[None, Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<WorldTransform>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![3 => Float32x3, 4 => Float32x4, 5 => Float32x3],
                })],
            },
            fragment: None,
            primitive: Default::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH, depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(), multiview_mask: None, cache: None,
        });
        let line_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("lines"), source: wgpu::ShaderSource::Wgsl(LINE_SHADER.into()) });
        let line_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&global_layout)], ..Default::default() });
        let sky_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("daylight sky"),
            source: wgpu::ShaderSource::Wgsl(SKY_SHADER.into()),
        });
        let post_src = if output_format.is_srgb() {
            POST_SHADER.to_string() + WATER_OVER
        } else {
            assert!(POST_SHADER.contains("// encode_output"));
            POST_SHADER.replace(
                "return vec4<f32>(c, 1.0); // encode_output",
                "return vec4<f32>(linear_to_srgb(c), 1.0);",
            ) + WATER_OVER
        };
        let post_shader_msaa = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("post process msaa"),
            source: wgpu::ShaderSource::Wgsl(post_src.as_str().into()),
        });
        let post_shader_1x_src = post_src.replace("texture_depth_multisampled_2d", "texture_depth_2d");
        let post_shader_1x = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("post process 1x"),
            source: wgpu::ShaderSource::Wgsl(post_shader_1x_src.into()),
        });
        let build_sampled = |samples: u32| -> SampledPipelines {
            let make_pipeline = |surface, terrain, horizon_clip: bool| {
                let coverage = surface == Some(WorldSurface::Coverage);
                let cable = surface == Some(WorldSurface::Cable);
                let overlay = matches!(surface, Some(WorldSurface::Overlay | WorldSurface::GroundDecal));
                let translucent = matches!(surface, Some(WorldSurface::Translucent | WorldSurface::ModelTranslucent));
                let glass = matches!(surface, Some(WorldSurface::ModelGlassFilter | WorldSurface::ModelGlassShine));
                let sign = surface == Some(WorldSurface::ModelSign);
                let blended = overlay || translucent || glass || sign;
                let fragment = match surface {
                    Some(WorldSurface::Overlay) => "overlay",
                    Some(WorldSurface::GroundDecal) => "ground_decal",
                    Some(WorldSurface::Translucent | WorldSurface::ModelTranslucent) => "translucent",
                    Some(WorldSurface::ModelGlassFilter) => "glass_filter",
                    Some(WorldSurface::ModelGlassShine) => "glass_shine",
                    Some(WorldSurface::ModelSign) => "model_sign",
                    Some(WorldSurface::Solid) if horizon_clip => "solid_horizon",
                    Some(WorldSurface::Solid | WorldSurface::Coverage) => "solid",
                    Some(WorldSurface::Cable) => "cable_fs",
                    Some(WorldSurface::Cutout) => if samples > 1 { "cutout" } else { "cutout_1x" },
                    Some(WorldSurface::ModelHair) => "hair_fs",
                    None => "fs",
                };
                let mut color = wgpu::ColorTargetState::from(HDR_COLOR);
                if blended { color.blend = Some(wgpu::BlendState::ALPHA_BLENDING); }
                if glass {
                    let filter = surface == Some(WorldSurface::ModelGlassFilter);
                    let (src_factor, dst_factor) = if filter { (wgpu::BlendFactor::Zero, wgpu::BlendFactor::Src) } else { (wgpu::BlendFactor::One, wgpu::BlendFactor::One) };
                    let component = wgpu::BlendComponent { src_factor, dst_factor, operation: wgpu::BlendOperation::Add };
                    color.blend = Some(wgpu::BlendState { color: component, alpha: component });
                    color.write_mask = wgpu::ColorWrites::COLOR;
                }
                if surface == Some(WorldSurface::Cutout) {
                    color.write_mask = wgpu::ColorWrites::COLOR;
                }
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("mesh"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(if coverage { "coverage" } else if cable { "cable_vs" } else if terrain { "terrain_vs" } else { "vs" }),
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
                            attributes: &wgpu::vertex_attr_array![3 => Float32x3, 4 => Float32x4, 5 => Float32x3, 9 => Unorm8x4],
                        }),
                        Some(wgpu::VertexBufferLayout {
                            array_stride: std::mem::size_of::<TerrainVertex>() as u64,
                            step_mode: wgpu::VertexStepMode::Vertex,
                            attributes: &wgpu::vertex_attr_array![7 => Float32x2, 8 => Unorm8x4],
                        }),
                    ][..if terrain { 3 } else { 2 }],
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
                    depth_write_enabled: Some(!coverage && !blended),
                    depth_compare: Some(match surface {
                        Some(WorldSurface::Coverage) => wgpu::CompareFunction::Equal,
                        Some(WorldSurface::Overlay | WorldSurface::GroundDecal | WorldSurface::Translucent) => wgpu::CompareFunction::GreaterEqual,
                        Some(WorldSurface::ModelSign | WorldSurface::ModelTranslucent | WorldSurface::ModelGlassFilter | WorldSurface::ModelGlassShine) => wgpu::CompareFunction::LessEqual,
                        Some(WorldSurface::ModelHair) => wgpu::CompareFunction::Less,
                        Some(_) => wgpu::CompareFunction::Greater,
                        None => wgpu::CompareFunction::Less,
                    }),
                    stencil: Default::default(),
                    bias: if overlay {
                        wgpu::DepthBiasState { constant: 4, slope_scale: 1., clamp: 0. }
                    } else if sign {
                        wgpu::DepthBiasState { constant: -4, slope_scale: -1., clamp: 0. }
                    } else { Default::default() },
                }),
                multisample: wgpu::MultisampleState {
                    count: samples,
                    alpha_to_coverage_enabled: samples > 1 && surface == Some(WorldSurface::Cutout),
                    ..Default::default()
                },
                multiview_mask: None,
                cache: None,
                })
            };
            let pipeline = make_pipeline(None, false, false);
            let solid_pipeline = make_pipeline(Some(WorldSurface::Solid), false, false);
            let horizon_solid_pipeline = make_pipeline(Some(WorldSurface::Solid), false, true);
            let terrain_pipeline = make_pipeline(Some(WorldSurface::Solid), true, false);
            let cutout_pipeline = make_pipeline(Some(WorldSurface::Cutout), false, false);
            let cable_pipeline = make_pipeline(Some(WorldSurface::Cable), false, false);
            let overlay_pipeline = make_pipeline(Some(WorldSurface::Overlay), false, false);
            let ground_decal_pipeline = make_pipeline(Some(WorldSurface::GroundDecal), false, false);
            let translucent_pipeline = make_pipeline(Some(WorldSurface::Translucent), false, false);
            let glass_filter_pipeline = make_pipeline(Some(WorldSurface::ModelGlassFilter), false, false);
            let glass_shine_pipeline = make_pipeline(Some(WorldSurface::ModelGlassShine), false, false);
            let sign_pipeline = make_pipeline(Some(WorldSurface::ModelSign), false, false);
            let model_translucent_pipeline = make_pipeline(Some(WorldSurface::ModelTranslucent), false, false);
            let coverage_pipeline = make_pipeline(Some(WorldSurface::Coverage), false, false);
            let hair_pipeline = make_pipeline(Some(WorldSurface::ModelHair), false, false);
            let hair_strands = |depth_compare| device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("hair strands"),
                layout: Some(&hair_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("hair_vs"),
                    compilation_options: Default::default(),
                    buffers: &[None, Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<WorldTransform>() as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &wgpu::vertex_attr_array![3 => Float32x3, 4 => Float32x4, 5 => Float32x3, 9 => Unorm8x4],
                    })],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("hair_strand_fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState::from(HDR_COLOR))],
                }),
                primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(depth_compare),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState { count: samples, ..Default::default() },
                multiview_mask: None,
                cache: None,
            });
            // The World's fly camera keeps depth reversed (near is 1).
            let hair_strands_pipeline = hair_strands(wgpu::CompareFunction::Less);
            let hair_strands_reversed_pipeline = hair_strands(wgpu::CompareFunction::Greater);
            let make_lines = |vertex: &str, fragment: &str| device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("lines"),
                layout: Some(&line_layout),
                vertex: wgpu::VertexState {
                    module: &line_shader,
                    entry_point: Some(vertex),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout { array_stride: 12, step_mode: wgpu::VertexStepMode::Vertex, attributes: &wgpu::vertex_attr_array![0 => Float32x3] })],
                },
                fragment: Some(wgpu::FragmentState { module: &line_shader, entry_point: Some(fragment), compilation_options: Default::default(), targets: &[Some(HDR_COLOR.into())] }),
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::LineList, ..Default::default() },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState { count: samples, ..Default::default() },
                multiview_mask: None,
                cache: None,
            });
            let line_pipeline = make_lines("vs", "fs");
            let wire_pipeline = make_lines("vs_wire", "fs_wire");
            let grid_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("floor grid"),
                layout: Some(&line_layout),
                vertex: wgpu::VertexState {
                    module: &line_shader,
                    entry_point: Some("vs_grid"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout { array_stride: 16, step_mode: wgpu::VertexStepMode::Vertex, attributes: &wgpu::vertex_attr_array![0 => Float32x4] })],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &line_shader,
                    entry_point: Some("fs_grid"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format: HDR_COLOR, blend: Some(wgpu::BlendState::ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })],
                }),
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::LineList, ..Default::default() },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState { count: samples, ..Default::default() },
                multiview_mask: None,
                cache: None,
            });
            let sky_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("daylight sky"),
                layout: Some(&line_layout),
                vertex: wgpu::VertexState {
                    module: &sky_shader, entry_point: Some("vs"),
                    compilation_options: Default::default(), buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &sky_shader, entry_point: Some("fs"),
                    compilation_options: Default::default(), targets: &[Some(HDR_COLOR.into())],
                }),
                primitive: Default::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH, depth_write_enabled: Some(false),
                    depth_compare: Some(wgpu::CompareFunction::Equal),
                    stencil: Default::default(), bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState { count: samples, ..Default::default() },
                multiview_mask: None,
                cache: None,
            });
            let post_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("post layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Depth,
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: samples > 1,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 3,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });
            let post_shader = if samples > 1 { &post_shader_msaa } else { &post_shader_1x };
            let post_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("post pipeline layout"),
                bind_group_layouts: &[Some(&global_layout), Some(&post_layout)],
                ..Default::default()
            });
            let make_post_pipeline = |label, entry, format| {
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some(label),
                    layout: Some(&post_pipeline_layout),
                    vertex: wgpu::VertexState {
                        module: post_shader,
                        entry_point: Some("vs"),
                        compilation_options: Default::default(),
                        buffers: &[],
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: post_shader,
                        entry_point: Some(entry),
                        compilation_options: Default::default(),
                        targets: &[Some(format)],
                    }),
                    primitive: Default::default(),
                    depth_stencil: None,
                    multisample: Default::default(),
                    multiview_mask: None,
                    cache: None,
                })
            };
            let bloom_extract_pipeline = make_post_pipeline("bloom extract", "bloom_extract_fs", HDR_COLOR.into());
            let bloom_blur_pipeline = make_post_pipeline("bloom blur", "bloom_blur_fs", HDR_COLOR.into());
            let post_pipeline = make_post_pipeline("aces gtao post", "post_fs", output_format.into());
            SampledPipelines {
                pipeline, solid_pipeline, horizon_solid_pipeline, terrain_pipeline, cutout_pipeline, cable_pipeline,
                overlay_pipeline, ground_decal_pipeline, translucent_pipeline, model_translucent_pipeline, glass_filter_pipeline, glass_shine_pipeline, sign_pipeline, coverage_pipeline, hair_pipeline, hair_strands_pipeline, hair_strands_reversed_pipeline,
                line_pipeline, wire_pipeline, grid_pipeline, sky_pipeline,
                bloom_extract_pipeline, bloom_blur_pipeline, post_pipeline, post_layout,
            }
        };
        let msaa_4x = build_sampled(SAMPLES);
        let msaa_1x = build_sampled(1);
        let post_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("post sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let taa_src = if output_format.is_srgb() {
            TAA_SHADER.to_string() + WATER_OVER
        } else {
            assert!(TAA_SHADER.contains("// encode_output"));
            TAA_SHADER.replace(
                "return vec4<f32>(c, 1.0); // encode_output",
                "return vec4<f32>(linear_to_srgb(c), 1.0);",
            ) + WATER_OVER
        };
        let taa_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("taa"),
            source: wgpu::ShaderSource::Wgsl(taa_src.into()),
        });
        let taa_uniform_entry = wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let taa_float_tex = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let taa_smp_entry = wgpu::BindGroupLayoutEntry {
            binding: 4,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let taa_resolve_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("taa resolve layout"),
            entries: &[
                taa_uniform_entry,
                taa_float_tex(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                taa_float_tex(3),
                taa_smp_entry,
            ],
        });
        let taa_present_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("taa present layout"),
            entries: &[
                taa_uniform_entry,
                taa_float_tex(3),
                taa_smp_entry,
                taa_float_tex(5),
            ],
        });
        let make_taa_pipeline = |label, bg_layout: &wgpu::BindGroupLayout, entry, format: wgpu::TextureFormat| {
            let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(&global_layout), Some(bg_layout)],
                ..Default::default()
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pl),
                vertex: wgpu::VertexState {
                    module: &taa_shader,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &taa_shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(format.into())],
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let taa_resolve_pipeline = make_taa_pipeline("taa resolve", &taa_resolve_layout, "taa_resolve_fs", HDR_COLOR);
        let taa_present_pipeline = make_taa_pipeline("taa present", &taa_present_layout, "taa_present_fs", output_format);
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
        let horizon_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("horizon uniforms"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let horizon_globals = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &global_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: horizon_uniform.as_entire_binding() }],
        });
        let interior_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("interior uniforms"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let interior_globals = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &global_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: interior_uniform.as_entire_binding() }],
        });
        let sun_uniforms: [wgpu::Buffer; 3] = std::array::from_fn(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("sun cascade uniforms"),
                size: std::mem::size_of::<Uniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let sun_globals: [wgpu::BindGroup; 3] = std::array::from_fn(|i| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &global_layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: sun_uniforms[i].as_entire_binding() }],
            })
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
        let white = Arc::new(upload_image(&device, &queue, &Image { width: 1, height: 1, rgba: vec![255; 4] }));
        let flat_normal = Arc::new(upload_pixels(&device, &queue, &Image { width: 1, height: 1, rgba: vec![128, 128, 255, 255] }, false));
        let neutral_pbr = Arc::new(upload_pixels(&device, &queue, &Image { width: 1, height: 1, rgba: vec![0, 210, 128, 255] }, false));
        let neutral_mask = Arc::new(upload_pixels(&device, &queue, &Image { width: 1, height: 1, rgba: vec![0, 0, 128, 255] }, false));
        let empty_atlas = Arc::new(upload_atlas(&device, &queue, &DetailAtlas { width: 1, height: 1, layers: 1, mips: vec![vec![128, 128, 128, 255]] }));
        let (hair_grow, hair_grow_layout) = hair_grow_pipeline(&device);
        let uploader = MeshUploader {
            hair_grow,
            hair_grow_layout,
            hair_draw_layout: hair_draw_layout.clone(),
            device: device.clone(),
            queue: queue.clone(),
            tint_layout,
            sampler,
            white,
            flat_normal,
            neutral_pbr,
            neutral_mask,
            atlas: Arc::new(Mutex::new(None)),
            empty_atlas,
            no_regions: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("no garment regions"),
                size: std::mem::size_of::<[[f32; 4]; 8 * REGION_VECTORS]>() as u64,
                usage: wgpu::BufferUsages::UNIFORM,
                mapped_at_creation: false,
            }),
            layer_masks: Default::default(),
            bc_supported,
            cache: Arc::new(Mutex::new(std::collections::HashMap::new())),
            images: Default::default(),
        };
        let timer = GpuTimer::new(&device, &queue);
        Ok(Self {
            device, queue, owns_device, timer, msaa_4x, msaa_1x, post_sampler,
            taa_resolve_layout, taa_present_layout, taa_resolve_pipeline, taa_present_pipeline,
            sun_pipeline, sun_cutout_pipeline, hair_shadow_pipeline, sun_depth_layers, sun_map, sun_uniforms, sun_globals,
            sun_cached_clip: [None; 3], sun_cached_shadows: 2, lines: None, wire: None, floor: None,
            uniform, globals, horizon_uniform, horizon_globals, interior_uniform, interior_globals, uploader,
            target_gen: 0, target: None, taa: None,
            taa_prev_vp: None, taa_prev_eye: None, taa_prev_key: None,
            taa_jitter_index: 0, taa_valid_frames: 0, pass: 0, model_sun: None,
            mesh: None, tiles: Default::default(),
        })
    }

    fn reset_taa(&mut self) {
        self.taa_prev_vp = None;
        self.taa_prev_eye = None;
        self.taa_prev_key = None;
        self.taa_valid_frames = 0;
    }

    fn upload(&mut self, id: u64, m: UploadMesh<'_>, world: Option<&WorldInstances>) {
        // Kept until then: the new one may share its textures.
        let before = self.mesh.take();
        self.mesh = Some((id, self.uploader.make_mesh(m, world, false)));
        drop(before);
        self.sun_cached_clip = [None; 3];
        self.reset_taa();
    }

    fn world_texture(&mut self, tile: Option<u64>, material: u16, image: Option<&WorldTexture>) {
        let mesh = match tile {
            Some(tile) => self.tiles.get_mut(&tile),
            None => self.mesh.as_mut().map(|(_, mesh)| mesh),
        };
        let Some(mesh) = mesh else { return };
        if let Some(tex) = image {
            let (view, _) = self.uploader.upload_cached_world_texture(tex, true);
            let normal_map = mesh.part_normals.get(&material).map(|v| v.as_ref());
            let pbr_map = mesh.part_pbrs.get(&material).map(|v| v.as_ref());
            let detail = mesh.part_details.get(&material).map(|(d, m, dirt, em)| (d, m.as_deref(), dirt.as_deref(), em.as_deref()));
            let bg = self.uploader.material([1., 1., 1.], Some(&view), None, None, normal_map, pbr_map, detail, None, None, None);
            mesh.world_textures.insert(material, (bg, view));
        } else {
            mesh.world_textures.remove(&material);
        }
    }

    fn line_buffer(&self, points: &[[f32; 3]]) -> Option<(wgpu::Buffer, u32)> {
        use wgpu::util::DeviceExt;
        // As many as one buffer holds, in whole segments.
        let most = (self.device.limits().max_buffer_size / 12).min(u32::MAX as u64) as usize;
        let n = points.len().min(most) & !1;
        (n > 0).then(|| {
            let buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("lines"), contents: bytemuck::cast_slice(&points[..n]), usage: wgpu::BufferUsages::VERTEX });
            (buf, n as u32)
        })
    }

    fn set_lines(&mut self, points: &[[f32; 3]]) {
        self.lines = self.line_buffer(points);
    }

    fn set_wire(&mut self, points: &[[f32; 3]]) {
        self.wire = self.line_buffer(points);
    }

    fn set_floor(&mut self, points: &[[f32; 4]]) {
        use wgpu::util::DeviceExt;
        let n = points.len() & !1;
        self.floor = (n > 0).then(|| {
            let buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("floor grid"), contents: bytemuck::cast_slice(&points[..n]), usage: wgpu::BufferUsages::VERTEX });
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
            tint: model.tints.get(i).copied().unwrap_or([255; 4]),
        }).collect();
        self.queue.write_buffer(&mesh.vertices[0].1, 0, bytemuck::cast_slice(&vertices));
    }

    fn target(&mut self, w: u32, h: u32, samples: u32, need_readback: bool) {
        if self.target.as_ref().is_some_and(|t| {
            t.w == w && t.h == h && t.samples == samples && (!need_readback || t.readback.is_some())
        }) {
            return;
        }
        let tex = |label, tw, th, format, samples, usage| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: tw, height: th, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let (bw, bh) = ((w / 4).max(1), (h / 4).max(1));
        let msaa = (samples > 1).then(|| {
            tex("hdr msaa", w, h, HDR_COLOR, samples, wgpu::TextureUsages::RENDER_ATTACHMENT)
                .create_view(&Default::default())
        });
        let hdr_resolve = tex("hdr resolve", w, h, HDR_COLOR, 1, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());
        let bloom_a = tex("bloom a", bw, bh, HDR_COLOR, 1, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());
        let bloom_b = tex("bloom b", bw, bh, HDR_COLOR, 1, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());
        let depth = tex("depth", w, h, DEPTH, samples, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());
        let post_layout = if samples > 1 { &self.msaa_4x.post_layout } else { &self.msaa_1x.post_layout };
        let make_post_bg = |bloom_view: &wgpu::TextureView| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: post_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&hdr_resolve) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(bloom_view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&depth) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&self.post_sampler) },
                ],
            })
        };
        let bloom_extract_bg = make_post_bg(&bloom_b);
        let bloom_blur_bg = make_post_bg(&bloom_a);
        let post_bg = make_post_bg(&bloom_b);
        let (padded, resolve, resolve_view, readback) = if need_readback {
            let resolve = tex("resolve", w, h, COLOR, 1, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC);
            let resolve_view = resolve.create_view(&Default::default());
            let padded = (w * 4).div_ceil(256) * 256;
            let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("readback"),
                size: padded as u64 * h as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            (padded, Some(resolve), Some(resolve_view), Some(readback))
        } else {
            (0, None, None, None)
        };
        self.target_gen += 1;
        self.target = Some(Target {
            target_gen: self.target_gen,
            w, h, samples, padded, msaa, hdr_resolve, bloom_a, bloom_b,
            bloom_extract_bg, bloom_blur_bg, post_bg,
            resolve, resolve_view, depth, readback,
        });
    }

    fn ensure_taa_target(&mut self, out_w: u32, out_h: u32) {
        let t = self.target.as_ref().expect("target must exist before TAA target");
        let build_bgs = |hist_views: &[wgpu::TextureView; 2], taa_uniform: &wgpu::Buffer| {
            let resolve_bgs = std::array::from_fn(|i| {
                self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("taa resolve bg"),
                    layout: &self.taa_resolve_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: taa_uniform.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&t.hdr_resolve) },
                        wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&t.depth) },
                        wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&hist_views[i]) },
                        wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&self.post_sampler) },
                    ],
                })
            });
            let present_bgs = std::array::from_fn(|i| {
                self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("taa present bg"),
                    layout: &self.taa_present_layout,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: taa_uniform.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&hist_views[i]) },
                        wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&self.post_sampler) },
                        wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&t.bloom_b) },
                    ],
                })
            });
            (resolve_bgs, present_bgs)
        };
        if let Some(taa) = self.taa.as_mut()
            && taa.w == out_w
            && taa.h == out_h
        {
            if taa.bound_target_gen != t.target_gen {
                let (resolve_bgs, present_bgs) = build_bgs(&taa.hist_views, &taa.taa_uniform);
                taa.resolve_bgs = resolve_bgs;
                taa.present_bgs = present_bgs;
                taa.bound_target_gen = t.target_gen;
            }
            return;
        }
        let hist: [wgpu::Texture; 2] = std::array::from_fn(|i| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(if i == 0 { "taa hist 0" } else { "taa hist 1" }),
                size: wgpu::Extent3d { width: out_w, height: out_h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: HDR_COLOR,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
        });
        let hist_views: [wgpu::TextureView; 2] = std::array::from_fn(|i| hist[i].create_view(&Default::default()));
        let taa_uniform = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("taa uniforms"),
            size: std::mem::size_of::<TaaUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let (resolve_bgs, present_bgs) = build_bgs(&hist_views, &taa_uniform);
        self.taa = Some(TaaTarget {
            w: out_w,
            h: out_h,
            _hist: hist,
            hist_views,
            read_idx: 0,
            taa_uniform,
            resolve_bgs,
            present_bgs,
            bound_target_gen: t.target_gen,
        });
    }

    /// Strands of `mesh`'s hair: all of them close up, fewer and wider
    /// the farther its nearest copy is from the camera.
    fn draw_hair(&self, pass: &mut wgpu::RenderPass<'_>, p: &SampledPipelines, mesh: &Mesh, v: &View) {
        let eye = v.fly_eye.map(Vec3::from);
        pass.set_pipeline(if eye.is_some() { &p.hair_strands_reversed_pipeline } else { &p.hair_strands_pipeline });
        for h in &mesh.hair {
            let share = eye.map_or(1., |eye| {
                let near = h.places.iter().map(|&at| at.distance(eye)).fold(f32::INFINITY, f32::min);
                (HAIR_FULL_DETAIL / near.max(1e-3)).powi(2).clamp(0., 1.)
            });
            let drawn = ((h.strands as f32 * share) as u32).clamp(h.strands.min(HAIR_FEWEST), h.strands);
            if drawn == 0 {
                continue;
            }
            let widen = (h.strands as f32 / drawn as f32).sqrt();
            self.queue.write_buffer(&h.draw, 0, bytemuck::bytes_of(&HairDraw { points: h.points, strands: drawn, widen, _pad: 0 }));
            pass.set_bind_group(1, &h.look, &[]);
            pass.set_bind_group(3, &h.group, &[]);
            pass.set_vertex_buffer(1, h.instances.slice(..));
            pass.set_index_buffer(h.indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..h.ends[drawn as usize - 1], 0, 0..h.copies);
        }
    }

    fn draw_mesh(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        p: &SampledPipelines,
        mesh: &Mesh,
        v: &View,
        layer: u8,
        planes: &[Vec4; 6],
        stats: &mut FrameProfileStats,
    ) {
        let range = mesh.layer_ranges[layer as usize].clone();
        if layer == 0 && !mesh.hair.is_empty() {
            self.draw_hair(pass, p, mesh, v);
        }
        if range.is_empty() {
            return;
        }
        let mut page = usize::MAX;
        let eye = v.fly_eye.map(Vec3::from);
        pass.set_index_buffer(mesh.ibuf.slice(..), wgpu::IndexFormat::Uint32);
        pass.set_vertex_buffer(1, mesh.instance_buffer.slice(..));
        let mut current_surface: (Option<WorldSurface>, bool, bool) = (None, false, false);
        let mut current_look: *const wgpu::BindGroup = std::ptr::null();
        pass.set_pipeline(&p.pipeline);
        let horizon_clip = mesh.clip_loaded_tiles;
        for part in &mesh.parts[range] {
            if let (Some(eye), Some((point, reach))) = (eye, part.visibility)
                && eye.distance_squared(point) > reach * reach
            {
                stats.culled += 1;
                continue;
            }
            if let Some((lo, hi)) = part.bounds
                && !box_in_frustum(planes, lo, hi)
            {
                stats.culled += 1;
                continue;
            }
            if page != part.page {
                page = part.page;
                pass.set_vertex_buffer(0, mesh.vertices[page].1.slice(..));
                if let Some(buffer) = &mesh.vertices[page].2 {
                    pass.set_vertex_buffer(2, buffer.slice(..));
                }
            }
            let terrain = part.layered_terrain && v.shading.textured()
                && mesh.vertices[page].2.is_some();
            let use_horizon_solid = horizon_clip && !terrain && part.surface == Some(WorldSurface::Solid);
            if (part.surface, terrain, use_horizon_solid) != current_surface {
                current_surface = (part.surface, terrain, use_horizon_solid);
                stats.pipe_switches += 1;
                pass.set_pipeline(if terrain { &p.terrain_pipeline } else if use_horizon_solid { &p.horizon_solid_pipeline } else { match part.surface {
                    Some(WorldSurface::Solid) => &p.solid_pipeline,
                    Some(WorldSurface::Cutout) => &p.cutout_pipeline,
                    Some(WorldSurface::Cable) => &p.cable_pipeline,
                    Some(WorldSurface::Overlay) => &p.overlay_pipeline,
                    Some(WorldSurface::GroundDecal) => &p.ground_decal_pipeline,
                    Some(WorldSurface::Translucent) => &p.translucent_pipeline,
                    Some(WorldSurface::ModelTranslucent) => &p.model_translucent_pipeline,
                    Some(WorldSurface::ModelGlassFilter) => &p.glass_filter_pipeline,
                    Some(WorldSurface::ModelGlassShine) => &p.glass_shine_pipeline,
                    Some(WorldSurface::ModelSign) => &p.sign_pipeline,
                    Some(WorldSurface::Coverage) => &p.coverage_pipeline,
                    Some(WorldSurface::ModelHair) => &p.hair_pipeline,
                    _ => &p.pipeline,
                } });
            }
            let texture = mesh.world_textures.get(&part.material).map(|(bg, _)| bg).or(part.textured.as_ref());
            let look = match (v.shading, texture) {
                (s, Some(t)) if s.textured() => t,
                (Shading::Materials, _) => &part.tint,
                (s, None) if s.textured() && part.material >= WORLD_BUILDING_MATERIAL => &part.tint,
                (_, _) => &mesh.plain,
            };
            let look_ptr: *const wgpu::BindGroup = look;
            if look_ptr != current_look {
                current_look = look_ptr;
                stats.bg_switches += 1;
                pass.set_bind_group(1, look, &[]);
            }
            let inst_count = part.instances.end - part.instances.start;
            stats.draws[layer as usize] += 1;
            stats.tris += (part.count as u64 / 3) * inst_count as u64;
            pass.draw_indexed(part.start..part.start + part.count, -(mesh.vertices[page].0 as i32), part.instances.clone());
        }
    }

    fn draw_sun_depth_cascade(&self, enc: &mut wgpu::CommandEncoder, cascade: usize, clip: Mat4, main: Option<&Mesh>, allow_cutouts: bool) {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("sun depth"),
            color_attachments: &[],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.sun_depth_layers[cascade],
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.), store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        let mut cutout_mode = false;
        let mut current_cutout_bg: *const wgpu::BindGroup = std::ptr::null();
        pass.set_pipeline(&self.sun_pipeline);
        pass.set_bind_group(0, &self.sun_globals[cascade], &[]);
        let planes = frustum(clip);
        let render_cutouts = allow_cutouts && cascade == 0;
        for mesh in main.into_iter().chain(self.tiles.values()) {
            if !mesh.cast_shadows {
                continue;
            }
            if let Some((lo, hi)) = mesh.visibility_bounds
                && !box_in_frustum(&planes, lo, hi)
            {
                continue;
            }
            pass.set_index_buffer(mesh.ibuf.slice(..), wgpu::IndexFormat::Uint32);
            pass.set_vertex_buffer(1, mesh.instance_buffer.slice(..));
            let mut page = usize::MAX;
            // Submit all baked static Solid geometry for this tile in one draw call per page.
            if !mesh.baked_solid_shadows.is_empty() {
                if cutout_mode {
                    cutout_mode = false;
                    current_cutout_bg = std::ptr::null();
                    pass.set_pipeline(&self.sun_pipeline);
                }
                for (bpage, range, binst) in &mesh.baked_solid_shadows {
                    if page != *bpage {
                        page = *bpage;
                        pass.set_vertex_buffer(0, mesh.vertices[page].1.slice(..));
                    }
                    pass.draw_indexed(range.clone(), -(mesh.vertices[page].0 as i32), *binst..*binst + 1);
                }
            }
            for part in &mesh.parts[mesh.layer_ranges[0].clone()] {
                // Skip distance-culled grass scatter, already-batched static Solid geometry, and off-frustum parts.
                if part.visibility.is_some() || part.baked_solid {
                    continue;
                }
                if let Some((lo, hi)) = part.bounds
                    && !box_in_frustum(&planes, lo, hi)
                {
                    continue;
                }
                let is_cutout = match part.surface {
                    Some(WorldSurface::Solid) => false,
                    Some(WorldSurface::Cutout) if render_cutouts => true,
                    // Layer 0 is sorted Solid -> Cutout -> Cable, so once past Solid/Cutout we can stop.
                    _ => break,
                };
                if is_cutout != cutout_mode {
                    cutout_mode = is_cutout;
                    current_cutout_bg = std::ptr::null();
                    pass.set_pipeline(if cutout_mode { &self.sun_cutout_pipeline } else { &self.sun_pipeline });
                }
                if cutout_mode {
                    let bg = mesh.world_textures.get(&part.material)
                        .map(|(bg, _)| bg)
                        .or(part.textured.as_ref())
                        .unwrap_or(&mesh.plain);
                    let bg_ptr: *const wgpu::BindGroup = bg;
                    if bg_ptr != current_cutout_bg {
                        current_cutout_bg = bg_ptr;
                        pass.set_bind_group(1, bg, &[]);
                    }
                }
                if page != part.page {
                    page = part.page;
                    pass.set_vertex_buffer(0, mesh.vertices[page].1.slice(..));
                }
                pass.draw_indexed(part.start..part.start + part.count, -(mesh.vertices[page].0 as i32), part.instances.clone());
            }
        }
    }

    /// What of the lone model `mesh` stands in the light `clip` looks from,
    /// into the first shadow map: all it has but glass and decals.
    fn draw_model_shadow(&self, enc: &mut wgpu::CommandEncoder, clip: Mat4, mesh: &Mesh) {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("model shadow"),
            color_attachments: &[],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.sun_depth_layers[0],
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.), store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        pass.set_bind_group(0, &self.sun_globals[0], &[]);
        pass.set_index_buffer(mesh.ibuf.slice(..), wgpu::IndexFormat::Uint32);
        pass.set_vertex_buffer(1, mesh.instance_buffer.slice(..));
        let planes = frustum(clip);
        for part in &mesh.parts[mesh.layer_ranges[0].clone()] {
            if part.bounds.is_some_and(|(lo, hi)| !box_in_frustum(&planes, lo, hi)) {
                continue;
            }
            match mesh.world_textures.get(&part.material).map(|(bg, _)| bg).or(part.textured.as_ref()) {
                Some(look) if part.surface != Some(WorldSurface::Solid) => {
                    pass.set_pipeline(&self.sun_cutout_pipeline);
                    pass.set_bind_group(1, look, &[]);
                }
                _ => pass.set_pipeline(&self.sun_pipeline),
            }
            let (first, vertices, _) = &mesh.vertices[part.page];
            pass.set_vertex_buffer(0, vertices.slice(..));
            pass.draw_indexed(part.start..part.start + part.count, -(*first as i32), part.instances.clone());
        }
        pass.set_pipeline(&self.hair_shadow_pipeline);
        for h in &mesh.hair {
            pass.set_bind_group(3, &h.group, &[]);
            pass.set_vertex_buffer(1, h.instances.slice(..));
            pass.set_index_buffer(h.indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..h.ends[h.strands as usize - 1], 0, 0..h.copies);
        }
    }

    fn clamp_dimensions(&self, width: u32, height: u32) -> (u32, u32) {
        let max_dim = self.device.limits().max_texture_dimension_2d.max(1);
        let (mut w, mut h) = (width.max(1), height.max(1));
        if w > max_dim || h > max_dim {
            let scale = (max_dim as f32 / w as f32).min(max_dim as f32 / h as f32);
            w = ((w as f32 * scale).floor() as u32).clamp(1, max_dim);
            h = ((h as f32 * scale).floor() as u32).clamp(1, max_dim);
        }
        (w, h)
    }

    fn encode_frame(&mut self, v: &View, out_view: &wgpu::TextureView, out_size: (u32, u32), enc: &mut wgpu::CommandEncoder) {
        let (w, h) = self.clamp_dimensions(v.width, v.height);
        let (out_w, out_h) = self.clamp_dimensions(out_size.0, out_size.1);
        let samples = if v.msaa && !v.taa { SAMPLES } else { 1 };
        self.target(w, h, samples, false);
        if v.taa {
            self.ensure_taa_target(out_w, out_h);
        } else {
            self.taa = None;
            self.reset_taa();
        }
        let v = View { width: w, height: h, ..*v };
        if self.sun_cached_shadows != v.shadows {
            self.sun_cached_shadows = v.shadows;
            self.sun_cached_clip = [None; 3];
        }
        let main = self.mesh.as_ref().map(|(_, mesh)| mesh);
        let (cam, light, eye_dir) = camera(main.map_or(WORLD_TILES_BOUNDS, |mesh| mesh.sphere), &v);
        let (jx, jy, render_cam) = if v.taa {
            let idx = (self.taa_jitter_index % 16) + 1;
            let jx = halton(idx, 2) - 0.5;
            let jy = halton(idx, 3) - 0.5;
            let cam_jittered = Mat4::from_translation(Vec3::new(2.0 * jx / w as f32, 2.0 * jy / h as f32, 0.0)) * cam;
            (jx, jy, cam_jittered)
        } else if self.pass > 0 {
            let (jx, jy) = (halton(self.pass, 2) - 0.5, halton(self.pass, 3) - 0.5);
            (0.0, 0.0, Mat4::from_translation(Vec3::new(2.0 * jx / w as f32, 2.0 * jy / h as f32, 0.0)) * cam)
        } else {
            (0.0, 0.0, cam)
        };
        let t = self.target.as_ref().unwrap();
        let p = if samples > 1 { &self.msaa_4x } else { &self.msaa_1x };
        let lin = |c: f32| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) };
        let daylight = v.daylight && v.fly_eye.is_some();
        let color = v.background.map(lin);
        let (mut sun_rgb, mut fog_rgb, mut zenith_rgb, exposure) = match v.time_of_day {
            1 => ([2.05, 1.72, 1.32], [0.68, 0.64, 0.62], [0.14, 0.30, 0.56], 0.75),
            2 => ([2.45, 1.38, 0.68], [0.76, 0.52, 0.36], [0.12, 0.22, 0.46], 0.78),
            3 => ([1.35, 0.68, 0.42], [0.34, 0.26, 0.34], [0.04, 0.07, 0.18], 0.88),
            _ => ([2.15, 2.02, 1.82], [0.55, 0.67, 0.80], [0.11, 0.28, 0.60], 0.72),
        };
        match v.weather {
            1 => {
                sun_rgb = sun_rgb.map(|c| c * 0.72);
                fog_rgb = [fog_rgb[0] * 0.90 + 0.05, fog_rgb[1] * 0.92 + 0.05, fog_rgb[2] * 0.96 + 0.05];
                zenith_rgb = zenith_rgb.map(|c| c * 0.82 + 0.05);
            }
            2 => {
                sun_rgb = sun_rgb.map(|c| c * 0.42);
                let luma = fog_rgb[0] * 0.25 + fog_rgb[1] * 0.50 + fog_rgb[2] * 0.25;
                fog_rgb = [luma * 0.78 + 0.10, luma * 0.80 + 0.11, luma * 0.86 + 0.13];
                zenith_rgb = [zenith_rgb[0] * 0.45 + 0.14, zenith_rgb[1] * 0.48 + 0.16, zenith_rgb[2] * 0.55 + 0.20];
            }
            _ => {}
        }
        let lighting = v.lighting.filter(|_| daylight);
        if let Some(l) = lighting {
            sun_rgb = l.direct;
            fog_rgb = l.horizon;
            zenith_rgb = l.zenith;
        }
        let light = lighting.map_or(light, |l| Vec3::from(l.direction).normalize());
        // Timecycle light arrives already exposed by the game's own auto-exposure.
        let exposure = if lighting.is_some() { 1. } else { exposure };
        let fog = if daylight { fog_rgb } else { color };
        let bg = color.map(f64::from);
        let position = Vec3::from(v.fly_eye.unwrap_or_default());
        let desired_sun_clip: [Mat4; 3] = if daylight {
            [0usize, 1, 2].map(|cascade| {
                let range = SUN_RANGES[cascade];
                let lead = (range * 0.65).min(85.);
                let center = position - eye_dir.truncate().extend(0.) * lead;
                let depth_half = (range * 2.).max(140.);
                let view = glam::camera::rh::view::look_at_mat4(light * depth_half, Vec3::ZERO, Vec3::Z);
                let snap_texels = match cascade { 0 => 4., 1 => 8., _ => 16. };
                let texel = (2. * range / SUN_MAP_SIZE as f32) * snap_texels;
                let projected = view.transform_vector3(center);
                let z_snap = (texel * 2.).max(0.5);
                let snapped = Vec3::new(
                    (projected.x / texel).round() * texel,
                    (projected.y / texel).round() * texel,
                    (projected.z / z_snap).round() * z_snap,
                );
                let offset = view.inverse().transform_vector3(snapped);
                glam::camera::rh::proj::directx::orthographic(-range, range, -range, range, 0., depth_half * 2.)
                    * view * Mat4::from_translation(-offset)
            })
        } else {
            [Mat4::IDENTITY; 3]
        };
        // Amortize moving shadow-cascade updates: always fill uninitialized cascades immediately,
        // but refresh at most one already-cached cascade per frame so flight stays smooth.
        let cascade_count: usize = match v.shadows {
            0 => 0,
            1 => 2,
            _ => 3,
        };
        let allow_cutout_shadows = v.shadows >= 2;
        let mut active_sun_clip = desired_sun_clip;
        let mut cascades_to_render = [false; 3];
        if daylight && cascade_count > 0 {
            let mut updated_cached = false;
            for cascade in 0..cascade_count {
                match self.sun_cached_clip[cascade] {
                    None => {
                        cascades_to_render[cascade] = true;
                    }
                    Some(prev) if prev != desired_sun_clip[cascade] => {
                        if !updated_cached {
                            cascades_to_render[cascade] = true;
                            updated_cached = true;
                        } else {
                            active_sun_clip[cascade] = prev;
                        }
                    }
                    Some(prev) => {
                        active_sun_clip[cascade] = prev;
                    }
                }
            }
        }
        // A lone model in sunlight: one shadow map over what the view shows of it.
        let model_sun = main.filter(|_| v.shading == Shading::Realistic && v.fly_eye.is_none()).map(|mesh| {
            let (center, radius) = mesh.sphere;
            let mid = render_cam.inverse().project_point3(Vec3::new(0., 0., 0.5));
            let eye = {
                let e = render_cam.inverse() * Vec4::new(0., 0., 1., 0.);
                e.truncate() / e.w
            };
            let ahead = (mid - eye).normalize_or(-eye_dir);
            let dist = (center - eye).dot(ahead).max(radius * 0.02);
            let seen = dist * (field_of_view(&v) * 0.5).tan() * 1f32.max(w as f32 / h as f32) * 1.5;
            // All of it, or around what the view is on.
            let (at, half) = if seen < radius { (eye + ahead * dist, seen) } else { (center, radius) };
            let depth = 4. * radius;
            let up = if light.z.abs() > 0.95 { Vec3::X } else { Vec3::Z };
            let view = glam::camera::rh::view::look_at_mat4(at + light * depth * 0.5, at, up);
            (glam::camera::rh::proj::directx::orthographic(-half, half, -half, half, 0., depth) * view, half, depth)
        });
        // The passes of a picture at rest all see the first one's.
        let held_sun = self.model_sun.filter(|_| self.pass > 0);
        let model_sun = if model_sun.is_some() { held_sun.or(model_sun) } else { None };
        self.model_sun = model_sun;
        if let Some((clip, ..)) = model_sun {
            active_sun_clip[0] = clip;
            self.sun_cached_clip[0] = None;
        }
        let fog_far = if v.far_horizon { 11_000.0 } else { 378.0 };
        let tile_cull = if v.far_horizon { 14_000.0 } else { 378.0 };
        let u = Uniforms {
            mvp: render_cam.to_cols_array_2d(),
            inv_mvp: render_cam.inverse().to_cols_array_2d(),
            light: light.extend((field_of_view(&v) * 0.5).tan()).to_array(),
            eye: eye_dir.extend(f32::from(daylight)).to_array(),
            fog_color: Vec3::from(fog).extend(f32::from(main.is_none())).to_array(),
            camera_position: position.extend(h as f32).to_array(),
            sun_color: Vec3::from(sun_rgb).extend(fog_far).to_array(),
            sky_zenith: Vec3::from(zenith_rgb).extend(exposure).to_array(),
            sun_clip: active_sun_clip.map(|m| m.to_cols_array_2d()),
            sun_params: [f32::from(v.clouds), v.shadows as f32, if lighting.is_some() { -1. } else { v.time_of_day as f32 }, 1. / SUN_MAP_SIZE as f32],
            env_params: [
                lighting.map_or(v.weather as f32, |l| l.cloud_cover.clamp(0., 1.) * 2.),
                0.0,
                f32::from(v.water),
                f32::from(v.gtao),
            ],
            local_lights: v.local_lights,
            local_light_colors: v.local_light_colors,
            local_light_dirs: v.local_light_dirs,
            horizon_clip: [0, 0, 128, 0],
            sky_ambient: lighting.map_or([0.; 4], |l| Vec3::from(l.ambient).extend(0.).to_array()),
            water_extinction: (Vec3::from(v.water_optics.extinction)
                * lighting.map_or(Vec3::ONE, |l| Vec3::from(l.water.extinction)))
            .extend(0.)
            .to_array(),
            water_scattering: (Vec3::from(v.water_optics.scattering)
                * lighting.map_or(Vec3::ONE, |l| Vec3::from(l.water.scattering)))
            .extend(WATER_GLOW)
            .to_array(),
            filmic_a: lighting.map_or([0.; 4], |l| [l.filmic[0], l.filmic[1], l.filmic[2], l.filmic[3]]),
            filmic_b: lighting.map_or([0.; 4], |l| [l.filmic[4], l.filmic[5], l.filmic[6], 1.]),
            water_phase: lighting.map_or([0.; 4], |l| Vec3::from(l.water.phase).extend(0.).to_array()),
            water_surface: lighting.map_or([0.5, 1., 0., 0.], |l| {
                [l.water.reflection, l.water.fog_opacity[0], l.water.fog_opacity[1], 1.]
            }),
            debug: model_sun.map_or([v.shading.debug_code(), 0., 0., 0.], |(_, half, depth)| [0., 1., half, depth]),
            isolate_min: v.isolate.map_or([0.; 4], |(lo, _)| [lo[0], lo[1], lo[2], 1.]),
            isolate_max: v.isolate.map_or([0., 0., 0., self.pass as f32], |(_, hi)| [hi[0], hi[1], hi[2], self.pass as f32]),
            fog_params: lighting.map_or([0.; 4], |l| [l.fog[0], l.fog[1], l.fog[2], 1.]),
        };
        self.queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&u));
        let mut hu = u;
        hu.horizon_clip = v.horizon_tile_mask;
        self.queue.write_buffer(&self.horizon_uniform, 0, bytemuck::bytes_of(&hu));
        // Interior tiles sit under a roof/shell: attenuate unoccluded outdoor sky
        // and direct sun so warm interior local lights and window bounce read cleanly.
        let mut iu = u;
        for ch in 0..3 {
            iu.sky_ambient[ch] *= 0.42;
            iu.sun_color[ch] *= 0.35;
        }
        self.queue.write_buffer(&self.interior_uniform, 0, bytemuck::bytes_of(&iu));
        let encode_start = std::time::Instant::now();
        let mut stats = FrameProfileStats::default();
        // Reject tiles outside the view or entirely behind the distance fog, then sort
        // front-to-back (with the 12 km horizon last) so hardware Early-Z rejects occluded geometry.
        let planes = frustum(cam);
        let camera_xy = Vec3::from(v.fly_eye.unwrap_or_default()).truncate();
        let hidden = |id: u64| {
            if id == HORIZON_SCENE {
                v.hidden_scenes & HIDE_HORIZON != 0
            } else {
                id & INTERIOR_SCENE_BIT != 0 && v.hidden_scenes & HIDE_INTERIORS != 0
            }
        };
        let mut visible: Vec<_> = self.tiles.iter().filter(|(id, _)| !hidden(**id)).map(|(id, mesh)| (*id & INTERIOR_SCENE_BIT != 0, mesh)).filter(|(_, mesh)| {
            let Some((lo, hi)) = mesh.visibility_bounds else { return true };
            if camera_xy.distance_squared(camera_xy.clamp(lo.truncate(), hi.truncate())) > tile_cull * tile_cull {
                return false;
            }
            box_in_frustum(&planes, lo, hi)
        }).collect();
        visible.sort_unstable_by(|(_, a), (_, b)| {
            a.clip_loaded_tiles.cmp(&b.clip_loaded_tiles).then_with(|| {
                let dist = |m: &Mesh| {
                    if let Some((lo, hi)) = m.visibility_bounds {
                        camera_xy.distance_squared(camera_xy.clamp(lo.truncate(), hi.truncate()))
                    } else {
                        m.sphere.0.truncate().distance_squared(camera_xy)
                    }
                };
                dist(a).total_cmp(&dist(b))
            })
        });
        if daylight && cascade_count > 0 {
            for cascade in 0..cascade_count {
                if cascades_to_render[cascade] {
                    let clip = active_sun_clip[cascade];
                    let mut cu = u;
                    cu.mvp = clip.to_cols_array_2d();
                    self.queue.write_buffer(&self.sun_uniforms[cascade], 0, bytemuck::bytes_of(&cu));
                    self.draw_sun_depth_cascade(enc, cascade, clip, main, allow_cutout_shadows);
                    self.sun_cached_clip[cascade] = Some(clip);
                    stats.shadow_cascades += 1;
                }
            }
        }
        if let (Some((clip, ..)), Some(mesh), None) = (model_sun, main, held_sun) {
            let mut cu = u;
            cu.mvp = clip.to_cols_array_2d();
            self.queue.write_buffer(&self.sun_uniforms[0], 0, bytemuck::bytes_of(&cu));
            self.draw_model_shadow(enc, clip, mesh);
            stats.shadow_cascades += 1;
        }
        {
            let (color_view, resolve_target, color_store) = if let Some(msaa) = t.msaa.as_ref() {
                (msaa, Some(&t.hdr_resolve), wgpu::StoreOp::Discard)
            } else {
                (&t.hdr_resolve, None, wgpu::StoreOp::Store)
            };
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("mesh"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: color_view,
                    depth_slice: None,
                    resolve_target,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: bg[0], g: bg[1], b: bg[2], a: 1.0 }),
                        store: color_store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &t.depth,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(if v.fly_eye.is_some() { 0.0 } else { 1.0 }), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_pipeline(&p.pipeline);
            pass.set_bind_group(0, &self.globals, &[]);
            pass.set_bind_group(2, &self.sun_map, &[]);
            // 0 = outdoor globals, 1 = horizon globals, 2 = interior globals.
            let mut active_globals: u8 = 0;
            for layer in 0..=2 {
                for (is_interior, mesh) in main.into_iter().map(|m| (false, m)).chain(visible.iter().copied()) {
                    let want_globals: u8 = if mesh.clip_loaded_tiles { 1 } else if is_interior { 2 } else { 0 };
                    if want_globals != active_globals {
                        active_globals = want_globals;
                        let bg = match active_globals {
                            1 => &self.horizon_globals,
                            2 => &self.interior_globals,
                            _ => &self.globals,
                        };
                        pass.set_bind_group(0, bg, &[]);
                    }
                    self.draw_mesh(&mut pass, p, mesh, &v, layer, &planes, &mut stats);
                }
                // Draw volumetric sky after opaque layer 0 with depth Equal (0.0) so hardware
                // Early-Z skips every pixel occluded by buildings, roads, and terrain.
                if layer == 0 && daylight {
                    pass.set_pipeline(&p.sky_pipeline);
                    pass.set_bind_group(0, &self.globals, &[]);
                    pass.draw(0..3, 0..1);
                    active_globals = 0;
                    pass.set_pipeline(&p.pipeline);
                    pass.set_bind_group(2, &self.sun_map, &[]);
                }
            }
            if active_globals != 0 {
                pass.set_bind_group(0, &self.globals, &[]);
            }
            if let Some((points, n)) = self.wire.as_ref().filter(|_| v.shading == Shading::Wireframe) {
                pass.set_pipeline(&p.wire_pipeline);
                pass.set_bind_group(0, &self.globals, &[]);
                pass.set_vertex_buffer(0, points.slice(..));
                pass.draw(0..*n, 0..1);
            }
            if let Some((points, n)) = self.floor.as_ref().filter(|_| v.floor_grid && !daylight && v.fly_eye.is_none() && v.look_from.is_none()) {
                pass.set_pipeline(&p.grid_pipeline);
                pass.set_bind_group(0, &self.globals, &[]);
                pass.set_vertex_buffer(0, points.slice(..));
                pass.draw(0..*n, 0..1);
            }
            if let Some((points, n)) = self.lines.as_ref() {
                pass.set_pipeline(&p.line_pipeline);
                pass.set_bind_group(0, &self.globals, &[]);
                pass.set_vertex_buffer(0, points.slice(..));
                pass.draw(0..*n, 0..1);
            }
        }
        if daylight {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("bloom extract"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &t.bloom_a,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass.set_pipeline(&p.bloom_extract_pipeline);
            pass.set_bind_group(0, &self.globals, &[]);
            pass.set_bind_group(1, &t.bloom_extract_bg, &[]);
            pass.draw(0..3, 0..1);
        }
        if daylight {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("bloom blur"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &t.bloom_b,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass.set_pipeline(&p.bloom_blur_pipeline);
            pass.set_bind_group(0, &self.globals, &[]);
            pass.set_bind_group(1, &t.bloom_blur_bg, &[]);
            pass.draw(0..3, 0..1);
        }
        if v.taa {
            let key = (w, h, out_w, out_h, daylight, v.time_of_day, v.weather, v.water, v.clouds, v.gtao, v.shadows);
            let curr_eye = v.fly_eye.map(Vec3::from);
            let eye_ok = match (self.taa_prev_eye, curr_eye) {
                (Some(prev), Some(curr)) => prev.distance_squared(curr) <= 25.0 * 25.0,
                (None, None) => true,
                _ => false,
            };
            let history_valid = self.taa_prev_vp.is_some()
                && self.taa_prev_key == Some(key)
                && eye_ok;
            if !history_valid {
                self.taa_valid_frames = 0;
            }
            let blend_alpha = if history_valid {
                (1.0 / (self.taa_valid_frames + 1) as f32).max(0.12)
            } else {
                1.0
            };
            let tu = TaaUniforms {
                prev_vp: self.taa_prev_vp.unwrap_or(cam).to_cols_array_2d(),
                jitter_uv: [jx / w as f32, -jy / h as f32, out_w as f32, out_h as f32],
                params: [
                    blend_alpha,
                    if history_valid { 1.0 } else { 0.0 },
                    if w < out_w { 0.55 } else { 0.28 },
                    if v.fly_eye.is_some() { 1.0 } else { 0.0 },
                ],
            };
            let taa = self.taa.as_mut().unwrap();
            self.queue.write_buffer(&taa.taa_uniform, 0, bytemuck::bytes_of(&tu));
            let write_idx = 1 - taa.read_idx;
            {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("taa resolve"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &taa.hist_views[write_idx],
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    ..Default::default()
                });
                pass.set_pipeline(&self.taa_resolve_pipeline);
                pass.set_bind_group(0, &self.globals, &[]);
                pass.set_bind_group(1, &taa.resolve_bgs[taa.read_idx], &[]);
                pass.draw(0..3, 0..1);
            }
            {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("taa present"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: out_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    ..Default::default()
                });
                pass.set_pipeline(&self.taa_present_pipeline);
                pass.set_bind_group(0, &self.globals, &[]);
                pass.set_bind_group(1, &taa.present_bgs[write_idx], &[]);
                pass.draw(0..3, 0..1);
            }
            taa.read_idx = write_idx;
            self.taa_prev_vp = Some(cam);
            self.taa_prev_eye = curr_eye;
            self.taa_prev_key = Some(key);
            self.taa_jitter_index = self.taa_jitter_index.wrapping_add(1);
            self.taa_valid_frames = if history_valid { (self.taa_valid_frames + 1).min(64) } else { 1 };
        } else {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("aces gtao post"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: out_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass.set_pipeline(&p.post_pipeline);
            pass.set_bind_group(0, &self.globals, &[]);
            pass.set_bind_group(1, &t.post_bg, &[]);
            pass.draw(0..3, 0..1);
        }
        if profile_render_enabled() {
            static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n.is_multiple_of(60) {
                let aa_label = if v.taa {
                    if w < out_w || h < out_h { "taau" } else { "taa" }
                } else if samples > 1 {
                    "msaa4x"
                } else {
                    "off"
                };
                eprintln!(
                    "[chomp-render] {}x{}->{}x{} aa={} | tiles={}/{} | draws L0={} L1={} L2={} culled={} | tris={}k | shadows={} | pipe={} bg={} | cpu_encode={:.2}ms",
                    w, h, out_w, out_h, aa_label, visible.len(), self.tiles.len(),
                    stats.draws[0], stats.draws[1], stats.draws[2], stats.culled,
                    stats.tris / 1000, stats.shadow_cascades, stats.pipe_switches, stats.bg_switches,
                    encode_start.elapsed().as_secs_f32() * 1000.0,
                );
            }
        }
    }

    fn draw(&mut self, v: &View) -> (u32, u32, Vec<u8>, Option<f32>) {
        if v.width == 0 || v.height == 0 {
            return (0, 0, Vec::new(), None);
        }
        let (w, h) = self.clamp_dimensions(v.width, v.height);
        let samples = if v.msaa && !v.taa { SAMPLES } else { 1 };
        self.target(w, h, samples, true);
        let (resolve, resolve_view, readback, padded) = {
            let t = self.target.as_ref().unwrap();
            (
                t.resolve.as_ref().unwrap().clone(),
                t.resolve_view.as_ref().unwrap().clone(),
                t.readback.as_ref().unwrap().clone(),
                t.padded,
            )
        };
        let clamped_view = View { width: w, height: h, ..*v };
        let mut enc = self.device.create_command_encoder(&Default::default());
        if let Some(t) = &self.timer {
            enc.write_timestamp(&t.queries, 0);
        }
        self.encode_frame(&clamped_view, &resolve_view, (w, h), &mut enc);
        if let Some(t) = &self.timer {
            enc.write_timestamp(&t.queries, 1);
            enc.resolve_query_set(&t.queries, 0..2, &t.resolve, 0);
            enc.copy_buffer_to_buffer(&t.resolve, 0, &t.read, 0, 16);
        }
        enc.copy_texture_to_buffer(
            resolve.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(h) },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        let frame_submission = self.queue.submit([enc.finish()]);
        let slice = readback.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| ());
        if let Some(t) = &self.timer {
            t.read.slice(..).map_async(wgpu::MapMode::Read, |_| ());
        }
        let _ = self.device.poll(wgpu::PollType::Wait {
            submission_index: Some(frame_submission),
            timeout: None,
        });
        let gpu_ms = self.timer.as_ref().and_then(|t| {
            let ticks = t.read.slice(..).get_mapped_range().ok().map(|data| {
                let at = |i: usize| u64::from_le_bytes(data[i * 8..i * 8 + 8].try_into().unwrap());
                at(1).saturating_sub(at(0))
            });
            t.read.unmap();
            ticks.map(|ticks| ticks as f32 * t.period_ns / 1e6)
        });
        let row_bytes = (w * 4) as usize;
        let mut out = Vec::with_capacity(row_bytes * h as usize);
        if let Ok(data) = slice.get_mapped_range() {
            if padded as usize == row_bytes {
                out.extend_from_slice(&data[..row_bytes * h as usize]);
            } else {
                for row in data.chunks(padded as usize).take(h as usize) {
                    out.extend_from_slice(&row[..row_bytes]);
                }
            }
        }
        readback.unmap();
        out.resize(row_bytes * h as usize, 0);
        (w, h, out, gpu_ms)
    }
}

const CLAY: [f32; 3] = [0.62, 0.60, 0.57];

struct SrgbMipTables {
    linear: [u16; 256],
    srgb: [u8; 4096],
}

fn srgb_mip_tables() -> &'static SrgbMipTables {
    static TABLES: std::sync::OnceLock<SrgbMipTables> = std::sync::OnceLock::new();
    TABLES.get_or_init(|| SrgbMipTables {
        linear: std::array::from_fn(|i| {
            let srgb = i as f32 / 255.;
            let linear = if srgb <= 0.04045 {
                srgb / 12.92
            } else {
                ((srgb + 0.055) / 1.055).powf(2.4)
            };
            (linear * 65535.).round() as u16
        }),
        srgb: std::array::from_fn(|i| {
            let linear = i as f32 / 4095.;
            let srgb = if linear <= 0.0031308 {
                linear * 12.92
            } else {
                1.055 * linear.powf(1. / 2.4) - 0.055
            };
            (srgb * 255.).round() as u8
        }),
    })
}

/// The next mip of linear data: each channel the plain mean of its 2x2 block.
/// The fewest texels of a mip worth a thread of their own.
const MIP_TEXELS: usize = 1 << 14;

fn downsample_linear(level: &[u8], width: u32, height: u32, next: &mut [u8]) {
    let next_width = (width / 2).max(1);
    next.par_chunks_exact_mut(4).with_min_len(MIP_TEXELS).enumerate().for_each(|(index, pixel)| {
        let x = 2 * (index as u32 % next_width);
        let y = 2 * (index as u32 / next_width);
        let right = (x + 1).min(width - 1);
        let bottom = (y + 1).min(height - 1);
        let offsets = [(y * width + x), (y * width + right), (bottom * width + x), (bottom * width + right)].map(|i| i as usize * 4);
        for (c, out) in pixel.iter_mut().enumerate() {
            let sum: u32 = offsets.iter().map(|&i| u32::from(level[i + c])).sum();
            *out = ((sum + 2) / 4) as u8;
        }
    });
}

fn downsample_srgb(level: &[u8], width: u32, height: u32, next: &mut [u8]) {
    let tables = srgb_mip_tables();
    let next_width = (width / 2).max(1);
    next.par_chunks_exact_mut(4).with_min_len(MIP_TEXELS).enumerate().for_each(|(index, pixel)| {
        let x = 2 * (index as u32 % next_width);
        let y = 2 * (index as u32 / next_width);
        let right = (x + 1).min(width - 1);
        let bottom = (y + 1).min(height - 1);
        let offsets = [
            (y * width + x) as usize * 4,
            (y * width + right) as usize * 4,
            (bottom * width + x) as usize * 4,
            (bottom * width + right) as usize * 4,
        ];
        let coverage = offsets.map(|i| u32::from(level[i + 3]));
        let alpha: u32 = coverage.iter().sum();
        // Fully transparent blocks retain their RGB to avoid introducing a new edge color.
        let (weights, total) = match alpha {
            0 | 1020 => ([1; 4], 4),
            _ => (coverage, alpha),
        };
        for c in 0..3 {
            let linear_sum: u32 = offsets.iter().zip(weights)
                .map(|(&i, w)| u32::from(tables.linear[level[i + c] as usize]) * w)
                .sum();
            let average = (linear_sum + total / 2) / total;
            let slot = ((average * 4095 + 32767) / 65535) as usize;
            pixel[c] = tables.srgb[slot];
        }
        pixel[3] = (alpha / 4) as u8;
    });
}

fn upload_world_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    tex: &WorldTexture,
    srgb: bool,
    bc_supported: bool,
    fallback: &wgpu::TextureView,
) -> wgpu::TextureView {
    match &tex.data {
        WorldTextureData::Rgba(rgba) => upload_pixels(
            device,
            queue,
            &Image { width: tex.width, height: tex.height, rgba: rgba.clone() },
            srgb,
        ),
        WorldTextureData::Bc { format, mips } => {
            if !bc_supported || mips.is_empty() || tex.width < 4 || tex.height < 4 || tex.width % 4 != 0 || tex.height % 4 != 0 {
                return fallback.clone();
            }
            let (wgpu_format, block_bytes): (wgpu::TextureFormat, u32) = match (format, srgb) {
                (BcFormat::Bc1, true) => (wgpu::TextureFormat::Bc1RgbaUnormSrgb, 8),
                (BcFormat::Bc1, false) => (wgpu::TextureFormat::Bc1RgbaUnorm, 8),
                (BcFormat::Bc3, true) => (wgpu::TextureFormat::Bc3RgbaUnormSrgb, 16),
                (BcFormat::Bc3, false) => (wgpu::TextureFormat::Bc3RgbaUnorm, 16),
                (BcFormat::Bc4, _) => (wgpu::TextureFormat::Bc4RUnorm, 8),
                (BcFormat::Bc5, _) => (wgpu::TextureFormat::Bc5RgUnorm, 16),
                (BcFormat::Bc7, true) => (wgpu::TextureFormat::Bc7RgbaUnormSrgb, 16),
                (BcFormat::Bc7, false) => (wgpu::TextureFormat::Bc7RgbaUnorm, 16),
            };
            let max_levels = (32 - tex.width.max(tex.height).leading_zeros()).min(mips.len() as u32);
            // Count contiguous valid mips matching expected mip dimensions and byte lengths.
            let mut valid_levels = 0u32;
            for level in 0..max_levels {
                let (mw, mh, ref data) = mips[level as usize];
                let exp_w = (tex.width >> level).max(1);
                let exp_h = (tex.height >> level).max(1);
                let cols = mw.div_ceil(4);
                let rows = mh.div_ceil(4);
                let needed = (cols * rows * block_bytes) as usize;
                if mw != exp_w || mh != exp_h || data.len() < needed {
                    break;
                }
                valid_levels += 1;
            }
            if valid_levels == 0 {
                return fallback.clone();
            }
            let gpu_tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("bc texture"),
                size: wgpu::Extent3d { width: tex.width, height: tex.height, depth_or_array_layers: 1 },
                mip_level_count: valid_levels,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu_format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            for level in 0..valid_levels {
                let (mw, mh, ref data) = mips[level as usize];
                let cols = mw.div_ceil(4);
                let rows = mh.div_ceil(4);
                let needed = (cols * rows * block_bytes) as usize;
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &gpu_tex,
                        mip_level: level,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &data[..needed],
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(cols * block_bytes),
                        rows_per_image: Some(rows),
                    },
                    wgpu::Extent3d {
                        width: cols * 4,
                        height: rows * 4,
                        depth_or_array_layers: 1,
                    },
                );
            }
            gpu_tex.create_view(&Default::default())
        }
    }
}

/// An sRGB texture with its mip chain (box-filtered on the CPU).
fn upload_image(device: &wgpu::Device, queue: &wgpu::Queue, img: &Image) -> wgpu::TextureView {
    upload_pixels(device, queue, img, true)
}

/// Whether a material samples the second UV set (a dirt layer), which only
/// the terrain vertex stream carries.
fn uses_second_uv(m: &UploadMesh<'_>, mat: u16) -> bool {
    !m.terrain_vertices.is_empty()
        && m.details.get(mat as usize).and_then(Option::as_ref).is_some_and(|d| d.dirt.is_some())
}

/// The detail atlas as a linear 2D array with its mips.
fn upload_atlas(device: &wgpu::Device, queue: &wgpu::Queue, atlas: &DetailAtlas) -> wgpu::TextureView {
    let (w, h, layers) = (atlas.width.max(1), atlas.height.max(1), atlas.layers.max(1));
    let levels = (atlas.mips.len() as u32).max(1);
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("detail atlas"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: layers },
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (level, data) in atlas.mips.iter().enumerate() {
        let (lw, lh) = ((w >> level).max(1), (h >> level).max(1));
        if data.len() < (lw * lh * 4 * layers) as usize {
            break;
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: level as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(lw * 4), rows_per_image: Some(lh) },
            wgpu::Extent3d { width: lw, height: lh, depth_or_array_layers: layers },
        );
    }
    tex.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() })
}

fn upload_pixels(device: &wgpu::Device, queue: &wgpu::Queue, img: &Image, srgb: bool) -> wgpu::TextureView {
    let (w, h) = (img.width.max(1), img.height.max(1));
    // Linear data (normals, masks, fabric weave) needs its mips as much as
    // colour does: minified without them it sparkles on cloth and skin.
    let levels = 32 - w.max(h).leading_zeros();
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("texture"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: if srgb { wgpu::TextureFormat::Rgba8UnormSrgb } else { wgpu::TextureFormat::Rgba8Unorm },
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
        if srgb {
            downsample_srgb(&level, lw, lh, &mut next);
        } else {
            downsample_linear(&level, lw, lh, &mut next);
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

fn frustum(matrix: Mat4) -> [Vec4; 6] {
    let w = matrix.row(3);
    let [x, y, z] = [matrix.row(0), matrix.row(1), matrix.row(2)];
    [w + x, w - x, w + y, w - y, z, w - z]
}

fn box_in_frustum(planes: &[Vec4; 6], lo: Vec3, hi: Vec3) -> bool {
    planes.iter().all(|plane| {
        let normal = plane.truncate();
        let positive = Vec3::select(normal.cmpge(Vec3::ZERO), hi, lo);
        normal.dot(positive) + plane.w >= 0.
    })
}

fn halton(mut index: u32, base: u32) -> f32 {
    let mut f = 1.0f32;
    let mut r = 0.0f32;
    while index > 0 {
        f /= base as f32;
        r += f * (index % base) as f32;
        index /= base;
    }
    r
}

const CAMERA_FOV: f32 = 40f32.to_radians();

fn field_of_view(v: &View) -> f32 {
    if v.fov > 0. { v.fov.clamp(1f32.to_radians(), 170f32.to_radians()) } else { CAMERA_FOV }
}

fn camera((center, radius): (Vec3, f32), v: &View) -> (Mat4, Vec3, Vec3) {
    let fov = field_of_view(v);
    let dist = radius / (fov / 2.).sin() * v.zoom.max(0.01);
    let dir = Vec3::new(v.pitch.cos() * v.yaw.cos(), v.pitch.cos() * v.yaw.sin(), v.pitch.sin());
    let right = Vec3::Z.cross(dir).try_normalize().unwrap_or(Vec3::X);
    let up = dir.cross(right);
    let target = center + (right * v.pan[0] + up * v.pan[1]) * radius;
    let (eye, target, near, far) = if let Some(eye) = v.fly_eye {
        let eye = Vec3::from(eye);
        let far_cap = if v.far_horizon { 16_000. } else { 500. };
        (eye, eye - dir, 0.15, (eye.distance(center) + radius * 2.).max(far_cap))
    } else if let Some(eye) = v.look_from {
        let eye = Vec3::from(eye);
        (eye, eye - dir, 0.05, (eye.distance(center) + radius * 2.).max(200.))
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
    // Key light from above, or time-of-day sun preset in free flight.
    let light = if v.fly_eye.is_some() {
        match v.time_of_day {
            1 => Vec3::new(0.85, -0.35, 0.55).normalize(),
            2 => Vec3::new(-0.92, -0.32, 0.24).normalize(),
            3 => Vec3::new(-0.96, 0.18, 0.12).normalize(),
            _ => Vec3::new(-0.5, -0.4, 1.).normalize(),
        }
    } else if v.shading == Shading::Realistic {
        // The sun stays as high in the sky however the camera climbs: lit
        // from overhead, hair seen from above would show the skin under it.
        (dir.with_z(0.).normalize_or(up) - right * 0.6 + Vec3::Z * 1.2).normalize()
    } else {
        (dir + up * 0.8 - right * 0.6 + Vec3::Z * 0.4).normalize()
    };
    (proj * view, light, dir)
}

#[cfg(test)]
mod tests {
    #[test]
    fn mip_filters_color_in_linear_light_and_alpha_as_coverage() {
        let mut mip = [0; 4];
        let opaque = [0, 0, 0, 255, 255, 255, 255, 255];
        super::downsample_srgb(&opaque, 2, 1, &mut mip);
        assert_eq!(mip, [188, 188, 188, 255]);

        let transparent_edge = [0, 0, 0, 0, 255, 255, 255, 255];
        super::downsample_srgb(&transparent_edge, 2, 1, &mut mip);
        assert_eq!(mip, [255, 255, 255, 127]);
    }

    use super::*;

    #[test]
    fn wire_edges_keep_each_shared_edge_once() {
        let positions = [[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.]];
        // Two triangles sharing the edge 0-2: five edges, ten points.
        let edges = wire_edges(&positions, &[0, 1, 2, 0, 2, 3]);
        assert_eq!(edges.len(), 10);
        // An index past the vertices is skipped, not drawn.
        assert_eq!(wire_edges(&positions, &[0, 1, 9]).len(), 2);
    }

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

    #[test]
    fn layered_terrain_uses_the_lookup_uv_when_vertex_weight_is_zero() {
        let rgba = |pixel: [u8; 4]| Arc::new(WorldTexture::from_image(Image { width: 1, height: 1, rgba: pixel.to_vec() }));
        let red = rgba([255, 0, 0, 255]);
        let blue = rgba([0, 0, 255, 255]);
        let mask = Arc::new(WorldTexture::from_image(Image {
            width: 2,
            height: 1,
            rgba: vec![0, 0, 0, 255, 255, 0, 0, 255],
        }));
        let mut viewer = Viewer::new();
        let model = viewer.show_world(WorldUpload {
            geometry: Arc::new(WorldGeometry {
                positions: vec![[-1., 0., -1.], [1., 0., -1.], [0., 0., 1.]],
                indices: vec![0, 1, 2],
            }),
            normals: vec![[0., -1., 0.]; 3],
            uvs: vec![[0.25, 0.5]; 3],
            parts: vec![(0, 3, 0)],
            // The lookup's R weighs layer 0, the base texture.
            textures: vec![Some(red)],
            normal_maps: Vec::new(),
            pbr_maps: Vec::new(),
            details: Vec::new(),
            terrain_layers: [(0, [blue.clone(), blue.clone(), blue, mask])].into(),
            terrain_normals: Default::default(),
            terrain_vertices: vec![TerrainVertex { lookup_uv: [0.75, 0.5], weights: [0; 4] }; 3],
            hair: Vec::new(),
            instances: WorldInstances {
                transforms: vec![WorldTransform::IDENTITY],
                tints: vec![[255; 4]; 3],
                draws: vec![WorldDraw {
                    instances: 0..1,
                    vertices: 0..3,
                    visibility: None,
                    surface: WorldSurface::Solid,
                }],
                bounds: (Vec3::ZERO, 2.),
                visibility_bounds: None,
                cast_shadows: true,
                clip_loaded_tiles: false,
            },
        });
        viewer.view(View {
            width: 64,
            height: 48,
            yaw: -std::f32::consts::FRAC_PI_2,
            pitch: 0.,
            fly_eye: Some([0., -4., 0.]),
            background: [0.; 3],
            ..Default::default()
        });
        let start = std::time::Instant::now();
        let frame = loop {
            if let Some(frame) = viewer.take_frame().filter(|frame| frame.model == model) {
                break frame;
            }
            if let Some(error) = viewer.error() {
                eprintln!("GPU unavailable: {error}");
                return;
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(20));
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let center = &frame.bgra[(24 * 64 + 32) * 4..][..4];
        assert!(center[2] > 40 && center[2] > center[0], "center BGRA: {center:?}");
    }

    #[test]
    fn pbr_and_translucent_surfaces_render_on_gpu() {
        let rgba = |pixel: [u8; 4]| Arc::new(WorldTexture::from_image(Image { width: 1, height: 1, rgba: pixel.to_vec() }));
        let mut viewer = Viewer::new();
        let render = |viewer: &mut Viewer, pbr: [u8; 4], surface: WorldSurface| {
            let model = viewer.show_world(WorldUpload {
                geometry: Arc::new(WorldGeometry {
                    positions: vec![[-1., 0., -1.], [1., 0., -1.], [0., 0., 1.]],
                    indices: vec![0, 1, 2],
                }),
                normals: vec![[0., -1., 0.]; 3],
                uvs: vec![[0., 1.], [1., 1.], [0.5, 0.]],
                parts: vec![(0, 3, 0)],
                textures: vec![Some(rgba([140, 140, 140, 255]))],
                normal_maps: Vec::new(),
                pbr_maps: vec![Some(rgba(pbr))],
                details: Vec::new(),
                terrain_layers: Default::default(),
                terrain_normals: Default::default(),
                terrain_vertices: Vec::new(),
                hair: Vec::new(),
                instances: WorldInstances {
                    transforms: vec![WorldTransform::IDENTITY],
                    tints: vec![[255; 4]; 3],
                    draws: vec![WorldDraw {
                        instances: 0..1,
                        vertices: 0..3,
                        visibility: None,
                        surface,
                    }],
                    bounds: (Vec3::ZERO, 2.),
                    visibility_bounds: None,
                    cast_shadows: true,
                clip_loaded_tiles: false,
                },
            });
            viewer.view(View {
                width: 64,
                height: 48,
                yaw: -std::f32::consts::FRAC_PI_2,
                pitch: 0.,
                daylight: true,
                fly_eye: Some([0., -4., 0.]),
                background: [0.; 3],
                ..Default::default()
            });
            let start = std::time::Instant::now();
            loop {
                if let Some(frame) = viewer.take_frame().filter(|f| f.model == model) {
                    return Some(frame.bgra);
                }
                if viewer.error().is_some() {
                    return None;
                }
                assert!(start.elapsed() < std::time::Duration::from_secs(20));
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let Some(matte) = render(&mut viewer, [0, 240, 100, 255], WorldSurface::Solid) else { return };
        let glossy_metal = render(&mut viewer, [240, 40, 250, 255], WorldSurface::Solid).unwrap();
        let glass = render(&mut viewer, [0, 30, 200, 255], WorldSurface::Translucent).unwrap();
        let center = (24 * 64 + 32) * 4;
        assert_ne!(&matte[center..center + 3], &glossy_metal[center..center + 3]);
        assert!(glass[center] > 30 || glass[center + 2] > 30, "glass center: {:?}", &glass[center..center + 4]);
    }

    #[test]
    fn hdr_csm_gtao_daylight_renders_with_all_time_presets() {
        let rgba = |pixel: [u8; 4]| Arc::new(WorldTexture::from_image(Image { width: 1, height: 1, rgba: pixel.to_vec() }));
        let mut viewer = Viewer::new();
        let model = viewer.show_world(WorldUpload {
            geometry: Arc::new(WorldGeometry {
                positions: vec![[-2., 0., -2.], [2., 0., -2.], [0., 0., 2.]],
                indices: vec![0, 1, 2],
            }),
            normals: vec![[0., -1., 0.]; 3],
            uvs: vec![[0., 1.], [1., 1.], [0.5, 0.]],
            parts: vec![(0, 3, 0)],
            textures: vec![Some(rgba([180, 180, 180, 255]))],
            normal_maps: Vec::new(),
            pbr_maps: vec![Some(rgba([0, 190, 128, 255]))],
            details: Vec::new(),
            terrain_layers: Default::default(),
            terrain_normals: Default::default(),
            terrain_vertices: Vec::new(),
            hair: Vec::new(),
            instances: WorldInstances {
                transforms: vec![WorldTransform::IDENTITY],
                tints: vec![[255; 4]; 3],
                draws: vec![WorldDraw {
                    instances: 0..1,
                    vertices: 0..3,
                    visibility: None,
                    surface: WorldSurface::Solid,
                }],
                bounds: (Vec3::ZERO, 2.),
                visibility_bounds: None,
                cast_shadows: true,
                clip_loaded_tiles: false,
            },
        });
        let mut frames = Vec::new();
        for tod in 0..=3u8 {
            viewer.view(View {
                width: 64,
                height: 48,
                yaw: -std::f32::consts::FRAC_PI_2,
                pitch: 0.,
                daylight: true,
                time_of_day: tod,
                far_horizon: true,
                fly_eye: Some([0., -5., 0.]),
                background: [0.05; 3],
                ..Default::default()
            });
            let start = std::time::Instant::now();
            let frame = loop {
                if let Some(frame) = viewer.take_frame().filter(|f| f.model == model && f.view.time_of_day == tod) {
                    break frame;
                }
                if viewer.error().is_some() {
                    return;
                }
                assert!(start.elapsed() < std::time::Duration::from_secs(20));
                std::thread::sleep(std::time::Duration::from_millis(5));
            };
            frames.push(frame.bgra);
        }
        assert_ne!(frames[0], frames[2], "noon and golden hour should differ");
        assert_ne!(frames[0], frames[3], "noon and dusk should differ");
    }

    #[test]
    fn water_weather_and_local_lights_render_on_gpu() {
        let rgba = |pixel: [u8; 4]| Arc::new(WorldTexture::from_image(Image { width: 1, height: 1, rgba: pixel.to_vec() }));
        let mut viewer = Viewer::new();
        let model = viewer.show_world(WorldUpload {
            geometry: Arc::new(WorldGeometry {
                positions: vec![[-2., 0., -2.], [2., 0., -2.], [0., 0., 2.]],
                indices: vec![0, 1, 2],
            }),
            normals: vec![[0., -1., 0.]; 3],
            uvs: vec![[0., 1.], [1., 1.], [0.5, 0.]],
            parts: vec![(0, 3, 0)],
            textures: vec![Some(rgba([180, 180, 180, 255]))],
            normal_maps: Vec::new(),
            pbr_maps: vec![Some(rgba([0, 200, 128, 255]))],
            details: Vec::new(),
            terrain_layers: Default::default(),
            terrain_normals: Default::default(),
            terrain_vertices: Vec::new(),
            hair: Vec::new(),
            instances: WorldInstances {
                transforms: vec![WorldTransform::IDENTITY],
                tints: vec![[255; 4]; 3],
                draws: vec![WorldDraw {
                    instances: 0..1,
                    vertices: 0..3,
                    visibility: None,
                    surface: WorldSurface::Solid,
                }],
                bounds: (Vec3::ZERO, 4.),
                visibility_bounds: None,
                cast_shadows: true,
                clip_loaded_tiles: false,
            },
        });
        let capture = |viewer: &mut Viewer, view: View| -> Option<Vec<u8>> {
            viewer.view(view);
            let start = std::time::Instant::now();
            loop {
                if let Some(frame) = viewer.take_frame().filter(|f| f.model == model && f.view == view) {
                    return Some(frame.bgra);
                }
                if viewer.error().is_some() {
                    return None;
                }
                assert!(start.elapsed() < std::time::Duration::from_secs(20));
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let sea_view = View {
            width: 64,
            height: 48,
            yaw: 0.,
            pitch: 0.75,
            daylight: true,
            water: true,
            weather: 0,
            fly_eye: Some([0., -10., 8.]),
            background: [0.05; 3],
            ..Default::default()
        };
        let Some(with_water) = capture(&mut viewer, sea_view) else { return };
        let without_water = capture(&mut viewer, View { water: false, ..sea_view }).unwrap();
        assert_ne!(with_water, without_water, "toggling water should change sea-level render");
        let overcast = capture(&mut viewer, View { weather: 2, ..sea_view }).unwrap();
        assert_ne!(with_water, overcast, "overcast weather should alter lighting and sky");

        let wall_view = View {
            width: 64,
            height: 48,
            yaw: -std::f32::consts::FRAC_PI_2,
            pitch: 0.,
            daylight: true,
            time_of_day: 3,
            water: false,
            fly_eye: Some([0., -5., 0.]),
            background: [0.05; 3],
            ..Default::default()
        };
        let unlit = capture(&mut viewer, wall_view).unwrap();
        let mut local_lights = [[0.; 4]; MAX_LOCAL_LIGHTS];
        let mut local_light_colors = [[0.; 4]; MAX_LOCAL_LIGHTS];
        let local_light_dirs = [[0., 0., -1., -2.]; MAX_LOCAL_LIGHTS];
        local_lights[0] = [0., -2., 0., 12.];
        local_light_colors[0] = [1.0, 0.85, 0.65, 3.5];
        let lit = capture(&mut viewer, View {
            local_lights,
            local_light_colors,
            local_light_dirs,
            ..wall_view
        }).unwrap();
        let center = (24 * 64 + 32) * 4;
        assert!(lit[center + 2] > unlit[center + 2], "local point light should illuminate front-facing wall");
    }

    #[test]
    fn model_normal_map_changes_shading_without_changing_coverage() {
        use std::time::{Duration, Instant};
        let mut viewer = Viewer::new();
        let mut render = |normal_maps| {
            let id = viewer.show(Arc::new(Model {
                hair: None,
                tints: Vec::new(),
                pbr_maps: Vec::new(),
                details: Vec::new(),
                positions: vec![[-1., 0., -1.], [1., 0., -1.], [0., 0., 1.]],
                normals: vec![[0., -1., 0.]; 3],
                uvs: vec![[0., 1.], [1., 1.], [0.5, 0.]],
                indices: vec![0, 1, 2],
                parts: vec![(0, 3, 0)],
                textures: vec![Some(Arc::new(Image { width: 1, height: 1, rgba: vec![200, 200, 200, 255] }))],
                normal_maps,
            }));
            viewer.view(View { width: 64, height: 48, yaw: -std::f32::consts::FRAC_PI_2, pitch: 0., background: [0.; 3], ..Default::default() });
            let start = Instant::now();
            loop {
                if let Some(frame) = viewer.take_frame().filter(|f| f.model == id && f.width == 64) {
                    return Some(frame.bgra);
                }
                if let Some(error) = viewer.error() {
                    eprintln!("GPU unavailable: {error}");
                    return None;
                }
                assert!(start.elapsed() < Duration::from_secs(20), "model was not rendered");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let Some(base) = render(Vec::new()) else { return };
        let normal = Arc::new(Image { width: 1, height: 1, rgba: vec![252, 128, 128, 255] });
        let mapped = render(vec![Some(normal)]).expect("GPU rendered the baseline");
        let center = (24 * 64 + 32) * 4;
        assert!(base[center].abs_diff(mapped[center]) > 5);
        for (a, b) in base.chunks_exact(4).zip(mapped.chunks_exact(4)) {
            assert_eq!(a[..3] == [0; 3], b[..3] == [0; 3]);
        }
    }

    /// Draws a triangle on the GPU and reads it back (skipped without one).
    #[test]
    fn draws_offscreen() {
        let mut v = Viewer::new();
        let id = v.show(Arc::new(Model {
            hair: None,
            tints: Vec::new(),
            pbr_maps: Vec::new(),
            details: Vec::new(),
            positions: vec![[-1., 0., -1.], [1., 0., -1.], [0., 0., 1.]],
            normals: vec![[0., -1., 0.]; 3],
            uvs: Vec::new(),
            indices: vec![0, 1, 2],
            parts: vec![(0, 3, 0)],
            textures: Vec::new(),
            normal_maps: Vec::new(),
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
        let after_texture_change = || {
            let start = std::time::Instant::now();
            loop {
                if let Some(frame) = v.take_frame() { return frame; }
                assert!(start.elapsed().as_secs() < 20, "texture preview did not render");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let red = Arc::new(WorldTexture::from_image(Image {
            width: 1, height: 1, rgba: vec![255, 0, 0, 255],
        }));
        v.world_textures(id, vec![(0, Some(red))]);
        let textured = after_texture_change();
        let center = (24 * 64 + 32) * 4;
        assert!(textured.bgra[center + 2] > textured.bgra[center] + 40);
        v.world_textures(id, vec![(0, None)]);
        assert_eq!(after_texture_change().bgra, f.bgra);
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

    #[test]
    fn graphics_options_and_static_draw_batching_work() {
        let Ok(gpu) = Gpu::new() else { return };
        let rgba = |pixel: [u8; 4]| Arc::new(WorldTexture::from_image(Image { width: 1, height: 1, rgba: pixel.to_vec() }));
        let tex = rgba([180, 140, 120, 255]);
        // Two separate single-instance Solid draws sharing material 0 must batch into 1 DrawPart + 1 baked shadow range.
        let instances = WorldInstances {
            transforms: vec![
                WorldTransform { translation: [-1.5, 0., 0.], ..WorldTransform::IDENTITY },
                WorldTransform { translation: [1.5, 0., 0.], ..WorldTransform::IDENTITY },
            ],
            tints: vec![[255; 4]; 6],
            draws: vec![
                WorldDraw { instances: 0..1, vertices: 0..3, visibility: None, surface: WorldSurface::Solid },
                WorldDraw { instances: 1..2, vertices: 3..6, visibility: None, surface: WorldSurface::Solid },
            ],
            bounds: (Vec3::ZERO, 4.),
            visibility_bounds: None,
            cast_shadows: true,
            clip_loaded_tiles: false,
        };
        let mesh = gpu.uploader.make_mesh(UploadMesh {
            tints: &instances.tints,
            positions: &[[-1., 0., -1.], [1., 0., -1.], [0., 0., 1.], [-1., 0., -1.], [1., 0., -1.], [0., 0., 1.]],
            normals: &[[0., -1., 0.]; 6],
            uvs: &[[0., 1.], [1., 1.], [0.5, 0.], [0., 1.], [1., 1.], [0.5, 0.]],
            indices: &[0, 1, 2, 3, 4, 5],
            parts: &[(0, 3, 0), (3, 3, 0)],
            textures: TextureSource::World(&[Some(tex)]),
            normal_maps: TextureSource::World(&[]),
            pbr_maps: TextureSource::World(&[]),
            details: &[],
            terrain_layers: None,
            terrain_normals: None,
            terrain_vertices: &[],
            hair: Vec::new(),
            sphere: (Vec3::ZERO, 4.),
        }, Some(&instances), false);
        assert_eq!(mesh.parts.len(), 1, "two static Solid draws with same material must merge into 1 DrawPart");
        assert_eq!(mesh.layer_ranges[0], 0..1);
        assert!(mesh.parts[0].bounds.is_some(), "baked DrawPart must record world-space AABB for frustum culling");
        assert_eq!(mesh.baked_solid_shadows.len(), 1, "baked static Solid draws must emit 1 shadow range");
        assert_eq!(mesh.baked_solid_shadows[0].1.len(), 6);

        let rot90 = WorldTransform {
            translation: [10., 20., 30.],
            rotation: [0., 0., std::f32::consts::FRAC_1_SQRT_2, std::f32::consts::FRAC_1_SQRT_2],
            scale: [2., 3., 1.],
            tint: [255; 4],
        };
        let (lo, hi) = instanced_aabb(Vec3::ZERO, Vec3::ONE, &[rot90]).expect("finite AABB");
        assert!((lo - Vec3::new(7., 20., 30.)).length() < 1e-4);
        assert!((hi - Vec3::new(10., 22., 31.)).length() < 1e-4);

        // Verify live toggle between 4x MSAA and 1x MSAA + shadows/gtao/clouds off.
        let mut viewer = Viewer::new();
        let model = viewer.show_world(WorldUpload {
            geometry: Arc::new(WorldGeometry {
                positions: vec![[-1., 0., -1.], [1., 0., -1.], [0., 0., 1.], [-1., 0., -1.], [1., 0., -1.], [0., 0., 1.]],
                indices: vec![0, 1, 2, 3, 4, 5],
            }),
            normals: vec![[0., -1., 0.]; 6],
            uvs: vec![[0., 1.], [1., 1.], [0.5, 0.], [0., 1.], [1., 1.], [0.5, 0.]],
            parts: vec![(0, 3, 0), (3, 3, 0)],
            textures: vec![Some(rgba([180, 140, 120, 255]))],
            normal_maps: Vec::new(),
            pbr_maps: Vec::new(),
            details: Vec::new(),
            terrain_layers: Default::default(),
            terrain_normals: Default::default(),
            terrain_vertices: Vec::new(),
            hair: Vec::new(),
            instances,
        });
        for (msaa, shadows, gtao, clouds) in [(true, 2, true, true), (false, 0, false, false), (false, 1, true, false)] {
            let v = View {
                width: 64, height: 48, yaw: -std::f32::consts::FRAC_PI_2, pitch: 0.,
                daylight: true, msaa, shadows, gtao, clouds, fly_eye: Some([0., -5., 0.]),
                ..Default::default()
            };
            viewer.view(v);
            let start = std::time::Instant::now();
            loop {
                if let Some(frame) = viewer.take_frame().filter(|f| f.model == model && f.view == v) {
                    assert_eq!(frame.bgra.len(), 64 * 48 * 4);
                    break;
                }
                assert!(viewer.error().is_none(), "GPU error: {:?}", viewer.error());
                assert!(start.elapsed() < std::time::Duration::from_secs(20));
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }

    #[test]
    fn encode_frame_skips_readback_and_upscales_to_output_view() {
        let Ok(mut gpu) = Gpu::new() else { return };
        let out_tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("native out"),
            size: wgpu::Extent3d { width: 128, height: 96, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: COLOR,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let out_view = out_tex.create_view(&Default::default());
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        // Render at scaled 64x48 into 128x96 output view without allocating readback buffers.
        let v = View {
            width: 64,
            height: 48,
            daylight: true,
            msaa: false,
            fly_eye: Some([0., -5., 2.]),
            ..Default::default()
        };
        gpu.encode_frame(&v, &out_view, (128, 96), &mut enc);
        let t = gpu.target.as_ref().expect("target created");
        assert!(t.resolve.is_none());
        assert!(t.resolve_view.is_none());
        assert!(t.readback.is_none());
        assert_eq!((t.w, t.h), (64, 48));
        let idx = gpu.queue.submit([enc.finish()]);
        assert!(gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(idx), timeout: None }).is_ok());
    }

    #[test]
    fn encode_frame_supersamples_and_downsamples_to_output_view() {
        let Ok(mut gpu) = Gpu::new() else { return };
        let out_tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("downsampled out"),
            size: wgpu::Extent3d { width: 64, height: 48, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: COLOR,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let out_view = out_tex.create_view(&Default::default());
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        // Render at 128x96 internal resolution and downsample to 64x48 output view.
        let v = View {
            width: 128,
            height: 96,
            daylight: true,
            msaa: true,
            gtao: true,
            fly_eye: Some([0., -5., 2.]),
            ..Default::default()
        };
        gpu.encode_frame(&v, &out_view, (64, 48), &mut enc);
        let t = gpu.target.as_ref().expect("target created");
        assert!(t.resolve.is_none());
        assert!(t.readback.is_none());
        assert_eq!((t.w, t.h), (128, 96));
        let idx = gpu.queue.submit([enc.finish()]);
        assert!(gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(idx), timeout: None }).is_ok());

        // Also verify GPU safety clamp prevents exceeding max_texture_dimension_2d.
        let max_dim = gpu.device.limits().max_texture_dimension_2d;
        let (cw, ch) = gpu.clamp_dimensions(max_dim * 2, max_dim);
        assert!(cw <= max_dim && ch <= max_dim);
        assert_eq!((cw, ch), (max_dim, (max_dim / 2).max(1)));
    }

    #[test]
    fn shared_device_gpu_drop_does_not_destroy_borrowed_device() {
        let Ok(owner) = Gpu::new() else { return };
        let bc_supported = owner.device.features().contains(wgpu::Features::TEXTURE_COMPRESSION_BC);
        let borrowed = Gpu::new_with_device(
            owner.device.clone(),
            owner.queue.clone(),
            bc_supported,
            wgpu::TextureFormat::Bgra8Unorm,
            false,
        )
        .expect("borrowed device gpu");
        drop(borrowed);

        // If `drop(borrowed)` had called `device.destroy()`, submitting and polling on `owner`
        // would fail or lose the device.
        let mut enc = owner.device.create_command_encoder(&Default::default());
        let tex = owner.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("alive check"),
            size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: COLOR,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let v = View { width: 4, height: 4, msaa: false, ..Default::default() };
        let mut owner = owner;
        owner.encode_frame(&v, &view, (4, 4), &mut enc);
        let idx = owner.queue.submit([enc.finish()]);
        assert!(owner.device.poll(wgpu::PollType::Wait {
            submission_index: Some(idx),
            timeout: None,
        }).is_ok());
    }

    #[test]
    fn non_srgb_and_srgb_post_pipelines_match_encoded_output() {
        let Ok(mut srgb_gpu) = Gpu::new() else { return };
        let bc_supported = srgb_gpu.device.features().contains(wgpu::Features::TEXTURE_COMPRESSION_BC);
        let mut unorm_gpu = Gpu::new_with_device(
            srgb_gpu.device.clone(),
            srgb_gpu.queue.clone(),
            bc_supported,
            wgpu::TextureFormat::Bgra8Unorm,
            false,
        )
        .expect("non-srgb gpu");

        let read_pixel = |gpu: &mut Gpu, format: wgpu::TextureFormat| -> [u8; 4] {
            let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("post out"),
                size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = tex.create_view(&Default::default());
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            let v = View {
                width: 4,
                height: 4,
                daylight: false,
                msaa: false,
                background: [0.5, 0.25, 0.75],
                ..Default::default()
            };
            gpu.encode_frame(&v, &view, (4, 4), &mut enc);
            let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("post readback"),
                size: 256 * 4,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            enc.copy_texture_to_buffer(
                tex.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(4) },
                },
                wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            );
            let idx = gpu.queue.submit([enc.finish()]);
            let slice = readback.slice(..);
            slice.map_async(wgpu::MapMode::Read, |_| ());
            let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(idx), timeout: None });
            let px = {
                let data = slice.get_mapped_range().unwrap();
                [data[0], data[1], data[2], data[3]]
            };
            readback.unmap();
            px
        };

        let srgb_px = read_pixel(&mut srgb_gpu, wgpu::TextureFormat::Bgra8UnormSrgb);
        let unorm_px = read_pixel(&mut unorm_gpu, wgpu::TextureFormat::Bgra8Unorm);
        for c in 0..4 {
            assert!(
                srgb_px[c].abs_diff(unorm_px[c]) <= 1,
                "channel {c} mismatch: srgb={srgb_px:?}, unorm={unorm_px:?}"
            );
        }
    }

    #[test]
    fn a_still_picture_is_the_mean_light_of_its_passes() {
        let mut still = Still::new(&[0, 255, 100, 255]);
        assert_eq!(still.picture(), [0, 255, 100, 255]);
        still.add(&[255, 255, 100, 255]);
        // Half the light of white, not half its sRGB value.
        assert_eq!(still.picture(), [188, 255, 100, 255]);
    }

    #[test]
    fn taa_and_taau_resolve_present_and_release_cleanly() {
        let Ok(base) = Gpu::new() else { return };
        let bc_supported = base.device.features().contains(wgpu::Features::TEXTURE_COMPRESSION_BC);
        let mut gpu = Gpu::new_with_device(
            base.device.clone(),
            base.queue.clone(),
            bc_supported,
            wgpu::TextureFormat::Bgra8Unorm,
            false,
        )
        .expect("non-srgb taa gpu");

        let read_tex_center = |gpu: &mut Gpu, tex: &wgpu::Texture, w: u32, h: u32| -> [u8; 4] {
            let padded = (w * 4).div_ceil(256) * 256;
            let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("taa readback"),
                size: padded as u64 * h as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            enc.copy_texture_to_buffer(
                tex.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(h) },
                },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
            let idx = gpu.queue.submit([enc.finish()]);
            let slice = readback.slice(..);
            slice.map_async(wgpu::MapMode::Read, |_| ());
            let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(idx), timeout: None });
            let px = {
                let data = slice.get_mapped_range().unwrap();
                let off = (h / 2) as usize * padded as usize + (w / 2) as usize * 4;
                [data[off], data[off + 1], data[off + 2], data[off + 3]]
            };
            readback.unmap();
            px
        };

        // 1) Native TAA: 64x48 -> 64x48 across multiple frames with camera yaw motion.
        let native_tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("taa native out"),
            size: wgpu::Extent3d { width: 64, height: 48, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let native_view = native_tex.create_view(&Default::default());
        for i in 0..4u32 {
            let v = View {
                width: 64,
                height: 48,
                yaw: -std::f32::consts::FRAC_PI_2 + i as f32 * 0.02,
                pitch: 0.05,
                daylight: true,
                msaa: true,
                taa: true,
                taa_frame: i,
                gtao: true,
                fly_eye: Some([0., -5., 2.]),
                ..Default::default()
            };
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            gpu.encode_frame(&v, &native_view, (64, 48), &mut enc);
            let idx = gpu.queue.submit([enc.finish()]);
            assert!(gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(idx), timeout: None }).is_ok());
            assert_eq!(gpu.target.as_ref().unwrap().samples, 1, "TAA must force single-sample HDR/depth");
            let taa = gpu.taa.as_ref().expect("TAA target allocated");
            assert_eq!((taa.w, taa.h), (64, 48));
            assert_eq!(gpu.taa_valid_frames, i + 1);
        }
        let native_px = read_tex_center(&mut gpu, &native_tex, 64, 48);
        assert!(native_px[..3].iter().any(|&c| c > 0), "native TAA output should be non-zero: {native_px:?}");
        assert_eq!(native_px[3], 255);

        // 2) TAAU: 64x48 internal -> 128x96 output on Bgra8Unorm.
        let taau_tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("taau out"),
            size: wgpu::Extent3d { width: 128, height: 96, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let taau_view = taau_tex.create_view(&Default::default());
        for i in 0..3u32 {
            let v = View {
                width: 64,
                height: 48,
                yaw: -std::f32::consts::FRAC_PI_2 + i as f32 * 0.01,
                pitch: 0.1,
                daylight: true,
                taa: true,
                taa_frame: i,
                gtao: true,
                fly_eye: Some([0., -5., 2.]),
                ..Default::default()
            };
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            gpu.encode_frame(&v, &taau_view, (128, 96), &mut enc);
            let idx = gpu.queue.submit([enc.finish()]);
            assert!(gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(idx), timeout: None }).is_ok());
            let taa = gpu.taa.as_ref().expect("TAAU target allocated");
            assert_eq!((taa.w, taa.h), (128, 96));
            assert_eq!(gpu.taa_valid_frames, i + 1);
        }
        let taau_px = read_tex_center(&mut gpu, &taau_tex, 128, 96);
        assert!(taau_px[..3].iter().any(|&c| c > 0), "TAAU output should be non-zero: {taau_px:?}");
        assert_eq!(taau_px[3], 255);

        // 3) Toggling TAA off releases temporal history buffers and resets valid frames.
        let v_off = View {
            width: 64,
            height: 48,
            daylight: true,
            msaa: false,
            taa: false,
            fly_eye: Some([0., -5., 2.]),
            ..Default::default()
        };
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        gpu.encode_frame(&v_off, &native_view, (64, 48), &mut enc);
        let idx = gpu.queue.submit([enc.finish()]);
        assert!(gpu.device.poll(wgpu::PollType::Wait { submission_index: Some(idx), timeout: None }).is_ok());
        assert!(gpu.taa.is_none(), "TAA buffers must be dropped when taa=false");
        assert_eq!(gpu.taa_valid_frames, 0);
    }
}
