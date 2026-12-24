use std::sync::Arc;

use openlogi_core::device::DeviceKind;
use openlogi_flow::generated as proto;
use openlogi_flow::sas::PublicKey;

use super::Presence;
use crate::flow::devices::InventoryDevice;
use crate::flow::test_support::{KEYBOARD, MOUSE, config, configured, peer, record, unit_identity};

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

/// The mouse and keyboard, as an inventory with these online flags lists them.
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

/// The devices held here.
fn here(presence: &Presence) -> Vec<&str> {
    presence
        .devices()
        .iter()
        .filter(|device| device.is_here())
        .map(|device| device.key().as_str())
        .collect()
}

/// The devices a crossing toward the peer would send.
fn sent(presence: &Presence) -> Vec<String> {
    presence
        .devices()
        .outgoing(&peer())
        .into_iter()
        .map(|device| device.identity.name)
        .collect()
}

#[test]
fn a_device_a_peer_starts_to_list_left_this_host() {
    let mut presence = presence(true, true);
    assert!(!presence.peer_reported(DESK, state(1, &[])));

    assert!(presence.peer_reported(DESK, state(2, &[MOUSE_UNIT])));
    assert_eq!(here(&presence), [KEYBOARD]);
    assert_eq!(sent(&presence), [KEYBOARD], "the mouse is gone already");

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

    presence.peer_lost(DESK);
    assert!(!presence.peer_reported(DESK, state(3, &[MOUSE_UNIT])));
    assert_eq!(here(&presence), [MOUSE, KEYBOARD]);
}

#[test]
fn a_device_comes_back_when_its_holder_stops_listing_it() {
    let mut presence = presence(true, true);
    assert!(presence.peer_holds(DESK, &[unit_identity(MOUSE_UNIT)]));
    assert_eq!(here(&presence), [KEYBOARD]);

    // Another peer that does not list the mouse says nothing about it.
    assert!(!presence.peer_reported(LAPTOP, state(9, &[])));
    assert_eq!(here(&presence), [KEYBOARD]);

    assert!(!presence.peer_reported(DESK, state(5, &[MOUSE_UNIT])));
    assert!(presence.peer_reported(DESK, state(6, &[])));
    assert_eq!(here(&presence), [MOUSE, KEYBOARD]);
    // Peers hear of the mouse only once it connects: telling them now would
    // pass the desk's own report back to it as news.
    assert_eq!(presence.devices().held().len(), 1);
    presence.inventory_changed(&inventory(false, true));
    presence.inventory_changed(&inventory(true, true));
    assert_eq!(presence.devices().held().len(), 2);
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
fn a_lost_link_moves_no_device() {
    let mut presence = presence(true, true);
    assert!(presence.peer_holds(DESK, &[unit_identity(MOUSE_UNIT)]));

    presence.peer_lost(DESK);
    assert_eq!(here(&presence), [KEYBOARD]);

    // A restarted peer counts its revisions from a new start.
    assert!(presence.peer_reported(DESK, state(1, &[])));
    assert_eq!(here(&presence), [MOUSE, KEYBOARD]);
}

/// Both inventories can be wrong at once. When no device is left to send,
/// the ones a peer is said to hold are tried: only a device that answers here
/// can be prepared, so a true report still moves nothing.
#[test]
fn a_crossing_with_nothing_here_tries_the_devices_a_peer_is_said_to_hold() {
    let mut presence = presence(true, false);
    assert!(presence.peer_holds(DESK, &[unit_identity(MOUSE_UNIT)]));

    assert!(here(&presence).is_empty());
    assert!(presence.devices().held().is_empty());
    assert_eq!(sent(&presence), [MOUSE]);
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
