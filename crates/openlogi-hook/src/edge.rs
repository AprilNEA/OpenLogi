//! Which display edges lead off this computer. It reads nothing itself: the
//! displays come from [`PointerProbe::displays`](crate::PointerProbe::displays),
//! in the same coordinate space.

use openlogi_core::config::FlowEdge;

use crate::{DesktopPoint, DisplayBounds};

const SIDES: [FlowEdge; 4] = [
    FlowEdge::Left,
    FlowEdge::Right,
    FlowEdge::Top,
    FlowEdge::Bottom,
];

/// How much of an edge belongs to the corner at each end. People throw the cursor
/// there to reach a Start button, a hot corner, or the close button of a maximized
/// window. The share follows the display's scale, which this space does not tell.
const CORNER_SHARE: f64 = 0.05;
/// The height of the Windows taskbar at 100 %, in the desktop space.
const MIN_CORNER: f64 = 48.0;

/// Construction guarantees finite bounds and a positive size, including the
/// computed far edges, so every edge derived from it is finite.
#[derive(Clone, Copy, Debug, PartialEq)]
struct DisplayRect {
    x: f64,
    y: f64,
    max_x: f64,
    max_y: f64,
}

impl DisplayRect {
    /// `None` unless the coordinates, the size, and both far edges are finite and
    /// the display has a positive area after rounding.
    fn new(display: &DisplayBounds) -> Option<Self> {
        let &DisplayBounds {
            x,
            y,
            width,
            height,
        } = display;
        // `+ 0.0` folds -0.0 into 0.0: collinear edges are grouped by an exact
        // coordinate, and `total_cmp` tells the two zeros apart.
        let (x, y) = (x + 0.0, y + 0.0);
        let (max_x, max_y) = (x + width, y + height);
        let finite = [x, y, width, height, max_x, max_y]
            .iter()
            .all(|value| value.is_finite());
        (finite && max_x > x && max_y > y).then_some(Self { x, y, max_x, max_y })
    }

    const fn side_span(self, side: FlowEdge) -> (f64, f64, f64) {
        match side {
            FlowEdge::Left => (self.x, self.y, self.max_y),
            FlowEdge::Right => (self.max_x, self.y, self.max_y),
            FlowEdge::Top => (self.y, self.x, self.max_x),
            FlowEdge::Bottom => (self.max_y, self.x, self.max_x),
        }
    }

    fn blocks_side(self, other: Self, side: FlowEdge) -> bool {
        match side {
            FlowEdge::Left => other.x < self.x && other.max_x >= self.x,
            FlowEdge::Right => other.x <= self.max_x && other.max_x > self.max_x,
            FlowEdge::Top => other.y < self.y && other.max_y >= self.y,
            FlowEdge::Bottom => other.y <= self.max_y && other.max_y > self.max_y,
        }
    }

    const fn overlap_span(other: Self, side: FlowEdge) -> (f64, f64) {
        match side {
            FlowEdge::Left | FlowEdge::Right => (other.y, other.max_y),
            FlowEdge::Top | FlowEdge::Bottom => (other.x, other.max_x),
        }
    }
}

/// One exposed portion of a display edge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeSegment {
    side: FlowEdge,
    coordinate: f64,
    start: f64,
    end: f64,
}

impl EdgeSegment {
    /// Side this segment belongs to.
    #[must_use]
    pub const fn side(self) -> FlowEdge {
        self.side
    }

    /// x for left/right, y for top/bottom.
    #[must_use]
    pub const fn coordinate(self) -> f64 {
        self.coordinate
    }

    /// Inclusive lower coordinate along the edge.
    #[must_use]
    pub const fn start(self) -> f64 {
        self.start
    }

    /// Exclusive upper coordinate along the edge: displays are half-open, so
    /// the point there belongs to the next display or lies off this one.
    #[must_use]
    pub const fn end(self) -> f64 {
        self.end
    }

    /// Always positive.
    #[must_use]
    pub const fn length(self) -> f64 {
        self.end - self.start
    }

    /// Without the corner at each end. At least half of it is left.
    const fn between_corners(self) -> Self {
        let corner = (self.length() * CORNER_SHARE)
            .max(MIN_CORNER)
            .min(self.length() / 4.0);
        Self {
            start: self.start + corner,
            end: self.end - corner,
            ..self
        }
    }

    /// The coordinate of `point` that [`Self::start`] and [`Self::end`] measure.
    #[must_use]
    pub const fn along(self, point: DesktopPoint) -> f64 {
        match self.side {
            FlowEdge::Left | FlowEdge::Right => point.y,
            FlowEdge::Top | FlowEdge::Bottom => point.x,
        }
    }

    /// The coordinate of `point` that [`Self::coordinate`] measures.
    #[must_use]
    pub const fn across(self, point: DesktopPoint) -> f64 {
        match self.side {
            FlowEdge::Left | FlowEdge::Right => point.x,
            FlowEdge::Top | FlowEdge::Bottom => point.y,
        }
    }
}

/// Segments are ordered by side, then by their along-edge start and
/// perpendicular coordinate.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExposedEdges {
    segments: Vec<EdgeSegment>,
    open: Vec<EdgeSegment>,
}

impl ExposedEdges {
    /// Displays without a finite position and a positive size are left out.
    #[must_use]
    pub fn from_displays(displays: &[DisplayBounds]) -> Self {
        let mut unique_displays = Vec::with_capacity(displays.len());
        for display in displays.iter().filter_map(DisplayRect::new) {
            if !unique_displays.contains(&display) {
                unique_displays.push(display);
            }
        }

        let mut segments = Vec::new();
        for (display_index, display) in unique_displays.iter().copied().enumerate() {
            for side in SIDES {
                let (coordinate, start, end) = display.side_span(side);
                let covered = unique_displays
                    .iter()
                    .copied()
                    .enumerate()
                    .filter(|(other_index, other)| {
                        *other_index != display_index && display.blocks_side(*other, side)
                    })
                    .map(|(_, other)| DisplayRect::overlap_span(other, side));

                segments.extend(exposed_intervals(start, end, covered).map(
                    |(segment_start, segment_end)| EdgeSegment {
                        side,
                        coordinate,
                        start: segment_start,
                        end: segment_end,
                    },
                ));
            }
        }
        // Before the merge: each display of a stack has corners of its own.
        let open = segments
            .iter()
            .copied()
            .map(EdgeSegment::between_corners)
            .collect();
        let mut segments = merge_collinear(segments);
        segments.sort_by(|left, right| {
            left.side
                .cmp(&right.side)
                .then_with(|| left.start.total_cmp(&right.start))
                .then_with(|| left.coordinate.total_cmp(&right.coordinate))
                .then_with(|| left.end.total_cmp(&right.end))
        });
        Self {
            segments,
            open: merge_collinear(open),
        }
    }

    /// Every exposed segment in deterministic side order.
    #[must_use]
    pub fn segments(&self) -> &[EdgeSegment] {
        &self.segments
    }

    /// The parts of [`Self::segments`] where the cursor can leave: all but the
    /// corners of each display.
    #[must_use]
    pub fn open(&self) -> &[EdgeSegment] {
        &self.open
    }

    /// Exposed segments for one side, in normalization order.
    pub fn for_side(&self, side: FlowEdge) -> impl Iterator<Item = &EdgeSegment> {
        self.segments
            .iter()
            .filter(move |segment| segment.side == side)
    }
}

/// Two displays whose sides share a coordinate (an overlap, or a stack with
/// aligned edges) expose one continuous edge there. Kept apart, the shared
/// stretch would count twice toward the side's length and skew every
/// normalized position on it.
fn merge_collinear(mut segments: Vec<EdgeSegment>) -> Vec<EdgeSegment> {
    segments.sort_by(|left, right| {
        left.side
            .cmp(&right.side)
            .then_with(|| left.coordinate.total_cmp(&right.coordinate))
            .then_with(|| left.start.total_cmp(&right.start))
    });
    let mut merged: Vec<EdgeSegment> = Vec::with_capacity(segments.len());
    for segment in segments {
        match merged.last_mut() {
            Some(last)
                if last.side == segment.side
                    && last.coordinate.total_cmp(&segment.coordinate).is_eq()
                    && segment.start <= last.end =>
            {
                last.end = last.end.max(segment.end);
            }
            _ => merged.push(segment),
        }
    }
    merged
}

fn exposed_intervals(
    start: f64,
    end: f64,
    covered: impl IntoIterator<Item = (f64, f64)>,
) -> impl Iterator<Item = (f64, f64)> {
    let mut covered: Vec<_> = covered
        .into_iter()
        .map(|(covered_start, covered_end)| (covered_start.max(start), covered_end.min(end)))
        .filter(|(covered_start, covered_end)| covered_start < covered_end)
        .collect();
    covered.sort_by(|left, right| left.0.total_cmp(&right.0));

    let mut exposed = Vec::new();
    let mut cursor = start;
    for (covered_start, covered_end) in covered {
        if covered_end <= cursor {
            continue;
        }
        if covered_start > cursor {
            exposed.push((cursor, covered_start));
        }
        cursor = cursor.max(covered_end);
        if cursor >= end {
            break;
        }
    }
    if cursor < end {
        exposed.push((cursor, end));
    }
    exposed.into_iter()
}

#[cfg(test)]
mod tests;
