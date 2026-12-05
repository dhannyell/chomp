//! The BVH over a model: the link between the two entries and the boxes
//! drawn over the 3D view.

use super::*;
use chomp_vfs::bvh::Fit;

/// The level shown first: deep enough to follow the shape, still readable.
const FIRST_LEVEL: usize = 6;

pub(super) struct Overlay {
    /// The BVH's entry.
    entry: u32,
    pub(super) on: bool,
    level: usize,
    fit: Option<Result<Arc<Fit>, SharedString>>,
    loading: bool,
}

impl Overlay {
    fn new(entry: u32) -> Self {
        Self { entry, on: false, level: FIRST_LEVEL, fit: None, loading: false }
    }

    /// Forgets the fit, for geometry that changed.
    pub(super) fn reset(&mut self) {
        self.fit = None;
        self.loading = false;
    }
}

pub(super) fn is_bvh(a: &Asset) -> bool {
    a.format.contains("BVH v6")
}

/// What showing entry `id` in 3D takes: the model's entry and the overlay.
/// A BVH shows its model for reference. The boxes start off.
pub(super) fn open(lib: &Library, id: u32) -> (u32, Option<Overlay>) {
    match lib.bvh.get(&id) {
        Some(&other) if is_bvh(&lib.assets[id as usize]) => (other, Some(Overlay::new(id))),
        Some(&other) => (id, Some(Overlay::new(other))),
        None => (id, None),
    }
}

fn read_fit(lib: &Library, a: &Asset, model: &chomp_render::Model) -> Result<Fit, String> {
    let raw = chomp_vfs::read_stored(&lib.file_path(a), a.offset, a.stored).map_err(|e| e.to_string())?;
    let b = chomp_vfs::decode(&raw, a.size).map_err(|e| e.0)?;
    let parts: Vec<(u32, u32)> = model.parts.iter().map(|&(start, count, _)| (start, count)).collect();
    chomp_vfs::bvh::parse(&b, a.size as usize)?.fit(&model.positions, &model.indices, &parts)
}

impl Chomp {
    /// Reads the BVH off the UI thread and matches it to the shown model.
    pub(super) fn load_bvh(&mut self, cx: &mut Context<Self>) {
        let Some(lib) = self.lib.clone() else { return };
        let Some(m) = self.model.as_mut() else { return };
        let (Some(mesh), Some(o)) = (m.mesh.clone(), m.bvh.as_mut()) else { return };
        if o.loading || o.fit.is_some() {
            return;
        }
        o.loading = true;
        let a = lib.assets[o.entry as usize].clone();
        let area = m.area.clone();
        cx.spawn(async move |this, cx| {
            let fit = cx.background_executor().spawn(async move { read_fit(&lib, &a, &mesh) }).await;
            this.update(cx, |this, cx| {
                let Some(m) = this.model.as_mut().filter(|m| Rc::ptr_eq(&m.area, &area)) else { return };
                let Some(o) = m.bvh.as_mut() else { return };
                o.loading = false;
                if let Ok(f) = &fit {
                    o.level = FIRST_LEVEL.min(f.depth);
                }
                o.fit = Some(fit.map(Arc::new).map_err(|e| tr_error(&e).into()));
                this.send_bvh_lines();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Gives the renderer the boxes of the shown level, or none.
    fn send_bvh_lines(&self) {
        let (Some(m), Some(r)) = (self.model.as_ref(), self.renderer.as_ref()) else { return };
        let Some(o) = m.bvh.as_ref() else { return };
        let mut points = Vec::new();
        if o.on && let Some(Ok(fit)) = &o.fit {
            for b in fit.cut(o.level) {
                b.edges(&mut points);
            }
        }
        r.lines(m.shown, Arc::new(points));
    }

    fn change_bvh(&mut self, change: impl FnOnce(&mut Overlay), cx: &mut Context<Self>) {
        let Some(o) = self.model.as_mut().and_then(|m| m.bvh.as_mut()) else { return };
        change(o);
        if o.on && o.fit.is_none() {
            self.load_bvh(cx);
        } else {
            self.send_bvh_lines();
        }
        cx.notify();
    }

    /// The overlay's controls for the model viewer: its toggle and level
    /// beside the other options, the reference row and a note below.
    pub(super) fn bvh_parts(&self, t: &Theme, m: &ModelView, triangles: usize, cx: &mut Context<Self>) -> Option<Parts> {
        let o = m.bvh.as_ref()?;
        let lib = self.lib.as_ref()?;
        let text = |s: SharedString, color| div().text_size(px(11.)).text_color(color).child(s);
        let step = |id: &'static str, label: &'static str, down: bool, cx: &mut Context<Self>| {
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded(px(2.))
                .cursor_pointer()
                .text_color(t.text_muted)
                .hover({
                    let (bg, fg) = (t.bg_raised, t.text);
                    move |s| s.bg(bg).text_color(fg)
                })
                .child(label)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.change_bvh(
                        |o| {
                            if let Some(Ok(f)) = &o.fit {
                                o.level = if down { o.level.saturating_sub(1) } else { (o.level + 1).min(f.depth) };
                            }
                        },
                        cx,
                    )
                }))
        };
        // Yellow while the boxes are drawn.
        let toggle = div()
            .id("bvh-toggle")
            .flex()
            .items_center()
            .h(px(24.))
            .px(px(8.))
            .rounded(px(2.))
            .border_1()
            .cursor_pointer()
            .border_color(if o.on { t.gold } else { t.border_strong })
            .bg(if o.on { t.gold } else { gpui::transparent_black() })
            .text_color(if o.on { t.text_on_light } else { t.text_muted })
            .child(ui::display(t, tr("BVH collision"), 12.))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.change_bvh(|o| o.on = !o.on, cx)));
        let mut inline = vec![ui::any(div().w(px(1.)).h(px(16.)).bg(t.border)), ui::any(toggle)];
        let mut note = None;
        if o.on {
            match &o.fit {
                None => inline.push(ui::any(text(tr("Reading BVH…").into(), t.text_faint))),
                Some(Err(e)) => note = Some(text(e.clone(), t.danger)),
                Some(Ok(f)) => {
                    inline.push(ui::any(step("bvh-up", "‹", true, cx)));
                    inline.push(ui::any(text(trf("Level {} of {}", &[&o.level, &f.depth]).into(), t.text_muted)));
                    inline.push(ui::any(step("bvh-down", "›", false, cx)));
                    inline.push(ui::any(
                        ui::mono(t, trf("{} leaves · {} of {} triangles covered", &[&group(f.leaves), &group(f.triangles), &group(triangles)]))
                            .text_size(px(11.))
                            .text_color(t.text_faint),
                    ));
                    if !f.root_matches {
                        note = Some(text(tr("The outer box differs from the one stored in the BVH.").into(), t.text_faint));
                    }
                }
            }
        }
        // Only in a BVH's own view, which borrows the model.
        let model = if m.id == o.entry { lib.bvh.get(&m.id).copied() } else { None };
        let reference = model.map(|model| {
            let name = lib.assets[model as usize].name.clone();
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(text(trf("Reference model: {}", &[&name]).into(), t.text_muted).min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis())
                .child(ui::button(t, "bvh-model", tr("View model"), Variant::Secondary).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.detail_tab = 0;
                    this.reveal(model, cx)
                })))
        });
        Some(Parts { reference, inline, note })
    }
}

/// What [`Chomp::bvh_parts`] gives the model viewer to place.
pub(super) struct Parts {
    pub(super) reference: Option<Div>,
    pub(super) inline: Vec<AnyElement>,
    pub(super) note: Option<Div>,
}
