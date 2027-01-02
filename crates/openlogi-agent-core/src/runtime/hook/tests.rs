//! Regression tests for OS-hook state and dispatch policy.

use super::*;
use crate::runtime::FocusBinding;
use openlogi_core::app::ProcessId;
use openlogi_core::binding::{GESTURE_SWIPE_THRESHOLD, LongPressBinding};
use openlogi_core::config::KeyModifiers;

fn token(id: u64, button: ButtonId) -> PressToken {
    PressToken::hook_for_test(id, button)
}

#[test]
fn senderless_buttons_follow_the_platform_source_policy() {
    assert_eq!(button_source_may_remap(None), !cfg!(target_os = "macos"));
}

#[test]
fn attributed_sources_still_follow_the_device_policy() {
    let trackpad = EventDevice {
        product_name: Some("Apple Internal Keyboard / Trackpad".into()),
        ..EventDevice::default()
    };
    let logitech_mouse = EventDevice {
        product_name: Some("Logitech MX Master 3".into()),
        ..EventDevice::default()
    };

    assert!(!button_source_may_remap(Some(&trackpad)));
    assert!(button_source_may_remap(Some(&logitech_mouse)));
}

fn test_dispatcher() -> (
    ActionDispatcher,
    super::super::button::ButtonRuntimeOwner,
    mpsc::Receiver<super::super::button::ButtonRuntimeEvent>,
) {
    let (events, received) = mpsc::channel();
    let owner = super::super::button::ButtonRuntimeOwner::spawn(move |event| {
        events
            .send(event)
            .expect("test receiver should stay connected");
    })
    .expect("button worker should start");
    let (action_ring, _ring_events) = tokio::sync::mpsc::unbounded_channel();
    let dispatcher = ActionDispatcher {
        executor: super::super::ActionExecutor {
            dpi_cycle: Arc::new(RwLock::new(crate::DpiCycles::default())),
            pointer_speeds: Arc::default(),
            access: crate::test_support::device_access(),
            requests: action_ring,
        },
        buttons: owner.input(),
    };
    (dispatcher, owner, received)
}

fn held(press: PressToken) -> PressPhase {
    PressPhase::HeldAsGesture {
        hold: GestureHold::new(press, Instant::now()),
    }
}

/// Already past the swipe gate, so its next long-enough motion commits.
fn held_for_swipe(press: PressToken) -> PressPhase {
    let mut hold = GestureHold::new(press, Instant::now());
    hold.swipe.backdate_hold_for_test();
    PressPhase::HeldAsGesture { hold }
}

fn ended_hold(released: Option<PressPhase>) -> Option<(PressToken, bool)> {
    match released? {
        PressPhase::HeldAsGesture { hold } => Some(hold.end()),
        _ => None,
    }
}

#[test]
fn press_transition_truth_table() {
    use EventDisposition::{PassThrough, Suppress};
    let phases = || {
        [
            (held(token(1, ButtonId::Back)), Suppress),
            (
                PressPhase::Suppressed {
                    press: token(2, ButtonId::Forward),
                },
                Suppress,
            ),
            (PressPhase::Diverted(DivertedPress::Echo), Suppress),
            (
                PressPhase::Diverted(DivertedPress::OtherDevice),
                PassThrough,
            ),
            (PressPhase::Passthrough, PassThrough),
        ]
    };
    let recorded = || {
        [None]
            .into_iter()
            .chain(phases().map(|(phase, _)| Some(phase)))
    };
    for phase in recorded() {
        for (pressed, disposition) in phases() {
            assert_eq!(pressed.disposition(), disposition, "{pressed:?}");
            let kind = std::mem::discriminant(&pressed);
            let NextPhase::Enter(next) =
                press_transition(phase.as_ref(), PressEvent::Pressed(pressed))
            else {
                panic!("a press over {phase:?} enters its own phase");
            };
            assert_eq!(std::mem::discriminant(&next), kind, "over {phase:?}");
            assert_eq!(next.disposition(), disposition, "over {phase:?}");
        }
        assert!(
            matches!(
                press_transition(phase.as_ref(), PressEvent::Released),
                NextPhase::Up
            ),
            "{phase:?}"
        );
        let interrupted = press_transition(phase.as_ref(), PressEvent::CaptureInterrupted);
        match phase {
            Some(PressPhase::HeldAsGesture { .. }) => {
                assert!(matches!(interrupted, NextPhase::Up), "{interrupted:?}");
            }
            _ => assert!(matches!(interrupted, NextPhase::Keep), "{phase:?}"),
        }
    }
}

// The mid-swipe gate itself is unit-tested on `SwipeAccumulator` in
// `openlogi-core`; these cover only what a hold adds on top.

#[test]
fn accumulate_tags_a_committed_swipe_with_the_held_press() {
    let mut presses = ButtonPresses::default();
    let press = token(1, ButtonId::Back);
    presses.press(ButtonId::Back, held_for_swipe(press.clone()));

    assert_eq!(
        presses.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0, None),
        Some((
            press.clone(),
            (ButtonId::Back, None),
            GestureDirection::Right
        ))
    );
    assert_eq!(
        presses.accumulate(50, 0, None),
        None,
        "continuing the same swipe does not repeat"
    );
    assert_eq!(
        ended_hold(presses.release(ButtonId::Back)),
        Some((press, false))
    );
}

/// Two mice, one swipe: only the mouse whose button is held may finish it.
#[test]
fn motion_from_another_mouse_does_not_swipe() {
    let mouse = |product_id| EventDevice {
        vendor_id: Some(0x046d),
        product_id: Some(product_id),
        product_name: None,
    };
    let (held, other) = (mouse(0xb03c), mouse(0xb042));
    let far = GESTURE_SWIPE_THRESHOLD + 10;
    let dpi_down = |source: Option<&EventDevice>| {
        let mut presses = ButtonPresses::default();
        let press = token(1, ButtonId::G6);
        presses.press_at(ButtonId::G6, source, held_for_swipe(press));
        presses
    };
    let swiped = |commit: Option<(PressToken, PressKey, GestureDirection)>| {
        commit.map(|(_, _, direction)| direction)
    };

    let mut presses = dpi_down(Some(&held));
    assert_eq!(swiped(presses.accumulate(far, 0, Some(&other))), None);
    assert_eq!(
        swiped(presses.accumulate(-far, 0, Some(&held))),
        Some(GestureDirection::Left),
        "the stranger's motion left nothing behind"
    );
    assert_eq!(
        swiped(dpi_down(Some(&held)).accumulate(far, 0, None)),
        Some(GestureDirection::Right),
        "unnamed motion still counts"
    );
    assert_eq!(
        swiped(dpi_down(None).accumulate(far, 0, Some(&other))),
        Some(GestureDirection::Right),
        "so does any motion under an unnamed press"
    );
}

/// Holding DPI is for swiping, so the pointer waits. Back keeps it moving.
#[test]
fn a_held_dpi_button_keeps_its_own_mouses_pointer_still() {
    let mouse = |product_id| EventDevice {
        vendor_id: Some(0x046d),
        product_id: Some(product_id),
        product_name: None,
    };
    let (g309, other) = (mouse(0xb03c), mouse(0xb042));
    let mut presses = ButtonPresses::default();
    assert!(!presses.holds_pointer(Some(&g309)));

    let press = token(1, ButtonId::G6);
    presses.press_at(ButtonId::G6, Some(&g309), held_for_swipe(press));
    assert!(presses.holds_pointer(Some(&g309)));
    assert!(presses.holds_pointer(None), "unnamed motion waits too");
    assert!(!presses.holds_pointer(Some(&other)));

    presses.release_at(ButtonId::G6, Some(&g309));
    assert!(!presses.holds_pointer(Some(&g309)));

    let press = token(2, ButtonId::Back);
    presses.press_at(ButtonId::Back, Some(&g309), held_for_swipe(press));
    assert!(!presses.holds_pointer(Some(&g309)));
}

#[test]
fn a_same_button_repress_restarts_the_stale_hold() {
    let mut presses = ButtonPresses::default();
    let now = Instant::now();
    assert!(matches!(
        presses.admit_gesture(ButtonId::Back, now),
        HoldAdmission::Begin
    ));
    presses.press(ButtonId::Back, held(token(1, ButtonId::Back)));

    let replacement = token(2, ButtonId::Back);
    assert!(
        matches!(
            presses.admit_gesture(ButtonId::Back, now),
            HoldAdmission::Begin
        ),
        "a same-button re-press is proof of a lost release"
    );
    presses.press(ButtonId::Back, held_for_swipe(replacement.clone()));
    assert_eq!(
        presses.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0, None),
        Some((replacement, (ButtonId::Back, None), GestureDirection::Right))
    );
}

#[test]
fn an_aged_hold_yields_to_a_new_buttons_press() {
    let mut presses = ButtonPresses::default();
    let pressed_at = Instant::now();
    presses.press(
        ButtonId::Back,
        PressPhase::HeldAsGesture {
            hold: GestureHold::new(token(1, ButtonId::Back), pressed_at),
        },
    );
    assert!(
        matches!(
            presses.admit_gesture(
                ButtonId::Forward,
                pressed_at + HOLD_STALE_AFTER.saturating_sub(Duration::from_millis(1))
            ),
            HoldAdmission::Refuse
        ),
        "a hold short of the horizon is still live"
    );

    let replacement = token(2, ButtonId::Forward);
    let HoldAdmission::Replace(stale) =
        presses.admit_gesture(ButtonId::Forward, pressed_at + HOLD_STALE_AFTER)
    else {
        panic!("an aged hold must yield to a new press");
    };
    assert_eq!(stale, token(1, ButtonId::Back));
    presses.press(ButtonId::Forward, held_for_swipe(replacement.clone()));
    assert_eq!(
        presses.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0, None),
        Some((
            replacement,
            (ButtonId::Forward, None),
            GestureDirection::Right
        ))
    );
    assert!(
        presses.release(ButtonId::Back).is_none(),
        "the replaced hold's late release is a stray"
    );
}

#[test]
fn begin_is_first_wins_while_a_hold_is_active() {
    let mut presses = ButtonPresses::default();
    let first = token(1, ButtonId::Back);
    presses.press(ButtonId::Back, held_for_swipe(first.clone()));
    assert!(
        matches!(
            presses.admit_gesture(ButtonId::Forward, Instant::now()),
            HoldAdmission::Refuse
        ),
        "a second press must not hijack the active hold"
    );
    // The refused press takes the single-action path instead.
    presses.press(
        ButtonId::Forward,
        PressPhase::Suppressed {
            press: token(2, ButtonId::Forward),
        },
    );

    assert_eq!(
        presses.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0, None),
        Some((
            first.clone(),
            (ButtonId::Back, None),
            GestureDirection::Right
        ))
    );
    assert!(matches!(
        presses.release(ButtonId::Forward),
        Some(PressPhase::Suppressed { .. })
    ));
    assert_eq!(
        ended_hold(presses.release(ButtonId::Back)),
        Some((first, false))
    );
}

#[test]
fn end_matches_the_held_button_and_returns_its_token() {
    let mut presses = ButtonPresses::default();
    let press = token(1, ButtonId::Back);
    presses.press(ButtonId::Back, held(press.clone()));
    assert_eq!(ended_hold(presses.release(ButtonId::Forward)), None);
    assert_eq!(
        ended_hold(presses.release(ButtonId::Back)),
        Some((press, true))
    );
}

/// The OS may drop a hold's release with the interrupt.
#[test]
fn an_interrupt_ends_the_hold_before_it_commits_a_phantom_swipe() {
    let mut presses = ButtonPresses::default();
    presses.press(ButtonId::Back, held_for_swipe(token(1, ButtonId::Back)));
    presses.press(
        ButtonId::Forward,
        PressPhase::Suppressed {
            press: token(2, ButtonId::Forward),
        },
    );
    presses.interrupt();

    assert_eq!(
        presses.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0, None),
        None
    );
    assert!(
        presses.release(ButtonId::Back).is_none(),
        "the hold's late release is a stray"
    );
    assert!(matches!(
        presses.release(ButtonId::Forward),
        Some(PressPhase::Suppressed { .. })
    ));
}

#[test]
fn invalidating_a_suppressed_press_returns_its_token() {
    let mut presses = ButtonPresses::default();
    let device = EventDevice {
        vendor_id: Some(0x046d),
        ..EventDevice::default()
    };
    let first = token(4, ButtonId::Back);
    presses.press_at(
        ButtonId::Back,
        Some(&device),
        PressPhase::Suppressed {
            press: first.clone(),
        },
    );
    let replacement = token(5, ButtonId::Back);
    let displaced = presses.press_at(
        ButtonId::Back,
        Some(&device),
        PressPhase::Suppressed {
            press: replacement.clone(),
        },
    );
    assert!(
        matches!(displaced, Some(PressPhase::Suppressed { press }) if press == first),
        "a repeated down displaces the previous suppressed press"
    );
    presses.interrupt();
    assert!(
        matches!(
            presses.take_source(ButtonId::Back, &device),
            Some(PressPhase::Suppressed { press }) if press == replacement
        ),
        "an interrupt keeps a suppressed press, and invalidation still returns its token"
    );
    assert!(presses.take_source(ButtonId::Back, &device).is_none());
}

#[test]
fn resolve_gesture_click_prefers_explicit_then_falls_back_to_default() {
    let gestures = BTreeMap::from([(
        ButtonId::Back,
        BTreeMap::from([(GestureDirection::Click, Action::Copy)]),
    )]);
    assert_eq!(
        resolve_gesture_click(&gestures, ButtonId::Back),
        Action::Copy
    );

    let off = BTreeMap::from([(
        ButtonId::Back,
        BTreeMap::from([(GestureDirection::Click, Action::None)]),
    )]);
    assert_eq!(resolve_gesture_click(&off, ButtonId::Back), Action::None);
}

#[test]
fn fail_open_press_pairs_release() {
    let release = |presses: &mut ButtonPresses, id| {
        presses
            .release(id)
            .map_or(EventDisposition::PassThrough, |press| press.disposition())
    };
    let mut presses = ButtonPresses::default();
    presses.press(
        ButtonId::Back,
        PressPhase::Suppressed {
            press: token(2, ButtonId::Back),
        },
    );
    assert_eq!(
        release(&mut presses, ButtonId::Back),
        EventDisposition::Suppress
    );
    presses.press(ButtonId::Forward, PressPhase::Passthrough);
    assert_eq!(
        release(&mut presses, ButtonId::Forward),
        EventDisposition::PassThrough
    );
    assert_eq!(
        release(&mut presses, ButtonId::Forward),
        EventDisposition::PassThrough
    );
}

#[test]
fn rejected_key_edges_fail_open() {
    assert_eq!(queued_event_disposition(true), EventDisposition::Suppress);
    assert_eq!(
        queued_event_disposition(false),
        EventDisposition::PassThrough
    );
}

#[test]
fn queued_key_action_retains_its_press_time_target() {
    let (dispatcher, mut owner, _events) = test_dispatcher();
    let key = FunctionKey::F1;
    let modifiers = KeyModifiers::default();
    let bindings = Arc::new(RwLock::new(BTreeMap::from([(
        KeyTrigger { key, modifiers },
        Action::BrowserBack,
    )])));
    let (actions, queued) = mpsc::sync_channel(1);
    let target =
        ActionDispatchTarget::SafariProcess(openlogi_core::app::ProcessId::new(417).unwrap());
    let edge = |pressed| {
        handle_key(
            KeyEvent {
                key,
                pressed,
                modifiers: KeyModifiers::default(),
            },
            &bindings,
            &actions,
            &dispatcher,
            || target,
        )
    };

    assert_eq!(edge(true), EventDisposition::Suppress);
    assert_eq!(edge(true), EventDisposition::Suppress, "full repeat queue");
    bindings.write().expect("bindings").clear();
    assert_eq!(
        queued.recv().expect("action should be queued"),
        (Action::BrowserBack, target, PressControl::Key(key))
    );
    assert_eq!(edge(true), EventDisposition::Suppress, "press-time action");
    assert_eq!(
        queued.recv().expect("repeat should be queued"),
        (Action::BrowserBack, target, PressControl::Key(key))
    );
    assert_eq!(edge(false), EventDisposition::Suppress);
    bindings
        .write()
        .expect("bindings")
        .insert(KeyTrigger { key, modifiers }, Action::Copy);
    assert!(try_queue_action(
        &actions,
        Action::Copy,
        target,
        PressControl::Key(key),
    ));
    assert_eq!(edge(true), EventDisposition::PassThrough, "full first down");
    queued.recv().expect("prefilled action");
    assert_eq!(edge(true), EventDisposition::PassThrough, "native repeat");
    assert_eq!(edge(false), EventDisposition::PassThrough);
    queued
        .try_recv()
        .expect_err("native repeat must not dispatch");
    assert!(owner.shutdown());
}

/// A held action needs the key's release, which the one-shot action queue
/// never delivers.
#[test]
fn held_actions_on_a_key_run_as_held_presses() {
    use super::super::button::ButtonRuntimeEvent;

    for action in [
        Action::DpiShift,
        Action::HoldShortcut("Ctrl+F18".parse().expect("valid chord")),
        Action::TapKeyHoldingModifiers("Alt+F19".parse().expect("valid chord")),
        Action::HoldModifier("Ctrl+Shift".parse().expect("valid modifiers")),
    ] {
        let (dispatcher, mut owner, events) = test_dispatcher();
        let key = FunctionKey::F1;
        let modifiers = KeyModifiers::default();
        let bindings = Arc::new(RwLock::new(BTreeMap::from([(
            KeyTrigger { key, modifiers },
            action,
        )])));
        let (actions, queued) = mpsc::sync_channel(1);
        let key = |pressed| {
            handle_key(
                KeyEvent {
                    key,
                    pressed,
                    modifiers,
                },
                &bindings,
                &actions,
                &dispatcher,
                ActionDispatchTarget::capture,
            )
        };

        assert_eq!(key(true), EventDisposition::Suppress);
        queued.try_recv().unwrap_err();
        assert!(matches!(
            events.recv_timeout(Duration::from_secs(1)),
            Ok(ButtonRuntimeEvent::Started(_))
        ));
        assert_eq!(key(false), EventDisposition::Suppress);
        assert!(matches!(
            events.recv_timeout(Duration::from_secs(1)),
            Ok(ButtonRuntimeEvent::Ended { .. })
        ));
        assert!(owner.shutdown());
    }
}

#[test]
fn key_bound_to_easy_switch_passes_through_without_a_firing_device() {
    // A function key carries no device, so dispatching an Easy-Switch action
    // from it would move the selected device instead of the keyboard pressed.
    let (dispatcher, mut owner, _events) = test_dispatcher();
    let key = FunctionKey::F1;
    let modifiers = KeyModifiers::default();
    let bindings = Arc::new(RwLock::new(BTreeMap::from([(
        KeyTrigger { key, modifiers },
        Action::EasySwitchChannel2,
    )])));
    let (actions, queued) = mpsc::sync_channel(1);

    assert_eq!(
        handle_key(
            KeyEvent {
                key,
                pressed: true,
                modifiers,
            },
            &bindings,
            &actions,
            &dispatcher,
            ActionDispatchTarget::capture,
        ),
        EventDisposition::PassThrough
    );
    queued.try_recv().expect_err("no action should be queued");
    assert!(owner.shutdown());
}

#[test]
fn mouse_press_uses_the_target_published_with_its_binding_not_frontmost_safari() {
    use super::super::button::ButtonRuntimeEvent;
    use openlogi_hook::PointerTarget;

    let (dispatcher, mut owner, events) = test_dispatcher();
    let hooks = Arc::new(RwLock::new(HookMaps {
        selected: DeviceHookMaps {
            bindings: BTreeMap::from([(ButtonId::Back, Action::PreviousDesktop.into())]),
            pointer: Some(PointerSelection::new(
                PointerTarget::Desktop,
                BTreeSet::from([ButtonId::Back]),
            )),
            ..DeviceHookMaps::default()
        },
        ..HookMaps::default()
    }));
    let mouse = EventDevice {
        vendor_id: Some(0x046d),
        product_name: Some("Logitech MX Master 3".into()),
        ..EventDevice::default()
    };
    assert_eq!(
        handle_button(
            ButtonId::Back,
            true,
            Some(&mouse),
            &[],
            &hooks,
            &dispatcher,
            || { panic!("pointer-scoped binding must not capture foreground Safari") }
        ),
        EventDisposition::Suppress
    );
    let ButtonRuntimeEvent::Started(press) =
        events.recv_timeout(Duration::from_secs(1)).expect("down")
    else {
        panic!("started");
    };
    assert_eq!(
        press.target(),
        ActionDispatchTarget::Pointer {
            target: PointerTarget::Desktop,
            focus: FocusBinding::Distinct,
            fallback_safari_pid: None,
        }
    );
    assert_eq!(press.start_action(), Some(&Action::PreviousDesktop));
    // Pointer movement can restore the native binding before release. The
    // suppressed down must still have a suppressed up and end its lifecycle.
    hooks
        .write()
        .expect("maps")
        .selected
        .bindings
        .insert(ButtonId::Back, Action::MouseBack.into());
    assert_eq!(
        handle_button(
            ButtonId::Back,
            false,
            Some(&mouse),
            &[],
            &hooks,
            &dispatcher,
            || { panic!("release does not retarget") }
        ),
        EventDisposition::Suppress
    );
    let ButtonRuntimeEvent::Ended { press: ended, .. } =
        events.recv_timeout(Duration::from_secs(1)).expect("up")
    else {
        panic!("ended");
    };
    assert_eq!(ended.token(), press.token());

    // The inverse crossing must not swallow the release of a native press.
    assert_eq!(
        handle_button(
            ButtonId::Back,
            true,
            Some(&mouse),
            &[],
            &hooks,
            &dispatcher,
            || None
        ),
        EventDisposition::PassThrough
    );
    hooks
        .write()
        .expect("maps")
        .selected
        .bindings
        .insert(ButtonId::Back, Action::PreviousDesktop.into());
    assert_eq!(
        handle_button(
            ButtonId::Back,
            false,
            Some(&mouse),
            &[],
            &hooks,
            &dispatcher,
            || { panic!("release does not retarget") }
        ),
        EventDisposition::PassThrough
    );
    assert!(owner.shutdown());
}

#[test]
fn pointer_press_judges_the_binding_layer_that_the_press_reads() {
    use openlogi_hook::PointerTarget;

    let mut maps = HookMaps {
        selected: DeviceHookMaps {
            bindings: BTreeMap::from([(ButtonId::Back, Action::BrowserBack.into())]),
            shift_bindings: BTreeMap::from([(ButtonId::Back, Action::Copy.into())]),
            device: Some(ConfigKey::legacy_model("mouse")),
            pointer: Some(PointerSelection::new(
                PointerTarget::Desktop,
                BTreeSet::from([ButtonId::Back]),
            )),
            ..DeviceHookMaps::default()
        },
        ..HookMaps::default()
    };
    let focus = |maps: &HookMaps, id| maps.pointer_press(id, None).map(|press| press.focus);
    assert_eq!(focus(&maps, ButtonId::Back), Some(FocusBinding::Distinct));
    assert_eq!(focus(&maps, ButtonId::Forward), Some(FocusBinding::Shared));
    // No app profile changes the G-Shift layer, so focus shares its binding
    // even where the base layer differs.
    maps.shift_held.insert(ConfigKey::legacy_model("mouse"));
    assert_eq!(
        maps.press_binding(ButtonId::Back, None).0,
        Some(Action::Copy.into())
    );
    assert_eq!(focus(&maps, ButtonId::Back), Some(FocusBinding::Shared));
    maps.selected.pointer = None;
    assert_eq!(maps.pointer_press(ButtonId::Back, None), None);
}

#[test]
fn queued_unidentified_pointer_action_retains_its_press_time_target() {
    use super::super::button::ButtonRuntimeEvent;
    use openlogi_hook::PointerTarget;
    use std::cell::Cell;

    let mouse = EventDevice {
        vendor_id: Some(0x046d),
        product_name: Some("Logitech MX Master 3".into()),
        ..EventDevice::default()
    };
    let mut routes = Vec::new();
    for (pressed_safari, later_safari, current_pointer) in [
        (ProcessId::new(417), None, PointerTarget::Unavailable),
        (None, ProcessId::new(518), PointerTarget::Unavailable),
        (
            ProcessId::new(417),
            ProcessId::new(518),
            PointerTarget::Unavailable,
        ),
        (ProcessId::new(417), None, PointerTarget::Desktop),
    ] {
        let (dispatcher, mut owner, events) = test_dispatcher();
        let hooks = Arc::new(RwLock::new(HookMaps {
            selected: DeviceHookMaps {
                bindings: BTreeMap::from([(ButtonId::Back, Action::BrowserBack.into())]),
                pointer: Some(PointerSelection::new(
                    PointerTarget::Unavailable,
                    BTreeSet::new(),
                )),
                ..DeviceHookMaps::default()
            },
            ..HookMaps::default()
        }));
        let focused_safari = Cell::new(pressed_safari);
        assert_eq!(
            handle_button(
                ButtonId::Back,
                true,
                Some(&mouse),
                &[],
                &hooks,
                &dispatcher,
                || focused_safari.get(),
            ),
            EventDisposition::Suppress
        );

        focused_safari.set(later_safari);
        let ButtonRuntimeEvent::Started(press) =
            events.recv_timeout(Duration::from_secs(1)).expect("down")
        else {
            panic!("started");
        };
        let action = press.start_action().expect("browser binding");
        let resolved = press.target().resolve_with(
            action,
            || current_pointer,
            |_| panic!("an unidentified target has no window to check"),
            || focused_safari.get(),
        );
        let mut navigation = (None, false);
        if let Some(target) = resolved {
            assert!(super::super::dispatch_browser_navigation(
                action,
                target,
                |pid, forward| {
                    assert!(!forward);
                    navigation.0 = Some(pid);
                    true
                },
                || navigation.1 = true,
            ));
        }
        routes.push(navigation);
        assert_eq!(
            handle_button(
                ButtonId::Back,
                false,
                Some(&mouse),
                &[],
                &hooks,
                &dispatcher,
                || panic!("release does not retarget"),
            ),
            EventDisposition::Suppress
        );
        assert!(owner.shutdown());
    }
    assert_eq!(
        routes,
        [
            (ProcessId::new(417), false),
            (None, true),
            (ProcessId::new(417), false),
            (None, false)
        ]
    );
}

#[test]
fn safari_target_never_relaxes_device_isolation() {
    let (dispatcher, mut owner, events) = test_dispatcher();
    let hooks = Arc::new(RwLock::new(HookMaps {
        selected: DeviceHookMaps {
            bindings: BTreeMap::from([
                (ButtonId::Back, Action::BrowserBack.into()),
                (ButtonId::Forward, Action::BrowserForward.into()),
            ]),
            ..DeviceHookMaps::default()
        },
        ..HookMaps::default()
    }));
    let sources = [
        Some(EventDevice {
            vendor_id: Some(0x045e),
            product_name: Some("Microsoft Mouse".into()),
            ..EventDevice::default()
        }),
        Some(EventDevice {
            product_name: Some("Magic Trackpad".into()),
            ..EventDevice::default()
        }),
        None,
    ];
    for source in &sources {
        // Linux/Windows filter attachment upstream and permit unknown senders.
        if source.is_none() && !cfg!(target_os = "macos") {
            continue;
        }
        for id in [ButtonId::Back, ButtonId::Forward] {
            for pressed in [true, false] {
                assert_eq!(
                    handle_button(
                        id,
                        pressed,
                        source.as_ref(),
                        &[],
                        &hooks,
                        &dispatcher,
                        || { ProcessId::new(417) }
                    ),
                    EventDisposition::PassThrough
                );
            }
        }
    }
    assert!(owner.shutdown());
    assert!(matches!(
        events.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

#[test]
fn scroll_interception_uses_the_button_source_safety_policy_and_skips_trackpads() {
    let logitech = EventDevice {
        vendor_id: Some(openlogi_hook::LOGITECH_VENDOR_ID),
        product_name: Some("Logitech MX Master".to_string()),
        ..EventDevice::default()
    };
    let trackpad = EventDevice {
        product_name: Some("Magic Trackpad".to_string()),
        ..EventDevice::default()
    };

    assert!(scroll_source_may_intercept(false, Some(&logitech)));
    assert!(!scroll_source_may_intercept(true, Some(&logitech)));
    assert!(!scroll_source_may_intercept(false, Some(&trackpad)));
    assert_eq!(
        scroll_source_may_intercept(false, None),
        !cfg!(target_os = "macos"),
        "only macOS requires callback-time device attribution"
    );
}

#[test]
fn long_press_never_passes_through_as_a_native_click() {
    let binding = Binding::LongPress(LongPressBinding::new(
        default_binding(ButtonId::Back),
        Action::MissionControl,
    ));
    assert!(!binding_is_native_click(ButtonId::Back, &binding));
}

#[test]
fn resolve_gesture_click_falls_back_when_click_is_absent() {
    let no_click = BTreeMap::from([(
        ButtonId::Back,
        BTreeMap::from([(GestureDirection::Up, Action::Copy)]),
    )]);
    assert_eq!(
        resolve_gesture_click(&no_click, ButtonId::Back),
        default_binding(ButtonId::Back)
    );

    let empty = BTreeMap::new();
    assert_eq!(
        resolve_gesture_click(&empty, ButtonId::Forward),
        default_binding(ButtonId::Forward)
    );
}

#[test]
fn held_gshift_replaces_a_gesture_button_with_its_shifted_binding() {
    let mut maps = HookMaps {
        selected: DeviceHookMaps {
            device: Some(ConfigKey::legacy_model("g502")),
            ..DeviceHookMaps::default()
        },
        ..HookMaps::default()
    };
    maps.selected
        .gestures
        .insert(ButtonId::Back, BTreeMap::new());
    maps.selected
        .shift_bindings
        .insert(ButtonId::Back, Binding::Single(Action::Copy));

    let (binding, is_gesture) = maps.press_binding(ButtonId::Back, None);
    assert!(is_gesture && binding.is_none());

    maps.shift_held.insert(ConfigKey::legacy_model("g502"));
    let (binding, is_gesture) = maps.press_binding(ButtonId::Back, None);
    assert!(!is_gesture);
    assert_eq!(binding, Some(Binding::Single(Action::Copy)));

    maps.selected
        .gestures
        .insert(ButtonId::Forward, BTreeMap::new());
    assert!(maps.press_binding(ButtonId::Forward, None).1);
}

/// A Signature M650 L connected over Bluetooth, as evdev reports it (#2158).
fn m650_bluetooth() -> EventDevice {
    EventDevice {
        vendor_id: Some(0x046d),
        product_id: Some(0xb02a),
        product_name: Some("Signature M650 L Mouse".into()),
    }
}

fn m650_route() -> openlogi_hid::DeviceRoute {
    openlogi_hid::DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb02a,
    }
}

fn m650_session(epoch: u64) -> crate::runtime::HidppSessionId {
    crate::runtime::HidppSessionId::with_epoch(&ConfigKey::legacy_model("m650"), epoch)
}

#[test]
fn a_diverted_button_is_owned_only_on_its_own_direct_device() {
    let mut diverted = DivertedButtons::default();
    diverted.record(&m650_session(7), &m650_route(), ButtonId::Back);
    assert!(diverted.owns(&m650_bluetooth(), ButtonId::Back));
    assert!(
        !diverted.owns(&m650_bluetooth(), ButtonId::Forward),
        "only what the session diverted"
    );
    let other_mouse = EventDevice {
        product_id: Some(0xb034),
        ..m650_bluetooth()
    };
    assert!(
        !diverted.owns(&other_mouse, ButtonId::Back),
        "another mouse's Back is a real press"
    );
    assert!(
        !diverted.owns(&EventDevice::default(), ButtonId::Back),
        "an unattributed source is never an echo"
    );
}

#[test]
fn a_receiver_route_names_no_echo_source_and_hidpp_only_buttons_are_not_recorded() {
    let mut diverted = DivertedButtons::default();
    let bolt = bolt_route(1);
    diverted.record(&m650_session(7), &bolt, ButtonId::Back);
    diverted.record(&m650_session(7), &m650_route(), ButtonId::DpiToggle);
    assert!(
        !diverted.owns(&m650_bluetooth(), ButtonId::Back),
        "a receiver route names no OS input identity"
    );
    assert!(
        diverted.diverted_on(&bolt, ButtonId::Back),
        "but its device's presses still never reach the OS"
    );
    assert!(!diverted.owns(&m650_bluetooth(), ButtonId::DpiToggle));
    assert!(!diverted.diverted_on(&m650_route(), ButtonId::DpiToggle));
}

#[test]
fn a_diversion_is_reported_only_for_its_own_route_while_its_session_lives() {
    let mut diverted = DivertedButtons::default();
    diverted.record(&m650_session(7), &bolt_route(2), ButtonId::MiddleClick);
    assert!(diverted.diverted_on(&bolt_route(2), ButtonId::MiddleClick));
    assert!(
        !diverted.diverted_on(&bolt_route(2), ButtonId::Back),
        "only what the session diverted"
    );
    assert!(
        !diverted.diverted_on(&bolt_route(1), ButtonId::MiddleClick),
        "another slot is another device"
    );
    diverted.release(&m650_session(7));
    assert!(!diverted.diverted_on(&bolt_route(2), ButtonId::MiddleClick));
}

#[test]
fn releasing_a_stale_epoch_keeps_its_successors_diversion() {
    let mut diverted = DivertedButtons::default();
    diverted.record(&m650_session(7), &m650_route(), ButtonId::Back);
    diverted.record(&m650_session(8), &m650_route(), ButtonId::Back);
    diverted.release(&m650_session(7));
    assert!(diverted.owns(&m650_bluetooth(), ButtonId::Back));
    diverted.release(&m650_session(8));
    assert!(!diverted.owns(&m650_bluetooth(), ButtonId::Back));
}

/// #2158: Linux 7.3 re-reports a Back the M650's capture session diverted as
/// an evdev press. The session dispatches it, so the hook must drop both
/// edges instead of running the binding a second time.
#[test]
fn an_echo_of_a_hidpp_diverted_press_is_dropped_on_both_edges() {
    use super::super::button::ButtonRuntimeEvent;
    let (dispatcher, mut owner, events) = test_dispatcher();
    let mut maps = HookMaps {
        selected: DeviceHookMaps {
            bindings: BTreeMap::from([(ButtonId::Back, Action::NextTab.into())]),
            ..DeviceHookMaps::default()
        },
        ..HookMaps::default()
    };
    maps.diverted_buttons
        .record(&m650_session(7), &m650_route(), ButtonId::Back);
    let hooks = Arc::new(RwLock::new(maps));
    let m650 = m650_bluetooth();
    for pressed in [true, false] {
        assert_eq!(
            handle_button(
                ButtonId::Back,
                pressed,
                Some(&m650),
                &[],
                &hooks,
                &dispatcher,
                || None
            ),
            EventDisposition::Suppress,
            "pressed {pressed}"
        );
    }
    assert!(
        events.recv_timeout(Duration::from_millis(200)).is_err(),
        "the capture session dispatches this press, not the hook"
    );

    let other_mouse = EventDevice {
        product_id: Some(0xb034),
        ..m650_bluetooth()
    };
    assert_eq!(
        handle_button(
            ButtonId::Back,
            true,
            Some(&other_mouse),
            &[],
            &hooks,
            &dispatcher,
            || None
        ),
        EventDisposition::Suppress
    );
    let ButtonRuntimeEvent::Started(press) =
        events.recv_timeout(Duration::from_secs(1)).expect("down")
    else {
        panic!("started");
    };
    assert_eq!(press.start_action(), Some(&Action::NextTab));
    assert_eq!(
        handle_button(
            ButtonId::Back,
            false,
            Some(&other_mouse),
            &[],
            &hooks,
            &dispatcher,
            || None
        ),
        EventDisposition::Suppress
    );
    assert!(matches!(
        events.recv_timeout(Duration::from_secs(1)).expect("up"),
        ButtonRuntimeEvent::Ended { .. }
    ));
    assert!(owner.shutdown());
}

/// Otherwise a stray native Back release would reach the desktop.
#[test]
fn an_echoed_press_keeps_its_release_after_the_session_ends() {
    let (dispatcher, mut owner, events) = test_dispatcher();
    let mut maps = HookMaps {
        selected: DeviceHookMaps {
            bindings: BTreeMap::from([(ButtonId::Back, Action::NextTab.into())]),
            ..DeviceHookMaps::default()
        },
        ..HookMaps::default()
    };
    maps.diverted_buttons
        .record(&m650_session(7), &m650_route(), ButtonId::Back);
    let hooks = Arc::new(RwLock::new(maps));
    let m650 = m650_bluetooth();
    assert_eq!(
        handle_button(
            ButtonId::Back,
            true,
            Some(&m650),
            &[],
            &hooks,
            &dispatcher,
            || None
        ),
        EventDisposition::Suppress
    );
    hooks
        .write()
        .expect("maps")
        .diverted_buttons
        .release(&m650_session(7));
    assert_eq!(
        handle_button(
            ButtonId::Back,
            false,
            Some(&m650),
            &[],
            &hooks,
            &dispatcher,
            || None
        ),
        EventDisposition::Suppress
    );
    assert!(
        events.recv_timeout(Duration::from_millis(200)).is_err(),
        "neither edge reached the button runtime"
    );
    assert!(owner.shutdown());
}

/// The route of a mouse whose OS input names no device.
fn bolt_route(slot: u8) -> openlogi_hid::DeviceRoute {
    openlogi_hid::DeviceRoute::Bolt {
        receiver_uid: "C0FFEE".into(),
        slot,
    }
}

fn mx_master_3s_diverting_middle() -> HookMaps {
    let mut maps = HookMaps {
        selected: DeviceHookMaps {
            bindings: BTreeMap::from([(ButtonId::MiddleClick, Action::ShowActionsRing.into())]),
            device: Some(ConfigKey::legacy_model("mx-master-3s")),
            ..DeviceHookMaps::default()
        },
        selected_route: Some(bolt_route(2)),
        ..HookMaps::default()
    };
    maps.diverted_buttons.record(
        &crate::runtime::HidppSessionId::with_epoch(&ConfigKey::legacy_model("mx-master-3s"), 7),
        &bolt_route(2),
        ButtonId::MiddleClick,
    );
    maps
}

/// #2381: Windows names no source for a Middle click. Once the selected MX
/// Master 3S has diverted its Middle, an OS Middle click cannot be its own, so
/// the G305 that sent it keeps its native click on both edges instead of
/// opening the 3S's Actions Ring.
#[test]
fn an_unattributed_press_of_a_button_the_selected_device_diverted_stays_native() {
    let (dispatcher, mut owner, events) = test_dispatcher();
    let hooks = Arc::new(RwLock::new(mx_master_3s_diverting_middle()));
    assert_eq!(
        handle_button(
            ButtonId::MiddleClick,
            true,
            None,
            &[],
            &hooks,
            &dispatcher,
            || None
        ),
        EventDisposition::PassThrough
    );
    // The release follows its press even when the session ends in between.
    hooks.write().expect("maps").diverted_buttons.release(
        &crate::runtime::HidppSessionId::with_epoch(&ConfigKey::legacy_model("mx-master-3s"), 7),
    );
    assert_eq!(
        handle_button(
            ButtonId::MiddleClick,
            false,
            None,
            &[],
            &hooks,
            &dispatcher,
            || None
        ),
        EventDisposition::PassThrough
    );
    assert!(
        events.recv_timeout(Duration::from_millis(200)).is_err(),
        "the selected device's binding never ran"
    );
    assert!(owner.shutdown());
}

/// Without a diversion on the selected device the unattributed press may be
/// its own, so the binding still applies.
#[cfg(not(target_os = "macos"))]
#[test]
fn an_unattributed_press_keeps_the_selected_binding_while_that_device_has_not_diverted_it() {
    use super::super::button::ButtonRuntimeEvent;
    let (dispatcher, mut owner, events) = test_dispatcher();
    let mut maps = mx_master_3s_diverting_middle();
    maps.selected_route = Some(bolt_route(1));
    let hooks = Arc::new(RwLock::new(maps));
    assert_eq!(
        handle_button(
            ButtonId::MiddleClick,
            true,
            None,
            &[],
            &hooks,
            &dispatcher,
            || None
        ),
        EventDisposition::Suppress,
        "another device's diversion says nothing about the selected one"
    );
    let ButtonRuntimeEvent::Started(press) =
        events.recv_timeout(Duration::from_secs(1)).expect("down")
    else {
        panic!("started");
    };
    assert_eq!(press.start_action(), Some(&Action::ShowActionsRing));
    hooks.write().expect("maps").selected_route = Some(bolt_route(2));
    assert_eq!(
        handle_button(
            ButtonId::MiddleClick,
            false,
            None,
            &[],
            &hooks,
            &dispatcher,
            || None
        ),
        EventDisposition::Suppress
    );
    assert!(matches!(
        events.recv_timeout(Duration::from_secs(1)).expect("up"),
        ButtonRuntimeEvent::Ended { .. }
    ));
    assert!(owner.shutdown());
}

fn assert_stale_hold_ended(
    events: &mpsc::Receiver<super::super::button::ButtonRuntimeEvent>,
    hold: &super::super::button::ActivePress,
) {
    use super::super::button::{ButtonRuntimeEvent, CancelReason, EndReason};
    assert!(matches!(
        events.recv_timeout(Duration::from_secs(1)).expect("ended"),
        ButtonRuntimeEvent::Ended {
            press,
            reason: EndReason::Canceled(CancelReason::StaleHold),
        } if press.token() == hold.token()
    ));
}

/// The refused press went native, so suppressing its release would leave the
/// button stuck down on the desktop.
#[test]
fn a_refused_gesture_press_after_a_lost_release_passes_both_edges() {
    let (dispatcher, mut owner, _events) = test_dispatcher();
    let hooks = Arc::new(RwLock::new(HookMaps {
        selected: DeviceHookMaps {
            bindings: BTreeMap::from([(ButtonId::Back, Action::NextTab.into())]),
            ..DeviceHookMaps::default()
        },
        ..HookMaps::default()
    }));
    let mouse = m650_bluetooth();
    let back = |pressed| {
        handle_button(
            ButtonId::Back,
            pressed,
            Some(&mouse),
            &[],
            &hooks,
            &dispatcher,
            || None,
        )
    };
    assert_eq!(back(true), EventDisposition::Suppress);
    // That release is lost. Back becomes a gesture button, and the runtime
    // refuses the next lifecycle.
    hooks
        .write()
        .expect("maps")
        .selected
        .gestures
        .insert(ButtonId::Back, BTreeMap::new());
    assert!(owner.shutdown());
    assert_eq!(back(true), EventDisposition::PassThrough);
    assert_eq!(back(false), EventDisposition::PassThrough);
}

/// The hold's lifecycle may hold a shortcut down, so it ends at the native
/// press.
#[test]
fn a_native_press_after_a_lost_hold_passes_both_edges() {
    use super::super::button::ButtonRuntimeEvent;
    let (dispatcher, mut owner, events) = test_dispatcher();
    let hooks = Arc::new(RwLock::new(HookMaps {
        selected: DeviceHookMaps {
            gestures: BTreeMap::from([(ButtonId::Back, BTreeMap::new())]),
            ..DeviceHookMaps::default()
        },
        ..HookMaps::default()
    }));
    let mouse = m650_bluetooth();
    let back = |pressed| {
        handle_button(
            ButtonId::Back,
            pressed,
            Some(&mouse),
            &[],
            &hooks,
            &dispatcher,
            || None,
        )
    };
    assert_eq!(back(true), EventDisposition::Suppress);
    let ButtonRuntimeEvent::Started(hold) =
        events.recv_timeout(Duration::from_secs(1)).expect("down")
    else {
        panic!("started");
    };
    // That release is lost, and Back goes back to its native click.
    hooks.write().expect("maps").selected.gestures.clear();
    assert_eq!(back(true), EventDisposition::PassThrough);
    assert_stale_hold_ended(&events, &hold);
    assert_eq!(back(false), EventDisposition::PassThrough);
    assert!(owner.shutdown());
}

#[test]
fn an_unbound_swipe_only_falls_back_after_the_button_leaves_gestures() {
    use super::super::button::ButtonRuntimeEvent;

    for removed in [false, true] {
        let (dispatcher, mut owner, events) = test_dispatcher();
        let press = dispatcher
            .buttons
            .try_hook_down(ButtonId::Back, None)
            .expect("gesture hold admitted");
        let ButtonRuntimeEvent::Started(_) = events.recv().expect("started") else {
            panic!("started");
        };
        PRESSES.with_borrow_mut(|presses| {
            presses.press(ButtonId::Back, held_for_swipe(press));
        });
        let hooks = Arc::new(RwLock::new(HookMaps {
            selected: DeviceHookMaps {
                gestures: if removed {
                    BTreeMap::new()
                } else {
                    BTreeMap::from([(
                        ButtonId::Back,
                        BTreeMap::from([(GestureDirection::Up, Action::NextTab)]),
                    )])
                },
                ..DeviceHookMaps::default()
            },
            ..HookMaps::default()
        }));
        handle_moved(GESTURE_SWIPE_THRESHOLD + 10, 0, None, &hooks, &dispatcher);
        PRESSES.with_borrow_mut(|presses| {
            presses.release(ButtonId::Back);
        });
        dispatcher.try_hook_button_up(None, ButtonId::Back);
        let mut actions = Vec::new();
        loop {
            match events
                .recv_timeout(Duration::from_secs(1))
                .expect("hold ends")
            {
                ButtonRuntimeEvent::Triggered { action, .. } => actions.push(action),
                ButtonRuntimeEvent::Ended { .. } => break,
                ButtonRuntimeEvent::Started(_) => panic!("hold already started"),
            }
        }
        assert_eq!(
            actions,
            if removed {
                vec![Action::MouseBack]
            } else {
                vec![]
            }
        );
        assert!(owner.shutdown());
    }
}

/// Left behind, the hold would turn the next press's motion into a phantom
/// swipe and dispatch it on the still-live lifecycle.
#[test]
fn a_re_press_ends_a_lost_hold_before_its_motion_commits_a_phantom_swipe() {
    use super::super::button::ButtonRuntimeEvent;
    use openlogi_core::binding::GESTURE_HOLD_FOR_SWIPE;

    let (dispatcher, mut owner, events) = test_dispatcher();
    let hooks = Arc::new(RwLock::new(HookMaps {
        selected: DeviceHookMaps {
            gestures: BTreeMap::from([(ButtonId::Back, BTreeMap::new())]),
            ..DeviceHookMaps::default()
        },
        ..HookMaps::default()
    }));
    let m650 = m650_bluetooth();
    let back = |pressed| {
        handle_button(
            ButtonId::Back,
            pressed,
            Some(&m650),
            &[],
            &hooks,
            &dispatcher,
            || None,
        )
    };
    assert_eq!(back(true), EventDisposition::Suppress);
    let ButtonRuntimeEvent::Started(hold) =
        events.recv_timeout(Duration::from_secs(1)).expect("down")
    else {
        panic!("started");
    };
    // That release is lost, and a capture session diverts Back.
    hooks.write().expect("maps").diverted_buttons.record(
        &m650_session(7),
        &m650_route(),
        ButtonId::Back,
    );
    assert_eq!(back(true), EventDisposition::Suppress);
    assert_stale_hold_ended(&events, &hold);

    thread::sleep(GESTURE_HOLD_FOR_SWIPE);
    assert_eq!(
        handle_moved(GESTURE_SWIPE_THRESHOLD + 10, 0, None, &hooks, &dispatcher),
        EventDisposition::PassThrough
    );
    assert!(
        events.recv_timeout(Duration::from_millis(200)).is_err(),
        "no swipe fired"
    );
    assert_eq!(back(false), EventDisposition::Suppress);
    assert!(owner.shutdown());
}

/// The G309 whose G6 the hook takes, over Bluetooth.
#[cfg(target_os = "macos")]
const G309: UsbId = UsbId::logitech(0xb03c);

/// Press and release button 6 on the Logitech mouse at `source` against
/// `maps`, returning both dispositions and the action the press triggered
/// while held.
#[cfg(target_os = "macos")]
fn g6_press(source: UsbId, maps: HookMaps) -> ([EventDisposition; 2], Option<Action>) {
    use super::super::button::ButtonRuntimeEvent;

    let (dispatcher, mut owner, events) = test_dispatcher();
    let hooks = Arc::new(RwLock::new(maps));
    let mouse = EventDevice {
        vendor_id: Some(source.vendor.into()),
        product_id: Some(source.product.into()),
        product_name: None,
    };
    let edges = [true, false].map(|pressed| {
        handle_button(
            ButtonId::G6,
            pressed,
            Some(&mouse),
            &[],
            &hooks,
            &dispatcher,
            || None,
        )
    });
    let mut triggered = None;
    if edges[0] == EventDisposition::Suppress {
        // Shutdown drops queued input, so see the press out first.
        loop {
            match events
                .recv_timeout(Duration::from_secs(1))
                .expect("a press ends")
            {
                ButtonRuntimeEvent::Started(_) => {}
                ButtonRuntimeEvent::Triggered { action, .. } => triggered = Some(action),
                ButtonRuntimeEvent::Ended { .. } => break,
            }
        }
    }
    assert!(owner.shutdown());
    (edges, triggered)
}

#[test]
#[cfg(target_os = "macos")]
fn g6_per_app_none_suppresses_native_edges() {
    let (edges, _) = g6_press(
        G309,
        HookMaps {
            selected: DeviceHookMaps {
                bindings: BTreeMap::from([(ButtonId::G6, Action::None.into())]),
                ..DeviceHookMaps::default()
            },
            selected_source: Some(G309),
            ..HookMaps::default()
        },
    );
    assert_eq!(edges, [EventDisposition::Suppress; 2]);
}

#[test]
#[cfg(target_os = "macos")]
fn an_unclaimed_button_six_passes_through() {
    let (edges, triggered) = g6_press(G309, HookMaps::default());
    assert_eq!(edges, [EventDisposition::PassThrough; 2]);
    assert_eq!(triggered, None);
}

#[test]
#[cfg(target_os = "macos")]
fn a_gesturing_g6_released_without_a_swipe_runs_its_click() {
    let (edges, triggered) = g6_press(G309, gesturing_g309());
    assert_eq!(edges, [EventDisposition::Suppress; 2]);
    assert_eq!(triggered, Some(Action::CycleDpiPresets));
}

#[test]
#[cfg(target_os = "macos")]
fn another_mouse_button_six_stays_native_while_g309_gestures() {
    let (edges, triggered) = g6_press(UsbId::logitech(0xb034), gesturing_g309());
    assert_eq!(edges, [EventDisposition::PassThrough; 2]);
    assert_eq!(triggered, None);
}

#[cfg(target_os = "macos")]
fn gesturing_g309() -> HookMaps {
    HookMaps {
        selected: DeviceHookMaps {
            gestures: BTreeMap::from([(
                ButtonId::G6,
                BTreeMap::from([
                    (GestureDirection::Click, Action::CycleDpiPresets),
                    (GestureDirection::Left, Action::NextDesktop),
                ]),
            )]),
            ..DeviceHookMaps::default()
        },
        selected_source: Some(G309),
        ..HookMaps::default()
    }
}

#[test]
fn a_non_runtime_press_ends_a_displaced_suppressed_press() {
    use super::super::button::ButtonRuntimeEvent;

    for diverted in [false, true] {
        let (dispatcher, mut owner, events) = test_dispatcher();
        let hooks = Arc::new(RwLock::new(HookMaps {
            selected: DeviceHookMaps {
                bindings: BTreeMap::from([(
                    ButtonId::Back,
                    Action::HoldModifier("Ctrl".parse().expect("modifiers")).into(),
                )]),
                ..DeviceHookMaps::default()
            },
            ..HookMaps::default()
        }));
        let mouse = m650_bluetooth();
        let back = |pressed| {
            handle_button(
                ButtonId::Back,
                pressed,
                Some(&mouse),
                &[],
                &hooks,
                &dispatcher,
                || None,
            )
        };
        assert_eq!(back(true), EventDisposition::Suppress);
        let ButtonRuntimeEvent::Started(press) =
            events.recv_timeout(Duration::from_secs(1)).expect("down")
        else {
            panic!("started");
        };
        // The release is lost, then the binding or capture owner changes.
        {
            let mut maps = hooks.write().expect("maps");
            maps.selected
                .bindings
                .insert(ButtonId::Back, Action::MouseBack.into());
            if diverted {
                maps.diverted_buttons
                    .record(&m650_session(7), &m650_route(), ButtonId::Back);
            }
        }
        let disposition = if diverted {
            EventDisposition::Suppress
        } else {
            EventDisposition::PassThrough
        };
        assert_eq!(back(true), disposition);
        assert_stale_hold_ended(&events, &press);
        assert_eq!(back(false), disposition);
        assert!(owner.shutdown());
    }
}

#[test]
fn function_key_repeats_and_release_follow_the_first_down() {
    use super::super::button::{ButtonRuntimeEvent, EndReason};

    let none = KeyModifiers::default();
    let ctrl = KeyModifiers {
        control: true,
        ..none
    };
    for action in [
        Action::Copy,
        Action::HoldModifier("Shift".parse().expect("modifiers")),
    ] {
        for bound_first in [false, true] {
            let (dispatcher, mut owner, events) = test_dispatcher();
            let key = FunctionKey::F5;
            let bindings = Arc::new(RwLock::new(BTreeMap::from([(
                KeyTrigger {
                    key,
                    modifiers: none,
                },
                action.clone(),
            )])));
            let (actions, queued) = mpsc::sync_channel(8);
            let modifiers = if bound_first {
                [none, ctrl, ctrl]
            } else {
                [ctrl, none, none]
            };
            let actual: Vec<_> = [true, true, false]
                .into_iter()
                .zip(modifiers)
                .map(|(pressed, modifiers)| {
                    handle_key(
                        KeyEvent {
                            key,
                            pressed,
                            modifiers,
                        },
                        &bindings,
                        &actions,
                        &dispatcher,
                        ActionDispatchTarget::capture,
                    )
                })
                .collect();
            let expected = if bound_first {
                EventDisposition::Suppress
            } else {
                EventDisposition::PassThrough
            };
            assert_eq!(
                actual, [expected; 3],
                "{action:?}, bound first: {bound_first}"
            );
            if bound_first && action.is_held() {
                let ButtonRuntimeEvent::Started(started) =
                    events.recv_timeout(Duration::from_secs(1)).expect("down")
                else {
                    panic!("started");
                };
                let ButtonRuntimeEvent::Ended {
                    press,
                    reason: EndReason::Released,
                } = events.recv_timeout(Duration::from_secs(1)).expect("up")
                else {
                    panic!("released");
                };
                assert_eq!(started.token(), press.token());
            }
            assert!(owner.shutdown());
            assert_eq!(events.try_iter().count(), 0);
            let queued: Vec<_> = queued.try_iter().map(|(action, ..)| action).collect();
            if bound_first && !action.is_held() {
                assert_eq!(queued, [action.clone(), action.clone()]);
            } else {
                assert!(queued.is_empty(), "{queued:?}");
            }
        }
    }
}

/// Each mouse the hook can name runs its own binding. Anything else runs the
/// selected device's, as it always has.
#[test]
fn a_press_runs_the_bindings_of_the_mouse_it_came_from() {
    let maps_with = |action: Action, swipe: Action| DeviceHookMaps {
        bindings: BTreeMap::from([(ButtonId::Back, action.into())]),
        gestures: BTreeMap::from([(
            ButtonId::Forward,
            BTreeMap::from([(GestureDirection::Click, swipe)]),
        )]),
        ..DeviceHookMaps::default()
    };
    let maps = HookMaps {
        selected: maps_with(Action::Copy, Action::Copy),
        others: vec![(
            UsbId::logitech(0xb03c),
            maps_with(Action::Paste, Action::Paste),
        )],
        ..HookMaps::default()
    };
    let source = |product_id| EventDevice {
        vendor_id: Some(0x046d),
        product_id: Some(product_id),
        product_name: Some("Logitech".into()),
    };
    let own = source(0xb03c);
    let unknown = source(0xc548);
    for (source, expected) in [
        (Some(&own), Action::Paste),
        (Some(&unknown), Action::Copy),
        (None, Action::Copy),
    ] {
        assert_eq!(
            maps.press_binding(ButtonId::Back, source).0,
            Some(expected.clone().into())
        );
        assert_eq!(
            resolve_gesture_click(&maps.maps_for(source).gestures, ButtonId::Forward),
            expected
        );
    }
}

/// A swipe names the mouse that is held, so it fires that mouse's action.
#[test]
fn a_committed_swipe_names_the_mouse_held() {
    let mouse = EventDevice {
        vendor_id: Some(0x046d),
        product_id: Some(0xb03c),
        product_name: Some("G309 LIGHTSPEED".into()),
    };
    let press = token(1, ButtonId::Back);
    let mut presses = ButtonPresses::default();
    presses.press_at(ButtonId::Back, Some(&mouse), held_for_swipe(press.clone()));
    assert_eq!(
        presses.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0, None),
        Some((
            press,
            (ButtonId::Back, Some(mouse)),
            GestureDirection::Right
        ))
    );
}

/// Press, release and swipe on an unselected mouse all use its own maps, and
/// what they trigger acts on that mouse rather than the selected one.
#[test]
fn an_unselected_mouse_acts_on_itself_from_press_to_release() {
    use super::super::button::ButtonRuntimeEvent;
    use openlogi_core::binding::GESTURE_HOLD_FOR_SWIPE;

    let own = DeviceHookMaps {
        gestures: BTreeMap::from([(
            ButtonId::Back,
            BTreeMap::from([
                (GestureDirection::Click, Action::CycleDpiPresets),
                (GestureDirection::Right, Action::NextDesktop),
            ]),
        )]),
        device: Some(ConfigKey::legacy_model("g309")),
        ..DeviceHookMaps::default()
    };
    let hooks = Arc::new(RwLock::new(HookMaps {
        selected: DeviceHookMaps {
            bindings: BTreeMap::from([(ButtonId::Back, Action::Copy.into())]),
            device: Some(ConfigKey::legacy_model("master")),
            ..DeviceHookMaps::default()
        },
        others: vec![(UsbId::logitech(0xb03c), own)],
        ..HookMaps::default()
    }));
    let source = |product_id| EventDevice {
        vendor_id: Some(0x046d),
        product_id: Some(product_id),
        product_name: Some("Logitech".into()),
    };
    let (dispatcher, mut owner, events) = test_dispatcher();
    let back = |mouse: &EventDevice, pressed| {
        handle_button(
            ButtonId::Back,
            pressed,
            Some(mouse),
            &[],
            &hooks,
            &dispatcher,
            || None,
        )
    };
    let next = || {
        events
            .recv_timeout(Duration::from_secs(1))
            .expect("an event")
    };
    let triggered = |event| match event {
        ButtonRuntimeEvent::Triggered { press, action } => (press.device_key().cloned(), action),
        ButtonRuntimeEvent::Started(_) | ButtonRuntimeEvent::Ended { .. } => {
            panic!("expected an action")
        }
    };
    let g309 = source(0xb03c);

    assert_eq!(back(&g309, true), EventDisposition::Suppress);
    assert!(matches!(next(), ButtonRuntimeEvent::Started(_)));
    assert_eq!(back(&g309, false), EventDisposition::Suppress);
    assert_eq!(
        triggered(next()),
        (
            Some(ConfigKey::legacy_model("g309")),
            Action::CycleDpiPresets
        )
    );
    assert!(matches!(next(), ButtonRuntimeEvent::Ended { .. }));

    assert_eq!(back(&g309, true), EventDisposition::Suppress);
    assert!(matches!(next(), ButtonRuntimeEvent::Started(_)));
    thread::sleep(GESTURE_HOLD_FOR_SWIPE);
    handle_moved(GESTURE_SWIPE_THRESHOLD + 10, 0, None, &hooks, &dispatcher);
    assert_eq!(
        triggered(next()),
        (Some(ConfigKey::legacy_model("g309")), Action::NextDesktop)
    );
    assert_eq!(back(&g309, false), EventDisposition::Suppress);
    assert!(matches!(next(), ButtonRuntimeEvent::Ended { .. }));

    // No entry names this source, so its press runs the selected mouse's.
    let unnamed = source(0xc548);
    assert_eq!(back(&unnamed, true), EventDisposition::Suppress);
    let ButtonRuntimeEvent::Started(press) = next() else {
        panic!("started");
    };
    assert_eq!(press.start_action(), Some(&Action::Copy));
    assert_eq!(press.device_key(), None);
    assert_eq!(back(&unnamed, false), EventDisposition::Suppress);
    assert!(owner.shutdown());
}
