use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use openlogi_core::config::{FlowConfig, FlowEdge, FlowLayout, FlowPublicKey};
use openlogi_core::device::DeviceKind;
use openlogi_flow::frame::{FrameKind, InboundRole};
use openlogi_flow::generated as proto;
use openlogi_flow::transport::{
    FlowConnection, FlowEndpoint, MachineIdentity, NotificationEvent, PeerTrust,
};
use openlogi_ipc::{FlowLinkState, FlowStatus};

use super::{FlowController, FlowInput, FlowRuntime, FlowStart, supervise};
use crate::flow::runtime::{Binding, hello};
use crate::flow::test_support::{
    KEYBOARD, MOUSE, config_with_key, configured, no_hardware, peer, record,
};
use crate::observable::ObservableState;

const WAIT: Duration = Duration::from_secs(5);

/// A disabled configuration whose peer has key `[byte; 32]`. Disabled, so
/// the supervisor never binds a socket or touches the identity file.
fn disabled(byte: u8) -> FlowConfig {
    let mut config = config_with_key(FlowPublicKey::from_bytes([byte; 32]), Vec::new());
    config.enabled = false;
    config
}

fn controller(config: &FlowConfig) -> (FlowController, Arc<ObservableState>) {
    let observable = Arc::new(ObservableState::new("test".to_owned()));
    let (_device_io, hardware) = no_hardware();
    let controller = FlowController::new(
        config,
        Arc::clone(&observable),
        hardware.registry,
        hardware.channel_pool,
        hardware.receiver_access,
        hardware.device_io,
    );
    (controller, observable)
}

async fn wait_for_status(observable: &ObservableState, reached: impl Fn(&FlowStatus) -> bool) {
    let mut observations = observable.subscribe();
    tokio::time::timeout(WAIT, async {
        while !reached(&observable.snapshot().flow) {
            observations.changed().await.expect("the observable lives");
        }
    })
    .await
    .expect("the Flow status changes in time");
}

#[tokio::test]
async fn a_dormant_controller_reports_its_peers_as_lost() {
    let config = disabled(1);
    let (controller, observable) = controller(&config);
    controller.arm();

    wait_for_status(&observable, |status| status.peers.len() == 1).await;
    let status = observable.snapshot().flow;
    assert!(!status.enabled);
    assert_eq!(status.peers[0].state, FlowLinkState::Lost);
    assert_eq!(
        status.peers[0].public_key,
        FlowPublicKey::from_bytes([1; 32])
    );
    tokio::time::timeout(WAIT, controller.shutdown())
        .await
        .expect("the supervisor stops in time");
}

#[tokio::test]
async fn a_configuration_change_reaches_the_supervisor() {
    let (controller, observable) = controller(&disabled(1));
    controller.arm();
    wait_for_status(&observable, |status| status.peers.len() == 1).await;

    controller.update_config(&disabled(2));
    wait_for_status(&observable, |status| {
        status
            .peers
            .first()
            .is_some_and(|peer| peer.public_key == FlowPublicKey::from_bytes([2; 32]))
    })
    .await;
    controller.shutdown().await;
}

/// Wait until the peer hears on `connection` that this host holds `count`
/// devices.
async fn wait_for_held(connection: &FlowConnection, count: usize) {
    tokio::time::timeout(WAIT, async {
        loop {
            let event = connection
                .accept_notification()
                .await
                .expect("the connection stays open");
            if let NotificationEvent::Notification(envelope) = event
                && envelope.kind == FrameKind::PeerState
                && envelope
                    .decode::<proto::PeerState>(InboundRole::Notification)
                    .expect("decode the state")
                    .held
                    .len()
                    == count
            {
                return;
            }
        }
    })
    .await
    .expect("the peer hears of the devices in time");
}

/// Moving the other computer and taking a device out of Flow apply on the
/// connection that is there. A changed peer does not.
#[tokio::test]
async fn only_a_change_to_the_connections_ends_them() {
    let loopback = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    let local = MachineIdentity::generate().expect("local identity");
    let remote = MachineIdentity::generate().expect("peer identity");
    let remote_key = remote.public_key();
    let peer_endpoint = FlowEndpoint::bind(
        loopback,
        remote,
        PeerTrust::pinned([local.public_key()]),
        hello(remote_key, &[]),
    )
    .expect("bind the peer");
    let mut parts = config_with_key(
        FlowPublicKey::from_bytes(*remote_key.as_bytes()),
        vec![configured(KEYBOARD, Some(1))],
    )
    .into_parts();
    let address = peer_endpoint.local_addr().expect("a bound address");
    parts.peers[0].addresses = vec![address.to_string()];
    parts.layout = vec![FlowLayout {
        edge: FlowEdge::Right,
        peer: peer(),
    }];
    let (controller, _observable) =
        controller(&FlowConfig::try_from(parts.clone()).expect("valid Flow config"));
    controller.update_devices(vec![record(KEYBOARD, DeviceKind::Keyboard, 0x0b, true)]);
    let supervisor = tokio::spawn(supervise(
        Arc::clone(&controller.inner),
        move |inner, config| {
            let identity = local.clone();
            async move {
                let started = FlowRuntime::start_on(
                    FlowStart {
                        config,
                        inventory: inner.inventory.subscribe(),
                        observable: Arc::clone(&inner.observable),
                        hardware: inner.hardware.clone(),
                    },
                    Binding {
                        identity,
                        address: loopback,
                        mdns: false,
                        probe: false,
                        clipboard: None,
                    },
                );
                Some(started.expect("start the generation"))
            }
        },
    ));
    let connection = tokio::time::timeout(WAIT, peer_endpoint.accept())
        .await
        .expect("the generation dials in time")
        .expect("accept it");
    wait_for_held(&connection, 1).await;

    parts.layout[0].edge = FlowEdge::Left;
    parts.devices.clear();
    controller.update_config(&FlowConfig::try_from(parts.clone()).expect("valid Flow config"));
    wait_for_held(&connection, 0).await;

    parts.peers[0].addresses.clear();
    controller.update_config(&FlowConfig::try_from(parts).expect("valid Flow config"));
    tokio::time::timeout(WAIT, async {
        while connection.accept_notification().await.is_ok() {}
    })
    .await
    .expect("another peer ends the connection");
    controller.shutdown().await;
    tokio::time::timeout(WAIT, supervisor)
        .await
        .expect("the supervisor stops in time")
        .expect("the supervisor does not panic");
}

#[tokio::test]
async fn equal_updates_wake_nobody() {
    let config = disabled(1);
    let (controller, _observable) = controller(&config);
    let mut configs = controller.inner.config.subscribe();
    let mut inventories = controller.inner.inventory.subscribe();

    controller.update_config(&config);
    controller.update_devices(Vec::new());
    assert!(!configs.has_changed().expect("the controller lives"));
    assert!(!inventories.has_changed().expect("the controller lives"));

    let mut changed = config.clone();
    changed.require_modifier = true;
    controller.update_config(&changed);
    let mouse = record(MOUSE, DeviceKind::Mouse, 0x0a, true);
    controller.update_devices(vec![mouse.clone()]);
    assert!(configs.has_changed().expect("the controller lives"));
    assert!(inventories.has_changed().expect("the controller lives"));
    configs.mark_unchanged();
    inventories.mark_unchanged();

    controller.update_devices(vec![mouse]);
    assert!(!inventories.has_changed().expect("the controller lives"));
}

#[tokio::test]
async fn arming_after_shutdown_starts_nothing() {
    let (controller, observable) = controller(&disabled(1));
    controller.shutdown().await;
    controller.arm();

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(observable.snapshot().flow.peers.is_empty());
    assert!(
        controller
            .inner
            .supervisor
            .lock()
            .expect("not poisoned")
            .is_none()
    );
}

#[test]
fn motion_without_a_generation_is_dropped() {
    FlowInput::default().moved();
}
