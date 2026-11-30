//! Saving a dictionary's textures: the shown one as DDS, or all of them as
//! PNG or DDS.

use super::*;
use chomp_vfs::texture::{self, Codec, Layout, Texture};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Picture {
    Png,
    Dds,
}

/// One texture's file, from the dictionary's decoded resource.
fn encode(b: &[u8], t: &Texture, to: Picture) -> Result<Vec<u8>, String> {
    let pixels = b.get(t.data..).unwrap_or_default();
    match to {
        Picture::Dds => chomp_vfs::dds::write(pixels, t),
        Picture::Png => {
            let c = Codec::of(t.format).ok_or_else(|| format!("DXGI format {} not supported yet", t.format))?;
            let rgba = texture::picture(pixels, t, c, &Layout::tiled(t, c)?)?;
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
                let layered = texs[index].depth > 1;
                let r = cx
                    .background_executor()
                    .spawn(async move { batch_ui::write_file(&out, &encode(&bytes, &texs[index], Picture::Dds)?) })
                    .await;
                this.update(cx, |this, cx| {
                    let msg = match r {
                        Ok(()) if layered => format!("{} · {}", trf("DDS saved · {}", &[&dest.display()]), tr("only the first layer")),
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
        let batch = batch_ui::Batch {
            total: texs.len(),
            summary: "{} of {} textures saved · {}",
            item: Box::new(move |i| {
                let t = &texs[i];
                // The position keeps unnamed and repeated ones apart, in order.
                let hash = t.hash.map_or_else(String::new, |h| format!("_{h:08x}"));
                Ok((format!("{:04}{hash}.{extension}", i + 1), encode(&bytes, t, to)?))
            }),
        };
        self.export_batch(&a, name, batch, cx);
    }
}
