use std::cmp::Ordering;
use std::time::Duration;

use openlogi_core::config::FlowEdge;
use openlogi_hook::{DesktopPoint, EdgeSegment, ExposedEdges};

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

/// Built only through [`Default`] or [`Self::new`], so a detector never runs on
/// a NaN, infinite or negative distance or speed. A zero dwell or velocity
/// threshold permits immediate contact triggering; a zero cooldown disables
/// rate limiting.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeDetectorParams {
    edge_tolerance: f64,
    dwell_time: Duration,
    /// Desktop units per second.
    arrival_velocity_threshold: f64,
    rearm_distance: f64,
    cooldown: Duration,
}

/// Why [`EdgeDetectorParams::new`] refused a set of thresholds.
#[derive(Clone, Copy, Debug, PartialEq, thiserror::Error)]
pub enum InvalidEdgeDetectorParams {
    /// A distance or speed that is NaN, infinite or negative.
    #[error("{field} must be a finite, non-negative number, not {value}")]
    NotFiniteOrNegative {
        /// The threshold that was refused.
        field: &'static str,
        /// The refused value.
        value: f64,
    },
    /// A cursor still touching the edge already reaches such a distance, so a
    /// crossing would repeat without the cursor leaving.
    #[error("rearm distance {rearm_distance} must exceed edge tolerance {edge_tolerance}")]
    RearmWithinTolerance {
        /// The refused rearm distance.
        rearm_distance: f64,
        /// The edge tolerance it must exceed.
        edge_tolerance: f64,
    },
}

impl EdgeDetectorParams {
    /// Distances are in desktop units, the arrival velocity in desktop units per
    /// second.
    ///
    /// # Errors
    ///
    /// [`InvalidEdgeDetectorParams::NotFiniteOrNegative`] for a NaN, infinite
    /// or negative `edge_tolerance`, `arrival_velocity_threshold` or
    /// `rearm_distance`, and [`InvalidEdgeDetectorParams::RearmWithinTolerance`]
    /// when `rearm_distance` does not exceed `edge_tolerance`.
    pub fn new(
        edge_tolerance: f64,
        dwell_time: Duration,
        arrival_velocity_threshold: f64,
        rearm_distance: f64,
        cooldown: Duration,
    ) -> Result<Self, InvalidEdgeDetectorParams> {
        for (field, value) in [
            ("edge tolerance", edge_tolerance),
            ("arrival velocity threshold", arrival_velocity_threshold),
            ("rearm distance", rearm_distance),
        ] {
            if !(value.is_finite() && value >= 0.0) {
                return Err(InvalidEdgeDetectorParams::NotFiniteOrNegative { field, value });
            }
        }
        if rearm_distance <= edge_tolerance {
            return Err(InvalidEdgeDetectorParams::RearmWithinTolerance {
                rearm_distance,
                edge_tolerance,
            });
        }
        Ok(Self {
            edge_tolerance,
            dwell_time,
            arrival_velocity_threshold,
            rearm_distance,
            cooldown,
        })
    }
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
    /// `None` when the layout exposes no such side.
    #[must_use]
    pub fn crossing_at(&self, side: FlowEdge, position: DesktopPoint) -> Option<EdgeCrossing> {
        let (segment_index, _) = self
            .edges
            .segments()
            .iter()
            .enumerate()
            .filter(|(_, segment)| segment.side() == side)
            .min_by(|(_, left), (_, right)| {
                distance_to(**left, position).total_cmp(&distance_to(**right, position))
            })?;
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

    /// Consume one cursor sample and return at most one crossing.
    ///
    /// At a corner, an existing contact remains selected. A new contact chooses
    /// the side with the greater outward velocity; an exact tie uses the stable
    /// priority Left, Right, Top, Bottom.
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

        let candidates = candidates(
            &self.edges,
            position,
            self.params.edge_tolerance,
            self.armed_sides,
        );
        let preferred_segment = held.map(|contact| contact.segment_index);
        let Some(candidate) = select_candidate(&candidates, preferred_segment, velocity) else {
            self.phase = Phase::Away {
                previous: Some(sample),
            };
            return None;
        };

        let held = held.filter(|contact| contact.segment_index == candidate.segment_index);
        let contact = held.unwrap_or(Contact {
            segment_index: candidate.segment_index,
            started_at: timestamp,
            approach_velocity: velocity,
        });
        let dwell_reached = timestamp
            .checked_sub(contact.started_at)
            .is_some_and(|elapsed| elapsed >= self.params.dwell_time);
        let fast_arrival = held.is_none()
            && contact.approach_velocity.toward(candidate.side)
                >= self.params.arrival_velocity_threshold;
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
            side: candidate.side,
            t: normalized_position(&self.edges, candidate.segment_index, position),
            velocity: contact.approach_velocity,
        };
        self.phase = Phase::Latched;
        self.last_crossing = Some(timestamp);
        Some(crossing)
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

#[derive(Clone, Copy)]
struct Candidate {
    segment_index: usize,
    side: FlowEdge,
    normal_distance: f64,
}

fn candidates(
    edges: &ExposedEdges,
    position: DesktopPoint,
    tolerance: f64,
    armed_sides: ArmedSides,
) -> Vec<Candidate> {
    edges
        .segments()
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, segment)| {
            armed_sides.contains(segment.side())
                && contains_with_tolerance(*segment, position, tolerance)
        })
        .map(|(segment_index, segment)| Candidate {
            segment_index,
            side: segment.side(),
            normal_distance: (segment.across(position) - segment.coordinate()).abs(),
        })
        .collect()
}

fn select_candidate(
    candidates: &[Candidate],
    preferred_segment: Option<usize>,
    velocity: Velocity,
) -> Option<Candidate> {
    if let Some(preferred) = preferred_segment
        && let Some(candidate) = candidates
            .iter()
            .find(|candidate| candidate.segment_index == preferred)
    {
        return Some(*candidate);
    }

    candidates.iter().copied().min_by(|left, right| {
        let left_outward = velocity.toward(left.side).max(0.0);
        let right_outward = velocity.toward(right.side).max(0.0);
        match right_outward.total_cmp(&left_outward) {
            Ordering::Equal => left
                .side
                .cmp(&right.side)
                .then_with(|| left.normal_distance.total_cmp(&right.normal_distance))
                .then_with(|| left.segment_index.cmp(&right.segment_index)),
            ordering => ordering,
        }
    })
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

/// The end is excluded because the point there leads into the display that ends
/// the exposed stretch, or lies off this one.
fn contains_with_tolerance(segment: EdgeSegment, position: DesktopPoint, tolerance: f64) -> bool {
    let along = segment.along(position);
    (segment.across(position) - segment.coordinate()).abs() <= tolerance
        && along >= segment.start()
        && along < segment.end()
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
