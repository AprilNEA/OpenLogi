//! Retained workflow drafts shared by the keyboard, mouse and Actions Ring.

use std::rc::Rc;

use gpui::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement,
    Render, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled, Subscription,
    Window, div, prelude::FluentBuilder as _, rems,
};
use gpui_kit::component::{
    Disableable as _, IconName, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputEvent, InputState, Textarea, TextareaState},
    menu::{DropdownMenu as _, PopupMenuItem},
    scroll::ScrollableElement as _,
    v_flex,
};
use openlogi_core::app::AppProfileKey;
use openlogi_core::binding::{Action, KeyCombo, WorkflowStep};

use super::PickFn;
use crate::features::keyboard::editors::{PowerUserKind, text_editor_placeholder};
use crate::state::{AppState, BindingLayer, ConfigKey, DeviceRecord};
use crate::ui::components::{control_button, control_input, localize_placeholder};
use crate::ui::theme::{self, Typography as _};

type CancelFn = Rc<dyn Fn(&mut Window, &mut App)>;

/// The setting scope that a modal workflow draft must not outlive.
#[derive(Clone, Copy)]
pub(crate) enum WorkflowScope {
    Bindings,
    Ring,
}

#[derive(PartialEq, Eq)]
struct WorkflowTarget {
    device: Option<ConfigKey>,
    profile: Option<AppProfileKey>,
    layer: Option<BindingLayer>,
}

impl WorkflowScope {
    fn target(self, cx: &App) -> WorkflowTarget {
        let state = AppState::try_read(cx);
        WorkflowTarget {
            device: state
                .and_then(AppState::current_record)
                .map(DeviceRecord::device_key),
            profile: state
                .and_then(|state| match self {
                    Self::Bindings => state.editing_app(),
                    Self::Ring => state.editing_action_ring_app(),
                })
                .cloned(),
            layer: state.and_then(|state| match self {
                Self::Bindings => Some(state.binding_layer()),
                Self::Ring => None,
            }),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StepKind {
    TypeText,
    PressKey,
    Delay,
    AppleScript,
    Shell,
}

impl StepKind {
    const ALL: [Self; 5] = [
        Self::TypeText,
        Self::PressKey,
        Self::Delay,
        Self::AppleScript,
        Self::Shell,
    ];

    fn available(self) -> bool {
        self != Self::AppleScript || PowerUserKind::RunAppleScript.is_available()
    }

    fn label(self) -> SharedString {
        tr!(match self {
            Self::TypeText => "actions.workflow_step_type_text",
            Self::PressKey => "actions.workflow_step_press_key",
            Self::Delay => "actions.workflow_step_delay",
            Self::AppleScript => "actions.workflow_step_applescript",
            Self::Shell => "actions.workflow_step_shell",
        })
    }

    fn placeholder(self) -> SharedString {
        match self {
            Self::TypeText => text_editor_placeholder(PowerUserKind::TypeText),
            Self::PressKey => text_editor_placeholder(PowerUserKind::CustomShortcut),
            Self::Delay => tr!("actions.workflow_delay_placeholder"),
            Self::AppleScript => text_editor_placeholder(PowerUserKind::RunAppleScript),
            Self::Shell => text_editor_placeholder(PowerUserKind::RunShellCommand),
        }
    }

    fn parse(self, value: &str) -> Result<WorkflowStep, SharedString> {
        match self {
            Self::TypeText if !value.is_empty() => Ok(WorkflowStep::TypeText(value.into())),
            Self::TypeText => Err(tr!("actions.workflow_invalid_text")),
            Self::PressKey => value
                .parse::<KeyCombo>()
                .map(WorkflowStep::PressKey)
                .map_err(|_| tr!("actions.workflow_invalid_key")),
            Self::Delay => value
                .trim()
                .parse::<u64>()
                .map(|millis| WorkflowStep::Delay { millis })
                .map_err(|_| tr!("actions.workflow_invalid_delay")),
            Self::AppleScript | Self::Shell if value.trim().is_empty() => {
                Err(tr!("actions.workflow_invalid_command"))
            }
            Self::AppleScript => Ok(WorkflowStep::RunAppleScript(value.into())),
            Self::Shell => Ok(WorkflowStep::RunShellCommand(value.into())),
        }
    }
}

enum StepInput {
    Single(Entity<InputState>),
    Multiline(Entity<TextareaState>),
}

impl StepInput {
    fn value(&self, cx: &App) -> SharedString {
        match self {
            Self::Single(input) => input.read(cx).value(),
            Self::Multiline(input) => input.read(cx).value(),
        }
    }
}

struct DraftStep {
    id: usize,
    kind: StepKind,
    input: StepInput,
    _subscription: Subscription,
}

/// Owns draft inputs until the caller commits or discards the workflow.
pub(crate) struct WorkflowEditor {
    steps: Vec<DraftStep>,
    scroll: ScrollHandle,
    next_id: usize,
    on_pick: PickFn,
    on_cancel: CancelFn,
}

impl WorkflowEditor {
    pub(crate) fn new(
        current: Option<&Action>,
        on_pick: PickFn,
        on_cancel: CancelFn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut editor = Self {
            steps: Vec::new(),
            scroll: ScrollHandle::new(),
            next_id: 0,
            on_pick,
            on_cancel,
        };
        for step in current
            .and_then(|action| match action {
                Action::Workflow(steps) => Some(steps),
                _ => None,
            })
            .into_iter()
            .flatten()
            .cloned()
        {
            let (kind, value) = match step {
                WorkflowStep::TypeText(text) => (StepKind::TypeText, text),
                WorkflowStep::PressKey(combo) => (StepKind::PressKey, combo.rendered_label()),
                WorkflowStep::Delay { millis } => (StepKind::Delay, millis.to_string()),
                WorkflowStep::RunAppleScript(script) => (StepKind::AppleScript, script),
                WorkflowStep::RunShellCommand(command) => (StepKind::Shell, command),
            };
            editor.append(kind, value, window, cx);
        }
        editor
    }

    fn append(
        &mut self,
        kind: StepKind,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (input, subscription) = match kind {
            StepKind::PressKey | StepKind::Delay => {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(kind.placeholder())
                        .default_value(value)
                });
                let subscription = cx.subscribe(&input, |_, _, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                });
                (StepInput::Single(input), subscription)
            }
            StepKind::TypeText | StepKind::AppleScript | StepKind::Shell => {
                let input = cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .auto_grow(1, 4)
                        .placeholder(kind.placeholder())
                        .default_value(value)
                });
                let subscription = cx.subscribe(&input, |_, _, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                });
                (StepInput::Multiline(input), subscription)
            }
        };
        self.steps.push(DraftStep {
            id: self.next_id,
            kind,
            input,
            _subscription: subscription,
        });
        self.next_id += 1;
    }

    fn add(&mut self, kind: StepKind, window: &mut Window, cx: &mut Context<Self>) {
        let value = if kind == StepKind::Delay { "0" } else { "" };
        self.append(kind, value.into(), window, cx);
        self.scroll.scroll_to_item(self.steps.len() - 1);
        if let Some(step) = self.steps.last() {
            match &step.input {
                StepInput::Single(input) => input.update(cx, |input, cx| input.focus(window, cx)),
                StepInput::Multiline(input) => {
                    input.update(cx, |input, cx| input.focus(window, cx));
                }
            }
        }
        cx.notify();
    }

    fn move_step(&mut self, id: usize, offset: isize, cx: &mut Context<Self>) {
        if let Some(index) = self.steps.iter().position(|step| step.id == id)
            && let Some(next) = index.checked_add_signed(offset)
            && next < self.steps.len()
        {
            self.steps.swap(index, next);
            cx.notify();
        }
    }

    fn remove(&mut self, id: usize, cx: &mut Context<Self>) {
        self.steps.retain(|step| step.id != id);
        cx.notify();
    }

    fn parsed(&self, cx: &App) -> Option<Vec<WorkflowStep>> {
        if self.steps.is_empty() {
            return None;
        }
        self.steps
            .iter()
            .map(|step| step.kind.parse(&step.input.value(cx)).ok())
            .collect()
    }

    fn save(&self, window: &mut Window, cx: &mut App) {
        if let Some(steps) = self.parsed(cx) {
            (self.on_pick)(Action::Workflow(steps), window, cx);
        }
    }

    fn step_row(
        &self,
        index: usize,
        step: &DraftStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let pal = theme::palette(cx);
        let id = step.id;
        let label = step.kind.label();
        let error = step.kind.parse(&step.input.value(cx)).err();
        let input = match &step.input {
            StepInput::Single(input) => {
                localize_placeholder(input, step.kind.placeholder(), window, cx);
                control_input(input)
                    .aria_label(label.clone())
                    .cleanable(true)
                    .into_any_element()
            }
            StepInput::Multiline(input) => {
                let placeholder = step.kind.placeholder();
                if *input.read(cx).presentation().placeholder() != placeholder {
                    input.update(cx, |input, cx| {
                        input.set_placeholder(placeholder, window, cx);
                    });
                }
                Textarea::new(input)
                    .small()
                    .aria_label(label.clone())
                    .into_any_element()
            }
        };
        v_flex()
            .id(("workflow-step", id))
            .gap_1p5()
            .py_2()
            .border_b_1()
            .border_color(pal.border)
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .text_body()
                            .child(format!("{}. {label}", index + 1)),
                    )
                    .children(
                        vec![
                            Button::new(("workflow-up", id))
                                .debug_selector(move || format!("workflow-up-{id}"))
                                .icon(IconName::ArrowUp)
                                .accessibility_label(tr!("actions.workflow_move_up"))
                                .tooltip(tr!("actions.workflow_move_up"))
                                .disabled(index == 0)
                                .on_click(cx.listener(move |editor, _, _, cx| {
                                    editor.move_step(id, -1, cx);
                                })),
                            Button::new(("workflow-down", id))
                                .debug_selector(move || format!("workflow-down-{id}"))
                                .icon(IconName::ArrowDown)
                                .accessibility_label(tr!("actions.workflow_move_down"))
                                .tooltip(tr!("actions.workflow_move_down"))
                                .disabled(index + 1 == self.steps.len())
                                .on_click(cx.listener(move |editor, _, _, cx| {
                                    editor.move_step(id, 1, cx);
                                })),
                            Button::new(("workflow-remove", id))
                                .debug_selector(move || format!("workflow-remove-{id}"))
                                .icon(IconName::Close)
                                .accessibility_label(tr!("actions.workflow_remove"))
                                .tooltip(tr!("actions.workflow_remove"))
                                .on_click(
                                    cx.listener(move |editor, _, _, cx| editor.remove(id, cx)),
                                ),
                        ]
                        .into_iter()
                        .map(|button| button.ghost().small()),
                    ),
            )
            .child(
                div()
                    .debug_selector(move || format!("workflow-step-input-{id}"))
                    .child(input),
            )
            .when_some(error, |row, error| {
                row.child(
                    div()
                        .debug_selector(move || format!("workflow-step-error-{id}"))
                        .text_caption()
                        .text_color(pal.text_danger)
                        .child(error),
                )
            })
            .when(!step.kind.available(), |row| {
                row.child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(tr!("actions.workflow_step_unavailable")),
                )
            })
    }
}

impl Render for WorkflowEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let valid = self.parsed(cx).is_some();
        let view = cx.entity();
        let on_cancel = self.on_cancel.clone();
        let add = control_button("workflow-add")
            .debug_selector(|| "workflow-add".into())
            .label(tr!("actions.add_workflow_step"))
            .icon(IconName::Plus)
            .dropdown_menu_with_anchor(gpui::Anchor::TopLeft, move |menu, _, _| {
                StepKind::ALL
                    .into_iter()
                    .filter(|kind| kind.available())
                    .fold(menu, |menu, kind| {
                        let view = view.clone();
                        menu.item(PopupMenuItem::new(kind.label()).on_click(
                            move |_, window, cx| {
                                let view = view.clone();
                                window.defer(cx, move |window, cx| {
                                    view.update(cx, |editor, cx| editor.add(kind, window, cx));
                                });
                            },
                        ))
                    })
            });
        v_flex()
            .debug_selector(|| "workflow-editor".into())
            .tab_group()
            .gap_2()
            .min_w_0()
            .child(add)
            .child(
                div()
                    .id("workflow-steps")
                    .max_h(rems(18.))
                    .track_scroll(&self.scroll)
                    .overflow_y_scrollbar()
                    .children(
                        self.steps
                            .iter()
                            .enumerate()
                            .map(|(index, step)| self.step_row(index, step, window, cx)),
                    ),
            )
            .when(!valid, |editor| {
                editor.child(
                    div()
                        .debug_selector(|| "workflow-status".into())
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(if self.steps.is_empty() {
                            tr!("actions.workflow_empty")
                        } else {
                            tr!("actions.workflow_invalid")
                        }),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("workflow-cancel")
                            .debug_selector(|| "workflow-cancel".into())
                            .ghost()
                            .label(tr!("common.cancel"))
                            .on_click(move |_, window, cx| on_cancel(window, cx)),
                    )
                    .child(
                        Button::new("workflow-save")
                            .debug_selector(|| "workflow-save".into())
                            .primary()
                            .label(tr!("actions.save_workflow"))
                            .disabled(!valid)
                            .on_click(cx.listener(|editor, _, window, cx| editor.save(window, cx))),
                    ),
            )
    }
}

/// Opens the same draft editor used inline by the keyboard without committing an empty action.
pub(crate) fn workflow_button(
    current: Option<&Action>,
    on_pick: &PickFn,
    scope: WorkflowScope,
) -> impl IntoElement + use<> {
    let editing = matches!(current, Some(Action::Workflow(_)));
    let current = current.cloned();
    let on_pick = on_pick.clone();
    control_button("edit-workflow")
        .debug_selector(|| "edit-workflow".into())
        .label(if editing {
            tr!("actions.workflow_edit")
        } else {
            tr!("actions.workflow")
        })
        .on_click(move |_, window, cx| {
            let target = scope.target(cx);
            let on_pick = on_pick.clone();
            let editor = cx.new(|cx| {
                WorkflowEditor::new(
                    current.as_ref(),
                    Rc::new(move |action, window, cx| {
                        if scope.target(cx) == target {
                            on_pick(action, window, cx);
                        }
                        window.close_dialog(cx);
                    }),
                    Rc::new(Window::close_dialog),
                    window,
                    cx,
                )
            });
            window.open_dialog(cx, move |dialog, window, _| {
                let submit = editor.clone();
                dialog
                    .w(rems(30.).to_pixels(window.rem_size()))
                    .title(tr!("actions.workflow_heading"))
                    .child(editor.clone())
                    .on_ok(move |_, window, cx| {
                        submit.update(cx, |editor, cx| editor.save(window, cx));
                        false
                    })
            });
        })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext, px, size};

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    #[gpui::test]
    fn workflow_preserves_all_step_payloads_on_save(cx: &mut TestAppContext) {
        let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
        cx.update(gpui_kit::init);
        let current = Action::Workflow(vec![
            WorkflowStep::TypeText("first\nsecond 中文 🦀\t".into()),
            WorkflowStep::PressKey("Win+Alt+K".parse().unwrap()),
            WorkflowStep::Delay { millis: u64::MAX },
            WorkflowStep::RunAppleScript("beep\ndelay 2".into()),
            WorkflowStep::RunShellCommand("printf 'one'\nprintf 'two'".into()),
        ]);
        let saved = Rc::new(RefCell::new(None));
        let result = saved.clone();
        let (_, cx) = cx.add_window_view(|window, cx| {
            WorkflowEditor::new(
                Some(&current),
                Rc::new(move |action, _, _| *result.borrow_mut() = Some(action)),
                Rc::new(|_, _| {}),
                window,
                cx,
            )
        });
        cx.simulate_resize(size(px(640.), px(700.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        click(cx, "workflow-save");
        assert_eq!(*saved.borrow(), Some(current));
    }

    #[gpui::test]
    fn workflow_refuses_invalid_fields_and_empty_drafts(cx: &mut TestAppContext) {
        let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
        cx.update(gpui_kit::init);
        for (step, inputs) in [
            (
                WorkflowStep::Delay { millis: 2 },
                vec!["-1", "1.5", "18446744073709551616"],
            ),
            (
                WorkflowStep::PressKey("Ctrl+K".parse().unwrap()),
                vec!["Ctrl+Shift", "not-a-key"],
            ),
            (
                WorkflowStep::RunShellCommand("echo hi".into()),
                vec!["  \t "],
            ),
            (WorkflowStep::TypeText("hello".into()), vec![""]),
        ] {
            let current = Action::Workflow(vec![step]);
            let saved = Rc::new(RefCell::new(None));
            let result = saved.clone();
            let (_, visual) = cx.add_window_view(|window, cx| {
                WorkflowEditor::new(
                    Some(&current),
                    Rc::new(move |action, _, _| *result.borrow_mut() = Some(action)),
                    Rc::new(|_, _| {}),
                    window,
                    cx,
                )
            });
            visual.simulate_resize(size(px(640.), px(700.)));
            visual.update(|window, cx| window.draw(cx).clear(cx));
            for value in inputs {
                click(visual, "workflow-step-input-0");
                visual.simulate_keystrokes(if cfg!(target_os = "macos") {
                    "cmd-a"
                } else {
                    "ctrl-a"
                });
                visual.simulate_keystrokes("backspace");
                visual.simulate_input(value);
                visual.update(|window, cx| window.draw(cx).clear(cx));
                assert!(
                    visual.debug_bounds("workflow-step-error-0").is_some(),
                    "invalid field: {value:?}"
                );
                click(visual, "workflow-save");
                assert_eq!(*saved.borrow(), None, "invalid field: {value:?}");
            }
            click(visual, "workflow-remove-0");
            assert!(visual.debug_bounds("workflow-step-input-0").is_none());
            click(visual, "workflow-save");
            assert_eq!(*saved.borrow(), None, "an empty draft cannot commit");
            visual.update(|window, _| window.remove_window());
        }
    }

    struct ModalWorkflow {
        scope: WorkflowScope,
        on_pick: PickFn,
    }

    impl Render for ModalWorkflow {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            workflow_button(
                Some(&Action::Workflow(vec![WorkflowStep::Delay { millis: 37 }])),
                &self.on_pick,
                self.scope,
            )
        }
    }

    #[gpui::test]
    fn modal_workflow_saves_only_in_the_scope_that_opened_it(cx: &mut TestAppContext) {
        use crate::state::tests::{direct_inventory, state_with_inventory};
        use gpui_kit::component::Root;
        use openlogi_core::config::Config;

        let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        for scope in [WorkflowScope::Bindings, WorkflowScope::Ring] {
            let (state, _commands) = state_with_inventory(
                Config::default(),
                &[
                    direct_inventory([1, 2, 3, 4].into()),
                    direct_inventory([5, 6, 7, 8].into()),
                ],
            );
            cx.update(|cx| {
                let state = cx.new(|_| state);
                AppState::set_global(state, cx);
            });
            let saved = Rc::new(RefCell::new(None));
            let result = saved.clone();
            let (_, visual) = cx.add_window_view(|window, cx| {
                let view = cx.new(|_| ModalWorkflow {
                    scope,
                    on_pick: Rc::new(move |action, _, _| *result.borrow_mut() = Some(action)),
                });
                Root::new(view, window, cx)
            });
            visual.simulate_resize(size(px(800.), px(700.)));
            visual.update(|window, cx| window.draw(cx).clear(cx));

            for change in ["profile", "device", "unchanged"] {
                click(visual, "edit-workflow");
                visual.run_until_parked();
                visual.update(|window, cx| window.draw(cx).clear(cx));
                assert!(visual.debug_bounds("workflow-step-input-0").is_some());
                visual.update(|_, cx| match change {
                    "profile" => AppState::apply(cx, |state| match scope {
                        WorkflowScope::Bindings => state.set_editing_app(Some("editor".into())),
                        WorkflowScope::Ring => {
                            state.set_editing_action_ring_app(Some("editor".into()))
                        }
                    }),
                    "device" => AppState::apply(cx, |state| {
                        state.select_device(1 - state.selected_device_index().unwrap())
                    }),
                    _ => {}
                });
                click(visual, "workflow-step-input-0");
                visual.simulate_keystrokes("enter");
                visual.run_until_parked();
                visual.update(|window, cx| window.draw(cx).clear(cx));
                assert!(visual.debug_bounds("workflow-editor").is_none());
                if change == "unchanged" {
                    assert_eq!(
                        *saved.borrow(),
                        Some(Action::Workflow(vec![WorkflowStep::Delay { millis: 37 }]))
                    );
                } else {
                    assert_eq!(
                        *saved.borrow(),
                        None,
                        "a draft cannot follow a new {change}"
                    );
                }
            }
            visual.update(|window, _| window.remove_window());
        }
    }
}
