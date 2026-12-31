//! User configuration, persisted as TOML at the platform-standard config
//! path.
//!
//! Per-device state (button bindings, …) lives under the
//! [`Config::devices`] map, keyed by the device's own identity such as
//! `"unit:6be9d300"` — or, for a device that reports none, by the route it was
//! reached on, such as `"receiver:abc123:slot:2"`. Schema migrations branch on
//! [`Config::schema_version`].

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

mod button_map;
mod device;
#[cfg(feature = "fs")]
mod edit;
#[cfg(feature = "fs")]
mod file;
mod flow;
mod function_key;
mod gestures;
mod identity;
mod key_face;
mod key_trigger;
mod live_key;
mod migrate;
mod per_app;
mod per_device;
mod revision;
mod settings;
mod wheel_hold;

// Stacked, not `all(test, …)`: clippy reads the combined form as a test
// outside a test module and withdraws the `unwrap`/`expect` exemption.
#[cfg(test)]
#[cfg(feature = "fs")]
mod tests;

pub use device::{DeviceConfig, DeviceIdentity, DisableKey, LinkConfig, LinkOverrides};
#[cfg(feature = "fs")]
pub use edit::{ConfigEdit, DeviceEdit, DeviceEditError, DeviceSetting};
#[cfg(all(test, feature = "fs", unix))]
use file::resolve_symlinks;
#[cfg(feature = "fs")]
pub use file::{ConfigError, ConfigFile};
#[cfg(all(test, feature = "fs"))]
use file::{backup_existing_config, config_backup_path};
pub use flow::{
    FlowConfig, FlowConfigError, FlowConfigParts, FlowDevice, FlowEdge, FlowHostSlot, FlowLayout,
    FlowPeer, FlowPeerName, FlowPublicKey, SELF_CHANNEL,
};
pub use function_key::FunctionKey;
pub use identity::canonical_device_key;
#[cfg(feature = "fs")]
pub use key_face::PictureWatch;
pub use key_face::{
    FileRevision, GradientDirection, KeyFaceStyle, KeyGradient, KeySymbol, PictureRevisions,
    is_local_picture_path,
};
pub use key_trigger::{KeyModifiers, KeyTrigger, KeyboardConfig, ParseTriggerError};
pub use live_key::{LiveKey, LiveSource};
pub use revision::ConfigRevision;
pub use settings::LightSettings;
pub use settings::{
    AppIcon, AppSettings, Appearance, AssetSourcePreference, CameraControls, CameraStreamMode,
    DeviceViewMode, GKeyOwner, GamingKeyMode, GlideShape, KeyDisplayBrightness, Lighting,
    MicrophoneIndicatorAppearance, MicrophoneIndicatorPosition, MomentumParams, MomentumScrolling,
    MouseProfileTarget, OnboardMemory, SMARTSHIFT_AUTO_DISENGAGE_DEFAULT,
    SMARTSHIFT_MIN_AUTO_DISENGAGE, ScrollResolution, SmartShift, ThumbwheelSensitivity, UiScale,
    VerticalScrollSensitivity, WheelMode,
};

use crate::app::AppAliases;
use crate::binding::Action;
#[cfg(all(test, feature = "fs"))]
use crate::binding::{Binding, ButtonId, GestureDirection};
/// The schema version the current build produces. Bumped whenever the
/// persisted shape or enum vocabulary changes; readers inspect this value
/// before consuming the rest of the file. An added field needs the bump too: an
/// older build then refuses the file at the version check, instead of failing
/// on the unknown field.
///
/// [`Config::load_from_path`] accepts versions `1` through this one, and
/// `config/migrate.rs` holds the migrations. The note below covers the current
/// version only; git history has the earlier ones.
///
/// v12 adds `clipboard` to the `[flow]` section. A file without it loads with
/// clipboard sync on. It also adds the microphone indicator settings, off when
/// absent.
///
/// v12 also adds the MX Creative Keypad's per-device LCD settings:
/// [`DeviceConfig::key_display_brightness`], the styled faces of its LCD keys
/// ([`DeviceConfig::key_faces`], [`DeviceConfig::per_app_key_faces`]) and the
/// keys that show a live value ([`DeviceConfig::live_keys`]). A file without
/// them leaves the panel as the device holds it and draws each key's action
/// icon.
pub const SCHEMA_VERSION: u32 = 12;

/// Top-level config document.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// On load, supported older layouts migrate, while zero and newer layouts are
    /// rejected rather than silently losing settings.
    pub schema_version: u32,
    /// Non-device-scoped preferences (autostart, tray, language, …).
    #[serde(default, skip_serializing_if = "AppSettings::is_default")]
    pub app_settings: AppSettings,
    /// Physical config key, persisted so a restart restores the last view rather
    /// than always landing on the first paired device. `None` means "fall back to
    /// the first device".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_device: Option<String>,
    /// Cross-machine Flow handoff configuration.
    #[serde(default, skip_serializing_if = "FlowConfig::is_default")]
    pub flow: FlowConfig,
    #[serde(skip)]
    // The field stays in every build: `Config::ephemeral()` is public API, and a
    // field that exists conditionally is a struct whose shape depends on a feature.
    #[cfg_attr(
        not(feature = "fs"),
        expect(dead_code, reason = "only the `fs` half suppresses a save")
    )]
    ephemeral: bool,
    /// Normally keyed by the device's own identity such as `"unit:6be9d300"` — or,
    /// for a device that reports none, by the route it was reached on, such as
    /// `"receiver:abc123:slot:2"`. A serial-less camera's custom name instead uses
    /// its OS capture id so same-model cameras remain distinguishable.
    #[serde(default)]
    pub devices: BTreeMap<String, DeviceConfig>,
    /// Independent of device. `#[serde(default)]` keeps older configs without a
    /// `[keyboard]` section loading unchanged.
    #[serde(default)]
    pub keyboard: KeyboardConfig,
    /// One name for an application across the identifiers each platform reports, so
    /// a per-app profile keyed `app:<alias>` applies on every platform the alias
    /// lists. Loading rejects an `app:` profile key that names no alias here.
    #[serde(default, skip_serializing_if = "AppAliases::is_empty")]
    pub apps: AppAliases,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            app_settings: AppSettings::default(),
            selected_device: None,
            flow: FlowConfig::default(),
            devices: BTreeMap::new(),
            ephemeral: false,
            keyboard: KeyboardConfig::default(),
            apps: AppAliases::default(),
        }
    }
}

impl Config {
    /// [`Self::save_atomic`] is a no-op. For tests that drive the state layer's
    /// persistence paths — with a default config those would overwrite the
    /// developer's real `config.toml` with test fixtures.
    #[must_use]
    pub fn ephemeral() -> Self {
        Self {
            ephemeral: true,
            ..Self::default()
        }
    }

    /// Keyboard bindings are device-agnostic: one map applies across all keyboards.
    pub fn set_keyboard_binding(&mut self, trigger: KeyTrigger, action: Option<Action>) {
        match action {
            Some(a) => {
                self.keyboard.bindings.insert(trigger, a);
            }
            None => {
                self.keyboard.bindings.remove(&trigger);
            }
        }
    }

    /// The global keyboard F-key bindings (read accessor).
    #[must_use]
    pub fn keyboard_bindings(&self) -> &BTreeMap<KeyTrigger, Action> {
        &self.keyboard.bindings
    }

    /// HID++ config key of the active device, if any.
    #[must_use]
    pub fn selected_device(&self) -> Option<&str> {
        self.selected_device.as_deref()
    }

    /// Update the active device.
    pub fn set_selected_device(&mut self, key: Option<String>) {
        self.selected_device = key;
    }
}
