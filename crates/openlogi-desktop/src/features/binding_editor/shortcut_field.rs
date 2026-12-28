//! The custom shortcut field every binding editor shares.
//!
//! One box records the next key press, previews it as keycaps and commits it
//! with Use. A text input in the same box is the fallback for a chord the
//! recorder cannot capture.

use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, AppContext as _, ClickEvent, Context, Div,
    Entity, FocusHandle, InteractiveElement as _, IntoElement, KeyboardButton, ParentElement as _,
    RenderOnce, SharedString, Styled as _, Subscription, Window, div, prelude::FluentBuilder as _,
    pulsating_between, rems,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Enter, InputEvent, InputState},
    v_flex,
};
use openlogi_core::binding::KeyCombo;

use super::shortcut_recorder::{Recording, RecordsShortcut, ShortcutRecorder, chord_modifiers};
use super::{WellInput, field_well};
use crate::ui::keycap::{
    EXAMPLE_CHORD, chord_keycaps, ghost_keycap, keycap, keycap_row, modifier_labels,
};
use crate::ui::theme::{self, FocusRingStyle as _, Palette, PressableStyle as _, Typography as _};

/// One breath of the dot that marks a recording in progress.
const RECORDING_PULSE: Duration = Duration::from_millis(1200);

/// Callback the field invokes with the chord the user commits.
type UseShortcutFn = Rc<dyn Fn(KeyCombo, &mut Window, &mut App)>;

/// Commits the draft, from the Use button or the Return key.
type SubmitFn = Rc<dyn Fn(&mut Window, &mut App)>;

/// Why the field shows an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShortcutError {
    /// The typed text, or the recorded key, is not a chord a shortcut can
    /// send.
    Unrecognized,
    /// Recording saw Shift with a digit or symbol key, which it cannot record
    /// (see [`Recording::ShiftedSymbol`]). Typing the chord still works.
    ShiftedSymbol,
}

impl ShortcutError {
    fn message(self) -> SharedString {
        match self {
            Self::Unrecognized => tr!("action_ring.custom_action_invalid_input"),
            Self::ShiftedSymbol => tr!("actions.shifted_symbol_unrecordable"),
        }
    }
}

/// The mutually exclusive entry modes of a [`ShortcutField`].
///
/// Typing while recording and showing an error while recording are
/// unrepresentable by construction.
enum EntryMode {
    /// Showing the capture box (empty, current chord, or previewed draft),
    /// optionally accompanied by the last error.
    Capture { error: Option<ShortcutError> },
    /// Holding a live [`ShortcutRecorder`] waiting for the next key press;
    /// dropping it ends the recording.
    Recording { _recorder: ShortcutRecorder },
    /// Showing the inline text input fallback, optionally accompanied by a
    /// validation error.
    Typing { error: Option<ShortcutError> },
}

/// Every event that can change [`ShortcutFieldState::mode`].
enum ModeEvent {
    Reset,
    DraftEdited,
    ToggleRecording,
    Recorded(Recording),
    ToggleTyping { seed: Option<KeyCombo> },
    Submit,
}

/// Result of attempting one [`ModeEvent`] transition.
#[derive(Debug, PartialEq, Eq)]
enum Transition {
    /// The transition applied without committing a chord.
    Applied,
    /// `ModeEvent::Submit` parsed and cleared a valid chord for the caller to
    /// commit.
    Committed(KeyCombo),
    /// The event is invalid in the current [`EntryMode`] and left state
    /// unchanged.
    Refused,
}

/// What a [`ShortcutField`] keeps between frames: the draft chord, as text
/// whether it was recorded or typed, and how the user is entering it.
pub(crate) struct ShortcutFieldState {
    input: Entity<InputState>,
    /// The capture box; a recording lasts while focus stays in it.
    record_focus: FocusHandle,
    mode: EntryMode,
    _input_changes: Subscription,
}

impl ShortcutFieldState {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx));
        let input_changes = cx.subscribe_in(
            &input,
            window,
            |state, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let _ = state.transition(ModeEvent::DraftEdited, window, cx);
                }
            },
        );
        Self {
            input,
            record_focus: cx.focus_handle(),
            mode: EntryMode::Capture { error: None },
            _input_changes: input_changes,
        }
    }

    /// Drop the draft, its error and any recording, so what was entered for
    /// one control does not reappear for another.
    pub(crate) fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.transition(ModeEvent::Reset, window, cx);
    }

    fn draft(&self, cx: &App) -> SharedString {
        self.input.read(cx).value()
    }

    pub(crate) fn error(&self) -> Option<ShortcutError> {
        match self.mode {
            EntryMode::Capture { error } | EntryMode::Typing { error } => error,
            EntryMode::Recording { .. } => None,
        }
    }

    /// The single writer for [`Self::mode`]. Invalid mode transitions return
    /// [`Transition::Refused`] without modifying state.
    fn transition(
        &mut self,
        event: ModeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Transition {
        match (&mut self.mode, event) {
            (_, ModeEvent::Reset) => {
                self.mode = EntryMode::Capture { error: None };
                self.input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                cx.notify();
                Transition::Applied
            }
            (
                EntryMode::Capture { error } | EntryMode::Typing { error },
                ModeEvent::DraftEdited,
            ) => {
                *error = None;
                cx.notify();
                Transition::Applied
            }
            (EntryMode::Capture { .. }, ModeEvent::ToggleRecording) => {
                let focus = self.record_focus.clone();
                self.mode = EntryMode::Recording {
                    _recorder: ShortcutRecorder::start(&focus, window, cx),
                };
                cx.notify();
                Transition::Applied
            }
            (EntryMode::Recording { .. }, ModeEvent::ToggleRecording)
            | (EntryMode::Typing { .. }, ModeEvent::ToggleTyping { .. }) => {
                self.mode = EntryMode::Capture { error: None };
                cx.notify();
                Transition::Applied
            }
            (EntryMode::Recording { .. }, ModeEvent::Recorded(recording)) => {
                match recording {
                    Recording::Chord(combo) => {
                        self.mode = EntryMode::Capture { error: None };
                        self.input.update(cx, |input, cx| {
                            input.set_value(combo.rendered_label(), window, cx);
                        });
                    }
                    Recording::Cancelled => {
                        self.mode = EntryMode::Capture { error: None };
                    }
                    Recording::Unsupported => {
                        self.mode = EntryMode::Capture {
                            error: Some(ShortcutError::Unrecognized),
                        };
                    }
                    Recording::ShiftedSymbol => {
                        self.mode = EntryMode::Capture {
                            error: Some(ShortcutError::ShiftedSymbol),
                        };
                    }
                }
                cx.notify();
                Transition::Applied
            }
            (
                EntryMode::Capture { .. } | EntryMode::Recording { .. },
                ModeEvent::ToggleTyping { seed },
            ) => {
                self.mode = EntryMode::Typing { error: None };
                if let Some(combo) = seed {
                    self.input.update(cx, |input, cx| {
                        input.set_value(combo.rendered_label(), window, cx);
                    });
                }
                self.input.update(cx, |input, cx| {
                    input.focus(window, cx);
                    input.select_all(window, cx);
                });
                cx.notify();
                Transition::Applied
            }
            (EntryMode::Capture { error } | EntryMode::Typing { error }, ModeEvent::Submit) => {
                if let Ok(combo) = self.input.read(cx).value().parse::<KeyCombo>() {
                    self.mode = EntryMode::Capture { error: None };
                    self.input
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    cx.notify();
                    Transition::Committed(combo)
                } else {
                    *error = Some(ShortcutError::Unrecognized);
                    cx.notify();
                    Transition::Applied
                }
            }
            (EntryMode::Recording { .. }, ModeEvent::DraftEdited | ModeEvent::Submit)
            | (EntryMode::Typing { .. }, ModeEvent::ToggleRecording)
            | (EntryMode::Capture { .. } | EntryMode::Typing { .. }, ModeEvent::Recorded(_)) => {
                Transition::Refused
            }
        }
    }
}

#[cfg(test)]
impl ShortcutFieldState {
    pub(crate) fn is_recording(&self) -> bool {
        matches!(self.mode, EntryMode::Recording { .. })
    }

    fn is_typing(&self) -> bool {
        matches!(self.mode, EntryMode::Typing { .. })
    }

    pub(crate) fn draft_text(&self, cx: &App) -> String {
        self.draft(cx).to_string()
    }
}

impl RecordsShortcut for ShortcutFieldState {
    /// A recorded chord becomes the draft, which Use commits. A key the
    /// recorder cannot turn into a chord shows the field's error and leaves
    /// the draft as it was.
    fn shortcut_recorded(
        &mut self,
        recording: Recording,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = self.transition(ModeEvent::Recorded(recording), window, cx);
    }
}

/// The custom shortcut field, over the [`ShortcutFieldState`] its owner keeps.
///
/// The debug selectors are `{id_prefix}-custom-shortcut-` followed by `record`
/// (the capture box), `input`, `clear`, `use`, `typing-toggle`, `recording`,
/// `current` and `error`.
#[derive(IntoElement)]
pub(crate) struct ShortcutField {
    id_prefix: &'static str,
    state: Entity<ShortcutFieldState>,
    current: Option<KeyCombo>,
    on_use: UseShortcutFn,
}

impl ShortcutField {
    /// `on_use` receives the chord the user commits.
    pub(crate) fn new(
        id_prefix: &'static str,
        state: &Entity<ShortcutFieldState>,
        on_use: impl Fn(KeyCombo, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id_prefix,
            state: state.clone(),
            current: None,
            on_use: Rc::new(on_use),
        }
    }

    /// The chord the edited control sends now, shown while there is no draft.
    #[must_use]
    pub(crate) fn current(mut self, current: Option<KeyCombo>) -> Self {
        self.current = current;
        self
    }
}

/// What the box shows.
enum Shown {
    /// Waiting for a key press.
    Recording,
    /// The text input.
    Typing,
    /// The chord the control sends already.
    Current(KeyCombo),
    /// A chord Use would commit.
    Draft(KeyCombo),
    /// Typed text that is not a chord.
    Text(SharedString),
    Empty,
}

impl Shown {
    fn new(state: &ShortcutFieldState, current: Option<KeyCombo>, cx: &App) -> Self {
        match &state.mode {
            EntryMode::Recording { .. } => Self::Recording,
            EntryMode::Typing { .. } => Self::Typing,
            EntryMode::Capture { .. } => {
                let draft = state.draft(cx);
                if draft.trim().is_empty() {
                    return current.map_or(Self::Empty, Self::Current);
                }
                match draft.parse::<KeyCombo>() {
                    Ok(combo) if current.as_ref() == Some(&combo) => Self::Current(combo),
                    Ok(combo) => Self::Draft(combo),
                    Err(_) => Self::Text(draft),
                }
            }
        }
    }

    fn chord(&self) -> Option<&KeyCombo> {
        match self {
            Self::Current(combo) | Self::Draft(combo) => Some(combo),
            Self::Recording | Self::Typing | Self::Text(_) | Self::Empty => None,
        }
    }
}

impl RenderOnce for ShortcutField {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let pal = theme::palette(cx);
        let Self {
            id_prefix,
            state,
            current,
            on_use,
        } = self;
        let (input, record_focus, error, has_draft) = {
            let field = state.read(cx);
            (
                field.input.clone(),
                field.record_focus.clone(),
                field.error(),
                !field.draft(cx).trim().is_empty(),
            )
        };
        let shown = Shown::new(state.read(cx), current, cx);
        let submit = submit(state.clone(), on_use);

        let status = match (&shown, error) {
            (_, Some(error)) => Some(("error", error.message(), pal.text_danger)),
            (Shown::Current(_), None) => Some((
                "current",
                tr!("actions.shortcut_is_current"),
                pal.text_success,
            )),
            _ => None,
        };
        let toggle = typing_toggle(id_prefix, &state, &shown, pal);
        let parts = BoxParts {
            id_prefix,
            state,
            input,
            submit,
            pal,
        };
        let entry = match shown {
            Shown::Typing => parts.text_box(error.is_some(), has_draft),
            shown => parts.capture_box(shown, &record_focus, error.is_some(), window),
        };

        v_flex()
            .w_full()
            .items_start()
            .gap_1p5()
            .child(entry)
            .when_some(status, |field, (kind, message, color)| {
                field.child(
                    h_flex()
                        .debug_selector(move || format!("{id_prefix}-custom-shortcut-{kind}"))
                        .items_start()
                        .gap_1()
                        .text_caption()
                        .text_color(color)
                        .when(kind == "current", |line| {
                            line.child(Icon::new(IconName::Check).size_3().mt_0p5())
                        })
                        .child(div().min_w_0().child(message)),
                )
            })
            .child(toggle)
    }
}

/// Commit the draft, or show that it is not a chord.
fn submit(state: Entity<ShortcutFieldState>, on_use: UseShortcutFn) -> SubmitFn {
    Rc::new(move |window, cx| {
        if let Transition::Committed(combo) = state.update(cx, |state, cx| {
            state.transition(ModeEvent::Submit, window, cx)
        }) {
            on_use(combo, window, cx);
        }
    })
}

/// The quiet command under the box that swaps recording for typing.
fn typing_toggle(
    id_prefix: &'static str,
    state: &Entity<ShortcutFieldState>,
    shown: &Shown,
    pal: Palette,
) -> impl IntoElement + use<> {
    let state = state.clone();
    let typing = matches!(shown, Shown::Typing);
    let chord = shown.chord().cloned();
    BaseButton::new(format!("{id_prefix}-custom-shortcut-typing-toggle"))
        .debug_selector(move || format!("{id_prefix}-custom-shortcut-typing-toggle"))
        .px_1()
        .mx_neg_1()
        .py_0p5()
        .rounded(pal.control_radius * 0.75)
        .text_caption()
        .text_color(pal.text_accent)
        .pressable_fill(false, pal)
        .focus_visible(move |style| style.focus_ring(pal))
        .child(if typing {
            tr!("actions.record_shortcut_instead")
        } else {
            tr!("actions.type_shortcut_instead")
        })
        .on_click(move |_, window, cx| {
            state.update(cx, |state, cx| {
                let _ = state.transition(
                    ModeEvent::ToggleTyping {
                        seed: chord.clone(),
                    },
                    window,
                    cx,
                );
            });
        })
}

/// What both forms of the box are built from.
struct BoxParts {
    id_prefix: &'static str,
    state: Entity<ShortcutFieldState>,
    input: Entity<InputState>,
    submit: SubmitFn,
    pal: Palette,
}

impl BoxParts {
    /// The box as a button a click starts recording in. It holds focus while
    /// recording, so the recorder hears the next key press.
    fn capture_box(
        self,
        shown: Shown,
        record_focus: &FocusHandle,
        invalid: bool,
        window: &Window,
    ) -> AnyElement {
        let Self { id_prefix, pal, .. } = self;
        let recording = matches!(shown, Shown::Recording);
        let draft = matches!(shown, Shown::Draft(_));
        let clearable = matches!(shown, Shown::Draft(_) | Shown::Text(_));
        let record = self.state.clone();
        let submit = self.submit.clone();

        let label = match &shown {
            Shown::Current(combo) | Shown::Draft(combo) => combo.rendered_label().into(),
            Shown::Text(text) => text.clone(),
            Shown::Recording | Shown::Typing | Shown::Empty => {
                tr!("actions.click_to_record_shortcut")
            }
        };
        let content = match shown {
            Shown::Recording => recording_content(window, pal),
            Shown::Current(combo) | Shown::Draft(combo) => chord_keycaps(&combo, pal),
            Shown::Text(text) => div()
                .min_w_0()
                .w_full()
                .truncate()
                .text_color(pal.text_primary)
                .child(text),
            Shown::Typing | Shown::Empty => empty_content(invalid, pal),
        };

        field_well(
            BaseButton::new(format!("{id_prefix}-custom-shortcut-record")),
            pal,
        )
        .h_auto()
        .min_h(rems(2.5))
        .py_1()
        .debug_selector(move || format!("{id_prefix}-custom-shortcut-record"))
        .track_focus(record_focus)
        .accessibility_label(label)
        .when(!recording, |capture| capture.pressable_fill(false, pal))
        .focus_visible(move |style| style.focus_ring(pal))
        .map(|capture| {
            if recording {
                capture
                    .border_color(theme::accent())
                    // Opaque: the halo lies under the box and would deepen a
                    // translucent tint.
                    .bg(pal.panel.blend(theme::accent_tint()))
                    .halo(theme::accent().opacity(0.18))
            } else if invalid {
                capture
                    .border_color(pal.text_danger)
                    .halo(pal.text_danger.opacity(0.12))
            } else if draft {
                capture.border_color(theme::accent())
            } else {
                capture
            }
        })
        .on_modifiers_changed(|_, window, _| window.refresh())
        .on_click(move |event, window, cx| {
            // Return confirms the chord the box previews, as it would the
            // Use button; anything else records another.
            let confirms = matches!(
                event,
                ClickEvent::Keyboard(click) if click.button == KeyboardButton::Enter
            );
            if draft && confirms {
                submit(window, cx);
            } else {
                record.update(cx, |state, cx| {
                    let _ = state.transition(ModeEvent::ToggleRecording, window, cx);
                });
            }
        })
        .child(div().flex_1().min_w_0().child(content))
        .when(recording, |capture| {
            capture.child(
                div()
                    .debug_selector(move || format!("{id_prefix}-custom-shortcut-recording"))
                    .flex_none()
                    .pr_1()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(tr!("actions.esc_to_cancel")),
            )
        })
        .when(clearable, |capture| {
            capture
                .child(self.clear_button())
                .when(draft, |capture| capture.child(self.use_button()))
        })
        .into_any_element()
    }

    /// The box as a text input, in the capture box's place and shape.
    fn text_box(self, invalid: bool, has_draft: bool) -> AnyElement {
        let Self { id_prefix, pal, .. } = self;
        let submit = self.submit.clone();
        field_well(div().id(format!("{id_prefix}-custom-shortcut-input")), pal)
            .debug_selector(move || format!("{id_prefix}-custom-shortcut-input"))
            .border_color(if invalid { pal.text_danger } else { pal.ring })
            .halo(if invalid {
                pal.text_danger.opacity(0.12)
            } else {
                pal.ring.opacity(0.18)
            })
            .capture_action(move |_: &Enter, window, cx| submit(window, cx))
            .child(div().flex_1().min_w_0().child(WellInput::new(
                &self.input,
                tr!("action_ring.shortcut_e_g_cmd_plus_shift_plus_p"),
                tr!("action_ring.custom_shortcut"),
                pal,
            )))
            .when(has_draft, |entry| {
                entry.child(self.clear_button()).child(self.use_button())
            })
            .into_any_element()
    }

    fn clear_button(&self) -> impl IntoElement + use<> {
        let id_prefix = self.id_prefix;
        let input = self.input.clone();
        Button::new(format!("{id_prefix}-custom-shortcut-clear"))
            .debug_selector(move || format!("{id_prefix}-custom-shortcut-clear"))
            .ghost()
            .small()
            .icon(Icon::new(IconName::Close).text_color(self.pal.text_muted))
            .tooltip(tr!("common.clear"))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                // Unlike `set_value`, `clean` reports the change, which
                // clears the field's error with its text.
                input.update(cx, |input, cx| input.clean(window, cx));
            })
    }

    fn use_button(&self) -> impl IntoElement + use<> {
        let id_prefix = self.id_prefix;
        let submit = self.submit.clone();
        Button::new(format!("{id_prefix}-custom-shortcut-use"))
            .debug_selector(move || format!("{id_prefix}-custom-shortcut-use"))
            .primary()
            .small()
            .h(rems(1.75))
            .label(tr!("common.use"))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                submit(window, cx);
            })
    }
}

fn empty_content(invalid: bool, pal: Palette) -> Div {
    h_flex()
        .gap_2()
        .text_color(pal.text_muted)
        .child(keycap_row().children(EXAMPLE_CHORD.into_iter().map(|key| ghost_keycap(key, pal))))
        .child(div().min_w_0().truncate().child(if invalid {
            tr!("actions.click_to_record_again")
        } else {
            tr!("actions.click_to_record_shortcut")
        }))
}

/// The modifiers held so far, live, and the key still to come.
fn recording_content(window: &Window, pal: Palette) -> Div {
    let held = modifier_labels(chord_modifiers(window.modifiers()));
    h_flex()
        .gap_2()
        .child(
            div()
                .flex_none()
                .size_2()
                .rounded_full()
                .bg(pal.text_danger)
                .with_animation(
                    "recording-dot",
                    Animation::new(RECORDING_PULSE)
                        .repeat()
                        .with_easing(pulsating_between(0.25, 1.)),
                    gpui::Styled::opacity,
                ),
        )
        .map(|content| {
            if held.is_empty() {
                content.child(
                    div()
                        .text_color(pal.text_muted)
                        .child(tr!("actions.press_a_shortcut")),
                )
            } else {
                content.child(
                    h_flex()
                        .flex_1()
                        .flex_wrap()
                        .min_w_0()
                        .gap_1()
                        .children(held.into_iter().map(|label| keycap(label, pal)))
                        .child(ghost_keycap("…", pal)),
                )
            }
        })
}

#[cfg(test)]
mod tests {
    use gpui::{Render, TestAppContext};

    use super::*;

    struct FieldStateHarness {
        state: Entity<ShortcutFieldState>,
    }

    impl Render for FieldStateHarness {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().track_focus(&self.state.read(cx).record_focus)
        }
    }

    fn setup(
        cx: &mut TestAppContext,
    ) -> (Entity<ShortcutFieldState>, &mut gpui::VisualTestContext) {
        cx.update(gpui_kit::init);
        let (view, cx) = cx.add_window_view(|window, cx| FieldStateHarness {
            state: cx.new(|cx| ShortcutFieldState::new(window, cx)),
        });
        cx.update(|window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        });
        let state = view.read_with(cx, |view, _| view.state.clone());
        (state, cx)
    }

    /// Every event that is invalid for the active [`EntryMode`] returns
    /// [`Transition::Refused`] without altering the mode, error, or draft.
    #[gpui::test]
    fn refused_transitions_leave_mode_error_and_draft_unchanged(cx: &mut TestAppContext) {
        let (state, cx) = setup(cx);
        let chord: KeyCombo = "Ctrl+Shift+K".parse().expect("valid chord");

        // Recording callbacks outside `Recording` are refused in `Capture`.
        let verdict = state.update_in(cx, |state, window, cx| {
            state.transition(
                ModeEvent::Recorded(Recording::Chord(chord.clone())),
                window,
                cx,
            )
        });
        assert_eq!(verdict, Transition::Refused);
        assert_eq!(state.read_with(cx, ShortcutFieldState::draft_text), "");
        assert_eq!(state.read_with(cx, |s, _| s.error()), None);

        // Enter `Typing`, produce a validation error, then refuse recording
        // and stray recording callbacks without dropping the typing mode/error.
        let verdict = state.update_in(cx, |state, window, cx| {
            state.transition(ModeEvent::ToggleTyping { seed: None }, window, cx)
        });
        assert_eq!(verdict, Transition::Applied);
        assert!(state.read_with(cx, |s, _| s.is_typing()));

        state.update_in(cx, |state, window, cx| {
            state
                .input
                .update(cx, |input, cx| input.set_value("not-a-chord", window, cx));
        });
        let verdict = state.update_in(cx, |state, window, cx| {
            state.transition(ModeEvent::Submit, window, cx)
        });
        assert_eq!(verdict, Transition::Applied);
        assert_eq!(
            state.read_with(cx, |s, _| s.error()),
            Some(ShortcutError::Unrecognized)
        );

        let verdict = state.update_in(cx, |state, window, cx| {
            state.transition(ModeEvent::ToggleRecording, window, cx)
        });
        assert_eq!(verdict, Transition::Refused);
        assert!(state.read_with(cx, |s, _| s.is_typing()));
        assert!(!state.read_with(cx, |s, _| s.is_recording()));
        assert_eq!(
            state.read_with(cx, |s, _| s.error()),
            Some(ShortcutError::Unrecognized)
        );
        assert_eq!(
            state.read_with(cx, ShortcutFieldState::draft_text),
            "not-a-chord"
        );

        let verdict = state.update_in(cx, |state, window, cx| {
            state.transition(ModeEvent::Recorded(Recording::Unsupported), window, cx)
        });
        assert_eq!(verdict, Transition::Refused);
        assert!(state.read_with(cx, |s, _| s.is_typing()));

        // Leave `Typing`, store a valid draft, start `Recording`, then refuse
        // both `Submit` and `DraftEdited` while recording.
        state.update_in(cx, |state, window, cx| {
            let _ = state.transition(ModeEvent::ToggleTyping { seed: None }, window, cx);
            state.input.update(cx, |input, cx| {
                input.set_value(chord.rendered_label(), window, cx);
            });
            let verdict = state.transition(ModeEvent::ToggleRecording, window, cx);
            assert_eq!(verdict, Transition::Applied);
        });
        assert!(state.read_with(cx, |s, _| s.is_recording()));
        assert_eq!(state.read_with(cx, |s, _| s.error()), None);

        let verdict = state.update_in(cx, |state, window, cx| {
            state.transition(ModeEvent::Submit, window, cx)
        });
        assert_eq!(verdict, Transition::Refused);
        assert!(state.read_with(cx, |s, _| s.is_recording()));
        assert_eq!(state.read_with(cx, |s, _| s.error()), None);
        assert_eq!(
            state.read_with(cx, ShortcutFieldState::draft_text),
            chord.rendered_label()
        );

        let verdict = state.update_in(cx, |state, window, cx| {
            state.transition(ModeEvent::DraftEdited, window, cx)
        });
        assert_eq!(verdict, Transition::Refused);
        assert!(state.read_with(cx, |s, _| s.is_recording()));

        // Stopping recording returns to `Capture` and lets `Submit` commit.
        let verdict = state.update_in(cx, |state, window, cx| {
            let _ = state.transition(ModeEvent::ToggleRecording, window, cx);
            state.transition(ModeEvent::Submit, window, cx)
        });
        assert_eq!(verdict, Transition::Committed(chord));
        assert_eq!(state.read_with(cx, ShortcutFieldState::draft_text), "");
        assert_eq!(state.read_with(cx, |s, _| s.error()), None);
    }
}
