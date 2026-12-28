use std::sync::Arc;

use openlogi_core::config::FlowPublicKey;
use openlogi_core::device::DeviceKind;
use openlogi_flow::frame::FrameKind;
use openlogi_flow::generated as proto;
use openlogi_flow::sas::PublicKey;
use openlogi_flow::session::TrustedInitialState;
use openlogi_flow::transport::message_envelope;
use tokio::sync::{mpsc, oneshot, watch};

use super::{Actor, ActorInputs, ActorPeer, Outgoing};
use crate::flow::devices::{InventoryDevice, LocalDevice};
use crate::flow::pointer::PointerThread;
use crate::flow::runtime::Event;
use crate::flow::runtime::sender::SendReport;
use crate::flow::test_support::{
    KEYBOARD, config_with_key, configured, no_hardware, record, unit_identity,
};
use crate::observable::ObservableState;

const PEER: PublicKey = PublicKey::new([7; 32]);

fn peer_state(revision: u64, units: &[u8]) -> Event {
    let state = proto::PeerState {
        flow_enabled: true,
        held: units.iter().copied().map(unit_identity).collect(),
        revision,
        ..Default::default()
    };
    Event::Notification {
        peer: PEER,
        envelope: message_envelope(FrameKind::PeerState, &state).expect("encode the state"),
    }
}

/// The result of a transfer can arrive while its sender still writes, and the
/// peer can let go of the device before the sender reports back. That report
/// must not hand the device to the peer again.
#[tokio::test]
async fn the_end_of_a_transfer_does_not_undo_a_later_release() {
    let config = Arc::new(config_with_key(
        FlowPublicKey::from_bytes(*PEER.as_bytes()),
        vec![configured(KEYBOARD, Some(1))],
    ));
    let (frames, _frames) = mpsc::channel(8);
    let peers = vec![ActorPeer::new(PEER, &config.peers()[0], frames)];
    let listed: Arc<[InventoryDevice]> =
        Arc::from([record(KEYBOARD, DeviceKind::Keyboard, 0x0b, true)]);
    let (_inventory, inventory) = watch::channel(listed);
    let (state, _state) = watch::channel(TrustedInitialState::default());
    let (crossings_tx, crossings) = mpsc::channel(1);
    let pointer =
        PointerThread::start(false, crossings_tx, |_| {}).expect("start the pointer thread");
    let (_device_io, hardware) = no_hardware();
    let (events_tx, events) = mpsc::channel(8);
    let (_stop, stop) = watch::channel(false);
    let (_found, pointer_found) = oneshot::channel();
    let mut actor = Actor::new(
        config,
        peers,
        inventory,
        state,
        pointer,
        Arc::new(ObservableState::new("test".to_owned())),
        hardware,
        ActorInputs {
            events,
            events_tx,
            crossings,
            pointer_found,
            stop,
        },
    );
    let (result_tx, _result) = oneshot::channel();
    actor.outgoing = Some(Outgoing {
        peer: PEER,
        transfer_id: 9,
        result: Some(result_tx),
        task: tokio::spawn(std::future::pending()),
        _departures: tokio::task::JoinSet::new(),
    });
    let mut arrival = proto::DeviceArrival {
        arrived: true,
        ..Default::default()
    };
    *arrival.device.get_or_insert_default() = unit_identity(0x0b);
    let result = proto::HandoffResult {
        transfer_id: 9,
        outcome: proto::HandoffOutcome::Arrived.into(),
        arrivals: vec![arrival],
        ..Default::default()
    };

    actor.handle(peer_state(1, &[]));
    actor.handle(Event::Notification {
        peer: PEER,
        envelope: message_envelope(FrameKind::HandoffResult, &result).expect("encode the result"),
    });
    actor.handle(peer_state(2, &[0x0b]));
    assert!(
        actor.presence.devices().held().is_empty(),
        "the peer has it"
    );
    actor.handle(peer_state(3, &[]));
    actor.handle(Event::Sent {
        transfer_id: 9,
        report: SendReport::Finished(result),
    });

    let devices = actor.presence.devices();
    assert!(devices.iter().all(LocalDevice::is_here));
}
