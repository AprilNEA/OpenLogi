//! What the fast mic-mute watcher publishes and patches: headsets whose
//! driver reads the switch are watched, online or not, and a read lands on
//! the matching online device in the cached inventory snapshot without
//! disturbing anything else.
use super::*;
use crate::watchers::mic_mute::WatchedHeadset;
use openlogi_core::device::HeadsetCapabilities;

fn headset_route(identity: &str) -> DeviceRoute {
    DeviceRoute::RawHid {
        vendor_id: 0x046d,
        product_id: 0x0b45,
        usage_page: 0xffa0,
        usage_id: 0x0001,
        identity: identity.to_string(),
    }
}

fn headset(identity: &str, online: bool, mic_mute_status: bool) -> StandaloneDevice {
    StandaloneDevice {
        address: RawDeviceAddress {
            vendor_id: 0x046d,
            product_id: 0x0b45,
            usage_page: 0xffa0,
            usage_id: 0x0001,
            identity: identity.to_string(),
        },
        display_name: "G PRO X3 LIGHTSPEED Gaming Headset".to_string(),
        manufacturer: Some("Logitech".to_string()),
        serial_number: identity.strip_prefix("serial:").map(str::to_string),
        unit_id: [0; 4],
        kind: DeviceKind::Headset,
        online,
        capabilities: None,
        light_capabilities: None,
        headset_capabilities: Some(HeadsetCapabilities {
            mic_mute_status,
            ..HeadsetCapabilities::default()
        }),
        battery: None,
        mic_mute_status: None,
        hardware_version: None,
        driver_id: "logitech-gaming-headset".to_string(),
        registry_model_id: Some("0b45".to_string()),
    }
}

/// An offline headset is watched too: its poll answering again is how the
/// agent learns it woke.
#[test]
fn headsets_with_the_capability_are_watched_online_or_not() {
    let mut orch = orchestrator(Config::default());
    orch.refresh_inventory(
        &[],
        &[
            headset("serial:online-with", true, true),
            headset("serial:online-without", true, false),
            headset("serial:offline-with", false, true),
        ],
        false,
    );

    assert_eq!(
        orch.watched_headsets(),
        vec![
            WatchedHeadset {
                route: headset_route("serial:online-with")
            },
            WatchedHeadset {
                route: headset_route("serial:offline-with")
            },
        ]
    );
}

/// A read for a headset the snapshot marks offline keeps no reading — it may
/// predate the sleep — and asks for a rescan, since it may also be the
/// headset back from sleep.
#[test]
fn a_read_for_an_offline_headset_is_kept_out_and_asks_for_a_rescan() {
    let mut orch = orchestrator(Config::default());
    let (refresh, mut rescans) = crate::watchers::inventory::InventoryRefresh::test_rescans();
    orch.shared.publish_inventory_refresh(refresh);
    orch.refresh_inventory(&[], &[headset("serial:asleep", false, true)], false);

    orch.headset_mic_mute_read(&headset_route("serial:asleep"), true);

    assert_eq!(orch.standalone()[0].mic_mute_status, None);
    assert!(rescans.try_recv().is_ok(), "a rescan was requested");
}

#[test]
fn a_read_lands_on_the_matching_device_only() {
    let mut orch = orchestrator(Config::default());
    orch.refresh_inventory(
        &[],
        &[
            headset("serial:target", true, true),
            headset("serial:other", true, true),
        ],
        false,
    );

    orch.headset_mic_mute_read(&headset_route("serial:target"), true);

    let standalone = orch.standalone();
    let target = standalone
        .iter()
        .find(|device| device.address.identity == "serial:target")
        .expect("the target headset stays in the snapshot");
    assert_eq!(target.mic_mute_status, Some(true));
    let other = standalone
        .iter()
        .find(|device| device.address.identity == "serial:other")
        .expect("the other headset stays in the snapshot");
    assert_eq!(other.mic_mute_status, None, "untouched by the other read");
}

#[test]
fn a_read_for_a_route_no_longer_in_the_snapshot_is_dropped() {
    let mut orch = orchestrator(Config::default());
    orch.refresh_inventory(&[], &[headset("serial:known", true, true)], false);

    // The headset the read names left between the poll starting and
    // finishing — nothing in the snapshot matches, so nothing panics or
    // changes.
    orch.headset_mic_mute_read(&headset_route("serial:gone"), true);

    let standalone = orch.standalone();
    assert_eq!(standalone.len(), 1);
    assert_eq!(standalone[0].mic_mute_status, None);
}

/// A reconcile classifies the headset from scratch, with no reading; the
/// watcher's last one carries into the new snapshot instead of blanking.
#[test]
fn a_reconcile_keeps_the_last_reading_of_a_headset_still_online() {
    let mut orch = orchestrator(Config::default());
    orch.refresh_inventory(&[], &[headset("serial:kept", true, true)], false);
    orch.headset_mic_mute_read(&headset_route("serial:kept"), true);

    orch.refresh_inventory(&[], &[headset("serial:kept", true, true)], false);

    assert_eq!(orch.standalone()[0].mic_mute_status, Some(true));
}

/// A reading from before the headset slept is not its position now, and
/// the watcher stops polling an offline headset — so nothing carries across
/// an offline snapshot, in either direction.
#[test]
fn a_reading_does_not_carry_across_an_offline_snapshot() {
    let mut orch = orchestrator(Config::default());
    orch.refresh_inventory(&[], &[headset("serial:sleeps", true, true)], false);
    orch.headset_mic_mute_read(&headset_route("serial:sleeps"), true);

    orch.refresh_inventory(&[], &[headset("serial:sleeps", false, true)], false);
    assert_eq!(orch.standalone()[0].mic_mute_status, None, "asleep");

    orch.refresh_inventory(&[], &[headset("serial:sleeps", true, true)], false);
    assert_eq!(
        orch.standalone()[0].mic_mute_status,
        None,
        "awake, not yet read"
    );
}
