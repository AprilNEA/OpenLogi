use std::collections::BTreeMap;

use super::device_list::snapshot_candidate;
use super::*;

fn state_with_device() -> AppState {
    let resolver = AssetResolver::new();
    let (commands, _rx) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources::in_memory(Config::ephemeral(), &resolver, commands));
    let profile: DeviceProfile =
        serde_json::from_str(CANONICAL_DEVICE_PROFILE_JSON).expect("canonical profile");
    let snapshot = snapshot_candidate(&profile);
    let _ = state.apply_agent_snapshot(&snapshot, &resolver, &[]);
    state
}

#[test]
fn mode_crud_bindings_actions_and_snapshot_sync() {
    let mut state = state_with_device();
    let device_key = state
        .current_record()
        .expect("selected device")
        .device_key();
    let key = device_key.as_str().to_owned();

    assert_eq!(state.active_mode_for(&key), "default");
    assert_eq!(state.available_modes_for(&key), vec!["default"]);
    assert!(state.mode_actions_for(&key).is_empty());

    let events = state.commit_create_mode(&device_key, "media");
    assert!(!events.is_empty());
    assert_eq!(state.device_modes_for(&key), vec!["media"]);
    assert_eq!(state.available_modes_for(&key), vec!["default", "media"]);

    let actions = state.mode_actions_for(&key);
    assert!(actions.contains(&Action::CycleModes(Vec::new())));
    assert!(actions.contains(&Action::SetMode("media".into())));
    assert!(actions.contains(&Action::ToggleMode {
        from: "default".into(),
        to: "media".into(),
    }));

    let _ = state.commit_mode_binding(
        &device_key,
        "media",
        ButtonId::MiddleClick,
        Some(Binding::Single(Action::PlayPause)),
    );
    assert_eq!(
        state
            .mode_bindings_for(&key, "media")
            .and_then(|m| m.get(&ButtonId::MiddleClick)),
        Some(&Binding::Single(Action::PlayPause))
    );

    let _ = state.commit_set_default_mode(&device_key, Some("productivity"));
    assert_eq!(state.default_mode_for(&key), "productivity");
    assert_eq!(state.active_mode_for(&key), "productivity");

    let resolver = AssetResolver::new();
    let profile: DeviceProfile =
        serde_json::from_str(CANONICAL_DEVICE_PROFILE_JSON).expect("canonical profile");
    let mut snapshot = snapshot_candidate(&profile);
    snapshot.active_modes = BTreeMap::from([(key.clone(), "media".to_owned())]);
    let changes = state.apply_agent_snapshot(&snapshot, &resolver, &[]);
    assert!(!changes.events.is_empty());
    assert_eq!(state.active_mode_for(&key), "media");

    let _ = state.commit_mode_binding(&device_key, "media", ButtonId::MiddleClick, None);
    assert!(
        state
            .mode_bindings_for(&key, "media")
            .is_some_and(BTreeMap::is_empty)
    );

    let _ = state.commit_remove_mode(&device_key, "media");
    assert!(state.device_modes_for(&key).is_empty());
    assert_eq!(state.active_mode_for(&key), "productivity");
}

#[test]
fn mode_notifications_setting_toggles_cleanly() {
    let mut state = state_with_device();
    assert!(state.app_settings().mode_notifications);
    let _ = state.commit_mode_notifications(false);
    assert!(!state.app_settings().mode_notifications);
    let _ = state.commit_mode_notifications(true);
    assert!(state.app_settings().mode_notifications);
}
