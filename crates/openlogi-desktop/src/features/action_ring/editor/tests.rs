use gpui::{Render, ScrollDelta, ScrollEvent, ScrollHandle, TestAppContext, Window, point, px};

use gpui_kit::test::TestQueryExt as _;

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

fn selected_rows(cx: &mut gpui::VisualTestContext) -> Vec<String> {
    cx.update(|window, _| {
        window
            .find_all_by_role(Role::MenuItem)
            .into_iter()
            .filter(|row| row.selected() == Some(true))
            .map(|row| row.label().unwrap().to_owned())
            .collect()
    })
}

fn scroll_to_row(
    cx: &mut gpui::VisualTestContext,
    scroll: &ScrollHandle,
    label: &str,
) -> gpui::Bounds<gpui::Pixels> {
    let bounds = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window
                .find_all_by_role(Role::MenuItem)
                .into_iter()
                .find(|row| row.label() == Some(label))
                .unwrap()
                .bounds()
        })
    };
    let row = bounds(cx);
    let viewport = cx.debug_bounds("ring-action-library").unwrap();
    let offset = scroll.offset().y + viewport.center().y - row.center().y;
    scroll.set_offset(point(px(0.), offset.round()));
    let row = bounds(cx);
    assert!(
        viewport.contains(&row.center()),
        "{label} should be visible"
    );
    row
}

#[gpui::test]
fn selected_shortcut_expands_without_accepting_text(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let state = cx.new(|_| crate::state::tests::state_with_a_known_mouse());
        AppState::set_global(state, cx);
    });
    let (panel, cx) = cx.add_window_view(|_, cx| ActionRingPanel::new(cx));
    cx.simulate_resize(gpui::size(px(800.), px(900.)));
    cx.update(|window, _| window.activate_window());
    let library_scroll = cx.update(|_, cx| panel.read(cx).library_scroll.clone());
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert!(cx.debug_bounds("ring-shortcut-input").is_none());
    assert!(cx.debug_bounds("ring-add-shortcut").is_none());
    let scrolled = scroll_to_row(cx, &library_scroll, &tr!("action_ring.custom_shortcut"));
    cx.simulate_click(scrolled.center(), gpui::Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(
        selected_rows(cx),
        [tr!("action_ring.custom_shortcut").to_string()]
    );
    cx.update(|window, _| {
        assert!(
            window
                .find_all_by_role(Role::Button)
                .iter()
                .any(|button| button.label() == Some(tr!("action_ring.custom_shortcut").as_ref())),
            "the top ring slot must show the selected action before recording"
        );
    });
    assert_eq!(
        cx.update(|_, cx| AppState::try_read(cx)
            .unwrap()
            .current_action_ring_layout()
            .slots[&ActionRingSlot::Top]
            .action()
            .clone()),
        Action::UnboundCustomShortcut
    );
    for scale in openlogi_core::config::UiScale::ALL {
        cx.update(|window, cx| {
            theme::apply_scale(window, scale);
            window.draw(cx).clear(cx);
        });
        let input = cx.debug_bounds("ring-shortcut-input").unwrap();
        let row = cx.debug_bounds("ring-custom-shortcut").unwrap();
        assert_eq!(input.left(), row.left(), "{scale:?}");
        assert_eq!(input.size, row.size, "{scale:?}");
    }
    cx.update(|window, cx| {
        theme::apply_scale(window, openlogi_core::config::UiScale::Normal);
        window.draw(cx).clear(cx);
    });
    let input = cx.debug_bounds("ring-shortcut-input").unwrap();
    assert!(input.top() >= scrolled.bottom());
    assert!(cx.debug_bounds("ring-add-shortcut").is_none());
    cx.simulate_click(input.center(), gpui::Modifiers::default());
    cx.simulate_input("Ctrl+K");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let layout = AppState::try_read(cx).unwrap().current_action_ring_layout();
        assert_eq!(
            layout.slots[&ActionRingSlot::Top].action(),
            &Action::UnboundCustomShortcut
        );
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("Ctrl+J".into()));
        window.dispatch_action(Box::new(gpui_kit::component::input::Paste), cx);
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.update(|window, cx| {
        let layout = AppState::try_read(cx).unwrap().current_action_ring_layout();
        assert_eq!(
            layout.slots[&ActionRingSlot::Top].action(),
            &Action::UnboundCustomShortcut
        );
        assert!(
            window
                .find_all_by_role(Role::TextInput)
                .iter()
                .all(|node| !input.contains(&node.bounds().center()))
        );
    });

    cx.update(|window, cx| window.draw(cx).clear(cx));
    let copy_label = localized_action_label(&Action::Copy);
    let copy = scroll_to_row(cx, &library_scroll, &copy_label);
    cx.simulate_click(copy.center(), gpui::Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(selected_rows(cx), [copy_label.to_string()]);
    assert!(cx.debug_bounds("ring-shortcut-input").is_none());
}

#[gpui::test]
fn reopening_and_reselecting_a_shortcut_preserves_its_binding(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let state = cx.new(|_| crate::state::tests::state_with_a_known_mouse());
        AppState::set_global(state, cx);
    });
    for action in [
        Action::UnboundCustomShortcut,
        Action::CustomShortcut("Ctrl+K".parse().unwrap()),
        Action::OpenApplication(
            openlogi_core::binding::ApplicationTarget::new("/tmp", "My files").unwrap(),
        ),
        Action::TypeText("greeting".into()),
        #[cfg(target_os = "macos")]
        Action::RunAppleScript("beep".into()),
        Action::RunShellCommand("pwd".into()),
    ] {
        cx.update(|cx| commit_slot(ActionRingSlot::Top, Some(action.clone()), cx));
        let (panel, window) = cx.add_window_view(|_, cx| ActionRingPanel::new(cx));
        window.simulate_resize(gpui::size(px(800.), px(900.)));
        let scroll = window.update(|window, cx| {
            window.draw(cx).clear(cx);
            panel.read(cx).library_scroll.clone()
        });
        let label = localized_action_label(&ShortcutItem::for_action(&action).unwrap().template);
        let row = scroll_to_row(window, &scroll, &label);
        assert_eq!(selected_rows(window), [label.to_string()]);
        assert!(window.debug_bounds("ring-shortcut-input").is_some());
        window.simulate_click(row.center(), gpui::Modifiers::default());
        window.update(|_, cx| {
            let layout = AppState::try_read(cx).unwrap().current_action_ring_layout();
            assert_eq!(layout.slots[&ActionRingSlot::Top].action(), &action);
        });
    }
}

fn text_panel(cx: &mut TestAppContext) -> (&mut gpui::VisualTestContext, ScrollHandle) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        let state = cx.new(|_| crate::state::tests::state_with_a_known_mouse());
        AppState::set_global(state, cx);
    });
    let (panel, cx) = cx.add_window_view(|_, cx| ActionRingPanel::new(cx));
    cx.simulate_resize(gpui::size(px(800.), px(900.)));
    let scroll = cx.update(|window, cx| {
        window.activate_window();
        panel.read(cx).library_scroll.clone()
    });
    (cx, scroll)
}

fn click_control(cx: &mut gpui::VisualTestContext, selector: &'static str) {
    cx.update(|w, cx| w.draw(cx).clear(cx));
    let bounds = cx.debug_bounds(selector).unwrap();
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
}

#[gpui::test]
fn text_shortcuts_select_edit_cancel_and_save_in_place(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (cx, scroll) = text_panel(cx);
    let slot = |cx: &mut gpui::VisualTestContext| {
        cx.update(|_, cx| {
            AppState::try_read(cx)
                .unwrap()
                .current_action_ring_layout()
                .slots[&ActionRingSlot::Top]
                .action()
                .clone()
        })
    };
    for (template, text, saved) in [
        (
            Action::UnboundOpenApplication,
            "/tmp",
            Action::OpenApplication(
                openlogi_core::binding::ApplicationTarget::new("/tmp", "").unwrap(),
            ),
        ),
        (
            Action::UnboundTypeText,
            "hello",
            Action::TypeText("hello".into()),
        ),
        #[cfg(target_os = "macos")]
        (
            Action::UnboundRunAppleScript,
            "beep",
            Action::RunAppleScript("beep".into()),
        ),
        (
            Action::UnboundRunShellCommand,
            "pwd",
            Action::RunShellCommand("pwd".into()),
        ),
    ] {
        let label = localized_action_label(&template);
        let row = scroll_to_row(cx, &scroll, &label);
        cx.simulate_click(row.center(), gpui::Modifiers::default());
        cx.update(|w, cx| w.draw(cx).clear(cx));
        assert_eq!(selected_rows(cx), [label.to_string()]);
        assert_eq!(slot(cx), template);
        cx.update(|window, _| {
            let kind = ShortcutItem::for_action(&template).unwrap().text.unwrap();
            let hint = crate::features::keyboard::editors::text_editor_placeholder(kind);
            assert!(
                window
                    .find_all_by_role(Role::Label)
                    .iter()
                    .any(|node| node.label() == Some(hint.as_ref())),
                "the empty {label} field should show {hint}"
            );
            assert!(
                window
                    .find_all_by_role(Role::Button)
                    .iter()
                    .all(|b| b.label() != Some(tr!("common.add").as_ref()))
            );
        });
        click_control(cx, "ring-record-shortcut");
        cx.simulate_input(text);
        assert_eq!(
            slot(cx),
            template,
            "typing must not publish a partial action"
        );
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(slot(cx), saved);
        assert_eq!(
            ActionRingIcon::for_action(&template),
            ActionRingIcon::for_action(&saved)
        );
        cx.update(|window, cx| assert!(window.focused(cx).is_none()));
        click_control(cx, "ring-record-shortcut");
        cx.simulate_input("discard this");
        click_control(cx, "ring-cancel-recording");
        assert_eq!(slot(cx), saved);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert!(
                window
                    .find_all_by_role(Role::Label)
                    .iter()
                    .any(|node| node.label() == Some(text))
            );
        });
    }
}

#[gpui::test]
fn switching_slots_discards_the_text_draft(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (cx, scroll) = text_panel(cx);
    let top = Action::TypeText("top".into());
    let right = Action::TypeText("right".into());
    cx.update(|_, cx| {
        commit_slot(ActionRingSlot::Top, Some(top.clone()), cx);
        commit_slot(ActionRingSlot::Right, Some(right.clone()), cx);
    });
    scroll_to_row(
        cx,
        &scroll,
        &localized_action_label(&Action::UnboundTypeText),
    );
    click_control(cx, "ring-record-shortcut");
    cx.simulate_input("draft");
    let right_button = cx.update(|window, _| {
        window
            .find_all_by_role(Role::Button)
            .into_iter()
            .find(|button| button.label() == Some(localized_action_label(&right).as_ref()))
            .unwrap()
            .bounds()
    });
    cx.simulate_click(right_button.center(), gpui::Modifiers::default());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert!(
            window
                .find_all_by_role(Role::Label)
                .iter()
                .any(|label| label.label() == Some("right"))
        );
        let layout = AppState::try_read(cx).unwrap().current_action_ring_layout();
        assert_eq!(layout.slots[&ActionRingSlot::Top].action(), &top);
        assert_eq!(layout.slots[&ActionRingSlot::Right].action(), &right);
    });
    assert!(cx.debug_bounds("ring-cancel-recording").is_none());
}

#[test]
fn ring_catalog_is_categorized_and_excludes_invalid_actions() {
    let sections: Vec<_> = ring_catalog().collect();
    assert!(
        sections
            .iter()
            .any(|(category, _)| *category == Category::Navigation)
    );
    let actions = sections
        .into_iter()
        .flat_map(|(_, actions)| actions.iter().cloned())
        .collect::<Vec<_>>();
    assert!(actions.contains(&Action::MissionControl));
    assert!(!actions.contains(&Action::None));
    assert!(!actions.contains(&Action::ShowActionsRing));
}

fn text_action(template: &Action, text: &str) -> Option<Action> {
    ShortcutItem::for_action(template)?.apply_text(text.to_owned(), template)
}

#[test]
fn power_user_action_builds_the_matching_variant() {
    assert_eq!(
        text_action(&Action::UnboundTypeText, "hello"),
        Some(Action::TypeText("hello".to_string()))
    );
    #[cfg(target_os = "macos")]
    assert_eq!(
        text_action(&Action::UnboundRunAppleScript, "beep"),
        Some(Action::RunAppleScript("beep".to_string()))
    );
    assert_eq!(
        text_action(&Action::UnboundRunShellCommand, "echo hi"),
        Some(Action::RunShellCommand("echo hi".to_string()))
    );
}

#[test]
fn empty_text_keeps_the_slot_and_workflows_have_no_inline_editor() {
    assert_eq!(
        text_action(&Action::UnboundTypeText, ""),
        Some(Action::UnboundTypeText)
    );
    assert_eq!(
        text_action(&Action::Workflow(Vec::new()), "irrelevant"),
        None
    );
}
