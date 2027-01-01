use std::sync::Arc;

use openlogi_core::device::DeviceKind;
use openlogi_flow::generated as proto;
use openlogi_flow::sas::PublicKey;
use tokio::time::Instant;

use super::{Place, Presence};
use crate::flow::devices::{InventoryDevice, OutgoingDevice};
use crate::flow::handoff::LATE_ARRIVAL;
use crate::flow::test_support::{
    KEYBOARD, MOUSE, config, configured, key, peer, record, unit_identity,
};

const DESK: PublicKey = PublicKey::new([1; 32]);
const LAPTOP: PublicKey = PublicKey::new([2; 32]);
const MOUSE_UNIT: u8 = 0x0a;
const KEYBOARD_UNIT: u8 = 0x0b;

fn inventory(mouse: bool, keyboard: bool) -> [InventoryDevice; 2] {
    [
        record(MOUSE, DeviceKind::Mouse, MOUSE_UNIT, mouse),
        record(KEYBOARD, DeviceKind::Keyboard, KEYBOARD_UNIT, keyboard),
    ]
}

fn presence(mouse: bool, keyboard: bool) -> Presence {
    let config = config(vec![
        configured(MOUSE, Some(1)),
        configured(KEYBOARD, Some(1)),
    ]);
    Presence::new(Arc::new(config), &inventory(mouse, keyboard))
}

fn state(revision: u64, held: &[u8]) -> proto::PeerState {
    proto::PeerState {
        flow_enabled: true,
        held: held.iter().copied().map(unit_identity).collect(),
        revision,
        ..Default::default()
    }
}

fn here(presence: &Presence) -> Vec<&str> {
    presence
        .devices()
        .iter()
        .filter(|device| device.is_here())
        .map(|device| device.key().as_str())
        .collect()
}

/// The devices it must send, then the ones it only tries because a peer claims
/// them.
fn sent(presence: &Presence) -> (Vec<String>, Vec<String>) {
    let (claimed, certain): (Vec<_>, Vec<_>) = presence
        .devices()
        .outgoing(&peer())
        .into_iter()
        .partition(|device| device.claimed);
    let names = |devices: Vec<OutgoingDevice>| {
        devices
            .into_iter()
            .map(|device| device.identity.name)
            .collect()
    };
    (names(certain), names(claimed))
}

#[test]
fn a_device_a_peer_starts_to_list_left_this_host() {
    let mut presence = presence(true, true);
    assert!(!presence.peer_reported(DESK, state(1, &[])));

    assert!(presence.peer_reported(DESK, state(2, &[MOUSE_UNIT])));
    assert_eq!(here(&presence), [KEYBOARD]);
    let (certain, claimed) = sent(&presence);
    assert_eq!(certain, [KEYBOARD]);
    assert_eq!(claimed, [MOUSE]);

    // The late inventory changes nothing until the mouse connects again.
    presence.inventory_changed(&inventory(true, true));
    assert_eq!(here(&presence), [KEYBOARD]);
    presence.inventory_changed(&inventory(false, true));
    assert_eq!(here(&presence), [KEYBOARD]);
    presence.inventory_changed(&inventory(true, true));
    assert_eq!(here(&presence), [MOUSE, KEYBOARD]);
}

/// A peer's inventory is late too. One that still lists a device that came
/// here must not take it away, on a new connection or on a later change.
#[test]
fn a_peer_that_keeps_listing_a_device_does_not_take_it() {
    let mut presence = presence(false, true);
    assert!(!presence.peer_reported(DESK, state(1, &[MOUSE_UNIT])));
    presence.inventory_changed(&inventory(true, true));

    assert!(!presence.peer_reported(DESK, state(2, &[MOUSE_UNIT])));
    assert_eq!(here(&presence), [MOUSE, KEYBOARD]);

    presence.connection_started(DESK);
    assert!(!presence.peer_reported(DESK, state(3, &[MOUSE_UNIT])));
    assert_eq!(here(&presence), [MOUSE, KEYBOARD]);
}

#[test]
fn a_device_comes_back_when_its_holder_stops_listing_it() {
    let mut presence = presence(true, true);
    assert!(presence.peer_holds(DESK, &[unit_identity(MOUSE_UNIT)], None));
    assert_eq!(here(&presence), [KEYBOARD]);

    // Another peer that does not list the mouse says nothing about it.
    assert!(!presence.peer_reported(LAPTOP, state(9, &[])));
    assert_eq!(here(&presence), [KEYBOARD]);

    assert!(!presence.peer_reported(DESK, state(5, &[MOUSE_UNIT])));
    assert!(presence.peer_reported(DESK, state(6, &[])));
    assert_eq!(here(&presence), [MOUSE, KEYBOARD]);
    // It can also be asleep at the desk while the inventory here is late.
    let place = |presence: &Presence| presence.place(&key(MOUSE), Instant::now());
    assert_eq!(place(&presence), Some(Place::Peer(DESK)));
    // Peers hear of the mouse only once it connects: telling them now would
    // pass the desk's own report back to it as news.
    assert_eq!(presence.devices().held().len(), 1);
    presence.inventory_changed(&inventory(false, true));
    presence.inventory_changed(&inventory(true, true));
    assert_eq!(presence.devices().held().len(), 2);
    assert_eq!(place(&presence), Some(Place::Here));
}

#[test]
fn a_state_that_arrives_late_is_ignored() {
    let mut presence = presence(true, true);
    assert!(!presence.peer_reported(DESK, state(1, &[])));
    assert!(presence.peer_reported(DESK, state(3, &[MOUSE_UNIT])));

    assert!(!presence.peer_reported(DESK, state(2, &[])));
    assert_eq!(here(&presence), [KEYBOARD]);
}

#[test]
fn a_new_connection_moves_no_device() {
    let mut presence = presence(true, true);
    assert!(presence.peer_holds(DESK, &[unit_identity(MOUSE_UNIT)], None));

    presence.connection_started(DESK);
    assert_eq!(here(&presence), [KEYBOARD]);

    // A restarted peer counts its revisions from a new start.
    assert!(presence.peer_reported(DESK, state(1, &[])));
    assert_eq!(here(&presence), [MOUSE, KEYBOARD]);
}

/// A quick handoff back can bring the mouse and the keyboard while both
/// inventories list the keyboard throughout. The keyboard then still counts
/// as the peer's, and leaving it out would split it from the mouse.
#[test]
fn a_device_that_came_back_unseen_is_sent_along() {
    let mut presence = presence(true, true);
    let both = [unit_identity(MOUSE_UNIT), unit_identity(KEYBOARD_UNIT)];
    assert!(presence.peer_holds(DESK, &both, None));
    presence.inventory_changed(&inventory(false, true));
    presence.inventory_changed(&inventory(true, true));

    assert_eq!(here(&presence), [MOUSE]);
    let (certain, claimed) = sent(&presence);
    assert_eq!(certain, [MOUSE]);
    assert_eq!(claimed, [KEYBOARD]);
}

/// Each state and request travels on its own stream, so a state sent before a
/// request can arrive after it. It does not say that the peer let go.
#[test]
fn a_state_from_before_a_request_does_not_end_the_hold() {
    let mut presence = presence(false, true);
    assert!(presence.peer_holds(DESK, &[unit_identity(KEYBOARD_UNIT)], None));

    assert!(!presence.peer_reported(DESK, state(1, &[])));
    assert!(here(&presence).is_empty());

    assert!(!presence.peer_reported(DESK, state(2, &[KEYBOARD_UNIT])));
    assert!(presence.peer_reported(DESK, state(3, &[])));
    assert_eq!(here(&presence), [KEYBOARD]);
}

#[test]
fn a_result_overtaken_by_the_peer_letting_go_does_not_strand_the_device() {
    let mut presence = presence(true, true);
    presence.peer_reported(DESK, state(1, &[]));
    // The device left and returned between local inventory observations. The
    // peer's held state at revision 2 was overtaken by its empty state at 3.
    presence.peer_reported(DESK, state(3, &[]));
    assert!(presence.peer_holds(DESK, &[unit_identity(MOUSE_UNIT)], Some(2)));

    assert_eq!(here(&presence), [MOUSE, KEYBOARD]);
    assert_eq!(presence.devices().held().len(), 1);
}

#[test]
fn only_a_state_newer_than_the_claim_can_end_a_revision_hold() {
    for reported_first in [false, true] {
        let mut presence = presence(true, true);
        if reported_first {
            presence.peer_reported(DESK, state(3, &[]));
        }
        presence.peer_holds(DESK, &[unit_identity(MOUSE_UNIT)], Some(3));
        if !reported_first {
            // Even a positive state predating the claim cannot lower its bound.
            presence.peer_reported(DESK, state(1, &[MOUSE_UNIT]));
            presence.peer_reported(DESK, state(2, &[]));
            presence.peer_reported(DESK, state(3, &[]));
        }
        assert_eq!(here(&presence), [KEYBOARD]);
        assert!(presence.peer_reported(DESK, state(4, &[])));
        assert_eq!(here(&presence), [MOUSE, KEYBOARD]);
        assert_eq!(presence.devices().held().len(), 1);
    }
}

/// The keyboard wakes at the desk, which reports it and sends it here at once.
/// The report can arrive after the request, and is older.
#[test]
fn a_report_that_arrives_late_does_not_take_back_a_device_on_its_way() {
    let mut presence = presence(true, false);
    let now = Instant::now();
    let request = proto::HandoffRequest {
        transfer_id: 1,
        devices: vec![unit_identity(KEYBOARD_UNIT)],
        ..Default::default()
    };
    presence.peer_reported(DESK, state(1, &[]));
    presence.peer_sends(DESK, &request, now);
    presence.peer_reported(DESK, state(2, &[KEYBOARD_UNIT]));

    let place = |now| presence.place(&key(KEYBOARD), now);
    assert_eq!(place(now), Some(Place::Coming(DESK)));
    // It never came, so the desk still has it.
    assert_eq!(place(now + LATE_ARRIVAL), Some(Place::Peer(DESK)));

    for cancelled in [0, 2] {
        presence.peer_keeps(DESK, cancelled);
        assert_eq!(
            presence.place(&key(KEYBOARD), now),
            Some(Place::Coming(DESK))
        );
    }
    presence.peer_keeps(DESK, 1);
    assert_eq!(presence.place(&key(KEYBOARD), now), Some(Place::Peer(DESK)));
}

/// Two hosts whose inventories both list the mouse, hearing of each other in
/// step: neither may answer a report with one that the other takes for news.
#[test]
fn two_hosts_that_both_list_a_device_stop_exchanging_reports() {
    let mut desk = presence(true, false);
    let mut laptop = presence(true, false);
    desk.peer_reported(LAPTOP, state(1, &[]));
    laptop.peer_reported(DESK, state(1, &[]));

    let settled = (2..20).any(|revision| {
        let report = |host: &Presence| proto::PeerState {
            held: host.devices().held(),
            revision,
            ..Default::default()
        };
        let (from_desk, from_laptop) = (report(&desk), report(&laptop));
        let desk_changed = desk.peer_reported(LAPTOP, from_laptop);
        let laptop_changed = laptop.peer_reported(DESK, from_desk);
        !desk_changed && !laptop_changed
    });

    assert!(settled);
}

/// Nobody watches a keyboard that is not part of Flow. Where it was before says
/// nothing once it is back.
#[test]
fn a_device_taken_out_of_flow_is_not_known_to_be_anywhere_after() {
    let mut presence = presence(true, true);
    let place = |presence: &Presence, device| presence.place(&key(device), Instant::now());
    assert_eq!(place(&presence, KEYBOARD), Some(Place::Here));

    let both = Arc::clone(&presence.config);
    let mouse_only = config(vec![configured(MOUSE, Some(1))]);
    for edited in [Arc::new(mouse_only), both] {
        presence.set_config(edited);
        presence.inventory_changed(&inventory(false, false));
    }
    assert_eq!(place(&presence, KEYBOARD), None);
    assert_eq!(place(&presence, MOUSE), Some(Place::Here));
}

#[test]
fn return_evidence_outlives_the_local_connection_and_rejects_older_messages() {
    use openlogi_flow::frame::FrameKind;

    for kind in [
        FrameKind::PeerState,
        FrameKind::HandoffRequest,
        FrameKind::HandoffResult,
    ] {
        let mut presence = presence(false, false);
        let now = Instant::now();
        let mut request = proto::HandoffRequest {
            transfer_id: 8,
            devices: vec![unit_identity(KEYBOARD_UNIT)],
            state_revision: Some(5),
            ..Default::default()
        };
        presence.peer_reported(DESK, state(1, &[]));
        presence.peer_sends(DESK, &request, now);
        presence.local_arrived(&key(KEYBOARD));
        presence.inventory_changed(&inventory(false, false));
        match kind {
            // A state at the request's revision cannot describe a later move.
            FrameKind::PeerState => {
                presence.peer_reported(DESK, state(5, &[KEYBOARD_UNIT]));
            }
            FrameKind::HandoffRequest => {
                request.state_revision = Some(4);
                presence.peer_sends(DESK, &request, now);
            }
            FrameKind::HandoffResult => {
                presence.peer_holds(DESK, &request.devices, Some(4));
            }
            _ => unreachable!(),
        }
        assert_eq!(
            presence.place(&key(KEYBOARD), now),
            Some(Place::Here),
            "{kind:?}"
        );

        // A newer observation of another device must not discard this device's
        // valid, but delayed, next arrival.
        presence.peer_holds(DESK, &[unit_identity(MOUSE_UNIT)], Some(20));
        presence.peer_holds(DESK, &request.devices, Some(6));
        assert_eq!(presence.place(&key(KEYBOARD), now), Some(Place::Peer(DESK)));
    }
}
