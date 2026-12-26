//! Semantic profile and raw HID cassette schemas.

use std::collections::HashSet;

use openlogi_core::device::{Capabilities, DeviceInventory, LightCapabilities, StandaloneDevice};
use openlogi_core::hid::{
    BacklightState, BacklightStatus, DIRECT_DEVICE_INDEX, DeviceRoute, DisableKeysState, DpiInfo,
    EasySwitchHosts, FnLockState, ForceSensingInfo, HeadphoneVolume, MicBlend, MicGain, MicPattern,
    PointerSpeed, ReportRateInfo, ScrollWheelMode, SidetoneLevel, SmartShiftStatus,
};
use serde::{Deserialize, Deserializer, Serialize, de};
use thiserror::Error;

/// Schema version supported by the initial profile and cassette formats.
pub const FIXTURE_SCHEMA_VERSION: u32 = 1;

/// A fixture schema or validation failure.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum FixtureError {
    /// The asset uses a schema version this build does not understand.
    #[error("unsupported {asset} schema version {actual}; expected {supported}")]
    UnsupportedSchema {
        /// Human-readable asset kind.
        asset: &'static str,
        /// Version found in the asset.
        actual: u32,
        /// Version supported by this build.
        supported: u32,
    },
    /// The asset violates a schema invariant.
    #[error("invalid {asset}: {message}")]
    InvalidAsset {
        /// Human-readable asset kind.
        asset: &'static str,
        /// Specific failed invariant.
        message: String,
    },
}

impl FixtureError {
    pub(crate) fn invalid(asset: &'static str, message: impl Into<String>) -> Self {
        Self::InvalidAsset {
            asset,
            message: message.into(),
        }
    }
}

/// A semantic, host-independent snapshot of one synthetic specimen.
///
/// Raw reports and mutable topology do not belong here. The profile is the
/// independently reviewable expectation consumed by semantic mocks and tests.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DeviceProfile {
    /// Profile schema version.
    pub schema_version: u32,
    /// Stable synthetic specimen identifier, never a hardware serial.
    pub id: String,
    /// Human-readable specimen name.
    pub name: String,
    /// Expected semantic device inventories.
    pub inventories: Vec<DeviceInventory>,
    /// Standalone raw-HID devices exposed beside the HID++ inventories.
    pub standalone: Vec<StandaloneDevice>,
    /// Initial setting reads and operation support, keyed by device route.
    pub settings: Vec<ProfileDeviceSettings>,
}

#[derive(Deserialize)]
struct DeviceProfileFields {
    schema_version: u32,
    id: String,
    name: String,
    inventories: Vec<DeviceInventory>,
    standalone: Vec<StandaloneDevice>,
    settings: Vec<ProfileDeviceSettings>,
}

impl<'de> Deserialize<'de> for DeviceProfile {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let mut unknown = None;
        let fields: DeviceProfileFields = serde_ignored::deserialize(deserializer, |path| {
            if unknown.is_none() {
                unknown = Some(path.to_string());
            }
        })?;
        if let Some(path) = unknown {
            return Err(de::Error::custom(format!("unknown field at {path}")));
        }
        Ok(Self {
            schema_version: fields.schema_version,
            id: fields.id,
            name: fields.name,
            inventories: fields.inventories,
            standalone: fields.standalone,
            settings: fields.settings,
        })
    }
}

/// Whether a write-only profile operation is accepted by a route.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileSupport {
    /// The route accepts this operation family.
    Supported,
    /// The route reports the operation family as unsupported.
    Unsupported,
}

impl ProfileSupport {
    /// Whether this behavior accepts the operation.
    #[must_use]
    pub const fn is_supported(self) -> bool {
        matches!(self, Self::Supported)
    }
}

/// Initial behavior of one typed setting read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "support",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ProfileSetting<T> {
    /// The feature is absent and reads/writes return the typed unsupported error.
    Unsupported,
    /// The feature is present with this initial value.
    Supported(
        /// Initial semantic read result.
        T,
    ),
    /// The feature is present, but no semantic value is currently available.
    Unavailable,
}

impl<T> ProfileSetting<T> {
    /// The absent-feature behavior; the serde default for settings appended
    /// after schema v1 so older profiles keep loading.
    #[must_use]
    pub const fn unsupported() -> Self {
        Self::Unsupported
    }

    /// Whether the feature is present, independently of value availability.
    #[must_use]
    pub const fn supports_feature(&self) -> bool {
        !matches!(self, Self::Unsupported)
    }

    /// Borrow the supported value, if present.
    #[must_use]
    pub const fn value(&self) -> Option<&T> {
        match self {
            Self::Unsupported | Self::Unavailable => None,
            Self::Supported(value) => Some(value),
        }
    }

    /// Mutably borrow the supported value, if present.
    #[must_use]
    pub const fn value_mut(&mut self) -> Option<&mut T> {
        match self {
            Self::Unsupported | Self::Unavailable => None,
            Self::Supported(value) => Some(value),
        }
    }
}

/// Route-keyed setting behavior used by semantic mocks and tests.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileDeviceSettings {
    /// Device whose operations these behaviors describe.
    pub route: DeviceRoute,
    /// Adjustable-DPI read state.
    pub dpi: ProfileSetting<DpiInfo>,
    /// SmartShift read state.
    pub smartshift: ProfileSetting<SmartShiftStatus>,
    /// HiResWheel read state.
    pub wheel: ProfileSetting<ScrollWheelMode>,
    /// Keyboard-backlight read state.
    pub backlight: ProfileSetting<BacklightState>,
    /// Keyboard Fn-lock read state. Defaults to unsupported so profiles
    /// recorded before it existed keep loading.
    #[serde(default = "ProfileSetting::unsupported")]
    pub fn_lock: ProfileSetting<FnLockState>,
    /// Report-rate read state. Defaults to unsupported so profiles recorded
    /// before it existed keep loading.
    #[serde(default = "ProfileSetting::unsupported")]
    pub report_rate: ProfileSetting<ReportRateInfo>,
    /// Easy-Switch host-slot read state. Defaults to unsupported so profiles
    /// recorded before it existed keep loading.
    #[serde(default = "ProfileSetting::unsupported")]
    pub easy_switch: ProfileSetting<EasySwitchHosts>,
    /// Pointer-speed (`0x2205`) read state. Defaults to unsupported so
    /// profiles recorded before it existed keep loading.
    #[serde(default = "ProfileSetting::unsupported")]
    pub pointer_speed: ProfileSetting<PointerSpeed>,
    /// Force-sensing button (`0x19c0`) press-force read state. Defaults to
    /// unsupported so profiles recorded before it existed keep loading.
    #[serde(default = "ProfileSetting::unsupported")]
    pub force_sensing: ProfileSetting<ForceSensingInfo>,
    /// Fixed lock/system-key disabling read state.
    #[serde(default = "ProfileSetting::unsupported")]
    pub disable_keys: ProfileSetting<DisableKeysState>,
    /// Headset sidetone (`0x8300`) read state. Defaults to unsupported so
    /// profiles recorded before it existed keep loading.
    #[serde(default = "ProfileSetting::unsupported")]
    pub sidetone: ProfileSetting<SidetoneLevel>,
    /// Microphone gain (field 1 of `0x8370`) read state. Defaults to
    /// unsupported so profiles recorded before it existed keep loading.
    #[serde(default = "ProfileSetting::unsupported")]
    pub mic_gain: ProfileSetting<MicGain>,
    /// Microphone mute (field 0 of `0x8370`) read state, `true` when muted.
    /// Defaults to unsupported so profiles recorded before it existed keep
    /// loading.
    #[serde(default = "ProfileSetting::unsupported")]
    pub mic_mute: ProfileSetting<bool>,
    /// Microphone headphone volume (`0x8360`) read state. Defaults to
    /// unsupported so profiles recorded before it existed keep loading.
    #[serde(default = "ProfileSetting::unsupported")]
    pub headphone_volume: ProfileSetting<HeadphoneVolume>,
    /// Microphone polar pattern (`0x8330`) read state. Defaults to
    /// unsupported so profiles recorded before it existed keep loading.
    #[serde(default = "ProfileSetting::unsupported")]
    pub mic_pattern: ProfileSetting<MicPattern>,
    /// Microphone blend (`0x8350`) read state. Defaults to unsupported so
    /// profiles recorded before it existed keep loading.
    #[serde(default = "ProfileSetting::unsupported")]
    pub mic_blend: ProfileSetting<MicBlend>,
    /// RGB keyboard-lighting write support.
    pub lighting: ProfileSupport,
    /// Standalone-light command support.
    pub light: ProfileSupport,
}

struct ProfileRouteFacts {
    route: DeviceRoute,
    capabilities: Option<Capabilities>,
    standalone: bool,
    light_capabilities: Option<LightCapabilities>,
}

#[derive(Default)]
struct ProfileValidation {
    receiver_identities: HashSet<String>,
    direct_identities: HashSet<(u16, u16)>,
    standalone_identities: HashSet<String>,
    unit_ids: HashSet<[u8; 4]>,
    routes: Vec<ProfileRouteFacts>,
}

impl DeviceProfile {
    /// Validate the schema version, identities, routes, values, and capability consistency.
    pub fn validate(&self) -> Result<(), FixtureError> {
        validate_version("device profile", self.schema_version)?;
        validate_name("device profile", "id", &self.id)?;
        validate_name("device profile", "name", &self.name)?;
        if self.inventories.is_empty() && self.standalone.is_empty() {
            return Err(FixtureError::invalid(
                "device profile",
                "at least one inventory or standalone device is required",
            ));
        }

        let mut validation = ProfileValidation::default();
        for inventory in &self.inventories {
            validation.add_inventory(inventory)?;
        }
        for device in &self.standalone {
            validation.add_standalone(device)?;
        }
        validate_setting_routes(&self.settings, &validation.routes)
    }
}

impl ProfileValidation {
    fn add_inventory(&mut self, inventory: &DeviceInventory) -> Result<(), FixtureError> {
        validate_name(
            "device profile",
            "inventory receiver name",
            &inventory.receiver.name,
        )?;
        self.validate_paired_devices(inventory)?;
        self.validate_inventory_identity(inventory)?;
        for device in &inventory.paired {
            let Some(route) = DeviceRoute::for_slot(inventory, device.slot) else {
                return Err(FixtureError::invalid(
                    "device profile",
                    format!(
                        "slot {} on {} has no addressable route",
                        device.slot, inventory.receiver.name
                    ),
                ));
            };
            self.push_route(ProfileRouteFacts {
                route,
                capabilities: device.capabilities,
                standalone: false,
                light_capabilities: None,
            })?;
        }
        Ok(())
    }

    fn validate_paired_devices(&mut self, inventory: &DeviceInventory) -> Result<(), FixtureError> {
        let mut slots = HashSet::new();
        for device in &inventory.paired {
            if !slots.insert(device.slot) {
                return Err(FixtureError::invalid(
                    "device profile",
                    format!(
                        "receiver {:04x}:{:04x} repeats slot {}",
                        inventory.receiver.vendor_id, inventory.receiver.product_id, device.slot
                    ),
                ));
            }
            validate_battery(
                device.battery.as_ref(),
                &inventory.receiver.name,
                device.slot,
            )?;
            if let Some(model) = &device.model_info {
                let owner = format!("slot {} on {}", device.slot, inventory.receiver.name);
                validate_unit_id(&mut self.unit_ids, model.unit_id, &owner)?;
            }
        }
        Ok(())
    }

    fn validate_inventory_identity(
        &mut self,
        inventory: &DeviceInventory,
    ) -> Result<(), FixtureError> {
        if let Some(receiver_uid) = inventory.receiver.unique_id.as_deref() {
            validate_name("device profile", "receiver unique_id", receiver_uid)?;
            if !self
                .receiver_identities
                .insert(receiver_uid.to_ascii_lowercase())
            {
                return Err(FixtureError::invalid(
                    "device profile",
                    format!("receiver identity {receiver_uid} is repeated"),
                ));
            }
            if let Some(device) = inventory
                .paired
                .iter()
                .find(|device| !(1..=6).contains(&device.slot))
            {
                return Err(FixtureError::invalid(
                    "device profile",
                    format!(
                        "receiver {receiver_uid} has invalid pairing slot {}",
                        device.slot
                    ),
                ));
            }
            return Ok(());
        }

        if inventory.paired.len() != 1 || inventory.paired[0].slot != DIRECT_DEVICE_INDEX {
            return Err(FixtureError::invalid(
                "device profile",
                format!(
                    "direct inventory {:04x}:{:04x} must contain exactly one device at index 0xff",
                    inventory.receiver.vendor_id, inventory.receiver.product_id
                ),
            ));
        }
        let identity = (inventory.receiver.vendor_id, inventory.receiver.product_id);
        if !self.direct_identities.insert(identity) {
            return Err(FixtureError::invalid(
                "device profile",
                format!(
                    "direct identity {:04x}:{:04x} is repeated",
                    identity.0, identity.1
                ),
            ));
        }
        Ok(())
    }

    fn add_standalone(&mut self, device: &StandaloneDevice) -> Result<(), FixtureError> {
        validate_name(
            "device profile",
            "standalone display_name",
            &device.display_name,
        )?;
        validate_name("device profile", "standalone driver_id", &device.driver_id)?;
        validate_name(
            "device profile",
            "standalone address identity",
            &device.address.identity,
        )?;
        if !self
            .standalone_identities
            .insert(device.address.identity.clone())
        {
            return Err(FixtureError::invalid(
                "device profile",
                format!(
                    "standalone identity {} is repeated",
                    device.address.identity
                ),
            ));
        }
        let owner = format!("standalone device {}", device.display_name);
        validate_unit_id(&mut self.unit_ids, device.unit_id, &owner)?;
        self.push_route(ProfileRouteFacts {
            route: device.route(),
            capabilities: device.capabilities,
            standalone: true,
            light_capabilities: device.light_capabilities,
        })
    }

    fn push_route(&mut self, facts: ProfileRouteFacts) -> Result<(), FixtureError> {
        if self.routes.iter().any(|known| known.route == facts.route) {
            Err(FixtureError::invalid(
                "device profile",
                format!("device route {} is repeated", facts.route),
            ))
        } else {
            self.routes.push(facts);
            Ok(())
        }
    }
}

fn validate_setting_routes(
    settings: &[ProfileDeviceSettings],
    routes: &[ProfileRouteFacts],
) -> Result<(), FixtureError> {
    let mut setting_routes = Vec::new();
    for settings in settings {
        if setting_routes.contains(&&settings.route) {
            return Err(FixtureError::invalid(
                "device profile",
                format!("repeats settings for route {}", settings.route),
            ));
        }
        setting_routes.push(&settings.route);
        let Some(facts) = routes.iter().find(|facts| facts.route == settings.route) else {
            return Err(FixtureError::invalid(
                "device profile",
                format!("settings route {} does not exist", settings.route),
            ));
        };
        validate_settings(settings, facts)?;
    }
    for facts in routes {
        if !setting_routes.contains(&&facts.route) {
            return Err(FixtureError::invalid(
                "device profile",
                format!("route {} has no settings behavior", facts.route),
            ));
        }
    }
    Ok(())
}

fn validate_unit_id(
    unit_ids: &mut HashSet<[u8; 4]>,
    unit_id: [u8; 4],
    owner: &str,
) -> Result<(), FixtureError> {
    if unit_id != [0; 4] && !unit_ids.insert(unit_id) {
        Err(FixtureError::invalid(
            "device profile",
            format!("{owner} repeats unit identity {unit_id:02x?}"),
        ))
    } else {
        Ok(())
    }
}

fn validate_battery(
    battery: Option<&openlogi_core::device::BatteryInfo>,
    receiver: &str,
    slot: u8,
) -> Result<(), FixtureError> {
    if battery.is_some_and(|battery| battery.percentage.is_some_and(|p| p > 100)) {
        Err(FixtureError::invalid(
            "device profile",
            format!("slot {slot} on {receiver} has battery percentage above 100"),
        ))
    } else {
        Ok(())
    }
}

fn validate_settings(
    settings: &ProfileDeviceSettings,
    facts: &ProfileRouteFacts,
) -> Result<(), FixtureError> {
    validate_setting_values(settings)?;
    validate_setting_support(settings, facts)
}

fn validate_setting_values(settings: &ProfileDeviceSettings) -> Result<(), FixtureError> {
    if let Some(dpi) = settings.dpi.value() {
        validate_dpi(&settings.route, dpi)?;
    }
    if let Some(backlight) = settings.backlight.value() {
        validate_backlight(&settings.route, *backlight)?;
    }
    if let Some(report_rate) = settings.report_rate.value() {
        validate_report_rate(&settings.route, report_rate)?;
    }
    if let Some(hosts) = settings.easy_switch.value() {
        validate_easy_switch(&settings.route, hosts)?;
    }
    // Disable Keys reads retain both raw masks, including unadvertised bits.
    // Only a write is capability-bounded; fixture capture preserves the read.
    if settings.backlight.supports_feature() && settings.lighting.is_supported() {
        return Err(FixtureError::invalid(
            "device profile",
            format!(
                "route {} cannot expose RGB lighting and backlight together",
                settings.route
            ),
        ));
    }
    Ok(())
}

fn validate_dpi(route: &DeviceRoute, dpi: &DpiInfo) -> Result<(), FixtureError> {
    let values = dpi.capabilities.values();
    if values.is_empty() {
        return Err(FixtureError::invalid(
            "device profile",
            format!("route {route} has an empty DPI capability list"),
        ));
    }
    if values.iter().any(|dpi| dpi.into_inner() == 0) {
        return Err(FixtureError::invalid(
            "device profile",
            format!("route {route} has a zero DPI capability"),
        ));
    }
    if values
        .array_windows::<2>()
        .any(|[left, right]| left >= right)
    {
        return Err(FixtureError::invalid(
            "device profile",
            format!("route {route} DPI capabilities must be sorted and unique"),
        ));
    }
    if !dpi.capabilities.contains(dpi.current) {
        return Err(FixtureError::invalid(
            "device profile",
            format!("route {route} current DPI {} is not supported", dpi.current),
        ));
    }
    Ok(())
}

fn validate_report_rate(route: &DeviceRoute, info: &ReportRateInfo) -> Result<(), FixtureError> {
    if info.supported.is_empty() {
        return Err(FixtureError::invalid(
            "device profile",
            format!("route {route} has an empty report-rate list"),
        ));
    }
    if info.supported.iter().any(|rate| u16::from(*rate) == 0) {
        return Err(FixtureError::invalid(
            "device profile",
            format!("route {route} has a zero report rate"),
        ));
    }
    if info
        .supported
        .array_windows::<2>()
        .any(|[left, right]| left >= right)
    {
        return Err(FixtureError::invalid(
            "device profile",
            format!("route {route} report rates must be sorted and unique"),
        ));
    }
    if !info.supports(info.current) {
        return Err(FixtureError::invalid(
            "device profile",
            format!(
                "route {route} current report rate {} is not supported",
                info.current
            ),
        ));
    }
    Ok(())
}

fn validate_easy_switch(route: &DeviceRoute, hosts: &EasySwitchHosts) -> Result<(), FixtureError> {
    let invalid = |reason: String| {
        Err(FixtureError::invalid(
            "device profile",
            format!("route {route} Easy-Switch {reason}"),
        ))
    };
    if hosts.slots.is_empty() {
        return invalid("has no host slots".to_owned());
    }
    if !hosts
        .slots
        .iter()
        .zip(0u8..)
        .all(|(slot, index)| slot.index == index)
    {
        return invalid("slots must be numbered 0, 1, 2, … in order".to_owned());
    }
    if hosts
        .current
        .is_some_and(|current| hosts.slot(current).is_none())
    {
        return invalid("current slot is not one of its slots".to_owned());
    }
    for slot in &hosts.slots {
        if !slot.paired && (slot.name.is_some() || slot.os.is_some()) {
            return invalid(format!(
                "slot {} has a name or OS but no computer",
                slot.index
            ));
        }
        if let Some(name) = &slot.name
            && (name.is_empty()
                || name.contains('\0')
                || name.len() > usize::from(slot.name_max_len))
        {
            return invalid(format!(
                "slot {} name does not fit its {} bytes",
                slot.index, slot.name_max_len
            ));
        }
    }
    Ok(())
}

fn validate_backlight(route: &DeviceRoute, backlight: BacklightState) -> Result<(), FixtureError> {
    if backlight.nb_levels == 0 {
        return Err(FixtureError::invalid(
            "device profile",
            format!("route {route} backlight has no levels"),
        ));
    }
    if backlight.current_level >= backlight.nb_levels {
        return Err(FixtureError::invalid(
            "device profile",
            format!(
                "route {route} backlight level {} exceeds its {} levels",
                backlight.current_level, backlight.nb_levels
            ),
        ));
    }
    let software_disabled = backlight.status == BacklightStatus::DisabledBySoftware;
    if backlight.enabled == software_disabled {
        return Err(FixtureError::invalid(
            "device profile",
            format!("route {route} backlight enabled state contradicts its status"),
        ));
    }
    Ok(())
}

fn validate_setting_support(
    settings: &ProfileDeviceSettings,
    facts: &ProfileRouteFacts,
) -> Result<(), FixtureError> {
    if facts.standalone {
        validate_standalone_settings(settings, facts)
    } else {
        validate_hidpp_settings(settings, facts)
    }
}

/// A standalone (raw-HID) route declares no HID++ setting, and its light
/// support matches its light capabilities.
fn validate_standalone_settings(
    settings: &ProfileDeviceSettings,
    facts: &ProfileRouteFacts,
) -> Result<(), FixtureError> {
    if settings.dpi.supports_feature()
        || settings.smartshift.supports_feature()
        || settings.wheel.supports_feature()
        || settings.backlight.supports_feature()
        || settings.report_rate.supports_feature()
        || settings.easy_switch.supports_feature()
        || settings.pointer_speed.supports_feature()
        || settings.force_sensing.supports_feature()
        || settings.disable_keys.supports_feature()
        || settings.sidetone.supports_feature()
        || settings.mic_gain.supports_feature()
        || settings.mic_mute.supports_feature()
        || settings.headphone_volume.supports_feature()
        || settings.mic_pattern.supports_feature()
        || settings.mic_blend.supports_feature()
        || settings.lighting.is_supported()
    {
        return Err(FixtureError::invalid(
            "device profile",
            format!(
                "standalone route {} declares a HID++ setting",
                settings.route
            ),
        ));
    }
    let light_supported = facts.light_capabilities.is_some_and(|capabilities| {
        capabilities.power
            || capabilities.brightness.is_some()
            || capabilities.temperature.is_some()
    });
    if settings.light.is_supported() != light_supported {
        return Err(FixtureError::invalid(
            "device profile",
            format!(
                "route {} light support does not match its capabilities",
                settings.route
            ),
        ));
    }
    Ok(())
}

/// A HID++ route declares no raw-light support, and each setting family it
/// declares matches the capabilities it advertises.
fn validate_hidpp_settings(
    settings: &ProfileDeviceSettings,
    facts: &ProfileRouteFacts,
) -> Result<(), FixtureError> {
    if settings.light.is_supported() {
        return Err(FixtureError::invalid(
            "device profile",
            format!("HID++ route {} declares raw-light support", settings.route),
        ));
    }
    if let Some(capabilities) = facts.capabilities {
        let families = [
            ("DPI", settings.dpi.supports_feature(), capabilities.pointer),
            (
                "wheel",
                settings.wheel.supports_feature(),
                capabilities.hires_wheel,
            ),
            (
                "lighting",
                settings.lighting.is_supported(),
                capabilities.lighting,
            ),
            (
                "report rate",
                settings.report_rate.supports_feature(),
                capabilities.report_rate,
            ),
            (
                "backlight",
                settings.backlight.supports_feature(),
                capabilities.backlight,
            ),
            (
                "Easy-Switch",
                settings.easy_switch.supports_feature(),
                capabilities.easy_switch,
            ),
            (
                "pointer speed",
                settings.pointer_speed.supports_feature(),
                capabilities.pointer_scaling,
            ),
            (
                "press force",
                settings.force_sensing.supports_feature(),
                capabilities.force_sensing,
            ),
            (
                "Disable Keys",
                settings.disable_keys.supports_feature(),
                capabilities.disable_keys,
            ),
            (
                "sidetone",
                settings.sidetone.supports_feature(),
                capabilities.sidetone,
            ),
            (
                "microphone gain",
                settings.mic_gain.supports_feature(),
                capabilities.mic_gain,
            ),
            (
                "microphone mute",
                settings.mic_mute.supports_feature(),
                capabilities.mic_mute,
            ),
            (
                "headphone volume",
                settings.headphone_volume.supports_feature(),
                capabilities.headphone_volume,
            ),
            (
                "polar pattern",
                settings.mic_pattern.supports_feature(),
                capabilities.mic_pattern,
            ),
            (
                "microphone blend",
                settings.mic_blend.supports_feature(),
                capabilities.mic_blend,
            ),
        ];
        for (family, declared, advertised) in families {
            validate_capability_support(settings, family, declared, advertised)?;
        }
    }
    Ok(())
}

fn validate_capability_support(
    settings: &ProfileDeviceSettings,
    family: &str,
    declared: bool,
    advertised: bool,
) -> Result<(), FixtureError> {
    if declared == advertised {
        Ok(())
    } else {
        Err(FixtureError::invalid(
            "device profile",
            format!(
                "route {} {family} support does not match inventory capabilities",
                settings.route
            ),
        ))
    }
}

/// HID report widths exposed by one logical replay channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportSupport {
    /// Both seven-byte (`0x10`) and twenty-byte (`0x11`) HID++ reports.
    ShortAndLong,
    /// Only twenty-byte (`0x11`) HID++ reports; short requests are widened by
    /// the production channel before reaching replay.
    LongOnly,
}

impl ReportSupport {
    /// Whether this channel accepts seven-byte (`0x10`) HID++ reports.
    #[must_use]
    pub const fn supports_short_reports(self) -> bool {
        matches!(self, Self::ShortAndLong)
    }

    /// Whether this channel accepts twenty-byte (`0x11`) HID++ reports.
    #[must_use]
    pub const fn supports_long_reports(self) -> bool {
        true
    }

    /// Validate one report against its ID-defined width and this channel's support.
    pub fn validate_report(self, report: &[u8]) -> Result<(), ReportValidationError> {
        let expected = match report.first() {
            Some(0x10) => 7,
            Some(0x11) => 20,
            Some(0x12) => 64,
            Some(id) => return Err(ReportValidationError::UnsupportedId { id: *id }),
            None => return Err(ReportValidationError::Empty),
        };
        if report.len() != expected {
            return Err(ReportValidationError::InvalidLength {
                id: report[0],
                actual: report.len(),
                expected,
            });
        }
        if self == Self::LongOnly && report[0] == 0x10 {
            return Err(ReportValidationError::ShortOnLongOnly);
        }
        Ok(())
    }
}

/// Why a raw report is invalid for a cassette channel.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ReportValidationError {
    /// The report contains no report ID.
    #[error("is empty")]
    Empty,
    /// The schema does not recognize this report ID.
    #[error("uses unsupported report id 0x{id:02x}")]
    UnsupportedId {
        /// Rejected report ID.
        id: u8,
    },
    /// The report width does not match its report ID.
    #[error("has length {actual}, expected {expected} for report id 0x{id:02x}")]
    InvalidLength {
        /// Report ID whose width is fixed by the schema.
        id: u8,
        /// Observed report width.
        actual: usize,
        /// Required report width.
        expected: usize,
    },
    /// A short report was used on a long-only channel.
    #[error("uses a short report on a long-only channel")]
    ShortOnLongOnly,
}

/// How one outgoing cassette request is keyed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestMatch {
    /// Match every request byte exactly. HID++ 1.0 exchanges use this mode so
    /// register address and correlation fields remain protocol-specific.
    Exact,
    /// Match a HID++ 2.0 report after clearing only byte 3's software-ID low
    /// nibble. No arbitrary masks are part of the schema.
    Hidpp20,
}

impl RequestMatch {
    /// Build the deterministic replay key for one outgoing request.
    #[must_use]
    pub fn request_key(self, request: &[u8]) -> Vec<u8> {
        match self {
            Self::Exact => request.to_vec(),
            Self::Hidpp20 => normalize_hidpp20(request),
        }
    }
}

/// One required or optional request/response exchange in a raw HID cassette.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CassetteExchange {
    /// Matching rule for the outgoing request.
    pub request_match: RequestMatch,
    /// Exact outgoing report, including report ID; serde uses lowercase hex.
    #[serde(with = "hex_report")]
    pub request: Vec<u8>,
    /// Incoming report as lowercase hex, or `None` for a matched write.
    #[serde(default, with = "optional_hex_report")]
    pub response: Option<Vec<u8>>,
    /// Whether completion fails if this exchange remains unused.
    pub required: bool,
}

/// A named raw-HID operation captured on one logical channel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HidCassette {
    /// Cassette schema version.
    pub schema_version: u32,
    /// Human-readable operation name.
    pub name: String,
    /// Logical channel identifier referenced by replay topology.
    pub channel: String,
    /// HID++ report widths exposed by the recorded channel.
    pub report_support: ReportSupport,
    /// Request-keyed exchanges. Repeated keys are consumed FIFO.
    pub exchanges: Vec<CassetteExchange>,
}

impl HidCassette {
    /// Validate schema version, report framing, and HID++ 2.0 correlation.
    pub fn validate(&self) -> Result<(), FixtureError> {
        validate_version("HID cassette", self.schema_version)?;
        validate_name("HID cassette", "name", &self.name)?;
        validate_name("HID cassette", "channel", &self.channel)?;
        if self.exchanges.is_empty() {
            return Err(FixtureError::invalid(
                "HID cassette",
                "exchanges must not be empty",
            ));
        }
        for (index, exchange) in self.exchanges.iter().enumerate() {
            self.report_support
                .validate_report(&exchange.request)
                .map_err(|error| {
                    FixtureError::invalid(
                        "HID cassette",
                        format!("exchange {index} request {error}"),
                    )
                })?;
            if let Some(response) = &exchange.response {
                self.report_support
                    .validate_report(response)
                    .map_err(|error| {
                        FixtureError::invalid(
                            "HID cassette",
                            format!("exchange {index} response {error}"),
                        )
                    })?;
            }
            if exchange.request_match == RequestMatch::Hidpp20 {
                validate_hidpp20(exchange, index)?;
            }
        }
        Ok(())
    }
}

fn validate_version(asset: &'static str, actual: u32) -> Result<(), FixtureError> {
    if actual == FIXTURE_SCHEMA_VERSION {
        Ok(())
    } else {
        Err(FixtureError::UnsupportedSchema {
            asset,
            actual,
            supported: FIXTURE_SCHEMA_VERSION,
        })
    }
}

fn validate_name(asset: &'static str, field: &str, value: &str) -> Result<(), FixtureError> {
    if value.trim().is_empty() {
        Err(FixtureError::invalid(
            asset,
            format!("{field} must not be empty"),
        ))
    } else {
        Ok(())
    }
}

fn validate_hidpp20(exchange: &CassetteExchange, index: usize) -> Result<(), FixtureError> {
    let request = &exchange.request;
    if !matches!(request[0], 0x10 | 0x11) {
        return Err(FixtureError::invalid(
            "HID cassette",
            format!("exchange {index} applies HID++ 2.0 matching to a non-HID++ report"),
        ));
    }
    let Some(response) = exchange.response.as_deref() else {
        return Ok(());
    };
    if !matches!(response[0], 0x10 | 0x11) {
        return Err(FixtureError::invalid(
            "HID cassette",
            format!("exchange {index} has a non-HID++ 2.0 response"),
        ));
    }
    if response[1] != request[1] {
        return Err(FixtureError::invalid(
            "HID cassette",
            format!("exchange {index} response changes the device index"),
        ));
    }
    let correlated = if response[2] == 0xff {
        response[3] == request[2] && response[4] & 0xf0 == request[3] & 0xf0
    } else {
        response[2] == request[2] && response[3] & 0xf0 == request[3] & 0xf0
    };
    if !correlated {
        return Err(FixtureError::invalid(
            "HID cassette",
            format!("exchange {index} response is not correlated to its request"),
        ));
    }
    Ok(())
}

fn normalize_hidpp20(request: &[u8]) -> Vec<u8> {
    let mut normalized = request.to_vec();
    if normalized.len() >= 4 && matches!(normalized[0], 0x10 | 0x11) {
        normalized[3] &= 0xf0;
    }
    normalized
}

/// A report as a cassette spells it: lowercase hex, two digits per byte, no
/// separators. Replay diagnostics quote reports the same way, so a mismatch
/// message can be pasted back against the cassette.
#[must_use]
pub fn format_hex(report: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut formatted = String::with_capacity(report.len() * 2);
    for &byte in report {
        formatted.push(char::from(HEX[usize::from(byte >> 4)]));
        formatted.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    formatted
}

fn parse_hex(encoded: &str) -> Result<Vec<u8>, &'static str> {
    let (pairs, remainder) = encoded.as_bytes().as_chunks::<2>();
    if !remainder.is_empty() {
        return Err("hex report must contain an even number of digits");
    }
    pairs
        .iter()
        .map(|pair| {
            let high = hex_digit(pair[0])?;
            let low = hex_digit(pair[1])?;
            Ok(high << 4 | low)
        })
        .collect()
}

fn hex_digit(digit: u8) -> Result<u8, &'static str> {
    match digit {
        b'0'..=b'9' => Ok(digit - b'0'),
        b'a'..=b'f' => Ok(digit - b'a' + 10),
        _ => Err("hex report must use lowercase hexadecimal digits"),
    }
}

mod hex_report {
    use serde::{Deserialize, Deserializer, Serializer, de};

    use super::{format_hex, parse_hex};

    pub fn serialize<S>(report: &[u8], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&format_hex(report))
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let encoded = String::deserialize(deserializer)?;
        parse_hex(&encoded).map_err(de::Error::custom)
    }
}

mod optional_hex_report {
    use serde::{Deserialize, Deserializer, Serializer, de};

    use super::{format_hex, parse_hex};

    #[expect(
        clippy::ref_option,
        reason = "serde field serializers must receive the field by reference"
    )]
    pub fn serialize<S>(report: &Option<Vec<u8>>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match report {
            Some(report) => serializer.serialize_some(&format_hex(report)),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<Vec<u8>>, D::Error>
    where
        D: Deserializer<'de>,
    {
        Option::<String>::deserialize(deserializer)?
            .map(|encoded| parse_hex(&encoded).map_err(de::Error::custom))
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use openlogi_core::device::DeviceKind;
    use openlogi_core::hid::{
        BacklightControls, BacklightMode, BacklightState, BacklightStatus, DisableKeysMask,
        DisableKeysState,
    };

    use crate::{CANONICAL_DEVICE_PROFILE_JSON, DeviceProfile, ProfileSetting, ProfileSupport};

    #[test]
    fn disable_keys_profile_preserves_unadvertised_raw_state() {
        let mut profile: DeviceProfile =
            serde_json::from_str(CANONICAL_DEVICE_PROFILE_JSON).expect("canonical profile");
        let setting = profile
            .settings
            .iter_mut()
            .find(|setting| setting.disable_keys.supports_feature())
            .expect("canonical keyboard supports Disable Keys");
        setting.disable_keys = ProfileSetting::Supported(DisableKeysState {
            supported: DisableKeysMask::from_bits_retain(0xa1),
            disabled: DisableKeysMask::from_bits_retain(0xe0),
        });

        profile.validate().expect("raw reads preserve both masks");
        let restored: DeviceProfile =
            serde_json::from_str(&serde_json::to_string(&profile).expect("serialize profile"))
                .expect("deserialize profile");
        restored.validate().expect("restored raw state validates");
        assert_eq!(restored, profile);
    }

    #[test]
    fn disable_keys_profile_still_requires_the_feature_capability() {
        let mut profile: DeviceProfile =
            serde_json::from_str(CANONICAL_DEVICE_PROFILE_JSON).expect("canonical profile");
        let capabilities = profile
            .inventories
            .iter_mut()
            .flat_map(|inventory| &mut inventory.paired)
            .filter_map(|device| device.capabilities.as_mut())
            .find(|capabilities| capabilities.disable_keys)
            .expect("canonical keyboard supports Disable Keys");
        capabilities.disable_keys = false;

        let error = profile
            .validate()
            .expect_err("family mismatch remains invalid");
        assert!(
            error
                .to_string()
                .contains("Disable Keys support does not match")
        );
    }

    /// A supported backlight on the canonical keyboard, with every offer on.
    fn supported_backlight() -> BacklightState {
        BacklightState {
            enabled: true,
            mode: BacklightMode::Automatic,
            status: BacklightStatus::AlsAutomatic,
            current_level: 3,
            nb_levels: 8,
            power_save: false,
            duration: None,
            controls: BacklightControls::AUTOMATIC
                | BacklightControls::LEVEL
                | BacklightControls::POWER_SAVE
                | BacklightControls::DURATION,
        }
    }

    /// Find which paired device the feature-bearing settings entry belongs to
    /// (the canonical keyboard), indexed next to its settings entry.
    fn keyboard_settings_index(profile: &DeviceProfile) -> (usize, usize) {
        let settings_index = profile
            .settings
            .iter()
            .position(|setting| setting.disable_keys.supports_feature())
            .expect("canonical keyboard route");
        let paired_index = profile
            .inventories
            .iter()
            .position(|inventory| {
                inventory
                    .paired
                    .iter()
                    .any(|device| device.kind == DeviceKind::Keyboard)
            })
            .expect("canonical paired keyboard");
        (settings_index, paired_index)
    }

    /// The canonical keyboard is an RGB device, and a profile may not expose
    /// RGB lighting next to a backlight; backlight is the fixture under test,
    /// so the lighting support moves aside.
    fn dedicate_keyboard_to_backlight(profile: &mut DeviceProfile) -> (usize, usize) {
        let (settings_index, paired_index) = keyboard_settings_index(profile);
        profile.inventories[paired_index]
            .paired
            .iter_mut()
            .find(|device| device.kind == DeviceKind::Keyboard)
            .and_then(|device| device.capabilities.as_mut())
            .expect("canonical keyboard has capabilities")
            .lighting = false;
        profile.settings[settings_index].lighting = ProfileSupport::Unsupported;
        (settings_index, paired_index)
    }

    #[test]
    fn backlight_profile_records_the_released_object_shape() {
        let mut profile: DeviceProfile =
            serde_json::from_str(CANONICAL_DEVICE_PROFILE_JSON).expect("canonical profile");
        let (settings_index, paired_index) = dedicate_keyboard_to_backlight(&mut profile);
        profile.inventories[paired_index]
            .paired
            .iter_mut()
            .find(|device| device.kind == DeviceKind::Keyboard)
            .and_then(|device| device.capabilities.as_mut())
            .expect("canonical keyboard has capabilities")
            .backlight = true;
        profile.settings[settings_index].backlight =
            ProfileSetting::Supported(supported_backlight());
        profile.validate().expect("backlight setting validates");

        let encoded = serde_json::to_string(&profile).expect("profile serializes");
        assert!(
            encoded.contains(
                r#""controls":{"automatic":true,"level":true,"power_save":true,"duration":true}"#,
            ),
            "the controls must re-record as the released three-field object plus `duration`, got: {encoded}"
        );
    }

    #[test]
    fn a_profile_recorded_before_the_timer_shipped_still_loads() {
        let mut profile: DeviceProfile =
            serde_json::from_str(CANONICAL_DEVICE_PROFILE_JSON).expect("canonical profile");
        let (settings_index, paired_index) = dedicate_keyboard_to_backlight(&mut profile);
        profile.inventories[paired_index]
            .paired
            .iter_mut()
            .find(|device| device.kind == DeviceKind::Keyboard)
            .and_then(|device| device.capabilities.as_mut())
            .expect("canonical keyboard has capabilities")
            .backlight = true;
        profile.settings[settings_index].backlight =
            ProfileSetting::Supported(supported_backlight());
        profile.validate().expect("backlight setting validates");

        // A record from a released build carries no `duration` key: the
        // timer has not shipped yet.
        let encoded = serde_json::to_string(&profile).expect("profile serializes");
        let mut record: serde_json::Value = serde_json::from_str(&encoded).expect("profile JSON");
        record
            .pointer_mut(&format!(
                "/settings/{settings_index}/backlight/value/controls"
            ))
            .and_then(|controls| controls.as_object_mut())
            .expect("recorded controls object")
            .remove("duration");
        let restored: DeviceProfile =
            serde_json::from_value(record).expect("the profile without the timer key loads");
        restored.validate().expect("restored profile validates");
        assert_eq!(
            restored.settings[settings_index]
                .backlight
                .value()
                .map(|state| state.controls),
            Some(
                BacklightControls::AUTOMATIC
                    | BacklightControls::LEVEL
                    | BacklightControls::POWER_SAVE
            ),
            "the missing key reads as its default, like the old field did"
        );
    }
}
