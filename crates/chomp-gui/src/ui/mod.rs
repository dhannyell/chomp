//! Component library (design/DESIGN.md, section 4). Stateless builders that
//! read the theme; screens compose them.

use gpui::{
    AnyElement, Div, ElementId, FontWeight, Hsla, IntoElement, ParentElement, SharedString, Stateful, Styled,
    div, prelude::*, px, svg,
};

use crate::theme::{AssetKind, Theme};

/// Condensed uppercase label: buttons, tabs, prompts, section headings.
pub fn display(t: &Theme, text: impl AsRef<str>, size: f32) -> Div {
    let s = text.as_ref();
    div()
        .font_family(t.font_display.clone())
        .font_weight(FontWeight::BOLD)
        .text_size(px(size))
        .line_height(px(size * 1.1))
        .child(SharedString::from(s.to_uppercase()))
}

/// Section heading: small, condensed, muted.
pub fn section(t: &Theme, text: impl AsRef<str>) -> Div {
    display(t, text, 13.).font_weight(FontWeight::SEMIBOLD).text_color(t.text_muted)
}

pub fn mono(t: &Theme, text: impl Into<SharedString>) -> Div {
    div().font_family(t.font_mono.clone()).text_size(px(12.)).child(text.into())
}

pub fn icon(path: &'static str, size: f32, color: Hsla) -> impl IntoElement {
    svg().path(path).size(px(size)).flex_none().text_color(color)
}

/// Key hint: white pill with dark text, like the game's button prompts.
pub fn key(t: &Theme, label: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .min_w(px(22.))
        .h(px(22.))
        .px(px(6.))
        .rounded(px(11.))
        .bg(t.text)
        .text_color(t.text_on_light)
        .font_family(t.font_ui.clone())
        .font_weight(FontWeight::BOLD)
        .text_size(px(11.))
        .child(label.into())
}

/// Dimmed key hint (action not available right now).
pub fn key_dim(t: &Theme, label: impl Into<SharedString>) -> Div {
    key(t, label).bg(gpui::transparent_black()).text_color(t.text_muted).border_1().border_color(t.border_strong)
}

/// Prompt: label then key, as in the game's corner prompts.
pub fn prompt(t: &Theme, label: &str, k: &str) -> Div {
    div().flex().items_center().gap(px(8.)).child(display(t, label, 15.)).child(key(t, k.to_string()))
}

#[derive(Clone, Copy, PartialEq)]
pub enum Variant {
    Primary,
    Secondary,
    Neutral,
    Ghost,
}

pub fn button(t: &Theme, id: impl Into<ElementId>, label: &str, v: Variant) -> Stateful<Div> {
    let (bg, fg, hover, border) = match v {
        Variant::Primary => (t.accent, t.text_on_light, t.accent_hover, None),
        Variant::Secondary => (gpui::transparent_black(), t.text, t.bg_raised, Some(t.border_strong)),
        Variant::Neutral => (t.bg_raised, t.text, t.bg_overlay, None),
        Variant::Ghost => (gpui::transparent_black(), t.text_muted, t.bg_raised, None),
    };
    let mut b = div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .h(px(34.))
        .px(px(16.))
        .rounded(px(2.))
        .bg(bg)
        .text_color(fg)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(display(t, label, 15.));
    if let Some(c) = border {
        b = b.border_1().border_color(c);
    }
    b
}

/// Small tag with a colored square: asset type.
pub fn kind_tag(t: &Theme, kind: AssetKind) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .h(px(20.))
        .px(px(7.))
        .rounded(px(2.))
        .bg(t.bg_overlay)
        .text_color(t.text_muted)
        .child(div().size(px(6.)).rounded(px(1.)).bg(t.kind_color(kind)))
        .child(display(t, kind.label(), 11.))
}

/// Status tag: tinted background in the tag's own color.
pub fn tag(t: &Theme, label: &str, color: Hsla) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(20.))
        .px(px(7.))
        .rounded(px(2.))
        .bg(color.opacity(0.16))
        .text_color(color)
        .child(display(t, label, 11.))
}

/// Pill chip with an optional status dot (titlebar).
pub fn chip(t: &Theme, label: &str, dot: Option<Hsla>, color: Option<Hsla>) -> Div {
    let c = color.unwrap_or(t.text_muted);
    let mut d = div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .h(px(24.))
        .px(px(9.))
        .rounded(px(12.))
        .border_1()
        .border_color(if color.is_some() { c.opacity(0.5) } else { t.border_strong })
        .text_color(c);
    if let Some(dc) = dot {
        d = d.child(div().size(px(7.)).rounded(px(4.)).bg(dc));
    }
    d.child(display(t, label, 12.).font_weight(FontWeight::SEMIBOLD))
}

/// Underlined tabs: the active one gets a white underline.
pub fn tabs(t: &Theme, items: &[(&str, Option<usize>)], active: usize) -> Div {
    tabs_sized(t, items, active, 14.)
}

/// Tabs with a given side padding, tighter in narrow panels.
pub fn tabs_sized(t: &Theme, items: &[(&str, Option<usize>)], active: usize, pad: f32) -> Div {
    div().flex().border_b_1().border_color(t.border).children(items.iter().enumerate().map(|(i, (label, n))| {
        let on = i == active;
        let mut tab = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .flex_none()
            .px(px(pad))
            .pt(px(10.))
            .pb(px(8.))
            .border_b_2()
            .border_color(if on { t.text } else { gpui::transparent_black() })
            .text_color(if on { t.text } else { t.text_faint })
            .child(display(t, *label, 14.));
        if let Some(n) = n {
            tab = tab.child(display(t, n.to_string(), 14.).text_color(t.text_faint).font_weight(FontWeight::SEMIBOLD));
        }
        tab
    }))
}

/// Segmented tabs, like the weapon wheel's WEAPONS / ITEMS: the active one
/// is white with dark text.
pub fn segmented(t: &Theme, items: &[&str], active: usize) -> Div {
    div().flex().flex_none().h(px(26.)).rounded(px(2.)).overflow_hidden().bg(t.bg_app).children(
        items.iter().enumerate().map(|(i, label)| {
            let on = i == active;
            div()
                .flex()
                .items_center()
                .px(px(12.))
                .bg(if on { t.text } else { gpui::transparent_black() })
                .text_color(if on { t.text_on_light } else { t.text_muted })
                .child(display(t, *label, 13.))
        }),
    )
}

/// Meter: icon in a dark disc plus a flat bar, like health / stamina / focus.
pub fn meter(t: &Theme, icon_path: &'static str, fraction: f32, color: Hsla, value: &str) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(30.))
                .rounded(px(15.))
                .bg(t.icon_disc)
                .child(icon(icon_path, 15., color)),
        )
        .child(
            div()
                .flex_1()
                .h(px(10.))
                .bg(t.text.opacity(0.07))
                .child(div().h_full().w(gpui::relative(fraction.clamp(0., 1.))).bg(color)),
        )
        .child(display(t, value, 15.).min_w(px(44.)).flex().justify_end())
}

/// Property grid row: condensed label, value.
pub fn prop(t: &Theme, label: &str, value: impl IntoElement) -> Div {
    div()
        .flex()
        .items_center()
        .py(px(7.))
        .border_b_1()
        .border_color(t.border)
        .child(display(t, label, 12.).font_weight(FontWeight::SEMIBOLD).text_color(t.text_faint).w(px(130.)).flex_none())
        .child(div().flex_1().min_w_0().flex().text_size(px(13.)).child(value))
}

/// The frame of a small segmented control (see [`seg_item`]), readable over
/// a picture.
pub fn seg(t: &Theme) -> Div {
    div().flex().flex_none().h(px(24.)).rounded(px(2.)).overflow_hidden().border_1().border_color(t.border).bg(t.bg_app.opacity(0.92))
}

/// One option of a small segmented control: the active one is white with
/// dark text; an unavailable one is dim and does nothing.
pub fn seg_item(t: &Theme, id: impl Into<ElementId>, label: impl AsRef<str>, on: bool, enabled: bool) -> Stateful<Div> {
    let hover = t.bg_overlay;
    let color = if on { t.text_on_light } else if enabled { t.text_muted } else { t.text_faint.opacity(0.55) };
    div()
        .id(id)
        .flex()
        .items_center()
        .px(px(9.))
        .bg(if on { t.text } else { gpui::transparent_black() })
        .text_color(color)
        .when(enabled && !on, |d| d.cursor_pointer().hover(move |s| s.bg(hover)))
        .child(display(t, label, 12.))
}

/// A small label or readout over a picture, on a translucent plate.
pub fn stage_plate(t: &Theme) -> Div {
    div().rounded(px(2.)).bg(t.bg_app.opacity(0.88)).px(px(6.)).py(px(2.))
}

/// A label for a group of controls: small, condensed, muted.
pub fn field_label(t: &Theme, text: impl AsRef<str>) -> Div {
    display(t, text, 11.).font_weight(FontWeight::SEMIBOLD).text_color(t.text_faint)
}

/// Floating plate over the 3D viewport (minimap material).
pub fn plate(t: &Theme) -> Div {
    div().bg(t.plate).rounded(px(10.)).border_1().border_color(t.plate_edge)
}

pub fn spacer() -> Div {
    div().flex_1()
}

pub fn any(e: impl IntoElement) -> AnyElement {
    e.into_any_element()
}
