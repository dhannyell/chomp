//! Looking into the shown texture: one channel at a time, a normal map with
//! its blue rebuilt, and the layers of arrays and cube maps.

use super::*;
use chomp_vfs::texture::{normal_blue, Codec, Layout, Shape, Texture};

/// Which of the picture's channels are shown.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Channel {
    /// Colour over a checkerboard where alpha lets it through.
    Rgba,
    /// Colour alone: alpha often holds other data.
    Rgb,
    Red,
    Green,
    Blue,
    Alpha,
}

const CHANNELS: [(Channel, &str); 6] =
    [(Channel::Rgba, "RGBA"), (Channel::Rgb, "RGB"), (Channel::Red, "R"), (Channel::Green, "G"), (Channel::Blue, "B"), (Channel::Alpha, "A")];

/// A cube map's faces, in the order the layers hold them.
const FACES: [&str; 6] = ["+X", "−X", "+Y", "−Y", "+Z", "−Z"];

/// Whether the format may hold a normal map with only red and green. BC5
/// is not offered: it is always shown rebuilt.
fn may_be_normal(c: Codec) -> bool {
    matches!(c, Codec::Bc1 | Codec::Bc2 | Codec::Bc3 | Codec::Bc7 | Codec::Rgba8 | Codec::Bgra8 | Codec::Rg8)
}

/// The picture (RGBA) as shown, in the RGBA layout wgpui expects.
fn paint(rgba: &[u8], channel: Channel, normal: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for p in rgba.chunks_exact(4) {
        let [r, g, mut b, mut a] = [p[0], p[1], p[2], p[3]];
        if normal {
            (b, a) = (normal_blue(r, g), 255);
        }
        let [r, g, b, a] = match channel {
            Channel::Rgba => [r, g, b, a],
            Channel::Rgb => [r, g, b, 255],
            Channel::Red => [r, r, r, 255],
            Channel::Green => [g, g, g, 255],
            Channel::Blue => [b, b, b, 255],
            Channel::Alpha => [a, a, a, 255],
        };
        out.extend([r, g, b, a]);
    }
    out
}

fn render(rgba: &[u8], width: u32, height: u32, channel: Channel, normal: bool) -> Result<Arc<RenderImage>, String> {
    let img = image::RgbaImage::from_raw(width, height, paint(rgba, channel, normal)).ok_or_else(|| tr("invalid size").to_string())?;
    Ok(Arc::new(RenderImage::new(vec![image::Frame::new(img)])))
}

/// Which layer is shown, as the viewer says it.
fn layer_name(t: &Texture, layer: u32) -> String {
    if t.shape == Shape::Cube && t.depth % 6 == 0 {
        trf("Cube {} of {} · {}", &[&(layer / 6 + 1), &(t.depth / 6), &FACES[layer as usize % 6]])
    } else {
        trf("Layer {} of {}", &[&(layer + 1), &t.depth])
    }
}

impl Chomp {
    /// Decodes one layer of texture `index` off the UI thread.
    pub(super) fn decode_texture(&mut self, index: usize, layer: u32, normal: bool, cx: &mut Context<Self>) {
        let Some((id, p)) = self.preview.as_ref() else { return };
        let (id, bytes) = (*id, p.bytes.clone());
        let Some(texs) = p.textures.clone() else { return };
        let channel = self.tex_channel;
        // Another layer of the same texture: the old picture stays until the
        // new one is ready.
        let old = match self.tex.as_ref() {
            Some(v) if v.id == id && v.index == index => self.tex.take().and_then(|v| v.image),
            _ => {
                self.drop_texture();
                None
            }
        };
        self.tex = Some(TexView { id, index, layer, normal, shown: (channel, normal), rgba: None, image: old });
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move {
                    let t = &texs[index];
                    let c = Codec::of(t.format).ok_or_else(|| trf("DXGI format {} not supported yet", &[&t.format]))?;
                    let l = Layout::tiled(t, c)?.layer(layer);
                    let rgba = chomp_vfs::texture::picture(bytes.get(t.data..).unwrap_or_default(), t, c, &l)?;
                    let img = render(&rgba, t.width, t.height, channel, normal && may_be_normal(c))?;
                    Ok::<_, String>((Arc::new((rgba, t.width, t.height)), img))
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(v) = this.tex.as_mut().filter(|v| v.id == id && v.index == index && v.layer == layer) else {
                    if let Ok((_, img)) = decoded {
                        this.stale.push(img);
                    }
                    return;
                };
                let old = v.image.take();
                match decoded {
                    Ok((rgba, img)) => {
                        v.rgba = Some(rgba);
                        v.shown = (channel, normal);
                        v.image = Some(Ok(img));
                    }
                    Err(e) => {
                        v.rgba = None;
                        v.image = Some(Err(SharedString::from(tr_error(&e))));
                    }
                }
                if let Some(Ok(img)) = old {
                    this.stale.push(img);
                }
                // The choice may have changed while decoding.
                this.repaint_texture(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Shows the decoded layer again when the channel or the normal map
    /// choice differs from what is on screen.
    fn repaint_texture(&mut self, cx: &mut Context<Self>) {
        let channel = self.tex_channel;
        let Some(texs) = self.shown_preview().and_then(|p| p.textures.clone()) else { return };
        let Some(v) = self.tex.as_ref() else { return };
        let (id, index, layer, normal) = (v.id, v.index, v.layer, v.normal);
        let Some(rgba) = v.rgba.clone().filter(|_| v.shown != (channel, normal)) else { return };
        let rebuild = normal && texs.get(index).and_then(|t| Codec::of(t.format)).is_some_and(may_be_normal);
        cx.spawn(async move |this, cx| {
            let img = cx.background_executor().spawn(async move { render(&rgba.0, rgba.1, rgba.2, channel, rebuild) }).await;
            this.update(cx, |this, cx| {
                let Ok(img) = img else { return };
                // Only the choice still wanted, of the layer still shown.
                let wanted = this.tex_channel == channel;
                match this.tex.as_mut().filter(|v| wanted && v.id == id && v.index == index && v.layer == layer && v.normal == normal && v.rgba.is_some()) {
                    Some(v) => {
                        v.shown = (channel, normal);
                        if let Some(Ok(old)) = v.image.replace(Ok(img)) {
                            this.stale.push(old);
                        }
                    }
                    None => this.stale.push(img),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// What the file name of a saved picture adds, so that a single channel
    /// or layer does not pass for the whole texture.
    pub(super) fn texture_suffix(&self, t: &Texture) -> String {
        let Some(v) = self.tex.as_ref() else { return String::new() };
        let mut s = String::new();
        if t.depth > 1 {
            s += &format!("_layer{}", v.layer + 1);
        }
        if v.shown.1 && Codec::of(t.format).is_some_and(may_be_normal) {
            s += "_normal";
        }
        if v.shown.0 != Channel::Rgba {
            let name = CHANNELS.iter().find(|c| c.0 == v.shown.0).map_or("", |c| c.1);
            s += &format!("_{}", name.to_lowercase());
        }
        s
    }

    /// The row under the picture's title: channels, the normal map switch
    /// and, for arrays and cube maps, the layer.
    pub(super) fn texture_controls(&self, t: &Theme, tx: &Texture, cx: &mut Context<Self>) -> AnyElement {
        let channel = self.tex_channel;
        let segments = div().flex().flex_none().h(px(24.)).rounded(px(2.)).overflow_hidden().bg(t.bg_app).children(CHANNELS.iter().enumerate().map(|(i, &(c, label))| {
            let on = c == channel;
            let hover = t.bg_overlay;
            div()
                .id(("tex-channel", i))
                .flex()
                .items_center()
                .px(px(9.))
                .cursor_pointer()
                .bg(if on { t.text } else { gpui::transparent_black() })
                .text_color(if on { t.text_on_light } else { t.text_muted })
                .when(!on, |d| d.hover(move |s| s.bg(hover)))
                .child(ui::display(t, label, 13.))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.tex_channel = c;
                    this.repaint_texture(cx);
                    cx.notify();
                }))
        }));
        let mut row = div().flex().flex_wrap().items_center().gap(px(8.)).px(px(8.)).pt(px(6.)).child(segments);
        if Codec::of(tx.format).is_some_and(may_be_normal) {
            let on = self.tex.as_ref().is_some_and(|v| v.normal);
            let variant = if on { Variant::Neutral } else { Variant::Ghost };
            row = row.child(ui::button(t, "tex-normal", tr("Normal map"), variant).h(px(24.)).px(px(8.)).when(on, |d| d.text_color(t.text)).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                if let Some(v) = this.tex.as_mut() {
                    v.normal = !v.normal;
                }
                this.repaint_texture(cx);
                cx.notify();
            })));
        }
        if tx.depth > 1 && tx.shape != Shape::Volume {
            let layer = self.tex.as_ref().map_or(0, |v| v.layer);
            let arrow = |id: &'static str, icon: &'static str, to: Option<u32>, cx: &mut Context<Self>| {
                let hover = t.bg_overlay;
                div()
                    .id(id)
                    .size(px(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(2.))
                    .when_some(to, |d, to| {
                        d.cursor_pointer().hover(move |s| s.bg(hover)).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            let Some((index, normal)) = this.tex.as_ref().map(|v| (v.index, v.normal)) else { return };
                            this.decode_texture(index, to, normal, cx);
                            cx.notify();
                        }))
                    })
                    .child(ui::icon(icon, 14., if to.is_some() { t.text } else { t.text_faint }))
            };
            row = row.child(ui::spacer()).child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(arrow("layer-prev", "icons/chevron-left.svg", layer.checked_sub(1), cx))
                    .child(ui::mono(t, layer_name(tx, layer)).text_size(px(12.)))
                    .child(arrow("layer-next", "icons/chevron-right.svg", Some(layer + 1).filter(|&l| l < tx.depth), cx)),
            );
        }
        row.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_and_normal_maps() {
        let px = [10, 20, 30, 40];
        // Out in RGBA.
        assert_eq!(paint(&px, Channel::Rgba, false), [10, 20, 30, 40]);
        assert_eq!(paint(&px, Channel::Rgb, false), [10, 20, 30, 255]);
        assert_eq!(paint(&px, Channel::Alpha, false), [40, 40, 40, 255]);
        assert_eq!(paint(&px, Channel::Green, false), [20, 20, 20, 255]);
        // A flat normal points straight out.
        assert_eq!(paint(&[128, 128, 0, 0], Channel::Rgba, true), [128, 128, 254, 255]);
    }
}
