use super::*;

#[test]
fn set_gesture_direction_upgrades_single_to_gesture() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::BrowserBack));
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_direction(ButtonId::Back, GestureDirection::Up, Action::Copy);
    });

    match cfg
        .device(&ConfigKey::legacy_model("2b042"))
        .bindings
        .get(&ButtonId::Back)
    {
        Some(Binding::Gesture(map)) => {
            assert_eq!(
                map.get(&GestureDirection::Click),
                Some(&Action::BrowserBack)
            );
            assert_eq!(map.get(&GestureDirection::Up), Some(&Action::Copy));
        }
        other => panic!("expected Gesture after upgrade, got {other:?}"),
    }
}

#[test]
fn set_gesture_direction_on_fresh_gesture_button_seeds_click() {
    // Binding one direction on a never-configured gesture button must still
    // persist a `Click`, so the click projection is the canonical default
    // rather than `Action::None` (which reads as a no-op press).
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_direction(ButtonId::GestureButton, GestureDirection::Up, Action::Copy);
    });

    match cfg
        .device(&ConfigKey::legacy_model("2b042"))
        .bindings
        .get(&ButtonId::GestureButton)
    {
        Some(Binding::Gesture(map)) => {
            assert_eq!(map.get(&GestureDirection::Up), Some(&Action::Copy));
            assert_eq!(
                map.get(&GestureDirection::Click),
                Some(&crate::binding::default_gesture_binding(
                    GestureDirection::Click
                )),
                "a fresh gesture button must seed a Click from its default"
            );
        }
        other => panic!("expected Gesture, got {other:?}"),
    }
}

#[test]
fn set_gesture_mode_seeds_a_fresh_button_with_full_directions() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_mode(ButtonId::GestureButton, true);
    });
    match cfg
        .device(&ConfigKey::legacy_model("2b042"))
        .bindings
        .get(&ButtonId::GestureButton)
    {
        Some(Binding::Gesture(map)) => {
            for dir in GestureDirection::ALL {
                assert_eq!(map.get(&dir), Some(&default_gesture_binding(dir)));
            }
        }
        other => panic!("expected full default gesture map, got {other:?}"),
    }

    // All five directions, not just a Click, so the GUI's shown defaults are
    // exactly what the runtime dispatches.
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_mode(ButtonId::Forward, true);
    });
    match cfg
        .device(&ConfigKey::legacy_model("2b042"))
        .bindings
        .get(&ButtonId::Forward)
    {
        Some(Binding::Gesture(map)) => {
            assert_eq!(
                map.get(&GestureDirection::Click),
                Some(&default_binding(ButtonId::Forward))
            );
            for dir in [
                GestureDirection::Up,
                GestureDirection::Down,
                GestureDirection::Left,
                GestureDirection::Right,
            ] {
                assert_eq!(map.get(&dir), Some(&default_gesture_binding(dir)));
            }
        }
        other => panic!("expected full gesture map for Forward, got {other:?}"),
    }
    assert!(
        cfg.device(&ConfigKey::legacy_model("2b042"))
            .is_gesture_mode(ButtonId::GestureButton)
    );
    assert!(
        cfg.device(&ConfigKey::legacy_model("2b042"))
            .is_gesture_mode(ButtonId::Forward)
    );
}

#[test]
fn gesture_state_roundtrips_through_shapes_without_the_owner_field() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_mode(ButtonId::Back, true);
    });
    cfg.edit_device(&ConfigKey::legacy_model("4082d"), |device| {
        device.set_gesture_mode(ButtonId::GestureButton, false);
    });

    let parsed = write_and_read(&cfg);
    assert!(
        parsed
            .device(&ConfigKey::legacy_model("2b042"))
            .is_gesture_mode(ButtonId::Back)
    );
    assert!(
        parsed
            .device(&ConfigKey::legacy_model("2b042"))
            .is_gesture_mode(ButtonId::GestureButton),
        "the dedicated button's default gesture mode is untouched by Back's promotion"
    );
    assert!(ButtonId::ALL.iter().all(|button| {
        !parsed
            .device(&ConfigKey::legacy_model("4082d"))
            .is_gesture_mode(*button)
    }));

    let body = toml::to_string_pretty(&cfg).expect("serialize");
    assert!(!body.contains("gesture_owner"), "got: {body}");
}

#[test]
fn invalid_gesture_owner_string_is_tolerated_not_fatal() {
    // A hand-edit typo in gesture_owner must NOT fail the whole-document parse
    // (which would revert every device's settings to defaults).
    let toml = "\
schema_version = 2

[devices.2b042]
gesture_owner = \"bogus\"

[devices.2b042.bindings]
Back = \"Copy\"
";
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    fs::write(&path, toml).expect("write");

    let cfg =
        Config::load_from_path(&path).expect("an invalid gesture_owner must not fail the load");
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model("2b042"))
            .bindings
            .get(&ButtonId::Back),
        Some(&Binding::Single(Action::Copy))
    );
    assert!(
        cfg.device(&ConfigKey::legacy_model("2b042"))
            .is_gesture_mode(ButtonId::GestureButton)
    );
}

#[test]
fn gesture_mode_is_per_button_and_not_exclusive() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_mode(ButtonId::MiddleClick, true);
    });

    assert!(
        cfg.device(&ConfigKey::legacy_model("2b042"))
            .is_gesture_mode(ButtonId::GestureButton)
    );
    assert!(
        cfg.device(&ConfigKey::legacy_model("2b042"))
            .is_gesture_mode(ButtonId::MiddleClick)
    );
}

#[test]
fn set_gesture_mode_on_keeps_click_and_seeds_directions() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::Copy));
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_mode(ButtonId::Back, true);
    });

    let bindings = &cfg.device(&ConfigKey::legacy_model("2b042")).bindings;
    let Some(Binding::Gesture(map)) = bindings.get(&ButtonId::Back) else {
        panic!(
            "expected a gesture binding, got {:?}",
            bindings.get(&ButtonId::Back)
        );
    };
    assert_eq!(map.get(&GestureDirection::Click), Some(&Action::Copy));
    for dir in [
        GestureDirection::Up,
        GestureDirection::Down,
        GestureDirection::Left,
        GestureDirection::Right,
    ] {
        assert_eq!(
            map.get(&dir),
            Some(&default_gesture_binding(dir)),
            "unseeded arm {dir:?}"
        );
    }
}

#[test]
fn set_gesture_mode_off_demotes_to_the_click_action() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_direction(
            ButtonId::GestureButton,
            GestureDirection::Click,
            Action::Paste,
        );
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_mode(ButtonId::GestureButton, false);
    });

    assert!(
        !cfg.device(&ConfigKey::legacy_model("2b042"))
            .is_gesture_mode(ButtonId::GestureButton)
    );
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model("2b042"))
            .bindings
            .get(&ButtonId::GestureButton),
        Some(&Binding::Single(Action::Paste))
    );
}

#[test]
fn set_gesture_mode_off_without_click_falls_back_to_the_default() {
    // A sparse hand-edited map with no Click must not demote to a dead
    // Single(None).
    let mut cfg = Config::default();
    let mut map = BTreeMap::new();
    map.insert(GestureDirection::Up, Action::Copy);
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Gesture(map));
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_mode(ButtonId::Back, false);
    });

    assert_eq!(
        cfg.device(&ConfigKey::legacy_model("2b042"))
            .bindings
            .get(&ButtonId::Back),
        Some(&Binding::Single(Action::MouseBack))
    );
}

#[test]
fn off_then_on_restores_customized_swipe_arms() {
    // Turning gesture mode off must not destroy the user's four customized
    // swipe arms: re-enabling restores the map exactly as it was — the
    // guarantee the owner-lock model gave via dormant maps.
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_mode(ButtonId::GestureButton, true);
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_direction(ButtonId::GestureButton, GestureDirection::Up, Action::Copy);
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_mode(ButtonId::GestureButton, false);
    });
    assert!(
        !cfg.device(&ConfigKey::legacy_model("2b042"))
            .is_gesture_mode(ButtonId::GestureButton)
    );

    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_mode(ButtonId::GestureButton, true);
    });
    match cfg
        .device(&ConfigKey::legacy_model("2b042"))
        .bindings
        .get(&ButtonId::GestureButton)
    {
        Some(Binding::Gesture(map)) => {
            assert_eq!(
                map.get(&GestureDirection::Up),
                Some(&Action::Copy),
                "the customized arm survives an off/on round trip"
            );
        }
        other => panic!("expected the restored gesture map, got {other:?}"),
    }
}

#[test]
fn re_promoting_a_genuine_single_keeps_it_as_click() {
    // A user's deliberate Single that happens to equal the button's
    // canonical default must not be mistaken for the pinned-off marker:
    // promoting keeps their action as the Click arm instead of resetting
    // the whole binding to the canonical default map.
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.bindings.insert(
            ButtonId::GestureButton,
            Binding::Single(default_binding(ButtonId::GestureButton)),
        );
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_mode(ButtonId::GestureButton, true);
    });
    match cfg
        .device(&ConfigKey::legacy_model("2b042"))
        .bindings
        .get(&ButtonId::GestureButton)
    {
        Some(Binding::Gesture(map)) => {
            assert_eq!(
                map.get(&GestureDirection::Click),
                Some(&default_binding(ButtonId::GestureButton)),
                "the user's explicit action stays as Click"
            );
        }
        other => panic!("expected a gesture binding, got {other:?}"),
    }
}

#[test]
fn disabled_gesture_maps_survive_a_save_load_cycle() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_direction(
            ButtonId::GestureButton,
            GestureDirection::Down,
            Action::Paste,
        );
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_mode(ButtonId::GestureButton, false);
    });

    let mut restored = write_and_read(&cfg);
    restored.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_gesture_mode(ButtonId::GestureButton, true);
    });
    match restored
        .device(&ConfigKey::legacy_model("2b042"))
        .bindings
        .get(&ButtonId::GestureButton)
    {
        Some(Binding::Gesture(map)) => {
            assert_eq!(map.get(&GestureDirection::Down), Some(&Action::Paste));
        }
        other => panic!("expected the persisted stash restored, got {other:?}"),
    }
}

/// A G button's stock function lives in its layout. Gesturing must keep it as
/// the click, and an off switch must hand it back rather than a dead button.
#[test]
fn a_g_button_gestures_with_its_stock_click_and_gets_it_back() {
    use crate::binding::G309_LIGHTSPEED;
    let layout = Some(&G309_LIGHTSPEED);
    let key = ConfigKey::legacy_model("1b03c");
    let mut cfg = Config::default();
    let click = |cfg: &Config| cfg.device(&key).bindings[&ButtonId::G6].click_action();

    cfg.edit_device(&key, |device| {
        device.set_gesture_mode_on(layout, ButtonId::G6, true);
    });
    assert!(cfg.device(&key).is_gesture_mode(ButtonId::G6));
    assert_eq!(click(&cfg), Action::CycleDpiPresets);

    cfg.edit_device(&key, |device| {
        device.set_gesture_mode_on(layout, ButtonId::G6, false);
    });
    assert!(!cfg.device(&key).is_gesture_mode(ButtonId::G6));
    assert_eq!(click(&cfg), Action::CycleDpiPresets);
    assert_eq!(
        cfg.device(&key).effective_onboard_memory(layout),
        None,
        "back to stock, so the mouse can have its own memory back"
    );
}
