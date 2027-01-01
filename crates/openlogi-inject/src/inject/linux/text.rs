//! Session-specific text transports. Preflight the complete uinput text before
//! sending anything; Unicode transports do not require a layout fallback.

mod wayland;
mod x11;

use std::io;

use evdev::{InputEvent, KeyCode};

use super::layout::{Stroke, text_plan};
use super::{HeldOutput, KeyPhase, held_key_events, key_phase_events};

pub(in crate::inject) fn type_text(text: &str) {
    if let Some(ch) = text
        .chars()
        .find(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        tracing::warn!(
            codepoint = u32::from(ch),
            "Type Text contains an unsupported control character; entire text rejected"
        );
        return;
    }
    let result = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        match wayland::type_text(text) {
            Ok(true) => Ok(()),
            Ok(false) => uinput_text(text),
            Err(error) => Err(error),
        }
    } else if std::env::var_os("DISPLAY").is_some() {
        x11::type_text(text)
    } else {
        Err(io::Error::other(
            "Type Text requires a Wayland or X11 session",
        ))
    };
    if let Err(error) = result {
        tracing::warn!(%error, "Type Text could not complete");
    }
}

fn uinput_text(text: &str) -> io::Result<()> {
    let Some(device) = super::VIRTUAL_INPUT.as_ref() else {
        return Err(io::Error::other("uinput action device unavailable"));
    };
    let caps = caps_lock()?.unwrap_or_else(|| {
        tracing::debug!("Caps Lock LED unavailable; Type Text assumes Caps Lock is off");
        false
    });
    let plan = text_plan(text, caps)?;
    for sequence in &plan.characters {
        super::super::with_held_output(|held| -> io::Result<()> {
            let events = sequence_events(sequence, &plan.modifier_keys, held);
            let mut device = device
                .lock()
                .map_err(|error| io::Error::other(error.to_string()))?;
            if let Err(error) = device.emit(&events) {
                // Complete restoration even after a partial kernel write.
                let mut restore = Vec::new();
                for stroke in sequence {
                    restore.extend(key_phase_events(
                        &stroke.modifiers,
                        stroke.key,
                        KeyPhase::Up,
                    ));
                }
                restore.extend(held_key_events(&held_codes(held), KeyPhase::Down));
                if let Err(recovery) = device.emit(&restore) {
                    tracing::error!(%recovery, "uinput rejected Type Text key-state recovery");
                }
                return Err(error);
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn held_codes(held: &HeldOutput) -> Vec<KeyCode> {
    held.owners.keys().map(|key| super::keycode(*key)).collect()
}

fn sequence_events(
    sequence: &[Stroke],
    modifier_keys: &[KeyCode],
    held: &HeldOutput,
) -> Vec<InputEvent> {
    let codes = held_codes(held);
    let modifiers: Vec<_> = codes
        .iter()
        .copied()
        .filter(|key| modifier_keys.contains(key))
        .collect();
    let mut events = held_key_events(&modifiers, KeyPhase::Up);
    for stroke in sequence {
        let already_held = codes.contains(&stroke.key);
        if already_held {
            events.extend(held_key_events(&[stroke.key], KeyPhase::Up));
        }
        events.extend(key_phase_events(
            &stroke.modifiers,
            stroke.key,
            KeyPhase::Down,
        ));
        if already_held {
            // Keep this character's down edge as the original hold. Reasserting
            // the key after restoring Ctrl would fire the held shortcut again.
            events.extend(held_key_events(&stroke.modifiers, KeyPhase::Up));
        } else {
            events.extend(key_phase_events(
                &stroke.modifiers,
                stroke.key,
                KeyPhase::Up,
            ));
        }
    }
    events.extend(held_key_events(&modifiers, KeyPhase::Down));
    events
}

/// evdev propagates the seat's Caps Lock LED to physical keyboards. A host
/// without readable keyboard LEDs cannot report its toggle state this way.
fn caps_lock() -> io::Result<Option<bool>> {
    let entries = std::fs::read_dir("/sys/class/leds")?;
    let mut state = None;
    for entry in entries {
        let entry = entry?;
        if entry.file_name().to_string_lossy().ends_with("::capslock") {
            let on = std::fs::read_to_string(entry.path().join("brightness"))?.trim() != "0";
            if state.is_some_and(|previous| previous != on) {
                return Err(io::Error::other(
                    "keyboard Caps Lock LEDs disagree; refusing text",
                ));
            }
            state = Some(on);
        }
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inject::{HeldChordKind, HeldKey, Press};

    #[test]
    fn typing_lifts_and_restores_a_held_chord_without_releasing_its_ownership() {
        let mut held = HeldOutput::default();
        let chord = HeldChordKind::Chord {
            held: vec![HeldKey::Control, HeldKey::Key(KeyCode::KEY_X)],
            tap: None,
        };
        held.transition(None, Some(&chord));
        let events = sequence_events(
            &[Stroke {
                modifiers: vec![KeyCode::KEY_LEFTSHIFT],
                key: KeyCode::KEY_A,
            }],
            &[KeyCode::KEY_LEFTCTRL],
            &held,
        );
        let edges: Vec<_> = events
            .iter()
            .filter(|event| event.event_type() == evdev::EventType::KEY)
            .map(|event| (event.code(), event.value()))
            .collect();
        let first_shift = edges
            .iter()
            .position(|&(code, value)| code == 42 && value == 1)
            .unwrap();
        let mut released = edges[..first_shift].to_vec();
        released.sort_unstable();
        assert_eq!(released, [(29, 0)]);
        assert_eq!(
            &edges[first_shift..first_shift + 4],
            [(42, 1), (30, 1), (30, 0), (42, 0)]
        );
        let mut restored = edges[first_shift + 4..].to_vec();
        restored.sort_unstable();
        assert_eq!(restored, [(29, 1)]);
        let same_key = sequence_events(
            &[Stroke {
                modifiers: vec![],
                key: KeyCode::KEY_X,
            }],
            &[KeyCode::KEY_LEFTCTRL],
            &held,
        );
        assert_eq!(
            same_key
                .iter()
                .filter(|event| event.event_type() == evdev::EventType::KEY)
                .map(|event| (event.code(), event.value()))
                .collect::<Vec<_>>(),
            [(29, 0), (45, 0), (45, 1), (29, 1)]
        );
        assert_eq!(held.owners.len(), 2);
        assert!(
            held.owners
                .values()
                .all(|owner| owner.press == Press::Posted)
        );
    }
}
