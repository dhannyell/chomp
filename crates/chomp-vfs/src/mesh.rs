//! Drawables (RAGE `rmcDrawable`, resource type 2) and fragments (type 3):
//! their high detail models' geometries as one triangle list.
//!
//! The decoded resource is the virtual part (structures, pointers
//! 0x5xxxxxxx) followed by the physical part (vertex and index data,
//! 0x6xxxxxxx), which starts at the entry's size rounded down to 16.
//!
//! Fragment: 0x18 u64 its drawable.
//! Drawable: 0x10 u64 shader group, 0x50 u64 the high detail models,
//! {u64 list, u16 count}.
//! Shader group: 0x10 {u64 list of shaders, u16 count}.
//! Shader: 0x10 u64 its texture slots (u64 each, null when unused), 0x20
//! u64 its parameter table, whose byte 1 is the number of texture slots.
//! A slot points at a texture reference, whose 0x30 u64 points at {u64 ?,
//! u64 the texture's hash}: textures live in the texture database
//! ([`crate::ttdb`]), not in the drawable.
//! Model: 0x08 {u64 list of geometries, u16 count}, 0x18 u64 bounds,
//! 0x20 u64 the geometries' shader numbers (u16 each).
//! Geometry: 0x08 u64 vertex buffer, 0x40 u64 {u64 index buffer, u16
//! meshlets, u16 triangles, ...}.
//!
//! Vertex buffer: 0x18 u64 its data (physical). The data starts with 24
//! u32 stream slots, `offset << 7 | format` (the format's top 3 bits are
//! its size in u32s), and the streams follow, one value per vertex each:
//! - slot 0: positions. Format 0x63: f32 × 3. Format 0x42: 64 bits each,
//!   after a 32-byte header {f32 min[3], u32 axis order, f32 scale[3], f32}:
//!   the header's axes 0 and 1 take 24 bits, axis 2 takes 16, stored as two
//!   u32s {a1 & 0xff | a0 << 8} and {a1 >> 8 | a2 << 16}; a coordinate is
//!   `value * scale + min`, and the axis order says which header axis is
//!   x, y and z.
//! - slot 2: normals. Format 0x27: 10:10:10 unorm. Format 0x21 (most
//!   geometries) is not understood yet (a packed tangent frame?): normals
//!   are then made from the faces.
//! - slots 3 and 4: texture coordinates, format 0x42 (f32 × 2) or 0x28
//!   (u16 × 2, taken as unorm).
//!
//! Index buffer: 0x18 u64 its data (physical): meshlets. {u32 count in the
//! low 16 bits, flags above; u32 triangles; u32 meshlet vertices}, then
//! 16 bytes per meshlet {u32 vertices - 1 (7 bits) | (triangles - 1) << 7
//! (7 bits) | ?; u16 first vertex; u16 first triangle; u32 ?; u32 ?}, then
//! every meshlet's triangles (u32: three 7-bit numbers into the meshlet's
//! vertices), then the meshlets' vertices (u16, into the vertex buffer).
//! Triangles wind counter-clockwise seen from outside.

const VIRTUAL: u64 = 0x5000_0000;
const PHYSICAL: u64 = 0x6000_0000;

#[derive(Default, Debug)]
pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    /// One per position: the given ones, or smooth ones from the faces
    /// when their format is not known.
    pub normals: Vec<[f32; 3]>,
    /// One per position, (0, 0) when the geometry has none.
    pub uvs: Vec<[f32; 2]>,
    /// Three per triangle, into `positions`.
    pub indices: Vec<u32>,
    /// One per geometry, in order.
    pub parts: Vec<Part>,
    /// The drawable's shaders, by [`Part::shader`].
    pub materials: Vec<Material>,
    /// Skinning, one per position (all zero for a geometry without it): up
    /// to 8 bone numbers, into the geometry's own range of
    /// [`Part::bones`], and their weights, which add up to 255.
    pub joints: Vec<[u8; 8]>,
    pub weights: Vec<[u8; 8]>,
}

#[derive(Debug, Clone, Default)]
pub struct Material {
    /// The textures' hashes, one per slot, 0 for an unused slot.
    pub textures: Vec<u64>,
}

#[derive(Debug, Clone, Copy)]
pub struct Part {
    /// First index in [`Mesh::indices`] and how many.
    pub start: u32,
    pub count: u32,
    /// The drawable's shader the geometry is drawn with.
    pub shader: u16,
    /// How many bone numbers the geometry's skinning uses (0 when unskinned).
    pub bones: u16,
}

impl Mesh {
    pub fn bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        let mut it = self.positions.iter();
        let first = *it.next()?;
        Some(it.fold((first, first), |(mut lo, mut hi), p| {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
            (lo, hi)
        }))
    }

    /// Wavefront OBJ text (positions, texture coordinates, normals, faces).
    pub fn to_obj(&self) -> String {
        use std::fmt::Write;
        let mut s = String::new();
        for p in &self.positions {
            let _ = writeln!(s, "v {} {} {}", p[0], p[1], p[2]);
        }
        for t in &self.uvs {
            let _ = writeln!(s, "vt {} {}", t[0], 1.0 - t[1]);
        }
        for n in &self.normals {
            let _ = writeln!(s, "vn {} {} {}", n[0], n[1], n[2]);
        }
        let (t, n) = (!self.uvs.is_empty(), !self.normals.is_empty());
        for (k, part) in self.parts.iter().enumerate() {
            let _ = writeln!(s, "g part{k}_shader{}", part.shader);
            for f in self.indices[part.start as usize..(part.start + part.count) as usize].chunks(3) {
                s.push('f');
                for &i in f {
                    let i = i + 1;
                    let _ = match (t, n) {
                        (true, true) => write!(s, " {i}/{i}/{i}"),
                        (true, false) => write!(s, " {i}/{i}"),
                        (false, true) => write!(s, " {i}//{i}"),
                        _ => write!(s, " {i}"),
                    };
                }
                s.push('\n');
            }
        }
        s
    }
}

struct Res<'a> {
    b: &'a [u8],
    virt_end: usize,
    phys: usize,
}

impl Res<'_> {
    fn u16(&self, o: usize) -> Option<u16> {
        Some(u16::from_le_bytes(self.b.get(o..o + 2)?.try_into().ok()?))
    }
    fn u32(&self, o: usize) -> Option<u32> {
        Some(u32::from_le_bytes(self.b.get(o..o + 4)?.try_into().ok()?))
    }
    fn f32(&self, o: usize) -> Option<f32> {
        self.u32(o).map(f32::from_bits)
    }
    fn u64(&self, o: usize) -> Option<u64> {
        Some(u64::from_le_bytes(self.b.get(o..o + 8)?.try_into().ok()?))
    }
    /// The virtual pointer at `o`, as an offset.
    fn virt(&self, o: usize) -> Option<usize> {
        let p = self.u64(o)?;
        (p & 0xf000_0000 == VIRTUAL).then(|| (p - VIRTUAL) as usize).filter(|&x| x < self.virt_end)
    }
    /// The physical pointer at `o`, as an offset.
    fn phys(&self, o: usize) -> Option<usize> {
        let p = self.u64(o)?;
        (p & 0xf000_0000 == PHYSICAL).then(|| self.phys + (p - PHYSICAL) as usize).filter(|&x| x < self.b.len())
    }
    /// {u64 list, u16 count} at `o`: the list's pointers.
    fn list(&self, o: usize) -> Option<Vec<usize>> {
        let at = self.virt(o)?;
        let n = self.u16(o + 8)? as usize;
        (0..n).map(|i| self.virt(at + 8 * i)).collect()
    }
}

/// The high detail models of a decoded drawable, all in one mesh;
/// `virtual_size` is the entry's size.
pub fn drawable(b: &[u8], virtual_size: usize) -> Result<Mesh, String> {
    let r = Res { b, virt_end: virtual_size.min(b.len()), phys: virtual_size & !0xf };
    drawable_at(&r, 0)
}

/// A fragment's (resource type 3) main drawable (pointer at 0x18), as
/// [`drawable`] does.
pub fn fragment(b: &[u8], virtual_size: usize) -> Result<Mesh, String> {
    let r = Res { b, virt_end: virtual_size.min(b.len()), phys: virtual_size & !0xf };
    let d = r.virt(0x18).ok_or("fragment without a drawable")?;
    drawable_at(&r, d)
}

/// Where a geometry's data sits in the decoded resource.
#[derive(Debug, Clone)]
pub struct Layout {
    /// The drawable's offset and its u64 at 0x18 (a skeleton, when set).
    pub drawable: usize,
    pub skeleton: u64,
    pub vertex_buffer: usize,
    /// Vertex data (the 24 stream slots, then the streams) and index data.
    pub vertices: usize,
    pub index: usize,
    /// The slots' words, `offset << 7 | format`.
    pub slots: [u32; 24],
}

/// Every high detail geometry's [`Layout`], for a drawable or a fragment.
pub fn layout(b: &[u8], virtual_size: usize, fragment: bool) -> Result<Vec<Layout>, String> {
    let r = Res { b, virt_end: virtual_size.min(b.len()), phys: virtual_size & !0xf };
    let d = if fragment { r.virt(0x18).ok_or("fragment without a drawable")? } else { 0 };
    layout_at(&r, d)
}

/// [`layout`] of the drawable at `at` (one of [`find_drawables`]).
pub fn layout_in(b: &[u8], virtual_size: usize, at: usize) -> Result<Vec<Layout>, String> {
    let r = Res { b, virt_end: virtual_size.min(b.len()), phys: virtual_size & !0xf };
    layout_at(&r, at)
}

fn layout_at(r: &Res, d: usize) -> Result<Vec<Layout>, String> {
    let models = r.virt(d + 0x50).and_then(|l| r.list(l)).ok_or("drawable without models")?;
    let mut out = Vec::new();
    for m in models {
        for at in r.list(m + 8).ok_or("invalid model")? {
            let vb = r.virt(at + 8).ok_or("geometry without a vertex buffer")?;
            let vertices = r.phys(vb + 0x18).ok_or("vertex data outside the physical part")?;
            let ib = r.virt(at + 0x40).and_then(|x| r.virt(x)).ok_or("geometry without an index buffer")?;
            let index = r.phys(ib + 0x18).ok_or("index data outside the physical part")?;
            let mut slots = [0u32; 24];
            for (k, s) in slots.iter_mut().enumerate() {
                *s = r.u32(vertices + 4 * k).unwrap_or(0);
            }
            out.push(Layout { drawable: d, skeleton: r.u64(d + 0x18).unwrap_or(0), vertex_buffer: vb, vertices, index, slots });
        }
    }
    Ok(out)
}

/// Offsets in the virtual part that something points at and that read as a
/// drawable with geometry: the drawables inside other resources
/// (dictionaries, peds), found by trying.
pub fn find_drawables(b: &[u8], virtual_size: usize) -> Vec<(usize, usize)> {
    let r = Res { b, virt_end: virtual_size.min(b.len()), phys: virtual_size & !0xf };
    let mut targets: Vec<usize> = (0..r.virt_end.saturating_sub(8)).step_by(8).filter_map(|o| r.virt(o)).filter(|t| t % 16 == 0).collect();
    targets.sort();
    targets.dedup();
    targets
        .into_iter()
        .filter_map(|t| {
            let m = std::panic::catch_unwind(|| drawable_at(&r, t)).ok()?.ok()?;
            (m.indices.len() >= 3).then_some((t, m.indices.len() / 3))
        })
        .collect()
}

/// The drawable at `at` of a decoded resource, as [`drawable`] does.
pub fn drawable_in(b: &[u8], virtual_size: usize, at: usize) -> Result<Mesh, String> {
    let r = Res { b, virt_end: virtual_size.min(b.len()), phys: virtual_size & !0xf };
    drawable_at(&r, at)
}

fn drawable_at(r: &Res, at: usize) -> Result<Mesh, String> {
    let models = r.virt(at + 0x50).and_then(|l| r.list(l)).ok_or("drawable without models")?;
    let mut mesh = Mesh { materials: materials(r, at), ..Default::default() };
    for m in models {
        let geoms = r.list(m + 8).ok_or("invalid model")?;
        let shaders = r.virt(m + 0x20);
        for (g, at) in geoms.into_iter().enumerate() {
            let shader = shaders.and_then(|s| r.u16(s + 2 * g)).unwrap_or(0);
            geometry(r, at, shader, &mut mesh)?;
        }
    }
    Ok(mesh)
}

/// The shaders' texture hashes; empty when the drawable has none.
fn materials(r: &Res, at: usize) -> Vec<Material> {
    let Some(group) = r.virt(at + 0x10) else { return Vec::new() };
    let Some(shaders) = r.list(group + 0x10) else { return Vec::new() };
    shaders
        .into_iter()
        .map(|s| {
            let n = r.virt(s + 0x20).and_then(|t| r.b.get(t + 1)).copied().unwrap_or(0) as usize;
            let slots = r.virt(s + 0x10);
            let textures = (0..n)
                .map(|i| {
                    let slot = slots.and_then(|b| r.virt(b + 8 * i));
                    let name = slot.and_then(|t| r.virt(t + 0x30));
                    name.and_then(|n| r.u64(n + 8)).unwrap_or(0)
                })
                .collect();
            Material { textures }
        })
        .collect()
}

fn geometry(r: &Res, at: usize, shader: u16, mesh: &mut Mesh) -> Result<(), String> {
    let vb = r.virt(at + 8).ok_or("geometry without a vertex buffer")?;
    let ibr = r.virt(at + 0x40).ok_or("geometry without an index buffer")?;
    let vdata = r.phys(vb + 0x18).ok_or("vertex data outside the physical part")?;
    let ib = r.virt(ibr).ok_or("geometry without an index buffer")?;
    let idata = r.phys(ib + 0x18).ok_or("index data outside the physical part")?;

    // Meshlets -> triangles of vertex-buffer numbers.
    let bad = || "invalid meshlets".to_string();
    let head = r.u32(idata).ok_or_else(bad)?;
    if head & 0x8000_0000 == 0 {
        return Err(bad());
    }
    let count = (head & 0xffff) as usize;
    let tris_total = r.u32(idata + 4).ok_or_else(bad)? as usize;
    let verts_total = r.u32(idata + 8).ok_or_else(bad)? as usize;
    let tri_at = idata + 12 + 16 * count;
    let vert_at = tri_at + 4 * tris_total;
    let mut local = Vec::with_capacity(3 * tris_total);
    // The first vertex and triangle are kept in 16 bits and grow: carry.
    let (mut v0, mut t0) = (0usize, 0usize);
    let grow = |prev: usize, low: u16| {
        let v = (prev & !0xffff) | low as usize;
        if v < prev { v + 0x1_0000 } else { v }
    };
    for k in 0..count {
        let d = idata + 12 + 16 * k;
        let w = r.u32(d).ok_or_else(bad)?;
        let (nv, nt) = ((w & 0x7f) as usize + 1, ((w >> 7) & 0x7f) as usize + 1);
        v0 = grow(v0, r.u16(d + 4).ok_or_else(bad)?);
        t0 = grow(t0, r.u16(d + 6).ok_or_else(bad)?);
        if v0 + nv > verts_total || t0 + nt > tris_total {
            return Err(bad());
        }
        for t in t0..t0 + nt {
            let p = r.u32(tri_at + 4 * t).ok_or_else(bad)?;
            for c in [p & 0x7f, (p >> 7) & 0x7f, (p >> 14) & 0x7f] {
                let c = c as usize;
                if c >= nv {
                    return Err(bad());
                }
                local.push(r.u16(vert_at + 2 * (v0 + c)).ok_or_else(bad)? as u32);
            }
        }
    }
    let nverts = local.iter().max().map_or(0, |&m| m as usize + 1);

    // Streams.
    let slot = |s: usize| r.u32(vdata + 4 * s).filter(|&v| v >> 7 != 0).map(|v| (vdata + (v >> 7) as usize, v & 0x7f));
    let (pos, fmt) = slot(0).ok_or("geometry without positions")?;
    let need = |at: usize, size: usize| if r.b.len() >= at + size * nverts { Ok(()) } else { Err("truncated vertex data".to_string()) };
    let base = mesh.positions.len() as u32;
    match fmt {
        0x42 => {
            let h = pos.checked_sub(0x20).ok_or("invalid vertex data")?;
            let f = |o: usize| r.f32(h + o).unwrap_or(0.);
            let (min, order, scale) = ([f(0), f(4), f(8)], r.u32(h + 12).unwrap_or(2), [f(16), f(20), f(24)]);
            // Where the header's axes go.
            let axes: [usize; 3] = match order {
                0 => [2, 1, 0],
                1 => [2, 0, 1],
                2 => [0, 1, 2],
                o => return Err(format!("position axis order {o} not supported yet")),
            };
            need(pos, 8)?;
            for i in 0..nverts {
                let v = r.u64(pos + 8 * i).unwrap();
                // Two u32s: {h1 & 0xff | h0 << 8} and {h1 >> 8 | h2 << 16}.
                let h1 = (v & 0xff) | ((v >> 24) & 0xff_ff00);
                let q = [((v >> 8) & 0xff_ffff) as f32, h1 as f32, (v >> 48) as f32];
                let mut p = [0f32; 3];
                for k in 0..3 {
                    p[axes[k]] = q[k] * scale[k] + min[k];
                }
                mesh.positions.push(p);
            }
        }
        0x63 => {
            need(pos, 12)?;
            for i in 0..nverts {
                let at = pos + 12 * i;
                mesh.positions.push([r.f32(at).unwrap(), r.f32(at + 4).unwrap(), r.f32(at + 8).unwrap()]);
            }
        }
        f => return Err(format!("position format {f:#x} not supported yet")),
    }
    let start = mesh.indices.len() as u32;
    mesh.indices.extend(local.iter().map(|i| i + base));
    mesh.parts.push(Part { start, count: local.len() as u32, shader, bones: r.u16(at + 0x2c).unwrap_or(0) });

    // Normals: given (10:10:10 unorm or f32 × 3), else from the faces.
    match slot(2) {
        Some((at, 0x27)) if need(at, 4).is_ok() => {
            let un = |x: u32| (x & 0x3ff) as f32 / 1023. * 2. - 1.;
            for i in 0..nverts {
                let v = r.u32(at + 4 * i).unwrap();
                mesh.normals.push(normalize([un(v), un(v >> 10), un(v >> 20)]));
            }
        }
        Some((at, 0x63)) if need(at, 12).is_ok() => {
            for i in 0..nverts {
                let o = at + 12 * i;
                mesh.normals.push(normalize([r.f32(o).unwrap(), r.f32(o + 4).unwrap(), r.f32(o + 8).unwrap()]));
            }
        }
        _ => face_normals(mesh, base as usize, &local),
    }

    // Texture coordinates: the first of slots 3 and 4 in a known format.
    let uv = [3, 4].into_iter().filter_map(slot).find(|&(at, f)| match f {
        0x42 => need(at, 8).is_ok(),
        0x28 => need(at, 4).is_ok(),
        _ => false,
    });
    for i in 0..nverts {
        mesh.uvs.push(match uv {
            Some((at, 0x42)) => [r.f32(at + 8 * i).unwrap(), r.f32(at + 8 * i + 4).unwrap()],
            // Signed fixed point, 13 fraction bits (-4..4, for tiling).
            Some((at, _)) => [r.u16(at + 4 * i).unwrap() as i16 as f32 / 8192., r.u16(at + 4 * i + 2).unwrap() as i16 as f32 / 8192.],
            None => [0., 0.],
        });
    }

    // Skinning: weights in slots 6 and 7 (format 0x26, u8 x 4 each, largest
    // first), bone numbers in slots 8 and 9 (format 0x25, u8 x 4; or 0x0c,
    // 16 bytes a vertex, the number in each u32's top byte).
    let quad = |k: usize, f: u32, i: usize| -> Option<[u8; 4]> {
        let (at, g) = slot(k)?;
        match (g, f) {
            (0x26, 0x26) | (0x25, 0x25) => Some(r.u32(at + 4 * i)?.to_le_bytes()),
            (0x0c, 0x25) => {
                let mut q = [0u8; 4];
                for (j, x) in q.iter_mut().enumerate() {
                    *x = (r.u32(at + 16 * i + 4 * j)? >> 24) as u8;
                }
                Some(q)
            }
            _ => None,
        }
    };
    let skinned = quad(6, 0x26, 0).is_some() && quad(8, 0x25, 0).is_some();
    for i in 0..nverts {
        let (mut j, mut w) = ([0u8; 8], [0u8; 8]);
        if skinned {
            for (half, (wk, jk)) in [(6, 8), (7, 9)].into_iter().enumerate() {
                if let (Some(wq), Some(jq)) = (quad(wk, 0x26, i), quad(jk, 0x25, i)) {
                    w[4 * half..4 * half + 4].copy_from_slice(&wq);
                    j[4 * half..4 * half + 4].copy_from_slice(&jq);
                }
            }
        }
        mesh.joints.push(j);
        mesh.weights.push(w);
    }
    Ok(())
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l > 1e-12 { [v[0] / l, v[1] / l, v[2] / l] } else { [0., 0., 1.] }
}

/// Smooth normals for the vertices from `base` on, from the faces around
/// each (weighted by area); `local` holds the triangles, numbered from `base`.
fn face_normals(mesh: &mut Mesh, base: usize, local: &[u32]) {
    let n = mesh.positions.len() - base;
    let mut acc = vec![[0f32; 3]; n];
    for f in local.chunks(3) {
        let p = |k: usize| mesh.positions[base + f[k] as usize];
        let (a, b, c) = (p(0), p(1), p(2));
        let (u, w) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
        let x = [u[1] * w[2] - u[2] * w[1], u[2] * w[0] - u[0] * w[2], u[0] * w[1] - u[1] * w[0]];
        for &i in f {
            for k in 0..3 {
                acc[i as usize][k] += x[k];
            }
        }
    }
    mesh.normals.extend(acc.into_iter().map(normalize));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A resource with one triangle, built field by field.
    fn triangle() -> Vec<u8> {
        let mut b = vec![0u8; 0x300 + 0x140];
        let mut put = |o: usize, v: &[u8]| b[o..o + v.len()].copy_from_slice(v);
        let ptr = |o: u64| (VIRTUAL + o).to_le_bytes();
        put(0x50, &ptr(0x100)); // models
        put(0x100, &ptr(0x110));
        put(0x108, &1u16.to_le_bytes());
        put(0x110, &ptr(0x120)); // model
        put(0x128, &ptr(0x160)); // geometries
        put(0x130, &1u16.to_le_bytes());
        put(0x140, &ptr(0x170)); // shader numbers
        put(0x170, &7u16.to_le_bytes());
        put(0x160, &ptr(0x180)); // geometry
        put(0x188, &ptr(0x200));
        put(0x1c0, &ptr(0x240));
        put(0x218, &PHYSICAL.to_le_bytes()); // vertex data
        put(0x240, &ptr(0x260));
        put(0x278, &(PHYSICAL + 0x100).to_le_bytes()); // index data
        let p = 0x300;
        put(p, &(0x80u32 << 7 | 0x42).to_le_bytes());
        put(p + 8, &(0x98u32 << 7 | 0x27).to_le_bytes());
        put(p + 12, &(0xa4u32 << 7 | 0x28).to_le_bytes());
        // Position header: min (1, 2, 3), axis order 2, scale (0.5, 0.5, 0.25).
        for (k, f) in [1f32, 2., 3.].into_iter().enumerate() {
            put(p + 0x60 + 4 * k, &f.to_le_bytes());
        }
        put(p + 0x6c, &2u32.to_le_bytes());
        for (k, f) in [0.5f32, 0.5, 0.25].into_iter().enumerate() {
            put(p + 0x70 + 4 * k, &f.to_le_bytes());
        }
        // (0, 0, 0), (a0 = 2, 0, 0), (0, a1 = 0x104, a2 = 8).
        put(p + 0x88, &(2u64 << 8).to_le_bytes());
        put(p + 0x90, &(0x04u64 | 0x01 << 32 | 8 << 48).to_le_bytes());
        for i in 0..3 {
            put(p + 0x98 + 4 * i, &0x3ff8_0200u32.to_le_bytes()); // +z
            put(p + 0xa4 + 4 * i, &(0x2000u32 << 16).to_le_bytes()); // (0, 1)
        }
        let q = p + 0x100;
        put(q, &0x8000_0001u32.to_le_bytes());
        put(q + 4, &1u32.to_le_bytes());
        put(q + 8, &3u32.to_le_bytes());
        put(q + 12, &2u32.to_le_bytes()); // 3 vertices, 1 triangle
        put(q + 28, &(2u32 | 1 << 7).to_le_bytes()); // corners 2, 1, 0
        for (i, v) in [0u16, 1, 2].into_iter().enumerate() {
            put(q + 32 + 2 * i, &v.to_le_bytes());
        }
        b
    }

    #[test]
    fn decodes_a_triangle() {
        let m = drawable(&triangle(), 0x30b).unwrap();
        assert_eq!(m.positions, vec![[1., 2., 3.], [2., 2., 3.], [1., 2. + 0x104 as f32 * 0.5, 5.]]);
        assert_eq!(m.indices, vec![2, 1, 0]);
        assert_eq!(m.parts.len(), 1);
        assert_eq!(m.parts[0].shader, 7);
        assert!(m.normals.iter().all(|n| n[2] > 0.99));
        assert_eq!(m.uvs[0], [0., 1.]);
    }

    #[test]
    fn rejects_junk() {
        assert!(drawable(&[0u8; 0x100], 0x100).is_err());
        assert!(fragment(&[0u8; 0x100], 0x100).is_err());
    }
}
