//! The mod screen, and replacing a model's textures from the 3D view.

use gpui::{AnyElement, ClickEvent, Context, div, img, prelude::*, px, uniform_list};

use super::{Chomp, ModelTex, ModelView, Pane, empty};
use crate::i18n::{group, tr, tr_error, trf};
use crate::mods;
use crate::theme::Theme;
use crate::ui::{self, Variant};

impl Chomp {
    /// Tells the library which pictures the mod puts in place, for the 3D view.
    pub(super) fn sync_mod_pictures(&mut self) {
        let Some(lib) = self.lib.as_ref() else { return };
        let mut pics = lib.mod_pictures.lock().unwrap();
        pics.clear();
        pics.extend(self.modpack.textures.iter().map(|r| (r.hash, r.picture.clone())));
    }

    /// What Replace would change: for now, a readable texture picked on the
    /// selected model.
    pub(super) fn replace_target(&self) -> Option<ModelTex> {
        let current = self.current_id();
        let m = self.model.as_ref().filter(|m| Some(m.id) == current)?;
        m.textures.get(m.tex_sel).filter(|t| t.readable).cloned()
    }

    /// Replace (R or the button).
    pub(super) fn replace_selected(&mut self, cx: &mut Context<Self>) {
        match self.model.as_ref().and_then(|m| m.textures.get(m.tex_sel).cloned()) {
            Some(t) => self.replace_texture(t, cx),
            None => self.say(tr("Replace works on model textures for now: open a model and pick one of its textures."), cx),
        }
    }

    fn replace_texture(&mut self, t: ModelTex, cx: &mut Context<Self>) {
        if !t.readable {
            self.say(tr_error("texture compressed with BCPack, not supported yet"), cx);
            return;
        }
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("Choose a PNG").into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let p = path.clone();
            // Read it now, to tell at once when it cannot be used.
            let r = cx.background_executor().spawn(async move { mods::picture(&p, t.width, t.height).map(|(_, scaled)| scaled) }).await;
            this.update(cx, |this, cx| match r {
                Ok(scaled) => {
                    this.modpack.set(t.hash, path);
                    this.mod_changed(cx);
                    let msg: String = if scaled { trf("Texture replaced · the picture was scaled to {}", &[&format!("{}x{}", t.width, t.height)]) } else { tr("Texture replaced").into() };
                    this.say(msg, cx);
                }
                Err(e) => this.say(trf("Replace failed: {}", &[&tr_error(&e)]), cx),
            })
            .ok();
        })
        .detach();
    }

    fn revert_texture(&mut self, hash: u64, cx: &mut Context<Self>) {
        self.modpack.remove(hash);
        self.mod_changed(cx);
        self.say(tr("Texture back to the game's"), cx);
    }

    /// Saves the mod, and shows the change in the 3D view.
    fn mod_changed(&mut self, cx: &mut Context<Self>) {
        if let Err(e) = self.modpack.save() {
            self.say(trf("Could not save the mod: {}", &[&e.to_string()]), cx);
        }
        self.built = None;
        self.sync_mod_pictures();
        // The kept animation model has the old pictures.
        self.anim_rig = None;
        if let Some(lib) = self.lib.clone() {
            if self.current().is_some_and(super::is_clip) {
                self.start_animation(std::time::Duration::ZERO, cx);
            } else if let Some(m) = self.model.as_ref() {
                let (id, view, sel) = (m.id, m.view, m.tex_sel);
                let boxes = m.bvh.as_ref().is_some_and(|o| o.on);
                self.drop_model();
                self.start_model(id, lib, cx);
                if let Some(m) = self.model.as_mut() {
                    if let Some(o) = m.bvh.as_mut() {
                        o.on = boxes;
                    }
                    m.view = view;
                    m.tex_sel = sel;
                }
            }
        }
        cx.notify();
    }

    /// Saves a model's texture, as the game has it, as a PNG.
    fn export_model_texture(&mut self, t: ModelTex, cx: &mut Context<Self>) {
        let Some(lib) = self.lib.clone() else { return };
        let chosen = super::export_ui::ask_save_path(self.extract_dir.clone(), format!("{:016x}.png", t.hash), cx);
        cx.spawn(async move |this, cx| {
            let Some(dest) = chosen.await else { return };
            let out = dest.clone();
            let r = cx
                .background_executor()
                .spawn(async move {
                    use chomp_vfs::texture;
                    let (store, i) = lib.ttdb.find(t.hash).ok_or("no such texture")?;
                    let tx = store.texture(i);
                    let c = texture::Codec::of(tx.format).ok_or("unknown texture format")?;
                    let data = store.pixels(i, u64::MAX)?;
                    let rgba = texture::picture(&data, &tx, c, &texture::Layout::tiled(&tx, c)?)?;
                    image::save_buffer(&out, &rgba, tx.width, tx.height, image::ExtendedColorType::Rgba8).map_err(|e| e.to_string())
                })
                .await;
            this.update(cx, |this, cx| {
                let msg = match r {
                    Ok(()) => trf("PNG saved · {}", &[&dest.display()]),
                    Err(e) => trf("Save PNG failed: {}", &[&tr_error(&e)]),
                };
                this.say(msg, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Writes the mod's patches where the user picks.
    fn build_mod(&mut self, cx: &mut Context<Self>) {
        let Some(lib) = self.lib.clone() else { return };
        if self.building || self.modpack.textures.is_empty() {
            return;
        }
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr("Choose where the patches go").into()),
        });
        let items = self.modpack.textures.clone();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(dir) = paths.into_iter().next() else { return };
            this.update(cx, |this, cx| {
                this.building = true;
                this.say(tr("Building the mod…"), cx);
            })
            .ok();
            let d = dir.clone();
            let r = cx.background_executor().spawn(async move { mods::build(&lib.ttdb, &items, &d) }).await;
            this.update(cx, |this, cx| {
                this.building = false;
                match r {
                    Ok(b) => {
                        let mut msg = trf("Built · {} textures · {} patches · {}", &[&b.textures.to_string(), &b.patches.to_string(), &dir.display()]);
                        if let Some((h, e)) = b.failed.first() {
                            msg = format!("{msg} · {}", trf("{} left out ({}: {})", &[&b.failed.len().to_string(), &format!("{h:016x}"), &tr_error(e)]));
                        }
                        this.built = Some((dir, b.spec));
                        this.say(msg, cx);
                    }
                    Err(e) => this.say(trf("Build failed: {}", &[&tr_error(&e)]), cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// The model's textures under the 3D view, in a list whose height drags:
    /// pick one, save it, replace it.
    pub(super) fn model_textures(&self, t: &Theme, m: &ModelView, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if m.textures.is_empty() {
            return Vec::new();
        }
        let theme = t.clone();
        let list = uniform_list(
            "model-textures",
            m.textures.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                let t = &theme;
                let Some(m) = this.model.as_ref() else { return Vec::new() };
                range
                    .filter_map(|k| {
                        let tx = m.textures.get(k)?;
                        let on = k == m.tex_sel;
                        let replaced = this.modpack.get(tx.hash).is_some();
                        let (a, b, hash) = (tx.clone(), tx.clone(), tx.hash);
                        Some(
                            div()
                                .id(("model-tex", k))
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .h(px(36.))
                                .px(px(8.))
                                .rounded(px(2.))
                                .when(on, |d| d.bg(t.bg_raised))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    if let Some(m) = this.model.as_mut() {
                                        m.tex_sel = k;
                                    }
                                    cx.notify();
                                }))
                                .child(div().w(px(8.)).h(px(8.)).rounded(px(4.)).flex_none().bg(if tx.color { t.accent } else { t.border }))
                                .child(
                                    ui::mono(t, format!("{:016x} · {}x{} · {}", tx.hash, tx.width, tx.height, tx.format))
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(11.))
                                        .text_color(if tx.readable { t.text_muted } else { t.text_faint })
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis(),
                                )
                                .children(replaced.then(|| ui::tag(t, tr("Replaced"), t.accent)))
                                .when(on, |d| {
                                    d.child(ui::button(t, ("model-tex-png", k), tr("PNG…"), Variant::Ghost).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.export_model_texture(a.clone(), cx))))
                                        .child(if replaced {
                                            ui::button(t, ("model-tex-revert", k), tr("Revert"), Variant::Ghost).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.revert_texture(hash, cx)))
                                        } else {
                                            ui::button(t, ("model-tex-replace", k), tr("Replace…"), Variant::Secondary).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.replace_texture(b.clone(), cx)))
                                        })
                                }),
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(self.model_textures_scroll.clone())
        .size_full()
        .p(px(4.))
        .pr(px(12.));
        let title = div().text_size(px(11.)).text_color(t.text_faint).child(trf("Textures · {}", &[&m.textures.len().to_string()])).into_any_element();
        // Five rows until dragged: the model matters more.
        let [edge, body] = self.pane(t, Pane::ModelTextures, Some(190.), list, cx);
        vec![edge, title, body]
    }

    /// The mod being made: what it replaces, and building it.
    pub(super) fn mods_screen(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        if self.modpack.textures.is_empty() {
            return empty(t, "icons/layers.svg", tr("No mods yet"), tr("Open a model in the Browser and replace one of its textures to make the first one.")).into_any_element();
        }
        let lib = self.lib.clone();
        let rows = self.modpack.textures.iter().enumerate().map(|(k, r)| {
            let info: String = lib.as_ref().and_then(|l| l.ttdb.find(r.hash)).map_or_else(
                || tr("not in this game folder").into(),
                |(s, i)| {
                    let tx = s.texture(i);
                    format!("{}x{} · {}", tx.width, tx.height, chomp_vfs::texture::Codec::of(tx.format).map_or("?", |c| c.name()))
                },
            );
            let hash = r.hash;
            let missing = !r.picture.exists();
            div()
                .flex()
                .items_center()
                .gap(px(14.))
                .p(px(10.))
                .bg(t.bg_surface)
                .rounded(px(4.))
                .border_1()
                .border_color(t.border)
                .child(div().size(px(48.)).flex_none().rounded(px(2.)).bg(t.bg_raised).overflow_hidden().child(img(r.picture.clone()).size_full()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().flex().gap(px(10.)).child(ui::mono(t, format!("{hash:016x}"))).child(ui::mono(t, info).text_color(t.text_faint)))
                        .child(
                            ui::mono(t, r.picture.display().to_string())
                                .text_size(px(11.))
                                .text_color(if missing { t.danger } else { t.text_faint })
                                .mt(px(4.))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis(),
                        ),
                )
                .child(ui::button(t, ("mod-remove", k), tr("Remove"), Variant::Ghost).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.revert_texture(hash, cx))))
        });
        let spec = self.built.as_ref().map(|(dir, spec)| {
            let long = spec.len() > mods::SPEC_LIMIT;
            let text = spec.clone();
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .max_w(px(900.))
                .p(px(14.))
                .bg(t.bg_surface)
                .rounded(px(4.))
                .border_1()
                .border_color(if long { t.danger } else { t.border })
                .child(div().text_size(px(12.)).text_color(t.text_muted).child(trf(
                    "Patches written to {}. Run the game with VICTORY_FILE_PATCH set to the spec ({} characters, also in spec.txt).",
                    &[&dir.display(), &group(spec.len())],
                )))
                .children(long.then(|| {
                    div()
                        .text_size(px(12.))
                        .text_color(t.danger)
                        .child(tr("The spec is longer than an environment variable can hold (32,767 characters): replace fewer textures, or build them in parts."))
                }))
                .child(div().flex().child(ui::button(t, "mod-copy", tr("Copy spec"), Variant::Secondary).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
                    this.say(tr("Spec copied"), cx);
                }))))
        });
        div()
            .id("mods")
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(56.))
            .py(px(44.))
            .overflow_y_scroll()
            .child(ui::section(t, tr("Mod")))
            .child(div().w(px(56.)).h(px(2.)).bg(t.accent).mt(px(12.)).mb(px(12.)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .max_w(px(900.))
                    .child(div().flex_1().text_color(t.text_muted).child(trf("{} textures replaced", &[&self.modpack.textures.len().to_string()])))
                    .child(
                        ui::button(t, "mod-build", if self.building { tr("Building…") } else { tr("Build patches…") }, Variant::Primary)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.build_mod(cx))),
                    ),
            )
            .children(spec)
            .child(div().flex().flex_col().gap(px(8.)).max_w(px(900.)).children(rows))
            .into_any_element()
    }
}
