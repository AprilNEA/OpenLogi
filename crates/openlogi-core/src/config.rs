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
    MomentumParams, MomentumScrolling, MouseProfileTarget, OnboardMemory,
    SMARTSHIFT_AUTO_DISENGAGE_DEFAULT, SMARTSHIFT_MIN_AUTO_DISENGAGE, ScrollResolution, SmartShift,
    ThumbwheelSensitivity, UiScale, VerticalScrollSensitivity, WheelMode,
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
/// The MX Creative Keypad's per-device LCD settings —
/// [`DeviceConfig::key_display_brightness`], the styled faces of its LCD keys
/// ([`DeviceConfig::key_faces`]) and the keys that show a live value
/// ([`DeviceConfig::live_keys`]) — are optional and did not require a version
/// bump: each is omitted while unset, and a file without them leaves the panel
/// as the device holds it and draws each key's action icon. A file that never
/// sets one stays readable by every v11 build; an older build that meets one
/// fails on the unknown field rather than dropping it.
///
/// v11 adds the `[flow]` section for cross-machine device handoff. A file
/// without it loads as disabled Flow.
pub const SCHEMA_VERSION: u32 = 11;

/// Top-level config document.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Schema version the file was written with. Compared against
    /// [`SCHEMA_VERSION`] on load: supported older layouts migrate, while zero
    /// and newer layouts are rejected rather than silently losing settings.
    pub schema_version: u32,
    /// Non-device-scoped preferences (autostart, tray, language, …).
    #[serde(default, skip_serializing_if = "AppSettings::is_default")]
    pub app_settings: AppSettings,
    /// Physical config key of the active device, persisted so a
    /// restart restores the last view rather than always landing on the
    /// first paired device. `None` means "fall back to the first device".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_device: Option<String>,
    /// Cross-machine Flow handoff configuration.
    #[serde(default, skip_serializing_if = "FlowConfig::is_default")]
    pub flow: FlowConfig,
    /// When set (see [`Self::ephemeral`]), [`Self::save_atomic`] is a no-op:
    /// this config never writes the on-disk file. Never true for a loaded or
    /// default-constructed config.
    #[serde(skip)]
    // Read only by the `fs` half, which is where saving happens. The field
    // stays in every build: `Config::ephemeral()` is public API, and a field
    // that exists conditionally is a struct whose shape depends on a feature.
    #[cfg_attr(
        not(feature = "fs"),
        expect(dead_code, reason = "only the `fs` half suppresses a save")
    )]
    ephemeral: bool,
    /// Per-device state, normally keyed by the stable physical-device
    /// identifier (e.g. `"receiver:abc123:slot:2"`). A serial-less camera's
    /// custom name instead uses its OS capture id so same-model cameras remain
    /// distinguishable.
    #[serde(default)]
    pub devices: BTreeMap<String, DeviceConfig>,
    /// Keyboard remappings, independent of device. The function-key remapper
    /// (M1) reads this; `#[serde(default)]` keeps older configs without a
    /// `[keyboard]` section loading unchanged.
    #[serde(default)]
    pub keyboard: KeyboardConfig,
    /// Application aliases: one name for an application across the
    /// identifiers each platform reports, so a per-app profile keyed
    /// `app:<alias>` applies on every platform the alias lists. Loading
    /// rejects an `app:` profile key that names no alias here.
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
    /// A config that never touches the on-disk file: [`Self::save_atomic`] is
    /// a no-op. For tests that drive the state layer's persistence paths —
    /// with a default config those would overwrite the developer's real
    /// `config.toml` with test fixtures.
    #[must_use]
    pub fn ephemeral() -> Self {
        Self {
            ephemeral: true,
            ..Self::default()
        }
    }

    /// Records (or, with `action = None`, clears) the F-key `trigger` binding
    /// in the global `[keyboard]` map. Keyboard bindings are device-agnostic —
    /// one map applies across all keyboards — so this mirrors [`Self::set_binding`]
    /// minus the device key.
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

    /// Update the active device. Pass `None` to clear the
    /// selection (e.g. when the previously-selected device disappears).
    pub fn set_selected_device(&mut self, key: Option<String>) {
        self.selected_device = key;
    }
}
