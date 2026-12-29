//! Categorized action, shortcut, path, and icon editor for one ring slot.

use std::rc::Rc;

use gpui::{
    Entity, InteractiveElement, IntoElement, ParentElement, ScrollHandle,
    StatefulInteractiveElement as _, Styled, div, prelude::FluentBuilder as _, px,
};
use gpui_kit::base::{InteractiveElementExt as _, ScrollBounce};
use gpui_kit::component::{
    Icon, Selectable as _, button::Button, h_flex, input::InputState,
    scroll::ScrollableElement as _, v_flex,
};
use openlogi_core::binding::{
    Action, ActionRingEntry, ActionRingIcon, ActionRingSlot, KeyCombo, RingAction,
};

use super::action_icons::action_icon_path;
use crate::features::binding_editor::{
    ActionOffer, PickFn, WorkflowScope, action_rows_with, add_field_editor, application_editor,
    editor_section, workflow_button,
};
use crate::features::keyboard::editors::{
    PowerUserKind, TextEditorKind, keep_application_name, text_editor_seed,
};
use crate::state::AppState;
use crate::ui::action::localized_action_label;
use crate::ui::components::{LIST_FADE_H, list_fade};
use crate::ui::theme::{Palette, Typography as _};

type ValidationFn = Rc<dyn Fn(Option<PowerUserKind>, &mut gpui::App)>;

/// Retained inputs and callbacks for the slot's parameterized actions.
pub(super) struct PowerUserInputs {
    pub(super) type_text: Entity<InputState>,
    pub(super) applescript: Entity<InputState>,
    pub(super) shell_command: Entity<InputState>,
    pub(super) invalid: Option<PowerUserKind>,
    pub(super) on_validation: ValidationFn,
}

impl PowerUserInputs {
    fn on_invalid(&self, kind: PowerUserKind) -> Rc<dyn Fn(&mut gpui::App)> {
        let on_validation = self.on_validation.clone();
        Rc::new(move |cx| on_validation(Some(kind), cx))
    }

    fn on_pick(&self, slot: ActionRingSlot) -> PickFn {
        let on_validation = self.on_validation.clone();
        Rc::new(move |action, _, cx| {
            on_validation(None, cx);
            commit_action(slot, action, cx);
        })
    }
}

pub(super) fn action_library(
    slot: ActionRingSlot,
    current: Option<&ActionRingEntry>,
    application_input: &Entity<InputState>,
    shortcut_input: &Entity<InputState>,
    power_user: &PowerUserInputs,
    library_scroll: &ScrollHandle,
    pal: Palette,
) -> impl IntoElement {
    let current_action = current.map(ActionRingEntry::action).cloned();

    v_flex()
        .debug_selector(|| "ring-slot-editor".into())
        .flex_1()
        .min_w(px(280.0))
        .max_w(px(320.0))
        .h(px(420.0))
        .overflow_hidden()
        .rounded(pal.card_radius)
        .border_1()
        .border_color(pal.border)
        .bg(pal.panel)
        .child(slot_header(slot, current_action.as_ref(), pal))
        .child(action_rows_scroller(
            v_flex()
                .p_1p5()
                .pb(px(LIST_FADE_H))
                .when_some(current_action.as_ref(), |library, action| {
                    library.child(icon_editor(
                        slot,
                        action,
                        current.and_then(ActionRingEntry::custom_icon),
                        pal,
                    ))
                })
                .child(application_editor(
                    "ring",
                    application_input,
                    power_user.invalid == Some(PowerUserKind::OpenApplication),
                    power_user.on_invalid(PowerUserKind::OpenApplication),
                    &pick_application(current_action.as_ref(), power_user.on_pick(slot)),
                    pal,
                ))
                .children(
                    [
                        (TextEditorKind::TypeText, &power_user.type_text),
                        (TextEditorKind::RunAppleScript, &power_user.applescript),
                        (TextEditorKind::RunShellCommand, &power_user.shell_command),
                    ]
                    .into_iter()
                    .filter(|(kind, _)| kind.power_user_kind().is_available())
                    .map(|(kind, input)| {
                        text_action_editor(
                            slot,
                            current_action.as_ref(),
                            kind,
                            input,
                            power_user,
                            pal,
                        )
                    }),
                )
                .child(workflow_button(
                    current_action.as_ref(),
                    &power_user.on_pick(slot),
                    WorkflowScope::Ring,
                ))
                .children(action_sections(slot, current_action.as_ref(), pal)),
            library_scroll,
            pal,
        ))
        // Pinned below the scrolling library so the field and its Add button
        // are never cut off by the card's height cap.
        .child(
            div()
                .flex_none()
                .border_t_1()
                .border_color(pal.border)
                .px_1p5()
                .pb_2()
                .child(shortcut_editor(
                    slot,
                    current_action.as_ref(),
                    shortcut_input,
                    power_user,
                    pal,
                )),
        )
}

fn slot_header(slot: ActionRingSlot, current: Option<&Action>, pal: Palette) -> impl IntoElement {
    let current_label =
        current.map_or_else(|| tr!("action_ring.empty_slot"), localized_action_label);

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
                        .on_click(move |_, _, cx| commit_slot(slot, None, cx)),
                ),
        )
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(current_label),
        )
        .when_some(current.and_then(unlabelled_payload), |header, payload| {
            header.child(
                div()
                    .debug_selector(|| "ring-slot-payload".into())
                    .w_full()
                    .truncate()
                    .text_caption()
                    .child(payload),
            )
        })
}

/// The script or command behind an action whose label names only its kind, on
/// one line. Every other action's label already says what it does.
fn unlabelled_payload(action: &Action) -> Option<gpui::SharedString> {
    match action {
        Action::RunAppleScript(text) | Action::RunShellCommand(text) => {
            Some(text.lines().collect::<Vec<_>>().join(" ").into())
        }
        _ => None,
    }
}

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
        // The tab page claims every scroll while it overflows, unless a scroll
        // area inside it claims the scroll too. A plain `overflow_y_scroll`
        // does not, so the list would never move.
        .child(ScrollBounce::new(
            "ring-action-library-scroll",
            scroll,
            div()
                .id("ring-action-library")
                .size_full()
                .track_scroll(scroll)
                .overflow_y_scroll()
                .lock_scroll_axis()
                .child(content),
        ))
        // Fade the cut-off bottom edge into the card so a partly visible row
        // reads as more content below rather than a clipped control.
        .child(list_fade(pal))
        .vertical_scrollbar(scroll)
}

fn icon_editor(
    slot: ActionRingSlot,
    action: &Action,
    current: Option<ActionRingIcon>,
    pal: Palette,
) -> impl IntoElement {
    let default_path = action_icon_path(action);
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
                    .iter()
                    .copied()
                    .enumerate()
                    .map(move |(index, icon)| {
                        icon_button(
                            ("ring-custom-icon", index),
                            icon.asset_path(),
                            rust_i18n::t!(icon.translation_key()),
                            current == Some(icon),
                            pal,
                        )
                        .debug_selector(move || format!("ring-custom-icon-{index}"))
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

/// Re-adding the slot's own path keeps the application's saved name.
fn pick_application(current: Option<&Action>, on_pick: PickFn) -> PickFn {
    let current = current.cloned();
    Rc::new(move |picked, window, cx| {
        on_pick(keep_application_name(current.clone(), picked), window, cx);
    })
}

fn shortcut_editor(
    slot: ActionRingSlot,
    current: Option<&Action>,
    input: &Entity<InputState>,
    inputs: &PowerUserInputs,
    pal: Palette,
) -> impl IntoElement {
    let on_pick = inputs.on_pick(slot);
    let on_invalid = inputs.on_invalid(PowerUserKind::CustomShortcut);
    let current = current.cloned();
    div()
        .debug_selector(|| "ring-custom-shortcut".into())
        .child(add_field_editor(
            "ring",
            "shortcut",
            tr!("action_ring.custom_shortcut"),
            input,
            inputs.invalid == Some(PowerUserKind::CustomShortcut),
            move |text, window, cx| {
                let action = submitted_action(
                    current.as_ref(),
                    PowerUserKind::CustomShortcut,
                    text,
                    |text| text.parse::<KeyCombo>().ok().map(Action::CustomShortcut),
                );
                match action {
                    Some(action) => on_pick(action, window, cx),
                    None => on_invalid(cx),
                }
            },
            pal,
        ))
}

fn text_action_editor(
    slot: ActionRingSlot,
    current: Option<&Action>,
    kind: TextEditorKind,
    input: &Entity<InputState>,
    inputs: &PowerUserInputs,
    pal: Palette,
) -> impl IntoElement {
    let on_pick = inputs.on_pick(slot);
    let on_invalid = inputs.on_invalid(kind.power_user_kind());
    let current = current.cloned();
    let field = match kind {
        TextEditorKind::TypeText => "text",
        TextEditorKind::RunAppleScript => "applescript",
        TextEditorKind::RunShellCommand => "command",
    };
    add_field_editor(
        "ring",
        field,
        tr!(kind.power_user_kind().heading_key()),
        input,
        inputs.invalid == Some(kind.power_user_kind()),
        move |text, window, cx| {
            let action = submitted_action(current.as_ref(), kind.power_user_kind(), text, |text| {
                kind.parse(text)
            });
            match action {
                Some(action) => on_pick(action, window, cx),
                None => on_invalid(cx),
            }
        },
        pal,
    )
}

/// The action a slot field's Add button commits. An unedited field keeps the
/// slot's action as it is, because the single-line text cannot carry all of it:
/// the input drops a script's line breaks, and a shortcut shows its label.
fn submitted_action(
    current: Option<&Action>,
    kind: PowerUserKind,
    text: String,
    parse: impl FnOnce(String) -> Option<Action>,
) -> Option<Action> {
    let seed = text_editor_seed(current, kind).replace(['\n', '\r'], "");
    if !seed.is_empty() && seed == text {
        return current.cloned();
    }
    parse(text)
}

fn action_sections(slot: ActionRingSlot, current: Option<&Action>, pal: Palette) -> Vec<gpui::Div> {
    let hidden = Action::catalog()
        .into_iter()
        .filter(|action| RingAction::new(action.clone()).is_err())
        .collect::<Vec<_>>();
    let on_pick: PickFn = Rc::new(move |action, _, cx| commit_action(slot, action, cx));
    action_rows_with(
        "ring-action",
        current,
        "",
        ActionOffer {
            hidden: &hidden,
            icon: Some(action_icon_path),
            ..ActionOffer::default()
        },
        &on_pick,
        pal,
    )
}

fn commit_action(slot: ActionRingSlot, action: Action, cx: &mut gpui::App) {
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
    use crate::ui::theme;

    use gpui::{
        AppContext as _, Context, Render, ScrollDelta, ScrollEvent, ScrollHandle, TestAppContext,
        Window, point, px,
    };

    use openlogi_core::binding::ApplicationTarget;

    use super::*;

    /// Edits a slot that holds an action so the icon grid is shown too.
    struct SlotEditorView {
        application: Entity<InputState>,
        shortcut: Entity<InputState>,
        power_user: PowerUserInputs,
        library_scroll: ScrollHandle,
    }

    impl Render for SlotEditorView {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let cut = RingAction::new(Action::Cut).expect("Cut is a ring action");
            h_flex().w(px(640.0)).items_start().child(action_library(
                ActionRingSlot::Top,
                Some(&ActionRingEntry::new(cut)),
                &self.application,
                &self.shortcut,
                &self.power_user,
                &self.library_scroll,
                theme::palette(cx),
            ))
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

        cx.simulate_event(ScrollEvent {
            position: point(px(80.0), px(50.0)),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-20.0))),
            ..Default::default()
        });
        cx.run_until_parked();
        cx.update(|window, cx| drop(window.draw(cx)));

        assert_eq!(sidebar_scroll.offset().y, px(-20.0));
        assert_eq!(page_scroll.offset().y, px(0.0));

        let overlay_after_sidebar_scroll = cx
            .debug_bounds("scrollbar-overlay")
            .expect("scrollbar overlay should exist");
        assert_eq!(overlay_after_sidebar_scroll.origin, point(px(0.0), px(0.0)));
        assert_eq!(
            overlay_after_sidebar_scroll.size,
            gpui::size(px(160.0), px(100.0))
        );

        // Near the bottom of the scrollbar track.
        cx.simulate_click(point(px(155.0), px(80.0)), gpui::Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| drop(window.draw(cx)));

        assert!(sidebar_scroll.offset().y < px(-20.0));
        assert_eq!(page_scroll.offset().y, px(0.0));

        // Outside the sidebar, so the outer page scrolls.
        cx.simulate_event(ScrollEvent {
            position: point(px(10.0), px(110.0)),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-15.0))),
            ..Default::default()
        });
        cx.run_until_parked();
        cx.update(|window, cx| drop(window.draw(cx)));

        assert_eq!(page_scroll.offset().y, px(-15.0));

        let overlay_after_page_scroll = cx
            .debug_bounds("scrollbar-overlay")
            .expect("scrollbar overlay should exist");
        assert_eq!(overlay_after_page_scroll.origin, point(px(0.0), px(-15.0)));
    }

    /// The page scrolls the way a detail tab does.
    struct TabPageView {
        list_scroll: ScrollHandle,
    }

    impl Render for TabPageView {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().w(px(160.0)).h(px(120.0)).child(
                v_flex()
                    .size_full()
                    .overflow_y_scrollbar()
                    .child(
                        v_flex()
                            .debug_selector(|| "tab-page-list".into())
                            .flex_none()
                            .w(px(160.0))
                            .h(px(100.0))
                            .child(action_rows_scroller(
                                div().h(px(240.0)),
                                &self.list_scroll,
                                theme::palette(cx),
                            )),
                    )
                    .child(div().flex_none().h(px(200.0))),
            )
        }
    }

    #[gpui::test]
    fn the_list_scrolls_while_the_tab_page_overflows(cx: &mut TestAppContext) {
        let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
        cx.update(gpui_kit::init);
        let list_scroll = ScrollHandle::new();
        let (_, cx) = cx.add_window_view({
            let list_scroll = list_scroll.clone();
            move |_, _| TabPageView { list_scroll }
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let before = cx.debug_bounds("tab-page-list").expect("the list renders");

        cx.simulate_event(ScrollEvent {
            position: point(px(80.0), px(50.0)),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-20.0))),
            ..Default::default()
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        assert_eq!(list_scroll.offset().y, px(-20.0), "the list scrolls");
        assert_eq!(
            cx.debug_bounds("tab-page-list"),
            Some(before),
            "the page stays put"
        );
    }

    #[gpui::test]
    fn custom_shortcut_stays_inside_the_slot_editor(cx: &mut TestAppContext) {
        let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
        cx.update(gpui_kit::init);
        let library_scroll = ScrollHandle::new();
        let (_, cx) = cx.add_window_view({
            let library_scroll = library_scroll.clone();
            move |window, cx| {
                let mut input = || cx.new(|cx| InputState::new(window, cx));
                SlotEditorView {
                    application: input(),
                    shortcut: input(),
                    power_user: PowerUserInputs {
                        type_text: input(),
                        applescript: input(),
                        shell_command: input(),
                        invalid: None,
                        on_validation: Rc::new(|_, _| {}),
                    },
                    library_scroll,
                }
            }
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));

        assert!(cx.debug_bounds("ring-action-MissionControl").is_some());
        assert!(cx.debug_bounds("ring-action-None").is_none());
        assert!(cx.debug_bounds("ring-action-ShowActionsRing").is_none());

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
    fn power_user_action_builds_the_matching_variant() {
        assert_eq!(
            TextEditorKind::TypeText.parse("hello".to_string()),
            Some(Action::TypeText("hello".to_string()))
        );
        assert_eq!(
            TextEditorKind::RunAppleScript.parse("beep".to_string()),
            Some(Action::RunAppleScript("beep".to_string()))
        );
        assert_eq!(
            TextEditorKind::RunShellCommand.parse("echo hi".to_string()),
            Some(Action::RunShellCommand("echo hi".to_string()))
        );
    }

    #[test]
    fn text_action_rejects_empty_text_and_blank_commands() {
        assert_eq!(
            TextEditorKind::RunShellCommand.parse(" \t ".to_string()),
            None
        );
        assert_eq!(TextEditorKind::TypeText.parse(String::new()), None);
        assert_eq!(
            TextEditorKind::TypeText.parse("  ".to_string()),
            Some(Action::TypeText("  ".to_string()))
        );
    }

    #[test]
    fn resubmitting_an_unedited_field_keeps_what_the_field_cannot_show() {
        let script = Action::RunShellCommand("cd /tmp\nls".to_string());
        let submit = |text: &str| {
            submitted_action(
                Some(&script),
                PowerUserKind::RunShellCommand,
                text.to_string(),
                |text| TextEditorKind::RunShellCommand.parse(text),
            )
        };
        assert_eq!(submit("cd /tmpls"), Some(script.clone()));
        assert_eq!(
            submit("pwd"),
            Some(Action::RunShellCommand("pwd".to_string()))
        );
        assert_eq!(submit(""), None);
    }

    #[gpui::test]
    fn resubmitting_an_application_path_keeps_its_saved_name(cx: &mut TestAppContext) {
        let target = |path, name| {
            Action::OpenApplication(ApplicationTarget::new(path, name).expect("a valid target"))
        };
        let named = target("/Applications/Kitty.app", "Terminal");
        let picked = Rc::new(std::cell::RefCell::new(Vec::new()));
        let on_pick = pick_application(Some(&named), {
            let picked = picked.clone();
            Rc::new(move |action, _, _| picked.borrow_mut().push(action))
        });
        let other = target("/Applications/Safari.app", "");
        cx.add_empty_window().update(|window, cx| {
            on_pick(target("/Applications/Kitty.app", ""), window, cx);
            on_pick(other.clone(), window, cx);
        });
        assert_eq!(*picked.borrow(), [named, other]);
    }
}
