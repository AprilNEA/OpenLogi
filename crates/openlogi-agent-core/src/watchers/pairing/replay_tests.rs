use std::sync::Arc;
use std::time::Duration;

use openlogi_fixture::{HidCassette, RequestMatch};
use openlogi_hid::replay::test_support::{cassette, exact, exact_echo, node_info, replay_channel};
use openlogi_hid::replay::{
    NodePresence, OpenOutcome, RawWriterAvailability, ReplayBackend, ReplayNode, ReplayTopology,
};
use openlogi_hid::{NodeId, PairingError, PairingEvent, ReceiverSelector, device_io_channel};

use super::{PairingControl, PairingSessionId, spawn_with_hardware};
use crate::hardware::HardwareContext;

const CHANNEL: &str = "agent-bolt-pairing";
const BOLT_PRODUCT_ID: u16 = 0xc548;

#[tokio::test]
async fn injected_pairing_waits_for_receiver_cleanup_before_terminal_failure() {
    let node_id = NodeId::from("agent-bolt-pairing-node".to_string());
    let backend = Arc::new(
        ReplayBackend::new(
            bolt_topology(node_id.clone()),
            vec![bolt_pairing_cancel_cassette()],
        )
        .expect("valid agent pairing replay fixture"),
    );
    let cleanup = backend
        .hold_next_response(
            CHANNEL,
            RequestMatch::Exact,
            &receiver_notification_flags_write(FLAGS_BEFORE_PAIRING),
        )
        .expect("notification cleanup response can be held");
    let (_device_io_signal, device_io) = device_io_channel();
    let hardware = HardwareContext::injected(backend.clone(), device_io);
    let (control, mut events) = spawn_with_hardware(hardware);
    let session = PairingSessionId::new(7);

    control
        .send(PairingControl::Start {
            session,
            selector: ReceiverSelector::First,
        })
        .expect("pairing watcher accepts a start");
    let searching = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .expect("replay pairing reaches searching promptly")
        .expect("pairing watcher remains available");
    assert_eq!(searching.session, session);
    assert!(matches!(searching.event, PairingEvent::Searching));

    control
        .send(PairingControl::Cancel { session })
        .expect("searching pairing session accepts cancellation");
    tokio::time::timeout(Duration::from_secs(2), cleanup.request_written())
        .await
        .expect("pairing reaches notification cleanup promptly");
    assert!(
        events.try_recv().is_err(),
        "terminal failure must remain private until receiver cleanup completes"
    );

    cleanup.release();
    let terminal = tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .expect("terminal failure follows released cleanup promptly")
        .expect("pairing watcher remains available");
    assert_eq!(terminal.session, session);
    assert!(matches!(
        terminal.event,
        PairingEvent::Failed(PairingError::Cancelled)
    ));
    assert!(
        events.try_recv().is_err(),
        "searching and one typed failure are the complete event sequence"
    );

    assert_eq!(backend.open_count(&node_id).expect("known replay node"), 1);
    let completion = backend
        .channel_completion(CHANNEL)
        .expect("known replay channel");
    assert_eq!(
        completion.written_reports,
        vec![
            receiver_notification_flags_read(),
            receiver_notification_flags_write([0, 0x09, 0]),
            bolt_discovery_write([30, 0x01, 0]),
            bolt_discovery_write([30, 0x02, 0]),
            receiver_notification_flags_write(FLAGS_BEFORE_PAIRING),
        ],
        "cleanup restores the flags found before pairing, not zero"
    );
    assert_eq!(completion.channel_open_count, 1);
    assert_eq!(
        backend
            .channel_lifetime_count(CHANNEL)
            .expect("known replay channel"),
        0,
        "the terminal event is published only after the receiver channel closes"
    );
    backend
        .require_complete()
        .expect("pairing cassette is strictly consumed");
}

fn bolt_topology(node_id: NodeId) -> ReplayTopology {
    ReplayTopology {
        nodes: vec![ReplayNode {
            info: node_info(node_id, BOLT_PRODUCT_ID, "Agent Replay Bolt Receiver"),
            presence: NodePresence::Present,
            open_outcome: OpenOutcome::Hidpp,
            channel: Some(CHANNEL.to_string()),
            raw_writer: RawWriterAvailability::Unavailable,
            receiver_slots: Vec::new(),
        }],
        channels: vec![replay_channel(CHANNEL)],
    }
}

fn bolt_pairing_cancel_cassette() -> HidCassette {
    let mut flags_read = receiver_notification_flags_read();
    flags_read[4..7].copy_from_slice(&FLAGS_BEFORE_PAIRING);
    cassette(
        "agent Bolt pairing cancellation",
        CHANNEL,
        std::iter::once(exact(receiver_notification_flags_read(), Some(flags_read)))
            .chain(
                [
                    receiver_notification_flags_write([0, 0x09, 0]),
                    bolt_discovery_write([30, 0x01, 0]),
                    bolt_discovery_write([30, 0x02, 0]),
                    receiver_notification_flags_write(FLAGS_BEFORE_PAIRING),
                ]
                .into_iter()
                .map(exact_echo),
            )
            .collect(),
    )
}

/// Inventory keeps WIRELESS on; pairing adds SOFTWARE_PRESENT and must hand
/// back exactly this.
const FLAGS_BEFORE_PAIRING: [u8; 3] = [0, 0x01, 0];

fn receiver_notification_flags_read() -> Vec<u8> {
    vec![0x10, 0xff, 0x81, 0x00, 0, 0, 0]
}

fn receiver_notification_flags_write(flags: [u8; 3]) -> Vec<u8> {
    register_write(0x00, flags)
}

fn bolt_discovery_write(payload: [u8; 3]) -> Vec<u8> {
    register_write(0xc0, payload)
}

fn register_write(address: u8, payload: [u8; 3]) -> Vec<u8> {
    vec![
        0x10, 0xff, 0x80, address, payload[0], payload[1], payload[2],
    ]
}
