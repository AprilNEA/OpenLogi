//! The menu-bar menu as data: which rows it has and what each one says,
//! decided from the agent's snapshot and config alone.
//!
//! Nothing here touches a toolkit, so every decision is tested once and each
//! platform's tray only draws the result (`tray` on macOS). Building the menu
//! reads no device and writes nothing: it shows what the agent already holds
//! in memory.

use std::borrow::Cow;
use std::collections::BTreeMap;

use openlogi_core::app::ForegroundApp;
use openlogi_core::brand::{DeeplinkCommand, DeviceLink};
use openlogi_core::config::{Config, canonical_device_key};
use openlogi_core::device::{
    BatteryAttention, BatteryInfo, BatteryLevel, BatteryStatus, Capabilities, DeviceKind,
    LightCapabilities, StandaloneDevice, prettify_codename,
};
use openlogi_core::device_order::{DeviceIdentity, DeviceStableId, PhysicalDeviceKey};
use openlogi_core::diagnostics::ConnectionKind;
use openlogi_core::hid::{DIRECT_DEVICE_INDEX, DeviceRoute, find_receiver};
use openlogi_ipc::{AgentSnapshot, AgentStatus, FlowLinkState, ObservedLight};
use rust_i18n::t;

mod controls;

pub use controls::{
    Change, Controls, DeviceMemory, DpiControl, Entry, Failure, Read, Reading, Reads,
};
pub use openlogi_agent_core::orchestrator::RoutedDevice;

const RECENT_APPS_SHOWN: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayMenu {
    /// Most urgent first.
    pub issues: Vec<Issue>,
    /// In the canonical device order the settings app's gallery uses.
    pub devices: Vec<DeviceRow>,
    pub app: Option<AppRow>,
    /// `None` while Flow is off.
    pub flow: Option<FlowRow>,
    pub version: String,
    pub protocol: u32,
}

impl TrayMenu {
    #[must_use]
    pub fn new(snapshot: &AgentSnapshot, config: &Config) -> Self {
        let mut issues = actionable_issues(&snapshot.status);
        let has_key_bindings = !config.keyboard.bindings.is_empty();
        if let Some(app) = snapshot.status.secure_input_pausing_keys(has_key_bindings) {
            issues.push(Issue::SecureInput(app.map(|app| app.display_name.clone())));
        }
        Self {
            issues,
            devices: devices(snapshot, config),
            app: AppRow::new(snapshot, config),
            flow: FlowRow::new(snapshot),
            version: snapshot.status.agent_version.clone(),
            protocol: snapshot.status.protocol_version,
        }
    }
}

/// Secure Event Input does not count: it ends on its own.
///
/// Reads the snapshot alone, so the agent can decide it on every state change
/// without the config the full menu needs.
#[must_use]
pub fn needs_attention(snapshot: &AgentSnapshot) -> bool {
    let critical_battery = snapshot
        .inventory
        .iter()
        .flat_map(|inventory| &inventory.paired)
        .filter(|device| device.online)
        .filter_map(|device| device.battery.as_ref())
        .any(|battery| battery.attention() == Some(BatteryAttention::Critical));
    critical_battery || !actionable_issues(&snapshot.status).is_empty()
}

fn actionable_issues(status: &AgentStatus) -> Vec<Issue> {
    let mut issues = Vec::new();
    if !status.accessibility_granted {
        issues.push(Issue::MissingPermission(Permission::Accessibility));
    }
    if !status.input_monitoring_granted {
        issues.push(Issue::MissingPermission(Permission::InputMonitoring));
    } else if status.hid_open_failures {
        // Without the grant every open fails, and the permission row above
        // already says why.
        issues.push(Issue::DevicesUnavailable);
    }
    issues
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    Accessibility,
    InputMonitoring,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Issue {
    MissingPermission(Permission),
    /// Input Monitoring is granted, yet HID++ devices fail to open: another app
    /// holds them exclusively, or the grant needs a fresh login.
    DevicesUnavailable,
    /// `None` when macOS names no app.
    SecureInput(Option<String>),
}

impl Issue {
    #[must_use]
    pub fn title(&self) -> String {
        match self {
            Self::MissingPermission(Permission::Accessibility) => {
                t!("tray.accessibility_needed").into_owned()
            }
            Self::MissingPermission(Permission::InputMonitoring) => {
                t!("tray.input_monitoring_needed").into_owned()
            }
            Self::DevicesUnavailable => t!("tray.devices_unavailable").into_owned(),
            Self::SecureInput(Some(app)) => {
                t!("keyboard.secure_input_pauses_remapping_for_app", app => app).into_owned()
            }
            Self::SecureInput(None) => t!("keyboard.secure_input_pauses_remapping").into_owned(),
        }
    }

    #[must_use]
    pub fn detail(&self) -> Option<String> {
        match self {
            Self::MissingPermission(_) | Self::DevicesUnavailable => {
                Some(t!("tray.fix").into_owned())
            }
            Self::SecureInput(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRow {
    pub name: String,
    pub kind: DeviceKind,
    pub state: DeviceState,
    pub link: Link,
    /// The main window for a device no link can name (one known only by its
    /// receiver slot).
    pub settings: DeeplinkCommand,
    pub route: Option<DeviceRoute>,
    pub controls: Controls,
    /// The HID++ `0x0003` unit ID it reported, which tells it from another
    /// device later on its route.
    unit: [u8; 4],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceState {
    Battery(BatteryInfo),
    Light(LightReading),
    /// A wired device, or a light the agent cannot read back.
    Online,
    /// With the last battery reading it gave.
    Offline(Option<BatteryInfo>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LightReading {
    pub on: bool,
    /// In percent of its range.
    pub brightness_percent: Option<u8>,
    pub temperature_kelvin: Option<u16>,
}

impl LightReading {
    fn of(light: &ObservedLight) -> Self {
        let state = &light.state;
        Self {
            on: state.on,
            brightness_percent: state
                .capabilities
                .brightness
                .zip(state.brightness)
                .and_then(|(range, value)| range.percent_for_native(value)),
            temperature_kelvin: state.temperature_kelvin,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    pub kind: ConnectionKind,
    pub slot: Option<u8>,
}

impl Link {
    #[must_use]
    pub fn text(self) -> String {
        let kind = match self.kind {
            ConnectionKind::BoltReceiver => t!("device.bolt_receiver"),
            ConnectionKind::UnifyingReceiver => t!("device.unifying_receiver"),
            ConnectionKind::NanoReceiver => t!("device.nano_receiver"),
            ConnectionKind::LightspeedReceiver => t!("device.lightspeed_receiver"),
            ConnectionKind::BluetoothDirect => t!("device.bluetooth"),
            ConnectionKind::Wired => t!("device.usb"),
            ConnectionKind::Unknown => t!("device.direct_connection"),
        };
        match self.slot {
            Some(slot) => {
                let slot = t!("device.receiver_slot_number", number => slot);
                format!("{kind} · {slot}")
            }
            None => kind.into_owned(),
        }
    }
}

impl DeviceRow {
    #[must_use]
    pub fn routed(&self) -> Option<RoutedDevice> {
        self.route.clone().map(|route| RoutedDevice {
            route,
            unit: self.unit,
        })
    }

    #[must_use]
    pub fn detail(&self) -> Option<Detail> {
        match &self.state {
            DeviceState::Battery(battery) => Some(Detail::Battery(battery.clone())),
            DeviceState::Light(light) => Some(Detail::Text(light_text(*light))),
            DeviceState::Online => None,
            DeviceState::Offline(_) => Some(Detail::Text(t!("device.offline").into_owned())),
        }
    }

    #[must_use]
    pub fn info(&self) -> Vec<String> {
        let mut lines = Vec::new();
        match &self.state {
            DeviceState::Battery(battery) => {
                lines.push(t!("tray.battery", level => battery_line(battery)).into_owned());
            }
            DeviceState::Light(light) => {
                lines.push(light_text(*light));
                if let Some(percent) = light.brightness_percent {
                    lines.push(t!("tray.brightness", percent => percent).into_owned());
                }
                if let Some(kelvin) = light.temperature_kelvin {
                    lines.push(t!("tray.color_temperature", kelvin => kelvin).into_owned());
                }
            }
            DeviceState::Online => {}
            DeviceState::Offline(battery) => {
                lines.push(t!("device.offline").into_owned());
                if let Some(battery) = battery {
                    lines.push(
                        t!("tray.last_known_battery", level => battery_text(battery)).into_owned(),
                    );
                }
            }
        }
        lines.push(self.link.text());
        lines
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Detail {
    Battery(BatteryInfo),
    Text(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryFill {
    Empty,
    Quarter,
    Half,
    ThreeQuarters,
    Full,
}

impl BatteryFill {
    #[must_use]
    pub const fn of(battery: &BatteryInfo) -> Self {
        match battery.percentage {
            Some(0..=12) => Self::Empty,
            Some(13..=37) => Self::Quarter,
            Some(38..=62) => Self::Half,
            Some(63..=87) => Self::ThreeQuarters,
            Some(_) => Self::Full,
            None => match battery.level {
                BatteryLevel::Critical => Self::Empty,
                BatteryLevel::Low => Self::Quarter,
                BatteryLevel::Good | BatteryLevel::Unknown => Self::Half,
                BatteryLevel::Full => Self::Full,
            },
        }
    }
}

#[must_use]
pub const fn is_charging(battery: &BatteryInfo) -> bool {
    matches!(
        battery.status,
        BatteryStatus::Charging | BatteryStatus::ChargingSlow
    )
}

#[must_use]
pub fn battery_text(battery: &BatteryInfo) -> String {
    match (battery.percentage, battery.level) {
        (Some(percent), _) => t!("tray.percent", percent => percent).into_owned(),
        (None, BatteryLevel::Full) => t!("device.full").into_owned(),
        (None, BatteryLevel::Good) => t!("device.battery_good").into_owned(),
        (None, BatteryLevel::Low | BatteryLevel::Critical) => t!("device.low_battery").into_owned(),
        (None, BatteryLevel::Unknown) if is_charging(battery) => t!("device.charging").into_owned(),
        (None, BatteryLevel::Unknown) => "—".to_owned(),
    }
}

fn battery_line(battery: &BatteryInfo) -> String {
    let level = battery_text(battery);
    let status = match battery.status {
        BatteryStatus::Charging | BatteryStatus::ChargingSlow => t!("device.charging"),
        BatteryStatus::Full => t!("device.full"),
        BatteryStatus::Error => t!("device.battery_error"),
        BatteryStatus::Discharging | BatteryStatus::Unknown => return level,
    };
    if status == level {
        level
    } else {
        format!("{level} · {status}")
    }
}

fn light_text(light: LightReading) -> String {
    match (light.on, light.brightness_percent) {
        (true, Some(percent)) => t!("tray.light_on_percent", percent => percent).into_owned(),
        (true, None) => t!("tray.light_on").into_owned(),
        (false, _) => t!("tray.light_off").into_owned(),
    }
}

fn devices(snapshot: &AgentSnapshot, config: &Config) -> Vec<DeviceRow> {
    let mut rows: Vec<(DeviceStableId, DeviceRow)> = Vec::new();
    for inventory in &snapshot.inventory {
        let brand = find_receiver(inventory.receiver.vendor_id, inventory.receiver.product_id)
            .map(|receiver| receiver.brand);
        for device in &inventory.paired {
            let route = DeviceRoute::for_slot(inventory, device.slot);
            let model = device.model_info.as_ref();
            let serial = model.and_then(|model| model.serial_number.as_deref());
            let unit_id = model.map_or([0; 4], |model| model.unit_id);
            let stable = DeviceStableId::from_parts(route.as_ref(), device.slot, serial, unit_id);
            let identity = DeviceIdentity::from_parts(serial, unit_id);
            let known = Known::of(config, &stable, device.online.then_some(&identity));
            let capabilities = device.capabilities.unwrap_or_else(|| {
                if device.hidpp10 {
                    Capabilities::presumed_for_hidpp10(device.kind)
                } else {
                    Capabilities::presumed_from_kind(device.kind)
                }
            });
            let controls = known.controls(config, device.kind, capabilities, &stable);
            let name = known
                .name
                .or_else(|| device.codename.as_deref().map(prettify_codename))
                .unwrap_or_else(|| {
                    t!("device.receiver_slot_number", number => device.slot).into_owned()
                });
            let state = match (device.online, &device.battery) {
                (false, battery) => DeviceState::Offline(battery.clone()),
                (true, Some(battery)) => DeviceState::Battery(battery.clone()),
                (true, None) => DeviceState::Online,
            };
            let slot = matches!(
                route,
                Some(DeviceRoute::Bolt { .. } | DeviceRoute::Unifying { .. })
            )
            .then_some(device.slot);
            let link = Link {
                kind: ConnectionKind::of(route.as_ref(), brand, model),
                slot,
            };
            rows.push((
                stable,
                DeviceRow {
                    name,
                    kind: device.kind,
                    state,
                    link,
                    settings: known.settings,
                    route,
                    controls,
                    unit: unit_id,
                },
            ));
        }
    }
    for device in &snapshot.standalone {
        rows.push(standalone_row(device, &snapshot.lights, config));
    }
    rows.sort_by(|(a, _), (b, _)| a.cmp(b));
    rows.into_iter().map(|(_, row)| row).collect()
}

fn standalone_row(
    device: &StandaloneDevice,
    lights: &[ObservedLight],
    config: &Config,
) -> (DeviceStableId, DeviceRow) {
    let route = device.route();
    let serial = device.serial_number.as_deref();
    let stable =
        DeviceStableId::from_parts(Some(&route), DIRECT_DEVICE_INDEX, serial, device.unit_id);
    let identity = DeviceIdentity::from_parts(serial, device.unit_id);
    let known = Known::of(config, &stable, device.online.then_some(&identity));
    let observed = lights
        .iter()
        .find(|light| light.route == route)
        .filter(|_| device.online);
    let capabilities = device
        .capabilities
        .unwrap_or_else(|| Capabilities::presumed_from_kind(device.kind));
    let mut controls = known.controls(config, device.kind, capabilities, &stable);
    controls.light = observed
        .map(|light| light.state.capabilities)
        .or(device.light_capabilities)
        .filter(|light| *light != LightCapabilities::default());
    let name = known.name.unwrap_or_else(|| device.display_name.clone());
    let state = match (device.online, observed) {
        (true, Some(light)) => DeviceState::Light(LightReading::of(light)),
        (true, None) => DeviceState::Online,
        (false, _) => DeviceState::Offline(None),
    };
    let link = Link {
        kind: ConnectionKind::of(Some(&route), None, None),
        slot: None,
    };
    let row = DeviceRow {
        name,
        kind: device.kind,
        state,
        link,
        settings: known.settings,
        route: Some(route),
        controls,
        unit: device.unit_id,
    };
    (stable, row)
}

struct Known {
    key: Option<PhysicalDeviceKey>,
    name: Option<String>,
    settings: DeeplinkCommand,
}

impl Known {
    /// A device the config has never seen links by the key its settings would be
    /// saved under.
    fn of(config: &Config, stable: &DeviceStableId, identity: Option<&DeviceIdentity>) -> Self {
        let key = config.resolve_device_key(stable, identity);
        let name = key
            .as_ref()
            .and_then(|key| config.device_custom_name(key.as_str()))
            .map(str::to_owned);
        let key = key.or_else(|| canonical_device_key(stable, identity));
        let settings = key
            .clone()
            .and_then(DeviceLink::new)
            .map_or(DeeplinkCommand::Show, DeeplinkCommand::OpenDevice);
        Self {
            key,
            name,
            settings,
        }
    }

    /// The saved values are those for the link `stable` names, which the agent
    /// writes when it reconnects.
    fn controls(
        &self,
        config: &Config,
        kind: DeviceKind,
        capabilities: Capabilities,
        stable: &DeviceStableId,
    ) -> Controls {
        let key = self.key.as_ref().map(PhysicalDeviceKey::as_str);
        let device = key.and_then(|key| config.devices.get(key));
        let route_key = stable.route_key();
        Controls {
            dpi: capabilities.pointer.then(|| DpiControl {
                presets: key.map_or_else(Vec::new, |key| config.dpi_presets(key)),
                saved: device.and_then(|device| device.effective_dpi(&route_key)),
            }),
            wheel: capabilities.pointer,
            saved_wheel: device
                .and_then(|device| device.effective_smartshift(&route_key))
                .map(Into::into),
            managed: (matches!(kind, DeviceKind::Mouse | DeviceKind::Trackball)
                || kind.is_keyboard_family())
            .then(|| key.is_none_or(|key| config.device_enabled(key))),
            fn_lock: capabilities.fn_lock,
            saved_fn_lock: key.and_then(|key| config.fn_lock(key)),
            backlight: capabilities.backlight,
            disable_keys: capabilities.disable_keys,
            sidetone: capabilities.sidetone,
            light: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeenCamera {
    pub name: String,
    /// The key its settings live under (`camera:…`).
    pub key: String,
    pub in_use: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraRow {
    pub name: String,
    pub in_use: bool,
    pub preview: DeeplinkCommand,
    /// The page's tab that leaves the camera off.
    pub settings: DeeplinkCommand,
}

impl CameraRow {
    #[must_use]
    pub fn all(cameras: &[SeenCamera], config: &Config) -> Vec<Self> {
        let mut rows: Vec<Self> = cameras
            .iter()
            .map(|camera| Self {
                name: config
                    .device_custom_name(&camera.key)
                    .map_or_else(|| camera.name.clone(), str::to_owned),
                in_use: camera.in_use,
                preview: DeeplinkCommand::PreviewCamera(camera.key.clone()),
                settings: DeeplinkCommand::OpenCamera(camera.key.clone()),
            })
            .collect();
        rows.sort_by(|a, b| a.name.cmp(&b.name));
        rows
    }

    #[must_use]
    pub fn state_text(&self) -> String {
        if self.in_use {
            t!("tray.camera_in_use")
        } else {
            t!("tray.camera_idle")
        }
        .into_owned()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppButtons {
    /// How many buttons its per-app profile overrides, over all devices.
    Own(usize),
    Default,
}

impl AppButtons {
    /// `app` is a [`ForegroundApp::id`], matched the way the agent matches it:
    /// exact key, `exe:` key, or `app:` alias.
    ///
    /// [`ForegroundApp::id`]: openlogi_core::app::ForegroundApp::id
    fn of(config: &Config, app: &str) -> Self {
        let buttons: usize = config
            .devices
            .keys()
            .filter_map(|device| {
                let profile = config.app_profile_for(device, app)?;
                config.per_app_overrides(device, profile)
            })
            .map(BTreeMap::len)
            .sum();
        if buttons == 0 {
            Self::Default
        } else {
            Self::Own(buttons)
        }
    }

    #[must_use]
    pub fn text(self) -> Cow<'static, str> {
        match self {
            Self::Own(_) => t!("tray.own_buttons"),
            Self::Default => t!("tray.default_buttons"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppEntry {
    pub name: String,
    pub buttons: AppButtons,
    pub profile: DeeplinkCommand,
}

impl AppEntry {
    fn of(config: &Config, app: &ForegroundApp) -> Self {
        Self {
            name: app.display_name.clone(),
            buttons: AppButtons::of(config, &app.id),
            profile: DeeplinkCommand::OpenAppProfile(app.id.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppRow {
    pub current: AppEntry,
    /// Newest first.
    pub recent: Vec<AppEntry>,
}

impl AppRow {
    /// While one of OpenLogi's own windows is in front, the row is for the
    /// application the user came from, as the settings app picks it. `None` also
    /// when the platform cannot say what is in front.
    fn new(snapshot: &AgentSnapshot, config: &Config) -> Option<Self> {
        let foreground = &snapshot.foreground;
        foreground.current.as_ref()?;
        // `recent` leaves OpenLogi's own processes out, so its head is the
        // current application whenever that is not one of them.
        let (current, earlier) = foreground.recent.split_first()?;
        Some(Self {
            current: AppEntry::of(config, current),
            recent: earlier
                .iter()
                .take(RECENT_APPS_SHOWN)
                .map(|app| AppEntry::of(config, app))
                .collect(),
        })
    }

    #[must_use]
    pub fn summary(&self) -> String {
        match self.current.buttons {
            AppButtons::Own(count) => t!("tray.own_button_count", count => count).into_owned(),
            AppButtons::Default => t!("tray.uses_default_buttons").into_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowPeer {
    pub name: String,
    pub state: FlowLinkState,
}

impl FlowPeer {
    #[must_use]
    pub fn state_text(&self) -> Cow<'static, str> {
        match self.state {
            FlowLinkState::Connected => t!("flow.link_connected"),
            FlowLinkState::Degraded => t!("flow.link_unstable"),
            FlowLinkState::Lost => t!("flow.link_offline"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowRow {
    /// In config order.
    pub peers: Vec<FlowPeer>,
}

impl FlowRow {
    fn new(snapshot: &AgentSnapshot) -> Option<Self> {
        let flow = &snapshot.flow;
        flow.enabled.then(|| Self {
            peers: flow
                .peers
                .iter()
                .map(|peer| FlowPeer {
                    name: peer.name.as_str().to_owned(),
                    state: peer.state,
                })
                .collect(),
        })
    }

    #[must_use]
    pub fn detail(&self) -> String {
        let reachable = |state| self.peers.iter().find(|peer| peer.state == state);
        reachable(FlowLinkState::Connected)
            .or_else(|| reachable(FlowLinkState::Degraded))
            .map_or_else(
                || {
                    if self.peers.is_empty() {
                        t!("flow.status_no_peers").into_owned()
                    } else {
                        t!("tray.flow_not_connected").into_owned()
                    }
                },
                |peer| peer.name.clone(),
            )
    }
}

#[cfg(test)]
mod tests;
