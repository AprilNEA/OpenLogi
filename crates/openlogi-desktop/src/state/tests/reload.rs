//! Persisting a change: the rollback on a read-only config and the agent reload that follows.

use super::*;
use openlogi_core::config::{ConfigEdit, ConfigFile, ConfigRevision, MouseProfileTarget};
use openlogi_core::update_feed::UpdateChannel;

#[test]
fn read_only_config_rolls_back_mutations_and_does_not_reload_agent() {
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        persistence: ConfigPersistence::ReadOnly("invalid config".into()),
        ..Sources::in_memory(Config::default(), &resolver, commands)
    });

    let _ = state.commit_thumbwheel_sensitivity(ThumbwheelSensitivity::from_rounded(50.0));
    let _ = state.commit_smooth_scroll(true);
    let _ = state.commit_vertical_scroll_sensitivity(VerticalScrollSensitivity::from_rounded(7.0));
    let _ = state.commit_mouse_profile_target(MouseProfileTarget::Focused);
    let _ = state.commit_lock_key_notifications(false);
    let _ = state.commit_animate_desktop_switch(false);

    assert_eq!(
        state.app_settings().thumbwheel_sensitivity,
        ThumbwheelSensitivity::DEFAULT
    );
    assert!(!state.app_settings().smooth_scroll);
    assert_eq!(
        state.app_settings().vertical_scroll_sensitivity,
        VerticalScrollSensitivity::DEFAULT
    );
    assert_eq!(
        state.app_settings().mouse_profile_target,
        MouseProfileTarget::Pointer
    );
    assert!(state.app_settings().lock_key_notifications);
    assert!(state.app_settings().animate_desktop_switch);
    assert_eq!(state.config_issue(), Some("invalid config"));
    assert!(receiver.try_recv().is_err());
}

#[test]
fn desktop_switch_animation_persists_and_reloads_only_when_changed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let (config, file) = ConfigFile::load_from_path(&path).unwrap();
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        persistence: ConfigPersistence::UserFile(file),
        ..Sources::in_memory(config, &resolver, commands)
    });
    assert!(matches!(
        receiver.try_recv(),
        Ok(crate::services::ipc::Command::LoadConfig(_))
    ));
    assert!(
        state.app_settings().animate_desktop_switch,
        "desktop switches slide unless the user turns it off"
    );

    for enabled in [false, true] {
        assert_eq!(
            state.commit_animate_desktop_switch(enabled),
            [StateEvent::SettingsChanged]
        );
        assert_eq!(state.app_settings().animate_desktop_switch, enabled);
        assert_eq!(
            Config::load_from_path(&path)
                .unwrap()
                .app_settings
                .animate_desktop_switch,
            enabled
        );
        assert!(
            matches!(
                receiver.try_recv(),
                Ok(crate::services::ipc::Command::ReloadConfig(_))
            ),
            "a save reloads the agent"
        );
        assert!(receiver.try_recv().is_err());

        assert_eq!(
            state.commit_animate_desktop_switch(enabled),
            [StateEvent::SettingsChanged]
        );
        assert!(
            receiver.try_recv().is_err(),
            "an unchanged setting must not reload"
        );
    }
}

#[test]
fn mouse_profile_target_persists_and_reloads_only_when_changed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let (config, file) = ConfigFile::load_from_path(&path).unwrap();
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        persistence: ConfigPersistence::UserFile(file),
        ..Sources::in_memory(config, &resolver, commands)
    });
    // A file-backed AppState loads the file into the agent once at startup,
    // independently of edits.
    assert!(matches!(
        receiver.try_recv(),
        Ok(crate::services::ipc::Command::LoadConfig(_))
    ));
    assert!(receiver.try_recv().is_err());

    for target in [MouseProfileTarget::Focused, MouseProfileTarget::Pointer] {
        assert_eq!(
            state.commit_mouse_profile_target(target),
            [StateEvent::SettingsChanged]
        );
        assert_eq!(state.app_settings().mouse_profile_target, target);
        assert_eq!(
            Config::load_from_path(&path)
                .unwrap()
                .app_settings
                .mouse_profile_target,
            target
        );
        let Ok(crate::services::ipc::Command::ReloadConfig(reload)) = receiver.try_recv() else {
            panic!("a save reloads the agent");
        };
        assert_eq!(
            reload.revision,
            ConfigRevision::of(&std::fs::read_to_string(&path).unwrap()),
            "the reload names the revision of the file the save wrote"
        );
        assert!(receiver.try_recv().is_err());

        let _ = state.commit_mouse_profile_target(target);
        assert!(
            receiver.try_recv().is_err(),
            "unchanged selection must not reload"
        );
    }
}

#[test]
fn smooth_scroll_change_reloads_the_agent_once() {
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources::in_memory(Config::default(), &resolver, commands));

    let _ = state.commit_smooth_scroll(true);

    assert!(state.app_settings().smooth_scroll);
    assert!(matches!(
        receiver.try_recv(),
        Ok(crate::services::ipc::Command::ReloadConfig(_))
    ));

    let _ = state.commit_smooth_scroll(true);
    assert!(receiver.try_recv().is_err());
}

#[test]
fn momentum_scrolling_change_reloads_the_agent_once() {
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources::in_memory(Config::default(), &resolver, commands));
    assert!(
        !state.app_settings().momentum_scrolling.enabled,
        "off unless turned on"
    );

    let momentum = openlogi_core::config::MomentumScrolling {
        enabled: true,
        ..state.app_settings().momentum_scrolling
    };
    let _ = state.commit_momentum_scrolling(momentum);

    assert!(state.app_settings().momentum_scrolling.enabled);
    assert!(matches!(
        receiver.try_recv(),
        Ok(crate::services::ipc::Command::ReloadConfig(_))
    ));

    let _ = state.commit_momentum_scrolling(momentum);
    assert!(receiver.try_recv().is_err());
}

#[test]
fn a_device_momentum_override_clears_when_it_matches_general() {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources::in_memory(Config::default(), &resolver, commands));
    let key = ConfigKey::legacy_model("mouse");
    let own = openlogi_core::config::MomentumScrolling {
        enabled: true,
        ..state.app_settings().momentum_scrolling
    };
    let _ = state.commit_device_momentum_scrolling(&key, own);
    assert!(state.has_device_momentum_scrolling(key.as_ref()));
    assert_eq!(state.device_momentum_scrolling(key.as_ref()), own);
    assert_eq!(state.momentum_override_count(), 1);
    assert!(
        !state.app_settings().momentum_scrolling.enabled,
        "Settings → General is untouched"
    );

    let general = openlogi_core::config::MomentumScrolling {
        glide_ms: 800,
        ..state.app_settings().momentum_scrolling
    };
    let _ = state.commit_momentum_scrolling(general);
    assert_eq!(state.device_momentum_scrolling(key.as_ref()), own);
    let _ = state.commit_device_momentum_scrolling(&key, general);
    assert!(!state.has_device_momentum_scrolling(key.as_ref()));
    assert_eq!(state.momentum_override_count(), 0);
    assert_eq!(state.device_momentum_scrolling(key.as_ref()), general);
}

#[test]
fn turning_off_low_battery_notifications_reloads_the_agent_once() {
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources::in_memory(Config::default(), &resolver, commands));
    assert!(
        state.app_settings().low_battery_notifications,
        "notices are on unless the user turns them off"
    );

    let _ = state.commit_low_battery_notifications(false);

    assert!(!state.app_settings().low_battery_notifications);
    assert!(matches!(
        receiver.try_recv(),
        Ok(crate::services::ipc::Command::ReloadConfig(_))
    ));

    let _ = state.commit_low_battery_notifications(false);
    assert!(receiver.try_recv().is_err());
}

#[test]
fn lock_key_notifications_persist_and_reload_only_when_changed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let (config, file) = ConfigFile::load_from_path(&path).unwrap();
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        persistence: ConfigPersistence::UserFile(file),
        ..Sources::in_memory(config, &resolver, commands)
    });
    assert!(matches!(
        receiver.try_recv(),
        Ok(crate::services::ipc::Command::LoadConfig(_))
    ));
    assert!(
        state.app_settings().lock_key_notifications,
        "the indicator is on unless the user turns it off"
    );

    for enabled in [false, true] {
        assert_eq!(
            state.commit_lock_key_notifications(enabled),
            [StateEvent::SettingsChanged]
        );
        assert_eq!(state.app_settings().lock_key_notifications, enabled);
        assert_eq!(
            Config::load_from_path(&path)
                .unwrap()
                .app_settings
                .lock_key_notifications,
            enabled
        );
        assert!(
            matches!(
                receiver.try_recv(),
                Ok(crate::services::ipc::Command::ReloadConfig(_))
            ),
            "a save reloads the agent"
        );
        assert!(receiver.try_recv().is_err());

        assert_eq!(
            state.commit_lock_key_notifications(enabled),
            [StateEvent::SettingsChanged]
        );
        assert!(
            receiver.try_recv().is_err(),
            "an unchanged setting must not reload"
        );
    }
}

#[cfg(windows)]
#[test]
fn dpi_notifications_persist_and_reload_only_when_changed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let (config, file) = ConfigFile::load_from_path(&path).unwrap();
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        persistence: ConfigPersistence::UserFile(file),
        ..Sources::in_memory(config, &resolver, commands)
    });
    assert!(matches!(
        receiver.try_recv(),
        Ok(crate::services::ipc::Command::LoadConfig(_))
    ));
    assert!(!state.app_settings().dpi_notifications);
    for enabled in [true, false] {
        assert_eq!(
            state.commit_dpi_notifications(enabled),
            [StateEvent::SettingsChanged]
        );
        assert_eq!(state.app_settings().dpi_notifications, enabled);
        let persisted = Config::load_from_path(&path).unwrap();
        assert_eq!(persisted.app_settings.dpi_notifications, enabled);
        assert!(matches!(
            receiver.try_recv(),
            Ok(crate::services::ipc::Command::ReloadConfig(_))
        ));
        let _ = state.commit_dpi_notifications(enabled);
        assert!(receiver.try_recv().is_err());
    }
}

/// A live language switch runs inside `AppState::update`, and the menu rebuild
/// it schedules reads the same entity (the Device menu lists devices). Rebuilt
/// synchronously that read is re-entrant and panics ("cannot read … while it is
/// already being updated"), which crashed 0.8.0 on every language change.
#[gpui::test]
fn language_switch_rebuilds_menus_after_the_state_update(cx: &mut gpui::TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock();
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources::in_memory(Config::default(), &resolver, commands));

    cx.update(|cx| {
        AppState::set_global(cx.new(|_| state), cx);
        AppState::apply(cx, |state| state.commit_language(Some("zh-CN".into())));
    });

    cx.read(|cx| {
        assert_eq!(
            AppState::try_read(cx).and_then(AppState::language),
            Some("zh-CN")
        );
    });
}

#[test]
fn agent_reload_error_stays_visible_until_a_successful_confirmation() {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources::in_memory(Config::default(), &resolver, commands));
    assert_eq!(
        state.apply_config_reload_result(Err(openlogi_ipc::ConfigReloadError {
            message: "agent rejected config".into(),
        })),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(state.config_issue(), Some("agent rejected config"));
    assert_eq!(
        state.apply_config_reload_result(Ok(())),
        [StateEvent::SettingsChanged]
    );
    assert_eq!(state.config_issue(), None);
}

#[test]
fn file_changed_after_general_save_reconciles_external_settings_without_resaving() {
    let directory = tempfile::tempdir().expect("temporary config directory");
    let path = directory.path().join(openlogi_core::paths::CONFIG_FILE);
    let (config, file) = ConfigFile::load_from_path(&path).expect("tracked config");
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        persistence: ConfigPersistence::UserFile(file),
        ..Sources::in_memory(config, &resolver, commands)
    });
    assert!(matches!(
        receiver.try_recv(),
        Ok(crate::services::ipc::Command::LoadConfig(_))
    ));

    assert_eq!(
        state.commit_smooth_scroll(true),
        [StateEvent::SettingsChanged]
    );
    assert!(state.app_settings().smooth_scroll);
    assert!(matches!(
        receiver.try_recv(),
        Ok(crate::services::ipc::Command::ReloadConfig(_))
    ));

    let mut external = Config::load_from_path(&path).expect("external config");
    external.app_settings.smooth_scroll = false;
    external.app_settings.animate_desktop_switch = false;
    external.save_to_path(&path).expect("external edit");

    assert_eq!(
        state.apply_saved_config_reload_result(Ok(
            openlogi_ipc::SavedConfigVerdict::FileChangedAfterSave,
        )),
        [StateEvent::SettingsChanged]
    );
    assert!(!state.app_settings().smooth_scroll);
    assert!(!state.app_settings().animate_desktop_switch);
    let persisted = Config::load_from_path(&path).expect("external config remains on disk");
    assert!(!persisted.app_settings.smooth_scroll);
    assert!(!persisted.app_settings.animate_desktop_switch);
    let Ok(crate::services::ipc::Command::ReloadConfig(reload)) = receiver.try_recv() else {
        panic!("the adopted revision needs its own reload");
    };
    assert_eq!(
        reload.revision,
        ConfigRevision::of(&std::fs::read_to_string(&path).unwrap()),
        "reload the refreshed file, never the stale save"
    );
    assert!(receiver.try_recv().is_err());
}

#[test]
fn an_update_channel_pick_adds_only_its_line_to_a_user_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let resolver = AssetResolver::new();
    let file_backed = |resolver: &AssetResolver| {
        let (config, file) = ConfigFile::load_from_path(&path).unwrap();
        let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(Sources {
            persistence: ConfigPersistence::UserFile(file),
            ..Sources::in_memory(config, resolver, commands)
        });
        (state, receiver)
    };

    let (mut state, _receiver) = file_backed(&resolver);
    let _ = state.commit_animate_desktop_switch(false);
    let written = std::fs::read_to_string(&path).unwrap();
    assert_eq!(written.matches("[app_settings]\n").count(), 1, "{written}");
    let edited = written.replacen(
        "[app_settings]\n",
        "# Edited by hand.\n[app_settings]\n# Slide off.\n",
        1,
    );
    std::fs::write(&path, &edited).unwrap();

    let (mut state, _receiver) = file_backed(&resolver);
    assert_eq!(
        state.commit_update_channel(UpdateChannel::Beta),
        [StateEvent::SettingsChanged]
    );
    let saved = std::fs::read_to_string(&path).unwrap();
    let line = "update_channel = \"beta\"\n";
    assert_eq!(saved.matches(line).count(), 1, "{saved}");
    assert_eq!(
        saved.replacen(line, "", 1),
        edited,
        "the pick adds only its line"
    );
    assert_eq!(
        Config::load_from_path(&path)
            .unwrap()
            .app_settings
            .update_channel,
        Some(UpdateChannel::Beta)
    );
}

/// The agent is still scanning, so nothing else in the snapshot changes the
/// state.
fn agent_loaded(revision: ConfigRevision) -> AgentSnapshot {
    AgentSnapshot {
        status: AgentStatus {
            accessibility_granted: true,
            hook_installed: true,
            launch_at_login: false,
            inventory: InventoryHealth::Scanning,
            protocol_version: PROTOCOL_VERSION,
            agent_version: "reload-test".to_string(),
            input_monitoring_granted: true,
            hid_open_failures: false,
            secure_input: openlogi_ipc::SecureInput::Off,
            virtual_keyboard: openlogi_ipc::VirtualKeyboardStatus::Unsupported,
        },
        inventory: Vec::new(),
        standalone: Vec::new(),
        camera_active: false,
        pairing: None,
        foreground: ForegroundApps::default(),
        lights: Vec::new(),
        flow: openlogi_ipc::FlowStatus::default(),
        config_revision: revision,
    }
}

fn file_backed_mouse(
    path: &std::path::Path,
    resolver: &AssetResolver,
) -> (
    AppState,
    tokio::sync::mpsc::UnboundedReceiver<crate::services::ipc::Command>,
) {
    let (config, file) = ConfigFile::load_from_path(path).unwrap();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[direct_inventory([0xa3, 0x93, 0xca, 0xe0].into())],
        persistence: ConfigPersistence::UserFile(file),
        ..Sources::in_memory(config, resolver, commands)
    });
    super::fn_lock::drain(&mut receiver);
    (state, receiver)
}

#[test]
fn a_save_another_writer_made_is_adopted_once_the_agent_loads_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let resolver = AssetResolver::new();
    let (mut state, mut receiver) = file_backed_mouse(&path, &resolver);
    let before = state.config.revision();
    let _ = state.commit_animate_desktop_switch(false);
    super::fn_lock::drain(&mut receiver);

    let behind = state.apply_agent_snapshot(&agent_loaded(before), &resolver, &[]);
    assert!(!behind.events.contains(&StateEvent::SettingsChanged));
    assert!(
        receiver.try_recv().is_err(),
        "the file is this window's save"
    );

    // The menu-bar item saves.
    let mut edit = ConfigEdit::load(&path).unwrap();
    edit.config_mut().app_settings.smooth_scroll = true;
    let elsewhere = edit.commit().unwrap();
    let adopted = state.apply_agent_snapshot(&agent_loaded(elsewhere), &resolver, &[]);

    assert!(adopted.events.contains(&StateEvent::SettingsChanged));
    assert!(state.app_settings().smooth_scroll);
    assert!(!state.app_settings().animate_desktop_switch);
    let Ok(crate::services::ipc::Command::ReloadConfig(reload)) = receiver.try_recv() else {
        panic!("the agent confirms the adopted revision");
    };
    assert_eq!(reload.revision, elsewhere);
    assert!(receiver.try_recv().is_err());
    let again = state.apply_agent_snapshot(&agent_loaded(elsewhere), &resolver, &[]);
    assert!(!again.events.contains(&StateEvent::SettingsChanged));

    let _ = state.commit_animate_desktop_switch(true);
    assert_eq!(state.config_issue(), None);
    let saved = Config::load_from_path(&path).unwrap();
    assert!(
        saved.app_settings.smooth_scroll,
        "the other writer's save stays"
    );
    assert!(saved.app_settings.animate_desktop_switch);
}

#[test]
fn a_return_to_an_earlier_revision_is_adopted_after_a_local_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    Config::default().save_to_path(&path).unwrap();
    let resolver = AssetResolver::new();
    let (mut state, mut receiver) = file_backed_mouse(&path, &resolver);
    let original = state.config.revision();
    let _ = state.apply_agent_snapshot(&agent_loaded(original), &resolver, &[]);

    let _ = state.commit_smooth_scroll(true);
    super::fn_lock::drain(&mut receiver);
    let _ = state.apply_saved_config_reload_result(Ok(openlogi_ipc::SavedConfigVerdict::Accepted));
    assert!(state.app_settings().smooth_scroll);

    let mut edit = ConfigEdit::load(&path).unwrap();
    edit.config_mut().app_settings.smooth_scroll = false;
    assert_eq!(
        edit.commit().unwrap(),
        original,
        "another writer restores x"
    );
    let adopted = state.apply_agent_snapshot(&agent_loaded(original), &resolver, &[]);

    assert!(adopted.events.contains(&StateEvent::SettingsChanged));
    assert!(!state.app_settings().smooth_scroll);
    assert_eq!(state.config.revision(), original);
    super::fn_lock::drain(&mut receiver);
    let _ = state.commit_animate_desktop_switch(false);
    assert_eq!(
        state.config_issue(),
        None,
        "the next save must not conflict"
    );
    let disk = Config::load_from_path(&path).unwrap();
    assert!(!disk.app_settings.smooth_scroll);
    assert!(!disk.app_settings.animate_desktop_switch);
}

#[test]
fn adopting_a_newer_file_clears_a_resolved_save_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let resolver = AssetResolver::new();
    let (mut state, mut receiver) = file_backed_mouse(&path, &resolver);
    let mut external = ConfigEdit::load(&path).unwrap();
    external.config_mut().app_settings.smooth_scroll = true;
    let revision = external.commit().unwrap();

    let _ = state.commit_animate_desktop_switch(false);
    assert!(state.config_issue().is_some(), "the stale save conflicts");
    assert!(state.app_settings().animate_desktop_switch, "rolled back");
    assert!(receiver.try_recv().is_err(), "failed saves never reload");
    let adopted = state.apply_agent_snapshot(&agent_loaded(revision), &resolver, &[]);

    assert!(adopted.events.contains(&StateEvent::SettingsChanged));
    assert!(state.app_settings().smooth_scroll);
    assert_eq!(state.config.revision(), revision);
    assert_eq!(
        state.config_issue(),
        None,
        "the conflict is already resolved"
    );
}

#[test]
fn another_writers_save_is_adopted_after_a_failed_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let resolver = AssetResolver::new();
    let (mut state, _receiver) = file_backed_mouse(&path, &resolver);
    let mut edit = ConfigEdit::load(&path).unwrap();
    edit.config_mut().app_settings.smooth_scroll = true;
    let elsewhere = edit.commit().unwrap();
    let saved = std::fs::read(&path).unwrap();

    std::fs::write(&path, "not [toml").unwrap();
    let unread = state.apply_agent_snapshot(&agent_loaded(elsewhere), &resolver, &[]);
    assert!(!unread.events.contains(&StateEvent::SettingsChanged));

    std::fs::write(&path, saved).unwrap();
    let adopted = state.apply_agent_snapshot(&agent_loaded(elsewhere), &resolver, &[]);
    assert!(adopted.events.contains(&StateEvent::SettingsChanged));
    assert!(state.app_settings().smooth_scroll);
}

#[test]
fn adopting_another_writers_save_keeps_a_dpi_the_mouse_has_not_answered() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let mut seed = Config::default();
    seed.edit_device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY), |device| {
        device.dpi = Some(Dpi::new(800));
    });
    seed.save_to_path(&path).unwrap();
    let resolver = AssetResolver::new();
    let (mut state, mut receiver) = file_backed_mouse(&path, &resolver);
    let key = state.current_record().unwrap().device_key();
    let requested = Dpi::new(2400);
    let _ = state.commit_dpi(requested);
    let write = super::fn_lock::drain(&mut receiver)
        .into_iter()
        .find_map(|command| match command {
            crate::services::ipc::Command::SetDpi(set) => Some(set.write),
            _ => None,
        })
        .expect("a DPI write");

    let mut edit = ConfigEdit::load(&path).unwrap();
    edit.config_mut()
        .edit_device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY), |device| {
            device.invert_scroll = true;
        });
    let elsewhere = edit.commit().unwrap();
    let _ = state.apply_agent_snapshot(&agent_loaded(elsewhere), &resolver, &[]);

    assert!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .invert_scroll,
        "adopted"
    );
    assert_eq!(state.dpi(), requested, "the requested DPI keeps showing");

    let _ = state.apply_dpi_written(&key, write, requested, Ok(()));
    assert_eq!(state.config_issue(), None);
    let saved = Config::load_from_path(&path).unwrap();
    assert_eq!(
        saved.device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY)).dpi,
        Some(requested)
    );
    assert!(
        saved
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .invert_scroll
    );
}

#[test]
fn microphone_indicator_setting_persists_and_reloads_the_agent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let (config, file) = ConfigFile::load_from_path(&path).unwrap();
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        persistence: ConfigPersistence::UserFile(file),
        ..Sources::in_memory(config, &resolver, commands)
    });
    let _ = receiver.try_recv();
    assert!(!state.app_settings().microphone_mute_indicator);
    for enabled in [true, false] {
        assert_eq!(
            state.commit_microphone_mute_indicator(enabled),
            [StateEvent::SettingsChanged]
        );
        assert_eq!(
            Config::load_from_path(&path)
                .unwrap()
                .app_settings
                .microphone_mute_indicator,
            enabled
        );
        assert!(matches!(
            receiver.try_recv(),
            Ok(crate::services::ipc::Command::ReloadConfig(_))
        ));
        assert_eq!(
            state.commit_microphone_mute_indicator(enabled),
            [StateEvent::SettingsChanged]
        );
        assert!(receiver.try_recv().is_err());
    }
}

#[test]
fn microphone_indicator_options_persist_and_reload_the_agent() {
    use openlogi_core::config::MicrophoneIndicatorPosition;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let (config, file) = ConfigFile::load_from_path(&path).unwrap();
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        persistence: ConfigPersistence::UserFile(file),
        ..Sources::in_memory(config, &resolver, commands)
    });
    let _ = receiver.try_recv();
    let _ = state.commit_microphone_indicator_show_text(false);
    assert!(matches!(
        receiver.try_recv(),
        Ok(crate::services::ipc::Command::ReloadConfig(_))
    ));
    let _ = state.commit_microphone_indicator_position(MicrophoneIndicatorPosition::BottomCenter);
    assert!(matches!(
        receiver.try_recv(),
        Ok(crate::services::ipc::Command::ReloadConfig(_))
    ));
    let loaded = Config::load_from_path(&path).unwrap();
    assert!(!loaded.app_settings.microphone_indicator_show_text);
    assert_eq!(
        loaded.app_settings.microphone_indicator_position,
        MicrophoneIndicatorPosition::BottomCenter
    );
    let _ = state.commit_microphone_indicator_show_text(false);
    let _ = state.commit_microphone_indicator_position(MicrophoneIndicatorPosition::BottomCenter);
    assert!(
        receiver.try_recv().is_err(),
        "unchanged options must not reload"
    );
}
