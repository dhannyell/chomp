//! Render one experimental animation frame from three decoded local resources.
//! Usage: animation_probe clip.bin skeleton_fragment.bin model_dictionary.bin virtual_size animation_prefix frame output.png
use chomp_render::{Model, View, Viewer, skin};
use chomp_vfs::{animation, mesh};
use glam::{Mat4, Quat, Vec3};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

fn ptr(b: &[u8], at: usize) -> Result<usize, String> {
    let x = u64::from_le_bytes(
        b.get(at..at + 8)
            .ok_or("truncated pointer")?
            .try_into()
            .unwrap(),
    );
    x.checked_sub(0x5000_0000)
        .filter(|&v| v < b.len() as u64)
        .map(|v| v as usize)
        .ok_or_else(|| "invalid pointer".into())
}
fn matrices(p: &[animation::LocalTransform]) -> Vec<Mat4> {
    p.iter()
        .map(|b| {
            Mat4::from_scale_rotation_translation(
                Vec3::from(b.scale),
                Quat::from_array(b.rotation),
                Vec3::from(b.translation),
            )
        })
        .collect()
}
fn read(p: &str) -> Result<Vec<u8>, String> {
    std::fs::read(Path::new(p)).map_err(|e| format!("{p}: {e}"))
}
fn main() -> Result<(), String> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() != 7 {
        return Err("usage: animation_probe clip.bin skeleton_fragment.bin model_dictionary.bin virtual_size animation_prefix frame output.png".into());
    }
    let clip = read(&a[0])?;
    let sk = read(&a[1])?;
    let model_bytes = read(&a[2])?;
    let virtual_size: usize = a[3].parse().map_err(|_| "invalid virtual size")?;
    let target: usize = a[5].parse().map_err(|_| "invalid frame")?;
    let d = ptr(&sk, 0x18)?;
    let skeleton = ptr(&sk, d + 0x18)?;
    let bones = animation::skeleton_at(&sk, skeleton)?;
    let dict = animation::dictionary(&clip)?;
    let mut sequences: Vec<_> = dict
        .animations
        .iter()
        .filter(|x| x.name.contains(&a[4]))
        .collect();
    sequences.sort_by_key(|x| std::cmp::Reverse(x.tracks.len()));
    let body = sequences.first().ok_or("no animation matches prefix")?;
    if target >= body.frames as usize {
        return Err("frame out of range".into());
    }
    let seconds = if body.frames > 1 {
        body.duration * target as f32 / (body.frames - 1) as f32
    } else {
        0.
    };
    let mut pose = animation::bind_pose(&bones);
    let bind = pose.clone();
    for anim in &sequences {
        let f = if anim.duration > 0. {
            ((seconds * (anim.frames - 1) as f32 / anim.duration).round() as usize)
                .min(anim.frames as usize - 1)
        } else {
            0
        };
        let sample = animation::decode::frame(&clip, anim, f)?;
        animation::apply_frame(&bones, &anim.tracks, &sample, &mut pose)?;
    }
    let parents: Vec<_> = bones.iter().map(|b| b.parent).collect();
    let rest = skin::world_transforms(&matrices(&bind), &parents)?;
    let world = skin::world_transforms(&matrices(&pose), &parents)?;
    let drawables = mesh::find_drawables(&model_bytes, virtual_size);
    let &(drawable, _) = drawables.first().ok_or("no drawable in model resource")?;
    let layouts = mesh::layout_in(&model_bytes, virtual_size, drawable)?;
    if layouts.len() != 1 {
        return Err("probe currently supports one geometry".into());
    }
    let model = mesh::drawable_in(&model_bytes, virtual_size, drawable)?;
    let palette = animation::model_bone_palette(&model_bytes, layouts[0].model)?;
    let mapping = animation::resolve_bone_palette(&palette, &bones);
    let skin_matrices = skin::palette_matrices(&rest, &world, &mapping)?;
    let deformed = skin::deform(
        &model.positions,
        &model.normals,
        &model.joints,
        &model.weights,
        &skin_matrices,
    )?;
    let draw = Model {
        hair: None,
        tints: model.world_tints,
        normal_maps: Vec::new(),
        pbr_maps: Vec::new(),
        details: Vec::new(),
        positions: model.positions,
        normals: model.normals,
        uvs: model.uvs,
        indices: model.indices,
        parts: model
            .parts
            .iter()
            .map(|p| (p.start, p.count, p.shader))
            .collect(),
        textures: Vec::new(),
    };
    let mut viewer = Viewer::new();
    let id = viewer.show(Arc::new(draw));
    viewer.pose(id, Arc::new(deformed));
    viewer.view(View {
        width: 640,
        height: 640,
        ..Default::default()
    });
    let now = Instant::now();
    let img = loop {
        if let Some(f) = viewer.take_frame() {
            break f;
        }
        if let Some(e) = viewer.error() {
            return Err(e);
        }
        if now.elapsed() > Duration::from_secs(30) {
            return Err("render timed out".into());
        }
        std::thread::sleep(Duration::from_millis(5))
    };
    let mut rgba = img.bgra;
    for p in rgba.chunks_exact_mut(4) {
        p.swap(0, 2)
    }
    image::RgbaImage::from_raw(img.width, img.height, rgba)
        .ok_or("invalid image buffer")?
        .save(&a[6])
        .map_err(|e| e.to_string())?;
    println!(
        "{} bones, {} palette entries, {} animations, frame {}, GPU {:.1} ms",
        bones.len(),
        palette.len(),
        sequences.len(),
        target,
        img.ms
    );
    Ok(())
}
