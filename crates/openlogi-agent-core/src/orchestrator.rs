//! Headless runtime state owned by the background agent.
//!
//! This is the agent-side counterpart to the GUI's `AppState` runtime half,
//! stripped of every UI-only concern (asset resolution, display names, the
//! DPI/SmartShift read caches, the carousel). It owns the shared `Arc`s the
//! CGEventTap hook and the HID++ gesture watcher read, and rebuilds them from a
//! [`Config`] plus the latest device inventory.
//!
//! The agent cycles the configured DPI presets without probing capabilities;
//! the hardware writer resolves each requested DPI against the sensor.

use std::collections::{BTreeMap, BTreeSet};

use std::sync::{Arc, Mutex};

use openlogi_core::app::{AppContext, AppId, ForegroundApp};
use openlogi_core::binding::{Binding, ButtonId, KeypadPage};
use openlogi_core::config::{Config, ConfigKey, MouseProfileTarget, canonical_device_key};
use openlogi_core::device::{BatteryInfo, Capabilities, DeviceKind, LightCapabilities, UnitId};
use openlogi_core::device_order::{DeviceIdentity, PhysicalDeviceKey};
use openlogi_core::hid::HostSlot;
use openlogi_device_registry::UsbId;
use openlogi_hid::DeviceRoute;
use openlogi_ipc::LockKeyChange;
use tracing::{debug, info};

use crate::action_ring::ActionRingSessionSpec;
use crate::capture_plan::{buttons_unlike_focus, shift_bindings_for};
use crate::hardware::{HardwareContext, KeptOsLayouts};
use crate::notices::LowBatteryWatch;
use crate::observable::ObservableState;
use crate::runtime::hook::HookMaps;
use crate::runtime::{AppSwitchInvalidation, PressLayer};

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
use inventory::Inventory;
use lights::Lights;
use publish::Publications;
use reapply::Reapply;
use reload::desktop_switch;

/// The identity fields are what the canonical ordering keys on, so the
/// no-selection fallback agrees with the GUI carousel (see
/// [`openlogi_core::device_order`]).
struct AgentDevice {
    config_key: ConfigKey,
    model_key: String,
    route: Option<DeviceRoute>,
    slot: u8,
    serial: Option<String>,
    unit_id: UnitId,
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
    /// The vendor and product id the capture layer's events name as this
    /// device's source, so software scroll inversion is keyed on it: its own for a
    /// direct attachment, and what [`devices::PairedInput`] names for a paired one.
    /// `None` for a standalone raw-HID device, and for a paired one whose source
    /// cannot be named.
    transport: Option<UsbId>,
}

impl AgentDevice {
    fn identity(&self) -> DeviceIdentity {
        DeviceIdentity::from_parts(self.serial.as_deref(), self.unit_id)
    }

    /// A device that reports no identity is known by its route's key, or else by the
    /// one its settings are saved under.
    fn physical_key(&self) -> Option<PhysicalDeviceKey> {
        canonical_device_key(&stable_id(self), Some(&self.identity()))
            .or_else(|| PhysicalDeviceKey::parse(&self.config_key))
    }

    /// A reload may adopt the remembered route into a physical key without
    /// another inventory pass. Resolve against the supplied config, not the
    /// key cached when this inventory record was built.
    fn resolve_config_key(&self, config: &Config) -> Option<PhysicalDeviceKey> {
        config.resolve_device_key(
            &stable_id(self),
            self.online.then(|| self.identity()).as_ref(),
        )
    }
}

/// Owns the config + device selection and keeps [`SharedHandles`] in sync.
pub struct Orchestrator {
    config: Config,
    devices: Vec<AgentDevice>,
    current: usize,
    current_app: Option<AppId>,
    pointer_context: openlogi_hook::PointerContext,
    inventory: Inventory,
    reapply: Reapply,
    lights: Lights,
    /// Shared with the layout writes queued for these keyboards so a write
    /// withdraws itself once a reload turns the setting off or disables the device.
    kept_os_layouts: Arc<KeptOsLayouts>,
    /// Shared with the cookie writes, which return a clear that does not finish.
    follower_cookies: Arc<Mutex<FollowerCookieState>>,
    /// Runtime state nothing persists: a fresh agent starts every keypad on page 1.
    /// Read through [`Self::keypad_page`], which clamps a page the config has since
    /// removed.
    keypad_pages: BTreeMap<ConfigKey, KeypadPage>,
    /// Back/Forward gesture motion comes from HID++, but diversion is published
    /// only while the broader mouse-remapping path is available so losing the hook
    /// leaves the side buttons native.
    os_mouse_hook_available: bool,
    publications: Publications,
    shared: SharedHandles,
    /// Every mutator that changes one of its facts republishes here, so the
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
        openlogi_inject::set_desktop_switch(desktop_switch(&config.app_settings));
        let publications = Publications::default();
        let shared = SharedHandles::new(&config, &observable, hardware, &publications);
        let orch = Self {
            config,
            devices: Vec::new(),
            current: 0,
            current_app: None,
            pointer_context: openlogi_hook::PointerContext {
                app: None,
                target: openlogi_hook::PointerTarget::Unavailable,
            },
            inventory: Inventory::default(),
            reapply: Reapply::default(),
            lights: Lights::default(),
            kept_os_layouts: Arc::default(),
            follower_cookies: Arc::default(),
            keypad_pages: BTreeMap::new(),
            os_mouse_hook_available: false,
            publications,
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

    fn current_key(&self) -> Option<&ConfigKey> {
        self.current_device().map(|d| &d.config_key)
    }

    /// A keyboard with linked pointing devices, or a device linked to a keyboard,
    /// moves with the rest of its link, as when the keyboard's host key is pressed:
    /// `slot` is then the keyboard's.
    ///
    /// A press the OS input hook delivers names no device: the hook's maps
    /// are the selected device's, so the selected device is the one that
    /// fired. A global function key reaches the hook too, but its binding
    /// never carries these actions (`Action::needs_firing_device`).
    pub fn switch_host_for_action(&self, device_key: Option<&ConfigKey>, slot: HostSlot) {
        let Some(key) = device_key.or_else(|| self.current_key()) else {
            debug!(%slot, "Easy-Switch action without a device — ignored");
            return;
        };
        let Some((route, unit_id)) = self
            .devices
            .iter()
            .find(|device| &device.config_key == key && device.online)
            .and_then(|device| Some((device.route.clone()?, device.unit_id)))
        else {
            debug!(
                %key,
                %slot, "Easy-Switch action for an offline device — ignored"
            );
            return;
        };
        if self.shared.linked_host_switch.request(&route, slot) {
            info!(%key, %slot, "Easy-Switch action → switching linked devices");
            return;
        }
        debug!(%key, %slot, "Easy-Switch action → switching host");
        let ticket = self.shared.write_orders.host_switch.request(&route);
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
        // The software reversal appears or goes with the hook, and the
        // publication rewrites the firmware bit of every mouse it moved.
        self.publish_scroll_inversion();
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
        triggering_device: Option<&ConfigKey>,
    ) -> Option<ActionRingSessionSpec> {
        let key = triggering_device.or_else(|| self.current_key())?;
        let device = self
            .devices
            .iter()
            .find(|device| &device.config_key == key)?;
        let ring = &self.config.device(key).action_ring;
        if !ring.enabled {
            return None;
        }
        let layout = ring.effective_layout(&self.config.apps, self.current_app.as_ref());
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
    /// client has for these identifiers. Returns the buttons whose effective
    /// binding changed so active lifecycles on other buttons stay alive (#2835).
    pub fn set_current_app(&mut self, app: Option<ForegroundApp>) -> AppSwitchInvalidation {
        let id = app.as_ref().map(|app| app.id.clone());
        self.observable.set_foreground(app);
        if id == self.current_app {
            return AppSwitchInvalidation::default();
        }
        let previous_hook = self.hook_maps_for(self.current_device());
        let previous_mouse_app = self.mouse_context().0.cloned();
        let previous_app = std::mem::replace(&mut self.current_app, id);
        let next_hook = self.hook_maps_for(self.current_device());
        let next_mouse_app = self.mouse_context().0.cloned();
        let invalidation = self.app_switch_invalidation(
            &previous_hook,
            &next_hook,
            previous_app.as_ref(),
            previous_mouse_app.as_ref(),
            next_mouse_app.as_ref(),
        );
        self.publish_hook_maps(next_hook);
        self.publish_device_runtime();
        invalidation
    }

    /// Only buttons whose effective binding actually changed between the old
    /// and new application profiles are invalidated. Keeping unchanged holds
    /// alive lets a gesture button keep swiping across desktop/app boundaries
    /// even when the app profile overrides unrelated buttons (#1634, #2835).
    fn app_switch_invalidation(
        &self,
        previous_hook: &HookMaps,
        next_hook: &HookMaps,
        previous_app: Option<&AppId>,
        previous_mouse_app: Option<&AppId>,
        next_mouse_app: Option<&AppId>,
    ) -> AppSwitchInvalidation {
        let mut hook_buttons = BTreeSet::new();
        for &button in previous_hook
            .bindings
            .keys()
            .chain(next_hook.bindings.keys())
            .chain(previous_hook.gestures.keys())
            .chain(next_hook.gestures.keys())
        {
            if previous_hook.bindings.get(&button) != next_hook.bindings.get(&button)
                || previous_hook.gestures.get(&button) != next_hook.gestures.get(&button)
            {
                hook_buttons.insert((button, PressLayer::Normal));
            }
        }
        for &button in previous_hook
            .shift_bindings
            .keys()
            .chain(next_hook.shift_bindings.keys())
        {
            if previous_hook.shift_bindings.get(&button) != next_hook.shift_bindings.get(&button) {
                hook_buttons.insert((button, PressLayer::Shifted));
            }
        }
        if let Some(selected_key) = previous_hook.selected_device.as_ref()
            && self.gshift_dropped(selected_key, previous_mouse_app, next_mouse_app)
        {
            hook_buttons.extend(
                previous_hook
                    .shift_bindings
                    .iter()
                    .filter(|&(button, shifted)| {
                        next_hook.gestures.contains_key(button)
                            || next_hook.bindings.get(button) != Some(shifted)
                    })
                    .map(|(&button, _)| (button, PressLayer::Shifted)),
            );
        }

        let mut device_buttons = BTreeMap::new();
        for key in self.config.devices.keys() {
            let mut has_mouse = false;
            let mut has_keyboard = false;
            for dev in self.devices.iter().filter(|dev| dev.config_key == *key) {
                if dev.kind.is_keyboard_family() {
                    has_keyboard = true;
                } else {
                    has_mouse = true;
                }
            }
            let mut changed = BTreeSet::new();
            if has_mouse {
                changed.extend(self.changed_device_buttons(
                    key,
                    previous_mouse_app,
                    next_mouse_app,
                ));
            }
            if has_keyboard || !has_mouse {
                changed.extend(self.changed_device_buttons(
                    key,
                    previous_app,
                    self.current_app.as_ref(),
                ));
            }
            if !changed.is_empty() {
                device_buttons.insert(key.clone(), changed);
            }
        }

        AppSwitchInvalidation::new(hook_buttons, device_buttons)
    }

    fn gshift_dropped(
        &self,
        key: &ConfigKey,
        previous_app: Option<&AppId>,
        next_app: Option<&AppId>,
    ) -> bool {
        if previous_app == next_app {
            return false;
        }
        let before = self
            .config
            .effective_bindings(key, previous_app.map(AppContext::Foreground));
        let after = self
            .config
            .effective_bindings(key, next_app.map(AppContext::Foreground));
        before.iter().any(|(button, binding)| {
            binding.is_gshift() && !after.get(button).is_some_and(Binding::is_gshift)
        })
    }

    fn changed_device_buttons(
        &self,
        key: &ConfigKey,
        previous_app: Option<&AppId>,
        next_app: Option<&AppId>,
    ) -> BTreeSet<(ButtonId, PressLayer)> {
        let mut changed: BTreeSet<(ButtonId, PressLayer)> =
            buttons_unlike_focus(&self.config, Some(key), previous_app, next_app)
                .into_iter()
                .map(|button| (button, PressLayer::Normal))
                .collect();
        if self.gshift_dropped(key, previous_app, next_app) {
            let after = self
                .config
                .effective_bindings(key, next_app.map(AppContext::Foreground));
            for (button, shifted) in shift_bindings_for(&self.config, key) {
                if matches!(after.get(&button), Some(Binding::Gesture(_)))
                    || after.get(&button) != Some(&shifted)
                {
                    changed.insert((button, PressLayer::Shifted));
                }
            }
        }
        changed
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

    /// Whether the user enabled the persistent microphone badge, and its locale.
    #[must_use]
    pub fn microphone_indicator_settings(
        &self,
    ) -> (
        bool,
        openlogi_core::config::MicrophoneIndicatorAppearance,
        Option<String>,
    ) {
        (
            self.config.app_settings.microphone_mute_indicator,
            self.config.app_settings.microphone_indicator_appearance(),
            self.config.app_settings.language.clone(),
        )
    }
}

#[cfg(test)]
mod tests;
