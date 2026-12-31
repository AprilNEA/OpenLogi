//! A real peer endpoint drives a generation over loopback QUIC.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use openlogi_core::config::{FlowConfig, FlowPublicKey};
use openlogi_core::device::DeviceKind;
use openlogi_flow::frame::{Envelope, FrameKind, InboundRole};
use openlogi_flow::generated as proto;
use openlogi_flow::sas::PublicKey;
use openlogi_flow::transport::{
    FlowConnection, FlowEndpoint, MachineIdentity, NotificationEvent, PeerTrust, message_envelope,
};
use openlogi_hid::DeviceIoSignal;
use openlogi_ipc::{FlowEdgeOff, FlowLinkState};
use tokio::sync::watch;

use super::{Binding, FlowRuntime, FlowStart, hello};
use crate::flow::devices::InventoryDevice;
use crate::flow::runtime::clipboard::Clipboard;
use crate::flow::test_support::{
    KEYBOARD, config_with_key, configured, no_hardware, record, unit_identity,
};
use crate::observable::ObservableState;
use crate::receiver_access::ReceiverAccess;

mod bolt_round_trip;
mod clipboard;

const WAIT: Duration = Duration::from_secs(5);

fn loopback() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, 0))
}

/// The keyboard as this host sees it.
fn inventory(online: bool) -> Arc<[InventoryDevice]> {
    Arc::from([record(KEYBOARD, DeviceKind::Keyboard, 0x0b, online)])
}

fn request(transfer_id: u64) -> Envelope {
    let mut request = proto::HandoffRequest {
        transfer_id,
        devices: vec![unit_identity(0x0b)],
        ..Default::default()
    };
    let entry = request.entry.get_or_insert_default();
    entry.side = proto::Side::Left.into();
    entry.t = 0.5;
    message_envelope(FrameKind::HandoffRequest, &request).expect("encode the request")
}

async fn call(connection: &FlowConnection, transfer_id: u64) -> proto::HandoffAccept {
    let response = tokio::time::timeout(WAIT, connection.call(request(transfer_id)))
        .await
        .expect("the response arrives in time")
        .expect("the call succeeds");
    assert_eq!(response.kind, FrameKind::HandoffAccept);
    response
        .decode(InboundRole::Notification)
        .expect("decode the accept")
}

/// Skip the whole-state notifications until a handoff result arrives.
async fn next_result(connection: &FlowConnection) -> proto::HandoffResult {
    loop {
        let event = tokio::time::timeout(WAIT, connection.accept_notification())
            .await
            .expect("a notification arrives in time")
            .expect("the connection stays open");
        if let NotificationEvent::Notification(envelope) = event
            && envelope.kind == FrameKind::HandoffResult
        {
            return envelope
                .decode(InboundRole::Notification)
                .expect("decode the result");
        }
    }
}

async fn wait_for_link(observable: &ObservableState, state: FlowLinkState) {
    let mut observations = observable.subscribe();
    tokio::time::timeout(WAIT, async {
        loop {
            let reached = observable
                .snapshot()
                .flow
                .peers
                .first()
                .is_some_and(|peer| peer.state == state);
            if reached {
                return;
            }
            observations.changed().await.expect("the observable lives");
        }
    })
    .await
    .expect("the link state is published in time");
}

/// A running generation.
struct Host {
    runtime: FlowRuntime,
    config: Arc<FlowConfig>,
    inventory: watch::Sender<Arc<[InventoryDevice]>>,
    observable: Arc<ObservableState>,
    receiver_access: ReceiverAccess,
    _device_io: DeviceIoSignal,
}

impl Host {
    /// Start a generation that lists the keyboard as `online`. It dials its
    /// one peer at `peer_address`, or only accepts when there is none.
    fn start(
        local: MachineIdentity,
        remote_key: PublicKey,
        peer_address: Option<SocketAddr>,
        online: bool,
        clipboard: Option<Arc<dyn Clipboard>>,
    ) -> Self {
        let mut parts = config_with_key(
            FlowPublicKey::from_bytes(*remote_key.as_bytes()),
            vec![configured(KEYBOARD, Some(1))],
        )
        .into_parts();
        parts.peers[0].addresses = peer_address.iter().map(ToString::to_string).collect();
        let config = Arc::new(FlowConfig::try_from(parts).expect("valid Flow config"));
        let (inventory_tx, inventory_rx) = watch::channel(inventory(online));
        let observable = Arc::new(ObservableState::new("test".to_owned()));
        let (device_io, hardware) = no_hardware();
        let receiver_access = hardware.receiver_access.clone();
        let runtime = FlowRuntime::start_on(
            FlowStart {
                config: Arc::clone(&config),
                inventory: inventory_rx,
                observable: Arc::clone(&observable),
                hardware,
            },
            Binding {
                identity: local,
                address: loopback(),
                mdns: false,
                // No pointer, as on Wayland or a headless host: receiving must
                // not depend on it.
                probe: false,
                clipboard,
            },
        )
        .expect("start the runtime");
        Self {
            runtime,
            config,
            inventory: inventory_tx,
            observable,
            receiver_access,
            _device_io: device_io,
        }
    }

    async fn stop(self) {
        tokio::time::timeout(WAIT, self.runtime.stop())
            .await
            .expect("the runtime stops in time");
    }
}

/// The peer can sync the clipboard, so whether it is synced is up to the host.
fn bind_peer(remote: MachineIdentity, local_key: PublicKey) -> FlowEndpoint {
    let remote_key = remote.public_key();
    FlowEndpoint::bind(
        loopback(),
        remote,
        PeerTrust::pinned([local_key]),
        hello(remote_key, &[proto::Capability::ClipboardText]),
    )
    .expect("bind the peer")
}

async fn connect(peer: &FlowEndpoint, host: &Host) -> FlowConnection {
    tokio::time::timeout(WAIT, peer.connect(host.runtime.local_addr()))
        .await
        .expect("connect in time")
        .expect("connect")
}

/// A generation and the connected peer that drives it.
struct Rig {
    host: Host,
    connection: FlowConnection,
    _peer: FlowEndpoint,
}

/// Start a generation that lists the keyboard as `online`, and connect its
/// configured peer.
async fn rig(online: bool) -> Rig {
    rig_syncing(online, None).await
}

/// [`rig`] with the clipboard the generation syncs.
async fn rig_syncing(online: bool, clipboard: Option<Arc<dyn Clipboard>>) -> Rig {
    let local = MachineIdentity::generate().expect("local identity");
    let remote = MachineIdentity::generate().expect("peer identity");
    let local_key = local.public_key();
    let host = Host::start(local, remote.public_key(), None, online, clipboard);
    let snapshot = host.observable.snapshot().flow;
    assert!(snapshot.enabled);
    assert_eq!(snapshot.peers.len(), 1);
    assert_eq!(snapshot.peers[0].state, FlowLinkState::Lost);

    let peer = bind_peer(remote, local_key);
    let connection = connect(&peer, &host).await;
    wait_for_link(&host.observable, FlowLinkState::Connected).await;
    Rig {
        host,
        connection,
        _peer: peer,
    }
}

/// Tell the generation which devices the peer holds.
async fn announce_held(connection: &FlowConnection, revision: u64, units: &[u8]) {
    let state = proto::PeerState {
        flow_enabled: true,
        held: units.iter().copied().map(unit_identity).collect(),
        revision,
        ..Default::default()
    };
    let state = message_envelope(FrameKind::PeerState, &state).expect("encode the state");
    tokio::time::timeout(WAIT, connection.notify(state))
        .await
        .expect("the notification is sent in time")
        .expect("the notification is sent");
}

/// Assert that no result arrives while nothing says that the device did.
async fn assert_still_waiting(connection: &FlowConnection) {
    let early = tokio::time::timeout(Duration::from_millis(200), next_result(connection)).await;
    assert!(early.is_err(), "nothing arrived yet: {early:?}");
}

#[tokio::test]
async fn a_peer_hands_a_keyboard_to_this_host() {
    let rig = rig(false).await;
    let connection = &rig.connection;
    // Without a pointer this computer cannot switch at an edge, whatever the
    // hook does, and the snapshot says why.
    tokio::time::timeout(
        WAIT,
        rig.host
            .observable
            .subscribe()
            .wait_for(|observed| observed.snapshot.flow.edge_off == Some(FlowEdgeOff::NoPointer)),
    )
    .await
    .expect("the missing pointer is published in time")
    .expect("the observable lives");

    let accept = call(connection, 41).await;
    assert_eq!(accept.transfer_id, 41);
    assert!(accept.arm_timeout_ms > 0);

    rig.host.inventory.send_replace(inventory(true));
    let result = next_result(connection).await;
    assert_eq!(result.transfer_id, 41);
    assert_eq!(result.outcome, proto::HandoffOutcome::Arrived);

    // A retried request replays the result instead of arming again.
    let replay = call(connection, 41).await;
    assert_eq!(replay.arm_timeout_ms, 0);
    assert_eq!(next_result(connection).await.outcome, result.outcome);

    rig.host.stop().await;
    tokio::time::timeout(WAIT, connection.accept_notification())
        .await
        .expect("the close is seen in time")
        .expect_err("stopping closes the connection");
}

/// The inventory can keep listing a keyboard that left for the peer, and the
/// peer read the keyboard before it asked. The request therefore arms, and the
/// stale listing does not count as an arrival until the peer lets go.
#[tokio::test]
async fn a_stale_listing_neither_refuses_a_handoff_nor_completes_it() {
    let rig = rig(true).await;
    let connection = &rig.connection;
    announce_held(connection, 1, &[0x0b]).await;

    let accept = call(connection, 42).await;
    assert!(accept.arm_timeout_ms > 0);
    assert_still_waiting(connection).await;

    announce_held(connection, 2, &[]).await;
    let result = next_result(connection).await;
    assert_eq!(result.transfer_id, 42);
    assert_eq!(result.outcome, proto::HandoffOutcome::Arrived);
    rig.host.stop().await;
}

/// The peer's first state can arrive after its request. One from before the
/// peer's inventory saw the keyboard must not pass a stale listing here off as
/// an arrival.
#[tokio::test]
async fn a_state_from_before_the_request_does_not_complete_the_handoff() {
    let rig = rig(true).await;
    let connection = &rig.connection;

    let accept = call(connection, 43).await;
    assert!(accept.arm_timeout_ms > 0);
    announce_held(connection, 1, &[]).await;
    assert_still_waiting(connection).await;

    rig.host.inventory.send_replace(inventory(false));
    tokio::time::sleep(Duration::from_millis(50)).await;
    rig.host.inventory.send_replace(inventory(true));
    let result = next_result(connection).await;
    assert_eq!(result.outcome, proto::HandoffOutcome::Arrived);
    rig.host.stop().await;
}

/// Two computers that dial each other at once end up on one of the two
/// connections, and the link never counts as lost. The first state on the
/// connection that stays says nothing about when the peer got a device.
#[tokio::test]
async fn the_first_state_of_a_replacement_connection_takes_no_device() {
    let mut local = MachineIdentity::generate().expect("local identity");
    let mut remote = MachineIdentity::generate().expect("peer identity");
    // The smaller key gives up the connection it dialed.
    if remote.public_key() < local.public_key() {
        std::mem::swap(&mut local, &mut remote);
    }
    let local_key = local.public_key();
    let remote_key = remote.public_key();
    let peer = bind_peer(remote, local_key);
    let address = peer.local_addr().expect("a bound endpoint has an address");
    let host = Host::start(local, remote_key, Some(address), true, None);
    let dialed = tokio::time::timeout(WAIT, peer.accept())
        .await
        .expect("the runtime dials in time")
        .expect("accept the runtime");
    wait_for_link(&host.observable, FlowLinkState::Connected).await;
    announce_held(&dialed, 1, &[]).await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let replacement = connect(&peer, &host).await;
    announce_held(&replacement, 2, &[0x0b]).await;

    let taken = tokio::time::timeout(Duration::from_millis(300), async {
        loop {
            let event = replacement
                .accept_notification()
                .await
                .expect("the replacement stays open");
            if let NotificationEvent::Notification(envelope) = event
                && envelope.kind == FrameKind::PeerState
                && envelope
                    .decode::<proto::PeerState>(InboundRole::Notification)
                    .expect("decode the state")
                    .held
                    .is_empty()
            {
                return;
            }
        }
    })
    .await;
    assert!(taken.is_err(), "the keyboard is still here");
    host.stop().await;
}

/// The pointer thread of a generation that fails to start is not waited for,
/// so it can answer after the next generation's. Its answer must not count.
#[tokio::test]
async fn a_generation_that_cannot_start_reports_no_pointer() {
    let local = MachineIdentity::generate().expect("local identity");
    // A computer cannot be its own peer, so the sessions refuse to start.
    let config = config_with_key(
        FlowPublicKey::from_bytes(*local.public_key().as_bytes()),
        vec![configured(KEYBOARD, Some(1))],
    );
    let (_inventory, inventory) = watch::channel(inventory(false));
    let observable = Arc::new(ObservableState::new("test".to_owned()));
    let before = observable.snapshot().flow.edge_off;
    let (_device_io, hardware) = no_hardware();
    let started = FlowRuntime::start_on(
        FlowStart {
            config: Arc::new(config),
            inventory,
            observable: Arc::clone(&observable),
            hardware,
        },
        Binding {
            identity: local,
            address: loopback(),
            mdns: false,
            probe: false,
            clipboard: None,
        },
    );
    assert!(
        started.is_err(),
        "the sessions refuse this computer's own key"
    );

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_ne!(before, Some(FlowEdgeOff::NoPointer));
    assert_eq!(observable.snapshot().flow.edge_off, before);
}
