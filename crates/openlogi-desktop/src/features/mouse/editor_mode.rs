//! What the Buttons workspace's binding editor is doing: which control and
//! profile it edits, which picker is open, and whether it records a shortcut.

use openlogi_core::binding::{Action, ButtonId, GestureDirection};

use super::force_sensing::ForceSensingSlider;
use super::hotspots::MouseControlId;
use super::inspector::{InvalidDrafts, ShortcutMode};
use super::thumbwheel::ThumbwheelDirection;
use crate::features::binding_editor::ShortcutRecorder;
use crate::state::BindingLayer;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EditorScope {
    pub device_key: Option<String>,
    pub editing_app: Option<String>,
    pub layer: BindingLayer,
}

impl Default for EditorScope {
    fn default() -> Self {
        Self {
            device_key: None,
            editing_app: None,
            layer: BindingLayer::Normal,
        }
    }
}

impl EditorScope {
    fn supports_modifier_actions(&self) -> bool {
        self.editing_app.is_none() && self.layer == BindingLayer::Normal
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PickerTarget {
    #[default]
    Plain,
    Control,
    Command,
    Shift,
    Option,
    AddModifier,
}

/// An action chosen before its keyboard modifier is selected.
#[derive(Clone)]
pub(super) struct ModifierDraft {
    pub button: ButtonId,
    pub action: Action,
}

/// Every valid editor phase includes its profile scope. Transitions consume
/// the old phase, so leaving Recording drops its shortcut interceptor.
pub(super) enum EditorMode {
    Idle {
        scope: EditorScope,
    },
    Selected {
        scope: EditorScope,
        selection: Selection,
    },
    PickerOpen {
        scope: EditorScope,
        selection: Selection,
        drafts: PickerDrafts,
        target: PickerTarget,
        tap_disclosed: bool,
    },
    Recording {
        scope: EditorScope,
        selection: Selection,
        drafts: PickerDrafts,
        target: PickerTarget,
        tap_disclosed: bool,
        _recorder: ShortcutRecorder,
    },
    ChoosingModifier {
        scope: EditorScope,
        selection: Selection,
        draft: ModifierDraft,
    },
}

impl Default for EditorMode {
    fn default() -> Self {
        Self::Idle {
            scope: EditorScope::default(),
        }
    }
}

impl EditorMode {
    pub(super) fn scope(&self) -> &EditorScope {
        match self {
            Self::Idle { scope }
            | Self::Selected { scope, .. }
            | Self::PickerOpen { scope, .. }
            | Self::Recording { scope, .. }
            | Self::ChoosingModifier { scope, .. } => scope,
        }
    }

    /// Any device, application, or G-Shift scope change closes the editor.
    pub(super) fn set_scope(self, scope: EditorScope) -> Self {
        if *self.scope() == scope {
            self
        } else if self.scope().device_key != scope.device_key {
            Self::Idle { scope }
        } else {
            match self {
                Self::Idle { .. } => Self::Idle { scope },
                Self::Selected { selection, .. }
                | Self::PickerOpen { selection, .. }
                | Self::Recording { selection, .. }
                | Self::ChoosingModifier { selection, .. } => Self::Selected { scope, selection },
            }
        }
    }

    pub(super) fn select(self, control: MouseControlId) -> Self {
        if self.control() == Some(control) {
            self
        } else {
            Self::Selected {
                scope: self.scope().clone(),
                selection: Selection::new(control),
            }
        }
    }

    pub(super) fn select_gesture_direction(self, direction: GestureDirection) -> Self {
        let mut mode = self.close_picker();
        if let Self::Selected { selection, .. } = &mut mode {
            selection.set_gesture_direction(direction);
        }
        mode
    }

    pub(super) fn open_picker(self, target: PickerTarget) -> Self {
        if target != PickerTarget::Plain && !self.scope().supports_modifier_actions() {
            return self.close_picker();
        }
        match self {
            Self::Selected { scope, selection }
            | Self::ChoosingModifier {
                scope, selection, ..
            } => Self::PickerOpen {
                scope,
                selection,
                drafts: PickerDrafts::default(),
                target,
                tap_disclosed: true,
            },
            Self::PickerOpen {
                scope,
                selection,
                drafts,
                ..
            }
            | Self::Recording {
                scope,
                selection,
                drafts,
                ..
            } => Self::PickerOpen {
                scope,
                selection,
                drafts,
                target,
                tap_disclosed: true,
            },
            mode @ Self::Idle { .. } => mode,
        }
    }

    pub(super) fn close_picker(self) -> Self {
        match self {
            Self::PickerOpen {
                scope,
                selection,
                drafts,
                ..
            }
            | Self::Recording {
                scope,
                selection,
                drafts,
                ..
            } => {
                if selection.thumbwheel_presets_open() {
                    Self::PickerOpen {
                        scope,
                        selection,
                        drafts,
                        target: PickerTarget::Plain,
                        tap_disclosed: false,
                    }
                } else {
                    Self::Selected { scope, selection }
                }
            }
            Self::ChoosingModifier {
                scope, selection, ..
            } => Self::Selected { scope, selection },
            mode @ (Self::Idle { .. } | Self::Selected { .. }) => mode,
        }
    }

    pub(super) fn stage_modifier_action(self, button: ButtonId, action: Action) -> Self {
        match self {
            Self::PickerOpen {
                scope,
                selection,
                target: PickerTarget::AddModifier,
                ..
            }
            | Self::Recording {
                scope,
                selection,
                target: PickerTarget::AddModifier,
                ..
            } if selection.control() == MouseControlId::Button(button) => Self::ChoosingModifier {
                scope,
                selection,
                draft: ModifierDraft { button, action },
            },
            mode => mode,
        }
    }

    pub(super) fn clear_modifier_draft(self) -> Self {
        match self {
            Self::ChoosingModifier {
                scope, selection, ..
            } => Self::Selected { scope, selection },
            mode => mode,
        }
    }

    pub(super) fn modifier_draft(&self) -> Option<&ModifierDraft> {
        match self {
            Self::ChoosingModifier { draft, .. } => Some(draft),
            _ => None,
        }
    }

    pub(super) fn picker_target(&self) -> Option<PickerTarget> {
        match self {
            Self::PickerOpen {
                target,
                tap_disclosed: true,
                ..
            }
            | Self::Recording {
                target,
                tap_disclosed: true,
                ..
            } => Some(*target),
            _ => None,
        }
    }

    pub(super) fn toggle_recording(self, start: impl FnOnce() -> ShortcutRecorder) -> Self {
        match self {
            Self::PickerOpen {
                scope,
                selection,
                drafts,
                target,
                tap_disclosed,
            } => Self::Recording {
                scope,
                selection,
                drafts,
                target,
                tap_disclosed,
                _recorder: start(),
            },
            mode @ Self::Recording { .. } => mode.stop_recording(),
            mode => mode,
        }
    }

    pub(super) fn stop_recording(self) -> Self {
        match self {
            Self::Recording {
                scope,
                selection,
                drafts,
                target,
                tap_disclosed,
                ..
            } => Self::PickerOpen {
                scope,
                selection,
                drafts,
                target,
                tap_disclosed,
            },
            mode => mode,
        }
    }

    pub(super) fn selection(&self) -> Option<&Selection> {
        match self {
            Self::Idle { .. } => None,
            Self::Selected { selection, .. }
            | Self::PickerOpen { selection, .. }
            | Self::Recording { selection, .. }
            | Self::ChoosingModifier { selection, .. } => Some(selection),
        }
    }

    fn selection_mut(&mut self) -> Option<&mut Selection> {
        match self {
            Self::Idle { .. } => None,
            Self::Selected { selection, .. }
            | Self::PickerOpen { selection, .. }
            | Self::Recording { selection, .. }
            | Self::ChoosingModifier { selection, .. } => Some(selection),
        }
    }

    pub(super) fn control(&self) -> Option<MouseControlId> {
        self.selection().map(Selection::control)
    }

    pub(super) fn drafts(&self) -> Option<&PickerDrafts> {
        match self {
            Self::PickerOpen { drafts, .. } | Self::Recording { drafts, .. } => Some(drafts),
            _ => None,
        }
    }

    pub(super) fn drafts_mut(&mut self) -> Option<&mut PickerDrafts> {
        match self {
            Self::PickerOpen { drafts, .. } | Self::Recording { drafts, .. } => Some(drafts),
            _ => None,
        }
    }

    pub(super) fn is_recording(&self) -> bool {
        matches!(self, Self::Recording { .. })
    }

    #[cfg(test)]
    pub(super) fn tap_disclosed(&self) -> bool {
        self.picker_target().is_some()
    }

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
            Self::Selected { scope, selection } => Self::PickerOpen {
                scope,
                selection,
                drafts: PickerDrafts::default(),
                target: PickerTarget::Plain,
                tap_disclosed: false,
            },
            mode => mode,
        }
    }

    fn finish_rotation_editor_if_unneeded(self) -> Self {
        match self {
            Self::PickerOpen {
                scope,
                selection,
                tap_disclosed: false,
                ..
            }
            | Self::Recording {
                scope,
                selection,
                tap_disclosed: false,
                ..
            } => Self::Selected { scope, selection },
            Self::PickerOpen {
                scope,
                selection,
                drafts,
                target,
                tap_disclosed: true,
            }
            | Self::Recording {
                scope,
                selection,
                drafts,
                target,
                tap_disclosed: true,
                ..
            } => Self::PickerOpen {
                scope,
                selection,
                drafts,
                target,
                tap_disclosed: true,
            },
            mode => mode,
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

/// What the open picker's custom-action editors hold besides their text:
/// the Tap / Hold choice, the thumb-wheel direction a custom action binds,
/// and which editors rejected their last Add. A newly opened picker starts
/// from the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PickerDrafts {
    pub shortcut_mode: ShortcutMode,
    pub wheel_direction: ThumbwheelDirection,
    pub invalid: InvalidDrafts,
}

#[cfg(test)]
mod tests {
    use openlogi_core::binding::{Action, ButtonId};

    use super::super::hotspots::MouseControlId;
    use super::{EditorMode, EditorScope, PickerTarget, Selection};
    use crate::state::BindingLayer;

    #[test]
    fn modifier_editor_transition_boundary() {
        let back = MouseControlId::Button(ButtonId::Back);
        let forward = MouseControlId::Button(ButtonId::Forward);
        let choosing = EditorMode::default()
            .select(back)
            .open_picker(PickerTarget::AddModifier)
            .stage_modifier_action(ButtonId::Back, Action::ScrollDown);
        assert!(matches!(choosing, EditorMode::ChoosingModifier { .. }));
        assert!(choosing.modifier_draft().is_some());
        assert!(!choosing.is_recording());

        let other_button = choosing.select(forward);
        assert!(matches!(other_button, EditorMode::Selected { .. }));
        assert!(other_button.modifier_draft().is_none());

        let app_scope = EditorScope {
            editing_app: Some("com.example.editor".into()),
            ..EditorScope::default()
        };
        let in_app = EditorMode::default()
            .select(back)
            .open_picker(PickerTarget::Control)
            .set_scope(app_scope);
        assert!(matches!(in_app, EditorMode::Selected { .. }));
        let in_app = in_app.select(back).open_picker(PickerTarget::AddModifier);
        assert!(matches!(in_app, EditorMode::Selected { .. }));

        let shift_scope = EditorScope {
            layer: BindingLayer::GShift,
            ..EditorScope::default()
        };
        let in_shift = EditorMode::default()
            .select(back)
            .open_picker(PickerTarget::AddModifier)
            .set_scope(shift_scope);
        assert!(matches!(in_shift, EditorMode::Selected { .. }));
        let in_shift = in_shift.select(back).open_picker(PickerTarget::Shift);
        assert!(matches!(in_shift, EditorMode::Selected { .. }));

        let other_device = EditorScope {
            device_key: Some("another mouse".into()),
            ..EditorScope::default()
        };
        let switched = EditorMode::default()
            .select(back)
            .open_picker(PickerTarget::Control)
            .set_scope(other_device);
        assert!(matches!(switched, EditorMode::Idle { .. }));
    }

    #[test]
    fn rotation_presets_open_only_while_the_thumb_wheel_is_selected() {
        let idle = EditorMode::default().set_thumbwheel_presets(true);
        assert!(matches!(idle, EditorMode::Idle { .. }));

        let button = EditorMode::default()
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

        let wheel = EditorMode::default()
            .select(MouseControlId::ThumbwheelRotation)
            .set_thumbwheel_presets(true);
        assert!(
            wheel
                .selection()
                .is_some_and(Selection::thumbwheel_presets_open)
        );

        let kept = wheel
            .open_picker(PickerTarget::Plain)
            .set_thumbwheel_presets(false);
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
