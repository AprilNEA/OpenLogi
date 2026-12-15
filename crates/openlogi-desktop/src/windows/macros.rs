//! The Macros window: the library of saved macros.
//!
//! A saved macro is written once here and bound by name from any picker, so
//! editing it changes every binding that plays it. The window lists the
//! library, edits one macro at a time in the same editor the pickers use, and
//! shows where the selected macro is bound. Every change goes through
//! [`AppState`]'s `commit_macro_*` methods into `[macros]`.
//!
//! What the window is doing is one [`Mode`], changed only by
//! [`MacrosView::set_mode`]: a macro being written, a saved one being edited,
//! a deletion or the loss of unsaved changes waiting to be confirmed, or an
//! import from Logi Options+.

mod import;
#[cfg(test)]
mod tests;

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Size, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_kit::component::{
    Disableable as _, Selectable as _,
    button::ButtonVariants as _,
    h_flex,
    input::{InputEvent, InputState},
    v_flex,
};
use openlogi_core::config::{Config, MacroLibraryError, MacroUseControl};

use crate::features::binding_editor::MacroEditor;
use crate::features::profiles::profile_name;
use crate::state::{AppState, MacroCommitError, MacroUseRow};
use crate::ui::components::{MenuRow, control_button, control_input};
use crate::ui::theme::{self, Palette, Typography as _};
use crate::windows::{self, AuxWindow};

/// Height of the code field: the window has room for a longer macro than a
/// binding picker does.
const EDITOR_HEIGHT: f32 = 300.;

/// The size the window is authored for, which is also its floor.
const WINDOW_SIZE: Size<gpui::Pixels> = Size {
    width: px(900.),
    height: px(640.),
};

/// Open the Macros window, or focus it when it is already open.
pub fn open(cx: &mut App) {
    windows::open_or_focus(
        |reg| &mut reg.macros,
        window_title(),
        WINDOW_SIZE,
        MacrosView::new,
        cx,
    );
}

/// The window's native title — one definition for open and the live-language
/// retitle ([`windows::retitle_open`]).
pub(crate) fn window_title() -> SharedString {
    tr!("macros.title")
}

/// What the window is doing. Each variant carries only what is true of it:
/// there is no pending deletion without a saved macro to delete, and no save
/// error while importing.
enum Mode {
    /// Writing a macro that is not saved yet.
    New {
        /// Why the last save was refused.
        error: Option<MacroCommitError>,
    },
    /// Editing the macro saved as `name`.
    Editing {
        name: String,
        /// Why the last save or deletion was refused.
        error: Option<MacroCommitError>,
    },
    /// Delete was clicked for the macro saved as `name` and waits to be
    /// confirmed.
    ConfirmDelete { name: String },
    /// Another macro was chosen, or the window told to close, while the
    /// editor held unsaved changes, and waits for the user to give them up.
    ConfirmDiscard {
        /// The saved macro the changes are to; `None` for an unsaved one.
        editing: Option<String>,
        next: AfterDiscard,
    },
    /// Importing from Logi Options+.
    Import {
        panel: import::ImportPanel,
        /// The saved macro the editor still holds, to go back to on Cancel;
        /// `None` for an unsaved one.
        back: Option<String>,
        /// Which read of Options+ this import is showing or waiting for.
        attempt: u64,
    },
}

/// What was asked for that would lose unsaved changes.
enum AfterDiscard {
    /// Show this saved macro, or a new one for `None`.
    Show(Option<String>),
    /// Close the window.
    Close,
}

impl Mode {
    /// The mode that edits the macro saved as `name`, or a new one.
    fn editing(name: Option<String>) -> Self {
        match name {
            Some(name) => Self::Editing { name, error: None },
            None => Self::New { error: None },
        }
    }

    /// The saved macro this mode is about, if it is about one.
    fn saved(&self) -> Option<&str> {
        match self {
            Self::Editing { name, .. } | Self::ConfirmDelete { name } => Some(name),
            Self::ConfirmDiscard { editing, .. } => editing.as_deref(),
            Self::Import { back, .. } => back.as_deref(),
            Self::New { .. } => None,
        }
    }

    fn error(&self) -> Option<&MacroCommitError> {
        match self {
            Self::New { error } | Self::Editing { error, .. } => error.as_ref(),
            Self::ConfirmDelete { .. } | Self::ConfirmDiscard { .. } | Self::Import { .. } => None,
        }
    }
}

/// Standalone Macros window root view.
pub struct MacrosView {
    focus_handle: FocusHandle,
    name: Entity<InputState>,
    editor: Entity<MacroEditor>,
    /// Changed only by [`Self::set_mode`].
    mode: Mode,
    /// How many imports have been started; the latest is the current one.
    import_attempts: u64,
    appearance_obs: Option<Subscription>,
    #[expect(dead_code, reason = "held to repaint when the config changes")]
    state_obs: Subscription,
}

impl MacrosView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let name =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr!("macros.name_placeholder")));
        cx.subscribe(&name, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.clear_error(cx);
                // Whether Save is enabled depends on the name.
                cx.notify();
            }
        })
        .detach();
        let editor = cx.new(|cx| MacroEditor::new(window, cx).with_height(EDITOR_HEIGHT));
        cx.observe(&editor, |_, _, cx| cx.notify()).detach();
        let state_obs = cx.subscribe(&AppState::global(cx), |_, _, _, cx| cx.notify());
        let mut view = Self {
            focus_handle,
            name,
            editor,
            mode: Mode::New { error: None },
            import_attempts: 0,
            appearance_obs: None,
            state_obs,
        };
        // Open on the first saved macro, when there is one.
        let first =
            AppState::try_read(cx).and_then(|state| state.saved_macro_names().into_iter().next());
        view.select(first, window, cx);
        let this = cx.weak_entity();
        windows::guard_close(window, cx, move |cx| {
            this.update(cx, Self::may_close).unwrap_or(true)
        });
        view
    }

    /// Whether the window may close now. With unsaved changes it may not:
    /// this asks about them instead.
    fn may_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.is_dirty(cx) {
            self.confirm_discard(AfterDiscard::Close, cx);
            return false;
        }
        true
    }

    fn confirm_discard(&mut self, next: AfterDiscard, cx: &mut Context<Self>) {
        let editing = self.mode.saved().map(str::to_string);
        self.set_mode(Mode::ConfirmDiscard { editing, next }, cx);
    }

    /// The one place the mode changes.
    fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.mode = mode;
        cx.notify();
    }

    /// Show the macro saved as `next`, or an empty new one, asking first when
    /// that would lose unsaved changes.
    fn request_select(
        &mut self,
        next: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_dirty(cx) {
            self.confirm_discard(AfterDiscard::Show(next), cx);
        } else {
            self.select(next, window, cx);
        }
    }

    /// Give up the unsaved changes and do what was asked for. A macro that has
    /// been removed meanwhile is replaced by a new one.
    fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Mode::ConfirmDiscard { next, .. } = &self.mode else {
            return;
        };
        match next {
            AfterDiscard::Close => window.remove_window(),
            AfterDiscard::Show(next) => {
                let next = next.clone().filter(|name| {
                    AppState::try_read(cx)
                        .is_some_and(|state| state.saved_macros().contains_key(name))
                });
                self.select(next, window, cx);
            }
        }
    }

    /// Keep the unsaved changes and go on editing them.
    fn cancel_discard(&mut self, cx: &mut Context<Self>) {
        if let Mode::ConfirmDiscard { editing, .. } = &self.mode {
            let editing = editing.clone();
            self.set_mode(Mode::editing(editing), cx);
        }
    }

    /// Load the macro saved as `saved`, or an empty new one, into the editor
    /// and edit it. Unsaved edits to what was there are discarded.
    fn select(&mut self, saved: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let text = saved
            .as_deref()
            .and_then(|name| {
                AppState::try_read(cx)
                    .and_then(|state| state.saved_macros().get(name))
                    .map(|key_macro| key_macro.source().to_string())
            })
            .unwrap_or_default();
        let name = saved.clone().unwrap_or_default();
        self.name
            .update(cx, |input, cx| input.set_value(name, window, cx));
        self.editor
            .update(cx, |editor, cx| editor.reset(&text, window, cx));
        self.set_mode(Mode::editing(saved), cx);
    }

    /// Drop a shown save error once the user edits the name again.
    fn clear_error(&mut self, cx: &mut Context<Self>) {
        if self.mode.error().is_some() {
            let saved = self.mode.saved().map(str::to_string);
            self.set_mode(Mode::editing(saved), cx);
        }
    }

    /// Whether the name or the text differs from what is saved.
    fn is_dirty(&self, cx: &App) -> bool {
        let name = self.name.read(cx).value();
        let text = self.editor.read(cx).text(cx);
        match self.mode.saved() {
            None => !name.trim().is_empty() || !text.trim().is_empty(),
            Some(saved) => {
                let saved_text = AppState::try_read(cx)
                    .and_then(|state| state.saved_macros().get(saved))
                    .map(|key_macro| key_macro.source().to_string());
                name.trim() != saved || saved_text.as_deref() != Some(text.as_str())
            }
        }
    }

    /// Whether Save would do something: a usable name, a macro that parses,
    /// and a change to save.
    fn can_save(&self, cx: &App) -> bool {
        Config::macro_name(&self.name.read(cx).value()).is_ok()
            && self.editor.read(cx).key_macro().is_some()
            && self.is_dirty(cx)
    }

    /// Save the editor's macro. Only a macro being written or edited can be
    /// saved; a refused save keeps what was selected and says why.
    fn save(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.mode, Mode::New { .. } | Mode::Editing { .. }) {
            return;
        }
        let name = self.name.read(cx).value().trim().to_string();
        let Some(key_macro) = self.editor.read(cx).key_macro().cloned() else {
            return;
        };
        let previous = self.mode.saved().map(str::to_string);
        let saved = AppState::update(cx, |state, cx| {
            let (events, saved) = state.commit_macro_save(previous.as_deref(), &name, key_macro);
            events.emit(cx);
            saved
        });
        let mode = match (saved, previous) {
            (Ok(()), _) => Mode::editing(Some(name)),
            (Err(error), Some(name)) => Mode::Editing {
                name,
                error: Some(error),
            },
            (Err(error), None) => Mode::New { error: Some(error) },
        };
        self.set_mode(mode, cx);
    }

    /// Ask for confirmation before deleting. Only a saved macro being edited
    /// can be deleted; the request is refused anywhere else.
    fn request_delete(&mut self, cx: &mut Context<Self>) {
        if let Mode::Editing { name, .. } = &self.mode {
            let name = name.clone();
            self.set_mode(Mode::ConfirmDelete { name }, cx);
        }
    }

    fn cancel_delete(&mut self, cx: &mut Context<Self>) {
        if let Mode::ConfirmDelete { name } = &self.mode {
            let name = name.clone();
            self.set_mode(Mode::editing(Some(name)), cx);
        }
    }

    /// Delete the macro whose deletion was confirmed, then show the first
    /// one left. A deletion that could not be written keeps the macro
    /// selected and says why.
    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Mode::ConfirmDelete { name } = &self.mode else {
            return;
        };
        let name = name.clone();
        let deleted = AppState::update(cx, |state, cx| {
            let (events, deleted) = state.commit_macro_delete(&name);
            events.emit(cx);
            deleted
        });
        match deleted {
            Ok(()) => {
                let next = AppState::try_read(cx)
                    .and_then(|state| state.saved_macro_names().into_iter().next());
                self.select(next, window, cx);
            }
            Err(error) => self.set_mode(
                Mode::Editing {
                    name,
                    error: Some(error),
                },
                cx,
            ),
        }
    }

    /// A macro another writer removed cannot stay selected, be deleted, or
    /// be returned to: its text stays in the editor as an unsaved macro.
    fn forget_removed(&mut self, names: &[String], cx: &mut Context<Self>) {
        let removed = self
            .mode
            .saved()
            .is_some_and(|name| !names.iter().any(|saved| saved == name));
        if !removed {
            return;
        }
        let mode = match std::mem::replace(&mut self.mode, Mode::New { error: None }) {
            Mode::Import { panel, attempt, .. } => Mode::Import {
                panel,
                back: None,
                attempt,
            },
            Mode::New { .. }
            | Mode::Editing { .. }
            | Mode::ConfirmDelete { .. }
            | Mode::ConfirmDiscard { .. } => Mode::New { error: None },
        };
        self.set_mode(mode, cx);
    }
}

impl AuxWindow for MacrosView {
    fn set_appearance_obs(&mut self, sub: Subscription) {
        self.appearance_obs = Some(sub);
    }
}

fn error_text(error: &MacroCommitError) -> SharedString {
    match error {
        MacroCommitError::NotWritten => tr!("macros.error_not_written"),
        MacroCommitError::Refused(error) => library_error_text(error),
    }
}

fn library_error_text(error: &MacroLibraryError) -> SharedString {
    match error {
        MacroLibraryError::EmptyName => tr!("macros.error_empty_name"),
        MacroLibraryError::NameTooLong => tr!("macros.error_name_too_long"),
        MacroLibraryError::NameTaken(name) => {
            tr!("macros.error_name_taken", name => name.clone())
        }
        MacroLibraryError::Missing(name) => tr!("macros.error_missing", name => name.clone()),
    }
}

/// One line saying where a macro is bound: the device, the application
/// profile when there is one, and the control.
fn use_text(state: &AppState, row: &MacroUseRow) -> SharedString {
    let control: SharedString = match &row.usage.control {
        MacroUseControl::Button(button) => tr!(button.translation_key()),
        MacroUseControl::GShift(button) => {
            tr!("macros.use_gshift", button => tr!(button.translation_key()).to_string())
        }
        MacroUseControl::RingSlot(_) => tr!("macros.use_ring"),
        MacroUseControl::Key(trigger) => trigger.to_string().into(),
    };
    let device = row
        .device
        .clone()
        .map_or_else(|| tr!("macros.use_keyboard"), SharedString::from);
    match &row.usage.app {
        Some(app) => tr!(
            "macros.use_in_app",
            device => device.to_string(),
            control => control.to_string(),
            app => profile_name(state, app)
        ),
        None => tr!(
            "macros.use_on_device",
            device => device.to_string(),
            control => control.to_string()
        ),
    }
}

impl Render for MacrosView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::apply_ui_scale(window, cx);
        let pal = theme::palette(cx);
        let names = AppState::try_read(cx).map_or_default(AppState::saved_macro_names);
        self.forget_removed(&names, cx);

        v_flex()
            .size_full()
            .bg(pal.page)
            .text_color(pal.text_primary)
            .track_focus(&self.focus_handle)
            .when(windows::needs_client_titlebar(window), |this| {
                this.child(
                    windows::aux_title_bar(window_title(), cx)
                        .on_close_window(|_, window, cx| windows::request_close(window, cx)),
                )
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .child(self.library(&names, pal, cx))
                    .map(|panes| match &self.mode {
                        Mode::Import { panel, .. } => panes.child(import::panel(panel, pal, cx)),
                        Mode::New { .. }
                        | Mode::Editing { .. }
                        | Mode::ConfirmDelete { .. }
                        | Mode::ConfirmDiscard { .. } => panes.child(self.detail(pal, cx)),
                    }),
            )
    }
}

impl MacrosView {
    /// The list of saved macros, with the ways to start a new one.
    fn library(&self, names: &[String], pal: Palette, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let selected = match &self.mode {
            Mode::Editing { name, .. } | Mode::ConfirmDelete { name } => Some(name.as_str()),
            Mode::ConfirmDiscard { editing, .. } => editing.as_deref(),
            Mode::New { .. } | Mode::Import { .. } => None,
        };
        v_flex()
            .flex_none()
            .w(px(260.))
            .p_3()
            .gap_2()
            .border_r_1()
            .border_color(pal.border)
            .bg(pal.panel)
            .child({
                let view = view.clone();
                control_button("macros-new")
                    .debug_selector(|| "macros-new".into())
                    .w_full()
                    .label(tr!("macros.new"))
                    .on_click(move |_, window, cx| {
                        view.update(cx, |this, cx| this.request_select(None, window, cx));
                    })
            })
            // Options+ runs on Windows and macOS only.
            .when(cfg!(not(target_os = "linux")), |column| {
                let view = view.clone();
                column.child(
                    control_button("macros-import")
                        .debug_selector(|| "macros-import".into())
                        .w_full()
                        .label(tr!("macros.import"))
                        .on_click(move |_, _, cx| {
                            view.update(cx, |this, cx| {
                                this.begin_import(
                                    crate::services::options_plus::installed_smart_actions,
                                    cx,
                                );
                            });
                        }),
                )
            })
            .when(names.is_empty(), |list| {
                list.child(
                    div()
                        .py_2()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(tr!("macros.empty")),
                )
            })
            .child(
                v_flex()
                    .id("macros-list")
                    .debug_selector(|| "macros-list".into())
                    .flex_1()
                    .min_h_0()
                    .gap_0p5()
                    .overflow_y_scroll()
                    .children(names.iter().enumerate().map(|(index, name)| {
                        let view = view.clone();
                        let pick = name.clone();
                        let selector = name.clone();
                        MenuRow::new(("macros-row", index))
                            .debug_selector(move || format!("macros-row-{selector}"))
                            .selected(selected == Some(name.as_str()))
                            .child(div().min_w_0().truncate().child(name.clone()))
                            .on_click(move |_, window, cx| {
                                let pick = pick.clone();
                                view.update(cx, |this, cx| {
                                    this.request_select(Some(pick), window, cx);
                                });
                            })
                    })),
            )
    }

    /// The macro being written or edited: its name, its text and where it is
    /// bound, above a footer that stays in view with Save and Delete.
    fn detail(&self, pal: Palette, cx: &Context<Self>) -> impl IntoElement {
        let uses: Option<Vec<SharedString>> = self.mode.saved().map(|name| {
            AppState::try_read(cx).map_or_default(|state| {
                state
                    .macro_uses(name)
                    .iter()
                    .map(|row| use_text(state, row))
                    .collect()
            })
        });
        let in_use = uses.as_ref().map_or(0, Vec::len);
        v_flex()
            .flex_1()
            .min_w_0()
            .child(
                v_flex()
                    .id("macros-detail")
                    .flex_1()
                    .min_h_0()
                    .p_4()
                    .gap_3()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_caption()
                                    .text_color(pal.text_muted)
                                    .child(tr!("macros.name")),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "macros-name".into())
                                    .child(control_input(&self.name)),
                            ),
                    )
                    .child(self.editor.clone())
                    .when_some(uses.as_deref(), |detail, uses| {
                        detail.child(used_by(uses, pal))
                    }),
            )
            .child(
                v_flex()
                    .flex_none()
                    .px_4()
                    .py_3()
                    .gap_2()
                    .border_t_1()
                    .border_color(pal.border)
                    .when_some(self.mode.error(), |footer, error| {
                        footer.child(
                            div()
                                .debug_selector(|| "macros-error".into())
                                .text_caption()
                                .text_color(pal.text_danger)
                                .child(error_text(error)),
                        )
                    })
                    .child(self.actions(in_use, pal, cx)),
            )
    }

    /// Save, and Delete with its confirmation.
    fn actions(&self, in_use: usize, pal: Palette, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let can_save = self.can_save(cx);
        h_flex().gap_2().items_center().map(|row| match &self.mode {
            Mode::ConfirmDelete { .. } => {
                let confirm = view.clone();
                let cancel = view.clone();
                row.child(
                    control_button("macros-delete-confirm")
                        .debug_selector(|| "macros-delete-confirm".into())
                        .danger()
                        .label(tr!("macros.delete_confirm"))
                        .on_click(move |_, window, cx| {
                            confirm.update(cx, |this, cx| this.delete(window, cx));
                        }),
                )
                .child(
                    control_button("macros-delete-cancel")
                        .debug_selector(|| "macros-delete-cancel".into())
                        .label(tr!("common.cancel"))
                        .on_click(move |_, _, cx| {
                            cancel.update(cx, Self::cancel_delete);
                        }),
                )
                .when(in_use > 0, |row| {
                    row.child(
                        div()
                            .min_w_0()
                            .text_caption()
                            .text_color(pal.text_danger)
                            .child(tr!(
                                "macros.delete_resets",
                                count => in_use.to_string()
                            )),
                    )
                })
            }
            Mode::ConfirmDiscard { .. } => {
                let confirm = view.clone();
                row.child(
                    control_button("macros-discard-confirm")
                        .debug_selector(|| "macros-discard-confirm".into())
                        .danger()
                        .label(tr!("macros.discard_confirm"))
                        .on_click(move |_, window, cx| {
                            confirm.update(cx, |this, cx| this.discard(window, cx));
                        }),
                )
                .child(
                    control_button("macros-discard-cancel")
                        .debug_selector(|| "macros-discard-cancel".into())
                        .label(tr!("common.cancel"))
                        .on_click(move |_, _, cx| view.update(cx, Self::cancel_discard)),
                )
                .child(
                    div()
                        .min_w_0()
                        .text_caption()
                        .text_color(pal.text_danger)
                        .child(tr!("macros.discard_prompt")),
                )
            }
            Mode::New { .. } | Mode::Editing { .. } | Mode::Import { .. } => {
                let save = view.clone();
                row.child(
                    control_button("macros-save")
                        .debug_selector(|| "macros-save".into())
                        .primary()
                        .label(tr!("common.save"))
                        .disabled(!can_save)
                        .on_click(move |_, _, cx| save.update(cx, Self::save)),
                )
                .when(matches!(self.mode, Mode::Editing { .. }), |row| {
                    let view = view.clone();
                    row.child(
                        control_button("macros-delete")
                            .debug_selector(|| "macros-delete".into())
                            .label(tr!("macros.delete"))
                            .on_click(move |_, _, cx| {
                                view.update(cx, Self::request_delete);
                            }),
                    )
                })
            }
        })
    }
}

/// Where the selected macro is bound, one line per use.
fn used_by(uses: &[SharedString], pal: Palette) -> impl IntoElement {
    v_flex()
        .gap_1()
        .pt_2()
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("macros.used_by")),
        )
        .when(uses.is_empty(), |list| {
            list.child(
                div()
                    .debug_selector(|| "macros-unused".into())
                    .text_body()
                    .text_color(pal.text_muted)
                    .child(tr!("macros.unused")),
            )
        })
        .children(uses.iter().enumerate().map(|(index, text)| {
            div()
                .debug_selector(move || format!("macros-use-{index}"))
                .text_body()
                .child(text.clone())
        }))
}
