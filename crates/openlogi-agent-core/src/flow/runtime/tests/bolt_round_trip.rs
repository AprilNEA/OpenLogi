use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use openlogi_core::config::{FlowConfig, FlowDevice, FlowEdge, FlowLayout, FlowPublicKey};
use openlogi_core::device::DeviceKind;
use openlogi_device::test_support::publish_scripted_channel;
use openlogi_flow::identity::same_device;
use openlogi_flow::sas::PublicKey;
use openlogi_flow::transport::MachineIdentity;
use openlogi_ipc::FlowLinkState;
use tokio::sync::{mpsc, watch};

use super::{Binding, FlowRuntime, FlowStart, Host, WAIT, loopback, wait_for_link};
use crate::flow::edge::{EdgeCrossing, EdgeSide, Velocity};
use crate::flow::handoff::ARM_TIMEOUT;
use crate::flow::test_support::{
    MOUSE, config_with_key, key, no_hardware, peer, record, slot, unit_identity,
};
use crate::observable::ObservableState;

const UNIT: u8 = 0x0a;
const CHANGE_HOST: u8 = 4;
const DEVICE_INFORMATION: u8 = 5;

/// Both receivers can address the same pairing. The simulated radio answers
/// only on the host selected by the most recent ChangeHost write.
#[derive(Clone)]
struct Radio {
    current_host: Arc<AtomicU8>,
    switches: mpsc::UnboundedSender<(u8, u8)>,
}

impl Radio {
    fn respond(&self, here: u8, request: &[u8]) -> Option<Vec<u8>> {
        if request[1] != UNIT || self.current_host.load(Ordering::SeqCst) != here {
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
                self.switches.send((here, request[4])).unwrap();
                return None;
            }
            (DEVICE_INFORMATION, 0) => response[5..9].copy_from_slice(&[0, 0, 0, UNIT]),
            _ => return None,
        }
        Some(response)
    }
}

async fn bolt_host(
    identity: MachineIdentity,
    peer_key: PublicKey,
    peer_address: Option<SocketAddr>,
    here: u8,
    radio: Radio,
) -> Host {
    let mouse = FlowDevice::new(key(MOUSE), slot(here), [(peer(), slot(1 - here))].into())
        .expect("different Easy-Switch slots");
    let mut parts =
        config_with_key(FlowPublicKey::from_bytes(*peer_key.as_bytes()), vec![mouse]).into_parts();
    parts.peers[0].addresses = peer_address.iter().map(ToString::to_string).collect();
    parts.layout = vec![FlowLayout {
        edge: FlowEdge::Right,
        peer: peer(),
    }];

    let listed = record(MOUSE, DeviceKind::Mouse, UNIT, true);
    let route = listed.route.clone().unwrap();
    let (inventory, snapshot) = watch::channel(Arc::from([listed]));
    let (device_io, hardware) = no_hardware();
    publish_scripted_channel(
        &hardware.registry,
        "round-trip-bolt",
        route,
        move |report| radio.respond(here, report),
    )
    .await;

    let observable = Arc::new(ObservableState::new("test".to_owned()));
    let runtime = FlowRuntime::start_on(
        FlowStart {
            config: Arc::new(FlowConfig::try_from(parts).unwrap()),
            inventory: snapshot,
            observable: Arc::clone(&observable),
            hardware,
        },
        Binding {
            identity,
            address: loopback(),
            mdns: false,
            probe: false,
        },
    )
    .expect("start the Bolt host");
    Host {
        runtime,
        inventory,
        observable,
        _device_io: device_io,
    }
}

async fn wait_for_local_hold(host: &Host, held: bool) {
    let mut state = host.runtime.published_state.clone();
    tokio::time::timeout(
        ARM_TIMEOUT,
        state.wait_for(|state| {
            state
                .peer_state
                .held
                .iter()
                .any(|id| same_device(id, &unit_identity(UNIT)).unwrap())
                == held
        }),
    )
    .await
    .expect("the physical arrival must update the peer-visible holder before the deadline")
    .expect("the Flow actor stays live");
}

#[tokio::test]
async fn bolt_round_trip_with_both_inventories_still_online() {
    let (writes, mut switches) = mpsc::unbounded_channel();
    let radio = Radio {
        current_host: Arc::new(AtomicU8::new(0)),
        switches: writes,
    };
    let left_id = MachineIdentity::generate().unwrap();
    let right_id = MachineIdentity::generate().unwrap();
    let right_key = right_id.public_key();
    let right = bolt_host(right_id, left_id.public_key(), None, 1, radio.clone()).await;
    let left = bolt_host(
        left_id,
        right_key,
        Some(right.runtime.local_addr()),
        0,
        radio.clone(),
    )
    .await;
    for host in [&left, &right] {
        wait_for_link(&host.observable, FlowLinkState::Connected).await;
        wait_for_local_hold(host, true).await;
    }

    for (from, to, sender, receiver) in [(0, 1, &left, &right), (1, 0, &right, &left)] {
        sender
            .runtime
            .crossings
            .send(EdgeCrossing {
                side: EdgeSide::Right,
                t: 0.5,
                velocity: Velocity { x: 300.0, y: 0.0 },
            })
            .await
            .unwrap();
        let write = tokio::time::timeout(WAIT, switches.recv())
            .await
            .expect("the first crossing must issue a switch")
            .expect("the scripted receiver is still listening");
        assert_eq!(write, (from, to));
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
        radio.current_host.store(to, Ordering::SeqCst);
        wait_for_local_hold(receiver, true).await;
        wait_for_local_hold(sender, false).await;
    }

    // Flow had no offline-to-online inventory transition on either host.
    assert!(left.inventory.borrow()[0].online && right.inventory.borrow()[0].online);
    assert!(
        switches.try_recv().is_err(),
        "one hardware write per crossing"
    );
    left.stop().await;
    right.stop().await;
}
