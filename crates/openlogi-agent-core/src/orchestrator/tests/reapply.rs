//! Which devices re-apply their volatile settings, and how many confirming passes they get.

use super::*;
use openlogi_core::device::UnitId;

use crate::orchestrator::reapply::ForcedReapply;
use std::collections::BTreeMap;
use std::time::Duration;

use openlogi_core::color::Rgb;
use openlogi_core::config::{Lighting, SmartShift, WheelMode};
use openlogi_device::test_support::publish_scripted_channel;
use tokio::sync::mpsc;

#[tokio::test]
async fn a_reconnect_publishes_settings_after_the_saved_dpi_reaches_hardware() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("unit:01020304"), |device| {
        device.dpi = Some(Dpi::new(1600));
    });
    let mut orch = orchestrator(config);
    let mut inventory = direct_inventory(None, [1, 2, 3, 4].into());
    inventory.paired[0].capabilities = Some(Capabilities {
        pointer: true,
        ..Capabilities::default()
    });
    let snapshot = InventorySnapshot {
        inventories: vec![inventory.clone()],
        standalone: Vec::new(),
        hid_open_failures: false,
    };
    orch.refresh_inventory(snapshot.clone(), InventoryRefreshKind::Observed);
    let route = DeviceRoute::for_slot(&inventory, DIRECT_DEVICE_INDEX).unwrap();
    let current = Arc::new(std::sync::Mutex::new(3200u16));
    let writing = Arc::new(tokio::sync::Notify::new());
    let (release, wait) = std::sync::mpsc::channel();
    let wait = std::sync::Mutex::new(wait);
    let _channel = publish_scripted_channel(
        &orch.shared.channel_registry,
        "reconnecting-mouse",
        route.clone(),
        {
            let current = current.clone();
            let writing = writing.clone();
            move |request| {
                let mut reply = vec![0; 20];
                reply[..4].copy_from_slice(&request[..4]);
                reply[0] = 0x11;
                match (request[2], request[3] >> 4) {
                    (0, 1) => reply[4] = 4,
                    (0, 0) => reply[4] = u8::from(request[4..6] == [0x22, 0x01]) * 2,
                    (2, 0) => reply[4] = 1,
                    (2, 1) => reply[5..11].copy_from_slice(&[0x06, 0x40, 0x0c, 0x80, 0, 0]),
                    (2, 2) => reply[5..7].copy_from_slice(&current.lock().unwrap().to_be_bytes()),
                    (2, 3) => {
                        writing.notify_one();
                        wait.lock()
                            .unwrap()
                            .recv_timeout(Duration::from_secs(3))
                            .unwrap();
                        *current.lock().unwrap() = u16::from_be_bytes([request[5], request[6]]);
                    }
                    _ => panic!("unexpected request: {request:02x?}"),
                }
                Some(reply)
            }
        },
    )
    .await;
    let mut observed = orch.observable.subscribe();
    orch.reapply_reconnected_on_next_refresh();
    orch.refresh_inventory(snapshot.clone(), InventoryRefreshKind::Observed);
    tokio::time::timeout(Duration::from_secs(2), writing.notified())
        .await
        .expect("reconnect submits the saved DPI");
    assert!(
        !observed.has_changed().unwrap(),
        "queued writes do not claim settings have landed"
    );
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), observed.changed())
        .await
        .expect("completion invalidates client settings")
        .unwrap();
    assert_eq!(
        orch.shared.read_dpi(&route).await.unwrap().current,
        Dpi::new(1600)
    );
    let revision = orch.observable.snapshot().inventory[0].paired[0].settings_revision;
    assert_ne!(revision, inventory.paired[0].settings_revision);
    orch.refresh_inventory(snapshot, InventoryRefreshKind::Observed);
    assert_eq!(
        orch.observable.snapshot().inventory[0].paired[0].settings_revision,
        revision,
        "an ordinary scan preserves the completion revision"
    );
}

#[tokio::test]
async fn re_enabling_an_online_device_restores_unchanged_volatile_settings() {
    let key = ConfigKey::legacy_model("serial:mouse");
    let mut config = Config::default();
    config.edit_device(&key, |device| {
        device.enabled = false;
        device.dpi = Some(Dpi::new(1600));
        device.report_rate = Some(ReportRate::new(1000));
        device.smartshift = Some(SmartShift {
            mode: WheelMode::Free,
            auto_disengage: openlogi_hid::SmartShiftAutoDisengage::try_from(30).unwrap(),
            tunable_torque: None,
        });
        device.lighting = Some(Lighting {
            enabled: true,
            color: Rgb::new(0x24, 0x68, 0xac),
            brightness: openlogi_core::hid::Percent::clamped(50),
        });
    });
    let mut orch = orchestrator(config.clone());
    let mut mouse = dev("serial:mouse", 1, true);
    mouse.serial = Some("mouse".into());
    mouse.capabilities = Some(Capabilities {
        pointer: true,
        report_rate: true,
        ..Capabilities::default()
    });
    orch.devices = vec![mouse];
    orch.rebuild();
    let (written, mut writes) = mpsc::unbounded_channel();
    let mut_dpi = std::sync::Mutex::new(800u16);
    let mut_rate = std::sync::Mutex::new(8u8);
    publish_scripted_channel(
        &orch.shared.channel_registry,
        "reenabled-mouse",
        orch.devices[0].route.clone().unwrap(),
        move |request| {
            let call = (request[2], request[3] >> 4);
            let mut reply = vec![0; 20];
            reply[..4].copy_from_slice(&request[..4]);
            reply[0] = 0x11;
            match call {
                (0, 1) => reply[4] = 4,
                (0, 0) => {
                    reply[4] = match &request[4..6] {
                        [0x22, 0x01] => 2,
                        [0x21, 0x10] => 3,
                        [0x80, 0x60] => 4,
                        [0x80, 0x81] => 5,
                        _ => 0,
                    }
                }
                (2, 0) => reply[4] = 1,
                (2, 1) => reply[5..11].copy_from_slice(&[0x03, 0x20, 0x06, 0x40, 0, 0]),
                (2, 2) => reply[5..7].copy_from_slice(&mut_dpi.lock().unwrap().to_be_bytes()),
                (2, 3) => *mut_dpi.lock().unwrap() = u16::from_be_bytes([request[5], request[6]]),
                (3, 0) => reply[4..7].copy_from_slice(&[2, 10, 0]),
                (4, 0) => reply[4] = 0x81,
                (4, 1) => reply[4] = *mut_rate.lock().unwrap(),
                (4, 2) => *mut_rate.lock().unwrap() = request[4],
                (5, 0) => {
                    reply[4..6].copy_from_slice(&request[4..6]);
                    if request[5] == 0 {
                        reply[6] = 2;
                    }
                }
                (3, 1) | (5, 6 | 7) => reply[..request.len()].copy_from_slice(request),
                _ => panic!("unexpected request: {request:02x?}"),
            }
            if matches!(call, (2, 3) | (3, 1) | (4, 2) | (5, 6)) {
                written.send((request[2], request[4..7].to_vec())).unwrap();
            }
            Some(reply)
        },
    )
    .await;

    // No value changes: only the device's enabled state moves.
    config.edit_device(&key, |device| device.enabled = true);
    orch.reload_config(config.clone());
    let mut restored = Vec::new();
    for _ in 0..4 {
        let write = tokio::time::timeout(Duration::from_secs(2), writes.recv())
            .await
            .expect("reenabling must write DPI, SmartShift, report rate, and RGB");
        restored.push(write.unwrap());
    }
    restored.sort();
    assert_eq!(
        restored,
        vec![
            (2, vec![0, 0x06, 0x40]),
            (3, vec![1, 30, 0]),
            (4, vec![1, 0, 0]),
            (5, vec![0x12, 0x34, 0x56]),
        ]
    );
    orch.reload_config(config);
    tokio::time::timeout(Duration::from_millis(20), writes.recv())
        .await
        .expect_err("an unrelated reload must not replay volatile settings");
}

#[test]
fn direct_identity_enrichment_carries_the_spent_followup_budget() {
    let snapshots = [None, Some("keyboard"), None].map(|serial| AgentDevice {
        route: Some(DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb35b,
        }),
        serial: serial.map(str::to_string),
        unit_id: [1, 2, 3, 4].into(),
        ..dev("keyboard", DIRECT_DEVICE_INDEX, true)
    });
    for pair in snapshots.windows(2) {
        let previous = &pair[..1];
        let next = &pair[1..];
        let old_id = stable_id(&previous[0]);
        let next_id = stable_id(&next[0]);
        assert_ne!(old_id, next_id);
        let followup = BTreeMap::from([(old_id, 2)]);
        let (targets, retained) = plan_reapply(
            previous,
            next,
            &followup,
            None,
            InventoryRefreshKind::Observed,
        );
        assert!(targets.is_empty(), "identity enrichment is not an arrival");
        assert_eq!(retained, BTreeMap::from([(next_id.clone(), 2)]));
        let (targets, retained) = plan_reapply(
            previous,
            next,
            &followup,
            None,
            InventoryRefreshKind::SettingsConfirmation,
        );
        assert_eq!(targets, [0]);
        assert_eq!(retained, BTreeMap::from([(next_id, 1)]));
        let (targets, retained) = plan_reapply(
            previous,
            next,
            &followup,
            Some(1),
            InventoryRefreshKind::SettingsConfirmation,
        );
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
            ([1, 2, 3, 4].into(), [1, 2, 3, 4].into(), true),
            ([1, 2, 3, 4].into(), [5, 6, 7, 8].into(), false),
            (UnitId::UNKNOWN, [1, 2, 3, 4].into(), false),
            ([1, 2, 3, 4].into(), UnitId::UNKNOWN, false),
            (UnitId::UNKNOWN, UnitId::UNKNOWN, false),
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
        unit_id: [1, 2, 3, 4].into(),
        ..dev("legacy-slot", 1, true)
    }];
    let replacement = [AgentDevice {
        unit_id: [5, 6, 7, 8].into(),
        ..dev("legacy-slot", 1, true)
    }];
    let (_, mut followup) = plan_reapply(
        &[],
        &previous,
        &BTreeMap::new(),
        None,
        InventoryRefreshKind::Observed,
    );
    (_, followup) = plan_reapply(
        &previous,
        &previous,
        &followup,
        None,
        InventoryRefreshKind::SettingsConfirmation,
    );
    assert_eq!(followup.get(&stable_id(&previous[0])), Some(&3));
    let (targets, followup) = plan_reapply(
        &previous,
        &replacement,
        &followup,
        None,
        InventoryRefreshKind::Observed,
    );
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
        unit_id: [1, 2, 3, 4].into(),
        ..dev("legacy-slot", 1, true)
    };
    let serial = AgentDevice {
        serial: Some("KEYBOARD".into()),
        unit_id: [1, 2, 3, 4].into(),
        ..dev("legacy-slot", 1, true)
    };
    let normalized_serial = AgentDevice {
        serial: Some("keyboard".into()),
        unit_id: [1, 2, 3, 4].into(),
        ..dev("serial:keyboard", 1, true)
    };
    for pair in [unknown, unit, serial, normalized_serial].windows(2) {
        let previous = &pair[..1];
        let next = &pair[1..];
        let followup = BTreeMap::from([(stable_id(&previous[0]), 2)]);
        let (targets, retained) = plan_reapply(
            previous,
            next,
            &followup,
            None,
            InventoryRefreshKind::Observed,
        );
        assert!(
            targets.is_empty(),
            "identity enrichment is not a new arrival"
        );
        assert_eq!(
            retained, followup,
            "ordinary snapshots preserve the spent budget"
        );
        let (targets, retained) = plan_reapply(
            previous,
            next,
            &followup,
            None,
            InventoryRefreshKind::SettingsConfirmation,
        );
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
    let (targets, followup) = plan_reapply(
        &previous,
        &next,
        &followup,
        None,
        InventoryRefreshKind::SettingsConfirmation,
    );
    assert_eq!(targets, [0]);
    assert_eq!(
        followup.get(&stable_id(&next[0])),
        Some(&VOLATILE_REAPPLY_CONFIRM_RETRIES)
    );
}

fn receiver_inventory(unit_id: UnitId) -> DeviceInventory {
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

    for replacement in [None, Some(receiver_inventory([5, 6, 7, 8].into()))] {
        let mut orchestrator = orchestrator(Config::default());
        let previous = [receiver_inventory([1, 2, 3, 4].into())];
        orchestrator.refresh_inventory(
            InventorySnapshot {
                inventories: previous.to_vec(),
                standalone: Vec::new(),
                hid_open_failures: false,
            },
            InventoryRefreshKind::Observed,
        );
        let shared = orchestrator.shared();
        let route = orchestrator.devices[0]
            .route
            .clone()
            .expect("receiver route");
        drop(
            shared
                .write_orders
                .disabled_keys
                .begin(&route, Some(DisableKeysMask::EMPTY)),
        );
        orchestrator.refresh_inventory(
            InventorySnapshot {
                inventories: previous.to_vec(),
                standalone: Vec::new(),
                hid_open_failures: false,
            },
            InventoryRefreshKind::Observed,
        );
        assert_eq!(orchestrator.reapply.disabled_keys_recovery.len(), 1);
        let pending = shared
            .write_orders
            .disabled_keys
            .begin(&route, Some(DisableKeysMask::CAPS_LOCK));
        let ticket = pending.ticket();
        let next: Vec<_> = replacement.into_iter().collect();
        orchestrator.refresh_inventory(
            InventorySnapshot {
                inventories: next.clone(),
                standalone: Vec::new(),
                hid_open_failures: false,
            },
            InventoryRefreshKind::Observed,
        );
        assert!(
            !ticket.is_current(),
            "old request cannot write to the replacement"
        );
        assert!(orchestrator.reapply.disabled_keys_recovery.is_empty());
        drop(pending);
        orchestrator.refresh_inventory(
            InventorySnapshot {
                inventories: next.clone(),
                standalone: Vec::new(),
                hid_open_failures: false,
            },
            InventoryRefreshKind::Observed,
        );
        assert!(
            orchestrator.reapply.disabled_keys_recovery.is_empty(),
            "late cancellation cannot revive retired recovery"
        );
        if next.is_empty() {
            assert!(orchestrator.reapply.followup.is_empty());
            orchestrator.refresh_inventory(
                InventorySnapshot {
                    inventories: previous.to_vec(),
                    standalone: Vec::new(),
                    hid_open_failures: false,
                },
                InventoryRefreshKind::Observed,
            );
        }
        assert_eq!(
            orchestrator
                .reapply
                .followup
                .get(&stable_id(&orchestrator.devices[0])),
            Some(&VOLATILE_REAPPLY_CONFIRM_RETRIES)
        );
    }
}

#[test]
fn receiver_identity_enrichment_preserves_requests_and_scoped_recovery() {
    use openlogi_hid::DisableKeysMask;

    let mut orchestrator = orchestrator(Config::default());
    let mut inventory = receiver_inventory(UnitId::UNKNOWN);
    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: (std::slice::from_ref(&inventory)).to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    let shared = orchestrator.shared();
    let route = orchestrator.devices[0]
        .route
        .clone()
        .expect("receiver route");
    let pending = shared
        .write_orders
        .disabled_keys
        .begin(&route, Some(DisableKeysMask::EMPTY));
    let ticket = pending.ticket();
    inventory.paired[0]
        .model_info
        .as_mut()
        .expect("model")
        .unit_id = [1, 2, 3, 4].into();
    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: (std::slice::from_ref(&inventory)).to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert!(
        ticket.is_current(),
        "learning the unit ID must not retire a request"
    );
    drop(pending);
    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: (std::slice::from_ref(&inventory)).to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::SettingsConfirmation,
    );
    let recovery = orchestrator.reapply.disabled_keys_recovery.clone();
    assert_eq!(
        recovery.get(&stable_id(&orchestrator.devices[0])),
        Some(&(VOLATILE_REAPPLY_CONFIRM_RETRIES - 1))
    );
    inventory.paired[0]
        .model_info
        .as_mut()
        .expect("model")
        .serial_number = Some("keyboard".into());
    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: (std::slice::from_ref(&inventory)).to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert_eq!(
        orchestrator.reapply.disabled_keys_recovery, recovery,
        "learning a serial keeps the remaining scoped budget"
    );
}

#[test]
fn reapply_targets_new_arrivals_and_transitions() {
    assert_eq!(reapply_targets(&[], &[dev("a", 1, true)], false), vec![0]);
    assert!(reapply_targets(&[dev("a", 1, true)], &[dev("a", 1, true)], false).is_empty());
    assert_eq!(
        reapply_targets(&[dev("a", 1, true)], &[dev("a", 2, true)], false),
        vec![0]
    );
    assert_eq!(
        reapply_targets(&[dev("a", 1, false)], &[dev("a", 1, true)], false),
        vec![0]
    );
    assert!(reapply_targets(&[dev("a", 1, true)], &[dev("a", 1, false)], false).is_empty());
}

#[test]
fn reapply_targets_disambiguates_same_model_duplicates() {
    // Two devices can share a model key but are distinct physical units at
    // different Bolt slots, so they have distinct stable ids.
    let prev = [dev("dup", 1, true), dev("dup", 2, true)];
    let next = [dev("dup", 1, true), dev("dup", 2, true)];
    assert!(reapply_targets(&prev, &next, false).is_empty());
}

#[test]
fn reapply_targets_skip_offline_and_routeless_devices() {
    // Writing now would only time out against a sleeping device.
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
    // The post-wake snapshot looks identical to the pre-sleep one.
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
    // A cold restart can leave the device still booting, so the initial write and a
    // single confirm need a retry run, not a one-shot confirm.
    let (targets, followup) = plan_reapply(
        &[],
        &[dev("a", 1, true)],
        &BTreeMap::new(),
        None,
        InventoryRefreshKind::SettingsConfirmation,
    );
    assert_eq!(targets, vec![0]);
    assert_eq!(
        followup,
        BTreeMap::from([(
            stable_id(&dev("a", 1, true)),
            VOLATILE_REAPPLY_CONFIRM_RETRIES
        )])
    );
    let prev = [dev("a", 1, true)];
    let followup_in = BTreeMap::from([(
        stable_id(&dev("a", 1, true)),
        VOLATILE_REAPPLY_CONFIRM_RETRIES,
    )]);
    let (targets, followup) = plan_reapply(
        &prev,
        &prev,
        &followup_in,
        None,
        InventoryRefreshKind::SettingsConfirmation,
    );
    assert_eq!(targets, vec![0]);
    assert_eq!(
        followup,
        BTreeMap::from([(
            stable_id(&dev("a", 1, true)),
            VOLATILE_REAPPLY_CONFIRM_RETRIES - 1,
        )])
    );
    let followup_in = BTreeMap::from([(stable_id(&dev("a", 1, true)), 1)]);
    let (targets, followup) = plan_reapply(
        &prev,
        &prev,
        &followup_in,
        None,
        InventoryRefreshKind::SettingsConfirmation,
    );
    assert_eq!(targets, vec![0]);
    assert!(followup.is_empty());
    let (targets, _) = plan_reapply(
        &prev,
        &prev,
        &BTreeMap::new(),
        None,
        InventoryRefreshKind::SettingsConfirmation,
    );
    assert!(targets.is_empty());
}

#[test]
fn plan_reapply_transitions_queue_one_link_race_confirm() {
    // The device was already booted (no boot ladder), but the immediate write races
    // the link still re-establishing, and drowsy firmware can ACK it yet keep the
    // old value.
    let (targets, followup) = plan_reapply(
        &[dev("a", 1, false)],
        &[dev("a", 1, true)],
        &BTreeMap::new(),
        None,
        InventoryRefreshKind::SettingsConfirmation,
    );
    assert_eq!(targets, vec![0]);
    assert_eq!(
        followup,
        BTreeMap::from([(
            stable_id(&dev("a", 1, true)),
            RECONNECT_REAPPLY_CONFIRM_RETRIES,
        )])
    );
    let steady = [dev("a", 1, true)];
    let (targets, followup) = plan_reapply(
        &steady,
        &steady,
        &followup,
        None,
        InventoryRefreshKind::SettingsConfirmation,
    );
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
        InventoryRefreshKind::SettingsConfirmation,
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
    // Post-wake, a receiver can enumerate while its mouse link is still
    // re-establishing, so the first write can time out just like the cold-boot race
    // (#527).
    let prev = [dev("a", 1, true), dev("b", 2, false)];
    let (targets, followup) = plan_reapply(
        &prev,
        &prev,
        &BTreeMap::new(),
        Some(VOLATILE_REAPPLY_CONFIRM_RETRIES),
        InventoryRefreshKind::Observed,
    );
    assert_eq!(targets, vec![0]);
    assert_eq!(
        followup,
        BTreeMap::from([(
            stable_id(&dev("a", 1, true)),
            VOLATILE_REAPPLY_CONFIRM_RETRIES
        )])
    );
    let (targets, followup) = plan_reapply(
        &prev,
        &prev,
        &followup,
        None,
        InventoryRefreshKind::SettingsConfirmation,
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
fn plan_reapply_device_wake_forces_the_link_race_budget() {
    // A `0x1d4b` reconnect broadcast forces a re-apply even when the nap was too
    // short for any reconciliation to have seen the device offline. It queues only
    // the single link-race confirm — not the boot ladder — so an ordinary mouse
    // nap costs two write rounds, not five.
    let prev = [dev("a", 1, true)];
    let (targets, followup) = plan_reapply(
        &prev,
        &prev,
        &BTreeMap::new(),
        Some(RECONNECT_REAPPLY_CONFIRM_RETRIES),
        InventoryRefreshKind::Observed,
    );
    assert_eq!(targets, vec![0]);
    assert_eq!(
        followup,
        BTreeMap::from([(
            stable_id(&dev("a", 1, true)),
            RECONNECT_REAPPLY_CONFIRM_RETRIES,
        )])
    );
    let (targets, followup) = plan_reapply(
        &prev,
        &prev,
        &followup,
        None,
        InventoryRefreshKind::SettingsConfirmation,
    );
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
        InventoryRefreshKind::SettingsConfirmation,
    );
    assert!(targets.is_empty());
    assert!(followup.is_empty());
}

#[test]
fn confirmation_budget_survives_config_key_adoption() {
    use openlogi_core::device_order::PhysicalDeviceKey;

    let legacy = "receiver:aa00:slot:1";
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model(legacy), |device| {
        device.disabled_keys = Some(BTreeSet::from([DisableKey::CapsLock]));
    });
    let mut inventory = direct_inventory(None, [1, 2, 3, 4].into());
    inventory.receiver.product_id = 0xc548;
    inventory.receiver.unique_id = Some("AA00".into());
    inventory.paired[0].slot = 1;
    let mut orchestrator = orchestrator(config.clone());

    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: (std::slice::from_ref(&inventory)).to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert_eq!(
        orchestrator.devices[0].config_key,
        ConfigKey::legacy_model(legacy)
    );
    assert!(orchestrator.needs_reapply_confirmation());

    let canonical = PhysicalDeviceKey::parse("unit:01020304").expect("key");
    assert!(config.adopt_route(&canonical, legacy, None));
    orchestrator.reload_config(config);
    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: (std::slice::from_ref(&inventory)).to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::SettingsConfirmation,
    );

    assert_eq!(
        orchestrator.devices[0].config_key,
        ConfigKey::from(canonical.clone())
    );
    assert_eq!(
        orchestrator
            .reapply
            .followup
            .get(&stable_id(&orchestrator.devices[0])),
        Some(&(VOLATILE_REAPPLY_CONFIRM_RETRIES - 1)),
        "the active physical device keeps its confirmation budget after key adoption"
    );
}

#[test]
fn orchestrator_exposes_only_the_bounded_confirmation_run() {
    let mut orchestrator = orchestrator(Config::default());
    let inventory = direct_inventory(Some("serial-1"), [1, 2, 3, 4].into());

    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: (std::slice::from_ref(&inventory)).to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert!(orchestrator.needs_reapply_confirmation());

    for _ in 0..(VOLATILE_REAPPLY_CONFIRM_RETRIES + 2) {
        orchestrator.refresh_inventory(
            InventorySnapshot {
                inventories: (std::slice::from_ref(&inventory)).to_vec(),
                standalone: Vec::new(),
                hid_open_failures: false,
            },
            InventoryRefreshKind::Observed,
        );
        assert!(
            orchestrator.needs_reapply_confirmation(),
            "ordinary lifecycle snapshots must preserve the confirmation budget"
        );
    }

    for confirmations_left in (0..VOLATILE_REAPPLY_CONFIRM_RETRIES).rev() {
        orchestrator.refresh_inventory(
            InventorySnapshot {
                inventories: (std::slice::from_ref(&inventory)).to_vec(),
                standalone: Vec::new(),
                hid_open_failures: false,
            },
            InventoryRefreshKind::SettingsConfirmation,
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
    let inventory = direct_inventory(Some("serial-1"), [1, 2, 3, 4].into());
    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: (std::slice::from_ref(&inventory)).to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    for _ in 0..VOLATILE_REAPPLY_CONFIRM_RETRIES {
        orchestrator.refresh_inventory(
            InventorySnapshot {
                inventories: (std::slice::from_ref(&inventory)).to_vec(),
                standalone: Vec::new(),
                hid_open_failures: false,
            },
            InventoryRefreshKind::SettingsConfirmation,
        );
    }
    assert!(!orchestrator.needs_reapply_confirmation());
    orchestrator.reapply_reconnected_on_next_refresh();
    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: (std::slice::from_ref(&inventory)).to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert!(orchestrator.needs_reapply_confirmation());
    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: (std::slice::from_ref(&inventory)).to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::SettingsConfirmation,
    );
    assert!(!orchestrator.needs_reapply_confirmation());
}

#[test]
fn forced_reapply_requests_coalesce_to_the_larger_budget() {
    let mut orchestrator = orchestrator(Config::default());
    let inventory = direct_inventory(Some("serial-1"), [1, 2, 3, 4].into());
    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: (std::slice::from_ref(&inventory)).to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    for _ in 0..VOLATILE_REAPPLY_CONFIRM_RETRIES {
        orchestrator.refresh_inventory(
            InventorySnapshot {
                inventories: (std::slice::from_ref(&inventory)).to_vec(),
                standalone: Vec::new(),
                hid_open_failures: false,
            },
            InventoryRefreshKind::SettingsConfirmation,
        );
    }
    // A reconnect broadcast landing after a system wake (before its snapshot)
    // must not shrink the wake's boot-race ladder.
    orchestrator.reapply_after_system_resume();
    orchestrator.reapply_reconnected_on_next_refresh();
    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: (std::slice::from_ref(&inventory)).to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    for confirmations_left in (0..VOLATILE_REAPPLY_CONFIRM_RETRIES).rev() {
        assert!(orchestrator.needs_reapply_confirmation());
        orchestrator.refresh_inventory(
            InventorySnapshot {
                inventories: (std::slice::from_ref(&inventory)).to_vec(),
                standalone: Vec::new(),
                hid_open_failures: false,
            },
            InventoryRefreshKind::SettingsConfirmation,
        );
        assert_eq!(
            orchestrator.needs_reapply_confirmation(),
            confirmations_left > 0
        );
    }
}

#[test]
fn forced_reapply_holds_coalesced_requests_until_a_refresh_drains_them() {
    type Request = fn(ForcedReapply) -> ForcedReapply;
    let requests: [(&str, Request, u8, bool); 2] = [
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
    // Each base-3 digit of `code` is one request slot; 0 leaves it empty.
    for code in 0..3_usize.pow(3) {
        let sequence: Vec<_> = [code % 3, code / 3 % 3, code / 9]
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
