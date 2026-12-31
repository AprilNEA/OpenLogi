use super::*;
use crate::binding::{LongPressBinding, WheelHoldBinding};

const KEY: &str = "2b042";

fn wheel_hold(click: Action) -> Binding {
    Binding::WheelHold(WheelHoldBinding::horizontal_scroll(click))
}

#[test]
fn no_button_holds_the_wheel_by_default() {
    let cfg = Config::default();
    for button in ButtonId::ALL {
        assert!(
            !cfg.device(&ConfigKey::legacy_model(KEY))
                .is_wheel_hold(button),
            "{button:?}"
        );
    }
}

#[test]
fn turning_wheel_hold_on_keeps_the_click_action() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model(KEY), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::Copy));
    });

    cfg.edit_device(&ConfigKey::legacy_model(KEY), |device| {
        device.set_wheel_hold(ButtonId::Back, true);
    });

    assert!(
        cfg.device(&ConfigKey::legacy_model(KEY))
            .is_wheel_hold(ButtonId::Back)
    );
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model(KEY))
            .bindings
            .get(&ButtonId::Back),
        Some(&wheel_hold(Action::Copy))
    );
}

#[test]
fn an_unbound_button_holds_the_wheel_with_its_default_click() {
    let mut cfg = Config::default();

    cfg.edit_device(&ConfigKey::legacy_model(KEY), |device| {
        device.set_wheel_hold(ButtonId::Forward, true);
    });

    assert_eq!(
        cfg.device(&ConfigKey::legacy_model(KEY))
            .bindings
            .get(&ButtonId::Forward),
        Some(&wheel_hold(default_binding(ButtonId::Forward)))
    );
}

#[test]
fn turning_wheel_hold_off_keeps_the_click_as_a_single_action() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model(KEY), |device| {
        device
            .bindings
            .insert(ButtonId::Back, wheel_hold(Action::Paste));
    });

    cfg.edit_device(&ConfigKey::legacy_model(KEY), |device| {
        device.set_wheel_hold(ButtonId::Back, false);
    });

    assert!(
        !cfg.device(&ConfigKey::legacy_model(KEY))
            .is_wheel_hold(ButtonId::Back)
    );
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model(KEY))
            .bindings
            .get(&ButtonId::Back),
        Some(&Binding::Single(Action::Paste))
    );
}

#[test]
fn turning_wheel_hold_off_leaves_a_button_without_it_untouched() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model(KEY), |device| {
        device.bindings.insert(
            ButtonId::Back,
            Binding::LongPress(LongPressBinding::new(Action::Copy, Action::Paste)),
        );
    });

    cfg.edit_device(&ConfigKey::legacy_model(KEY), |device| {
        device.set_wheel_hold(ButtonId::Back, false);
    });
    cfg.edit_device(&ConfigKey::legacy_model("absent"), |device| {
        device.set_wheel_hold(ButtonId::Back, false);
    });

    assert_eq!(
        cfg.device(&ConfigKey::legacy_model(KEY))
            .bindings
            .get(&ButtonId::Back),
        Some(&Binding::LongPress(LongPressBinding::new(
            Action::Copy,
            Action::Paste
        )))
    );
    assert!(!cfg.devices.contains_key("absent"));
}

#[test]
fn a_long_press_keeps_its_short_action_as_the_click() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model(KEY), |device| {
        device.bindings.insert(
            ButtonId::Back,
            Binding::LongPress(LongPressBinding::new(Action::Copy, Action::Paste)),
        );
    });

    cfg.edit_device(&ConfigKey::legacy_model(KEY), |device| {
        device.set_wheel_hold(ButtonId::Back, true);
    });

    assert_eq!(
        cfg.device(&ConfigKey::legacy_model(KEY))
            .bindings
            .get(&ButtonId::Back),
        Some(&wheel_hold(Action::Copy))
    );
}

#[test]
fn wheel_hold_takes_a_button_out_of_gesture_mode_and_keeps_its_arms() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model(KEY), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::Paste));
    });
    cfg.edit_device(&ConfigKey::legacy_model(KEY), |device| {
        device.set_gesture_direction(ButtonId::Back, GestureDirection::Up, Action::Copy);
    });
    assert!(
        cfg.device(&ConfigKey::legacy_model(KEY))
            .is_gesture_mode(ButtonId::Back)
    );

    cfg.edit_device(&ConfigKey::legacy_model(KEY), |device| {
        device.set_wheel_hold(ButtonId::Back, true);
    });

    assert!(
        !cfg.device(&ConfigKey::legacy_model(KEY))
            .is_gesture_mode(ButtonId::Back)
    );
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model(KEY))
            .bindings
            .get(&ButtonId::Back),
        Some(&wheel_hold(Action::Paste)),
        "the gesture map's Click becomes the press"
    );

    cfg.edit_device(&ConfigKey::legacy_model(KEY), |device| {
        device.set_gesture_mode(ButtonId::Back, true);
    });

    assert!(
        !cfg.device(&ConfigKey::legacy_model(KEY))
            .is_wheel_hold(ButtonId::Back)
    );
    match cfg
        .device(&ConfigKey::legacy_model(KEY))
        .bindings
        .get(&ButtonId::Back)
    {
        Some(Binding::Gesture(map)) => {
            assert_eq!(map.get(&GestureDirection::Up), Some(&Action::Copy));
            assert_eq!(map.get(&GestureDirection::Click), Some(&Action::Paste));
        }
        other => panic!("expected the stashed gesture map back, got {other:?}"),
    }
}

#[test]
fn only_back_and_forward_hold_the_wheel() {
    let eligible: Vec<ButtonId> = ButtonId::ALL
        .into_iter()
        .filter(|button| button.supports_wheel_hold())
        .collect();
    assert_eq!(eligible, [ButtonId::Back, ButtonId::Forward]);
    assert!(!ButtonId::control(0x00c3).supports_wheel_hold());

    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model(KEY), |device| {
        device
            .bindings
            .insert(ButtonId::MiddleClick, Binding::Single(Action::Copy));
    });
    for button in ButtonId::ALL
        .into_iter()
        .filter(|button| !button.supports_wheel_hold())
    {
        cfg.edit_device(&ConfigKey::legacy_model(KEY), |device| {
            device.set_wheel_hold(button, true);
        });
        assert!(
            !cfg.device(&ConfigKey::legacy_model(KEY))
                .is_wheel_hold(button),
            "{button:?}"
        );
    }
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model(KEY))
            .bindings
            .get(&ButtonId::MiddleClick),
        Some(&Binding::Single(Action::Copy))
    );
}
