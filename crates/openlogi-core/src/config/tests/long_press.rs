//! Long-press mode as a per-button shape: what switching it keeps, and the
//! buttons it applies to.
use super::*;
use crate::binding::{LongPressBinding, WheelHoldBinding};

const KEY: &str = "2b042";

fn long_press(press: Action, hold: Action) -> Binding {
    Binding::LongPress(LongPressBinding::new(press, hold))
}

#[test]
fn no_button_has_a_hold_action_by_default() {
    let cfg = Config::default();
    for button in ButtonId::ALL {
        assert_eq!(cfg.long_press_action(KEY, button), None, "{button:?}");
    }
}

#[test]
fn a_hold_action_keeps_the_press_action() {
    let mut cfg = Config::default();
    cfg.set_binding(
        KEY,
        ButtonId::MiddleClick,
        Binding::Single(Action::CustomShortcut("Ctrl+Home".parse().expect("chord"))),
    );

    cfg.set_long_press(KEY, ButtonId::MiddleClick, Some(Action::Paste));

    assert_eq!(
        cfg.long_press_action(KEY, ButtonId::MiddleClick),
        Some(&Action::Paste)
    );
    assert_eq!(
        cfg.stored_bindings(KEY).get(&ButtonId::MiddleClick),
        Some(&long_press(
            Action::CustomShortcut("Ctrl+Home".parse().expect("chord")),
            Action::Paste
        ))
    );
}

#[test]
fn an_unbound_button_holds_with_its_default_press() {
    let mut cfg = Config::default();

    cfg.set_long_press(KEY, ButtonId::Forward, Some(Action::None));

    assert_eq!(
        cfg.stored_bindings(KEY).get(&ButtonId::Forward),
        Some(&long_press(
            default_binding(ButtonId::Forward),
            Action::None
        ))
    );
}

#[test]
fn a_new_hold_action_replaces_the_old_one() {
    let mut cfg = Config::default();
    cfg.set_binding(KEY, ButtonId::Back, long_press(Action::Copy, Action::None));

    cfg.set_long_press(KEY, ButtonId::Back, Some(Action::Paste));

    assert_eq!(
        cfg.stored_bindings(KEY).get(&ButtonId::Back),
        Some(&long_press(Action::Copy, Action::Paste))
    );
}

#[test]
fn taking_the_hold_action_away_keeps_the_press_as_a_single_action() {
    let mut cfg = Config::default();
    cfg.set_binding(KEY, ButtonId::Back, long_press(Action::Copy, Action::Paste));

    cfg.set_long_press(KEY, ButtonId::Back, None);

    assert_eq!(cfg.long_press_action(KEY, ButtonId::Back), None);
    assert_eq!(
        cfg.stored_bindings(KEY).get(&ButtonId::Back),
        Some(&Binding::Single(Action::Copy))
    );
}

#[test]
fn taking_it_away_leaves_a_button_without_one_untouched() {
    let mut cfg = Config::default();
    let wheel_hold = Binding::WheelHold(WheelHoldBinding::horizontal_scroll(Action::Copy));
    cfg.set_binding(KEY, ButtonId::Back, wheel_hold.clone());

    cfg.set_long_press(KEY, ButtonId::Back, None);
    cfg.set_long_press("absent", ButtonId::Back, None);

    assert_eq!(
        cfg.stored_bindings(KEY).get(&ButtonId::Back),
        Some(&wheel_hold)
    );
    assert!(!cfg.devices.contains_key("absent"));
}

#[test]
fn a_hold_action_ends_wheel_hold_and_keeps_its_click() {
    let mut cfg = Config::default();
    cfg.set_binding(
        KEY,
        ButtonId::Back,
        Binding::WheelHold(WheelHoldBinding::horizontal_scroll(Action::Copy)),
    );

    cfg.set_long_press(KEY, ButtonId::Back, Some(Action::Paste));

    assert!(!cfg.is_wheel_hold(KEY, ButtonId::Back));
    assert_eq!(
        cfg.stored_bindings(KEY).get(&ButtonId::Back),
        Some(&long_press(Action::Copy, Action::Paste))
    );
}

#[test]
fn a_hold_action_takes_a_button_out_of_gesture_mode_and_keeps_its_arms() {
    let mut cfg = Config::default();
    cfg.set_binding(KEY, ButtonId::Back, Binding::Single(Action::Copy));
    cfg.set_gesture_direction(KEY, ButtonId::Back, GestureDirection::Up, Action::Paste);
    assert!(cfg.is_gesture_mode(KEY, ButtonId::Back));

    cfg.set_long_press(KEY, ButtonId::Back, Some(Action::Undo));

    assert!(!cfg.is_gesture_mode(KEY, ButtonId::Back));
    assert_eq!(
        cfg.stored_bindings(KEY).get(&ButtonId::Back),
        Some(&long_press(Action::Copy, Action::Undo)),
        "the gesture map's Click becomes the press"
    );

    cfg.set_gesture_mode(KEY, ButtonId::Back, true);

    match cfg.stored_bindings(KEY).get(&ButtonId::Back) {
        Some(Binding::Gesture(map)) => {
            assert_eq!(map.get(&GestureDirection::Up), Some(&Action::Paste));
        }
        other => panic!("expected the stashed gesture map back, got {other:?}"),
    }
}

#[test]
fn an_untouched_gesture_button_keeps_its_default_click_as_the_press() {
    let mut cfg = Config::default();
    assert!(cfg.is_gesture_mode(KEY, ButtonId::GestureButton));

    cfg.set_long_press(KEY, ButtonId::GestureButton, Some(Action::Paste));

    assert!(!cfg.is_gesture_mode(KEY, ButtonId::GestureButton));
    assert_eq!(
        cfg.stored_bindings(KEY).get(&ButtonId::GestureButton),
        Some(&long_press(
            default_gesture_binding(GestureDirection::Click),
            Action::Paste
        ))
    );
}

#[test]
fn a_press_that_lasts_while_held_takes_no_hold_action() {
    for held in [Action::DpiShift, Action::GShift] {
        let mut cfg = Config::default();
        cfg.set_binding(KEY, ButtonId::Forward, Binding::Single(held.clone()));

        cfg.set_long_press(KEY, ButtonId::Forward, Some(Action::Paste));

        assert_eq!(
            cfg.stored_bindings(KEY).get(&ButtonId::Forward),
            Some(&Binding::Single(held.clone())),
            "{held:?}"
        );
        assert!(!LongPressBinding::takes_press(&held));
    }
    assert!(LongPressBinding::takes_press(&Action::Copy));
}

#[test]
fn only_held_remappable_buttons_take_a_hold_action() {
    let eligible: Vec<ButtonId> = ButtonId::ALL
        .into_iter()
        .filter(|button| button.supports_long_press())
        .collect();
    assert_eq!(
        eligible,
        [
            ButtonId::MiddleClick,
            ButtonId::Back,
            ButtonId::Forward,
            ButtonId::DpiToggle,
            ButtonId::GestureButton,
            ButtonId::HapticPanel,
        ]
    );

    let mut cfg = Config::default();
    for button in ButtonId::ALL
        .into_iter()
        .filter(|button| !button.supports_long_press())
    {
        cfg.set_long_press(KEY, button, Some(Action::Paste));
        assert_eq!(cfg.long_press_action(KEY, button), None, "{button:?}");
    }
}
