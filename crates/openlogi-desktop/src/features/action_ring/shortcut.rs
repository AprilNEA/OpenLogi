//! Inline editor for a Shortcut action in the selected device, profile, and slot.

use super::items::ShortcutItem;
use crate::{
    features::keyboard::editors::{PowerUserKind, text_editor_placeholder, text_editor_seed},
    services::ipc::Command,
    state::{AppState, DeviceKey},
    ui::components::{control_input, localize_placeholder},
    ui::theme::{self, FocusRingStyle as _, Palette, Typography as _},
};
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, div, prelude::FluentBuilder as _,
};
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputEvent, InputState},
    v_flex,
};
use openlogi_core::binding::{
    Action, ActionRingConfig, ActionRingEntry, ActionRingLayout, ActionRingSlot,
    shortcut_recording::RecordingError,
};

#[derive(PartialEq, Eq)]
pub(super) struct Scope {
    device: Option<DeviceKey>,
    app: Option<String>,
    slot: ActionRingSlot,
    pub(super) item: &'static ShortcutItem,
    action: Action,
}

impl Scope {
    pub(super) fn for_entry(
        slot: ActionRingSlot,
        entry: Option<&ActionRingEntry>,
        cx: &App,
    ) -> Option<Self> {
        let action = entry?.action();
        let item = ShortcutItem::for_action(action)?;
        let state = AppState::try_read(cx);
        Some(Self {
            device: state
                .and_then(AppState::current_record)
                .map(crate::state::DeviceRecord::device_key),
            app: state
                .and_then(AppState::editing_action_ring_app)
                .map(str::to_owned),
            slot,
            item,
            action: action.clone(),
        })
    }
    fn current_layout(&self, cx: &App) -> Option<(ActionRingConfig, ActionRingLayout)> {
        let snapshot = AppState::try_read(cx)?.action_ring_editor_state();
        let current = Self::for_entry(self.slot, snapshot.1.slots.get(&self.slot), cx)?;
        (current == *self).then_some(snapshot)
    }
}

struct EditFocus {
    handle: FocusHandle,
    _blur: Subscription,
    _window: Subscription,
}

impl EditFocus {
    fn new(handle: FocusHandle, window: &mut Window, cx: &mut Context<ShortcutEditor>) -> Self {
        window.focus(&handle, cx);
        let source = handle.clone();
        let blur = cx.on_focus_out(&handle, window, move |this, _, window, cx| {
            this.transition(EditEvent::Cancel(&source), window, cx);
        });
        let source = handle.clone();
        let activation = cx.observe_window_activation(window, move |this, window, cx| {
            if !window.is_window_active() {
                this.transition(EditEvent::Cancel(&source), window, cx);
            }
        });
        Self {
            handle,
            _blur: blur,
            _window: activation,
        }
    }
}

enum EditorState {
    Idle,
    Recording {
        focus: EditFocus,
        _task: Task<()>,
        _keys: Subscription,
    },
    EditingText {
        focus: EditFocus,
        input: Entity<InputState>,
        invalid: bool,
        _events: Subscription,
    },
    RecordingFailed(&'static str),
}

impl EditorState {
    fn focus(&self) -> Option<&FocusHandle> {
        match self {
            Self::Recording { focus, .. } | Self::EditingText { focus, .. } => Some(&focus.handle),
            _ => None,
        }
    }

    fn error(&self) -> Option<&'static str> {
        match self {
            Self::EditingText { invalid: true, .. } => {
                Some("action_ring.custom_action_invalid_input")
            }
            Self::RecordingFailed(error) => Some(error),
            _ => None,
        }
    }
}

enum EditEvent<'a> {
    Start,
    Cancel(&'a FocusHandle),
    Submit(&'a Entity<InputState>),
    Recorded(&'a FocusHandle, openlogi_ipc::RecordedShortcut),
}

pub(super) struct ShortcutEditor {
    pub(super) scope: Scope,
    state: EditorState,
}

impl ShortcutEditor {
    pub(super) fn new(scope: Scope) -> Self {
        Self {
            scope,
            state: EditorState::Idle,
        }
    }

    fn transition(&mut self, event: EditEvent<'_>, window: &mut Window, cx: &mut Context<Self>) {
        self.state = match (&mut self.state, event) {
            (EditorState::Idle | EditorState::RecordingFailed(_), EditEvent::Start) => {
                if let Some(kind) = self.scope.item.text {
                    self.edit_text(kind, window, cx)
                } else {
                    Self::record_keys(window, cx)
                }
            }
            (state, EditEvent::Cancel(source)) if state.focus() == Some(source) => {
                EditorState::Idle
            }
            (
                EditorState::EditingText {
                    focus,
                    input,
                    invalid,
                    ..
                },
                EditEvent::Submit(source),
            ) if input == source
                && focus.handle.is_focused(window)
                && window.is_window_active() =>
            {
                if self.scope.current_layout(cx).is_some() {
                    let text = input.read(cx).value().to_string();
                    let Some(action) = self.scope.item.apply_text(text, &self.scope.action) else {
                        *invalid = true;
                        cx.notify();
                        return;
                    };
                    self.commit(action, cx);
                }
                window.blur(cx);
                EditorState::Idle
            }
            (EditorState::Recording { focus, .. }, EditEvent::Recorded(source, result))
                if &focus.handle == source =>
            {
                if source.is_focused(window) && window.is_window_active() {
                    let error = self.finish(result, cx);
                    window.blur(cx);
                    error.map_or(EditorState::Idle, EditorState::RecordingFailed)
                } else {
                    EditorState::Idle
                }
            }
            _ => return,
        };
        cx.notify();
    }

    fn edit_text(
        &self,
        kind: PowerUserKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> EditorState {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(text_editor_placeholder(kind))
                .default_value(text_editor_seed(Some(&self.scope.action), kind))
        });
        let focus = EditFocus::new(input.read(cx).focus_handle(cx), window, cx);
        let events = cx.subscribe_in(
            &input,
            window,
            |this, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.transition(EditEvent::Submit(input), window, cx);
                }
            },
        );
        EditorState::EditingText {
            focus,
            input,
            invalid: false,
            _events: events,
        }
    }

    fn record_keys(window: &mut Window, cx: &mut Context<Self>) -> EditorState {
        let (reply, result) = tokio::sync::oneshot::channel();
        let sent = AppState::try_read(cx)
            .is_some_and(|s| s.ipc_sender().send(Command::RecordShortcut(reply)).is_ok());
        if !sent {
            return EditorState::RecordingFailed("action_ring.recording_unavailable");
        }
        let focus = EditFocus::new(cx.focus_handle(), window, cx);
        let capture_focus = focus.handle.clone();
        let keys = cx.intercept_keystrokes(move |_, window, cx| {
            if capture_focus.is_focused(window) {
                cx.stop_propagation();
            }
        });
        let source = focus.handle.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = result.await.unwrap_or(Err(RecordingError::Unavailable));
            let _ = cx.update(|window, cx| {
                this.update(cx, |this, cx| {
                    this.transition(EditEvent::Recorded(&source, result), window, cx);
                })
            });
        });
        EditorState::Recording {
            focus,
            _task: task,
            _keys: keys,
        }
    }

    fn edit_button(&self, cx: &Context<Self>) -> Button {
        let recording = self.state.focus().is_some();
        let (id, icon, label) = if recording {
            (
                "ring-cancel-recording",
                Icon::new(IconName::Close),
                tr!("common.cancel"),
            )
        } else {
            (
                "ring-record-shortcut",
                Icon::empty().path("action-icons/pencil.svg"),
                if self.scope.item.text.is_some() {
                    tr!("common.edit")
                } else {
                    tr!("actions.record_shortcut")
                },
            )
        };
        Button::new("ring-shortcut-record-toggle")
            .debug_selector(move || id.into())
            .ghost()
            .xsmall()
            .size_6()
            .icon(icon)
            .accessibility_label(label.clone())
            .tooltip(label)
            .on_click(cx.listener(move |this, _, window, cx| {
                if recording {
                    if let Some(source) = this.state.focus().cloned() {
                        this.transition(EditEvent::Cancel(&source), window, cx);
                    }
                    window.blur(cx);
                } else {
                    this.transition(EditEvent::Start, window, cx);
                }
            }))
    }

    fn finish(
        &mut self,
        result: openlogi_ipc::RecordedShortcut,
        cx: &mut Context<Self>,
    ) -> Option<&'static str> {
        let (ring, layout) = self.scope.current_layout(cx)?;
        let slot = self.scope.slot;
        match result {
            Err(RecordingError::Cancelled) => None,
            Err(RecordingError::NeedsModifier) => Some("action_ring.shortcut_needs_modifier"),
            Err(RecordingError::MultipleKeys) => Some("action_ring.shortcut_multiple_keys"),
            Err(RecordingError::Unsupported) => Some("action_ring.custom_action_invalid_input"),
            Err(RecordingError::InputMonitoring) => Some("tray.input_monitoring_needed"),
            Err(RecordingError::Unavailable) => Some("action_ring.recording_unavailable"),
            Ok(chord) if !chord.valid_recorded_trigger() => {
                Some("action_ring.shortcut_needs_modifier")
            }
            Ok(chord) => {
                let keys = chord.physical_keys();
                let duplicate = ring.enabled
                    && layout.slots.iter().any(|(other, entry)| {
                        *other != slot
                            && matches!(
                                entry.action(),
                                Action::CustomShortcut(bound) if bound.physical_keys() == keys
                            )
                    });
                if duplicate {
                    Some("action_ring.shortcut_already_used")
                } else {
                    self.commit(Action::CustomShortcut(chord), cx);
                    None
                }
            }
        }
    }
    fn commit(&mut self, action: Action, cx: &mut Context<Self>) {
        if action != self.scope.action {
            self.scope.action = action.clone();
            super::editor::commit_slot(self.scope.slot, Some(action), cx);
        }
    }

    fn field_label(&self, can_edit: bool, pal: Palette, cx: &App) -> impl IntoElement + use<> {
        let recording = self.state.focus().is_some();
        let (label, color): (SharedString, _) = if let Some(kind) = self.scope.item.text {
            let value = text_editor_seed(Some(&self.scope.action), kind);
            if value.is_empty() {
                (text_editor_placeholder(kind), pal.text_muted)
            } else {
                (value.into(), pal.text_primary)
            }
        } else if recording {
            (tr!("action_ring.recording_prompt"), pal.text_primary)
        } else if matches!(self.scope.action, Action::CustomShortcut(_)) {
            (
                crate::ui::action::localized_action_label(&self.scope.action),
                pal.text_primary,
            )
        } else if can_edit {
            (tr!("actions.unbound"), pal.text_muted)
        } else {
            (tr!("common.unavailable"), pal.text_muted)
        };
        div()
            .id("ring-shortcut-label")
            .test_support()
            .role(Role::Label)
            .aria_label(label.clone())
            .truncate()
            .text_body()
            .text_color(color)
            .when(recording, |label| label.bg(cx.theme().selection))
            .child(label)
    }
    fn field(
        &self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let can_edit =
            self.scope.item.text.is_some() || cfg!(any(target_os = "macos", target_os = "windows"));
        let input = match &self.state {
            EditorState::EditingText { input, .. } => Some(input),
            _ => None,
        };
        h_flex()
            .id("ring-shortcut-field")
            .debug_selector(|| "ring-shortcut-input".into())
            .h(super::editor::ACTION_ROW_HEIGHT)
            .w_full()
            .items_center()
            .justify_between()
            .gap_1()
            .px_2()
            .rounded(pal.control_radius)
            .bg(pal.control)
            .border_1()
            .border_color(pal.border)
            .when_some(self.state.focus(), |field, focus| {
                field
                    .when(input.is_none(), |field| field.track_focus(focus))
                    .when(focus.is_focused(window), |field| field.focus_ring(pal))
            })
            .when_some(input, |field, input| {
                if let Some(kind) = self.scope.item.text {
                    localize_placeholder(input, text_editor_placeholder(kind), window, cx);
                }
                field.child(
                    div().min_w_0().flex_1().child(
                        control_input(input)
                            .appearance(false)
                            .focus_bordered(false)
                            .text_body()
                            .px_0(),
                    ),
                )
            })
            .when(input.is_none(), |field| {
                field.child(self.field_label(can_edit, pal, cx))
            })
            .when(can_edit, |field| field.child(self.edit_button(cx)))
    }
}

impl Render for ShortcutEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let field = self.field(pal, window, cx);
        let editor = v_flex().min_w_0().py_1().gap_1().child(field).when_some(
            self.state.error(),
            |el, error| {
                el.child(
                    div()
                        .text_caption()
                        .text_color(pal.text_danger)
                        .child(tr!(error)),
                )
            },
        );
        #[cfg(target_os = "macos")]
        let editor = editor.when(
            self.state.error() == Some("tray.input_monitoring_needed"),
            |el| {
                el.child(
                    Button::new("ring-grant-input")
                        .compact()
                        .label(tr!("agent.open_settings"))
                        .on_click(|event, window, cx| {
                            crate::platform::permission_guide::open(
                                openlogi_permissions::Permission::InputMonitoring,
                                event,
                                window,
                                cx,
                            );
                        }),
                )
            },
        );
        editor
    }
}

#[cfg(test)]
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod tests;
