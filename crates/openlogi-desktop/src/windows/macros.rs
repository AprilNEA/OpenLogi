//! The Macros window: the library of saved macros.
//!
//! A saved macro is written once here and bound by name from any picker, so
//! editing it changes every binding that plays it. The window lists the
//! library, edits one macro at a time in the same editor the pickers use, and
//! shows where the selected macro is bound. Every change goes through
//! [`AppState`]'s `commit_macro_*` methods into `[macros]`.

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
use crate::state::{AppState, MacroUseRow};
use crate::ui::components::{MenuRow, control_button, control_input};
use crate::ui::theme::{self, Palette, Typography as _};
use crate::windows::{self, AuxWindow};

/// Height of the code field: the window has room for a longer macro than a
/// binding picker does.
const EDITOR_HEIGHT: f32 = 300.;

/// Open the Macros window, or focus it when it is already open.
pub fn open(cx: &mut App) {
    windows::open_or_focus(
        |reg| &mut reg.macros,
        window_title(),
        Size::new(px(900.), px(640.)),
        MacrosView::new,
        cx,
    );
}

/// The window's native title — one definition for open and the live-language
/// retitle ([`windows::retitle_open`]).
pub(crate) fn window_title() -> SharedString {
    tr!("macros.title")
}

/// Which macro the editor holds.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Selection {
    /// A macro not saved yet.
    New,
    /// The macro saved under this name.
    Saved(String),
}

/// Standalone Macros window root view.
pub struct MacrosView {
    focus_handle: FocusHandle,
    name: Entity<InputState>,
    editor: Entity<MacroEditor>,
    selection: Selection,
    /// Why the last save was refused.
    error: Option<MacroLibraryError>,
    /// Delete was clicked once and waits to be confirmed.
    confirming_delete: bool,
    /// The Smart Actions found in Options+, while the import panel is open.
    import: Option<import::ImportPanel>,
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
                this.error = None;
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
            selection: Selection::New,
            error: None,
            confirming_delete: false,
            import: None,
            appearance_obs: None,
            state_obs,
        };
        // Open on the first saved macro, when there is one.
        let first =
            AppState::try_read(cx).and_then(|state| state.saved_macro_names().into_iter().next());
        if let Some(first) = first {
            view.select(Selection::Saved(first), window, cx);
        }
        view
    }

    /// Show `selection` in the editor, discarding unsaved edits.
    fn select(&mut self, selection: Selection, window: &mut Window, cx: &mut Context<Self>) {
        let (name, text) = match &selection {
            Selection::New => (String::new(), String::new()),
            Selection::Saved(name) => {
                let text = AppState::try_read(cx)
                    .and_then(|state| state.saved_macros().get(name))
                    .map_or_default(|key_macro| key_macro.source().to_string());
                (name.clone(), text)
            }
        };
        self.name
            .update(cx, |input, cx| input.set_value(name, window, cx));
        self.editor
            .update(cx, |editor, cx| editor.reset(&text, window, cx));
        self.selection = selection;
        self.error = None;
        self.confirming_delete = false;
        self.import = None;
        cx.notify();
    }

    /// The saved name the editor's macro replaces, if it is a saved one.
    fn previous(&self) -> Option<&str> {
        match &self.selection {
            Selection::New => None,
            Selection::Saved(name) => Some(name),
        }
    }

    /// Whether the name or the text differs from what is saved.
    fn is_dirty(&self, cx: &App) -> bool {
        let name = self.name.read(cx).value();
        let text = self.editor.read(cx).text(cx);
        match &self.selection {
            Selection::New => !name.trim().is_empty() || !text.trim().is_empty(),
            Selection::Saved(saved) => {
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
        let editor = self.editor.read(cx);
        Config::macro_name(&self.name.read(cx).value()).is_ok()
            && editor.key_macro().is_some()
            && !editor.is_recording()
            && self.is_dirty(cx)
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_string();
        let Some(key_macro) = self.editor.read(cx).key_macro().cloned() else {
            return;
        };
        let previous = self.previous().map(str::to_string);
        let result = AppState::update(cx, |state, cx| {
            state
                .commit_macro_save(previous.as_deref(), &name, key_macro)
                .map(|events| events.emit(cx))
        });
        match result {
            Ok(()) => {
                self.selection = Selection::Saved(name);
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
        self.confirming_delete = false;
        cx.notify();
    }

    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.previous().map(str::to_string) else {
            return;
        };
        AppState::apply(cx, |state| state.commit_macro_delete(&name));
        let next = AppState::try_read(cx)
            .and_then(|state| state.saved_macro_names().into_iter().next())
            .map_or(Selection::New, Selection::Saved);
        self.select(next, window, cx);
    }
}

impl AuxWindow for MacrosView {
    fn set_appearance_obs(&mut self, sub: Subscription) {
        self.appearance_obs = Some(sub);
    }
}

fn error_text(error: &MacroLibraryError) -> SharedString {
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
fn use_text(row: &MacroUseRow) -> SharedString {
    let control: SharedString = match &row.usage.control {
        MacroUseControl::Button(button) => button.to_string().into(),
        MacroUseControl::GShift(button) => {
            tr!("macros.use_gshift", button => button.to_string())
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
            app => app_name(app)
        ),
        None => tr!(
            "macros.use_on_device",
            device => device.to_string(),
            control => control.to_string()
        ),
    }
}

/// A short name for an application profile key: an alias as written, or the
/// file name of an executable path.
fn app_name(app: &str) -> String {
    let app = app.strip_prefix("app:").unwrap_or(app);
    app.rsplit(['\\', '/'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(app)
        .to_string()
}

impl Render for MacrosView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::apply_ui_scale(window, cx);
        let pal = theme::palette(cx);
        let names = AppState::try_read(cx).map_or_default(AppState::saved_macro_names);
        // A macro removed by another writer cannot stay selected.
        if let Selection::Saved(name) = &self.selection
            && !names.contains(name)
        {
            self.selection = Selection::New;
        }
        let uses = self
            .previous()
            .map(|name| AppState::try_read(cx).map_or_default(|state| state.macro_uses(name)));

        v_flex()
            .size_full()
            .bg(pal.page)
            .text_color(pal.text_primary)
            .track_focus(&self.focus_handle)
            .when(windows::needs_client_titlebar(window), |this| {
                this.child(windows::aux_title_bar(window_title(), cx))
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .child(self.library(&names, pal, cx))
                    .map(|panes| match &self.import {
                        Some(panel) => panes.child(import::panel(panel, pal, cx)),
                        None => panes.child(self.detail(uses.as_deref(), pal, cx)),
                    }),
            )
    }
}

impl MacrosView {
    /// The list of saved macros, with the way to start a new one.
    fn library(&self, names: &[String], pal: Palette, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.entity();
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
                        view.update(cx, |this, cx| this.select(Selection::New, window, cx));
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
                                    crate::services::options_plus::installed_smart_actions(),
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
                    .flex_1()
                    .min_h_0()
                    .gap_0p5()
                    .overflow_y_scroll()
                    .children(names.iter().enumerate().map(|(index, name)| {
                        let selected = self.previous() == Some(name.as_str());
                        let view = view.clone();
                        let pick = name.clone();
                        let selector = name.clone();
                        MenuRow::new(("macros-row", index))
                            .debug_selector(move || format!("macros-row-{selector}"))
                            .selected(selected)
                            .child(div().min_w_0().truncate().child(name.clone()))
                            .on_click(move |_, window, cx| {
                                let pick = pick.clone();
                                view.update(cx, |this, cx| {
                                    this.select(Selection::Saved(pick), window, cx);
                                });
                            })
                    })),
            )
    }

    /// The selected macro: its name, its text, Save and Delete, and where it
    /// is bound.
    fn detail(
        &self,
        uses: Option<&[MacroUseRow]>,
        pal: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let in_use = uses.map_or(0, <[MacroUseRow]>::len);
        v_flex()
            .id("macros-detail")
            .flex_1()
            .min_w_0()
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
            .when_some(self.error.as_ref(), |detail, error| {
                detail.child(
                    div()
                        .debug_selector(|| "macros-error".into())
                        .text_caption()
                        .text_color(pal.text_danger)
                        .child(error_text(error)),
                )
            })
            .child(self.actions(in_use, pal, cx))
            .when_some(uses, |detail, uses| detail.child(used_by(uses, pal)))
    }

    /// Save, and Delete with its confirmation.
    fn actions(&self, in_use: usize, pal: Palette, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let can_save = self.can_save(cx);
        let saved = self.previous().is_some();
        h_flex()
            .gap_2()
            .items_center()
            .child({
                let view = view.clone();
                control_button("macros-save")
                    .debug_selector(|| "macros-save".into())
                    .primary()
                    .label(tr!("common.save"))
                    .disabled(!can_save)
                    .on_click(move |_, _, cx| view.update(cx, Self::save))
            })
            .when(saved && !self.confirming_delete, |row| {
                let view = view.clone();
                row.child(
                    control_button("macros-delete")
                        .debug_selector(|| "macros-delete".into())
                        .label(tr!("macros.delete"))
                        .on_click(move |_, _, cx| {
                            view.update(cx, |this, cx| {
                                this.confirming_delete = true;
                                cx.notify();
                            });
                        }),
                )
            })
            .when(saved && self.confirming_delete, |row| {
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
                        .label(tr!("common.cancel"))
                        .on_click(move |_, _, cx| {
                            cancel.update(cx, |this, cx| {
                                this.confirming_delete = false;
                                cx.notify();
                            });
                        }),
                )
                .when(in_use > 0, |row| {
                    row.child(div().text_caption().text_color(pal.text_danger).child(tr!(
                        "macros.delete_resets",
                        count => in_use.to_string()
                    )))
                })
            })
    }
}

/// Where the selected macro is bound.
fn used_by(uses: &[MacroUseRow], pal: Palette) -> impl IntoElement {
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
        .children(uses.iter().enumerate().map(|(index, row)| {
            div()
                .debug_selector(move || format!("macros-use-{index}"))
                .text_body()
                .child(use_text(row))
        }))
}
