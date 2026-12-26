//! Editor for one ring slot: what it does now, and what it can do instead.

use std::rc::Rc;

use gpui::{
    App, Axis, Entity, InteractiveElement, IntoElement, ParentElement, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled, div, linear_color_stop, linear_gradient,
    prelude::FluentBuilder as _, px, rems,
};
use gpui_kit::component::{
    Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::InputState,
    popover::Popover,
    scroll::{ScrollableElement as _, ScrollableMask},
    v_flex,
};
use openlogi_core::binding::{Action, ActionRingEntry, ActionRingIcon, ActionRingSlot, RingAction};

use super::action_icons::action_icon_path;
use crate::features::binding_editor::{
    ActionOffer, FieldSpec, PickFn, ShortcutField, action_rows_with, add_field_editor,
    application_editor, compact_panel, editor_section,
};
use crate::features::keyboard::editors::{PowerUserKind, text_editor_placeholder};
use crate::state::AppState;
use crate::ui::action::localized_action_label;
use crate::ui::components::control_input;
use crate::ui::section::section_label;
use crate::ui::theme::{Palette, Typography as _};

/// Height of the fade over the library's bottom edge. The library ends with
/// as much padding, so its last row can scroll clear of the fade.
const LIBRARY_FADE_H: f32 = 24.;

/// Icons per row of the icon picker.
const ICON_COLUMNS: usize = 8;

/// The three single-field Power User inputs the ring's slot editor exposes.
/// [`PowerUserKind::Workflow`] needs a multi-step list editor this panel
/// doesn't have yet, so it stays keyboard-only for now.
pub(super) struct PowerUserInputs {
    pub(super) type_text: Entity<InputState>,
    pub(super) applescript: Entity<InputState>,
    pub(super) shell_command: Entity<InputState>,
}

/// Runs when Add is pressed on a field that holds nothing to commit.
pub(super) type InvalidFn = Rc<dyn Fn(PowerUserKind, &mut App)>;

/// What the slot editor shows and edits.
pub(super) struct SlotEditor<'a> {
    pub slot: ActionRingSlot,
    pub entry: Option<&'a ActionRingEntry>,
    pub shortcut: ShortcutField,
    pub search: &'a Entity<InputState>,
    pub application: &'a Entity<InputState>,
    pub power_user: &'a PowerUserInputs,
    /// The field whose last Add had nothing to commit.
    pub invalid: Option<PowerUserKind>,
    pub on_invalid: InvalidFn,
    pub library_scroll: &'a ScrollHandle,
    pub pal: Palette,
}

impl SlotEditor<'_> {
    /// The card: the slot's action, the shortcut that can replace it, and the
    /// library of everything else. Only the library scrolls.
    pub(super) fn render(self, cx: &App) -> impl IntoElement + use<> {
        let pal = self.pal;
        let library = action_library(&self, cx);
        v_flex()
            .debug_selector(|| "ring-slot-editor".into())
            .flex_1()
            .min_w(rems(17.5))
            // Fixed, so a larger interface scale shortens the library, which
            // scrolls, instead of pushing the card past the window.
            .h(px(520.))
            .overflow_hidden()
            .rounded(pal.card_radius)
            .border_1()
            .border_color(pal.border)
            .bg(pal.panel)
            .child(slot_header(self.slot, self.entry, pal))
            .child(
                v_flex()
                    .debug_selector(|| "ring-custom-shortcut".into())
                    .flex_none()
                    .gap_1p5()
                    .p_4()
                    .border_t_1()
                    .border_color(pal.border)
                    .child(section_label(tr!("action_ring.custom_shortcut"), pal))
                    .child(self.shortcut),
            )
            .child(
                div()
                    .flex_none()
                    .px_4()
                    .pt_4()
                    .pb_2()
                    .border_t_1()
                    .border_color(pal.border)
                    .child(
                        control_input(self.search)
                            .cleanable(true)
                            .prefix(Icon::new(IconName::Search).text_color(pal.text_muted)),
                    ),
            )
            .child(action_rows_scroller(library, self.library_scroll, pal))
    }
}

/// The slot's icon, action and position, and the command that empties it.
fn slot_header(
    slot: ActionRingSlot,
    entry: Option<&ActionRingEntry>,
    pal: Palette,
) -> impl IntoElement + use<> {
    let title = entry
        .map(ActionRingEntry::action)
        .map_or_else(|| tr!("action_ring.empty_slot"), localized_action_label);
    h_flex()
        .flex_none()
        .gap_3()
        .p_4()
        .child(icon_picker(slot, entry, pal))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(div().truncate().text_subheading().child(title))
                .child(
                    div()
                        .truncate()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(slot_title(slot)),
                ),
        )
        .child(
            Button::new("ring-clear-slot")
                .ghost()
                .small()
                .icon(IconName::Delete)
                .tooltip(tr!("action_ring.clear_slot"))
                .disabled(entry.is_none())
                .on_click(move |_, _, cx| commit_slot(slot, None, cx)),
        )
}

/// The slot's icon, which opens the choice of another one.
fn icon_picker(
    slot: ActionRingSlot,
    entry: Option<&ActionRingEntry>,
    pal: Palette,
) -> impl IntoElement + use<> {
    let trigger = Button::new("ring-slot-icon")
        .debug_selector(|| "ring-slot-icon".into())
        .size(rems(2.5))
        .rounded(pal.control_radius);
    let Some(entry) = entry else {
        return trigger
            .icon(Icon::new(IconName::Plus).text_color(pal.text_muted))
            .disabled(true)
            .into_any_element();
    };
    let default_path = action_icon_path(entry.action());
    let current = entry.custom_icon();
    Popover::new("ring-slot-icon-popover")
        .appearance(false)
        .trigger(
            trigger
                .icon(
                    Icon::empty()
                        .path(current.map_or(default_path, ActionRingIcon::asset_path))
                        .size_5()
                        .text_color(pal.text_primary),
                )
                .tooltip(tr!("action_ring.icon")),
        )
        .content(move |_, _, cx| {
            let popover = cx.entity().downgrade();
            let choices = std::iter::once(None).chain(ActionRingIcon::ALL.into_iter().map(Some));
            let buttons: Vec<Button> = choices
                .enumerate()
                .map(|(index, icon)| {
                    let popover = popover.clone();
                    let (path, label) = icon.map_or_else(
                        || (default_path, tr!("action_ring.use_action_icon")),
                        |icon| {
                            let label = rust_i18n::t!(icon.translation_key());
                            (icon.asset_path(), SharedString::from(label.into_owned()))
                        },
                    );
                    Button::new(("ring-icon", index))
                        .ghost()
                        .size(rems(2.))
                        .selected(current == icon)
                        .icon(Icon::empty().path(path).text_color(pal.text_primary))
                        .tooltip(label)
                        .on_click(move |_, window, cx| {
                            commit_icon(slot, icon, cx);
                            popover
                                .update(cx, |popover, cx| popover.dismiss(window, cx))
                                .ok();
                        })
                })
                .collect();
            let mut rows: Vec<Vec<Button>> = Vec::new();
            for button in buttons {
                match rows.last_mut() {
                    Some(row) if row.len() < ICON_COLUMNS => row.push(button),
                    _ => rows.push(vec![button]),
                }
            }
            compact_panel(pal)
                .debug_selector(|| "ring-icon-grid".into())
                .gap_0p5()
                .children(rows.into_iter().map(|row| h_flex().gap_0p5().children(row)))
        })
        .into_any_element()
}

/// The ring position being edited.
fn slot_title(slot: ActionRingSlot) -> SharedString {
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

/// The catalog actions the search matches, then the custom actions. A search
/// hides the custom actions, which have no name to match.
fn action_library(editor: &SlotEditor<'_>, cx: &App) -> impl IntoElement + use<> {
    let pal = editor.pal;
    let slot = editor.slot;
    let query = editor.search.read(cx).value();
    let on_pick: PickFn = Rc::new(move |action, _, cx| commit_action(slot, action, cx));
    let hidden = actions_a_ring_cannot_hold();
    let rows = action_rows_with(
        "ring-action",
        editor.entry.map(ActionRingEntry::action),
        &query,
        ActionOffer {
            extra: &[],
            hidden: &hidden,
        },
        &on_pick,
        pal,
    );
    let searching = !query.trim().is_empty();
    v_flex()
        .px_2()
        .pb(px(LIBRARY_FADE_H))
        .when(rows.is_empty(), |library| {
            library.child(
                div()
                    .px_2()
                    .py_3()
                    .text_body()
                    .text_color(pal.text_muted)
                    .child(tr!("actions.no_actions_found")),
            )
        })
        .children(rows)
        .when(!searching, |library| {
            library
                .child(editor_section(tr!("common.custom"), pal))
                .child(custom_actions(editor, &on_pick))
        })
}

/// The actions entered as text, each its own field.
fn custom_actions(editor: &SlotEditor<'_>, on_pick: &PickFn) -> impl IntoElement + use<> {
    let pal = editor.pal;
    let invalid = editor.invalid;
    let on_invalid = editor.on_invalid.clone();
    v_flex()
        .px_2()
        .pt_1()
        .gap_4()
        .child(application_editor(
            "ring",
            editor.application,
            invalid == Some(PowerUserKind::OpenApplication),
            Rc::new({
                let on_invalid = on_invalid.clone();
                move |cx| on_invalid(PowerUserKind::OpenApplication, cx)
            }),
            on_pick,
            pal,
        ))
        .children(text_fields(editor.power_user).map(|(kind, field, input)| {
            let on_pick = on_pick.clone();
            let on_invalid = on_invalid.clone();
            add_field_editor(
                FieldSpec {
                    id_prefix: "ring",
                    field,
                    label: tr!(kind.heading_key()),
                    placeholder: text_editor_placeholder(kind),
                },
                input,
                invalid == Some(kind),
                move |text, window, cx| match power_user_action(kind, text) {
                    Some(action) => on_pick(action, window, cx),
                    None => on_invalid(kind, cx),
                },
                pal,
            )
        }))
}

/// The Power User actions one text field can hold.
fn text_fields(
    inputs: &PowerUserInputs,
) -> impl Iterator<Item = (PowerUserKind, &'static str, &Entity<InputState>)> {
    [
        (PowerUserKind::TypeText, "type-text", &inputs.type_text),
        (
            PowerUserKind::RunAppleScript,
            "applescript",
            &inputs.applescript,
        ),
        (
            PowerUserKind::RunShellCommand,
            "command",
            &inputs.shell_command,
        ),
    ]
    .into_iter()
    // RunAppleScript has no execution path outside macOS
    // (`openlogi-inject`'s Linux/Windows backends only log a warning and do
    // nothing) — hide the editor there instead of letting a binding be saved
    // that silently never fires.
    .filter(|(kind, ..)| cfg!(target_os = "macos") || *kind != PowerUserKind::RunAppleScript)
}

fn action_rows_scroller(
    content: impl IntoElement,
    scroll: &ScrollHandle,
    pal: Palette,
) -> gpui::Div {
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
        // The page scrolls too, and takes the wheel before this list would: the
        // mask claims it for the list until the list reaches its edge.
        .child(ScrollableMask::new(Axis::Vertical, scroll))
        .vertical_scrollbar(scroll)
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

/// The catalog actions [`RingAction`] rejects.
fn actions_a_ring_cannot_hold() -> Vec<Action> {
    Action::catalog()
        .into_iter()
        .filter(|action| RingAction::new(action.clone()).is_err())
        .collect()
}

pub(super) fn commit_action(slot: ActionRingSlot, action: Action, cx: &mut gpui::App) {
    let Ok(action) = RingAction::new(action) else {
        return;
    };
    commit_slot(slot, Some(action), cx);
}

fn commit_slot(slot: ActionRingSlot, action: Option<RingAction>, cx: &mut gpui::App) {
    AppState::apply(cx, |state| state.commit_action_ring_slot(slot, action));
}

fn commit_icon(slot: ActionRingSlot, icon: Option<ActionRingIcon>, cx: &mut gpui::App) {
    AppState::apply(cx, |state| state.commit_action_ring_icon(slot, icon));
}

#[cfg(test)]
mod tests {
    use gpui::{
        AppContext as _, Context, Render, ScrollDelta, ScrollEvent, ScrollHandle, TestAppContext,
        Window, point, px,
    };

    use super::*;
    use crate::features::binding_editor::ShortcutFieldState;
    use crate::ui::theme;

    /// The slot editor as the panel lays it out, editing a slot that holds an
    /// action so the icon grid is shown too.
    struct SlotEditorView {
        application: Entity<InputState>,
        shortcut: Entity<ShortcutFieldState>,
        search: Entity<InputState>,
        power_user: PowerUserInputs,
        library_scroll: ScrollHandle,
    }

    impl Render for SlotEditorView {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let cut = RingAction::new(Action::Cut).expect("Cut is a ring action");
            let entry = ActionRingEntry::new(cut);
            let editor = SlotEditor {
                slot: ActionRingSlot::Top,
                entry: Some(&entry),
                shortcut: ShortcutField::new("ring", &self.shortcut, |_, _, _| {}),
                search: &self.search,
                application: &self.application,
                power_user: &self.power_user,
                invalid: None,
                on_invalid: Rc::new(|_, _| {}),
                library_scroll: &self.library_scroll,
                pal: theme::palette(cx),
            };
            h_flex().w(px(640.0)).items_start().child(editor.render(cx))
        }
    }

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

    /// The library inside a page that scrolls the way a detail tab's body does.
    struct TabBodyView {
        library_scroll: ScrollHandle,
    }

    impl Render for TabBodyView {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().w(px(160.0)).h(px(120.0)).child(
                v_flex()
                    .size_full()
                    .overflow_y_scrollbar()
                    .id("tab-body")
                    .child(
                        v_flex()
                            .debug_selector(|| "library-card".into())
                            .flex_none()
                            .h(px(100.0))
                            .child(action_rows_scroller(
                                div().h(px(240.0)),
                                &self.library_scroll,
                                theme::palette(cx),
                            )),
                    )
                    .child(div().flex_none().h(px(200.0))),
            )
        }
    }

    /// The wheel over the library scrolls the library, not the detail tab
    /// around it, in pixels from a trackpad and in lines from a mouse.
    #[gpui::test]
    fn the_wheel_over_the_library_scrolls_it_inside_a_detail_tab(cx: &mut TestAppContext) {
        let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
        cx.update(gpui_kit::init);
        let library_scroll = ScrollHandle::new();
        let (_, cx) = cx.add_window_view({
            let library_scroll = library_scroll.clone();
            move |_, _| TabBodyView { library_scroll }
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let card = cx.debug_bounds("library-card").expect("the card renders");

        for delta in [
            ScrollDelta::Pixels(point(px(0.0), px(-20.0))),
            ScrollDelta::Lines(point(0.0, -1.0)),
        ] {
            let before = library_scroll.offset().y;
            cx.simulate_event(ScrollEvent {
                position: card.center(),
                delta,
                ..Default::default()
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            assert!(
                library_scroll.offset().y < before,
                "{delta:?} scrolls the library"
            );
            assert_eq!(
                cx.debug_bounds("library-card"),
                Some(card),
                "{delta:?} leaves the page where it was"
            );
        }
    }

    #[gpui::test]
    fn custom_shortcut_stays_inside_the_slot_editor(cx: &mut TestAppContext) {
        let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
        cx.update(gpui_kit::init);
        let library_scroll = ScrollHandle::new();
        let (_, cx) = cx.add_window_view({
            let library_scroll = library_scroll.clone();
            move |window, cx| {
                let shortcut = cx.new(|cx| ShortcutFieldState::new(window, cx));
                let mut input = || cx.new(|cx| InputState::new(window, cx));
                SlotEditorView {
                    application: input(),
                    shortcut,
                    search: input(),
                    power_user: PowerUserInputs {
                        type_text: input(),
                        applescript: input(),
                        shell_command: input(),
                    },
                    library_scroll,
                }
            }
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let card = cx
            .debug_bounds("ring-slot-editor")
            .expect("the slot editor renders");
        let shortcut = cx
            .debug_bounds("ring-custom-shortcut")
            .expect("the custom shortcut editor renders");
        assert!(
            shortcut.top() >= card.top() && shortcut.bottom() <= card.bottom(),
            "custom shortcut {shortcut:?} is cut off by the slot editor {card:?}"
        );

        // Scrolling the library leaves the shortcut field where it was.
        cx.simulate_event(ScrollEvent {
            position: card.center(),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-200.0))),
            ..Default::default()
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(library_scroll.offset().y < px(0.0), "the library scrolls");
        assert_eq!(cx.debug_bounds("ring-custom-shortcut"), Some(shortcut));
    }

    #[test]
    fn a_ring_offers_every_catalog_action_but_the_ones_it_cannot_hold() {
        let hidden = actions_a_ring_cannot_hold();
        assert!(hidden.contains(&Action::ShowActionsRing));
        assert!(!hidden.contains(&Action::MissionControl));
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
