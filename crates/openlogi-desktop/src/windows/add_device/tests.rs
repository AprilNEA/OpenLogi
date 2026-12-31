use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AppContext as _, AssetSource, Bounds, Modifiers, ScrollDelta, ScrollEvent, TestAppContext,
    point, size,
};
use openlogi_core::config::Config;
use openlogi_core::device::DeviceInventory;
use openlogi_ipc::{AgentSnapshot, AgentStatus, ForegroundApps, InventoryHealth, PROTOCOL_VERSION};
use openlogi_ui::action_icons::ActionIcons;
use tokio::sync::mpsc;

use super::*;
use crate::services::assets::AssetResolver;
use crate::state::Sources;

fn install_state(cx: &mut App) -> mpsc::UnboundedReceiver<Command> {
    let (sender, receiver) = mpsc::unbounded_channel();
    let resolver = AssetResolver::new();
    let state =
        cx.new(|_| AppState::new(Sources::in_memory(Config::ephemeral(), &resolver, sender)));
    AppState::set_global(state, cx);
    receiver
}

fn snapshot(receivers: Vec<ReceiverInfo>) -> AgentSnapshot {
    AgentSnapshot {
        status: AgentStatus {
            accessibility_granted: true,
            hook_installed: true,
            launch_at_login: false,
            inventory: InventoryHealth::Ready,
            protocol_version: PROTOCOL_VERSION,
            agent_version: "pairing-test".into(),
            input_monitoring_granted: true,
            hid_open_failures: false,
            secure_input: openlogi_ipc::SecureInput::Off,
            virtual_keyboard: openlogi_ipc::VirtualKeyboardStatus::Unsupported,
        },
        inventory: receivers
            .into_iter()
            .map(|receiver| DeviceInventory {
                receiver,
                paired: vec![],
            })
            .collect(),
        standalone: vec![],
        camera_active: false,
        pairing: None,
        foreground: ForegroundApps::default(),
        lights: Vec::new(),
        flow: openlogi_ipc::FlowStatus::default(),
        config_revision: openlogi_core::config::ConfigRevision::default(),
    }
}

fn receiver(name: &str, product_id: u16, uid: Option<&str>) -> ReceiverInfo {
    ReceiverInfo {
        name: name.into(),
        vendor_id: 0x046d,
        product_id,
        unique_id: uid.map(str::to_string),
    }
}

#[gpui::test]
fn reopening_keeps_the_selected_receiver_for_retry(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    cx.update(theme::register_builtin_themes);
    let mut commands = cx.update(install_state);
    let bolt = receiver("Bolt", 0xc548, Some("00000000AAAABBBB"));
    cx.update(|cx| {
        AppState::update(cx, |state, cx| {
            state
                .apply_agent_snapshot(&snapshot(vec![bolt.clone()]), &AssetResolver::new(), &[])
                .events
                .emit(cx);
        });
    });
    {
        let (_, visual) = cx.add_window_view(AddDeviceView::new);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let bounds = visual
            .debug_bounds("pairing-receiver-c548-00000000AAAABBBB")
            .unwrap();
        visual.simulate_click(bounds.center(), Modifiers::default());
        assert!(matches!(commands.try_recv(), Ok(Command::StartPairing(_))));
        visual.update(|window, _| window.remove_window());
    }
    cx.update(|cx| apply_state(cx, Some(PairingPhase::Failed(PairingFailure::Timeout))));
    let (_, visual) = cx.add_window_view(AddDeviceView::new);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let retry = visual
        .debug_bounds("pairing-retry")
        .expect("reopening must retain retry");
    visual.simulate_click(retry.center(), Modifiers::default());
    let Command::StartPairing(request) = commands.try_recv().unwrap() else {
        panic!("expected retry");
    };
    assert_eq!(request.selector, receiver_selector(&bolt).unwrap());
}

#[gpui::test]
fn a_refused_start_keeps_its_error_and_target_after_empty_snapshots(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    cx.update(theme::register_builtin_themes);
    let mut commands = cx.update(install_state);
    let bolt = receiver("Bolt", 0xc548, Some("00000000AAAABBBB"));
    cx.update(|cx| {
        AppState::update(cx, |state, cx| {
            state
                .apply_agent_snapshot(&snapshot(vec![bolt.clone()]), &AssetResolver::new(), &[])
                .events
                .emit(cx);
        });
    });
    let (_, visual) = cx.add_window_view(AddDeviceView::new);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let choice = visual
        .debug_bounds("pairing-receiver-c548-00000000AAAABBBB")
        .expect("the receiver is selectable");
    visual.simulate_click(choice.center(), Modifiers::default());
    let Command::StartPairing(request) = commands.try_recv().unwrap() else {
        panic!("expected the selected receiver's pairing command");
    };
    assert_eq!(request.selector, receiver_selector(&bolt).unwrap());

    // A refused StartPairing creates no agent session. Its forced refresh,
    // and later inventory updates, therefore still carry pairing: None.
    visual.update(|_, cx| {
        apply_undeliverable(cx, PairingFailure::ReceiverBusy);
        apply_state(cx, None);
        apply_state(cx, None);
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let retry = visual
        .debug_bounds("pairing-retry")
        .expect("an unchanged snapshot must not dismiss the refusal and its retry action");
    assert!(
        visual
            .debug_bounds("pairing-receiver-c548-00000000AAAABBBB")
            .is_none(),
        "the refusal must not turn back into the picker"
    );
    visual.simulate_click(retry.center(), Modifiers::default());
    let Command::StartPairing(request) = commands.try_recv().unwrap() else {
        panic!("expected a retry");
    };
    assert_eq!(request.selector, receiver_selector(&bolt).unwrap());
    visual.update(|_, cx| {
        assert!(matches!(cx.global::<PairingUi>(), PairingUi::Searching));
        assert_eq!(cx.global::<PairingSelection>().0.as_ref(), Some(&bolt));
    });
}

#[gpui::test]
fn an_agent_session_supersedes_a_command_failure_and_can_be_dismissed(cx: &mut TestAppContext) {
    for phase in [
        PairingPhase::Searching,
        PairingPhase::Failed(PairingFailure::Timeout),
    ] {
        cx.update(|cx| {
            apply_undeliverable(cx, PairingFailure::ReceiverBusy);
            apply_state(cx, None);
            assert!(matches!(
                cx.global::<PairingUi>(),
                PairingUi::CommandFailed(PairingFailure::ReceiverBusy)
            ));
            apply_state(cx, Some(phase));
            assert!(matches!(
                cx.global::<PairingUi>(),
                PairingUi::Searching | PairingUi::Failed(PairingFailure::Timeout)
            ));
            apply_state(cx, None);
            assert!(matches!(cx.global::<PairingUi>(), PairingUi::Idle));
        });
    }
}

#[gpui::test]
fn changing_receiver_waits_for_cancellation_acknowledgement(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    cx.update(theme::register_builtin_themes);
    let mut commands = cx.update(install_state);
    cx.update(|cx| apply_undeliverable(cx, PairingFailure::AlreadyActive));
    let (_, visual) = cx.add_window_view(AddDeviceView::new);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let change = visual.debug_bounds("pairing-change-receiver").unwrap();
    visual.simulate_click(change.center(), Modifiers::default());
    assert!(matches!(commands.try_recv(), Ok(Command::CancelPairing(_))));
    visual.update(|_, cx| {
        assert!(
            !matches!(cx.global::<PairingUi>(), PairingUi::Idle),
            "picker must wait for cleanup"
        );
        apply_state(cx, None);
        assert!(matches!(cx.global::<PairingUi>(), PairingUi::Cancelling));
        apply_cancelled(cx);
        assert!(matches!(cx.global::<PairingUi>(), PairingUi::Idle));
    });
}

#[gpui::test]
fn a_recovered_receiver_identity_enables_the_same_open_picker(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    cx.update(theme::register_builtin_themes);
    let mut commands = cx.update(install_state);
    let (_, visual) = cx.add_window_view(AddDeviceView::new);
    for uid in [None, Some("00000000AAAABBBB")] {
        visual.update(|_, cx| {
            AppState::update(cx, |state, cx| {
                state
                    .apply_agent_snapshot(
                        &snapshot(vec![receiver("Bolt", 0xc548, uid)]),
                        &AssetResolver::new(),
                        &[],
                    )
                    .events
                    .emit(cx);
            });
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let choice = visual.debug_bounds("pairing-receiver-c548-00000000AAAABBBB");
        assert_eq!(choice.is_some(), uid.is_some());
        if let Some(bounds) = choice {
            visual.simulate_click(bounds.center(), Modifiers::default());
        } else {
            assert!(
                commands.try_recv().is_err(),
                "missing identity must never pair by guessing"
            );
        }
    }
    let Command::StartPairing(request) = commands.try_recv().unwrap() else {
        panic!("expected selection");
    };
    assert_eq!(
        request.selector,
        ReceiverSelector::ReceiverUid {
            product_id: 0xc548,
            uid: "00000000AAAABBBB".into()
        }
    );
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        visual
            .debug_bounds("pairing-receiver-c548-00000000AAAABBBB")
            .is_none(),
        "a submitted choice must not remain clickable"
    );
}

#[gpui::test]
fn choosing_bolt_and_retrying_keep_the_explicit_target(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    cx.update(theme::register_builtin_themes);
    let mut commands = cx.update(install_state);
    let unifying = receiver("Unifying Receiver", 0xc52b, Some("11223344"));
    let bolt = receiver("Logi Bolt Receiver", 0xc548, Some("00000000AAAABBBB"));
    cx.update(|cx| {
        AppState::update(cx, |state, cx| {
            state
                .apply_agent_snapshot(
                    &snapshot(vec![unifying.clone(), bolt.clone()]),
                    &AssetResolver::new(),
                    &[],
                )
                .events
                .emit(cx);
        });
    });
    let (_, cx) = cx.add_window_view(AddDeviceView::new);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let choice = cx
        .debug_bounds("pairing-receiver-c548-00000000AAAABBBB")
        .expect("Bolt choice rendered beside Unifying");
    cx.simulate_click(choice.center(), Modifiers::default());
    let Command::StartPairing(request) = commands
        .try_recv()
        .expect("selection sends a pairing command")
    else {
        panic!("expected StartPairing");
    };
    assert_eq!(request.selector, receiver_selector(&bolt).unwrap());

    // Inventory order/liveness may change while a pairing attempt is active.
    // Retry must retain the chosen identity, never silently use Unifying.
    cx.update(|_, cx| {
        AppState::update(cx, |state, cx| {
            state
                .apply_agent_snapshot(&snapshot(vec![unifying]), &AssetResolver::new(), &[])
                .events
                .emit(cx);
        });
        apply_state(
            cx,
            Some(PairingPhase::Failed(PairingFailure::ReceiverNotFound)),
        );
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let retry = cx
        .debug_bounds("pairing-retry")
        .expect("failure offers retry");
    cx.simulate_click(retry.center(), Modifiers::default());
    let Command::StartPairing(request) =
        commands.try_recv().expect("retry sends a pairing command")
    else {
        panic!("expected StartPairing");
    };
    assert_eq!(request.selector, receiver_selector(&bolt).unwrap());
    cx.update(|_, cx| {
        assert_eq!(cx.global::<PairingSelection>().0.as_ref(), Some(&bolt));
    });
}

#[test]
fn only_identified_receivers_can_be_selected() {
    assert!(receiver_selector(&receiver("Direct mouse", 0xb023, Some("mouse"))).is_none());
    assert!(receiver_selector(&receiver("Unifying", 0xc52b, None)).is_none());
    assert!(receiver_selector(&receiver("Bolt", 0xc548, Some(""))).is_none());
    assert!(matches!(
        receiver_selector(&receiver("Unifying", 0xc52b, Some("11223344"))),
        Some(ReceiverSelector::ReceiverUid {
            product_id: 0xc52b,
            ..
        })
    ));
}

#[gpui::test]
fn empty_receiver_hotplug_updates_the_picker(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(theme::register_builtin_themes);
    let mut commands = cx.update(install_state);
    let (_, cx) = cx.add_window_view(AddDeviceView::new);
    let bolt = receiver("Logi Bolt Receiver", 0xc548, Some("00000000AAAABBBB"));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds("pairing-receiver-c548-00000000AAAABBBB")
            .is_none()
    );
    cx.update(|_, cx| {
        AppState::update(cx, |state, cx| {
            let snapshot = snapshot(vec![bolt.clone()]);
            let changes = state.apply_agent_snapshot(&snapshot, &AssetResolver::new(), &[]);
            assert!(changes.events.contains(&StateEvent::InventoryChanged));
            changes.events.emit(cx);
            assert!(
                state
                    .apply_agent_snapshot(&snapshot, &AssetResolver::new(), &[])
                    .events
                    .is_empty()
            );
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds("pairing-receiver-c548-00000000AAAABBBB")
            .is_some()
    );
    assert!(
        commands.try_recv().is_err(),
        "hotplug must not begin pairing without a choice"
    );
}

#[gpui::test]
fn opening_waits_for_a_receiver_choice(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(theme::register_builtin_themes);
    let mut commands = cx.update(install_state);
    cx.update(open);
    cx.run_until_parked();
    assert!(
        commands.try_recv().is_err(),
        "opening Add Device must not pair on the first enumerated receiver"
    );
}

/// More discovered devices than the 520 × 400 window shows at once.
fn long_device_list() -> Vec<FoundDevice> {
    (0..12u8)
        .map(|n| FoundDevice {
            address: [0, 0, 0, 0, 0, n],
            name: format!("Keyboard {n}"),
        })
        .collect()
}

#[gpui::test]
fn cancel_stays_in_the_bottom_bar_below_a_long_device_list(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    cx.update(theme::register_builtin_themes);
    let mut commands = cx.update(install_state);
    cx.update(|cx| apply_state(cx, Some(PairingPhase::Found(long_device_list()))));
    let (_, cx) = cx.add_window_view(AddDeviceView::new);
    let viewport = Bounds::new(point(px(0.), px(0.)), size(px(520.), px(400.)));
    cx.simulate_resize(viewport.size);
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let cancel = cx
        .debug_bounds("pairing-cancel")
        .expect("a running search offers Cancel");
    assert!(
        viewport.contains(&cancel.origin) && viewport.contains(&cancel.bottom_right()),
        "the list must scroll above Cancel, not push it off {viewport:?}: {cancel:?}"
    );
    assert!(
        cancel.left() > viewport.center().x && cancel.size.width < viewport.size.width / 4.,
        "Cancel is a right-aligned secondary button, not a full-width bar: {cancel:?}"
    );
    cx.simulate_click(cancel.center(), Modifiers::default());
    assert!(matches!(commands.try_recv(), Ok(Command::CancelPairing(_))));
}

/// A step taller than the window scrolls under the app's scrollbar, or
/// nothing says it continues. The scroll owner spans the window, so the bar
/// sits on the window's right edge, not 24 px inside it, and the rows keep
/// the page inset inside the owner.
#[gpui::test]
fn a_long_device_list_scrolls_under_a_scrollbar_on_the_window_edge(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    cx.update(theme::register_builtin_themes);
    let _commands = cx.update(install_state);
    cx.update(|cx| apply_state(cx, Some(PairingPhase::Found(long_device_list()))));
    let (_, cx) = cx.add_window_view(AddDeviceView::new);
    let viewport = Bounds::new(point(px(0.), px(0.)), size(px(520.), px(400.)));
    cx.simulate_resize(viewport.size);
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let bar = cx
        .debug_bounds("scrollbar-overlay")
        .expect("the step content has a scrollbar");
    assert_eq!(
        (bar.left(), bar.right()),
        (viewport.left(), viewport.right()),
        "the scrollbar spans the window, so it sits on the window edge: {bar:?}"
    );
    let cancel = cx
        .debug_bounds("pairing-cancel")
        .expect("a running search offers Cancel");
    assert!(
        bar.bottom() <= cancel.top(),
        "the scroll region ends above the action bar: {bar:?}, {cancel:?}"
    );

    let first = cx
        .debug_bounds("pairing-device-000000000000")
        .expect("the first device is listed");
    assert!(
        bar.contains(&first.center()),
        "the first device starts in view: {bar:?}, {first:?}"
    );
    let inset = first.left() - bar.left();
    assert!(
        inset > px(0.) && bar.right() - first.right() == inset,
        "rows keep the same page inset on both sides inside the scroll owner: {bar:?}, {first:?}"
    );

    cx.simulate_event(ScrollEvent {
        position: bar.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-60.))),
        ..Default::default()
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let scrolled = cx
        .debug_bounds("pairing-device-000000000000")
        .expect("the first device is still listed");
    assert!(
        scrolled.top() < first.top(),
        "the wheel scrolls the rows under the bar: {first:?} -> {scrolled:?}"
    );
}

#[gpui::test]
fn cancel_before_choosing_a_receiver_closes_the_window(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    cx.update(theme::register_builtin_themes);
    let mut commands = cx.update(install_state);
    let (_, visual) = cx.add_window_view(AddDeviceView::new);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let cancel = visual
        .debug_bounds("pairing-cancel")
        .expect("the receiver picker offers Cancel");
    visual.simulate_click(cancel.center(), Modifiers::default());
    assert!(cx.windows().is_empty(), "Cancel closes the picker's window");
    assert!(
        commands.try_recv().is_err(),
        "with no session there is nothing for the agent to cancel"
    );
}

#[gpui::test]
fn change_receiver_clears_a_failure_without_an_agent_session(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    cx.update(theme::register_builtin_themes);
    let mut commands = cx.update(install_state);
    cx.update(|cx| apply_undeliverable(cx, PairingFailure::WatcherUnavailable));
    let (_, cx) = cx.add_window_view(AddDeviceView::new);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let change = cx
        .debug_bounds("pairing-change-receiver")
        .expect("failure offers a receiver change");
    cx.simulate_click(change.center(), Modifiers::default());
    cx.update(|_, cx| {
        assert!(matches!(cx.global::<PairingUi>(), PairingUi::Cancelling));
        apply_cancelled(cx);
        assert!(matches!(cx.global::<PairingUi>(), PairingUi::Idle));
    });
    assert!(matches!(commands.try_recv(), Ok(Command::CancelPairing(_))));
}

/// Clicking a receiver focuses its row, and the next step removes that row.
/// The window takes focus back, so Tab starts from the new step's first
/// control instead of staying on a control that is gone.
#[gpui::test]
fn a_new_step_takes_focus_back_from_the_clicked_receiver(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(theme::register_builtin_themes);
    let mut commands = cx.update(install_state);
    let bolt = receiver("Bolt", 0xc548, Some("00000000AAAABBBB"));
    cx.update(|cx| {
        AppState::update(cx, |state, cx| {
            state
                .apply_agent_snapshot(&snapshot(vec![bolt]), &AssetResolver::new(), &[])
                .events
                .emit(cx);
        });
    });
    let (view, cx) = cx.add_window_view(AddDeviceView::new);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let choice = cx
        .debug_bounds("pairing-receiver-c548-00000000AAAABBBB")
        .expect("the receiver is selectable");
    cx.simulate_click(choice.center(), Modifiers::default());
    assert!(matches!(commands.try_recv(), Ok(Command::StartPairing(_))));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| {
        assert!(
            view.read(cx).focus_handle.is_focused(window),
            "focus must not stay on the receiver row the search replaced"
        );
    });
}

#[test]
fn mouse_pairing_click_icons_are_embedded() {
    for click in [Click::Left, Click::Right] {
        let path = click_icon(click);
        let loaded = ActionIcons.load(path);
        assert!(
            matches!(loaded, Ok(Some(_))),
            "missing embedded asset for {path}"
        );
        let bytes = loaded.unwrap().unwrap();
        let content = std::str::from_utf8(&bytes).expect("valid utf-8 svg");
        assert!(content.contains("<svg"), "asset {path} should be an SVG");
    }
}

#[test]
fn mouse_pairing_click_icon_resolves_text_color() {
    let text_primary = gpui::hsla(0.5, 0.5, 0.5, 1.0);
    let pal = Palette {
        page: gpui::hsla(0., 0., 0., 1.),
        panel: gpui::hsla(0., 0., 0., 1.),
        control: gpui::hsla(0., 0., 0., 1.),
        control_hover: gpui::hsla(0., 0., 0., 1.),
        control_active: gpui::hsla(0., 0., 0., 1.),
        muted: gpui::hsla(0., 0., 0., 1.),
        border: gpui::hsla(0., 0., 0., 1.),
        text_primary,
        text_muted: gpui::hsla(0., 0., 0., 1.),
        card_radius: gpui::px(8.),
        control_radius: gpui::px(4.),
        ring: gpui::hsla(0., 0., 0., 1.),
        text_danger: gpui::hsla(0., 0., 0., 1.),
    };
    for click in [Click::Left, Click::Right] {
        let mut icon = click_icon_svg(click, pal);
        assert_eq!(
            icon.style().text.color,
            Some(text_primary),
            "click icon SVG must resolve text color so GPUI paints its path"
        );
    }
}

#[test]
fn spoken_click_sequence_formats_correctly() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let clicks = [Click::Left, Click::Right, Click::Left];
    let spoken = spoken_click_sequence(&clicks);
    assert_eq!(spoken, "1. Left Click, 2. Right Click, 3. Left Click");
}

struct PointerPasskeyHarness {
    method: PasskeyMethod,
    pal: Palette,
}

impl Render for PointerPasskeyHarness {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        passkey_panel(&self.method, self.pal)
    }
}

#[gpui::test]
fn pointer_passkey_panel_renders(cx: &mut TestAppContext) {
    let pal = cx.update(|cx| {
        gpui_kit::init(cx);
        theme::register_builtin_themes(cx);
        theme::palette(cx)
    });
    let method = PasskeyMethod::Pointer {
        passkey: "123".into(),
        clicks: vec![Click::Left, Click::Right, Click::Left],
    };
    let (_view, cx) = cx.add_window_view(|_, _| PointerPasskeyHarness { method, pal });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let bounds = cx
        .debug_bounds("passkey-sequence")
        .expect("passkey sequence must be laid out and painted");
    assert!(bounds.size.width > gpui::px(0.));
    assert!(bounds.size.height > gpui::px(0.));
}

#[gpui::test]
fn escape_cancels_a_search_and_closes_the_idle_picker(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(theme::register_builtin_themes);
    cx.update(crate::app::menu::install);
    let mut commands = cx.update(install_state);
    cx.update(|cx| apply_state(cx, Some(PairingPhase::Searching)));
    cx.update(open);
    cx.run_until_parked();
    let handle = cx.update(|cx| {
        cx.global::<windows::WindowRegistry>()
            .add_device
            .handle()
            .unwrap()
    });
    let mut visual = gpui::VisualTestContext::from_window(handle.into(), cx);
    visual.update(|window, cx| window.draw(cx).clear(cx));

    visual.simulate_keystrokes("escape");
    assert!(matches!(commands.try_recv(), Ok(Command::CancelPairing(_))));

    visual.update(|_, cx| {
        apply_state(cx, None);
        apply_cancelled(cx);
    });
    visual.simulate_keystrokes("escape");
    assert!(
        cx.update(|cx| cx.windows().is_empty()),
        "Escape on the receiver picker closes the window, as Cancel does"
    );
}

const BOLT_ROW: &str = "pairing-receiver-c548-00000000AAAABBBB";

fn show_receivers(cx: &mut App, receivers: Vec<ReceiverInfo>) {
    AppState::update(cx, |state, cx| {
        state
            .apply_agent_snapshot(&snapshot(receivers), &AssetResolver::new(), &[])
            .events
            .emit(cx);
    });
}

fn unifying_receiver() -> ReceiverInfo {
    receiver("Unifying Receiver", 0xc52b, Some("11223344"))
}

/// The window as [`open`] builds it, so Tab and Escape are bound as they are in
/// the app, at its real size.
fn opened_window(
    cx: &mut TestAppContext,
    phase: Option<PairingPhase>,
) -> (gpui::VisualTestContext, mpsc::UnboundedReceiver<Command>) {
    cx.update(gpui_kit::init);
    cx.update(theme::register_builtin_themes);
    cx.update(crate::app::menu::install);
    let commands = cx.update(install_state);
    cx.update(|cx| {
        let bolt = receiver("Logi Bolt Receiver", 0xc548, Some("00000000AAAABBBB"));
        show_receivers(cx, vec![unifying_receiver(), bolt]);
        apply_state(cx, phase);
        open(cx);
    });
    cx.run_until_parked();
    let handle = cx.update(|cx| {
        cx.global::<windows::WindowRegistry>()
            .add_device
            .handle()
            .unwrap()
    });
    let mut visual = gpui::VisualTestContext::from_window(handle.into(), cx);
    visual.simulate_resize(size(px(520.), px(400.)));
    redraw(&mut visual);
    (visual, commands)
}

fn redraw(cx: &mut gpui::VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

fn show_phase(cx: &mut gpui::VisualTestContext, phase: PairingPhase) {
    cx.update(|_, cx| apply_state(cx, Some(phase)));
    redraw(cx);
}

/// Store the largest interface scale. Setting it on the window alone would not
/// last: the view applies the stored one in every frame.
fn enlarge(cx: &mut gpui::VisualTestContext) {
    let normal = cx.update(|window, _| window.rem_size());
    cx.update(|_, cx| {
        AppState::update(cx, |state, cx| {
            state
                .commit_ui_scale(openlogi_core::config::UiScale::ExtraLarge)
                .emit(cx);
        });
    });
    redraw(cx);
    assert_eq!(
        cx.update(|window, _| window.rem_size()),
        normal * 1.25,
        "the window draws at 125%"
    );
}

/// Press and release each key: a button acts when the key comes up.
fn press(cx: &mut gpui::VisualTestContext, keys: &str) {
    for key in keys.split(' ') {
        let keystroke = cx.update(|_, cx| {
            gpui::Keystroke::parse_with_os(key, cx.platform_info().os).expect("a valid key")
        });
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        redraw(cx);
    }
}

/// The last byte of the address the window asked the agent to pair.
fn paired_row(commands: &mut mpsc::UnboundedReceiver<Command>) -> Option<u8> {
    match commands.try_recv() {
        Ok(Command::PairDevice(request)) => Some(request.address[5]),
        Ok(_) => panic!("only a device choice was expected"),
        Err(_) => None,
    }
}

/// The product id of the receiver the window asked the agent to search on.
fn searched_receiver(commands: &mut mpsc::UnboundedReceiver<Command>) -> Option<u16> {
    match commands.try_recv() {
        Ok(Command::StartPairing(request)) => match request.selector {
            ReceiverSelector::ReceiverUid { product_id, .. } => Some(product_id),
            _ => panic!("the picker names receivers by uid"),
        },
        Ok(_) => panic!("only a receiver choice was expected"),
        Err(_) => None,
    }
}

#[gpui::test]
fn the_flow_can_be_walked_with_the_keyboard_alone(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (mut cx, mut commands) = opened_window(cx, None);

    press(&mut cx, "down down enter");
    assert_eq!(searched_receiver(&mut commands), Some(0xc548));

    show_phase(&mut cx, PairingPhase::Found(long_device_list()));
    press(&mut cx, "enter");
    assert_eq!(
        paired_row(&mut commands),
        None,
        "a device is paired only once the user has moved to it"
    );
    press(&mut cx, "down enter");
    assert_eq!(paired_row(&mut commands), Some(0));
}

#[gpui::test]
fn arrow_keys_move_through_the_found_devices(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (mut cx, mut commands) = opened_window(cx, Some(PairingPhase::Found(long_device_list())));
    for (key, row) in [
        ("down", 0),
        ("down", 1),
        ("down", 2),
        ("up", 1),
        ("home", 0),
        ("up", 0),
        ("end", 11),
        ("down", 11),
        ("shift-tab", 10),
        ("up", 9),
        ("tab", 10),
        ("down", 11),
    ] {
        press(&mut cx, key);
        press(&mut cx, "enter");
        assert_eq!(paired_row(&mut commands), Some(row), "after {key}");
    }
}

#[gpui::test]
fn the_first_arrow_key_enters_the_list_from_its_near_end(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (mut cx, mut commands) = opened_window(cx, Some(PairingPhase::Searching));
    for (key, row) in [("down", 0), ("home", 0), ("up", 11), ("end", 11)] {
        show_phase(&mut cx, PairingPhase::Found(long_device_list()));
        press(&mut cx, key);
        press(&mut cx, "enter");
        assert_eq!(paired_row(&mut commands), Some(row), "after {key}");
        show_phase(&mut cx, PairingPhase::Searching);
    }
}

#[gpui::test]
fn a_modified_arrow_key_leaves_the_focus_where_it_is(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (mut cx, mut commands) = opened_window(cx, Some(PairingPhase::Found(long_device_list())));
    press(&mut cx, "down");
    for key in ["ctrl-down", "alt-down", "shift-down", "ctrl-end"] {
        press(&mut cx, key);
        press(&mut cx, "enter");
        assert_eq!(paired_row(&mut commands), Some(0), "after {key}");
    }
}

/// A search keeps finding devices while the user chooses one.
#[gpui::test]
fn a_device_found_later_does_not_move_the_focus(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let devices = long_device_list();
    let found = |range: std::ops::Range<usize>| PairingPhase::Found(devices[range].to_vec());
    let (mut cx, mut commands) = opened_window(cx, Some(found(4..6)));
    press(&mut cx, "down down");
    for range in [4..9, 0..9] {
        show_phase(&mut cx, found(range.clone()));
        press(&mut cx, "enter");
        assert_eq!(paired_row(&mut commands), Some(5), "with {range:?} listed");
    }
    press(&mut cx, "up enter");
    assert_eq!(paired_row(&mut commands), Some(4));
}

#[gpui::test]
fn keyboard_focus_stays_in_view_in_a_long_list(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (mut cx, _commands) = opened_window(cx, Some(PairingPhase::Found(long_device_list())));
    for (keys, selector) in [
        ("end", "pairing-device-00000000000b"),
        ("home", "pairing-device-000000000000"),
        ("tab tab tab tab tab tab tab", "pairing-device-000000000007"),
        (
            "shift-tab shift-tab shift-tab",
            "pairing-device-000000000004",
        ),
        ("down down down down", "pairing-device-000000000008"),
    ] {
        press(&mut cx, keys);
        let list = cx.debug_bounds("scrollbar-overlay").expect("a scrollbar");
        let row = cx.debug_bounds(selector).expect("the row is listed");
        assert!(
            list.top() <= row.top() && row.bottom() <= list.bottom(),
            "{selector} after {keys}: {row:?} is outside {list:?}"
        );
    }
}

/// Scrolling under the pointer between press and release would lose the click.
#[gpui::test]
fn pressing_a_cut_off_row_does_not_scroll_it(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (mut cx, mut commands) = opened_window(cx, Some(PairingPhase::Found(long_device_list())));
    let list = cx.debug_bounds("scrollbar-overlay").expect("a scrollbar");
    let selector = "pairing-device-000000000003";
    let row = cx.debug_bounds(selector).expect("the row is listed");
    // Leave the top third of the row in view.
    let hidden = row.size.height * 2. / 3.;
    cx.simulate_event(ScrollEvent {
        position: list.center(),
        delta: ScrollDelta::Pixels(point(px(0.), list.bottom() - row.bottom() + hidden)),
        ..Default::default()
    });
    redraw(&mut cx);
    let before = cx.debug_bounds(selector).expect("the row is listed");
    assert!(before.top() < list.bottom() && list.bottom() < before.bottom());

    let visible = point(before.center().x, before.top() + px(2.));
    cx.simulate_mouse_down(visible, gpui::MouseButton::Left, Modifiers::default());
    redraw(&mut cx);
    assert_eq!(cx.debug_bounds(selector), Some(before));
    cx.simulate_mouse_up(visible, gpui::MouseButton::Left, Modifiers::default());
    assert_eq!(paired_row(&mut commands), Some(3));
}

/// Unplugging a receiver removes its row without a new step.
#[gpui::test]
fn the_keyboard_survives_unplugging_the_focused_receiver(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (mut cx, mut commands) = opened_window(cx, None);
    press(&mut cx, "tab tab");
    cx.update(|_, cx| show_receivers(cx, vec![unifying_receiver()]));
    redraw(&mut cx);
    assert!(cx.debug_bounds(BOLT_ROW).is_none());

    press(&mut cx, "tab");
    press(&mut cx, "enter");
    assert_eq!(searched_receiver(&mut commands), Some(0xc52b));
}

#[gpui::test]
fn keyboard_focus_stays_in_view_in_a_long_receiver_list(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (mut cx, _commands) = opened_window(cx, None);
    let receivers = (0..12u8)
        .map(|n| receiver("Bolt", 0xc548, Some(&format!("{n:016X}"))))
        .collect();
    cx.update(|_, cx| show_receivers(cx, receivers));
    redraw(&mut cx);

    press(&mut cx, "end");
    let list = cx.debug_bounds("scrollbar-overlay").expect("a scrollbar");
    let row = cx
        .debug_bounds("pairing-receiver-c548-000000000000000B")
        .expect("the last receiver is listed");
    assert!(
        list.top() <= row.top() && row.bottom() <= list.bottom(),
        "{row:?} is outside {list:?}"
    );
}

/// At the window minimum and 125% scale, keyboard focus reaches the last
/// device row and the bottom Cancel action.
#[gpui::test]
fn keyboard_reaches_the_last_device_and_cancel_at_extra_large_scale(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (mut cx, mut commands) = opened_window(cx, Some(PairingPhase::Found(long_device_list())));
    enlarge(&mut cx);

    press(&mut cx, "end");
    let list = cx.debug_bounds("scrollbar-overlay").expect("a scrollbar");
    let last_row = cx
        .debug_bounds("pairing-device-00000000000b")
        .expect("the last device is listed");
    assert!(
        list.top() <= last_row.top() && last_row.bottom() <= list.bottom(),
        "{last_row:?} after End is outside {list:?}"
    );

    press(&mut cx, "tab");
    let viewport = Bounds::new(point(px(0.), px(0.)), size(px(520.), px(400.)));
    let cancel = cx.debug_bounds("pairing-cancel").expect("Cancel is listed");
    assert!(
        list.bottom() <= cancel.top(),
        "the list ends above Cancel: {list:?}, {cancel:?}"
    );
    assert!(
        viewport.contains(&cancel.origin) && viewport.contains(&cancel.bottom_right()),
        "Cancel stays in the minimum window at 125%: {cancel:?} vs {viewport:?}"
    );
    press(&mut cx, "enter");
    assert!(
        matches!(commands.try_recv(), Ok(Command::CancelPairing(_))),
        "Enter on Cancel ends the search"
    );
}

/// At the window minimum and 125% scale, keyboard focus reaches the last
/// receiver row while Cancel stays on screen.
#[gpui::test]
fn keyboard_reaches_the_last_receiver_at_extra_large_scale(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (mut cx, _commands) = opened_window(cx, None);
    let receivers = (0..12u8)
        .map(|n| receiver("Bolt", 0xc548, Some(&format!("{n:016X}"))))
        .collect();
    cx.update(|_, cx| show_receivers(cx, receivers));
    enlarge(&mut cx);

    press(&mut cx, "end");
    let list = cx.debug_bounds("scrollbar-overlay").expect("a scrollbar");
    let row = cx
        .debug_bounds("pairing-receiver-c548-000000000000000B")
        .expect("the last receiver is listed");
    assert!(
        list.top() <= row.top() && row.bottom() <= list.bottom(),
        "{row:?} after End is outside {list:?}"
    );

    let viewport = Bounds::new(point(px(0.), px(0.)), size(px(520.), px(400.)));
    let cancel = cx.debug_bounds("pairing-cancel").expect("Cancel is listed");
    assert!(
        list.bottom() <= cancel.top(),
        "the list ends above Cancel: {list:?}, {cancel:?}"
    );
    assert!(
        viewport.contains(&cancel.origin) && viewport.contains(&cancel.bottom_right()),
        "Cancel stays in the minimum window at 125%: {cancel:?} vs {viewport:?}"
    );
}

#[gpui::test]
fn the_wheel_still_scrolls_away_from_the_focused_row(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (mut cx, _commands) = opened_window(cx, Some(PairingPhase::Found(long_device_list())));
    press(&mut cx, "down");
    let list = cx.debug_bounds("scrollbar-overlay").expect("a scrollbar");
    let selector = "pairing-device-000000000000";
    let before = cx.debug_bounds(selector).expect("the row is listed");
    cx.simulate_event(ScrollEvent {
        position: list.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-200.))),
        ..Default::default()
    });
    redraw(&mut cx);
    // A frame the wheel did not cause, with the arrow key still the last key.
    show_phase(
        &mut cx,
        PairingPhase::Found(long_device_list()[..11].to_vec()),
    );
    let after = cx.debug_bounds(selector).expect("the row is listed");
    assert_eq!(after.top(), before.top() - px(200.));
}

fn keyboard_passkey() -> PairingUi {
    PairingUi::Passkey(PasskeyMethod::Keyboard("123456".into()))
}

fn found(count: usize) -> PairingUi {
    PairingUi::Found(long_device_list()[..count].to_vec())
}

#[test]
fn a_search_keeps_its_start_while_devices_are_found() {
    let start = Instant::now();
    let later = start + Duration::from_secs(12);
    let clock = StageClock::default()
        .advance(&PairingUi::Searching, start)
        .advance(&found(1), later)
        .advance(&found(2), later);
    assert_eq!(clock.running, Some((TimedStage::Search, start)));
    assert_eq!(clock.seconds_left(later), Some(18));
}

#[test]
fn the_passkey_gets_a_clock_of_its_own() {
    let start = Instant::now();
    let picked = start + Duration::from_secs(25);
    let asked = picked + Duration::from_secs(1);
    let clock = StageClock::default()
        .advance(&PairingUi::Searching, start)
        .advance(&PairingUi::Pairing, picked);
    assert_eq!(clock.running, None, "waiting on the receiver is not timed");
    let clock = clock.advance(&keyboard_passkey(), asked);
    assert_eq!(clock.running, Some((TimedStage::Passkey, asked)));
    assert_eq!(clock.seconds_left(asked), Some(30));
}

#[test]
fn seconds_left_round_up_and_stop_at_zero() {
    let start = Instant::now();
    let clock = StageClock::default().advance(&PairingUi::Searching, start);
    assert_eq!(clock.seconds_left(start), Some(30));
    assert_eq!(
        clock.seconds_left(start + Duration::from_millis(100)),
        Some(30)
    );
    assert_eq!(
        clock.seconds_left(start + Duration::from_millis(29_100)),
        Some(1)
    );
    assert_eq!(clock.seconds_left(start + Duration::from_secs(30)), Some(0));
    assert_eq!(clock.seconds_left(start + Duration::from_secs(45)), Some(0));
    assert_eq!(StageClock::default().seconds_left(start), None);
}

#[test]
fn only_a_failure_at_the_end_of_a_step_counts_as_run_out() {
    let start = Instant::now();
    let failure = PairingUi::Failed(PairingFailure::Device { code: 0x02 });
    for (step, stage) in [
        (PairingUi::Searching, TimedStage::Search),
        (keyboard_passkey(), TimedStage::Passkey),
    ] {
        let clock = StageClock::default().advance(&step, start);
        let early = clock.advance(&failure, start + Duration::from_secs(10));
        assert_eq!(
            early.ran_out, None,
            "a wrong passkey fails before the time is up"
        );
        assert_eq!(early.running, None);
        // The receiver reports a moment before this window's own clock ends.
        let late = clock.advance(&failure, start + Duration::from_millis(29_500));
        assert_eq!(late.ran_out, Some(stage));
        assert_eq!(late.running, None);
        assert_eq!(
            late.advance(&PairingUi::Searching, start).ran_out,
            None,
            "a retry starts clean"
        );
    }
    let untimed = StageClock::default()
        .advance(&PairingUi::Pairing, start)
        .advance(&failure, start + Duration::from_secs(60));
    assert_eq!(untimed.ran_out, None);
}

#[gpui::test]
fn the_timed_steps_show_the_time_left(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (mut cx, _commands) = opened_window(cx, Some(PairingPhase::Searching));
    assert!(cx.debug_bounds("pairing-time-left").is_some());
    show_phase(
        &mut cx,
        PairingPhase::Found(long_device_list()[..2].to_vec()),
    );
    assert!(cx.debug_bounds("pairing-time-left").is_some());
    show_phase(&mut cx, PairingPhase::Pairing);
    assert!(
        cx.debug_bounds("pairing-time-left").is_none(),
        "the receiver sets no deadline of its own between the pick and the passkey"
    );
    show_phase(
        &mut cx,
        PairingPhase::Passkey(PasskeyMethod::Keyboard("123456".into())),
    );
    assert!(cx.debug_bounds("pairing-time-left").is_some());
}

#[gpui::test]
fn a_step_that_ran_out_says_so_beside_the_receiver_error(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let passkey = PairingPhase::Passkey(PasskeyMethod::Keyboard("123456".into()));
    let failed = PairingPhase::Failed(PairingFailure::Device { code: 0x02 });
    let (mut cx, _commands) = opened_window(cx, Some(passkey.clone()));

    show_phase(&mut cx, failed.clone());
    assert!(
        cx.debug_bounds("pairing-ran-out").is_none(),
        "a failure while there was time left is not a timeout"
    );

    // The clock a failure at the end of the passkey step leaves behind; how it
    // gets there is `only_a_failure_at_the_end_of_a_step_counts_as_run_out`.
    cx.update(|_, cx| {
        cx.set_global(StageClock {
            running: None,
            ran_out: Some(TimedStage::Passkey),
        });
    });
    redraw(&mut cx);
    assert!(cx.debug_bounds("pairing-ran-out").is_some());
}

#[test]
fn a_step_counts_as_run_out_from_the_slack_before_its_end() {
    let start = Instant::now();
    let failure = PairingUi::Failed(PairingFailure::Device { code: 0x01 });
    let clock = StageClock::default().advance(&PairingUi::Searching, start);
    let edge = pairing::search_window().saturating_sub(RAN_OUT_SLACK);
    let just_before = edge.saturating_sub(Duration::from_millis(1));
    assert_eq!(clock.advance(&failure, start + just_before).ran_out, None);
    assert_eq!(
        clock.advance(&failure, start + edge).ran_out,
        Some(TimedStage::Search)
    );
}

#[test]
fn a_second_failure_keeps_what_the_first_one_found() {
    let start = Instant::now();
    let end = start + pairing::PASSKEY_WINDOW;
    let clock = StageClock::default()
        .advance(&keyboard_passkey(), start)
        .advance(
            &PairingUi::Failed(PairingFailure::Device { code: 0x02 }),
            end,
        )
        .advance(&PairingUi::Failed(PairingFailure::Timeout), end);
    assert_eq!(clock.ran_out, Some(TimedStage::Passkey));
}

#[test]
fn every_untimed_step_stops_the_clock() {
    let start = Instant::now();
    for next in [
        PairingUi::Idle,
        PairingUi::Pairing,
        PairingUi::Paired { slot: 1 },
        PairingUi::CommandFailed(PairingFailure::ReceiverBusy),
        PairingUi::Cancelling,
    ] {
        let running = StageClock::default().advance(&PairingUi::Searching, start);
        assert_eq!(running.advance(&next, start), StageClock::default());
        let ran_out = StageClock {
            running: None,
            ran_out: Some(TimedStage::Search),
        };
        assert_eq!(ran_out.advance(&next, start), StageClock::default());
    }
}

#[test]
fn a_passkey_asked_for_straight_from_the_list_restarts_the_clock() {
    let start = Instant::now();
    let asked = start + Duration::from_secs(20);
    let clock = StageClock::default()
        .advance(&found(1), start)
        .advance(&PairingUi::Searching, start + Duration::from_secs(5))
        .advance(&keyboard_passkey(), asked);
    assert_eq!(clock.running, Some((TimedStage::Passkey, asked)));
}

#[test]
fn only_a_receiver_error_or_a_timeout_is_explained_by_the_clock() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let clock = StageClock {
        running: None,
        ran_out: Some(TimedStage::Search),
    };
    assert!(ran_out_text(clock, &PairingFailure::Device { code: 0x01 }).is_some());
    assert!(ran_out_text(clock, &PairingFailure::Timeout).is_some());
    assert!(ran_out_text(clock, &PairingFailure::ReceiverNotFound).is_none());
    assert!(
        ran_out_text(
            StageClock::default(),
            &PairingFailure::Device { code: 0x01 }
        )
        .is_none()
    );
}

/// Whether all of `bounds` is drawn inside the minimum window.
fn fits_the_minimum_window(bounds: Bounds<gpui::Pixels>) -> bool {
    let viewport = Bounds::new(point(px(0.), px(0.)), size(px(520.), px(400.)));
    viewport.contains(&bounds.origin) && viewport.contains(&bounds.bottom_right())
}

/// At the window minimum and 125% scale, a timed step keeps its countdown and
/// Cancel on screen, and a step that ran out keeps its hint and both actions.
#[gpui::test]
fn the_timed_steps_fit_the_minimum_window_at_extra_large_scale(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (mut cx, mut commands) = opened_window(cx, None);
    let bolt = cx
        .debug_bounds("pairing-receiver-c548-00000000AAAABBBB")
        .expect("the Bolt receiver is listed");
    cx.simulate_click(bolt.center(), Modifiers::default());
    assert_eq!(searched_receiver(&mut commands), Some(0xc548));
    enlarge(&mut cx);

    let passkeys = [
        PasskeyMethod::Keyboard("123456".into()),
        PasskeyMethod::Pointer {
            passkey: "1001101001".into(),
            clicks: [Click::Left, Click::Right].repeat(5),
        },
    ];
    for method in passkeys {
        show_phase(&mut cx, PairingPhase::Passkey(method.clone()));
        let left = cx
            .debug_bounds("pairing-time-left")
            .expect("the passkey step shows its time left");
        let cancel = cx.debug_bounds("pairing-cancel").expect("Cancel is listed");
        assert!(
            fits_the_minimum_window(left) && fits_the_minimum_window(cancel),
            "{method:?}: time left {left:?} and Cancel {cancel:?} stay in the window"
        );
        assert!(
            left.bottom() <= cancel.top(),
            "{method:?}: the time left ends above Cancel: {left:?}, {cancel:?}"
        );
    }

    let timed_steps = [
        (PairingPhase::Searching, pairing::search_window(), 0x01),
        (
            PairingPhase::Passkey(PasskeyMethod::Keyboard("123456".into())),
            pairing::PASSKEY_WINDOW,
            0x02,
        ),
    ];
    for (step, window, code) in timed_steps {
        show_phase(&mut cx, step);
        cx.executor().advance_clock(window);
        show_phase(
            &mut cx,
            PairingPhase::Failed(PairingFailure::Device { code }),
        );
        let hint = cx
            .debug_bounds("pairing-ran-out")
            .expect("a step that ran out says so");
        let change = cx
            .debug_bounds("pairing-change-receiver")
            .expect("Change receiver is listed");
        let retry = cx
            .debug_bounds("pairing-retry")
            .expect("Try again is listed");
        for (name, bounds) in [
            ("hint", hint),
            ("Change receiver", change),
            ("Try again", retry),
        ] {
            assert!(
                fits_the_minimum_window(bounds),
                "error {code:#04x}: the {name} stays in the window: {bounds:?}"
            );
        }
        assert!(
            hint.bottom() <= retry.top(),
            "error {code:#04x}: the hint ends above the actions: {hint:?}, {retry:?}"
        );
    }
}

/// Let `seconds` go by on the app's clock, one at a time. Nothing here draws
/// the window: a new frame can only come from the countdown's own repaint.
fn let_pass(cx: &mut gpui::VisualTestContext, seconds: u64) {
    for _ in 0..seconds {
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
    }
}

/// The seconds the next frame shows.
fn seconds_to_show(cx: &mut gpui::VisualTestContext) -> Option<u64> {
    cx.update(|_, cx| stage_clock(cx).seconds_left(now(cx)))
}

/// A frozen countdown would pass every test of the clock alone: the view has
/// to repaint once a second for as long as a timed step is shown, and stop
/// when none is.
#[gpui::test]
fn the_countdown_repaints_every_second_while_a_step_is_timed(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    cx.update(theme::register_builtin_themes);
    let _commands = cx.update(install_state);
    cx.update(|cx| apply_state(cx, Some(PairingPhase::Searching)));
    let (view, cx) = cx.add_window_view(AddDeviceView::new);
    redraw(cx);
    let repaints = Rc::new(Cell::new(0_u64));
    cx.update(|_, cx| {
        let repaints = repaints.clone();
        cx.observe(&view, move |_, _| repaints.set(repaints.get() + 1))
            .detach();
    });
    let caption_width = |cx: &mut gpui::VisualTestContext| {
        cx.debug_bounds("pairing-time-left")
            .expect("the step shows its time left")
            .size
            .width
    };

    let two_digits = caption_width(cx);
    let_pass(cx, 20);
    assert_eq!(repaints.get(), 20, "a search repaints once a second");
    assert_eq!(seconds_to_show(cx), Some(10));
    assert_eq!(caption_width(cx), two_digits);
    let_pass(cx, 1);
    assert_eq!(seconds_to_show(cx), Some(9));
    assert!(
        caption_width(cx) < two_digits,
        "the frame on screen is the one with a single digit"
    );

    // The passkey step has no spinner that could repaint it instead.
    show_phase(
        cx,
        PairingPhase::Passkey(PasskeyMethod::Keyboard("123456".into())),
    );
    assert_eq!(seconds_to_show(cx), Some(30), "the passkey starts afresh");
    repaints.set(0);
    let_pass(cx, 12);
    assert_eq!(repaints.get(), 12, "the passkey repaints once a second");
    assert_eq!(seconds_to_show(cx), Some(18));

    show_phase(cx, PairingPhase::Pairing);
    repaints.set(0);
    let_pass(cx, 3);
    assert_eq!(repaints.get(), 0, "nothing repaints an untimed step");
}
