//! The Macros window's import panel: the Smart Actions found in Logi
//! Options+, and which of them to add to the library.

use gpui::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
};
use gpui_kit::component::{
    Disableable as _, Icon, IconName, Selectable as _, button::ButtonVariants as _, h_flex, v_flex,
};
use openlogi_core::config::MacroLibraryError;

use super::{MacrosView, Mode, library_error_text};
use crate::services::options_plus::{ReadError, SmartAction, Unusable};
use crate::state::{AppState, MacroCommitError};
use crate::ui::components::{MenuRow, control_button};
use crate::ui::theme::{Palette, Typography as _};

/// One Smart Action in the panel.
pub(super) struct Row {
    action: SmartAction,
    /// Ticked for import. Always false for one that cannot be imported.
    chosen: bool,
    /// Why the library refused it when the import was tried.
    refused: Option<MacroLibraryError>,
}

impl Row {
    fn importable(&self) -> bool {
        self.action.outcome.is_ok() && self.refused.is_none()
    }

    #[cfg(test)]
    pub(super) fn is_chosen(&self) -> bool {
        self.chosen
    }

    #[cfg(test)]
    pub(super) fn refusal(&self) -> Option<&MacroLibraryError> {
        self.refused.as_ref()
    }

    /// The name the Smart Action is imported under.
    fn name(&self) -> SharedString {
        match self.action.name.as_str() {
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
            Self::Found(rows) => rows.iter().filter(|row| row.chosen).count(),
            Self::Loading | Self::Failed(_) => 0,
        }
    }
}

impl MacrosView {
    /// Open the import panel and read Options+ with `read` on a background
    /// thread: copying and parsing its library can take a while, and the
    /// window must stay responsive meanwhile.
    pub(super) fn begin_import(
        &mut self,
        read: impl FnOnce() -> Result<Vec<SmartAction>, ReadError> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let back = self.mode.saved().map(str::to_string);
        self.set_mode(
            Mode::Import {
                panel: ImportPanel::Loading,
                back,
            },
            cx,
        );
        cx.spawn(async move |this, cx| {
            // Errors are worded on the background thread's side of the
            // boundary only as far as their kind; the text is made here.
            let found = cx.background_executor().spawn(async move { read() }).await;
            this.update(cx, |this, cx| this.import_loaded(found, cx))
                .ok();
        })
        .detach();
    }

    /// Show what reading Options+ returned, unless the import was cancelled
    /// meanwhile. Every Smart Action that can be imported starts ticked.
    fn import_loaded(
        &mut self,
        found: Result<Vec<SmartAction>, ReadError>,
        cx: &mut Context<Self>,
    ) {
        let Mode::Import {
            panel: ImportPanel::Loading,
            back,
        } = &self.mode
        else {
            return;
        };
        let back = back.clone();
        let panel = match found {
            Ok(actions) => ImportPanel::Found(
                actions
                    .into_iter()
                    .map(|action| Row {
                        chosen: action.outcome.is_ok(),
                        action,
                        refused: None,
                    })
                    .collect(),
            ),
            Err(ReadError::NotFound) => ImportPanel::Failed(tr!("macros.import_not_found")),
            Err(error) => ImportPanel::Failed(tr!(
                "macros.import_failed",
                reason => error.to_string()
            )),
        };
        self.set_mode(Mode::Import { panel, back }, cx);
    }

    fn toggle_import_row(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Mode::Import {
            panel: ImportPanel::Found(rows),
            ..
        } = &mut self.mode
            && let Some(row) = rows.get_mut(index)
            && row.importable()
        {
            row.chosen = !row.chosen;
            cx.notify();
        }
    }

    /// Leave the import and go back to the macro the editor holds.
    fn cancel_import(&mut self, cx: &mut Context<Self>) {
        if let Mode::Import { back, .. } = &self.mode {
            let back = back.clone();
            self.set_mode(Mode::editing(back), cx);
        }
    }

    /// Add the ticked Smart Actions to the library.
    ///
    /// When all of them land, the first is shown. Any the library refused
    /// stay in the panel, unticked, each with the reason; a write that
    /// failed leaves the panel as it was with the failure said.
    fn import_chosen(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let Mode::Import {
            panel: ImportPanel::Found(rows),
            back,
        } = &self.mode
        else {
            return;
        };
        let back = back.clone();
        // The position of each requested macro among the panel's rows.
        let requested: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.chosen)
            .map(|(index, _)| index)
            .collect();
        let macros: Vec<_> = requested
            .iter()
            .filter_map(|&index| {
                let row = &rows[index];
                let key_macro = row.action.outcome.as_ref().ok()?.clone();
                Some((row.name().to_string(), key_macro))
            })
            .collect();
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
                self.set_mode(Mode::Import { panel, back }, cx);
                return;
            }
        };
        if imported.refused.is_empty() {
            let first = imported.added.into_iter().next().or(back);
            self.select(first, window, cx);
            return;
        }
        // Keep only what did not land, so the reasons stay on screen.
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
                let at = refused.iter().position(|(refused, _)| *refused == index)?;
                row.refused = Some(refused.swap_remove(at).1);
                row.chosen = false;
                Some(row)
            })
            .collect();
        let panel = ImportPanel::Found(rows);
        self.set_mode(Mode::Import { panel, back }, cx);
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
    if let Some(refused) = &row.refused {
        return tr!(
            "macros.import_refused",
            reason => library_error_text(refused).to_string()
        );
    }
    match &row.action.outcome {
        Ok(key_macro) => tr!(
            "macros.import_summary",
            steps => key_macro.step_count().to_string(),
            duration => key_macro.timeline().duration().as_millis().to_string()
        ),
        Err(reason) => unusable_text(reason),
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
    let usable = row.importable();
    let left_out = (!row.action.skipped.is_empty()).then(|| {
        tr!(
            "macros.import_left_out",
            kinds => row.action.skipped.join(", ")
        )
    });
    let view = view.clone();
    MenuRow::new(("macros-import-row", index))
        .debug_selector(move || format!("macros-import-row-{index}"))
        .selected(row.chosen)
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
                        .text_color(if row.refused.is_some() {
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
        .when(row.chosen, |menu_row| {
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
