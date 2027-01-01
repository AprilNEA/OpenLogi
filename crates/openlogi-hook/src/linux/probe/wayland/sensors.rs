//! What the sensors tell, without the protocol: which strips the armed edges
//! need, where the cursor is while it is on one, and when it left them all.

use openlogi_core::config::FlowEdge;

use crate::{DesktopPoint, DisplayBounds, EdgeSegment};

/// One sensor strip, over part of one side of one display.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Sensor {
    /// Index of the display in the layout the sensor was planned for.
    pub(super) output: usize,
    pub(super) side: FlowEdge,
    /// In the desktop coordinate space, as [`EdgeSegment::start`].
    pub(super) start: f64,
    pub(super) end: f64,
}

/// One edge can run along several displays, and a surface belongs to one, so each
/// display gets the part of the edge on its own side.
#[expect(
    clippy::float_cmp,
    reason = "both coordinates are whole logical pixels from the same layout, so an edge lies on a side only when they are equal"
)]
pub(super) fn plan(edges: &[EdgeSegment], outputs: &[DisplayBounds]) -> Vec<Sensor> {
    edges
        .iter()
        .flat_map(|edge| {
            outputs.iter().enumerate().filter_map(|(output, display)| {
                let (fixed, low, high) = match edge.side() {
                    FlowEdge::Left => (display.x, display.y, display.y + display.height),
                    FlowEdge::Right => (
                        display.x + display.width,
                        display.y,
                        display.y + display.height,
                    ),
                    FlowEdge::Top => (display.y, display.x, display.x + display.width),
                    FlowEdge::Bottom => (
                        display.y + display.height,
                        display.x,
                        display.x + display.width,
                    ),
                };
                let start = edge.start().max(low);
                let end = edge.end().min(high);
                (fixed == edge.coordinate() && start < end).then_some(Sensor {
                    output,
                    side: edge.side(),
                    start,
                    end,
                })
            })
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Hit {
    sensor: Sensor,
    /// As laid out when the cursor arrived.
    display: DisplayBounds,
    /// In surface-local pixels from the sensor's start.
    along: f64,
}

/// Where the cursor is among the sensors, and whether it left them all since
/// that was last taken. `Back` is a cursor that left its sensor and came back
/// to it before the departure was taken: it did leave the edge. `Off` remembers
/// the sensor the cursor was on when it left while that departure is still to
/// be reported. `Lost` is a cursor whose sensor, mouse or connection went away: it
/// may rest on an edge or not.
#[derive(Clone, Copy, Debug, Default)]
pub(super) enum Tracker {
    #[default]
    Lost,
    Off {
        from: Option<Sensor>,
    },
    On(Hit),
    Back(Hit),
}

impl Tracker {
    pub(super) fn entered(&mut self, sensor: Sensor, display: DisplayBounds, along: f64) {
        let hit = Hit {
            sensor,
            display,
            along,
        };
        *self = match *self {
            // It left that very sensor: a departure to report, or the detector
            // stays latched and the edge never fires again.
            Tracker::Off { from: Some(from) } if from == sensor => Tracker::Back(hit),
            // It stepped onto another edge without leaving them all.
            Tracker::Lost | Tracker::Off { .. } | Tracker::On(_) => Tracker::On(hit),
            Tracker::Back(_) => Tracker::Back(hit),
        };
    }

    pub(super) fn sensor(&self) -> Option<Sensor> {
        self.hit().map(|hit| hit.sensor)
    }

    pub(super) fn moved(&mut self, along: f64) {
        if let Some(hit) = self.hit_mut() {
            hit.along = along;
        }
    }

    pub(super) fn left(&mut self, sensor: Sensor) {
        if self.is_on(sensor) {
            *self = Tracker::Off { from: Some(sensor) };
        }
    }

    /// The surface of `sensor` went away under the cursor, which is no departure:
    /// the cursor may well rest on the edge. A departure it owed from before is
    /// still owed.
    pub(super) fn forgot(&mut self, sensor: Sensor) {
        *self = match *self {
            Tracker::On(_) if self.is_on(sensor) => Tracker::Lost,
            Tracker::Back(_) if self.is_on(sensor) => Tracker::Off { from: Some(sensor) },
            elsewhere => elsewhere,
        };
    }

    /// Nothing is heard of the cursor for now, which is no departure either.
    pub(super) fn reset(&mut self) {
        *self = Tracker::Lost;
    }

    pub(super) const fn is_lost(&self) -> bool {
        matches!(self, Tracker::Lost)
    }

    /// The compositor has shown every sensor the cursor could be on. Returns
    /// whether it is on none, which is a departure.
    pub(super) fn searched(&mut self) -> bool {
        let gone = self.is_lost();
        if gone {
            *self = Tracker::Off { from: None };
        }
        gone
    }

    fn is_on(&self, sensor: Sensor) -> bool {
        self.sensor() == Some(sensor)
    }

    /// Half a pixel inside the display, whichever pixel of the sensor the cursor
    /// is on. `None` while it is on none.
    pub(super) fn position(&self) -> Option<DesktopPoint> {
        let Hit {
            sensor,
            display,
            along,
        } = self.hit()?;
        let along = sensor.start + along;
        Some(match sensor.side {
            FlowEdge::Top => DesktopPoint {
                x: along,
                y: display.y + 0.5,
            },
            FlowEdge::Bottom => DesktopPoint {
                x: along,
                y: display.y + display.height - 0.5,
            },
            FlowEdge::Left => DesktopPoint {
                x: display.x + 0.5,
                y: along,
            },
            FlowEdge::Right => DesktopPoint {
                x: display.x + display.width - 0.5,
                y: along,
            },
        })
    }

    /// Whether the cursor left every sensor since the last call.
    pub(super) fn take_departure(&mut self) -> bool {
        match *self {
            Tracker::Off { from: Some(_) } => {
                *self = Tracker::Off { from: None };
                true
            }
            Tracker::Back(hit) => {
                *self = Tracker::On(hit);
                true
            }
            Tracker::Lost | Tracker::Off { .. } | Tracker::On(_) => false,
        }
    }

    fn hit(&self) -> Option<Hit> {
        match *self {
            Tracker::On(hit) | Tracker::Back(hit) => Some(hit),
            Tracker::Lost | Tracker::Off { .. } => None,
        }
    }

    fn hit_mut(&mut self) -> Option<&mut Hit> {
        match self {
            Tracker::On(hit) | Tracker::Back(hit) => Some(hit),
            Tracker::Lost | Tracker::Off { .. } => None,
        }
    }
}

/// In logical pixels, as the layer shell takes them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Margins {
    pub(super) top: i32,
    pub(super) right: i32,
    pub(super) bottom: i32,
    pub(super) left: i32,
}

/// The strip is anchored to the whole side, and the margins keep it to its span.
/// On the bottom and right sides it reaches one pixel past the display: at a
/// fractional scale a compositor parks a cursor pushed against the side there,
/// past every surface that ends with the display.
pub(super) fn margins(sensor: Sensor, display: &DisplayBounds) -> Margins {
    let (low, extent) = match sensor.side {
        FlowEdge::Top | FlowEdge::Bottom => (display.x, display.width),
        FlowEdge::Left | FlowEdge::Right => (display.y, display.height),
    };
    let before = pixels(sensor.start - low);
    let after = pixels(low + extent - sensor.end);
    match sensor.side {
        FlowEdge::Top => Margins {
            top: 0,
            right: after,
            bottom: 0,
            left: before,
        },
        FlowEdge::Bottom => Margins {
            top: 0,
            right: after,
            bottom: -1,
            left: before,
        },
        FlowEdge::Left => Margins {
            top: before,
            right: 0,
            bottom: after,
            left: 0,
        },
        FlowEdge::Right => Margins {
            top: before,
            right: -1,
            bottom: after,
            left: 0,
        },
    }
}

/// Whether the sensors built for `before` already are `plan` on `after`. The
/// displays count too: margins are measured from the display's side, which can
/// move while the exposed stretch stays.
pub(super) fn covers(
    before: &[DisplayBounds],
    sensors: impl Iterator<Item = Sensor>,
    after: &[DisplayBounds],
    plan: &[Sensor],
) -> bool {
    before == after && sensors.eq(plan.iter().copied())
}

/// Rounded up, so that a strip never covers a pixel that is not exposed.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the value is ceiled and clamped to the i32 range before the conversion"
)]
fn pixels(distance: f64) -> i32 {
    distance.max(0.0).ceil().min(f64::from(i32::MAX)) as i32
}

#[cfg(test)]
mod tests {
    use super::{Margins, Sensor, Tracker, covers, margins, plan};
    use crate::{DisplayBounds, EdgeSegment};
    use openlogi_core::config::FlowEdge;

    const A: DisplayBounds = DisplayBounds {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
    };

    /// B sits right of A, half as tall, starting 20 px lower.
    const B: DisplayBounds = DisplayBounds {
        x: 100.0,
        y: 20.0,
        width: 100.0,
        height: 50.0,
    };

    fn edge(side: FlowEdge, coordinate: f64, start: f64, end: f64) -> EdgeSegment {
        EdgeSegment::new(side, coordinate, start, end)
    }

    fn sensor(output: usize, side: FlowEdge, start: f64, end: f64) -> Sensor {
        Sensor {
            output,
            side,
            start,
            end,
        }
    }

    #[test]
    fn plan_puts_a_sensor_on_every_display_side_the_edges_lead_off() {
        assert_eq!(
            plan(
                &[
                    edge(FlowEdge::Bottom, 100.0, 0.0, 100.0),
                    edge(FlowEdge::Right, 100.0, 0.0, 20.0),
                ],
                &[A, B],
            ),
            [
                sensor(0, FlowEdge::Bottom, 0.0, 100.0),
                sensor(0, FlowEdge::Right, 0.0, 20.0),
            ]
        );
        assert_eq!(
            plan(&[edge(FlowEdge::Right, 100.0, 70.0, 100.0)], &[A, B]),
            [sensor(0, FlowEdge::Right, 70.0, 100.0)]
        );
        assert_eq!(
            plan(&[edge(FlowEdge::Right, 200.0, 20.0, 70.0)], &[A, B]),
            [sensor(1, FlowEdge::Right, 20.0, 70.0)]
        );
    }

    #[test]
    fn plan_keeps_a_sensor_to_its_edge_and_its_display() {
        // Only the middle of the side is exposed.
        assert_eq!(
            plan(&[edge(FlowEdge::Bottom, 100.0, 40.0, 60.0)], &[A]),
            [sensor(0, FlowEdge::Bottom, 40.0, 60.0)]
        );

        // An edge longer than the display stops at the display.
        assert_eq!(
            plan(&[edge(FlowEdge::Top, 0.0, -20.0, 140.0)], &[A]),
            [sensor(0, FlowEdge::Top, 0.0, 100.0)]
        );
        assert_eq!(
            plan(&[edge(FlowEdge::Bottom, 70.0, 0.0, 200.0)], &[A, B]),
            [sensor(1, FlowEdge::Bottom, 100.0, 200.0)]
        );

        // An edge on another line, or past the display, gets no sensor.
        assert!(plan(&[edge(FlowEdge::Left, 10.0, 0.0, 100.0)], &[A]).is_empty());
        assert!(plan(&[edge(FlowEdge::Left, 0.0, 150.0, 200.0)], &[A]).is_empty());
        assert!(plan(&[edge(FlowEdge::Left, 0.0, 0.0, 100.0)], &[]).is_empty());
    }

    #[test]
    fn position_is_half_a_pixel_inside_the_edge() {
        let outputs = [A, B];
        let sensors = plan(
            &[
                edge(FlowEdge::Top, 0.0, 0.0, 100.0),
                edge(FlowEdge::Top, 20.0, 100.0, 200.0),
                edge(FlowEdge::Bottom, 100.0, 0.0, 100.0),
                edge(FlowEdge::Left, 0.0, 0.0, 100.0),
                edge(FlowEdge::Right, 200.0, 20.0, 70.0),
            ],
            &outputs,
        );
        let expected = [
            (10.0, 0.5),
            (110.0, 20.5),
            (10.0, 99.5),
            (0.5, 10.0),
            (199.5, 30.0),
        ];
        for (sensor, (x, y)) in sensors.iter().zip(expected) {
            let mut tracker = Tracker::default();
            assert!(tracker.position().is_none());
            tracker.entered(*sensor, outputs[sensor.output], 10.0);
            let position = tracker.position().expect("the cursor is on the sensor");
            assert_eq!((position.x, position.y), (x, y), "on {sensor:?}");
        }

        // The coordinate is local to the sensor, not to the display's side.
        let sensors = plan(&[edge(FlowEdge::Bottom, 100.0, 40.0, 60.0)], &[A]);
        let mut tracker = Tracker::default();
        tracker.entered(sensors[0], A, 5.0);
        let position = tracker.position().expect("the cursor is on the sensor");
        assert_eq!((position.x, position.y), (45.0, 99.5));
    }

    #[test]
    fn the_cursor_departs_only_when_it_leaves_the_sensor_it_was_on() {
        let outputs = [A];
        let sensors = plan(
            &[
                edge(FlowEdge::Bottom, 100.0, 0.0, 100.0),
                edge(FlowEdge::Right, 100.0, 0.0, 100.0),
            ],
            &outputs,
        );
        let (bottom, right) = (sensors[0], sensors[1]);

        let mut tracker = Tracker::default();
        tracker.entered(bottom, A, 10.0);
        tracker.moved(20.0);
        assert!(!tracker.take_departure(), "the cursor is on an edge");
        assert_eq!(
            tracker.position().map(|position| (position.x, position.y)),
            Some((20.0, 99.5))
        );

        tracker.left(right);
        assert!(
            tracker.position().is_some() && !tracker.take_departure(),
            "leaving a sensor the cursor was not on changes nothing"
        );

        tracker.left(bottom);
        assert!(tracker.position().is_none());
        assert!(tracker.take_departure(), "the cursor left every sensor");
        assert!(!tracker.take_departure(), "the departure is reported once");

        tracker.entered(bottom, A, 30.0);
        tracker.left(bottom);
        tracker.entered(right, A, 30.0);
        assert!(
            !tracker.take_departure(),
            "a cursor that stepped onto another edge never left them all"
        );
    }

    #[test]
    fn a_sensor_gone_under_the_cursor_is_no_departure() {
        let sensors = plan(&[edge(FlowEdge::Bottom, 100.0, 0.0, 100.0)], &[A]);
        let mut tracker = Tracker::default();
        tracker.entered(sensors[0], A, 10.0);

        tracker.forgot(sensors[0]);
        assert!(tracker.position().is_none());
        assert!(
            !tracker.take_departure(),
            "the cursor may well rest where the sensor was"
        );

        // A departure from before the sensor went away is still owed.
        tracker.entered(sensors[0], A, 10.0);
        tracker.left(sensors[0]);
        tracker.entered(sensors[0], A, 10.0);
        tracker.forgot(sensors[0]);
        assert!(
            tracker.take_departure(),
            "the cursor left the edge before the sensor went"
        );
    }

    /// Otherwise the detector stays latched, and the first push against an edge
    /// after the mouse came back from a peer does nothing.
    #[test]
    fn a_lost_cursor_departs_unless_it_is_found_on_a_sensor() {
        let sensors = plan(&[edge(FlowEdge::Bottom, 100.0, 0.0, 100.0)], &[A]);
        let mut tracker = Tracker::default();

        tracker.entered(sensors[0], A, 10.0);
        tracker.reset();
        assert!(tracker.searched(), "it left while nothing was heard of it");
        assert!(!tracker.searched(), "the departure is reported once");

        tracker.entered(sensors[0], A, 10.0);
        tracker.reset();
        tracker.entered(sensors[0], A, 10.0);
        assert!(!tracker.searched(), "it rests where it was");
        assert!(tracker.position().is_some() && !tracker.take_departure());
    }

    #[test]
    fn reset_learns_the_cursor_of_a_connection_that_ended() {
        let sensors = plan(&[edge(FlowEdge::Bottom, 100.0, 0.0, 100.0)], &[A]);
        let mut tracker = Tracker::default();
        tracker.entered(sensors[0], A, 10.0);
        tracker.left(sensors[0]);

        tracker.reset();
        assert!(tracker.position().is_none());
        assert!(tracker.sensor().is_none());
        assert!(!tracker.take_departure(), "nothing is known of the cursor");
    }

    #[test]
    fn margins_keep_a_sensor_to_its_span_of_the_side() {
        let display = DisplayBounds {
            x: 5.0,
            y: 7.0,
            width: 100.0,
            height: 50.0,
        };
        let sensors = plan(&[edge(FlowEdge::Top, 7.0, 45.0, 65.0)], &[display]);
        assert_eq!(
            margins(sensors[0], &display),
            Margins {
                top: 0,
                right: 40,
                bottom: 0,
                left: 40,
            }
        );
        let sensors = plan(&[edge(FlowEdge::Left, 5.0, 10.0, 30.0)], &[display]);
        assert_eq!(
            margins(sensors[0], &display),
            Margins {
                top: 3,
                right: 0,
                bottom: 27,
                left: 0,
            }
        );
        let sensors = plan(&[edge(FlowEdge::Bottom, 57.0, 45.0, 65.0)], &[display]);
        assert_eq!(
            margins(sensors[0], &display),
            Margins {
                top: 0,
                right: 40,
                bottom: -1,
                left: 40,
            }
        );
        let sensors = plan(&[edge(FlowEdge::Right, 105.0, 10.0, 30.0)], &[display]);
        assert_eq!(
            margins(sensors[0], &display),
            Margins {
                top: 3,
                right: -1,
                bottom: 27,
                left: 0,
            }
        );
    }

    /// The hook wakes the thread per motion, but a cursor that slips off an
    /// edge and back on between two samples still left it: the detector must
    /// hear of it, or it stays latched and the edge never fires again.
    #[test]
    fn same_sensor_reentry_between_samples_rearms() {
        let sensors = plan(&[edge(FlowEdge::Bottom, 100.0, 0.0, 100.0)], &[A]);
        let mut tracker = Tracker::default();
        tracker.entered(sensors[0], A, 10.0);
        tracker.left(sensors[0]);
        tracker.entered(sensors[0], A, 12.0);

        assert_eq!(
            tracker.sensor(),
            Some(sensors[0]),
            "the cursor is on the edge"
        );
        assert!(
            tracker.take_departure(),
            "the cursor left the edge since the last take"
        );
        assert!(!tracker.take_departure(), "the departure is reported once");

        tracker.left(sensors[0]);
        tracker.entered(sensors[0], A, 14.0);
        assert!(tracker.take_departure(), "every leave is a departure");
    }

    /// A sensor keeps the same exposed stretch while its display moves under
    /// it; the strip is still misplaced, its margins being measured from the
    /// display's side.
    #[test]
    fn unchanged_exposed_span_updates_margins() {
        let moved = DisplayBounds {
            y: -20.0,
            height: 90.0,
            ..B
        };
        let edges = [edge(FlowEdge::Left, 100.0, 50.0, 100.0)];
        let before = [A, B];
        let sensors = plan(&edges, &before);
        let after = [A, moved];
        let plan_again = plan(&edges, &after);

        assert_eq!(sensors, plan_again, "the same stretch is exposed");
        assert_eq!(margins(sensors[0], &B).top, 30);
        assert_eq!(margins(sensors[0], &moved).top, 70);
        assert!(covers(&before, sensors.iter().copied(), &before, &sensors));
        assert!(!covers(
            &before,
            sensors.iter().copied(),
            &after,
            &plan_again
        ));
    }
}
