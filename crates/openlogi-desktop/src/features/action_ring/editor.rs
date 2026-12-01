//! Categorized action, shortcut, path, and icon editor for one ring slot.

use std::sync::LazyLock;

use gpui::{
    AppContext as _, Context, Entity, InteractiveElement, IntoElement, ParentElement, Role,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled, div, linear_color_stop,
    linear_gradient, prelude::FluentBuilder as _, px, rgb, svg,
};
use gpui_kit::component::{
    Icon, IconName, Selectable as _, button::Button, h_flex, scroll::ScrollableElement as _, v_flex,
};
use openlogi_core::binding::{
    Action, ActionRingEntry, ActionRingIcon, ActionRingSlot, Category, RingAction,
};

use super::{
    ActionRingPanel,
    items::ShortcutItem,
    shortcut::{Scope, ShortcutEditor},
};
use crate::features::binding_editor::editor_section;
use crate::state::AppState;
use crate::ui::action::localized_action_label;
use crate::ui::components::MenuRow;
use crate::ui::theme::{self, Palette, Typography as _};

/// Height of the fade over the library's bottom edge. The library ends with
/// as much padding, so its last row can scroll clear of the fade.
const LIBRARY_FADE_H: f32 = 24.;

/// Single-line height shared by the action list and its inline shortcut field.
pub(super) const ACTION_ROW_HEIGHT: gpui::Rems = gpui::rems(2.125);

impl ActionRingPanel {
    fn select_action(&mut self, action: Option<Action>, cx: &mut Context<Self>) {
        self.shortcut_input = None;
        commit_slot(self.selected_slot, action, cx);
        cx.notify();
    }

    pub(super) fn action_library(
        &mut self,
        current: Option<&ActionRingEntry>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let slot = self.selected_slot;
        let pal = theme::palette(cx);
        let current_action = current.map(ActionRingEntry::action);
        let scope = Scope::for_entry(slot, current, cx);
        if self
            .shortcut_input
            .as_ref()
            .map(|input| &input.read(cx).scope)
            != scope.as_ref()
        {
            self.shortcut_input = scope.map(|scope| cx.new(|_| ShortcutEditor::new(scope)));
        }
        let current_label =
            current_action.map_or_else(|| tr!("action_ring.empty_slot"), localized_action_label);

        let library = v_flex()
            .p_1p5()
            .pb(px(LIBRARY_FADE_H))
            .when_some(current_action, |library, action| {
                library.child(icon_editor(
                    slot,
                    action,
                    current.and_then(ActionRingEntry::custom_icon),
                    pal,
                ))
            })
            .child(shortcut_section(
                cx,
                self.shortcut_input.as_ref().zip(current),
                pal,
            ))
            .children(action_sections(cx, current, pal));

        v_flex()
            .debug_selector(|| "ring-slot-editor".into())
            .flex_1()
            .min_w(px(280.0))
            .max_w(px(320.0))
            .min_h(px(420.0))
            .overflow_hidden()
            .rounded(pal.card_radius)
            .border_1()
            .border_color(pal.border)
            .bg(pal.panel)
            .child(slot_header(slot, current_label, pal, cx))
            .child(action_rows_scroller(library, &self.library_scroll, pal))
    }
}

fn slot_header(
    slot: ActionRingSlot,
    current_label: SharedString,
    pal: Palette,
    cx: &Context<ActionRingPanel>,
) -> impl IntoElement + use<> {
    v_flex()
        .flex_none()
        .gap_1()
        .border_b_1()
        .border_color(pal.border)
        .p_3()
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(div().text_subheading().child(slot_title(slot)))
                .child(
                    Button::new("ring-clear-slot")
                        .compact()
                        .label(tr!("action_ring.clear_slot"))
                        .on_click(cx.listener(|panel, _, _, cx| panel.select_action(None, cx))),
                ),
        )
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(current_label),
        )
}

/// The card title: the ring position being edited.
fn slot_title(slot: ActionRingSlot) -> gpui::SharedString {
    match slot {
        ActionRingSlot::Top => tr!("action_ring.top_slot"),
        ActionRingSlot::TopRight => tr!("action_ring.top_right_slot"),
        ActionRingSlot::Right => tr!("action_ring.right_slot"),
        ActionRingSlot::BottomRight => tr!("action_ring.bottom_right_slot"),
        ActionRingSlot::Bottom => tr!("action_ring.bottom_slot"),
        ActionRingSlot::BottomLeft => tr!("action_ring.bottom_left_slot"),
        ActionRingSlot::Left => tr!("action_ring.left_slot"),
        ActionRingSlot::TopLeft => tr!("action_ring.top_left_slot"),
    }
}

fn action_rows_scroller(
    content: impl IntoElement,
    scroll: &ScrollHandle,
    pal: Palette,
) -> impl IntoElement {
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .child(
            // The list fills the remaining space without sizing the card to its contents.
            div()
                .id("ring-action-library")
                .debug_selector(|| "ring-action-library".into())
                .absolute()
                .inset_0()
                .track_scroll(scroll)
                .overflow_y_scroll()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(content),
        )
        // Fade the cut-off bottom edge into the card so a partly visible row
        // reads as more content below rather than a clipped control.
        .child(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .h(px(LIBRARY_FADE_H))
                .bg(linear_gradient(
                    180.,
                    linear_color_stop(pal.panel.opacity(0.), 0.),
                    linear_color_stop(pal.panel, 1.),
                )),
        )
        .vertical_scrollbar(scroll)
}

fn icon_editor(
    slot: ActionRingSlot,
    action: &Action,
    current: Option<ActionRingIcon>,
    pal: Palette,
) -> impl IntoElement {
    let default_path = ActionRingIcon::for_action(action).asset_path();
    let default = icon_button(
        "ring-default-icon",
        default_path,
        tr!("action_ring.use_action_icon"),
        current.is_none(),
        pal,
    )
    .on_click(move |_, _, cx| commit_icon(slot, None, cx));

    v_flex()
        .gap_1()
        .child(editor_section(tr!("action_ring.icon"), pal))
        .child(
            h_flex().flex_wrap().gap_1().child(default).children(
                ActionRingIcon::ALL
                    .into_iter()
                    .enumerate()
                    .map(move |(index, icon)| {
                        icon_button(
                            ("ring-custom-icon", index),
                            icon.asset_path(),
                            rust_i18n::t!(icon.translation_key()),
                            current == Some(icon),
                            pal,
                        )
                        .on_click(move |_, _, cx| commit_icon(slot, Some(icon), cx))
                    }),
            ),
        )
}

fn icon_button(
    id: impl Into<gpui::ElementId>,
    path: &'static str,
    label: impl Into<gpui::SharedString>,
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

fn shortcut_section(
    cx: &Context<ActionRingPanel>,
    current: Option<(&Entity<ShortcutEditor>, &ActionRingEntry)>,
    pal: Palette,
) -> impl IntoElement + use<> {
    let heading = tr!("action_ring.shortcut");
    v_flex()
        .id("ring-shortcut-section")
        .role(Role::Group)
        .aria_label(heading.clone())
        .child(editor_section(heading, pal))
        .children(ShortcutItem::ALL.iter().enumerate().map(|(index, item)| {
            let selected = current.filter(|(editor, _)| editor.read(cx).scope.item == item);
            let row = action_row(
                ("ring-shortcut-item", index),
                &item.template,
                selected.map(|(_, entry)| entry),
                pal,
            )
            .when(item.text.is_none(), |row| {
                row.debug_selector(|| "ring-custom-shortcut".into())
            })
            .when(selected.is_none(), |row| {
                row.on_click(cx.listener(move |panel, _, _, cx| {
                    panel.select_action(Some(item.template.clone()), cx);
                }))
            });
            v_flex()
                .child(row)
                .children(selected.map(|(editor, _)| editor.clone()))
        }))
}

fn action_sections<'a>(
    cx: &'a Context<ActionRingPanel>,
    current: Option<&'a ActionRingEntry>,
    pal: Palette,
) -> impl Iterator<Item = impl IntoElement> + 'a {
    let mut index = 0usize;
    ring_catalog().map(move |(category, actions)| {
        v_flex()
            .child(editor_section(
                rust_i18n::t!(category.translation_key()),
                pal,
            ))
            .children(actions.iter().map(|action| {
                let row_index = index;
                index += 1;
                action_row(
                    ("ring-action", row_index),
                    action,
                    current.filter(|entry| entry.action() == action),
                    pal,
                )
                .on_click(cx.listener(move |panel, _, _, cx| {
                    panel.select_action(Some(action.clone()), cx);
                }))
            }))
    })
}

fn action_row(
    id: impl Into<gpui::ElementId>,
    action: &Action,
    selected: Option<&ActionRingEntry>,
    pal: Palette,
) -> MenuRow {
    let label = localized_action_label(action);
    let icon = selected.map_or_else(|| ActionRingIcon::for_action(action), ActionRingEntry::icon);
    MenuRow::new(id)
        .min_h(ACTION_ROW_HEIGHT)
        .role(Role::MenuItem)
        .aria_label(label.clone())
        .selected(selected.is_some())
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    svg()
                        .path(icon.asset_path())
                        .size_4()
                        .flex_none()
                        .text_color(pal.text_muted),
                )
                .child(label),
        )
        .when(selected.is_some(), |row| {
            row.child(
                Icon::new(IconName::Check)
                    .size_3()
                    .text_color(rgb(theme::ACCENT_BLUE)),
            )
        })
}

fn ring_catalog() -> impl Iterator<Item = (Category, &'static [Action])> {
    static ACTIONS: LazyLock<Vec<Action>> = LazyLock::new(|| {
        Action::catalog()
            .into_iter()
            .filter_map(|action| RingAction::new(action).ok())
            .map(RingAction::into_action)
            .collect()
    });
    ACTIONS
        .chunk_by(|a, b| a.category() == b.category())
        .map(|section| (section[0].category(), section))
}

pub(super) fn commit_slot(slot: ActionRingSlot, action: Option<Action>, cx: &mut gpui::App) {
    let Ok(action) = action.map(RingAction::new).transpose() else {
        return;
    };
    AppState::apply(cx, |state| state.commit_action_ring_slot(slot, action));
}

fn commit_icon(slot: ActionRingSlot, icon: Option<ActionRingIcon>, cx: &mut gpui::App) {
    AppState::apply(cx, |state| state.commit_action_ring_icon(slot, icon));
}

#[cfg(test)]
mod tests;
