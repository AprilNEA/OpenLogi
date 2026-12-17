//! The picture behind the ten faders: the dB gridlines, each band's track
//! with its boost or cut filled from the 0 dB line, and the EQ curve drawn
//! smoothly through every band's gain.
//!
//! The faders' own tracks are drawn transparent (see `fader_column`), so
//! everything but the thumbs is painted here, under them, from the same
//! geometry the faders are laid out by: [`FaderGeometry`] places band `i`'s
//! centre where the fader row's `justify_between` puts its fixed-width
//! column, and a gain where `Slider` puts its thumb, so the curve passes
//! through each thumb's centre.

use gpui::{
    Bounds, Corners, Hsla, IntoElement, PathBuilder, Pixels, Point, Styled, Window, canvas, fill,
    point, px, size,
};
use openlogi_core::hid::{EQ_BAND_FREQUENCIES_HZ, EqGainSteps};

use super::FADER_WIDTH;
use crate::ui::theme::{Palette, accent};

/// One gain per band, in dB.
pub(super) type BandGains = [f32; EQ_BAND_FREQUENCIES_HZ.len()];

/// The dB levels that get a gridline. The 0 dB line is drawn stronger than
/// the rest: it is the line every band's fill starts from.
const GRIDLINES_DB: [f32; 5] = [6.0, 3.0, 0.0, -3.0, -6.0];

/// The painted track's width, matching `Slider`'s `w_1p5` indicator.
const TRACK_WIDTH: f32 = 6.0;

/// The curve's stroke width.
const CURVE_WIDTH: f32 = 2.0;

/// Where the bands and gains sit inside the fader row's track area.
#[derive(Clone, Copy, Debug)]
pub(super) struct FaderGeometry {
    bounds: Bounds<Pixels>,
}

impl FaderGeometry {
    pub(super) fn new(bounds: Bounds<Pixels>) -> Self {
        Self { bounds }
    }

    /// Band `index`'s centre line. The row lays its fixed-width columns out
    /// with `justify_between`, so the first and last sit flush with the
    /// edges and the rest are evenly spaced between them.
    pub(super) fn band_x(self, index: usize) -> Pixels {
        let last = EQ_BAND_FREQUENCIES_HZ.len() - 1;
        #[expect(
            clippy::cast_precision_loss,
            reason = "a band index below ten is exact in an f32"
        )]
        let (index, last) = (index as f32, last as f32);
        let column = px(FADER_WIDTH);
        let step = (self.bounds.size.width - column) / last;
        self.bounds.origin.x + column / 2. + step * index
    }

    /// The height `db` sits at. `Slider` puts its thumb's centre at its
    /// share of the range up from the track's bottom, and the track spans
    /// the area's full height, so `MAX` is the top edge and `MIN` the
    /// bottom.
    pub(super) fn gain_y(self, db: f32) -> Pixels {
        self.bounds.origin.y + self.bounds.size.height * Self::gain_share(db)
    }

    /// The share of the area's height `db` sits at: `0.0` at the top for
    /// `MAX`, `1.0` at the bottom for `MIN`. A gain past the range stays on
    /// its edge.
    pub(super) fn gain_share(db: f32) -> f32 {
        let (min, max) = (EqGainSteps::MIN.db(), EqGainSteps::MAX.db());
        ((max - db) / (max - min)).clamp(0.0, 1.0)
    }

    fn band_points(self, gains: &BandGains) -> Vec<Point<Pixels>> {
        gains
            .iter()
            .enumerate()
            .map(|(index, db)| point(self.band_x(index), self.gain_y(*db)))
            .collect()
    }
}

/// The smooth curve through `points`: a Catmull-Rom spline as cubic Béziers.
/// Its control points are kept inside `top..=bottom`, so the curve never
/// swings past the ±6 dB range between two bands at the limit.
fn curve_segments(
    points: &[Point<Pixels>],
    top: Pixels,
    bottom: Pixels,
) -> Vec<(Point<Pixels>, Point<Pixels>, Point<Pixels>)> {
    let clamp = |p: Point<Pixels>| point(p.x, p.y.clamp(top, bottom));
    let at = |index: usize| points[index.min(points.len() - 1)];
    (0..points.len().saturating_sub(1))
        .map(|index| {
            let before = points[index.saturating_sub(1)];
            let (from, to, after) = (at(index), at(index + 1), at(index + 2));
            let control_a = point(
                from.x + (to.x - before.x) / 6.,
                from.y + (to.y - before.y) / 6.,
            );
            let control_b = point(
                to.x - (after.x - from.x) / 6.,
                to.y - (after.y - from.y) / 6.,
            );
            (clamp(control_a), clamp(control_b), to)
        })
        .collect()
}

fn hairline(bounds: Bounds<Pixels>, y: Pixels, color: Hsla, window: &mut Window) {
    window.paint_quad(fill(
        Bounds::new(
            point(bounds.origin.x, y - px(0.5)),
            size(bounds.size.width, px(1.)),
        ),
        color,
    ));
}

/// A vertical bar centred on `x` between two heights, in either order.
fn bar(x: Pixels, a: Pixels, b: Pixels, color: Hsla, window: &mut Window) {
    let (top, bottom) = if a <= b { (a, b) } else { (b, a) };
    let width = px(TRACK_WIDTH);
    window.paint_quad(
        fill(
            Bounds::new(point(x - width / 2., top), size(width, bottom - top)),
            color,
        )
        .corner_radii(Corners::all(width / 2.)),
    );
}

fn paint(bounds: Bounds<Pixels>, gains: &BandGains, pal: Palette, window: &mut Window) {
    let geometry = FaderGeometry::new(bounds);
    let accent = accent();
    let (top, bottom) = (bounds.origin.y, bounds.origin.y + bounds.size.height);
    let zero = geometry.gain_y(0.0);

    for db in GRIDLINES_DB {
        let color = if db == 0.0 {
            pal.border
        } else {
            pal.border.opacity(0.45)
        };
        hairline(bounds, geometry.gain_y(db), color, window);
    }

    let points = geometry.band_points(gains);
    let segments = curve_segments(&points, top, bottom);
    let (first, last) = (points[0], points[points.len() - 1]);

    let mut area = PathBuilder::fill();
    area.move_to(point(first.x, zero));
    area.line_to(first);
    for (control_a, control_b, to) in &segments {
        area.cubic_bezier_to(*to, *control_a, *control_b);
    }
    area.line_to(point(last.x, zero));
    area.close();
    if let Ok(area) = area.build() {
        window.paint_path(area, accent.opacity(0.12));
    }

    for (index, db) in gains.iter().enumerate() {
        let x = geometry.band_x(index);
        bar(x, top, bottom, pal.border, window);
        bar(x, zero, geometry.gain_y(*db), accent.opacity(0.55), window);
    }

    let mut curve = PathBuilder::stroke(px(CURVE_WIDTH));
    curve.move_to(first);
    for (control_a, control_b, to) in segments {
        curve.cubic_bezier_to(to, control_a, control_b);
    }
    if let Ok(curve) = curve.build() {
        window.paint_path(curve, accent);
    }
}

/// The painted layer, sized to fill the track area it sits in.
pub(super) fn graph(gains: BandGains, pal: Palette) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| paint(bounds, &gains, pal, window),
    )
    .size_full()
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, point, px, size};
    use openlogi_core::hid::EqGainSteps;

    use super::{FADER_WIDTH, FaderGeometry, curve_segments};

    fn geometry() -> FaderGeometry {
        FaderGeometry::new(Bounds::new(
            point(px(100.), px(50.)),
            size(px(900.), px(300.)),
        ))
    }

    #[test]
    fn the_outer_bands_sit_flush_with_the_area_edges() {
        let geometry = geometry();
        assert_eq!(geometry.band_x(0), px(100. + FADER_WIDTH / 2.));
        assert_eq!(geometry.band_x(9), px(1000. - FADER_WIDTH / 2.));
    }

    #[test]
    fn bands_are_evenly_spaced() {
        let geometry = geometry();
        let step = geometry.band_x(1) - geometry.band_x(0);
        for index in 1..9 {
            assert_eq!(geometry.band_x(index + 1) - geometry.band_x(index), step);
        }
    }

    #[test]
    fn the_gain_range_spans_the_area_with_flat_in_the_middle() {
        let geometry = geometry();
        assert_eq!(geometry.gain_y(EqGainSteps::MAX.db()), px(50.));
        assert_eq!(geometry.gain_y(0.0), px(200.));
        assert_eq!(geometry.gain_y(EqGainSteps::MIN.db()), px(350.));
    }

    #[test]
    fn a_gain_past_the_range_stays_on_its_edge() {
        let geometry = geometry();
        assert_eq!(geometry.gain_y(12.0), px(50.));
        assert_eq!(geometry.gain_y(-12.0), px(350.));
    }

    #[test]
    fn the_curve_never_swings_past_the_range() {
        // Two bands at the top next to two at the bottom: an unclamped
        // spline overshoots both edges between them.
        let geometry = geometry();
        let gains = [6.0, 6.0, -6.0, -6.0, 6.0, 6.0, -6.0, -6.0, 6.0, 6.0];
        let points = geometry.band_points(&gains);
        let segments = curve_segments(&points, px(50.), px(350.));
        assert_eq!(segments.len(), 9);
        for (control_a, control_b, to) in segments {
            for y in [control_a.y, control_b.y, to.y] {
                assert!(
                    (px(50.)..=px(350.)).contains(&y),
                    "{y:?} is outside the range"
                );
            }
        }
    }

    #[test]
    fn the_curve_ends_on_every_band() {
        let geometry = geometry();
        let gains = [-6.0, -6.0, -4.0, -1.0, 0.0, 2.0, 6.0, 6.0, 3.0, 1.0];
        let points = geometry.band_points(&gains);
        let ends: Vec<_> = curve_segments(&points, px(50.), px(350.))
            .into_iter()
            .map(|(_, _, to)| to)
            .collect();
        assert_eq!(ends, points[1..]);
    }
}
