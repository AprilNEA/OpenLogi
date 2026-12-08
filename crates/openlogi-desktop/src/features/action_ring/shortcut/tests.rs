use super::*;
use gpui::{TestAppContext, VisualTestContext};
use gpui_kit::test::TestQueryExt as _;

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let bounds = cx
        .debug_bounds(selector)
        .expect("recording control is visible");
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
}

fn assert_focused_field(editor: &Entity<ShortcutEditor>, cx: &mut VisualTestContext) {
    let field = cx.debug_bounds("ring-shortcut-input").unwrap();
    cx.update(|window, cx| {
        let field = field.scale(window.scale_factor());
        let quads = window.painted_quads();
        let pal = theme::palette(cx);
        let focus = pal.ring;
        editor.update(cx, |editor, cx| {
            let mut field = editor.field(pal, window, cx);
            let mut reference = div().focus_ring(pal);
            assert_eq!(field.style().box_shadow, reference.style().box_shadow);
        });
        assert!(
            quads
                .iter()
                .any(|q| q.bounds == field && q.border_color == focus)
        );
    });
}

fn assert_display(cx: &mut VisualTestContext, expected: &str) {
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert!(
            window
                .find_all_by_role(Role::Label)
                .iter()
                .any(|node| node.label() == Some(expected))
        );
        assert!(window.find_all_by_role(Role::TextInput).is_empty());
    });
}

fn assert_top_slot(cx: &mut VisualTestContext, expected: &Action) {
    cx.update(|_, cx| {
        let layout = AppState::try_read(cx).unwrap().current_action_ring_layout();
        assert_eq!(layout.slots[&ActionRingSlot::Top].action(), expected);
    });
}

#[gpui::test]
fn editing_keeps_the_hint_text_size_and_inset(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    let (editor, cx) = cx.add_window_view(|_, cx| {
        let entry = ActionRingEntry::new(
            openlogi_core::binding::RingAction::new(Action::UnboundRunShellCommand).unwrap(),
        );
        ShortcutEditor::new(Scope::for_entry(ActionRingSlot::Top, Some(&entry), cx).unwrap())
    });
    cx.update(|window, _| window.activate_window());
    let hint = text_editor_placeholder(PowerUserKind::RunShellCommand);
    for scale in openlogi_core::config::UiScale::ALL {
        let idle = cx.update(|window, cx| {
            theme::apply_scale(window, scale);
            window.draw(cx).clear(cx);
            window
                .find_all_by_role(Role::Label)
                .into_iter()
                .find(|node| node.label() == Some(hint.as_ref()))
                .unwrap()
                .bounds()
        });
        click(cx, "ring-record-shortcut");
        cx.simulate_input(&hint);
        let editing = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let EditorState::EditingText { input, .. } = &editor.read(cx).state else {
                panic!("expected a focused text input")
            };
            input.read(cx).range_to_bounds(&(0..hint.len())).unwrap()
        });
        assert_focused_field(&editor, cx);
        assert!(
            (editing.size.width - idle.size.width).abs() <= gpui::px(1.),
            "{scale:?}: {idle:?} -> {editing:?}"
        );
        assert_eq!(editing.left(), idle.left(), "{scale:?}");
        click(cx, "ring-cancel-recording");
    }
}

#[gpui::test]
fn pencil_commits_only_the_current_recording(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (sender, mut commands) = tokio::sync::mpsc::unbounded_channel();
    cx.update(|cx| {
        gpui_kit::init(cx);
        let state = cx.new(|_| crate::state::tests::known_mouse_with_commands(sender));
        AppState::set_global(state, cx);
        super::super::editor::commit_slot(
            ActionRingSlot::Top,
            Some(Action::UnboundCustomShortcut),
            cx,
        );
    });
    assert!(matches!(commands.try_recv(), Ok(Command::ReloadConfig(_))));
    let (editor, cx) = cx.add_window_view(|_, cx| {
        let layout = AppState::try_read(cx).unwrap().current_action_ring_layout();
        let slot = ActionRingSlot::Top;
        let scope = Scope::for_entry(slot, layout.slots.get(&slot), cx).unwrap();
        ShortcutEditor::new(scope)
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let mut capture = || {
        let Command::RecordShortcut(reply) = commands.try_recv().expect("record RPC") else {
            panic!("pencil must start keyboard capture")
        };
        reply
    };
    assert_display(cx, &tr!("actions.unbound"));
    let field = cx.debug_bounds("ring-shortcut-input").unwrap();
    let pencil = cx.debug_bounds("ring-record-shortcut").unwrap();
    assert!(pencil.left() > field.center().x && pencil.right() < field.right());
    assert!(pencil.top() > field.top() && pencil.bottom() < field.bottom());
    click(cx, "ring-record-shortcut");
    let old = capture();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_focused_field(&editor, cx);
    assert_eq!(cx.debug_bounds("ring-shortcut-input"), Some(field));
    assert_eq!(cx.debug_bounds("ring-cancel-recording"), Some(pencil));
    cx.simulate_keystrokes("escape");
    assert!(!old.is_closed());
    click(cx, "ring-cancel-recording");
    assert_display(cx, &tr!("actions.unbound"));
    assert_top_slot(cx, &Action::UnboundCustomShortcut);
    click(cx, "ring-record-shortcut");
    let current = capture();
    cx.update(|window, cx| {
        assert!(window.is_window_active());
        assert!(editor.read(cx).state.focus().unwrap().is_focused(window));
    });
    // A queued text submission and a second start must leave this recording active.
    cx.update(|window, cx| {
        let stale = cx.new(|cx| InputState::new(window, cx));
        editor.update(cx, |editor, cx| {
            editor.transition(EditEvent::Submit(&stale), window, cx);
            editor.transition(EditEvent::Start, window, cx);
        });
    });
    assert_display(cx, &tr!("action_ring.recording_prompt"));
    cx.update(|window, cx| {
        assert!(window.painted_quads().iter().any(|q| {
            q.background == cx.theme().selection.into()
                && field
                    .scale(window.scale_factor())
                    .contains(&q.bounds.center())
        }));
    });
    assert!(old.send(Ok("F5".parse().unwrap())).is_err());
    current.send(Ok("right_option".parse().unwrap())).unwrap();
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert!(
            window.focused(cx).is_none(),
            "saving must end recording focus"
        );
        let buttons: Vec<_> = window
            .find_all_by_role(gpui::Role::Button)
            .into_iter()
            .filter(|button| field.contains(&button.bounds().center()))
            .collect();
        assert_eq!(buttons.len(), 1, "a saved shortcut shows only the pencil");
        assert_eq!(
            buttons[0].label(),
            Some(tr!("actions.record_shortcut").as_ref())
        );
    });
    click(cx, "ring-record-shortcut");
    click(cx, "ring-cancel-recording");
    let key = if cfg!(target_os = "macos") {
        "Option"
    } else {
        "Alt"
    };
    assert_display(cx, &tr!("keyboard.right_key", key => key));
    assert_top_slot(cx, &Action::CustomShortcut("right_option".parse().unwrap()));
}

#[gpui::test]
fn recording_rejects_a_platform_alias_in_another_slot(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (sender, mut commands) = tokio::sync::mpsc::unbounded_channel();
    cx.update(|cx| {
        gpui_kit::init(cx);
        let state = cx.new(|_| crate::state::tests::known_mouse_with_commands(sender));
        AppState::set_global(state, cx);
        let slot = ActionRingSlot::Top;
        let original = Action::CustomShortcut("F8".parse().unwrap());
        super::super::editor::commit_slot(slot, Some(original.clone()), cx);
        super::super::editor::commit_slot(
            ActionRingSlot::Bottom,
            Some(Action::CustomShortcut("Cmd+K".parse().unwrap())),
            cx,
        );
    });
    let (editor, cx) = cx.add_window_view(|_, cx| {
        let slot = ActionRingSlot::Top;
        let layout = AppState::try_read(cx).unwrap().current_action_ring_layout();
        ShortcutEditor::new(Scope::for_entry(slot, layout.slots.get(&slot), cx).unwrap())
    });
    cx.update(|window, _| window.activate_window());
    let (alias, distinct) = if cfg!(target_os = "macos") {
        ("Super+K", "Ctrl+K")
    } else {
        ("Ctrl+K", "Super+K")
    };
    for (recorded, expected, error) in [
        (alias, "F8", Some("action_ring.shortcut_already_used")),
        (distinct, distinct, None),
    ] {
        click(cx, "ring-record-shortcut");
        let reply = loop {
            match commands.try_recv().expect("recording command") {
                Command::RecordShortcut(reply) => break reply,
                Command::ReloadConfig(_) => {}
                _ => panic!("unexpected command"),
            }
        };
        reply.send(Ok(recorded.parse().unwrap())).unwrap();
        cx.run_until_parked();
        assert_top_slot(cx, &Action::CustomShortcut(expected.parse().unwrap()));
        cx.update(|_, cx| assert_eq!(editor.read(cx).state.error(), error));
    }
}
