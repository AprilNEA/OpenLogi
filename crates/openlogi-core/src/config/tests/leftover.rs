//! Folding the `unit:` leftovers of a classic-Bluetooth keyboard into its `serial:` entry.

use super::*;
use crate::device::{Capabilities, DeviceKind, DeviceModelInfo, DeviceTransports};
use crate::device_order::{DeviceIdentity as StableIdentity, DeviceStableId, PhysicalDeviceKey};
use crate::hid::Dpi;

const K380: u16 = 0xb342;
const ROUTE: &str = "direct:046d:b342";
const CANONICAL: &str = "serial:k380";
const OTHER: &str = "serial:other";
const FIRST: &str = "unit:6b000000";
const SECOND: &str = "unit:7b000000";
const THIRD: &str = "unit:8b000000";

fn bluetooth_only() -> DeviceTransports {
    DeviceTransports {
        bluetooth: true,
        ..DeviceTransports::default()
    }
}

fn keyboard(model_ids: [u16; 3], transports: DeviceTransports) -> DeviceIdentity {
    DeviceIdentity {
        display_name: "K380".into(),
        model_info: Some(DeviceModelInfo {
            entity_count: 2,
            serial_number: None,
            unit_id: [0; 4],
            transports,
            model_ids,
            extended_model_id: 0,
        }),
        codename: None,
        kind: DeviceKind::Keyboard,
        capabilities: Capabilities::default(),
        light_capabilities: None,
        driver_id: None,
        registry_model_id: None,
    }
}

/// A saved entry of the keyboard that is linked to its direct route.
fn linked(identity: DeviceIdentity) -> DeviceConfig {
    let mut entry = DeviceConfig {
        identity: Some(identity),
        ..DeviceConfig::default()
    };
    entry.links.insert(ROUTE.to_string(), LinkConfig::default());
    entry
}

/// A Bluetooth-only leftover holding one binding.
fn leftover_with_binding(action: Action) -> DeviceConfig {
    let mut entry = linked(keyboard([K380, 0, 0], bluetooth_only()));
    entry
        .bindings
        .insert(ButtonId::Back, Binding::Single(action));
    entry
}

/// A leftover whose only setting is a DPI override on its direct route.
fn leftover_with_route_dpi(dpi: u16) -> DeviceConfig {
    let mut entry = linked(keyboard([K380, 0, 0], bluetooth_only()));
    entry
        .links
        .get_mut(ROUTE)
        .expect("route link")
        .overrides
        .dpi = Some(Dpi::new(dpi));
    entry
}

fn kept(key: &str, settings: DeviceConfig) -> Leftover {
    Leftover {
        key: key.into(),
        settings,
    }
}

/// `bindings` on `app` of an otherwise bare leftover.
fn leftover_with_app_bindings(app: &str, bindings: &[(ButtonId, Action)]) -> DeviceConfig {
    let mut entry = linked(keyboard([K380, 0, 0], bluetooth_only()));
    entry
        .per_app_bindings
        .insert(app.into(), bindings.iter().cloned().collect());
    entry
}

fn stable() -> DeviceStableId {
    DeviceStableId::Direct {
        vendor_id: 0x046d,
        product_id: K380,
        identity: StableIdentity::Serial("k380".into()),
    }
}

fn canonical() -> PhysicalDeviceKey {
    PhysicalDeviceKey::parse(CANONICAL).expect("serial key")
}

fn config_with(entries: Vec<(&str, DeviceConfig)>) -> Config {
    let mut config = Config::default();
    for (key, entry) in entries {
        config.devices.insert(key.to_string(), entry);
    }
    config
}

fn keys(config: &Config) -> Vec<&str> {
    config.devices.keys().map(String::as_str).collect()
}

#[test]
fn real_scenario_folds_three_entries_into_one_keeping_settings_and_selection() {
    let mut first = linked(keyboard([K380, 0, 0], bluetooth_only()));
    first.fn_lock = Some(false);
    first.keep_os_layout = Some(true);
    for button in [
        ButtonId::Back,
        ButtonId::Forward,
        ButtonId::MiddleClick,
        ButtonId::LeftClick,
        ButtonId::RightClick,
    ] {
        first.bindings.insert(button, Binding::Single(Action::Copy));
    }
    let mut config = config_with(vec![
        (FIRST, first),
        (SECOND, linked(keyboard([K380, 0, 0], bluetooth_only()))),
        (THIRD, linked(keyboard([K380, 0, 0], bluetooth_only()))),
    ]);
    config.selected_device = Some(SECOND.to_string());

    let outcome = config.fold_leftovers(&stable(), &canonical());

    assert_eq!(
        outcome,
        LeftoverFold::Absorbed {
            keys: vec![FIRST.into(), SECOND.into(), THIRD.into()],
        }
    );
    assert_eq!(keys(&config), vec![CANONICAL]);
    let folded = &config.devices[CANONICAL];
    assert_eq!(folded.bindings.len(), 5);
    assert_eq!(folded.fn_lock, Some(false));
    assert_eq!(folded.keep_os_layout, Some(true));
    assert!(folded.links.contains_key(ROUTE));
    assert_eq!(config.selected_device.as_deref(), Some(CANONICAL));
}

#[test]
fn bare_leftovers_are_all_removed() {
    let mut config = config_with(vec![
        (FIRST, linked(keyboard([K380, 0, 0], bluetooth_only()))),
        (SECOND, linked(keyboard([K380, 0, 0], bluetooth_only()))),
    ]);

    let outcome = config.fold_leftovers(&stable(), &canonical());

    assert_eq!(
        outcome,
        LeftoverFold::Absorbed {
            keys: vec![FIRST.into(), SECOND.into()],
        }
    );
    assert_eq!(keys(&config), vec![CANONICAL]);
}

#[test]
fn a_lone_settled_leftover_moves_wholesale_under_the_canonical_identity() {
    let canonical_entry = DeviceConfig {
        identity: Some(DeviceIdentity {
            display_name: "Canonical".into(),
            ..keyboard([K380, 0, 0], bluetooth_only())
        }),
        ..DeviceConfig::default()
    };
    let mut config = config_with(vec![
        (CANONICAL, canonical_entry),
        (FIRST, leftover_with_binding(Action::Copy)),
    ]);

    config.fold_leftovers(&stable(), &canonical());

    let merged = &config.devices[CANONICAL];
    assert_eq!(keys(&config), vec![CANONICAL]);
    assert_eq!(
        merged
            .identity
            .as_ref()
            .map(|identity| identity.display_name.as_str()),
        Some("Canonical")
    );
    assert_eq!(merged.bindings.len(), 1);
    assert!(merged.links.contains_key(ROUTE));
}

#[test]
fn leftovers_with_conflicting_bindings_are_kept_and_reported() {
    let mut config = config_with(vec![
        (FIRST, leftover_with_binding(Action::BrowserBack)),
        (SECOND, leftover_with_binding(Action::BrowserForward)),
    ]);

    let outcome = config.fold_leftovers(&stable(), &canonical());

    assert_eq!(
        outcome,
        LeftoverFold::Ambiguous {
            absorbed: vec![],
            kept: vec![
                kept(FIRST, leftover_with_binding(Action::BrowserBack)),
                kept(SECOND, leftover_with_binding(Action::BrowserForward)),
            ],
        }
    );
    assert_eq!(keys(&config), vec![FIRST, SECOND]);
}

#[test]
fn leftover_conflicting_with_the_canonical_entry_is_kept_and_reported() {
    let mut first = leftover_with_binding(Action::Copy);
    first.fn_lock = Some(false);
    let canonical_entry = DeviceConfig {
        fn_lock: Some(true),
        ..DeviceConfig::default()
    };
    let mut config = config_with(vec![(FIRST, first.clone()), (CANONICAL, canonical_entry)]);

    let outcome = config.fold_leftovers(&stable(), &canonical());

    assert_eq!(
        outcome,
        LeftoverFold::Ambiguous {
            absorbed: vec![],
            kept: vec![kept(FIRST, first)],
        }
    );
    assert_eq!(config.devices[CANONICAL].fn_lock, Some(true));
    assert!(config.devices.contains_key(FIRST));
}

#[test]
fn several_non_conflicting_settled_leftovers_are_all_folded() {
    let mut first = linked(keyboard([K380, 0, 0], bluetooth_only()));
    first.fn_lock = Some(false);
    let mut second = linked(keyboard([K380, 0, 0], bluetooth_only()));
    second.keep_os_layout = Some(true);
    let mut config = config_with(vec![(FIRST, first), (SECOND, second)]);

    let outcome = config.fold_leftovers(&stable(), &canonical());

    assert_eq!(
        outcome,
        LeftoverFold::Absorbed {
            keys: vec![FIRST.into(), SECOND.into()],
        }
    );
    assert_eq!(keys(&config), vec![CANONICAL]);
    assert_eq!(config.devices[CANONICAL].fn_lock, Some(false));
    assert_eq!(config.devices[CANONICAL].keep_os_layout, Some(true));
}

#[test]
fn a_disabled_leftover_and_an_enabled_one_with_settings_are_kept_and_reported() {
    let mut first = leftover_with_binding(Action::Copy);
    first.enabled = false;
    let mut second = linked(keyboard([K380, 0, 0], bluetooth_only()));
    second
        .bindings
        .insert(ButtonId::Forward, Binding::Single(Action::Paste));
    let mut config = config_with(vec![(FIRST, first), (SECOND, second)]);

    let outcome = config.fold_leftovers(&stable(), &canonical());

    assert!(matches!(outcome, LeftoverFold::Ambiguous { ref absorbed, .. } if absorbed.is_empty()));
    assert_eq!(keys(&config), vec![FIRST, SECOND]);
}

#[test]
fn a_bare_bool_that_differs_between_settled_leftovers_is_kept_and_reported() {
    let mut first = leftover_with_binding(Action::Copy);
    first.invert_scroll = true;
    let mut second = linked(keyboard([K380, 0, 0], bluetooth_only()));
    second
        .bindings
        .insert(ButtonId::Forward, Binding::Single(Action::Paste));
    let mut config = config_with(vec![(FIRST, first), (SECOND, second)]);

    let outcome = config.fold_leftovers(&stable(), &canonical());

    assert!(matches!(outcome, LeftoverFold::Ambiguous { ref absorbed, .. } if absorbed.is_empty()));
    assert_eq!(keys(&config), vec![FIRST, SECOND]);
}

#[test]
fn differing_link_overrides_on_the_same_route_are_kept_and_reported() {
    let mut first = leftover_with_binding(Action::Copy);
    first
        .links
        .get_mut(ROUTE)
        .expect("route link")
        .overrides
        .dpi = Some(Dpi::new(800));
    let mut second = leftover_with_binding(Action::Paste);
    second.bindings.clear();
    second
        .bindings
        .insert(ButtonId::Forward, Binding::Single(Action::Paste));
    second
        .links
        .get_mut(ROUTE)
        .expect("route link")
        .overrides
        .dpi = Some(Dpi::new(1600));
    let mut config = config_with(vec![(FIRST, first), (SECOND, second)]);

    let outcome = config.fold_leftovers(&stable(), &canonical());

    assert!(matches!(outcome, LeftoverFold::Ambiguous { ref absorbed, .. } if absorbed.is_empty()));
    assert_eq!(keys(&config), vec![FIRST, SECOND]);
}

#[test]
fn another_serial_entry_of_the_same_model_keeps_settled_leftovers_and_absorbs_bare_ones() {
    let mut config = config_with(vec![
        (FIRST, leftover_with_binding(Action::Copy)),
        (SECOND, linked(keyboard([K380, 0, 0], bluetooth_only()))),
        (OTHER, linked(keyboard([K380, 0, 0], bluetooth_only()))),
    ]);

    let outcome = config.fold_leftovers(&stable(), &canonical());

    assert_eq!(
        outcome,
        LeftoverFold::Ambiguous {
            absorbed: vec![SECOND.into()],
            kept: vec![kept(FIRST, leftover_with_binding(Action::Copy))],
        }
    );
    assert_eq!(keys(&config), vec![CANONICAL, OTHER, FIRST]);
    assert_eq!(config.devices[CANONICAL].bindings.len(), 0);
}

#[test]
fn another_serial_entry_of_a_different_model_does_not_block_the_fold() {
    let other_model = DeviceConfig {
        identity: Some(keyboard([0xb999, 0, 0], bluetooth_only())),
        ..DeviceConfig::default()
    };
    let mut config = config_with(vec![
        (FIRST, linked(keyboard([K380, 0, 0], bluetooth_only()))),
        (OTHER, other_model.clone()),
    ]);

    let outcome = config.fold_leftovers(&stable(), &canonical());

    assert_eq!(
        outcome,
        LeftoverFold::Absorbed {
            keys: vec![FIRST.into()],
        }
    );
    assert_eq!(config.devices[OTHER], other_model);
}

#[test]
fn entries_that_are_not_bluetooth_only_or_not_this_model_are_untouched() {
    let multi_transport = DeviceTransports {
        usb: true,
        bluetooth: true,
        ..DeviceTransports::default()
    };
    let mut other_model = DeviceConfig {
        identity: Some(keyboard([0xb999, 0, 0], bluetooth_only())),
        ..DeviceConfig::default()
    };
    other_model
        .bindings
        .insert(ButtonId::Back, Binding::Single(Action::Copy));
    let mut config = config_with(vec![
        (FIRST, linked(keyboard([K380, 0, 0], multi_transport))),
        (SECOND, other_model),
        (
            "unit:5b120000",
            linked(keyboard([K380, 0, 0], bluetooth_only())),
        ),
    ]);
    let before = config.devices.clone();

    assert_eq!(
        config.fold_leftovers(&stable(), &canonical()),
        LeftoverFold::NoLeftovers
    );
    assert_eq!(config.devices, before);
}

#[test]
fn folding_is_idempotent() {
    let mut config = config_with(vec![(
        FIRST,
        linked(keyboard([K380, 0, 0], bluetooth_only())),
    )]);
    assert!(matches!(
        config.fold_leftovers(&stable(), &canonical()),
        LeftoverFold::Absorbed { .. }
    ));
    let after_first = config.devices.clone();
    assert_eq!(
        config.fold_leftovers(&stable(), &canonical()),
        LeftoverFold::NoLeftovers
    );
    assert_eq!(config.devices, after_first);

    let mut conflicting = config_with(vec![
        (FIRST, leftover_with_binding(Action::BrowserBack)),
        (SECOND, leftover_with_binding(Action::BrowserForward)),
    ]);
    let first_report = conflicting.fold_leftovers(&stable(), &canonical());
    let before_second = conflicting.devices.clone();
    assert_eq!(
        conflicting.fold_leftovers(&stable(), &canonical()),
        first_report
    );
    assert_eq!(conflicting.devices, before_second);
}

#[test]
fn resolve_points_at_a_lone_settled_leftover_until_it_is_folded() {
    let mut first = linked(keyboard([K380, 0, 0], bluetooth_only()));
    first.fn_lock = Some(false);
    let identity = StableIdentity::Serial("k380".into());
    let mut config = config_with(vec![(FIRST, first)]);

    assert_eq!(
        RouteSharing::Alone.resolve_key(&config, &stable(), Some(&identity)),
        PhysicalDeviceKey::parse(FIRST)
    );
    assert_eq!(
        RouteSharing::Shared.resolve_key(&config, &stable(), Some(&identity)),
        Some(canonical())
    );

    config.fold_leftovers(&stable(), &canonical());

    assert_eq!(
        RouteSharing::Alone.resolve_key(&config, &stable(), Some(&identity)),
        Some(canonical())
    );
}

#[test]
fn resolve_does_not_guess_between_two_settled_leftovers() {
    let mut first = linked(keyboard([K380, 0, 0], bluetooth_only()));
    first.fn_lock = Some(false);
    let mut second = linked(keyboard([K380, 0, 0], bluetooth_only()));
    second.fn_lock = Some(true);
    let identity = StableIdentity::Serial("k380".into());
    let config = config_with(vec![(FIRST, first), (SECOND, second)]);

    assert_eq!(
        config.resolve_device_key(&stable(), Some(&identity)),
        Some(canonical())
    );
}

#[test]
fn merging_with_this_keyboard_keeps_the_canonical_settings_and_the_leftovers_other_settings() {
    let canonical_entry = DeviceConfig {
        fn_lock: Some(true),
        ..DeviceConfig::default()
    };
    let mut first = leftover_with_binding(Action::Copy);
    first.fn_lock = Some(false);
    let mut config = config_with(vec![
        (CANONICAL, canonical_entry),
        (FIRST, first),
        (SECOND, linked(keyboard([K380, 0, 0], bluetooth_only()))),
    ]);

    let outcome = config.merge_leftovers(&stable(), &canonical(), &LeftoverWinner::ThisKeyboard);

    assert_eq!(outcome, Ok(vec![FIRST.into(), SECOND.into()]));
    assert_eq!(keys(&config), vec![CANONICAL]);
    let merged = &config.devices[CANONICAL];
    assert_eq!(merged.fn_lock, Some(true));
    assert_eq!(
        merged.bindings.get(&ButtonId::Back),
        Some(&Binding::Single(Action::Copy))
    );
    assert!(merged.links.contains_key(ROUTE));
}

#[test]
fn merging_with_a_leftover_winner_takes_its_settings_under_the_canonical_identity() {
    let canonical_entry = DeviceConfig {
        identity: Some(keyboard([K380, 0, 0], bluetooth_only())),
        fn_lock: Some(true),
        ..DeviceConfig::default()
    };
    let mut first = leftover_with_binding(Action::BrowserBack);
    first.fn_lock = Some(false);
    first.identity = Some(DeviceIdentity {
        display_name: "Leftover".into(),
        ..keyboard([K380, 0, 0], bluetooth_only())
    });
    let mut config = config_with(vec![
        (CANONICAL, canonical_entry),
        (FIRST, first),
        (SECOND, linked(keyboard([K380, 0, 0], bluetooth_only()))),
    ]);

    let outcome = config.merge_leftovers(
        &stable(),
        &canonical(),
        &LeftoverWinner::Leftover(FIRST.into()),
    );

    assert_eq!(outcome, Ok(vec![FIRST.into(), SECOND.into()]));
    assert_eq!(keys(&config), vec![CANONICAL]);
    let merged = &config.devices[CANONICAL];
    assert_eq!(merged.fn_lock, Some(false));
    assert_eq!(
        merged.bindings.get(&ButtonId::Back),
        Some(&Binding::Single(Action::BrowserBack))
    );
    assert_eq!(
        merged
            .identity
            .as_ref()
            .map(|identity| identity.display_name.as_str()),
        Some("K380")
    );
    assert!(merged.links.contains_key(ROUTE));
}

#[test]
fn merging_keeps_the_settings_only_a_loser_holds_and_the_winners_own_values() {
    let mut winner = leftover_with_binding(Action::BrowserBack);
    winner.enabled = true;
    winner
        .bindings
        .insert(ButtonId::Forward, Binding::Single(Action::Copy));
    let mut loser = leftover_with_binding(Action::Paste);
    loser
        .bindings
        .insert(ButtonId::MiddleClick, Binding::Single(Action::Copy));
    loser.fn_lock = Some(false);
    loser.keep_os_layout = Some(true);
    let mut config = config_with(vec![(FIRST, winner), (SECOND, loser)]);

    let outcome = config.merge_leftovers(
        &stable(),
        &canonical(),
        &LeftoverWinner::Leftover(FIRST.into()),
    );

    assert_eq!(outcome, Ok(vec![FIRST.into(), SECOND.into()]));
    let merged = &config.devices[CANONICAL];
    assert_eq!(
        merged.bindings.get(&ButtonId::Back),
        Some(&Binding::Single(Action::BrowserBack))
    );
    assert_eq!(
        merged.bindings.get(&ButtonId::Forward),
        Some(&Binding::Single(Action::Copy))
    );
    assert_eq!(
        merged.bindings.get(&ButtonId::MiddleClick),
        Some(&Binding::Single(Action::Copy))
    );
    assert_eq!(merged.fn_lock, Some(false));
    assert_eq!(merged.keep_os_layout, Some(true));
}

#[test]
fn a_losers_disabled_flag_does_not_disable_an_enabled_winner() {
    let winner = leftover_with_binding(Action::Copy);
    let mut loser = leftover_with_binding(Action::Paste);
    loser.enabled = false;
    loser.bindings.clear();
    loser
        .bindings
        .insert(ButtonId::Forward, Binding::Single(Action::Paste));
    let mut config = config_with(vec![(FIRST, winner), (SECOND, loser)]);

    config
        .merge_leftovers(
            &stable(),
            &canonical(),
            &LeftoverWinner::Leftover(FIRST.into()),
        )
        .expect("winner is a leftover");

    assert!(config.devices[CANONICAL].enabled);
}

#[test]
fn the_winners_effective_dpi_on_the_route_is_unchanged_by_a_merge() {
    let mut winner = leftover_with_binding(Action::Copy);
    winner
        .links
        .get_mut(ROUTE)
        .expect("route link")
        .overrides
        .dpi = Some(Dpi::new(800));
    let mut loser = leftover_with_binding(Action::Paste);
    loser.bindings.clear();
    loser.dpi = Some(Dpi::new(1600));
    let mut config = config_with(vec![(FIRST, winner), (SECOND, loser)]);

    config
        .merge_leftovers(
            &stable(),
            &canonical(),
            &LeftoverWinner::Leftover(FIRST.into()),
        )
        .expect("winner is a leftover");

    assert_eq!(
        config.devices[CANONICAL].effective_dpi(ROUTE),
        Some(Dpi::new(800))
    );
}

#[test]
fn a_losers_link_override_is_not_imported_as_a_link_override() {
    let winner = leftover_with_binding(Action::Copy);
    let mut loser = leftover_with_binding(Action::Paste);
    loser.bindings.clear();
    loser
        .links
        .get_mut(ROUTE)
        .expect("route link")
        .overrides
        .invert_scroll = Some(true);
    let mut config = config_with(vec![(FIRST, winner), (SECOND, loser)]);

    config
        .merge_leftovers(
            &stable(),
            &canonical(),
            &LeftoverWinner::Leftover(FIRST.into()),
        )
        .expect("winner is a leftover");

    let merged = &config.devices[CANONICAL];
    assert!(merged.links[ROUTE].overrides.is_empty());
    assert!(!merged.effective_invert_scroll(ROUTE));
}

#[test]
fn merging_with_another_serial_entry_of_the_model_is_not_refused() {
    let mut config = config_with(vec![
        (FIRST, leftover_with_binding(Action::Copy)),
        (SECOND, linked(keyboard([K380, 0, 0], bluetooth_only()))),
        (OTHER, linked(keyboard([K380, 0, 0], bluetooth_only()))),
    ]);

    let outcome = config.merge_leftovers(&stable(), &canonical(), &LeftoverWinner::ThisKeyboard);

    assert_eq!(outcome, Ok(vec![FIRST.into(), SECOND.into()]));
    assert_eq!(keys(&config), vec![CANONICAL, OTHER]);
    assert_eq!(config.devices[CANONICAL].bindings.len(), 1);
}

#[test]
fn merging_with_a_winner_that_is_not_a_leftover_is_refused() {
    let mut config = config_with(vec![(FIRST, leftover_with_binding(Action::Copy))]);

    for key in ["unit:ff000000", CANONICAL] {
        assert_eq!(
            config.merge_leftovers(
                &stable(),
                &canonical(),
                &LeftoverWinner::Leftover(key.into()),
            ),
            Err(NotALeftover { key: key.into() })
        );
    }
    assert_eq!(keys(&config), vec![FIRST]);
}

#[test]
fn gshift_bindings_on_different_keys_are_all_kept_by_the_fold() {
    let mut canonical_entry = linked(keyboard([K380, 0, 0], bluetooth_only()));
    canonical_entry
        .gshift_bindings
        .insert(ButtonId::Back, Action::Copy);
    let mut leftover = linked(keyboard([K380, 0, 0], bluetooth_only()));
    leftover
        .gshift_bindings
        .insert(ButtonId::Forward, Action::Paste);
    let mut config = config_with(vec![(CANONICAL, canonical_entry), (FIRST, leftover)]);

    let outcome = config.fold_leftovers(&stable(), &canonical());

    assert_eq!(
        outcome,
        LeftoverFold::Absorbed {
            keys: vec![FIRST.into()],
        }
    );
    assert_eq!(keys(&config), vec![CANONICAL]);
    let gshift = &config.devices[CANONICAL].gshift_bindings;
    assert_eq!(gshift.get(&ButtonId::Back), Some(&Action::Copy));
    assert_eq!(gshift.get(&ButtonId::Forward), Some(&Action::Paste));
}

#[test]
fn differing_lists_and_rings_make_the_leftover_kept_not_lost() {
    let mut canonical_entry = linked(keyboard([K380, 0, 0], bluetooth_only()));
    canonical_entry.dpi_presets = vec![Dpi::new(800)];
    canonical_entry.host_switch_targets = vec!["host-a".into()];
    canonical_entry.action_ring.haptics = false;
    let mut leftover = linked(keyboard([K380, 0, 0], bluetooth_only()));
    leftover.dpi_presets = vec![Dpi::new(1600)];
    leftover.host_switch_targets = vec!["host-b".into()];
    leftover.action_ring.enabled = false;
    let mut config = config_with(vec![
        (CANONICAL, canonical_entry),
        (FIRST, leftover.clone()),
    ]);

    let outcome = config.fold_leftovers(&stable(), &canonical());

    assert_eq!(
        outcome,
        LeftoverFold::Ambiguous {
            absorbed: Vec::new(),
            kept: vec![kept(FIRST, leftover)],
        }
    );
    let kept = &config.devices[FIRST];
    assert_eq!(kept.dpi_presets, vec![Dpi::new(1600)]);
    assert_eq!(kept.host_switch_targets, vec!["host-b".to_string()]);
    assert!(!kept.action_ring.enabled);
}

#[test]
fn two_disabled_leftovers_with_settings_stay_disabled_when_the_canonical_entry_is_empty() {
    let mut first = linked(keyboard([K380, 0, 0], bluetooth_only()));
    first.enabled = false;
    first.fn_lock = Some(true);
    let mut second = linked(keyboard([K380, 0, 0], bluetooth_only()));
    second.enabled = false;
    second.keep_os_layout = Some(true);
    let mut config = config_with(vec![(FIRST, first), (SECOND, second)]);

    let outcome = config.fold_leftovers(&stable(), &canonical());

    assert_eq!(
        outcome,
        LeftoverFold::Absorbed {
            keys: vec![FIRST.into(), SECOND.into()],
        }
    );
    let folded = &config.devices[CANONICAL];
    assert!(!folded.enabled);
    assert_eq!(folded.fn_lock, Some(true));
    assert_eq!(folded.keep_os_layout, Some(true));
}

#[test]
fn adopting_the_route_keeps_a_leftovers_only_setting_when_it_is_an_override() {
    let mut config = config_with(vec![(FIRST, leftover_with_route_dpi(800))]);

    assert!(config.adopt_route(&canonical(), ROUTE, None));
    let outcome = config.fold_leftovers(&stable(), &canonical());

    assert_eq!(
        outcome,
        LeftoverFold::Absorbed {
            keys: vec![FIRST.into()],
        }
    );
    assert_eq!(
        config.devices[CANONICAL].effective_dpi(ROUTE),
        Some(Dpi::new(800))
    );
    assert!(!config.adopt_route(&canonical(), ROUTE, None));
}

#[test]
fn adopting_the_route_keeps_overrides_that_disagree_apart() {
    let mut config = config_with(vec![
        (FIRST, leftover_with_route_dpi(800)),
        (SECOND, leftover_with_route_dpi(1600)),
    ]);

    config.adopt_route(&canonical(), ROUTE, None);
    let outcome = config.fold_leftovers(&stable(), &canonical());

    let LeftoverFold::Ambiguous { absorbed, kept } = outcome else {
        panic!("the overrides differ: {outcome:?}");
    };
    assert!(absorbed.is_empty());
    let values: Vec<_> = kept
        .iter()
        .map(|copy| (copy.key.as_str(), copy.settings.effective_dpi(ROUTE)))
        .collect();
    assert_eq!(
        values,
        [(FIRST, Some(Dpi::new(800))), (SECOND, Some(Dpi::new(1600)))]
    );
}

#[test]
fn a_device_with_a_lasting_key_keeps_its_defaults_when_its_route_moves() {
    let mut previous = leftover_with_route_dpi(800);
    previous.dpi = Some(Dpi::new(1200));
    let mut config = config_with(vec![(OTHER, previous)]);

    config.adopt_route(&canonical(), ROUTE, None);

    assert_eq!(config.devices[OTHER].dpi, Some(Dpi::new(1200)));
    assert!(!config.devices[OTHER].links.contains_key(ROUTE));
}

#[test]
fn different_buttons_for_one_app_are_all_kept_by_the_fold() {
    let mut config = config_with(vec![
        (
            FIRST,
            leftover_with_app_bindings("editor", &[(ButtonId::Back, Action::Copy)]),
        ),
        (
            SECOND,
            leftover_with_app_bindings("editor", &[(ButtonId::Forward, Action::Paste)]),
        ),
    ]);

    config.fold_leftovers(&stable(), &canonical());

    assert_eq!(keys(&config), vec![CANONICAL]);
    let editor = &config.devices[CANONICAL].per_app_bindings["editor"];
    assert_eq!(editor.get(&ButtonId::Back), Some(&Action::Copy));
    assert_eq!(editor.get(&ButtonId::Forward), Some(&Action::Paste));
}

#[test]
fn merging_keeps_the_winners_button_for_an_app_and_adds_the_losers_others() {
    let mut config = config_with(vec![
        (
            FIRST,
            leftover_with_app_bindings("editor", &[(ButtonId::Back, Action::Copy)]),
        ),
        (
            SECOND,
            leftover_with_app_bindings(
                "editor",
                &[
                    (ButtonId::Back, Action::Paste),
                    (ButtonId::Forward, Action::Paste),
                ],
            ),
        ),
    ]);
    assert!(matches!(
        config.fold_leftovers(&stable(), &canonical()),
        LeftoverFold::Ambiguous { .. }
    ));

    config
        .merge_leftovers(
            &stable(),
            &canonical(),
            &LeftoverWinner::Leftover(FIRST.into()),
        )
        .expect("the winner is a leftover");

    let editor = &config.devices[CANONICAL].per_app_bindings["editor"];
    assert_eq!(editor.get(&ButtonId::Back), Some(&Action::Copy));
    assert_eq!(editor.get(&ButtonId::Forward), Some(&Action::Paste));
}

#[test]
fn settled_leftovers_lists_only_the_copies_that_hold_settings() {
    let config = config_with(vec![
        (CANONICAL, linked(keyboard([K380, 0, 0], bluetooth_only()))),
        (FIRST, leftover_with_binding(Action::Copy)),
        (SECOND, linked(keyboard([K380, 0, 0], bluetooth_only()))),
    ]);

    let settled = config.settled_leftovers(&stable(), &canonical());

    assert_eq!(settled.len(), 1, "got {settled:?}");
    assert_eq!(settled[0].key, FIRST);
    assert_eq!(settled[0].settings.bindings.len(), 1);
}

#[test]
fn settled_leftovers_is_empty_when_every_copy_is_bare() {
    let config = config_with(vec![
        (CANONICAL, linked(keyboard([K380, 0, 0], bluetooth_only()))),
        (FIRST, linked(keyboard([K380, 0, 0], bluetooth_only()))),
    ]);

    assert!(config.settled_leftovers(&stable(), &canonical()).is_empty());
}

#[test]
fn settled_leftovers_ignores_a_copy_that_is_not_bluetooth_only() {
    let usb = DeviceTransports {
        usb: true,
        ..DeviceTransports::default()
    };
    let mut usb_copy = linked(keyboard([K380, 0, 0], usb));
    usb_copy
        .bindings
        .insert(ButtonId::Back, Binding::Single(Action::Copy));
    let config = config_with(vec![(FIRST, usb_copy)]);

    assert!(config.settled_leftovers(&stable(), &canonical()).is_empty());
}

#[test]
fn a_merged_keyboard_has_no_settled_copies_left() {
    let mut config = config_with(vec![
        (CANONICAL, linked(keyboard([K380, 0, 0], bluetooth_only()))),
        (FIRST, leftover_with_binding(Action::Copy)),
    ]);
    let winner = LeftoverWinner::Leftover(FIRST.into());

    config
        .merge_leftovers(&stable(), &canonical(), &winner)
        .expect("the copy is a leftover");
    assert!(config.settled_leftovers(&stable(), &canonical()).is_empty());
}
