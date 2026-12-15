//! The editor card for one ring item: what it runs (its action) and how the
//! ring draws it (name, icon, picture).

use std::rc::Rc;

use gpui::{
    App, Entity, FocusHandle, InteractiveElement, IntoElement, ParentElement, SharedString, Styled,
    div, prelude::FluentBuilder as _, px,
};
use gpui_kit::component::{
    Disableable as _, Icon, IconName, Selectable as _,
    button::{Button, ButtonGroup, ButtonVariants},
    h_flex,
    input::InputState,
    v_flex,
};
use openlogi_core::binding::{
    Action, ActionRingIcon, ActionRingItem, ApplicationTarget, Category, KeyCombo, RingAction,
};

use super::action_icons::action_icon_path;
use super::{ActionRingPanel, SlotTarget, entry_caption};
use crate::features::binding_editor::{
    ActionOffer, Folding, PickFn, ShortcutError, ToggleFn, action_rows_with, fold_header,
    grouped_catalog,
};
use crate::ui::action::localized_action_label;
use crate::ui::components::control_input;
use crate::ui::section::section_label;
use crate::ui::theme::{self, Palette, SelectableStyle as _, Typography as _};

/// Columns of the icon grid: as many 32 px icons as the card's narrowest
/// width holds, so the grid spans the same width as the fields above it.
const ICON_COLUMNS: usize = 8;
/// The own-value commit button's width: room for Add, Save, Saved or Replace.
const COMMIT_MIN_W: f32 = 84.0;
/// The Record button's width: room for Record or Cancel.
const RECORD_MIN_W: f32 = 84.0;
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

/// The text inputs of the own-value kinds that type free text: what to
/// type, an AppleScript, a shell command.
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
    /// The kind of own-value action picked by hand, if one was.
    pub(super) own_kind: Option<OwnKind>,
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

/// The actions that take a value of the user's own. An item runs one
/// action, so the editor shows one kind's field at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OwnKind {
    Shortcut,
    Open,
    Text,
    AppleScript,
    Command,
}

impl OwnKind {
    /// The kinds this platform runs. `openlogi-inject` types text only on
    /// macOS and Windows and runs AppleScript only on macOS; elsewhere it
    /// only logs a warning, so those kinds are not offered there rather than
    /// letting an item be saved that silently never fires.
    pub(super) fn offered() -> &'static [Self] {
        if cfg!(target_os = "macos") {
            &[
                Self::Shortcut,
                Self::Open,
                Self::Text,
                Self::AppleScript,
                Self::Command,
            ]
        } else if cfg!(target_os = "windows") {
            &[Self::Shortcut, Self::Open, Self::Text, Self::Command]
        } else {
            &[Self::Shortcut, Self::Open, Self::Command]
        }
    }

    /// The kind `action` is, if it takes a value of the user's own.
    pub(super) fn of(action: &Action) -> Option<Self> {
        match action {
            Action::CustomShortcut(_) => Some(Self::Shortcut),
            Action::OpenApplication(_) => Some(Self::Open),
            Action::TypeText(_) => Some(Self::Text),
            Action::RunAppleScript(_) => Some(Self::AppleScript),
            Action::RunShellCommand(_) => Some(Self::Command),
            _ => None,
        }
    }

    /// The value `action` holds for this kind, as its field shows it, or
    /// `None` when `action` is another kind.
    pub(super) fn saved(self, action: Option<&Action>) -> Option<String> {
        match (self, action?) {
            (Self::Shortcut, Action::CustomShortcut(shortcut)) => {
                Some(shortcut.combo().rendered_label())
            }
            (Self::Open, Action::OpenApplication(target)) => Some(target.path().to_owned()),
            (Self::Text, Action::TypeText(text))
            | (Self::AppleScript, Action::RunAppleScript(text))
            | (Self::Command, Action::RunShellCommand(text)) => Some(text.clone()),
            _ => None,
        }
    }

    /// What a typed value means for this kind, in the form [`Self::saved`]
    /// gives, or `None` for a blank one. Text and scripts keep their spaces;
    /// a shortcut that parses takes its canonical spelling, and one that
    /// does not stays as typed so committing it reports why.
    fn normalized(self, typed: &str) -> Option<String> {
        if typed.trim().is_empty() {
            return None;
        }
        Some(match self {
            Self::Shortcut => typed
                .trim()
                .parse::<KeyCombo>()
                .map_or_else(|_| typed.trim().to_owned(), |combo| combo.rendered_label()),
            Self::Text | Self::AppleScript => typed.to_owned(),
            Self::Open | Self::Command => typed.trim().to_owned(),
        })
    }

    /// The field's placeholder: the value the item runs when it runs this
    /// kind, so a cleared field still shows what stays saved, else
    /// `example`.
    pub(super) fn placeholder(
        self,
        current: Option<&Action>,
        example: SharedString,
    ) -> SharedString {
        self.saved(current).map_or(example, SharedString::from)
    }

    /// Whether `typed` is something to commit: not blank, and not what the
    /// item already runs. The commit button and Enter both ask this.
    pub(super) fn is_new(self, typed: &str, current: Option<&Action>) -> bool {
        self.normalized(typed)
            .is_some_and(|value| Some(value) != self.saved(current))
    }

    /// The action `typed` commits as for this kind, or `None` for a blank
    /// value. A shortcut is parsed by the panel, which reports why one is
    /// rejected, so it is never built here.
    pub(super) fn action(self, typed: &str) -> Option<Action> {
        let value = self.normalized(typed)?;
        match self {
            Self::Shortcut => None,
            Self::Open => ApplicationTarget::new(value, "")
                .ok()
                .map(Action::OpenApplication),
            Self::Text => Some(Action::TypeText(value)),
            Self::AppleScript => Some(Action::RunAppleScript(value)),
            Self::Command => Some(Action::RunShellCommand(value)),
        }
    }

    /// The kind the editor shows: the one picked, else the one the item
    /// runs, else a shortcut, the most common.
    pub(super) fn showing(picked: Option<Self>, current: Option<&Action>) -> Self {
        picked
            .or_else(|| current.and_then(Self::of))
            .filter(|kind| Self::offered().contains(kind))
            .unwrap_or(Self::Shortcut)
    }

    /// The test selector of this kind's input.
    pub(super) fn input_selector(self) -> &'static str {
        match self {
            Self::Shortcut => "ring-custom-shortcut-input",
            Self::Open => "ring-open-input",
            Self::Text => "ring-text-input",
            Self::AppleScript => "ring-applescript-input",
            Self::Command => "ring-command-input",
        }
    }

    pub(super) fn selector(self) -> &'static str {
        match self {
            Self::Shortcut => "ring-kind-shortcut",
            Self::Open => "ring-kind-open",
            Self::Text => "ring-kind-text",
            Self::AppleScript => "ring-kind-applescript",
            Self::Command => "ring-kind-command",
        }
    }

    fn label(self) -> SharedString {
        match self {
            Self::Shortcut => tr!("action_ring.kind_shortcut"),
            Self::Open => tr!("action_ring.kind_open"),
            Self::Text => tr!("action_ring.kind_text"),
            Self::AppleScript => tr!("action_ring.kind_applescript"),
            Self::Command => tr!("action_ring.kind_command"),
        }
    }

    /// What an item of this kind does, said under its field.
    fn hint(self) -> SharedString {
        match self {
            Self::Shortcut => tr!("action_ring.hint_shortcut"),
            Self::Open => tr!("action_ring.hint_open"),
            Self::Text => tr!("action_ring.hint_text"),
            Self::AppleScript => tr!("action_ring.hint_applescript"),
            Self::Command => tr!("action_ring.hint_command"),
        }
    }
}

/// The actions that take the user's own value, behind one header: open when
/// the item runs one of them, unless the header was pressed. Inside, the
/// kinds as a segment and the one field of the kind showing.
fn more_actions(
    parts: &EditorParts<'_>,
    drafts: &SlotDrafts<'_>,
    power_user: &PowerUserInputs,
    current_action: Option<&Action>,
    pal: Palette,
    cx: &App,
) -> impl IntoElement {
    let view = drafts.view;
    let open = parts
        .more_actions_open
        .unwrap_or_else(|| current_action.and_then(OwnKind::of).is_some());
    let kind = OwnKind::showing(parts.own_kind, current_action);
    let input = match kind {
        OwnKind::Shortcut => drafts.shortcut,
        OwnKind::Open => parts.application_input,
        OwnKind::Text => &power_user.type_text,
        OwnKind::AppleScript => &power_user.applescript,
        OwnKind::Command => &power_user.shell_command,
    };
    let toggle_view = view.clone();
    v_flex()
        .debug_selector(|| "ring-more-actions".into())
        .gap_3()
        .child(
            // Pulled out by the header's own inset, like the catalog rows.
            div().ml(px(-8.0)).mr(px(-8.0)).child(fold_header(
                "ring-more-actions-header",
                tr!("action_ring.more_actions"),
                None,
                open,
                move |_, cx| {
                    toggle_view.update(cx, |panel, cx| panel.show_more_actions(!open, cx));
                },
                pal,
            )),
        )
        .when(open, |more| {
            more.child(kind_switch(kind, view, pal))
                .child(own_action_editor(
                    kind,
                    input,
                    drafts,
                    parts.current.is_none(),
                    current_action,
                    pal,
                    cx,
                ))
        })
}

/// The kinds of own-value action, one segment each. The segment showing
/// takes a quiet fill and an accent edge, so the Action / Appearance tabs
/// above keep the solid accent as the card's main switch. What the item runs
/// is the card header's line and the caption's to say, not the switch's.
fn kind_switch(kind: OwnKind, view: &Entity<ActionRingPanel>, pal: Palette) -> ButtonGroup {
    ButtonGroup::new("ring-own-kind")
        .outline()
        .w_full()
        .children(OwnKind::offered().iter().map(|&candidate| {
            let view = view.clone();
            let id = candidate.selector();
            Button::new(id)
                .debug_selector(move || id.into())
                // Equal shares; a segmented control stays one row, so a
                // label too long for the narrowest card truncates instead.
                .flex_1()
                .min_w_0()
                .px_1p5()
                .label(candidate.label())
                .selected(kind == candidate)
                .map(|segment| {
                    if kind == candidate {
                        segment
                            .bg(theme::accent_tint())
                            .border_color(theme::accent())
                            .text_color(pal.text_primary)
                    } else {
                        segment.text_color(pal.text_muted)
                    }
                })
                .on_click(move |_, window, cx| {
                    view.update(cx, |panel, cx| panel.pick_own_kind(candidate, window, cx));
                })
        }))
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

/// What the own-value commit button does and says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Commit {
    /// A new item: the value becomes its action.
    Add,
    /// The item runs this kind and the field holds a new value.
    Save,
    /// The item runs this kind and there is nothing new: the field shows
    /// the saved value or was cleared, and the item still runs it.
    Saved,
    /// The item runs another action, which the value would replace.
    Replace,
}

impl Commit {
    /// The button for `kind` with `typed` in its field on an item running
    /// `current`, or a new item when `adding`.
    pub(super) fn of(kind: OwnKind, typed: &str, current: Option<&Action>, adding: bool) -> Self {
        let saved = kind.saved(current).is_some();
        if adding {
            Self::Add
        } else if !saved {
            Self::Replace
        } else if kind.is_new(typed, current) {
            Self::Save
        } else {
            Self::Saved
        }
    }

    fn label(self) -> SharedString {
        match self {
            Self::Add => tr!("common.add"),
            Self::Save => tr!("common.save"),
            Self::Saved => tr!("action_ring.saved"),
            Self::Replace => tr!("action_ring.replace"),
        }
    }
}

/// The one field of the kind showing, full width so a chord, a path or a
/// command gets the whole row; under it what the kind does and what a commit
/// would replace; then the buttons, at the row's end like a form's. The
/// commit button stays in place, disabled while there is nothing new, and
/// says what it does.
fn own_action_editor(
    kind: OwnKind,
    input: &Entity<InputState>,
    drafts: &SlotDrafts<'_>,
    adding: bool,
    current: Option<&Action>,
    pal: Palette,
    cx: &App,
) -> impl IntoElement {
    let commit_view = drafts.view.clone();
    let recording = drafts.recording;
    let replacing = current.is_some() && kind.saved(current).is_none();
    let typed = input.read(cx).value();
    let commit = Commit::of(kind, &typed, current, adding);
    // Something to commit: the button is enabled and primary, and Enter
    // commits. Never true for Saved, which has nothing new by definition.
    let ready = kind.is_new(&typed, current);
    let replaced = current.filter(|_| replacing).map(localized_action_label);
    let field = v_flex()
        .gap_1p5()
        .child(
            div()
                .debug_selector(move || kind.input_selector().into())
                // Record already replaces a chord; a typed value keeps its
                // clear.
                .child(control_input(input).cleanable(kind != OwnKind::Shortcut)),
        )
        .when(recording && kind == OwnKind::Shortcut, |editor| {
            editor.child(
                div()
                    .debug_selector(|| "ring-custom-shortcut-recording".into())
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(tr!("actions.press_the_shortcut_to_record")),
            )
        })
        .when_some(
            drafts.shortcut_error.filter(|_| kind == OwnKind::Shortcut),
            |editor, error| editor.child(error_caption("ring-custom-shortcut-error", error, pal)),
        )
        .child(
            // What the kind does, and what committing it would replace: an
            // item runs one action, which the Replace button also says.
            v_flex()
                .gap_0p5()
                .debug_selector(move || {
                    if replacing { "ring-own-replaces" } else { "ring-own-hint" }.into()
                })
                .text_caption()
                .text_color(pal.text_muted)
                .child(kind.hint())
                // Its own line, so the height follows the state, not the
                // hint's length; a stronger shade, as it is what committing
                // changes; one line, as the name may be a whole typed text.
                .when_some(replaced, |caption, name| {
                    caption.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(pal.text_primary)
                            .child(tr!("action_ring.replaces", name => name)),
                    )
                }),
        );
    // The help text belongs to the field; the buttons are the footer. Record
    // fills the field, so it leads the footer; the commit closes it, at the
    // same end for every kind.
    v_flex()
        .gap_3()
        .debug_selector(|| "ring-own-action".into())
        .when(kind == OwnKind::Shortcut, |editor| {
            editor.debug_selector(|| "ring-custom-shortcut".into())
        })
        .child(field)
        .child(
            h_flex()
                .gap_2()
                .when(kind == OwnKind::Shortcut, |row| {
                    row.child(record_button(drafts))
                })
                .child(div().flex_1())
                .child(
                    commit_button("ring-commit-own", commit.label())
                        // As wide as its longest label, so it keeps its place
                        // as the label changes.
                        .min_w(px(COMMIT_MIN_W))
                        .debug_selector(|| "ring-commit-own".into())
                        .disabled(!ready)
                        // The section's one consequential action takes the
                        // accent once there is something to commit.
                        .when(ready, ButtonVariants::primary)
                        .on_click(move |_, _, cx| {
                            commit_view.update(cx, |panel, cx| panel.submit_own(kind, cx));
                        }),
                ),
        )
}

/// Record the next key press into the shortcut field, or stop recording.
fn record_button(drafts: &SlotDrafts<'_>) -> impl IntoElement {
    let view = drafts.view.clone();
    let recording = drafts.recording;
    div().track_focus(drafts.shortcut_record_focus).child(
        Button::new("ring-record-shortcut")
            .debug_selector(|| "ring-record-shortcut".into())
            .compact()
            // As wide as its longer label, so Cancel does not move the field.
            .min_w(px(RECORD_MIN_W))
            .selected(recording)
            .label(if recording {
                tr!("common.cancel")
            } else {
                tr!("actions.record_shortcut")
            })
            .on_click(move |_, window, cx| {
                view.update(cx, |panel, cx| panel.toggle_shortcut_recording(window, cx));
            }),
    )
}

fn error_caption(selector: &'static str, error: ShortcutError, pal: Palette) -> impl IntoElement {
    div()
        .debug_selector(move || selector.into())
        .text_caption()
        .text_color(pal.text_danger)
        .child(error.message())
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
    fn each_kind_commits_its_own_action_and_reads_it_back() {
        for (kind, value) in [
            (OwnKind::Open, "C:/Tools/app.exe"),
            (OwnKind::Text, "hello "),
            (OwnKind::AppleScript, "beep"),
            (OwnKind::Command, "echo hi"),
        ] {
            let action = kind.action(value).expect("a value commits");
            assert_eq!(OwnKind::of(&action), Some(kind));
            assert_eq!(kind.saved(Some(&action)).as_deref(), Some(value));
        }
    }

    /// The commit button over every state an item can be in: it says what
    /// a click does, and it is enabled exactly when there is something new.
    #[test]
    fn the_commit_button_says_what_it_does() {
        let text = Action::TypeText("hi".to_owned());
        let cases = [
            // (typed, item runs, adding, says, enabled)
            ("", None, true, Commit::Add, false),
            ("hi", None, true, Commit::Add, true),
            ("hi", Some(&text), false, Commit::Saved, false),
            ("", Some(&text), false, Commit::Saved, false),
            ("bye", Some(&text), false, Commit::Save, true),
        ];
        for (typed, current, adding, says, enabled) in cases {
            assert_eq!(
                Commit::of(OwnKind::Text, typed, current, adding),
                says,
                "{typed:?} on {current:?}"
            );
            assert_eq!(
                OwnKind::Text.is_new(typed, current),
                enabled,
                "{typed:?} on {current:?}"
            );
        }
        assert_eq!(
            Commit::of(OwnKind::Command, "", Some(&text), false),
            Commit::Replace,
            "another kind replaces, empty or not"
        );
        assert_eq!(
            Commit::of(OwnKind::Command, "ls", Some(&text), false),
            Commit::Replace
        );

        let combo: KeyCombo = "Alt+Shift+O".parse().expect("a valid chord");
        let shortcut = Action::CustomShortcut(combo.into());
        assert_eq!(
            Commit::of(OwnKind::Shortcut, "alt+shift+o", Some(&shortcut), false),
            Commit::Saved,
            "a case-only edit of a chord is nothing new"
        );
    }

    /// A cleared field shows what the item still runs, not an example.
    #[test]
    fn a_cleared_field_shows_the_saved_value() {
        let text = Action::TypeText("hi".to_owned());
        assert_eq!(OwnKind::Text.placeholder(Some(&text), "e.g.".into()), "hi");
        assert_eq!(
            OwnKind::Command.placeholder(Some(&text), "e.g.".into()),
            "e.g.",
            "another kind keeps its example"
        );
        assert_eq!(OwnKind::Text.placeholder(None, "e.g.".into()), "e.g.");
    }

    #[test]
    fn only_a_new_value_is_something_to_commit() {
        let text = Action::TypeText("hi".to_owned());
        assert!(!OwnKind::Text.is_new("hi", Some(&text)), "unchanged");
        assert!(!OwnKind::Text.is_new("   ", None), "blank");
        assert!(
            OwnKind::Text.is_new("hi ", Some(&text)),
            "text keeps its spaces"
        );
        let command = Action::RunShellCommand("ls".to_owned());
        assert!(
            !OwnKind::Command.is_new(" ls ", Some(&command)),
            "commands trim"
        );
        assert!(
            OwnKind::Command.is_new("ls", Some(&text)),
            "another kind replaces"
        );

        let combo: KeyCombo = "Ctrl+K".parse().expect("a valid chord");
        let shortcut = Action::CustomShortcut(combo.into());
        assert!(
            !OwnKind::Shortcut.is_new("ctrl+k", Some(&shortcut)),
            "a shortcut compares as a chord, not as text"
        );
        assert!(
            OwnKind::Shortcut.is_new("not a chord", Some(&shortcut)),
            "an unparsable one is committed so the panel can say why"
        );
    }

    #[test]
    fn a_blank_value_or_a_shortcut_builds_nothing_here() {
        assert_eq!(OwnKind::Text.action(""), None);
        assert_eq!(OwnKind::Command.action("   "), None);
        assert_eq!(OwnKind::Shortcut.action("Ctrl+Alt+T"), None);
    }

    #[test]
    fn another_kinds_value_is_not_this_kinds() {
        let text = Action::TypeText("hi".to_owned());
        assert_eq!(OwnKind::Command.saved(Some(&text)), None);
        assert_eq!(OwnKind::Text.saved(None), None);
        assert_eq!(OwnKind::of(&Action::Copy), None);
    }

    #[test]
    fn the_kind_shown_follows_the_pick_then_the_item() {
        let command = Action::RunShellCommand("ls".to_owned());
        assert_eq!(OwnKind::showing(None, None), OwnKind::Shortcut);
        assert_eq!(
            OwnKind::showing(None, Some(&Action::Copy)),
            OwnKind::Shortcut
        );
        assert_eq!(OwnKind::showing(None, Some(&command)), OwnKind::Command);
        assert_eq!(
            OwnKind::showing(Some(OwnKind::Open), Some(&command)),
            OwnKind::Open
        );
    }
}
