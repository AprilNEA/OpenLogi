//! User configuration, persisted as TOML at the platform-standard config
//! path.
//!
//! Per-device state (button bindings, …) lives under the
//! [`Config::devices`] map, keyed by the device's own identity such as
//! `"unit:6be9d300"` — or, for a device that reports none, by the route it was
//! reached on, such as `"receiver:abc123:slot:2"`. Schema migrations branch on
//! [`Config::schema_version`].

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

mod button_map;
mod device;
mod drag_hold;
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

pub(crate) const fn default_true() -> bool {
    true
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if requires a fn(&T) -> bool signature"
)]
const fn is_false(value: &bool) -> bool {
    !*value
}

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
/// v13 adds `{ click = ..., drag = "TwoFingerSwipe" }` drag-hold button
/// bindings.
///
/// v13 also adds the MX Creative Keypad's per-device LCD settings:
/// [`DeviceConfig::key_display_brightness`], the styled faces of its LCD keys
/// ([`DeviceConfig::key_faces`], [`DeviceConfig::per_app_key_faces`]) and the
/// keys that show a live value ([`DeviceConfig::live_keys`]). A file without
/// them leaves the panel as the device holds it and draws each key's action
/// icon.
pub const SCHEMA_VERSION: u32 = 13;

/// An exact configuration entry key, distinct from a model or live inventory identifier.
/// Deserialization preserves every released spelling, including legacy keys.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ConfigKey(pub(crate) String);

impl ConfigKey {
    /// Retain a released legacy or camera key without interpreting its spelling.
    #[must_use]
    pub fn legacy_model(key: impl Into<String>) -> Self {
        Self(key.into())
    }

    /// Name a transient runtime record, including a serial-less camera's capture alias.
    /// This constructor does not prove that a record may persist hardware settings.
    #[must_use]
    pub fn transient_runtime(key: impl Into<String>) -> Self {
        Self(key.into())
    }

    /// Borrow the exact persisted spelling without normalization.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Return the exact spelling at an untyped external boundary.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl std::borrow::Borrow<str> for ConfigKey {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl std::fmt::Display for ConfigKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

impl std::ops::Deref for ConfigKey {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<ConfigKey> for ConfigKey {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl From<crate::device_order::PhysicalDeviceKey> for ConfigKey {
    fn from(key: crate::device_order::PhysicalDeviceKey) -> Self {
        key.into_config_key()
    }
}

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
    pub selected_device: Option<ConfigKey>,
    /// Cross-machine Flow handoff configuration.
    #[serde(default, skip_serializing_if = "FlowConfig::is_default")]
    pub flow: FlowConfig,
    /// Normally keyed by the device's own identity such as `"unit:6be9d300"` — or,
    /// for a device that reports none, by the route it was reached on, such as
    /// `"receiver:abc123:slot:2"`. A serial-less camera's custom name instead uses
    /// its OS capture id so same-model cameras remain distinguishable.
    #[serde(default)]
    pub devices: BTreeMap<ConfigKey, DeviceConfig>,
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
            keyboard: KeyboardConfig::default(),
            apps: AppAliases::default(),
        }
    }
}

impl Config {
    /// Borrow the stored settings, or an immutable default without creating an entry.
    #[must_use]
    pub fn device(&self, key: &ConfigKey) -> &DeviceConfig {
        static DEFAULT: LazyLock<DeviceConfig> = LazyLock::new(DeviceConfig::default);
        self.devices.get(key).unwrap_or(&DEFAULT)
    }

    /// Edit one device without retaining a newly created entry that stays at its default.
    /// Existing empty entries remain untouched unless the edit changes them.
    pub fn edit_device<R>(
        &mut self,
        key: &ConfigKey,
        edit: impl FnOnce(&mut DeviceConfig) -> R,
    ) -> R {
        let new = !self.devices.contains_key(key);
        let device = self.devices.entry(key.to_owned()).or_default();
        let result = edit(device);
        if new && *device == DeviceConfig::default() {
            self.devices.remove(key);
        }
        result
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
    pub fn selected_device(&self) -> Option<&ConfigKey> {
        self.selected_device.as_ref()
    }

    /// Update the active device.
    pub fn set_selected_device(&mut self, key: Option<ConfigKey>) {
        self.selected_device = key;
    }
}
