//! What the Buttons workspace's binding editor is doing: which control the
//! inspector edits, and whether the action picker is open on it and recording
//! a shortcut.

use openlogi_core::binding::{ButtonId, GestureDirection};

use super::force_sensing::ForceSensingSlider;
use super::hotspots::MouseControlId;
use super::inspector::{InvalidDrafts, ShortcutMode};
use super::thumbwheel::ThumbwheelDirection;
use crate::features::binding_editor::ShortcutRecorder;

/// Transitions consume the mode and return the next one, so whatever leaves a
/// mode drops what it held: closing the picker, selecting another control or
/// switching devices drops a [`ShortcutRecorder`], and with it the key
/// interception it installed.
#[derive(Default)]
pub(super) enum EditorMode {
    #[default]
    Idle,
    Selected(Selection),
    PickerOpen {
        selection: Selection,
        drafts: PickerDrafts,
        /// The thumb wheel's rotation editor can hold drafts with this false.
        tap_disclosed: bool,
    },
    Recording {
        selection: Selection,
        drafts: PickerDrafts,
        tap_disclosed: bool,
        /// Held for its drop, which stops the recording.
        _recorder: ShortcutRecorder,
    },
}

impl EditorMode {
    pub(super) fn select(self, control: MouseControlId) -> Self {
        if self.control() == Some(control) {
            self
        } else {
            Self::Selected(Selection::new(control))
        }
    }

    pub(super) fn select_gesture_direction(self, direction: GestureDirection) -> Self {
        let mut mode = self.close_picker();
        if let Self::Selected(selection) = &mut mode {
            selection.set_gesture_direction(direction);
        }
        mode
    }

    pub(super) fn open_picker(self) -> Self {
        match self {
            Self::Selected(selection) => Self::PickerOpen {
                selection,
                drafts: PickerDrafts::default(),
                tap_disclosed: true,
            },
            Self::PickerOpen {
                selection, drafts, ..
            }
            | Self::Recording {
                selection, drafts, ..
            } => Self::PickerOpen {
                selection,
                drafts,
                tap_disclosed: true,
            },
            mode @ Self::Idle => mode,
        }
    }

    pub(super) fn close_picker(self) -> Self {
        match self {
            Self::PickerOpen {
                selection, drafts, ..
            }
            | Self::Recording {
                selection, drafts, ..
            } => {
                if selection.thumbwheel_presets_open() {
                    Self::PickerOpen {
                        selection,
                        drafts,
                        tap_disclosed: false,
                    }
                } else {
                    Self::Selected(selection)
                }
            }
            mode @ (Self::Idle | Self::Selected(_)) => mode,
        }
    }

    pub(super) fn toggle_recording(self, start: impl FnOnce() -> ShortcutRecorder) -> Self {
        match self {
            Self::PickerOpen {
                selection,
                drafts,
                tap_disclosed,
            } => Self::Recording {
                selection,
                drafts,
                tap_disclosed,
                _recorder: start(),
            },
            mode @ Self::Recording { .. } => mode.stop_recording(),
            mode @ (Self::Idle | Self::Selected(_)) => mode,
        }
    }

    pub(super) fn stop_recording(self) -> Self {
        match self {
            Self::Recording {
                selection,
                drafts,
                tap_disclosed,
                ..
            } => Self::PickerOpen {
                selection,
                drafts,
                tap_disclosed,
            },
            mode @ (Self::Idle | Self::Selected(_) | Self::PickerOpen { .. }) => mode,
        }
    }

    pub(super) fn selection(&self) -> Option<&Selection> {
        match self {
            Self::Idle => None,
            Self::Selected(selection)
            | Self::PickerOpen { selection, .. }
            | Self::Recording { selection, .. } => Some(selection),
        }
    }

    fn selection_mut(&mut self) -> Option<&mut Selection> {
        match self {
            Self::Idle => None,
            Self::Selected(selection)
            | Self::PickerOpen { selection, .. }
            | Self::Recording { selection, .. } => Some(selection),
        }
    }

    pub(super) fn control(&self) -> Option<MouseControlId> {
        self.selection().map(Selection::control)
    }

    pub(super) fn drafts(&self) -> Option<&PickerDrafts> {
        match self {
            Self::PickerOpen { drafts, .. } | Self::Recording { drafts, .. } => Some(drafts),
            Self::Idle | Self::Selected(_) => None,
        }
    }

    pub(super) fn drafts_mut(&mut self) -> Option<&mut PickerDrafts> {
        match self {
            Self::PickerOpen { drafts, .. } | Self::Recording { drafts, .. } => Some(drafts),
            Self::Idle | Self::Selected(_) => None,
        }
    }

    pub(super) fn is_recording(&self) -> bool {
        matches!(self, Self::Recording { .. })
    }

    pub(super) fn tap_disclosed(&self) -> bool {
        match self {
            Self::PickerOpen { tap_disclosed, .. } | Self::Recording { tap_disclosed, .. } => {
                *tap_disclosed
            }
            Self::Idle | Self::Selected(_) => false,
        }
    }

    /// Only the wheel keeps that list, so an open list beside a button or an empty
    /// inspector cannot exist.
    pub(super) fn set_thumbwheel_presets(mut self, open: bool) -> Self {
        if let Some(selection) = self.selection_mut() {
            selection.set_presets(open);
        }
        if open {
            self = self.ensure_rotation_editor_drafts();
        } else {
            self = self.finish_rotation_editor_if_unneeded();
        }
        self
    }

    fn ensure_rotation_editor_drafts(self) -> Self {
        match self {
            Self::Selected(selection) => Self::PickerOpen {
                selection,
                drafts: PickerDrafts::default(),
                tap_disclosed: false,
            },
            mode @ (Self::PickerOpen { .. } | Self::Recording { .. }) => mode,
            Self::Idle => self,
        }
    }

    fn finish_rotation_editor_if_unneeded(self) -> Self {
        match self {
            Self::PickerOpen {
                selection,
                drafts: _,
                tap_disclosed: false,
            }
            | Self::Recording {
                selection,
                drafts: _,
                tap_disclosed: false,
                ..
            } => Self::Selected(selection),
            Self::PickerOpen {
                selection,
                drafts,
                tap_disclosed: true,
            }
            | Self::Recording {
                selection,
                drafts,
                tap_disclosed: true,
                ..
            } => Self::PickerOpen {
                selection,
                drafts,
                tap_disclosed: true,
            },
            mode @ (Self::Idle | Self::Selected(_)) => mode,
        }
    }

    pub(super) fn set_thumbwheel_custom_direction(
        mut self,
        direction: ThumbwheelDirection,
    ) -> Self {
        if let Some(selection) = self.selection_mut() {
            selection.set_custom_direction(direction);
        }
        self
    }

    pub(super) fn press_force(&self) -> Option<&ForceSensingSlider> {
        match self.selection()? {
            Selection::HapticPanel { press_force, .. } => press_force.as_ref(),
            Selection::Thumbwheel { .. } | Selection::Button { .. } => None,
        }
    }

    pub(super) fn press_force_mut(&mut self) -> Option<&mut Option<ForceSensingSlider>> {
        match self.selection_mut()? {
            Selection::HapticPanel { press_force, .. } => Some(press_force),
            Selection::Thumbwheel { .. } | Selection::Button { .. } => None,
        }
    }
}

/// The action picker on the thumb wheel edits the capacitive tap, so the list
/// has its own disclosure.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PresetList {
    #[default]
    Closed,
    Open,
}

/// [`EditorMode::select`] builds it from the control, so the haptic panel is
/// always [`Self::HapticPanel`].
pub(super) enum Selection {
    Thumbwheel {
        presets: PresetList,
        custom_direction: ThumbwheelDirection,
    },
    /// Whether the button is in gesture mode lives in `AppState`.
    Button {
        button: ButtonId,
        direction: GestureDirection,
    },
    HapticPanel {
        direction: GestureDirection,
        press_force: Option<ForceSensingSlider>,
    },
}

impl Selection {
    fn new(control: MouseControlId) -> Self {
        match control {
            MouseControlId::ThumbwheelRotation => Self::Thumbwheel {
                presets: PresetList::Closed,
                custom_direction: ThumbwheelDirection::default(),
            },
            MouseControlId::Button(ButtonId::HapticPanel) => Self::HapticPanel {
                direction: GestureDirection::Click,
                press_force: None,
            },
            MouseControlId::Button(button) => Self::Button {
                button,
                direction: GestureDirection::Click,
            },
        }
    }

    pub(super) fn control(&self) -> MouseControlId {
        self.button()
            .map_or(MouseControlId::ThumbwheelRotation, |(button, _)| {
                MouseControlId::Button(button)
            })
    }

    pub(super) fn button(&self) -> Option<(ButtonId, GestureDirection)> {
        match self {
            Self::Thumbwheel { .. } => None,
            Self::Button { button, direction } => Some((*button, *direction)),
            Self::HapticPanel { direction, .. } => Some((ButtonId::HapticPanel, *direction)),
        }
    }

    fn set_gesture_direction(&mut self, direction: GestureDirection) {
        match self {
            Self::Thumbwheel { .. } => {}
            Self::Button {
                direction: kept, ..
            }
            | Self::HapticPanel {
                direction: kept, ..
            } => {
                *kept = direction;
            }
        }
    }

    pub(super) fn thumbwheel_presets_open(&self) -> bool {
        matches!(
            self,
            Self::Thumbwheel {
                presets: PresetList::Open,
                ..
            }
        )
    }

    fn set_presets(&mut self, open: bool) {
        if let Self::Thumbwheel { presets, .. } = self {
            *presets = if open {
                PresetList::Open
            } else {
                PresetList::Closed
            };
        }
    }

    pub(super) fn thumbwheel_custom_direction(&self) -> Option<ThumbwheelDirection> {
        match self {
            Self::Thumbwheel {
                custom_direction, ..
            } => Some(*custom_direction),
            _ => None,
        }
    }

    fn set_custom_direction(&mut self, direction: ThumbwheelDirection) {
        if let Self::Thumbwheel {
            custom_direction, ..
        } = self
        {
            *custom_direction = direction;
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PickerDrafts {
    pub shortcut_mode: ShortcutMode,
    pub wheel_direction: ThumbwheelDirection,
    pub invalid: InvalidDrafts,
}

#[cfg(test)]
mod tests {
    use openlogi_core::binding::ButtonId;

    use super::super::hotspots::MouseControlId;
    use super::{EditorMode, Selection};

    #[test]
    fn rotation_presets_open_only_while_the_thumb_wheel_is_selected() {
        let idle = EditorMode::Idle.set_thumbwheel_presets(true);
        assert!(matches!(idle, EditorMode::Idle));

        let button = EditorMode::Idle
            .select(MouseControlId::Button(ButtonId::Forward))
            .set_thumbwheel_presets(true);
        assert_eq!(
            button.control(),
            Some(MouseControlId::Button(ButtonId::Forward))
        );
        assert!(
            !button
                .selection()
                .is_some_and(Selection::thumbwheel_presets_open)
        );

        let wheel = EditorMode::Idle
            .select(MouseControlId::ThumbwheelRotation)
            .set_thumbwheel_presets(true);
        assert!(
            wheel
                .selection()
                .is_some_and(Selection::thumbwheel_presets_open)
        );

        let kept = wheel.open_picker().set_thumbwheel_presets(false);
        assert!(
            kept.drafts().is_some() && kept.tap_disclosed(),
            "closing the preset list keeps the tap picker"
        );
        assert!(
            !kept
                .selection()
                .is_some_and(Selection::thumbwheel_presets_open)
        );
    }
}
