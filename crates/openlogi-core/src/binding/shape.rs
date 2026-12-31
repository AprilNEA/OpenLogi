//! Shape gestures: recognize the path drawn while a raw-XY gesture source is
//! held as one of a few single-stroke letters.
//!
//! A simplified $1 Unistroke recognizer (Wobbrock, Wilson & Li, 2007) without
//! its rotation normalization: the path is resampled to a fixed number of
//! equidistant points, scaled uniformly by its larger side (so a straight
//! stroke keeps its aspect ratio), centred on its centroid, and compared
//! point-by-point with each template. Orientation is kept on purpose — an `L`
//! and its rotations are different gestures. Coordinates follow raw-XY:
//! `x` grows right, `y` grows down.

use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};
use std::sync::OnceLock;

use super::GestureDirection;

/// Points every stroke and template is resampled to.
const RESAMPLED_POINTS: usize = 64;

/// Minimum larger side of the stroke's bounding box, in raw-XY counts, for it
/// to be read as a shape at all. Smaller strokes are clicks or short swipes.
const MIN_EXTENT: f64 = 600.0;

/// Largest mean point distance (in unit-box coordinates) a stroke may have
/// from its best template and still be recognized.
const MAX_DISTANCE: f64 = 0.16;

/// The best match must beat the runner-up of a different shape by this much,
/// so an ambiguous scribble is rejected instead of guessed.
const MIN_MARGIN: f64 = 0.02;

type Point = (f64, f64);

/// The shape drawn by `path` — cumulative raw-XY positions in draw order —
/// as its [`GestureDirection`] shape slot, or `None` when the stroke is too
/// small, too short, or matches no template closely enough.
#[must_use]
pub fn recognize(path: &[(i32, i32)]) -> Option<GestureDirection> {
    if path.len() < 8 {
        return None;
    }
    let points: Vec<Point> = path
        .iter()
        .map(|&(x, y)| (f64::from(x), f64::from(y)))
        .collect();
    let (width, height) = extent(&points);
    if width.max(height) < MIN_EXTENT {
        return None;
    }
    let stroke = normalize(&points)?;
    let mut scores: Vec<(GestureDirection, f64)> = templates()
        .iter()
        .map(|(shape, template)| (*shape, mean_distance(&stroke, template)))
        .collect();
    scores.sort_by(|a, b| a.1.total_cmp(&b.1));
    let (best_shape, best) = *scores.first()?;
    let runner_up = scores
        .iter()
        .find(|(shape, _)| *shape != best_shape)
        .map_or(f64::INFINITY, |(_, distance)| *distance);
    (best <= MAX_DISTANCE && runner_up - best >= MIN_MARGIN).then_some(best_shape)
}

fn extent(points: &[Point]) -> (f64, f64) {
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for &(x, y) in points {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    (max_x - min_x, max_y - min_y)
}

/// Resample, scale by the larger side, and centre on the centroid.
fn normalize(points: &[Point]) -> Option<Vec<Point>> {
    let resampled = resample(points, RESAMPLED_POINTS)?;
    let (width, height) = extent(&resampled);
    let size = width.max(height);
    if size <= f64::EPSILON {
        return None;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "RESAMPLED_POINTS is a small constant"
    )]
    let n = resampled.len() as f64;
    let (cx, cy) = resampled
        .iter()
        .fold((0.0, 0.0), |(sx, sy), &(x, y)| (sx + x, sy + y));
    let (cx, cy) = (cx / n, cy / n);
    Some(
        resampled
            .into_iter()
            .map(|(x, y)| ((x - cx) / size, (y - cy) / size))
            .collect(),
    )
}

fn path_length(points: &[Point]) -> f64 {
    points
        .windows(2)
        .map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1))
        .sum()
}

/// `points` resampled to `n` points evenly spaced along the path.
fn resample(points: &[Point], n: usize) -> Option<Vec<Point>> {
    let total = path_length(points);
    if total <= f64::EPSILON || n < 2 {
        return None;
    }
    #[expect(clippy::cast_precision_loss, reason = "n is a small constant")]
    let interval = total / (n - 1) as f64;
    let mut out = Vec::with_capacity(n);
    out.push(points[0]);
    let mut carried = 0.0;
    let mut previous = points[0];
    for &next in &points[1..] {
        let mut segment_start = previous;
        let mut segment = (next.0 - segment_start.0).hypot(next.1 - segment_start.1);
        while carried + segment >= interval && out.len() < n {
            let t = (interval - carried) / segment;
            let point = (
                segment_start.0 + t * (next.0 - segment_start.0),
                segment_start.1 + t * (next.1 - segment_start.1),
            );
            out.push(point);
            segment_start = point;
            segment = (next.0 - point.0).hypot(next.1 - point.1);
            carried = 0.0;
        }
        carried += segment;
        previous = next;
    }
    while out.len() < n {
        out.push(*points.last()?);
    }
    Some(out)
}

fn mean_distance(a: &[Point], b: &[Point]) -> f64 {
    #[expect(clippy::cast_precision_loss, reason = "point counts are small")]
    let n = a.len().min(b.len()) as f64;
    a.iter()
        .zip(b)
        .map(|(p, q)| (p.0 - q.0).hypot(p.1 - q.1))
        .sum::<f64>()
        / n
}

/// Points along an arc of the unit-diameter circle centred at `(0.5, 0.5)`,
/// from angle `from` to `to` (radians, screen orientation: `+` is clockwise).
fn arc(from: f64, to: f64) -> Vec<Point> {
    (0..=48)
        .map(|i| {
            let t = from + (to - from) * f64::from(i) / 48.0;
            (0.5 + 0.5 * t.cos(), 0.5 + 0.5 * t.sin())
        })
        .collect()
}

/// The normalized templates, built once. Several templates may map to one
/// shape (a circle drawn either way round).
fn templates() -> &'static [(GestureDirection, Vec<Point>)] {
    static TEMPLATES: OnceLock<Vec<(GestureDirection, Vec<Point>)>> = OnceLock::new();
    TEMPLATES.get_or_init(|| {
        let raw: Vec<(GestureDirection, Vec<Point>)> = vec![
            // Down, then right.
            (
                GestureDirection::ShapeL,
                vec![(0.0, 0.0), (0.0, 1.0), (0.6, 1.0)],
            ),
            // Open to the right: top-right, over the top, round the left, to bottom-right.
            (
                GestureDirection::ShapeC,
                arc(-FRAC_PI_4, -FRAC_PI_4 - 1.5 * PI),
            ),
            // Down-right to the point, then up-right.
            (
                GestureDirection::ShapeV,
                vec![(0.0, 0.0), (0.5, 1.0), (1.0, 0.0)],
            ),
            // Right, diagonal down-left, right.
            (
                GestureDirection::ShapeZ,
                vec![(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)],
            ),
            // A full circle from the top, clockwise and counter-clockwise.
            (
                GestureDirection::ShapeO,
                arc(-FRAC_PI_2, -FRAC_PI_2 + 2.0 * PI),
            ),
            (
                GestureDirection::ShapeO,
                arc(-FRAC_PI_2, -FRAC_PI_2 - 2.0 * PI),
            ),
        ];
        raw.into_iter()
            .filter_map(|(shape, points)| normalize(&points).map(|points| (shape, points)))
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `points` (unit box) scaled to raw-XY counts, densified into many small
    /// cumulative steps with a little deterministic jitter, as a real hold
    /// reports them.
    fn drawn(points: &[Point], scale: f64) -> Vec<(i32, i32)> {
        let mut out = Vec::new();
        for (i, w) in points.windows(2).enumerate() {
            for step in 0..20_u8 {
                let t = f64::from(step) / 20.0;
                let jitter = if (i + usize::from(step)).is_multiple_of(2) {
                    0.01
                } else {
                    -0.01
                };
                let x = (w[0].0 + t * (w[1].0 - w[0].0) + jitter) * scale;
                let y = (w[0].1 + t * (w[1].1 - w[0].1) - jitter) * scale;
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "test coordinates are small"
                )]
                out.push((x.round() as i32, y.round() as i32));
            }
        }
        let last = points[points.len() - 1];
        #[expect(
            clippy::cast_possible_truncation,
            reason = "test coordinates are small"
        )]
        out.push((
            (last.0 * scale).round() as i32,
            (last.1 * scale).round() as i32,
        ));
        out
    }

    #[test]
    fn recognizes_each_shape_at_hand_size() {
        let cases = [
            (
                vec![(0.0, 0.0), (0.0, 1.0), (0.7, 1.0)],
                GestureDirection::ShapeL,
            ),
            (
                vec![(0.0, 0.0), (0.45, 1.0), (0.9, 0.05)],
                GestureDirection::ShapeV,
            ),
            (
                vec![(0.0, 0.0), (1.0, 0.0), (0.05, 0.95), (1.0, 1.0)],
                GestureDirection::ShapeZ,
            ),
            (
                arc(-FRAC_PI_4, -FRAC_PI_4 - 1.5 * PI),
                GestureDirection::ShapeC,
            ),
            (
                arc(-FRAC_PI_2, -FRAC_PI_2 + 2.0 * PI),
                GestureDirection::ShapeO,
            ),
            (
                arc(-FRAC_PI_2, -FRAC_PI_2 - 2.0 * PI),
                GestureDirection::ShapeO,
            ),
        ];
        for (points, expected) in cases {
            assert_eq!(
                recognize(&drawn(&points, 2500.0)),
                Some(expected),
                "{expected:?}"
            );
        }
    }

    #[test]
    fn small_movements_are_not_shapes() {
        let tiny = drawn(&[(0.0, 0.0), (0.0, 1.0), (0.6, 1.0)], 300.0);
        assert_eq!(recognize(&tiny), None);
        assert_eq!(recognize(&[(0, 0), (5, 5)]), None);
    }

    #[test]
    fn straight_strokes_are_not_shapes() {
        let line = drawn(&[(0.0, 0.0), (1.0, 0.0)], 3000.0);
        assert_eq!(recognize(&line), None);
    }

    #[test]
    fn orientation_matters() {
        // An L rotated 180° (left, then up) is not an L.
        let rotated = drawn(&[(0.6, 1.0), (0.0, 1.0), (0.0, 0.0)], 2500.0);
        assert_ne!(recognize(&rotated), Some(GestureDirection::ShapeL));
    }
}
