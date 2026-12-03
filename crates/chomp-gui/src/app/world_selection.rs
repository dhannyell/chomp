//! Click-relative placement of the map inspector.

use super::*;

const PANEL_WIDTH: f32 = 310.;
const PANEL_HEIGHT: f32 = 220.;
const MARGIN: f32 = 12.;
pub(super) fn viewport_anchor(bounds: Bounds<Pixels>, click: gpui::Point<Pixels>) -> Vec2 {
    Vec2::new(
        f32::from(click.x - bounds.origin.x) / f32::from(bounds.size.width).max(1.),
        f32::from(click.y - bounds.origin.y) / f32::from(bounds.size.height).max(1.),
    )
    .clamp(Vec2::ZERO, Vec2::ONE)
}

pub(super) fn panel_rect(anchor: Vec2, viewport: gpui::Size<Pixels>) -> [f32; 4] {
    let w = f32::from(viewport.width).max(1.);
    let h = f32::from(viewport.height).max(1.);
    let width = PANEL_WIDTH.min((w - MARGIN * 2.).max(1.));
    let height = PANEL_HEIGHT.min((h - MARGIN * 2.).max(1.));
    let x = anchor.x * w;
    let y = anchor.y * h;
    let left = if x + width + MARGIN * 2. <= w {
        x + MARGIN
    } else {
        x - width - MARGIN
    };
    let top = if y + height + MARGIN * 2. <= h {
        y + MARGIN
    } else {
        y - height - MARGIN
    };
    [
        left.clamp(
            MARGIN.min(w - width),
            (w - width - MARGIN).max(MARGIN.min(w - width)),
        ),
        top.clamp(
            MARGIN.min(h - height),
            (h - height - MARGIN).max(MARGIN.min(h - height)),
        ),
        width,
        height,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspector_opens_near_click_and_flips_at_viewport_edges() {
        let size = size(px(1000.), px(800.));
        assert_eq!(
            panel_rect(Vec2::new(0.25, 0.25), size),
            [262., 212., 310., 220.]
        );
        assert_eq!(
            panel_rect(Vec2::new(0.95, 0.95), size),
            [628., 528., 310., 220.]
        );
        let small = panel_rect(Vec2::ONE, gpui::size(px(160.), px(130.)));
        assert_eq!(small, [12., 12., 136., 106.]);
    }
}
