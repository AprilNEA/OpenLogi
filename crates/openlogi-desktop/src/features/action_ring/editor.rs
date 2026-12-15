//! Categorized action, shortcut, path, icon and picture editor for one ring
//! item.

use gpui::{
    App, Entity, FocusHandle, InteractiveElement, IntoElement, ParentElement, Role, ScrollHandle,
    StatefulInteractiveElement as _, Styled, div, linear_color_stop, linear_gradient,
    prelude::FluentBuilder as _, px, rgb, svg,
};
use gpui_kit::component::{
    Disableable as _, Icon, IconName, Selectable as _, button::Button, h_flex, input::InputState,
    scroll::ScrollableElement as _, v_flex,
};
use openlogi_core::binding::{
    Action, ActionRingIcon, ActionRingItem, ApplicationTarget, Category, RingAction,
};

use super::action_icons::action_icon_path;
use super::{ActionRingPanel, SlotTarget, entry_caption};
use crate::features::binding_editor::{ShortcutError, editor_section};
use crate::features::keyboard::editors::PowerUserKind;
use crate::ui::action::localized_action_label;
use crate::ui::components::{MenuRow, control_input};
use crate::ui::theme::{self, Palette, Typography as _};

/// Height of the fade over the library's bottom edge. The library ends with
/// as much padding, so its last row can scroll clear of the fade.
const LIBRARY_FADE_H: f32 = 24.;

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

pub(super) fn action_library(
    target: SlotTarget,
    current: Option<&ActionRingItem>,
    application_input: &Entity<InputState>,
    drafts: &SlotDrafts<'_>,
    power_user: &PowerUserInputs,
    library_scroll: &ScrollHandle,
    pal: Palette,
) -> impl IntoElement {
    let view = drafts.view;
    let current_action = current.and_then(ActionRingItem::action).cloned();
    let is_folder = current.is_some_and(ActionRingItem::is_folder);
    let current_label = current.map_or_else(|| tr!("action_ring.pick_an_action"), entry_caption);
    // A folder holds items rather than running an action, so it has no
    // action to pick.
    let picks_action = !is_folder;

    v_flex()
        .debug_selector(|| "ring-slot-editor".into())
        .flex_1()
        .min_w(px(280.0))
        .max_w(px(340.0))
        .h(px(480.0))
        .overflow_hidden()
        .rounded(pal.card_radius)
        .border_1()
        .border_color(pal.border)
        .bg(pal.panel)
        .child(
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
                        .gap_2()
                        .child(div().text_subheading().child(slot_title(target, is_folder)))
                        .when(target.index.is_some(), |header| {
                            header.child(item_tools(target, is_folder, view))
                        }),
                )
                .child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(current_label),
                ),
        )
        .child(action_rows_scroller(
            v_flex()
                .p_1p5()
                .pb(px(LIBRARY_FADE_H))
                .when_some(current, |library, item| {
                    library
                        .child(name_editor(drafts, pal))
                        .child(image_editor(view, drafts.image, pal))
                        .child(icon_editor(view, item, pal))
                })
                .when(picks_action, |library| {
                    library
                        .child(path_editor(view, application_input, pal))
                        .child(text_action_editor(
                            view,
                            PowerUserKind::TypeText,
                            &power_user.type_text,
                            pal,
                        ))
                        // RunAppleScript has no execution path outside macOS
                        // (`openlogi-inject`'s Linux/Windows backends only log a
                        // warning and do nothing) — hide the editor there instead of
                        // letting a binding be saved that silently never fires.
                        .when(cfg!(target_os = "macos"), |library| {
                            library.child(text_action_editor(
                                view,
                                PowerUserKind::RunAppleScript,
                                &power_user.applescript,
                                pal,
                            ))
                        })
                        .child(text_action_editor(
                            view,
                            PowerUserKind::RunShellCommand,
                            &power_user.shell_command,
                            pal,
                        ))
                        .children(action_sections(view, current_action.as_ref(), pal))
                }),
            library_scroll,
            pal,
        ))
        // Pinned below the scrolling library so the field and its Add button
        // are never cut off by the card's height cap.
        .when(picks_action, |card| {
            card.child(
                div()
                    .flex_none()
                    .border_t_1()
                    .border_color(pal.border)
                    .px_1p5()
                    .pb_2()
                    .child(shortcut_editor(drafts, pal)),
            )
        })
}

/// The card title: which item is being edited.
fn slot_title(target: SlotTarget, is_folder: bool) -> gpui::SharedString {
    match target.index {
        None => tr!("action_ring.new_item"),
        Some(_) if is_folder => tr!("action_ring.folder"),
        Some(index) => rust_i18n::t!("action_ring.item_number", number = (index + 1).to_string())
            .into_owned()
            .into(),
    }
}

/// Move the item, open it when it is a folder, or remove it.
fn item_tools(
    target: SlotTarget,
    is_folder: bool,
    view: &Entity<ActionRingPanel>,
) -> impl IntoElement {
    let index = target.index.unwrap_or_default();
    let (earlier, later, open, remove) = (view.clone(), view.clone(), view.clone(), view.clone());
    h_flex()
        .gap_1()
        .child(
            Button::new("ring-move-earlier")
                .debug_selector(|| "ring-move-earlier".into())
                .compact()
                .icon(Icon::new(IconName::ChevronLeft))
                .tooltip(tr!("action_ring.move_earlier"))
                .disabled(index == 0)
                .on_click(move |_, _, cx| {
                    earlier.update(cx, |panel, cx| panel.shift_selected(false, cx));
                }),
        )
        .child(
            Button::new("ring-move-later")
                .debug_selector(|| "ring-move-later".into())
                .compact()
                .icon(Icon::new(IconName::ChevronRight))
                .tooltip(tr!("action_ring.move_later"))
                .disabled(index + 1 >= target.count)
                .on_click(move |_, _, cx| {
                    later.update(cx, |panel, cx| panel.shift_selected(true, cx));
                }),
        )
        .when(is_folder, |tools| {
            tools.child(
                Button::new("ring-open-folder")
                    .debug_selector(|| "ring-open-folder".into())
                    .compact()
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
                .label(tr!("action_ring.remove_item"))
                .on_click(move |_, _, cx| remove.update(cx, ActionRingPanel::remove_selected)),
        )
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
            div()
                .id("ring-action-library")
                .size_full()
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

    v_flex()
        .gap_1()
        .child(editor_section(tr!("action_ring.icon"), pal))
        .child(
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
    pal: Palette,
) -> impl IntoElement {
    let (browse, use_path, clear) = (view.clone(), view.clone(), view.clone());
    v_flex()
        .debug_selector(|| "ring-slot-picture".into())
        .gap_1()
        .child(editor_section(tr!("action_ring.own_picture"), pal))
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
                        .label(tr!("action_ring.browse"))
                        .on_click(move |_, window, cx| {
                            browse.update(cx, |_, cx| ActionRingPanel::browse_image(window, cx));
                        }),
                )
                .child(
                    Button::new("ring-clear-picture")
                        .debug_selector(|| "ring-clear-picture".into())
                        .compact()
                        .label(tr!("action_ring.remove_picture"))
                        .on_click(move |_, _, cx| {
                            clear.update(cx, |panel, cx| panel.commit_image(None, cx));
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

/// The slot's name: what the ring and its preview show in place of the
/// action's own name. A blank field restores the action's name.
/// Its placeholder is the action's own name, which a blank field falls back
/// to.
fn name_editor(drafts: &SlotDrafts<'_>, pal: Palette) -> impl IntoElement {
    let view = drafts.view.clone();
    v_flex()
        .debug_selector(|| "ring-slot-name".into())
        .gap_1()
        .child(editor_section(tr!("action_ring.slot_name"), pal))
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

/// A custom shortcut, typed or recorded from the next key press. Add (or
/// Enter in the field) commits it as the slot's action.
fn shortcut_editor(drafts: &SlotDrafts<'_>, pal: Palette) -> impl IntoElement {
    let add_view = drafts.view.clone();
    let record_view = drafts.view.clone();
    let recording = drafts.recording;
    v_flex()
        .debug_selector(|| "ring-custom-shortcut".into())
        .gap_1()
        .child(editor_section(tr!("action_ring.custom_shortcut"), pal))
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
                        .label(tr!("common.add"))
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
    pal: Palette,
) -> impl IntoElement {
    let submit_input = input.clone();
    let view = view.clone();
    v_flex()
        .gap_1()
        .child(editor_section(
            tr!("action_ring.open_application_or_folder"),
            pal,
        ))
        .child(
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
                        .label(tr!("common.add"))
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
    pal: Palette,
) -> impl IntoElement {
    let submit_input = input.clone();
    let view = view.clone();
    v_flex()
        .gap_1()
        .child(editor_section(tr!(kind.heading_key()), pal))
        .child(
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
                        .label(tr!("common.add"))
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

fn action_sections(
    view: &Entity<ActionRingPanel>,
    current: Option<&Action>,
    pal: Palette,
) -> impl Iterator<Item = impl IntoElement> {
    let view = view.clone();
    let mut index = 0usize;
    ring_catalog().into_iter().map(move |(category, actions)| {
        v_flex()
            .child(editor_section(
                rust_i18n::t!(category.translation_key()),
                pal,
            ))
            .children(actions.into_iter().map(|action| {
                let view = view.clone();
                let selected = current == Some(&action);
                let action_to_commit = action.clone();
                let label = localized_action_label(&action);
                let icon_path = action_icon_path(&action);
                let row_index = index;
                index += 1;
                MenuRow::new(("ring-action", row_index))
                    .role(Role::MenuItem)
                    .aria_label(label.clone())
                    .selected(selected)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                svg()
                                    .path(icon_path)
                                    .size_4()
                                    .flex_none()
                                    .text_color(pal.text_muted),
                            )
                            .child(label),
                    )
                    .when(selected, |row| {
                        row.child(
                            Icon::new(IconName::Check)
                                .size_3()
                                .text_color(rgb(theme::ACCENT_BLUE)),
                        )
                    })
                    .on_click(move |_, _, cx| {
                        commit_action(&view, action_to_commit.clone(), cx);
                    })
            }))
    })
}

fn ring_catalog() -> Vec<(Category, Vec<Action>)> {
    let mut sections: Vec<(Category, Vec<Action>)> = Vec::new();
    for action in Action::catalog() {
        if RingAction::new(action.clone()).is_err() {
            continue;
        }
        let category = action.category();
        if let Some((_, actions)) = sections
            .iter_mut()
            .find(|(candidate, _)| *candidate == category)
        {
            actions.push(action);
        } else {
            sections.push((category, vec![action]));
        }
    }
    sections
}

fn commit_action(view: &Entity<ActionRingPanel>, action: Action, cx: &mut App) {
    view.update(cx, |panel, cx| panel.commit_action(action, cx));
}

fn commit_icon(view: &Entity<ActionRingPanel>, icon: Option<ActionRingIcon>, cx: &mut App) {
    view.update(cx, |panel, cx| panel.commit_icon(icon, cx));
}

#[cfg(test)]
mod tests {
    use gpui::{
        Context, Render, ScrollDelta, ScrollEvent, ScrollHandle, TestAppContext, Window, point, px,
    };

    use super::*;

    struct NestedScrollView {
        page_scroll: ScrollHandle,
        sidebar_scroll: ScrollHandle,
    }

    impl Render for NestedScrollView {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("page-scroll")
                .w(px(160.0))
                .h(px(120.0))
                .track_scroll(&self.page_scroll)
                .overflow_y_scroll()
                .child(
                    v_flex()
                        .h(px(300.0))
                        .child(
                            v_flex()
                                .w(px(160.0))
                                .h(px(100.0))
                                .child(action_rows_scroller(
                                    div().h(px(240.0)),
                                    &self.sidebar_scroll,
                                    theme::palette(cx),
                                )),
                        )
                        .child(div().h(px(200.0))),
                )
        }
    }

    #[gpui::test]
    fn sidebar_scroll_does_not_move_the_page(cx: &mut TestAppContext) {
        let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
        cx.update(gpui_kit::init);
        let page_scroll = ScrollHandle::new();
        let sidebar_scroll = ScrollHandle::new();
        let (_, cx) = cx.add_window_view({
            let page_scroll = page_scroll.clone();
            let sidebar_scroll = sidebar_scroll.clone();
            move |_, _| NestedScrollView {
                page_scroll,
                sidebar_scroll,
            }
        });
        cx.run_until_parked();
        cx.update(|window, cx| drop(window.draw(cx)));

        let overlay_before = cx
            .debug_bounds("scrollbar-overlay")
            .expect("scrollbar overlay should exist");
        assert_eq!(overlay_before.origin, point(px(0.0), px(0.0)));
        assert_eq!(overlay_before.size, gpui::size(px(160.0), px(100.0)));

        // Scroll inside the sidebar scroller
        cx.simulate_event(ScrollEvent {
            position: point(px(80.0), px(50.0)),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-20.0))),
            ..Default::default()
        });
        cx.run_until_parked();
        cx.update(|window, cx| drop(window.draw(cx)));

        // Sidebar scrolled, page did not
        assert_eq!(sidebar_scroll.offset().y, px(-20.0));
        assert_eq!(page_scroll.offset().y, px(0.0));

        // Scrollbar overlay stays anchored to the scroller viewport
        let overlay_after_sidebar_scroll = cx
            .debug_bounds("scrollbar-overlay")
            .expect("scrollbar overlay should exist");
        assert_eq!(overlay_after_sidebar_scroll.origin, point(px(0.0), px(0.0)));
        assert_eq!(
            overlay_after_sidebar_scroll.size,
            gpui::size(px(160.0), px(100.0))
        );

        // Click near the bottom of the scrollbar track (x: 155px, y: 80px) to jump
        cx.simulate_click(point(px(155.0), px(80.0)), gpui::Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| drop(window.draw(cx)));

        // The sidebar scroller should have jumped further down
        assert!(sidebar_scroll.offset().y < px(-20.0));
        assert_eq!(page_scroll.offset().y, px(0.0));

        // Now scroll the outer page from outside the sidebar (e.g. at y: 110px)
        cx.simulate_event(ScrollEvent {
            position: point(px(10.0), px(110.0)),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-15.0))),
            ..Default::default()
        });
        cx.run_until_parked();
        cx.update(|window, cx| drop(window.draw(cx)));

        assert_eq!(page_scroll.offset().y, px(-15.0));

        // The sidebar's scrollbar overlay moves together with the sidebar inside the page
        let overlay_after_page_scroll = cx
            .debug_bounds("scrollbar-overlay")
            .expect("scrollbar overlay should exist");
        assert_eq!(overlay_after_page_scroll.origin, point(px(0.0), px(-15.0)));
    }

    #[test]
    fn ring_catalog_is_categorized_and_excludes_invalid_actions() {
        let sections = ring_catalog();
        assert!(
            sections
                .iter()
                .any(|(category, _)| *category == Category::Navigation)
        );
        let actions = sections
            .into_iter()
            .flat_map(|(_, actions)| actions)
            .collect::<Vec<_>>();
        assert!(actions.contains(&Action::MissionControl));
        assert!(!actions.contains(&Action::None));
        assert!(!actions.contains(&Action::ShowActionsRing));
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

    /// The ring commits custom shortcuts from its pinned shortcut editor, so
    /// the Power User text fields never build one.
    #[test]
    fn power_user_action_leaves_custom_shortcuts_to_the_shortcut_editor() {
        assert_eq!(
            power_user_action(PowerUserKind::CustomShortcut, "Ctrl+Alt+T".to_string()),
            None
        );
    }
}
