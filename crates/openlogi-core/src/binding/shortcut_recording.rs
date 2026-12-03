//! One attempt to record a custom shortcut from physical keyboard transitions.

use super::{KeyCombo, KeyboardUsage, Modifiers};

/// Physical key identity. Unsupported keys retain their native code so their
/// release can clear an invalid attempt even when several keys overlap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PhysicalKey {
    /// A key representable in a shortcut.
    Usage(KeyboardUsage),
    /// An unmapped physical key from the active listener.
    Unknown(u32),
}

/// Keyboard edges after platform translation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyEdge {
    /// The first press.
    Down,
    /// A held key's repeat.
    Repeat,
    /// Release.
    Up,
}

/// Why the recording did not produce a shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RecordingError {
    /// The owner cancelled the attempt.
    Cancelled,
    /// A printable key requires a modifier.
    NeedsModifier,
    /// More than one trigger key or only multiple modifiers were pressed.
    MultipleKeys,
    /// A key could not be represented.
    Unsupported,
    /// The agent needs Input Monitoring to receive keys.
    InputMonitoring,
    /// The platform listener or its connection stopped.
    Unavailable,
}

/// Scoped to one recording. Discarding the state cancels any pending chord.
#[derive(Default)]
pub struct ShortcutRecording {
    down: Vec<PhysicalKey>,
    candidate: Candidate,
}

#[derive(Default)]
enum Candidate {
    #[default]
    Empty,
    Modifier(KeyboardUsage),
    Modifiers,
    Chord {
        combo: KeyCombo,
        // The first `remaining` held keys belong to this chord. Later presses append after them.
        remaining: usize,
    },
    Invalid(RecordingError),
}

impl ShortcutRecording {
    /// Consume an edge. A completed attempt yields one result after release.
    /// The caller owns cancellation and validation against enabled bindings.
    pub fn handle(
        &mut self,
        key: PhysicalKey,
        edge: KeyEdge,
    ) -> Option<Result<KeyCombo, RecordingError>> {
        self.handle_with_layout(key, edge, |key, _| Some(key))
    }

    /// Track physical releases, resolving the saved trigger in the active layout on key-down.
    pub fn handle_with_layout(
        &mut self,
        key: PhysicalKey,
        edge: KeyEdge,
        resolve: impl FnOnce(KeyboardUsage, Modifiers) -> Option<KeyboardUsage>,
    ) -> Option<Result<KeyCombo, RecordingError>> {
        match edge {
            KeyEdge::Down if !self.down.contains(&key) => {
                self.down.push(key);
                self.press(key, resolve);
                None
            }
            KeyEdge::Up => {
                let index = self.down.iter().position(|held| *held == key)?;
                self.down.remove(index);
                let finished = match &mut self.candidate {
                    Candidate::Chord { remaining, .. } => {
                        if index < *remaining {
                            *remaining -= 1;
                        }
                        *remaining == 0
                    }
                    _ => self.down.is_empty(),
                };
                if !finished {
                    return None;
                }
                Some(match std::mem::take(&mut self.candidate) {
                    Candidate::Modifier(key) => Ok(KeyCombo::from_keys(Modifiers::empty(), key)),
                    Candidate::Chord { combo, .. } => Ok(combo),
                    Candidate::Invalid(error) => Err(error),
                    Candidate::Modifiers => Err(RecordingError::MultipleKeys),
                    Candidate::Empty => return None,
                })
            }
            KeyEdge::Repeat | KeyEdge::Down => None,
        }
    }

    fn press(
        &mut self,
        key: PhysicalKey,
        resolve: impl FnOnce(KeyboardUsage, Modifiers) -> Option<KeyboardUsage>,
    ) {
        if matches!(self.candidate, Candidate::Invalid(_)) {
            return;
        }
        let PhysicalKey::Usage(usage) = key else {
            self.candidate = Candidate::Invalid(RecordingError::Unsupported);
            return;
        };
        if usage.modifier().is_some() {
            match self.candidate {
                Candidate::Empty => self.candidate = Candidate::Modifier(usage),
                Candidate::Modifier(_) => self.candidate = Candidate::Modifiers,
                _ => {}
            }
            return;
        }
        if matches!(self.candidate, Candidate::Chord { .. }) {
            self.candidate = Candidate::Invalid(RecordingError::MultipleKeys);
            return;
        }
        let modifiers = self
            .down
            .iter()
            .filter_map(|key| match key {
                PhysicalKey::Usage(k) => k.modifier(),
                PhysicalKey::Unknown(_) => None,
            })
            .collect::<Modifiers>();
        let Some(trigger) = resolve(usage, modifiers) else {
            self.candidate = Candidate::Invalid(RecordingError::Unsupported);
            return;
        };
        let chord = KeyCombo::from_keys(modifiers, trigger);
        self.candidate = if chord.valid_recorded_trigger() {
            Candidate::Chord {
                combo: chord,
                remaining: self.down.len(),
            }
        } else {
            Candidate::Invalid(RecordingError::NeedsModifier)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::{KeyEdge::*, *};

    fn key(code: u8) -> PhysicalKey {
        PhysicalKey::Usage(KeyboardUsage::try_new(code).unwrap())
    }

    #[test]
    fn chord_waits_for_both_releases_and_ignores_repeats() {
        for ctrl in [key(0xe0), key(0xe4)] {
            let space = key(0x2c);
            for [first, last] in [[ctrl, space], [space, ctrl]] {
                let mut recording = ShortcutRecording::default();
                for (key, edge) in [
                    (ctrl, Down),
                    (space, Down),
                    (space, Repeat),
                    (space, Down),
                    (first, Up),
                ] {
                    assert_eq!(recording.handle(key, edge), None);
                }
                assert_eq!(
                    recording.handle(last, Up),
                    Some(Ok("Ctrl+Space".parse().unwrap()))
                );
                assert_eq!(recording.handle(last, Up), None);
            }
        }
    }

    #[test]
    fn a_modifier_pressed_after_the_trigger_is_outside_the_recorded_chord() {
        let mut recording = ShortcutRecording::default();
        let (ctrl, space, shift) = (key(0xe4), key(0x2c), key(0xe1));
        for (key, edge) in [(ctrl, Down), (space, Down), (shift, Down), (ctrl, Up)] {
            assert_eq!(recording.handle(key, edge), None);
        }
        assert_eq!(
            recording.handle(space, Up),
            Some(Ok("Ctrl+Space".parse().unwrap()))
        );
        assert_eq!(recording.handle(shift, Up), None);
    }

    #[test]
    fn repressing_a_chord_member_does_not_delay_completion() {
        let mut recording = ShortcutRecording::default();
        let (left, right, space) = (key(0xe0), key(0xe4), key(0x2c));
        for (key, edge) in [
            (left, Down),
            (right, Down),
            (space, Down),
            (left, Up),
            (left, Down),
            (space, Up),
        ] {
            assert_eq!(recording.handle(key, edge), None);
        }
        assert_eq!(
            recording.handle(right, Up),
            Some(Ok("Ctrl+Space".parse().unwrap()))
        );
        assert_eq!(recording.handle(left, Up), None);
    }

    #[test]
    fn isolated_modifiers_retain_their_side() {
        for (code, name) in [
            (0xe2, "left_option"),
            (0xe6, "right_option"),
            (0xe4, "right_ctrl"),
            (0xe3, "left_super"),
            (0xe7, "right_super"),
        ] {
            let mut recording = ShortcutRecording::default();
            assert_eq!(recording.handle(key(code), Down), None);
            let chord = recording.handle(key(code), Up).unwrap().unwrap();
            assert_eq!(chord.rendered_label(), name);
            assert_eq!(name.parse::<KeyCombo>().unwrap(), chord);
        }
    }

    #[test]
    fn invalid_input_can_be_retried_and_escape_is_recordable() {
        let mut recording = ShortcutRecording::default();
        for (code, expected) in [
            (0x04, Err(RecordingError::NeedsModifier)),
            (0x3e, Ok("F5".parse().unwrap())),
        ] {
            assert_eq!(recording.handle(key(code), Down), None);
            assert_eq!(recording.handle(key(code), Up), Some(expected));
        }
        assert_eq!(recording.handle(key(0xe0), Down), None);
        assert_eq!(recording.handle(key(0x29), Down), None);
        assert_eq!(recording.handle(key(0xe0), Up), None);
        assert_eq!(
            recording.handle(key(0x29), Up),
            Some(Ok("Ctrl+Escape".parse().unwrap()))
        );
        assert_eq!(recording.handle(key(0x29), Down), None);
        assert_eq!(
            recording.handle(key(0x29), Up),
            Some(Ok("Escape".parse().unwrap()))
        );
    }
}
