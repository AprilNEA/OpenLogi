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
    Action, ActionRingIcon, ActionRingItem, ApplicationTarget, RingAction,
};

use super::action_icons::action_icon_path;
use super::{ActionRingPanel, SlotTarget, entry_caption};
use crate::features::binding_editor::{
    ActionOffer, PickFn, ShortcutError, action_rows_with, editor_scroll_list, grouped_catalog,
};
use crate::features::keyboard::editors::PowerUserKind;
use crate::ui::components::control_input;
use crate::ui::section::section_label;
use crate::ui::theme::{Palette, SelectableStyle as _, Typography as _};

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
    let subtitle = current.map_or_else(|| tr!("action_ring.pick_an_action"), entry_caption);

    v_flex()
        .debug_selector(|| "ring-slot-editor".into())
        .flex_1()
        .min_w(px(300.0))
        .max_w(px(380.0))
        .rounded(pal.card_radius)
        .border_1()
        .border_color(pal.border)
        .bg(pal.panel)
        .child(editor_header(parts.target, is_folder, subtitle, view, pal))
        .when(current.is_some() && !is_folder, |card| {
            card.child(div().px_3().pt_3().child(tab_switch(tab, view, cx)))
        })
        .map(|card| match (tab, current) {
            (EditorTab::Look, Some(item)) => card.child(look_tab(item, drafts, pal)),
            _ => card.child(action_tab(parts, drafts, power_user, pal)),
        })
}

/// What the card edits, the item's current name, and its tools.
fn editor_header(
    target: SlotTarget,
    is_folder: bool,
    subtitle: SharedString,
    view: &Entity<ActionRingPanel>,
    pal: Palette,
) -> impl IntoElement {
    h_flex()
        .items_center()
        .justify_between()
        .gap_2()
        .p_3()
        .border_b_1()
        .border_color(pal.border)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().text_subheading().child(slot_title(target, is_folder)))
                .child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .truncate()
                        .child(subtitle),
                ),
        )
        .when(target.index.is_some(), |header| {
            header.child(item_tools(is_folder, view))
        })
}

/// The card title: which item is being edited.
fn slot_title(target: SlotTarget, is_folder: bool) -> SharedString {
    match target.index {
        None => tr!("action_ring.new_item"),
        Some(_) if is_folder => tr!("action_ring.folder"),
        Some(index) => rust_i18n::t!("action_ring.item_number", number = (index + 1).to_string())
            .into_owned()
            .into(),
    }
}

/// Open the item when it is a folder, or remove it. Moving lives on the
/// list rows and the preview, beside the order it changes.
fn item_tools(is_folder: bool, view: &Entity<ActionRingPanel>) -> impl IntoElement {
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
                .icon(Icon::new(IconName::Delete))
                .label(tr!("action_ring.remove_item"))
                .on_click(move |_, _, cx| remove.update(cx, ActionRingPanel::remove_selected)),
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

/// A field's caption, above the control it names.
fn field(label: SharedString, pal: Palette) -> gpui::Div {
    v_flex().gap_1p5().child(section_label(label, pal))
}

/// What the item runs: a shortcut first, as the most personal choice, then
/// the catalog, then the actions that take a typed value.
fn action_tab(
    parts: &EditorParts<'_>,
    drafts: &SlotDrafts<'_>,
    power_user: &PowerUserInputs,
    pal: Palette,
) -> impl IntoElement {
    let view = drafts.view;
    let current_action = parts.current.and_then(ActionRingItem::action).cloned();
    // A new item is added by the commit; an existing one is changed by it.
    let commit = if parts.current.is_some() {
        tr!("common.save")
    } else {
        tr!("common.add")
    };
    v_flex()
        .p_3()
        .gap_4()
        .child(shortcut_editor(drafts, commit.clone(), pal))
        .child(catalog(view, current_action.as_ref(), parts, pal))
        .child(
            v_flex()
                .gap_3()
                .child(div().text_body().child(tr!("action_ring.more_actions")))
                .child(path_editor(view, parts.application_input, commit.clone(), pal))
                .child(text_action_editor(
                    view,
                    PowerUserKind::TypeText,
                    &power_user.type_text,
                    commit.clone(),
                    pal,
                ))
                // RunAppleScript has no execution path outside macOS
                // (`openlogi-inject`'s Linux/Windows backends only log a
                // warning and do nothing) — hide the editor there instead of
                // letting a binding be saved that silently never fires.
                .when(cfg!(target_os = "macos"), |more| {
                    more.child(text_action_editor(
                        view,
                        PowerUserKind::RunAppleScript,
                        &power_user.applescript,
                        commit.clone(),
                        pal,
                    ))
                })
                .child(text_action_editor(
                    view,
                    PowerUserKind::RunShellCommand,
                    &power_user.shell_command,
                    commit,
                    pal,
                )),
        )
}

/// How the ring draws the item: its name, icon and picture.
fn look_tab(item: &ActionRingItem, drafts: &SlotDrafts<'_>, pal: Palette) -> impl IntoElement {
    v_flex()
        .p_3()
        .gap_4()
        .child(name_editor(drafts, pal))
        .child(icon_editor(drafts.view, item, pal))
        .child(image_editor(drafts.view, drafts.image, item, pal))
}

/// The catalog under a search field, in a capped list of its own.
fn catalog(
    view: &Entity<ActionRingPanel>,
    current: Option<&Action>,
    parts: &EditorParts<'_>,
    pal: Palette,
) -> impl IntoElement {
    let pick_view = view.clone();
    let on_pick: PickFn = Rc::new(move |action, _, cx| commit_action(&pick_view, action, cx));
    let hidden = ring_hidden_actions();
    let rows = action_rows_with(
        "ring-action",
        current,
        parts.query,
        ActionOffer {
            extra: &[],
            hidden: &hidden,
        },
        &on_pick,
        pal,
    );
    let empty = rows.is_empty();
    v_flex()
        .debug_selector(|| "ring-action-catalog".into())
        .gap_1p5()
        .child(
            div().debug_selector(|| "ring-action-search".into()).child(
                control_input(parts.search)
                    .prefix(Icon::new(IconName::Search).text_color(pal.text_muted))
                    .cleanable(true),
            ),
        )
        .child(
            div()
                .rounded(pal.control_radius)
                .border_1()
                .border_color(pal.border)
                .p_1()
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
                        list.child(editor_scroll_list("ring-action-list", rows))
                    }
                }),
        )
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
    .on_click(move |_, _, cx| commit_icon(&default_view, None, cx));
    let view = view.clone();

    field(tr!("action_ring.icon"), pal).child(
        h_flex().flex_wrap().gap_1().child(default).children(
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
                    .on_click(move |_, _, cx| commit_icon(&view, Some(icon), cx))
                }),
        ),
    )
}

/// A picture of the user's own (SVG, PNG or JPEG) drawn in place of the
/// icon: chosen from the system file dialog or typed as a path.
fn image_editor(
    view: &Entity<ActionRingPanel>,
    input: &Entity<InputState>,
    item: &ActionRingItem,
    pal: Palette,
) -> impl IntoElement {
    let (browse, use_path, clear) = (view.clone(), view.clone(), view.clone());
    field(tr!("action_ring.own_picture"), pal)
        .debug_selector(|| "ring-slot-picture".into())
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
                    Button::new("ring-use-picture")
                        .debug_selector(|| "ring-use-picture".into())
                        .compact()
                        .label(tr!("common.save"))
                        .on_click(move |_, _, cx| {
                            use_path.update(cx, ActionRingPanel::submit_image);
                        }),
                ),
        )
        .child(
            h_flex()
                .gap_2()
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
                            .label(tr!("action_ring.remove_picture"))
                            .on_click(move |_, _, cx| {
                                clear.update(cx, |panel, cx| panel.commit_image(None, cx));
                            }),
                    )
                }),
        )
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("action_ring.own_picture_description")),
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
        .size(px(32.0))
        .rounded(px(16.0))
        .selected(selected)
        .icon(Icon::empty().path(path).text_color(pal.text_muted))
        .tooltip(label)
}

/// The slot's name: what the ring and its preview show in place of the
/// action's own name. A blank field restores the action's name.
/// Its placeholder is the action's own name, which a blank field falls back
/// to.
fn name_editor(drafts: &SlotDrafts<'_>, pal: Palette) -> impl IntoElement {
    let view = drafts.view.clone();
    field(tr!("action_ring.slot_name"), pal)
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
                .child(
                    Button::new("ring-save-name")
                        .debug_selector(|| "ring-save-name".into())
                        .compact()
                        .label(tr!("common.save"))
                        .on_click(move |_, _, cx| {
                            view.update(cx, ActionRingPanel::submit_label);
                        }),
                ),
        )
        .when_some(drafts.label_error, |editor, error| {
            editor.child(error_caption("ring-slot-name-error", error, pal))
        })
}

/// A custom shortcut, typed or recorded from the next key press. The commit
/// button (or Enter in the field) makes it the slot's action.
fn shortcut_editor(
    drafts: &SlotDrafts<'_>,
    commit: SharedString,
    pal: Palette,
) -> impl IntoElement {
    let add_view = drafts.view.clone();
    let record_view = drafts.view.clone();
    let recording = drafts.recording;
    field(tr!("action_ring.custom_shortcut"), pal)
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
                .child(
                    Button::new("ring-add-shortcut")
                        .debug_selector(|| "ring-add-shortcut".into())
                        .compact()
                        .primary()
                        .label(commit)
                        .on_click(move |_, _, cx| {
                            add_view.update(cx, ActionRingPanel::submit_shortcut);
                        }),
                ),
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
    commit: SharedString,
    pal: Palette,
) -> impl IntoElement {
    let submit_input = input.clone();
    let view = view.clone();
    field(tr!("action_ring.open_application_or_folder"), pal).child(
        h_flex()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(control_input(input).cleanable(true)),
            )
            .child(
                Button::new("ring-add-path")
                    .compact()
                    .label(commit)
                    .on_click(move |_, _, cx| {
                        let path = submit_input.read(cx).value().to_string();
                        if let Ok(target) = ApplicationTarget::new(path, "") {
                            commit_action(&view, Action::OpenApplication(target), cx);
                        }
                    }),
            ),
    )
}

/// Single-field Power User editor shared by TypeText, RunAppleScript and
/// RunShellCommand — each is one text field committed as its own [`Action`]
/// variant, the same shape as [`shortcut_editor`]/[`path_editor`].
fn text_action_editor(
    view: &Entity<ActionRingPanel>,
    kind: PowerUserKind,
    input: &Entity<InputState>,
    commit: SharedString,
    pal: Palette,
) -> impl IntoElement {
    let submit_input = input.clone();
    let view = view.clone();
    field(tr!(kind.heading_key()), pal).child(
        h_flex()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(control_input(input).cleanable(true)),
            )
            .child(
                Button::new(("ring-add-power-user", kind as usize))
                    .compact()
                    .label(commit)
                    .on_click(move |_, _, cx| {
                        let text = submit_input.read(cx).value().to_string();
                        if let Some(action) = power_user_action(kind, text) {
                            commit_action(&view, action, cx);
                        }
                    }),
            ),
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
