//! A movable preview inside the browser window.

use gpui::{
    AnyElement, ClickEvent, Context, MouseButton, MouseDownEvent, Pixels, Point, Size, Window, div,
    prelude::*, px,
};

use super::{Chomp, Drag, Layout, Screen};
use crate::{
    i18n::tr,
    theme::Theme,
    ui::{self, Variant},
};

const TOP: f32 = 44.;
const BOTTOM: f32 = 42.;
const MIN_WIDTH: f32 = 360.;
const MIN_HEIGHT: f32 = 360.;

#[derive(Clone, Copy, PartialEq)]
pub(super) struct PreviewBounds {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl PreviewBounds {
    fn initial(viewport: Size<Pixels>) -> Self {
        Self {
            x: f32::from(viewport.width) - 658.,
            y: 82.,
            width: 640.,
            height: 640.,
        }
        .fit(viewport)
    }

    fn fit(self, viewport: Size<Pixels>) -> Self {
        let max_width = f32::from(viewport.width).max(1.);
        let max_height = (f32::from(viewport.height) - TOP - BOTTOM).max(1.);
        let width = self.width.clamp(MIN_WIDTH.min(max_width), max_width);
        let height = self.height.clamp(MIN_HEIGHT.min(max_height), max_height);
        Self {
            x: self.x.clamp(0., max_width - width),
            y: self.y.clamp(TOP, TOP + max_height - height),
            width,
            height,
        }
    }

    pub(super) fn dragged(
        mut self,
        delta: Point<Pixels>,
        resize: bool,
        viewport: Size<Pixels>,
    ) -> Self {
        let dx = f32::from(delta.x);
        let dy = f32::from(delta.y);
        if resize {
            let available_width = (f32::from(viewport.width) - self.x).max(1.);
            let available_height = (f32::from(viewport.height) - BOTTOM - self.y).max(1.);
            self.width = (self.width + dx).clamp(MIN_WIDTH.min(available_width), available_width);
            self.height =
                (self.height + dy).clamp(MIN_HEIGHT.min(available_height), available_height);
        } else {
            self.x += dx;
            self.y += dy;
        }
        self.fit(viewport)
    }
}

impl Chomp {
    pub(super) fn open_floating_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.viewer_full = false;
        self.detail_tab = 0;
        self.floating_preview = Some(PreviewBounds::initial(window.viewport_size()));
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    pub(super) fn dock_floating_preview(&mut self, cx: &mut Context<Self>) {
        if self.floating_preview.take().is_some() {
            self.detail_tab = 0;
            if matches!(self.drag, Some(Drag::FloatingPreview { .. })) {
                self.drag = None;
            }
            cx.notify();
        }
    }

    pub(super) fn floating_preview_placeholder(
        &self,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .text_color(t.text_muted)
            .child(tr("Preview in floating window"))
            .child(
                ui::button(
                    t,
                    "dock-preview-inline",
                    tr("Dock preview"),
                    Variant::Secondary,
                )
                .on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| this.dock_floating_preview(cx)),
                ),
            )
            .into_any_element()
    }

    pub(super) fn floating_viewer_tab(&self) -> usize {
        match self.detail_tab {
            1 if self
                .shown_preview()
                .is_some_and(|preview| preview.lines.is_some()) =>
            {
                1
            }
            _ => 0,
        }
    }

    pub(super) fn floating_texture_element(
        &self,
        t: &Theme,
        layout: Layout,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.screen != Screen::Browser || self.viewer_full {
            return None;
        }
        let model = self.inspected_model()?;
        let texture = model.textures.get(model.tex_sel)?;
        let asset = self.current()?;
        let w = f32::from(viewport.width);
        let height = (f32::from(viewport.height) - TOP - BOTTOM).clamp(1., 374.);
        let width = (w - 16.).clamp(1., 342.);
        let edge = self
            .floating_preview
            .map_or(w - layout.detail, |bounds| bounds.fit(viewport).x);
        let x = if edge >= width + 12. {
            edge - width - 12.
        } else {
            w - width - 8.
        };
        let y = (f32::from(viewport.height) - BOTTOM - height - 12.).max(TOP);
        let k = model.tex_sel;
        let move_to =
            |index, label, id, cx: &mut Context<Self>| {
                ui::button(t, id, label, Variant::Secondary).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| this.inspect_model_texture(index, cx),
                ))
            };
        let panel = div()
            .id("floating-texture-preview")
            .occlude()
            .absolute()
            .left(px(x.max(0.)))
            .top(px(y))
            .w(px(width))
            .h(px(height))
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(t.bg_surface)
            .border_1()
            .border_color(t.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .h(px(40.))
                    .flex_none()
                    .px(px(10.))
                    .bg(t.bg_raised)
                    .border_b_1()
                    .border_color(t.border)
                    .child(ui::display(t, tr("Texture preview"), 16.))
                    .child(
                        ui::button(t, "close-floating-texture", tr("Close"), Variant::Secondary)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.close_texture_inspection();
                                window.focus(&this.list_focus, cx);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .px(px(10.))
                    .pt(px(8.))
                    .overflow_hidden()
                    .child(ui::mono(
                        t,
                        format!(
                            "{:016x} · {} × {} · {}",
                            texture.hash, texture.width, texture.height, texture.format
                        ),
                    ))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(t.text_faint)
                            .truncate()
                            .child(asset.name.clone()),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .p(px(10.))
                    .child(self.model_texture_inspection(t, model, cx)),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(10.))
                    .pb(px(8.))
                    .children(
                        k.checked_sub(1).map(|prev| {
                            move_to(prev, tr("Previous"), "previous-floating-texture", cx)
                        }),
                    )
                    .child(ui::mono(t, format!("{} / {}", k + 1, model.textures.len())))
                    .children(
                        (k + 1 < model.textures.len())
                            .then(|| move_to(k + 1, tr("Next"), "next-floating-texture", cx)),
                    ),
            );
        Some(gpui::deferred(panel).with_priority(2).into_any_element())
    }

    pub(super) fn floating_preview_element(
        &self,
        t: &Theme,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.screen != Screen::Browser || self.viewer_full {
            return None;
        }
        let bounds = self.floating_preview?.fit(viewport);
        let asset = self.current();
        let title = asset.map_or_else(|| tr("Preview").into(), |asset| asset.name.clone());
        let tab = self.floating_viewer_tab();
        let grab = |resize| {
            move |this: &mut Self,
                  event: &MouseDownEvent,
                  _: &mut Window,
                  cx: &mut Context<Self>| {
                this.drag = Some(Drag::FloatingPreview {
                    start: event.position,
                    bounds,
                    resize,
                });
                cx.notify();
            }
        };
        let content = if asset.is_some() {
            self.viewer(t, bounds.width - 24., false, tab, cx)
        } else {
            div()
                .p(px(12.))
                .text_color(t.text_muted)
                .child(tr("Nothing found"))
                .into_any_element()
        };
        let panel =
            div()
                .id("floating-preview")
                .occlude()
                .absolute()
                .left(px(bounds.x))
                .top(px(bounds.y))
                .w(px(bounds.width))
                .h(px(bounds.height))
                .flex()
                .flex_col()
                .overflow_hidden()
                .bg(t.bg_surface)
                .border_1()
                .border_color(t.border)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        window.focus(&this.list_focus, cx);
                    }),
                )
                .on_mouse_move(
                    cx.listener(|this, event: &gpui::MouseMoveEvent, window, cx| {
                        this.drag_to(event, window, cx);
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _: &gpui::MouseUpEvent, _, cx| {
                        if this.drag.is_some() {
                            this.end_drag();
                            cx.notify();
                        }
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_none()
                        .gap(px(8.))
                        .h(px(40.))
                        .px(px(10.))
                        .bg(t.bg_raised)
                        .border_b_1()
                        .border_color(t.border)
                        .child(
                            div()
                                .id("floating-preview-title")
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .flex()
                                .items_center()
                                .cursor(gpui::CursorStyle::OpenHand)
                                .on_mouse_down(MouseButton::Left, cx.listener(grab(false)))
                                .child(ui::display(t, title, 16.).min_w_0().truncate()),
                        )
                        .child(
                            ui::button(
                                t,
                                "floating-preview-dock",
                                tr("Dock preview"),
                                Variant::Secondary,
                            )
                            .on_click(cx.listener(
                                |this, _: &ClickEvent, _, cx| this.dock_floating_preview(cx),
                            )),
                        ),
                )
                .child(
                    div()
                        .id("floating-preview-content")
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .overflow_y_scroll()
                        .p(px(12.))
                        .child(content),
                )
                .child(
                    div()
                        .id("floating-preview-resize")
                        .absolute()
                        .bottom_0()
                        .right_0()
                        .size(px(16.))
                        .border_b_2()
                        .border_r_2()
                        .border_color(t.text_faint)
                        .cursor(gpui::CursorStyle::ResizeUpLeftDownRight)
                        .on_mouse_down(MouseButton::Left, cx.listener(grab(true))),
                );
        Some(gpui::deferred(panel).with_priority(1).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    #[test]
    fn floating_preview_stays_inside_browser_when_moved_or_resized() {
        let window = size(px(1280.), px(800.));
        let bounds = PreviewBounds::initial(window);
        let moved = bounds.dragged(point(px(-1000.), px(-1000.)), false, window);
        assert_eq!((moved.x, moved.y), (0., TOP));
        let resized = bounds.dragged(point(px(500.), px(500.)), true, window);
        assert_eq!((resized.x, resized.y), (bounds.x, bounds.y));
        assert_eq!(resized.x + resized.width, 1280.);
        assert_eq!(resized.y + resized.height, 800. - BOTTOM);
        let small = resized.fit(size(px(300.), px(340.)));
        assert_eq!(
            (small.x, small.y, small.width, small.height),
            (0., TOP, 300., 254.)
        );
    }
}
