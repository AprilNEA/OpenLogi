use openlogi_ipc::{ModeCommandError, NoticeKind};

use super::*;
use crate::runtime::ModeSwitch;

fn mouse_with_modes() -> Config {
    let mut cfg = Config::default();
    let key = "unit:01231d37";
    cfg.set_default_mode(key, Some("productivity"));
    cfg.set_binding(
        key,
        ButtonId::MiddleClick,
        Binding::Single(Action::MissionControl),
    );
    cfg.set_binding(key, ButtonId::Back, Binding::Single(Action::BrowserBack));
    cfg.set_mode_binding(
        key,
        "media",
        ButtonId::MiddleClick,
        Some(Binding::Single(Action::PlayPause)),
    );
    cfg.set_mode_binding(
        key,
        "media",
        ButtonId::Back,
        Some(Binding::Single(Action::PrevTrack)),
    );
    cfg.set_mode_binding(
        key,
        "editing",
        ButtonId::MiddleClick,
        Some(Binding::Single(Action::Undo)),
    );
    cfg.set_selected_device(Some(key.into()));
    cfg
}

fn hook_binding(orch: &Orchestrator, button: ButtonId) -> Option<Binding> {
    orch.shared()
        .hook_maps
        .read()
        .unwrap()
        .bindings
        .get(&button)
        .cloned()
}

#[tokio::test]
async fn mode_switches_republish_hook_maps_observable_state_and_osd_notice() {
    let observable = Arc::new(ObservableState::new("test".to_owned()));
    let mut orch = Orchestrator::new(mouse_with_modes(), Arc::clone(&observable));
    let mouse = dev("unit:01231d37", 1, true);
    let route = mouse.route.clone().unwrap();
    orch.devices = vec![mouse];
    orch.rebuild();

    assert_eq!(orch.active_mode("unit:01231d37"), Some("productivity"));
    assert_eq!(
        observable.snapshot().active_modes.get("unit:01231d37"),
        Some(&"productivity".to_owned())
    );
    assert_eq!(
        hook_binding(&orch, ButtonId::MiddleClick),
        Some(Binding::Single(Action::MissionControl))
    );

    // Cycle from a global trigger (device_key = None) targets the selected device.
    orch.switch_mode_for_action(
        None,
        &ModeSwitch::Cycle(vec![
            "productivity".into(),
            "media".into(),
            "editing".into(),
        ]),
    );
    assert_eq!(orch.active_mode("unit:01231d37"), Some("media"));
    assert_eq!(
        observable.snapshot().active_modes.get("unit:01231d37"),
        Some(&"media".to_owned())
    );
    assert_eq!(
        hook_binding(&orch, ButtonId::MiddleClick),
        Some(Binding::Single(Action::PlayPause))
    );

    let notices = observable.notices().observe(0).await.notices;
    assert_eq!(notices.len(), 1);
    assert!(matches!(
        &notices[0].kind,
        NoticeKind::ModeChanged { mode, .. } if mode == "media"
    ));

    // Toggle back and forth.
    orch.switch_mode_for_action(
        Some("unit:01231d37"),
        &ModeSwitch::Toggle {
            from: "productivity".into(),
            to: "media".into(),
        },
    );
    assert_eq!(orch.active_mode("unit:01231d37"), Some("productivity"));

    // Rapid switch replaces the previous mode notice instead of stacking.
    let notices = observable.notices().observe(0).await.notices;
    assert_eq!(notices.len(), 1);
    assert!(matches!(
        &notices[0].kind,
        NoticeKind::ModeChanged { mode, .. } if mode == "productivity"
    ));

    // Route-addressed RPCs read, set, cycle, and report errors cleanly.
    let state = orch.device_mode_for_route(&route).unwrap();
    assert_eq!(state.active, "productivity");
    assert_eq!(state.default_mode, "productivity");
    assert_eq!(state.available, vec!["productivity", "editing", "media"]);

    let state = orch.set_device_mode_for_route(&route, "editing").unwrap();
    assert_eq!(state.active, "editing");
    assert_eq!(
        hook_binding(&orch, ButtonId::MiddleClick),
        Some(Binding::Single(Action::Undo))
    );
    assert_eq!(
        hook_binding(&orch, ButtonId::Back),
        Some(Binding::Single(Action::BrowserBack)),
        "buttons omitted from a mode fall through to base bindings"
    );

    assert_eq!(
        orch.set_device_mode_for_route(&route, "nonexistent"),
        Err(ModeCommandError::UnknownMode {
            mode: "nonexistent".into()
        })
    );
    let other_route = DeviceRoute::Bolt {
        receiver_uid: "FFFF".into(),
        slot: 2,
    };
    assert_eq!(
        orch.device_mode_for_route(&other_route),
        Err(ModeCommandError::DeviceNotFound)
    );
}

#[tokio::test]
async fn mode_notifications_setting_silences_mode_osd() {
    let mut cfg = mouse_with_modes();
    cfg.app_settings.mode_notifications = false;
    let observable = Arc::new(ObservableState::new("test".to_owned()));
    let mut orch = Orchestrator::new(cfg, Arc::clone(&observable));
    orch.devices = vec![dev("unit:01231d37", 1, true)];
    orch.rebuild();

    orch.switch_mode_for_action(Some("unit:01231d37"), &ModeSwitch::Set("media".into()));
    assert_eq!(orch.active_mode("unit:01231d37"), Some("media"));
    assert!(observable.notices().observe(0).await.notices.is_empty());
}

#[test]
fn per_app_bindings_override_active_mode_and_reload_prunes_deleted_modes() {
    let mut cfg = mouse_with_modes();
    cfg.set_per_app_binding(
        "unit:01231d37",
        "com.google.Chrome",
        ButtonId::MiddleClick,
        Some(Action::NewTab),
    );
    let mut orch = orchestrator(cfg);
    orch.devices = vec![dev("unit:01231d37", 1, true)];
    orch.rebuild();

    orch.switch_mode_for_action(Some("unit:01231d37"), &ModeSwitch::Set("media".into()));
    orch.set_current_app(Some(ForegroundApp {
        id: "com.google.Chrome".into(),
        display_name: "Chrome".into(),
    }));

    let shared = orch.shared();
    let hooks = shared.hook_maps.read().unwrap();
    assert_eq!(
        hooks.bindings.get(&ButtonId::MiddleClick),
        Some(&Binding::Single(Action::NewTab)),
        "per-app binding overrides active mode"
    );
    assert_eq!(
        hooks.bindings.get(&ButtonId::Back),
        Some(&Binding::Single(Action::PrevTrack)),
        "active mode still applies to buttons without a per-app override"
    );
    drop(hooks);

    // Reloading a config that removes "media" falls back cleanly to default_mode.
    let mut updated = mouse_with_modes();
    updated.remove_mode("unit:01231d37", "media");
    orch.reload_config(updated);
    assert_eq!(orch.active_mode("unit:01231d37"), Some("productivity"));
}
