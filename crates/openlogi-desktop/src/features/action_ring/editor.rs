//! The editor card for one ring item: what it runs (its action) and how the
//! ring draws it (name, icon, picture).

use std::rc::Rc;

use gpui::{
    App, Entity, FocusHandle, InteractiveElement, IntoElement, ParentElement, SharedString, Styled,
    div, prelude::FluentBuilder as _, px,
};
use gpui_kit::component::{
    Icon, IconName, Selectable as _,
    button::{Button, ButtonGroup, ButtonVariants as _},
    h_flex,
    input::InputState,
    v_flex,
};
use openlogi_core::binding::{
    Action, ActionRingIcon, ActionRingItem, ApplicationTarget, Category, RingAction,
};

use super::action_icons::action_icon_path;
use super::{ActionRingPanel, SlotTarget, entry_caption};
use crate::features::binding_editor::{
    ActionOffer, Folding, PickFn, ShortcutError, ToggleFn, action_rows_with, fold_header,
    grouped_catalog,
};
use crate::features::keyboard::editors::PowerUserKind;
use crate::ui::action::localized_action_label;
use crate::ui::components::control_input;
use crate::ui::section::section_label;
use crate::ui::theme::{self, Palette, SelectableStyle as _, Typography as _};

/// Columns of the icon grid: as many 32 px icons as the card's narrowest
/// width holds, so the grid spans the same width as the fields above it.
const ICON_COLUMNS: usize = 8;
/// One icon button's side; the grid's spacer cells match it.
const ICON_CELL: f32 = 32.0;

/// Which half of an action item's editor shows: what it runs, or how the
/// ring draws it. A folder runs nothing and a new item has no look yet, so
/// each shows one half only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum EditorTab {
    #[default]
    Action,
    Look,
}

/// The three single-field Power User inputs the ring's slot editor exposes.
/// [`PowerUserKind::Workflow`] needs a multi-step list editor this panel
/// doesn't have yet, so it stays keyboard-only for now.
pub(super) struct PowerUserInputs {
    pub(super) type_text: Entity<InputState>,
    pub(super) applescript: Entity<InputState>,
    pub(super) shell_command: Entity<InputState>,
}

/// The slot's custom shortcut and name drafts, and the panel that commits
/// them.
pub(super) struct SlotDrafts<'a> {
    pub(super) view: &'a Entity<ActionRingPanel>,
    pub(super) shortcut: &'a Entity<InputState>,
    pub(super) label: &'a Entity<InputState>,
    pub(super) image: &'a Entity<InputState>,
    /// The Record button's area; a recording lasts while focus stays in it.
    pub(super) shortcut_record_focus: &'a FocusHandle,
    pub(super) recording: bool,
    pub(super) shortcut_error: Option<ShortcutError>,
    pub(super) label_error: Option<ShortcutError>,
}

/// The item the card edits and the fields only the action half uses.
pub(super) struct EditorParts<'a> {
    pub(super) target: SlotTarget,
    pub(super) current: Option<&'a ActionRingItem>,
    pub(super) tab: EditorTab,
    pub(super) application_input: &'a Entity<InputState>,
    /// The catalog's search field and what it holds.
    pub(super) search: &'a Entity<InputState>,
    pub(super) query: &'a str,
    /// Whether Delete waits for a second press to remove a folder.
    pub(super) confirming_delete: bool,
    /// Catalog sections opened or closed by hand.
    pub(super) chosen_sections: &'a [(Category, bool)],
    /// The more actions opened or closed by hand, if they were.
    pub(super) more_actions_open: Option<bool>,
}

pub(super) fn action_library(
    parts: &EditorParts<'_>,
    drafts: &SlotDrafts<'_>,
    power_user: &PowerUserInputs,
    pal: Palette,
    cx: &App,
) -> impl IntoElement {
    let view = drafts.view;
    let current = parts.current;
    let is_folder = current.is_some_and(ActionRingItem::is_folder);
    let tab = match current {
        None => EditorTab::Action,
        Some(_) if is_folder => EditorTab::Look,
        Some(_) => parts.tab,
    };

    v_flex()
        .debug_selector(|| "ring-slot-editor".into())
        .flex_1()
        .min_w(px(300.0))
        .max_w(px(380.0))
        .rounded(pal.card_radius)
        .border_1()
        .border_color(pal.border)
        .bg(pal.panel)
        .child(editor_header(
            parts.target,
            current,
            parts.confirming_delete,
            view,
            pal,
        ))
        .when(current.is_some() && !is_folder, |card| {
            card.child(
                div()
                    .px(theme::CARD_PAD.rems())
                    .pt(theme::CARD_PAD.rems())
                    .child(tab_switch(tab, view, cx)),
            )
        })
        .map(|card| match (tab, current) {
            (EditorTab::Look, Some(item)) => card.child(look_tab(item, drafts, pal, cx)),
            _ => card.child(action_tab(parts, drafts, power_user, pal, cx)),
        })
}

/// The item's name, where it sits, and its tools.
fn editor_header(
    target: SlotTarget,
    current: Option<&ActionRingItem>,
    confirming_delete: bool,
    view: &Entity<ActionRingPanel>,
    pal: Palette,
) -> impl IntoElement {
    let is_folder = current.is_some_and(ActionRingItem::is_folder);
    let (title, subtitle) = match (current, target.index) {
        (Some(item), Some(index)) => {
            let position = rust_i18n::t!(
                "action_ring.item_of",
                number = (index + 1).to_string(),
                count = target.count.to_string()
            );
            // Where the item sits and what it runs, so the card says what
            // the item does before the user scrolls to the catalog.
            let runs = match item.action() {
                Some(action) => localized_action_label(action),
                None => tr!("action_ring.folder"),
            };
            (
                entry_caption(item),
                SharedString::from(
                    rust_i18n::t!("action_ring.item_runs", position = position, action = runs)
                        .into_owned(),
                ),
            )
        }
        _ => (
            tr!("action_ring.new_item"),
            tr!("action_ring.pick_an_action"),
        ),
    };
    h_flex()
        .items_center()
        .justify_between()
        .gap_2()
        .p(theme::CARD_PAD.rems())
        .border_b_1()
        .border_color(pal.border)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .debug_selector(|| "ring-editor-title".into())
                        .text_subheading()
                        .truncate()
                        .child(title),
                )
                .child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .truncate()
                        .child(subtitle),
                ),
        )
        .when(target.index.is_some(), |header| {
            header.child(item_tools(is_folder, confirming_delete, view, pal))
        })
}

/// Open the item when it is a folder, or remove it. Moving lives on the
/// list rows and the preview, beside the order it changes. A folder takes
/// everything inside it along, so its Delete asks for a second press.
fn item_tools(
    is_folder: bool,
    confirming_delete: bool,
    view: &Entity<ActionRingPanel>,
    pal: Palette,
) -> impl IntoElement {
    let (open, remove) = (view.clone(), view.clone());
    h_flex()
        .flex_none()
        .gap_1()
        .when(is_folder, |tools| {
            tools.child(
                Button::new("ring-open-folder")
                    .debug_selector(|| "ring-open-folder".into())
                    .compact()
                    .icon(Icon::new(IconName::FolderOpen))
                    .label(tr!("action_ring.open_folder"))
                    .on_click(move |_, _, cx| {
                        open.update(cx, |panel, cx| {
                            if let Some(path) = panel.selected_path() {
                                panel.open_folder(path, cx);
                            }
                        });
                    }),
            )
        })
        .child(
            Button::new("ring-clear-slot")
                .debug_selector(|| "ring-clear-slot".into())
                .compact()
                .ghost()
                // Pulled out by its padding: the label ends on the card's
                // content edge, over the tab switch.
                .mr(px(-8.0))
                .text_color(pal.text_danger)
                .icon(Icon::new(IconName::Delete).text_color(pal.text_danger))
                .label(if confirming_delete {
                    tr!("action_ring.confirm_delete")
                } else {
                    tr!("action_ring.remove_item")
                })
                .on_click(move |_, _, cx| remove.update(cx, ActionRingPanel::request_remove)),
        )
}

/// Action / Appearance.
fn tab_switch(tab: EditorTab, view: &Entity<ActionRingPanel>, cx: &App) -> ButtonGroup {
    ButtonGroup::new("ring-editor-tabs")
        .outline()
        .w_full()
        .children(
            [
                (
                    EditorTab::Action,
                    "ring-tab-action",
                    tr!("action_ring.tab_action"),
                ),
                (
                    EditorTab::Look,
                    "ring-tab-look",
                    tr!("action_ring.tab_look"),
                ),
            ]
            .map(|(candidate, id, label)| {
                let view = view.clone();
                Button::new(id)
                    .debug_selector(move || id.into())
                    .flex_1()
                    .label(label)
                    .selected(tab == candidate)
                    .selected_segment(tab == candidate, cx)
                    .on_click(move |_, _, cx| {
                        view.update(cx, |panel, cx| panel.show_tab(candidate, cx));
                    })
            }),
        )
}

/// A field's caption, above the control it names, with a check when the
/// item's action is the kind this field sets.
fn field(label: SharedString, active: bool, pal: Palette) -> gpui::Div {
    v_flex().gap_1p5().child(
        h_flex()
            .items_center()
            .gap_1()
            .child(section_label(label, pal))
            .when(active, |caption| {
                caption.child(
                    Icon::new(IconName::Check)
                        .size_3()
                        .text_color(theme::accent()),
                )
            }),
    )
}

/// A group of fields, set off from the one above it by a hairline.
fn group(pal: Palette) -> gpui::Div {
    v_flex()
        .gap_4()
        .pt_4()
        .border_t_1()
        .border_color(pal.border)
}

/// What the item runs: the actions that need a value of the user's own (a
/// shortcut, a path, text, a command) folded under one header, then the
/// catalog, which ends the card so the page, not a box inside it, scrolls.
fn action_tab(
    parts: &EditorParts<'_>,
    drafts: &SlotDrafts<'_>,
    power_user: &PowerUserInputs,
    pal: Palette,
    cx: &App,
) -> impl IntoElement {
    let current_action = parts.current.and_then(ActionRingItem::action).cloned();
    v_flex()
        .p(theme::CARD_PAD.rems())
        .gap_4()
        .child(more_actions(
            parts,
            drafts,
            power_user,
            current_action.as_ref(),
            pal,
            cx,
        ))
        .child(catalog(drafts.view, current_action.as_ref(), parts, pal))
}

/// Whether an action takes a value typed into one of the more actions.
fn is_more_action(action: &Action) -> bool {
    matches!(
        action,
        Action::CustomShortcut(_)
            | Action::OpenApplication(_)
            | Action::TypeText(_)
            | Action::RunAppleScript(_)
            | Action::RunShellCommand(_)
    )
}

/// The actions that take the user's own value, behind one header: open when
/// the item runs one of them, unless the header was pressed.
fn more_actions(
    parts: &EditorParts<'_>,
    drafts: &SlotDrafts<'_>,
    power_user: &PowerUserInputs,
    current_action: Option<&Action>,
    pal: Palette,
    cx: &App,
) -> impl IntoElement {
    let view = drafts.view;
    let runs = |kind: fn(&Action) -> bool| current_action.is_some_and(kind);
    // What a field's commit does, said on its button: a new item is added,
    // the kind the item runs is saved, and any other kind replaces it, since
    // an item runs exactly one.
    let commit = |kind: fn(&Action) -> bool| {
        if parts.current.is_none() {
            tr!("common.add")
        } else if runs(kind) {
            tr!("common.save")
        } else {
            tr!("action_ring.replace")
        }
    };
    let open = parts
        .more_actions_open
        .unwrap_or_else(|| runs(is_more_action));
    // RunAppleScript has no execution path outside macOS (`openlogi-inject`'s
    // Linux/Windows backends only log a warning and do nothing) — its editor
    // is hidden there instead of letting a binding be saved that silently
    // never fires.
    let applescript = cfg!(target_os = "macos");
    let toggle_view = view.clone();
    v_flex()
        .debug_selector(|| "ring-more-actions".into())
        .gap_4()
        .child(
            // Pulled out by the header's own inset, like the catalog rows.
            div().ml(px(-8.0)).mr(px(-8.0)).child(fold_header(
                "ring-more-actions-header",
                tr!("action_ring.more_actions"),
                if applescript { 5 } else { 4 },
                open,
                move |_, cx| {
                    toggle_view.update(cx, |panel, cx| panel.show_more_actions(!open, cx));
                },
                pal,
            )),
        )
        .when(open, |more| {
            more.child(shortcut_editor(
                drafts,
                current_action,
                commit(|a| matches!(a, Action::CustomShortcut(_))),
                pal,
                cx,
            ))
            .child(path_editor(
                view,
                parts.application_input,
                runs(|a| matches!(a, Action::OpenApplication(_))),
                commit(|a| matches!(a, Action::OpenApplication(_))),
                pal,
                cx,
            ))
            .child(text_action_editor(
                view,
                PowerUserKind::TypeText,
                &power_user.type_text,
                runs(|a| matches!(a, Action::TypeText(_))),
                commit(|a| matches!(a, Action::TypeText(_))),
                pal,
                cx,
            ))
            .when(applescript, |more| {
                more.child(text_action_editor(
                    view,
                    PowerUserKind::RunAppleScript,
                    &power_user.applescript,
                    runs(|a| matches!(a, Action::RunAppleScript(_))),
                    commit(|a| matches!(a, Action::RunAppleScript(_))),
                    pal,
                    cx,
                ))
            })
            .child(text_action_editor(
                view,
                PowerUserKind::RunShellCommand,
                &power_user.shell_command,
                runs(|a| matches!(a, Action::RunShellCommand(_))),
                commit(|a| matches!(a, Action::RunShellCommand(_))),
                pal,
                cx,
            ))
        })
}

/// How the ring draws the item: its name, icon and picture.
fn look_tab(
    item: &ActionRingItem,
    drafts: &SlotDrafts<'_>,
    pal: Palette,
    cx: &App,
) -> impl IntoElement {
    v_flex()
        .p(theme::CARD_PAD.rems())
        .gap_4()
        .child(name_editor(drafts, item, pal, cx))
        .child(icon_editor(drafts.view, item, pal))
        // Another way to set the look: its own group, as on the Action tab.
        .child(group(pal).child(image_editor(drafts.view, drafts.image, item, pal)))
}

/// The catalog under its search field, at full length.
fn catalog(
    view: &Entity<ActionRingPanel>,
    current: Option<&Action>,
    parts: &EditorParts<'_>,
    pal: Palette,
) -> impl IntoElement {
    let pick_view = view.clone();
    let on_pick: PickFn = Rc::new(move |action, _, cx| commit_action(&pick_view, action, cx));
    let hidden = ring_hidden_actions();
    let toggle_view = view.clone();
    let on_toggle: ToggleFn = Rc::new(move |category, open, _, cx| {
        toggle_view.update(cx, |panel, cx| panel.show_section(category, open, cx));
    });
    let rows = action_rows_with(
        "ring-action",
        current,
        parts.query,
        ActionOffer {
            extra: &[],
            hidden: &hidden,
            // Folded to its headers, the catalog is a short list to scan;
            // the item's own section opens, and a search opens every match.
            folding: Some(Folding {
                chosen: parts.chosen_sections,
                on_toggle: &on_toggle,
            }),
        },
        &on_pick,
        pal,
    );
    let empty = rows.is_empty();
    group(pal)
        .debug_selector(|| "ring-action-catalog".into())
        .gap_1p5()
        .child(
            div().debug_selector(|| "ring-action-search".into()).child(
                control_input(parts.search)
                    .prefix(Icon::new(IconName::Search).text_color(pal.text_muted))
                    .cleanable(true),
            ),
        )
        .map(|list| {
            if empty {
                list.child(
                    div()
                        .p_3()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(tr!("action_ring.no_matching_actions")),
                )
            } else {
                // The rows inset their own content; pull them out by that
                // inset so icons and labels share the fields' left edge.
                list.child(v_flex().ml(px(-8.0)).mr(px(-8.0)).children(rows))
            }
        })
}

/// Catalog actions a ring item cannot run, such as opening a ring.
fn ring_hidden_actions() -> Vec<Action> {
    grouped_catalog()
        .into_iter()
        .flat_map(|(_, actions)| actions)
        .filter(|action| RingAction::new(action.clone()).is_err())
        .collect()
}

fn icon_editor(
    view: &Entity<ActionRingPanel>,
    item: &ActionRingItem,
    pal: Palette,
) -> impl IntoElement {
    let current = item.custom_icon();
    let default_path = match item.action() {
        Some(action) => action_icon_path(action),
        None => ActionRingIcon::Folder.asset_path(),
    };
    let default_view = view.clone();
    let default = icon_button(
        "ring-default-icon",
        default_path,
        tr!("action_ring.use_action_icon"),
        current.is_none(),
        pal,
    )
    .debug_selector(|| "ring-default-icon".into())
    .on_click(move |_, _, cx| commit_icon(&default_view, None, cx));
    let view = view.clone();
    let cells: Vec<gpui::AnyElement> = std::iter::once(default.into_any_element())
        .chain(
            ActionRingIcon::ALL
                .into_iter()
                .enumerate()
                .map(move |(index, icon)| {
                    let view = view.clone();
                    icon_button(
                        ("ring-custom-icon", index),
                        icon.asset_path(),
                        rust_i18n::t!(icon.translation_key()),
                        current == Some(icon),
                        pal,
                    )
                    .debug_selector(move || format!("ring-custom-icon-{index}"))
                    .on_click(move |_, _, cx| commit_icon(&view, Some(icon), cx))
                    .into_any_element()
                }),
        )
        .collect();

    // Rows spread edge to edge, so the first and last columns sit on the
    // fields' edges; a short last row is filled out with empty cells to
    // keep its icons in their columns.
    let mut cells = cells.into_iter().peekable();
    let mut rows = Vec::new();
    while cells.peek().is_some() {
        let mut row: Vec<gpui::AnyElement> = cells.by_ref().take(ICON_COLUMNS).collect();
        while row.len() < ICON_COLUMNS {
            row.push(div().size(px(ICON_CELL)).flex_none().into_any_element());
        }
        rows.push(h_flex().justify_between().children(row));
    }

    field(tr!("action_ring.icon"), false, pal).child(
        v_flex()
            .debug_selector(|| "ring-icon-grid".into())
            .gap_1()
            .children(rows),
    )
}

/// A picture of the user's own (SVG, PNG or JPEG) drawn in place of the
/// icon: chosen from the system file dialog, or a path typed and committed
/// with Enter.
fn image_editor(
    view: &Entity<ActionRingPanel>,
    input: &Entity<InputState>,
    item: &ActionRingItem,
    pal: Palette,
) -> impl IntoElement {
    let (browse, clear) = (view.clone(), view.clone());
    field(
        tr!("action_ring.own_picture"),
        item.custom_image().is_some(),
        pal,
    )
    .debug_selector(|| "ring-slot-picture".into())
    .child(
        div()
            .text_caption()
            .text_color(pal.text_muted)
            .child(tr!("action_ring.own_picture_description")),
    )
    .child(
        h_flex()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| "ring-slot-picture-input".into())
                    .child(control_input(input).cleanable(true)),
            )
            .child(
                Button::new("ring-browse-picture")
                    .debug_selector(|| "ring-browse-picture".into())
                    .compact()
                    .icon(Icon::new(IconName::FolderOpen))
                    .label(tr!("action_ring.browse"))
                    .on_click(move |_, window, cx| {
                        browse.update(cx, |_, cx| ActionRingPanel::browse_image(window, cx));
                    }),
            )
            .when(item.custom_image().is_some(), |row| {
                row.child(
                    Button::new("ring-clear-picture")
                        .debug_selector(|| "ring-clear-picture".into())
                        .compact()
                        .ghost()
                        .icon(Icon::new(IconName::Close))
                        .tooltip(tr!("action_ring.remove_picture"))
                        .on_click(move |_, _, cx| {
                            clear.update(cx, |panel, cx| panel.commit_image(None, cx));
                        }),
                )
            }),
    )
}

fn icon_button(
    id: impl Into<gpui::ElementId>,
    path: &'static str,
    label: impl Into<SharedString>,
    selected: bool,
    pal: Palette,
) -> Button {
    Button::new(id)
        .size(px(ICON_CELL))
        .rounded(px(ICON_CELL / 2.0))
        .selected(selected)
        // Only the chosen icon is outlined, so the grid reads as a palette
        // with one pick rather than a wall of buttons.
        .map(|button| {
            if selected {
                button
                    .border_1()
                    .border_color(theme::accent())
                    .bg(theme::accent_tint())
            } else {
                button.ghost()
            }
        })
        .icon(Icon::empty().path(path).text_color(if selected {
            pal.text_primary
        } else {
            pal.text_muted
        }))
        .tooltip(label)
}

/// A field's commit button, present only while the field holds something to
/// commit: an idle card shows fields alone, and a button means "unsaved".
/// Enter in the field commits too.
fn commit_button(id: impl Into<gpui::ElementId>, label: SharedString) -> Button {
    Button::new(id).compact().label(label)
}

/// The slot's name: what the ring and its preview show in place of the
/// action's own name. A blank field restores the action's name.
/// Its placeholder is the action's own name, which a blank field falls back
/// to.
fn name_editor(
    drafts: &SlotDrafts<'_>,
    item: &ActionRingItem,
    pal: Palette,
    cx: &App,
) -> impl IntoElement {
    let view = drafts.view.clone();
    let typed = drafts.label.read(cx).value();
    let ready = typed.trim() != item.custom_label().unwrap_or_default();
    field(tr!("action_ring.slot_name"), false, pal)
        .debug_selector(|| "ring-slot-name".into())
        .child(
            h_flex()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .debug_selector(|| "ring-slot-name-input".into())
                        .child(control_input(drafts.label).cleanable(true)),
                )
                .when(ready, |row| {
                    row.child(
                        commit_button("ring-save-name", tr!("common.save"))
                            .debug_selector(|| "ring-save-name".into())
                            .on_click(move |_, _, cx| {
                                view.update(cx, ActionRingPanel::submit_label);
                            }),
                    )
                }),
        )
        .when_some(drafts.label_error, |editor, error| {
            editor.child(error_caption("ring-slot-name-error", error, pal))
        })
}

/// A custom shortcut, typed or recorded from the next key press. The commit
/// button (or Enter in the field) makes it the slot's action.
fn shortcut_editor(
    drafts: &SlotDrafts<'_>,
    current: Option<&Action>,
    commit: SharedString,
    pal: Palette,
    cx: &App,
) -> impl IntoElement {
    let add_view = drafts.view.clone();
    let record_view = drafts.view.clone();
    let recording = drafts.recording;
    let saved = match current {
        Some(Action::CustomShortcut(shortcut)) => Some(shortcut.combo().rendered_label()),
        _ => None,
    };
    let typed = drafts.shortcut.read(cx).value();
    let ready = !typed.trim().is_empty() && saved.as_deref() != Some(typed.trim());
    field(tr!("action_ring.custom_shortcut"), saved.is_some(), pal)
        .debug_selector(|| "ring-custom-shortcut".into())
        .child(
            h_flex()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .debug_selector(|| "ring-custom-shortcut-input".into())
                        .child(control_input(drafts.shortcut).cleanable(true)),
                )
                .child(
                    div().track_focus(drafts.shortcut_record_focus).child(
                        Button::new("ring-record-shortcut")
                            .debug_selector(|| "ring-record-shortcut".into())
                            .compact()
                            .selected(recording)
                            .label(if recording {
                                tr!("common.cancel")
                            } else {
                                tr!("actions.record_shortcut")
                            })
                            .on_click(move |_, window, cx| {
                                record_view.update(cx, |panel, cx| {
                                    panel.toggle_shortcut_recording(window, cx);
                                });
                            }),
                    ),
                )
                .when(ready, |row| {
                    row.child(
                        commit_button("ring-add-shortcut", commit)
                            .debug_selector(|| "ring-add-shortcut".into())
                            .on_click(move |_, _, cx| {
                                add_view.update(cx, ActionRingPanel::submit_shortcut);
                            }),
                    )
                }),
        )
        .when(recording, |editor| {
            editor.child(
                div()
                    .debug_selector(|| "ring-custom-shortcut-recording".into())
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(tr!("actions.press_the_shortcut_to_record")),
            )
        })
        .when_some(drafts.shortcut_error, |editor, error| {
            editor.child(error_caption("ring-custom-shortcut-error", error, pal))
        })
}

fn error_caption(selector: &'static str, error: ShortcutError, pal: Palette) -> impl IntoElement {
    div()
        .debug_selector(move || selector.into())
        .text_caption()
        .text_color(pal.text_danger)
        .child(error.message())
}

fn path_editor(
    view: &Entity<ActionRingPanel>,
    input: &Entity<InputState>,
    active: bool,
    commit: SharedString,
    pal: Palette,
    cx: &App,
) -> impl IntoElement {
    let submit_input = input.clone();
    let view = view.clone();
    let ready = !input.read(cx).value().trim().is_empty();
    field(tr!("action_ring.open_application_or_folder"), active, pal).child(
        h_flex()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(control_input(input).cleanable(true)),
            )
            .when(ready, |row| {
                row.child(
                    commit_button("ring-add-path", commit).on_click(move |_, _, cx| {
                        let path = submit_input.read(cx).value().to_string();
                        if let Ok(target) = ApplicationTarget::new(path, "") {
                            commit_action(&view, Action::OpenApplication(target), cx);
                        }
                    }),
                )
            }),
    )
}

/// Single-field Power User editor shared by TypeText, RunAppleScript and
/// RunShellCommand — each is one text field committed as its own [`Action`]
/// variant, the same shape as [`shortcut_editor`]/[`path_editor`].
fn text_action_editor(
    view: &Entity<ActionRingPanel>,
    kind: PowerUserKind,
    input: &Entity<InputState>,
    active: bool,
    commit: SharedString,
    pal: Palette,
    cx: &App,
) -> impl IntoElement {
    let submit_input = input.clone();
    let view = view.clone();
    let ready = !input.read(cx).value().is_empty();
    field(tr!(kind.heading_key()), active, pal).child(
        h_flex()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(control_input(input).cleanable(true)),
            )
            .when(ready, |row| {
                row.child(
                    commit_button(("ring-add-power-user", kind as usize), commit).on_click(
                        move |_, _, cx| {
                            let text = submit_input.read(cx).value().to_string();
                            if let Some(action) = power_user_action(kind, text) {
                                commit_action(&view, action, cx);
                            }
                        },
                    ),
                )
            }),
    )
}

/// Build the [`Action`] a Power User editor's text commits as, or `None` for
/// empty input, [`PowerUserKind::Workflow`] (no single-field editor here), or
/// [`PowerUserKind::OpenApplication`] and [`PowerUserKind::CustomShortcut`]
/// (the ring has its own path and shortcut editors).
fn power_user_action(kind: PowerUserKind, text: String) -> Option<Action> {
    if text.is_empty() {
        return None;
    }
    match kind {
        PowerUserKind::TypeText => Some(Action::TypeText(text)),
        PowerUserKind::RunAppleScript => Some(Action::RunAppleScript(text)),
        PowerUserKind::RunShellCommand => Some(Action::RunShellCommand(text)),
        PowerUserKind::CustomShortcut
        | PowerUserKind::OpenApplication
        | PowerUserKind::Workflow => None,
    }
}

fn commit_action(view: &Entity<ActionRingPanel>, action: Action, cx: &mut App) {
    view.update(cx, |panel, cx| panel.commit_action(action, cx));
}

fn commit_icon(view: &Entity<ActionRingPanel>, icon: Option<ActionRingIcon>, cx: &mut App) {
    view.update(cx, |panel, cx| panel.commit_icon(icon, cx));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_hides_only_what_a_ring_cannot_run() {
        let hidden = ring_hidden_actions();
        assert!(hidden.contains(&Action::ShowActionsRing));
        assert!(!hidden.contains(&Action::MissionControl));
        assert!(!hidden.contains(&Action::Cut));
    }

    #[test]
    fn power_user_action_builds_the_matching_variant() {
        assert_eq!(
            power_user_action(PowerUserKind::TypeText, "hello".to_string()),
            Some(Action::TypeText("hello".to_string()))
        );
        assert_eq!(
            power_user_action(PowerUserKind::RunAppleScript, "beep".to_string()),
            Some(Action::RunAppleScript("beep".to_string()))
        );
        assert_eq!(
            power_user_action(PowerUserKind::RunShellCommand, "echo hi".to_string()),
            Some(Action::RunShellCommand("echo hi".to_string()))
        );
    }

    #[test]
    fn power_user_action_rejects_empty_text_and_workflow() {
        assert_eq!(
            power_user_action(PowerUserKind::TypeText, String::new()),
            None
        );
        assert_eq!(
            power_user_action(PowerUserKind::Workflow, "irrelevant".to_string()),
            None
        );
    }

    /// The ring commits custom shortcuts from its own shortcut editor, so
    /// the Power User text fields never build one.
    #[test]
    fn power_user_action_leaves_custom_shortcuts_to_the_shortcut_editor() {
        assert_eq!(
            power_user_action(PowerUserKind::CustomShortcut, "Ctrl+Alt+T".to_string()),
            None
        );
    }
}
