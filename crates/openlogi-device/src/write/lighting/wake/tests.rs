use std::time::Duration;

use futures_lite::stream;
use tokio::sync::mpsc;

use super::*;
use crate::DeviceRoute;
use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};
use crate::replay::ReplayChannelHandle;

const IDLE: RgbEffectsEvent =
    RgbEffectsEvent::UserActivity(ActivityEventType::NoActivityTimeoutReached);
const ACTIVE: RgbEffectsEvent =
    RgbEffectsEvent::UserActivity(ActivityEventType::UserActivityDetected);
/// The receiver slot of the keyboard.
const SLOT: u8 = 3;
/// The index of `0x8071` in the keyboard's feature table.
const RGB: u8 = 8;

/// The index of `0x0003` in the feature table of a keyboard that has it.
const INFO: u8 = 9;
/// The unit ID of the keyboard in [`keyboard_with`].
const UNIT: UnitId = UnitId::new([0xa1, 0xb2, 0xc3, 0xd4]);
/// The unit ID of another keyboard paired to the same receiver slot.
const OTHER_UNIT: UnitId = UnitId::new([1, 2, 3, 4]);

/// A keyboard with `0x8071` and no other feature, and the sender of its
/// unsolicited reports.
async fn keyboard() -> (
    SharedChannel,
    ReplayChannelHandle,
    mpsc::UnboundedSender<Vec<u8>>,
) {
    keyboard_with(None, true).await
}

/// [`keyboard`] that reports `unit` through `0x0003`, or has no `0x0003` with
/// `None`, and answers the full-power write only when `answers_power`.
async fn keyboard_with(
    unit: Option<UnitId>,
    answers_power: bool,
) -> (
    SharedChannel,
    ReplayChannelHandle,
    mpsc::UnboundedSender<Vec<u8>>,
) {
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        let mut reply = vec![0; 20];
        reply[..4].copy_from_slice(&request[..4]);
        reply[0] = 0x11;
        match (request[2], request[3] >> 4) {
            (0, 1) => reply[4] = 4,
            (0, 0) if request[4..6] == [0x80, 0x71] => reply[4] = RGB,
            (0, 0) if request[4..6] == [0x00, 0x03] && unit.is_some() => reply[4] = INFO,
            (0, 0) => {}
            (INFO, 0) => {
                reply[4] = 1;
                reply[5..9].copy_from_slice(unit?.as_bytes());
            }
            (RGB, 8) if answers_power => reply[4..7].copy_from_slice(&request[4..7]),
            _ => return None,
        }
        Some(reply)
    });
    let events = raw.incoming_sender();
    let channel = scripted_channel(raw).await;
    let route = DeviceRoute::Unifying {
        receiver_uid: "rgb-wake".into(),
        slot: SLOT,
    };
    (SharedChannel::new(channel, route), handle, events)
}

/// A listener that sees `events` from its open on, then stops.
fn listener(events: Vec<RgbEffectsEvent>) -> RgbWakeListener {
    RgbWakeListener {
        events: stream::iter(events).boxed(),
        state: WakeState::Idle,
        _feature: None,
    }
}

/// Send full power on each wake `listener` reports, as the agent does, and
/// count the full-power writes.
async fn wake_writes(mut listener: RgbWakeListener) -> usize {
    let (shared, handle, _) = keyboard().await;
    while listener.next_wake().await.is_some() {
        wake_rgb(&shared, None, in_budget(), || true).await.unwrap();
    }
    full_power_writes(&handle)
}

/// The deadline of a wake that starts now.
fn in_budget() -> tokio::time::Instant {
    tokio::time::Instant::now() + WAKE_BUDGET
}

fn full_power_writes(handle: &ReplayChannelHandle) -> usize {
    handle
        .written_reports()
        .iter()
        .filter(|r| r[2] == RGB && r[3] >> 4 == 8 && r[4..6] == [1, 1])
        .count()
}

#[tokio::test]
async fn a_wake_reaches_only_the_keyboard_that_was_claimed() {
    // Another keyboard was paired into the receiver slot since the claim, or
    // the claimed one reports a unit ID where the new one has none.
    for (claimed, answering) in [
        (Some(UNIT), Some(OTHER_UNIT)),
        (None, Some(UNIT)),
        (Some(UNIT), None),
    ] {
        let (shared, handle, _) = keyboard_with(answering, true).await;
        let error = tokio::time::timeout(
            Duration::from_secs(5),
            wake_rgb(&shared, claimed, in_budget(), || true),
        )
        .await
        .expect("the wake of another keyboard ends")
        .unwrap_err();
        assert_eq!(error, WriteError::DeviceNotFound);
        assert_eq!(full_power_writes(&handle), 0);
    }
    let (shared, handle, _) = keyboard_with(Some(UNIT), true).await;
    wake_rgb(&shared, Some(UNIT), in_budget(), || true)
        .await
        .unwrap();
    assert_eq!(full_power_writes(&handle), 1);
}

#[tokio::test]
async fn a_full_power_write_that_went_out_is_a_wake() {
    // The host stops being available right after the reply: the firmware is
    // at full power, so the wake must not report a failure.
    let (shared, handle, _) = keyboard_with(Some(UNIT), true).await;
    tokio::time::timeout(
        Duration::from_secs(5),
        wake_rgb(&shared, Some(UNIT), in_budget(), || {
            full_power_writes(&handle) == 0
        }),
    )
    .await
    .expect("the wake ends")
    .unwrap();
    assert_eq!(full_power_writes(&handle), 1);
}

#[tokio::test(start_paused = true)]
async fn a_slow_power_reply_ends_the_wake_at_its_budget() {
    let (shared, _handle, _) = keyboard_with(Some(UNIT), false).await;
    let start = tokio::time::Instant::now();
    let deadline = start + WAKE_BUDGET;
    // The unit-ID read and the feature discovery used most of the budget.
    tokio::time::advance(WAKE_BUDGET.saturating_sub(Duration::from_millis(500))).await;
    let error = tokio::time::timeout(
        Duration::from_secs(10),
        wake_rgb(&shared, Some(UNIT), deadline, || true),
    )
    .await
    .expect("the wake ends at its deadline")
    .unwrap_err();
    assert_eq!(
        error,
        WriteError::RequestTimedOut {
            operation: HidppOperation::Lighting
        }
    );
    assert_eq!(start.elapsed(), WAKE_BUDGET);
    // The agent stops its own wait after 5 s (`WRITE_TIMEOUT`); the budget ends first.
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn a_burst_of_activity_after_idle_wakes_once() {
    let mut events = vec![IDLE];
    events.extend([ACTIVE; 8]);
    assert_eq!(wake_writes(listener(events)).await, 1);
}

#[tokio::test]
async fn the_first_activity_after_the_open_wakes_once() {
    // The device can have gone idle before the listener subscribed.
    assert_eq!(wake_writes(listener(vec![ACTIVE, ACTIVE])).await, 1);
}

#[tokio::test]
async fn activity_after_a_failed_wake_is_a_wake_again() {
    let mut listener = listener(vec![IDLE, ACTIVE, ACTIVE, ACTIVE]);
    assert_eq!(listener.next_wake().await, Some(RgbWake::Activity));
    listener.wake_failed();
    assert_eq!(listener.next_wake().await, Some(RgbWake::Activity));
    // That wake went through, so the last activity gives none.
    assert_eq!(listener.next_wake().await, None);
}

/// Every [`RgbWake`] that `events` give, in order.
async fn wakes(events: Vec<RgbEffectsEvent>) -> Vec<RgbWake> {
    let mut listener = listener(events);
    let mut wakes = Vec::new();
    while let Some(wake) = listener.next_wake().await {
        wakes.push(wake);
    }
    wakes
}

fn power_set(mode: Option<RgbPowerMode>) -> RgbEffectsEvent {
    RgbEffectsEvent::PowerModeSetElsewhere { mode }
}

#[tokio::test]
async fn full_power_set_elsewhere_after_a_wake_asks_for_the_lighting_again() {
    for mode in [Some(RgbPowerMode::FullRgb), None] {
        assert_eq!(
            wakes(vec![IDLE, ACTIVE, ACTIVE, power_set(mode)]).await,
            [RgbWake::Activity, RgbWake::PowerReset],
            "{mode:?}"
        );
    }
}

#[tokio::test]
async fn full_power_set_elsewhere_counts_only_between_a_wake_and_the_next_idle() {
    let full = power_set(Some(RgbPowerMode::FullRgb));
    // The wake that follows writes the lighting anyway.
    assert_eq!(wakes(vec![full, ACTIVE]).await, [RgbWake::Activity]);
    assert_eq!(wakes(vec![IDLE, full, ACTIVE]).await, [RgbWake::Activity]);
    assert_eq!(
        wakes(vec![IDLE, ACTIVE, IDLE, full]).await,
        [RgbWake::Activity]
    );
}

#[tokio::test]
async fn a_lower_power_mode_set_elsewhere_gives_no_wake() {
    for mode in [RgbPowerMode::PowerSave, RgbPowerMode::PowerOff] {
        assert_eq!(
            wakes(vec![IDLE, ACTIVE, power_set(Some(mode))]).await,
            [RgbWake::Activity]
        );
    }
}

#[tokio::test]
async fn a_device_that_answers_every_paint_with_full_power_stops_getting_paints() {
    let mut events = vec![IDLE, ACTIVE];
    events.extend([power_set(Some(RgbPowerMode::FullRgb)); 50]);
    // More activity without an idle event allows no new paints.
    events.push(ACTIVE);
    events.push(power_set(Some(RgbPowerMode::FullRgb)));
    let wakes = wakes(events).await;
    assert_eq!(wakes.len(), 1 + usize::from(MAX_POWER_RESETS));
}

#[tokio::test]
async fn the_listener_hears_the_activity_events_of_the_device() {
    let (shared, _handle, reports) = keyboard().await;
    let mut listener = RgbWakeListener::open(&shared, || true).await.unwrap();
    for activity in [0, 1] {
        let mut report = vec![0; 20];
        report[..5].copy_from_slice(&[0x11, SLOT, RGB, 0x10, activity]);
        reports.send(report).unwrap();
    }
    tokio::time::timeout(Duration::from_secs(5), listener.next_wake())
        .await
        .expect("an idle and an active event give a wake")
        .unwrap();
}
