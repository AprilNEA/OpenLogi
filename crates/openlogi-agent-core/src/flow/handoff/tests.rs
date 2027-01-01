use std::time::Duration;

use openlogi_core::config::FlowEdge;
use openlogi_core::device::DeviceKind;
use openlogi_flow::generated as proto;
use openlogi_flow::sas::PublicKey;
use tokio::time::Instant;

use super::{
    ARM_TIMEOUT, AfterSwitch, ArmDecision, CancelOutcome, CompletedTransfer, IncomingLedger,
    LATE_ARRIVAL, SwitchOutcome, SwitchSchedule, after_switch, entry_point,
};
use crate::flow::devices::{LocalDevices, Presence};
use crate::flow::edge::{EdgeCrossing, Velocity};
use crate::flow::test_support::{KEYBOARD, MOUSE, config, configured, key, record, unit_identity};

const SENDER: PublicKey = PublicKey::new([1; 32]);
const OTHER: PublicKey = PublicKey::new([2; 32]);

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

fn devices(mouse_online: bool, keyboard_online: bool) -> LocalDevices {
    let config = config(vec![
        configured(MOUSE, Some(1)),
        configured(KEYBOARD, Some(1)),
    ]);
    LocalDevices::join(
        &config,
        &[
            record(MOUSE, DeviceKind::Mouse, 0x0a, mouse_online),
            record(KEYBOARD, DeviceKind::Keyboard, 0x0b, keyboard_online),
        ],
    )
}

fn request(transfer_id: u64, units: &[u8]) -> proto::HandoffRequest {
    let mut request = proto::HandoffRequest {
        transfer_id,
        devices: units.iter().copied().map(unit_identity).collect(),
        ..Default::default()
    };
    let entry = request.entry.get_or_insert_default();
    entry.side = proto::Side::Left.into();
    entry.t = 0.25;
    request
}

fn arm(ledger: &mut IncomingLedger, transfer_id: u64, now: Instant) {
    let decision = ledger.arm(
        SENDER,
        &request(transfer_id, &[0x0a, 0x0b]),
        &devices(false, false),
        true,
        now,
    );
    assert!(matches!(decision, ArmDecision::Armed(_)), "{decision:?}");
}

fn reject_reason(decision: &ArmDecision) -> proto::HandoffRejectReason {
    match decision {
        ArmDecision::Rejected(reject) => reject.reason.as_known().expect("known reason"),
        other => panic!("expected a reject, got {other:?}"),
    }
}

fn outcome(done: &CompletedTransfer) -> proto::HandoffOutcome {
    done.result.outcome.as_known().expect("known outcome")
}

#[test]
fn a_verified_mouse_places_before_the_inventory_scan_finishes() {
    let mut ledger = IncomingLedger::default();
    let now = Instant::now();
    arm(&mut ledger, 7, now);
    let mut presence = Presence::new(
        config(vec![
            configured(MOUSE, Some(1)),
            configured(KEYBOARD, Some(1)),
        ])
        .into(),
        &[
            record(MOUSE, DeviceKind::Mouse, 0x0a, false),
            record(KEYBOARD, DeviceKind::Keyboard, 0x0b, false),
        ],
    );
    presence.local_arrived(&key(MOUSE));
    let observation = ledger.observe(presence.devices(), now + ms(40), 5);
    assert!(observation.entry.is_some());
    assert!(observation.completed.is_none());
    let later = ledger.observe(&devices(true, true), now + ms(1800), 9);
    assert!(
        later.entry.is_none(),
        "a later inventory must not warp twice"
    );
    let done = later.completed.unwrap();
    assert_eq!(outcome(&done), proto::HandoffOutcome::Arrived);
    assert_eq!(done.result.arrivals[0].elapsed_ms, 40);
    assert_eq!(done.result.arrivals[0].state_revision, Some(5));
    assert_eq!(done.result.arrivals[1].state_revision, Some(9));
}

#[test]
fn transfer_places_the_cursor_on_the_first_pointing_arrival_and_completes_on_the_last() {
    let mut ledger = IncomingLedger::default();
    let t0 = Instant::now();
    let decision = ledger.arm(
        SENDER,
        &request(7, &[0x0a, 0x0b]),
        &devices(false, false),
        true,
        t0,
    );
    let ArmDecision::Armed(accept) = decision else {
        panic!("expected an accept, got {decision:?}");
    };
    assert_eq!(accept.transfer_id, 7);
    assert_eq!(u128::from(accept.arm_timeout_ms), ARM_TIMEOUT.as_millis());
    assert_eq!(ledger.deadline(), Some(t0 + ARM_TIMEOUT));

    let first = ledger.observe(&devices(true, false), t0 + ms(100), 1);
    let entry = first.entry.expect("the mouse arrival places the cursor");
    assert_eq!(entry.side(), FlowEdge::Left);
    assert!(first.completed.is_none());

    let again = ledger.observe(&devices(true, false), t0 + ms(200), 2);
    assert!(again.entry.is_none(), "the cursor is placed once");

    let done = ledger
        .observe(&devices(true, true), t0 + ms(300), 3)
        .completed
        .expect("every device arrived");
    assert_eq!(done.peer, SENDER);
    assert_eq!(outcome(&done), proto::HandoffOutcome::Arrived);
    let elapsed: Vec<_> = done
        .result
        .arrivals
        .iter()
        .map(|arrival| arrival.elapsed_ms)
        .collect();
    assert_eq!(elapsed, [100, 300]);
    assert!(ledger.deadline().is_none());
}

#[test]
fn expiry_reports_partial_after_an_arrival_and_timeout_without_one() {
    let mut ledger = IncomingLedger::default();
    let t0 = Instant::now();
    arm(&mut ledger, 1, t0);
    ledger.observe(&devices(true, false), t0 + ms(50), 7);
    assert!(ledger.expire(t0 + ARM_TIMEOUT - ms(1)).is_none());
    let done = ledger.expire(t0 + ARM_TIMEOUT).expect("the window closed");
    assert_eq!(outcome(&done), proto::HandoffOutcome::Partial);
    assert_eq!(
        done.result
            .arrivals
            .iter()
            .map(|arrival| arrival.arrived)
            .collect::<Vec<_>>(),
        [true, false]
    );
    assert_eq!(done.result.arrivals[0].state_revision, Some(7));
    assert_eq!(done.result.arrivals[1].state_revision, None);
    let replay = ledger.arm(
        SENDER,
        &request(1, &[0x0a, 0x0b]),
        &devices(false, false),
        true,
        t0,
    );
    let ArmDecision::Replay { result, .. } = replay else {
        panic!("expected the partial result replay, got {replay:?}");
    };
    assert_eq!(result, done.result);

    arm(&mut ledger, 2, t0);
    let done = ledger.expire(t0 + ARM_TIMEOUT).expect("the window closed");
    assert_eq!(outcome(&done), proto::HandoffOutcome::Timeout);
}

/// A Bluetooth mouse can take 9 s to show up, long after the window closed and
/// the sender heard of the timeout. The cursor still belongs at the edge.
#[test]
fn a_mouse_that_misses_the_window_still_places_the_cursor() {
    let mut ledger = IncomingLedger::default();
    let t0 = Instant::now();
    arm(&mut ledger, 1, t0);
    let done = ledger.expire(t0 + ARM_TIMEOUT).expect("the window closed");
    assert_eq!(outcome(&done), proto::HandoffOutcome::Timeout);

    let late = ledger.observe(&devices(true, false), t0 + ms(9000), 1);
    let entry = late.entry.expect("the late mouse places the cursor");
    assert_eq!(entry.side(), FlowEdge::Left);
    assert!(late.completed.is_none(), "the result was sent already");
    let keyboard = ledger.observe(&devices(true, true), t0 + ms(9500), 2);
    assert!(keyboard.entry.is_none(), "the cursor is placed once");
    assert!(keyboard.completed.is_none());
    assert!(ledger.deadline().is_none(), "nothing is left to watch for");
}

/// A late mouse no longer places the cursor once the user moved on: after
/// [`LATE_ARRIVAL`], after a crossing that started here, or after another
/// transfer, which brings its own entry point.
#[test]
fn a_mouse_that_nobody_waits_for_leaves_the_cursor_alone() {
    let t0 = Instant::now();
    let timed_out = || {
        let mut ledger = IncomingLedger::default();
        arm(&mut ledger, 1, t0);
        ledger.expire(t0 + ARM_TIMEOUT).expect("the window closed");
        ledger
    };
    let mouse = devices(true, false);

    let mut given_up = timed_out();
    assert_eq!(given_up.deadline(), Some(t0 + LATE_ARRIVAL));
    assert!(given_up.expire(t0 + LATE_ARRIVAL).is_none());
    assert!(given_up.deadline().is_none());

    let mut left = timed_out();
    assert!(left.leave().is_none(), "the result was sent already");

    let mut replaced = timed_out();
    let keyboard = replaced.arm(
        SENDER,
        &request(2, &[0x0b]),
        &devices(false, false),
        true,
        t0 + ms(4000),
    );
    assert!(matches!(keyboard, ArmDecision::Armed(_)), "{keyboard:?}");

    // The mouse can come before the timers ran that were due by then.
    let overdue = timed_out();
    let mut never_timed_out = IncomingLedger::default();
    arm(&mut never_timed_out, 1, t0);

    for (mut ledger, now) in [
        (given_up, t0 + LATE_ARRIVAL),
        (left, t0 + ms(5000)),
        (replaced, t0 + ms(5000)),
        (overdue, t0 + LATE_ARRIVAL),
        (never_timed_out, t0 + LATE_ARRIVAL),
    ] {
        let observed = ledger.observe(&mouse, now, 1);
        assert!(observed.entry.is_none(), "{ledger:?}");
    }
}

/// The user can go back as soon as the mouse is here. While the mouse is on
/// its way, a crossing would only send away what already arrived.
#[test]
fn a_crossing_waits_for_the_mouse_but_not_for_the_keyboard() {
    let mut ledger = IncomingLedger::default();
    let t0 = Instant::now();
    assert!(!ledger.awaits_pointer());
    arm(&mut ledger, 1, t0);
    assert!(ledger.awaits_pointer());
    ledger.observe(&devices(true, false), t0 + ms(100), 1);
    assert!(!ledger.awaits_pointer());
    let done = ledger.leave().expect("the transfer ends with the crossing");
    assert_eq!(outcome(&done), proto::HandoffOutcome::Partial);

    arm(&mut ledger, 3, t0);
    ledger.observe(&devices(false, true), t0 + ms(100), 2);
    assert!(ledger.awaits_pointer(), "only the keyboard is here");
    assert!(ledger.leave().is_some());

    let keyboard = ledger.arm(
        SENDER,
        &request(2, &[0x0b]),
        &devices(true, false),
        true,
        t0,
    );
    assert!(matches!(keyboard, ArmDecision::Armed(_)), "{keyboard:?}");
    assert!(!ledger.awaits_pointer());
    let done = ledger.leave().expect("the transfer ends with the crossing");
    assert_eq!(outcome(&done), proto::HandoffOutcome::Timeout);
    assert!(ledger.deadline().is_none());
}

#[test]
fn retransmissions_are_answered_from_the_transfer_state() {
    let mut ledger = IncomingLedger::default();
    let t0 = Instant::now();
    arm(&mut ledger, 7, t0);
    let offline = devices(false, false);

    let duplicate = ledger.arm(SENDER, &request(7, &[0x0a]), &offline, true, t0 + ms(1000));
    let ArmDecision::Duplicate(accept) = duplicate else {
        panic!("expected a duplicate, got {duplicate:?}");
    };
    assert_eq!(accept.arm_timeout_ms, 2000, "the window left");

    let other = ledger.arm(SENDER, &request(8, &[0x0a]), &offline, true, t0);
    assert_eq!(
        reject_reason(&other),
        proto::HandoffRejectReason::AlreadyPending
    );

    let done = ledger.expire(t0 + ARM_TIMEOUT).expect("the window closed");
    let replay = ledger.arm(SENDER, &request(7, &[0x0a]), &offline, true, t0 + ms(4000));
    let ArmDecision::Replay { accept, result } = replay else {
        panic!("expected a replay, got {replay:?}");
    };
    assert_eq!(accept.arm_timeout_ms, 0, "a late sender must not write");
    assert_eq!(result, done.result);

    // The same transfer id from another peer is a different transfer.
    let fresh = ledger.arm(OTHER, &request(7, &[0x0a]), &offline, true, t0);
    assert!(matches!(fresh, ArmDecision::Armed(_)), "{fresh:?}");
}

#[test]
fn cancel_disarms_only_before_any_arrival() {
    let mut ledger = IncomingLedger::default();
    let t0 = Instant::now();
    arm(&mut ledger, 1, t0);
    assert_eq!(ledger.cancel(OTHER, 1), CancelOutcome::Unknown);
    assert_eq!(ledger.cancel(SENDER, 99), CancelOutcome::Unknown);
    assert_eq!(ledger.cancel(SENDER, 1), CancelOutcome::Disarmed);
    assert!(ledger.deadline().is_none());
    let replay = ledger.arm(
        SENDER,
        &request(1, &[0x0a]),
        &devices(false, false),
        true,
        t0,
    );
    let ArmDecision::Replay { result, .. } = replay else {
        panic!("expected a replay, got {replay:?}");
    };
    assert_eq!(
        result.outcome.as_known(),
        Some(proto::HandoffOutcome::Cancelled)
    );

    arm(&mut ledger, 2, t0);
    ledger.observe(&devices(true, false), t0 + ms(10), 1);
    assert_eq!(ledger.cancel(SENDER, 2), CancelOutcome::Ignored);
    let done = ledger
        .observe(&devices(true, true), t0 + ms(20), 2)
        .completed
        .expect("the transfer still completes");
    assert_eq!(outcome(&done), proto::HandoffOutcome::Arrived);
}

#[test]
fn a_cancel_that_overtakes_its_request_does_not_block_the_next_crossing() {
    let mut ledger = IncomingLedger::default();
    let now = Instant::now();
    assert_eq!(ledger.cancel(SENDER, 7), CancelOutcome::Unknown);
    let late = ledger.arm(
        SENDER,
        &request(7, &[0x0a, 0x0b]),
        &devices(false, false),
        true,
        now,
    );
    let ArmDecision::Replay { accept, result } = late else {
        panic!("the cancelled request must not arm: {late:?}");
    };
    assert_eq!(accept.arm_timeout_ms, 0);
    assert_eq!(
        result.outcome.as_known(),
        Some(proto::HandoffOutcome::Cancelled)
    );
    assert!(!ledger.awaits_pointer());
    arm(&mut ledger, 8, now + ms(500));
    // An unrelated peer's cancellation cannot erase the armed transfer.
    assert_eq!(ledger.cancel(OTHER, 8), CancelOutcome::Unknown);
    assert!(ledger.awaits_pointer());
}

#[test]
fn unacceptable_requests_are_rejected_without_arming() {
    let mut ledger = IncomingLedger::default();
    let now = Instant::now();
    let offline = devices(false, false);
    let mut cases = vec![(
        ledger.arm(SENDER, &request(1, &[0x0a]), &offline, false, now),
        proto::HandoffRejectReason::Disabled,
    )];

    let mut bad_entries = Vec::new();
    for t in [1.5, f64::NAN] {
        let mut bad = request(1, &[0x0a]);
        bad.entry.get_or_insert_default().t = t;
        bad_entries.push(bad);
    }
    let mut no_side = request(1, &[0x0a]);
    no_side.entry.get_or_insert_default().side = proto::Side::Unspecified.into();
    bad_entries.push(no_side);
    bad_entries.push(proto::HandoffRequest {
        transfer_id: 1,
        devices: vec![unit_identity(0x0a)],
        ..Default::default()
    });
    bad_entries.push(request(0, &[0x0a]));
    bad_entries.push(request(1, &[]));
    for bad in &bad_entries {
        let decision = ledger.arm(SENDER, bad, &offline, true, now);
        let ArmDecision::Rejected(rejected) = &decision else {
            panic!("invalid handoff must be rejected");
        };
        assert_eq!(rejected.transfer_id, bad.transfer_id);
        cases.push((decision, proto::HandoffRejectReason::NotReady));
    }

    cases.push((
        ledger.arm(SENDER, &request(1, &[0x0c]), &offline, true, now),
        proto::HandoffRejectReason::UnknownDevice,
    ));
    cases.push((
        ledger.arm(SENDER, &request(1, &[0x0a, 0x0a]), &offline, true, now),
        proto::HandoffRejectReason::UnknownDevice,
    ));

    for (decision, reason) in &cases {
        assert_eq!(reject_reason(decision), *reason, "{decision:?}");
    }
    assert!(ledger.deadline().is_none(), "no rejected request arms");
}

#[test]
fn the_oldest_finished_transfer_is_forgotten_past_the_limit() {
    let mut ledger = IncomingLedger::default();
    let now = Instant::now();
    for transfer_id in 1..=65 {
        arm(&mut ledger, transfer_id, now);
        assert_eq!(ledger.cancel(SENDER, transfer_id), CancelOutcome::Disarmed);
    }
    let offline = devices(false, false);
    let newest = ledger.arm(SENDER, &request(65, &[0x0a]), &offline, true, now);
    assert!(matches!(newest, ArmDecision::Replay { .. }), "{newest:?}");
    let oldest = ledger.arm(SENDER, &request(1, &[0x0a]), &offline, true, now);
    assert!(matches!(oldest, ArmDecision::Armed(_)), "{oldest:?}");
}

#[test]
fn sender_writes_only_in_the_first_half_of_a_capped_window() {
    let t0 = Instant::now();
    let accept = |arm_timeout_ms| proto::HandoffAccept {
        transfer_id: 1,
        arm_timeout_ms,
        ..Default::default()
    };

    let schedule = SwitchSchedule::new(t0, t0, &accept(3000));
    assert!(schedule.may_write(t0 + ms(1499)));
    assert!(!schedule.may_write(t0 + ms(1500)));
    assert_eq!(schedule.give_up(), t0 + ms(5000));

    let capped = SwitchSchedule::new(t0, t0, &accept(u32::MAX));
    assert!(capped.may_write(t0 + ms(4999)));
    assert!(!capped.may_write(t0 + ms(5000)));
    assert_eq!(capped.give_up(), t0 + ms(12_000));

    assert!(!SwitchSchedule::new(t0, t0, &accept(0)).may_write(t0));

    // The peer may have opened its window as soon as the request arrived,
    // so an accept that took 1.2 s leaves 0.3 s to start a write, and none
    // once the accept took longer than half the window.
    let slow = SwitchSchedule::new(t0, t0 + ms(1200), &accept(3000));
    assert!(slow.may_write(t0 + ms(1200)));
    assert!(!slow.may_write(t0 + ms(1500)));
    assert_eq!(slow.give_up(), t0 + ms(6200));
    let late = SwitchSchedule::new(t0, t0 + ms(1600), &accept(3000));
    assert!(!late.may_write(t0 + ms(1600)));
}

#[test]
fn sender_cancels_only_when_no_write_started() {
    use SwitchOutcome::{Failed, NotWritten, Written};
    let reason = proto::HandoffCancelReason::Shutdown;
    assert_eq!(
        after_switch(&[NotWritten, NotWritten], reason),
        AfterSwitch::Cancel(reason)
    );
    for started in [[NotWritten, Failed], [Written, NotWritten]] {
        assert_eq!(after_switch(&started, reason), AfterSwitch::AwaitResult);
    }
}

#[test]
fn entry_point_enters_the_receiver_through_the_opposite_side() {
    let cases = [
        (FlowEdge::Left, proto::Side::Right),
        (FlowEdge::Right, proto::Side::Left),
        (FlowEdge::Top, proto::Side::Bottom),
        (FlowEdge::Bottom, proto::Side::Top),
    ];
    for (exit, enter) in cases {
        let entry = entry_point(&EdgeCrossing {
            side: exit,
            t: 0.4,
            velocity: Velocity { x: 120.0, y: -3.0 },
        });
        assert_eq!(entry.side.as_known(), Some(enter));
        assert!((entry.t - 0.4).abs() < f64::EPSILON);
        let velocity = entry.velocity.as_option().expect("velocity is sent");
        assert!((velocity.x - 120.0).abs() < f64::EPSILON);
        assert!((velocity.y + 3.0).abs() < f64::EPSILON);
    }
}

/// After an agent restart a Unifying device away on the sender has no cached
/// probe, and a Bluetooth device connected to the sender is not enumerated
/// here at all: the inventory lists neither until it connects.
#[test]
fn a_configured_device_the_inventory_does_not_list_yet_can_arrive() {
    let config = config(vec![configured(MOUSE, Some(1))]);
    let mut ledger = IncomingLedger::default();
    let t0 = Instant::now();

    let decision = ledger.arm(
        SENDER,
        &request(5, &[0x0a]),
        &LocalDevices::join(&config, &[]),
        true,
        t0,
    );
    assert!(matches!(decision, ArmDecision::Armed(_)), "{decision:?}");

    let arrived = LocalDevices::join(&config, &[record(MOUSE, DeviceKind::Mouse, 0x0a, true)]);
    let observed = ledger.observe(&arrived, t0 + ms(80), 1);
    assert!(
        observed.entry.is_some(),
        "the arriving mouse places the cursor"
    );
    let done = observed.completed.expect("the only device arrived");
    assert_eq!(outcome(&done), proto::HandoffOutcome::Arrived);
    assert_eq!(
        done.result.arrivals[0]
            .device
            .as_option()
            .map(|device| device.ids.clone()),
        Some(unit_identity(0x0a).ids)
    );

    let unconfigured = ledger.arm(
        SENDER,
        &request(6, &[0x0b]),
        &LocalDevices::join(&config, &[]),
        true,
        t0,
    );
    assert_eq!(
        reject_reason(&unconfigured),
        proto::HandoffRejectReason::UnknownDevice
    );
}
