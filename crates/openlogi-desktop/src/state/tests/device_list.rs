//! From agent snapshots to the device list: the canonical profile's projection, folding, battery-only changes, and forgetting a device.

use super::*;

/// A mouse paired to a Bolt receiver, reachable by receiver UID + slot.
/// Shares its receiver UID (`82839805`) and unit id (`6be9d300`) with
/// `identity::tests::settings_still_under_the_pre_upgrade_key_are_read_from_it`,
/// so a config entry pre-seeded at `"receiver:82839805:slot:1"` is exactly
/// the legacy, route-keyed entry `adopt_routes` folds into `"unit:6be9d300"`.
fn receiver_inventory() -> DeviceInventory {
    DeviceInventory {
        receiver: ReceiverInfo {
            name: "Bolt Receiver".to_string(),
            vendor_id: 0x046d,
            product_id: 0xc548,
            unique_id: Some("82839805".to_string()),
        },
        paired: vec![PairedDevice {
            slot: 1,
            codename: Some("MX Master 3S".to_string()),
            wpid: None,
            kind: DeviceKind::Mouse,
            online: true,
            battery: None,
            model_info: Some(DeviceModelInfo {
                entity_count: 1,
                serial_number: None,
                unit_id: [0x6b, 0xe9, 0xd3, 0x00],
                transports: DeviceTransports::default(),
                model_ids: [0xb034, 0, 0],
                extended_model_id: 2,
            }),
            capabilities: Some(Capabilities::presumed_from_kind(DeviceKind::Mouse)),
            settings_revision: 0,
            hidpp10: false,
        }],
    }
}

fn canonical_device_profile() -> DeviceProfile {
    let profile: DeviceProfile =
        serde_json::from_str(CANONICAL_DEVICE_PROFILE_JSON).expect("canonical profile parses");
    profile.validate().expect("canonical profile validates");
    profile
}

pub(crate) fn snapshot_candidate(profile: &DeviceProfile) -> AgentSnapshot {
    let editor = app("org.openlogi.synthetic-editor", "Synthetic Editor");
    AgentSnapshot {
        status: AgentStatus {
            accessibility_granted: true,
            hook_installed: true,
            launch_at_login: false,
            inventory: InventoryHealth::Ready,
            protocol_version: PROTOCOL_VERSION,
            agent_version: "synthetic-profile-test".to_string(),
            input_monitoring_granted: true,
            hid_open_failures: false,
            secure_input: openlogi_ipc::SecureInput::Off,
            virtual_keyboard: openlogi_ipc::VirtualKeyboardStatus::Unsupported,
        },
        inventory: profile.inventories.clone(),
        standalone: profile.standalone.clone(),
        camera_active: true,
        pairing: None,
        foreground: ForegroundApps {
            current: Some(editor.clone()),
            recent: vec![editor],
        },
        lights: Vec::new(),
        flow: openlogi_ipc::FlowStatus::default(),
        config_revision: openlogi_core::config::ConfigRevision::default(),
        device_selection: None,
    }
}

fn canonical_profile_state(
    commands: tokio::sync::mpsc::UnboundedSender<crate::services::ipc::Command>,
) -> AppState {
    let resolver = AssetResolver::new();
    AppState::new(Sources::in_memory(Config::ephemeral(), &resolver, commands))
}

fn profile_device(state: &AppState, unit_id: [u8; 4]) -> &DeviceRecord {
    state
        .devices()
        .iter()
        .find(|record| record.unit_id == unit_id)
        .expect("canonical profile device is projected")
}

#[test]
fn canonical_profile_projects_identity_routes_capabilities_and_battery() {
    let profile = canonical_device_profile();
    let snapshot = snapshot_candidate(&profile);
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = canonical_profile_state(commands);

    let changes = state.apply_agent_snapshot(&snapshot, &resolver, &[]);

    assert!(changes.inventory_ready);
    assert_eq!(
        changes.events,
        [
            super::StateEvent::InventoryChanged,
            super::StateEvent::AgentChanged,
            super::StateEvent::CameraChanged,
            super::StateEvent::ForegroundChanged,
        ]
    );
    assert_eq!(state.last_inventory(), snapshot.inventory);
    assert_eq!(state.agent_status(), Some(&snapshot.status));
    assert_eq!(state.devices().len(), 5);

    let receiver_mouse = profile_device(&state, [79, 76, 68, 1]);
    assert_eq!(receiver_mouse.config_key, "unit:4f4c4401");
    assert_eq!(
        receiver_mouse.route,
        Some(DeviceRoute::Bolt {
            receiver_uid: "OL-BOLT-UID-0001".to_string(),
            slot: 1,
        })
    );
    assert_eq!(
        receiver_mouse.capabilities,
        profile.inventories[0].paired[0].capabilities
    );
    assert_eq!(percentage_of(receiver_mouse.battery.as_ref()), Some(80));

    let offline_mouse = state
        .devices()
        .iter()
        .find(|record| record.slot == 2)
        .expect("offline receiver slot is projected");
    assert!(!offline_mouse.is_online());
    assert_eq!(
        offline_mouse.route,
        Some(DeviceRoute::Bolt {
            receiver_uid: "OL-BOLT-UID-0001".to_string(),
            slot: 2,
        })
    );
    assert_eq!(offline_mouse.capabilities, None);
    assert_eq!(offline_mouse.battery, None);

    let keyboard = profile_device(&state, [79, 76, 68, 2]);
    assert_eq!(keyboard.config_key, "unit:4f4c4402");
    assert_eq!(
        keyboard.capabilities,
        profile.inventories[0].paired[2].capabilities
    );
    assert_eq!(percentage_of(keyboard.battery.as_ref()), Some(100));

    let direct = profile_device(&state, [79, 76, 68, 3]);
    assert_eq!(direct.config_key, "unit:4f4c4403");
    assert_eq!(
        direct.route,
        Some(DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb020,
        })
    );
    assert_eq!(
        direct.capabilities,
        profile.inventories[1].paired[0].capabilities
    );
    assert_eq!(percentage_of(direct.battery.as_ref()), Some(55));

    let light = profile_device(&state, [79, 76, 68, 4]);
    assert_eq!(light.config_key, "unit:4f4c4404");
    assert_eq!(
        light.route,
        Some(DeviceRoute::RawHid {
            vendor_id: 0x046d,
            product_id: 0xc900,
            usage_page: 0xff43,
            usage_id: 0x0202,
            identity: "OPENLOGI-FIXTURE-RAWHID-001".to_string(),
        })
    );
    assert_eq!(
        light.light_capabilities,
        profile.standalone[0].light_capabilities
    );
}

#[test]
fn canonical_profile_snapshots_replace_online_state_and_remove_absent_receivers() {
    let profile = canonical_device_profile();
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = canonical_profile_state(commands);
    state.apply_agent_snapshot(&snapshot_candidate(&profile), &resolver, &[]);
    assert!(
        state
            .devices()
            .iter()
            .any(|record| record.slot == 2 && !record.is_online())
    );

    let mut replaced = snapshot_candidate(&profile);
    replaced.inventory[0].paired[0].online = false;
    replaced.inventory[0].paired[0].battery = None;
    replaced.inventory[0].paired[0].capabilities = None;
    replaced.inventory[1].paired[0].online = false;
    replaced.inventory[1].paired[0].battery = None;
    replaced.inventory[1].paired[0].capabilities = None;
    state.apply_agent_snapshot(&replaced, &resolver, &[]);
    let receiver_mouse = profile_device(&state, [79, 76, 68, 1]);
    assert!(!receiver_mouse.is_online());
    assert_eq!(receiver_mouse.battery, None);
    assert_eq!(receiver_mouse.capabilities, None);
    let direct_mouse = profile_device(&state, [79, 76, 68, 3]);
    assert!(!direct_mouse.is_online());
    assert_eq!(direct_mouse.battery, None);
    assert_eq!(direct_mouse.capabilities, None);

    let mut without_receiver = replaced;
    without_receiver.inventory.remove(0);
    for _ in 0..=INVENTORY_MISS_GRACE {
        state.apply_agent_snapshot(&without_receiver, &resolver, &[]);
    }

    assert!(
        state
            .devices()
            .iter()
            .all(|record| !matches!(record.route, Some(DeviceRoute::Bolt { .. }))),
        "all absent receiver records are removed after the probe-miss grace"
    );
    assert!(state.devices().iter().any(|record| {
        matches!(record.route, Some(DeviceRoute::Direct { .. })) && !record.is_online()
    }));
    assert!(state.devices().iter().any(|record| {
        matches!(record.route, Some(DeviceRoute::RawHid { .. })) && record.is_online()
    }));
}

/// A device whose receiver drops out of the snapshot keeps its card as the
/// last listing showed it — online, writable on its route — through the miss
/// grace, and goes on the next miss. The card itself does not report a
/// change until then. The receiver leaving or returning does: the Receivers
/// page lists it. A listing in between starts the grace over.
#[test]
fn a_card_missing_from_snapshots_stays_as_last_listed_through_the_grace() {
    let resolver = AssetResolver::new();
    let (mut state, _commands) = state_with(&[receiver_inventory()]);
    let [listed] = state.devices().to_vec().try_into().expect("one card");
    let route = DeviceRoute::Bolt {
        receiver_uid: "82839805".to_string(),
        slot: 1,
    };
    assert_eq!(listed.addressable_route(), Some(&route));

    assert_eq!(
        state.refresh_inventories(&[], &[], &resolver, &[]),
        [StateEvent::InventoryChanged],
        "the receiver left the Receivers page"
    );
    let relisted = state.refresh_inventories(&[receiver_inventory()], &[], &resolver, &[]);
    assert_eq!(
        relisted,
        [StateEvent::InventoryChanged],
        "the receiver came back"
    );
    assert_eq!(
        state.devices(),
        std::slice::from_ref(&listed),
        "listed again"
    );

    for misses in 1..=INVENTORY_MISS_GRACE {
        let events = state.refresh_inventories(&[], &[], &resolver, &[]);
        if misses == 1 {
            assert_eq!(
                events,
                [StateEvent::InventoryChanged],
                "the receiver left again"
            );
        } else {
            assert!(events.is_empty(), "after {misses} misses: {events:?}");
        }
        let [kept] = state.devices() else {
            panic!("the card went after {misses} misses");
        };
        assert!(kept.is_online(), "after {misses} misses");
        assert_eq!(
            kept.addressable_route(),
            Some(&route),
            "after {misses} misses"
        );
        assert!(kept.shows_as(&listed), "after {misses} misses");
    }
    let events = state.refresh_inventories(&[], &[], &resolver, &[]);
    assert_eq!(events, [StateEvent::InventoryChanged]);
    assert!(state.devices().is_empty(), "the grace ran out");
}

#[test]
fn canonical_profile_light_setting_errors_reach_desktop_state() {
    let profile = canonical_device_profile();
    let raw_settings = profile
        .settings
        .iter()
        .find(|settings| matches!(settings.route, DeviceRoute::RawHid { .. }))
        .expect("canonical raw-HID settings");
    assert_eq!(raw_settings.light, ProfileSupport::Supported);

    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = canonical_profile_state(commands);
    state.apply_agent_snapshot(&snapshot_candidate(&profile), &resolver, &[]);
    let light_index = state
        .devices()
        .iter()
        .position(|record| record.unit_id == [79, 76, 68, 4])
        .expect("canonical light is projected");
    let _ = state.select_device(light_index);
    let mut reloads = 0;
    loop {
        match receiver.try_recv() {
            Ok(crate::services::ipc::Command::ReloadConfig(_)) => reloads += 1,
            Ok(_) => panic!("unexpected command before the light write"),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                panic!("light command channel disconnected")
            }
        }
    }
    assert!(reloads > 0);
    let light = state.current_record().expect("canonical light is selected");
    assert!(light.is_online());
    assert_eq!(light.route.as_ref(), Some(&raw_settings.route));
    assert_eq!(
        openlogi_core::hid::commands_for_light_settings(
            LightSettings::new(false, 50, Some(3000)),
            light
                .light_capabilities
                .expect("canonical light capabilities are projected"),
        )
        .len(),
        3
    );
    let key = light.device_key();

    let _ = state.commit_light(LightSettings::new(false, 50, Some(3000)));
    let mut pending = Vec::new();
    loop {
        match receiver.try_recv() {
            Ok(crate::services::ipc::Command::SetLight(SetLight {
                route,
                command,
                key: command_key,
                request_id,
            })) => {
                assert_eq!(&route, &raw_settings.route);
                assert_eq!(command_key, key);
                pending.push((command, request_id));
            }
            Ok(_) => panic!("unexpected command while collecting light writes"),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                panic!("light command channel disconnected")
            }
        }
    }
    assert_eq!(pending.len(), 3);
    assert!(pending.windows(2).all(|pair| pair[0].1 == pair[1].1));

    let setting_error = WriteError::DeviceUnreachable {
        index: openlogi_core::hid::DIRECT_DEVICE_INDEX,
    };
    let expected_error = setting_error.to_string();
    for (command, request_id) in pending {
        let result = if matches!(
            command,
            openlogi_core::hid::LightCommand::TemperatureKelvin(_)
        ) {
            Err(setting_error.clone())
        } else {
            Ok(())
        };
        assert_eq!(
            state.apply_light_command_result(key.clone(), request_id, command, result),
            [lighting_changed(&key)]
        );
    }
    assert!(matches!(
        state.light_command_status(),
        Some(LightCommandStatus::Failed(error)) if error == expected_error
    ));
}

#[test]
fn failed_fold_persist_does_not_orphan_the_device_list() {
    // Reproduces the bug traced in the pre-PR review: `refresh_inventories`
    // folds a legacy route-keyed config entry into the device's canonical
    // identity key, then tries to persist. When the write fails (here,
    // `ConfigPersistence::ReadOnly`), `persist_config` rolls `self.config`
    // back to its pre-fold, legacy-keyed state — but without the fix,
    // `refresh_inventories` still assigned `self.device_list` from the
    // now-stale, folded `merged_list`. From then on `device_list` names a
    // `config_key` that does not exist in `config`, so every
    // `config.devices.get(record.config_key)` lookup silently misses.
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut config = Config::ephemeral();
    config.set_dpi("receiver:82839805:slot:1", Dpi::new(3200));
    let mut state = AppState::new(Sources {
        persistence: ConfigPersistence::ReadOnly("simulated unwritable config.toml".to_string()),
        ..Sources::in_memory(config, &resolver, commands)
    });
    assert!(state.devices().is_empty(), "no inventory seen yet");

    let changed = state.refresh_inventories(&[receiver_inventory()], &[], &resolver, &[]);

    assert!(
        changed.is_empty(),
        "a failed fold-persist must not report a change — a caller \
         acting on it would treat the now-discarded `merged_list` as live"
    );
    assert!(
        state.devices().is_empty(),
        "device_list must stay at its pre-refresh value — built from the \
         folded config that failed to persist and was rolled back, the new \
         list would no longer agree with `state.config`"
    );
    assert!(
        state
            .config
            .devices
            .contains_key("receiver:82839805:slot:1"),
        "the rollback must restore the legacy entry still holding the \
         user's settings"
    );
    assert!(
        !state.config.devices.contains_key("unit:6be9d300"),
        "the folded canonical entry must not survive a rolled-back persist"
    );
    for record in state.devices() {
        let Some(config_key) = record.persistent_config_key() else {
            continue;
        };
        assert!(
            state.config.devices.contains_key(config_key),
            "device_list record names {config_key}, which must exist in \
             `config` — device_list and config must never disagree"
        );
    }
}

/// A card kept through the miss grace is not a sighting, even while it shows
/// online. A probe that half-read a receiver mouse (no unit id) lists it under
/// the legacy key its settings still live under; once the full read folds
/// that key into the mouse's identity, the half-read card is grace-kept
/// under the retired key and must not write an entry back under it.
#[test]
fn a_grace_kept_card_does_not_bring_back_the_key_adoption_retired() {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut config = Config::ephemeral();
    config.set_dpi("receiver:82839805:slot:1", Dpi::new(3200));
    let mut state = AppState::new(Sources::in_memory(config, &resolver, commands));
    let mut half_read = receiver_inventory();
    half_read.paired[0]
        .model_info
        .as_mut()
        .expect("the fixture carries model info")
        .unit_id = [0; 4];
    let _ = state.refresh_inventories(&[half_read], &[], &resolver, &[]);
    assert_eq!(state.devices()[0].config_key, "receiver:82839805:slot:1");

    for snapshot in 1..=INVENTORY_MISS_GRACE + 1 {
        let _ = state.refresh_inventories(&[receiver_inventory()], &[], &resolver, &[]);
        assert_eq!(
            state.config.devices.keys().collect::<Vec<_>>(),
            ["unit:6be9d300"],
            "after {snapshot} full reads"
        );
    }
}

/// A battery reading that changed on an otherwise identical device must reach
/// the device list. The old guard compared nine hand-picked fields and
/// `battery` was not among them, so the rebuilt list — carrying the fresh
/// percentage — was discarded and every battery readout in the UI (gallery
/// card, detail page, native Device menu) stayed frozen until some *other*
/// compared field happened to move.
#[test]
fn a_battery_only_change_reaches_the_device_list() {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let unit_id = [1, 2, 3, 4];
    let mut state = AppState::new(Sources {
        inventories: &[inventory_with_battery(unit_id, 50)],
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });
    assert_eq!(percentage_of(state.devices()[0].battery.as_ref()), Some(50));

    let changed =
        state.refresh_inventories(&[inventory_with_battery(unit_id, 40)], &[], &resolver, &[]);

    assert_eq!(
        changed,
        [StateEvent::InventoryChanged],
        "a battery change is a change"
    );
    assert_eq!(
        percentage_of(state.devices()[0].battery.as_ref()),
        Some(40),
        "the fresh reading must replace the stale one"
    );
}

/// The guard still exists: an identical snapshot is a no-op, so quiet cycles
/// cost no window refresh. Without this the previous test could be satisfied
/// by simply always returning `true`.
#[test]
fn an_identical_snapshot_is_still_a_no_op() {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let unit_id = [1, 2, 3, 4];
    let mut state = AppState::new(Sources {
        inventories: &[inventory_with_battery(unit_id, 50)],
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });

    assert!(
        state
            .refresh_inventories(&[inventory_with_battery(unit_id, 50)], &[], &resolver, &[])
            .is_empty()
    );
}

/// The percentage of an optional battery reading, if it has one.
fn percentage_of(battery: Option<&BatteryInfo>) -> Option<u8> {
    battery.and_then(|battery| battery.percentage)
}

fn inventory_with_battery(unit_id: [u8; 4], percentage: u8) -> DeviceInventory {
    let mut inventory = direct_inventory(unit_id);
    inventory.paired[0].battery = Some(BatteryInfo {
        freshness: openlogi_core::device::BatteryFreshness::Current,
        percentage: Some(percentage),
        level: BatteryLevel::Good,
        status: BatteryStatus::Discharging,
    });
    inventory
}

/// One offline placeholder seeded from a persisted identity — the shape a
/// sleeping Bluetooth mouse leaves behind after a restart.
fn state_with_an_offline_identity(persistence: ConfigPersistence) -> AppState {
    let mut config = Config::ephemeral();
    config.set_device_identity(
        "2b034",
        DeviceIdentity {
            display_name: "MX Anywhere 3S".to_string(),
            kind: DeviceKind::Mouse,
            capabilities: Capabilities::presumed_from_kind(DeviceKind::Mouse),
            light_capabilities: None,
            model_info: Some(DeviceModelInfo {
                entity_count: 0,
                serial_number: None,
                unit_id: [0; 4],
                transports: DeviceTransports::default(),
                model_ids: [0xb034, 0, 0],
                extended_model_id: 2,
            }),
            codename: Some("MX Anywhere 3S".to_string()),
            driver_id: None,
            registry_model_id: None,
        },
    );
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    AppState::new(Sources {
        persistence,
        ..Sources::in_memory(config, &AssetResolver::new(), commands)
    })
}

/// Forgetting an offline device removes both its placeholder card and its
/// persisted entry, so no later inventory refresh can reseed it.
#[test]
fn forgetting_an_offline_device_drops_its_card_and_config_entry() {
    let mut state = state_with_an_offline_identity(ConfigPersistence::MemoryOnly);
    assert_eq!(state.devices().len(), 1);
    assert!(!state.devices()[0].is_online());
    assert!(
        state.devices()[0].route.is_none(),
        "the fixture has no USB or receiver route"
    );
    let record_key = state.devices()[0].record_key();

    assert_eq!(
        state.forget_device(&record_key),
        [StateEvent::InventoryChanged]
    );

    assert!(state.devices().is_empty());
    assert!(
        state
            .config
            .edit(|config| !config.devices.contains_key("2b034")),
        "the full persisted entry must go with the card"
    );
}

/// A live device refuses deletion — the next snapshot would simply
/// re-register it.
#[test]
fn a_live_device_refuses_to_be_forgotten() {
    let mut state = state_with_a_known_mouse();
    let record_key = state.devices()[0].record_key();

    assert!(state.forget_device(&record_key).is_empty());
    assert_eq!(state.devices().len(), 1);
}

/// A save that cannot land keeps the card: the config store restores the
/// persisted revision and `forget_device` reports the failure, instead of the
/// card vanishing until the next refresh resurrects it.
#[test]
fn a_failed_save_keeps_the_forgotten_device() {
    let mut state = state_with_an_offline_identity(ConfigPersistence::ReadOnly("read-only".into()));
    let record_key = state.devices()[0].record_key();

    assert!(state.forget_device(&record_key).is_empty());

    assert_eq!(state.devices().len(), 1, "the card must stay");
    assert!(
        state
            .config
            .edit(|config| config.device_identity("2b034").is_some()),
        "the persisted entry must survive the failed save"
    );
}

/// The Bolt mouse from [`receiver_inventory`], asleep, plus the commands the
/// state sends the agent.
fn state_with_an_offline_receiver_mouse() -> (
    AppState,
    tokio::sync::mpsc::UnboundedReceiver<crate::services::ipc::Command>,
) {
    let mut inventory = receiver_inventory();
    inventory.paired[0].online = false;
    let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[inventory],
        ..Sources::in_memory(Config::ephemeral(), &AssetResolver::new(), commands)
    });
    (state, receiver)
}

/// The record to forget, and the settings entry it owns — given a DPI, so
/// there is an entry to lose.
fn forget_target(state: &mut AppState) -> (String, String) {
    let record = &state.devices()[0];
    let record_key = record.record_key();
    let config_key = record
        .persistent_config_key()
        .expect("a unit id makes the mouse persistent")
        .to_string();
    state
        .config
        .edit(|config| config.set_dpi(&config_key, Dpi::new(1600)));
    assert!(state.config.devices.contains_key(&config_key));
    (record_key, config_key)
}

/// The receiver keeps a pairing until it is told to drop it, so a device on
/// one is unpaired first and its card goes only once the receiver agrees.
#[test]
fn forgetting_a_receiver_device_unpairs_it_before_dropping_the_card() {
    use crate::services::ipc::{Command, UnpairDevice, UnpairIntent};

    let (mut state, mut commands) = state_with_an_offline_receiver_mouse();
    let (record_key, config_key) = forget_target(&mut state);
    let route = state.devices()[0].route.clone();
    while commands.try_recv().is_ok() {}

    assert!(state.forget_device(&record_key).is_empty());

    assert_eq!(state.devices().len(), 1, "the card waits for the receiver");
    let Ok(Command::UnpairDevice(UnpairDevice {
        route: sent_route,
        intent:
            UnpairIntent::Forget {
                record_key: sent_key,
                config_key: sent_config,
                pending,
            },
    })) = commands.try_recv()
    else {
        panic!("forgetting a receiver device must ask the agent to unpair it");
    };
    assert_eq!(Some(&sent_route), route.as_ref());
    assert_eq!(sent_key, record_key);
    assert_eq!(sent_config.as_deref(), Some(config_key.as_str()));
    assert!(pending.is_empty());

    assert_eq!(
        state.apply_device_unpaired(&record_key, &sent_route, Some(&config_key), Ok(())),
        [StateEvent::InventoryChanged]
    );
    assert!(state.devices().is_empty());
    assert!(!state.config.devices.contains_key(&config_key));
}

/// A receiver that refuses keeps the device, and the user hears why instead
/// of the delete silently doing nothing.
#[test]
fn a_refused_unpair_keeps_the_device_and_says_why() {
    use crate::services::ipc::UnpairFailure;
    use openlogi_ipc::PairingFailure;

    let (mut state, _commands) = state_with_an_offline_receiver_mouse();
    let (record_key, config_key) = forget_target(&mut state);
    let name = state.devices()[0].display_name.clone();
    let failure = UnpairFailure::Refused(PairingFailure::ReceiverBusy);
    let route = state.devices()[0].route.clone().expect("a Bolt route");

    assert_eq!(
        state.apply_device_unpaired(&record_key, &route, Some(&config_key), Err(failure.clone())),
        [StateEvent::DeviceRemovalFailed { name, failure }]
    );
    assert_eq!(state.devices().len(), 1);
    assert!(state.config.devices.contains_key(&config_key));
}

/// The rescan an unpair triggers can drop the card before the agent's answer
/// arrives; the settings still go, or they would reseed a placeholder.
#[test]
fn an_unpaired_device_loses_its_settings_even_after_its_card_is_gone() {
    let (mut state, _commands) = state_with_an_offline_receiver_mouse();
    let (_, config_key) = forget_target(&mut state);
    let route = state.devices()[0].route.clone().expect("a Bolt route");

    let _ = state.apply_device_unpaired("already-gone", &route, Some(&config_key), Ok(()));

    assert!(!state.config.devices.contains_key(&config_key));
}

/// A mouse seen online on slot 1, then asleep, forgotten from `route`, and
/// seen again as `after` before the unpair answer arrives.
fn forget_then_see(after: DeviceInventory) -> (AppState, String, DeviceRoute, String) {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        inventories: &[receiver_inventory()],
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });
    let mut asleep = receiver_inventory();
    asleep.paired[0].online = false;
    let _ = state.refresh_inventories(&[asleep], &[], &resolver, &[]);
    let (record_key, config_key) = forget_target(&mut state);
    let route = state.devices()[0].route.clone().expect("a Bolt route");
    let _ = state.refresh_inventories(&[after], &[], &resolver, &[]);
    assert!(state.devices()[0].is_online());
    (state, record_key, route, config_key)
}

/// An unpair answer that arrives after the device came back through another
/// route must not delete the device it now is: its card and settings stay.
#[test]
fn an_unpair_answer_leaves_a_device_back_through_another_route() {
    let mut repaired = receiver_inventory();
    repaired.paired[0].slot = 2;
    let (mut state, record_key, route, config_key) = forget_then_see(repaired);

    assert!(
        state
            .apply_device_unpaired(&record_key, &route, Some(&config_key), Ok(()))
            .is_empty()
    );
    assert!(state.devices()[0].is_online());
    assert!(state.config.devices.contains_key(&config_key));
}

/// Online on the slot just unpaired can only be a sighting from before the
/// unpair: the device still goes.
#[test]
fn a_device_seen_on_the_unpaired_slot_still_goes() {
    let (mut state, record_key, route, config_key) = forget_then_see(receiver_inventory());

    assert_eq!(
        state.apply_device_unpaired(&record_key, &route, Some(&config_key), Ok(())),
        [StateEvent::InventoryChanged]
    );
    assert!(state.devices().is_empty());
    assert!(!state.config.devices.contains_key(&config_key));
}

/// The MX Mechanical a Bolt receiver paired three times, shaped like a real
/// receiver's report with synthetic identities: one unit id and serial in
/// every listed slot, online only in the slot given.
fn keyboard_pairings(slots: &[u8], online_slot: Option<u8>) -> DeviceInventory {
    DeviceInventory {
        receiver: ReceiverInfo {
            name: "Bolt Receiver".to_string(),
            vendor_id: 0x046d,
            product_id: 0xc548,
            unique_id: Some("OL-BOLT-UID-0002".to_string()),
        },
        paired: slots
            .iter()
            .map(|&slot| PairedDevice {
                slot,
                codename: Some("MX MCHNCL".to_string()),
                wpid: Some(0xb366),
                kind: DeviceKind::Keyboard,
                online: online_slot == Some(slot),
                battery: None,
                model_info: Some(DeviceModelInfo {
                    entity_count: 1,
                    serial_number: Some("OLKB00000001".to_string()),
                    unit_id: [0x4f, 0x4c, 0x4b, 0x01],
                    transports: DeviceTransports::default(),
                    model_ids: [0xb366, 0, 0],
                    extended_model_id: 0,
                }),
                capabilities: Some(Capabilities::presumed_from_kind(DeviceKind::Keyboard)),
                settings_revision: 0,
                hidpp10: false,
            })
            .collect(),
    }
}

fn bolt_slot(slot: u8) -> DeviceRoute {
    DeviceRoute::Bolt {
        receiver_uid: "OL-BOLT-UID-0002".to_string(),
        slot,
    }
}

fn state_with(
    inventories: &[DeviceInventory],
) -> (
    AppState,
    tokio::sync::mpsc::UnboundedReceiver<crate::services::ipc::Command>,
) {
    let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories,
        ..Sources::in_memory(Config::ephemeral(), &AssetResolver::new(), commands)
    });
    (state, receiver)
}

/// One keyboard in three slots of one receiver is one card, on the live slot,
/// carrying the two leftover slots for cleanup.
#[test]
fn leftover_pairings_of_one_device_fold_into_its_live_card() {
    let (state, _commands) = state_with(&[keyboard_pairings(&[2, 3, 4], Some(4))]);

    let [card] = state.devices() else {
        panic!("one keyboard must be one card: {:?}", state.devices());
    };
    assert!(card.is_online());
    assert_eq!(card.route, Some(bolt_slot(4)));
    assert_eq!(card.stale_pairings, [bolt_slot(2), bolt_slot(3)]);
}

/// Asleep, the keyboard is still one card — on the slot that owns its
/// settings, so its panels keep reading the same entry.
#[test]
fn an_asleep_device_stays_one_card_on_the_slot_owning_its_settings() {
    let resolver = AssetResolver::new();
    let (mut state, _commands) = state_with(&[keyboard_pairings(&[2, 3, 4], Some(4))]);
    let config_key = state.devices()[0].config_key.clone();

    let _ = state.refresh_inventories(&[keyboard_pairings(&[2, 3, 4], None)], &[], &resolver, &[]);

    let [card] = state.devices() else {
        panic!(
            "an asleep keyboard must stay one card: {:?}",
            state.devices()
        );
    };
    assert!(!card.is_online());
    assert_eq!(card.route, Some(bolt_slot(4)));
    assert_eq!(card.config_key, config_key);
    assert_eq!(card.stale_pairings, [bolt_slot(2), bolt_slot(3)]);
}

/// A card shown for a slot that the next snapshot folds as a leftover is not
/// a missing device, so the miss grace must not keep it beside the live card.
#[test]
fn a_slot_folded_as_a_leftover_is_not_grace_kept() {
    let resolver = AssetResolver::new();
    let (mut state, _commands) = state_with(&[keyboard_pairings(&[2], Some(2))]);

    let _ = state.refresh_inventories(&[keyboard_pairings(&[2, 4], Some(4))], &[], &resolver, &[]);

    let [card] = state.devices() else {
        panic!(
            "the old slot must not linger as a card: {:?}",
            state.devices()
        );
    };
    assert_eq!(card.route, Some(bolt_slot(4)));
    assert_eq!(card.stale_pairings, [bolt_slot(2)]);
}

/// The same device on two receivers may be two Easy-Switch hosts on purpose:
/// neither is a leftover of the other.
#[test]
fn pairings_on_different_receivers_are_not_leftovers() {
    let mut other = keyboard_pairings(&[1], None);
    other.receiver.unique_id = Some("0000000000000001".to_string());
    let (state, _commands) = state_with(&[keyboard_pairings(&[4], Some(4)), other]);

    assert_eq!(state.devices().len(), 2);
    assert!(
        state
            .devices()
            .iter()
            .all(|card| card.stale_pairings.is_empty())
    );
}

/// Removing the leftovers unpairs exactly those slots and nothing else: the
/// device, its card, and its settings stay.
#[test]
fn removing_leftover_pairings_unpairs_only_the_leftover_slots() {
    use crate::services::ipc::{Command, UnpairDevice, UnpairIntent};

    let (mut state, mut commands) = state_with(&[keyboard_pairings(&[2, 3, 4], Some(4))]);
    let record_key = state.devices()[0].record_key();
    let name = state.devices()[0].display_name.clone();
    while commands.try_recv().is_ok() {}

    assert!(state.remove_stale_pairings(&record_key).is_empty());

    let mut sent = Vec::new();
    while let Ok(command) = commands.try_recv() {
        let Command::UnpairDevice(UnpairDevice { route, intent }) = command else {
            continue;
        };
        assert_eq!(
            intent,
            UnpairIntent::StalePairing {
                name: name.clone(),
                origin: RemovalOrigin::MainWindow
            }
        );
        sent.push(route);
    }
    assert_eq!(sent, [bolt_slot(2), bolt_slot(3)]);

    let config_key = state.devices()[0].config_key.clone();
    assert!(
        state
            .apply_unpaired(
                &bolt_slot(2),
                UnpairIntent::StalePairing {
                    name: name.clone(),
                    origin: RemovalOrigin::MainWindow
                },
                Ok(())
            )
            .is_empty()
    );
    assert_eq!(state.devices().len(), 1);
    assert!(state.config.devices.contains_key(&config_key));
}

/// A receiver that keeps a leftover slot says why, and the device stays.
#[test]
fn a_refused_leftover_removal_says_why() {
    use crate::services::ipc::{UnpairFailure, UnpairIntent};
    use openlogi_ipc::PairingFailure;

    let (mut state, _commands) = state_with(&[keyboard_pairings(&[2, 4], Some(4))]);
    let name = state.devices()[0].display_name.clone();
    let failure = UnpairFailure::Refused(PairingFailure::ReceiverBusy);

    assert_eq!(
        state.apply_unpaired(
            &bolt_slot(2),
            UnpairIntent::StalePairing {
                name: name.clone(),
                origin: RemovalOrigin::MainWindow
            },
            Err(failure.clone())
        ),
        [StateEvent::StalePairingRemovalFailed {
            name,
            failure,
            origin: RemovalOrigin::MainWindow
        }]
    );
    assert_eq!(state.devices().len(), 1);
}

/// Forgetting a folded card unpairs its leftover slots too, one at a time,
/// and the settings go only once the last slot is gone — otherwise the next
/// inventory would bring a leftover back as a card without them.
#[test]
fn forgetting_a_folded_card_unpairs_every_slot_before_dropping_settings() {
    use crate::services::ipc::{Command, UnpairDevice, UnpairIntent};

    let (mut state, mut commands) = state_with(&[keyboard_pairings(&[2, 3, 4], None)]);
    let record_key = state.devices()[0].record_key();
    let config_key = state.devices()[0].config_key.clone();
    let own_route = state.devices()[0].route.clone().expect("a Bolt route");
    let mut expected = state.devices()[0].stale_pairings.clone();
    assert_eq!(expected.len(), 2, "two leftover slots fold into the card");
    expected.push(own_route.clone());
    state
        .config
        .edit(|config| config.set_dpi(&config_key, Dpi::new(1600)));
    while commands.try_recv().is_ok() {}

    assert!(state.forget_device(&record_key).is_empty());

    for step in 0..expected.len() - 1 {
        let Ok(Command::UnpairDevice(UnpairDevice { route, intent })) = commands.try_recv() else {
            panic!("leftover {step} must be unpaired next");
        };
        assert_eq!(route, expected[step]);
        let UnpairIntent::Forget { pending, .. } = &intent else {
            panic!("a forget carries its intent: {intent:?}");
        };
        assert_eq!(*pending, expected[step + 1..]);
        assert!(state.apply_unpaired(&route, intent, Ok(())).is_empty());
        assert!(state.config.devices.contains_key(&config_key));
        assert_eq!(state.devices().len(), 1);
    }

    let Ok(Command::UnpairDevice(UnpairDevice { route, intent })) = commands.try_recv() else {
        panic!("the card's own slot is unpaired last");
    };
    assert_eq!(route, own_route);
    assert_eq!(
        state.apply_unpaired(&route, intent, Ok(())),
        [StateEvent::InventoryChanged]
    );
    assert!(state.devices().is_empty());
    assert!(!state.config.devices.contains_key(&config_key));
}

/// A leftover slot that fails to unpair stops the forget: the device and its
/// settings stay, and the user hears why.
#[test]
fn a_refused_leftover_unpair_keeps_the_forgotten_device() {
    use crate::services::ipc::{Command, UnpairDevice, UnpairFailure};
    use openlogi_ipc::PairingFailure;

    let (mut state, mut commands) = state_with(&[keyboard_pairings(&[2, 4], None)]);
    let record_key = state.devices()[0].record_key();
    let name = state.devices()[0].display_name.clone();
    while commands.try_recv().is_ok() {}
    assert!(state.forget_device(&record_key).is_empty());
    let Ok(Command::UnpairDevice(UnpairDevice { route, intent })) = commands.try_recv() else {
        panic!("the leftover slot is unpaired first");
    };
    let failure = UnpairFailure::Refused(PairingFailure::ReceiverBusy);

    assert_eq!(
        state.apply_unpaired(&route, intent, Err(failure.clone())),
        [StateEvent::DeviceRemovalFailed { name, failure }]
    );
    assert!(commands.try_recv().is_err());
    assert_eq!(state.devices().len(), 1);
}

/// An asleep keyboard's card keeps rendering its last Disable Keys snapshot;
/// forgetting the keyboard takes that snapshot with the card. Nothing else
/// would: the catalog-wide cleanup runs only on a rescan that changes the
/// list, and the list did not change since the drop.
#[test]
fn a_forgotten_keyboard_takes_its_disable_keys_snapshot_with_it() {
    use crate::services::ipc::{Command, UnpairDevice};
    use openlogi_core::hid::{DisableKeysMask, DisableKeysState};

    let resolver = AssetResolver::new();
    let (mut state, mut commands) = state_with(&[keyboard_pairings(&[4], Some(4))]);
    let record_key = state.devices()[0].record_key();
    let device_key = state.devices()[0].device_key();
    state.disable_keys_reads.set_confirmed(
        &device_key,
        DisableKeysState {
            supported: DisableKeysMask::CAPS_LOCK,
            disabled: DisableKeysMask::CAPS_LOCK,
        },
    );
    let _ = state.refresh_inventories(&[keyboard_pairings(&[4], None)], &[], &resolver, &[]);
    assert!(
        matches!(state.disable_keys_reads.load(&device_key), Load::Ready(_)),
        "the asleep card still shows its last snapshot"
    );
    while commands.try_recv().is_ok() {}

    assert!(state.forget_device(&record_key).is_empty());
    let Ok(Command::UnpairDevice(UnpairDevice { route, intent })) = commands.try_recv() else {
        panic!("forgetting a receiver keyboard unpairs it first");
    };
    assert_eq!(
        state.apply_unpaired(&route, intent, Ok(())),
        [StateEvent::InventoryChanged]
    );

    assert!(state.devices().is_empty());
    assert!(state.disable_keys_reads.confirmed(&device_key).is_none());
    assert_eq!(state.disable_keys_reads.load(&device_key), Load::Unknown);
}

/// With every slot asleep and the settings saved under a legacy slot key, the
/// card stays on that slot, so its panels read the saved settings rather than
/// defaults.
#[test]
fn an_asleep_device_stays_on_the_slot_holding_legacy_settings() {
    let slot_key = "receiver:ol-bolt-uid-0002:slot:4";
    let mut config = Config::ephemeral();
    config.set_dpi(slot_key, Dpi::new(1600));
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[keyboard_pairings(&[2, 3, 4], None)],
        ..Sources::in_memory(config, &AssetResolver::new(), commands)
    });

    let [card] = state.devices() else {
        panic!("one keyboard must be one card: {:?}", state.devices());
    };
    assert_eq!(card.route, Some(bolt_slot(4)));
    assert_eq!(card.config_key, slot_key);
    assert_eq!(card.stale_pairings, [bolt_slot(2), bolt_slot(3)]);
}

/// A leftover slot whose identity was saved under its own slot key is still
/// folded: the saved entry does not come back as a separate offline card.
#[test]
fn a_saved_leftover_slot_does_not_return_as_a_placeholder() {
    let identity = DeviceIdentity {
        display_name: "MX Mechanical".to_string(),
        kind: DeviceKind::Keyboard,
        capabilities: Capabilities::presumed_from_kind(DeviceKind::Keyboard),
        light_capabilities: None,
        model_info: keyboard_pairings(&[2], None).paired[0].model_info.clone(),
        codename: Some("MX MCHNCL".to_string()),
        driver_id: None,
        registry_model_id: None,
    };
    let mut config = Config::ephemeral();
    config.set_device_identity("receiver:ol-bolt-uid-0002:slot:2", identity);
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[keyboard_pairings(&[2, 4], Some(4))],
        ..Sources::in_memory(config, &AssetResolver::new(), commands)
    });

    let [card] = state.devices() else {
        panic!(
            "a saved leftover slot must not add a card: {:?}",
            state.devices()
        );
    };
    assert_eq!(card.route, Some(bolt_slot(4)));
    assert_eq!(card.stale_pairings, [bolt_slot(2)]);
}

/// The Bolt probe snapshot may list only occupied slots; after the card fold,
/// Settings → Receivers must still show each leftover with an unpair action.
#[test]
fn bolt_probe_to_receiver_slots_preserves_old_pairings() {
    use crate::state::SlotOccupant;

    let (state, _commands) = state_with(&[keyboard_pairings(&[2, 3], Some(3))]);
    let record_key = state.devices()[0].record_key();

    let [receiver] = state.receivers() else {
        panic!("one receiver: {:?}", state.receivers());
    };
    assert_eq!(receiver.used(), 2);
    assert!(
        receiver.slots.iter().any(|slot| slot.slot == 2
            && slot.occupant
                == SlotOccupant::OldPairing {
                    record_key: record_key.clone(),
                    reported_name: "MX MCHNCL".to_string(),
                    route: bolt_slot(2),
                }),
        "slot 2 must stay visible as a leftover pairing"
    );
}

/// The Receivers page lists all six Bolt slots: the live one as the device,
/// the folded leftovers as old pairings of it, and the rest as empty.
#[test]
fn a_bolt_receiver_lists_every_slot_with_its_leftovers_marked() {
    use crate::state::SlotOccupant;

    let (state, _commands) = state_with(&[keyboard_pairings(&[2, 3, 4], Some(4))]);
    let name = state.devices()[0].display_name.clone();
    let record_key = state.devices()[0].record_key();
    let reported_name = "MX MCHNCL".to_string();

    let [receiver] = state.receivers() else {
        panic!("one receiver: {:?}", state.receivers());
    };
    assert_eq!(receiver.capacity, Some(6));
    assert_eq!(receiver.used(), 3);
    let occupants: Vec<_> = receiver
        .slots
        .iter()
        .map(|slot| (slot.slot, slot.occupant.clone()))
        .collect();
    let old = |slot| SlotOccupant::OldPairing {
        record_key: record_key.clone(),
        reported_name: reported_name.clone(),
        route: bolt_slot(slot),
    };
    assert_eq!(
        occupants,
        [
            (1, SlotOccupant::Empty),
            (2, old(2)),
            (3, old(3)),
            (
                4,
                SlotOccupant::Device {
                    record_key: Some(record_key.clone()),
                    reported_name: reported_name.clone(),
                    online: true
                }
            ),
            (5, SlotOccupant::Empty),
            (6, SlotOccupant::Empty),
        ]
    );
    // Every occupied slot names the device by its card, not by a snapshot
    // taken when the receiver was listed.
    for slot in &receiver.slots[1..4] {
        assert_eq!(slot.occupant.display_name(state.devices()), name);
    }
}

/// A rename changes the name the Receivers page reads, without waiting for
/// another inventory snapshot to rebuild the receiver list.
#[test]
fn renaming_a_device_renames_its_receiver_slots() {
    let (mut state, _commands) = state_with(&[keyboard_pairings(&[2, 3, 4], Some(4))]);
    let record_key = state.devices()[0].record_key();

    let _ = state.commit_device_custom_name(&record_key, "Desk keyboard");

    let [receiver] = state.receivers() else {
        panic!("one receiver: {:?}", state.receivers());
    };
    let names: Vec<_> = receiver.slots[1..4]
        .iter()
        .map(|slot| slot.occupant.display_name(state.devices()))
        .collect();
    assert_eq!(names, ["Desk keyboard"; 3]);
}

/// A direct device's inventory has no receiver behind it and no slots.
#[test]
fn a_direct_device_is_not_a_receiver() {
    let mut direct = keyboard_pairings(&[0xff], Some(0xff));
    direct.receiver.unique_id = None;
    direct.receiver.product_id = 0xb366;
    let (state, _commands) = state_with(&[direct]);

    assert_eq!(state.devices().len(), 1);
    assert!(state.receivers().is_empty());
}

/// A receiver whose capacity is not recorded lists only what it reported.
#[test]
fn a_receiver_of_unknown_capacity_lists_only_occupied_slots() {
    let mut lightspeed = keyboard_pairings(&[1], Some(1));
    lightspeed.receiver.product_id = 0xc53a;
    let (state, _commands) = state_with(&[lightspeed]);

    let [receiver] = state.receivers() else {
        panic!("one receiver: {:?}", state.receivers());
    };
    assert_eq!(receiver.capacity, None);
    assert_eq!(
        receiver
            .slots
            .iter()
            .map(|slot| slot.slot)
            .collect::<Vec<_>>(),
        [1]
    );
}

/// A receiver plugged in with nothing paired changes no card, but its slots
/// still have to reach the page.
#[test]
fn an_empty_receiver_appearing_is_an_inventory_change() {
    let resolver = AssetResolver::new();
    let (mut state, _commands) = state_with(&[]);
    let empty = keyboard_pairings(&[], None);

    let events = state.refresh_inventories(&[empty], &[], &resolver, &[]);

    assert_eq!(events, [StateEvent::InventoryChanged]);
    let [receiver] = state.receivers() else {
        panic!("one receiver: {:?}", state.receivers());
    };
    assert_eq!(receiver.used(), 0);
    assert_eq!(receiver.slots.len(), 6);
}

/// One leftover slot removed from the Receivers page unpairs that slot only,
/// as a leftover — the device and its settings stay.
#[test]
fn removing_one_leftover_slot_unpairs_only_that_slot() {
    use crate::services::ipc::{Command, UnpairDevice, UnpairIntent};

    let (mut state, mut commands) = state_with(&[keyboard_pairings(&[2, 3, 4], Some(4))]);
    while commands.try_recv().is_ok() {}

    assert!(
        state
            .remove_stale_pairing(bolt_slot(3), "MX Mechanical", RemovalOrigin::Settings)
            .is_empty()
    );

    let sent: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok())
        .filter_map(|command| match command {
            Command::UnpairDevice(UnpairDevice { route, intent }) => Some((route, intent)),
            _ => None,
        })
        .collect();
    assert_eq!(
        sent,
        [(
            bolt_slot(3),
            UnpairIntent::StalePairing {
                name: "MX Mechanical".to_string(),
                origin: RemovalOrigin::Settings
            }
        )]
    );
    assert_eq!(state.devices().len(), 1);
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[test]
fn battery_preferences_remain_independent_across_snapshot_refreshes() {
    let profile = canonical_device_profile();
    let snapshot = snapshot_candidate(&profile);
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = canonical_profile_state(commands);
    let _ = state.apply_agent_snapshot(&snapshot, &resolver, &[]);
    let key = state.devices()[0].device_key();
    let mut preferences = state.battery_preferences(key.as_str());
    assert!(preferences.show_in_menu && preferences.warn_low);
    preferences.show_in_menu = false;
    let _ = state.commit_battery_preferences(&key, preferences);
    let _ = state.apply_agent_snapshot(&snapshot, &resolver, &[]);
    assert_eq!(state.battery_preferences(key.as_str()), preferences);
    preferences.warn_low = false;
    let _ = state.commit_battery_preferences(&key, preferences);
    assert_eq!(state.battery_preferences(key.as_str()), preferences);
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[test]
fn battery_preferences_require_evidence_and_survive_missing_readings() {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = canonical_profile_state(commands);
    let mut inventory = direct_inventory([1, 2, 3, 4]);
    inventory.paired[0].codename = Some("Synthetic peripheral".into());
    let model = inventory.paired[0].model_info.as_mut().unwrap();
    model.model_ids = [0; 3];
    model.extended_model_id = 0;
    for kind in [DeviceKind::Mouse, DeviceKind::Keyboard] {
        inventory.paired[0].kind = kind;
        let _ = state.refresh_inventories(&[inventory.clone()], &[], &resolver, &[]);
        assert_eq!(state.devices()[0].kind, kind);
        assert!(
            !state.battery_preferences_available(&state.devices()[0]),
            "a mouse or keyboard without battery evidence must not offer battery switches"
        );
    }
    inventory.paired[0].battery = Some(BatteryInfo {
        freshness: openlogi_core::device::BatteryFreshness::Cached,
        percentage: Some(50),
        level: BatteryLevel::Good,
        status: BatteryStatus::Discharging,
    });
    let _ = state.refresh_inventories(&[inventory.clone()], &[], &resolver, &[]);
    assert!(state.battery_preferences_available(&state.devices()[0]));
    let key = state.devices()[0].device_key();
    let preferences = openlogi_core::config::BatteryPreferences {
        show_in_menu: false,
        warn_low: false,
    };
    let _ = state.commit_battery_preferences(&key, preferences);
    inventory.paired[0].battery = None;
    for online in [true, false] {
        inventory.paired[0].online = online;
        let _ = state.refresh_inventories(&[inventory.clone()], &[], &resolver, &[]);
        assert!(
            state.battery_preferences_available(&state.devices()[0]),
            "a temporary missing reading must retain known battery controls"
        );
        assert_eq!(state.battery_preferences(key.as_str()), preferences);
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[test]
fn battery_preferences_do_not_follow_a_reused_receiver_slot() {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = canonical_profile_state(commands);
    let mut inventory = receiver_inventory();
    inventory.paired[0].model_info = None;
    inventory.paired[0].wpid = Some(0x4082);
    inventory.paired[0].battery = Some(BatteryInfo {
        freshness: openlogi_core::device::BatteryFreshness::Current,
        percentage: Some(50),
        level: BatteryLevel::Good,
        status: BatteryStatus::Discharging,
    });
    let _ = state.refresh_inventories(&[inventory.clone()], &[], &resolver, &[]);
    let key = state.devices()[0].device_key();
    assert!(state.battery_preferences_available(&state.devices()[0]));

    inventory.paired[0].battery = None;
    inventory.paired[0].wpid = Some(0x4090);
    let _ = state.refresh_inventories(&[inventory.clone()], &[], &resolver, &[]);
    assert_eq!(state.devices()[0].device_key(), key);
    assert!(!state.battery_preferences_available(&state.devices()[0]));

    // Switching back must not resurrect evidence left behind by the first occupant.
    inventory.paired[0].wpid = Some(0x4082);
    let _ = state.refresh_inventories(&[inventory], &[], &resolver, &[]);
    assert!(!state.battery_preferences_available(&state.devices()[0]));
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[test]
fn battery_preferences_survive_a_model_less_offline_placeholder() {
    for wpid in [Some(0x4082), None] {
        let resolver = AssetResolver::new();
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut state = canonical_profile_state(commands);
        let mut inventory = receiver_inventory();
        inventory.paired[0].model_info = None;
        inventory.paired[0].wpid = wpid;
        inventory.paired[0].battery = Some(BatteryInfo {
            freshness: openlogi_core::device::BatteryFreshness::Current,
            percentage: Some(50),
            level: BatteryLevel::Good,
            status: BatteryStatus::Discharging,
        });
        let _ = state.refresh_inventories(&[inventory.clone()], &[], &resolver, &[]);
        let key = state.devices()[0].device_key();
        let live_model = state.devices()[0].model_key.clone();
        let preferences = openlogi_core::config::BatteryPreferences {
            show_in_menu: false,
            warn_low: false,
        };
        let _ = state.commit_battery_preferences(&key, preferences);
        let mut missing = inventory.clone();
        missing.paired.clear();
        let _ = state.refresh_inventories(&[missing.clone()], &[], &resolver, &[]);
        let placeholder = &state.devices()[0];
        assert_eq!(placeholder.device_key(), key);
        assert!(!placeholder.is_online() && placeholder.route.is_none());
        assert_ne!(placeholder.model_key, live_model);
        assert!(
            state.battery_preferences_available(placeholder),
            "a synthetic offline model key is not evidence of a replacement device"
        );
        assert_eq!(state.battery_preferences(key.as_str()), preferences);

        inventory.paired[0].battery = None;
        let _ = state.refresh_inventories(&[inventory.clone()], &[], &resolver, &[]);
        assert!(state.battery_preferences_available(&state.devices()[0]));
        let _ = state.refresh_inventories(&[missing], &[], &resolver, &[]);
        assert!(state.battery_preferences_available(&state.devices()[0]));
        inventory.paired[0].wpid = Some(0x4090);
        let _ = state.refresh_inventories(&[inventory], &[], &resolver, &[]);
        assert!(
            !state.battery_preferences_available(&state.devices()[0]),
            "a live replacement model must still discard prior battery evidence"
        );
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[test]
fn battery_preferences_do_not_persist_for_a_transient_direct_device() {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = canonical_profile_state(commands);
    let mut inventory = direct_inventory([0; 4]);
    inventory.paired[0].battery = Some(BatteryInfo {
        percentage: Some(50),
        level: BatteryLevel::Good,
        status: BatteryStatus::Discharging,
        freshness: openlogi_core::device::BatteryFreshness::Current,
    });
    let _ = state.refresh_inventories(&[inventory], &[], &resolver, &[]);
    let record = &state.devices()[0];
    assert!(!record.is_persistent());
    assert!(record.battery.is_some());
    let key = record.device_key();
    let original = state.config.devices.clone();
    let events = state.commit_battery_preferences(
        &key,
        openlogi_core::config::BatteryPreferences {
            show_in_menu: false,
            warn_low: false,
        },
    );
    assert_eq!(state.config.devices, original);
    assert!(events.is_empty());
    assert!(!state.battery_preferences_available(&state.devices()[0]));
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[test]
fn battery_preferences_address_the_record_after_selection_changes() {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = canonical_profile_state(commands);
    let _ = state.refresh_inventories(
        &[
            direct_inventory([1, 2, 3, 4]),
            direct_inventory([5, 6, 7, 8]),
        ],
        &[],
        &resolver,
        &[],
    );
    let key = state.devices()[0].device_key();
    let other = state.devices()[1].device_key();
    let _ = state.select_device(1);
    let preferences = openlogi_core::config::BatteryPreferences {
        show_in_menu: false,
        warn_low: false,
    };
    let _ = state.commit_battery_preferences(&key, preferences);
    assert_eq!(state.battery_preferences(key.as_str()), preferences);
    assert_eq!(
        state.battery_preferences(other.as_str()),
        openlogi_core::config::BatteryPreferences::default()
    );
    let original = state.config.devices.clone();
    assert!(
        state
            .commit_battery_preferences(&DeviceKey::from("unit:missing"), preferences)
            .is_empty()
    );
    assert_eq!(state.config.devices, original);
}
