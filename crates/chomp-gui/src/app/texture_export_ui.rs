//! Saving a dictionary's textures: the shown one as DDS, or all of them as
//! PNG or DDS. A DDS holds every layer; PNGs are one to a layer.

use super::*;
use chomp_vfs::texture::{self, Codec, Layout, Shape, Texture};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Picture {
    Png,
    Dds,
}

/// One texture's file, from the dictionary's decoded resource; a PNG shows
/// `layer`.
fn encode(b: &[u8], t: &Texture, to: Picture, layer: u32) -> Result<Vec<u8>, String> {
    let pixels = b.get(t.data..).unwrap_or_default();
    match to {
        Picture::Dds => chomp_vfs::dds::write(pixels, t),
        Picture::Png => {
            let c = Codec::of(t.format).ok_or_else(|| format!("DXGI format {} not supported yet", t.format))?;
            let rgba = texture::picture(pixels, t, c, &Layout::tiled(t, c)?.layer(layer))?;
            let img = image::RgbaImage::from_raw(t.width, t.height, rgba).ok_or("invalid size")?;
            let mut out = std::io::Cursor::new(Vec::new());
            img.write_to(&mut out, image::ImageFormat::Png).map_err(|e| e.to_string())?;
            Ok(out.into_inner())
        }
    }
}

fn base_name(a: &Asset) -> &str {
    a.name.rsplit('/').next().unwrap_or(&a.name)
}

impl Chomp {
    /// The shown dictionary: its decoded resource and textures.
    fn dictionary(&self) -> Option<(Arc<Vec<u8>>, Arc<Vec<Texture>>)> {
        let p = self.shown_preview()?;
        Some((p.bytes.clone(), p.textures.clone()?))
    }

    /// Writes the shown texture as a DDS where the user picks.
    pub(super) fn save_texture_dds(&mut self, cx: &mut Context<Self>) {
        let Some((bytes, texs)) = self.dictionary() else { return };
        let Some(index) = self.tex.as_ref().map(|t| t.index).filter(|&i| i < texs.len()) else { return };
        let Some(a) = self.current().cloned() else { return };
        let hash = texs[index].hash.map_or_else(String::new, |h| format!("_{h:08x}"));
        let file = format!("{}{hash}.dds", base_name(&a));
        self.save_as(&a, file, cx, move |_, dest, cx| {
            cx.spawn(async move |this, cx| {
                let out = dest.clone();
                let r = cx
                    .background_executor()
                    .spawn(async move { batch_ui::write_file(&out, &encode(&bytes, &texs[index], Picture::Dds, 0)?) })
                    .await;
                this.update(cx, |this, cx| {
                    let msg = match r {
                        Ok(()) => trf("DDS saved · {}", &[&dest.display()]),
                        Err(e) => trf("Save DDS failed: {}", &[&tr_error(&e)]),
                    };
                    this.say(msg, cx);
                })
                .ok();
            })
            .detach();
        });
    }

    /// All the dictionary's textures into a folder of their own.
    pub(super) fn export_textures(&mut self, to: Picture, cx: &mut Context<Self>) {
        let Some((bytes, texs)) = self.dictionary() else { return };
        let Some(a) = self.current().cloned() else { return };
        let extension = match to {
            Picture::Png => "png",
            Picture::Dds => "dds",
        };
        // Not the dictionary's own name: Extract writes a file there.
        let name = format!("{}_{extension}", base_name(&a));
        // A file to a texture, or to each of its layers in PNG.
        let files: Vec<(usize, u32)> = texs
            .iter()
            .enumerate()
            .flat_map(|(i, t)| {
                let layers = if to == Picture::Png && t.shape != Shape::Volume { t.depth.max(1) } else { 1 };
                (0..layers).map(move |layer| (i, layer))
            })
            .collect();
        let batch = batch_ui::Batch {
            total: files.len(),
            summary: if files.len() == texs.len() { "{} of {} textures saved · {}" } else { "{} of {} files saved · {}" },
            item: Box::new(move |n| {
                let (i, layer) = files[n];
                let t = &texs[i];
                // The position keeps unnamed and repeated ones apart, in order.
                let hash = t.hash.map_or_else(String::new, |h| format!("_{h:08x}"));
                let part = if to == Picture::Png && t.depth > 1 { format!("_layer{:03}", layer + 1) } else { String::new() };
                Ok((format!("{:04}{hash}{part}.{extension}", i + 1), encode(&bytes, t, to, layer)?))
            }),
        };
        self.export_batch(&a, name, batch, cx);
    }
}
