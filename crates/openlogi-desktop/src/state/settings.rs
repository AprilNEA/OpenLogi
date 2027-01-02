//! A `commit_*` whose value is already set writes nothing and is still reported.

use super::devices::SettingsKey;
use super::events::StateEvents;
use super::{AppState, StateEvent};
use crate::platform::app_icon::AppIconExt as _;
use gpui_kit::component::ThemeMode;
use openlogi_core::config::{
    AppIcon, AppSettings, Appearance, AssetSourcePreference, ConfigKey, DeviceViewMode,
    MicrophoneIndicatorPosition, MomentumScrolling, MouseProfileTarget, ThumbwheelSensitivity,
    UiScale, VerticalScrollSensitivity,
};
use openlogi_core::update_feed::UpdateChannel;

impl AppState {
    fn commit_app_setting<T: PartialEq>(
        &mut self,
        value: T,
        slot: impl FnOnce(&mut AppSettings) -> &mut T,
        persist: impl FnOnce(&mut Self) -> bool,
    ) -> StateEvents {
        let changed = self.config.edit(|config| {
            let current = slot(&mut config.app_settings);
            if *current == value {
                return false;
            }
            *current = value;
            true
        });
        if changed {
            persist(self);
        }
        StateEvent::SettingsChanged.into()
    }

    /// Read-only view; mutate via the `commit_*` methods below so the change is
    /// persisted.
    #[must_use]
    pub fn app_settings(&self) -> &AppSettings {
        &self.config.app_settings
    }
    /// The config value *is* the switch: the agent reads it (see
    /// `platform::registration`), and on Linux/Windows reconciles its autostart on
    /// config reload. Registration is only ensured opportunistically here, healing
    /// drift without re-prompting — and giving a dev build its explicit way in.
    pub fn commit_launch_at_login(&mut self, enabled: bool) -> StateEvents {
        if self.config.app_settings.launch_at_login == enabled {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.launch_at_login = enabled);
        if self.persist_and_reload("launch-at-login setting")
            && let Err(error) = crate::platform::registration::ensure_registered()
        {
            tracing::warn!(error, enabled, "service registration failed");
        }
        StateEvent::SettingsChanged.into()
    }
    /// The icon is hosted by the always-on agent: on macOS the `ReloadConfig` this
    /// triggers installs or removes the status item live; the Windows
    /// notification-area icon follows on the agent's next launch.
    ///
    /// The toggle is shown only where there's a tray (macOS + Windows), so the
    /// setter is gated the same way to stay dead-code-clean on Linux.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub fn commit_show_in_menu_bar(&mut self, enabled: bool) -> StateEvents {
        self.commit_app_setting(
            enabled,
            |s| &mut s.show_in_menu_bar,
            |s| s.persist_and_reload("show-in-menu-bar setting"),
        )
    }
    /// No immediate side effect beyond the next launch reading the new value.
    pub fn commit_check_for_updates(&mut self, enabled: bool) -> StateEvents {
        self.commit_app_setting(
            enabled,
            |s| &mut s.check_for_updates,
            |s| s.persist_config("update-check setting"),
        )
    }
    /// The updater reads it at the next launch, so there is no immediate side
    /// effect here.
    pub fn commit_update_channel(&mut self, channel: UpdateChannel) -> StateEvents {
        self.commit_app_setting(
            Some(channel),
            |s| &mut s.update_channel,
            |s| s.persist_config("update-channel setting"),
        )
    }
    /// The launch-time updater observer reads this live, so a newer version found
    /// after this is enabled downloads and stages on its own.
    pub fn commit_auto_install_updates(&mut self, enabled: bool) -> StateEvents {
        self.commit_app_setting(
            enabled,
            |s| &mut s.auto_install_updates,
            |s| s.persist_config("auto-install setting"),
        )
    }
    /// The caller re-applies the live theme via
    /// [`crate::ui::theme::apply_from_settings`]; this only writes the choice.
    pub fn commit_appearance(&mut self, appearance: Appearance) -> StateEvents {
        self.commit_app_setting(
            appearance,
            |s| &mut s.appearance,
            |s| s.persist_config("appearance setting"),
        )
    }
    /// Open window roots apply the new rem size when the caller refreshes them.
    pub fn commit_ui_scale(&mut self, scale: UiScale) -> StateEvents {
        self.commit_app_setting(
            scale,
            |s| &mut s.ui_scale,
            |s| s.persist_config("UI scale setting"),
        )
    }
    /// `None` is the OpenLogi brand theme.
    pub fn commit_theme(&mut self, mode: ThemeMode, name: Option<String>) -> StateEvents {
        self.commit_app_setting(
            name,
            |settings| match mode {
                ThemeMode::Light => &mut settings.theme_light,
                ThemeMode::Dark => &mut settings.theme_dark,
            },
            |s| s.persist_config("theme setting"),
        )
    }
    /// Unlike the theme settings this one leaves the process twice over: the icon
    /// is written onto the app bundle so it survives a quit, and the agent is told
    /// so it can restyle the menu-bar item — the one surface showing an icon that
    /// the GUI cannot reach.
    pub fn commit_app_icon(&mut self, icon: AppIcon) -> StateEvents {
        if self.config.app_settings.app_icon == icon {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.app_icon = icon);
        // Only wear what the config kept: a failed write rolls the setting
        // back, and an icon applied over that would outlive the choice it came
        // from — Finder would show one thing and Settings another.
        if self.persist_and_reload("app icon setting") {
            icon.apply();
        }
        StateEvent::SettingsChanged.into()
    }
    /// `None` is each theme's own radius.
    pub fn commit_ui_radius(&mut self, radius: Option<u8>) -> StateEvents {
        self.commit_app_setting(
            radius,
            |s| &mut s.ui_radius,
            |s| s.persist_config("UI radius setting"),
        )
    }
    /// Persist the Home device-gallery layout. An already-set value writes
    /// nothing and is still reported.
    pub fn commit_device_view_mode(&mut self, mode: DeviceViewMode) -> StateEvents {
        self.commit_app_setting(
            mode,
            |s| &mut s.device_view_mode,
            |s| s.persist_config("device view mode"),
        )
    }
    /// Whether OpenLogi manages `key` (capture + volatile re-apply).
    #[must_use]
    pub fn device_enabled(&self, key: &ConfigKey) -> bool {
        self.config.device(key).enabled
    }

    /// The record key is distinct per live serial-less camera even though their
    /// hardware settings intentionally share a model-scoped config key.
    pub fn commit_device_custom_name(
        &mut self,
        record_key: &super::RecordKey,
        key: &SettingsKey,
        custom_name: &str,
    ) -> StateEvents {
        let Some(record) = self.devices.records.iter().find(|record| {
            record.record_identity() == *record_key && record.settings_key().as_ref() == Some(key)
        }) else {
            return StateEvents::none();
        };
        let name_key = record.name_key();
        let custom_name = match custom_name.trim() {
            "" => None,
            name => Some(name.to_string()),
        };
        if self.config.device(&name_key).custom_name.as_deref() == custom_name.as_deref() {
            return StateEvent::InventoryChanged.into();
        }
        self.config.edit(|config| {
            config.edit_device(&name_key, |device| {
                device.custom_name.clone_from(&custom_name);
            });
        });
        if !self.persist_config("device name") {
            return StateEvent::InventoryChanged.into();
        }
        for record in self
            .devices
            .records
            .iter_mut()
            .filter(|record| record.record_identity() == *record_key)
        {
            record.display_name = custom_name
                .clone()
                .unwrap_or_else(|| record.model_name.clone());
        }
        StateEvent::InventoryChanged.into()
    }

    /// The agent tears down or re-arms the device's capture session on reload.
    pub fn commit_device_enabled(&mut self, key: &SettingsKey, enabled: bool) -> StateEvents {
        let events = StateEvent::DeviceConfigChanged(key.device_key().clone()).into();
        let key = key.device_key();
        if self.config.device(key).enabled == enabled {
            return events;
        }
        self.config
            .edit(|config| config.edit_device(key, |device| device.enabled = enabled));
        self.persist_and_reload("device enabled");
        events
    }

    /// The effective thumb-wheel sensitivity for `key` (its per-device
    /// override, else the app-wide default).
    #[must_use]
    pub fn device_thumbwheel_sensitivity(&self, key: &ConfigKey) -> ThumbwheelSensitivity {
        self.config.thumbwheel_sensitivity(key)
    }

    /// Committing the app-wide default *clears* the override — the slider is the
    /// device's only sensitivity control, so landing on the default is the "no
    /// override" gesture, and the device goes back to following Settings → General
    /// instead of pinning today's default forever.
    pub fn commit_device_thumbwheel_sensitivity(
        &mut self,
        key: &SettingsKey,
        sensitivity: ThumbwheelSensitivity,
    ) -> StateEvents {
        let events = StateEvent::DeviceConfigChanged(key.device_key().clone()).into();
        let key = key.device_key();
        if !self
            .config
            .edit(|config| config.set_device_thumbwheel_sensitivity(key, sensitivity))
        {
            return events;
        }
        self.persist_and_reload("device thumbwheel sensitivity");
        events
    }

    /// Devices without a per-device override follow it through the reloaded capture
    /// plans.
    pub fn commit_thumbwheel_sensitivity(
        &mut self,
        sensitivity: ThumbwheelSensitivity,
    ) -> StateEvents {
        self.commit_app_setting(
            sensitivity,
            |s| &mut s.thumbwheel_sensitivity,
            |s| s.persist_and_reload("thumbwheel sensitivity"),
        )
    }
    /// Persist the application target for mouse button profiles and reload the
    /// agent. An unchanged value writes nothing; failed saves restore the
    /// previous selection through the shared configuration rollback boundary.
    pub fn commit_mouse_profile_target(&mut self, target: MouseProfileTarget) -> StateEvents {
        self.commit_app_setting(
            target,
            |s| &mut s.mouse_profile_target,
            |s| s.persist_and_reload("mouse profile target"),
        )
    }
    /// The agent publishes the change to the scroll worker on config reload.
    pub fn commit_smooth_scroll(&mut self, enabled: bool) -> StateEvents {
        self.commit_app_setting(
            enabled,
            |s| &mut s.smooth_scroll,
            |s| s.persist_and_reload("smooth scroll"),
        )
    }
    /// The agent reads them on config reload, and re-arms a smoothed wheel's
    /// capture when the switch flips.
    pub fn commit_momentum_scrolling(&mut self, momentum: MomentumScrolling) -> StateEvents {
        self.commit_app_setting(
            momentum,
            |s| &mut s.momentum_scrolling,
            |s| s.persist_and_reload("momentum scrolling"),
        )
    }

    /// The effective momentum-scrolling settings for `key` (its per-device
    /// override, else the app-wide default).
    #[must_use]
    pub fn device_momentum_scrolling(&self, key: &ConfigKey) -> MomentumScrolling {
        self.config.momentum_scrolling(key)
    }

    /// Whether `key` has its own momentum-scrolling settings.
    #[must_use]
    pub fn has_device_momentum_scrolling(&self, key: &ConfigKey) -> bool {
        self.config
            .devices
            .get(key)
            .is_some_and(|device| device.momentum_scrolling.is_some())
    }

    /// Offline devices included.
    #[must_use]
    pub fn momentum_override_count(&self) -> usize {
        self.config
            .devices
            .values()
            .filter(|device| device.momentum_scrolling.is_some())
            .count()
    }

    /// Settings equal to the app-wide ones *clear* the override, so the device
    /// follows Settings → General again instead of pinning today's values.
    pub fn commit_device_momentum_scrolling(
        &mut self,
        key: &ConfigKey,
        momentum: MomentumScrolling,
    ) -> StateEvents {
        let events = StateEvent::DeviceConfigChanged(key.clone()).into();
        if !self
            .config
            .edit(|config| config.set_device_momentum_scrolling(key, momentum))
        {
            return events;
        }
        self.persist_and_reload("device momentum scrolling");
        events
    }

    /// The agent decides when a battery is low, so it reads the new value on config
    /// reload.
    pub fn commit_low_battery_notifications(&mut self, enabled: bool) -> StateEvents {
        self.commit_app_setting(
            enabled,
            |s| &mut s.low_battery_notifications,
            |s| s.persist_and_reload("low-battery notifications setting"),
        )
    }
    /// The agent decides what the indicator shows, so it reads the new value on
    /// config reload.
    pub fn commit_lock_key_notifications(&mut self, enabled: bool) -> StateEvents {
        self.commit_app_setting(
            enabled,
            |s| &mut s.lock_key_notifications,
            |s| s.persist_and_reload("lock-key notifications setting"),
        )
    }

    /// The agent posts the notifications, so it reads the new value on config
    /// reload.
    #[cfg(windows)]
    pub fn commit_dpi_notifications(&mut self, enabled: bool) -> StateEvents {
        self.commit_app_setting(
            enabled,
            |s| &mut s.dpi_notifications,
            |s| s.persist_and_reload("DPI notifications setting"),
        )
    }

    /// Persist whether the microphone mute badge is enabled.
    pub fn commit_microphone_mute_indicator(&mut self, enabled: bool) -> StateEvents {
        self.commit_app_setting(
            enabled,
            |s| &mut s.microphone_mute_indicator,
            |s| s.persist_and_reload("microphone mute indicator setting"),
        )
    }

    /// Persist whether the microphone badge includes text.
    pub fn commit_microphone_indicator_show_text(&mut self, enabled: bool) -> StateEvents {
        self.commit_app_setting(
            enabled,
            |s| &mut s.microphone_indicator_show_text,
            |s| s.persist_and_reload("microphone indicator text setting"),
        )
    }

    /// Persist the microphone badge placement.
    pub fn commit_microphone_indicator_position(
        &mut self,
        position: MicrophoneIndicatorPosition,
    ) -> StateEvents {
        self.commit_app_setting(
            position,
            |s| &mut s.microphone_indicator_position,
            |s| s.persist_and_reload("microphone indicator position setting"),
        )
    }

    /// The agent switches desktops, so it reads the new value on config reload.
    pub fn commit_animate_desktop_switch(&mut self, enabled: bool) -> StateEvents {
        self.commit_app_setting(
            enabled,
            |s| &mut s.animate_desktop_switch,
            |s| s.persist_and_reload("desktop switch animation setting"),
        )
    }
    /// The agent publishes the value to its scroll worker on config reload.
    pub fn commit_vertical_scroll_sensitivity(
        &mut self,
        sensitivity: VerticalScrollSensitivity,
    ) -> StateEvents {
        self.commit_app_setting(
            sensitivity,
            |s| &mut s.vertical_scroll_sensitivity,
            |s| s.persist_and_reload("vertical scroll sensitivity"),
        )
    }
    pub fn commit_auto_download_assets(&mut self, enabled: bool) -> StateEvents {
        self.commit_app_setting(
            enabled,
            |s| &mut s.auto_download_assets,
            |s| s.persist_config("auto-download-assets setting"),
        )
    }
    /// The Settings view requests a refresh separately when automatic downloads are
    /// enabled, so this setter remains side-effect-free beyond configuration I/O.
    pub fn commit_asset_source(&mut self, source: AssetSourcePreference) -> StateEvents {
        self.commit_app_setting(
            source,
            |s| &mut s.asset_source,
            |s| s.persist_config("asset-source setting"),
        )
    }
    /// Marks the prompt as seen so it never reappears.
    pub fn record_update_consent(&mut self, enabled: bool) -> StateEvents {
        self.config.edit(|config| {
            config.app_settings.check_for_updates = enabled;
            config.app_settings.update_prompt_seen = true;
        });
        self.persist_config("update-check consent");
        StateEvent::SettingsChanged.into()
    }
    /// `None` for "follow system". Distinct from the *active* locale that `None`
    /// resolves to at startup, so the Settings picker can show "Follow system" as
    /// the selected option.
    #[must_use]
    pub fn language(&self) -> Option<&str> {
        self.config.app_settings.language.as_deref()
    }
    /// Emitting the [`StateEvent::LanguageChanged`] this reports is what repaints
    /// open UI.
    pub fn commit_language(&mut self, language: Option<String>) -> StateEvents {
        if self.config.app_settings.language == language {
            return StateEvent::SettingsChanged.into();
        }
        self.config
            .edit(|config| config.app_settings.language = language);
        // Reload, not just persist: the agent renders the menu-bar tray in the
        // configured language and relocalizes it on config reload.
        self.persist_and_reload("language setting");
        openlogi_core::locale::activate(self.config.app_settings.language.as_deref());
        StateEvents::from(StateEvent::LanguageChanged).and(StateEvent::SettingsChanged)
    }
}
