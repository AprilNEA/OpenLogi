use std::sync::Arc;
use std::time::Duration;

use openlogi_core::config::{FlowDevice, FlowPublicKey};
use openlogi_core::device::DeviceKind;
use openlogi_flow::frame::FrameKind;
use openlogi_flow::generated as proto;
use openlogi_flow::sas::PublicKey;
use openlogi_flow::session::TrustedInitialState;
use openlogi_flow::transport::message_envelope;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use super::{Actor, ActorInputs, ActorPeer, Outgoing};
use crate::flow::devices::{InventoryDevice, LocalDevice};
use crate::flow::follow_up::FollowUp;
use crate::flow::handoff::{ARM_TIMEOUT, LATE_ARRIVAL, TransferId};
use crate::flow::pointer::PointerThread;
use crate::flow::runtime::Event;
use crate::flow::runtime::clipboard::ClipboardSync;
use crate::flow::runtime::sender::{SendReport, Sent};
use crate::flow::test_support::{
    FakeSession, KEYBOARD, MOUSE, config_with_key, configured, no_hardware, peer, record,
    unit_identity,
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

/// The peer sends the keyboard here.
fn request() -> proto::HandoffRequest {
    let mut request = proto::HandoffRequest {
        transfer_id: 9,
        devices: vec![unit_identity(0x0b)],
        ..Default::default()
    };
    request.entry.get_or_insert_default().side = proto::Side::Left.into();
    request
}

fn outgoing(result: oneshot::Sender<proto::HandoffResult>) -> Outgoing {
    Outgoing {
        peer: PEER,
        transfer_id: TransferId::new(9).unwrap(),
        result: Some(result),
        recalled: watch::channel(false).0,
        task: tokio::spawn(std::future::pending()),
        _departures: tokio::task::JoinSet::new(),
    }
}

fn actor(online: bool) -> Actor {
    let keyboard = record(KEYBOARD, DeviceKind::Keyboard, 0x0b, online);
    actor_in(
        &FakeSession::default(),
        vec![configured(KEYBOARD, Some(1))],
        Arc::from([keyboard]),
    )
}

fn actor_in(
    session: &FakeSession,
    devices: Vec<FlowDevice>,
    listed: Arc<[InventoryDevice]>,
) -> Actor {
    let config = Arc::new(config_with_key(
        FlowPublicKey::from_bytes(*PEER.as_bytes()),
        devices,
    ));
    let (frames, _frames) = mpsc::channel(8);
    let peers = vec![ActorPeer::new(PEER, &config.peers()[0], frames)];
    let (_inventory, inventory) = watch::channel(listed);
    let (_configs, configs) = watch::channel(config);
    let (state, _state) = watch::channel(TrustedInitialState::default());
    let (crossings_tx, crossings) = mpsc::channel(1);
    let (sees_edges_tx, sees_edges) = watch::channel(false);
    let probe = Box::new(session.clone());
    let pointer = PointerThread::spawn_with(|_| Some(probe), crossings_tx, sees_edges_tx)
        .expect("start the pointer thread");
    let (_device_io, hardware) = no_hardware();
    let (events_tx, events) = mpsc::channel(8);
    let (_stop, stop) = watch::channel(false);
    Actor::new(
        configs,
        peers,
        inventory,
        state,
        pointer,
        Arc::new(ObservableState::new("test".to_owned())),
        hardware,
        ClipboardSync::default(),
        ActorInputs {
            events,
            events_tx,
            crossings,
            sees_edges,
            stop,
        },
    )
}

/// The peer takes its request back before it switched the keyboard, which is
/// still there. One that connects here later was brought by the user, so it
/// must not count as one that belongs here and follows the mouse back.
#[tokio::test]
async fn a_cancelled_request_leaves_the_keyboard_with_the_peer() {
    for crossed_here in [false, true] {
        cancelled_request(crossed_here);
    }
}

fn cancelled_request(crossed_here: bool) {
    let mut actor = actor(false);
    let answer = actor.handoff_request(PEER, &request()).expect("encode");
    assert_eq!(answer.kind, FrameKind::HandoffAccept);
    let resting = |actor: &Actor| actor.presence.resting_here(&peer(), Instant::now()).count();
    assert_eq!(resting(&actor), 1);
    if crossed_here {
        actor.ledger.leave().expect("the transfer was armed");
    }

    let cancel = proto::HandoffCancel {
        transfer_id: 9,
        ..Default::default()
    };
    actor.handle(Event::Notification {
        peer: PEER,
        envelope: message_envelope(FrameKind::HandoffCancel, &cancel).expect("encode the cancel"),
    });
    assert_eq!(resting(&actor), 0);
}

/// The mouse can move the cursor long before the inventory lists it, so the cursor
/// has to be at the edge by then.
#[tokio::test]
async fn the_cursor_waits_at_the_edge_before_the_mouse_arrives() {
    let session = FakeSession::with_displays(&[(0.0, 0.0, 100.0, 100.0)]);
    let mut actor = actor_in(
        &session,
        vec![configured(MOUSE, Some(1))],
        Arc::from([record(MOUSE, DeviceKind::Mouse, 0x0a, false)]),
    );
    let mut request = request();
    request.devices = vec![unit_identity(0x0a)];
    actor.handoff_request(PEER, &request).expect("encode");
    actor.pointer.stop();
    assert_eq!(session.warps().len(), 1);
}

/// The peer never sent the mouse, or it got lost on the way. Another mouse here
/// must not be held back for it.
#[tokio::test(start_paused = true)]
async fn a_mouse_that_does_not_come_leaves_the_cursor_alone() {
    for cancelled in [true, false] {
        let session = FakeSession::with_displays(&[(0.0, 0.0, 1_000.0, 1_000.0)]);
        let mut actor = actor_in(
            &session,
            vec![configured(MOUSE, Some(1))],
            Arc::from([record(MOUSE, DeviceKind::Mouse, 0x0a, false)]),
        );
        let mut request = request();
        request.devices = vec![unit_identity(0x0a)];
        actor.handoff_request(PEER, &request).expect("encode");
        if cancelled {
            let cancel = proto::HandoffCancel {
                transfer_id: 9,
                ..Default::default()
            };
            actor.handle(Event::Notification {
                peer: PEER,
                envelope: message_envelope(FrameKind::HandoffCancel, &cancel)
                    .expect("encode the cancel"),
            });
        } else {
            for limit in [ARM_TIMEOUT, LATE_ARRIVAL] {
                tokio::time::advance(limit).await;
                actor.expire();
            }
        }

        session.at(900.0, 500.0, false);
        actor.pointer.waker().moved();
        // Longer than the pointer thread takes to hold the cursor back.
        std::thread::sleep(Duration::from_millis(100));
        actor.pointer.stop();
        assert_eq!(session.warps().len(), 1, "only placed, {cancelled}");
    }
}

/// A keyboard can still wait for its modifiers when the mouse comes back.
#[tokio::test]
async fn devices_on_their_way_here_recall_the_outgoing_transfer() {
    let mut actor = actor(false);
    let outgoing = outgoing(oneshot::channel().0);
    let recalled = outgoing.recalled.subscribe();
    actor.outgoing = Some(outgoing);

    let answer = actor.handoff_request(PEER, &request()).expect("encode");
    assert_eq!(answer.kind, FrameKind::HandoffAccept);
    assert!(*recalled.borrow());
}

/// The mouse is at the peer, and the write window closed before the keyboard's
/// turn. The transfer can have gone to a peer that was lost since.
#[tokio::test]
async fn a_keyboard_that_a_transfer_did_not_get_to_is_sent_on_to_its_peer_only() {
    const LOST: PublicKey = PublicKey::new([8; 32]);
    assert_eq!(due_after_a_missed_turn(PEER), 1);
    assert_eq!(due_after_a_missed_turn(LOST), 0);
}

/// How many devices the plan for `PEER` sends on after a transfer to `sent_to` did
/// not get to the keyboard.
fn due_after_a_missed_turn(sent_to: PublicKey) -> usize {
    let mut actor = actor_in(
        &FakeSession::default(),
        vec![configured(KEYBOARD, Some(1)), configured(MOUSE, Some(1))],
        Arc::from([
            record(KEYBOARD, DeviceKind::Keyboard, 0x0b, true),
            record(MOUSE, DeviceKind::Mouse, 0x0a, false),
        ]),
    );
    let mut crossing = request();
    crossing.devices = vec![proto::DeviceIdentity {
        category: proto::DeviceCategory::Mouse.into(),
        ..unit_identity(0x0a)
    }];
    actor.follow_up = FollowUp::receiving(PEER, &crossing, actor.presence.devices());
    actor.handle(peer_state(1, &[]));
    actor.handle(peer_state(2, &[0x0a]));
    let mut transfer = outgoing(oneshot::channel().0);
    transfer.peer = sent_to;
    actor.outgoing = Some(transfer);
    actor.handle(Event::Sent {
        transfer_id: TransferId::new(9).unwrap(),
        sent: Sent {
            report: SendReport::NoResult,
            missed: vec![unit_identity(0x0b)],
        },
    });

    let follow_up = actor.follow_up.as_mut().expect("the plan goes on");
    assert!(follow_up.observe(&actor.presence, Instant::now()));
    follow_up.take_due(&actor.presence, &peer()).len()
}

/// The result of a transfer can arrive while its sender still writes, and the
/// peer can let go of the device before the sender reports back. That report
/// must not hand the device to the peer again.
#[tokio::test]
async fn the_end_of_a_transfer_does_not_undo_a_later_release() {
    for (state_revision, overtaken) in [(None, false), (Some(2), false), (Some(2), true)] {
        let mut actor = actor(true);
        let (result_tx, _result) = oneshot::channel();
        actor.outgoing = Some(outgoing(result_tx));
        let mut arrival = proto::DeviceArrival {
            arrived: true,
            state_revision,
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
        if overtaken {
            actor.handle(peer_state(3, &[]));
        }
        actor.handle(Event::Notification {
            peer: PEER,
            envelope: message_envelope(FrameKind::HandoffResult, &result)
                .expect("encode the result"),
        });
        if !overtaken {
            actor.handle(peer_state(2, &[0x0b]));
            assert!(
                actor.presence.devices().held().is_empty(),
                "the peer has it"
            );
            actor.handle(peer_state(3, &[]));
        }
        actor.handle(Event::Sent {
            transfer_id: TransferId::new(9).unwrap(),
            sent: SendReport::Finished(result).into(),
        });

        let devices = actor.presence.devices();
        assert!(devices.iter().all(LocalDevice::is_here));
        assert!(actor.state.borrow().peer_state.held.is_empty());
    }
}

#[tokio::test]
async fn a_request_sampled_after_a_departure_is_released_when_the_sender_finishes() {
    // The HID check passed before the sender observed the departure. Its
    // request then samples the already-empty publication at this revision.
    let mut sender = actor(false);
    let mut receiver = actor(true);
    let revision = sender.state.borrow().peer_state.revision;
    let mut request = proto::HandoffRequest {
        transfer_id: 9,
        devices: vec![unit_identity(0x0b)],
        state_revision: Some(revision),
        ..Default::default()
    };
    request.entry.get_or_insert_default().side = proto::Side::Left.into();
    let (result, _result) = oneshot::channel();
    sender.outgoing = Some(outgoing(result));

    receiver.handle(peer_state(revision, &[]));
    receiver
        .handoff_request(PEER, &request)
        .expect("accept the request");
    receiver.handle(peer_state(revision, &[]));
    assert!(
        receiver
            .presence
            .devices()
            .iter()
            .all(|device| !device.is_here()),
        "the state from before the request cannot pass a stale listing off as an arrival"
    );

    // Without an arrival result, the sender eventually ends its bounded wait.
    // No inventory change or reconnect follows on either computer.
    sender.handle(Event::Sent {
        transfer_id: TransferId::new(request.transfer_id).unwrap(),
        sent: SendReport::NoResult.into(),
    });
    let final_state = sender.state.borrow().peer_state.clone();
    assert!(final_state.held.is_empty());
    receiver.handle(peer_state(final_state.revision, &[]));
    assert!(receiver.presence.devices().iter().all(LocalDevice::is_here));
}
