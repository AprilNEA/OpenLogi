//! Which devices re-apply their volatile settings, and how many confirming passes they get.

use super::*;
use crate::orchestrator::ForcedReapply;
use std::collections::BTreeMap;

#[test]
fn direct_identity_enrichment_carries_the_spent_followup_budget() {
    let snapshots = [None, Some("keyboard"), None].map(|serial| AgentDevice {
        route: Some(DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb35b,
        }),
        serial: serial.map(str::to_string),
        unit_id: [1, 2, 3, 4],
        ..dev("keyboard", DIRECT_DEVICE_INDEX, true)
    });
    for pair in snapshots.windows(2) {
        let previous = &pair[..1];
        let next = &pair[1..];
        let old_id = stable_id(&previous[0]);
        let next_id = stable_id(&next[0]);
        assert_ne!(old_id, next_id);
        let followup = BTreeMap::from([(old_id, 2)]);
        let (targets, retained) = plan_reapply(previous, next, &followup, None, false);
        assert!(targets.is_empty(), "identity enrichment is not an arrival");
        assert_eq!(retained, BTreeMap::from([(next_id.clone(), 2)]));
        let (targets, retained) = plan_reapply(previous, next, &followup, None, true);
        assert_eq!(targets, [0]);
        assert_eq!(retained, BTreeMap::from([(next_id, 1)]));
        let (targets, retained) = plan_reapply(previous, next, &followup, Some(1), true);
        assert_eq!(targets, [0]);
        assert_eq!(retained.get(&stable_id(&next[0])), Some(&1));
    }
}

#[test]
fn direct_and_routeless_enrichment_requires_matching_nonzero_units() {
    use crate::orchestrator::devices::same_device_lifecycle;

    for route in [
        Some(DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb35b,
        }),
        None,
    ] {
        for (before_unit, after_unit, expected) in [
            ([1, 2, 3, 4], [1, 2, 3, 4], true),
            ([1, 2, 3, 4], [5, 6, 7, 8], false),
            ([0; 4], [1, 2, 3, 4], false),
            ([1, 2, 3, 4], [0; 4], false),
            ([0; 4], [0; 4], false),
        ] {
            let previous = AgentDevice {
                route: route.clone(),
                unit_id: before_unit,
                ..dev("keyboard", DIRECT_DEVICE_INDEX, true)
            };
            let next = AgentDevice {
                route: route.clone(),
                serial: Some("keyboard".into()),
                unit_id: after_unit,
                ..dev("keyboard", DIRECT_DEVICE_INDEX, true)
            };
            assert_eq!(same_device_lifecycle(&previous, &next), expected);
            assert_eq!(same_device_lifecycle(&next, &previous), expected);
            let previous = AgentDevice {
                serial: Some("another-keyboard".into()),
                ..previous
            };
            assert!(!same_device_lifecycle(&previous, &next));
        }
    }
}

#[test]
fn regression_reapply_budget_does_not_transfer_to_replacement_in_same_slot() {
    let previous = [AgentDevice {
        unit_id: [1, 2, 3, 4],
        ..dev("legacy-slot", 1, true)
    }];
    let replacement = [AgentDevice {
        unit_id: [5, 6, 7, 8],
        ..dev("legacy-slot", 1, true)
    }];
    let (_, mut followup) = plan_reapply(&[], &previous, &BTreeMap::new(), None, false);
    (_, followup) = plan_reapply(&previous, &previous, &followup, None, true);
    assert_eq!(followup.get(&stable_id(&previous[0])), Some(&3));
    let (targets, followup) = plan_reapply(&previous, &replacement, &followup, None, false);
    assert_eq!(
        targets,
        [0],
        "replacement must receive its own first-sighting apply"
    );
    assert_eq!(
        followup.get(&stable_id(&replacement[0])),
        Some(&VOLATILE_REAPPLY_CONFIRM_RETRIES)
    );
}

#[test]
fn reapply_budget_survives_receiver_identity_enrichment() {
    let unknown = dev("legacy-slot", 1, true);
    let unit = AgentDevice {
        unit_id: [1, 2, 3, 4],
        ..dev("legacy-slot", 1, true)
    };
    let serial = AgentDevice {
        serial: Some("KEYBOARD".into()),
        unit_id: [1, 2, 3, 4],
        ..dev("legacy-slot", 1, true)
    };
    let normalized_serial = AgentDevice {
        serial: Some("keyboard".into()),
        unit_id: [1, 2, 3, 4],
        ..dev("serial:keyboard", 1, true)
    };
    for pair in [unknown, unit, serial, normalized_serial].windows(2) {
        let previous = &pair[..1];
        let next = &pair[1..];
        let followup = BTreeMap::from([(stable_id(&previous[0]), 2)]);
        let (targets, retained) = plan_reapply(previous, next, &followup, None, false);
        assert!(
            targets.is_empty(),
            "identity enrichment is not a new arrival"
        );
        assert_eq!(
            retained, followup,
            "ordinary snapshots preserve the spent budget"
        );
        let (targets, retained) = plan_reapply(previous, next, &followup, None, true);
        assert_eq!(targets, [0]);
        assert_eq!(retained.get(&stable_id(&next[0])), Some(&1));
    }
}

#[test]
fn reapply_budget_restarts_when_a_serial_only_receiver_device_is_replaced() {
    let previous = [AgentDevice {
        serial: Some("keyboard-a".into()),
        ..dev("legacy-slot", 1, true)
    }];
    let next = [AgentDevice {
        serial: Some("keyboard-b".into()),
        ..dev("legacy-slot", 1, true)
    }];
    let followup = BTreeMap::from([(stable_id(&previous[0]), 1)]);
    let (targets, followup) = plan_reapply(&previous, &next, &followup, None, true);
    assert_eq!(targets, [0]);
    assert_eq!(
        followup.get(&stable_id(&next[0])),
        Some(&VOLATILE_REAPPLY_CONFIRM_RETRIES)
    );
}

fn receiver_inventory(unit_id: [u8; 4]) -> DeviceInventory {
    let mut inventory = direct_inventory(None, unit_id);
    inventory.receiver.product_id = 0xc548;
    inventory.receiver.unique_id = Some("AA00".into());
    inventory.paired[0].slot = 1;
    inventory.paired[0].kind = DeviceKind::Keyboard;
    inventory
}

#[test]
fn receiver_replacement_and_removal_retire_scoped_recovery_and_late_requests() {
    use openlogi_hid::DisableKeysMask;

    for replacement in [None, Some(receiver_inventory([5, 6, 7, 8]))] {
        let mut orchestrator = orchestrator(Config::default());
        let previous = [receiver_inventory([1, 2, 3, 4])];
        orchestrator.refresh_inventory(&previous, &[], false);
        let shared = orchestrator.shared();
        let route = orchestrator.devices[0]
            .route
            .clone()
            .expect("receiver route");
        drop(
            shared
                .disabled_keys_order
                .begin(&route, Some(DisableKeysMask::EMPTY)),
        );
        orchestrator.refresh_inventory(&previous, &[], false);
        assert_eq!(orchestrator.disabled_keys_recovery.len(), 1);
        let pending = shared
            .disabled_keys_order
            .begin(&route, Some(DisableKeysMask::CAPS_LOCK));
        let ticket = pending.ticket();
        let next: Vec<_> = replacement.into_iter().collect();
        orchestrator.refresh_inventory(&next, &[], false);
        assert!(
            !ticket.is_current(),
            "old request cannot write to the replacement"
        );
        assert!(orchestrator.disabled_keys_recovery.is_empty());
        drop(pending);
        orchestrator.refresh_inventory(&next, &[], false);
        assert!(
            orchestrator.disabled_keys_recovery.is_empty(),
            "late cancellation cannot revive retired recovery"
        );
        if next.is_empty() {
            assert!(orchestrator.reapply_followup.is_empty());
            orchestrator.refresh_inventory(&previous, &[], false);
        }
        assert_eq!(
            orchestrator
                .reapply_followup
                .get(&stable_id(&orchestrator.devices[0])),
            Some(&VOLATILE_REAPPLY_CONFIRM_RETRIES)
        );
    }
}

#[test]
fn receiver_identity_enrichment_preserves_requests_and_scoped_recovery() {
    use openlogi_hid::DisableKeysMask;

    let mut orchestrator = orchestrator(Config::default());
    let mut inventory = receiver_inventory([0; 4]);
    orchestrator.refresh_inventory(std::slice::from_ref(&inventory), &[], false);
    let shared = orchestrator.shared();
    let route = orchestrator.devices[0]
        .route
        .clone()
        .expect("receiver route");
    let pending = shared
        .disabled_keys_order
        .begin(&route, Some(DisableKeysMask::EMPTY));
    let ticket = pending.ticket();
    inventory.paired[0]
        .model_info
        .as_mut()
        .expect("model")
        .unit_id = [1, 2, 3, 4];
    orchestrator.refresh_inventory(std::slice::from_ref(&inventory), &[], false);
    assert!(
        ticket.is_current(),
        "learning the unit ID must not retire a request"
    );
    drop(pending);
    orchestrator.refresh_inventory_for_settings_confirmation(
        std::slice::from_ref(&inventory),
        &[],
        false,
    );
    let recovery = orchestrator.disabled_keys_recovery.clone();
    assert_eq!(
        recovery.get(&stable_id(&orchestrator.devices[0])),
        Some(&(VOLATILE_REAPPLY_CONFIRM_RETRIES - 1))
    );
    inventory.paired[0]
        .model_info
        .as_mut()
        .expect("model")
        .serial_number = Some("keyboard".into());
    orchestrator.refresh_inventory(std::slice::from_ref(&inventory), &[], false);
    assert_eq!(
        orchestrator.disabled_keys_recovery, recovery,
        "learning a serial keeps the remaining scoped budget"
    );
}

#[test]
fn reapply_targets_new_arrivals_and_transitions() {
    // First sighting of an online device → re-apply.
    assert_eq!(reapply_targets(&[], &[dev("a", 1, true)], false), vec![0]);
    // Steady state → nothing.
    assert!(reapply_targets(&[dev("a", 1, true)], &[dev("a", 1, true)], false).is_empty());
    // Replug under a new route (same key, new slot) → re-apply.
    assert_eq!(
        reapply_targets(&[dev("a", 1, true)], &[dev("a", 2, true)], false),
        vec![0]
    );
    // Waking from device sleep (offline → online) → re-apply.
    assert_eq!(
        reapply_targets(&[dev("a", 1, false)], &[dev("a", 1, true)], false),
        vec![0]
    );
    // Going to sleep (online → offline) → nothing.
    assert!(reapply_targets(&[dev("a", 1, true)], &[dev("a", 1, false)], false).is_empty());
}

#[test]
fn reapply_targets_disambiguates_same_model_duplicates() {
    // Two devices can share a model key but are distinct physical units at
    // different Bolt slots, so they have distinct stable ids. A steady tick
    // with both already online must target NEITHER.
    let prev = [dev("dup", 1, true), dev("dup", 2, true)];
    let next = [dev("dup", 1, true), dev("dup", 2, true)];
    assert!(reapply_targets(&prev, &next, false).is_empty());
}

#[test]
fn reapply_targets_skip_offline_and_routeless_devices() {
    // A paired-but-asleep new arrival waits for its online transition —
    // writing now would only time out against a sleeping device.
    assert!(reapply_targets(&[], &[dev("a", 1, false)], false).is_empty());
    let routeless = AgentDevice {
        route: None,
        ..dev("b", 2, true)
    };
    assert!(reapply_targets(&[], &[routeless], false).is_empty());
}

#[test]
fn reapply_all_targets_every_online_device() {
    let prev = [dev("a", 1, true), dev("b", 2, false)];
    let next = [dev("a", 1, true), dev("b", 2, false)];
    // The post-wake snapshot looks identical to the pre-sleep one; the
    // flag still re-applies to the online device (and only that one).
    assert_eq!(reapply_targets(&prev, &next, true), vec![0]);
}

#[test]
fn receiver_reconnect_requests_capture_rearm() {
    let prev = [dev("selected", 1, false), dev("other", 2, true)];
    let next = [dev("selected", 1, true), dev("other", 2, true)];

    assert_eq!(reapply_targets(&prev, &next, false), [0]);
    assert!(reapply_targets(&[dev("other", 2, true)], &[dev("other", 2, true)], false).is_empty());
}

#[test]
fn system_wake_requests_capture_rearm_for_online_devices() {
    let devices = [dev("selected", 1, true), dev("other", 2, true)];

    assert_eq!(reapply_targets(&devices, &devices, true), [0, 1]);
}

#[test]
fn steady_inventory_does_not_cycle_capture() {
    let devices = [dev("selected", 1, true)];

    assert!(reapply_targets(&devices, &devices, false).is_empty());
}

#[test]
fn plan_reapply_retries_a_first_sighting_for_a_bounded_run() {
    // First sighting: applied now, queued for VOLATILE_REAPPLY_CONFIRM_RETRIES
    // confirming re-applies. A cold restart can leave the device still
    // booting, so the initial write and a single confirm need a retry run,
    // not a one-shot confirm.
    let (targets, followup) = plan_reapply(&[], &[dev("a", 1, true)], &BTreeMap::new(), None, true);
    assert_eq!(targets, vec![0]);
    assert_eq!(
        followup,
        BTreeMap::from([(
            stable_id(&dev("a", 1, true)),
            VOLATILE_REAPPLY_CONFIRM_RETRIES
        )])
    );
    // Each delayed confirmation after a first sighting re-applies once and
    // decrements the remaining retry budget — the device may still be booting.
    let prev = [dev("a", 1, true)];
    let followup_in = BTreeMap::from([(
        stable_id(&dev("a", 1, true)),
        VOLATILE_REAPPLY_CONFIRM_RETRIES,
    )]);
    let (targets, followup) = plan_reapply(&prev, &prev, &followup_in, None, true);
    assert_eq!(targets, vec![0]);
    assert_eq!(
        followup,
        BTreeMap::from([(
            stable_id(&dev("a", 1, true)),
            VOLATILE_REAPPLY_CONFIRM_RETRIES - 1,
        )])
    );
    // The budget exhausts: a last retry fires but queues no further ones.
    let followup_in = BTreeMap::from([(stable_id(&dev("a", 1, true)), 1)]);
    let (targets, followup) = plan_reapply(&prev, &prev, &followup_in, None, true);
    assert_eq!(targets, vec![0]);
    assert!(followup.is_empty());
    // Steady state after that: nothing.
    let (targets, _) = plan_reapply(&prev, &prev, &BTreeMap::new(), None, true);
    assert!(targets.is_empty());
}

#[test]
fn plan_reapply_transitions_queue_one_link_race_confirm() {
    // A wake from device sleep re-applies now and queues exactly one
    // confirming pass: the device was already booted (no boot ladder), but
    // the immediate write races the link still re-establishing, and drowsy
    // firmware can ACK it yet keep the old value.
    let (targets, followup) = plan_reapply(
        &[dev("a", 1, false)],
        &[dev("a", 1, true)],
        &BTreeMap::new(),
        None,
        true,
    );
    assert_eq!(targets, vec![0]);
    assert_eq!(
        followup,
        BTreeMap::from([(
            stable_id(&dev("a", 1, true)),
            RECONNECT_REAPPLY_CONFIRM_RETRIES,
        )])
    );
    // The confirm drains on the next steady tick.
    let steady = [dev("a", 1, true)];
    let (targets, followup) = plan_reapply(&steady, &steady, &followup, None, true);
    assert_eq!(targets, vec![0]);
    assert!(followup.is_empty());
}

#[test]
fn plan_reapply_reconnect_mid_boot_run_keeps_the_larger_budget() {
    // A reconnect while boot confirmations are still draining must not shrink
    // the remaining boot ladder down to the link-race budget.
    let followup_in = BTreeMap::from([(
        stable_id(&dev("a", 1, true)),
        VOLATILE_REAPPLY_CONFIRM_RETRIES,
    )]);
    let (targets, followup) = plan_reapply(
        &[dev("a", 1, false)],
        &[dev("a", 1, true)],
        &followup_in,
        None,
        true,
    );
    assert_eq!(targets, vec![0]);
    assert_eq!(
        followup,
        BTreeMap::from([(
            stable_id(&dev("a", 1, true)),
            VOLATILE_REAPPLY_CONFIRM_RETRIES - 1,
        )])
    );
}

#[test]
fn plan_reapply_wake_targets_get_a_confirm_retry_run() {
    // A system wake re-applies to every online device *and* queues the same
    // confirm-retry run a first sighting gets: post-wake, a receiver can
    // enumerate while its mouse link is still re-establishing, so the first
    // write can time out just like the cold-boot race (#527). Offline devices
    // stay untargeted and unqueued; they re-apply on their own transition.
    let prev = [dev("a", 1, true), dev("b", 2, false)];
    let (targets, followup) = plan_reapply(
        &prev,
        &prev,
        &BTreeMap::new(),
        Some(VOLATILE_REAPPLY_CONFIRM_RETRIES),
        false,
    );
    assert_eq!(targets, vec![0]);
    assert_eq!(
        followup,
        BTreeMap::from([(
            stable_id(&dev("a", 1, true)),
            VOLATILE_REAPPLY_CONFIRM_RETRIES
        )])
    );
    // The run then drains at the usual cadence on steady ticks.
    let (targets, followup) = plan_reapply(&prev, &prev, &followup, None, true);
    assert_eq!(targets, vec![0]);
    assert_eq!(
        followup,
        BTreeMap::from([(
            stable_id(&dev("a", 1, true)),
            VOLATILE_REAPPLY_CONFIRM_RETRIES - 1,
        )])
    );
}

#[test]
fn plan_reapply_device_wake_forces_the_link_race_budget() {
    // A `0x1d4b` reconnect broadcast forces a re-apply even on a snapshot
    // with no observable transition (the nap was too short for any
    // reconciliation to have seen the device offline), but queues only the
    // single link-race confirm — not the boot ladder — so an ordinary mouse
    // nap costs two write rounds, not five.
    let prev = [dev("a", 1, true)];
    let (targets, followup) = plan_reapply(
        &prev,
        &prev,
        &BTreeMap::new(),
        Some(RECONNECT_REAPPLY_CONFIRM_RETRIES),
        false,
    );
    assert_eq!(targets, vec![0]);
    assert_eq!(
        followup,
        BTreeMap::from([(
            stable_id(&dev("a", 1, true)),
            RECONNECT_REAPPLY_CONFIRM_RETRIES,
        )])
    );
    let (targets, followup) = plan_reapply(&prev, &prev, &followup, None, true);
    assert_eq!(targets, vec![0]);
    assert!(followup.is_empty());
}

#[test]
fn plan_reapply_skips_a_followup_that_went_offline() {
    let prev = [dev("a", 1, true)];
    let (targets, followup) = plan_reapply(
        &prev,
        &[dev("a", 1, false)],
        &BTreeMap::from([(
            stable_id(&dev("a", 1, true)),
            VOLATILE_REAPPLY_CONFIRM_RETRIES,
        )]),
        None,
        true,
    );
    assert!(targets.is_empty());
    assert!(followup.is_empty());
}

#[test]
fn confirmation_budget_survives_config_key_adoption() {
    use openlogi_core::device_order::PhysicalDeviceKey;

    let legacy = "receiver:aa00:slot:1";
    let mut config = Config::default();
    config.set_disabled_keys(legacy, BTreeSet::from([DisableKey::CapsLock]));
    let mut inventory = direct_inventory(None, [1, 2, 3, 4]);
    inventory.receiver.product_id = 0xc548;
    inventory.receiver.unique_id = Some("AA00".into());
    inventory.paired[0].slot = 1;
    let mut orchestrator = orchestrator(config.clone());

    orchestrator.refresh_inventory(std::slice::from_ref(&inventory), &[], false);
    assert_eq!(orchestrator.devices[0].config_key, legacy);
    assert!(orchestrator.needs_reapply_confirmation());

    let canonical = PhysicalDeviceKey::parse("unit:01020304").expect("key");
    assert!(config.adopt_route(&canonical, legacy, None));
    orchestrator.reload_config(config);
    orchestrator.refresh_inventory_for_settings_confirmation(
        std::slice::from_ref(&inventory),
        &[],
        false,
    );

    assert_eq!(orchestrator.devices[0].config_key, canonical.as_str());
    assert_eq!(
        orchestrator
            .reapply_followup
            .get(&stable_id(&orchestrator.devices[0])),
        Some(&(VOLATILE_REAPPLY_CONFIRM_RETRIES - 1)),
        "the active physical device keeps its confirmation budget after key adoption"
    );
}

#[tokio::test]
async fn lighting_refusal_survives_confirmations_until_policy_change_or_reconnect() {
    use openlogi_core::config::{Lighting, lighting::PowerSaving};
    use openlogi_device::test_support::publish_scripted_channel;
    use openlogi_hid::WriteError;

    let mut orch = orchestrator(Config::default());
    let mut inventory = direct_inventory(None, [1, 2, 3, 4]);
    inventory.receiver.product_id = 0xc33f;
    inventory.paired[0].kind = DeviceKind::Keyboard;
    let route = DeviceRoute::for_slot(&inventory, DIRECT_DEVICE_INDEX).unwrap();
    let snapshots = std::slice::from_ref(&inventory);
    orch.refresh_inventory(snapshots, &[], false);
    let (_shared, _) =
        publish_scripted_channel(&orch.shared.channel_registry, "rgb", route.clone(), |_| {
            None
        })
        .await;
    // A non-G512 refuses host power timers during preflight.
    let settings = Lighting {
        power_saving: Some(PowerSaving {
            idle_seconds: 30,
            off_seconds: 120,
        }),
        ..Lighting::default()
    };
    let submit = |orch: &Orchestrator| orch.shared.device(&route).lighting(&settings);
    let refused = submit(&orch).unwrap().finish().await.unwrap_err();
    assert!(matches!(refused, WriteError::LightUnsupported { .. }));
    let mut config = Config::default();
    config.set_lighting("unit:01020304", settings.clone());
    orch.reload_config(config);
    orch.refresh_inventory_for_settings_confirmation(snapshots, &[], false);
    assert_eq!(submit(&orch).err(), Some(refused.clone()));
    assert!(
        orch.needs_reapply_confirmation(),
        "other settings keep their retries"
    );

    orch.reload_config(Config::default());
    assert_eq!(submit(&orch).unwrap().finish().await, Err(refused.clone()));
    orch.reapply_reconnected_on_next_refresh();
    orch.refresh_inventory(snapshots, &[], false);
    assert_eq!(submit(&orch).unwrap().finish().await, Err(refused.clone()));
    orch.refresh_inventory(&[], &[], false);
    orch.refresh_inventory(snapshots, &[], false);
    assert_eq!(submit(&orch).unwrap().finish().await, Err(refused));
}

#[test]
fn orchestrator_exposes_only_the_bounded_confirmation_run() {
    let mut orchestrator = orchestrator(Config::default());
    let inventory = direct_inventory(Some("serial-1"), [1, 2, 3, 4]);

    orchestrator.refresh_inventory(std::slice::from_ref(&inventory), &[], false);
    assert!(orchestrator.needs_reapply_confirmation());

    for _ in 0..(VOLATILE_REAPPLY_CONFIRM_RETRIES + 2) {
        orchestrator.refresh_inventory(std::slice::from_ref(&inventory), &[], false);
        assert!(
            orchestrator.needs_reapply_confirmation(),
            "ordinary lifecycle snapshots must preserve the confirmation budget"
        );
    }

    for confirmations_left in (0..VOLATILE_REAPPLY_CONFIRM_RETRIES).rev() {
        orchestrator.refresh_inventory_for_settings_confirmation(
            std::slice::from_ref(&inventory),
            &[],
            false,
        );
        assert_eq!(
            orchestrator.needs_reapply_confirmation(),
            confirmations_left > 0
        );
    }
}

#[test]
fn reconnect_broadcast_forces_one_confirming_reapply() {
    let mut orchestrator = orchestrator(Config::default());
    let inventory = direct_inventory(Some("serial-1"), [1, 2, 3, 4]);
    orchestrator.refresh_inventory(std::slice::from_ref(&inventory), &[], false);
    for _ in 0..VOLATILE_REAPPLY_CONFIRM_RETRIES {
        orchestrator.refresh_inventory_for_settings_confirmation(
            std::slice::from_ref(&inventory),
            &[],
            false,
        );
    }
    assert!(!orchestrator.needs_reapply_confirmation());
    // A `0x1d4b` reconnect broadcast: the next snapshot re-applies (despite no
    // observable transition) and queues exactly one confirming pass.
    orchestrator.reapply_reconnected_on_next_refresh();
    orchestrator.refresh_inventory(std::slice::from_ref(&inventory), &[], false);
    assert!(orchestrator.needs_reapply_confirmation());
    orchestrator.refresh_inventory_for_settings_confirmation(
        std::slice::from_ref(&inventory),
        &[],
        false,
    );
    assert!(!orchestrator.needs_reapply_confirmation());
}

#[test]
fn forced_reapply_requests_coalesce_to_the_larger_budget() {
    let mut orchestrator = orchestrator(Config::default());
    let inventory = direct_inventory(Some("serial-1"), [1, 2, 3, 4]);
    orchestrator.refresh_inventory(std::slice::from_ref(&inventory), &[], false);
    for _ in 0..VOLATILE_REAPPLY_CONFIRM_RETRIES {
        orchestrator.refresh_inventory_for_settings_confirmation(
            std::slice::from_ref(&inventory),
            &[],
            false,
        );
    }
    // A reconnect broadcast landing after a system wake (before its snapshot)
    // must not shrink the wake's boot-race ladder.
    orchestrator.reapply_volatile_on_next_refresh();
    orchestrator.reapply_reconnected_on_next_refresh();
    orchestrator.refresh_inventory(std::slice::from_ref(&inventory), &[], false);
    for confirmations_left in (0..VOLATILE_REAPPLY_CONFIRM_RETRIES).rev() {
        assert!(orchestrator.needs_reapply_confirmation());
        orchestrator.refresh_inventory_for_settings_confirmation(
            std::slice::from_ref(&inventory),
            &[],
            false,
        );
        assert_eq!(
            orchestrator.needs_reapply_confirmation(),
            confirmations_left > 0
        );
    }
}

/// Every sequence of up to three forced requests between two refreshes. The
/// refresh drains what the sequence earned: the largest requested budget, and
/// a rearm of every capture when a system resume arrived at any point.
#[test]
fn forced_reapply_holds_coalesced_requests_until_a_refresh_drains_them() {
    type Request = fn(ForcedReapply) -> ForcedReapply;
    let requests: [(&str, Request, u8, bool); 3] = [
        (
            "settings reset",
            ForcedReapply::settings_reset,
            VOLATILE_REAPPLY_CONFIRM_RETRIES,
            false,
        ),
        (
            "device reconnect",
            ForcedReapply::device_reconnected,
            RECONNECT_REAPPLY_CONFIRM_RETRIES,
            false,
        ),
        (
            "system resume",
            ForcedReapply::system_resumed,
            VOLATILE_REAPPLY_CONFIRM_RETRIES,
            true,
        ),
    ];
    // Each base-4 digit of `code` is one request slot; 0 leaves it empty.
    for code in 0..4_usize.pow(3) {
        let sequence: Vec<_> = [code % 4, code / 4 % 4, code / 16]
            .into_iter()
            .filter_map(|digit| digit.checked_sub(1))
            .map(|i| requests[i])
            .collect();
        let names: Vec<_> = sequence.iter().map(|(name, ..)| *name).collect();
        let mut latch = sequence
            .iter()
            .fold(ForcedReapply::default(), |latch, (_, request, ..)| {
                request(latch)
            });
        let drained = std::mem::take(&mut latch);
        assert_eq!(
            (drained.budget(), drained.rearms_every_capture()),
            (
                sequence.iter().map(|&(_, _, budget, _)| budget).max(),
                sequence.iter().any(|&(.., rearm)| rearm),
            ),
            "{names:?}"
        );
        assert_eq!(
            (latch.budget(), latch.rearms_every_capture()),
            (None, false),
            "{names:?}: the next refresh forces nothing"
        );
    }
}

#[tokio::test]
async fn analog_replays_on_connect_replug_scan_and_changed_config_only() {
    use openlogi_core::config::analog::AnalogSettings;
    use openlogi_device::{
        inventory::events::{SwitchScan, SwitchScanUpdate},
        test_support::publish_scripted_channel,
    };
    use tokio::sync::mpsc;

    let mut inv = direct_inventory(None, [1, 2, 3, 4]);
    inv.receiver.product_id = 0xc35f;
    inv.paired[0].kind = DeviceKind::Keyboard;
    inv.paired[0].capabilities = Some(Capabilities::default());
    let route = DeviceRoute::for_slot(&inv, DIRECT_DEVICE_INDEX).unwrap();
    let mut config = Config::default();
    let key = "unit:01020304";
    config.devices.entry(key.into()).or_default().analog = Some(AnalogSettings::default());
    let mut orch = orchestrator(config.clone());
    let (tx, mut applied) = mpsc::unbounded_channel();
    let (channel, _) = publish_scripted_channel(
        &orch.shared.channel_registry,
        "keyboard",
        route.clone(),
        move |r| {
            if (r[2], r[3] >> 4) == (12, 5) {
                let _ = tx.send(());
            }
            crate::hardware::tests::g512::reply(r)
        },
    )
    .await;
    let wait = async |rx: &mut mpsc::UnboundedReceiver<()>| {
        tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv())
            .await
            .unwrap()
            .unwrap();
    };
    orch.refresh_inventory(&[inv.clone()], &[], false);
    wait(&mut applied).await;
    inv.paired[0].settings_revision += 1;
    orch.refresh_inventory(&[inv.clone()], &[], false);
    for _ in 0..4 {
        orch.refresh_inventory_for_settings_confirmation(std::slice::from_ref(&inv), &[], false);
    }
    assert_eq!(orch.shared.analog_order.requested(&route), 1);
    orch.refresh_inventory(&[], &[], false);
    orch.refresh_inventory(&[inv], &[], false);
    wait(&mut applied).await;
    let scan = SwitchScanUpdate::scripted(&channel, SwitchScan::Finished);
    orch.after_switch_scan(&scan);
    wait(&mut applied).await;
    config
        .devices
        .get_mut(key)
        .unwrap()
        .analog
        .as_mut()
        .unwrap()
        .rapid_trigger = true;
    orch.reload_config(config.clone());
    wait(&mut applied).await;
    let before = orch.shared.analog_order.requested(&route);
    orch.reload_config(config.clone());
    let (replacement, _) = publish_scripted_channel(
        &orch.shared.channel_registry,
        "keyboard",
        route.clone(),
        |_| None,
    )
    .await;
    orch.after_switch_scan(&scan);
    assert_eq!(orch.shared.analog_order.requested(&route), before);
    config.set_device_enabled(key, false);
    orch.reload_config(config);
    let retired = orch.shared.analog_order.requested(&route);
    orch.after_switch_scan(&SwitchScanUpdate::scripted(
        &replacement,
        SwitchScan::Finished,
    ));
    assert_eq!(orch.shared.analog_order.requested(&route), retired);
}

fn g512_lighting_config(key: &str, link: &str, with_override: bool) -> Config {
    use openlogi_core::config::Lighting;
    let mut config = Config::default();
    config.set_lighting(key, Lighting::default());
    if with_override {
        config
            .devices
            .get_mut(key)
            .unwrap()
            .links
            .entry(link.into())
            .or_default()
            .overrides
            .lighting = Some(Lighting {
            brightness: 30,
            ..Lighting::default()
        });
    }
    config
}

#[tokio::test]
async fn g512_disable_and_lighting_removal_release_the_live_claim() {
    use openlogi_core::config::{Lighting, analog::AnalogSettings};
    use openlogi_device::inventory::events::{SwitchScan, SwitchScanUpdate};
    use openlogi_device::test_support::publish_scripted_channel;

    let _route = crate::hardware::tests::g512::ROUTE_TEST.read().await;

    let mut inv = direct_inventory(None, [1, 2, 3, 4]);
    inv.receiver.product_id = 0xc35f;
    inv.paired[0].kind = DeviceKind::Keyboard;
    let route = DeviceRoute::for_slot(&inv, DIRECT_DEVICE_INDEX).unwrap();
    let key = "unit:01020304";
    let mut orch = orchestrator(Config::default());
    orch.refresh_inventory(&[inv], &[], false);
    let (tx, mut modes) = tokio::sync::mpsc::unbounded_channel();
    let (shared, handle) = publish_scripted_channel(
        &orch.shared.channel_registry,
        "rgb",
        route.clone(),
        move |r| {
            if (r[2], r[3] >> 4) == (9, 6) {
                let _ = tx.send(r[4]);
            }
            crate::hardware::tests::g512::reply(r)
        },
    )
    .await;
    let next = async |rx: &mut tokio::sync::mpsc::UnboundedReceiver<u8>| {
        tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap()
    };
    let settle = async || {
        openlogi_hid::lighting::LightingJob::spawn(&route, |_| async { Ok(()) })
            .unwrap()
            .finish()
            .await
            .unwrap();
    };
    for disable in [true, false] {
        let link = "direct:046d:c35f";
        let mut config = g512_lighting_config(key, link, disable);
        orch.reload_config(config.clone());
        assert_eq!(next(&mut modes).await, 5);
        // Wait for the worker to publish the lease before changing config.
        settle().await;
        if disable {
            config.set_effective_lighting(
                key,
                link,
                Lighting {
                    brightness: 71,
                    ..Lighting::default()
                },
            );
            orch.reload_config(config.clone());
            assert_eq!(next(&mut modes).await, 5);
            settle().await;
            assert_eq!(config.lighting(key), Some(Lighting::default()));
            // The watcher emits completion with the original Changed
            // update when the final animation report never arrives.
            let fallback = SwitchScanUpdate::scripted(&shared, SwitchScan::Changed);
            orch.after_switch_scan(&fallback);
            assert_eq!(next(&mut modes).await, 5);
            config.devices.get_mut(key).unwrap().analog = Some(AnalogSettings::default());
            orch.reload_config(config.clone());
            let toggle = handle.hold_next_response(
                openlogi_fixture::RequestMatch::Hidpp20,
                &[
                    0x11, 255, 12, 0x50, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                ],
            );
            // Serialize the scan restore behind any config upload.
            orch.after_switch_scan(&SwitchScanUpdate::scripted(&shared, SwitchScan::Finished));
            tokio::time::timeout(std::time::Duration::from_secs(3), toggle.request_written())
                .await
                .unwrap();
            assert_eq!(
                modes.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            );
            toggle.release();
            assert_eq!(next(&mut modes).await, 5);
            let reports = handle.written_reports();
            let sequence = reports
                .iter()
                .map(|r| (r[2], r[3] >> 4))
                .filter(|op| matches!(op, (9, 6) | (12, 5)))
                .collect::<Vec<_>>();
            assert!(sequence.ends_with(&[(12, 5), (9, 6)]));
            settle().await;

            config.set_device_enabled(key, false);
        } else {
            config.devices.get_mut(key).unwrap().lighting = None;
        }
        orch.reload_config(config);
        assert_eq!(next(&mut modes).await, 0);
        let reports = handle.written_reports();
        assert_eq!(reports[reports.len() - 2][4..7], [1, 0, 0]);
    }
}
