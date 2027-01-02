//! Per-device config: [`DeviceIdentity`], [`DeviceConfig`], and the
//! [`RawDeviceConfig`] migration shim that folds pre-v2 files into the
//! unified `bindings` map.

use crate::device::UnitId;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::button_map::{deserialize_button_map, deserialize_button_maps_by_app};
use super::key_color::KeyColor;
use super::settings::{
    CameraControls, CameraStreamMode, GKeyOwner, GamingKeyMode, GestureOwner, LightSettings,
    Lighting, MomentumScrolling, OnboardMemory, ScrollResolution, SmartShift,
    ThumbwheelSensitivity, deserialize_gesture_owner,
};
use super::{ConfigKey, default_true, is_false};
use crate::app::AppProfileKey;
use crate::binding::{
    Action, ActionRingConfig, Binding, ButtonId, GKeyProfile, GestureDirection, KeypadPage,
};
use crate::device::{Capabilities, DeviceKind, DeviceModelInfo, LightCapabilities};
use crate::hid::{DisableKeysMask, Dpi, PointerSpeed, ReportRate};

/// A known key controlled by HID++ `0x4521 DisableKeys`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisableKey {
    /// Caps Lock.
    CapsLock,
    /// Num Lock.
    NumLock,
    /// Scroll Lock.
    ScrollLock,
    /// Insert.
    Insert,
    /// Windows on non-macOS hosts and Command on macOS.
    WindowsCommand,
}

impl DisableKey {
    /// Known keys in stable display order.
    pub const ALL: [Self; 5] = [
        Self::CapsLock,
        Self::NumLock,
        Self::ScrollLock,
        Self::Insert,
        Self::WindowsCommand,
    ];

    /// Raw `DisableKeys` bit for this key.
    #[must_use]
    pub const fn mask(self) -> DisableKeysMask {
        match self {
            Self::CapsLock => DisableKeysMask::CAPS_LOCK,
            Self::NumLock => DisableKeysMask::NUM_LOCK,
            Self::ScrollLock => DisableKeysMask::SCROLL_LOCK,
            Self::Insert => DisableKeysMask::INSERT,
            Self::WindowsCommand => DisableKeysMask::WINDOWS_COMMAND,
        }
    }

    /// Bits for keys this version does not know are left out.
    #[must_use]
    pub fn disabled_in(mask: DisableKeysMask) -> BTreeSet<Self> {
        Self::ALL
            .into_iter()
            .filter(|key| mask.contains(key.mask()))
            .collect()
    }
}

/// Captured while the device was online so the UI can render its card and the
/// *correct* config panels before any live HID++ probe completes — or while the
/// device is asleep and can't be probed at all.
///
/// Every field is a **static property of the model**, not of the current
/// connection: an MX Master 3S has adjustable DPI whether or not it is awake.
/// That is what makes this safe to persist — it never goes stale. It is also
/// free of any per-unit identifier (no serial number, no unit id), so caching
/// it adds no privacy surface beyond the `config_key` already used as the map
/// key. Persisting identity is what stops a sleeping/just-booted mouse from
/// vanishing from the device list (and losing its Pointer/Buttons panels) until
/// a cold probe happens to win its race — see issue #159.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceIdentity {
    /// As resolved from the asset registry the last time the device was online.
    pub display_name: String,
    /// From HID++ feature 0x0003. Persisted so the GUI can resolve the same curated
    /// asset while the device is asleep.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_info: Option<DeviceModelInfo>,
    /// An asset-resolution hint, and a readable fallback for devices without
    /// curated model metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codename: Option<String>,
    /// Asset registry preferred, HID++ classification as fallback.
    pub kind: DeviceKind,
    /// Keeps a sleeping mouse's panels visible.
    pub capabilities: Capabilities,
    /// Measured by the protocol driver of a non-HID++ light. Old configs omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light_capabilities: Option<LightCapabilities>,
    /// Standalone driver family; old configs and HID++ devices omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver_id: Option<String>,
    /// Not a physical-device key, and never contains a serial or OS node id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_model_id: Option<String>,
}

impl DeviceIdentity {
    /// This does **not** make the saved file free of per-unit identifiers.
    /// Settings are keyed by what a device *is*, so [`canonical_device_key`]
    /// makes the entry key itself a `serial:` or `unit:` fragment whenever the
    /// device reported one, whatever transport it was reached by. Only a
    /// device with no usable identity falls back to a route-derived key such
    /// as `receiver:{uid}:slot:{n}`. The entry's `links` table, keyed by
    /// [`route_key`], also persists receiver UIDs. `raw:` routes retain an
    /// OS-node- or serial-derived identity; `unknown:` routes retain the
    /// device's serial number or unit id.
    ///
    /// [`canonical_device_key`]: crate::config::canonical_device_key
    /// [`route_key`]: crate::device_order::DeviceStableId::route_key
    #[must_use]
    pub fn without_unit_identifiers(mut self) -> Self {
        if let Some(model) = &mut self.model_info {
            model.serial_number = None;
            model.unit_id = UnitId::UNKNOWN;
        }
        self
    }
}

/// The keys of the containing map double as the index that identifies a device
/// while it is asleep and only its route is known, which is why they are
/// persisted rather than recomputed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LinkConfig {
    /// A device may genuinely expose different features per transport — a G502
    /// LIGHTSPEED publishes `0x2121 HiResWheel` over its receiver and not over USB
    /// — so this is recorded per link rather than per device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Capabilities>,
    /// Settings the user deliberately made different on this link.
    #[serde(default, skip_serializing_if = "LinkOverrides::is_empty")]
    pub overrides: LinkOverrides,
}

/// Each `Some` shadows the device-level value for as long as the device is
/// reached by that route.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LinkOverrides {
    /// Pointer resolution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpi: Option<Dpi>,
    /// Native wheel inversion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invert_scroll: Option<bool>,
    /// Wheel resolution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_resolution: Option<ScrollResolution>,
    /// Lighting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lighting: Option<Lighting>,
    /// SmartShift.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smartshift: Option<SmartShift>,
}

impl LinkOverrides {
    /// Whether nothing is overridden on this link.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// A device default edited on a particular connection.
#[derive(Debug, Clone, PartialEq)]
pub enum LinkSetting {
    /// Pointer resolution; `None` leaves the sensor unchanged on reconnect.
    Dpi(Option<Dpi>),
    /// Scroll-wheel inversion.
    InvertScroll(bool),
    /// Wheel resolution; `None` leaves the wheel unchanged on reconnect.
    ScrollResolution(Option<ScrollResolution>),
    /// Lighting; `None` leaves the lighting unchanged on reconnect.
    Lighting(Option<Lighting>),
    /// SmartShift; `None` leaves the wheel unchanged on reconnect.
    SmartShift(Option<SmartShift>),
}

/// Deserialization goes through `RawDeviceConfig` (`#[serde(from)]`) so pre-v2
/// files — which split bindings across `button_bindings` + `gesture_bindings` —
/// fold into the unified [`Self::bindings`] map. Only `bindings` is ever
/// serialized, so a migrated file is rewritten to the v2 shape on its next
/// save.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "RawDeviceConfig")]
pub struct DeviceConfig {
    /// `false` leaves the device fully native: no capture session (no HID++
    /// diversion of any control) and no volatile-settings re-apply on reconnect.
    #[serde(skip_serializing_if = "is_true")]
    pub enabled: bool,
    /// The persisted [`DeviceIdentity::display_name`] remains the hardware model
    /// name so an inventory refresh can never overwrite this alias or mistake it
    /// for model metadata.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_name: Option<String>,
    /// The v3-and-older `gesture_owner` field, held here just long enough for the
    /// version-gated load migration (`Config::migrate_owner_locked_gestures`) to
    /// consume it. Never serialized — since v4 the binding shape is the whole
    /// truth.
    #[serde(skip_serializing)]
    // Consumed only by the `fs` half's load migration. The field stays in
    // every build: it is part of the shape serde *deserializes*, and dropping
    // it would turn an old config's key into an unknown field. Without `fs`,
    // `dead_code` stays quiet because the derived `PartialEq` reads it.
    pub(super) gesture_owner: Option<GestureOwner>,
    /// `None` for configs written before this field existed or by hand.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<DeviceIdentity>,
    /// Keyed by [`DeviceStableId::route_key`].
    ///
    /// [`DeviceStableId::route_key`]: crate::device_order::DeviceStableId::route_key
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub links: BTreeMap<String, LinkConfig>,
    /// Every rebindable button's binding.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub bindings: BTreeMap<ButtonId, Binding>,
    /// Direction maps of buttons whose gesture mode is currently OFF — pure UX
    /// memory so re-enabling restores the user's customized arms exactly. Never
    /// dispatched: the runtime reads only `bindings`, where a demoted button is a
    /// [`Binding::Single`] of its former `Click`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub disabled_gestures: BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>>,
    /// Keyed by the application identifier defined by
    /// [`ForegroundApp::id`](crate::app::ForegroundApp::id). Deliberately
    /// `Action`-valued (not `Binding`): a per-app override replaces the whole
    /// button with one action, never a per-direction gesture overlay.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub per_app_bindings: BTreeMap<AppProfileKey, BTreeMap<ButtonId, Action>>,
    /// Host-rendered Actions Ring settings and complete per-application layouts.
    #[serde(skip_serializing_if = "ActionRingConfig::is_default")]
    pub action_ring: ActionRingConfig,
    /// Empty means "no presets configured" — [`Action::CycleDpiPresets`] becomes a
    /// no-op until the user adds at least one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dpi_presets: Vec<Dpi>,
    /// Persisted because the value lives in device RAM and resets on a power cycle
    /// (#189); the agent re-applies it when the device reconnects.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dpi: Option<Dpi>,
    /// Per-device RGB lighting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lighting: Option<Lighting>,
    /// Separate from [`Self::lighting`], which is the existing HID++ keyboard RGB
    /// configuration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub light: Option<LightSettings>,
    /// Re-applied on reconnect for the same reason as [`Self::dpi`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub smartshift: Option<SmartShift>,
    /// Per-webcam UVC image controls.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera_controls: Option<CameraControls>,
    /// User-saved only: built-in profiles (Default / Streaming / Video call) live
    /// in the GUI.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub camera_profiles: BTreeMap<String, CameraControls>,
    /// The camera profile last applied from the GUI, highlighted on reopen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera_profile: Option<String>,
    /// `None` until the user picks one: the preview then opens at the camera's
    /// default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera_stream_mode: Option<CameraStreamMode>,
    /// `None` falls back to the app-wide
    /// [`AppSettings::thumbwheel_sensitivity`](crate::config::AppSettings::thumbwheel_sensitivity).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbwheel_sensitivity: Option<ThumbwheelSensitivity>,
    /// Relative to the OS setting (issue #126), so a user who keeps macOS "natural
    /// scrolling" for the trackpad can have a traditional "reverse" wheel on the
    /// mouse. Vertical only; the agent applies it through the device's HID++ native
    /// wheel-inversion mode when supported.
    #[serde(skip_serializing_if = "is_false")]
    pub invert_scroll: bool,
    /// HID++ `0x2121`. `None` leaves the device's current resolution unmanaged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scroll_resolution: Option<ScrollResolution>,
    /// The agent diverts the wheel's HID++ `0x2121` reports and posts eased
    /// scrolling for them, the way Logi Options+ "Smooth scrolling" does. Takes
    /// effect only while the agent may post input events (on macOS, with
    /// Accessibility access); otherwise the wheel stays native.
    #[serde(skip_serializing_if = "is_false")]
    pub smooth_wheel: bool,
    /// `None` falls back to the app-wide
    /// [`AppSettings::momentum_scrolling`](crate::config::AppSettings::momentum_scrolling).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub momentum_scrolling: Option<MomentumScrolling>,
    /// Physical config keys. Pressing one of this keyboard's host keys switches
    /// every listed target first, then lets the keyboard leave the current host.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub host_switch_targets: Vec<ConfigKey>,
    /// HID++ fn inversion, `0x40a2`/`0x40a3`: `true` means the F-row sends F1–F12
    /// without holding Fn. Multi-host keyboards store it per Easy-Switch slot and
    /// the user can flip it from the keyboard (Fn+Esc), so the agent writes it on
    /// config reload and re-applies it when the keyboard reconnects. `None` means
    /// "never set — leave the keyboard alone".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fn_lock: Option<bool>,
    /// HID++ `0x4531`; the "keep keyboard in OS layout" setting of Logi Options+.
    /// `None` means "never set", which is on, as in Options+.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_os_layout: Option<bool>,
    /// HID++ `0x8060` / `0x8061`, in hertz. Re-applied only where the device lists
    /// it for the connection it is on — a wired-only rate is left alone while the
    /// mouse is wireless. `None` means "never set — leave the device's rate alone".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_rate: Option<ReportRate>,
    /// HID++ `0x2205`. While precision mode is on, the mouse moves at
    /// [`PointerSpeed::MIN`] instead, and this is the speed precision mode returns
    /// to. `None` means "never set — leave the mouse's speed alone".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pointer_speed: Option<PointerSpeed>,
    /// The MX Master 4's Haptic Sense Panel (reverse-engineered HID++ `0x19c0`), as
    /// a raw device value: lower is a lighter press. The range differs from unit to
    /// unit, so the agent clamps it into the one the device reports before writing.
    /// `None` means "never set — leave the device's force alone".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub force_sensing: Option<u16>,
    /// `None` leaves the firmware unmanaged; an explicit empty set re-enables every
    /// known key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled_keys: Option<BTreeSet<DisableKey>>,
    /// Gaming-mouse onboard memory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub onboard_memory: Option<OnboardMemory>,
    /// Bindings used while G-Shift is held.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub gshift_bindings: BTreeMap<ButtonId, Action>,
    /// The last of a keypad's binding pages — its page count.
    #[serde(skip_serializing_if = "is_first_page")]
    pub keypad_pages: KeypadPage,
    /// Each LCD key's face colours, keyed by the same grid-slot names as
    /// [`Self::bindings`] (`gridTopLeft`, `"page2:gridTopLeft"`). A key absent
    /// here keeps the default face: a white glyph on a black tile.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub key_colors: BTreeMap<ButtonId, KeyColor>,
    /// Sparse per-application colour overlays, keyed like
    /// [`Self::per_app_bindings`]. An application absent here inherits
    /// [`Self::key_colors`].
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub per_app_key_colors: BTreeMap<AppProfileKey, BTreeMap<ButtonId, KeyColor>>,
    /// Who runs a G-series keyboard's G1–G5.
    #[serde(skip_serializing_if = "is_default_g_key_owner")]
    pub g_key_owner: GKeyOwner,
    /// What M1–M3 and MR do while OpenLogi owns the gaming cluster.
    #[serde(skip_serializing_if = "is_default_gaming_key_mode")]
    pub gaming_key_mode: GamingKeyMode,
    /// Names the user gave the M1–M3 profiles; nothing reaches the keyboard.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub g_key_profile_names: BTreeMap<GKeyProfile, String>,
}

impl DeviceConfig {
    /// Update a device default and remove the current connection's override of
    /// that setting. Other settings and other connections keep their overrides.
    pub fn set_link_setting(&mut self, route_key: &str, setting: LinkSetting) {
        let overrides = self
            .links
            .get_mut(route_key)
            .map(|link| &mut link.overrides);
        macro_rules! set {
            ($field:ident, $value:expr) => {{
                self.$field = $value;
                if let Some(overrides) = overrides {
                    overrides.$field = None;
                }
            }};
        }
        match setting {
            LinkSetting::Dpi(value) => set!(dpi, value),
            LinkSetting::InvertScroll(value) => set!(invert_scroll, value),
            LinkSetting::ScrollResolution(value) => set!(scroll_resolution, value),
            LinkSetting::Lighting(value) => set!(lighting, value),
            LinkSetting::SmartShift(value) => set!(smartshift, value),
        }
    }

    /// The link's override on `route_key`, else the device-level value.
    #[must_use]
    pub fn effective_dpi(&self, route_key: &str) -> Option<Dpi> {
        self.link_overrides(route_key)
            .and_then(|overrides| overrides.dpi)
            .or(self.dpi)
    }

    /// The link's override on `route_key`, else the device-level value.
    #[must_use]
    pub fn effective_invert_scroll(&self, route_key: &str) -> bool {
        self.link_overrides(route_key)
            .and_then(|overrides| overrides.invert_scroll)
            .unwrap_or(self.invert_scroll)
    }

    /// The link's override on `route_key`, else the device-level value.
    #[must_use]
    pub fn effective_scroll_resolution(&self, route_key: &str) -> Option<ScrollResolution> {
        self.link_overrides(route_key)
            .and_then(|overrides| overrides.scroll_resolution)
            .or(self.scroll_resolution)
    }

    /// The link's override on `route_key`, else the device-level value.
    #[must_use]
    pub fn effective_lighting(&self, route_key: &str) -> Option<&Lighting> {
        self.link_overrides(route_key)
            .and_then(|overrides| overrides.lighting.as_ref())
            .or(self.lighting.as_ref())
    }

    /// The link's override on `route_key`, else the device-level value.
    #[must_use]
    pub fn effective_smartshift(&self, route_key: &str) -> Option<SmartShift> {
        self.link_overrides(route_key)
            .and_then(|overrides| overrides.smartshift)
            .or(self.smartshift)
    }

    fn link_overrides(&self, route_key: &str) -> Option<&LinkOverrides> {
        self.links.get(route_key).map(|link| &link.overrides)
    }

    /// Ignores the metadata OpenLogi writes on its own, which is what lets
    /// [`Config::resolve_device_key`] tell a bare entry created by an identity
    /// probe from a pre-upgrade entry holding real bindings and DPI. Comparing a
    /// stripped clone against [`Default`], rather than testing fields one by one,
    /// keeps the answer honest as the struct grows: a setting added tomorrow counts
    /// from the day it exists, with nothing here to remember to update.
    ///
    /// [`Config::resolve_device_key`]: crate::config::Config::resolve_device_key
    #[must_use]
    pub fn holds_settings(&self) -> bool {
        let mut stripped = self.clone();
        stripped.identity = None;
        stripped.links = BTreeMap::new();
        stripped != Self::default()
    }
}

impl Default for DeviceConfig {
    fn default() -> Self {
        Self {
            // A fresh entry (e.g. created by a first DPI write) must stay
            // managed — `enabled: false` is an explicit user choice only.
            enabled: true,
            custom_name: None,
            gesture_owner: None,
            identity: None,
            links: BTreeMap::new(),
            bindings: BTreeMap::new(),
            disabled_gestures: BTreeMap::new(),
            per_app_bindings: BTreeMap::new(),
            action_ring: ActionRingConfig::default(),
            dpi_presets: Vec::new(),
            dpi: None,
            lighting: None,
            light: None,
            smartshift: None,
            camera_controls: None,
            camera_profiles: BTreeMap::new(),
            camera_profile: None,
            camera_stream_mode: None,
            thumbwheel_sensitivity: None,
            invert_scroll: false,
            scroll_resolution: None,
            smooth_wheel: false,
            momentum_scrolling: None,
            host_switch_targets: Vec::new(),
            fn_lock: None,
            keep_os_layout: None,
            report_rate: None,
            pointer_speed: None,
            force_sensing: None,
            disabled_keys: None,
            onboard_memory: None,
            gshift_bindings: BTreeMap::new(),
            keypad_pages: KeypadPage::FIRST,
            key_colors: BTreeMap::new(),
            per_app_key_colors: BTreeMap::new(),
            g_key_owner: GKeyOwner::Keyboard,
            gaming_key_mode: GamingKeyMode::Profiles,
            g_key_profile_names: BTreeMap::new(),
        }
    }
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if requires a fn(&T) -> bool signature"
)]
fn is_first_page(page: &KeypadPage) -> bool {
    *page == KeypadPage::FIRST
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if requires a fn(&T) -> bool signature"
)]
fn is_default_gaming_key_mode(mode: &GamingKeyMode) -> bool {
    *mode == GamingKeyMode::default()
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if requires a fn(&T) -> bool signature"
)]
fn is_default_g_key_owner(owner: &GKeyOwner) -> bool {
    *owner == GKeyOwner::default()
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if requires a fn(&T) -> bool signature"
)]
pub(super) const fn is_true(b: &bool) -> bool {
    *b
}

fn deserialize_dpi_presets<'de, D>(deserializer: D) -> Result<Vec<Dpi>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Vec::<u32>::deserialize(deserializer)?
        .into_iter()
        .map(|value| {
            Dpi::try_from(value).map_err(|_| {
                serde::de::Error::custom(format_args!(
                    "DPI must fit the HID++ 16-bit range, got {value}"
                ))
            })
        })
        .collect()
}

fn deserialize_optional_dpi<'de, D>(deserializer: D) -> Result<Option<Dpi>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<u32>::deserialize(deserializer)?;
    value
        .map(|value| {
            Dpi::try_from(value).map_err(|_| {
                serde::de::Error::custom(format_args!(
                    "DPI must fit the HID++ 16-bit range, got {value}"
                ))
            })
        })
        .transpose()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDeviceConfig {
    /// v2.1+. Absent on older configs → `None` → the owner is inferred during the
    /// version-gated migration. A present-but-invalid legacy value is tolerated as
    /// `None` for compatibility with v3-and-older behavior; current schemas reject
    /// the field first.
    #[serde(default, deserialize_with = "deserialize_gesture_owner")]
    gesture_owner: Option<GestureOwner>,
    #[serde(default)]
    identity: Option<DeviceIdentity>,
    #[serde(default)]
    links: BTreeMap<String, LinkConfig>,
    /// v2 shape — present on already-migrated files; wins on any key collision.
    #[serde(default, deserialize_with = "deserialize_button_map")]
    bindings: BTreeMap<ButtonId, Binding>,
    /// v4 stash of turned-off gesture maps.
    #[serde(default, deserialize_with = "deserialize_button_map")]
    disabled_gestures: BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>>,
    /// Legacy v1 per-button single bindings.
    #[serde(default, deserialize_with = "deserialize_button_map")]
    button_bindings: BTreeMap<ButtonId, Action>,
    /// Legacy v1 flat gesture map (implicitly the gesture button's directions).
    #[serde(default)]
    gesture_bindings: BTreeMap<GestureDirection, Action>,
    #[serde(default, deserialize_with = "deserialize_button_maps_by_app")]
    per_app_bindings: BTreeMap<AppProfileKey, BTreeMap<ButtonId, Action>>,
    #[serde(default)]
    action_ring: ActionRingConfig,
    #[serde(default, deserialize_with = "deserialize_dpi_presets")]
    dpi_presets: Vec<Dpi>,
    #[serde(default, deserialize_with = "deserialize_optional_dpi")]
    dpi: Option<Dpi>,
    #[serde(default)]
    lighting: Option<Lighting>,
    #[serde(default)]
    light: Option<LightSettings>,
    #[serde(default)]
    smartshift: Option<SmartShift>,
    #[serde(default)]
    camera_controls: Option<CameraControls>,
    #[serde(default)]
    camera_profiles: BTreeMap<String, CameraControls>,
    #[serde(default)]
    camera_profile: Option<String>,
    #[serde(default)]
    camera_stream_mode: Option<CameraStreamMode>,
    #[serde(default)]
    thumbwheel_sensitivity: Option<ThumbwheelSensitivity>,
    #[serde(default)]
    invert_scroll: bool,
    #[serde(default)]
    scroll_resolution: Option<ScrollResolution>,
    #[serde(default)]
    smooth_wheel: bool,
    #[serde(default)]
    momentum_scrolling: Option<MomentumScrolling>,
    #[serde(default)]
    host_switch_targets: Vec<ConfigKey>,
    #[serde(default)]
    fn_lock: Option<bool>,
    #[serde(default)]
    keep_os_layout: Option<bool>,
    #[serde(default)]
    report_rate: Option<ReportRate>,
    #[serde(default)]
    pointer_speed: Option<PointerSpeed>,
    #[serde(default)]
    force_sensing: Option<u16>,
    disabled_keys: Option<BTreeSet<DisableKey>>,
    onboard_memory: Option<OnboardMemory>,
    #[serde(default, deserialize_with = "deserialize_button_map")]
    gshift_bindings: BTreeMap<ButtonId, Action>,
    #[serde(default)]
    keypad_pages: KeypadPage,
    #[serde(default, deserialize_with = "deserialize_button_map")]
    key_colors: BTreeMap<ButtonId, KeyColor>,
    #[serde(default, deserialize_with = "deserialize_button_maps_by_app")]
    per_app_key_colors: BTreeMap<AppProfileKey, BTreeMap<ButtonId, KeyColor>>,
    #[serde(default)]
    g_key_owner: GKeyOwner,
    #[serde(default)]
    gaming_key_mode: GamingKeyMode,
    #[serde(default)]
    g_key_profile_names: BTreeMap<GKeyProfile, String>,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    custom_name: Option<String>,
}

impl From<RawDeviceConfig> for DeviceConfig {
    fn from(raw: RawDeviceConfig) -> Self {
        let mut bindings = raw.bindings; // the v2 map wins on every key.

        // Re-home the legacy flat gesture map under `GestureButton`. This MUST
        // happen before folding `button_bindings`, so a legacy single
        // `button_bindings[GestureButton]` entry coexisting with a
        // `gesture_bindings` map cannot claim the slot first and silently drop
        // the whole direction map (the pre-v2 rule was "gesture entries win").
        if !raw.gesture_bindings.is_empty() {
            bindings
                .entry(ButtonId::GestureButton)
                .or_insert_with(|| Binding::Gesture(raw.gesture_bindings));
        }
        for (button, action) in raw.button_bindings {
            // A legacy `button_bindings[GestureButton]` is vestigial and must not
            // become a `Binding::Single`: the gesture button never dispatched
            // through the per-button map (it is not an OS-hook button, and its
            // plain press routes through the gesture `Click` slot — see
            // agent-core `bindings_for`). A `Single` here would be unreachable —
            // the GUI hides it and the runtime ignores it — while folding it into
            // `Click` would resurrect a dead binding as a behavior change. Drop
            // it: the gesture map (re-homed above) already owns this button, and
            // an absent entry falls back to the canonical default, exactly as
            // pre-v2.
            if button == ButtonId::GestureButton {
                continue;
            }
            bindings.entry(button).or_insert(Binding::Single(action));
        }

        DeviceConfig {
            enabled: raw.enabled,
            custom_name: raw.custom_name,
            gesture_owner: raw.gesture_owner,
            identity: raw.identity.map(DeviceIdentity::without_unit_identifiers),
            links: raw.links,
            bindings,
            disabled_gestures: raw.disabled_gestures,
            per_app_bindings: raw.per_app_bindings,
            action_ring: raw.action_ring,
            dpi_presets: raw.dpi_presets,
            dpi: raw.dpi,
            lighting: raw.lighting,
            light: raw.light,
            smartshift: raw.smartshift,
            camera_controls: raw.camera_controls,
            camera_profiles: raw.camera_profiles,
            camera_profile: raw.camera_profile,
            camera_stream_mode: raw.camera_stream_mode,
            thumbwheel_sensitivity: raw.thumbwheel_sensitivity,
            invert_scroll: raw.invert_scroll,
            scroll_resolution: raw.scroll_resolution,
            smooth_wheel: raw.smooth_wheel,
            momentum_scrolling: raw.momentum_scrolling,
            host_switch_targets: raw.host_switch_targets,
            fn_lock: raw.fn_lock,
            keep_os_layout: raw.keep_os_layout,
            report_rate: raw.report_rate,
            pointer_speed: raw.pointer_speed,
            force_sensing: raw.force_sensing,
            disabled_keys: raw.disabled_keys,
            onboard_memory: raw.onboard_memory,
            gshift_bindings: raw.gshift_bindings,
            keypad_pages: raw.keypad_pages,
            key_colors: raw.key_colors,
            per_app_key_colors: raw.per_app_key_colors,
            g_key_owner: raw.g_key_owner,
            gaming_key_mode: raw.gaming_key_mode,
            g_key_profile_names: raw.g_key_profile_names,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{ConfigKey, DeviceConfig, DisableKey, KeypadPage};

    #[test]
    fn host_switch_targets_round_trip_as_physical_keys() -> Result<(), Box<dyn std::error::Error>> {
        let config: DeviceConfig = toml::from_str(
            r#"host_switch_targets = [
  "receiver:keyboard:slot:1",
  "receiver:mouse:slot:2",
]"#,
        )?;

        assert_eq!(
            config
                .host_switch_targets
                .iter()
                .map(ConfigKey::as_str)
                .collect::<Vec<_>>(),
            ["receiver:keyboard:slot:1", "receiver:mouse:slot:2"]
        );
        let serialized = toml::to_string(&config)?;
        assert!(serialized.contains("host_switch_targets"));
        Ok(())
    }

    #[test]
    fn disabled_keys_preserves_unmanaged_empty_and_non_empty_states()
    -> Result<(), Box<dyn std::error::Error>> {
        let missing: DeviceConfig = toml::from_str("")?;
        assert_eq!(missing.disabled_keys, None);

        let empty: DeviceConfig = toml::from_str("disabled_keys = []")?;
        assert_eq!(empty.disabled_keys, Some(BTreeSet::new()));
        assert!(toml::to_string(&empty)?.contains("disabled_keys = []"));

        let configured: DeviceConfig =
            toml::from_str("disabled_keys = [\"caps_lock\", \"windows_command\"]")?;
        assert_eq!(
            configured.disabled_keys,
            Some(BTreeSet::from([
                DisableKey::CapsLock,
                DisableKey::WindowsCommand,
            ]))
        );
        let round_trip: DeviceConfig = toml::from_str(&toml::to_string(&configured)?)?;
        assert_eq!(round_trip.disabled_keys, configured.disabled_keys);
        Ok(())
    }

    /// Every device entry written before binding pages existed omits
    /// `keypad_pages`.
    #[test]
    fn a_device_without_keypad_pages_loads_with_one_page() -> Result<(), Box<dyn std::error::Error>>
    {
        let device: DeviceConfig = toml::from_str("dpi = 1200")?;
        assert_eq!(device.keypad_pages, KeypadPage::FIRST);
        assert!(!toml::to_string(&device)?.contains("keypad_pages"));
        Ok(())
    }

    #[test]
    fn key_colours_load_per_key_page_and_application() -> Result<(), Box<dyn std::error::Error>> {
        use crate::binding::ButtonId;
        use crate::config::{KeyColor, Rgb};

        let device: DeviceConfig = toml::from_str(
            r##"
[key_colors]
gridTopLeft = { background = "#1f6feb", foreground = "#ffffff" }
"page2:gridBottomRight" = { background = "#2da44e" }

[per_app_key_colors."com.example.editor"]
gridTopLeft = { background = "#000000" }
"##,
        )?;
        let top_left = ButtonId::grid(crate::binding::GridKey::TopLeft);
        assert_eq!(
            device.key_colors.get(&top_left),
            Some(&KeyColor {
                background: Rgb::new([0x1f, 0x6f, 0xeb]),
                foreground: Some(Rgb::new([0xff, 0xff, 0xff])),
            })
        );
        let page_two: ButtonId = "page2:gridBottomRight".parse()?;
        assert_eq!(
            device.key_colors.get(&page_two),
            Some(&KeyColor {
                background: Rgb::new([0x2d, 0xa4, 0x4e]),
                foreground: None,
            })
        );
        let app = crate::app::AppProfileKey::from("com.example.editor");
        assert!(device.per_app_key_colors[&app].contains_key(&top_left));

        let round_trip: DeviceConfig = toml::from_str(&toml::to_string(&device)?)?;
        assert_eq!(round_trip.key_colors, device.key_colors);
        assert_eq!(round_trip.per_app_key_colors, device.per_app_key_colors);
        Ok(())
    }
}
