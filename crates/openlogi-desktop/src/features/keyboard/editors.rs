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
    FieldSpec, PickFn, ShortcutField, add_field, application_field, compact_panel,
    editor_scroll_list,
};
use crate::state::AppState;
use crate::ui::components::MenuRow;
use crate::ui::theme::{self, Palette, Typography as _};
use gpui::{
    App, Entity, FontWeight, IntoElement, ParentElement, RenderOnce,
    StatefulInteractiveElement as _, Styled, Window, div, svg,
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

impl PowerUserKind {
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

/// Render the editor card for `editor`, replacing the panel's action list.
pub(super) fn editor_card(
    target: KeyTarget,
    editor: &EditorState,
    view: &Entity<FunctionRowView>,
    pal: Palette,
    cx: &App,
) -> gpui::Div {
    let key_name = target.label();
    let kind = match editor {
        EditorState::Closed => return compact_panel(pal),
        EditorState::Workflow { .. } => PowerUserKind::Workflow,
        EditorState::Application { .. } => PowerUserKind::OpenApplication,
        EditorState::CustomShortcut { .. } => PowerUserKind::CustomShortcut,
        EditorState::Text { kind, .. } => kind.power_user_kind(),
    };
    let cancel = view.clone();
    let body = match editor {
        EditorState::Closed => compact_panel(pal).child(tr!("keyboard.editor_unavailable")),
        EditorState::Workflow { steps, .. } => workflow_editor_card(target, steps.clone(), view),
        EditorState::Application { input, invalid, .. } => match input.clone() {
            Some(state) => application_editor_card(target, state, *invalid, view, pal),
            None => v_flex().child(tr!("keyboard.editor_unavailable")),
        },
        EditorState::CustomShortcut { field, .. } => match field {
            Some(field) => {
                let current =
                    AppState::try_read(cx).and_then(|state| match bound_action(state, &target) {
                        Some(Action::CustomShortcut(combo)) => Some(combo),
                        _ => None,
                    });
                let view = view.clone();
                v_flex().child(
                    ShortcutField::new("key-editor", field, move |combo, _, cx| {
                        let outcome = view.update(cx, |view, cx| {
                            let outcome =
                                view.transition_editor(EditorTransition::CommitShortcut {
                                    expected_target: &target,
                                    combo,
                                });
                            cx.notify();
                            outcome
                        });
                        if let EditorOutcome::Commit { target, action } = outcome {
                            AppState::apply(cx, |state| {
                                commit_key_action(state, &target, Some(action))
                            });
                        }
                    })
                    .current(current),
                )
            }
            None => v_flex().child(tr!("keyboard.editor_unavailable")),
        },
        EditorState::Text { input, .. } => match input.clone() {
            Some(state) => text_editor_card(target, kind, state, view, pal),
            None => v_flex().child(tr!("keyboard.editor_unavailable")),
        },
    };
    compact_panel(pal)
        .w_full()
        .min_w_0()
        .max_h_full()
        .p_4()
        .gap_4()
        .child(
            h_flex()
                .items_start()
                .gap_2()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .text_subheading()
                                .text_color(pal.text_primary)
                                .child(tr!(kind.heading_key())),
                        )
                        .child(
                            div()
                                .text_caption()
                                .text_color(pal.text_muted)
                                .child(key_name),
                        ),
                )
                .child(
                    Button::new("editor-cancel")
                        .ghost()
                        .small()
                        .label(tr!("common.cancel"))
                        .on_click(move |_, _, cx| {
                            cancel.update(cx, |view, cx| view.close_editor(cx));
                        }),
                ),
        )
        .child(body)
}

/// The plain-text editors share a field and commit action.
fn text_editor_card(
    target: KeyTarget,
    kind: PowerUserKind,
    text_state: Entity<InputState>,
    view: &Entity<FunctionRowView>,
    pal: Palette,
) -> gpui::Div {
    let view = view.clone();
    add_field(
        FieldSpec {
            id_prefix: "key-editor",
            field: "text",
            label: tr!(kind.heading_key()),
            placeholder: text_editor_placeholder(kind),
        },
        &text_state,
        false,
        move |text, _, cx| {
            let outcome = view.update(cx, |view, cx| {
                let outcome = view.transition_editor(EditorTransition::CommitText {
                    expected_target: &target,
                    raw_text: text,
                });
                cx.notify();
                outcome
            });
            if let EditorOutcome::Commit { target, action } = outcome {
                AppState::apply(cx, |state| commit_key_action(state, &target, Some(action)));
            }
        },
        pal,
    )
}

/// The key inspector's "Open Application or Folder" editor, committing to
/// the key on Add, with a Cancel back to the list.
fn application_editor_card(
    target: KeyTarget,
    text_state: Entity<InputState>,
    invalid: bool,
    view: &Entity<FunctionRowView>,
    pal: Palette,
) -> gpui::Div {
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
    v_flex().child(application_field(
        "key-editor",
        &text_state,
        invalid,
        on_invalid,
        &on_pick,
        pal,
    ))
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

/// The Workflow editor: a list of steps with add/remove.
fn workflow_editor_card(
    target: KeyTarget,
    steps: Vec<WorkflowStep>,
    view: &Entity<FunctionRowView>,
) -> gpui::Div {
    let has_steps = !steps.is_empty();
    let rows = steps
        .into_iter()
        .enumerate()
        .map(|(idx, step)| WorkflowStepRow {
            idx,
            step,
            view: view.clone(),
        });

    v_flex()
        .gap_4()
        .children(has_steps.then(|| editor_scroll_list("workflow-steps", rows)))
        .child(
            h_flex()
                .gap_2()
                .justify_between()
                .child(
                    Button::new("wf-add-step")
                        .ghost()
                        .small()
                        .px_0()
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
                    Button::new("wf-save")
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

/// One Workflow step row: type chip + payload preview + remove button.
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

/// The step's visible/announced payload preview — a text step's content, a
/// key combo's rendered label, or a delay's duration. Shared by
/// [`step_preview`] (sighted) and [`WorkflowStepRow`]'s accessible name
/// (screen readers), so both stay in sync.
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
