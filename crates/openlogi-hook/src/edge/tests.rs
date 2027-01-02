use super::*;

fn rect(x: f64, y: f64, width: f64, height: f64) -> DisplayBounds {
    DisplayBounds {
        x,
        y,
        width,
        height,
    }
}

fn is_left_out(x: f64, y: f64, width: f64, height: f64) -> bool {
    ExposedEdges::from_displays(&[rect(x, y, width, height)])
        .segments()
        .is_empty()
}

fn side_segments(edges: &ExposedEdges, side: FlowEdge) -> Vec<(f64, f64, f64)> {
    edges
        .for_side(side)
        .map(|segment| (segment.coordinate, segment.start, segment.end))
        .collect()
}

#[test]
fn a_display_with_invalid_geometry_has_no_edges() {
    assert!(!is_left_out(0.0, 0.0, 100.0, 100.0));
    assert!(is_left_out(0.0, 0.0, 0.0, 100.0));
    assert!(is_left_out(0.0, 0.0, -1.0, 100.0));
    assert!(is_left_out(f64::NAN, 0.0, 100.0, 100.0));
}

#[test]
fn single_display_exposes_all_four_sides() {
    let edges = ExposedEdges::from_displays(&[rect(-100.0, -50.0, 200.0, 100.0)]);

    assert_eq!(
        side_segments(&edges, FlowEdge::Left),
        vec![(-100.0, -50.0, 50.0)]
    );
    assert_eq!(
        side_segments(&edges, FlowEdge::Right),
        vec![(100.0, -50.0, 50.0)]
    );
    assert_eq!(
        side_segments(&edges, FlowEdge::Top),
        vec![(-50.0, -100.0, 100.0)]
    );
    assert_eq!(
        side_segments(&edges, FlowEdge::Bottom),
        vec![(50.0, -100.0, 100.0)]
    );
}

#[test]
fn side_by_side_displays_hide_shared_vertical_edges() {
    let edges = ExposedEdges::from_displays(&[
        rect(-100.0, 0.0, 100.0, 100.0),
        rect(0.0, 0.0, 150.0, 100.0),
    ]);

    assert_eq!(
        side_segments(&edges, FlowEdge::Left),
        vec![(-100.0, 0.0, 100.0)]
    );
    assert_eq!(
        side_segments(&edges, FlowEdge::Right),
        vec![(150.0, 0.0, 100.0)]
    );
}

#[test]
fn vertically_stacked_displays_hide_shared_horizontal_edges() {
    let edges =
        ExposedEdges::from_displays(&[rect(0.0, -80.0, 100.0, 80.0), rect(0.0, 0.0, 100.0, 120.0)]);

    assert_eq!(
        side_segments(&edges, FlowEdge::Top),
        vec![(-80.0, 0.0, 100.0)]
    );
    assert_eq!(
        side_segments(&edges, FlowEdge::Bottom),
        vec![(120.0, 0.0, 100.0)]
    );
}

#[test]
fn l_shape_keeps_only_uncovered_part_of_a_touching_edge() {
    let edges = ExposedEdges::from_displays(&[
        rect(0.0, 0.0, 100.0, 100.0),
        rect(100.0, 50.0, 100.0, 50.0),
    ]);

    assert_eq!(
        side_segments(&edges, FlowEdge::Right),
        vec![(100.0, 0.0, 50.0), (200.0, 50.0, 100.0)]
    );
    assert_eq!(
        side_segments(&edges, FlowEdge::Left),
        vec![(0.0, 0.0, 100.0)]
    );
}

#[test]
fn gap_keeps_both_facing_edges_exposed() {
    let edges = ExposedEdges::from_displays(&[
        rect(0.0, 0.0, 100.0, 100.0),
        rect(110.0, 0.0, 100.0, 100.0),
    ]);

    assert_eq!(
        side_segments(&edges, FlowEdge::Right),
        vec![(100.0, 0.0, 100.0), (210.0, 0.0, 100.0)]
    );
    assert_eq!(
        side_segments(&edges, FlowEdge::Left),
        vec![(0.0, 0.0, 100.0), (110.0, 0.0, 100.0)]
    );
}

#[test]
fn overlapping_neighbors_merge_their_covered_spans() {
    let edges = ExposedEdges::from_displays(&[
        rect(0.0, 0.0, 100.0, 200.0),
        rect(100.0, 25.0, 50.0, 75.0),
        rect(100.0, 80.0, 50.0, 70.0),
    ]);

    let primary_segments: Vec<_> = edges
        .for_side(FlowEdge::Right)
        .filter(|segment| segment.coordinate.total_cmp(&100.0).is_eq())
        .map(|segment| (segment.start, segment.end))
        .collect();
    assert_eq!(primary_segments, vec![(0.0, 25.0), (150.0, 200.0)]);
}

#[test]
fn a_display_whose_far_edges_are_not_finite_or_not_beyond_its_origin_has_no_edges() {
    assert!(is_left_out(f64::MAX, 0.0, f64::MAX, 1.0));
    assert!(is_left_out(0.0, f64::MAX, 1.0, f64::MAX));
    // A width this small vanishes when added to x, leaving no area.
    assert!(is_left_out(1e20, 0.0, 1e-3, 1.0));
}

#[test]
fn collinear_overlapping_displays_expose_one_edge_per_line() {
    let edges =
        ExposedEdges::from_displays(&[rect(0.0, 0.0, 100.0, 100.0), rect(0.0, 50.0, 100.0, 100.0)]);

    assert_eq!(
        side_segments(&edges, FlowEdge::Left),
        vec![(0.0, 0.0, 150.0)]
    );
    assert_eq!(
        side_segments(&edges, FlowEdge::Right),
        vec![(100.0, 0.0, 150.0)]
    );
}

#[test]
fn aligned_stack_exposes_one_continuous_side() {
    let edges = ExposedEdges::from_displays(&[
        rect(0.0, 0.0, 100.0, 100.0),
        rect(0.0, 100.0, 100.0, 100.0),
    ]);

    assert_eq!(
        side_segments(&edges, FlowEdge::Left),
        vec![(0.0, 0.0, 200.0)]
    );
}

#[test]
fn negative_zero_lies_on_the_same_line_as_zero() {
    let edges = ExposedEdges::from_displays(&[
        rect(-0.0, 50.0, 100.0, 100.0),
        rect(0.0, 0.0, 100.0, 100.0),
    ]);

    assert_eq!(
        side_segments(&edges, FlowEdge::Left),
        vec![(0.0, 0.0, 150.0)]
    );
}

#[test]
fn collinear_segments_with_a_gap_stay_separate() {
    let edges = ExposedEdges::from_displays(&[
        rect(0.0, 0.0, 100.0, 100.0),
        rect(0.0, 120.0, 100.0, 100.0),
    ]);

    assert_eq!(
        side_segments(&edges, FlowEdge::Left),
        vec![(0.0, 0.0, 100.0), (0.0, 120.0, 220.0)]
    );
}

#[test]
fn corners_scale_with_the_edge_between_a_minimum_and_a_quarter() {
    let middle = |length: f64| {
        let edges = ExposedEdges::from_displays(&[rect(0.0, 100.0, 500.0, length)]);
        let right = |segment: &&EdgeSegment| segment.side() == FlowEdge::Right;
        let open = edges.open().iter().find(right).unwrap();
        assert!((open.coordinate() - 500.0).abs() < 1e-9);
        (open.start(), open.end())
    };
    assert_eq!(middle(2_000.0), (200.0, 2_000.0));
    assert_eq!(middle(800.0), (148.0, 852.0));
    assert_eq!(middle(100.0), (125.0, 175.0));
}

/// A maximized window on the lower display has its close button where the two meet.
#[test]
fn each_display_of_a_stack_has_its_own_corners() {
    let edges = ExposedEdges::from_displays(&[
        rect(0.0, 0.0, 1_920.0, 1_000.0),
        rect(0.0, 1_000.0, 1_920.0, 2_000.0),
    ]);
    assert_eq!(
        side_segments(&edges, FlowEdge::Right),
        vec![(1_920.0, 0.0, 3_000.0)]
    );
    let open = edges
        .open()
        .iter()
        .filter(|segment| segment.side() == FlowEdge::Right)
        .map(|segment| (segment.start(), segment.end()));
    assert_eq!(
        open.collect::<Vec<_>>(),
        [(50.0, 950.0), (1_100.0, 2_900.0)]
    );
}
