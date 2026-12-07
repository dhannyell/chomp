//! The model viewer in the Browser inspector: the 3D stage with its render
//! modes, the detail and collision rows, and the texture carousel.

use super::*;
use chomp_render::Shading;
use gpui::{ElementId, ScrollHandle};

/// How long "PNG saved" stays on the capture button.
const SAVED_FOR: Duration = Duration::from_millis(1600);

/// What the viewer remembers about the shown model.
#[derive(Default)]
pub(super) struct State {
    /// The detail levels the drawable has, and the one shown.
    levels: Vec<usize>,
    lod: usize,
    /// A level is being read.
    busy: bool,
    /// Whether the geometry has vertex colours that differ from white, and
    /// texture coordinates.
    has_colors: bool,
    has_uvs: bool,
    /// When the picture was last saved.
    captured: Option<Instant>,
    /// The unavailable render mode under the pointer (its place in `MODES`).
    hint: Option<usize>,
    /// The texture strip's scroll, and where a drag of it started.
    strip: ScrollHandle,
    strip_drag: Option<gpui::Point<Pixels>>,
    /// Whether the bar under the strip is being dragged.
    strip_bar_drag: bool,
}

impl State {
    /// Notes what the geometry offers, once decoded.
    pub(super) fn set_model(&mut self, model: &chomp_render::Model, levels: Vec<usize>, lod: usize) {
        self.has_colors = model.tints.iter().any(|c| c[..3] != [255; 3]);
        self.has_uvs = !model.uvs.is_empty();
        if !levels.is_empty() || self.levels.is_empty() {
            self.levels = levels;
        }
        self.lod = lod;
    }
}

/// The render modes, in the order shown: label and the shading it selects.
const MODES: [(&str, Shading); 5] = [
    ("Shaded", Shading::Textured),
    ("Wireframe", Shading::Wireframe),
    ("Normals", Shading::Normals),
    ("Vertex color", Shading::VertexColor),
    ("UV", Shading::Uv),
];

/// Whether `s` is one of the lit modes (textures, material tints, plain).
fn is_shaded(s: Shading) -> bool {
    matches!(s, Shading::Textured | Shading::Materials | Shading::Clay)
}

/// Where the mode `s` sits in [`MODES`].
fn mode_of(s: Shading) -> usize {
    MODES.iter().position(|m| m.1 == s).unwrap_or(0)
}

/// The surface the lit mode shows after `s`, and the button that gets there.
fn next_surface(s: Shading) -> (Shading, &'static str) {
    match s {
        Shading::Textured => (Shading::Materials, tr("Color by material")),
        Shading::Materials => (Shading::Clay, tr("Plain")),
        _ => (Shading::Textured, tr("Textures")),
    }
}

/// A small action under a picture: text that lights up on hover.
fn action(t: &Theme, id: impl Into<ElementId>, label: &str) -> Stateful<Div> {
    let (bg, fg) = (t.bg_raised, t.text);
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .h(px(24.))
        .px(px(8.))
        .rounded(px(2.))
        .cursor_pointer()
        .text_color(t.text_muted)
        .hover(move |s| s.bg(bg).text_color(fg))
        .child(ui::display(t, label, 11.))
}

impl Chomp {
    /// Shows the model in another render mode.
    fn set_shading(&mut self, shading: Shading, cx: &mut Context<Self>) {
        let Some(m) = self.model.as_mut() else { return };
        m.view.shading = shading;
        let id = m.id;
        self.poll_model(id, cx);
        cx.notify();
    }

    /// Reads another detail level and shows it in place of the current one.
    fn set_model_lod(&mut self, level: usize, cx: &mut Context<Self>) {
        let Some(lib) = self.lib.clone() else { return };
        let Some(m) = self.model.as_mut() else { return };
        if m.viewer.busy || m.viewer.lod == level || !m.viewer.levels.contains(&level) {
            return;
        }
        m.viewer.busy = true;
        let (source, area) = (m.source, m.area.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move {
                    let a = lib.assets[source as usize].clone();
                    load_model_level(&lib, &a, level)
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(m) = this.model.as_mut().filter(|m| Rc::ptr_eq(&m.area, &area)) else { return };
                m.viewer.busy = false;
                match decoded {
                    Ok((model, _, levels)) => {
                        m.info = Some(Ok((model.positions.len(), model.indices.len() / 3, model.parts.len())));
                        m.viewer.set_model(&model, levels, level);
                        // A mode this level cannot show goes back to shaded.
                        if (matches!(m.view.shading, Shading::VertexColor) && !m.viewer.has_colors)
                            || (matches!(m.view.shading, Shading::Uv) && !m.viewer.has_uvs)
                        {
                            m.view.shading = Shading::Textured;
                        }
                        let model = Arc::new(model);
                        m.mesh = m.bvh.is_some().then(|| model.clone());
                        m.tex_override.clear();
                        m.shown = this.renderer.get_or_insert_with(chomp_render::Viewer::new).show(model);
                        m.sent = None;
                        // The boxes were fitted to the other geometry.
                        if let Some(o) = m.bvh.as_mut() {
                            o.reset();
                        }
                        if m.bvh.as_ref().is_some_and(|o| o.on) {
                            this.load_bvh(cx);
                        }
                    }
                    Err(e) => {
                        let msg = trf("Detail level {} could not be read: {}", &[&level, &tr_error(&e)]);
                        this.say(msg, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Switches the active vehicle paint (`RecipeTints`), wheel style, livery or wear overlay in place, keeping the camera.
    fn set_vehicle_variant(&mut self, paint_idx: usize, wheel_idx: usize, livery_idx: usize, wear_idx: usize, cx: &mut Context<Self>) {
        let Some(lib) = self.lib.clone() else { return };
        let Some(m) = self.model.as_mut() else { return };
        let Some(vv) = m.vehicle_variants.as_mut() else { return };
        if vv.busy {
            return;
        }
        let paint_idx = if vv.paints.is_empty() { 0 } else { paint_idx % vv.paints.len() };
        let wheel_idx = wheel_idx % WHEEL_STYLES.len();
        let livery_idx = livery_idx % (vv.liveries.len() + 1);
        let wear_idx = wear_idx % (vv.wears.len() + 1);
        if vv.paint_idx == paint_idx && vv.wheel_idx == wheel_idx && vv.livery_idx == livery_idx && vv.wear_idx == wear_idx {
            return;
        }
        vv.paint_idx = paint_idx;
        vv.wheel_idx = wheel_idx;
        vv.livery_idx = livery_idx;
        vv.wear_idx = wear_idx;
        vv.busy = true;
        let choice = VehicleVariantChoice {
            paint: vv.paints.get(paint_idx).map(|p| p.combo_idx),
            wheel_style: wheel_idx,
            livery: livery_idx,
            wear: wear_idx,
        };
        let (body_asset, lod, area, model_id) = (vv.body_asset, m.viewer.lod, m.area.clone(), m.id);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move {
                    let a = lib.assets[body_asset as usize].clone();
                    load_model_level_with(&lib, &a, lod, choice)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(m) = this.model.as_mut().filter(|m| Rc::ptr_eq(&m.area, &area)) else { return };
                if let Some(vv) = m.vehicle_variants.as_mut() {
                    vv.busy = false;
                }
                match decoded {
                    Ok((model, used, levels, _)) => {
                        m.textures = used;
                        m.info = Some(Ok((model.positions.len(), model.indices.len() / 3, model.parts.len())));
                        m.viewer.set_model(&model, levels, lod);
                        let model = Arc::new(model);
                        m.mesh = m.bvh.is_some().then(|| model.clone());
                        m.tex_override.clear();
                        m.shown = this.renderer.get_or_insert_with(chomp_render::Viewer::new).show(model);
                        m.sent = None;
                        this.poll_model(model_id, cx);
                        cx.notify();
                    }
                    Err(e) => {
                        this.say(tr_error(&e), cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Vehicle paint (`RecipeTints`), wheel style, livery (`*_sign_mesh_*`) and wear (`*_overlay`) steppers.
    fn vehicle_variant_panel(&self, t: &Theme, m: &ModelView, cx: &mut Context<Self>) -> Option<Div> {
        let vv = m.vehicle_variants.as_ref()?;
        let n_paints = vv.paints.len();
        let n_wheels = if vv.has_wheels { WHEEL_STYLES.len() } else { 0 };
        let n_liveries = if vv.liveries.is_empty() { 0 } else { vv.liveries.len() + 1 };
        let n_wears = if vv.wears.is_empty() { 0 } else { vv.wears.len() + 1 };
        if n_paints == 0 && n_wheels == 0 && n_liveries == 0 && n_wears == 0 {
            return None;
        }
        let combos = n_paints.max(1) * n_wheels.max(1) * n_liveries.max(1) * n_wears.max(1);
        let paint_idx = vv.paint_idx;
        let wheel_idx = vv.wheel_idx;
        let livery_idx = vv.livery_idx;
        let wear_idx = vv.wear_idx;
        let busy = vv.busy;
        let mut row_count = 0usize;

        let step_btn = |id: (&'static str, usize), arrow: &'static str, enabled: bool| {
            div()
                .id(id)
                .size(px(24.))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(2.))
                .text_size(px(13.))
                .text_color(if enabled { t.text_muted } else { t.text_faint })
                .when(enabled, |d| d.cursor_pointer().hover(|s| s.bg(t.bg_raised).text_color(t.text)))
                .child(arrow)
        };

        let mut rows = div()
            .flex()
            .flex_col()
            .rounded(px(2.))
            .border_1()
            .border_color(t.border);

        if n_paints > 0 {
            // Show a sliding window of up to 8 swatches around the active paint so the row stays crisp.
            let max_swatches = 8usize;
            let start = if n_paints <= max_swatches {
                0
            } else {
                paint_idx.saturating_sub(max_swatches / 2).min(n_paints - max_swatches)
            };
            let end = (start + max_swatches).min(n_paints);
            let cur_label = vv.paints[paint_idx].label.clone();

            let swatches = (start..end).map(|j| {
                let opt = &vv.paints[j];
                let selected = j == paint_idx;
                let c0 = opt.swatches.first().copied().unwrap_or([128, 130, 136]);
                let c1 = opt.swatches.get(1).copied();
                let rgb0 = gpui::rgb(((c0[0] as u32) << 16) | ((c0[1] as u32) << 8) | (c0[2] as u32));
                let inner = if let Some(s1) = c1 {
                    let rgb1 = gpui::rgb(((s1[0] as u32) << 16) | ((s1[1] as u32) << 8) | (s1[2] as u32));
                    div()
                        .size(px(16.))
                        .rounded(px(2.))
                        .overflow_hidden()
                        .flex()
                        .child(div().flex_1().h_full().bg(rgb0))
                        .child(div().flex_1().h_full().bg(rgb1))
                } else {
                    div().size(px(16.)).rounded(px(2.)).bg(rgb0)
                };
                div()
                    .id(("veh-paint", j))
                    .size(px(22.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded(px(3.))
                    .border_1()
                    .border_color(if selected { t.accent } else { t.border_strong })
                    .when(!busy, |d| d.cursor_pointer().hover(|s| s.border_color(t.text)))
                    .child(inner)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.set_vehicle_variant(j, wheel_idx, livery_idx, wear_idx, cx);
                    }))
            });

            let prev_p = (paint_idx + n_paints - 1) % n_paints;
            let next_p = (paint_idx + 1) % n_paints;
            rows = rows.child(
                div()
                    .h(px(34.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        ui::display(t, tr("Paint"), 11.)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text_muted)
                            .w(px(64.))
                            .flex_none(),
                    )
                    .child(div().flex().items_center().gap(px(4.)).flex_none().children(swatches))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(11.))
                            .text_color(t.text_muted)
                            .child(cur_label),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(2.))
                            .child(
                                step_btn(("veh-paint-step", 0), "‹", !busy && n_paints > 1)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.set_vehicle_variant(prev_p, wheel_idx, livery_idx, wear_idx, cx);
                                    })),
                            )
                            .child(
                                ui::mono(t, format!("{} / {}", paint_idx + 1, n_paints))
                                    .text_size(px(11.))
                                    .text_color(t.text_faint)
                                    .min_w(px(50.))
                                    .whitespace_nowrap()
                                    .text_center(),
                            )
                            .child(
                                step_btn(("veh-paint-step", 1), "›", !busy && n_paints > 1)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.set_vehicle_variant(next_p, wheel_idx, livery_idx, wear_idx, cx);
                                    })),
                            ),
                    ),
            );
            row_count += 1;
        }

        if n_wheels > 0 {
            let prev_w = (wheel_idx + n_wheels - 1) % n_wheels;
            let next_w = (wheel_idx + 1) % n_wheels;
            let wheel_label = tr(WHEEL_STYLES[wheel_idx].0);
            let mut row = div()
                .h(px(32.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(8.));
            if row_count > 0 {
                row = row.border_t_1().border_color(t.border);
            }
            rows = rows.child(
                row.child(
                    ui::display(t, tr("Wheels"), 11.)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_muted)
                        .w(px(64.))
                        .flex_none(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12.))
                        .text_color(t.text)
                        .child(wheel_label),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(2.))
                        .child(
                            step_btn(("veh-wheel-step", 0), "‹", !busy && n_wheels > 1)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.set_vehicle_variant(paint_idx, prev_w, livery_idx, wear_idx, cx);
                                })),
                        )
                        .child(
                            ui::mono(t, format!("{} / {}", wheel_idx + 1, n_wheels))
                                .text_size(px(11.))
                                .text_color(t.text_faint)
                                .min_w(px(50.))
                                .whitespace_nowrap()
                                .text_center(),
                        )
                        .child(
                            step_btn(("veh-wheel-step", 1), "›", !busy && n_wheels > 1)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.set_vehicle_variant(paint_idx, next_w, livery_idx, wear_idx, cx);
                                })),
                        ),
                ),
            );
            row_count += 1;
        }

        if n_liveries > 0 {
            let prev_l = (livery_idx + n_liveries - 1) % n_liveries;
            let next_l = (livery_idx + 1) % n_liveries;
            let livery_label: SharedString = match livery_idx.checked_sub(1).and_then(|i| vv.liveries.get(i)) {
                Some(g) => g.label.clone().into(),
                None => tr("None").into(),
            };
            let mut row = div()
                .h(px(32.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(8.));
            if row_count > 0 {
                row = row.border_t_1().border_color(t.border);
            }
            rows = rows.child(
                row.child(
                    ui::display(t, tr("Livery"), 11.)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_muted)
                        .w(px(64.))
                        .flex_none(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12.))
                        .text_color(t.text)
                        .child(livery_label),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(2.))
                        .child(
                            step_btn(("veh-livery-step", 0), "‹", !busy && n_liveries > 1)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.set_vehicle_variant(paint_idx, wheel_idx, prev_l, wear_idx, cx);
                                })),
                        )
                        .child(
                            ui::mono(t, format!("{} / {}", livery_idx + 1, n_liveries))
                                .text_size(px(11.))
                                .text_color(t.text_faint)
                                .min_w(px(50.))
                                .whitespace_nowrap()
                                .text_center(),
                        )
                        .child(
                            step_btn(("veh-livery-step", 1), "›", !busy && n_liveries > 1)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.set_vehicle_variant(paint_idx, wheel_idx, next_l, wear_idx, cx);
                                })),
                        ),
                ),
            );
            row_count += 1;
        }

        if n_wears > 0 {
            let prev_r = (wear_idx + n_wears - 1) % n_wears;
            let next_r = (wear_idx + 1) % n_wears;
            let wear_label: SharedString = match wear_idx.checked_sub(1).and_then(|i| vv.wears.get(i)) {
                Some(g) => g.label.clone().into(),
                None => tr("None").into(),
            };
            let mut row = div()
                .h(px(32.))
                .px(px(8.))
                .flex()
                .items_center()
                .gap(px(8.));
            if row_count > 0 {
                row = row.border_t_1().border_color(t.border);
            }
            rows = rows.child(
                row.child(
                    ui::display(t, tr("Wear"), 11.)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text_muted)
                        .w(px(64.))
                        .flex_none(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12.))
                        .text_color(t.text)
                        .child(wear_label),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(2.))
                        .child(
                            step_btn(("veh-wear-step", 0), "‹", !busy && n_wears > 1)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.set_vehicle_variant(paint_idx, wheel_idx, livery_idx, prev_r, cx);
                                })),
                        )
                        .child(
                            ui::mono(t, format!("{} / {}", wear_idx + 1, n_wears))
                                .text_size(px(11.))
                                .text_color(t.text_faint)
                                .min_w(px(50.))
                                .whitespace_nowrap()
                                .text_center(),
                        )
                        .child(
                            step_btn(("veh-wear-step", 1), "›", !busy && n_wears > 1)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.set_vehicle_variant(paint_idx, wheel_idx, livery_idx, next_r, cx);
                                })),
                        ),
                ),
            );
        }

        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(ui::field_label(t, tr("Variations")))
                        .child(
                            ui::mono(t, trf("{} combinations", &[&group(combos)]))
                                .text_size(px(11.))
                                .text_color(t.text_faint),
                        ),
                )
                .child(rows)
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(t.text_faint)
                        .child(tr("Paint comes from the game's RecipeTints; GLB export uses the active variation.")),
                ),
        )
    }

    /// Switches the active character population outfit in place, keeping the camera.
    fn set_character_outfit(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(m) = self.model.as_mut() else { return };
        let Some(cv) = m.character_variants.as_mut() else { return };
        if cv.busy || cv.options.is_empty() {
            return;
        }
        let idx = idx % cv.options.len();
        if cv.idx == idx {
            return;
        }
        cv.idx = idx;
        self.reload_character_variant(cx);
    }

    /// Switches the active character hairstyle in place, keeping the camera and outfit.
    fn set_character_hair(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(m) = self.model.as_mut() else { return };
        let Some(cv) = m.character_variants.as_mut() else { return };
        if cv.busy || cv.hair_options.is_empty() {
            return;
        }
        let idx = idx % cv.hair_options.len();
        if cv.hair_idx == idx {
            return;
        }
        cv.hair_idx = idx;
        self.reload_character_variant(cx);
    }

    /// Switches the active character beard in place, keeping the camera, outfit and hair.
    fn set_character_beard(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(m) = self.model.as_mut() else { return };
        let Some(cv) = m.character_variants.as_mut() else { return };
        if cv.busy || cv.beard_options.is_empty() {
            return;
        }
        let idx = idx % cv.beard_options.len();
        if cv.beard_idx == idx {
            return;
        }
        cv.beard_idx = idx;
        self.reload_character_variant(cx);
    }

    /// Reloads the active character with its selected outfit, hair & beard override, keeping the camera.
    fn reload_character_variant(&mut self, cx: &mut Context<Self>) {
        let Some(lib) = self.lib.clone() else { return };
        let Some(m) = self.model.as_mut() else { return };
        let Some(cv) = m.character_variants.as_mut() else { return };
        cv.busy = true;
        let selected_outfit = cv.selected_outfit();
        let selected_hair = cv.selected_hair();
        let selected_beard = cv.selected_beard();
        let (source, area, model_id) = (m.source, m.area.clone(), m.id);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move {
                    let asm = lib.assembly(source).ok_or_else(|| "Character not found".to_string())?;
                    load_assembly_outfit(&lib, asm, selected_outfit, &selected_hair, &selected_beard)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(m) = this.model.as_mut().filter(|m| Rc::ptr_eq(&m.area, &area)) else { return };
                if let Some(cv) = m.character_variants.as_mut() {
                    cv.busy = false;
                }
                match decoded {
                    Ok((model, used)) => {
                        m.textures = used;
                        m.info = Some(Ok((model.positions.len(), model.indices.len() / 3, model.parts.len())));
                        m.viewer.set_model(&model, Vec::new(), 0);
                        let model = Arc::new(model);
                        m.mesh = m.bvh.is_some().then(|| model.clone());
                        m.tex_override.clear();
                        m.shown = this.renderer.get_or_insert_with(chomp_render::Viewer::new).show(model);
                        m.sent = None;
                        this.poll_model(model_id, cx);
                        cx.notify();
                    }
                    Err(e) => {
                        this.say(tr_error(&e), cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Character profile / outfit & hair variation steppers, matching the v5 mockup.
    fn character_variant_panel(&self, t: &Theme, m: &ModelView, cx: &mut Context<Self>) -> Option<Div> {
        let cv = m.character_variants.as_ref()?;
        let n_outfits = cv.options.len();
        let n_hairs = cv.hair_options.len();
        let n_beards = cv.beard_options.len();
        if n_outfits <= 1 && n_hairs <= 1 && n_beards <= 1 {
            return None;
        }
        let busy = cv.busy;

        let step_btn = |id: (&'static str, usize), arrow: &'static str, enabled: bool| {
            div()
                .id(id)
                .size(px(24.))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(2.))
                .text_size(px(13.))
                .text_color(if enabled { t.text_muted } else { t.text_faint })
                .when(enabled, |d| d.cursor_pointer().hover(|s| s.bg(t.bg_raised).text_color(t.text)))
                .child(arrow)
        };

        let mut summary_parts = Vec::new();
        if n_outfits > 1 {
            summary_parts.push(trf("{} outfits", &[&group(n_outfits)]));
        }
        if n_hairs > 1 {
            // Exclude "Default hair" & "No hair" from the hairstyle count when > 2, or show total selectable options.
            let hair_styles = n_hairs.saturating_sub(2).max(1);
            summary_parts.push(trf("{} hairstyles", &[&group(hair_styles)]));
        }
        if n_beards > 1 {
            let beard_styles = n_beards.saturating_sub(2).max(1);
            summary_parts.push(trf("{} beards", &[&group(beard_styles)]));
        }
        let summary = summary_parts.join(" · ");

        let mut panel = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(ui::field_label(t, tr("Variations")))
                    .child(
                        ui::mono(t, summary)
                            .text_size(px(11.))
                            .text_color(t.text_faint),
                    ),
            );

        if n_outfits > 1 {
            let idx = cv.idx;
            let prev = (idx + n_outfits - 1) % n_outfits;
            let next = (idx + 1) % n_outfits;
            let cur_label = cv.options[idx].label.clone();
            panel = panel.child(
                div()
                    .h(px(32.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(2.))
                    .border_1()
                    .border_color(t.border)
                    .child(
                        ui::display(t, tr("Profile"), 11.)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text_muted)
                            .w(px(64.))
                            .flex_none(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12.))
                            .text_color(t.text)
                            .child(cur_label),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(2.))
                            .child(
                                step_btn(("char-outfit-step", 0), "‹", !busy)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.set_character_outfit(prev, cx);
                                    })),
                            )
                            .child(
                                ui::mono(t, format!("{} / {}", idx + 1, n_outfits))
                                    .text_size(px(11.))
                                    .text_color(t.text_faint)
                                    .min_w(px(50.))
                                    .whitespace_nowrap()
                                    .text_center(),
                            )
                            .child(
                                step_btn(("char-outfit-step", 1), "›", !busy)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.set_character_outfit(next, cx);
                                    })),
                            ),
                    ),
            );
        }

        if n_hairs > 1 {
            let idx = cv.hair_idx;
            let prev = (idx + n_hairs - 1) % n_hairs;
            let next = (idx + 1) % n_hairs;
            let cur_label = cv.hair_options[idx].label.clone();
            panel = panel.child(
                div()
                    .h(px(32.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(2.))
                    .border_1()
                    .border_color(t.border)
                    .child(
                        ui::display(t, tr("Hair"), 11.)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text_muted)
                            .w(px(64.))
                            .flex_none(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12.))
                            .text_color(t.text)
                            .child(cur_label),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(2.))
                            .child(
                                step_btn(("char-hair-step", 0), "‹", !busy)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.set_character_hair(prev, cx);
                                    })),
                            )
                            .child(
                                ui::mono(t, format!("{} / {}", idx + 1, n_hairs))
                                    .text_size(px(11.))
                                    .text_color(t.text_faint)
                                    .min_w(px(50.))
                                    .whitespace_nowrap()
                                    .text_center(),
                            )
                            .child(
                                step_btn(("char-hair-step", 1), "›", !busy)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.set_character_hair(next, cx);
                                    })),
                            ),
                    ),
            );
        }

        if n_beards > 1 {
            let idx = cv.beard_idx;
            let prev = (idx + n_beards - 1) % n_beards;
            let next = (idx + 1) % n_beards;
            let cur_label = cv.beard_options[idx].label.clone();
            panel = panel.child(
                div()
                    .h(px(32.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .rounded(px(2.))
                    .border_1()
                    .border_color(t.border)
                    .child(
                        ui::display(t, tr("Beard"), 11.)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text_muted)
                            .w(px(64.))
                            .flex_none(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12.))
                            .text_color(t.text)
                            .child(cur_label),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(2.))
                            .child(
                                step_btn(("char-beard-step", 0), "‹", !busy)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.set_character_beard(prev, cx);
                                    })),
                            )
                            .child(
                                ui::mono(t, format!("{} / {}", idx + 1, n_beards))
                                    .text_size(px(11.))
                                    .text_color(t.text_faint)
                                    .min_w(px(50.))
                                    .whitespace_nowrap()
                                    .text_center(),
                            )
                            .child(
                                step_btn(("char-beard-step", 1), "›", !busy)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.set_character_beard(next, cx);
                                    })),
                            ),
                    ),
            );
        }

        Some(panel)
    }

    /// Saves the shown picture as a PNG, at the viewport's size.
    fn capture_model(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.model.as_ref() else { return };
        let Some(picture) = m.image.clone() else { return };
        let Some(a) = self.current().cloned() else { return };
        let stem = a.name.rsplit('/').next().unwrap_or(&a.name).split('.').next().unwrap_or("model").to_string();
        let mode = match m.view.shading {
            Shading::Wireframe => "_wireframe",
            Shading::Normals => "_normals",
            Shading::VertexColor => "_vertex-color",
            Shading::Uv => "_uv",
            _ => "",
        };
        self.save_as(&a, format!("{stem}{mode}.png"), cx, move |this, dest, cx| {
            Self::write_png(picture, dest, cx);
            if let Some(m) = this.model.as_mut() {
                m.viewer.captured = Some(Instant::now());
            }
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SAVED_FOR + Duration::from_millis(100)).await;
                this.update(cx, |_, cx| cx.notify()).ok();
            })
            .detach();
            cx.notify();
        });
    }

    /// The model's stage and the controls under it.
    pub(super) fn model_view(&self, t: &Theme, m: &ModelView, cx: &mut Context<Self>) -> AnyElement {
        self.model_view_in(t, m, false, cx)
    }

    /// `compact`: the picture and the detail levels only, for a narrow dock
    /// that is only reading.
    pub(super) fn model_view_in(&self, t: &Theme, m: &ModelView, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let frame = || div().flex_1().min_h(px(160.)).rounded(px(2.)).bg(t.bg_raised).overflow_hidden();
        let note = |text: SharedString, color| frame().p(px(12.)).child(div().text_color(color).text_size(px(12.)).child(text)).into_any_element();
        let (verts, tris, parts) = match &m.info {
            None => return note(tr("Reading model…").into(), t.text_faint),
            Some(Err(e)) => return note(e.clone(), t.danger),
            Some(Ok(n)) => *n,
        };
        if let Some(e) = m.error.clone() {
            return note(trf("3D preview unavailable: {}", &[&e]).into(), t.danger);
        }
        let shading = m.view.shading;
        let img = m.image.clone();
        let area = m.area.clone();
        let bg = gpui::Rgba::from(t.bg_app);
        let bg = [bg.r, bg.g, bg.b];
        let picture = canvas(
            move |b, window, _| area.set((b, window.scale_factor(), bg)),
            move |bounds, _, window, _| {
                let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                let Some(img) = img else { return };
                let sz = img.size(0);
                let (iw, ih) = (i32::from(sz.width) as f32, i32::from(sz.height) as f32);
                if iw <= 0. || ih <= 0. {
                    return;
                }
                // While resizing the picture lags a frame: fit it, centered.
                let k = (bw / iw).min(bh / ih);
                let (w, h) = (iw * k, ih * k);
                let origin = point(bounds.origin.x + px((bw - w) / 2.), bounds.origin.y + px((bh - h) / 2.));
                let _ = window.paint_image(Bounds::new(origin, size(px(w), px(h))), Corners::default(), img, 0, false);
            },
        )
        .size_full();
        let grab = |this: &mut Self, e: &gpui::MouseDownEvent, _: &mut Window, _: &mut Context<Self>| {
            if let Some(m) = this.model.as_mut() {
                m.drag = Some(e.position);
            }
        };
        let release = |this: &mut Self, _: &gpui::MouseUpEvent, _: &mut Window, _: &mut Context<Self>| {
            if let Some(m) = this.model.as_mut() {
                m.drag = None;
            }
        };

        // Top left: the render modes, and what the mode shows.
        let on_mode = mode_of(shading);
        // A narrow dock keeps the modes that fit: shaded, wireframe and UV.
        let modes = ui::seg(t).children(MODES.iter().enumerate().filter(|&(i, _)| !compact || matches!(i, 0 | 1 | 4)).map(|(i, &(label, s))| {
            let enabled = match s {
                Shading::VertexColor => m.viewer.has_colors,
                Shading::Uv => m.viewer.has_uvs,
                _ => true,
            };
            let item = ui::seg_item(t, ("model-mode", i), tr(label), i == on_mode, enabled);
            if enabled {
                item.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    // The lit modes keep the surface chosen under them.
                    let keep = this.model.as_ref().map(|m| m.view.shading).filter(|&c| s == Shading::Textured && is_shaded(c));
                    this.set_shading(keep.unwrap_or(s), cx);
                }))
                .into_any_element()
            } else {
                item.on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if let Some(m) = this.model.as_mut() {
                        m.viewer.hint = hovered.then_some(i);
                        cx.notify();
                    }
                }))
                .into_any_element()
            }
        }));
        let caption: Option<AnyElement> = match (m.viewer.hint, shading) {
            (Some(3), _) => Some(ui::any(ui::stage_plate(t).text_size(px(11.)).text_color(t.text_muted).child(tr("This model has no vertex colors")))),
            (Some(4), _) => Some(ui::any(ui::stage_plate(t).text_size(px(11.)).text_color(t.text_muted).child(tr("This model has no texture coordinates")))),
            (_, Shading::Normals) => Some(ui::any(ui::stage_plate(t).text_size(px(11.)).text_color(t.text_muted).child(tr("Mesh normal as RGB (X, Y, Z)")))),
            (_, Shading::VertexColor) => Some(ui::any(ui::stage_plate(t).text_size(px(11.)).text_color(t.text_muted).child(tr("Raw vertex color, no textures: often holds AO and masks")))),
            (_, Shading::Uv) => Some(ui::any(ui::stage_plate(t).text_size(px(11.)).text_color(t.text_muted).child(tr("Texture coordinates: red is U, green is V")))),
            (_, s) if is_shaded(s) => {
                let (next, label) = next_surface(s);
                Some(ui::any(
                    action(t, "model-materials", label)
                        .bg(t.bg_app.opacity(0.88))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_shading(next, cx))),
                ))
            }
            _ => None,
        };
        let top_left = div().flex().flex_col().items_start().gap(px(6.)).occlude().child(modes).children(caption);

        // Top right: reset the view, capture it.
        let saved = m.viewer.captured.is_some_and(|at| at.elapsed() < SAVED_FOR);
        let overlay_button = |id: &'static str, label: &str, color| {
            let (bg, fg) = (t.bg_app, t.text);
            div()
                .id(id)
                .flex()
                .items_center()
                .h(px(24.))
                .px(px(8.))
                .rounded(px(2.))
                .bg(t.bg_app.opacity(0.88))
                .text_color(color)
                .cursor_pointer()
                .hover(move |s| s.bg(bg).text_color(fg))
                .child(ui::display(t, label, 11.))
        };
        let top_right = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .ml_auto()
            .occlude()
            .child(overlay_button("model-reset", tr("Reset view"), t.text_muted).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                if let Some(m) = this.model.as_mut() {
                    m.view = chomp_render::View { shading: m.view.shading, ..Default::default() };
                    if let Some(yaw) = m.billboard_yaw {
                        m.view.yaw = yaw;
                        m.view.pitch = 0.;
                    }
                    let id = m.id;
                    this.poll_model(id, cx);
                }
            })))
            .child(
                overlay_button("model-capture", if saved { tr("PNG saved") } else { tr("Capture PNG") }, if saved { t.green } else { t.text_muted })
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.capture_model(cx))),
            );

        // Bottom: how to move, and what the model is made of.
        let hint = ui::stage_plate(t).min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(11.)).text_color(t.text_faint).child(tr("Drag to turn · right-drag to move · wheel to zoom"));
        let stats = ui::stage_plate(t)
            .flex_none()
            .child(
                ui::mono(
                    t,
                    if parts == 1 {
                        trf("{} vert · {} tri · 1 part · {} ms", &[&group(verts), &group(tris), &dec(m.ms as f64, 1)])
                    } else {
                        trf("{} vert · {} tri · {} parts · {} ms", &[&group(verts), &group(tris), &group(parts), &dec(m.ms as f64, 1)])
                    },
                )
                .text_size(px(11.))
                .text_color(t.text_muted),
            );

        let stage = div()
            .id("model")
            .relative()
            .flex_1()
            .min_h(px(200.))
            .rounded(px(4.))
            .border_1()
            .border_color(t.border)
            .bg(t.bg_app)
            .overflow_hidden()
            .child(picture)
            .child(div().absolute().top(px(8.)).left(px(8.)).right(px(8.)).flex().flex_wrap().items_start().gap(px(6.)).child(top_left).children((!compact).then_some(top_right)))
            .child(div().absolute().bottom(px(8.)).left(px(8.)).right(px(8.)).flex().items_center().justify_between().gap(px(8.)).children((!compact).then_some(hint)).child(stats.ml_auto()))
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(grab))
            .on_mouse_down(gpui::MouseButton::Right, cx.listener(grab))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(release))
            .on_mouse_up(gpui::MouseButton::Right, cx.listener(release))
            .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                let Some(m) = this.model.as_mut() else { return };
                let (Some(last), Some(button)) = (m.drag, e.pressed_button) else {
                    m.drag = None;
                    return;
                };
                m.drag = Some(e.position);
                let (dx, dy) = (f32::from(e.position.x - last.x), f32::from(e.position.y - last.y));
                match button {
                    gpui::MouseButton::Left => {
                        m.view.yaw -= dx * 0.01;
                        m.view.pitch = (m.view.pitch + dy * 0.01).clamp(-1.55, 1.55);
                    }
                    gpui::MouseButton::Right => {
                        // Radii per pixel at the point looked at (40° field of view).
                        let k = 2.13 * m.view.zoom / f32::from(m.area.get().0.size.height).max(1.);
                        m.view.pan[0] -= dx * k;
                        m.view.pan[1] += dy * k;
                    }
                    _ => return,
                }
                let id = m.id;
                this.poll_model(id, cx);
            }))
            .on_scroll_wheel(cx.listener(|this, e: &gpui::ScrollWheelEvent, _, cx| {
                let Some(m) = this.model.as_mut() else { return };
                let dy = f32::from(e.delta.pixel_delta(px(20.)).y);
                m.view.zoom = (m.view.zoom * (-dy * 0.002).exp()).clamp(0.02, 20.);
                let id = m.id;
                this.poll_model(id, cx);
            }));

        // Under the stage: detail levels and collision.
        let bvh = self.bvh_parts(t, m, tris, cx);
        let mut options = div().flex().flex_wrap().items_center().gap(px(8.));
        if m.viewer.levels.len() > 1 {
            options = options.child(ui::field_label(t, tr("LOD"))).child(ui::seg(t).children(m.viewer.levels.iter().map(|&level| {
                ui::seg_item(t, ("model-lod", level), trf("LOD {}", &[&level]), level == m.viewer.lod, !m.viewer.busy)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_model_lod(level, cx)))
            })));
        }
        let (reference, inline, bvh_note) = match bvh {
            Some(p) => (p.reference, p.inline, p.note),
            None => (None, Vec::new(), None),
        };
        // The first separator only divides two groups.
        let inline = if m.viewer.levels.len() > 1 { inline } else { inline.into_iter().skip(1).collect() };
        options = options.children(inline);
        let has_options = m.viewer.levels.len() > 1 || m.bvh.is_some();

        if compact {
            return div().flex_1().flex().flex_col().gap(px(8.)).min_h(px(200.)).child(stage).children(has_options.then_some(options)).into_any_element();
        }
        div()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(10.))
            .min_h(px(200.))
            .child(stage)
            .children(reference)
            .children(has_options.then_some(options))
            .children(bvh_note)
            .children(self.vehicle_variant_panel(t, m, cx))
            .children(self.character_variant_panel(t, m, cx))
            .children(m.playback.as_ref().map(|player| self.transport(t, m, player, cx)))
            .children(self.model_textures(t, m, cx))
            .into_any_element()
    }

    /// The model's textures as a strip of cards, with what can be done to the
    /// picked one: save it, replace it, put the originals back.
    pub(super) fn model_textures(&self, t: &Theme, m: &ModelView, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if m.textures.is_empty() {
            return Vec::new();
        }
        let dictionary = self
            .lib
            .as_ref()
            .zip(self.refs.as_ref())
            .and_then(|(lib, refs)| refs.uses(m.id).iter().copied().find(|&k| lib.assets.get(k as usize).is_some_and(|a| a.kind == AssetKind::Texture)));
        let mut title = div()
            .flex()
            .items_center()
            .justify_between()
            .child(ui::field_label(t, trf("Textures · {}", &[&m.textures.len()])));
        if let Some(entry) = dictionary {
            title = title.child(action(t, "model-open-dictionary", tr("Open dictionary ›")).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.detail_tab = 0;
                this.reveal(entry, cx);
            })));
        }

        let cards = m.textures.iter().enumerate().map(|(k, tx)| {
            let on = k == m.tex_sel;
            let preview = m.tex_previews.iter().find(|(hash, _)| *hash == tx.hash).and_then(|(_, image)| image.clone());
            let replaced = self.modpack.get(tx.hash).is_some();
            div()
                .id(("model-tex", k))
                .flex()
                .flex_col()
                .flex_none()
                .w(px(104.))
                .gap(px(3.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.inspect_model_texture(k, cx)))
                .child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(64.))
                        .rounded(px(2.))
                        .border_1()
                        .border_color(if on { t.text } else { t.border })
                        .bg(t.bg_app)
                        .overflow_hidden()
                        .children(preview.map(|picture| img(picture).size_full().object_fit(gpui::ObjectFit::Contain)))
                        .children(replaced.then(|| div().absolute().top(px(4.)).right(px(4.)).size(px(8.)).rounded(px(4.)).bg(t.accent))),
                )
                .child(ui::mono(t, format!("{:016x}", tx.hash)).text_size(px(11.)).text_color(if on { t.text } else { t.text_muted }).overflow_hidden().whitespace_nowrap().text_ellipsis())
                .child(
                    ui::mono(t, format!("{}×{} · {}", tx.width, tx.height, tx.format))
                        .text_size(px(11.))
                        .text_color(if tx.readable { t.text_faint } else { t.danger.opacity(0.8) })
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis(),
                )
        });
        let strip = div()
            .id("model-tex-strip")
            .flex()
            .gap(px(8.))
            .overflow_x_scroll()
            .track_scroll(&m.viewer.strip)
            .children(cards)
            // The wheel turns sideways here: the strip has nothing to scroll up or down.
            .on_scroll_wheel(cx.listener(|this, e: &gpui::ScrollWheelEvent, _, cx| {
                let Some(m) = this.model.as_mut() else { return };
                let d = e.delta.pixel_delta(px(20.));
                let by = if f32::from(d.x).abs() > f32::from(d.y).abs() { d.x } else { d.y };
                let hidden = m.viewer.strip.max_offset().width;
                if hidden <= px(0.) {
                    return;
                }
                let offset = m.viewer.strip.offset();
                m.viewer.strip.set_offset(point((offset.x + by).clamp(-hidden, px(0.)), offset.y));
                cx.stop_propagation();
                this.request_strip_previews(cx);
                cx.notify();
            }))
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, e: &gpui::MouseDownEvent, _, _| {
                if let Some(m) = this.model.as_mut() {
                    m.viewer.strip_drag = Some(e.position);
                }
            }))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(|this, _: &gpui::MouseUpEvent, _, _| {
                if let Some(m) = this.model.as_mut() {
                    m.viewer.strip_drag = None;
                }
            }))
            .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                let Some(m) = this.model.as_mut() else { return };
                let (Some(last), Some(gpui::MouseButton::Left)) = (m.viewer.strip_drag, e.pressed_button) else {
                    m.viewer.strip_drag = None;
                    return;
                };
                m.viewer.strip_drag = Some(e.position);
                let offset = m.viewer.strip.offset();
                m.viewer.strip.set_offset(point(offset.x + (e.position.x - last.x), offset.y));
                cx.notify();
            }));

        // A bar under the strip, when it is wider than the panel: a click or
        // a drag on it puts the view there.
        let (visible, hidden) = (f32::from(m.viewer.strip.bounds().size.width), f32::from(m.viewer.strip.max_offset().width));
        let bar = (hidden > 1. && visible > 0.).then(|| {
            let total = visible + hidden;
            let (start, length) = ((-f32::from(m.viewer.strip.offset().x)).clamp(0., hidden) / total, visible / total);
            let dragging = m.viewer.strip_bar_drag;
            // Centres the view on the point of the bar under `x`.
            fn seek(this: &mut Chomp, x: Pixels, cx: &mut Context<Chomp>) {
                let Some(m) = this.model.as_mut() else { return };
                let b = m.viewer.strip.bounds();
                let (visible, hidden) = (f32::from(b.size.width), f32::from(m.viewer.strip.max_offset().width));
                if visible <= 0. {
                    return;
                }
                let at = f32::from(x - b.origin.x) / visible * (visible + hidden) - visible / 2.;
                let y = m.viewer.strip.offset().y;
                m.viewer.strip.set_offset(point(px(-at.clamp(0., hidden)), y));
                this.request_strip_previews(cx);
                cx.notify();
            }
            div()
                .id("model-tex-bar")
                .flex()
                .items_center()
                .h(px(12.))
                .cursor_pointer()
                .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                    if let Some(m) = this.model.as_mut() {
                        m.viewer.strip_bar_drag = true;
                    }
                    seek(this, e.position.x, cx);
                }))
                .on_mouse_up(gpui::MouseButton::Left, cx.listener(|this, _: &gpui::MouseUpEvent, _, _| {
                    if let Some(m) = this.model.as_mut() {
                        m.viewer.strip_bar_drag = false;
                    }
                }))
                .on_mouse_up_out(gpui::MouseButton::Left, cx.listener(|this, _: &gpui::MouseUpEvent, _, _| {
                    if let Some(m) = this.model.as_mut() {
                        m.viewer.strip_bar_drag = false;
                    }
                }))
                .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                    let Some(m) = this.model.as_ref() else { return };
                    if m.viewer.strip_bar_drag && e.pressed_button == Some(gpui::MouseButton::Left) {
                        seek(this, e.position.x, cx);
                    }
                }))
                .child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(4.))
                        .rounded(px(2.))
                        .bg(t.bg_overlay)
                        .child(div().absolute().top_0().h_full().rounded(px(2.)).bg(if dragging { t.text } else { t.text_faint }).left(relative(start)).w(relative(length))),
                )
        });

        // What can be done to the picked texture.
        let picked = m.textures.get(m.tex_sel).cloned();
        let actions = picked.map(|tx| {
            let hash = tx.hash;
            let replaced = self.modpack.get(hash).is_some();
            let (a, b) = (tx.clone(), tx.clone());
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .child(ui::mono(t, format!("{hash:016x}")).text_size(px(11.)).text_color(t.text_faint).flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis())
                .children(replaced.then(|| ui::tag(t, tr("Replaced"), t.accent)))
                .child(action(t, "model-tex-png", tr("PNG…")).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.export_model_texture(a.clone(), cx))))
                .child(if replaced {
                    action(t, "model-tex-revert", tr("Revert")).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.revert_texture(hash, cx)))
                } else {
                    action(t, "model-tex-replace", tr("Replace…")).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.replace_texture(b.clone(), cx)))
                })
                .child(action(t, "model-texture-original", tr("Original textures")).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.restore_model_textures(cx))))
        });
        vec![ui::any(div().flex().flex_col().flex_none().gap(px(6.)).child(title).child(strip).children(bar).children(actions))]
    }

    /// Asks for the pictures of the cards in view, a few at a time.
    pub(super) fn request_strip_previews(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.model.as_ref() else { return };
        let first = ((-f32::from(m.viewer.strip.offset().x)) / 112.).max(0.) as usize;
        self.visible_model_texture_previews(first..first + 14, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(tints: Vec<[u8; 4]>, uvs: Vec<[f32; 2]>) -> chomp_render::Model {
        chomp_render::Model {
            tints,
            positions: vec![[0.; 3]; 3],
            normals: vec![[0., 0., 1.]; 3],
            uvs,
            indices: vec![0, 1, 2],
            parts: vec![(0, 3, 0)],
            textures: Vec::new(),
            normal_maps: Vec::new(),
            pbr_maps: Vec::new(),
            details: Vec::new(),
        }
    }

    #[test]
    fn modes_follow_what_the_geometry_has() {
        // White vertex colours say nothing: the mode stays off.
        let mut s = State::default();
        s.set_model(&model(vec![[255; 4]; 3], vec![[0.; 2]; 3]), vec![0, 1], 0);
        assert!(!s.has_colors && s.has_uvs);
        assert_eq!((s.levels.clone(), s.lod), (vec![0, 1], 0));
        s.set_model(&model(vec![[255, 255, 255, 255], [0, 101, 71, 255], [255; 4]], Vec::new()), Vec::new(), 1);
        assert!(s.has_colors && !s.has_uvs);
        // A level switch (no levels given) keeps the ones known.
        assert_eq!((s.levels.clone(), s.lod), (vec![0, 1], 1));
    }

    #[test]
    fn render_modes_are_one_of_five_and_shaded_covers_three_surfaces() {
        assert_eq!(MODES.len(), 5);
        for (i, &(_, s)) in MODES.iter().enumerate() {
            assert_eq!(mode_of(s), i);
        }
        for s in [Shading::Textured, Shading::Materials, Shading::Clay] {
            assert!(is_shaded(s));
            assert_eq!(mode_of(s), 0);
        }
        assert!(![Shading::Wireframe, Shading::Normals, Shading::VertexColor, Shading::Uv].iter().any(|&s| is_shaded(s)));
        // The surface button cycles through all three and back.
        let mut s = Shading::Textured;
        for _ in 0..3 {
            s = next_surface(s).0;
        }
        assert_eq!(s, Shading::Textured);
    }
}
