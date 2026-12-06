use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use openlogi_core::color::Rgb;
use openlogi_device::DeviceIoSignal;
use openlogi_device::test_support::{
    ScriptedRawHidHandle, publish_scripted_channel_with_reports, republish_scripted_channel,
    withdraw_scripted_channel,
};
use tokio::sync::mpsc;

use super::*;
use crate::hardware::TransportTurns;
use crate::hardware::rgb_control::SESSION;
use crate::receiver_access::ReceiverAccess;

/// The receiver slot of the keyboard.
const SLOT: u8 = 3;
/// The index of `0x8071` in the keyboard's feature table.
const RGB: u8 = 8;
/// The configured colour.
const COLOR: [u8; 3] = [0x17, 0x82, 0xc4];
/// How long a stopped listener gets to show a write it should not make.
const QUIET: Duration = Duration::from_millis(500);

/// The index of `0x0003` in the keyboard's feature table.
const INFO: u8 = 9;
/// The unit ID of the keyboard.
const UNIT: [u8; 4] = [0xa1, 0xb2, 0xc3, 0xd4];
/// The unit ID of another keyboard paired to the same receiver slot.
const OTHER_UNIT: [u8; 4] = [1, 2, 3, 4];

/// The unit ID that the keyboard on a route reports now.
type Unit = Arc<Mutex<[u8; 4]>>;

/// A keyboard with `0x8071`, one cluster with a Static effect, and `0x0003`,
/// published in the agent's registry.
struct Keyboard {
    node: String,
    route: DeviceRoute,
    shared: SharedChannel,
    access: DeviceAccess,
    handle: ScriptedRawHidHandle,
    reports: mpsc::UnboundedSender<Vec<u8>>,
    unit: Unit,
    _io: DeviceIoSignal,
}

fn responder(unit: Unit) -> impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static {
    move |request| respond(&unit, request)
}

fn respond(unit: &Unit, request: &[u8]) -> Option<Vec<u8>> {
    let mut reply = vec![0; 20];
    reply[..4].copy_from_slice(&request[..4]);
    reply[0] = 0x11;
    match (request[2], request[3] >> 4) {
        (0, 1) => reply[4] = 4,
        (0, 0) if request[4..6] == [0x80, 0x71] => reply[4] = RGB,
        (0, 0) if request[4..6] == [0x00, 0x03] => reply[4] = INFO,
        (INFO, 0) => {
            reply[4] = 1;
            reply[5..9].copy_from_slice(&unit.lock().unwrap_or_else(PoisonError::into_inner)[..]);
        }
        (0, 0) | (RGB, 1) => {}
        (RGB, 0) => {
            reply[4..7].copy_from_slice(&request[4..7]);
            match (request[4], request[5]) {
                (0xff, 0xff) => reply[6] = 1,
                (0, 0xff) => reply[8] = 1,
                (0, 0) => reply[6..8].copy_from_slice(&1u16.to_be_bytes()),
                _ => return None,
            }
        }
        (RGB, 5) if request[4] == 0 => {}
        (RGB, 5 | 8) => reply[4..7].copy_from_slice(&request[4..7]),
        _ => return None,
    }
    Some(reply)
}

/// Publish a keyboard on a route of its own, and paint it as the agent does,
/// which starts its wake listener.
async fn keyboard(name: &str) -> Keyboard {
    let registry = ChannelRegistry::default();
    let route = DeviceRoute::Unifying {
        receiver_uid: name.into(),
        slot: SLOT,
    };
    let node = format!("{name}-node");
    let unit = Unit::new(Mutex::new(UNIT));
    let (shared, handle, reports) = publish_scripted_channel_with_reports(
        &registry,
        &node,
        route.clone(),
        responder(Arc::clone(&unit)),
    )
    .await;
    let (io, device_io) = openlogi_hid::device_io_channel();
    let access = DeviceAccess {
        channel: Arc::new(RwLock::new(None)),
        registry,
        receiver_access: ReceiverAccess::default(),
        device_io,
        transport_turns: TransportTurns::default(),
    };
    let lighting = Lighting {
        enabled: true,
        color: Rgb::new(COLOR[0], COLOR[1], COLOR[2]),
        brightness: 100,
    };
    access
        .op(&route)
        .lighting(&lighting)
        .unwrap()
        .wait()
        .await
        .unwrap();
    let keyboard = Keyboard {
        node,
        route,
        shared,
        access,
        handle,
        reports,
        unit,
        _io: io,
    };
    // The write opened `0x8071` once; the listener opens it a second time.
    assert!(
        until(|| keyboard.engine_opens() >= 2).await,
        "the wake listener starts"
    );
    keyboard
}

impl Keyboard {
    fn engine_opens(&self) -> usize {
        self.handle
            .written_reports()
            .iter()
            .filter(|r| r[2] == 0 && r[3] >> 4 == 0 && r[4..6] == [0x80, 0x71])
            .count()
    }

    fn full_power_writes(&self) -> usize {
        self.handle
            .written_reports()
            .iter()
            .filter(|r| r[2] == RGB && r[3] >> 4 == 8 && r[4..6] == [1, 1])
            .count()
    }

    /// The Static effects written after the first full-power write.
    fn repaints(&self) -> usize {
        let reports = self.handle.written_reports();
        let Some(wake) = reports
            .iter()
            .position(|r| r[2] == RGB && r[3] >> 4 == 8 && r[4..6] == [1, 1])
        else {
            return 0;
        };
        reports[wake..]
            .iter()
            .filter(|r| r[2] == RGB && r[3] >> 4 == 1 && r[6..9] == COLOR)
            .count()
    }

    fn send_idle_and_activity(&self) {
        for activity in [0, 1] {
            let mut report = vec![0; 20];
            report[..5].copy_from_slice(&[0x11, SLOT, RGB, 0x10, activity]);
            self.reports.send(report).unwrap();
        }
    }

    /// Go idle and press a key until the listener wakes the keyboard: events
    /// sent before it subscribed are lost.
    async fn wake(&self) {
        let before = self.full_power_writes();
        for _ in 0..10 {
            self.send_idle_and_activity();
            if until(|| self.full_power_writes() > before).await {
                return;
            }
        }
        panic!("the listener never woke the keyboard");
    }

    /// The writes after one more idle and key press, once the listener of
    /// a woken keyboard had time to stop.
    async fn writes_after_a_late_wake(&self) -> usize {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let before = self.handle.written_reports().len();
        self.send_idle_and_activity();
        tokio::time::sleep(QUIET).await;
        self.handle.written_reports().len() - before
    }
}

/// Whether `done` holds within 2 s.
async fn until(done: impl Fn() -> bool) -> bool {
    for _ in 0..200 {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    done()
}

#[tokio::test]
async fn a_wake_paints_the_configured_lighting_again_once() {
    let keyboard = keyboard("rgb-wake-repaint").await;
    keyboard.wake().await;
    assert!(until(|| keyboard.repaints() > 0).await, "no repaint");
    // The write records its lease too, well within its 5 s budget.
    tokio::time::timeout(Duration::from_secs(2), SESSION.settled())
        .await
        .expect("the repaint finishes");
    tokio::time::sleep(QUIET).await;
    assert_eq!(keyboard.full_power_writes(), 1);
    assert_eq!(keyboard.repaints(), 1, "one Static effect per cluster");
}

#[tokio::test]
async fn a_keyboard_paired_into_the_slot_gets_no_wake_and_no_repaint() {
    let keyboard = keyboard("rgb-wake-other-unit").await;
    keyboard.wake().await;
    assert!(until(|| keyboard.repaints() > 0).await, "no repaint");
    tokio::time::timeout(Duration::from_secs(5), SESSION.settled())
        .await
        .expect("the repaint records its lease");
    assert_eq!((keyboard.full_power_writes(), keyboard.repaints()), (1, 1));

    // Another keyboard answers on the same connection and slot.
    *keyboard.unit.lock().unwrap() = OTHER_UNIT;
    keyboard.send_idle_and_activity();
    tokio::time::sleep(QUIET).await;
    assert_eq!(keyboard.full_power_writes(), 1, "no full power");
    assert_eq!(keyboard.repaints(), 1, "no repaint");

    // The keyboard of the claim comes back: the listener still serves it.
    *keyboard.unit.lock().unwrap() = UNIT;
    keyboard.wake().await;
    assert!(until(|| keyboard.repaints() > 1).await, "no second repaint");
    assert_eq!(keyboard.full_power_writes(), 2);
}

#[tokio::test]
async fn the_release_stops_the_wake_listener() {
    let keyboard = keyboard("rgb-wake-release").await;
    keyboard.wake().await;
    assert!(until(|| keyboard.repaints() > 0).await, "no repaint");

    SESSION.forget(&keyboard.route).await;
    assert_eq!(keyboard.writes_after_a_late_wake().await, 0);
}

#[tokio::test]
async fn a_wake_with_no_configured_lighting_paints_nothing() {
    let keyboard = keyboard("rgb-wake-unconfigured").await;
    crate::hardware::set_rgb_repaint(&keyboard.route, None);
    keyboard.wake().await;
    tokio::time::sleep(QUIET).await;
    assert_eq!(keyboard.full_power_writes(), 1);
    assert_eq!(keyboard.repaints(), 0);
}

#[tokio::test]
async fn a_disconnect_stops_the_wake_listener() {
    let keyboard = keyboard("rgb-wake-disconnect").await;
    keyboard.wake().await;
    assert!(until(|| keyboard.repaints() > 0).await, "no repaint");
    SESSION.settled().await;

    withdraw_scripted_channel(&keyboard.access.registry, &keyboard.node);
    assert_eq!(keyboard.writes_after_a_late_wake().await, 0);

    // The keyboard comes back through another connection.
    let (_replacement, _handle, _reports) = publish_scripted_channel_with_reports(
        &keyboard.access.registry,
        "rgb-wake-disconnect-replacement",
        keyboard.route.clone(),
        responder(Arc::clone(&keyboard.unit)),
    )
    .await;
    let old = keyboard.shared.downgrade();
    drop(keyboard.shared);
    assert!(
        until(|| old.upgrade().is_none()).await,
        "the listener lets the old connection go"
    );
}

#[tokio::test]
async fn a_short_unpublish_keeps_the_wake_listener() {
    let keyboard = keyboard("rgb-wake-unpublish").await;
    keyboard.wake().await;
    assert!(until(|| keyboard.repaints() > 0).await, "no repaint");
    SESSION.settled().await;

    // Inventory unpublishes the node for one pass and publishes the same connection again.
    withdraw_scripted_channel(&keyboard.access.registry, &keyboard.node);
    tokio::time::sleep(Duration::from_millis(100)).await;
    republish_scripted_channel(&keyboard.access.registry, &keyboard.node, &keyboard.shared);
    keyboard.wake().await;
    assert_eq!(keyboard.full_power_writes(), 2);
}
