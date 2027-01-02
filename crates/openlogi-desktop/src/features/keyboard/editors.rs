//! Inline editors for the parameterised power-user actions, shown inside the
//! config panel (the side inspector) once one is selected from the list.
//!
//! Each editor reuses the shared [`compact_panel`] surface. Draft state lives on
//! the [`FunctionRowView`] so it survives re-rendering. Closing the editor
//! returns to the action list; the panel itself closes when the key is
//! deselected.
//!
//! [`compact_panel`]: crate::features::binding_editor::compact_panel

#![expect(
    clippy::needless_pass_by_value,
    clippy::redundant_closure_for_method_calls,
    reason = "GPUI builders take owned Copy palette values; entity.update wants closures"
)]

use std::rc::Rc;

use super::function_row::{
    EditorOutcome, EditorState, EditorTransition, FunctionRowView, KeyTarget, bound_action,
    commit_key_action,
};
use crate::features::binding_editor::{PickFn, application_editor, compact_panel, divider, title};
use crate::state::AppState;
use crate::ui::components::control_input;
use crate::ui::theme::{Palette, Typography as _};
use gpui::{
    App, Entity, InteractiveElement as _, IntoElement, ParentElement, Styled, div,
    prelude::FluentBuilder as _, px,
};
use gpui_kit::component::{
    button::{Button, ButtonVariants},
    h_flex,
    input::InputState,
    v_flex,
};
use openlogi_core::binding::Action;

/// Which power-user editor is showing for the selected key.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PowerUserKind {
    CustomShortcut,
    OpenApplication,
    TypeText,
    RunAppleScript,
    RunShellCommand,
    Workflow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextEditorKind {
    TypeText,
    RunAppleScript,
    RunShellCommand,
}

impl TextEditorKind {
    pub(crate) const fn power_user_kind(self) -> PowerUserKind {
        match self {
            Self::TypeText => PowerUserKind::TypeText,
            Self::RunAppleScript => PowerUserKind::RunAppleScript,
            Self::RunShellCommand => PowerUserKind::RunShellCommand,
        }
    }

    /// The keyboard editor commits text directly, including empty text.
    pub(crate) fn action(self, text: String) -> Action {
        match self {
            Self::TypeText => Action::TypeText(text),
            Self::RunAppleScript => Action::RunAppleScript(text),
            Self::RunShellCommand => Action::RunShellCommand(text),
        }
    }

    /// Add-field editors require content; a command must contain more than whitespace.
    pub(crate) fn parse(self, text: String) -> Option<Action> {
        let empty = if self == Self::RunShellCommand {
            text.trim().is_empty()
        } else {
            text.is_empty()
        };
        (!empty).then(|| self.action(text))
    }
}

impl PowerUserKind {
    /// AppleScript is executable only by the macOS injector.
    pub(crate) fn is_available(self) -> bool {
        self != Self::RunAppleScript || cfg!(target_os = "macos")
    }

    pub(crate) fn heading_key(self) -> &'static str {
        match self {
            Self::CustomShortcut => "action_ring.custom_shortcut",
            Self::OpenApplication => "action_ring.open_application_or_folder",
            Self::TypeText => "actions.type_text_heading",
            Self::RunAppleScript => "actions.run_applescript_heading",
            Self::RunShellCommand => "actions.run_shell_command_heading",
            Self::Workflow => "actions.workflow_heading",
        }
    }
}

pub(crate) fn text_editor_placeholder(kind: PowerUserKind) -> gpui::SharedString {
    match kind {
        PowerUserKind::CustomShortcut => tr!("action_ring.shortcut_e_g_cmd_plus_shift_plus_p"),
        PowerUserKind::OpenApplication => tr!("action_ring.application_folder_path_or_url"),
        PowerUserKind::TypeText => tr!("actions.type_text_placeholder"),
        PowerUserKind::RunAppleScript => "display dialog \"Hello\"".into(),
        PowerUserKind::RunShellCommand => "echo hello".into(),
        PowerUserKind::Workflow => "".into(),
    }
}

pub(crate) fn text_editor_seed(action: Option<&Action>, kind: PowerUserKind) -> String {
    match (action, kind) {
        (Some(Action::CustomShortcut(combo)), PowerUserKind::CustomShortcut) => {
            combo.rendered_label()
        }
        (Some(Action::TypeText(text)), PowerUserKind::TypeText)
        | (Some(Action::RunAppleScript(text)), PowerUserKind::RunAppleScript)
        | (Some(Action::RunShellCommand(text)), PowerUserKind::RunShellCommand) => text.clone(),
        (Some(Action::OpenApplication(target)), PowerUserKind::OpenApplication) => {
            target.path().to_owned()
        }
        _ => String::new(),
    }
}

pub(super) fn editor_card(
    target: KeyTarget,
    editor: &EditorState,
    view: &Entity<FunctionRowView>,
    pal: Palette,
) -> gpui::Div {
    match editor {
        EditorState::Closed => compact_panel(pal)
            .w(px(300.))
            .child(title(tr!("keyboard.editor_unavailable"), pal)),
        EditorState::Workflow { editor, .. } => compact_panel(pal)
            .w(px(320.))
            .child(title(
                tr!("actions.workflow_key_summary", key => target.label()),
                pal,
            ))
            .child(divider(pal))
            .child(div().p_2().child(editor.clone())),
        EditorState::Application { input, invalid, .. } => {
            application_editor_card(target, input.clone(), *invalid, view, pal)
        }
        EditorState::CustomShortcut { input, invalid, .. } => text_editor_card(
            target,
            PowerUserKind::CustomShortcut,
            input.clone(),
            *invalid,
            view,
            pal,
        ),
        EditorState::Text { kind, input, .. } => text_editor_card(
            target,
            kind.power_user_kind(),
            input.clone(),
            false,
            view,
            pal,
        ),
    }
}

fn text_editor_card(
    target: KeyTarget,
    kind: PowerUserKind,
    text_state: Entity<InputState>,
    invalid: bool,
    view: &Entity<FunctionRowView>,
    pal: Palette,
) -> gpui::Div {
    let heading = tr!(kind.heading_key());
    let key_name = target.label();

    compact_panel(pal)
        .w(px(300.))
        .child(title(
            tr!("actions.action_key_summary", action => heading, key => key_name),
            pal,
        ))
        .child(divider(pal))
        .child(
            v_flex()
                .p_2()
                .gap_2()
                .child(
                    div()
                        .debug_selector(|| "key-editor-text-input".into())
                        .child(control_input(&text_state).cleanable(true)),
                )
                .when(invalid, |editor| {
                    editor.child(
                        div()
                            .debug_selector(|| "key-editor-text-error".into())
                            .text_caption()
                            .text_color(pal.text_danger)
                            .child(tr!("action_ring.custom_action_invalid_input")),
                    )
                })
                .child(editor_action_row(target, view)),
        )
}

fn application_editor_card(
    target: KeyTarget,
    text_state: Entity<InputState>,
    invalid: bool,
    view: &Entity<FunctionRowView>,
    pal: Palette,
) -> gpui::Div {
    let heading = tr!(PowerUserKind::OpenApplication.heading_key());
    let key_name = target.label();
    let view_pick = view.clone();
    let commit_target = target.clone();
    let on_pick: PickFn = Rc::new(move |action, _window, cx| {
        let outcome = view_pick.update(cx, |v, vcx| {
            let out = v.transition_editor(EditorTransition::CommitApplication {
                expected_target: &commit_target,
                picked: action,
            });
            vcx.notify();
            out
        });
        if let EditorOutcome::Commit {
            target: committed,
            action,
        } = outcome
        {
            AppState::apply(cx, |state| {
                let action = keep_application_name(bound_action(state, &committed), action);
                commit_key_action(state, &committed, Some(action))
            });
        }
    });
    let view_invalid = view.clone();
    let on_invalid = Rc::new(move |cx: &mut App| {
        view_invalid.update(cx, |v, vcx| v.mark_editor_invalid(vcx));
    });
    let view_cancel = view.clone();

    compact_panel(pal)
        .w(px(300.))
        .child(title(
            tr!("actions.action_key_summary", action => heading, key => key_name),
            pal,
        ))
        .child(divider(pal))
        .child(
            v_flex()
                .p_2()
                .gap_2()
                .child(application_editor(
                    "key-editor",
                    &text_state,
                    invalid,
                    on_invalid,
                    &on_pick,
                    pal,
                ))
                .child(
                    h_flex().justify_end().child(
                        Button::new("editor-cancel")
                            .ghost()
                            .label(tr!("common.cancel"))
                            .on_click(move |_e, _window, cx| {
                                view_cancel.update(cx, |v, vcx| v.close_editor(vcx));
                            }),
                    ),
                ),
        )
}

/// The shared editor only knows the path, so re-adding the bound path would
/// drop the target's saved display name. Keep the bound target in that case.
pub(crate) fn keep_application_name(bound: Option<Action>, picked: Action) -> Action {
    match (bound, &picked) {
        (Some(Action::OpenApplication(bound)), Action::OpenApplication(target))
            if bound.path() == target.path() =>
        {
            Action::OpenApplication(bound)
        }
        _ => picked,
    }
}

fn editor_action_row(target: KeyTarget, view: &Entity<FunctionRowView>) -> impl IntoElement {
    let view_save = view.clone();
    let view_cancel = view.clone();

    h_flex()
        .gap_2()
        .justify_end()
        .child(
            Button::new("editor-cancel")
                .ghost()
                .label(tr!("common.cancel"))
                .on_click(move |_e, _window, cx| {
                    view_cancel.update(cx, |v, vcx| v.close_editor(vcx));
                }),
        )
        .child(
            Button::new("editor-save")
                .debug_selector(|| "key-editor-save".into())
                .primary()
                .label(tr!("common.save"))
                .on_click(move |_e, _window, cx| {
                    let text = view_save
                        .read(cx)
                        .text_state()
                        .map_or_else(Default::default, |s| s.read(cx).value().to_string());
                    let outcome = view_save.update(cx, |v, vcx| {
                        let out = v.transition_editor(EditorTransition::CommitText {
                            expected_target: &target,
                            raw_text: text,
                        });
                        vcx.notify();
                        out
                    });
                    if let EditorOutcome::Commit {
                        target: committed,
                        action,
                    } = outcome
                    {
                        AppState::apply(cx, |state| {
                            commit_key_action(state, &committed, Some(action))
                        });
                    }
                }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use openlogi_core::binding::KeyCombo;

    #[test]
    fn text_editor_seed_only_uses_matching_power_user_action() {
        assert_eq!(
            text_editor_seed(
                Some(&Action::RunAppleScript(
                    "tell app \"Finder\" to activate".into()
                )),
                PowerUserKind::RunAppleScript,
            ),
            "tell app \"Finder\" to activate"
        );
        assert_eq!(
            text_editor_seed(
                Some(&Action::RunShellCommand("echo nope".into())),
                PowerUserKind::RunAppleScript,
            ),
            ""
        );
    }

    #[test]
    fn custom_shortcut_seed_parses_back_to_the_bound_chord() {
        let combo: KeyCombo = "Win+Shift+S".parse().expect("a valid chord");
        let seed = text_editor_seed(
            Some(&Action::CustomShortcut(combo.clone())),
            PowerUserKind::CustomShortcut,
        );
        assert_eq!(seed.parse::<KeyCombo>(), Ok(combo));
        assert_eq!(
            text_editor_seed(Some(&Action::Copy), PowerUserKind::CustomShortcut),
            ""
        );
    }
}
