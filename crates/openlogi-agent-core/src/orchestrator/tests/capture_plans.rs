//! What a config reload or an app switch publishes to the hook and the capture managers.

use std::collections::BTreeSet;

use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_hid::reprog_controls::{BACK_CIDS, ControlId};
use openlogi_hid::session::gesture::CaptureRole;

use super::*;
use crate::runtime::PointerSelection;

#[test]
fn a_new_route_does_not_rearm_an_existing_capture() {
    let mut orch = orchestrator(Config::default());
    let old = direct_inventory(Some("old"), [1, 2, 3, 4].into());
    let mut new = direct_inventory(Some("new"), [5, 6, 7, 8].into());
    new.receiver.product_id = 0xb042;
    orch.refresh_inventory(
        InventorySnapshot {
            inventories: (std::slice::from_ref(&old)).to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    let before = orch.shared.capture_plans.borrow().plans()[0].target.clone();
    orch.refresh_inventory(
        InventorySnapshot {
            inventories: vec![old, new],
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    let plans = orch.shared.capture_plans.borrow();
    let retained = plans
        .plans()
        .iter()
        .find(|plan| plan.target.route == before.route)
        .unwrap();
    assert_eq!(
        retained.target, before,
        "discovery on another route must not send the existing capture into native teardown"
    );
}

#[test]
fn only_a_system_resume_restarts_a_keyboard_capture_on_its_route() {
    let mut keyboard = direct_inventory(Some("keyboard"), [1, 2, 3, 4].into());
    keyboard.paired[0].kind = DeviceKind::Keyboard;
    let refresh = |orch: &mut Orchestrator, online: bool| {
        let mut inventory = keyboard.clone();
        inventory.paired[0].online = online;
        orch.refresh_inventory(
            InventorySnapshot {
                inventories: vec![inventory],
                standalone: Vec::new(),
                hid_open_failures: false,
            },
            InventoryRefreshKind::Observed,
        );
        sole_keyboard_spec(orch)
    };
    let mut orch = orchestrator(Config::default());
    refresh(&mut orch, true);
    let mut config = orch.config.clone();
    config.edit_device(&orch.devices[0].config_key, |device| {
        device
            .bindings
            .insert(ButtonId::control(0x00e7), Binding::Single(Action::Copy));
    });
    orch.reload_config(config);
    let before = sole_keyboard_spec(&orch).expect("bound keyboard");

    orch.reapply_reconnected_on_next_refresh();
    assert_eq!(
        refresh(&mut orch, true).as_ref(),
        Some(&before),
        "the running session re-arms itself on the keyboard's own reconnect broadcast"
    );
    refresh(&mut orch, false);
    assert_eq!(
        refresh(&mut orch, true).as_ref(),
        Some(&before),
        "the session outlives the keyboard's naps"
    );

    orch.reapply_after_system_resume();
    let resumed = refresh(&mut orch, true).expect("bound keyboard");
    assert_eq!(resumed.route, before.route);
    assert_ne!(
        resumed, before,
        "the machine's sleep can lose the reconnect broadcast"
    );
    assert_eq!(
        refresh(&mut orch, true),
        Some(resumed),
        "one resume restarts the session once"
    );
}

#[test]
fn settings_reapply_after_a_node_change_does_not_rearm_other_captures() {
    let mut orch = orchestrator(Config::default());
    let inventory = direct_inventory(Some("old"), [1, 2, 3, 4].into());
    orch.refresh_inventory(
        InventorySnapshot {
            inventories: (std::slice::from_ref(&inventory)).to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    let before = orch.shared.capture_plans.borrow().clone();
    orch.reapply_reconnected_on_next_refresh();
    orch.refresh_inventory(
        InventorySnapshot {
            inventories: (std::slice::from_ref(&inventory)).to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert_eq!(
        orch.shared.capture_plans.borrow().as_ref(),
        before.as_ref(),
        "general settings reapply must not retire an unrelated capture on node changes"
    );
}

#[test]
fn a_device_wake_does_not_rearm_other_routes_but_system_resume_does() {
    for resume_first in [false, true] {
        let mut orch = orchestrator(Config::default());
        let old = direct_inventory(Some("old"), [1, 2, 3, 4].into());
        let mut other = direct_inventory(Some("other"), [5, 6, 7, 8].into());
        other.receiver.product_id = 0xb042;
        let devices = [old, other];
        orch.refresh_inventory(
            InventorySnapshot {
                inventories: devices.to_vec(),
                standalone: Vec::new(),
                hid_open_failures: false,
            },
            InventoryRefreshKind::Observed,
        );
        let before = orch.shared.capture_plans.borrow().clone();
        orch.reapply_reconnected_on_next_refresh();
        orch.refresh_inventory(
            InventorySnapshot {
                inventories: devices.to_vec(),
                standalone: Vec::new(),
                hid_open_failures: false,
            },
            InventoryRefreshKind::Observed,
        );
        assert_eq!(
            orch.shared.capture_plans.borrow().as_ref(),
            before.as_ref(),
            "a session owns its wireless wake rearm; an identity-free notification must not cycle every capture"
        );
        if resume_first {
            orch.reapply_after_system_resume();
            orch.reapply_reconnected_on_next_refresh();
        } else {
            orch.reapply_reconnected_on_next_refresh();
            orch.reapply_after_system_resume();
        }
        orch.refresh_inventory(
            InventorySnapshot {
                inventories: devices.to_vec(),
                standalone: Vec::new(),
                hid_open_failures: false,
            },
            InventoryRefreshKind::Observed,
        );
        let resumed = orch.shared.capture_plans.borrow().clone();
        for (old, new) in before.plans().iter().zip(resumed.plans()) {
            assert_ne!(
                old.target.rearm_generation, new.target.rearm_generation,
                "a system wake must retain its request to rearm every online route"
            );
        }
        orch.refresh_inventory(
            InventorySnapshot {
                inventories: devices.to_vec(),
                standalone: Vec::new(),
                hid_open_failures: false,
            },
            InventoryRefreshKind::Observed,
        );
        assert_eq!(
            orch.shared.capture_plans.borrow().as_ref(),
            resumed.as_ref(),
            "the refresh that rearmed every route drains the wake's request"
        );
    }
}

#[test]
fn config_reload_publishes_scroll_preferences_without_restarting_the_hook() {
    let mut orch = orchestrator(Config::default());
    let preferences = Arc::clone(&orch.shared.scroll_preferences);
    assert!(!preferences.smooth_scroll_enabled());
    assert_eq!(
        preferences.vertical_sensitivity(),
        VerticalScrollSensitivity::DEFAULT
    );

    let mut config = Config::default();
    config.app_settings.smooth_scroll = true;
    config.app_settings.vertical_scroll_sensitivity =
        VerticalScrollSensitivity::try_new(7).expect("valid sensitivity");
    orch.reload_config(config);

    assert!(preferences.smooth_scroll_enabled());
    assert_eq!(
        preferences.vertical_sensitivity(),
        VerticalScrollSensitivity::try_new(7).expect("valid sensitivity")
    );
}

#[test]
fn desktop_switches_follow_the_animation_setting() {
    let mut settings = Config::default().app_settings;
    assert_eq!(
        desktop_switch(&settings),
        openlogi_inject::DesktopSwitch::Animated
    );
    settings.animate_desktop_switch = false;
    assert_eq!(
        desktop_switch(&settings),
        openlogi_inject::DesktopSwitch::Instant
    );
}

fn published_back_binding(orch: &Orchestrator) -> Option<Action> {
    let published = orch.shared.capture_plans.borrow();
    published.plans().first().and_then(|plan| {
        plan.dispatch
            .bindings
            .get(&ButtonId::Back)
            .map(Binding::click_action)
    })
}

/// `plan_for_device` alone cannot resolve the inversion of the device's link.
#[test]
fn published_plans_carry_the_held_wheel_inversion_of_the_link() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.invert_scroll = false;
    });
    let mut device = dev("a", 1, true);
    device.capabilities = Some(Capabilities {
        scroll_inversion: true,
        ..Capabilities::default()
    });
    let mut link = LinkConfig::default();
    link.overrides.invert_scroll = Some(true);
    config
        .devices
        .entry(ConfigKey::legacy_model("a"))
        .or_default()
        .links
        .insert(stable_id(&device).route_key(), link);
    let mut orch = orchestrator(config);
    orch.devices = vec![device];
    orch.rebuild();
    let published = orch.shared.capture_plans.borrow();
    let plan = published
        .plans()
        .first()
        .expect("the online device is planned");
    assert!(plan.dispatch.invert_wheel);
}

#[test]
fn published_plans_divert_the_main_wheel_only_while_the_hook_runs() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.smooth_wheel = true;
    });
    let mut device = dev("a", 1, true);
    device.capabilities = Some(Capabilities {
        hires_wheel: true,
        ..Capabilities::default()
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![device];
    let main_wheel = |orch: &Orchestrator| {
        orch.shared
            .capture_plans
            .borrow()
            .plans()
            .first()
            .expect("the online device is planned")
            .target
            .spec
            .divert_main_wheel
    };
    orch.set_os_mouse_hook_available(true);
    orch.rebuild();
    assert_eq!(
        main_wheel(&orch),
        Some(openlogi_hid::session::gesture::MainWheelDivert {
            resolution: None,
            inverted: None,
            high_resolution: false,
        })
    );
    orch.set_os_mouse_hook_available(false);
    orch.rebuild();
    assert_eq!(main_wheel(&orch), None);
}

#[test]
fn app_switch_republishes_capture_plans() {
    // HID++ dispatch reads `plan.dispatch.bindings` at event time, so a
    // foreground-app change must republish the capture plans — their
    // binding maps and divert sets are per-app effective — or every
    // diverted button keeps firing the previous app's actions.
    let mut config = Config::default();
    config.app_settings.mouse_profile_target = openlogi_core::config::MouseProfileTarget::Focused;
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.set_per_app_binding(
            &"com.example.editor".into(),
            ButtonId::Back,
            Some(Action::Undo),
        );
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![dev("a", 1, true)];
    orch.rebuild();
    assert_ne!(
        published_back_binding(&orch),
        Some(Action::Undo),
        "no per-app overlay while no app is in front"
    );
    orch.set_current_app(Some(ForegroundApp::unnamed("com.example.editor".into())));
    assert_eq!(published_back_binding(&orch), Some(Action::Undo));
}

#[test]
fn app_switch_cancels_held_buttons_only_when_a_per_app_override_is_involved() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.set_per_app_binding(&"editor".into(), ButtonId::Back, Some(Action::Undo));
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![dev("a", 1, true)];
    orch.rebuild();
    // No profile on either side: a desktop-switch gesture changing the front
    // app must not end its own hold (#1634).
    assert!(!orch.set_current_app(Some(ForegroundApp::unnamed("finder".into()))));
    assert!(!orch.set_current_app(Some(ForegroundApp::unnamed("safari".into()))));
    assert!(orch.set_current_app(Some(ForegroundApp::unnamed("editor".into()))));
    assert!(orch.set_current_app(Some(ForegroundApp::unnamed("safari".into()))));
}

#[test]
fn pointer_profiles_switch_to_desktop_without_changing_keyboard_focus() {
    use openlogi_hook::{PointerContext, PointerTarget};

    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::PreviousDesktop));
    });
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.set_per_app_binding(&"browser".into(), ButtonId::Back, Some(Action::BrowserBack));
    });
    config.edit_device(&ConfigKey::legacy_model("keyboard"), |device| {
        device.set_per_app_binding(&"browser".into(), ButtonId::Back, Some(Action::Copy));
    });
    let mut orch = orchestrator(config.clone());
    let mut keyboard = dev("keyboard", 2, true);
    keyboard.kind = DeviceKind::Keyboard;
    orch.devices = vec![dev("a", 1, true), keyboard];
    orch.set_current_app(Some(ForegroundApp::unnamed("browser".into())));
    let window = PointerTarget::Window {
        process_id: openlogi_core::app::ProcessId::new(41).unwrap(),
        window_id: 7,
    };
    assert!(orch.set_pointer_context(PointerContext {
        app: Some(ForegroundApp::unnamed("browser".into())),
        target: window,
    }));
    assert_eq!(published_back_binding(&orch), Some(Action::BrowserBack));
    assert!(orch.set_pointer_context(PointerContext {
        app: None,
        target: PointerTarget::Desktop
    }));
    assert_eq!(published_back_binding(&orch), Some(Action::PreviousDesktop));
    {
        let maps = orch.shared.hook_maps.read().expect("hook maps");
        assert_eq!(
            maps.selected.bindings[&ButtonId::Back].click_action(),
            Action::PreviousDesktop
        );
        assert_eq!(
            maps.selected.pointer.as_ref().map(PointerSelection::target),
            Some(PointerTarget::Desktop)
        );
    }
    let published = orch.shared.capture_plans.borrow();
    let keyboard = published
        .plans()
        .iter()
        .find(|plan| plan.dispatch.config_key == ConfigKey::legacy_model("keyboard"))
        .expect("keyboard plan");
    assert_eq!(
        keyboard.dispatch.bindings[&ButtonId::Back].click_action(),
        Action::Copy
    );
    assert_eq!(keyboard.dispatch.pointer, None);
    drop(published);
    assert_eq!(orch.current_app.as_deref(), Some("browser"));

    config.app_settings.mouse_profile_target = openlogi_core::config::MouseProfileTarget::Focused;
    orch.reload_config(config);
    assert_eq!(published_back_binding(&orch), Some(Action::BrowserBack));
    assert_eq!(
        orch.shared
            .hook_maps
            .read()
            .expect("hook maps")
            .selected
            .pointer,
        None
    );
}

#[test]
fn pointer_selection_names_the_buttons_bound_unlike_the_focused_app() {
    use openlogi_hook::{PointerContext, PointerTarget};

    use crate::runtime::FocusBinding;
    // #2214: over the desktop or an unfocused window, a press sends its
    // keystrokes only when the focused app binds the button the same way.
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::Copy));
    });
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.set_per_app_binding(&"editor".into(), ButtonId::Forward, Some(Action::Undo));
    });
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.set_per_app_binding(&"browser".into(), ButtonId::Forward, Some(Action::Undo));
    });
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.set_per_app_binding(&"browser".into(), ButtonId::Back, Some(Action::BrowserBack));
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![dev("a", 1, true)];
    let unlike_focus = |orch: &Orchestrator| {
        let hook = orch
            .shared
            .hook_maps
            .read()
            .expect("maps")
            .selected
            .pointer
            .clone();
        let plan = orch
            .shared
            .capture_plans
            .borrow()
            .plans()
            .first()
            .expect("mouse plan")
            .dispatch
            .pointer
            .clone();
        assert_eq!(hook, plan, "OS hook and HID++ share one mouse context");
        let selection = hook.expect("pointer mode");
        [ButtonId::Back, ButtonId::Forward]
            .into_iter()
            .filter(|&button| selection.press(button).focus == FocusBinding::Distinct)
            .collect::<BTreeSet<_>>()
    };
    orch.set_current_app(Some(ForegroundApp::unnamed("finder".into())));
    orch.set_pointer_context(PointerContext {
        app: None,
        target: PointerTarget::Desktop,
    });
    // Neither the desktop nor Finder has a profile.
    assert_eq!(unlike_focus(&orch), BTreeSet::new());
    // The editor overrides Forward only. Back's global binding is still shared.
    orch.set_current_app(Some(ForegroundApp::unnamed("editor".into())));
    assert_eq!(unlike_focus(&orch), BTreeSet::from([ButtonId::Forward]));
    // Over a browser window, Forward is overridden the same way as in the
    // focused editor. Only Back differs.
    orch.set_pointer_context(PointerContext {
        app: Some(ForegroundApp::unnamed("browser".into())),
        target: PointerTarget::Window {
            process_id: openlogi_core::app::ProcessId::new(41).unwrap(),
            window_id: 7,
        },
    });
    assert_eq!(unlike_focus(&orch), BTreeSet::from([ButtonId::Back]));
    orch.set_current_app(Some(ForegroundApp::unnamed("browser".into())));
    assert_eq!(unlike_focus(&orch), BTreeSet::new());
}

#[test]
fn unidentified_pointer_context_uses_the_focused_profile_never_the_desktop() {
    use openlogi_hook::{PointerContext, PointerTarget};
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::PreviousDesktop));
    });
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.set_per_app_binding(&"browser".into(), ButtonId::Back, Some(Action::BrowserBack));
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![dev("a", 1, true)];
    orch.set_current_app(Some(ForegroundApp::unnamed("browser".into())));
    let published_pointer_target = |orch: &Orchestrator| {
        let hook = orch
            .shared
            .hook_maps
            .read()
            .expect("maps")
            .selected
            .pointer
            .clone();
        let plan = orch
            .shared
            .capture_plans
            .borrow()
            .plans()
            .first()
            .expect("mouse plan")
            .dispatch
            .pointer
            .clone();
        assert_eq!(hook, plan, "OS hook and HID++ share one mouse context");
        hook.as_ref().map(PointerSelection::target)
    };
    assert!(orch.set_pointer_context(PointerContext {
        app: None,
        target: PointerTarget::Desktop,
    }));
    assert_eq!(published_back_binding(&orch), Some(Action::PreviousDesktop));

    // An overlay or a failed lookup leaves the target unidentified, possibly for
    // the whole session.
    assert!(
        orch.set_pointer_context(PointerContext {
            app: None,
            target: PointerTarget::Unavailable,
        }),
        "presses resolved against the desktop's profile must end"
    );
    assert_eq!(published_back_binding(&orch), Some(Action::BrowserBack));
    assert_eq!(
        published_pointer_target(&orch),
        Some(PointerTarget::Unavailable)
    );

    assert!(orch.set_pointer_context(PointerContext {
        app: None,
        target: PointerTarget::Desktop,
    }));
    assert_eq!(published_back_binding(&orch), Some(Action::PreviousDesktop));
    assert_eq!(
        published_pointer_target(&orch),
        Some(PointerTarget::Desktop)
    );

    // Unsupported compositors follow focus outright: nothing to revalidate.
    orch.set_pointer_context(PointerContext {
        app: None,
        target: PointerTarget::Unsupported,
    });
    assert_eq!(published_back_binding(&orch), Some(Action::BrowserBack));
    assert_eq!(published_pointer_target(&orch), None);
}

#[test]
fn unidentified_pointer_context_without_a_focused_app_uses_the_global_bindings() {
    use openlogi_hook::{PointerContext, PointerTarget};
    // Before the foreground watcher publishes an app there is no focused profile to
    // fall back on.
    let bindings = |config: &mut Config| {
        config.edit_device(&ConfigKey::legacy_model("a"), |device| {
            device
                .bindings
                .insert(ButtonId::Back, Binding::Single(Action::PreviousDesktop));
        });
        config.edit_device(&ConfigKey::legacy_model("a"), |device| {
            device.set_per_app_binding(
                &"browser".into(),
                ButtonId::Back,
                Some(Action::BrowserBack),
            );
        });
    };
    let mut config = Config::default();
    bindings(&mut config);
    let mut orch = orchestrator(config);
    orch.devices = vec![dev("a", 1, true)];
    orch.set_current_app(None);
    orch.rebuild();
    orch.set_pointer_context(PointerContext {
        app: None,
        target: PointerTarget::Unavailable,
    });
    assert_eq!(published_back_binding(&orch), Some(Action::PreviousDesktop));
    assert_eq!(
        orch.shared
            .hook_maps
            .read()
            .expect("maps")
            .selected
            .pointer
            .as_ref()
            .map(PointerSelection::target),
        Some(PointerTarget::Unavailable)
    );

    let mut config = Config::default();
    config.app_settings.mouse_profile_target = openlogi_core::config::MouseProfileTarget::Focused;
    bindings(&mut config);
    let mut orch = orchestrator(config);
    orch.devices = vec![dev("a", 1, true)];
    orch.set_current_app(None);
    orch.rebuild();
    assert_eq!(published_back_binding(&orch), Some(Action::PreviousDesktop));
    assert_eq!(
        orch.shared.hook_maps.read().expect("maps").selected.pointer,
        None
    );
}

#[test]
fn hook_maps_publish_selection_and_preserve_capture_observations() {
    let mut orch = orchestrator(Config::default());
    orch.devices = vec![dev("a", 1, true)];
    orch.rebuild();

    {
        let mut maps = orch.shared.hook_maps.write().expect("hook maps");
        assert_eq!(maps.selected.device.as_deref(), Some("a"));
        maps.shift_held.insert(ConfigKey::legacy_model("a"));
    }

    // Config/app rebuilds replace binding maps but hardware observations must
    // remain in the same atomically published snapshot.
    orch.reload_config(Config::default());
    let maps = orch.shared.hook_maps.read().expect("hook maps");
    assert_eq!(maps.selected.device.as_deref(), Some("a"));
    assert!(maps.shift_held.contains("a"));
}

/// The hook tells another mouse's press from the selected device's by the
/// selected device's route, so the snapshot names it and keeps the diversions
/// sessions reported on it across a rebuild (#2381).
#[test]
fn hook_maps_name_the_selected_route_its_diversions_are_kept_under() {
    let mut orch = orchestrator(Config::default());
    orch.devices = vec![dev("a", 1, true), dev("b", 2, true)];
    orch.rebuild();
    let route = mouse_route("AA00", 1);
    {
        let mut maps = orch.shared.hook_maps.write().expect("hook maps");
        assert_eq!(maps.selected.device.as_deref(), Some("a"));
        assert_eq!(maps.selected_route.as_ref(), Some(&route));
        maps.diverted_buttons.record(
            &crate::runtime::HidppSessionId::with_epoch(&ConfigKey::legacy_model("a"), 3),
            &route,
            ButtonId::MiddleClick,
        );
    }
    orch.reload_config(Config::default());
    let maps = orch.shared.hook_maps.read().expect("hook maps");
    assert_eq!(maps.selected_route.as_ref(), Some(&route));
    assert!(
        maps.diverted_buttons
            .diverted_on(&route, ButtonId::MiddleClick)
    );
}

/// A mouse seen on two links has an entry per link under one key. Its capture
/// session runs on the link of the entry selection picked, not on the first
/// entry with that key.
#[test]
fn hook_maps_name_the_route_of_the_selected_entry_when_two_links_share_a_key() {
    let direct = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb034,
    };
    let mut orch = orchestrator(Config::default());
    orch.devices = vec![
        dev("mx", 1, false),
        AgentDevice {
            route: Some(direct.clone()),
            ..dev("mx", 0, true)
        },
    ];
    orch.reload_config(Config::default());
    assert_eq!(orch.current_key().map(ConfigKey::as_str), Some("mx"));
    let maps = orch.shared.hook_maps.read().expect("hook maps");
    assert_eq!(
        maps.selected_route.as_ref(),
        Some(&direct),
        "the offline Bolt entry runs no session"
    );
}

fn assert_side_gesture_capture_follows_platform_ownership_and_hook_availability(button: ButtonId) {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.set_gesture_mode(button, true);
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![dev("a", 1, true)];
    orch.rebuild();
    let mut capture_plans = orch.shared.capture_plans.clone();
    let _ = capture_plans.borrow_and_update();

    let side_gesture_is_requested = |orch: &Orchestrator| {
        orch.shared.capture_plans.borrow().plans()[0]
            .target
            .spec
            .controls
            .iter()
            .any(|control| control.role == CaptureRole::Gesture && control.button == button)
    };
    assert!(
        !side_gesture_is_requested(&orch),
        "HID++ diversion must wait for the movement hook"
    );

    orch.set_os_mouse_hook_available(true);
    assert_eq!(
        capture_plans
            .has_changed()
            .expect("publication remains open"),
        cfg!(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux"
        )),
        "only a semantic capture-plan change should wake reconciliation"
    );
    let _ = capture_plans.borrow_and_update();
    let hook_maps = orch
        .shared
        .hook_maps
        .read()
        .expect("hook maps should not be poisoned");
    if cfg!(target_os = "macos") && button != ButtonId::MiddleClick {
        assert!(!hook_maps.selected.bindings.contains_key(&button));
        assert!(!hook_maps.selected.gestures.contains_key(&button));
        assert!(side_gesture_is_requested(&orch));
    } else if cfg!(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "linux"
    )) {
        assert!(hook_maps.selected.gestures.contains_key(&button));
        assert!(
            side_gesture_is_requested(&orch),
            "{button} must request HID++ raw XY while retaining the passive hook fallback"
        );
    } else {
        assert!(hook_maps.selected.gestures.contains_key(&button));
        assert!(!side_gesture_is_requested(&orch));
    }
    drop(hook_maps);

    orch.set_os_mouse_hook_available(false);
    assert_eq!(
        capture_plans
            .has_changed()
            .expect("publication remains open"),
        cfg!(any(
            target_os = "macos",
            target_os = "windows",
            target_os = "linux"
        )),
        "only a semantic capture-plan change should wake reconciliation"
    );
    assert!(
        !side_gesture_is_requested(&orch),
        "revoking the movement hook must restore native HID++ controls"
    );
}

/// macOS hands Back/Forward gestures to HID++ raw XY, which a spy-only mouse
/// cannot report, so its gestures must stay in the hook's maps.
#[test]
fn a_spy_only_mouse_keeps_its_side_gestures_in_the_os_hook() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("0407f"), |device| {
        device.set_gesture_mode(ButtonId::Back, true);
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![dev("0407f", 1, true)];
    orch.rebuild();
    orch.set_os_mouse_hook_available(true);

    let hook_maps = orch
        .shared
        .hook_maps
        .read()
        .expect("hook maps should not be poisoned");
    assert!(hook_maps.selected.gestures.contains_key(&ButtonId::Back));
}

#[test]
fn side_gesture_capture_follows_platform_ownership_and_hook_availability() {
    assert_side_gesture_capture_follows_platform_ownership_and_hook_availability(ButtonId::Forward);
}

#[test]
fn middle_click_gesture_capture_follows_platform_ownership_and_hook_availability() {
    assert_side_gesture_capture_follows_platform_ownership_and_hook_availability(
        ButtonId::MiddleClick,
    );
}

#[test]
fn keyboard_control_bindings_never_enter_the_mouse_capture_plan() {
    // The keyboard watcher owns `0x1b04` key diversion. The gesture watcher
    // also plans a session for every online device, so a keyboard key must
    // not appear in that plan's divert set or the two sessions would each
    // divert the same control on the same channel.
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("keyboard"), |device| {
        device.bindings.insert(
            ButtonId::control(0x010a),
            Binding::Single(Action::Screenshot),
        );
    });
    let mut orch = orchestrator(config);
    let mut keyboard = dev("keyboard", 2, true);
    keyboard.kind = DeviceKind::Keyboard;
    orch.devices = vec![keyboard];
    orch.rebuild();

    let published = orch.shared.capture_plans.borrow();
    let plan = published.plans().first().expect("keyboard plan");
    let spec = &plan.target.spec;
    let diverted_controls: Vec<u16> = spec
        .controls
        .iter()
        .filter(|control| control.button.cid().is_some())
        .map(|control| control.cid.0)
        .collect();
    assert!(diverted_controls.is_empty(), "{diverted_controls:#06x?}");
    assert!(
        !spec
            .controls
            .iter()
            .any(|control| control.cid == ControlId(0x010a))
    );
    assert_eq!(
        plan.dispatch.bindings[&ButtonId::control(0x010a)].click_action(),
        Action::Screenshot,
        "the key still resolves in the plan's binding map for dispatch"
    );
}

/// A K380's multiplatform Back key is both a Back-family member the mouse plan
/// diverts for a non-default `Back` binding and, bound by number, a key of the
/// keyboard session.
#[test]
fn a_control_the_keyboard_session_owns_leaves_the_keyboard_capture_plan() {
    let [
        back,
        multiplatform_back,
        multiplatform_back_alt,
        back_generic,
    ] = BACK_CIDS;
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::Copy));
    });
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device.bindings.insert(
            ButtonId::control(multiplatform_back),
            Binding::Single(Action::Paste),
        );
    });
    let mut orch = orchestrator(config);
    let mut keyboard = dev("kbd", 2, true);
    keyboard.kind = DeviceKind::Keyboard;
    orch.devices = vec![keyboard];
    orch.rebuild();

    let spec = sole_keyboard_spec(&orch).expect("the bound key publishes a spec");
    assert_eq!(
        spec.wanted.iter().copied().collect::<Vec<_>>(),
        [ControlId(multiplatform_back)]
    );
    let published = orch.shared.capture_plans.borrow();
    let diverted: Vec<u16> = published.plans()[0]
        .target
        .spec
        .controls
        .iter()
        .filter(|control| control.role == CaptureRole::Press)
        .map(|control| control.cid.0)
        .collect();
    assert!(
        !diverted.contains(&multiplatform_back),
        "{diverted:#06x?} must leave the keyboard session's control alone"
    );
    for cid in [back, multiplatform_back_alt, back_generic] {
        assert!(
            diverted.contains(&cid),
            "{cid:#06x} stays with the Back binding"
        );
    }
}

/// The release is per owned control, not a blanket ban on keyboards.
#[test]
fn a_back_binding_alone_keeps_its_whole_family_on_a_keyboard() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::Copy));
    });
    let mut orch = orchestrator(config);
    let mut keyboard = dev("kbd", 2, true);
    keyboard.kind = DeviceKind::Keyboard;
    orch.devices = vec![keyboard];
    orch.rebuild();

    assert!(sole_keyboard_spec(&orch).is_none());
    let published = orch.shared.capture_plans.borrow();
    let diverted: Vec<u16> = published.plans()[0]
        .target
        .spec
        .controls
        .iter()
        .filter(|control| control.role == CaptureRole::Press)
        .map(|control| control.cid.0)
        .collect();
    for cid in BACK_CIDS {
        assert!(diverted.contains(&cid), "{cid:#06x}");
    }
}

/// A focus change changes the divert set of the same target in place, instead
/// of arming the keyboard from scratch (#2140).
#[test]
fn a_per_app_only_key_keeps_the_keyboard_session_with_nothing_diverted() {
    const KEY: u16 = 0x00e7;
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device.set_per_app_binding(&"editor".into(), ButtonId::control(KEY), Some(Action::Copy));
    });
    let mut orch = orchestrator(config);
    let mut keyboard = dev("kbd", 2, true);
    keyboard.kind = DeviceKind::Keyboard;
    orch.devices = vec![keyboard];
    orch.rebuild();
    let elsewhere = sole_keyboard_spec(&orch).expect("a per-app key holds the session");
    assert!(elsewhere.wanted.is_empty(), "{:#06x?}", elsewhere.wanted);

    orch.set_current_app(Some(ForegroundApp::unnamed("editor".into())));
    let in_editor = sole_keyboard_spec(&orch).expect("spec");
    assert_eq!(in_editor.route, elsewhere.route);
    assert_eq!(
        in_editor.wanted.into_iter().collect::<Vec<_>>(),
        [ControlId(KEY)]
    );
}
#[test]
fn a_keyboard_with_current_bindings_wins_over_a_per_app_only_one() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("editor-only"), |device| {
        device.set_per_app_binding(
            &"editor".into(),
            ButtonId::control(0x00e7),
            Some(Action::Copy),
        );
    });
    config.edit_device(&ConfigKey::legacy_model("everywhere"), |device| {
        device
            .bindings
            .insert(ButtonId::control(0x00e8), Binding::Single(Action::Paste));
    });
    let mut orch = orchestrator(config);
    let keyboards = || {
        [("editor-only", 2), ("everywhere", 3)].map(|(key, index)| {
            let mut keyboard = dev(key, index, true);
            keyboard.kind = DeviceKind::Keyboard;
            keyboard
        })
    };
    orch.devices = keyboards().into();
    orch.rebuild();
    assert_eq!(
        orch.keyboard_specs_for()
            .into_iter()
            .map(|spec| (spec.config_key.into_string(), spec.wanted.is_empty()))
            .collect::<Vec<_>>(),
        [
            ("editor-only".to_owned(), true),
            ("everywhere".to_owned(), false)
        ]
    );

    let mut sharing = keyboards();
    sharing[1].route = sharing[0].route.clone();
    orch.devices = sharing.into();
    orch.rebuild();
    assert_eq!(
        sole_keyboard_spec(&orch).expect("spec").config_key,
        ConfigKey::legacy_model("everywhere")
    );
}
#[test]
fn a_disabled_mouse_keeps_its_latest_route_for_restore() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.enabled = false;
    });
    let mut orch = orchestrator(config);
    let mut mouse = dev("mouse", 2, true);
    mouse.unit_id = [0x01, 0x02, 0x03, 0x04].into();
    mouse.route = Some(DeviceRoute::Bolt {
        receiver_uid: "receiver-b".into(),
        slot: 2,
    });
    orch.devices = vec![dev("other", 1, true), mouse];
    orch.rebuild();

    let key = PhysicalDeviceKey::parse("unit:01020304").expect("unit id should be a physical key");
    {
        let published = orch.shared.capture_plans.borrow();
        assert!(
            published
                .plans()
                .iter()
                .all(|plan| plan.dispatch.config_key != ConfigKey::legacy_model("mouse")),
            "disabling capture must not arm a session"
        );
        assert!(
            published
                .plans()
                .iter()
                .any(|plan| plan.dispatch.config_key == ConfigKey::legacy_model("other")),
            "an enabled device still publishes a capture plan"
        );
        assert_eq!(
            published.restore_route(&key).cloned(),
            Some(mouse_route("receiver-b", 2))
        );
    }

    let mut publication = orch.shared.capture_plans.clone();
    let _ = publication.borrow_and_update();
    orch.devices[1].route = Some(DeviceRoute::Bolt {
        receiver_uid: "receiver-c".into(),
        slot: 1,
    });
    orch.devices[1].slot = 1;
    orch.rebuild();

    assert!(
        publication.has_changed().expect("publication remains open"),
        "a route change must wake restoration even when capture stays disabled"
    );
    let published = orch.shared.capture_plans.borrow();
    assert!(
        published
            .plans()
            .iter()
            .all(|plan| plan.dispatch.config_key != ConfigKey::legacy_model("mouse"))
    );
    assert_eq!(
        published.restore_route(&key).cloned(),
        Some(mouse_route("receiver-c", 1))
    );
}

fn mouse_route(receiver_uid: &str, slot: u8) -> DeviceRoute {
    DeviceRoute::Bolt {
        receiver_uid: receiver_uid.into(),
        slot,
    }
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
#[test]
fn two_mouse_hidpp_plans_are_device_scoped_while_hook_fallback_is_selected_device_global() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("selected"), |device| {
        device.set_gesture_mode(ButtonId::Forward, true);
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![dev("selected", 1, true), dev("other", 2, true)];
    orch.rebuild();
    orch.set_os_mouse_hook_available(true);

    let published = orch.shared.capture_plans.borrow();
    let selected = published
        .plans()
        .iter()
        .find(|plan| plan.dispatch.config_key == ConfigKey::legacy_model("selected"))
        .expect("selected device plan");
    let other = published
        .plans()
        .iter()
        .find(|plan| plan.dispatch.config_key == ConfigKey::legacy_model("other"))
        .expect("other device plan");
    assert!(
        selected
            .dispatch
            .side_gesture_bindings
            .contains_key(&ButtonId::Forward),
        "HID++ input keeps the selected device's dispatch plan"
    );
    assert!(other.dispatch.side_gesture_bindings.is_empty());
    drop(published);

    let hook_maps = orch
        .shared
        .hook_maps
        .read()
        .expect("hook maps should not be poisoned");
    assert_eq!(hook_maps.selected.device.as_deref(), Some("selected"));
    assert!(
        hook_maps.selected.gestures.contains_key(&ButtonId::Forward),
        "the passive hook fallback is one selected-device map, not a per-source map"
    );
}

/// The keyboard session diverts and hands back keys in place as apps change
/// (#2140). The gesture session on the same keyboard must neither restart for
/// that nor clear a key the keyboard session diverts while it arms. A keyboard
/// that binds no key has no such session, so its leaks are released like a
/// mouse's (#917).
#[test]
fn a_keyboards_gesture_capture_ignores_the_keys_its_keyboard_session_diverts() {
    let key = ButtonId::Control(openlogi_core::binding::Cid::RIGHT_PAGING);
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("keyboard"), |device| {
        device.set_per_app_binding(&"editor".into(), key, Some(Action::Undo));
    });
    let mut orch = orchestrator(config);
    let mut keyboard = dev("keyboard", 2, true);
    keyboard.kind = DeviceKind::Keyboard;
    let mut unbound_keyboard = dev("unbound keyboard", 3, true);
    unbound_keyboard.kind = DeviceKind::Keyboard;
    orch.devices = vec![dev("mouse", 1, true), keyboard, unbound_keyboard];
    let target = |orch: &Orchestrator, key: &str| {
        let published = orch.shared.capture_plans.borrow();
        published
            .plans()
            .iter()
            .find(|plan| plan.dispatch.config_key == ConfigKey::legacy_model(key))
            .expect("a published plan")
            .target
            .clone()
    };

    orch.set_current_app(Some(ForegroundApp::unnamed("finder".into())));
    let unbound = target(&orch, "keyboard");
    let spec = sole_keyboard_spec(&orch).expect("the keyboard session stays up");
    assert!(spec.wanted.is_empty());

    orch.set_current_app(Some(ForegroundApp::unnamed("editor".into())));
    let spec = sole_keyboard_spec(&orch).expect("the keyboard session stays up");
    assert!(!spec.wanted.is_empty(), "the editor profile binds a key");
    assert_eq!(target(&orch, "keyboard"), unbound);

    assert!(!unbound.spec.release_leaks);
    assert!(target(&orch, "mouse").spec.release_leaks);
    assert!(target(&orch, "unbound keyboard").spec.release_leaks);
}

/// Every mouse may have a button 6, so the hook claims it only while the
/// selected mouse's G6 is routed there. An app's "Do Nothing" is still a claim.
#[test]
#[cfg(target_os = "macos")]
fn hook_maps_carry_g6_only_while_it_gestures_there() {
    let g6 = |config: Config| {
        let mut orch = orchestrator(config);
        orch.devices = vec![dev("1b03c", 1, true)];
        orch.current_app = Some("game".into());
        orch.rebuild();
        let maps = orch.shared.hook_maps.read().expect("hook maps");
        (
            maps.selected.bindings.get(&ButtonId::G6).cloned(),
            maps.selected.gestures.contains_key(&ButtonId::G6),
        )
    };
    assert_eq!(g6(Config::default()), (None, false));

    let mut single = Config::default();
    single.edit_device(&ConfigKey::legacy_model("1b03c"), |device| {
        device
            .bindings
            .insert(ButtonId::G6, Binding::Single(Action::Copy));
    });
    assert_eq!(g6(single), (None, false), "the spy has a single action");

    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("1b03c"), |device| {
        device.set_gesture_mode(ButtonId::G6, true);
    });
    assert!(g6(config.clone()).1);
    let mut onboard = config.clone();
    onboard.edit_device(&ConfigKey::legacy_model("1b03c"), |device| {
        device.onboard_memory = Some(openlogi_core::config::OnboardMemory::Profile(
            openlogi_core::hid::ProfileIndex::new(1).unwrap(),
        ));
    });
    assert_eq!(g6(onboard), (None, false), "an onboard profile has it");
    config.app_settings.mouse_profile_target = openlogi_core::config::MouseProfileTarget::Focused;
    config.edit_device(&ConfigKey::legacy_model("1b03c"), |device| {
        device.set_per_app_binding(&"game".into(), ButtonId::G6, Some(Action::None));
    });
    assert_eq!(g6(config), (Some(Binding::Single(Action::None)), false));
}

#[test]
#[cfg(target_os = "macos")]
fn a_g6_map_without_a_click_takes_the_layouts() {
    use openlogi_core::binding::GestureDirection;
    use std::collections::BTreeMap;

    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("1b03c"), |device| {
        device.bindings.insert(
            ButtonId::G6,
            Binding::Gesture(BTreeMap::from([(
                GestureDirection::Up,
                Action::MissionControl,
            )])),
        );
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![dev("1b03c", 1, true)];
    orch.rebuild();
    let maps = orch.shared.hook_maps.read().expect("hook maps");
    assert_eq!(
        maps.selected.gestures[&ButtonId::G6].get(&GestureDirection::Click),
        Some(&Action::CycleDpiPresets)
    );
}

/// The hook needs Accessibility and a mouse it can name, so losing either hands
/// a gesturing G6 back to the spy. Which mouse is selected makes no difference.
#[test]
#[cfg(target_os = "macos")]
fn a_gesturing_g6_goes_to_the_hook_only_while_the_hook_serves_its_mouse() {
    use openlogi_hid::session::gesture::{OnboardTarget, SlotRoute};

    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("1b03c"), |device| {
        device.set_gesture_mode(ButtonId::G6, true);
    });
    let mut orch = orchestrator(config);
    let mut g309 = dev("1b03c", 1, true);
    g309.transport = Some(UsbId::logitech(0xb03c));
    orch.devices = vec![g309, dev("b", 2, true)];
    let g6_route = |orch: &Orchestrator| {
        let plans = orch.shared.capture_plans.borrow();
        let plan = plans.plans().first().expect("the online device is planned");
        let Some(OnboardTarget::Host(host)) = &plan.target.spec.onboard else {
            panic!("a gesturing G6 needs host mode");
        };
        host.slots
            .iter()
            .find(|(button, _)| *button == ButtonId::G6)
            .map(|&(_, route)| route)
    };
    orch.set_os_mouse_hook_available(true);
    assert_eq!(g6_route(&orch), Some(SlotRoute::Native));
    orch.current = 1;
    orch.rebuild();
    assert_eq!(g6_route(&orch), Some(SlotRoute::Native), "not selected");
    {
        let maps = orch.shared.hook_maps.read().expect("hook maps");
        let (source, g309) = &maps.others[0];
        assert_eq!(*source, UsbId::logitech(0xb03c));
        assert!(g309.gestures.contains_key(&ButtonId::G6));
    }
    orch.current = 0;
    orch.rebuild();
    assert_eq!(g6_route(&orch), Some(SlotRoute::Native));
    orch.set_os_mouse_hook_available(false);
    assert_eq!(g6_route(&orch), Some(SlotRoute::Captured), "no hook");

    orch.set_os_mouse_hook_available(true);
    orch.devices[1].transport = orch.devices[0].transport;
    orch.rebuild();
    assert_eq!(
        g6_route(&orch),
        Some(SlotRoute::Captured),
        "the hook cannot tell its button 6 from the other mouse's"
    );
    let maps = orch.shared.hook_maps.read().expect("hook maps");
    assert!(!maps.selected.gestures.contains_key(&ButtonId::G6));
    assert!(maps.others.is_empty());
}

fn direct_mouse(key: &str, product_id: u16) -> AgentDevice {
    AgentDevice {
        route: Some(DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id,
        }),
        serial: Some(format!("serial{product_id:04x}")),
        transport: Some(UsbId::logitech(product_id)),
        ..dev(key, 0, true)
    }
}

/// The mice the hook keeps maps for besides the selected one, with what their
/// Forward button does.
fn other_hook_maps(orch: &Orchestrator) -> Vec<(UsbId, Option<Action>)> {
    let maps = orch.shared.hook_maps.read().expect("hook maps");
    maps.others
        .iter()
        .map(|(source, maps)| {
            (
                *source,
                maps.bindings
                    .get(&ButtonId::Forward)
                    .map(Binding::click_action),
            )
        })
        .collect()
}

#[test]
fn the_hook_keeps_maps_for_every_mouse_it_can_name() {
    let mut config = Config::default();
    for key in ["b", "off", "alone", "asleep"] {
        config.edit_device(&ConfigKey::legacy_model(key), |device| {
            device
                .bindings
                .insert(ButtonId::Forward, Binding::Single(Action::Copy));
            device.enabled = key != "off";
        });
    }
    let mut orch = orchestrator(config);
    let mut keyboard = direct_mouse("keyboard", 0xb001);
    keyboard.kind = openlogi_core::device::DeviceKind::Keyboard;
    let mut asleep = direct_mouse("asleep", 0xb005);
    asleep.online = false;
    orch.devices = vec![
        direct_mouse("a", 0xb001),
        direct_mouse("b", 0xb002),
        direct_mouse("off", 0xb003),
        keyboard,
        // The only mouse on its receiver.
        dev("alone", 2, true),
        asleep,
    ];
    orch.rebuild();
    assert_eq!(
        other_hook_maps(&orch),
        [
            (UsbId::logitech(0xb002), Some(Action::Copy)),
            // Disabled, but named, so its presses pass through untouched.
            (UsbId::logitech(0xb003), None),
            (UsbId::logitech(0xc548), Some(Action::Copy)),
            // It can press before the next inventory says it woke.
            (UsbId::logitech(0xb005), Some(Action::Copy)),
        ]
    );
}

/// The OS gives both mice the same ids, so neither may answer for the other.
#[test]
fn mice_sharing_an_event_source_fall_back_to_the_selected_one() {
    let mut orch = orchestrator(Config::default());
    orch.devices = vec![
        direct_mouse("a", 0xb001),
        direct_mouse("b", 0xb002),
        direct_mouse("c", 0xb002),
        direct_mouse("d", 0xb001),
        dev("e", 1, true),
        dev("f", 2, true),
    ];
    orch.rebuild();
    assert!(other_hook_maps(&orch).is_empty());
    assert_eq!(
        orch.shared
            .hook_maps
            .read()
            .expect("hook maps")
            .selected_source,
        None
    );
}

/// Linux names a receiver-paired mouse by its wireless id, which can arrive
/// after the mouse does. Nothing else about the mouse changes then.
#[test]
fn a_mouse_gets_its_hook_maps_once_its_source_is_known() {
    let mouse = |product_id, unit_id| {
        let mut inventory = direct_inventory(None, unit_id);
        inventory.receiver.product_id = product_id;
        inventory
    };
    let snapshot = InventorySnapshot {
        inventories: vec![
            mouse(0xb001, [1, 0, 0, 0].into()),
            mouse(0xb002, [2, 0, 0, 0].into()),
        ],
        standalone: Vec::new(),
        hid_open_failures: false,
    };
    let mut orch = orchestrator(Config::default());
    orch.refresh_inventory(snapshot.clone(), InventoryRefreshKind::Observed);
    assert_eq!(other_hook_maps(&orch).len(), 1);

    let other = 1 - orch.current;
    orch.devices[other].transport = None;
    orch.rebuild();
    assert!(other_hook_maps(&orch).is_empty(), "no source yet");

    orch.refresh_inventory(snapshot, InventoryRefreshKind::Observed);
    assert_eq!(other_hook_maps(&orch).len(), 1, "source known");
}
