use std::time::Duration;

use openlogi_core::config::FlowEdge;
use openlogi_hook::{DesktopPoint, EdgeSegment, ExposedEdges};

/// A diagonal throw at a corner hits the edge beside it first and slides in within
/// about this time.
const CORNER_LOOKAHEAD: Duration = Duration::from_millis(100);

/// Set of display sides enabled for Flow handoff.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ArmedSides(u8);

impl ArmedSides {
    /// No sides armed.
    pub const NONE: Self = Self(0);
    /// Every side armed.
    pub const ALL: Self = Self(0b1111);

    /// Construct a set from side values.
    #[must_use]
    pub fn from_sides(sides: impl IntoIterator<Item = FlowEdge>) -> Self {
        sides
            .into_iter()
            .fold(Self::NONE, |set, side| Self(set.0 | (1 << side as u8)))
    }

    /// Whether one side is armed.
    #[must_use]
    pub const fn contains(self, side: FlowEdge) -> bool {
        self.0 & (1 << side as u8) != 0
    }
}

/// Desktop units per second.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Velocity {
    /// Positive points right.
    pub x: f64,
    /// Positive points down.
    pub y: f64,
}

impl Velocity {
    fn toward(self, side: FlowEdge) -> f64 {
        match side {
            FlowEdge::Left => -self.x,
            FlowEdge::Right => self.x,
            FlowEdge::Top => -self.y,
            FlowEdge::Bottom => self.y,
        }
    }

    /// Whether the cursor, stopped by `open`, is about to slide into a corner. Past
    /// one there can be another display: a throw at that corner overshoots it here.
    fn slides_into_corner(self, open: EdgeSegment, position: DesktopPoint) -> bool {
        let along = match open.side() {
            FlowEdge::Left | FlowEdge::Right => self.y,
            FlowEdge::Top | FlowEdge::Bottom => self.x,
        };
        let ahead = open.along(position) + along * CORNER_LOOKAHEAD.as_secs_f64();
        !spans(open, ahead)
    }
}

/// One screen-edge crossing reported to the Flow orchestrator.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeCrossing {
    /// Exiting side.
    pub side: FlowEdge,
    /// In `0..=1` over the cumulative exposed length of this side.
    ///
    /// Disconnected segments are traversed in [`ExposedEdges::for_side`] order;
    /// physical gaps consume no range. A receiver can apply the same cumulative
    /// length rule to map this value proportionally onto its own exposed segments.
    pub t: f64,
    /// Finite-difference velocity when this approach first touched the edge.
    pub velocity: Velocity,
}

/// Fixed thresholds for edge contact, dwell, rearm, and cooldown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeDetectorParams {
    edge_tolerance: f64,
    dwell_time: Duration,
    /// Desktop units per second.
    arrival_velocity_threshold: f64,
    rearm_distance: f64,
    cooldown: Duration,
}

impl Default for EdgeDetectorParams {
    fn default() -> Self {
        Self {
            edge_tolerance: 1.0,
            dwell_time: Duration::from_millis(250),
            arrival_velocity_threshold: 900.0,
            rearm_distance: 12.0,
            cooldown: Duration::from_millis(500),
        }
    }
}

/// Timestamps are durations from any monotonic caller-owned epoch. After a
/// crossing, the detector remains latched until the cursor moves at least
/// `rearm_distance` from every armed edge; `cooldown` independently limits
/// event frequency.
pub struct EdgeDetector {
    edges: ExposedEdges,
    armed_sides: ArmedSides,
    params: EdgeDetectorParams,
    phase: Phase,
    /// For the cooldown, which outlasts the latch when the cursor leaves early.
    last_crossing: Option<Duration>,
}

#[derive(Clone, Copy)]
enum Phase {
    /// The cursor touches no armed edge. Without a previous sample the next one
    /// starts an approach, so it has no velocity.
    Away { previous: Option<TimedPosition> },
    /// The cursor touches an armed edge and has not crossed it.
    Touching {
        previous: TimedPosition,
        contact: Contact,
    },
    /// The cursor crossed and has not left the armed edges since.
    Latched,
}

impl EdgeDetector {
    /// Construct a detector for one display layout and configured side set.
    #[must_use]
    pub const fn new(
        edges: ExposedEdges,
        armed_sides: ArmedSides,
        params: EdgeDetectorParams,
    ) -> Self {
        Self {
            edges,
            armed_sides,
            params,
            phase: Phase::Away { previous: None },
            last_crossing: None,
        }
    }

    /// A prior crossing's latch and cooldown are retained so refreshing unchanged
    /// bounds cannot retrigger while the cursor remains pinned.
    pub fn set_edges(&mut self, edges: ExposedEdges) {
        self.edges = edges;
        self.forget_approach();
    }

    /// The next sample starts a new approach. For a cursor that was moved, or
    /// lost sight of.
    pub fn forget_approach(&mut self) {
        if !matches!(self.phase, Phase::Latched) {
            self.phase = Phase::Away { previous: None };
        }
    }

    /// The cursor is off every armed edge, in a session that cannot tell where.
    /// It ends the latch as a sample beyond the rearm distance does; the
    /// cooldown still applies.
    pub fn leave_edges(&mut self) {
        self.phase = Phase::Away { previous: None };
    }

    /// The crossing of a cursor that the window system itself saw leave through
    /// `side`. It has no velocity, because nothing here watched the approach.
    /// `None` when the layout exposes no such side, or when it left through a corner.
    #[must_use]
    pub fn crossing_at(&self, side: FlowEdge, position: DesktopPoint) -> Option<EdgeCrossing> {
        let (segment_index, segment) = self
            .edges
            .segments()
            .iter()
            .enumerate()
            .filter(|(_, segment)| segment.side() == side)
            .min_by(|(_, left), (_, right)| {
                distance_to(**left, position).total_cmp(&distance_to(**right, position))
            })?;
        open_part(&self.edges, *segment, position)?;
        Some(EdgeCrossing {
            side,
            t: normalized_position(&self.edges, segment_index, position),
            velocity: Velocity::default(),
        })
    }

    /// A cursor resting on an edge produces no motion, so a caller that samples on
    /// motion must also sample at this time.
    #[must_use]
    pub fn dwell_deadline(&self) -> Option<Duration> {
        let Phase::Touching { contact, .. } = self.phase else {
            return None;
        };
        let dwell = contact.started_at.saturating_add(self.params.dwell_time);
        Some(self.last_crossing.map_or(dwell, |last_crossing| {
            dwell.max(last_crossing.saturating_add(self.params.cooldown))
        }))
    }

    /// Consume one cursor sample and return at most one crossing. A cursor in a
    /// corner never crosses.
    pub fn update(&mut self, position: DesktopPoint, timestamp: Duration) -> Option<EdgeCrossing> {
        let sample = TimedPosition {
            position,
            timestamp,
        };
        let (previous, held) = match self.phase {
            Phase::Away { previous } => (previous, None),
            Phase::Touching { previous, contact } => (Some(previous), Some(contact)),
            Phase::Latched => {
                if !is_near_armed_edge(
                    &self.edges,
                    position,
                    self.params.rearm_distance,
                    self.armed_sides,
                ) {
                    self.phase = Phase::Away {
                        previous: Some(sample),
                    };
                }
                return None;
            }
        };
        let velocity = previous
            .and_then(|previous| velocity_between(previous, position, timestamp))
            .unwrap_or_default();

        let Some((segment_index, open)) = self.touched(position) else {
            self.phase = Phase::Away {
                previous: Some(sample),
            };
            return None;
        };

        let held = held.filter(|contact| contact.segment_index == segment_index);
        let contact = held.unwrap_or(Contact {
            segment_index,
            started_at: timestamp,
            approach_velocity: velocity,
        });
        let dwell_reached = timestamp
            .checked_sub(contact.started_at)
            .is_some_and(|elapsed| elapsed >= self.params.dwell_time);
        let fast_arrival = held.is_none()
            && velocity.toward(open.side()) >= self.params.arrival_velocity_threshold
            && !velocity.slides_into_corner(open, position);
        let cooldown_finished = self.last_crossing.is_none_or(|last_crossing| {
            timestamp
                .checked_sub(last_crossing)
                .is_some_and(|elapsed| elapsed >= self.params.cooldown)
        });
        if !(cooldown_finished && (fast_arrival || dwell_reached)) {
            self.phase = Phase::Touching {
                previous: sample,
                contact,
            };
            return None;
        }

        let crossing = EdgeCrossing {
            side: open.side(),
            t: normalized_position(&self.edges, segment_index, position),
            velocity: contact.approach_velocity,
        };
        self.phase = Phase::Latched;
        self.last_crossing = Some(timestamp);
        Some(crossing)
    }

    /// The armed edge that the cursor touches outside every corner, and the open
    /// part of it there. Only edges that lie within the tolerance of each other can
    /// both be touched.
    fn touched(&self, position: DesktopPoint) -> Option<(usize, EdgeSegment)> {
        let away = |segment: EdgeSegment| (segment.across(position) - segment.coordinate()).abs();
        self.edges
            .segments()
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, segment)| {
                self.armed_sides.contains(segment.side())
                    && away(*segment) <= self.params.edge_tolerance
            })
            .filter_map(|(index, segment)| {
                Some((index, open_part(&self.edges, segment, position)?))
            })
            .min_by(|(_, left), (_, right)| away(*left).total_cmp(&away(*right)))
    }
}

#[derive(Clone, Copy)]
struct TimedPosition {
    position: DesktopPoint,
    timestamp: Duration,
}

fn velocity_between(
    previous: TimedPosition,
    position: DesktopPoint,
    timestamp: Duration,
) -> Option<Velocity> {
    let seconds = timestamp.checked_sub(previous.timestamp)?.as_secs_f64();
    (seconds > 0.0).then_some(Velocity {
        x: (position.x - previous.position.x) / seconds,
        y: (position.y - previous.position.y) / seconds,
    })
}

#[derive(Clone, Copy)]
struct Contact {
    segment_index: usize,
    started_at: Duration,
    approach_velocity: Velocity,
}

fn normalized_position(edges: &ExposedEdges, segment_index: usize, position: DesktopPoint) -> f64 {
    let segment = edges.segments()[segment_index];
    let total_length: f64 = edges
        .for_side(segment.side())
        .map(|part| part.length())
        .sum();
    let preceding_length: f64 = edges.segments()[..segment_index]
        .iter()
        .filter(|part| part.side() == segment.side())
        .map(|part| part.length())
        .sum();
    let local = segment
        .along(position)
        .clamp(segment.start(), segment.end())
        - segment.start();
    ((preceding_length + local) / total_length).clamp(0.0, 1.0)
}

fn is_near_armed_edge(
    edges: &ExposedEdges,
    position: DesktopPoint,
    distance: f64,
    armed_sides: ArmedSides,
) -> bool {
    edges.segments().iter().copied().any(|segment| {
        armed_sides.contains(segment.side()) && distance_to(segment, position) < distance
    })
}

/// The part of `segment` beside `position` where the cursor can leave. `None` in a
/// corner.
fn open_part(
    edges: &ExposedEdges,
    segment: EdgeSegment,
    position: DesktopPoint,
) -> Option<EdgeSegment> {
    let along = segment.along(position);
    edges.open().iter().copied().find(|open| {
        open.side() == segment.side()
            && open.coordinate().total_cmp(&segment.coordinate()).is_eq()
            && spans(segment, along)
            && spans(*open, along)
    })
}

/// The end is excluded because the point there leads into the display that ends
/// the exposed stretch, or lies off this one.
fn spans(segment: EdgeSegment, along: f64) -> bool {
    along >= segment.start() && along < segment.end()
}

fn distance_to(segment: EdgeSegment, position: DesktopPoint) -> f64 {
    let normal = (segment.across(position) - segment.coordinate()).abs();
    let along = segment.along(position);
    let along_distance = if along < segment.start() {
        segment.start() - along
    } else if along > segment.end() {
        along - segment.end()
    } else {
        0.0
    };
    normal.hypot(along_distance)
}

#[cfg(test)]
mod tests;
