//! The texture viewer: one channel at a time, any mip, the layers of arrays
//! and the faces of cube maps, a normal map with its blue rebuilt, and the
//! dictionary's textures to pick from.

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

/// Whether the format may hold a normal map with only red and green.
fn may_be_normal(c: Codec) -> bool {
    matches!(c, Codec::Bc1 | Codec::Bc2 | Codec::Bc3 | Codec::Bc5 | Codec::Bc7 | Codec::Rgba8 | Codec::Bgra8 | Codec::Rg8)
}

/// Whether the format stores only red and green, so that a texture in it is
/// a normal map and starts with its blue rebuilt.
pub(super) fn two_channel(c: Codec) -> bool {
    matches!(c, Codec::Bc5 | Codec::Rg8)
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

impl Chomp {
    /// Decodes one layer and mip of texture `index` off the UI thread.
    pub(super) fn decode_texture(&mut self, index: usize, layer: u32, mip: u32, normal: bool, cx: &mut Context<Self>) {
        let Some((id, p)) = self.preview.as_ref() else { return };
        let (id, bytes) = (*id, p.bytes.clone());
        let Some(texs) = p.textures.clone() else { return };
        let channel = self.tex_channel;
        // Another layer or mip of the same texture: the old picture stays
        // until the new one is ready.
        let old = match self.tex.as_ref() {
            Some(v) if v.id == id && v.index == index => self.tex.take().and_then(|v| v.image),
            _ => {
                self.drop_texture();
                None
            }
        };
        self.tex = Some(TexView { id, index, layer, mip, normal, shown: (channel, normal), rgba: None, image: old });
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move {
                    let t = &texs[index];
                    let c = Codec::of(t.format).ok_or_else(|| trf("DXGI format {} not supported yet", &[&t.format]))?;
                    // The mip as a texture of its own; two-channel normals come
                    // without blue, which `render` rebuilds when asked.
                    let level = chomp_vfs::texture::mip(t, mip.min(t.mips.saturating_sub(1)));
                    let l = Layout::level(t, c, mip.min(t.mips.saturating_sub(1)))?.layer(layer);
                    let rgba = chomp_vfs::texture::picture_with(bytes.get(t.data..).unwrap_or_default(), &level, c, &l, false)?;
                    let img = render(&rgba, level.width, level.height, channel, normal && may_be_normal(c))?;
                    Ok::<_, String>((Arc::new((rgba, level.width, level.height)), img))
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(v) = this.tex.as_mut().filter(|v| v.id == id && v.index == index && v.layer == layer && v.mip == mip) else {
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
        let (id, index, layer, mip, normal) = (v.id, v.index, v.layer, v.mip, v.normal);
        let Some(rgba) = v.rgba.clone().filter(|_| v.shown != (channel, normal)) else { return };
        let rebuild = normal && texs.get(index).and_then(|t| Codec::of(t.format)).is_some_and(may_be_normal);
        cx.spawn(async move |this, cx| {
            let img = cx.background_executor().spawn(async move { render(&rgba.0, rgba.1, rgba.2, channel, rebuild) }).await;
            this.update(cx, |this, cx| {
                let Ok(img) = img else { return };
                // Only the choice still wanted, of the layer still shown.
                let wanted = this.tex_channel == channel;
                match this.tex.as_mut().filter(|v| wanted && v.id == id && v.index == index && v.layer == layer && v.mip == mip && v.normal == normal && v.rgba.is_some()) {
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
        if v.mip > 0 {
            s += &format!("_mip{}", v.mip);
        }
        // A two-channel normal map is always a normal map: no tag for it.
        if v.shown.1 && Codec::of(t.format).is_some_and(|c| may_be_normal(c) && !two_channel(c)) {
            s += "_normal";
        }
        if v.shown.0 != Channel::Rgba {
            let name = CHANNELS.iter().find(|c| c.0 == v.shown.0).map_or("", |c| c.1);
            s += &format!("_{}", name.to_lowercase());
        }
        s
    }

    /// Shows another layer and/or mip of the shown texture.
    fn show_texture_at(&mut self, layer: Option<u32>, mip: Option<u32>, cx: &mut Context<Self>) {
        let Some((index, normal, l, m)) = self.tex.as_ref().map(|v| (v.index, v.normal, v.layer, v.mip)) else { return };
        self.decode_texture(index, layer.unwrap_or(l), mip.unwrap_or(m), normal, cx);
        cx.notify();
    }

    /// A dictionary's textures: the picture on a stage, what it is, the mip,
    /// layer and face to look at, and the dictionary's list.
    pub(super) fn texture_view(&self, t: &Theme, texs: Arc<Vec<Texture>>, cx: &mut Context<Self>) -> AnyElement {
        if texs.is_empty() {
            let frame = div().flex_1().min_h(px(160.)).rounded(px(2.)).bg(t.bg_raised).overflow_hidden().flex().flex_col();
            return frame.p(px(12.)).text_size(px(12.)).text_color(t.text_faint).child(tr("Empty dictionary")).into_any_element();
        }
        let view = self.tex.as_ref();
        let i = view.map_or(0, |v| v.index).min(texs.len() - 1);
        let tx = &texs[i];
        let (layer, mip) = view.map_or((0, 0), |v| (v.layer, v.mip));
        let codec = Codec::of(tx.format).map_or_else(|| format!("DXGI {}", tx.format), |c| c.name().to_string());
        let hash = tx.hash.map_or_else(|| tr("unnamed").to_string(), |h| format!("{h:08x}"));
        let mut info = format!("{}×{} · {codec} · {} mips", tx.width, tx.height, tx.mips);
        match tx.shape {
            Shape::Cube => info += tr(" · cube map"),
            Shape::Volume => info += tr(" · volume"),
            Shape::Flat if tx.depth > 1 => info += &trf(" · {} layers", &[&tx.depth]),
            Shape::Flat => {}
        }
        let arrow = |id: &'static str, icon: &'static str, on: bool, go: Box<dyn Fn(&mut Self, &mut Context<Self>)>, cx: &mut Context<Self>| {
            let hover = t.bg_overlay;
            div()
                .id(id)
                .size(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(2.))
                .when(on, |d| d.cursor_pointer().hover(move |s| s.bg(hover)).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| go(this, cx))))
                .child(ui::icon(icon, 14., if on { t.text } else { t.text_faint }))
        };
        let picture: AnyElement = match view.and_then(|v| v.image.clone()) {
            None => div().flex_1().flex().items_center().justify_center().text_size(px(12.)).text_color(t.text_faint).child(tr("Decoding…")).into_any_element(),
            Some(Err(e)) => div().flex_1().p(px(12.)).text_size(px(12.)).text_color(t.danger).child(e).into_any_element(),
            Some(Ok(img)) => {
                let (light, dark) = (t.bg_overlay, t.bg_raised);
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let sz = img.size(0);
                        let (iw, ih) = (i32::from(sz.width) as f32, i32::from(sz.height) as f32);
                        // Room around the picture for what floats over the stage.
                        let (bw, bh) = (f32::from(bounds.size.width) - 24., f32::from(bounds.size.height) - 24.);
                        if iw <= 0. || ih <= 0. || bw <= 0. || bh <= 0. {
                            return;
                        }
                        // Fit inside, no larger than 4× the texture.
                        let k = (bw / iw).min(bh / ih).min(4.);
                        let (w, h) = (iw * k, ih * k);
                        let (x0, y0) = (bounds.origin.x + px(12. + (bw - w) / 2.), bounds.origin.y + px(12. + (bh - h) / 2.));
                        const SQ: f32 = 12.;
                        window.paint_quad(gpui::fill(Bounds::new(point(x0, y0), size(px(w), px(h))), dark));
                        let (nx, ny) = ((w / SQ).ceil() as i32, (h / SQ).ceil() as i32);
                        for cy in 0..ny {
                            for cxx in 0..nx {
                                if (cxx + cy) % 2 == 0 {
                                    let (qx, qy) = (cxx as f32 * SQ, cy as f32 * SQ);
                                    let q = Bounds::new(point(x0 + px(qx), y0 + px(qy)), size(px(SQ.min(w - qx)), px(SQ.min(h - qy))));
                                    window.paint_quad(gpui::fill(q, light));
                                }
                            }
                        }
                        let _ = window.paint_image(Bounds::new(point(x0, y0), size(px(w), px(h))), Corners::default(), img.clone(), 0, false);
                    },
                )
                .size_full()
                .into_any_element()
            }
        };

        // What the picture is: size of the mip, the layer and the face.
        let cube = tx.shape == Shape::Cube && tx.depth % 6 == 0;
        let (w, h) = ((tx.width >> mip).max(1), (tx.height >> mip).max(1));
        let mut stat = trf("{}×{} · mip {}", &[&w, &h, &mip]);
        if cube {
            stat += &trf(" · cube {}/{}", &[&(layer / 6 + 1), &(tx.depth / 6)]);
            stat += &trf(" · face {}", &[&FACES[layer as usize % 6]]);
        } else if tx.depth > 1 && tx.shape != Shape::Volume {
            stat += &trf(" · layer {}/{}", &[&(layer + 1), &tx.depth]);
        }
        let channel = self.tex_channel;
        let channels = ui::seg(t).children(CHANNELS.iter().enumerate().map(|(k, &(c, label))| {
            ui::seg_item(t, ("tex-channel", k), label, c == channel, true).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.tex_channel = c;
                this.repaint_texture(cx);
                cx.notify();
            }))
        }));
        let stage = div()
            .relative()
            .flex_1()
            .min_h(px(160.))
            .flex()
            .flex_col()
            .rounded(px(4.))
            .border_1()
            .border_color(t.border)
            .bg(t.bg_app)
            .overflow_hidden()
            .child(picture)
            .child(div().absolute().top(px(8.)).left(px(8.)).child(channels))
            .child(ui::stage_plate(t).absolute().right(px(8.)).bottom(px(8.)).child(ui::mono(t, stat).text_size(px(11.)).text_color(t.text_muted)));

        // Under the stage: mip, layer or face, and the blue of a normal map.
        let stepper = |label: &'static str, ids: [&'static str; 2], shown: String, at: u32, last: u32, go: fn(&mut Self, u32, &mut Context<Self>), cx: &mut Context<Self>| {
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .child(ui::field_label(t, label))
                .child(arrow(ids[0], "icons/chevron-left.svg", at > 0, Box::new(move |this, cx| go(this, at - 1, cx)), cx))
                .child(ui::mono(t, shown).text_size(px(11.)).min_w(px(40.)).flex().justify_center())
                .child(arrow(ids[1], "icons/chevron-right.svg", at < last, Box::new(move |this, cx| go(this, at + 1, cx)), cx))
        };
        let mut options = div().flex().flex_wrap().items_center().gap_x(px(12.)).gap_y(px(6.));
        if tx.mips > 1 {
            options = options.child(stepper(tr("Mip"), ["mip-prev", "mip-next"], format!("{mip} / {}", tx.mips - 1), mip, tx.mips - 1, |this, to, cx| this.show_texture_at(None, Some(to), cx), cx));
        }
        if cube {
            if tx.depth > 6 {
                let (cubes, at) = (tx.depth / 6, layer / 6);
                options = options.child(stepper(tr("Cube"), ["cube-prev", "cube-next"], format!("{} / {cubes}", at + 1), at, cubes - 1, |this, to, cx| {
                    let face = this.tex.as_ref().map_or(0, |v| v.layer % 6);
                    this.show_texture_at(Some(to * 6 + face), None, cx)
                }, cx));
            }
            options = options.child(ui::seg(t).children(FACES.iter().enumerate().map(|(k, &face)| {
                ui::seg_item(t, ("tex-face", k), face, k as u32 == layer % 6, true).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let cube = this.tex.as_ref().map_or(0, |v| v.layer / 6);
                    this.show_texture_at(Some(cube * 6 + k as u32), None, cx);
                }))
            })));
        } else if tx.depth > 1 && tx.shape != Shape::Volume {
            options = options.child(stepper(tr("Layer"), ["layer-prev", "layer-next"], format!("{} / {}", layer + 1, tx.depth), layer, tx.depth - 1, |this, to, cx| this.show_texture_at(Some(to), None, cx), cx));
        }
        if Codec::of(tx.format).is_some_and(may_be_normal) {
            let on = view.is_some_and(|v| v.normal);
            options = options.child(
                div()
                    .id("tex-normal")
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(super::browser_ui::checkbox(t, on))
                    .child(tr("Rebuild blue (2-channel normal)"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        if let Some(v) = this.tex.as_mut() {
                            v.normal = !v.normal;
                        }
                        this.repaint_texture(cx);
                        cx.notify();
                    })),
            );
        }

        let header = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(arrow("tex-prev", "icons/chevron-left.svg", i > 0, Box::new(|this, cx| this.step_texture(-1, cx)), cx))
            .child(ui::mono(t, format!("{} / {}", i + 1, texs.len())).text_size(px(12.)))
            .child(arrow("tex-next", "icons/chevron-right.svg", i + 1 < texs.len(), Box::new(|this, cx| this.step_texture(1, cx)), cx))
            .child(ui::mono(t, hash).text_size(px(12.)).text_color(t.text_muted).ml(px(6.)))
            .child(ui::spacer())
            .child(ui::mono(t, info).text_size(px(11.)).text_color(t.text_faint).overflow_hidden().whitespace_nowrap().text_ellipsis());
        let mut page = div().flex_1().min_h_0().flex().flex_col().gap(px(10.)).child(header).child(stage).child(options);
        if texs.len() > 1 {
            page = page.child(ui::field_label(t, trf("In the dictionary · {}", &[&texs.len()]))).children(self.texture_list(t, texs.clone(), i, cx));
        }
        page.into_any_element()
    }

    /// The dictionary's textures, to pick one: a swatch, the name and what
    /// it is, the shown one in white.
    fn texture_list(&self, t: &Theme, texs: Arc<Vec<Texture>>, shown: usize, cx: &mut Context<Self>) -> [AnyElement; 2] {
        let (text, faint, picked_bg, picked_text, hover, swatch) = (t.text, t.text_faint, t.text, t.text_on_light, t.bg_overlay, t.bg_raised);
        let mono = t.font_mono.clone();
        let list = uniform_list(
            "textures",
            texs.len(),
            cx.processor(move |_this, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|i| {
                        let picked = i == shown;
                        let tx = &texs[i];
                        let codec = Codec::of(tx.format).map_or_else(|| format!("DXGI {}", tx.format), |c| c.name().to_string());
                        let hash = tx.hash.map_or_else(|| tr("unnamed").to_string(), |h| format!("{h:08x}"));
                        div()
                            .id(("texture-row", i))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .w_full()
                            .h(px(34.))
                            .px(px(8.))
                            .rounded(px(2.))
                            .cursor_pointer()
                            .text_size(px(11.))
                            .font_family(mono.clone())
                            .whitespace_nowrap()
                            .when(picked, |d| d.bg(picked_bg))
                            .when(!picked, |d| d.hover(move |s| s.bg(hover)))
                            .child(
                                div()
                                    .size(px(24.))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(2.))
                                    .bg(if picked { swatch.opacity(0.35) } else { swatch })
                                    .text_size(px(10.))
                                    .text_color(if picked { picked_text } else { faint })
                                    .child((i + 1).to_string()),
                            )
                            .child(div().flex_1().min_w_0().overflow_hidden().text_color(if picked { picked_text } else { text }).child(hash))
                            .child(div().flex_none().text_color(if picked { picked_text } else { faint }).child(format!("{}×{} · {codec}", tx.width, tx.height)))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if this.tex.as_ref().is_none_or(|v| v.index != i) {
                                    this.show_texture(i, cx);
                                    cx.notify();
                                }
                            }))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.textures_scroll)
        .size_full()
        .p(px(4.))
        .pr(px(12.));
        // Four rows until dragged: the picture matters more.
        self.pane(t, Pane::Textures, Some(140.), list, cx)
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
