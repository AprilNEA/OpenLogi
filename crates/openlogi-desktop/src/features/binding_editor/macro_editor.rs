//! The timed-macro editor: a small code editor for macro text, checked as it
//! is typed, with a recorder that writes real key presses as the same text.
//!
//! The text is the macro (see `docs/MACROS.md`), so recording has no format
//! of its own: it captures key edges with their timings and hands them to
//! [`KeyMacro::text_from_recording`], and the result lands in the editor to
//! be tidied by hand. The text is rewritten after every key edge, so the
//! lines appear as the keys are pressed.

use std::time::{Duration, Instant};

use gpui::{
    AppContext as _, Context, Entity, FocusHandle, InteractiveElement, IntoElement, KeyUpEvent,
    Keystroke, Modifiers, ModifiersChangedEvent, ParentElement, Render, Styled, Subscription,
    Window, div, point, prelude::FluentBuilder as _, px,
};
use gpui_kit::base::input::{Diagnostic, DiagnosticSeverity};
use gpui_kit::component::{
    ActiveTheme as _, Selectable as _,
    button::Button,
    h_flex,
    input::{Editor, EditorState, InputEvent, Position},
    v_flex,
};
use openlogi_core::binding::{KeyEdge, KeyMacro, MacroErrorKind, MacroParseError, RecordedEdge};

use super::shortcut_recorder::is_symbol;
use crate::ui::theme::{self, Typography as _};

#[cfg(test)]
mod tests;

/// Height of the code field in a binding picker: about eight lines.
const EDITOR_HEIGHT: f32 = 168.;

/// A scroll distance longer than any macro's text is tall.
const SCROLL_TO_END: f32 = 1.0e6;

/// What the editor's text currently is.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Draft {
    /// No step yet; nothing to save and nothing to complain about.
    Empty,
    /// A macro that can be saved.
    Valid(KeyMacro),
    /// Text that is not a macro, and where it goes wrong.
    Invalid(MacroParseError),
}

impl Draft {
    fn of(text: &str) -> Self {
        match text.parse::<KeyMacro>() {
            Ok(key_macro) => Self::Valid(key_macro),
            Err(MacroParseError {
                kind: MacroErrorKind::Empty,
                ..
            }) => Self::Empty,
            Err(error) => Self::Invalid(error),
        }
    }
}

/// Key edges captured while recording, in the order they happened.
///
/// Keys are named the way GPUI reports them (`4`, `right`, `a`); a key the
/// macro syntax cannot name is counted in `skipped` rather than recorded.
#[derive(Debug, Default)]
pub(super) struct Recorder {
    edges: Vec<RecordedEdge>,
    modifiers: Modifiers,
    skipped: usize,
    /// Keys whose press was refused as ambiguous and whose release is still
    /// to come, so the release is dropped too.
    refused: Vec<String>,
}

impl Recorder {
    /// Start with `held` modifiers already down, so only changes from here
    /// on are recorded.
    pub(super) fn new(held: Modifiers) -> Self {
        Self {
            modifiers: held,
            ..Self::default()
        }
    }

    /// A non-modifier key was pressed at `at`.
    ///
    /// Shift with a digit or symbol key is refused and counted as skipped.
    /// GPUI reports such a press as the character it types, without Shift
    /// (`}` for Shift+]), and which key types that character depends on the
    /// keyboard layout: on a German layout Shift+7 arrives as `/`, which
    /// would otherwise record as Shift held around the slash key, a
    /// different key from the one pressed. The held modifiers this recorder
    /// tracks still show Shift, which is how the case is told apart.
    pub(super) fn press(&mut self, keystroke: &Keystroke, at: Duration) {
        let shift_was_dropped =
            self.modifiers.shift && !keystroke.modifiers.shift && is_symbol(&keystroke.key);
        if shift_was_dropped {
            self.skipped += 1;
            self.refused.push(keystroke.key.clone());
        } else {
            self.key(&keystroke.key, KeyEdge::Down, at);
        }
    }

    /// The key GPUI names `name` was released at `at`. The release of a key
    /// whose press was refused is dropped with it.
    pub(super) fn release(&mut self, name: &str, at: Duration) {
        match self.refused.iter().position(|refused| refused == name) {
            Some(position) => {
                self.refused.swap_remove(position);
            }
            None => self.key(name, KeyEdge::Up, at),
        }
    }

    /// A non-modifier key went down or came up at `at`.
    pub(super) fn key(&mut self, name: &str, edge: KeyEdge, at: Duration) {
        match name.parse() {
            Ok(key) => self.edges.push(RecordedEdge { at, key, edge }),
            // The release of a key whose press was skipped is not a second
            // skipped key.
            Err(_) if edge == KeyEdge::Down => self.skipped += 1,
            Err(_) => {}
        }
    }

    /// The held modifiers changed to `now` at `at`.
    pub(super) fn modifiers(&mut self, now: Modifiers, at: Duration) {
        let before = self.modifiers;
        self.modifiers = now;
        let platform = if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Super"
        };
        for (was, is, name) in [
            (before.control, now.control, "Ctrl"),
            (before.alt, now.alt, "Alt"),
            (before.shift, now.shift, "Shift"),
            (before.platform, now.platform, platform),
        ] {
            if was != is {
                let edge = if is { KeyEdge::Down } else { KeyEdge::Up };
                self.key(name, edge, at);
            }
        }
    }

    /// The recording so far as macro text; empty when no usable key was
    /// pressed. A key still held is a `down` line with no release.
    pub(super) fn text(&self) -> String {
        KeyMacro::text_from_unfinished_recording(&self.edges)
    }

    /// The recording as macro text once it stopped at `end`, which is when a
    /// key still held is released.
    pub(super) fn finished_text(&self, end: Duration) -> String {
        KeyMacro::text_from_recording(&self.edges, end)
    }

    /// How many pressed keys the macro syntax could not name.
    pub(super) fn skipped(&self) -> usize {
        self.skipped
    }
}

/// A recording in progress. Dropping it stops the key interception.
struct Capture {
    started: Instant,
    recorder: Recorder,
    _interceptor: Subscription,
    _focus_out: Subscription,
}

/// What the editor is doing. One or the other, never both: while a
/// recording runs there is no draft, so nothing can be saved from the text
/// the recording is still rewriting.
enum EditorMode {
    /// The text is the user's to edit, and `draft` is what it parses to.
    Editing {
        draft: Draft,
        /// Keys the last recording pressed that the syntax cannot name.
        skipped: usize,
    },
    /// Key presses are being captured and written into the text.
    Recording(Capture),
}

/// The macro editor a binding picker shows. It owns the draft text; the
/// picker reads [`MacroEditor::key_macro`] to enable and perform its Add.
pub(crate) struct MacroEditor {
    editor: Entity<EditorState>,
    /// The Record button's area; a recording lasts while focus stays in it.
    record_focus: FocusHandle,
    /// Changed only by [`Self::edit`], [`Self::toggle_recording`] and
    /// [`Self::finish_recording`].
    mode: EditorMode,
    /// Height of the code field.
    height: f32,
}

impl MacroEditor {
    /// Create an empty editor.
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor =
            cx.new(|cx| EditorState::new(window, cx).placeholder(tr!("actions.macro_placeholder")));
        cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
            // The recorder rewrites the text itself; only the user's own
            // edits are checked.
            if matches!(event, InputEvent::Change) && !this.is_recording() {
                this.edit(0, cx);
            }
        })
        .detach();
        Self {
            editor,
            record_focus: cx.focus_handle(),
            mode: EditorMode::Editing {
                draft: Draft::Empty,
                skipped: 0,
            },
            height: EDITOR_HEIGHT,
        }
    }

    /// Show the code field `height` pixels tall, for a surface with more
    /// room than a binding picker.
    pub(crate) fn with_height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }

    /// The text as it stands, valid or not.
    pub(crate) fn text(&self, cx: &gpui::App) -> String {
        self.editor.read(cx).value().to_string()
    }

    /// Whether a recording is in progress.
    pub(crate) fn is_recording(&self) -> bool {
        matches!(self.mode, EditorMode::Recording(_))
    }

    /// Replace the text with `text` and stop any recording: the picker opens
    /// with the bound macro's text, or empty.
    pub(crate) fn reset(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.set_text(text, window, cx);
        self.edit(0, cx);
    }

    /// The macro the text describes, or `None` while it is empty or invalid,
    /// and for as long as a recording runs.
    pub(crate) fn key_macro(&self) -> Option<&KeyMacro> {
        match &self.mode {
            EditorMode::Editing {
                draft: Draft::Valid(key_macro),
                ..
            } => Some(key_macro),
            EditorMode::Editing { .. } | EditorMode::Recording(_) => None,
        }
    }

    fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.to_string();
        self.editor
            .update(cx, |editor, cx| editor.set_value(text, window, cx));
    }

    /// Enter [`EditorMode::Editing`] on the text as it stands: re-parse it
    /// and move the editor's error underline to match. Ends a recording
    /// without keeping it. `skipped` is what the recording that produced the
    /// text could not name, or zero for text the user wrote.
    fn edit(&mut self, skipped: usize, cx: &mut Context<Self>) {
        let draft = Draft::of(&self.editor.read(cx).value());
        self.editor.update(cx, |editor, cx| {
            let text = editor.text().clone();
            if let Some(diagnostics) = editor.diagnostics_mut() {
                diagnostics.reset(&text);
                if let Draft::Invalid(error) = &draft {
                    let (start, end) = error_span(error);
                    diagnostics.push(
                        Diagnostic::new(start..end, error.kind.to_string())
                            .with_severity(DiagnosticSeverity::Error),
                    );
                }
            }
            cx.notify();
        });
        self.mode = EditorMode::Editing { draft, skipped };
        cx.notify();
    }

    /// Start recording key presses, or stop and write what was recorded.
    fn toggle_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_recording() {
            self.finish_recording(window, cx);
            return;
        }
        window.focus(&self.record_focus, cx);
        let target = window.window_handle();
        let view = cx.weak_entity();
        let area = self.record_focus.clone();
        // Key presses are taken ahead of the window's key bindings, so a
        // chord such as Ctrl+W records instead of closing the window.
        let interceptor = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != target || !area.contains_focused(window, cx) {
                return;
            }
            cx.stop_propagation();
            view.update(cx, |view, cx| {
                view.record_press(&event.keystroke, window, cx);
            })
            .ok();
        });
        let focus_out = cx.on_focus_out(&self.record_focus, window, |view, _, window, cx| {
            view.finish_recording(window, cx);
        });
        self.mode = EditorMode::Recording(Capture {
            started: Instant::now(),
            recorder: Recorder::new(window.modifiers()),
            _interceptor: interceptor,
            _focus_out: focus_out,
        });
        cx.notify();
    }

    fn record_press(&mut self, keystroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        if let EditorMode::Recording(capture) = &mut self.mode {
            capture.recorder.press(keystroke, capture.started.elapsed());
        }
        self.show_recording(window, cx);
    }

    fn record_release(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let EditorMode::Recording(capture) = &mut self.mode {
            capture.recorder.release(name, capture.started.elapsed());
        }
        self.show_recording(window, cx);
    }

    fn record_modifiers(
        &mut self,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let EditorMode::Recording(capture) = &mut self.mode {
            capture
                .recorder
                .modifiers(modifiers, capture.started.elapsed());
        }
        self.show_recording(window, cx);
    }

    /// Write the recording so far into the code field. The text is not
    /// checked until the recording stops: while a key is still held it ends
    /// in a `down` with no `up`, which is not yet a mistake. The field is
    /// scrolled to its end so the newest line stays in view; the cursor is
    /// left alone, because moving it would take focus from the recorder.
    fn show_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let EditorMode::Recording(capture) = &self.mode else {
            return;
        };
        let text = capture.recorder.text();
        if text.is_empty() {
            return;
        }
        self.editor.update(cx, |editor, cx| {
            editor.set_value(text, window, cx);
            // Past the end: the editor clamps it, which shows the last line.
            editor.set_scroll_offset(point(px(0.), px(-SCROLL_TO_END)), cx);
        });
        cx.notify();
    }

    /// Stop recording and return to editing. A recording with at least one
    /// key replaces the text; an empty one leaves it as it was.
    fn finish_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let EditorMode::Recording(capture) = &self.mode else {
            return;
        };
        let text = capture.recorder.finished_text(capture.started.elapsed());
        let skipped = capture.recorder.skipped();
        if !text.is_empty() {
            self.set_text(&text, window, cx);
        }
        self.edit(skipped, cx);
    }
}

/// The editor positions an error covers. Positions are zero-based.
fn error_span(error: &MacroParseError) -> (Position, Position) {
    let position = |column: usize| {
        Position::new(
            u32::try_from(error.line.saturating_sub(1)).unwrap_or(u32::MAX),
            u32::try_from(column).unwrap_or(u32::MAX),
        )
    };
    let start = error.column.saturating_sub(1);
    (position(start), position(start + error.len.max(1)))
}

impl Render for MacroEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let recording = self.is_recording();
        let mono = cx.theme().mono_font_family.clone();
        let (draft, skipped) = match &self.mode {
            EditorMode::Editing { draft, skipped } => (Some(draft), *skipped),
            EditorMode::Recording(_) => (None, 0),
        };
        let status = match draft {
            None => Some((tr!("actions.macro_recording_hint"), pal.text_muted)),
            Some(Draft::Invalid(error)) => Some((
                tr!(
                    "actions.macro_error",
                    line => error.line.to_string(),
                    column => error.column.to_string(),
                    message => error.kind.to_string()
                ),
                pal.text_danger,
            )),
            Some(Draft::Valid(key_macro)) => Some((
                tr!(
                    "actions.macro_summary",
                    steps => key_macro.step_count().to_string(),
                    duration => key_macro.timeline().duration().as_millis().to_string()
                ),
                pal.text_muted,
            )),
            Some(Draft::Empty) => None,
        };
        v_flex()
            .gap_1()
            .child(
                div().debug_selector(|| "macro-editor-input".into()).child(
                    Editor::new(&self.editor)
                        .h(px(self.height))
                        .font_family(mono)
                        .text_size(cx.theme().mono_font_size),
                ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .track_focus(&self.record_focus)
                            .on_key_up(cx.listener(|this, event: &KeyUpEvent, window, cx| {
                                this.record_release(&event.keystroke.key, window, cx);
                            }))
                            .on_modifiers_changed(cx.listener(
                                |this, event: &ModifiersChangedEvent, window, cx| {
                                    this.record_modifiers(event.modifiers, window, cx);
                                },
                            ))
                            .child(
                                Button::new("macro-editor-record")
                                    .debug_selector(|| "macro-editor-record".into())
                                    .compact()
                                    .selected(recording)
                                    .label(if recording {
                                        tr!("actions.macro_stop_recording")
                                    } else {
                                        tr!("actions.record_shortcut")
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_recording(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_caption()
                            .text_color(pal.text_muted)
                            .child(tr!("actions.macro_syntax_hint")),
                    ),
            )
            .when_some(status, |editor, (text, color)| {
                editor.child(
                    div()
                        .debug_selector(|| "macro-editor-status".into())
                        .text_caption()
                        .text_color(color)
                        .child(text),
                )
            })
            .when(skipped > 0, |editor| {
                editor.child(div().text_caption().text_color(pal.text_muted).child(tr!(
                    "actions.macro_keys_skipped",
                    count => skipped.to_string()
                )))
            })
    }
}
