//! The Macros window's import panel: the Smart Actions found in Logi
//! Options+, and which of them to add to the library.

use gpui::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
};
use gpui_kit::component::{
    Disableable as _, Icon, IconName, Selectable as _, button::ButtonVariants as _, h_flex, v_flex,
};

use super::{MacrosView, Selection};
use crate::services::options_plus::{ReadError, SmartAction, Unusable};
use crate::state::AppState;
use crate::ui::components::{MenuRow, control_button};
use crate::ui::theme::{Palette, Typography as _};

/// One Smart Action in the panel.
pub(super) struct Row {
    action: SmartAction,
    /// Ticked for import. Always false for one that cannot be imported.
    chosen: bool,
}

/// What reading Options+ found.
pub(super) enum ImportPanel {
    Found(Vec<Row>),
    /// Why nothing could be read, already worded for the user.
    Failed(SharedString),
}

impl ImportPanel {
    fn chosen(&self) -> usize {
        match self {
            Self::Found(rows) => rows.iter().filter(|row| row.chosen).count(),
            Self::Failed(_) => 0,
        }
    }
}

impl MacrosView {
    /// Open the import panel on what reading Options+ returned. Every
    /// Smart Action that can be imported starts ticked.
    pub(super) fn begin_import(
        &mut self,
        found: Result<Vec<SmartAction>, ReadError>,
        cx: &mut Context<Self>,
    ) {
        self.import = Some(match found {
            Ok(actions) => ImportPanel::Found(
                actions
                    .into_iter()
                    .map(|action| Row {
                        chosen: action.outcome.is_ok(),
                        action,
                    })
                    .collect(),
            ),
            Err(ReadError::NotFound) => ImportPanel::Failed(tr!("macros.import_not_found")),
            Err(error) => ImportPanel::Failed(tr!(
                "macros.import_failed",
                reason => error.to_string()
            )),
        });
        self.confirming_delete = false;
        cx.notify();
    }

    fn toggle_import_row(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(ImportPanel::Found(rows)) = &mut self.import
            && let Some(row) = rows.get_mut(index)
            && row.action.outcome.is_ok()
        {
            row.chosen = !row.chosen;
            cx.notify();
        }
    }

    /// Add the ticked Smart Actions to the library and show the first one.
    fn import_chosen(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        let Some(ImportPanel::Found(rows)) = self.import.take() else {
            return;
        };
        let macros: Vec<_> = rows
            .into_iter()
            .filter(|row| row.chosen)
            .filter_map(|row| {
                let name = match row.action.name.as_str() {
                    "" => tr!("macros.import_unnamed").to_string(),
                    name => name.to_string(),
                };
                row.action.outcome.ok().map(|key_macro| (name, key_macro))
            })
            .collect();
        let added = AppState::update(cx, |state, cx| {
            let (events, added) = state.commit_macros_import(macros);
            events.emit(cx);
            added
        });
        match added.into_iter().next() {
            Some(first) => self.select(Selection::Saved(first), window, cx),
            None => cx.notify(),
        }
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
fn outcome_text(action: &SmartAction) -> SharedString {
    match &action.outcome {
        Ok(key_macro) => tr!(
            "macros.import_summary",
            steps => key_macro.step_count().to_string(),
            duration => key_macro.timeline().duration().as_millis().to_string()
        ),
        Err(reason) => unusable_text(reason),
    }
}

/// The import panel, in place of the macro detail pane.
pub(super) fn panel(
    panel: &ImportPanel,
    pal: Palette,
    cx: &Context<MacrosView>,
) -> impl IntoElement {
    let view = cx.entity();
    let chosen = panel.chosen();
    v_flex()
        .id("macros-import-panel")
        .debug_selector(|| "macros-import-panel".into())
        .flex_1()
        .min_w_0()
        .p_4()
        .gap_3()
        .overflow_y_scroll()
        .child(div().text_body().child(tr!("macros.import_heading")))
        .map(|pane| match panel {
            ImportPanel::Failed(message) => pane.child(
                div()
                    .debug_selector(|| "macros-import-failed".into())
                    .text_body()
                    .text_color(pal.text_muted)
                    .child(message.clone()),
            ),
            ImportPanel::Found(rows) if rows.is_empty() => pane.child(
                div()
                    .text_body()
                    .text_color(pal.text_muted)
                    .child(tr!("macros.import_none")),
            ),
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
        })
        .child(
            h_flex()
                .gap_2()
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
                        .on_click(move |_, _, cx| {
                            view.update(cx, |this, cx| {
                                this.import = None;
                                cx.notify();
                            });
                        }),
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
    let usable = row.action.outcome.is_ok();
    let name: SharedString = match row.action.name.as_str() {
        "" => tr!("macros.import_unnamed"),
        name => name.to_string().into(),
    };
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
                        .child(name),
                )
                .child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(outcome_text(&row.action)),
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
