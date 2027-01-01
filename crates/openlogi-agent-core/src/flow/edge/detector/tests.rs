use openlogi_hook::DisplayBounds;

use super::*;

fn rect(x: f64, y: f64, width: f64, height: f64) -> DisplayBounds {
    DisplayBounds {
        x,
        y,
        width,
        height,
    }
}

fn point(x: f64, y: f64) -> DesktopPoint {
    DesktopPoint { x, y }
}

fn assert_near(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-9,
        "expected {expected}, got {actual}"
    );
}

fn dwell_params() -> EdgeDetectorParams {
    EdgeDetectorParams {
        dwell_time: Duration::from_millis(100),
        arrival_velocity_threshold: 10_000.0,
        cooldown: Duration::from_millis(500),
        ..EdgeDetectorParams::default()
    }
}

#[test]
fn defaults_define_dwell_velocity_hysteresis_and_cooldown() {
    let params = EdgeDetectorParams::default();

    assert_near(params.edge_tolerance, 1.0);
    assert_eq!(params.dwell_time, Duration::from_millis(250));
    assert_near(params.arrival_velocity_threshold, 900.0);
    assert_near(params.rearm_distance, 12.0);
    assert_eq!(params.cooldown, Duration::from_millis(500));
}

#[test]
fn normalization_uses_cumulative_exposed_length_and_skips_gaps() {
    let edges = ExposedEdges::from_displays(&[
        rect(0.0, 0.0, 100.0, 100.0),
        rect(0.0, 200.0, 100.0, 100.0),
    ]);
    let mut detector = EdgeDetector::new(
        edges,
        ArmedSides::from_sides([FlowEdge::Left]),
        EdgeDetectorParams {
            arrival_velocity_threshold: 1.0,
            ..EdgeDetectorParams::default()
        },
    );

    assert!(
        detector
            .update(point(10.0, 250.0), Duration::ZERO)
            .is_none()
    );
    let crossing = detector
        .update(point(0.0, 250.0), Duration::from_millis(10))
        .expect("fast arrival should cross");

    assert_near(crossing.t, 0.75);
}

#[test]
fn unarmed_side_never_starts_a_crossing() {
    let edges = ExposedEdges::from_displays(&[rect(0.0, 0.0, 100.0, 100.0)]);
    let mut detector = EdgeDetector::new(
        edges,
        ArmedSides::from_sides([FlowEdge::Right]),
        EdgeDetectorParams {
            dwell_time: Duration::ZERO,
            ..EdgeDetectorParams::default()
        },
    );

    assert!(detector.update(point(0.0, 50.0), Duration::ZERO).is_none());
}

#[test]
fn fast_arrival_reports_side_position_and_velocity() {
    let edges = ExposedEdges::from_displays(&[rect(0.0, 0.0, 1_000.0, 1_000.0)]);
    let mut detector = EdgeDetector::new(
        edges,
        ArmedSides::from_sides([FlowEdge::Left]),
        EdgeDetectorParams {
            arrival_velocity_threshold: 900.0,
            ..EdgeDetectorParams::default()
        },
    );

    assert!(
        detector
            .update(point(10.0, 475.0), Duration::ZERO)
            .is_none()
    );
    let crossing = detector
        .update(point(0.0, 500.0), Duration::from_millis(10))
        .expect("1,000 px/s outward arrival should cross");

    assert_eq!(crossing.side, FlowEdge::Left);
    assert_near(crossing.t, 0.5);
    assert_near(crossing.velocity.x, -1_000.0);
    assert_near(crossing.velocity.y, 2_500.0);
}

#[test]
fn dwell_triggers_once_and_edge_jitter_does_not_retrigger() {
    let edges = ExposedEdges::from_displays(&[rect(0.0, 0.0, 100.0, 100.0)]);
    let mut detector = EdgeDetector::new(edges, ArmedSides::ALL, dwell_params());

    assert!(detector.update(point(0.0, 40.0), Duration::ZERO).is_none());
    assert!(
        detector
            .update(point(0.5, 40.0), Duration::from_millis(99))
            .is_none()
    );
    assert!(
        detector
            .update(point(0.0, 40.0), Duration::from_millis(100))
            .is_some()
    );
    assert!(
        detector
            .update(point(0.5, 40.0), Duration::from_millis(700))
            .is_none()
    );
    assert!(
        detector
            .update(point(0.0, 40.0), Duration::from_millis(1_500))
            .is_none()
    );
}

#[test]
fn hysteresis_and_cooldown_both_gate_a_second_approach() {
    let edges = ExposedEdges::from_displays(&[rect(0.0, 0.0, 100.0, 100.0)]);
    let mut detector = EdgeDetector::new(edges, ArmedSides::ALL, dwell_params());

    assert!(detector.update(point(0.0, 50.0), Duration::ZERO).is_none());
    assert!(
        detector
            .update(point(0.0, 50.0), Duration::from_millis(100))
            .is_some()
    );

    // Five pixels is inside the 12 px hysteresis band, so this does not re-arm.
    assert!(
        detector
            .update(point(5.0, 50.0), Duration::from_millis(150))
            .is_none()
    );
    assert!(
        detector
            .update(point(0.0, 50.0), Duration::from_millis(300))
            .is_none()
    );

    // Leaving the band re-arms, but the 500 ms cooldown still applies.
    assert!(
        detector
            .update(point(20.0, 50.0), Duration::from_millis(350))
            .is_none()
    );
    assert!(
        detector
            .update(point(0.0, 50.0), Duration::from_millis(400))
            .is_none()
    );
    assert!(
        detector
            .update(point(0.0, 50.0), Duration::from_millis(500))
            .is_none()
    );
    assert!(
        detector
            .update(point(0.0, 50.0), Duration::from_millis(600))
            .is_some()
    );
}

#[test]
fn leaving_hysteresis_band_rearms_fast_arrival() {
    let edges = ExposedEdges::from_displays(&[rect(0.0, 0.0, 100.0, 100.0)]);
    let mut detector = EdgeDetector::new(
        edges,
        ArmedSides::from_sides([FlowEdge::Right]),
        EdgeDetectorParams {
            arrival_velocity_threshold: 500.0,
            cooldown: Duration::from_millis(200),
            ..EdgeDetectorParams::default()
        },
    );

    assert!(detector.update(point(90.0, 50.0), Duration::ZERO).is_none());
    assert!(
        detector
            .update(point(100.0, 50.0), Duration::from_millis(10))
            .is_some()
    );
    assert!(
        detector
            .update(point(80.0, 50.0), Duration::from_millis(20))
            .is_none()
    );
    assert!(
        detector
            .update(point(90.0, 50.0), Duration::from_millis(210))
            .is_none()
    );
    assert!(
        detector
            .update(point(100.0, 50.0), Duration::from_millis(220))
            .is_some()
    );
}

/// A 1080p display whose right edge leads to a peer.
fn right_of_a_desktop() -> EdgeDetector {
    EdgeDetector::new(
        ExposedEdges::from_displays(&[rect(0.0, 0.0, 1920.0, 1080.0)]),
        ArmedSides::from_sides([FlowEdge::Right]),
        EdgeDetectorParams::default(),
    )
}

/// Feeds one sample every 10 ms.
fn crosses(detector: &mut EdgeDetector, path: &[(f64, f64)]) -> bool {
    path.iter().zip(0..).any(|(&(x, y), step)| {
        detector
            .update(point(x, y), Duration::from_millis(10 * step))
            .is_some()
    })
}

/// The close button of a maximized window is in the corner. Neither the throw at
/// it nor the rest before the click may hand the devices off.
#[test]
fn a_cursor_in_a_corner_never_crosses() {
    let mut throw = vec![(1_800.0, 30.0)];
    throw.extend([(1_919.0, 10.0); 60]);
    assert!(!crosses(&mut right_of_a_desktop(), &throw));

    assert!(crosses(
        &mut right_of_a_desktop(),
        &[(1_800.0, 560.0), (1_919.0, 540.0)]
    ));
    let detector = right_of_a_desktop();
    let left_at = |y| detector.crossing_at(FlowEdge::Right, point(1_919.0, y));
    assert!(left_at(10.0).is_none(), "the window system saw it there");
    assert!(left_at(540.0).is_some());
}

/// The lower of two stacked displays has its close button beside the upper one, in
/// the middle of the edge that they share.
#[test]
fn a_cursor_in_a_corner_between_two_displays_never_crosses() {
    let detector = || {
        EdgeDetector::new(
            ExposedEdges::from_displays(&[
                rect(0.0, 0.0, 1920.0, 1080.0),
                rect(0.0, 1080.0, 1920.0, 1080.0),
            ]),
            ArmedSides::from_sides([FlowEdge::Right]),
            EdgeDetectorParams::default(),
        )
    };
    let mut throw = vec![(1_800.0, 1_110.0)];
    throw.extend([(1_919.0, 1_090.0); 60]);
    assert!(!crosses(&mut detector(), &throw));
    let left_at = |y| detector().crossing_at(FlowEdge::Right, point(1_919.0, y));
    assert!(left_at(1_090.0).is_none());

    // From the upper display, and fast enough to overshoot the corner.
    assert!(!crosses(
        &mut detector(),
        &[(1_800.0, 960.0), (1_919.0, 990.0), (1_919.0, 1_050.0)]
    ));
    assert!(crosses(
        &mut detector(),
        &[(1_800.0, 1_620.0), (1_919.0, 1_600.0)]
    ));
}

/// Such a throw is stopped by the edge first and goes on along it.
#[test]
fn a_throw_that_slides_into_a_corner_does_not_cross() {
    let diagonal = [(1_800.0, 180.0), (1_919.0, 120.0), (1_919.0, 60.0)];
    assert!(!crosses(&mut right_of_a_desktop(), &diagonal));

    let straight = [(1_800.0, 122.0), (1_919.0, 120.0)];
    assert!(crosses(&mut right_of_a_desktop(), &straight));

    let mut stops_short = diagonal[..2].to_vec();
    stops_short.extend([(1_919.0, 120.0); 30]);
    assert!(
        crosses(&mut right_of_a_desktop(), &stops_short),
        "it dwells"
    );
}

#[test]
fn geometry_replacement_discards_in_progress_dwell() {
    let display = rect(0.0, 0.0, 100.0, 100.0);
    let mut detector = EdgeDetector::new(
        ExposedEdges::from_displays(&[display]),
        ArmedSides::ALL,
        dwell_params(),
    );

    assert!(detector.update(point(0.0, 50.0), Duration::ZERO).is_none());
    detector.set_edges(ExposedEdges::from_displays(&[display]));
    assert!(
        detector
            .update(point(0.0, 50.0), Duration::from_millis(100))
            .is_none()
    );
    assert!(
        detector
            .update(point(0.0, 50.0), Duration::from_millis(200))
            .is_some()
    );
}

#[test]
fn geometry_replacement_preserves_crossing_latch_until_rearm() {
    let display = rect(0.0, 0.0, 100.0, 100.0);
    let mut detector = EdgeDetector::new(
        ExposedEdges::from_displays(&[display]),
        ArmedSides::ALL,
        dwell_params(),
    );

    assert!(detector.update(point(0.0, 50.0), Duration::ZERO).is_none());
    assert!(
        detector
            .update(point(0.0, 50.0), Duration::from_millis(100))
            .is_some()
    );
    detector.set_edges(ExposedEdges::from_displays(&[display]));
    assert!(
        detector
            .update(point(0.0, 50.0), Duration::from_millis(700))
            .is_none()
    );

    assert!(
        detector
            .update(point(20.0, 50.0), Duration::from_millis(750))
            .is_none()
    );
    assert!(
        detector
            .update(point(0.0, 50.0), Duration::from_millis(800))
            .is_none()
    );
    assert!(
        detector
            .update(point(0.0, 50.0), Duration::from_millis(900))
            .is_some()
    );
}

#[test]
fn leaving_the_edges_ends_the_latch_but_not_the_cooldown() {
    let edges = ExposedEdges::from_displays(&[rect(0.0, 0.0, 100.0, 100.0)]);
    let mut detector = EdgeDetector::new(edges, ArmedSides::ALL, dwell_params());
    let at_edge = |detector: &mut EdgeDetector, ms| {
        detector
            .update(point(0.0, 50.0), Duration::from_millis(ms))
            .is_some()
    };
    assert!(!at_edge(&mut detector, 0));
    assert!(at_edge(&mut detector, 100));

    detector.forget_approach();
    assert!(!at_edge(&mut detector, 700));
    assert!(!at_edge(&mut detector, 900), "it never left the edge");

    detector.leave_edges();
    assert!(!at_edge(&mut detector, 1_000));
    assert!(at_edge(&mut detector, 1_100), "it left and dwelt again");
    detector.leave_edges();
    assert!(!at_edge(&mut detector, 1_200));
    assert!(!at_edge(&mut detector, 1_400), "the cooldown goes on");
    assert!(at_edge(&mut detector, 1_600));
}

#[test]
fn collinear_overlap_normalizes_over_the_outer_boundary() {
    let edges =
        ExposedEdges::from_displays(&[rect(0.0, 0.0, 100.0, 100.0), rect(0.0, 50.0, 100.0, 100.0)]);
    let mut detector = EdgeDetector::new(
        edges,
        ArmedSides::from_sides([FlowEdge::Left]),
        EdgeDetectorParams {
            arrival_velocity_threshold: 1.0,
            ..EdgeDetectorParams::default()
        },
    );

    assert!(detector.update(point(10.0, 75.0), Duration::ZERO).is_none());
    let crossing = detector
        .update(point(0.0, 75.0), Duration::from_millis(10))
        .expect("fast arrival should cross");

    // The left boundary is [0, 150]; y = 75 is its midpoint.
    assert_near(crossing.t, 0.5);
}

#[test]
fn a_clock_step_back_neither_counts_as_dwell_nor_panics() {
    let edges = ExposedEdges::from_displays(&[rect(0.0, 0.0, 100.0, 100.0)]);
    let mut detector = EdgeDetector::new(
        edges,
        ArmedSides::from_sides([FlowEdge::Left]),
        dwell_params(),
    );

    assert!(
        detector
            .update(point(0.0, 50.0), Duration::from_millis(500))
            .is_none()
    );
    // Earlier than the contact's start: no elapsed time, so no dwell.
    assert!(
        detector
            .update(point(0.0, 50.0), Duration::from_millis(100))
            .is_none()
    );
    // The contact keeps its original start and dwells from there.
    assert!(
        detector
            .update(point(0.0, 50.0), Duration::from_millis(600))
            .is_some()
    );
}

/// A right edge exposed only above a second display: a fast approach where they
/// meet leads into that display, while one at the middle of the edge crosses.
#[test]
fn the_point_where_an_exposed_edge_meets_a_display_does_not_cross() {
    let edges = ExposedEdges::from_displays(&[
        rect(0.0, 0.0, 100.0, 100.0),
        rect(100.0, 50.0, 100.0, 50.0),
    ]);
    let detector = || {
        EdgeDetector::new(
            edges.clone(),
            ArmedSides::from_sides([FlowEdge::Right]),
            EdgeDetectorParams::default(),
        )
    };

    let mut shared_row = detector();
    assert!(
        shared_row
            .update(point(89.0, 50.0), Duration::ZERO)
            .is_none()
    );
    assert!(
        shared_row
            .update(point(99.0, 50.0), Duration::from_millis(10))
            .is_none(),
        "y = 50 belongs to the second display"
    );

    let mut middle = detector();
    assert!(middle.update(point(89.0, 25.0), Duration::ZERO).is_none());
    let crossing = middle
        .update(point(99.0, 25.0), Duration::from_millis(10))
        .expect("the exposed part of the edge crosses");
    assert_eq!(crossing.side, FlowEdge::Right);
}

#[test]
fn dwell_deadline_names_when_a_resting_cursor_can_cross() {
    let edges = ExposedEdges::from_displays(&[rect(0.0, 0.0, 100.0, 100.0)]);
    let mut detector = EdgeDetector::new(edges, ArmedSides::ALL, dwell_params());
    assert_eq!(detector.dwell_deadline(), None, "no contact yet");

    assert!(detector.update(point(0.0, 50.0), Duration::ZERO).is_none());
    assert_eq!(detector.dwell_deadline(), Some(Duration::from_millis(100)));
    assert!(
        detector
            .update(point(0.0, 50.0), Duration::from_millis(100))
            .is_some()
    );
    assert_eq!(detector.dwell_deadline(), None, "latched");

    // Re-armed and back on the edge at 350 ms: the dwell ends at 450 ms, but
    // the cooldown from the crossing at 100 ms runs to 600 ms.
    assert!(
        detector
            .update(point(20.0, 50.0), Duration::from_millis(300))
            .is_none()
    );
    assert!(
        detector
            .update(point(0.0, 50.0), Duration::from_millis(350))
            .is_none()
    );
    assert_eq!(detector.dwell_deadline(), Some(Duration::from_millis(600)));
    assert!(
        detector
            .update(point(0.0, 50.0), Duration::from_millis(600))
            .is_some()
    );
}
