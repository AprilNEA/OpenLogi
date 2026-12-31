//! Headless runtime state owned by the background agent.
//!
//! This is the agent-side counterpart to the GUI's `AppState` runtime half,
//! stripped of every UI-only concern (asset resolution, display names, the
//! DPI/SmartShift read caches, the carousel). It owns the shared `Arc`s the
//! CGEventTap hook and the HID++ gesture watcher read, and rebuilds them from a
//! [`Config`] plus the latest device inventory.
//!
//! Unlike the GUI, the agent never runs lazy DPI-capability discovery, so
//! [`DpiCycleState::capabilities`] stays `None` and presets cycle at their raw
//! (still valid) values — exactly the GUI's "window never opened" behaviour.
//!
//! [`DpiCycleState::capabilities`]: crate::DpiCycleState::capabilities

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, RwLock};

use openlogi_core::app::ForegroundApp;
use openlogi_core::binding::KeypadPage;
use openlogi_core::config::{Config, MouseProfileTarget};
use openlogi_core::device::{
    BatteryInfo, Capabilities, ChangedOnLight, DeviceKind, LightCapabilities, LightState,
};
use openlogi_core::device_order::{DeviceIdentity, DeviceStableId, PhysicalDeviceKey};
use openlogi_hid::{ChannelRegistry, DeviceRoute};
use openlogi_ipc::LockKeyChange;
use tokio::sync::watch;
use tracing::{debug, info};

use crate::DpiCycles;
use crate::action_ring::ActionRingSessionSpec;
use crate::capture_plan::CapturePublication;
use crate::flow::FlowController;
use crate::hardware::{HardwareContext, KeptOsLayouts, WriteOrder};
use crate::notices::LowBatteryWatch;
use crate::observable::ObservableState;
use crate::receiver_access::ReceiverAccess;
use crate::runtime::hook::HookMaps;
use crate::runtime::scroll::ScrollPreferences;
use crate::watchers::host_switch::{HostSwitchLink, LinkedHostSwitch};
use crate::watchers::key_display::KeyDisplaySpec;
use crate::watchers::keyboard::KeyboardSpec;
use crate::watchers::light::WatchedLight;

mod devices;
mod inventory;
mod keyboard;
mod lights;
mod publish;
mod reapply;
mod reload;
mod settings;
mod shared_handles;

pub use lights::{
    ConfigSource, LightWriteClaim, TakenLightChange, write_light, write_manual_light_power,
};
pub use settings::{ConfigReload, DeviceSettings, RoutedDevice, SettingError};
pub use shared_handles::SharedHandles;

use devices::{FollowerCookieState, is_hidpp_device, stable_id};
use inventory::InventoryState;
use reapply::ForcedReapply;
use reload::desktop_switch;

/// The identity fields are what the canonical ordering keys on, so the
/// no-selection fallback agrees with the GUI carousel (see
/// [`openlogi_core::device_order`]).
struct AgentDevice {
    config_key: String,
    model_key: String,
    route: Option<DeviceRoute>,
    slot: u8,
    serial: Option<String>,
    unit_id: [u8; 4],
    capabilities: Option<Capabilities>,
    /// Identity only: capability decisions come from the feature table.
    kind: DeviceKind,
    light_capabilities: Option<LightCapabilities>,
    /// An offline→online transition is a reconnect — the device may have
    /// power-cycled, so its volatile settings need re-applying (#189).
    online: bool,
    /// Moves when the device reports a setting changed on it. Comparable only
    /// between snapshots of the same route.
    settings_revision: u64,
    codename: Option<String>,
    battery: Option<BatteryInfo>,
}

impl AgentDevice {
    /// A reload may adopt the remembered route into a physical key without
    /// another inventory pass. Resolve against the supplied config, not the
    /// key cached when this inventory record was built.
    fn resolve_config_key(&self, config: &Config) -> Option<PhysicalDeviceKey> {
        let identity = DeviceIdentity::from_parts(self.serial.as_deref(), self.unit_id);
        config.resolve_device_key(&stable_id(self), self.online.then_some(&identity))
    }
}

/// Owns the config + device selection and keeps [`SharedHandles`] in sync.
pub struct Orchestrator {
    config: Config,
    devices: Vec<AgentDevice>,
    current: usize,
    current_app: Option<String>,
    pointer_context: openlogi_hook::PointerContext,
    /// Kept so the IPC server can answer the GUI's `inventory()` polls without
    /// re-enumerating (the agent owns all device I/O). The enum keeps "nothing
    /// checked yet" and "enumeration broken" distinct from "checked and empty" so
    /// the GUI can tell them apart.
    inventory: InventoryState,
    forced_reapply: ForcedReapply,
    /// Rearm epochs belong to exact routes. Discovery or wake on one link
    /// must not retire a still-running capture on another link.
    capture_route_generations: HashMap<DeviceRoute, u64>,
    /// Advanced with every re-apply of the route's volatile settings: the LCD
    /// images live in device RAM like them, and a reconnect the snapshot cannot
    /// show (a `0x1d4b` broadcast, a replaced channel) re-applies settings without
    /// moving any capture epoch.
    panel_generations: HashMap<DeviceRoute, u64>,
    panel_epoch: u64,
    /// Remaining confirming re-apply budget of devices first sighted (or targeted
    /// after wake) recently: the first write can race the device's own boot or
    /// reconnect and be lost.
    reapply_followup: BTreeMap<DeviceStableId, u8>,
    /// For keyboards whose failed or cancelled manual Disable Keys request needs
    /// bounded recovery. Excludes volatile settings that are unrelated to the
    /// manual request.
    disabled_keys_recovery: BTreeMap<DeviceStableId, u8>,
    /// Added to the published
    /// [`PairedDevice::settings_revision`](openlogi_core::device::PairedDevice::settings_revision).
    /// Disable Keys recovery and backlight writes can change the keyboard, and a
    /// DPI action the mouse, without a firmware broadcast, so clients need this
    /// move to read again.
    settings_epochs: Vec<(DeviceRoute, u64)>,
    /// `None` means the macOS watcher has not produced its first usable observation
    /// yet.
    camera_active: Option<bool>,
    /// A camera-use transition clears these transient choices; they are never
    /// written to the config.
    manual_light_overrides: BTreeMap<String, bool>,
    light_states: BTreeMap<String, (DeviceRoute, LightState)>,
    /// Stand in for the saved values until a save or a GUI write of that control
    /// replaces them.
    lights_changed_on_light: BTreeMap<String, ChangedOnLight>,
    /// A reload replaces these as it replaces the changes above, and a failed write
    /// puts back what is left. A write whose RPC is cancelled before it settles
    /// leaves its claim here; it is never put back.
    light_writes: BTreeMap<u64, TakenLightChange>,
    next_light_write: u64,
    /// Shared with the layout writes queued for these keyboards so a write
    /// withdraws itself once a reload turns the setting off or disables the device.
    kept_os_layouts: Arc<KeptOsLayouts>,
    /// Shared with the cookie writes, which return a clear that does not finish.
    follower_cookies: Arc<Mutex<FollowerCookieState>>,
    /// Runtime state nothing persists: a fresh agent starts every keypad on page 1.
    /// Read through [`Self::keypad_page`], which clamps a page the config has since
    /// removed.
    keypad_pages: BTreeMap<String, KeypadPage>,
    /// Back/Forward gesture motion comes from HID++, but diversion is published
    /// only while the broader mouse-remapping path is available so losing the hook
    /// leaves the side buttons native.
    os_mouse_hook_available: bool,
    #[cfg(test)]
    published_scroll_inversion: std::sync::atomic::AtomicBool,
    /// Private producer halves keep the orchestrator's single-writer contract
    /// structural.
    capture_plans_tx: watch::Sender<Arc<CapturePublication>>,
    keyboard_specs_tx: watch::Sender<Arc<Vec<KeyboardSpec>>>,
    key_display_specs_tx: watch::Sender<Arc<Vec<KeyDisplaySpec>>>,
    host_switch_links_tx: watch::Sender<Arc<Vec<HostSwitchLink>>>,
    watched_lights_tx: watch::Sender<Arc<Vec<WatchedLight>>>,
    shared: SharedHandles,
    /// Every mutator below that changes one of its facts republishes here, so the
    /// cell cannot go stale behind a new code path.
    observable: Arc<ObservableState>,
    low_battery: LowBatteryWatch,
}

impl Orchestrator {
    /// Build from a loaded config. Creates the shared handles and seeds
    /// them from the config with no devices yet; the first inventory tick fills
    /// in the routes and presets.
    ///
    /// `observable` is the cell the IPC server answers from; the config facts
    /// it carries are seeded here.
    #[must_use]
    pub fn new(config: Config, observable: Arc<ObservableState>) -> Self {
        Self::with_hardware(config, observable, HardwareContext::production())
    }

    /// The injection boundary for replay and alternate backends; every
    /// backend-dependent shared handle is derived from `hardware`.
    #[must_use]
    pub fn with_hardware(
        config: Config,
        observable: Arc<ObservableState>,
        hardware: HardwareContext,
    ) -> Self {
        let (capture_plans_tx, capture_plans) =
            watch::channel(Arc::new(CapturePublication::default()));
        let (keyboard_specs_tx, keyboard_specs) = watch::channel(Arc::new(Vec::new()));
        let (key_display_specs_tx, key_display_specs) = watch::channel(Arc::new(Vec::new()));
        let (host_switch_links_tx, host_switch_links) = watch::channel(Arc::new(Vec::new()));
        let (watched_lights_tx, watched_lights) = watch::channel(Arc::new(Vec::new()));
        openlogi_inject::set_desktop_switch(desktop_switch(&config.app_settings));
        let receiver_access = ReceiverAccess::default();
        let channel_registry = ChannelRegistry::default();
        let flow = FlowController::new(
            &config.flow,
            Arc::clone(&observable),
            channel_registry.clone(),
            hardware.channel_pool(),
            receiver_access.clone(),
            hardware.device_io(),
        );
        let shared = SharedHandles {
            device_io: hardware.device_io(),
            channel_pool: hardware.channel_pool(),
            hardware,
            hook_maps: Arc::new(RwLock::new(HookMaps::default())),
            keyboard_bindings: Arc::new(RwLock::new(config.keyboard.bindings.clone())),
            scroll_preferences: Arc::new(ScrollPreferences::new(
                config.app_settings.smooth_scroll,
                config.app_settings.vertical_scroll_sensitivity,
            )),
            dpi_cycle: Arc::new(RwLock::new(DpiCycles::default())),
            capture_plans,
            capture_channel: Arc::new(RwLock::new(None)),
            channel_registry,
            keyboard_specs,
            keyboard_channel: Arc::new(RwLock::new(None)),
            key_display_specs,
            capture_rearm_generation: Arc::new(AtomicU64::new(0)),
            receiver_access,
            flow,
            transport_turns: crate::hardware::TransportTurns::default(),
            linked_host_switch: LinkedHostSwitch::new(&host_switch_links),
            host_switch_links,
            watched_lights,
            fn_lock_order: WriteOrder::default(),
            report_rate_order: WriteOrder::default(),
            pointer_speeds: Arc::default(),
            force_sensing_order: WriteOrder::default(),
            sidetone_order: WriteOrder::default(),
            backlight_order: WriteOrder::default(),
            host_name_order: WriteOrder::default(),
            host_switch_order: WriteOrder::default(),
            follower_cookie_order: WriteOrder::default(),
            disabled_keys_order: WriteOrder::default(),
            inventory_refresh: Arc::new(RwLock::new(None)),
            reaching: None,
        };
        let orch = Self {
            config,
            devices: Vec::new(),
            current: 0,
            current_app: None,
            pointer_context: openlogi_hook::PointerContext {
                app: None,
                target: openlogi_hook::PointerTarget::Unavailable,
            },
            inventory: InventoryState::Pending,
            forced_reapply: ForcedReapply::default(),
            capture_route_generations: HashMap::new(),
            panel_generations: HashMap::new(),
            panel_epoch: 0,
            reapply_followup: BTreeMap::new(),
            disabled_keys_recovery: BTreeMap::new(),
            settings_epochs: Vec::new(),
            camera_active: None,
            manual_light_overrides: BTreeMap::new(),
            light_states: BTreeMap::new(),
            lights_changed_on_light: BTreeMap::new(),
            light_writes: BTreeMap::new(),
            next_light_write: 0,
            kept_os_layouts: Arc::default(),
            follower_cookies: Arc::default(),
            keypad_pages: BTreeMap::new(),
            os_mouse_hook_available: false,
            #[cfg(test)]
            published_scroll_inversion: std::sync::atomic::AtomicBool::new(false),
            capture_plans_tx,
            keyboard_specs_tx,
            key_display_specs_tx,
            host_switch_links_tx,
            watched_lights_tx,
            shared,
            observable,
            low_battery: LowBatteryWatch::default(),
        };
        orch.rebuild();
        orch.observable
            .set_launch_at_login(orch.config.app_settings.launch_at_login);
        crate::watchers::pointer::set_profile_target(orch.config.app_settings.mouse_profile_target);
        orch
    }

    /// A cheap clone of the shared `Arc`s to hand to the watchers and hook.
    #[must_use]
    pub fn shared(&self) -> SharedHandles {
        self.shared.clone()
    }

    /// A device seen on two links has an entry per link under one key; this is the
    /// one [`pick_current`] chose.
    ///
    /// [`pick_current`]: devices::pick_current
    fn current_device(&self) -> Option<&AgentDevice> {
        self.devices
            .get(self.current)
            .filter(|device| is_hidpp_device(device))
    }

    fn current_key(&self) -> Option<&str> {
        self.current_device().map(|d| d.config_key.as_str())
    }

    /// A keyboard with linked pointing devices, or a device linked to a keyboard,
    /// moves with the rest of its link, as when the keyboard's host key is pressed:
    /// `slot` is then the keyboard's.
    ///
    /// A press the OS input hook delivers names no device: the hook's maps
    /// are the selected device's, so the selected device is the one that
    /// fired. A global function key reaches the hook too, but its binding
    /// never carries these actions (`Action::needs_firing_device`).
    pub fn switch_host_for_action(&self, device_key: Option<&str>, slot: u8) {
        let Some(key) = device_key.or_else(|| self.current_key()) else {
            debug!(slot, "Easy-Switch action without a device — ignored");
            return;
        };
        let Some((route, unit_id)) = self
            .devices
            .iter()
            .find(|device| device.config_key == key && device.online)
            .and_then(|device| Some((device.route.clone()?, device.unit_id)))
        else {
            debug!(
                key,
                slot, "Easy-Switch action for an offline device — ignored"
            );
            return;
        };
        if self.shared.linked_host_switch.request(&route, slot) {
            info!(key, slot, "Easy-Switch action → switching linked devices");
            return;
        }
        debug!(key, slot, "Easy-Switch action → switching host");
        let ticket = self.shared.host_switch_order.request(&route);
        crate::hardware::switch_host_in_background(
            self.shared.device(&route),
            ticket,
            slot,
            unit_id,
        );
    }

    /// HID++ Back/Forward diversion follows this state as a fail-open policy. Other
    /// HID++-only controls remain captured independently.
    pub fn set_os_mouse_hook_available(&mut self, available: bool) {
        if self.os_mouse_hook_available == available {
            return;
        }
        self.os_mouse_hook_available = available;
        self.publish_capture_plans();
        let key = self.current_key();
        if available {
            self.apply_native_wheel_modes();
            self.publish_scroll_inversion(key);
        } else {
            self.publish_scroll_inversion(key);
            self.apply_native_wheel_modes();
        }
    }

    /// Show a lock key a keyboard turned on or off, unless the user turned the
    /// indicator off or this platform gives the key no meaning.
    pub fn announce_lock_key(&self, change: LockKeyChange) {
        if self
            .observable
            .lock_keys()
            .announce(change, &self.config.app_settings)
        {
            debug!(?change, "showing a lock key");
        }
    }

    /// `None` means the ring is disabled, empty, or has no active persistent
    /// device. The returned layout is owned so later config and foreground-app
    /// changes cannot alter an already-open ring session.
    #[must_use]
    pub fn action_ring_session(
        &self,
        triggering_device: Option<&str>,
    ) -> Option<ActionRingSessionSpec> {
        let key = triggering_device.or_else(|| self.current_key())?;
        let device = self
            .devices
            .iter()
            .find(|device| device.config_key == key)?;
        let ring = self.config.action_ring(key);
        if !ring.enabled {
            return None;
        }
        let layout = ring.effective_layout(&self.config.apps, self.current_app.as_deref());
        if layout.slots.is_empty() {
            return None;
        }
        let haptic_route = (device.online
            && ring.haptics
            && device
                .capabilities
                .is_some_and(|capabilities| capabilities.haptic_feedback))
        .then(|| device.route.clone())
        .flatten();
        Some(ActionRingSessionSpec {
            device_key: key.to_owned(),
            haptic_route,
            layout,
            language: self.config.app_settings.language.clone(),
            size: ring.size,
        })
    }

    /// Only the identifier decides whether anything is republished: an application
    /// that merely changed its localized name resolves to the same bindings, and
    /// republishing for it could restart a capture session (a plan's divert set is
    /// part of its identity) over nothing. The observable cell still gets the whole
    /// value — it dedupes on its own, and its recent list is the only source a
    /// client has for these identifiers. Returns whether active button lifecycles
    /// must be canceled.
    pub fn set_current_app(&mut self, app: Option<ForegroundApp>) -> bool {
        let id = app.as_ref().map(|app| app.id.clone());
        self.observable.set_foreground(app);
        if id == self.current_app {
            return false;
        }
        let previous = std::mem::replace(&mut self.current_app, id);
        self.publish_hook_maps(self.hook_maps_for(self.current_device()));
        self.publish_device_runtime();
        // Only a per-app override on either side changes what a held button
        // resolves to. Without one, keep the hold: a gesture that switches
        // desktops changes the front app and must not end its own hold (#1634).
        let overridden = |app: Option<&str>| {
            app.is_some_and(|app| {
                self.config
                    .devices
                    .keys()
                    .any(|key| self.config.has_app_override(key, app))
            })
        };
        overridden(previous.as_deref()) || overridden(self.current_app.as_deref())
    }

    /// The target travels in the same snapshot as its effective mouse bindings.
    /// Returns whether pointer-scoped presses must be canceled.
    pub fn set_pointer_context(&mut self, context: openlogi_hook::PointerContext) -> bool {
        if self.pointer_context == context {
            return false;
        }
        let previous = self.mouse_context().1;
        self.pointer_context = context;
        if self.config.app_settings.mouse_profile_target == MouseProfileTarget::Focused {
            return false;
        }
        self.publish_hook_maps(self.hook_maps_for(self.current_device()));
        self.publish_capture_plans();
        previous != self.mouse_context().1
    }
}

#[cfg(test)]
mod tests;
