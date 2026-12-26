//! Gesture haptics: the gesture inspector's switch persists a per-device
//! choice and reloads the agent, which plays the taps. A mouse without a
//! haptic engine offers no switch.
use openlogi_core::config::GestureHaptics;

use super::fn_lock::drain;
use super::*;
use crate::services::ipc::Command;

/// The known mouse, with or without a `0x19b0` haptic engine.
fn mouse_state(haptic_feedback: bool) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let mut inventory = direct_inventory([0xa3, 0x93, 0xca, 0xe0]);
    inventory.paired[0]
        .capabilities
        .as_mut()
        .expect("the fixture mouse has capabilities")
        .haptic_feedback = haptic_feedback;
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[inventory],
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });
    drain(&mut receiver);
    (state, receiver)
}

fn only_a_reload(commands: &[Command]) -> bool {
    matches!(commands, [Command::ReloadConfig(_)])
}

#[test]
fn gesture_haptics_are_off_by_default_and_the_switch_saves_and_reloads_only() {
    let (mut state, mut receiver) = mouse_state(true);
    assert_eq!(state.current_gesture_haptics(), Some(GestureHaptics::Off));
    let key = state.current_record().expect("selected").device_key();

    let events = state.commit_gesture_haptics(GestureHaptics::Tap);
    // The bindings event repaints the mouse page, where the switch lives.
    assert_eq!(events, [StateEvent::BindingsChanged(key.clone())]);
    assert_eq!(
        state.config.gesture_haptics(KNOWN_MOUSE_KEY),
        GestureHaptics::Tap
    );
    assert_eq!(state.current_gesture_haptics(), Some(GestureHaptics::Tap));
    assert!(only_a_reload(&drain(&mut receiver)));

    assert_eq!(
        state.commit_gesture_haptics(GestureHaptics::Off),
        [StateEvent::BindingsChanged(key)]
    );
    assert_eq!(
        state.config.gesture_haptics(KNOWN_MOUSE_KEY),
        GestureHaptics::Off
    );
    assert!(only_a_reload(&drain(&mut receiver)));
}

#[test]
fn committing_the_current_choice_saves_and_reloads_nothing() {
    let (mut state, mut receiver) = mouse_state(true);
    let _ = state.commit_gesture_haptics(GestureHaptics::Off);
    assert!(drain(&mut receiver).is_empty());

    let _ = state.commit_gesture_haptics(GestureHaptics::Tap);
    drain(&mut receiver);
    let _ = state.commit_gesture_haptics(GestureHaptics::Tap);
    assert!(drain(&mut receiver).is_empty());
}

#[test]
fn a_mouse_without_a_haptic_engine_offers_no_switch() {
    let (state, _receiver) = mouse_state(false);
    assert_eq!(state.current_gesture_haptics(), None);
}
