//! Shared action-catalog rows and menu surfaces used by binding editors.

use std::rc::Rc;

use gpui::{
    App, Entity, InteractiveElement, IntoElement, ParentElement, Role,
    StatefulInteractiveElement as _, Styled, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_kit::component::{
    Icon, IconName, Selectable as _, button::Button, h_flex, input::InputState,
    scroll::ScrollableElement, v_flex,
};
use openlogi_core::binding::{
    Action, ActionRingIcon, ApplicationTarget, Category, GestureDirection,
};

pub(crate) use self::shortcut_mode::{ShortcutError, ShortcutMode};
pub(crate) use self::shortcut_recorder::{Recording, RecordsShortcut, ShortcutRecorder};
pub(crate) use self::workflow::{WorkflowEditor, WorkflowScope, workflow_button};
use crate::features::keyboard::editors::TextEditorKind;
use crate::ui::action::localized_action_label;
use crate::ui::components::{MenuRow, control_input};
use crate::ui::section::section_label;
use crate::ui::theme::{Palette, Typography as _};

mod shortcut_mode;
mod shortcut_recorder;
mod workflow;

pub(crate) const EDITOR_LIST_MAX_H: f32 = 360.;

pub(crate) type PickFn = Rc<dyn Fn(Action, &mut Window, &mut App)>;

pub(crate) fn grouped_catalog() -> Vec<(Category, Vec<Action>)> {
    let mut sections: Vec<(Category, Vec<Action>)> = Vec::new();
    for action in Action::catalog() {
        let category = action.category();
        if let Some(section) = sections
            .iter_mut()
            .find(|(existing, _)| *existing == category)
        {
            section.1.push(action);
        } else {
            sections.push((category, vec![action]));
        }
    }
    sections
}

pub(crate) const GESTURE_BUTTON_ICON: &str = "action-icons/move.svg";

/// Four come from gpui-component's bundled set and the dot is vendored, but all
/// five are lucide at the same stroke weight as the action icons they sit above.
pub(crate) fn gesture_direction_icon(direction: GestureDirection) -> Icon {
    match direction {
        GestureDirection::Up => Icon::new(IconName::ArrowUp),
        GestureDirection::Down => Icon::new(IconName::ArrowDown),
        GestureDirection::Left => Icon::new(IconName::ArrowLeft),
        GestureDirection::Right => Icon::new(IconName::ArrowRight),
        GestureDirection::Click => Icon::empty().path("action-icons/circle-dot.svg"),
    }
}

/// The binding picker keeps its established glyphs where they differ from the ring.
pub(crate) fn action_icon_path(action: &Action) -> &'static str {
    match action {
        Action::Sleep => "action-icons/moon.svg",
        Action::MuteMicrophone => "action-icons/microphone-off.svg",
        Action::Workflow(_) => "action-icons/list-checks.svg",
        Action::RunAppleScript(_) | Action::RunShellCommand(_) => "action-icons/terminal.svg",
        _ => ActionRingIcon::for_action(action).asset_path(),
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ActionOffer<'a> {
    pub extra: &'a [Action],
    pub hidden: &'a [Action],
    pub icon: Option<fn(&Action) -> &'static str>,
}

pub(crate) fn action_rows_with(
    id_prefix: &'static str,
    current: Option<&Action>,
    query: &str,
    offer: ActionOffer<'_>,
    on_pick: &PickFn,
    pal: Palette,
) -> Vec<gpui::Div> {
    let query = query.trim().to_lowercase();
    let mut catalog_index = 0usize;
    let mut sections = Vec::new();
    for (category, mut actions) in grouped_catalog() {
        actions.extend(
            offer
                .extra
                .iter()
                .filter(|a| a.category() == category)
                .cloned(),
        );
        actions.retain(|action| !offer.hidden.contains(action));
        let category_label = rust_i18n::t!(category.translation_key());
        let category_matches = category_label.to_lowercase().contains(&query);
        // Number the full catalog before filtering so typing in the search box
        // never changes an action row's element identity.
        let actions: Vec<(usize, Action)> = actions
            .into_iter()
            .map(|action| {
                let key = catalog_index;
                catalog_index += 1;
                (key, action)
            })
            .filter(|(_, action)| {
                query.is_empty()
                    || category_matches
                    || localized_action_label(action)
                        .to_lowercase()
                        .contains(&query)
                    || action.label().to_lowercase().contains(&query)
            })
            .collect();
        if actions.is_empty() {
            continue;
        }
        sections.push(
            v_flex()
                .child(editor_section(category_label.into_owned(), pal))
                .children(actions.into_iter().map(|(action_key, action)| {
                    let selected = current == Some(&action);
                    let label = localized_action_label(&action);
                    let accessible_label = label.clone();
                    let icon_path = offer.icon.unwrap_or(action_icon_path)(&action);
                    let on_pick = on_pick.clone();
                    MenuRow::choice(
                        (id_prefix, action_key),
                        Icon::empty().path(icon_path).text_color(pal.text_muted),
                        label,
                    )
                    .debug_selector(|| format!("{id_prefix}-{action:?}"))
                    .selected(selected)
                    .role(Role::MenuItem)
                    .aria_label(accessible_label)
                    .on_click(move |_event, window, cx| (on_pick)(action.clone(), window, cx))
                })),
        );
    }
    sections
}

pub(crate) fn compact_panel(pal: Palette) -> gpui::Div {
    v_flex()
        .bg(pal.panel)
        .border_1()
        .border_color(pal.border)
        .rounded(pal.card_radius)
        .shadow_md()
        .p_1p5()
}

pub(crate) fn editor_section(label: impl Into<gpui::SharedString>, pal: Palette) -> gpui::Div {
    section_label(label, pal).w_full().px_2().pt_2().pb_0p5()
}

pub(crate) fn title(text: impl Into<gpui::SharedString>, pal: Palette) -> impl IntoElement {
    div()
        .px_2()
        .pb_1()
        .text_subheading()
        .text_color(pal.text_muted)
        .child(text.into())
}

pub(crate) fn divider(pal: Palette) -> impl IntoElement {
    div().mb_1().h(px(1.)).w_full().bg(pal.border)
}

/// The app's scrollbar shows that a list taller than the cap scrolls.
///
/// The cap sits on a wrapper, not on the scrolled element:
/// [`ScrollableElement::overflow_y_scrollbar`] keeps that element as the
/// scrolled content, so a `max_h` on it would clamp the content to the
/// viewport and leave nothing to scroll.
///
/// The wrapper may also shrink below the cap (`min_h_0`): in a panel whose
/// height is bounded, the rows above it take their room first and the list
/// scrolls in what is left instead of running past the panel's edge.
pub(crate) fn editor_scroll_list(
    id: &'static str,
    rows: impl IntoIterator<Item = impl IntoElement>,
) -> impl IntoElement {
    v_flex().min_h_0().max_h(px(EDITOR_LIST_MAX_H)).child(
        div()
            .overflow_y_scrollbar()
            // Every list shares this call site, which is the default
            // scroll-state key; the caller's id keeps each list's position.
            .id(id)
            .children(rows),
    )
}

/// `on_invalid` runs when Add is pressed on a blank path so the owner can set
/// `invalid`.
pub(crate) fn application_editor(
    id_prefix: &'static str,
    input: &Entity<InputState>,
    invalid: bool,
    on_invalid: Rc<dyn Fn(&mut App)>,
    on_pick: &PickFn,
    pal: Palette,
) -> impl IntoElement {
    let on_pick = on_pick.clone();
    add_field_editor(
        id_prefix,
        "application",
        tr!("action_ring.open_application_or_folder"),
        input,
        invalid,
        move |path, window, cx| match ApplicationTarget::new(path, "") {
            Ok(target) => (on_pick)(Action::OpenApplication(target), window, cx),
            Err(_) => (on_invalid)(cx),
        },
        pal,
    )
}

pub(crate) fn command_editor(
    id_prefix: &'static str,
    input: &Entity<InputState>,
    invalid: bool,
    on_invalid: Rc<dyn Fn(&mut App)>,
    on_pick: &PickFn,
    pal: Palette,
) -> impl IntoElement {
    let on_pick = on_pick.clone();
    add_field_editor(
        id_prefix,
        "command",
        tr!("actions.run_shell_command_heading"),
        input,
        invalid,
        move |command, window, cx| match TextEditorKind::RunShellCommand.parse(command) {
            Some(action) => (on_pick)(action, window, cx),
            None => (on_invalid)(cx),
        },
        pal,
    )
}

pub(crate) fn add_field_editor(
    id_prefix: &'static str,
    field: &'static str,
    heading: gpui::SharedString,
    input: &Entity<InputState>,
    invalid: bool,
    on_add: impl Fn(String, &mut Window, &mut App) + 'static,
    pal: Palette,
) -> impl IntoElement {
    let submit_input = input.clone();
    v_flex()
        .gap_1()
        .child(editor_section(heading, pal))
        .child(
            h_flex()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .debug_selector(move || format!("{id_prefix}-custom-{field}-input"))
                        .child(control_input(input).cleanable(true)),
                )
                .child(
                    Button::new(format!("{id_prefix}-custom-{field}-add"))
                        .debug_selector(move || format!("{id_prefix}-custom-{field}-add"))
                        .compact()
                        .label(tr!("common.add"))
                        .on_click(move |_, window, cx| {
                            let text = submit_input.read(cx).value().to_string();
                            on_add(text, window, cx);
                        }),
                ),
        )
        .when(invalid, |editor| {
            editor.child(
                div()
                    .debug_selector(move || format!("{id_prefix}-custom-{field}-error"))
                    .text_caption()
                    .text_color(pal.text_danger)
                    .child(tr!("action_ring.custom_action_invalid_input")),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gesture_action_catalog_includes_actions_ring() {
        let actions = grouped_catalog()
            .into_iter()
            .flat_map(|(_, actions)| actions)
            .collect::<Vec<_>>();
        assert!(actions.contains(&Action::ShowActionsRing));
    }

    #[test]
    fn run_command_field_commits_its_text_and_rejects_a_blank_command() {
        assert_eq!(
            TextEditorKind::RunShellCommand.parse("snipaste snip".to_string()),
            Some(Action::RunShellCommand("snipaste snip".to_string()))
        );
        assert_eq!(TextEditorKind::RunShellCommand.parse(String::new()), None);
        assert_eq!(
            TextEditorKind::RunShellCommand.parse("  \t".to_string()),
            None
        );
    }

    /// An unembedded path renders a blank slot. The catalog omits payload actions.
    #[test]
    fn every_reachable_action_icon_is_embedded() {
        use gpui::AssetSource as _;
        use openlogi_core::binding::ApplicationTarget;
        use openlogi_ui::action_icons::ActionIcons;

        let combo = || "Ctrl+A".parse().expect("Ctrl+A is a valid combo");
        let uncataloged = [
            Action::SetDpiPreset(0),
            Action::CustomShortcut(combo()),
            Action::HoldShortcut(combo()),
            Action::TapKeyHoldingModifiers(combo()),
            Action::HoldModifier("Ctrl".parse().expect("Ctrl is a valid modifier")),
            Action::TypeText(String::new()),
            Action::RunShellCommand(String::new()),
            Action::RunAppleScript(String::new()),
            Action::Workflow(Vec::new()),
            Action::OpenApplication(
                ApplicationTarget::new("/usr/bin/true", "true").expect("non-empty path"),
            ),
        ];
        for action in Action::catalog().into_iter().chain(uncataloged) {
            let path = action_icon_path(&action);
            assert!(
                matches!(ActionIcons.load(path), Ok(Some(_))),
                "{path}, bound to {action:?}, is not embedded"
            );
        }
    }
}
