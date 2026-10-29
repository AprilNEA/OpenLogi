use super::*;
use openlogi_core::device::UnitId;

#[test]
fn transient_identity_is_not_persisted_or_retained_after_resolution() {
    let resolver = AssetResolver::new();
    let transient_inventory = direct_inventory(UnitId::UNKNOWN);
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        inventories: &[transient_inventory],
        ..Sources::in_memory(Config::default(), &resolver, commands)
    });
    let transient_key = "direct:046d:b023:unit:00000000";

    assert_eq!(state.devices().len(), 1);
    assert!(
        state
            .config
            .device(&ConfigKey::legacy_model(transient_key))
            .identity
            .as_ref()
            .is_none()
    );
    let _ = state.commit_dpi(Dpi::new(2400));
    assert!(
        state
            .config
            .device(&ConfigKey::legacy_model(transient_key))
            .dpi
            .is_none()
    );
    let record_key = state.current_record().unwrap().record_identity();
    let settings_key = state.current_record().unwrap().settings_key();
    assert!(
        settings_key.is_none(),
        "transient devices cannot issue a persistence key"
    );
    if let Some(key) = settings_key {
        let _ = state.commit_device_enabled(&key, false);
        let _ = state.commit_device_thumbwheel_sensitivity(
            &key,
            openlogi_core::config::ThumbwheelSensitivity::MAX,
        );
        let _ = state.commit_device_custom_name(&record_key, &key, "Unidentified mouse");
    }
    assert!(
        !state.config.devices.contains_key(transient_key),
        "transient controls must not create persistent configuration"
    );

    let stable_list = build_device_list(
        &[direct_inventory([0xa3, 0x93, 0xca, 0xe0].into())],
        &[],
        &resolver,
        &state.config,
        &[],
        &[],
    );
    let merged = state.merge_inventory_snapshot(stable_list);

    assert_eq!(merged.len(), 1);
    // The device's own unit id is known and online: the transport-free
    // identity key wins over the direct-route runtime key.
    assert_eq!(
        merged[0].config_key,
        ConfigKey::legacy_model("unit:a393cae0")
    );
    assert!(merged[0].is_persistent());
    let key = merged[0]
        .settings_key()
        .expect("resolved identity can persist");
    let record_key = merged[0].record_identity();
    state.devices.replace(merged, 0);
    let _ = state.commit_device_enabled(&key, false);
    let _ = state.commit_device_thumbwheel_sensitivity(
        &key,
        openlogi_core::config::ThumbwheelSensitivity::MAX,
    );
    let _ = state.commit_device_custom_name(&record_key, &key, "Resolved mouse");
    assert!(!state.device_enabled(key.device_key()));
    assert_eq!(
        state.device_thumbwheel_sensitivity(key.device_key()),
        openlogi_core::config::ThumbwheelSensitivity::MAX
    );
    assert_eq!(
        state.config.device(key.device_key()).custom_name.as_deref(),
        Some("Resolved mouse")
    );
}

#[test]
fn transient_probe_folds_into_its_known_card() {
    // #482: a half-read probe (all-zero unit id) of the only known device with that
    // vid/pid must not evict the known card or appear beside it.
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        inventories: &[direct_inventory([0xa3, 0x93, 0xca, 0xe0].into())],
        ..Sources::in_memory(Config::default(), &resolver, commands)
    });
    let stable_key = "unit:a393cae0";
    assert_eq!(
        state.devices()[0].config_key,
        ConfigKey::legacy_model(stable_key)
    );

    let transient_list = build_device_list(
        &[direct_inventory(UnitId::UNKNOWN)],
        &[],
        &resolver,
        &state.config,
        &[],
        &[],
    );
    let merged = state.merge_inventory_snapshot(transient_list);

    assert_eq!(merged.len(), 1, "no second card for the half-read probe");
    assert_eq!(merged[0].config_key, ConfigKey::legacy_model(stable_key));
    assert!(merged[0].is_persistent());
    assert!(
        merged[0].is_online(),
        "the live probe supplies volatile state"
    );
    assert!(merged[0].route.is_some(), "the live route is kept usable");
}

#[test]
fn transient_record_beside_its_live_device_is_dropped() {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        inventories: &[direct_inventory([0xa3, 0x93, 0xca, 0xe0].into())],
        ..Sources::in_memory(Config::default(), &resolver, commands)
    });

    let both = build_device_list(
        &[
            direct_inventory([0xa3, 0x93, 0xca, 0xe0].into()),
            direct_inventory(UnitId::UNKNOWN),
        ],
        &[],
        &resolver,
        &state.config,
        &[],
        &[],
    );
    assert_eq!(both.len(), 2);
    let merged = state.merge_inventory_snapshot(both);

    assert_eq!(merged.len(), 1);
    assert_eq!(
        merged[0].config_key,
        ConfigKey::legacy_model("unit:a393cae0")
    );
    assert!(merged[0].is_online());
}

#[test]
fn transient_probe_adopts_the_absent_sibling_of_a_live_twin() {
    // The live twin must not get the transient discarded as its own noise: the
    // half-read probe can only be the sibling.
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        inventories: &[
            direct_inventory([1, 1, 1, 1].into()),
            direct_inventory([2, 2, 2, 2].into()),
        ],
        ..Sources::in_memory(Config::default(), &resolver, commands)
    });

    let snapshot = build_device_list(
        &[
            direct_inventory([1, 1, 1, 1].into()),
            direct_inventory(UnitId::UNKNOWN),
        ],
        &[],
        &resolver,
        &state.config,
        &[],
        &[],
    );
    let merged = state.merge_inventory_snapshot(snapshot);

    assert_eq!(merged.len(), 2, "no third card for the half-read probe");
    let Some(sibling) = merged
        .iter()
        .find(|r| r.config_key == ConfigKey::legacy_model("unit:02020202"))
    else {
        panic!("the sibling card must survive under its physical key");
    };
    assert!(
        sibling.is_online(),
        "the half-read probe keeps the sibling online"
    );
    assert!(sibling.route.is_some(), "the live route stays usable");
}

#[test]
fn ambiguous_transient_probe_is_not_adopted() {
    // A half-read probe could be either device, so neither card may steal it.
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        inventories: &[
            direct_inventory([1, 1, 1, 1].into()),
            direct_inventory([2, 2, 2, 2].into()),
        ],
        ..Sources::in_memory(Config::default(), &resolver, commands)
    });
    assert_eq!(state.devices().len(), 2);

    let transient_list = build_device_list(
        &[direct_inventory(UnitId::UNKNOWN)],
        &[],
        &resolver,
        &state.config,
        &[],
        &[],
    );
    let merged = state.merge_inventory_snapshot(transient_list);

    assert_eq!(merged.len(), 3, "both known cards survive on grace");
    assert_eq!(
        merged.iter().filter(|r| !r.is_persistent()).count(),
        1,
        "the transient card stays its own record"
    );
}

#[test]
fn a_route_shared_by_two_online_twins_is_never_adopted() {
    // #482 corollary: the route cannot be attributed to either twin by route alone,
    // so neither claims it.
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources::in_memory(Config::default(), &resolver, commands));

    let _ = state.refresh_inventories(
        &[
            direct_inventory([1, 1, 1, 1].into()),
            direct_inventory([2, 2, 2, 2].into()),
        ],
        &[],
        &resolver,
        &[],
    );

    for key in ["unit:01010101", "unit:02020202"] {
        assert!(
            !state
                .config
                .devices
                .get(key)
                .is_some_and(|device| device.links.contains_key("direct:046d:b023")),
            "{key} must not claim a route its twin equally owns"
        );
    }
    assert!(
        receiver.try_recv().is_err(),
        "a route that was never adopted must not trigger a persist/reload"
    );
}

#[test]
fn historical_transient_lighting_is_not_exposed_for_a_transient_record() {
    let transient_key = "direct:046d:b023:unit:00000000";
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model(transient_key), |device| {
        device.lighting = Some(Lighting::default());
    });
    assert!(
        config
            .device(&ConfigKey::legacy_model(transient_key))
            .lighting
            .as_ref()
            .is_some()
    );
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[direct_inventory(UnitId::UNKNOWN)],
        ..Sources::in_memory(config, &AssetResolver::new(), commands)
    });

    assert!(state.lighting_for(&state.devices()[0]).is_none());
}
