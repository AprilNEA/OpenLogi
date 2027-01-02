use std::time::Instant;

use openlogi_core::binding::{DragHoldBinding, HeldDrag, LongPressBinding, WheelHoldBinding};

use super::*;
use crate::runtime::PointerPress;

fn hook_press(id: u64, button: ButtonId) -> ActivePress {
    ActivePress {
        token: PressToken::hook_for_test(id, button),
        behavior: PressBehavior::Immediate(Action::Copy),
        target: ActionDispatchTarget::Keyboard,
    }
}

fn long_press(short: Action, long: Action) -> Binding {
    Binding::LongPress(LongPressBinding::new(short, long))
}

fn wheel_hold(click: Action) -> Binding {
    Binding::WheelHold(WheelHoldBinding::horizontal_scroll(click))
}

fn drag_hold(click: Action) -> Binding {
    Binding::DragHold(DragHoldBinding::new(click, HeldDrag::ThreeFingerSwipe))
}

fn hook_press_bound(id: u64, binding: &Binding) -> ActivePress {
    ActivePress {
        token: PressToken::hook_for_test(id, ButtonId::Back),
        behavior: PressBehavior::new(Some(binding), Instant::now()),
        target: ActionDispatchTarget::Keyboard,
    }
}

fn events_after_press(
    binding: &Binding,
    inputs: impl FnOnce(&ActivePress) -> Vec<ButtonInput>,
) -> Vec<ButtonRuntimeEvent> {
    let mut state = ButtonState::default();
    let press = hook_press_bound(1, binding);
    state.press(press.clone());
    let mut events = Vec::new();
    for input in inputs(&press) {
        process_input(&mut state, input, &mut |event| events.push(event));
    }
    events
}

fn up(press: &ActivePress) -> ButtonInput {
    ButtonInput::Up {
        key: press.token.key.clone(),
        released_at: Instant::now(),
    }
}

fn wheel(press: &ActivePress) -> ButtonInput {
    ButtonInput::HoldUsedWhilePressed {
        token: press.token.clone(),
    }
}

fn triggered(events: &[ButtonRuntimeEvent]) -> Vec<&Action> {
    events
        .iter()
        .filter_map(|event| match event {
            ButtonRuntimeEvent::Triggered { action, .. } => Some(action),
            _ => None,
        })
        .collect()
}

fn recv_event(receiver: &mpsc::Receiver<ButtonRuntimeEvent>) -> ButtonRuntimeEvent {
    receiver
        .recv_timeout(Duration::from_secs(1))
        .expect("button worker should emit an event")
}

fn emit_due_long_presses(
    state: &mut ButtonState,
    now: Instant,
    emit: &mut impl FnMut(ButtonRuntimeEvent),
) {
    let due_presses = state.due_long_presses(now);
    emit_selected_long_presses(state, &due_presses, now, emit);
}

#[test]
fn release_returns_the_exact_active_press_once() {
    let mut state = ButtonState::default();
    let press = hook_press(1, ButtonId::Back);
    assert!(state.press(press.clone()).is_none());
    assert_eq!(state.release(&press.token.key), Some(press.clone()));
    assert_eq!(state.release(&press.token.key), None);
}

#[test]
fn a_wheel_hold_click_fires_its_click_on_release_only() {
    let binding = wheel_hold(Action::Copy);
    assert_eq!(hook_press_bound(1, &binding).behavior.start_action(), None);
    let events = events_after_press(&binding, |press| vec![up(press)]);
    assert_eq!(triggered(&events), [&Action::Copy]);
    assert!(matches!(
        events.last(),
        Some(ButtonRuntimeEvent::Ended {
            reason: EndReason::Released,
            ..
        })
    ));
}

#[test]
fn wheel_movement_during_a_wheel_hold_press_suppresses_its_click() {
    let events = events_after_press(&wheel_hold(Action::Copy), |press| {
        vec![wheel(press), wheel(press), up(press)]
    });
    assert_eq!(triggered(&events), Vec::<&Action>::new());
    assert!(matches!(
        events.as_slice(),
        [ButtonRuntimeEvent::Ended {
            reason: EndReason::Released,
            ..
        }]
    ));
}

#[test]
fn wheel_movement_for_a_replaced_press_cannot_suppress_the_live_click() {
    let binding = wheel_hold(Action::Copy);
    let mut state = ButtonState::default();
    let first = hook_press_bound(1, &binding);
    let second = hook_press_bound(2, &binding);
    state.press(first.clone());
    state.press(second.clone());
    let mut events = Vec::new();
    process_input(&mut state, wheel(&first), &mut |event| events.push(event));
    process_input(&mut state, up(&second), &mut |event| events.push(event));
    assert_eq!(triggered(&events), [&Action::Copy]);
}

#[test]
fn a_drag_hold_press_without_a_drag_clicks_on_release() {
    let events = events_after_press(&drag_hold(Action::Paste), |press| vec![up(press)]);
    assert_eq!(triggered(&events), [&Action::Paste]);
}

#[test]
fn a_dragged_drag_hold_press_ends_without_its_click() {
    let events = events_after_press(&drag_hold(Action::Paste), |press| {
        vec![wheel(press), up(press)]
    });
    assert!(
        triggered(&events).is_empty(),
        "a press that dragged must not click"
    );
}

#[test]
fn wheel_movement_leaves_a_long_press_alone() {
    let events = events_after_press(&long_press(Action::Copy, Action::Paste), |press| {
        vec![wheel(press), up(press)]
    });
    assert_eq!(triggered(&events), [&Action::Copy]);
}

#[test]
fn a_scrolled_hidpp_wheel_hold_press_ends_without_its_click() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();
    let session = HidppSessionId::with_epoch(&ConfigKey::legacy_model("mouse-a"), 7);
    let binding = wheel_hold(Action::Copy);
    let press = input
        .try_hidpp_down(
            &session,
            ButtonId::Back,
            Some(&binding),
            PressLayer::Normal,
            ActionDispatchTarget::Keyboard,
        )
        .expect("down should be queued");
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));
    assert!(input.try_hold_used_while_pressed(&press));
    assert!(input.try_hidpp_up(&session, ButtonId::Back));
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Ended {
            reason: EndReason::Released,
            ..
        }
    ));
    assert!(owner.shutdown());
    assert!(
        received
            .try_iter()
            .all(|event| !matches!(event, ButtonRuntimeEvent::Triggered { .. })),
        "a press that scrolled must not click"
    );
}

#[test]
fn repress_replaces_the_old_press_with_a_new_identity() {
    let mut state = ButtonState::default();
    let old = hook_press(1, ButtonId::Back);
    let new = hook_press(2, ButtonId::Back);
    state.press(old.clone());

    assert_eq!(state.press(new.clone()), Some(old.clone()));
    assert!(state.active(&old.token).is_none());
    assert_eq!(state.active(&new.token), Some(&new));
}

#[test]
fn cancellation_is_scoped_to_one_session() {
    let mut state = ButtonState::default();
    let first_source = ButtonSource::Hidpp(HidppSessionId::with_epoch(
        &ConfigKey::legacy_model("mouse-a"),
        7,
    ));
    let second_source = ButtonSource::Hidpp(HidppSessionId::with_epoch(
        &ConfigKey::legacy_model("mouse-b"),
        3,
    ));
    let first = ActivePress {
        token: PressToken {
            id: PressId(1),
            key: PressKey::new(first_source.clone(), ButtonId::Back),
            layer: PressLayer::Normal,
            generation: 0,
            control_generation: ControlGeneration::default(),
        },
        behavior: PressBehavior::LifecycleOnly,
        target: ActionDispatchTarget::Keyboard,
    };
    let second = ActivePress {
        token: PressToken {
            id: PressId(2),
            key: PressKey::new(second_source, ButtonId::Back),
            layer: PressLayer::Normal,
            generation: 0,
            control_generation: ControlGeneration::default(),
        },
        behavior: PressBehavior::LifecycleOnly,
        target: ActionDispatchTarget::Keyboard,
    };
    state.press(first.clone());
    state.press(second.clone());

    assert_eq!(state.cancel_source(&first_source), vec![first]);
    assert_eq!(state.release(&second.token.key), Some(second));
}

#[test]
fn g_key_cancellation_leaves_the_sessions_other_keys_down() {
    use openlogi_core::binding::GKey;
    let mut state = ButtonState::default();
    let session = ButtonSource::Hidpp(HidppSessionId::with_epoch(
        &ConfigKey::legacy_model("g915"),
        4,
    ));
    let press = |id, button| ActivePress {
        token: PressToken {
            id: PressId(id),
            key: PressKey::new(session.clone(), button),
            layer: PressLayer::Normal,
            generation: 0,
            control_generation: ControlGeneration::default(),
        },
        behavior: PressBehavior::LifecycleOnly,
        target: ActionDispatchTarget::Keyboard,
    };
    let g2 = press(1, ButtonId::g_key(GKey::G2));
    let control = press(2, ButtonId::control(0x00d4));
    state.press(g2.clone());
    state.press(control.clone());

    assert_eq!(state.cancel_g_keys(&session), vec![g2]);
    assert_eq!(state.release(&control.token.key), Some(control));
}

#[test]
fn hook_cancellation_leaves_hidpp_presses_active() {
    let mut state = ButtonState::default();
    let hook = hook_press(1, ButtonId::Back);
    let hidpp = ActivePress {
        token: PressToken {
            id: PressId(2),
            key: PressKey::new(
                ButtonSource::Hidpp(HidppSessionId::with_epoch(
                    &ConfigKey::legacy_model("mouse-a"),
                    7,
                )),
                ButtonId::Forward,
            ),
            layer: PressLayer::Normal,
            generation: 0,
            control_generation: ControlGeneration::default(),
        },
        behavior: PressBehavior::LifecycleOnly,
        target: ActionDispatchTarget::Keyboard,
    };
    state.press(hook.clone());
    state.press(hidpp.clone());

    assert_eq!(state.cancel_hooks(), vec![hook]);
    assert_eq!(state.release(&hidpp.token.key), Some(hidpp));
}

#[test]
fn stale_token_cannot_trigger_after_same_key_repress() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();

    let old = input
        .try_hook_down(ButtonId::Back, None)
        .expect("first down should be queued");
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));
    let new = input
        .try_hook_down(ButtonId::Back, None)
        .expect("replacement down should be queued");
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Ended {
            reason: EndReason::Canceled(CancelReason::RepeatedDown),
            ..
        }
    ));
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));

    assert!(input.try_trigger_while_pressed(&old, &Action::Copy));
    assert!(input.try_trigger_while_pressed(&new, &Action::Paste));
    let ButtonRuntimeEvent::Triggered { press, action } = recv_event(&received) else {
        panic!("only the replacement token should trigger");
    };
    assert_eq!(press.token, new);
    assert_eq!(action, Action::Paste);
    assert!(owner.shutdown());
}

#[test]
fn hook_actions_retain_the_press_time_target_across_focus_changes() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();
    let target =
        ActionDispatchTarget::SafariProcess(openlogi_core::app::ProcessId::new(417).unwrap());
    let token = input
        .try_hook_down_with_target(None, ButtonId::Back, None, PressLayer::Normal, target)
        .expect("Safari down should be queued");
    let ButtonRuntimeEvent::Started(started) = recv_event(&received) else {
        panic!("down should start the press lifecycle");
    };
    assert_eq!(started.target(), target);

    input
        .try_hook_down_with_target(
            None,
            ButtonId::Forward,
            None,
            PressLayer::Normal,
            ActionDispatchTarget::Keyboard,
        )
        .expect("post-focus-change down should be queued");
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(ActivePress {
            target: ActionDispatchTarget::Keyboard,
            ..
        })
    ));

    assert!(input.try_trigger_while_pressed(&token, &Action::BrowserBack));
    let ButtonRuntimeEvent::Triggered { press, action } = recv_event(&received) else {
        panic!("queued browser action should retain its originating press");
    };
    assert_eq!(press.target(), target);
    assert_eq!(action, Action::BrowserBack);
    assert!(owner.shutdown());
}

#[test]
fn hidpp_edges_and_pulses_retain_their_press_time_targets() {
    for pointer in [
        None,
        Some(PointerPress::distinct(
            openlogi_hook::PointerTarget::Unavailable,
        )),
    ] {
        let (sent, received) = mpsc::channel();
        let mut owner = ButtonRuntimeOwner::spawn(move |event| {
            sent.send(event)
                .expect("test receiver should stay connected");
        })
        .expect("button worker should start");
        let input = owner.input();
        let session = HidppSessionId::with_epoch(&ConfigKey::legacy_model("mouse-a"), 7);
        let safari =
            ActionDispatchTarget::for_pointer(pointer, || openlogi_core::app::ProcessId::new(417));
        let keyboard = ActionDispatchTarget::for_pointer(pointer, || None);

        input
            .try_hidpp_down(&session, ButtonId::Back, None, PressLayer::Normal, safari)
            .expect("HID++ down should be queued");
        let ButtonRuntimeEvent::Started(started) = recv_event(&received) else {
            panic!("HID++ down should start a lifecycle");
        };
        assert_eq!(started.target(), safari);
        assert!(input.try_hidpp_up(&session, ButtonId::Back));
        assert!(matches!(
            recv_event(&received),
            ButtonRuntimeEvent::Ended { .. }
        ));

        assert!(input.try_hidpp_pulse(&session, ButtonId::Forward, None, keyboard));
        let ButtonRuntimeEvent::Started(started) = recv_event(&received) else {
            panic!("HID++ pulse should start a lifecycle");
        };
        assert_eq!(started.target(), keyboard);
        assert!(matches!(
            recv_event(&received),
            ButtonRuntimeEvent::Ended { .. }
        ));
        assert!(owner.shutdown());
    }
}

#[test]
fn pointer_change_cancels_old_target_but_preserves_keyboard_and_new_target() {
    use openlogi_hook::PointerTarget;
    // A bound press holds output against the old target and ends; an unbound
    // gesture hold follows the pointer instead (the retarget test below).
    let bound = Binding::Single(Action::Copy);
    for old in [
        PointerTarget::Window {
            process_id: openlogi_core::app::ProcessId::new(41).unwrap(),
            window_id: 7,
        },
        PointerTarget::Unavailable,
    ] {
        let (sent, received) = mpsc::channel();
        let mut owner = ButtonRuntimeOwner::spawn(move |event| sent.send(event).expect("receiver"))
            .expect("worker");
        let input = owner.input();
        let current = PointerTarget::Desktop;
        let old_press = input
            .try_hook_down_with_target(
                None,
                ButtonId::Back,
                Some(&bound),
                PressLayer::Normal,
                ActionDispatchTarget::for_pointer(Some(PointerPress::distinct(old)), || {
                    openlogi_core::app::ProcessId::new(417)
                }),
            )
            .expect("old down");
        let new_press = input
            .try_hook_down_with_target(
                None,
                ButtonId::Forward,
                None,
                PressLayer::Normal,
                ActionDispatchTarget::for_pointer(Some(PointerPress::distinct(current)), || {
                    panic!("identified target must not capture focus")
                }),
            )
            .expect("new down");
        let keyboard = input
            .try_hook_key_down(
                FunctionKey::F2,
                &Action::Copy,
                ActionDispatchTarget::Keyboard,
            )
            .expect("key down");
        for _ in 0..3 {
            assert!(matches!(
                recv_event(&received),
                ButtonRuntimeEvent::Started(_)
            ));
        }
        input.cancel_pointer_except(current);
        let ButtonRuntimeEvent::Ended { press, reason } = recv_event(&received) else {
            panic!("old target must end");
        };
        assert_eq!(press.token(), &old_press);
        assert_eq!(reason, EndReason::Canceled(CancelReason::Invalidated));
        assert!(input.try_hook_up(None, ButtonId::Forward));
        let ButtonRuntimeEvent::Ended { press, .. } = recv_event(&received) else {
            panic!("new target must survive");
        };
        assert_eq!(press.token(), &new_press);
        assert!(input.try_hook_key_up(FunctionKey::F2));
        let ButtonRuntimeEvent::Ended { press, .. } = recv_event(&received) else {
            panic!("keyboard must survive");
        };
        assert_eq!(press.token(), &keyboard);
        assert!(owner.shutdown());
    }
}

#[test]
fn pointer_change_retargets_a_gesture_hold_instead_of_canceling_it() {
    use openlogi_hook::PointerTarget;
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| sent.send(event).expect("receiver"))
        .expect("worker");
    let input = owner.input();
    let old = PointerTarget::Window {
        process_id: openlogi_core::app::ProcessId::new(41).unwrap(),
        window_id: 7,
    };
    let current = PointerTarget::Desktop;
    let hold = input
        .try_hook_down_with_target(
            None,
            ButtonId::GestureButton,
            None,
            PressLayer::Normal,
            ActionDispatchTarget::for_pointer(Some(PointerPress::distinct(old)), || None),
        )
        .expect("gesture down");
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));
    // The first swipe switched desktops, changing the hovered window (#1634).
    input.cancel_pointer_except(current);
    assert!(input.try_trigger_while_pressed(&hold, &Action::Copy));
    let ButtonRuntimeEvent::Triggered { press, .. } = recv_event(&received) else {
        panic!("the hold must survive the pointer change and keep triggering");
    };
    assert_eq!(press.token(), &hold);
    assert!(owner.shutdown());
}

#[test]
fn pointer_change_keeps_a_used_hold_and_cancels_one_still_owing_its_click() {
    use openlogi_hook::PointerTarget;
    let old = PointerTarget::Window {
        process_id: openlogi_core::app::ProcessId::new(41).unwrap(),
        window_id: 7,
    };
    let current = PointerTarget::Desktop;
    let pointer_press = |id, button| ActivePress {
        token: PressToken::hook_for_test(id, button),
        behavior: PressBehavior::new(Some(&drag_hold(Action::Paste)), Instant::now()),
        target: ActionDispatchTarget::for_pointer(Some(PointerPress::distinct(old)), || None),
    };
    let mut state = ButtonState::default();
    let dragging = pointer_press(1, ButtonId::Back);
    let pending = pointer_press(2, ButtonId::Forward);
    state.press(dragging.clone());
    state.press(pending.clone());
    // The drag switched Spaces, changing the hovered window.
    state.hold_used(&dragging.token);

    let canceled = state.cancel_pointer_except(current);

    assert_eq!(canceled.len(), 1);
    assert_eq!(
        canceled[0].token, pending.token,
        "an unused hold still owes its click"
    );
    assert!(
        state.active(&dragging.token).is_some(),
        "the drag survives the pointer change"
    );
}

#[test]
fn source_cancellation_invalidates_queued_gesture_work() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();
    let session = HidppSessionId::with_epoch(&ConfigKey::legacy_model("mouse-a"), 7);
    let token = input
        .try_hidpp_down(
            &session,
            ButtonId::Back,
            None,
            PressLayer::Normal,
            ActionDispatchTarget::Keyboard,
        )
        .expect("down should be queued");
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));

    input.cancel_hidpp_session(&session);
    assert!(input.try_trigger_while_pressed(&token, &Action::Copy));
    let sentinel = input
        .try_hook_down(ButtonId::Forward, None)
        .expect("sentinel down should be queued");
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Ended {
            reason: EndReason::Canceled(CancelReason::SourceEnded),
            ..
        }
    ));
    let ButtonRuntimeEvent::Started(started) = recv_event(&received) else {
        panic!("canceled gesture work must not run before the sentinel");
    };
    assert_eq!(started.token, sentinel);
    assert!(owner.shutdown());
}

#[test]
fn app_switch_cancels_only_changed_buttons_and_keeps_unchanged_holds() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();
    let mouse_key = ConfigKey::legacy_model("mouse-a");
    let other_key = ConfigKey::legacy_model("mouse-b");
    let session_a = HidppSessionId::with_epoch(&mouse_key, 11);
    let session_b = HidppSessionId::with_epoch(&other_key, 12);

    let hidpp_gesture = input
        .try_hidpp_down(
            &session_a,
            ButtonId::GestureButton,
            None,
            PressLayer::Normal,
            ActionDispatchTarget::Keyboard,
        )
        .expect("hidpp gesture down");
    let hidpp_back = input
        .try_hidpp_down(
            &session_a,
            ButtonId::Back,
            Some(&Binding::Single(Action::BrowserBack)),
            PressLayer::Normal,
            ActionDispatchTarget::Keyboard,
        )
        .expect("hidpp back down");
    let other_device_back = input
        .try_hidpp_down(
            &session_b,
            ButtonId::Back,
            Some(&Binding::Single(Action::BrowserBack)),
            PressLayer::Normal,
            ActionDispatchTarget::Keyboard,
        )
        .expect("other device back down");
    let hook_gesture = input
        .try_hook_down(ButtonId::MiddleClick, None)
        .expect("hook gesture down");
    let hook_back = input
        .try_hook_down(ButtonId::Back, Some(&Binding::Single(Action::BrowserBack)))
        .expect("hook back down");
    for _ in 0..5 {
        assert!(matches!(
            recv_event(&received),
            ButtonRuntimeEvent::Started(_)
        ));
    }

    // Profile switch changes only Back on mouse-a and in the OS hook map (#2835).
    let invalidation = AppSwitchInvalidation::new(
        BTreeSet::from([(ButtonId::Back, PressLayer::Normal)]),
        BTreeMap::from([(
            mouse_key,
            BTreeSet::from([(ButtonId::Back, PressLayer::Normal)]),
        )]),
    );
    input.cancel_app_switch(&invalidation);

    // Selective invalidation takes effect synchronously before the worker
    // even drains the wake.
    assert!(!input.is_current(&hidpp_back));
    assert!(!input.is_current(&hook_back));
    assert!(!input.try_hold_used_while_pressed(&hidpp_back));
    assert!(!input.try_trigger_while_pressed(&hook_back, &Action::Copy));

    let mut canceled = Vec::new();
    for _ in 0..2 {
        let ButtonRuntimeEvent::Ended {
            press,
            reason: EndReason::Canceled(CancelReason::Invalidated),
        } = recv_event(&received)
        else {
            panic!("expected changed buttons to cancel with Invalidated");
        };
        canceled.push(press.token);
    }
    assert!(canceled.contains(&hidpp_back));
    assert!(canceled.contains(&hook_back));
    assert_eq!(canceled.len(), 2);

    // Unchanged holds — both HID++ and OS-hook, plus another device's Back —
    // keep triggering without any generation bump.
    for token in [&hidpp_gesture, &hook_gesture, &other_device_back] {
        assert!(input.is_current(token));
        assert!(input.try_trigger_while_pressed(token, &Action::NextDesktop));
        let ButtonRuntimeEvent::Triggered { press, .. } = recv_event(&received) else {
            panic!("unchanged hold must keep triggering across app switch");
        };
        assert_eq!(press.token(), token);
    }
    assert!(owner.shutdown());
}

#[test]
fn source_button_cancellation_only_ends_selected_buttons() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();
    let session = HidppSessionId::with_epoch(&ConfigKey::legacy_model("mouse-a"), 19);

    let gesture = input
        .try_hidpp_down(
            &session,
            ButtonId::GestureButton,
            None,
            PressLayer::Normal,
            ActionDispatchTarget::Keyboard,
        )
        .expect("gesture down");
    let back = input
        .try_hidpp_down(
            &session,
            ButtonId::Back,
            Some(&Binding::Single(Action::BrowserBack)),
            PressLayer::Normal,
            ActionDispatchTarget::Keyboard,
        )
        .expect("back down");
    for _ in 0..2 {
        assert!(matches!(
            recv_event(&received),
            ButtonRuntimeEvent::Started(_)
        ));
    }

    input.cancel_hidpp_buttons(
        &session,
        &BTreeSet::from([(ButtonId::Back, PressLayer::Normal)]),
    );
    assert!(!input.is_current(&back));
    assert!(!input.try_hold_used_while_pressed(&back));
    assert!(input.is_current(&gesture));
    let ButtonRuntimeEvent::Ended {
        press,
        reason: EndReason::Canceled(CancelReason::Invalidated),
    } = recv_event(&received)
    else {
        panic!("changed button must cancel");
    };
    assert_eq!(press.token, back);

    assert!(input.try_trigger_while_pressed(&gesture, &Action::NextDesktop));
    let ButtonRuntimeEvent::Triggered { press, .. } = recv_event(&received) else {
        panic!("unchanged gesture button on same session must keep triggering");
    };
    assert_eq!(press.token, gesture);
    assert!(owner.shutdown());
}

#[test]
fn stale_hold_cancellation_emits_a_typed_terminal_event() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();
    let stale = input
        .try_hook_down(ButtonId::Back, None)
        .expect("down should be queued");
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));

    input.cancel_stale_press(&stale);
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Ended {
            reason: EndReason::Canceled(CancelReason::StaleHold),
            ..
        }
    ));
    assert!(owner.shutdown());
}

#[test]
fn invalidation_rejects_old_tokens_and_cancels_active_presses() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();
    let token = input
        .try_hook_down(ButtonId::Back, None)
        .expect("down should be queued");
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));

    input.invalidate_all();
    assert!(!input.try_trigger_while_pressed(&token, &Action::Copy));
    // The dispatcher posts a held-wheel scroll only for an accepted token.
    assert!(!input.try_hold_used_while_pressed(&token));
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Ended {
            reason: EndReason::Canceled(CancelReason::Invalidated),
            ..
        }
    ));
    assert!(owner.shutdown());
}

#[test]
fn worker_drops_input_queued_before_generation_invalidation() {
    let (commands, queued) = mpsc::sync_channel(1);
    commands
        .send(ButtonCommand::Input {
            generation: 0,
            input: ButtonInput::Down(hook_press(1, ButtonId::Back)),
        })
        .expect("test queue should accept the command");
    drop(commands);
    let (_shutdown, shutdown) = mpsc::channel();
    let generations = SharedGenerations::default();
    generations.invalidate_all();
    let (sent, received) = mpsc::channel();
    let mut emit = |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    };

    run_worker(&queued, &shutdown, &generations, &mut emit);

    assert!(
        received.try_recv().is_err(),
        "an old profile's queued down must not start a lifecycle"
    );
}

#[test]
fn pulse_has_an_immediate_balanced_lifecycle() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();
    let session = HidppSessionId::with_epoch(&ConfigKey::legacy_model("mouse-a"), 7);
    let binding = Binding::Single(Action::HoldShortcut(
        "Ctrl+Space".parse().expect("valid shortcut"),
    ));
    assert!(input.try_hidpp_pulse(
        &session,
        ButtonId::Back,
        Some(&binding),
        ActionDispatchTarget::Keyboard,
    ));

    let ButtonRuntimeEvent::Started(started) = recv_event(&received) else {
        panic!("pulse must start before ending");
    };
    let ButtonRuntimeEvent::Ended { press, reason } = recv_event(&received) else {
        panic!("pulse must end immediately");
    };
    assert_eq!(press.token, started.token);
    assert_eq!(reason, EndReason::Released);
    assert!(owner.shutdown());
}

#[test]
fn release_before_long_press_threshold_fires_only_the_short_action() {
    let binding = long_press(Action::Copy, Action::Paste);
    let mut state = ButtonState::default();
    let pressed_at = Instant::now();
    let press = ActivePress {
        token: PressToken::hook_for_test(1, ButtonId::Back),
        behavior: PressBehavior::new(Some(&binding), pressed_at),
        target: ActionDispatchTarget::Keyboard,
    };
    state.press(press.clone());
    let mut events = Vec::new();

    process_input(
        &mut state,
        ButtonInput::Up {
            key: press.token.key.clone(),
            released_at: pressed_at + LONG_PRESS_THRESHOLD.saturating_sub(Duration::from_millis(1)),
        },
        &mut |event| events.push(event),
    );

    assert_eq!(events.len(), 2);
    assert!(matches!(
        &events[0],
        ButtonRuntimeEvent::Triggered {
            action: Action::Copy,
            ..
        }
    ));
    assert!(matches!(
        &events[1],
        ButtonRuntimeEvent::Ended {
            reason: EndReason::Released,
            ..
        }
    ));
}

#[test]
fn threshold_fires_long_once_and_suppresses_short_on_release() {
    let binding = long_press(Action::Copy, Action::Paste);
    let mut state = ButtonState::default();
    let pressed_at = Instant::now();
    let press = ActivePress {
        token: PressToken::hook_for_test(1, ButtonId::Back),
        behavior: PressBehavior::new(Some(&binding), pressed_at),
        target: ActionDispatchTarget::Keyboard,
    };
    state.press(press.clone());
    let mut events = Vec::new();

    emit_due_long_presses(
        &mut state,
        pressed_at + LONG_PRESS_THRESHOLD,
        &mut |event| events.push(event),
    );
    emit_due_long_presses(
        &mut state,
        pressed_at + LONG_PRESS_THRESHOLD + Duration::from_secs(1),
        &mut |event| events.push(event),
    );
    process_input(
        &mut state,
        ButtonInput::Up {
            key: press.token.key.clone(),
            released_at: pressed_at + LONG_PRESS_THRESHOLD + Duration::from_secs(1),
        },
        &mut |event| events.push(event),
    );

    assert_eq!(events.len(), 2);
    assert!(matches!(
        &events[0],
        ButtonRuntimeEvent::Triggered {
            action: Action::Paste,
            ..
        }
    ));
    assert!(matches!(
        &events[1],
        ButtonRuntimeEvent::Ended {
            reason: EndReason::Released,
            ..
        }
    ));
}

#[test]
fn cancellation_never_fires_a_pending_short_or_long_action() {
    let binding = long_press(Action::Copy, Action::Paste);
    let mut state = ButtonState::default();
    let pressed_at = Instant::now();
    let press = ActivePress {
        token: PressToken::hook_for_test(1, ButtonId::Back),
        behavior: PressBehavior::new(Some(&binding), pressed_at),
        target: ActionDispatchTarget::Keyboard,
    };
    state.press(press);
    let mut events = Vec::new();

    emit_canceled(
        state.cancel_all(),
        CancelReason::Invalidated,
        &mut |event| events.push(event),
    );
    emit_due_long_presses(
        &mut state,
        pressed_at + LONG_PRESS_THRESHOLD,
        &mut |event| events.push(event),
    );

    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        ButtonRuntimeEvent::Ended {
            reason: EndReason::Canceled(CancelReason::Invalidated),
            ..
        }
    ));
}

#[test]
fn pulse_degrades_long_press_to_its_short_action() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();
    let session = HidppSessionId::with_epoch(&ConfigKey::legacy_model("keyboard-a"), 4);
    let binding = long_press(Action::Copy, Action::Paste);

    assert!(input.try_hidpp_pulse(
        &session,
        ButtonId::Back,
        Some(&binding),
        ActionDispatchTarget::Keyboard,
    ));
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Triggered {
            action: Action::Copy,
            ..
        }
    ));
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Ended {
            reason: EndReason::Released,
            ..
        }
    ));
    assert!(owner.shutdown());
}

#[test]
fn worker_schedules_the_long_action_without_a_capture_thread_timer() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();
    let binding = long_press(Action::Copy, Action::Paste);

    assert!(
        input
            .try_hook_down(ButtonId::Back, Some(&binding))
            .is_some()
    );
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Triggered {
            action: Action::Paste,
            ..
        }
    ));
    assert!(input.try_hook_up(None, ButtonId::Back));
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Ended {
            reason: EndReason::Released,
            ..
        }
    ));
    assert!(owner.shutdown());
}

#[test]
fn the_worker_waits_only_for_the_earliest_pending_long_press_threshold() {
    let binding = long_press(Action::Copy, Action::Paste);
    let pressed_at = Instant::now();
    let pressed_later = pressed_at + Duration::from_millis(100);
    let long_press_on = |id, button, at| ActivePress {
        token: PressToken::hook_for_test(id, button),
        behavior: PressBehavior::new(Some(&binding), at),
        target: ActionDispatchTarget::Keyboard,
    };
    let mut state = ButtonState::default();
    assert_eq!(state.next_deadline(), None, "an idle worker has no timer");

    state.press(hook_press(1, ButtonId::MiddleClick));
    assert_eq!(
        state.next_deadline(),
        None,
        "a held single action ends on a command, not a timer"
    );

    let late = long_press_on(2, ButtonId::Forward, pressed_later);
    state.press(late.clone());
    state.press(long_press_on(3, ButtonId::Back, pressed_at));
    assert_eq!(
        state.next_deadline(),
        Some(pressed_at + LONG_PRESS_THRESHOLD)
    );

    let mut events = Vec::new();
    emit_due_long_presses(
        &mut state,
        pressed_at + LONG_PRESS_THRESHOLD,
        &mut |event| {
            events.push(event);
        },
    );
    assert_eq!(triggered(&events), [&Action::Paste]);
    assert_eq!(
        state.next_deadline(),
        Some(pressed_later + LONG_PRESS_THRESHOLD),
        "a fired threshold must not keep waking the worker"
    );

    assert!(state.release(&late.token.key).is_some());
    assert_eq!(state.next_deadline(), None);
}

/// Scheduling slack for a wake-up the worker owes at a known instant.
const WAKE_SLACK: Duration = Duration::from_millis(250);

#[test]
fn an_idle_worker_fires_a_long_press_at_its_threshold_without_further_input() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();
    let binding = long_press(Action::Copy, Action::Paste);

    let before_press = Instant::now();
    assert!(
        input
            .try_hook_down(ButtonId::Back, Some(&binding))
            .is_some()
    );
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));
    // Nothing else is queued, so only the worker's own deadline can wake it.
    let event = received
        .recv_timeout(LONG_PRESS_THRESHOLD + WAKE_SLACK)
        .expect("the threshold must wake the idle worker");
    let elapsed = before_press.elapsed();
    assert!(matches!(
        event,
        ButtonRuntimeEvent::Triggered {
            action: Action::Paste,
            ..
        }
    ));
    assert!(
        elapsed >= LONG_PRESS_THRESHOLD,
        "long action fired early, after {elapsed:?}"
    );
    assert!(
        elapsed < LONG_PRESS_THRESHOLD + WAKE_SLACK,
        "long action fired late, after {elapsed:?}"
    );

    assert!(input.try_hook_up(None, ButtonId::Back));
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Ended {
            reason: EndReason::Released,
            ..
        }
    ));
    assert!(owner.shutdown());
}

#[test]
fn an_idle_worker_wakes_for_shutdown_and_releases_its_held_press() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();
    let hold = Binding::Single(Action::HoldShortcut(
        "Ctrl+Space".parse().expect("valid shortcut"),
    ));
    let token = input
        .try_hook_down(ButtonId::Back, Some(&hold))
        .expect("down should be queued");
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));

    // The hold has no deadline, so the worker waits without a timeout and
    // only the shutdown handshake's wake can end that wait.
    assert!(owner.shutdown_with_timeout(WAKE_SLACK));
    let ButtonRuntimeEvent::Ended { press, reason } = recv_event(&received) else {
        panic!("shutdown must end the held press");
    };
    assert_eq!(press.token, token);
    assert_eq!(reason, EndReason::Canceled(CancelReason::Shutdown));
}

#[test]
fn an_idle_worker_wakes_for_the_invalidation_after_a_full_queue() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();
    let hold = Binding::Single(Action::HoldShortcut(
        "Ctrl+Space".parse().expect("valid shortcut"),
    ));
    let token = input
        .try_hook_down(ButtonId::Back, Some(&hold))
        .expect("down should be queued");
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));

    // A producer saw the queue full, then the worker drained it and blocked
    // before the generation changed. The dropped command may have been this
    // hold's release, so only the invalidation's own wake can end it.
    thread::sleep(Duration::from_millis(20));
    input.invalidate_after_dropped_command();
    let ButtonRuntimeEvent::Ended { press, reason } = received
        .recv_timeout(WAKE_SLACK)
        .expect("the invalidation must wake the idle worker")
    else {
        panic!("the invalidation must end the held press");
    };
    assert_eq!(press.token, token);
    assert_eq!(reason, EndReason::Canceled(CancelReason::Invalidated));
    assert!(owner.shutdown());
}

#[test]
fn overdue_long_press_precedes_unrelated_queued_actions() {
    let (commands, queued) = mpsc::sync_channel(EVENT_QUEUE_CAPACITY);
    let binding = long_press(Action::Copy, Action::Paste);
    let pressed_at = Instant::now()
        .checked_sub(LONG_PRESS_THRESHOLD)
        .expect("test process should have run beyond the long-press threshold");
    let mut state = ButtonState::default();
    let press = ActivePress {
        token: PressToken::hook_for_test(1, ButtonId::Back),
        behavior: PressBehavior::new(Some(&binding), pressed_at),
        target: ActionDispatchTarget::Keyboard,
    };
    state.press(press.clone());
    commands
        .send(ButtonCommand::Input {
            generation: 0,
            input: ButtonInput::Pulse(hook_press(2, ButtonId::Forward)),
        })
        .expect("test queue should accept the unrelated pulse");
    commands
        .send(ButtonCommand::Input {
            generation: 0,
            input: ButtonInput::Up {
                key: press.token.key.clone(),
                released_at: Instant::now(),
            },
        })
        .expect("test queue should accept the overdue release");
    let (_shutdown, shutdown) = mpsc::channel();
    let shared_generations = SharedGenerations::default();
    let mut observed = worker::ObservedGenerations::default();
    let mut events = Vec::new();

    assert!(!settle_due_long_presses(
        &queued,
        &shutdown,
        &shared_generations,
        &mut observed,
        &mut state,
        None,
        &mut |event| events.push(event),
    ));

    assert_eq!(events.len(), 4);
    assert!(matches!(
        &events[0],
        ButtonRuntimeEvent::Triggered {
            action: Action::Paste,
            ..
        }
    ));
    assert!(matches!(
        &events[1],
        ButtonRuntimeEvent::Ended {
            press: ended,
            reason: EndReason::Released,
        } if ended.token == press.token
    ));
    assert!(matches!(&events[2], ButtonRuntimeEvent::Started(_)));
}

#[test]
fn overdue_long_press_canceled_by_app_switch_does_not_fire_while_unchanged_long_press_does() {
    let (_commands, queued) = mpsc::sync_channel(EVENT_QUEUE_CAPACITY);
    let (_shutdown, shutdown) = mpsc::channel();
    let binding = long_press(Action::Copy, Action::Paste);
    let pressed_at = Instant::now()
        .checked_sub(LONG_PRESS_THRESHOLD)
        .expect("test process should have run beyond the long-press threshold");
    let mut state = ButtonState::default();
    let back = ActivePress {
        token: PressToken::hook_for_test(1, ButtonId::Back),
        behavior: PressBehavior::new(Some(&binding), pressed_at),
        target: ActionDispatchTarget::Keyboard,
    };
    let forward = ActivePress {
        token: PressToken::hook_for_test(2, ButtonId::Forward),
        behavior: PressBehavior::new(Some(&binding), pressed_at),
        target: ActionDispatchTarget::Keyboard,
    };
    state.press(back.clone());
    state.press(forward.clone());

    let shared_generations = SharedGenerations::default();
    let mut observed = worker::ObservedGenerations::default();
    let invalidation = AppSwitchInvalidation::new(
        BTreeSet::from([(ButtonId::Back, PressLayer::Normal)]),
        BTreeMap::new(),
    );
    shared_generations.invalidate_app_switch(&invalidation);

    let mut events = Vec::new();
    assert!(!settle_due_long_presses(
        &queued,
        &shutdown,
        &shared_generations,
        &mut observed,
        &mut state,
        None,
        &mut |event| events.push(event),
    ));

    // Back was already past its long-press threshold, but app-switch
    // invalidation must cancel it without firing its long press.
    assert!(events.iter().any(|event| matches!(
        event,
        ButtonRuntimeEvent::Ended {
            press,
            reason: EndReason::Canceled(CancelReason::Invalidated),
        } if press.token == back.token
    )));
    assert!(!events.iter().any(|event| matches!(
        event,
        ButtonRuntimeEvent::Triggered { press, .. } if press.token == back.token
    )));
    // Unchanged Forward still fires its overdue long press.
    assert!(events.iter().any(|event| matches!(
        event,
        ButtonRuntimeEvent::Triggered {
            press,
            action: Action::Paste,
        } if press.token == forward.token
    )));
}

/// The threshold has already passed, as when a backlogged worker reads the
/// down.
fn overdue_long_press(id: u64, button: ButtonId) -> ActivePress {
    let pressed_at = Instant::now()
        .checked_sub(LONG_PRESS_THRESHOLD)
        .expect("test process should have run beyond the long-press threshold");
    ActivePress {
        token: PressToken::hook_for_test(id, button),
        behavior: PressBehavior::new(Some(&long_press(Action::Copy, Action::Paste)), pressed_at),
        target: ActionDispatchTarget::Keyboard,
    }
}

fn queue_input(commands: &mpsc::SyncSender<ButtonCommand>, input: ButtonInput) {
    commands
        .send(ButtonCommand::Input {
            generation: 0,
            input,
        })
        .expect("test queue should accept the input");
}

fn emission_order(events: &[ButtonRuntimeEvent]) -> Vec<(&'static str, &PressToken)> {
    events
        .iter()
        .map(|event| match event {
            ButtonRuntimeEvent::Started(press) => ("started", &press.token),
            ButtonRuntimeEvent::Triggered { press, .. } => ("triggered", &press.token),
            ButtonRuntimeEvent::Ended { press, .. } => ("ended", &press.token),
        })
        .collect()
}

/// The handshake `ButtonRuntimeOwner::shutdown_with_timeout` performs.
fn shut_down_worker(
    shutdown: &mpsc::Sender<ShutdownRequest>,
    commands: &mpsc::SyncSender<ButtonCommand>,
    worker: JoinHandle<()>,
) {
    let (done, wait) = mpsc::sync_channel(0);
    shutdown
        .send(ShutdownRequest { done })
        .expect("worker should accept shutdown");
    let _ = commands.try_send(ButtonCommand::Wake);
    wait.recv_timeout(Duration::from_secs(1))
        .expect("worker should finish shutdown");
    worker.join().expect("worker should stop");
}

#[test]
fn a_worker_fires_an_overdue_long_press_before_a_command_queued_behind_it() {
    let (commands, queued) = mpsc::sync_channel(EVENT_QUEUE_CAPACITY);
    let long = overdue_long_press(1, ButtonId::Back);
    let pulse = hook_press(2, ButtonId::Forward);
    queue_input(&commands, ButtonInput::Down(long.clone()));
    queue_input(&commands, ButtonInput::Pulse(pulse.clone()));
    let (shutdown, shutdown_rx) = mpsc::channel();
    let (sent, received) = mpsc::channel();
    let worker = thread::spawn(move || {
        run_worker(
            &queued,
            &shutdown_rx,
            &SharedGenerations::default(),
            &mut |event| {
                sent.send(event)
                    .expect("test receiver should stay connected");
            },
        );
    });

    let events: Vec<_> = (0..4).map(|_| recv_event(&received)).collect();
    // `commands` outlives the wait: a disconnected queue cancels the press.
    shut_down_worker(&shutdown, &commands, worker);

    // The threshold had passed before the worker read the pulse. A worker that
    // settles it only once the queue runs dry emits the pulse first.
    assert_eq!(
        emission_order(&events),
        [
            ("started", &long.token),
            ("triggered", &long.token),
            ("started", &pulse.token),
            ("ended", &pulse.token),
        ]
    );
}

#[test]
fn a_long_press_overdue_when_a_command_arrives_fires_before_that_command() {
    let (commands, queued) = mpsc::sync_channel(EVENT_QUEUE_CAPACITY);
    let first = overdue_long_press(1, ButtonId::Back);
    let second = overdue_long_press(2, ButtonId::Forward);
    let pulse = hook_press(3, ButtonId::MiddleClick);
    queue_input(&commands, ButtonInput::Down(first.clone()));
    queue_input(&commands, ButtonInput::Down(second.clone()));
    let (shutdown, shutdown_rx) = mpsc::channel();
    let (sent, received) = mpsc::channel();
    let (resume, blocked) = mpsc::channel::<()>();
    let worker = thread::spawn(move || {
        let mut blocked = Some(blocked);
        run_worker(
            &queued,
            &shutdown_rx,
            &SharedGenerations::default(),
            &mut |event| {
                let fired = matches!(event, ButtonRuntimeEvent::Triggered { .. });
                sent.send(event)
                    .expect("test receiver should stay connected");
                if fired && let Some(blocked) = blocked.take() {
                    let _ = blocked.recv();
                }
            },
        );
    });

    // Settling the first deadline reads the second down after its checkpoint,
    // so it fires only the first press. The worker then blocks in that
    // handler with the second press overdue and unsettled, and the pulse
    // arrives behind it.
    let mut events: Vec<_> = (0..2).map(|_| recv_event(&received)).collect();
    queue_input(&commands, ButtonInput::Pulse(pulse.clone()));
    resume
        .send(())
        .expect("worker should still own the handler");
    events.extend((0..4).map(|_| recv_event(&received)));
    shut_down_worker(&shutdown, &commands, worker);

    assert_eq!(
        emission_order(&events),
        [
            ("started", &first.token),
            ("triggered", &first.token),
            ("started", &second.token),
            ("triggered", &second.token),
            ("started", &pulse.token),
            ("ended", &pulse.token),
        ]
    );
}

/// How long past the threshold a worker under continuous input may take to
/// fire. It is not a latency budget: a starved worker never fires while the
/// producer runs, and a loaded runner can deschedule one of the busy threads
/// for longer than [`WAKE_SLACK`].
const STARVATION_BOUND: Duration = Duration::from_secs(5);

#[test]
fn continuous_commands_cannot_starve_a_long_press_deadline() {
    let (commands, queued) = mpsc::sync_channel(EVENT_QUEUE_CAPACITY);
    let binding = long_press(Action::Copy, Action::Paste);
    let pressed_at = Instant::now();
    commands
        .send(ButtonCommand::Input {
            generation: 0,
            input: ButtonInput::Down(ActivePress {
                token: PressToken::hook_for_test(1, ButtonId::Back),
                behavior: PressBehavior::new(Some(&binding), pressed_at),
                target: ActionDispatchTarget::Keyboard,
            }),
        })
        .expect("test queue should accept the press");
    for _ in 1..EVENT_QUEUE_CAPACITY {
        commands
            .send(ButtonCommand::Wake)
            .expect("test queue should accept the initial backlog");
    }

    let producer_running = Arc::new(AtomicBool::new(true));
    let producer_commands = commands.clone();
    let producer_flag = Arc::clone(&producer_running);
    let producer = thread::spawn(move || {
        while producer_flag.load(Ordering::Acquire)
            && producer_commands.send(ButtonCommand::Wake).is_ok()
        {}
    });

    let (shutdown_tx, shutdown_rx) = mpsc::channel();
    let generations = Arc::new(SharedGenerations::default());
    let worker_generations = Arc::clone(&generations);
    let (sent, received) = mpsc::channel();
    let worker = thread::spawn(move || {
        run_worker(&queued, &shutdown_rx, &worker_generations, &mut |event| {
            sent.send(event)
                .expect("test receiver should stay connected");
        });
    });

    // The producer refills the queue for the whole wait, so the deadline must
    // fire while commands keep arriving. A parked `send` cannot keep the queue
    // non-empty, so this does not prove the ordering: the two deterministic
    // tests above do.
    let wait_until = pressed_at + LONG_PRESS_THRESHOLD + STARVATION_BOUND;
    let triggered_after = loop {
        let Some(remaining) = wait_until.checked_duration_since(Instant::now()) else {
            break None;
        };
        match received.recv_timeout(remaining) {
            Ok(ButtonRuntimeEvent::Triggered {
                action: Action::Paste,
                ..
            }) => break Some(pressed_at.elapsed()),
            Ok(_) => {}
            Err(_) => break None,
        }
    };

    producer_running.store(false, Ordering::Release);
    producer.join().expect("producer should stop");
    shut_down_worker(&shutdown_tx, &commands, worker);

    let triggered_after = triggered_after.expect("continuous input starved the long-press timer");
    assert!(
        triggered_after >= LONG_PRESS_THRESHOLD,
        "continuous input fired the long action early, after {triggered_after:?}"
    );
}

#[test]
fn invalidation_during_a_blocked_handler_wins_over_an_overdue_long_action() {
    let (sent, received) = mpsc::channel();
    let (resume, blocked) = mpsc::sync_channel(0);
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        let should_block = matches!(&event, ButtonRuntimeEvent::Started(_));
        sent.send(event)
            .expect("test receiver should stay connected");
        if should_block {
            blocked.recv().expect("test should resume the handler");
        }
    })
    .expect("button worker should start");
    let input = owner.input();
    let binding = long_press(Action::Copy, Action::Paste);

    assert!(
        input
            .try_hook_down(ButtonId::Back, Some(&binding))
            .is_some()
    );
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));
    input.invalidate_all();
    thread::sleep(LONG_PRESS_THRESHOLD + Duration::from_millis(20));
    resume.send(()).expect("worker should still be blocked");

    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Ended {
            reason: EndReason::Canceled(CancelReason::Invalidated),
            ..
        }
    ));
    assert!(received.recv_timeout(Duration::from_millis(30)).is_err());
    assert!(owner.shutdown());
}

#[test]
fn a_release_observed_before_the_threshold_wins_despite_worker_backlog() {
    let (sent, received) = mpsc::channel();
    let (resume, blocked) = mpsc::sync_channel(0);
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        let should_block = matches!(&event, ButtonRuntimeEvent::Started(_));
        sent.send(event)
            .expect("test receiver should stay connected");
        if should_block {
            blocked.recv().expect("test should resume the handler");
        }
    })
    .expect("button worker should start");
    let input = owner.input();
    let binding = long_press(Action::Copy, Action::Paste);

    assert!(
        input
            .try_hook_down(ButtonId::Back, Some(&binding))
            .is_some()
    );
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));
    assert!(input.try_hook_up(None, ButtonId::Back));
    thread::sleep(LONG_PRESS_THRESHOLD + Duration::from_millis(20));
    resume.send(()).expect("worker should still be blocked");

    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Triggered {
            action: Action::Copy,
            ..
        }
    ));
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Ended {
            reason: EndReason::Released,
            ..
        }
    ));
    assert!(received.recv_timeout(Duration::from_millis(30)).is_err());
    assert!(owner.shutdown());
}

#[test]
fn function_key_hold_has_one_balanced_lifecycle() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();
    let action = Action::HoldShortcut("Ctrl+Space".parse().expect("valid shortcut"));
    let token = input
        .try_hook_key_down(FunctionKey::F1, &action, ActionDispatchTarget::Keyboard)
        .expect("key down should be queued");

    let ButtonRuntimeEvent::Started(started) = recv_event(&received) else {
        panic!("function key must start its lifecycle");
    };
    assert_eq!(started.token, token);
    assert_eq!(started.control(), &PressControl::Key(FunctionKey::F1));
    assert!(input.try_hook_key_up(FunctionKey::F1));
    let ButtonRuntimeEvent::Ended { press, reason } = recv_event(&received) else {
        panic!("function key must end its lifecycle");
    };
    assert_eq!(press.token, token);
    assert_eq!(reason, EndReason::Released);
    assert!(owner.shutdown());
}

/// On macOS and Windows one OS hook delivers every function key. When the
/// agent stops that hook, `cancel_hooks` must end a function key still held,
/// or the shortcut it holds would stay down without its key-up.
#[test]
fn capture_stop_releases_function_key_hold() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();
    let action = Action::HoldShortcut("Ctrl+Space".parse().expect("valid shortcut"));
    let token = input
        .try_hook_key_down(FunctionKey::F1, &action, ActionDispatchTarget::Keyboard)
        .expect("key down should be queued");
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));

    input.cancel_hooks();
    let ButtonRuntimeEvent::Ended { press, reason } = recv_event(&received) else {
        panic!("stopping capture must end the held function key");
    };
    assert_eq!(press.token, token);
    assert!(matches!(reason, EndReason::Canceled(_)), "{reason:?}");
    // The physical key-up still arrives later; it has no press left to end.
    assert!(input.try_hook_key_up(FunctionKey::F1));
    assert!(owner.shutdown());
    assert!(
        received
            .try_iter()
            .all(|event| !matches!(event, ButtonRuntimeEvent::Ended { .. })),
        "the press ended once, at the stop"
    );
}

#[test]
fn worker_emits_balanced_shutdown_and_rejects_later_input() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();

    let binding = Binding::Single(Action::Copy);
    let token = input
        .try_hook_down(ButtonId::Back, Some(&binding))
        .expect("down should be queued");
    let ButtonRuntimeEvent::Started(started) = recv_event(&received) else {
        panic!("expected a started event");
    };
    assert_eq!(started.token, token);
    assert!(owner.shutdown());
    let ButtonRuntimeEvent::Ended { press, reason } = recv_event(&received) else {
        panic!("expected an ended event");
    };
    assert_eq!(press.token, token);
    assert_eq!(reason, EndReason::Canceled(CancelReason::Shutdown));
    assert!(input.try_hook_down(ButtonId::Forward, None).is_none());
}

#[test]
fn shutdown_deadline_includes_a_blocked_terminal_handler() {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        if matches!(event, ButtonRuntimeEvent::Started(_)) {
            entered_tx
                .send(())
                .expect("test receiver should stay connected");
            let _ = release_rx.recv();
        }
    })
    .expect("button worker should start");
    let input = owner.input();
    assert!(input.try_hook_down(ButtonId::Back, None).is_some());
    entered_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("handler should start");

    let started = Instant::now();
    assert!(!owner.shutdown_with_timeout(Duration::from_millis(20)));
    assert!(started.elapsed() < Duration::from_millis(200));
    let _ = release_tx.send(());
}

/// The worker logs only the actions the OS hook captured; HID++ presses keep
/// logging in their watchers.
#[test]
fn a_press_says_whether_the_os_hook_captured_it() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();
    let copy = Binding::Single(Action::Copy);

    assert!(input.try_hook_down(ButtonId::Back, Some(&copy)).is_some());
    let ButtonRuntimeEvent::Started(hook) = recv_event(&received) else {
        panic!("the hook press must start");
    };
    let session = HidppSessionId::with_epoch(&ConfigKey::legacy_model("mouse-a"), 7);
    assert!(
        input
            .try_hidpp_down(
                &session,
                ButtonId::Forward,
                Some(&copy),
                PressLayer::Normal,
                ActionDispatchTarget::Keyboard,
            )
            .is_some()
    );
    let ButtonRuntimeEvent::Started(hidpp) = recv_event(&received) else {
        panic!("the HID++ press must start");
    };

    assert!(hook.captured_by_os_hook());
    assert!(!hidpp.captured_by_os_hook());
    assert!(owner.shutdown());
}

#[test]
fn hook_mouse_button_admission_fails_open_without_blocking_when_epochs_write_locked() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();

    // Activate selective invalidation so admission consults `controls`.
    let invalidation = AppSwitchInvalidation::new(
        BTreeSet::from([(ButtonId::Forward, PressLayer::Normal)]),
        BTreeMap::new(),
    );
    input.cancel_app_switch(&invalidation);

    // Start the existing hold on the same thread that will later send its
    // trigger and release while the epoch write lock is held (`ButtonSource::OsHook`
    // is keyed by the callback thread's ID).
    let (ready_tx, ready_rx) = mpsc::channel();
    let (go_tx, go_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let contended_input = input.clone();
    let probe = thread::spawn(move || {
        let existing_hold = contended_input
            .try_hook_down(ButtonId::MiddleClick, None)
            .expect("uncontended gesture down must succeed");
        ready_tx.send(()).expect("probe ready");
        go_rx.recv().expect("probe go");
        let admitted = contended_input
            .try_hook_down(ButtonId::Back, Some(&Binding::Single(Action::BrowserBack)));
        let triggered = contended_input.try_trigger_while_pressed(&existing_hold, &Action::Copy);
        let released = contended_input.try_hook_up(None, ButtonId::MiddleClick);
        done_tx
            .send((admitted, triggered, released))
            .expect("probe result");
    });

    ready_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("probe should start the hold");
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));

    // Hold the write lock while the callback thread runs admission, trigger,
    // and release: admission must fail open (`None`) and none may wait.
    let write_guard = input
        .generations
        .controls
        .write()
        .expect("controls write lock");
    go_tx.send(()).expect("release probe");

    let (admitted, triggered, released) = done_rx
        .recv_timeout(Duration::from_millis(200))
        .expect("hook callbacks must return without waiting for the write lock");
    assert!(
        admitted.is_none(),
        "contended hook admission must fail open"
    );
    assert!(triggered, "contended trigger must queue non-blockingly");
    assert!(released, "contended release must queue non-blockingly");
    drop(write_guard);
    probe.join().expect("probe thread should finish");

    // Once the writer finishes, the queued trigger/up settle and normal
    // admission resumes.
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Triggered {
            action: Action::Copy,
            ..
        }
    ));
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Ended {
            reason: EndReason::Released,
            ..
        }
    ));

    // Once the writer finishes, normal admission resumes.
    let resumed = input
        .try_hook_down(ButtonId::Back, Some(&Binding::Single(Action::BrowserBack)))
        .expect("uncontended hook admission must succeed");
    let ButtonRuntimeEvent::Started(started) = recv_event(&received) else {
        panic!("expected resumed hook press to start");
    };
    assert_eq!(started.token, resumed);
    assert!(owner.shutdown());
}

#[test]
fn hidpp_press_queued_behind_interrupt_survives_prior_selective_epoch_bump() {
    let (sent, received) = mpsc::channel();
    let (resume, blocked) = mpsc::sync_channel(0);
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        let should_block = matches!(
            &event,
            ButtonRuntimeEvent::Started(press)
                if press.control() == &PressControl::Button(ButtonId::MiddleClick)
        );
        sent.send(event)
            .expect("test receiver should stay connected");
        if should_block {
            blocked.recv().expect("test should resume the handler");
        }
    })
    .expect("button worker should start");
    let input = owner.input();
    let session = HidppSessionId::with_epoch(&ConfigKey::legacy_model("g502"), 42);

    // Bump Back's per-session epoch as a prior profile refresh would.
    input.cancel_hidpp_buttons(
        &session,
        &BTreeSet::from([(ButtonId::Back, PressLayer::Normal)]),
    );

    // Park the worker inside an event handler so the interrupt (`CancelSource`)
    // and the fresh press after reconnect are both queued before the worker
    // drains either one.
    assert!(input.try_hook_down(ButtonId::MiddleClick, None).is_some());
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));

    input.cancel_hidpp_session(&session);
    let fresh = input
        .try_hidpp_down(
            &session,
            ButtonId::Back,
            Some(&Binding::Single(Action::Copy)),
            PressLayer::Normal,
            ActionDispatchTarget::Keyboard,
        )
        .expect("fresh press behind interrupt should enqueue");
    resume.send(()).expect("worker should still be blocked");

    let ButtonRuntimeEvent::Started(started) = recv_event(&received) else {
        panic!("fresh press queued behind CancelSource must not be dropped");
    };
    assert_eq!(started.token, fresh);
    assert!(input.is_current(&fresh));

    // Only ending the capture session clears its per-session epoch table.
    input.end_hidpp_session(&session);
    let ButtonRuntimeEvent::Ended { press, reason } = recv_event(&received) else {
        panic!("ending session must cancel active press");
    };
    assert_eq!(press.token, fresh);
    assert_eq!(reason, EndReason::Canceled(CancelReason::SourceEnded));
    assert!(
        input
            .generations
            .controls
            .read()
            .expect("controls read lock")
            .session
            .is_empty(),
        "ending a session must reclaim its per-session epoch entries"
    );
    assert!(owner.shutdown());
}

#[test]
fn shifted_layer_invalidation_keeps_unshifted_press_alive_and_cancels_shifted_press() {
    let (sent, received) = mpsc::channel();
    let mut owner = ButtonRuntimeOwner::spawn(move |event| {
        sent.send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let input = owner.input();
    let binding = long_press(Action::Copy, Action::Paste);

    let unshifted = input
        .try_hook_down_on_layer(ButtonId::Forward, Some(&binding), PressLayer::Normal)
        .expect("unshifted forward down");
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));

    let shifted_only = AppSwitchInvalidation::new(
        BTreeSet::from([(ButtonId::Forward, PressLayer::Shifted)]),
        BTreeMap::new(),
    );
    input.cancel_app_switch(&shifted_only);
    assert!(
        input.is_current(&unshifted),
        "invalidating only the shifted layer must keep an unshifted press current"
    );
    assert!(input.try_hook_up(None, ButtonId::Forward));
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Triggered {
            action: Action::Copy,
            ..
        }
    ));
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Ended {
            reason: EndReason::Released,
            ..
        }
    ));

    let shifted = input
        .try_hook_down_on_layer(
            ButtonId::Forward,
            Some(&Binding::Single(Action::Redo)),
            PressLayer::Shifted,
        )
        .expect("shifted forward down");
    assert!(matches!(
        recv_event(&received),
        ButtonRuntimeEvent::Started(_)
    ));
    input.cancel_app_switch(&shifted_only);
    assert!(!input.is_current(&shifted));
    let ButtonRuntimeEvent::Ended { press, reason } = recv_event(&received) else {
        panic!("shifted press must cancel when shifted layer is invalidated");
    };
    assert_eq!(press.token, shifted);
    assert_eq!(reason, EndReason::Canceled(CancelReason::Invalidated));
    assert!(owner.shutdown());
}

#[test]
fn queued_release_invalidated_after_checkpoint_cancels_instead_of_releasing() {
    let pressed_at = Instant::now();
    let press_for = |id, button, binding: Binding| ActivePress {
        token: PressToken::hook_for_test(id, button),
        behavior: PressBehavior::new(Some(&binding), pressed_at),
        target: ActionDispatchTarget::Keyboard,
    };
    let pending_long = press_for(1, ButtonId::Back, long_press(Action::Copy, Action::Paste));
    let ring_press = press_for(
        2,
        ButtonId::MiddleClick,
        Binding::Single(Action::ShowActionsRing),
    );
    let unchanged_long = press_for(3, ButtonId::Forward, long_press(Action::Undo, Action::Redo));

    let mut state = ButtonState::default();
    state.press(pending_long.clone());
    state.press(ring_press.clone());
    state.press(unchanged_long.clone());

    let shared = SharedGenerations::default();
    let mut observed = worker::ObservedGenerations::default();
    let mut events = Vec::new();

    // Worker completes its generation checkpoint before processing the queued releases.
    synchronize_generation(&mut state, &shared, &mut observed, &mut |event| {
        events.push(event);
    });
    assert!(events.is_empty());

    // An app switch invalidates Back and MiddleClick in the gap between the
    // worker's checkpoint and processing their queued releases.
    let invalidation = AppSwitchInvalidation::new(
        BTreeSet::from([
            (ButtonId::Back, PressLayer::Normal),
            (ButtonId::MiddleClick, PressLayer::Normal),
        ]),
        BTreeMap::new(),
    );
    shared.invalidate_app_switch(&invalidation);

    let release = |press: &ActivePress| ButtonCommand::Input {
        generation: 0,
        input: ButtonInput::Up {
            key: press.token.key.clone(),
            released_at: pressed_at + Duration::from_millis(10),
        },
    };
    // Invalidated pending long press and Actions Ring trigger must cancel
    // instead of firing the old short action or emitting `EndReason::Released`,
    // while the unchanged button still releases normally.
    for press in [&pending_long, &ring_press, &unchanged_long] {
        process_command(
            &mut state,
            release(press),
            &shared,
            observed,
            &mut |event| {
                events.push(event);
            },
        );
    }

    // Follow-up checkpoint must not double-cancel already-canceled presses.
    synchronize_generation(&mut state, &shared, &mut observed, &mut |event| {
        events.push(event);
    });

    assert_eq!(events.len(), 4);
    assert!(matches!(
        &events[0],
        ButtonRuntimeEvent::Ended {
            press,
            reason: EndReason::Canceled(CancelReason::Invalidated),
        } if press.token == pending_long.token
    ));
    assert!(matches!(
        &events[1],
        ButtonRuntimeEvent::Ended {
            press,
            reason: EndReason::Canceled(CancelReason::Invalidated),
        } if press.token == ring_press.token
    ));
    assert!(matches!(
        &events[2],
        ButtonRuntimeEvent::Triggered {
            press,
            action: Action::Undo,
        } if press.token == unchanged_long.token
    ));
    assert!(matches!(
        &events[3],
        ButtonRuntimeEvent::Ended {
            press,
            reason: EndReason::Released,
        } if press.token == unchanged_long.token
    ));
}
