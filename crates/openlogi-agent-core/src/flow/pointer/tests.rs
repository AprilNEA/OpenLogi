use std::time::{Duration, Instant};

use openlogi_core::config::FlowEdge;
use openlogi_flow::generated as proto;
use openlogi_hook::{
    DesktopPoint, DisplayBounds, EdgeSegment, ExposedEdges, PointerProbe, PointerState, Sighting,
};
use tokio::sync::{mpsc, watch};

use super::{
    GEOMETRY_REFRESH, PointerLoop, PointerSettings, PointerThread, PointerWaker, entry_position,
};
use crate::flow::edge::{ArmedSides, EdgeCrossing, EntrySpot};
use crate::flow::handoff::LATE_ARRIVAL;
use crate::flow::test_support::FakeSession;

const ONE_DISPLAY: &[(f64, f64, f64, f64)] = &[(0.0, 0.0, 100.0, 100.0)];

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

fn pointer_loop(fake: &FakeSession) -> PointerLoop {
    PointerLoop::new(Box::new(fake.clone()), Duration::ZERO)
}

/// The receiver tells whether the session sees the edges.
fn spawn(
    fake: &FakeSession,
    crossings: mpsc::Sender<EdgeCrossing>,
) -> (PointerThread, watch::Receiver<bool>) {
    let fake = fake.clone();
    let (sees_edges, seen) = watch::channel(false);
    let connect = move |_: PointerWaker| Some(Box::new(fake) as Box<dyn PointerProbe>);
    let thread = PointerThread::spawn_with(connect, crossings, sees_edges)
        .expect("spawn the pointer thread");
    (thread, seen)
}

fn entry(side: proto::Side, t: f64) -> EntrySpot {
    EntrySpot::try_from(&proto::EntryPoint {
        side: side.into(),
        t,
        ..Default::default()
    })
    .unwrap()
}

fn right_edge(require_modifier: bool) -> PointerSettings {
    PointerSettings {
        sides: ArmedSides::from_sides([FlowEdge::Right]),
        require_modifier,
    }
}

fn assert_point(point: Option<DesktopPoint>, x: f64, y: f64) {
    let point = point.expect("the entry lands on an edge");
    assert!(
        (point.x - x).abs() < 1e-9 && (point.y - y).abs() < 1e-9,
        "expected ({x}, {y}), got ({}, {})",
        point.x,
        point.y
    );
}

#[test]
fn entry_lands_inside_the_display_at_the_cumulative_position() {
    // B sits right of A and covers part of A's right edge.
    let edges = ExposedEdges::from_displays(&[
        DisplayBounds {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        },
        DisplayBounds {
            x: 100.0,
            y: 20.0,
            width: 100.0,
            height: 50.0,
        },
    ]);
    // Right side: A 0..20 at x=100, B 20..70 at x=200, A 70..100 at x=100.
    assert_point(
        entry_position(&edges, &entry(proto::Side::Right, 0.1)),
        98.0,
        10.0,
    );
    assert_point(
        entry_position(&edges, &entry(proto::Side::Right, 0.5)),
        198.0,
        50.0,
    );
    assert_point(
        entry_position(&edges, &entry(proto::Side::Right, 1.0)),
        98.0,
        98.0,
    );
    assert_point(
        entry_position(&edges, &entry(proto::Side::Left, 0.5)),
        2.0,
        50.0,
    );
    // Top: A 0..100 at y=0, B 100..200 at y=20.
    assert_point(
        entry_position(&edges, &entry(proto::Side::Top, 0.75)),
        150.0,
        22.0,
    );
    assert_point(
        entry_position(&edges, &entry(proto::Side::Bottom, 0.0)),
        2.0,
        98.0,
    );

    assert!(entry_position(&ExposedEdges::default(), &entry(proto::Side::Left, 0.5)).is_none());
}

#[test]
fn a_required_modifier_gates_crossings_and_releasing_it_forgets_the_approach() {
    let fake = FakeSession::with_displays(ONE_DISPLAY);
    let mut state = pointer_loop(&fake);
    assert!(state.sample(ms(1)).is_none(), "nothing is armed yet");
    state.configure(right_edge(true));

    fake.at(50.0, 50.0, true);
    assert!(state.sample(ms(0)).is_none());
    fake.at(99.5, 50.0, false);
    assert!(state.sample(ms(10)).is_none(), "Control is not held");
    fake.at(99.5, 50.0, true);
    assert!(
        state.sample(ms(20)).is_none(),
        "the approach before the release is forgotten"
    );

    fake.at(50.0, 50.0, true);
    assert!(state.sample(ms(30)).is_none());
    fake.at(99.5, 50.0, true);
    let crossing = state
        .sample(ms(40))
        .expect("a fast approach with Control held");
    assert_eq!(crossing.side, FlowEdge::Right);
    assert!((crossing.t - 0.5).abs() < 1e-9);
}

#[test]
fn refresh_replaces_the_edges_only_when_the_layout_changed() {
    let fake = FakeSession::with_displays(ONE_DISPLAY);
    let mut state = pointer_loop(&fake);
    let original = state.edges.clone();

    fake.set_displays(&[(0.0, 0.0, 200.0, 100.0)]);
    state.refresh(GEOMETRY_REFRESH.saturating_sub(ms(1)));
    assert_eq!(state.edges, original, "the refresh is not due yet");

    state.refresh(GEOMETRY_REFRESH);
    assert_ne!(state.edges, original);
    assert_eq!(state.next_refresh(), GEOMETRY_REFRESH * 2);
    let wider = state.edges.clone();

    fake.set_displays(&[]);
    state.refresh(GEOMETRY_REFRESH * 2);
    assert_eq!(state.edges, wider, "an empty answer keeps the last layout");

    state.configure(right_edge(false));
    fake.at(150.0, 50.0, false);
    assert!(state.sample(GEOMETRY_REFRESH * 2).is_none());
    fake.at(199.5, 50.0, false);
    let crossing = state
        .sample(GEOMETRY_REFRESH * 2 + ms(10))
        .expect("the new right edge is armed");
    assert_eq!(crossing.side, FlowEdge::Right);
}

#[test]
fn place_moves_the_cursor_to_the_entry_point() {
    let fake = FakeSession::with_displays(ONE_DISPLAY);
    let mut state = pointer_loop(&fake);
    state.place(&entry(proto::Side::Left, 0.5), ms(0));
    assert_eq!(fake.warps(), [(2.0, 50.0)]);
}

fn desktop_between_two_peers() -> (FakeSession, PointerLoop) {
    let fake = FakeSession::with_displays(&[(0.0, 0.0, 1920.0, 1080.0)]);
    let mut state = pointer_loop(&fake);
    state.configure(right_edge(false));
    state.place(&entry(proto::Side::Left, 0.5), ms(0));
    // Windows and X11 round to whole pixels.
    fake.at(2.0, 540.5, false);
    (fake, state)
}

/// A mouse that reconnects sends what it gathered meanwhile at once, up to
/// several thousand pixels. Here it would reach the other edge, and the peer
/// behind it.
#[test]
fn the_burst_of_a_reconnecting_mouse_stays_near_the_entry_point() {
    let (fake, mut state) = desktop_between_two_peers();
    assert!(state.sample(ms(0)).is_none(), "the mouse is on its way");

    let mut at = 2_000;
    for (x, y) in [(1_402.0, 540.0), (1_919.0, 700.0)] {
        fake.at(x, y, false);
        assert!(state.sample(ms(at)).is_none());
        let (x, y) = *fake.warps().last().expect("the cursor was held back");
        let reach = (x - 2.0).hypot(y - 540.0);
        assert!((reach - 300.0).abs() < 1e-6, "({x}, {y})");
        fake.at(x, y, false);
        at += 8;
    }
    assert_eq!(fake.warps().len(), 3, "placed once, held back twice");
}

/// A wake for motion can come before the desktop has moved the cursor.
#[test]
fn a_burst_that_shows_only_when_the_hold_ends_is_held_back() {
    let (fake, mut state) = desktop_between_two_peers();
    // The wake at 2048 ms still sees the cursor where it was.
    for (x, at) in [(60.0, 2_000), (60.0, 2_048), (1_919.0, 2_098)] {
        let hold_ends = state.next_sample().unwrap_or(Duration::MAX);
        assert!(hold_ends > ms(at), "the hold outlasts the read at {at} ms");
        fake.at(x, 540.0, false);
        assert!(state.sample(ms(at)).is_none());
    }
    assert_eq!(fake.warps().len(), 2, "placed once, held back once");
    let (x, _) = fake.warps()[1];
    assert!((x - 590.0).abs() < 1e-6, "{x}");
}

/// The hand of a user in a hurry moves on right after the arrival. So does one
/// whose mouse is only listed later: nothing places the cursor again.
#[test]
fn a_hand_that_moves_on_after_an_arrival_is_not_held_back() {
    let (fake, mut state) = desktop_between_two_peers();
    // The sample that ends the hold comes 10 ms late.
    for (x, at) in [
        (60.0, 2_000),
        (200.0, 2_030),
        (350.0, 2_060),
        (650.0, 2_110),
        (1_100.0, 2_140),
    ] {
        fake.at(x, 540.0, false);
        assert!(state.sample(ms(at)).is_none());
    }
    assert_eq!(fake.warps().len(), 1, "only placed");

    fake.at(1_919.0, 540.0, false);
    let crossing = state
        .sample(ms(2_500))
        .expect("it crosses to the next peer");
    assert_eq!(crossing.side, FlowEdge::Right);
}

/// Between two displays that are out of line, the way from the entry point can
/// lead over no display at all.
#[test]
fn a_burst_across_displays_never_leaves_them() {
    let fake =
        FakeSession::with_displays(&[(0.0, 0.0, 200.0, 1_000.0), (200.0, 900.0, 1_000.0, 1_000.0)]);
    let mut state = pointer_loop(&fake);
    state.place(&entry(proto::Side::Left, 0.25), ms(0));
    fake.at(1_100.0, 910.0, false);
    assert!(state.sample(ms(10)).is_none());
    assert_eq!(fake.warps(), [(2.0, 475.0), (2.0, 475.0)]);
}

/// The hold ends by itself: nothing tells this computer that the cursor rests.
#[test]
fn a_cursor_that_stops_at_an_edge_while_it_is_held_back_still_crosses() {
    let (fake, mut state) = desktop_between_two_peers();
    state.configure(PointerSettings {
        sides: ArmedSides::from_sides([FlowEdge::Left]),
        require_modifier: false,
    });
    fake.at(0.0, 540.0, false);
    assert!(state.sample(ms(2_000)).is_none());
    assert_eq!(state.next_sample(), Some(ms(2_100)), "the hold ends");
    assert!(state.sample(ms(2_100)).is_none());
    assert_eq!(state.next_sample(), Some(ms(2_350)), "the dwell ends");
    let crossing = state.sample(ms(2_350)).expect("it goes back");
    assert_eq!(crossing.side, FlowEdge::Left);
}

/// The last pixel of a display touches its right or bottom edge, and the cursor
/// waits only one pixel before it.
#[test]
fn the_shortest_move_back_to_the_entry_edge_crosses() {
    for (side, edge, last_pixel) in [
        (proto::Side::Right, FlowEdge::Right, (1_919.0, 540.0)),
        (proto::Side::Bottom, FlowEdge::Bottom, (960.0, 1_079.0)),
    ] {
        let fake = FakeSession::with_displays(&[(0.0, 0.0, 1_920.0, 1_080.0)]);
        let mut state = pointer_loop(&fake);
        state.configure(PointerSettings {
            sides: ArmedSides::ALL,
            require_modifier: false,
        });
        state.place(&entry(side, 0.5), ms(0));
        let (x, y) = last_pixel;
        fake.at(x, y, false);
        for at in [1_000, 1_100] {
            assert!(state.sample(ms(at)).is_none());
        }
        let crossing = state.sample(ms(1_350)).expect("it goes back");
        assert_eq!(crossing.side, edge);
    }
}

/// The crossing that took the mouse away must not block the way back.
#[test]
fn a_mouse_that_came_back_can_leave_again_at_once() {
    let fake = FakeSession::with_displays(&[(0.0, 0.0, 1_920.0, 1_080.0)]);
    let mut state = pointer_loop(&fake);
    state.configure(right_edge(false));
    fake.at(1_919.0, 540.0, false);
    assert!(state.sample(ms(0)).is_none());
    assert!(state.sample(ms(250)).is_some(), "it left");

    state.place(&entry(proto::Side::Right, 0.5), ms(0));
    for at in [2_000, 2_100] {
        assert!(state.sample(ms(at)).is_none());
    }
    assert!(state.sample(ms(2_350)).is_some(), "it leaves again");
}

/// The peer cancelled, or the mouse got lost on the way.
#[test]
fn another_mouse_is_not_held_back_once_the_arrival_is_given_up() {
    for (at, warps) in [(LATE_ARRIVAL.saturating_sub(ms(1)), 2), (LATE_ARRIVAL, 1)] {
        let (fake, mut state) = desktop_between_two_peers();
        fake.at(1_500.0, 540.0, false);
        assert!(state.sample(at).is_none());
        assert_eq!(fake.warps().len(), warps, "{at:?}");
    }
}

/// A Bluetooth mouse takes seconds to connect, and a display can go meanwhile.
#[test]
fn a_burst_after_the_entry_display_is_gone_is_left_alone() {
    let fake = FakeSession::with_displays(&[(0.0, 0.0, 1_000.0, 1_000.0)]);
    let mut state = pointer_loop(&fake);
    state.place(&entry(proto::Side::Left, 0.5), ms(0));
    fake.set_displays(&[(1_000.0, 0.0, 1_000.0, 1_000.0)]);
    fake.at(1_900.0, 500.0, false);
    assert!(state.sample(ms(10)).is_none());
    assert_eq!(fake.warps().len(), 1, "only placed");
}

/// An arrival at a corner must not touch the neighboring edge: sliding along
/// it would start a dwell and send the devices on to another peer.
#[test]
fn a_corner_arrival_does_not_touch_the_neighboring_edge() {
    let fake = FakeSession::with_displays(ONE_DISPLAY);
    let mut state = pointer_loop(&fake);
    state.configure(PointerSettings {
        sides: ArmedSides::from_sides([FlowEdge::Top, FlowEdge::Bottom]),
        require_modifier: false,
    });

    for (t, start) in [(0.0, ms(0)), (1.0, ms(1_000))] {
        state.place(&entry(proto::Side::Left, t), ms(0));
        let (x, y) = *fake.warps().last().expect("the cursor was placed");
        fake.at(x, y, false);
        assert!(state.sample(start).is_none());
        // The user moves along the entry edge, parallel to the neighbor.
        for (moved, later) in [(5.0, 0), (6.0, 60), (7.0, 360)] {
            fake.at(x + moved, y, false);
            assert!(
                state.sample(start + ms(later)).is_none(),
                "an arrival at t = {t} landed on a neighboring edge at ({x}, {y})"
            );
        }
    }
}

#[test]
fn the_thread_reports_a_dwell_crossing_and_stops_on_request() {
    let fake = FakeSession::with_displays(ONE_DISPLAY);
    fake.at(99.5, 50.0, false);
    let (sender, mut crossings) = mpsc::channel(1);
    let (thread, _) = spawn(&fake, sender);
    thread.configure(right_edge(false));
    let waker = thread.waker();

    let started = Instant::now();
    let crossing = loop {
        waker.moved();
        if let Ok(crossing) = crossings.try_recv() {
            break crossing;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "no crossing after a 250 ms dwell"
        );
        std::thread::sleep(ms(20));
    };
    assert_eq!(crossing.side, FlowEdge::Right);

    thread.place(entry(proto::Side::Left, 0.5));
    thread.stop();
    assert_eq!(
        fake.warps(),
        [(2.0, 50.0)],
        "commands sent before stop run first"
    );
}

/// A slow approach that stops on the edge sends no more motion, so the
/// thread itself must look again once the dwell is due.
#[test]
fn a_cursor_resting_on_the_edge_crosses_after_one_wake() {
    let fake = FakeSession::with_displays(ONE_DISPLAY);
    fake.at(99.5, 50.0, false);
    let (sender, mut crossings) = mpsc::channel(1);
    let (thread, _) = spawn(&fake, sender);
    thread.configure(right_edge(false));
    // Let the thread take the settings before the one motion it sees.
    std::thread::sleep(ms(100));
    thread.waker().moved();

    let started = Instant::now();
    let crossing = loop {
        if let Ok(crossing) = crossings.try_recv() {
            break crossing;
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "no crossing after a 250 ms dwell without further motion"
        );
        std::thread::sleep(ms(10));
    };
    assert_eq!(crossing.side, FlowEdge::Right);
    thread.stop();
}

/// The hook reports motion before the desktop applies it, so the read that
/// motion wakes can still see the old position. The thread must read again
/// once the motion stops, or a cursor that stops on the edge never crosses.
#[test]
fn the_thread_reads_again_after_motion_stops() {
    let fake = FakeSession::with_displays(ONE_DISPLAY);
    fake.at(50.0, 50.0, false);
    let (sender, mut crossings) = mpsc::channel(1);
    let (thread, _) = spawn(&fake, sender);
    thread.configure(right_edge(false));
    // Let the thread take the settings before the one motion it sees.
    std::thread::sleep(ms(100));
    fake.update(|state| state.catch_up = Some((99.5, 50.0)));
    thread.waker().moved();

    let started = Instant::now();
    let crossing = loop {
        if let Ok(crossing) = crossings.try_recv() {
            break crossing;
        }
        assert!(
            started.elapsed() < GEOMETRY_REFRESH,
            "no crossing after the last motion landed on the edge"
        );
        std::thread::sleep(ms(10));
    };
    assert_eq!(crossing.side, FlowEdge::Right);
    thread.stop();
}

/// A locked screen or a missing companion can end, so the thread keeps asking.
#[tokio::test]
async fn the_thread_tells_when_the_session_starts_and_stops_showing_its_edges() {
    let fake = FakeSession::default();
    let (sender, _crossings) = mpsc::channel(1);
    let (thread, mut seen) = spawn(&fake, sender);
    for displays in [&[][..], ONE_DISPLAY, &[]] {
        fake.set_displays(displays);
        tokio::time::timeout(GEOMETRY_REFRESH * 3, seen.changed())
            .await
            .expect("the thread tells in time")
            .expect("the thread runs");
        assert_eq!(*seen.borrow_and_update(), !displays.is_empty());
    }
    thread.stop();
}

#[tokio::test]
async fn a_thread_without_a_pointer_exits_and_ignores_commands() {
    let (sender, mut crossings) = mpsc::channel(1);
    let (sees_edges, mut seen) = watch::channel(false);
    let thread =
        PointerThread::spawn_with(|_| None, sender, sees_edges).expect("spawn the pointer thread");
    tokio::time::timeout(Duration::from_secs(5), seen.changed())
        .await
        .expect("the thread answers in time")
        .expect("the answer comes before the thread ends");
    assert!(!*seen.borrow_and_update());
    let ended = tokio::time::timeout(Duration::from_secs(5), crossings.recv())
        .await
        .expect("the thread ends in time");
    assert!(ended.is_none());
    thread.configure(right_edge(false));
    thread.waker().moved();
    thread.stop();
}

fn segments(state: &PointerLoop, side: FlowEdge) -> Vec<EdgeSegment> {
    state.edges.for_side(side).copied().collect()
}

#[test]
fn the_session_is_told_which_edges_to_watch() {
    let fake = FakeSession::with_displays(ONE_DISPLAY);
    let mut state = pointer_loop(&fake);
    let armed = || fake.0.lock().unwrap().armed.clone();
    assert!(armed().is_empty(), "no peer is connected yet");

    state.configure(right_edge(false));
    assert_eq!(armed(), segments(&state, FlowEdge::Right));
    assert_eq!(armed().len(), 1);

    fake.set_displays(&[(0.0, 0.0, 200.0, 50.0)]);
    state.refresh(GEOMETRY_REFRESH);
    assert!((armed()[0].coordinate() - 200.0).abs() < 1e-9);

    state.configure(PointerSettings::default());
    assert!(armed().is_empty(), "the peer is gone");
}

/// Where a compositor shows the cursor only on the armed edges, a cursor that
/// stays there must not cross again, and one that left and came back must.
#[test]
fn a_cursor_seen_only_on_the_edges_crosses_again_after_it_left_them() {
    let fake = FakeSession::with_displays(ONE_DISPLAY);
    let mut state = pointer_loop(&fake);
    state.configure(right_edge(false));
    fake.at(99.5, 50.0, false);

    assert!(state.sample(ms(0)).is_none());
    assert!(state.sample(ms(250)).is_some(), "it dwelt on the edge");
    assert!(state.sample(ms(1_000)).is_none(), "it never left the edge");
    fake.update(|state| state.sighting = Some(Sighting::OffEdges));
    assert!(state.sample(ms(1_100)).is_none());
    assert!(state.sample(ms(1_200)).is_none(), "it has to dwell again");
    assert!(state.sample(ms(1_450)).is_some());
}

/// A session that did not answer says nothing about where the cursor was.
#[test]
fn a_silent_session_ends_the_dwell_but_does_not_allow_another_crossing() {
    let fake = FakeSession::with_displays(ONE_DISPLAY);
    let mut state = pointer_loop(&fake);
    state.configure(right_edge(false));
    fake.at(99.5, 50.0, false);

    assert!(state.sample(ms(0)).is_none());
    fake.update(|state| state.silent = true);
    assert!(state.sample(ms(250)).is_none());
    assert_eq!(state.next_sample(), None);
    fake.update(|state| state.silent = false);
    assert!(state.sample(ms(300)).is_none(), "the dwell starts over");
    assert!(state.sample(ms(550)).is_some());

    fake.update(|state| state.silent = true);
    assert!(state.sample(ms(1_200)).is_none());
    fake.update(|state| state.silent = false);
    assert!(state.sample(ms(1_300)).is_none());
    assert!(state.sample(ms(1_700)).is_none(), "it never left the edge");
}

#[test]
fn a_crossing_the_window_system_decided_on_needs_no_dwell() {
    // B sits right of A and covers part of A's right edge, so the right side is
    // A 0..20, B 20..70, A 70..100.
    let fake = FakeSession::with_displays(&[(0.0, 0.0, 100.0, 100.0), (100.0, 20.0, 100.0, 50.0)]);
    let mut state = pointer_loop(&fake);
    state.configure(right_edge(false));
    let crossed = |x, y| {
        let state = PointerState {
            position: DesktopPoint { x, y },
            modifiers: None,
        };
        let side = FlowEdge::Right;
        fake.update(|fake| fake.sighting = Some(Sighting::Crossed { side, state }));
    };

    crossed(199.0, 45.0);
    let crossing = state.sample(ms(0)).expect("it left through B");
    assert_eq!(crossing.side, FlowEdge::Right);
    assert!((crossing.t - 0.45).abs() < 1e-9, "{crossing:?}");
    crossed(99.0, 85.0);
    let crossing = state.sample(ms(1)).expect("it left through A");
    assert!((crossing.t - 0.85).abs() < 1e-9, "{crossing:?}");

    state.configure(right_edge(true));
    crossed(199.0, 45.0);
    assert!(
        state.sample(ms(2)).is_none(),
        "nobody knows whether Control is held"
    );
}

/// The layout can be older than the arrival, as right after an unlock.
#[test]
fn an_arrival_is_placed_on_the_layout_of_that_moment() {
    let fake = FakeSession::default();
    let mut state = pointer_loop(&fake);
    state.place(&entry(proto::Side::Left, 0.5), ms(0));
    assert!(fake.warps().is_empty(), "no display is known");

    fake.set_displays(&[(0.0, 0.0, 100.0, 40.0)]);
    state.place(&entry(proto::Side::Left, 0.5), ms(0));
    fake.set_displays(&[]);
    state.place(&entry(proto::Side::Left, 0.5), ms(0));
    assert_eq!(fake.warps(), [(2.0, 20.0)]);
}
