//! Two running generations hand a mouse and a keyboard to each other over a
//! simulated radio.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use openlogi_core::config::{FlowConfig, FlowDevice, FlowEdge, FlowLayout, FlowPublicKey};
use openlogi_core::device::DeviceKind;
use openlogi_device::test_support::publish_scripted_channel;
use openlogi_flow::frame::{FrameKind, InboundRole};
use openlogi_flow::generated as proto;
use openlogi_flow::identity::same_device;
use openlogi_flow::sas::PublicKey;
use openlogi_flow::transport::{MachineIdentity, NotificationEvent, RpcEvent};
use openlogi_ipc::FlowLinkState;
use tokio::sync::{mpsc, watch};

use super::{Binding, FlowRuntime, FlowStart, Host, WAIT, loopback, wait_for_link};
use crate::flow::devices::InventoryDevice;
use crate::flow::edge::{EdgeCrossing, Velocity};
use crate::flow::handoff::ARM_TIMEOUT;
use crate::flow::runtime::Event;
use crate::flow::runtime::clipboard::ClipboardSync;
use crate::flow::test_support::{
    KEYBOARD, MOUSE, config_with_key, key, no_hardware, peer, record, slot, unit_identity,
};
use crate::observable::ObservableState;

pub(super) const MOUSE_UNIT: u8 = 0x0a;
pub(super) const KEYBOARD_UNIT: u8 = 0x0b;
pub(super) const LEFT: u8 = 0;
pub(super) const RIGHT: u8 = 1;
/// Where a device is that answers neither host: asleep, or on its way.
pub(super) const NOWHERE: u8 = u8::MAX;
const CHANGE_HOST: u8 = 4;
const DEVICE_INFORMATION: u8 = 5;

/// The device's unit, the host that wrote it, and the host it names.
pub(super) type SwitchWrite = (u8, u8, u8);

/// Both receivers can address the same pairings. A simulated device answers
/// only on the host it is on.
#[derive(Clone)]
pub(super) struct Radio {
    mouse: Arc<AtomicU8>,
    keyboard: Arc<AtomicU8>,
    switches: mpsc::UnboundedSender<SwitchWrite>,
}

impl Radio {
    fn host_of(&self, unit: u8) -> &AtomicU8 {
        match unit {
            MOUSE_UNIT => &self.mouse,
            KEYBOARD_UNIT => &self.keyboard,
            _ => panic!("no device with unit {unit:#04x}"),
        }
    }

    pub(super) fn place(&self, unit: u8, host: u8) {
        self.host_of(unit).store(host, Ordering::SeqCst);
    }

    fn respond(&self, here: u8, unit: u8, request: &[u8]) -> Option<Vec<u8>> {
        if request[1] != unit || self.host_of(unit).load(Ordering::SeqCst) != here {
            return None;
        }
        let mut response = vec![0; 20];
        response[0] = 0x11;
        response[1..4].copy_from_slice(&request[1..4]);
        match (request[2], request[3] >> 4) {
            (0, 1) => {
                response[4] = 4; // HID++ protocol version
                response[6] = request[6];
            }
            (0, 0) => {
                response[4] = match u16::from_be_bytes([request[4], request[5]]) {
                    0x1814 => CHANGE_HOST,
                    0x0003 => DEVICE_INFORMATION,
                    _ => 0,
                };
            }
            (CHANGE_HOST, 0) => response[4..6].copy_from_slice(&[2, here]),
            (CHANGE_HOST, 1) => {
                self.switches.send((unit, here, request[4])).unwrap();
                return None;
            }
            (DEVICE_INFORMATION, 0) => response[5..9].copy_from_slice(&[0, 0, 0, unit]),
            _ => return None,
        }
        Some(response)
    }
}

pub(super) fn listed(keyboard: bool) -> Arc<[InventoryDevice]> {
    Arc::from([
        record(MOUSE, DeviceKind::Mouse, MOUSE_UNIT, true),
        record(KEYBOARD, DeviceKind::Keyboard, KEYBOARD_UNIT, keyboard),
    ])
}

async fn bolt_host(
    identity: MachineIdentity,
    peer_key: PublicKey,
    peer_address: Option<SocketAddr>,
    here: u8,
    keyboard: bool,
    radio: Radio,
    clipboard: ClipboardSync,
) -> Host {
    let devices = [MOUSE, KEYBOARD]
        .map(|name| {
            FlowDevice::new(key(name), slot(here), [(peer(), slot(1 - here))].into())
                .expect("different Easy-Switch slots")
        })
        .to_vec();
    let mut parts =
        config_with_key(FlowPublicKey::from_bytes(*peer_key.as_bytes()), devices).into_parts();
    parts.peers[0].addresses = peer_address.iter().map(ToString::to_string).collect();
    parts.layout = vec![FlowLayout {
        edge: FlowEdge::Right,
        peer: peer(),
    }];

    let listed = listed(keyboard);
    let (device_io, hardware) = no_hardware();
    for device in listed.iter() {
        let radio = radio.clone();
        let unit = device.unit_id.as_bytes()[3];
        publish_scripted_channel(
            &hardware.registry,
            device.key.as_str(),
            device.route.clone().unwrap(),
            move |report| radio.respond(here, unit, report),
        )
        .await;
    }

    let receiver_access = hardware.receiver_access.clone();
    let (inventory, snapshot) = watch::channel(listed);
    let observable = Arc::new(ObservableState::new("test".to_owned()));
    let config = Arc::new(FlowConfig::try_from(parts).unwrap());
    let runtime = FlowRuntime::start_on(
        FlowStart {
            config: Arc::clone(&config),
            inventory: snapshot,
            observable: Arc::clone(&observable),
            hardware,
        },
        Binding {
            identity,
            address: loopback(),
            mdns: false,
            probe: false,
            clipboard,
        },
    )
    .expect("start the Bolt host");
    Host {
        runtime,
        config,
        inventory,
        observable,
        receiver_access,
        _device_io: device_io,
    }
}

/// The mouse starts on the left host although both inventories list it online.
pub(super) struct Pair {
    pub(super) left: Host,
    left_key: PublicKey,
    pub(super) right: Host,
    right_id: MachineIdentity,
    pub(super) radio: Radio,
    switches: mpsc::UnboundedReceiver<SwitchWrite>,
}

impl Pair {
    async fn start() -> Self {
        Self::start_syncing(Default::default()).await
    }

    /// [`Self::start`] with the clipboards the left and the right host sync.
    pub(super) async fn start_syncing(
        [left_clipboard, right_clipboard]: [ClipboardSync; 2],
    ) -> Self {
        let (writes, switches) = mpsc::unbounded_channel();
        let radio = Radio {
            mouse: Arc::new(AtomicU8::new(LEFT)),
            keyboard: Arc::new(AtomicU8::new(LEFT)),
            switches: writes,
        };
        let left_id = MachineIdentity::generate().unwrap();
        let right_id = MachineIdentity::generate().unwrap();
        let (left_key, right_key) = (left_id.public_key(), right_id.public_key());
        let right = bolt_host(
            right_id.clone(),
            left_key,
            None,
            RIGHT,
            false,
            radio.clone(),
            right_clipboard,
        )
        .await;
        let address = Some(right.runtime.local_addr());
        let left = bolt_host(
            left_id,
            right_key,
            address,
            LEFT,
            true,
            radio.clone(),
            left_clipboard,
        )
        .await;
        for host in [&left, &right] {
            wait_for_link(&host.observable, FlowLinkState::Connected).await;
            wait_for_local_hold(host, MOUSE_UNIT, true).await;
        }
        wait_for_local_hold(&left, KEYBOARD_UNIT, true).await;
        Self {
            left,
            left_key,
            right,
            right_id,
            radio,
            switches,
        }
    }

    pub(super) async fn next_switch(&mut self) -> SwitchWrite {
        tokio::time::timeout(WAIT, self.switches.recv())
            .await
            .expect("a device is switched in time")
            .expect("the scripted receivers are still listening")
    }

    async fn assert_no_switch(&mut self) {
        let extra = tokio::time::timeout(Duration::from_millis(300), self.switches.recv()).await;
        assert!(extra.is_err(), "no other device moves: {extra:?}");
    }

    pub(super) async fn stop(self) {
        self.left.stop().await;
        self.right.stop().await;
    }
}

pub(super) async fn cross(host: &Host) {
    cross_at(host, FlowEdge::Right).await;
}

async fn cross_at(host: &Host, side: FlowEdge) {
    let crossing = EdgeCrossing {
        side,
        t: 0.5,
        velocity: Velocity { x: 300.0, y: 0.0 },
    };
    tokio::time::timeout(WAIT, host.runtime.crossings.send(crossing))
        .await
        .expect("the actor takes the crossing in time")
        .expect("the actor is running");
}

pub(super) async fn wait_for_local_hold(host: &Host, unit: u8, held: bool) {
    let mut state = host.runtime.published_state.clone();
    tokio::time::timeout(
        ARM_TIMEOUT,
        state.wait_for(|state| {
            state
                .peer_state
                .held
                .iter()
                .any(|id| same_device(id, &unit_identity(unit)).unwrap())
                == held
        }),
    )
    .await
    .expect("the physical arrival must update the peer-visible holder before the deadline")
    .expect("the Flow actor stays live");
}

#[tokio::test]
async fn bolt_round_trip_with_both_inventories_still_online() {
    let mut pair = Pair::start().await;
    // The keyboard is out of the way: only the mouse moves here.
    pair.radio.place(KEYBOARD_UNIT, NOWHERE);
    pair.left.inventory.send_replace(listed(false));
    wait_for_local_hold(&pair.left, KEYBOARD_UNIT, false).await;

    for (from, to) in [(LEFT, RIGHT), (RIGHT, LEFT)] {
        let hosts = [&pair.left, &pair.right];
        cross(hosts[usize::from(from)]).await;
        assert_eq!(pair.next_switch().await, (MOUSE_UNIT, from, to));
        let hosts = [&pair.left, &pair.right];
        let (sender, receiver) = (hosts[usize::from(from)], hosts[usize::from(to)]);
        assert!(
            receiver
                .runtime
                .published_state
                .borrow()
                .peer_state
                .held
                .is_empty(),
            "the stale online row must not advertise arrival before the radio moves"
        );
        pair.radio.place(MOUSE_UNIT, to);
        wait_for_local_hold(receiver, MOUSE_UNIT, true).await;
        wait_for_local_hold(sender, MOUSE_UNIT, false).await;
    }

    // Flow had no offline-to-online inventory transition on either host.
    assert!(pair.left.inventory.borrow()[0].online && pair.right.inventory.borrow()[0].online);
    pair.assert_no_switch().await;
    pair.stop().await;
}

/// The keyboard follows while the returning mouse is still being prepared.
#[tokio::test]
async fn a_follow_up_crossing_a_return_crossing_rejoins_the_mouse() {
    let mut pair = Pair::start().await;
    pair.radio.place(KEYBOARD_UNIT, NOWHERE);
    pair.left.inventory.send_replace(listed(false));
    wait_for_local_hold(&pair.left, KEYBOARD_UNIT, false).await;
    cross(&pair.left).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, LEFT, RIGHT));
    pair.radio.place(MOUSE_UNIT, RIGHT);
    wait_for_local_hold(&pair.right, MOUSE_UNIT, true).await;
    wait_for_local_hold(&pair.left, MOUSE_UNIT, false).await;

    let mouse_route = listed(true)[0].route.clone().unwrap();
    let write = tokio::time::timeout(
        WAIT,
        pair.right.receiver_access.acquire_for_io(&mouse_route),
    )
    .await
    .unwrap();
    cross(&pair.right).await;
    tokio::time::timeout(WAIT, pair.right.receiver_access.requested_for(&mouse_route))
        .await
        .expect("the returning mouse is being prepared");

    pair.radio.place(KEYBOARD_UNIT, LEFT);
    pair.left.inventory.send_replace(listed(true));
    assert_eq!(pair.next_switch().await, (KEYBOARD_UNIT, LEFT, RIGHT));
    pair.radio.place(KEYBOARD_UNIT, RIGHT);
    pair.left.inventory.send_replace(listed(false));
    pair.right.inventory.send_replace(listed(true));

    drop(write);
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, RIGHT, LEFT));
    pair.radio.place(MOUSE_UNIT, LEFT);
    wait_for_local_hold(&pair.left, MOUSE_UNIT, true).await;
    wait_for_local_hold(&pair.right, KEYBOARD_UNIT, true).await;
    assert_eq!(pair.next_switch().await, (KEYBOARD_UNIT, RIGHT, LEFT));
    pair.radio.place(KEYBOARD_UNIT, LEFT);
    pair.left.inventory.send_replace(listed(true));
    pair.right.inventory.send_replace(listed(false));
    wait_for_local_hold(&pair.left, KEYBOARD_UNIT, true).await;
    pair.assert_no_switch().await;
    pair.stop().await;
}

/// A request alone must not erase the plan for the mouse that never moved.
#[tokio::test]
async fn a_follow_up_survives_a_return_transfer_that_moves_nothing() {
    let mut pair = Pair::start().await;
    cross(&pair.left).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, LEFT, RIGHT));
    pair.radio.place(MOUSE_UNIT, RIGHT);
    assert_eq!(pair.next_switch().await, (KEYBOARD_UNIT, LEFT, RIGHT));
    pair.radio.place(KEYBOARD_UNIT, RIGHT);
    pair.left.inventory.send_replace(listed(false));
    pair.right.inventory.send_replace(listed(true));
    wait_for_local_hold(&pair.right, MOUSE_UNIT, true).await;
    wait_for_local_hold(&pair.right, KEYBOARD_UNIT, true).await;

    pair.radio.place(KEYBOARD_UNIT, NOWHERE);
    pair.right.inventory.send_replace(listed(false));
    wait_for_local_hold(&pair.right, KEYBOARD_UNIT, false).await;
    cross(&pair.right).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, RIGHT, LEFT));
    pair.radio.place(MOUSE_UNIT, LEFT);
    wait_for_local_hold(&pair.left, MOUSE_UNIT, true).await;
    wait_for_local_hold(&pair.right, MOUSE_UNIT, false).await;
    pair.assert_no_switch().await;

    cross(&pair.left).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, LEFT, RIGHT));
    // No radio movement follows the write. The receiver's arrival deadline
    // restores the mouse's last confirmed location.
    pair.radio.place(KEYBOARD_UNIT, RIGHT);
    pair.right.inventory.send_replace(listed(true));
    let rejoin = tokio::time::timeout(
        crate::flow::handoff::LATE_ARRIVAL + WAIT,
        pair.switches.recv(),
    )
    .await;
    assert_eq!(rejoin, Ok(Some((KEYBOARD_UNIT, RIGHT, LEFT))));
    pair.radio.place(KEYBOARD_UNIT, LEFT);
    pair.left.inventory.send_replace(listed(true));
    pair.right.inventory.send_replace(listed(false));
    wait_for_local_hold(&pair.left, KEYBOARD_UNIT, true).await;
    pair.assert_no_switch().await;
    pair.stop().await;
}

/// The user moves the other computer to the left side and hands over only the
/// mouse from now on. Both apply to the next crossing, on the connection that is
/// already there.
#[tokio::test]
async fn an_edited_layout_and_device_list_apply_without_reconnecting() {
    let mut pair = Pair::start().await;
    let mut parts = (*pair.left.config).clone().into_parts();
    parts.layout[0].edge = FlowEdge::Left;
    parts.devices.retain(|device| *device.key() == key(MOUSE));
    pair.left
        .runtime
        .reconfigure(Arc::new(FlowConfig::try_from(parts).unwrap()));
    wait_for_local_hold(&pair.left, KEYBOARD_UNIT, false).await;

    cross(&pair.left).await;
    pair.assert_no_switch().await;
    cross_at(&pair.left, FlowEdge::Left).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, LEFT, RIGHT));
    pair.radio.place(MOUSE_UNIT, RIGHT);
    wait_for_local_hold(&pair.right, MOUSE_UNIT, true).await;
    pair.assert_no_switch().await;
    pair.stop().await;
}

/// The user takes the mouse out of Flow on the computer it is on its way to. It
/// was accepted, so it still arrives, and the other computer hears of it.
#[tokio::test]
async fn a_mouse_taken_out_of_flow_while_it_crosses_still_arrives() {
    let mut pair = Pair::start().await;
    cross(&pair.left).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, LEFT, RIGHT));

    let mut parts = (*pair.right.config).clone().into_parts();
    parts.devices.retain(|device| *device.key() != key(MOUSE));
    pair.right
        .runtime
        .reconfigure(Arc::new(FlowConfig::try_from(parts).unwrap()));
    tokio::time::sleep(Duration::from_millis(100)).await;
    pair.radio.place(MOUSE_UNIT, RIGHT);
    wait_for_local_hold(&pair.left, MOUSE_UNIT, false).await;
    // The edit applies once the mouse arrived.
    wait_for_local_hold(&pair.right, MOUSE_UNIT, false).await;
    pair.stop().await;
}

/// A keyboard that sleeps while the mouse crosses cannot be switched, and it
/// wakes on the computer it was on. It follows the mouse then, once.
#[tokio::test]
async fn a_keyboard_that_slept_through_a_crossing_follows_when_it_wakes() {
    let mut pair = Pair::start().await;
    pair.radio.place(KEYBOARD_UNIT, NOWHERE);
    pair.left.inventory.send_replace(listed(false));
    wait_for_local_hold(&pair.left, KEYBOARD_UNIT, false).await;

    cross(&pair.left).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, LEFT, RIGHT));
    pair.radio.place(MOUSE_UNIT, RIGHT);
    wait_for_local_hold(&pair.right, MOUSE_UNIT, true).await;
    pair.assert_no_switch().await;

    pair.radio.place(KEYBOARD_UNIT, LEFT);
    pair.left.inventory.send_replace(listed(true));
    assert_eq!(pair.next_switch().await, (KEYBOARD_UNIT, LEFT, RIGHT));
    pair.radio.place(KEYBOARD_UNIT, RIGHT);
    wait_for_local_hold(&pair.right, KEYBOARD_UNIT, true).await;
    pair.left.inventory.send_replace(listed(false));

    // The user brings the keyboard back with its Easy-Switch key.
    pair.radio.place(KEYBOARD_UNIT, LEFT);
    pair.left.inventory.send_replace(listed(true));
    wait_for_local_hold(&pair.left, KEYBOARD_UNIT, true).await;
    pair.assert_no_switch().await;
    pair.stop().await;
}

/// The other computer goes away with the mouse, and the user types on here. The
/// keyboard must not leave in the middle of that when the computer comes back.
#[tokio::test]
async fn a_keyboard_in_use_stays_when_the_peer_comes_back() {
    let mut pair = Pair::start().await;
    pair.radio.place(KEYBOARD_UNIT, NOWHERE);
    pair.left.inventory.send_replace(listed(false));
    wait_for_local_hold(&pair.left, KEYBOARD_UNIT, false).await;
    cross(&pair.left).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, LEFT, RIGHT));
    pair.radio.place(MOUSE_UNIT, RIGHT);
    wait_for_local_hold(&pair.right, MOUSE_UNIT, true).await;
    wait_for_local_hold(&pair.left, MOUSE_UNIT, false).await;

    pair.right.stop().await;
    wait_for_link(&pair.left.observable, FlowLinkState::Lost).await;
    pair.radio.place(KEYBOARD_UNIT, LEFT);
    pair.left.inventory.send_replace(listed(true));
    wait_for_local_hold(&pair.left, KEYBOARD_UNIT, true).await;

    pair.right = bolt_host(
        pair.right_id.clone(),
        pair.left_key,
        Some(pair.left.runtime.local_addr()),
        RIGHT,
        false,
        pair.radio.clone(),
        ClipboardSync::default(),
    )
    .await;
    wait_for_link(&pair.left.observable, FlowLinkState::Connected).await;
    pair.assert_no_switch().await;
    pair.stop().await;
}

/// A waking keyboard cannot follow yet because its settings are being written,
/// and the mouse comes back in the meantime. The keyboard stays with it.
#[tokio::test]
async fn a_keyboard_about_to_follow_stays_when_the_mouse_comes_back() {
    let mut pair = Pair::start().await;
    pair.radio.place(KEYBOARD_UNIT, NOWHERE);
    pair.left.inventory.send_replace(listed(false));
    wait_for_local_hold(&pair.left, KEYBOARD_UNIT, false).await;
    cross(&pair.left).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, LEFT, RIGHT));
    pair.radio.place(MOUSE_UNIT, RIGHT);
    wait_for_local_hold(&pair.right, MOUSE_UNIT, true).await;
    wait_for_local_hold(&pair.left, MOUSE_UNIT, false).await;

    let awake = listed(true);
    let route = awake[1].route.clone().unwrap();
    let write = tokio::time::timeout(WAIT, pair.left.receiver_access.acquire_for_io(&route))
        .await
        .expect("nothing else uses the keyboard");
    pair.radio.place(KEYBOARD_UNIT, LEFT);
    pair.left.inventory.send_replace(awake);
    tokio::time::timeout(WAIT, pair.left.receiver_access.requested_for(&route))
        .await
        .expect("the keyboard is about to follow");

    cross(&pair.right).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, RIGHT, LEFT));
    drop(write);
    pair.radio.place(MOUSE_UNIT, LEFT);
    wait_for_local_hold(&pair.left, MOUSE_UNIT, true).await;
    pair.assert_no_switch().await;
    pair.stop().await;
}

/// An accepted return must refund a follow-up that it paused before any write.
#[tokio::test]
async fn a_paused_keyboard_resumes_when_the_returning_mouse_never_moves() {
    let mut pair = Pair::start().await;
    pair.radio.place(KEYBOARD_UNIT, NOWHERE);
    pair.left.inventory.send_replace(listed(false));
    wait_for_local_hold(&pair.left, KEYBOARD_UNIT, false).await;
    cross(&pair.left).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, LEFT, RIGHT));
    pair.radio.place(MOUSE_UNIT, RIGHT);
    wait_for_local_hold(&pair.right, MOUSE_UNIT, true).await;
    wait_for_local_hold(&pair.left, MOUSE_UNIT, false).await;

    let awake = listed(true);
    let route = awake[1].route.clone().unwrap();
    let write = tokio::time::timeout(WAIT, pair.left.receiver_access.acquire_for_io(&route))
        .await
        .expect("nothing else uses the keyboard");
    pair.radio.place(KEYBOARD_UNIT, LEFT);
    pair.left.inventory.send_replace(awake);
    tokio::time::timeout(WAIT, pair.left.receiver_access.requested_for(&route))
        .await
        .expect("the keyboard is about to follow");

    cross(&pair.right).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, RIGHT, LEFT));
    // The accepted return pauses the keyboard, but the mouse stays at RIGHT.
    drop(write);
    let resumed = tokio::time::timeout(
        crate::flow::handoff::LATE_ARRIVAL + WAIT,
        pair.switches.recv(),
    )
    .await;
    assert_eq!(resumed, Ok(Some((KEYBOARD_UNIT, LEFT, RIGHT))));
    pair.radio.place(KEYBOARD_UNIT, RIGHT);
    pair.left.inventory.send_replace(listed(false));
    pair.right.inventory.send_replace(listed(true));
    wait_for_local_hold(&pair.right, KEYBOARD_UNIT, true).await;
    pair.assert_no_switch().await;
    pair.stop().await;
}

/// A keyboard already in flight follows the mouse's next crossing.
#[tokio::test]
async fn a_quick_return_does_not_wait_for_the_keyboard_and_does_not_lose_it() {
    let mut pair = Pair::start().await;

    cross(&pair.left).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, LEFT, RIGHT));
    pair.radio.place(MOUSE_UNIT, RIGHT);
    assert_eq!(pair.next_switch().await, (KEYBOARD_UNIT, LEFT, RIGHT));
    pair.radio.place(KEYBOARD_UNIT, NOWHERE);
    pair.left.inventory.send_replace(listed(false));
    wait_for_local_hold(&pair.right, MOUSE_UNIT, true).await;

    let returned = tokio::time::Instant::now();
    cross(&pair.right).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, RIGHT, LEFT));
    assert!(returned.elapsed() < ARM_TIMEOUT / 2);
    pair.radio.place(MOUSE_UNIT, LEFT);
    wait_for_local_hold(&pair.left, MOUSE_UNIT, true).await;

    pair.radio.place(KEYBOARD_UNIT, RIGHT);
    pair.right.inventory.send_replace(listed(true));
    assert_eq!(pair.next_switch().await, (KEYBOARD_UNIT, RIGHT, LEFT));
    pair.radio.place(KEYBOARD_UNIT, LEFT);
    pair.left.inventory.send_replace(listed(true));
    wait_for_local_hold(&pair.left, KEYBOARD_UNIT, true).await;
    pair.assert_no_switch().await;
    pair.stop().await;
}

#[tokio::test]
async fn a_keyboard_arriving_without_its_mouse_returns_to_the_mouse() {
    let mut pair = Pair::start().await;
    cross(&pair.left).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, LEFT, RIGHT));
    // Only the keyboard moves; the mouse write did not take effect.
    assert_eq!(pair.next_switch().await, (KEYBOARD_UNIT, LEFT, RIGHT));
    pair.radio.place(KEYBOARD_UNIT, RIGHT);
    pair.left.inventory.send_replace(listed(false));
    pair.right.inventory.send_replace(listed(true));
    wait_for_local_hold(&pair.right, KEYBOARD_UNIT, true).await;
    let rejoin = tokio::time::timeout(
        crate::flow::handoff::LATE_ARRIVAL + WAIT,
        pair.switches.recv(),
    )
    .await;
    assert_eq!(rejoin, Ok(Some((KEYBOARD_UNIT, RIGHT, LEFT))));
    pair.radio.place(KEYBOARD_UNIT, LEFT);
    pair.left.inventory.send_replace(listed(true));
    pair.right.inventory.send_replace(listed(false));
    wait_for_local_hold(&pair.left, KEYBOARD_UNIT, true).await;
    pair.assert_no_switch().await;
    pair.stop().await;
}

#[tokio::test]
async fn an_old_peer_state_must_not_erase_a_returned_keyboards_next_follow_up() {
    let mut pair = Pair::start().await;
    // Delay only peer states after they have crossed the real QUIC connection.
    // Requests and results keep flowing into the real actors.
    pair.left.runtime.tasks[1].abort();
    let peer = pair.right_id.public_key();
    let handle = pair.left.runtime.sessions.peer(peer).unwrap();
    let connection = handle.connection().unwrap();
    let events = pair.left.runtime.events.clone();
    let routed = events.clone();
    let (states, mut delayed) = mpsc::unbounded_channel();
    let (release, released) = watch::channel(false);
    let reader = tokio::spawn(async move {
        loop {
            tokio::select! {
                rpc = connection.accept_rpc_stream() => {
                    let Ok(inbound) = rpc else { break };
                    let Ok(RpcEvent::Request(rpc)) = inbound.read().await else { break };
                    routed.send(Event::Request { peer, rpc }).await.unwrap();
                }
                notification = connection.accept_notification_stream() => {
                    let Ok(inbound) = notification else { break };
                    let Ok(NotificationEvent::Notification(envelope)) = inbound.read().await else { break };
                    if envelope.kind == FrameKind::PeerState && !*released.borrow() {
                        states.send(envelope).unwrap();
                    } else {
                        routed.send(Event::Notification { peer, envelope }).await.unwrap();
                    }
                }
            }
        }
    });

    cross(&pair.left).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, LEFT, RIGHT));
    pair.radio.place(MOUSE_UNIT, RIGHT);
    wait_for_local_hold(&pair.right, MOUSE_UNIT, true).await;
    assert_eq!(pair.next_switch().await, (KEYBOARD_UNIT, LEFT, RIGHT));
    pair.radio.place(KEYBOARD_UNIT, RIGHT);
    pair.left.inventory.send_replace(listed(false));
    pair.right.inventory.send_replace(listed(true));
    wait_for_local_hold(&pair.right, KEYBOARD_UNIT, true).await;
    wait_for_local_hold(&pair.left, MOUSE_UNIT, false).await;
    // Forward the earlier mouse-only states, but retain the real state in which
    // RIGHT first held the keyboard. That state predates its return request.
    let old_both = loop {
        let envelope = tokio::time::timeout(WAIT, delayed.recv())
            .await
            .unwrap()
            .unwrap();
        let state = envelope
            .decode::<proto::PeerState>(InboundRole::Notification)
            .unwrap();
        if state
            .held
            .iter()
            .any(|id| same_device(id, &unit_identity(KEYBOARD_UNIT)).unwrap())
        {
            break envelope;
        }
        events
            .send(Event::Notification { peer, envelope })
            .await
            .unwrap();
    };

    cross(&pair.right).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, RIGHT, LEFT));
    pair.radio.place(MOUSE_UNIT, LEFT);
    assert_eq!(pair.next_switch().await, (KEYBOARD_UNIT, RIGHT, LEFT));
    pair.radio.place(KEYBOARD_UNIT, LEFT);
    pair.left.inventory.send_replace(listed(true));
    pair.right.inventory.send_replace(listed(false));
    wait_for_local_hold(&pair.left, KEYBOARD_UNIT, true).await;
    wait_for_local_hold(&pair.right, MOUSE_UNIT, false).await;

    pair.radio.place(KEYBOARD_UNIT, NOWHERE);
    pair.left.inventory.send_replace(listed(false));
    wait_for_local_hold(&pair.left, KEYBOARD_UNIT, false).await;
    cross(&pair.left).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, LEFT, RIGHT));
    pair.radio.place(MOUSE_UNIT, RIGHT);
    wait_for_local_hold(&pair.right, MOUSE_UNIT, true).await;
    wait_for_local_hold(&pair.left, MOUSE_UNIT, false).await;

    // A state from before RIGHT's return request arrives after that return.
    for envelope in std::iter::once(old_both).chain(std::iter::from_fn(|| delayed.try_recv().ok()))
    {
        events
            .send(Event::Notification { peer, envelope })
            .await
            .unwrap();
    }
    release.send_replace(true);
    pair.radio.place(KEYBOARD_UNIT, LEFT);
    pair.left.inventory.send_replace(listed(true));
    wait_for_local_hold(&pair.left, KEYBOARD_UNIT, true).await;
    let rejoin = tokio::time::timeout(
        crate::flow::handoff::LATE_ARRIVAL + WAIT,
        pair.switches.recv(),
    )
    .await;
    assert_eq!(rejoin, Ok(Some((KEYBOARD_UNIT, LEFT, RIGHT))));
    pair.radio.place(KEYBOARD_UNIT, RIGHT);
    pair.left.inventory.send_replace(listed(false));
    pair.right.inventory.send_replace(listed(true));
    wait_for_local_hold(&pair.right, KEYBOARD_UNIT, true).await;
    pair.assert_no_switch().await;
    reader.abort();
    pair.stop().await;
}
