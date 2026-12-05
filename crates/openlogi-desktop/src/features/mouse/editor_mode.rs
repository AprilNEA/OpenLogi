//! What the Buttons workspace's binding editor is doing: which control the
//! inspector edits, and whether the action picker is open on it and recording
//! a shortcut.

use openlogi_core::binding::{ButtonId, GestureDirection};

use super::force_sensing::ForceSensingSlider;
use super::hotspots::MouseControlId;
use super::inspector::{InvalidDrafts, ShortcutMode};
use super::thumbwheel::ThumbwheelDirection;
use crate::features::binding_editor::ShortcutRecorder;

/// The binding editor's mode. Transitions consume the mode and return the
/// next one, so whatever leaves a mode drops what it held: closing the
/// picker, selecting another control or switching devices drops a
/// [`ShortcutRecorder`], and with it the key interception it installed.
#[derive(Default)]
pub(super) enum EditorMode {
    /// No control is selected; the inspector summarizes the profile.
    #[default]
    Idle,
    /// The inspector edits a control, with the action picker closed.
    Selected(Selection),
    /// The action picker is open on the selection.
    PickerOpen {
        selection: Selection,
        drafts: PickerDrafts,
        /// Whether the tap (or button) action card is expanded. The thumb
        /// wheel's rotation editor can hold drafts with this false.
        tap_disclosed: bool,
    },
    /// The open picker's Record button waits for the next key press.
    Recording {
        selection: Selection,
        drafts: PickerDrafts,
        tap_disclosed: bool,
        /// Held for its drop, which stops the recording.
        _recorder: ShortcutRecorder,
    },
}

impl EditorMode {
    /// Edit `control`, with the picker closed. Selecting the control already
    /// edited changes nothing.
    pub(super) fn select(self, control: MouseControlId) -> Self {
        if self.control() == Some(control) {
            self
        } else {
            Self::Selected(Selection::new(control))
        }
    }

    /// Show `direction` in the selected button's gesture inspector, with the
    /// picker closed.
    pub(super) fn select_gesture_direction(self, direction: GestureDirection) -> Self {
        let mut mode = self.close_picker();
        if let Self::Selected(selection) = &mut mode {
            selection.set_gesture_direction(direction);
        }
        mode
    }

    /// Open the picker on the selection's press action.
    pub(super) fn open_picker(self) -> Self {
        self.open_picker_on(PressArm::Press)
    }

    /// Open the picker on the selection's `arm`. A picker already open on
    /// that arm keeps its drafts; one open on the other arm starts afresh,
    /// since what it held was for another action.
    pub(super) fn open_picker_on(self, arm: PressArm) -> Self {
        let fresh = PickerDrafts {
            arm,
            ..PickerDrafts::default()
        };
        match self {
            Self::Selected(selection) => Self::PickerOpen {
                selection,
                drafts: fresh,
                tap_disclosed: true,
            },
            Self::PickerOpen {
                selection, drafts, ..
            }
            | Self::Recording {
                selection, drafts, ..
            } => Self::PickerOpen {
                selection,
                drafts: if drafts.arm == arm { drafts } else { fresh },
                tap_disclosed: true,
            },
            mode @ Self::Idle => mode,
        }
    }

    /// Close the picker, ending any recording.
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

    /// Start recording with the recorder `start` returns, or end the
    /// recording in progress. Only an open picker records.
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

    /// End the recording in progress, keeping the picker open.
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

    /// The open picker's drafts, or `None` while the picker is closed.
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

    /// Whether the tap or button action card is expanded (not the rotation list).
    pub(super) fn tap_disclosed(&self) -> bool {
        match self {
            Self::PickerOpen { tap_disclosed, .. } | Self::Recording { tap_disclosed, .. } => {
                *tap_disclosed
            }
            Self::Idle | Self::Selected(_) => false,
        }
    }

    /// Open or close the thumb wheel's rotation-preset list. Idle and any
    /// other control ignore the request: only the wheel keeps that list, so
    /// an open list beside a button or an empty inspector cannot exist.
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

    /// The press-force slider, while the haptic panel is selected and its
    /// inspector shows one.
    pub(super) fn press_force(&self) -> Option<&ForceSensingSlider> {
        match self.selection()? {
            Selection::HapticPanel { press_force, .. } => press_force.as_ref(),
            Selection::Thumbwheel { .. } | Selection::Button { .. } => None,
        }
    }

    /// The haptic panel's slider slot, or `None` while another control or
    /// none is selected.
    pub(super) fn press_force_mut(&mut self) -> Option<&mut Option<ForceSensingSlider>> {
        match self.selection_mut()? {
            Selection::HapticPanel { press_force, .. } => Some(press_force),
            Selection::Thumbwheel { .. } | Selection::Button { .. } => None,
        }
    }
}

/// Whether the thumb wheel's rotation-preset list is expanded. The action
/// picker on that control edits the capacitive tap, so the list has its own
/// disclosure.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PresetList {
    #[default]
    Closed,
    Open,
}

/// The control the inspector edits, with what only that control keeps.
/// [`EditorMode::select`] builds it from the control, so the haptic panel is
/// always [`Self::HapticPanel`].
pub(super) enum Selection {
    /// The thumb wheel. Its rotation-preset list opens on its own.
    Thumbwheel {
        presets: PresetList,
        /// The direction the rotation picker's custom section binds.
        custom_direction: ThumbwheelDirection,
    },
    /// A button, with the direction its gesture inspector shows while the
    /// button is in gesture mode. Whether it is lives in `AppState`.
    Button {
        button: ButtonId,
        direction: GestureDirection,
    },
    /// The haptic panel: a button that also keeps the press-force slider
    /// while its inspector shows one.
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

    /// The selected button and its gesture direction, or `None` for the
    /// thumb wheel.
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

    /// Whether this is the thumb wheel with its rotation-preset list open.
    pub(super) fn thumbwheel_presets_open(&self) -> bool {
        matches!(
            self,
            Self::Thumbwheel {
                presets: PresetList::Open,
                ..
            }
        )
    }

    /// Expand or collapse the rotation-preset list. A button ignores it.
    fn set_presets(&mut self, open: bool) {
        if let Self::Thumbwheel { presets, .. } = self {
            *presets = if open {
                PresetList::Open
            } else {
                PresetList::Closed
            };
        }
    }

    /// The direction the rotation picker's custom section binds.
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

/// Which of a button's actions the open picker binds: the press, or the
/// action holding a long-press button runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PressArm {
    #[default]
    Press,
    Hold,
}

/// What the open picker binds and what its custom-action editors hold
/// besides their text: the press arm it binds, the Tap / Hold choice, the
/// thumb-wheel direction a custom action binds, and which editors rejected
/// their last Add. A newly opened picker starts from the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PickerDrafts {
    pub arm: PressArm,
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
