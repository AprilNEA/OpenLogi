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
use crate::features::binding_editor::{
    PickFn, application_editor, compact_panel, divider, editor_scroll_list, title,
};
use crate::state::AppState;
use crate::ui::components::{MenuRow, control_button, control_input};
use crate::ui::theme::{self, Palette, Typography as _};
use gpui::{
    App, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement, RenderOnce,
    StatefulInteractiveElement as _, Styled, Window, div, prelude::FluentBuilder as _, px, svg,
};
use gpui_kit::component::{
    Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants},
    h_flex,
    input::InputState,
    v_flex,
};
use openlogi_core::binding::{Action, KeyCombo, WorkflowStep};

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

pub(crate) fn workflow_editor_seed(action: Option<&Action>) -> Vec<WorkflowStep> {
    match action {
        Some(Action::Workflow(steps)) => steps.clone(),
        _ => Vec::new(),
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
        EditorState::Workflow { steps, .. } => {
            workflow_editor_card(target, steps.clone(), view, pal)
        }
        EditorState::Application { input, invalid, .. } => match input.clone() {
            Some(state) => application_editor_card(target, state, *invalid, view, pal),
            None => compact_panel(pal)
                .w(px(300.))
                .child(title(tr!("keyboard.editor_unavailable"), pal)),
        },
        EditorState::CustomShortcut { input, invalid, .. } => match input.clone() {
            Some(state) => text_editor_card(
                target,
                PowerUserKind::CustomShortcut,
                state,
                *invalid,
                view,
                pal,
            ),
            None => compact_panel(pal)
                .w(px(300.))
                .child(title(tr!("keyboard.editor_unavailable"), pal)),
        },
        EditorState::Text { kind, input, .. } => match input.clone() {
            Some(state) => {
                text_editor_card(target, kind.power_user_kind(), state, false, view, pal)
            }
            None => compact_panel(pal)
                .w(px(300.))
                .child(title(tr!("keyboard.editor_unavailable"), pal)),
        },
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
                        control_button("editor-cancel")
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
fn keep_application_name(bound: Option<Action>, picked: Action) -> Action {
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
            control_button("editor-cancel")
                .ghost()
                .label(tr!("common.cancel"))
                .on_click(move |_e, _window, cx| {
                    view_cancel.update(cx, |v, vcx| v.close_editor(vcx));
                }),
        )
        .child(
            control_button("editor-save")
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

fn workflow_editor_card(
    target: KeyTarget,
    steps: Vec<WorkflowStep>,
    view: &Entity<FunctionRowView>,
    pal: Palette,
) -> gpui::Div {
    let key_name = target.label();

    let rows = steps
        .into_iter()
        .enumerate()
        .map(|(idx, step)| WorkflowStepRow {
            idx,
            step,
            view: view.clone(),
        });

    compact_panel(pal)
        .w(px(320.))
        .child(title(
            tr!("actions.workflow_key_summary", key => key_name),
            pal,
        ))
        .child(divider(pal))
        .child(editor_scroll_list("workflow-steps", rows))
        .child(
            h_flex()
                .p_2()
                .gap_2()
                .justify_between()
                .child(
                    Button::new("wf-add-step")
                        .ghost()
                        .small()
                        .label(tr!("actions.add_workflow_step"))
                        .on_click({
                            let v = view.clone();
                            move |_e, _w, cx| {
                                v.update(cx, |v, vcx| {
                                    v.push_workflow_step(
                                        WorkflowStep::TypeText(String::new()),
                                        vcx,
                                    );
                                });
                            }
                        }),
                )
                .child(
                    control_button("wf-save")
                        .primary()
                        .label(tr!("actions.save_workflow"))
                        .on_click({
                            let v = view.clone();
                            move |_e, _window, cx| {
                                let outcome = v.update(cx, |v, vcx| {
                                    let out =
                                        v.transition_editor(EditorTransition::CommitWorkflow {
                                            expected_target: &target,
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
                            }
                        }),
                ),
        )
}

#[derive(IntoElement)]
struct WorkflowStepRow {
    idx: usize,
    step: WorkflowStep,
    view: Entity<FunctionRowView>,
}

impl RenderOnce for WorkflowStepRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (type_label, glyph): (gpui::SharedString, &'static str) = match &self.step {
            WorkflowStep::TypeText(_) => (
                tr!("actions.workflow_step_type_text"),
                "action-icons/keyboard.svg",
            ),
            WorkflowStep::PressKey(_) => (
                tr!("actions.workflow_step_press_key"),
                "action-icons/keyboard.svg",
            ),
            WorkflowStep::Delay { .. } => (
                tr!("actions.workflow_step_delay"),
                "action-icons/chevrons-right.svg",
            ),
            WorkflowStep::RunAppleScript(_) => (
                tr!("actions.workflow_step_applescript"),
                "action-icons/terminal.svg",
            ),
            WorkflowStep::RunShellCommand(_) => (
                tr!("actions.workflow_step_shell"),
                "action-icons/terminal.svg",
            ),
        };
        let pal = theme::palette(cx);
        let view_remove = self.view;
        let aria_label = format!("{type_label}: {}", step_preview_text(&self.step));

        MenuRow::new(("wf-step", self.idx))
            .aria_label(aria_label)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        svg()
                            .path(glyph)
                            .size_4()
                            .flex_none()
                            .text_color(pal.text_muted),
                    )
                    .child(
                        div()
                            .text_caption()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(pal.text_muted)
                            .child(type_label),
                    )
                    .child(div().flex_1().child(step_preview(&self.step, pal))),
            )
            .child(
                Icon::new(IconName::Close)
                    .size_3()
                    .text_color(pal.text_muted),
            )
            .on_click(move |_e, _w, cx| {
                view_remove.update(cx, |v, vcx| v.remove_workflow_step(self.idx, vcx));
            })
    }
}

/// Shared by [`step_preview`] (sighted) and [`WorkflowStepRow`]'s accessible
/// name (screen readers), so both stay in sync.
fn step_preview_text(step: &WorkflowStep) -> String {
    match step {
        WorkflowStep::TypeText(s) => {
            if s.is_empty() {
                "…".to_string()
            } else {
                format!("“{s}”")
            }
        }
        WorkflowStep::PressKey(k) => key_combo_preview(k),
        WorkflowStep::Delay { millis } => format!("{millis} ms"),
        WorkflowStep::RunAppleScript(s) | WorkflowStep::RunShellCommand(s) => {
            if s.is_empty() {
                "…".to_string()
            } else {
                s.clone()
            }
        }
    }
}

fn step_preview(step: &WorkflowStep, pal: Palette) -> impl IntoElement {
    div()
        .text_caption()
        .text_color(pal.text_primary)
        .child(step_preview_text(step))
}

fn key_combo_preview(combo: &KeyCombo) -> String {
    combo.rendered_label()
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn workflow_editor_seed_only_uses_workflow_action() {
        let steps = vec![WorkflowStep::TypeText("hello".into())];
        assert_eq!(
            workflow_editor_seed(Some(&Action::Workflow(steps.clone()))),
            steps
        );
        assert!(
            workflow_editor_seed(Some(&Action::RunAppleScript(
                "display dialog \"Hello\"".into()
            )))
            .is_empty()
        );
    }
}
