//! Long press: the inspector's switch and hold card persist a binding shape
//! and reload the agent; the press keeps its action, and the hold action
//! lives only in the global profile.
use openlogi_core::binding::{Binding, LongPressBinding};

use super::fn_lock::drain;
use super::*;
use crate::services::ipc::Command;

fn mouse_state() -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[direct_inventory([0xa3, 0x93, 0xca, 0xe0])],
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });
    drain(&mut receiver);
    (state, receiver)
}

fn stored(state: &AppState, button: ButtonId) -> Option<Binding> {
    state
        .config
        .stored_bindings(KNOWN_MOUSE_KEY)
        .get(&button)
        .cloned()
}

fn long_press(press: Action, hold: Action) -> Binding {
    Binding::LongPress(LongPressBinding::new(press, hold))
}

#[test]
fn a_hold_action_keeps_the_press_saves_and_reloads() {
    let (mut state, mut receiver) = mouse_state();
    let _ = state.commit_binding(ButtonId::MiddleClick, Action::Copy);
    drain(&mut receiver);
    let key = state.current_record().expect("selected").device_key();

    let events = state.commit_long_press(ButtonId::MiddleClick, Some(Action::Paste));

    assert_eq!(events, [StateEvent::BindingsChanged(key)]);
    assert_eq!(
        state.long_press_actions().get(&ButtonId::MiddleClick),
        Some(&Action::Paste)
    );
    assert_eq!(
        stored(&state, ButtonId::MiddleClick),
        Some(long_press(Action::Copy, Action::Paste))
    );
    assert_eq!(
        state.button_bindings()[&ButtonId::MiddleClick],
        Action::Copy
    );
    let commands = drain(&mut receiver);
    assert!(
        matches!(commands.as_slice(), [Command::ReloadConfig(_)]),
        "only a reload reaches the agent, got {} commands",
        commands.len()
    );
}

#[test]
fn picking_a_press_action_keeps_the_hold_action() {
    let (mut state, _receiver) = mouse_state();
    let _ = state.commit_long_press(ButtonId::Back, Some(Action::Paste));

    let _ = state.commit_binding(ButtonId::Back, Action::Copy);

    assert_eq!(
        stored(&state, ButtonId::Back),
        Some(long_press(Action::Copy, Action::Paste))
    );
    assert_eq!(
        state.long_press_actions().get(&ButtonId::Back),
        Some(&Action::Paste)
    );
}

#[test]
fn turning_it_off_keeps_the_press_as_a_single_action() {
    let (mut state, _receiver) = mouse_state();
    let _ = state.commit_binding(ButtonId::Forward, Action::Copy);
    let _ = state.commit_long_press(ButtonId::Forward, Some(Action::None));

    let _ = state.commit_long_press(ButtonId::Forward, None);

    assert!(state.long_press_actions().is_empty());
    assert_eq!(
        stored(&state, ButtonId::Forward),
        Some(Binding::Single(Action::Copy))
    );
}

#[test]
fn a_hold_action_is_not_editable_from_an_app_profile() {
    let (mut state, mut receiver) = mouse_state();
    let _ = state.set_editing_app(Some("com.apple.Safari".into()));
    drain(&mut receiver);

    let _ = state.commit_long_press(ButtonId::Back, Some(Action::Paste));

    assert_eq!(
        state
            .config
            .long_press_action(KNOWN_MOUSE_KEY, ButtonId::Back),
        None
    );
    assert!(state.long_press_actions().is_empty());
    assert!(drain(&mut receiver).is_empty());
}

#[test]
fn only_held_remappable_buttons_offer_a_hold_action() {
    let (mut state, mut receiver) = mouse_state();
    for button in ButtonId::ALL
        .into_iter()
        .filter(|button| !button.supports_long_press())
    {
        let _ = state.commit_long_press(button, Some(Action::Paste));
        assert_eq!(stored(&state, button), None, "{button:?}");
    }
    assert!(drain(&mut receiver).is_empty());
}
