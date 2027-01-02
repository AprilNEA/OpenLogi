//! Wheel zoom: the scrolling card's controls persist one per-device table and
//! reload the agent, which turns modifier + wheel notches into zoom steps.
use openlogi_core::config::{WheelZoom, ZoomModifier};

use super::fn_lock::drain;
use super::*;
use crate::services::ipc::Command;

fn mouse_state() -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let inventory = direct_inventory([0xa3, 0x93, 0xca, 0xe0].into());
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[inventory],
        ..Sources::in_memory(Config::default(), &resolver, commands)
    });
    drain(&mut receiver);
    (state, receiver)
}

#[test]
fn wheel_zoom_is_off_by_default_and_each_change_saves_and_reloads() {
    let (mut state, mut receiver) = mouse_state();
    assert_eq!(state.current_wheel_zoom(), WheelZoom::default());
    let key = state.current_record().expect("selected").device_key();

    let on = WheelZoom {
        enabled: true,
        ..WheelZoom::default()
    };
    assert_eq!(
        state.commit_wheel_zoom(on),
        [StateEvent::DeviceConfigChanged(key)]
    );
    assert_eq!(
        state
            .config
            .wheel_zoom(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY)),
        on
    );
    assert!(matches!(
        drain(&mut receiver).as_slice(),
        [Command::ReloadConfig(_)]
    ));

    let option = WheelZoom {
        modifier: ZoomModifier::Option,
        invert: true,
        ..on
    };
    let _ = state.commit_wheel_zoom(option);
    assert_eq!(state.current_wheel_zoom(), option);
    assert!(matches!(
        drain(&mut receiver).as_slice(),
        [Command::ReloadConfig(_)]
    ));
}

#[test]
fn committing_the_current_wheel_zoom_saves_and_reloads_nothing() {
    let (mut state, mut receiver) = mouse_state();
    let key = state.current_record().expect("selected").device_key();
    // The event still fires so the controls re-render the unchanged value.
    assert_eq!(
        state.commit_wheel_zoom(WheelZoom::default()),
        [StateEvent::DeviceConfigChanged(key)]
    );
    assert!(drain(&mut receiver).is_empty());
}
