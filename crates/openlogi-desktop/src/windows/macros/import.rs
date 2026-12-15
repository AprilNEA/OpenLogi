//! The Macros window's import panel: the Smart Actions found in Logi
//! Options+, and which of them to add to the library.

use gpui::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
};
use gpui_kit::component::{
    Disableable as _, Icon, IconName, Selectable as _, button::ButtonVariants as _, h_flex, v_flex,
};
use openlogi_core::binding::KeyMacro;
use openlogi_core::config::MacroLibraryError;

use super::{MacrosView, Mode, library_error_text};
use crate::services::options_plus::{ReadError, SmartAction, Unusable};
use crate::state::{AppState, MacroCommitError};
use crate::ui::components::{MenuRow, control_button};
use crate::ui::theme::{Palette, Typography as _};

/// What can be done with one Smart Action. Exactly one of these holds, so a
/// row that cannot be imported can never be ticked, and one the library
/// refused cannot be offered again.
enum RowState {
    /// It converts to a macro, and is ticked for import or not.
    Ready { key_macro: KeyMacro, chosen: bool },
    /// It has no macro to import.
    Unusable(Unusable),
    /// It converted, and the library refused it when the import was tried.
    Refused(MacroLibraryError),
}

/// One Smart Action in the panel.
pub(super) struct Row {
    /// The name Options+ shows for it; may be empty.
    name: String,
    /// Kinds of step the import leaves out.
    skipped: Vec<String>,
    /// Changed only by [`Self::toggle`] and [`Self::refuse`].
    state: RowState,
}

impl Row {
    /// A row for `action`, ticked when it can be imported.
    fn new(action: SmartAction) -> Self {
        Self {
            name: action.name,
            skipped: action.skipped,
            state: match action.outcome {
                Ok(key_macro) => RowState::Ready {
                    key_macro,
                    chosen: true,
                },
                Err(reason) => RowState::Unusable(reason),
            },
        }
    }

    /// Tick or untick the row. Only a row that can be imported has a tick.
    fn toggle(&mut self) {
        if let RowState::Ready { chosen, .. } = &mut self.state {
            *chosen = !*chosen;
        }
    }

    /// Record that the library refused the row's macro. Only a row that was
    /// offered for import can have been refused.
    fn refuse(&mut self, error: MacroLibraryError) {
        if matches!(self.state, RowState::Ready { .. }) {
            self.state = RowState::Refused(error);
        }
    }

    /// The macro to import, when the row is ticked.
    fn chosen_macro(&self) -> Option<&KeyMacro> {
        match &self.state {
            RowState::Ready {
                key_macro,
                chosen: true,
            } => Some(key_macro),
            RowState::Ready { chosen: false, .. }
            | RowState::Unusable(_)
            | RowState::Refused(_) => None,
        }
    }

    pub(super) fn is_chosen(&self) -> bool {
        self.chosen_macro().is_some()
    }

    #[cfg(test)]
    pub(super) fn refusal(&self) -> Option<&MacroLibraryError> {
        match &self.state {
            RowState::Refused(error) => Some(error),
            RowState::Ready { .. } | RowState::Unusable(_) => None,
        }
    }

    #[cfg(test)]
    pub(super) fn label(&self) -> &str {
        &self.name
    }

    /// The name the Smart Action is imported under.
    fn name(&self) -> SharedString {
        match self.name.as_str() {
            "" => tr!("macros.import_unnamed"),
            name => name.to_string().into(),
        }
    }
}

/// Where the import stands.
pub(super) enum ImportPanel {
    /// Options+ is being read, off the window's thread.
    Loading,
    Found(Vec<Row>),
    /// Why nothing could be read or written, already worded for the user.
    Failed(SharedString),
}

impl ImportPanel {
    fn chosen(&self) -> usize {
        match self {
            Self::Found(rows) => rows.iter().filter(|row| row.is_chosen()).count(),
            Self::Loading | Self::Failed(_) => 0,
        }
    }
}

impl MacrosView {
    /// Open the import panel and read Options+ with `read` on a background
    /// thread: copying and parsing its library can take a while, and the
    /// window must stay responsive meanwhile.
    ///
    /// Each call is a new attempt. The read carries its attempt's number,
    /// and its result is shown only while that attempt is still the one the
    /// panel is waiting for.
    pub(super) fn begin_import(
        &mut self,
        read: impl FnOnce() -> Result<Vec<SmartAction>, ReadError> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let back = self.mode.saved().map(str::to_string);
        self.import_attempts += 1;
        let attempt = self.import_attempts;
        self.set_mode(
            Mode::Import {
                panel: ImportPanel::Loading,
                back,
                attempt,
            },
            cx,
        );
        cx.spawn(async move |this, cx| {
            let found = cx.background_executor().spawn(async move { read() }).await;
            this.update(cx, |this, cx| this.import_loaded(attempt, found, cx))
                .ok();
        })
        .detach();
    }

    /// Show what the read for `attempt` returned. A result is dropped when
    /// the panel is no longer waiting for that attempt: the import was
    /// cancelled, or cancelled and started again, in which case the newer
    /// read's result is the one to show.
    fn import_loaded(
        &mut self,
        attempt: u64,
        found: Result<Vec<SmartAction>, ReadError>,
        cx: &mut Context<Self>,
    ) {
        let Mode::Import {
            panel: ImportPanel::Loading,
            back,
            attempt: waiting_for,
        } = &self.mode
        else {
            return;
        };
        if *waiting_for != attempt {
            return;
        }
        let back = back.clone();
        let panel = match found {
            Ok(actions) => ImportPanel::Found(actions.into_iter().map(Row::new).collect()),
            Err(ReadError::NotFound) => ImportPanel::Failed(tr!("macros.import_not_found")),
            Err(error) => ImportPanel::Failed(tr!(
                "macros.import_failed",
                reason => error.to_string()
            )),
        };
        self.set_mode(
            Mode::Import {
                panel,
                back,
                attempt,
            },
            cx,
        );
    }

    /// Deliver a read's result as the background task would.
    #[cfg(test)]
    pub(super) fn deliver_import(
        &mut self,
        attempt: u64,
        found: Result<Vec<SmartAction>, ReadError>,
        cx: &mut Context<Self>,
    ) {
        self.import_loaded(attempt, found, cx);
    }

    fn toggle_import_row(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Mode::Import {
            panel: ImportPanel::Found(rows),
            ..
        } = &mut self.mode
            && let Some(row) = rows.get_mut(index)
        {
            row.toggle();
            cx.notify();
        }
    }

    /// Leave the import and go back to the macro the editor holds.
    pub(super) fn cancel_import(&mut self, cx: &mut Context<Self>) {
        if let Mode::Import { back, .. } = &self.mode {
            let back = back.clone();
            self.set_mode(Mode::editing(back), cx);
        }
    }

    /// Add the ticked Smart Actions to the library.
    ///
    /// When all of them land, the first is shown, unless the editor still
    /// holds unsaved changes, which it then goes back to. Any the library refused
    /// stay in the panel, each with the reason, beside those left unticked; a write that failed leaves
    /// the panel open with the failure said.
    fn import_chosen(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let Mode::Import {
            panel: ImportPanel::Found(rows),
            back,
            attempt,
        } = &self.mode
        else {
            return;
        };
        let (back, attempt) = (back.clone(), *attempt);
        // Each requested macro with its position among the panel's rows.
        let (requested, macros): (Vec<usize>, Vec<_>) = rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                let key_macro = row.chosen_macro()?.clone();
                Some((index, (row.name().to_string(), key_macro)))
            })
            .unzip();
        if macros.is_empty() {
            return;
        }
        let imported = AppState::update(cx, |state, cx| {
            let (events, imported) = state.commit_macros_import(macros);
            events.emit(cx);
            imported
        });
        let imported = match imported {
            Ok(imported) => imported,
            Err(MacroCommitError::NotWritten | MacroCommitError::Refused(_)) => {
                let panel = ImportPanel::Failed(tr!("macros.error_not_written"));
                self.set_mode(
                    Mode::Import {
                        panel,
                        back,
                        attempt,
                    },
                    cx,
                );
                return;
            }
        };
        if imported.refused.is_empty() {
            if self.is_dirty(cx) {
                self.set_mode(Mode::editing(back), cx);
                return;
            }
            let first = imported.added.into_iter().next().or(back);
            self.select(first, window, cx);
            return;
        }
        // Drop only what landed: the reasons stay on screen, and what was
        // not ticked can still be.
        let Mode::Import {
            panel: ImportPanel::Found(rows),
            ..
        } = std::mem::replace(&mut self.mode, Mode::editing(None))
        else {
            return;
        };
        let mut refused: Vec<(usize, MacroLibraryError)> = imported
            .refused
            .into_iter()
            .filter_map(|(position, error)| Some((*requested.get(position)?, error)))
            .collect();
        let rows = rows
            .into_iter()
            .enumerate()
            .filter_map(|(index, mut row)| {
                if let Some(at) = refused.iter().position(|(refused, _)| *refused == index) {
                    row.refuse(refused.swap_remove(at).1);
                } else if requested.contains(&index) {
                    return None;
                }
                Some(row)
            })
            .collect();
        self.set_mode(
            Mode::Import {
                panel: ImportPanel::Found(rows),
                back,
                attempt,
            },
            cx,
        );
    }
}

fn unusable_text(reason: &Unusable) -> SharedString {
    match reason {
        Unusable::NoKeys => tr!("macros.import_no_keys"),
        Unusable::UnknownKey(code) => {
            tr!("macros.import_unknown_key", code => code.to_string())
        }
        Unusable::Invalid(reason) => tr!("macros.import_invalid", reason => reason.clone()),
    }
}

/// The line under a Smart Action's name: what the import makes of it.
fn outcome_text(row: &Row) -> SharedString {
    match &row.state {
        RowState::Ready { key_macro, .. } => tr!(
            "macros.import_summary",
            steps => key_macro.step_count().to_string(),
            duration => key_macro.timeline().duration().as_millis().to_string()
        ),
        RowState::Unusable(reason) => unusable_text(reason),
        RowState::Refused(error) => tr!(
            "macros.import_refused",
            reason => library_error_text(error).to_string()
        ),
    }
}

/// The import panel, in place of the macro detail pane: what was found,
/// above a footer that stays in view with Import and Cancel.
pub(super) fn panel(
    panel: &ImportPanel,
    pal: Palette,
    cx: &Context<MacrosView>,
) -> impl IntoElement {
    let view = cx.entity();
    let chosen = panel.chosen();
    let message = |selector: &'static str, text: SharedString| {
        div()
            .debug_selector(move || selector.into())
            .text_body()
            .text_color(pal.text_muted)
            .child(text)
    };
    v_flex()
        .debug_selector(|| "macros-import-panel".into())
        .flex_1()
        .min_w_0()
        .child(
            v_flex()
                .id("macros-import-list")
                .flex_1()
                .min_h_0()
                .p_4()
                .gap_3()
                .overflow_y_scroll()
                .child(div().text_body().child(tr!("macros.import_heading")))
                .map(|pane| match panel {
                    ImportPanel::Loading => pane.child(message(
                        "macros-import-loading",
                        tr!("macros.import_loading"),
                    )),
                    ImportPanel::Failed(text) => {
                        pane.child(message("macros-import-failed", text.clone()))
                    }
                    ImportPanel::Found(rows) if rows.is_empty() => {
                        pane.child(message("macros-import-none", tr!("macros.import_none")))
                    }
                    ImportPanel::Found(rows) => pane
                        .child(
                            div()
                                .text_caption()
                                .text_color(pal.text_muted)
                                .child(tr!("macros.import_hint")),
                        )
                        .child(
                            v_flex().gap_0p5().children(
                                rows.iter()
                                    .enumerate()
                                    .map(|(index, row)| import_row(index, row, &view, pal)),
                            ),
                        ),
                }),
        )
        .child(
            h_flex()
                .flex_none()
                .px_4()
                .py_3()
                .gap_2()
                .border_t_1()
                .border_color(pal.border)
                .child({
                    let view = view.clone();
                    control_button("macros-import-confirm")
                        .debug_selector(|| "macros-import-confirm".into())
                        .primary()
                        .label(tr!("macros.import_selected", count => chosen.to_string()))
                        .disabled(chosen == 0)
                        .on_click(move |_, window, cx| {
                            view.update(cx, |this, cx| this.import_chosen(window, cx));
                        })
                })
                .child(
                    control_button("macros-import-cancel")
                        .debug_selector(|| "macros-import-cancel".into())
                        .label(tr!("common.cancel"))
                        .on_click(move |_, _, cx| view.update(cx, MacrosView::cancel_import)),
                ),
        )
}

/// One Smart Action: a row that ticks and unticks it, or, when it cannot be
/// imported, its name with the reason.
fn import_row(
    index: usize,
    row: &Row,
    view: &gpui::Entity<MacrosView>,
    pal: Palette,
) -> impl IntoElement {
    let usable = matches!(row.state, RowState::Ready { .. });
    let refused = matches!(row.state, RowState::Refused(_));
    let chosen = row.is_chosen();
    let left_out = (!row.skipped.is_empty()).then(|| {
        tr!(
            "macros.import_left_out",
            kinds => row.skipped.join(", ")
        )
    });
    let view = view.clone();
    MenuRow::new(("macros-import-row", index))
        .debug_selector(move || format!("macros-import-row-{index}"))
        .selected(chosen)
        .child(
            v_flex()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .when(!usable, |name| name.text_color(pal.text_muted))
                        .child(row.name()),
                )
                .child(
                    div()
                        .text_caption()
                        .text_color(if refused {
                            pal.text_danger
                        } else {
                            pal.text_muted
                        })
                        .child(outcome_text(row)),
                )
                .children(left_out.map(|left_out| {
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(left_out)
                })),
        )
        .when(chosen, |menu_row| {
            menu_row.child(
                div().flex_none().size_3().child(
                    Icon::new(IconName::Check)
                        .size_3()
                        .text_color(gpui::rgb(crate::ui::theme::ACCENT_BLUE)),
                ),
            )
        })
        .on_click(move |_, _, cx| {
            view.update(cx, |this, cx| this.toggle_import_row(index, cx));
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usable() -> Row {
        Row::new(SmartAction {
            name: "Keys".into(),
            outcome: Ok("tap A".parse().expect("valid macro")),
            skipped: Vec::new(),
        })
    }

    fn unusable() -> Row {
        Row::new(SmartAction {
            name: "Launcher".into(),
            outcome: Err(Unusable::NoKeys),
            skipped: vec!["OPEN_WEB_PAGE".into()],
        })
    }

    #[test]
    fn a_usable_row_starts_ticked_and_toggles() {
        let mut row = usable();
        assert!(row.is_chosen());
        row.toggle();
        assert!(!row.is_chosen());
        assert!(row.chosen_macro().is_none());
        row.toggle();
        assert!(row.is_chosen());
    }

    #[test]
    fn import_row_rejects_selection_after_refusal() {
        let mut row = usable();
        row.refuse(MacroLibraryError::NameTooLong);
        assert_eq!(row.refusal(), Some(&MacroLibraryError::NameTooLong));
        assert!(!row.is_chosen());
        row.toggle();
        assert!(!row.is_chosen(), "a refused row cannot be ticked again");
        // A second refusal does not replace the first reason.
        row.refuse(MacroLibraryError::EmptyName);
        assert_eq!(row.refusal(), Some(&MacroLibraryError::NameTooLong));
    }

    #[test]
    fn an_unusable_row_rejects_selection_and_refusal() {
        let mut row = unusable();
        assert!(!row.is_chosen());
        row.toggle();
        assert!(!row.is_chosen());
        row.refuse(MacroLibraryError::NameTooLong);
        assert_eq!(row.refusal(), None);
        assert!(matches!(row.state, RowState::Unusable(Unusable::NoKeys)));
    }
}
