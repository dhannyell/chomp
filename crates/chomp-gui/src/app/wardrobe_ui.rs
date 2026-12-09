//! The wardrobe under a character: its categories as chips, and the parts of
//! the picked one as cards, each with a picture of the part drawn on its own
//! when its card comes into view.

use super::*;
use chomp_vfs::characters::Worn;

/// A card's width and the gap after it.
const CARD: f32 = 96.;
const GAP: f32 = 8.;
/// The pictures' side, in pixels.
const SIDE: u32 = 192;
/// Pictures kept per character.
const KEEP: usize = 160;
/// Where the pictures look from: the front, a little to one side.
const YAW: f32 = -std::f32::consts::FRAC_PI_2 + 0.6;
/// The pictures' background, keyed out.
const BACKGROUND: [f32; 3] = [0.08, 0.08, 0.09];

/// What a card stands for: the outfit's own part, a part, or none.
#[derive(Clone)]
enum Card {
    AsWorn,
    Part(usize),
    Remove,
}

impl Chomp {
    /// Shows another category's parts.
    fn set_wardrobe_shelf(&mut self, shelf: usize, cx: &mut Context<Self>) {
        let Some(m) = self.model.as_mut() else { return };
        let Some(cv) = m.character_variants.as_mut() else { return };
        if cv.shelf == shelf {
            return;
        }
        cv.shelf = shelf;
        m.viewer.wardrobe_strip.set_offset(point(px(0.), px(0.)));
        self.request_piece_previews(cx);
        cx.notify();
    }

    /// Puts a part on (or the outfit's own back, or none) for a category.
    fn wear_piece(&mut self, category: u32, choice: SlotOverride, cx: &mut Context<Self>) {
        let Some(cv) = self.model.as_mut().and_then(|m| m.character_variants.as_mut()) else { return };
        if cv.busy {
            return;
        }
        match choice {
            SlotOverride::Default => {
                cv.chosen.remove(&category);
            }
            choice => {
                cv.chosen.insert(category, choice);
            }
        }
        self.reload_character_variant(cx);
    }

    fn reset_wardrobe(&mut self, cx: &mut Context<Self>) {
        let Some(cv) = self.model.as_mut().and_then(|m| m.character_variants.as_mut()) else { return };
        if cv.busy || cv.chosen.is_empty() {
            return;
        }
        cv.chosen.clear();
        self.reload_character_variant(cx);
    }

    /// The first part in view that has no picture yet.
    fn next_piece_preview(&self) -> Option<Worn> {
        let m = self.model.as_ref()?;
        let cv = m.character_variants.as_ref()?;
        let shelf = cv.wardrobe.get(cv.shelf)?;
        let strip = &m.viewer.wardrobe_strip;
        // Card 0 is the outfit's own part; part `k` is card `k + 1`.
        let first = ((-f32::from(strip.offset().x)) / (CARD + GAP)).max(0.) as usize;
        let visible = (f32::from(strip.bounds().size.width) / (CARD + GAP)).ceil().max(8.) as usize + 1;
        shelf.pieces.iter().skip(first.saturating_sub(1)).take(visible).find(|p| !cv.previews.iter().any(|(key, _)| *key == p.worn.key)).map(|p| p.worn.clone())
    }

    /// Draws the pictures of the parts in view, one at a time, on a renderer
    /// of their own.
    pub(super) fn request_piece_previews(&mut self, cx: &mut Context<Self>) {
        if self.next_piece_preview().is_none() {
            return;
        }
        let Some(m) = self.model.as_mut() else { return };
        let Some(cv) = m.character_variants.as_mut() else { return };
        if cv.previews_busy {
            return;
        }
        cv.previews_busy = true;
        let area = m.area.clone();
        cx.spawn(async move |this, cx| {
            loop {
                let job = this
                    .update(cx, |this, _| {
                        let same = this.model.as_ref().is_some_and(|m| Rc::ptr_eq(&m.area, &area));
                        let next = same.then(|| this.lib.clone().zip(this.next_piece_preview())).flatten();
                        if next.is_none()
                            && let Some(cv) = this.model.as_mut().filter(|_| same).and_then(|m| m.character_variants.as_mut())
                        {
                            cv.previews_busy = false;
                        }
                        next
                    })
                    .ok()
                    .flatten();
                let Some((lib, worn)) = job else { break };
                let key = worn.key;
                let model = cx.background_executor().spawn(async move { piece_model(&lib, &worn) }).await;
                let picture = match model {
                    Ok(model) => draw_piece(&this, model, cx).await,
                    Err(_) => None,
                };
                let kept = this
                    .update(cx, |this, cx| {
                        let Some(cv) = this.model.as_mut().filter(|m| Rc::ptr_eq(&m.area, &area)).and_then(|m| m.character_variants.as_mut()) else { return false };
                        cv.previews.push_back((key, picture));
                        let mut old = Vec::new();
                        while cv.previews.len() > KEEP {
                            old.extend(cv.previews.pop_front().and_then(|p| p.1));
                        }
                        this.stale.extend(old);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !kept {
                    break;
                }
            }
        })
        .detach();
    }

    /// The categories, the picked one's parts, and a way back to the outfit.
    pub(super) fn wardrobe_panel(&self, t: &Theme, m: &ModelView, cv: &CharacterVariants, cx: &mut Context<Self>) -> Option<Div> {
        let shelf = cv.wardrobe.get(cv.shelf)?;
        let busy = cv.busy;
        let chips = cv.wardrobe.iter().enumerate().map(|(k, c)| {
            let on = k == cv.shelf;
            let changed = cv.chosen.contains_key(&c.id);
            div()
                .id(("wardrobe-shelf", k))
                .flex()
                .flex_none()
                .whitespace_nowrap()
                .items_center()
                .gap(px(4.))
                .h(px(22.))
                .px(px(8.))
                .rounded(px(2.))
                .border_1()
                .border_color(if on { t.text } else { t.border })
                .text_size(px(11.))
                .text_color(if on { t.text } else { t.text_muted })
                .cursor_pointer()
                .hover(|s| s.bg(t.bg_raised).text_color(t.text))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_wardrobe_shelf(k, cx)))
                .children(changed.then(|| div().size(px(6.)).rounded(px(3.)).bg(t.accent)))
                .child(c.label.clone())
                .child(ui::mono(t, group(c.pieces.len())).text_size(px(10.)).text_color(t.text_faint))
        });

        let worn_now = cv.chosen.get(&shelf.id);
        let category = shelf.id;
        let cards = std::iter::once(Card::AsWorn).chain((0..shelf.pieces.len()).map(Card::Part)).chain(std::iter::once(Card::Remove)).enumerate().map(|(n, card)| {
            let (on, label, picture, own, choice) = match &card {
                Card::AsWorn => (worn_now.is_none(), tr("As worn").to_string(), None, false, SlotOverride::Default),
                Card::Remove => (matches!(worn_now, Some(SlotOverride::None)), tr("Remove").to_string(), None, false, SlotOverride::None),
                Card::Part(k) => {
                    let p = &shelf.pieces[*k];
                    let on = matches!(worn_now, Some(SlotOverride::Use(w)) if w.key == p.worn.key);
                    let picture = cv.previews.iter().find(|(key, _)| *key == p.worn.key).map(|(_, image)| image.clone());
                    (on, p.label.clone(), picture, p.own, SlotOverride::Use(p.worn.clone()))
                }
            };
            let face = match (&card, picture) {
                (Card::Part(_), Some(Some(image))) => img(image).size_full().object_fit(gpui::ObjectFit::Contain).into_any_element(),
                (Card::Part(_), Some(None)) => div().size_full().flex().items_center().justify_center().text_size(px(11.)).text_color(t.text_faint).child("—").into_any_element(),
                (Card::Part(_), None) => div().size_full().flex().items_center().justify_center().text_size(px(11.)).text_color(t.text_faint).child("…").into_any_element(),
                (Card::AsWorn, _) => div().size_full().flex().items_center().justify_center().text_size(px(18.)).text_color(t.text_muted).child("↺").into_any_element(),
                (Card::Remove, _) => div().size_full().flex().items_center().justify_center().text_size(px(18.)).text_color(t.text_muted).child("∅").into_any_element(),
            };
            div()
                .id(("wardrobe-part", n))
                .flex()
                .flex_col()
                .flex_none()
                .w(px(CARD))
                .gap(px(3.))
                .when(!busy, |d| d.cursor_pointer())
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.wear_piece(category, choice.clone(), cx)))
                .child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(CARD))
                        .rounded(px(2.))
                        .border_1()
                        .border_color(if on { t.text } else { t.border })
                        .bg(t.bg_app)
                        .overflow_hidden()
                        .child(face)
                        .children(own.then(|| div().absolute().top(px(4.)).left(px(4.)).size(px(6.)).rounded(px(3.)).bg(t.accent))),
                )
                .child(ui::mono(t, label).w(px(CARD)).min_w_0().text_size(px(11.)).text_color(if on { t.text } else { t.text_muted }).overflow_hidden().whitespace_nowrap().text_ellipsis())
        });
        let strip = div()
            .id("wardrobe-strip")
            .flex()
            .gap(px(GAP))
            .overflow_x_scroll()
            .track_scroll(&m.viewer.wardrobe_strip)
            .children(cards)
            // The wheel turns sideways here: the strip has nothing to scroll up or down.
            .on_scroll_wheel(cx.listener(|this, e: &gpui::ScrollWheelEvent, _, cx| {
                let Some(m) = this.model.as_mut() else { return };
                let strip = &m.viewer.wardrobe_strip;
                let d = e.delta.pixel_delta(px(20.));
                let by = if f32::from(d.x).abs() > f32::from(d.y).abs() { d.x } else { d.y };
                let hidden = strip.max_offset().width;
                if hidden <= px(0.) {
                    return;
                }
                let offset = strip.offset();
                strip.set_offset(point((offset.x + by).clamp(-hidden, px(0.)), offset.y));
                cx.stop_propagation();
                this.request_piece_previews(cx);
                cx.notify();
            }))
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, e: &gpui::MouseDownEvent, _, _| {
                if let Some(m) = this.model.as_mut() {
                    m.viewer.wardrobe_drag = Some(e.position);
                }
            }))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(|this, _: &gpui::MouseUpEvent, _, _| {
                if let Some(m) = this.model.as_mut() {
                    m.viewer.wardrobe_drag = None;
                }
            }))
            .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                let Some(m) = this.model.as_mut() else { return };
                let (Some(last), Some(gpui::MouseButton::Left)) = (m.viewer.wardrobe_drag, e.pressed_button) else {
                    m.viewer.wardrobe_drag = None;
                    return;
                };
                m.viewer.wardrobe_drag = Some(e.position);
                let strip = &m.viewer.wardrobe_strip;
                let offset = strip.offset();
                let hidden = strip.max_offset().width.max(px(0.));
                strip.set_offset(point((offset.x + (e.position.x - last.x)).clamp(-hidden, px(0.)), offset.y));
                this.request_piece_previews(cx);
                cx.notify();
            }));

        let mut head = div().flex().items_center().justify_between().gap(px(8.)).child(ui::field_label(t, tr("Wardrobe")));
        let right = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .children(busy.then(|| ui::mono(t, "…").text_size(px(11.)).text_color(t.text_faint)))
            .child(ui::mono(t, trf("{} parts", &[&group(shelf.pieces.len())])).text_size(px(11.)).text_color(t.text_faint))
            .children((!cv.chosen.is_empty()).then(|| {
                div()
                    .id("wardrobe-reset")
                    .text_size(px(11.))
                    .text_color(t.text_muted)
                    .cursor_pointer()
                    .hover(|s| s.text_color(t.text))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reset_wardrobe(cx)))
                    .child(tr("Reset all"))
            }));
        head = head.child(right);
        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap(px(6.))
                .child(head)
                .child(
                    // One row, turned sideways by the wheel: a narrow window keeps its height.
                    div()
                        .id("wardrobe-shelves")
                        .flex()
                        .gap(px(4.))
                        .overflow_x_scroll()
                        .track_scroll(&m.viewer.wardrobe_chips)
                        .children(chips)
                        .on_scroll_wheel(cx.listener(|this, e: &gpui::ScrollWheelEvent, _, cx| {
                            let Some(m) = this.model.as_mut() else { return };
                            let row = &m.viewer.wardrobe_chips;
                            let d = e.delta.pixel_delta(px(20.));
                            let by = if f32::from(d.x).abs() > f32::from(d.y).abs() { d.x } else { d.y };
                            let hidden = row.max_offset().width;
                            if hidden <= px(0.) {
                                return;
                            }
                            let offset = row.offset();
                            row.set_offset(point((offset.x + by).clamp(-hidden, px(0.)), offset.y));
                            cx.stop_propagation();
                            cx.notify();
                        })),
                )
                .child(strip),
        )
    }
}

/// Draws one part on the wardrobe's renderer and waits for its picture.
async fn draw_piece(this: &gpui::WeakEntity<Chomp>, model: chomp_render::Model, cx: &mut gpui::AsyncApp) -> Option<Arc<RenderImage>> {
    let view = chomp_render::View { width: SIDE, height: SIDE, yaw: YAW, pitch: 0.15, background: BACKGROUND, ..Default::default() };
    let shown = this
        .update(cx, |this, _| {
            let r = this.piece_renderer.get_or_insert_with(chomp_render::Viewer::new);
            let id = r.show(Arc::new(model));
            r.view(view);
            id
        })
        .ok()?;
    for _ in 0..400 {
        cx.background_executor().timer(Duration::from_millis(10)).await;
        let frame = this.update(cx, |this, _| this.piece_renderer.as_ref().and_then(|r| r.take_frame()).filter(|f| f.model == shown)).ok()?;
        if let Some(mut f) = frame {
            let key = BACKGROUND.map(|c| (c * 255.).round() as i32);
            for p in f.bgra.chunks_exact_mut(4) {
                p.swap(0, 2);
                if (0..3).all(|k| (i32::from(p[k]) - key[k]).abs() <= 1) {
                    p.copy_from_slice(&[0; 4]);
                }
            }
            let image = image::RgbaImage::from_raw(f.width, f.height, f.bgra)?;
            return Some(Arc::new(RenderImage::new(vec![image::Frame::new(image)])));
        }
    }
    None
}
