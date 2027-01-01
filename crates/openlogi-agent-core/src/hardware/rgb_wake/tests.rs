use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use openlogi_core::color::Rgb;
use openlogi_core::config::Lighting;
use openlogi_core::hid::Percent;
use openlogi_device::DeviceIoSignal;
use openlogi_device::test_support::{
    OpenedScriptedChannel, ScriptedKeyboardBackend, publish_scripted_channel_with_reports,
    republish_scripted_channel, withdraw_scripted_channel,
};
use openlogi_hid::write::{LightingClaim, LightingWrite};
use openlogi_hid::{Enumerator, LightingMethod};
use tokio::sync::watch;

use super::*;
use crate::hardware::rgb_control::SESSION;

/// The receiver slot of the keyboard.
const SLOT: u8 = 3;
/// The index of `0x8071` in the keyboard's feature table.
const RGB: u8 = 8;
/// The configured colour.
const COLOR: [u8; 3] = [0x17, 0x82, 0xc4];
/// The colour of a reload.
const RELOADED: [u8; 3] = [0x30, 0x40, 0x50];
/// How long a stopped listener gets to show a write it should not make.
const QUIET: Duration = Duration::from_millis(500);

/// The index of `0x0003` in the keyboard's feature table.
const INFO: u8 = 9;
/// The unit ID of the keyboard.
const UNIT: UnitId = UnitId::new([0xa1, 0xb2, 0xc3, 0xd4]);
/// The unit ID of another keyboard paired to the same receiver slot.
const OTHER_UNIT: UnitId = UnitId::new([1, 2, 3, 4]);
/// The software-control flags the keyboard holds before the agent claims it:
/// no `0x8071` flag, and one that no flag of the claim names.
const FOUND_CONTROL: u8 = 0x04;
/// The event flags the keyboard holds before the agent claims it.
const FOUND_EVENTS: u8 = 0x01;
/// What the claim adds to `FOUND_CONTROL`: cluster and power-mode control.
const CLAIMED_CONTROL: u8 = FOUND_CONTROL | 0x03;
/// What the hand-back of power control writes: `FOUND_CONTROL` and cluster control.
const HANDED_BACK_CONTROL: u8 = FOUND_CONTROL | 0x01;

/// What the scripted keyboard answers, and the hooks a test sets on it.
struct Script {
    /// The unit ID that the keyboard on a route reports now.
    unit: Mutex<UnitId>,
    /// The next lookup of `0x8071` finds no such feature.
    hide_engine_once: AtomicBool,
    /// Runs at the next lookup of `0x8071`.
    on_engine_lookup: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Script {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            unit: Mutex::new(UNIT),
            hide_engine_once: AtomicBool::new(false),
            on_engine_lookup: Mutex::new(None),
        })
    }

    fn set_unit(&self, unit: UnitId) {
        *self.unit.lock().unwrap_or_else(PoisonError::into_inner) = unit;
    }
}

fn responder(script: Arc<Script>) -> impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static {
    move |request| respond(&script, request)
}

fn respond(script: &Script, request: &[u8]) -> Option<Vec<u8>> {
    let mut reply = vec![0; 20];
    reply[..4].copy_from_slice(&request[..4]);
    reply[0] = 0x11;
    match (request[2], request[3] >> 4) {
        (0, 1) => reply[4] = 4,
        (0, 0) if request[4..6] == [0x80, 0x71] => {
            let hook = script
                .on_engine_lookup
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(hook) = hook {
                hook();
            }
            if !script.hide_engine_once.swap(false, Ordering::SeqCst) {
                reply[4] = RGB;
            }
        }
        (0, 0) if request[4..6] == [0x00, 0x03] => reply[4] = INFO,
        (0, 0) if request[4..6] == [0x00, 0x01] => reply[4] = 1,
        // The feature set: the table ends at `INFO`.
        (1, 0) => reply[4] = INFO,
        (1, 1) => match request[4] {
            RGB => reply[4..6].copy_from_slice(&[0x80, 0x71]),
            INFO => reply[4..6].copy_from_slice(&[0x00, 0x03]),
            _ => {}
        },
        (INFO, 0) => {
            reply[4] = 1;
            let unit = *script.unit.lock().unwrap_or_else(PoisonError::into_inner);
            reply[5..9].copy_from_slice(unit.as_bytes());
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
        (RGB, 5) if request[4] == 0 => {
            reply[5] = FOUND_CONTROL;
            reply[6] = FOUND_EVENTS;
        }
        (RGB, 5 | 8) => reply[4..7].copy_from_slice(&request[4..7]),
        _ => return None,
    }
    Some(reply)
}

/// One connection to the scripted keyboard: what it received, and a sender of
/// the reports it sends unasked.
struct Link {
    opened: Arc<OpenedScriptedChannel>,
    /// The device index that its events carry.
    index: u8,
}

impl Link {
    fn engine_opens(&self) -> usize {
        self.opened
            .handle
            .written_reports()
            .iter()
            .filter(|r| r[2] == 0 && r[3] >> 4 == 0 && r[4..6] == [0x80, 0x71])
            .count()
    }

    fn full_power_writes(&self) -> usize {
        self.opened
            .handle
            .written_reports()
            .iter()
            .filter(|r| r[2] == RGB && r[3] >> 4 == 8 && r[4..6] == [1, 1])
            .count()
    }

    /// The Static effects of `color` written after the first full-power write.
    fn repaints_of(&self, color: [u8; 3]) -> usize {
        let reports = self.opened.handle.written_reports();
        let Some(wake) = reports
            .iter()
            .position(|r| r[2] == RGB && r[3] >> 4 == 8 && r[4..6] == [1, 1])
        else {
            return 0;
        };
        reports[wake..]
            .iter()
            .filter(|r| r[2] == RGB && r[3] >> 4 == 1 && r[6..9] == color)
            .count()
    }

    /// The `(control, events)` flags of each software-control write, in order.
    fn control_writes(&self) -> Vec<(u8, u8)> {
        self.opened
            .handle
            .written_reports()
            .iter()
            .filter(|r| r[2] == RGB && r[3] >> 4 == 5 && r[4] == 1)
            .map(|r| (r[5], r[6]))
            .collect()
    }

    fn send_idle(&self) {
        self.send_user_activity(0);
    }

    fn send_activity(&self) {
        self.send_user_activity(1);
    }

    fn send_user_activity(&self, kind: u8) {
        let mut report = vec![0; 20];
        report[..5].copy_from_slice(&[0x11, self.index, RGB, 0x10, kind]);
        self.opened.reports.send(report).unwrap();
    }

    fn send_idle_and_activity(&self) {
        self.send_idle();
        self.send_activity();
    }

    /// Report a power-mode write with software id `0xf`, as a keyboard does
    /// about 4 s after a wake while Logitech's LampArray service runs.
    fn send_power_reset(&self) {
        let mut report = vec![0; 20];
        report[..5].copy_from_slice(&[0x11, self.index, RGB, 0x8f, 1]);
        self.opened.reports.send(report).unwrap();
    }

    /// Go idle and press a key until the listener wakes the keyboard: events
    /// sent before it subscribed are lost.
    async fn wake(&self) {
        let before = self.full_power_writes();
        bounded("the listener to wake the keyboard", async {
            loop {
                self.send_idle_and_activity();
                if until(|| self.full_power_writes() > before).await {
                    return;
                }
            }
        })
        .await;
    }

    /// The writes after one more idle and key press, once the listener of
    /// a woken keyboard had time to stop.
    async fn writes_after_a_late_wake(&self) -> usize {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let before = self.opened.handle.written_reports().len();
        self.send_idle_and_activity();
        tokio::time::sleep(QUIET).await;
        self.opened.handle.written_reports().len() - before
    }
}

/// A keyboard with `0x8071`, one cluster with a Static effect, and `0x0003`,
/// published in the agent's registry.
struct Keyboard {
    node: String,
    route: DeviceRoute,
    shared: SharedChannel,
    access: DeviceAccess,
    link: Link,
    script: Arc<Script>,
    _io: DeviceIoSignal,
}

fn lighting(color: [u8; 3]) -> Lighting {
    Lighting {
        enabled: true,
        color: Rgb::new(color[0], color[1], color[2]),
        brightness: Percent::MAX,
    }
}

fn access_for(registry: ChannelRegistry) -> (DeviceIoSignal, DeviceAccess) {
    let (io, device_io) = openlogi_hid::device_io_channel();
    let access = DeviceAccess {
        registry,
        device_io,
        ..crate::test_support::device_access()
    };
    (io, access)
}

/// Wait, at most 5 s, for `wait`, and fail with a message that names it.
async fn bounded<T>(what: &str, wait: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), wait)
        .await
        .unwrap_or_else(|_| panic!("timed out after 5 s waiting for {what}"))
}

/// Write `color` through the agent, as a reconnect or the GUI does, and wait
/// for the write.
async fn paint(access: &DeviceAccess, route: &DeviceRoute, color: [u8; 3]) {
    let job = access.op(route).lighting(&lighting(color)).unwrap();
    bounded("the lighting write", job.wait()).await.unwrap();
}

/// Publish a keyboard on a route of its own. No agent write claimed it yet.
async fn unclaimed(name: &str) -> Keyboard {
    let registry = ChannelRegistry::default();
    let route = DeviceRoute::Unifying {
        receiver_uid: name.into(),
        slot: SLOT,
    };
    let node = format!("{name}-node");
    let script = Script::new();
    let (shared, handle, reports) = publish_scripted_channel_with_reports(
        &registry,
        &node,
        route.clone(),
        responder(Arc::clone(&script)),
    )
    .await;
    let (io, access) = access_for(registry);
    Keyboard {
        node,
        route,
        shared,
        access,
        link: Link {
            opened: Arc::new(OpenedScriptedChannel { handle, reports }),
            index: SLOT,
        },
        script,
        _io: io,
    }
}

impl Keyboard {
    /// Wait until the wake listener has opened `0x8071` `opens` times in all.
    async fn listening(&self, opens: usize) {
        assert!(
            until(|| self.link.engine_opens() >= opens).await,
            "the wake listener starts"
        );
    }
}

/// Paint the keyboard as the agent does, which starts its wake listener.
async fn keyboard(name: &str) -> Keyboard {
    let keyboard = unclaimed(name).await;
    paint(&keyboard.access, &keyboard.route, COLOR).await;
    // The write opened `0x8071` once; the listener opens it a second time.
    keyboard.listening(2).await;
    keyboard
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
    keyboard.link.wake().await;
    assert!(
        until(|| keyboard.link.repaints_of(COLOR) > 0).await,
        "no repaint"
    );
    // The write records its lease too, well within its 5 s budget.
    bounded("the repaint to finish", SESSION.settled()).await;
    tokio::time::sleep(QUIET).await;
    assert_eq!(keyboard.link.full_power_writes(), 1);
    assert_eq!(
        keyboard.link.repaints_of(COLOR),
        1,
        "one Static effect per cluster"
    );
}

#[tokio::test]
async fn full_power_reported_after_a_wake_paints_the_lighting_again() {
    let keyboard = keyboard("rgb-wake-power-reset").await;
    keyboard.link.wake().await;
    assert!(
        until(|| keyboard.link.repaints_of(COLOR) > 0).await,
        "no repaint"
    );
    bounded("the repaint to finish", SESSION.settled()).await;

    // The colour of a reload since the wake is the one to paint.
    crate::hardware::set_rgb_repaint(&keyboard.route, Some(lighting(RELOADED)), true);
    keyboard.link.send_power_reset();
    assert!(
        until(|| keyboard.link.repaints_of(RELOADED) > 0).await,
        "no second repaint"
    );
    bounded("the second repaint to finish", SESSION.settled()).await;
    tokio::time::sleep(QUIET).await;
    assert_eq!(keyboard.link.repaints_of(RELOADED), 1);
    assert_eq!(keyboard.link.repaints_of(COLOR), 1);
    assert_eq!(
        keyboard.link.full_power_writes(),
        1,
        "the keyboard already has full power"
    );
}

#[tokio::test]
async fn a_keyboard_paired_into_the_slot_gets_no_wake_and_no_repaint() {
    let keyboard = keyboard("rgb-wake-other-unit").await;
    keyboard.link.wake().await;
    assert!(
        until(|| keyboard.link.repaints_of(COLOR) > 0).await,
        "no repaint"
    );
    bounded("the repaint to record its lease", SESSION.settled()).await;
    assert_eq!(
        (
            keyboard.link.full_power_writes(),
            keyboard.link.repaints_of(COLOR)
        ),
        (1, 1)
    );

    // Another keyboard answers on the same connection and slot.
    keyboard.script.set_unit(OTHER_UNIT);
    keyboard.link.send_idle_and_activity();
    tokio::time::sleep(QUIET).await;
    assert_eq!(keyboard.link.full_power_writes(), 1, "no full power");
    assert_eq!(keyboard.link.repaints_of(COLOR), 1, "no repaint");

    // The keyboard of the claim comes back: the listener still serves it.
    keyboard.script.set_unit(UNIT);
    keyboard.link.wake().await;
    assert!(
        until(|| keyboard.link.repaints_of(COLOR) > 1).await,
        "no second repaint"
    );
    assert_eq!(keyboard.link.full_power_writes(), 2);
}

#[tokio::test]
async fn the_release_stops_the_wake_listener() {
    let keyboard = keyboard("rgb-wake-release").await;
    keyboard.link.wake().await;
    assert!(
        until(|| keyboard.link.repaints_of(COLOR) > 0).await,
        "no repaint"
    );

    bounded("the lease to be forgotten", SESSION.forget(&keyboard.route)).await;
    assert_eq!(keyboard.link.writes_after_a_late_wake().await, 0);
}

#[tokio::test]
async fn a_wake_with_no_configured_lighting_paints_nothing() {
    let keyboard = keyboard("rgb-wake-unconfigured").await;
    crate::hardware::set_rgb_repaint(&keyboard.route, None, true);
    keyboard.link.wake().await;
    tokio::time::sleep(QUIET).await;
    assert_eq!(keyboard.link.full_power_writes(), 1);
    assert_eq!(keyboard.link.repaints_of(COLOR), 0);
}

#[tokio::test]
async fn a_disconnect_stops_the_wake_listener() {
    let keyboard = keyboard("rgb-wake-disconnect").await;
    keyboard.link.wake().await;
    assert!(
        until(|| keyboard.link.repaints_of(COLOR) > 0).await,
        "no repaint"
    );
    bounded("the repaint to record its lease", SESSION.settled()).await;

    withdraw_scripted_channel(&keyboard.access.registry, &keyboard.node);
    assert_eq!(keyboard.link.writes_after_a_late_wake().await, 0);

    // The keyboard comes back through another connection.
    let (_replacement, _handle, _reports) = publish_scripted_channel_with_reports(
        &keyboard.access.registry,
        "rgb-wake-disconnect-replacement",
        keyboard.route.clone(),
        responder(Arc::clone(&keyboard.script)),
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
    keyboard.link.wake().await;
    assert!(
        until(|| keyboard.link.repaints_of(COLOR) > 0).await,
        "no repaint"
    );
    bounded("the repaint to record its lease", SESSION.settled()).await;

    // Inventory unpublishes the node for one pass and publishes the same connection again.
    withdraw_scripted_channel(&keyboard.access.registry, &keyboard.node);
    tokio::time::sleep(Duration::from_millis(100)).await;
    republish_scripted_channel(&keyboard.access.registry, &keyboard.node, &keyboard.shared);
    keyboard.link.wake().await;
    assert_eq!(keyboard.link.full_power_writes(), 2);
}

/// The agent claims `keyboard` with no listener, and returns the lease of the claim.
async fn claim_without_listener(keyboard: &Keyboard) -> openlogi_hid::write::RgbControlLease {
    let write = LightingWrite {
        method: LightingMethod::Auto,
        color: Rgb::new(COLOR[0], COLOR[1], COLOR[2]),
        claim: LightingClaim::Agent,
    };
    bounded(
        "the claim",
        write.apply_on(&keyboard.shared, || false, || true),
    )
    .await
    .unwrap()
    .expect("the keyboard has 0x8071")
}

/// Start the listener of `lease` for `keyboard`. The sender keeps the lease open.
fn start_listener(
    keyboard: &Keyboard,
    lease: openlogi_hid::write::RgbControlLease,
) -> watch::Sender<WakePaint> {
    let (paint, painted) = watch::channel(WakePaint {
        lighting: Some(lighting(COLOR)),
        enabled: true,
    });
    spawn(
        &keyboard.route,
        keyboard.shared.downgrade(),
        keyboard.access.clone(),
        lease,
        painted,
    );
    paint
}

#[tokio::test]
async fn a_retired_connection_is_replaced_and_the_new_one_wakes() {
    let script = Script::new();
    let backend = ScriptedKeyboardBackend::new("rgb-wake-retire-node", responder(script));
    let route = backend.route();
    let registry = ChannelRegistry::default();
    let mut enumerator = Enumerator::with_backend(backend.clone()).with_registry(registry.clone());
    bounded("the first enumeration", enumerator.enumerate())
        .await
        .unwrap();
    assert_eq!(backend.opened().len(), 1, "the first open");
    let index = route.device_index();
    let (_io, access) = access_for(registry.clone());
    paint(&access, &route, COLOR).await;
    let first = Link {
        opened: backend.opened().remove(0),
        index,
    };
    assert!(
        until(|| first.engine_opens() >= 2).await,
        "the wake listener starts"
    );

    // The connection dies: inventory retires it, and opens a replacement once nothing else holds it.
    let shared = registry.lookup(&route).expect("the keyboard is published");
    assert!(registry.report_dead(&shared));
    drop(shared);
    bounded("inventory to open a replacement connection", async {
        while backend.opened().len() < 2 {
            enumerator.enumerate().await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;

    // The reconnect lighting write claims the new connection, and its listener wakes it.
    paint(&access, &route, COLOR).await;
    let second = Link {
        opened: backend.opened().remove(1),
        index,
    };
    assert!(
        until(|| second.engine_opens() >= 2).await,
        "the listener of the new connection starts"
    );
    second.wake().await;
    assert_eq!(second.full_power_writes(), 1);
}

#[tokio::test]
async fn an_unpublish_during_the_listener_start_waits_for_the_same_connection() {
    let keyboard = unclaimed("rgb-wake-start-unpublish").await;
    let lease = claim_without_listener(&keyboard).await;
    let withdraw = {
        let registry = keyboard.access.registry.clone();
        let node = keyboard.node.clone();
        move || withdraw_scripted_channel(&registry, &node)
    };
    *keyboard
        .script
        .on_engine_lookup
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(Box::new(withdraw));
    let opens = keyboard.link.engine_opens();
    let _lease = start_listener(&keyboard, lease);
    // The listener's first open withdraws the route, and so fails.
    assert!(
        until(|| keyboard.link.engine_opens() > opens).await,
        "the listener tries to open"
    );
    assert!(keyboard.access.registry.lookup(&keyboard.route).is_none());

    republish_scripted_channel(&keyboard.access.registry, &keyboard.node, &keyboard.shared);
    keyboard.listening(opens + 2).await;
    keyboard.link.wake().await;
    assert_eq!(keyboard.link.full_power_writes(), 1);
    assert!(
        !keyboard
            .link
            .control_writes()
            .contains(&(HANDED_BACK_CONTROL, FOUND_EVENTS)),
        "an unpublished route keeps power control"
    );
}

#[tokio::test]
async fn a_key_press_wakes_a_keyboard_that_went_idle_during_the_claim() {
    let keyboard = unclaimed("rgb-wake-idle-in-claim").await;
    // Nothing listens until the claim is done, so this idle event is lost.
    let link = Link {
        opened: Arc::clone(&keyboard.link.opened),
        index: keyboard.link.index,
    };
    *keyboard
        .script
        .on_engine_lookup
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(Box::new(move || link.send_idle()));
    paint(&keyboard.access, &keyboard.route, COLOR).await;
    keyboard.listening(2).await;

    bounded("a key press to wake the keyboard", async {
        loop {
            // The keyboard repeats the event; one sent before the subscription is lost too.
            keyboard.link.send_activity();
            if keyboard.link.full_power_writes() > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        until(|| keyboard.link.repaints_of(COLOR) > 0).await,
        "no repaint"
    );
    // The rest of the burst is the same wake.
    tokio::time::sleep(QUIET).await;
    assert_eq!(keyboard.link.full_power_writes(), 1);
}

#[tokio::test]
async fn a_listener_that_cannot_open_gives_power_control_back_once() {
    let keyboard = unclaimed("rgb-wake-open-fails").await;
    let lease = claim_without_listener(&keyboard).await;
    assert_eq!(
        keyboard.link.control_writes(),
        [(CLAIMED_CONTROL, FOUND_EVENTS | 0x06)],
        "the claim takes power control and the activity events"
    );
    keyboard
        .script
        .hide_engine_once
        .store(true, Ordering::SeqCst);
    let _lease = start_listener(&keyboard, lease);

    assert!(
        until(|| keyboard.link.control_writes().len() > 1).await,
        "the agent gives power control back"
    );
    tokio::time::sleep(QUIET).await;
    assert_eq!(
        keyboard.link.control_writes()[1..],
        [(HANDED_BACK_CONTROL, FOUND_EVENTS)],
        "one write, with the flags from before the claim and cluster control, and no retry"
    );
}

#[tokio::test]
async fn a_reload_during_a_first_claim_decides_the_next_wake_paint() {
    let keyboard = unclaimed("rgb-wake-first-claim-reload").await;
    let job = keyboard
        .access
        .op(&keyboard.route)
        .lighting(&lighting(COLOR))
        .unwrap();
    // The reload comes while the write of the old colour runs.
    crate::hardware::set_rgb_repaint(&keyboard.route, Some(lighting(RELOADED)), true);
    bounded("the first claim", job.wait()).await.unwrap();
    keyboard.listening(2).await;

    keyboard.link.wake().await;
    assert!(
        until(|| keyboard.link.repaints_of(RELOADED) > 0).await,
        "the wake paints the reloaded colour"
    );
    assert_eq!(keyboard.link.repaints_of(COLOR), 0, "not the old colour");
}

#[tokio::test]
async fn a_reload_that_removes_the_colour_during_a_first_claim_paints_nothing() {
    let keyboard = unclaimed("rgb-wake-first-claim-removed").await;
    let job = keyboard
        .access
        .op(&keyboard.route)
        .lighting(&lighting(COLOR))
        .unwrap();
    crate::hardware::set_rgb_repaint(&keyboard.route, None, true);
    bounded("the first claim", job.wait()).await.unwrap();
    keyboard.listening(2).await;

    keyboard.link.wake().await;
    tokio::time::sleep(QUIET).await;
    assert_eq!(keyboard.link.repaints_of(COLOR), 0);
    assert_eq!(keyboard.link.repaints_of(RELOADED), 0);
}

#[tokio::test]
async fn a_reload_during_a_reconnect_write_decides_the_next_wake_paint() {
    let keyboard = keyboard("rgb-wake-reconnect-reload").await;
    let job = keyboard
        .access
        .op(&keyboard.route)
        .lighting(&lighting(COLOR))
        .unwrap();
    crate::hardware::set_rgb_repaint(&keyboard.route, Some(lighting(RELOADED)), true);
    bounded("the reconnect write", job.wait()).await.unwrap();

    keyboard.link.wake().await;
    assert!(
        until(|| keyboard.link.repaints_of(RELOADED) > 0).await,
        "the wake paints the reloaded colour"
    );
    assert_eq!(keyboard.link.repaints_of(COLOR), 0, "not the old colour");
}

/// Hold the lighting lock of `route`, as a slow lighting write does, until the
/// sender is used or dropped.
async fn hold_route(route: &DeviceRoute) -> tokio::sync::oneshot::Sender<()> {
    let (free, freed) = tokio::sync::oneshot::channel();
    let (locked, held) = tokio::sync::oneshot::channel();
    LightingJob::spawn(route, move |_| async move {
        let _ = locked.send(());
        let _ = freed.await;
        Ok(())
    })
    .unwrap()
    .detach();
    bounded("the route lock", held).await.unwrap();
    free
}

/// A keyboard that woke once and has its first repaint behind it.
async fn woken_keyboard(name: &str) -> Keyboard {
    let keyboard = keyboard(name).await;
    keyboard.link.wake().await;
    assert!(
        until(|| keyboard.link.repaints_of(COLOR) > 0).await,
        "no repaint"
    );
    bounded("the repaint to finish", SESSION.settled()).await;
    keyboard
}

#[tokio::test]
async fn a_colour_change_wins_over_a_repaint_that_waits_for_the_route() {
    let keyboard = woken_keyboard("rgb-wake-queued-colour").await;
    let free = hold_route(&keyboard.route).await;
    keyboard.link.send_power_reset();
    // The listener gets time to queue its repaint before the colour changes.
    tokio::time::sleep(QUIET).await;
    crate::hardware::set_rgb_repaint(&keyboard.route, Some(lighting(RELOADED)), true);
    free.send(()).unwrap();

    assert!(
        until(|| keyboard.link.repaints_of(RELOADED) > 0).await,
        "the queued repaint writes the newer colour"
    );
    assert_eq!(keyboard.link.repaints_of(COLOR), 1, "not the older colour");
}

#[tokio::test]
async fn a_disable_stops_a_wake_and_a_repaint_that_wait_for_the_route() {
    for (name, event) in [
        (
            "rgb-wake-queued-wake",
            Link::send_idle_and_activity as fn(&Link),
        ),
        ("rgb-wake-queued-repaint", Link::send_power_reset),
    ] {
        let keyboard = woken_keyboard(name).await;
        let free = hold_route(&keyboard.route).await;
        event(&keyboard.link);
        // The listener gets time to queue its write before the disable.
        tokio::time::sleep(QUIET).await;
        crate::hardware::set_rgb_repaint(&keyboard.route, Some(lighting(COLOR)), false);
        free.send(()).unwrap();

        tokio::time::sleep(QUIET).await;
        assert_eq!(keyboard.link.full_power_writes(), 1, "{name}: no wake");
        assert_eq!(keyboard.link.repaints_of(COLOR), 1, "{name}: no repaint");
    }
}

#[tokio::test]
async fn a_key_press_after_a_failed_wake_wakes_without_another_idle_event() {
    let keyboard = woken_keyboard("rgb-wake-failed").await;
    let free = hold_route(&keyboard.route).await;
    keyboard.link.send_idle_and_activity();
    // The route stays busy until the budget of the wake is over.
    tokio::time::sleep(WAKE_BUDGET + Duration::from_millis(200)).await;
    free.send(()).unwrap();
    tokio::time::sleep(QUIET).await;
    assert_eq!(keyboard.link.full_power_writes(), 1, "the wake failed");

    keyboard.link.send_activity();
    assert!(
        until(|| keyboard.link.repaints_of(COLOR) > 1).await,
        "the next key press wakes and paints the keyboard"
    );
    assert_eq!(keyboard.link.full_power_writes(), 2);
}

#[tokio::test]
async fn a_disabled_keyboard_parks_the_listener_until_it_is_enabled() {
    let keyboard = keyboard("rgb-wake-disabled").await;
    crate::hardware::set_rgb_repaint(&keyboard.route, Some(lighting(COLOR)), false);

    let before = keyboard.link.opened.handle.written_reports().len();
    keyboard.link.send_idle_and_activity();
    tokio::time::sleep(QUIET).await;
    assert_eq!(
        keyboard.link.opened.handle.written_reports().len(),
        before,
        "a disabled keyboard gets no report"
    );

    crate::hardware::set_rgb_repaint(&keyboard.route, Some(lighting(COLOR)), true);
    keyboard.link.wake().await;
    assert!(
        until(|| keyboard.link.repaints_of(COLOR) > 0).await,
        "the enabled keyboard is painted again"
    );
    assert_eq!(keyboard.link.full_power_writes(), 1);
}
