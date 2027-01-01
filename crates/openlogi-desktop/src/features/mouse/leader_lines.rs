//! Controls not being interacted with keep muted lines so their mapping remains
//! visible.

use gpui::{Bounds, Pixels, Point, Window};

use super::hotspots::{Hotspot, MouseControlId};
use crate::ui::callouts::{Spot, leader};
use crate::ui::components::paint_leader;

/// Which side of the mouse a label sits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    /// Between a mouse-local x and the distance from this side's edge inward.
    fn mirror(self, x: f32, mouse_w: f32) -> f32 {
        match self {
            Self::Left => x,
            Self::Right => mouse_w - x,
        }
    }

    pub(super) fn spot(self, (x, y): (f32, f32), mouse_w: f32) -> Spot {
        Spot {
            depth: self.mirror(x, mouse_w),
            along: y,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Label {
    pub(crate) id: MouseControlId,
    pub side: Side,
    /// In mouse-canvas coords (i.e. relative to the canvas's top-left, not the
    /// mouse silhouette's top-left).
    pub y: f32,
}

/// `mouse_origin` is the silhouette's top-left in *canvas-local* coords;
/// `card_edge_inset` is how far the card's inner edge sits from the mouse
/// silhouette's matching side (symmetric across left / right since the gutter
/// is the same width on either side). Bundled into a struct so [`paint`] and
/// [`paint_one`] don't trip clippy's argument-count limit.
#[derive(Debug, Clone, Copy)]
pub struct Geometry {
    pub mouse_origin: Point<Pixels>,
    pub mouse_w: f32,
    pub card_edge_inset: f32,
}

/// Hotspot coords are mouse-local; label `y` is canvas-local. Everything is
/// converted to window-absolute before being handed to `PathBuilder` —
/// `paint_path` expects absolute coords and there is no implicit
/// canvas-to-window transform.
pub fn paint(
    canvas_bounds: Bounds<Pixels>,
    geometry: Geometry,
    hotspots: &[Hotspot],
    labels: &[Label],
    highlighted: Option<MouseControlId>,
    window: &mut Window,
) {
    for label in labels {
        let Some(hotspot) = hotspots.iter().find(|h| h.id == label.id) else {
            continue;
        };
        paint_one(
            canvas_bounds.origin,
            geometry,
            *hotspot,
            *label,
            highlighted == Some(label.id),
            window,
        );
    }
}

fn paint_one(
    canvas_screen_origin: Point<Pixels>,
    geometry: Geometry,
    hotspot: Hotspot,
    label: Label,
    highlight: bool,
    window: &mut Window,
) {
    let Geometry {
        mouse_origin: mouse_origin_local,
        mouse_w,
        card_edge_inset,
    } = geometry;
    // Window-absolute. Every other coordinate is derived from this so we don't
    // accidentally mix coordinate systems again.
    let mouse_screen = canvas_screen_origin + mouse_origin_local;

    let points = route(
        hotspot.center(),
        label.side,
        label.y,
        mouse_w,
        card_edge_inset,
    );
    paint_leader(mouse_screen, &points, highlight, window);
}

/// In mouse-local coordinates, from the hotspot centre to the card's
/// mouse-facing edge, `card_edge_inset` outside the silhouette.
pub fn route(
    hotspot: (f32, f32),
    side: Side,
    label_y: f32,
    mouse_w: f32,
    card_edge_inset: f32,
) -> Vec<(f32, f32)> {
    leader(side.spot(hotspot, mouse_w), label_y, card_edge_inset)
        .into_iter()
        .map(|corner| (side.mirror(corner.depth, mouse_w), corner.along))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::callouts::STUB;

    #[test]
    fn a_level_card_gets_one_straight_leader() {
        assert_eq!(
            route((120., 80.), Side::Left, 80., 300., 24.),
            [(120., 80.), (-24., 80.)]
        );
    }

    #[test]
    fn a_raised_card_gets_a_45_degree_run_then_a_straight_leader() {
        assert_eq!(
            route((120., 80.), Side::Right, 40., 300., 24.),
            [(120., 80.), (160., 40.), (324., 40.)]
        );
    }

    #[test]
    fn a_run_that_would_leave_the_gutter_steepens() {
        assert_eq!(
            route((20., 200.), Side::Left, 100., 300., 24.),
            [(20., 200.), (-STUB, 100.), (-24., 100.)]
        );
    }
}
