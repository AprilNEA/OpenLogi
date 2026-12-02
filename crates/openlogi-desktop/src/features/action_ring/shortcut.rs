//! Inline editor for a Shortcut action in the selected device, profile, and slot.

use super::items::ShortcutItem;
use crate::{
    features::keyboard::editors::{PowerUserKind, text_editor_placeholder, text_editor_seed},
    services::ipc::Command,
    state::{AppState, DeviceKey},
    ui::components::{control_input, localize_placeholder},
    ui::theme::{self, Palette, Typography as _},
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

enum EditMode {
    Keys {
        _task: Task<()>,
        _keys: Subscription,
    },
    Text {
        input: Entity<InputState>,
        _events: Subscription,
    },
}

struct Capture {
    focus: FocusHandle,
    mode: EditMode,
    _blur: Subscription,
    _window: Subscription,
}

pub(super) struct ShortcutEditor {
    pub(super) scope: Scope,
    capture: Option<Capture>,
    error: Option<&'static str>,
}

impl ShortcutEditor {
    pub(super) fn new(scope: Scope) -> Self {
        Self {
            scope,
            capture: None,
            error: None,
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(capture) = self.capture.take() {
            if matches!(capture.mode, EditMode::Text { .. }) {
                self.error = None;
            }
            cx.notify();
        }
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        let (focus, mode) = if let Some(kind) = self.scope.item.text {
            self.edit_text(kind, window, cx)
        } else if let Some(session) = self.record_keys(window, cx) {
            session
        } else {
            return;
        };
        window.focus(&focus, cx);
        let blur = cx.on_focus_out(&focus, window, |this, _, _, cx| this.cancel(cx));
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.cancel(cx);
            }
        });
        self.capture = Some(Capture {
            focus,
            mode,
            _blur: blur,
            _window: activation,
        });
        cx.notify();
    }

    fn edit_text(
        &self,
        kind: PowerUserKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (FocusHandle, EditMode) {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(text_editor_placeholder(kind))
                .default_value(text_editor_seed(Some(&self.scope.action), kind))
        });
        let focus = input.read(cx).focus_handle(cx);
        let events = cx.subscribe_in(
            &input,
            window,
            |this, input, event: &InputEvent, window, cx| {
                if !matches!(event, InputEvent::PressEnter { .. })
                    || !window.is_window_active()
                    || !input.read(cx).focus_handle(cx).is_focused(window)
                {
                    return;
                }
                if this.scope.current_layout(cx).is_some() {
                    let text = input.read(cx).value().to_string();
                    let Some(action) = this.scope.item.apply_text(text, &this.scope.action) else {
                        this.error = Some("action_ring.custom_action_invalid_input");
                        cx.notify();
                        return;
                    };
                    this.commit(action, cx);
                }
                this.cancel(cx);
                window.blur(cx);
            },
        );
        (
            focus,
            EditMode::Text {
                input,
                _events: events,
            },
        )
    }

    fn record_keys(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(FocusHandle, EditMode)> {
        let (reply, result) = tokio::sync::oneshot::channel();
        let sent = AppState::try_read(cx)
            .is_some_and(|s| s.ipc_sender().send(Command::RecordShortcut(reply)).is_ok());
        if !sent {
            self.error = Some("action_ring.recording_unavailable");
            cx.notify();
            return None;
        }
        let focus = cx.focus_handle();
        let capture_focus = focus.clone();
        let keys = cx.intercept_keystrokes(move |_, window, cx| {
            if capture_focus.is_focused(window) {
                cx.stop_propagation();
            }
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = result.await.unwrap_or(Err(RecordingError::Unavailable));
            let _ = cx.update(|window, cx| {
                this.update(cx, |this, cx| {
                    let focused = this
                        .capture
                        .as_ref()
                        .is_some_and(|capture| capture.focus.is_focused(window));
                    if focused && window.is_window_active() {
                        this.finish(result, cx);
                        window.blur(cx);
                    }
                    this.cancel(cx);
                })
            });
        });
        Some((
            focus,
            EditMode::Keys {
                _task: task,
                _keys: keys,
            },
        ))
    }

    fn edit_button(&self, cx: &Context<Self>) -> Button {
        let recording = self.capture.is_some();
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
                    this.cancel(cx);
                    window.blur(cx);
                } else {
                    this.start(window, cx);
                }
            }))
    }

    fn finish(&mut self, result: openlogi_ipc::RecordedShortcut, cx: &mut Context<Self>) {
        let Some((ring, layout)) = self.scope.current_layout(cx) else {
            return;
        };
        let slot = self.scope.slot;
        self.error = match result {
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
        };
        cx.notify();
    }
    fn commit(&mut self, action: Action, cx: &mut Context<Self>) {
        if action != self.scope.action {
            self.scope.action = action.clone();
            super::editor::commit_slot(self.scope.slot, Some(action), cx);
        }
    }

    fn field_label(&self, can_edit: bool, pal: Palette, cx: &App) -> impl IntoElement + use<> {
        let recording = self.capture.is_some();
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
            (self.scope.action.label().into(), pal.text_primary)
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
}

impl Render for ShortcutEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let can_edit =
            self.scope.item.text.is_some() || cfg!(any(target_os = "macos", target_os = "windows"));
        let recording = self.capture.is_some();
        let input = self
            .capture
            .as_ref()
            .and_then(|capture| match &capture.mode {
                EditMode::Text { input, .. } => Some(input),
                EditMode::Keys { .. } => None,
            });
        let field = h_flex()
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
            .when(recording, |field| field.border_color(pal.ring))
            .when_some(
                self.capture.as_ref().filter(|_| input.is_none()),
                |field, capture| field.track_focus(&capture.focus),
            )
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
            .when(can_edit, |field| field.child(self.edit_button(cx)));
        let editor =
            v_flex()
                .min_w_0()
                .py_1()
                .gap_1()
                .child(field)
                .when_some(self.error, |el, error| {
                    el.child(
                        div()
                            .text_caption()
                            .text_color(pal.text_danger)
                            .child(tr!(error)),
                    )
                });
        #[cfg(target_os = "macos")]
        let editor = editor.when(self.error == Some("tray.input_monitoring_needed"), |el| {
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
        });
        editor
    }
}

#[cfg(test)]
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod tests;
