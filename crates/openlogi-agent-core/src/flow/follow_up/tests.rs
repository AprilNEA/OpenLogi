use std::sync::Arc;

use openlogi_core::device::DeviceKind;
use openlogi_flow::generated as proto;
use openlogi_flow::sas::PublicKey;
use tokio::time::Instant;

use super::{AttemptOutcome, FollowUp, LEAD_ARRIVAL};
use crate::flow::devices::{InventoryDevice, Presence};
use crate::flow::test_support::{
    KEYBOARD, MOUSE, config, configured, key, peer, record, unit_identity,
};

const DESK: PublicKey = PublicKey::new([1; 32]);
const LAPTOP: PublicKey = PublicKey::new([2; 32]);
const TRACKBALL: &str = "unit:0000000d";
const MOUSE_UNIT: u8 = 0x0a;
const KEYBOARD_UNIT: u8 = 0x0b;
const NOTHING_YET: Option<Vec<String>> = Some(Vec::new());

fn mouse(online: bool) -> InventoryDevice {
    record(MOUSE, DeviceKind::Mouse, MOUSE_UNIT, online)
}

fn keyboard(online: bool) -> InventoryDevice {
    record(KEYBOARD, DeviceKind::Keyboard, KEYBOARD_UNIT, online)
}

fn trackball(online: bool) -> InventoryDevice {
    record(TRACKBALL, DeviceKind::Trackball, 0x0d, online)
}

/// Every device that was online in the first of `inventories`, as the last one
/// lists them.
fn presence(inventories: &[&[InventoryDevice]]) -> Presence {
    let config = Arc::new(config(
        [MOUSE, TRACKBALL, KEYBOARD]
            .map(|device| configured(device, Some(1)))
            .to_vec(),
    ));
    let mut presence = Presence::new(config, inventories[0]);
    for inventory in &inventories[1..] {
        presence.inventory_changed(inventory);
    }
    presence
}

fn cross(presence: &Presence, now: Instant) -> FollowUp {
    FollowUp::new(
        DESK,
        proto::EntryPoint::default(),
        &presence.devices().outgoing(&peer()),
        presence.resting_here(&peer(), now),
        now,
    )
}

/// `None` once nothing can follow.
fn due(follow_up: &mut FollowUp, presence: &Presence, now: Instant) -> Option<Vec<String>> {
    follow_up.observe(presence, now).then(|| {
        let devices = follow_up
            .take_due(presence, &peer())
            .into_iter()
            .map(|device| device.identity.name)
            .collect();
        follow_up.sent(AttemptOutcome::Finished);
        devices
    })
}

/// Over Bluetooth a sleeping keyboard and a mouse that left are not listed at
/// all, and the mouse is asleep at the desk by the time the keyboard wakes.
#[test]
fn a_keyboard_follows_when_it_wakes_and_is_tried_once_per_connection() {
    let now = Instant::now();
    let mut presence = presence(&[&[mouse(true), keyboard(true)], &[mouse(true)]]);
    let mut follow_up = cross(&presence, now);
    assert_eq!(due(&mut follow_up, &presence, now), NOTHING_YET);

    presence.inventory_changed(&[]);
    for (revision, held) in [
        (1, vec![]),
        (2, vec![unit_identity(MOUSE_UNIT)]),
        (3, vec![]),
    ] {
        let state = proto::PeerState {
            held,
            revision,
            ..Default::default()
        };
        presence.peer_reported(DESK, state);
        assert_eq!(due(&mut follow_up, &presence, now), NOTHING_YET);
    }
    let much_later = now + LEAD_ARRIVAL * 100;
    assert_eq!(due(&mut follow_up, &presence, much_later), NOTHING_YET);

    presence.inventory_changed(&[keyboard(true)]);
    let follows = Some(vec![KEYBOARD.to_owned()]);
    assert_eq!(due(&mut follow_up, &presence, much_later), follows);
    // The switch failed and the keyboard is still in use here.
    assert_eq!(due(&mut follow_up, &presence, much_later), NOTHING_YET);
    presence.inventory_changed(&[]);
    assert_eq!(due(&mut follow_up, &presence, much_later), NOTHING_YET);
    presence.inventory_changed(&[keyboard(true)]);
    assert_eq!(due(&mut follow_up, &presence, much_later), follows);

    presence.peer_holds(DESK, &[unit_identity(KEYBOARD_UNIT)], None);
    assert_eq!(due(&mut follow_up, &presence, much_later), NOTHING_YET);
}

/// The inventory here can go on listing a mouse that left. Once the desk no
/// longer lists it either, the mouse is asleep there or came back unseen. The
/// keyboard waits until that is clear: it must not leave a mouse that is here.
#[test]
fn a_keyboard_waits_while_the_mouse_can_be_on_either_computer() {
    let now = Instant::now();
    let crossed = || {
        let mut presence = presence(&[&[mouse(true), keyboard(true)], &[mouse(true)]]);
        let mut follow_up = cross(&presence, now);
        for (revision, held) in [
            (1, vec![]),
            (2, vec![unit_identity(MOUSE_UNIT)]),
            (3, vec![]),
        ] {
            let state = proto::PeerState {
                held,
                revision,
                ..Default::default()
            };
            presence.peer_reported(DESK, state);
            assert_eq!(due(&mut follow_up, &presence, now), NOTHING_YET);
        }
        presence.inventory_changed(&[mouse(true), keyboard(true)]);
        assert_eq!(due(&mut follow_up, &presence, now), NOTHING_YET);
        (presence, follow_up)
    };

    let (mut presence, mut follow_up) = crossed();
    presence.inventory_changed(&[mouse(false), keyboard(true)]);
    let follows = Some(vec![KEYBOARD.to_owned()]);
    assert_eq!(
        due(&mut follow_up, &presence, now),
        follows,
        "it sleeps there"
    );

    let (mut presence, mut follow_up) = crossed();
    presence.local_arrived(&key(MOUSE));
    assert_eq!(due(&mut follow_up, &presence, now), None, "it is here");
}

/// A keyboard that was last on another computer connects here only because the
/// user pressed its Easy-Switch key.
#[test]
fn a_keyboard_that_was_elsewhere_stays_when_the_user_brings_it_here() {
    let now = Instant::now();
    let mut at_the_desk = presence(&[&[mouse(true), keyboard(true)], &[mouse(true)]]);
    at_the_desk.peer_holds(DESK, &[unit_identity(KEYBOARD_UNIT)], None);
    let never_seen = presence(&[&[mouse(true), keyboard(false)]]);

    for mut presence in [at_the_desk, never_seen] {
        let mut follow_up = cross(&presence, now);
        presence.peer_holds(DESK, &[unit_identity(MOUSE_UNIT)], None);
        presence.inventory_changed(&[keyboard(true)]);
        assert_eq!(due(&mut follow_up, &presence, now), NOTHING_YET);
    }
}

/// A trackball that wakes here is in the user's hand and can cross the edge
/// itself. Its arrival at the desk would move the cursor there.
#[test]
fn a_pointing_device_does_not_follow() {
    let now = Instant::now();
    let mut presence = presence(&[&[mouse(true), trackball(true)], &[mouse(true)]]);
    let mut follow_up = cross(&presence, now);
    presence.peer_holds(DESK, &[unit_identity(MOUSE_UNIT)], None);
    presence.inventory_changed(&[trackball(true)]);
    assert_eq!(due(&mut follow_up, &presence, now), NOTHING_YET);
}

#[test]
fn nothing_follows_a_mouse_that_is_not_at_the_peer() {
    let now = Instant::now();
    let crossed = || {
        let presence = presence(&[&[mouse(true), keyboard(true)], &[mouse(true)]]);
        let follow_up = cross(&presence, now);
        (presence, follow_up)
    };

    let (mut presence, mut follow_up) = crossed();
    presence.peer_holds(DESK, &[unit_identity(MOUSE_UNIT)], None);
    assert_eq!(due(&mut follow_up, &presence, now), NOTHING_YET);
    presence.inventory_changed(&[mouse(false)]);
    presence.inventory_changed(&[mouse(true), keyboard(true)]);
    assert_eq!(due(&mut follow_up, &presence, now), None, "it came back");

    let (mut presence, mut follow_up) = crossed();
    presence.peer_holds(DESK, &[unit_identity(MOUSE_UNIT)], None);
    assert_eq!(due(&mut follow_up, &presence, now), NOTHING_YET);
    presence.peer_holds(LAPTOP, &[unit_identity(MOUSE_UNIT)], None);
    assert_eq!(due(&mut follow_up, &presence, now), None, "it went on");

    let (mut presence, mut follow_up) = crossed();
    presence.inventory_changed(&[mouse(true), keyboard(true)]);
    let last = now + LEAD_ARRIVAL;
    assert_eq!(due(&mut follow_up, &presence, now), NOTHING_YET);
    assert_eq!(due(&mut follow_up, &presence, last), None, "it stayed");

    // The report of its arrival is the first thing to happen after the limit.
    let (mut presence, mut follow_up) = crossed();
    presence.peer_holds(DESK, &[unit_identity(MOUSE_UNIT)], None);
    assert_eq!(
        due(&mut follow_up, &presence, last),
        None,
        "it came too late"
    );
}

/// A keyboard and another one wake together, and the first write takes the whole
/// write window.
#[test]
fn a_device_that_a_transfer_did_not_get_to_follows_in_the_next_one() {
    let now = Instant::now();
    let mut presence = presence(&[&[mouse(true), keyboard(true)], &[mouse(true)]]);
    let mut follow_up = cross(&presence, now);
    presence.inventory_changed(&[]);
    presence.peer_holds(DESK, &[unit_identity(MOUSE_UNIT)], None);
    presence.inventory_changed(&[keyboard(true)]);
    let follows = Some(vec![KEYBOARD.to_owned()]);
    assert_eq!(due(&mut follow_up, &presence, now), follows);
    assert_eq!(due(&mut follow_up, &presence, now), NOTHING_YET);

    let keyboard = presence.devices().key_of(&unit_identity(KEYBOARD_UNIT));
    follow_up.missed(keyboard.unwrap());
    assert_eq!(due(&mut follow_up, &presence, now), follows);
    assert_eq!(due(&mut follow_up, &presence, now), NOTHING_YET);
}
