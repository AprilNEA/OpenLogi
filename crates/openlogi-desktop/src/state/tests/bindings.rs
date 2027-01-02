//! Button, thumb-wheel, gesture and Actions Ring edits, global and per-app.

use super::*;
use crate::state::BindingLayer;
use openlogi_core::binding::LongPressBinding;

#[test]
fn picking_a_short_action_preserves_the_long_press_binding() {
    use openlogi_core::config::ConfigFile;

    for button in [
        ButtonId::Back,
        ButtonId::Forward,
        ButtonId::DpiToggle,
        ButtonId::HapticPanel,
        ButtonId::GestureButton,
        ButtonId::MiddleClick,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
        let (mut config, mut file) = ConfigFile::load_from_path(&path).unwrap();
        config.edit_device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY), |device| {
            device.bindings.insert(
                button,
                Binding::LongPress(LongPressBinding::new(Action::Copy, Action::MissionControl)),
            );
        });
        file.save(&config).unwrap();
        let resolver = AssetResolver::new();
        let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut state = AppState::new(Sources {
            inventories: &[direct_inventory([0xa3, 0x93, 0xca, 0xe0].into())],
            persistence: ConfigPersistence::UserFile(file),
            ..Sources::in_memory(config, &resolver, commands)
        });
        super::fn_lock::drain(&mut receiver);

        for action in [Action::Screenshot, Action::None] {
            let events = state.commit_binding(button, action.clone());

            let expected = Binding::LongPress(LongPressBinding::new(
                action.clone(),
                Action::MissionControl,
            ));
            assert_eq!(
                state
                    .config
                    .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
                    .bindings
                    .get(&button),
                Some(&expected),
                "editing {button:?}'s short action must retain its long action"
            );
            assert_eq!(state.button_bindings()[&button], action);
            assert_eq!(
                Config::load_from_path(&path)
                    .unwrap()
                    .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
                    .bindings
                    .get(&button),
                Some(&expected)
            );
            assert_eq!(
                events,
                [StateEvent::BindingsChanged(ConfigKey::legacy_model(
                    KNOWN_MOUSE_KEY
                ))]
            );
            let commands = super::fn_lock::drain(&mut receiver);
            assert!(matches!(
                commands.as_slice(),
                [crate::services::ipc::Command::ReloadConfig(_)]
            ));
        }
    }
}

#[test]
fn per_app_action_edits_leave_the_global_long_press_intact() {
    let mut config = Config::default();
    let binding = Binding::LongPress(LongPressBinding::new(Action::Copy, Action::MissionControl));
    config.edit_device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY), |device| {
        device
            .bindings
            .insert(ButtonId::HapticPanel, binding.clone());
    });
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        inventories: &[direct_inventory([0xa3, 0x93, 0xca, 0xe0].into())],
        ..Sources::in_memory(config, &resolver, commands)
    });
    let _ = state.set_editing_app(Some("com.apple.Safari".into()));

    let _ = state.commit_binding(ButtonId::HapticPanel, Action::Paste);

    assert_eq!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .bindings
            .get(&ButtonId::HapticPanel),
        Some(&binding)
    );
    assert_eq!(
        state.button_bindings()[&ButtonId::HapticPanel],
        Action::Paste
    );
    let _ = state.clear_app_binding(ButtonId::HapticPanel);
    assert_eq!(
        state.button_bindings()[&ButtonId::HapticPanel],
        Action::Copy
    );
    assert_eq!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .bindings
            .get(&ButtonId::HapticPanel),
        Some(&binding)
    );
}

#[test]
fn failed_short_action_save_restores_both_long_press_actions() {
    let mut config = Config::default();
    let binding = Binding::LongPress(LongPressBinding::new(Action::Copy, Action::MissionControl));
    config.edit_device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY), |device| {
        device
            .bindings
            .insert(ButtonId::HapticPanel, binding.clone());
    });
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        inventories: &[direct_inventory([0xa3, 0x93, 0xca, 0xe0].into())],
        persistence: ConfigPersistence::ReadOnly("read-only".into()),
        ..Sources::in_memory(config, &resolver, commands)
    });
    super::fn_lock::drain(&mut receiver);

    let _ = state.commit_binding(ButtonId::HapticPanel, Action::Paste);

    assert_eq!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .bindings
            .get(&ButtonId::HapticPanel),
        Some(&binding)
    );
    assert_eq!(
        state.button_bindings()[&ButtonId::HapticPanel],
        Action::Copy
    );
    assert_eq!(state.config_issue(), Some("read-only"));
    assert!(
        receiver.try_recv().is_err(),
        "a failed save must not reload the agent"
    );
}

#[test]
fn thumbwheel_pair_updates_both_memory_and_config_entries() {
    let mut bindings = std::collections::BTreeMap::new();
    let mut config = Config::default();
    let key = "2b034";

    assert!(apply_thumbwheel_pair(
        &mut bindings,
        &mut config,
        Some(&ConfigKey::legacy_model(key)),
        None,
        ThumbwheelPreset::Volume.pair(),
    ));
    assert_eq!(
        bindings.get(&ButtonId::ThumbwheelScrollDown),
        Some(&Action::VolumeDown)
    );
    assert_eq!(
        bindings.get(&ButtonId::ThumbwheelScrollUp),
        Some(&Action::VolumeUp)
    );
    let persisted = &config.device(&ConfigKey::legacy_model(key)).bindings;
    assert_eq!(
        persisted.get(&ButtonId::ThumbwheelScrollDown),
        Some(&Binding::Single(Action::VolumeDown))
    );
    assert_eq!(
        persisted.get(&ButtonId::ThumbwheelScrollUp),
        Some(&Binding::Single(Action::VolumeUp))
    );
}

#[test]
fn transient_thumbwheel_pair_stays_in_memory_without_persistence() {
    let mut bindings = std::collections::BTreeMap::new();
    let mut config = Config::default();

    assert!(!apply_thumbwheel_pair(
        &mut bindings,
        &mut config,
        None,
        None,
        ThumbwheelPreset::CycleDpi.pair(),
    ));
    assert_eq!(bindings.len(), 2);
    assert!(
        config
            .device(&ConfigKey::legacy_model("missing"))
            .bindings
            .is_empty()
    );
}

fn state_editing(app: &str) -> AppState {
    let mut state = state_with_a_known_mouse();
    let _ = state.set_editing_app(Some(app.into()));
    assert_eq!(state.editing_app(), Some(&app.into()), "scope did not take");
    state
}

#[test]
fn a_binding_committed_in_a_per_app_profile_leaves_the_global_one_alone() {
    let mut state = state_editing("com.apple.Safari");
    let _ = state.commit_binding(ButtonId::Back, Action::Undo);

    assert_eq!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .per_app_overrides(&"com.apple.Safari".into()),
        Some(&BTreeMap::from([(
            ButtonId::Back,
            Binding::Single(Action::Undo)
        )]))
    );
    assert!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .bindings
            .is_empty(),
        "the device's global bindings must be untouched"
    );
}

fn ring_action(action: Action) -> RingAction {
    RingAction::new(action).expect("test action must be valid in the Actions Ring")
}

#[test]
fn an_unsaved_action_ring_profile_inherits_default_until_its_first_edit() {
    let mut state = state_with_a_known_mouse();
    let inherited = state.current_action_ring_layout();

    let _ = state.set_editing_action_ring_app(Some("com.apple.Safari".into()));

    assert_eq!(state.current_action_ring_layout(), inherited);
    assert!(
        state.current_action_ring().per_app.is_empty(),
        "selecting an application must not persist an unchanged layout"
    );

    let _ = state.commit_action_ring_slot(ActionRingSlot::Top, Some(ring_action(Action::NewTab)));

    let ring = state.current_action_ring();
    let safari = ring
        .per_app
        .get("com.apple.Safari")
        .expect("the first edit creates the application layout");
    assert_eq!(
        ring.default, inherited,
        "the default layout stays unchanged"
    );
    assert_eq!(safari.slots[&ActionRingSlot::Top].action(), &Action::NewTab);
    assert_eq!(
        safari.slots[&ActionRingSlot::Bottom],
        inherited.slots[&ActionRingSlot::Bottom],
        "the application profile starts as a complete copy of Default"
    );
}

#[test]
fn an_action_ring_icon_edit_targets_the_open_application_layout() {
    let mut state = state_with_a_known_mouse();
    let _ = state.set_editing_action_ring_app(Some("com.apple.Safari".into()));

    let _ = state.commit_action_ring_icon(ActionRingSlot::Top, Some(ActionRingIcon::Keyboard));

    let ring = state.current_action_ring();
    assert_eq!(ring.default.slots[&ActionRingSlot::Top].custom_icon(), None);
    assert_eq!(
        ring.per_app["com.apple.Safari"].slots[&ActionRingSlot::Top].custom_icon(),
        Some(ActionRingIcon::Keyboard)
    );
}

#[test]
fn removing_an_action_ring_profile_leaves_button_overrides_untouched() {
    let mut state = state_with_a_known_mouse();
    let _ = state.set_editing_app(Some("com.apple.Safari".into()));
    let _ = state.commit_binding(ButtonId::Back, Action::Undo);
    let _ = state.set_editing_action_ring_app(Some("com.apple.Safari".into()));
    let _ = state.commit_action_ring_slot(ActionRingSlot::Top, Some(ring_action(Action::NewTab)));

    let _ = state.remove_action_ring_profile(
        &ConfigKey::legacy_model(KNOWN_MOUSE_KEY),
        &"com.apple.Safari".into(),
    );

    assert_eq!(state.editing_action_ring_app(), None);
    assert!(state.current_action_ring().per_app.is_empty());
    assert_eq!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .per_app_overrides(&"com.apple.Safari".into()),
        Some(&BTreeMap::from([(
            ButtonId::Back,
            Binding::Single(Action::Undo)
        )]))
    );
    assert_eq!(
        state.editing_app(),
        Some(&"com.apple.Safari".into()),
        "the Buttons editor keeps its independent scope"
    );
}

#[test]
fn clearing_an_override_falls_back_to_the_global_binding() {
    let mut state = state_with_a_known_mouse();
    let _ = state.commit_binding(ButtonId::Back, Action::Copy);
    let _ = state.set_editing_app(Some("com.apple.Safari".into()));
    let _ = state.commit_binding(ButtonId::Back, Action::Undo);
    assert_eq!(
        state.button_bindings().get(&ButtonId::Back),
        Some(&Action::Undo)
    );

    let _ = state.clear_app_binding(ButtonId::Back);

    assert_eq!(
        state.button_bindings().get(&ButtonId::Back),
        Some(&Action::Copy),
        "the panel falls back to what the default profile binds"
    );
    assert!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .per_app_overrides(&"com.apple.Safari".into())
            .is_none(),
        "an emptied profile is pruned, not left behind"
    );
}

#[test]
fn clearing_a_thumbwheel_override_drops_both_directions() {
    let mut state = state_with_a_known_mouse();
    let _ = state.commit_thumbwheel_preset(ThumbwheelPreset::Volume);
    let _ = state.set_editing_app(Some("com.apple.Safari".into()));
    let _ = state.commit_thumbwheel_preset(ThumbwheelPreset::CycleDpi);

    let _ = state.clear_app_thumbwheel();

    assert_eq!(
        state.button_bindings().get(&ButtonId::ThumbwheelScrollDown),
        Some(&Action::VolumeDown)
    );
    assert_eq!(
        state.button_bindings().get(&ButtonId::ThumbwheelScrollUp),
        Some(&Action::VolumeUp)
    );
    assert!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .per_app_overrides(&"com.apple.Safari".into())
            .is_none(),
        "both halves must be cleared so the empty profile is pruned"
    );
}

#[test]
fn app_gesture_edits_preserve_global_and_reset_to_inheritance() {
    let mut state = state_with_a_known_mouse();
    let global = state.gesture_bindings().clone();
    let _ = state.set_editing_app(Some("com.apple.Safari".into()));
    let _ = state.commit_gesture_mode(ButtonId::DpiToggle, true);
    let _ = state.commit_gesture_binding(ButtonId::DpiToggle, GestureDirection::Up, Action::Copy);
    let custom = state.gesture_bindings()[&ButtonId::DpiToggle].clone();
    assert_eq!(custom[&GestureDirection::Up], Action::Copy);
    assert_eq!(
        state
            .editing_app_overrides()
            .unwrap()
            .get(&ButtonId::DpiToggle),
        Some(&Binding::Gesture(custom.clone()))
    );
    let _ = state.set_editing_app(None);
    assert_eq!(state.gesture_bindings(), &global);

    let _ = state.set_editing_app(Some("com.apple.Safari".into()));
    let _ = state.commit_gesture_mode(ButtonId::DpiToggle, false);
    assert!(!state.gesture_bindings().contains_key(&ButtonId::DpiToggle));
    let _ = state.commit_gesture_mode(ButtonId::DpiToggle, true);
    assert_eq!(state.gesture_bindings()[&ButtonId::DpiToggle], custom);
    let _ = state.commit_gesture_mode(ButtonId::DpiToggle, false);
    let _ = state.clear_app_binding(ButtonId::DpiToggle);
    assert_eq!(state.gesture_bindings(), &global);
    assert!(state.editing_app_overrides().is_none());
    assert!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .per_app_disabled_gestures
            .is_empty()
    );
}

#[test]
fn app_direction_edit_snapshots_inherited_map_and_other_apps_remain_unchanged() {
    let mut state = state_with_a_known_mouse();
    let _ =
        state.commit_gesture_binding(ButtonId::GestureButton, GestureDirection::Up, Action::Copy);
    let global = state.gesture_bindings().clone();
    let _ = state.set_editing_app(Some("com.apple.Safari".into()));
    let _ = state.commit_gesture_binding(
        ButtonId::GestureButton,
        GestureDirection::Click,
        Action::Paste,
    );
    let custom = state.gesture_bindings()[&ButtonId::GestureButton].clone();
    assert_eq!(custom[&GestureDirection::Up], Action::Copy);
    assert_eq!(custom[&GestureDirection::Click], Action::Paste);
    let _ = state.set_editing_app(Some("com.example.Other".into()));
    assert_eq!(state.gesture_bindings(), &global);
    let _ = state.set_editing_app(None);
    assert_eq!(state.gesture_bindings(), &global);

    let key = ConfigKey::legacy_model(KNOWN_MOUSE_KEY);
    let _ = state.set_editing_app(Some("com.apple.Safari".into()));
    let _ = state.remove_all_app_profiles(&key, &"com.apple.Safari".into());
    assert!(state.config.device(&key).per_app_bindings.is_empty());
    assert_eq!(state.gesture_bindings(), &global);
}

/// The G-Shift layer holds single actions, so a gesture edit arriving while it is
/// open must not reach the default profile's gestures.
#[test]
fn gesture_edits_in_the_gshift_layer_leave_the_default_profile_alone() {
    let mut state = state_with_a_known_mouse();
    let key = ConfigKey::legacy_model(KNOWN_MOUSE_KEY);
    let _ = state.commit_gesture_mode(ButtonId::Back, true);
    let _ = state.set_binding_layer(BindingLayer::GShift);
    assert_eq!(state.binding_layer(), BindingLayer::GShift);
    let before = state.config.device(&key).clone();

    let _ = state.commit_gesture_mode(ButtonId::Back, false);
    let _ = state.commit_gesture_mode(ButtonId::MiddleClick, true);
    let _ = state.commit_gesture_binding(ButtonId::Back, GestureDirection::Up, Action::Paste);

    assert_eq!(state.config.device(&key), &before);
}

#[test]
fn a_gesture_button_stays_one_when_the_scope_returns_to_the_default_profile() {
    let mut state = state_with_a_known_mouse();
    let _ = state.commit_gesture_mode(ButtonId::DpiToggle, true);
    let global = state.gesture_bindings().clone();
    assert!(global.contains_key(&ButtonId::DpiToggle));

    let _ = state.set_editing_app(Some("com.apple.Safari".into()));
    assert_eq!(
        state.gesture_bindings(),
        &global,
        "the inspector cache keeps inherited gestures while app edits stay scoped"
    );

    let _ = state.set_editing_app(None);
    assert_eq!(state.gesture_bindings(), &global);
}

#[test]
fn dpi_gesture_enablement_requires_measured_support_but_preserves_stored_maps() {
    for capabilities in [
        None,
        Some(Capabilities::presumed_from_kind(DeviceKind::Mouse)),
    ] {
        let mut state = state_with_a_known_mouse();
        let _ = state.commit_binding(ButtonId::DpiToggle, Action::Paste);
        state.devices.records[0].capabilities = capabilities;
        let _ = state.commit_gesture_mode(ButtonId::DpiToggle, true);
        assert!(
            !state
                .config
                .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
                .is_gesture_mode(ButtonId::DpiToggle)
        );
        assert_eq!(
            state.button_bindings().get(&ButtonId::DpiToggle),
            Some(&Action::Paste)
        );

        // A stored map survives a missing/negative capability snapshot.
        state.config.edit(|config| {
            config.edit_device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY), |device| {
                device.set_gesture_mode(ButtonId::DpiToggle, true);
            });
        });
        let _ =
            state.commit_gesture_binding(ButtonId::DpiToggle, GestureDirection::Up, Action::Copy);
        assert_eq!(
            state.gesture_bindings()[&ButtonId::DpiToggle][&GestureDirection::Up],
            Action::Copy
        );
        let _ = state.commit_gesture_mode(ButtonId::DpiToggle, false);
        assert!(
            !state
                .config
                .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
                .is_gesture_mode(ButtonId::DpiToggle)
        );
        let _ = state.commit_gesture_mode(ButtonId::DpiToggle, true);
        assert!(
            !state
                .config
                .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
                .is_gesture_mode(ButtonId::DpiToggle)
        );
    }
}

#[test]
fn unsupported_controls_cannot_enter_gesture_mode_through_the_ui_state() {
    let mut state = state_with_a_known_mouse();

    for button in [
        ButtonId::LeftClick,
        ButtonId::RightClick,
        ButtonId::WheelTiltLeft,
        ButtonId::WheelTiltRight,
        ButtonId::Thumbwheel,
        ButtonId::ThumbwheelScrollUp,
        ButtonId::ThumbwheelScrollDown,
    ] {
        let _ = state.commit_gesture_mode(button, true);
        assert!(
            !state
                .config
                .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
                .is_gesture_mode(button),
            "unsupported control {button:?} entered gesture mode"
        );
    }
}

#[test]
fn middle_click_can_enter_gesture_mode_from_a_fresh_binding() {
    let mut state = state_with_a_known_mouse();

    let _ = state.commit_gesture_mode(ButtonId::MiddleClick, true);

    assert!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .is_gesture_mode(ButtonId::MiddleClick)
    );
    assert_eq!(
        state
            .gesture_bindings()
            .get(&ButtonId::MiddleClick)
            .and_then(|map| map.get(&GestureDirection::Click)),
        Some(&Action::MiddleClick),
        "a tap must retain native middle-click behavior"
    );
}

#[test]
fn middle_click_gesture_can_be_edited_disabled_and_reenabled() {
    let middle = BTreeMap::from([
        (GestureDirection::Click, Action::MiddleClick),
        (GestureDirection::Up, Action::Copy),
    ]);
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY), |device| {
        device
            .bindings
            .insert(ButtonId::MiddleClick, Binding::Gesture(middle.clone()));
    });
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        inventories: &[direct_inventory([0xa3, 0x93, 0xca, 0xe0].into())],
        ..Sources::in_memory(config, &resolver, commands)
    });

    assert_eq!(
        state.gesture_bindings().get(&ButtonId::MiddleClick),
        Some(&middle),
        "the inspector must expose the persisted directions"
    );

    let _ =
        state.commit_gesture_binding(ButtonId::MiddleClick, GestureDirection::Down, Action::Paste);
    assert_eq!(
        state
            .gesture_bindings()
            .get(&ButtonId::MiddleClick)
            .and_then(|map| map.get(&GestureDirection::Down)),
        Some(&Action::Paste),
        "an existing Middle Click gesture must remain editable"
    );

    let _ = state.commit_gesture_mode(ButtonId::MiddleClick, false);
    assert!(
        !state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .is_gesture_mode(ButtonId::MiddleClick)
    );
    assert!(
        !state
            .gesture_bindings()
            .contains_key(&ButtonId::MiddleClick)
    );

    let _ = state.commit_gesture_mode(ButtonId::MiddleClick, true);
    assert!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .is_gesture_mode(ButtonId::MiddleClick)
    );
    assert_eq!(
        state
            .gesture_bindings()
            .get(&ButtonId::MiddleClick)
            .and_then(|map| map.get(&GestureDirection::Down)),
        Some(&Action::Paste),
        "re-enabling must restore the edited directions"
    );
}

#[test]
fn gesture_maps_cover_every_gesture_mode_button() {
    use openlogi_core::binding::{ButtonId, GestureDirection};

    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_identity(DeviceIdentity {
            display_name: "MX Master 4".to_string(),
            kind: DeviceKind::Mouse,
            capabilities: Capabilities::presumed_from_kind(DeviceKind::Mouse),
            light_capabilities: None,
            model_info: None,
            codename: None,
            driver_id: None,
            registry_model_id: None,
        });
    });
    config.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_mode(ButtonId::Back, true);
    });
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources::in_memory(config, &AssetResolver::new(), commands));

    let maps = state.gesture_bindings();
    let dedicated = maps
        .get(&ButtonId::GestureButton)
        .expect("the dedicated button's default gesture mode must be shown");
    assert!(
        dedicated.contains_key(&GestureDirection::Up),
        "HID++ maps are shown seeded, matching watcher dispatch"
    );
    assert!(
        maps.contains_key(&ButtonId::Back),
        "a promoted OS-hook button gets its own menu simultaneously"
    );
}
