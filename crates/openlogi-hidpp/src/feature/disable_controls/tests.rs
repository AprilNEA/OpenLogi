//! Unit tests for `DisableControls` state and broadcast decoding, with the
//! bytes a PRO X TKL LIGHTSPEED sent.

use super::{DisableControlsFeature, DisableControlsState};

fn report(first: u8) -> [u8; 16] {
    let mut payload = [0xff; 16];
    payload[0] = first;
    payload
}

#[test]
fn bit_zero_of_the_state_is_game_mode() {
    let off = DisableControlsFeature::decode_state(&report(0x0c));
    let on = DisableControlsFeature::decode_state(&report(0x0d));
    assert!(!off.contains(DisableControlsState::GAME_MODE));
    assert!(on.contains(DisableControlsState::GAME_MODE));
}

#[test]
fn the_unknown_state_bits_are_kept() {
    assert_eq!(
        DisableControlsFeature::decode_state(&report(0x0d)).bits(),
        0x0d
    );
}

#[test]
fn the_game_mode_event_tells_on_and_off() {
    assert_eq!(
        DisableControlsFeature::decode_game_mode_broadcast(0, &report(1)),
        Some(true)
    );
    assert_eq!(
        DisableControlsFeature::decode_game_mode_broadcast(0, &report(0)),
        Some(false)
    );
}

#[test]
fn another_event_or_an_unseen_value_announces_nothing() {
    assert_eq!(
        DisableControlsFeature::decode_game_mode_broadcast(1, &report(1)),
        None
    );
    assert_eq!(
        DisableControlsFeature::decode_game_mode_broadcast(0, &report(2)),
        None
    );
}
