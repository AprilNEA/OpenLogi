//! The runtime views the orchestrator publishes: the OS hook's maps, the
//! capture plans, the DPI cycles, the pointer speeds, and Flow's devices.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use openlogi_core::binding::{ButtonId, GamingButtons, GamingLayout};
use openlogi_core::bindings::{button_bindings_for, oshook_gestures_for};
use openlogi_core::config::MouseProfileTarget;
use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_hid::{DeviceRoute, Dpi};
use openlogi_hook::ScrollInversion;
use tokio::sync::watch;
use tracing::warn;

use crate::DpiCycleState;
use crate::capture_plan::{
    CapturePublication, PlanDevice, buttons_unlike_focus, hidpp_side_gesture_maps_for,
    plan_for_device, shift_bindings_for,
};
use crate::flow::InventoryDevice;
use crate::pointer_speed::SpeedMouse;
use crate::runtime::PointerSelection;
use crate::runtime::hook::HookMaps;
use crate::watchers::host_switch::HostSwitchLink;
use crate::watchers::key_display::KeyDisplaySpec;
use crate::watchers::keyboard::KeyboardSpec;
use crate::watchers::light::WatchedLight;

use super::devices::{
    configured_dpi, host_switch_links, is_hidpp_device, main_wheel_divert, saved_speed,
    software_scroll_inversion, wheel_inverted,
};
use super::{AgentDevice, Orchestrator};

/// Private producer halves keep the orchestrator's single-writer contract
/// structural.
#[derive(Default)]
pub(super) struct Publications {
    pub(super) capture_plans: watch::Sender<Arc<CapturePublication>>,
    pub(super) keyboard_specs: watch::Sender<Arc<Vec<KeyboardSpec>>>,
    pub(super) key_display_specs: watch::Sender<Arc<Vec<KeyDisplaySpec>>>,
    pub(super) host_switch_links: watch::Sender<Arc<Vec<HostSwitchLink>>>,
    pub(super) watched_lights: watch::Sender<Arc<Vec<WatchedLight>>>,
    /// Firmware invert bits are written against it, so a change to it is what
    /// rewrites them ([`Orchestrator::publish_scroll_inversion`]).
    pub(super) scroll_inversion: Mutex<ScrollInversion>,
    /// Every native wheel mode the agent wrote, by device config key, so tests can
    /// see which mice a change reached.
    #[cfg(test)]
    pub(super) wheel_writes: Mutex<Vec<(String, crate::hardware::WheelModeChange)>>,
}

impl Orchestrator {
    /// Without a pointer target, dispatch follows focus, unrevalidated.
    ///
    /// An unidentified target (an overlay, a failed lookup) can last a whole
    /// session. It selects the focused profile, never the desktop's, yet stays
    /// pointer-scoped: its presses still end when the pointer reaches an
    /// identified target, whose profile they were not resolved against. With
    /// no focused application there is no such profile and the global bindings
    /// apply, as focused mode applies them in the same state.
    pub(super) fn mouse_context(&self) -> (Option<&str>, Option<openlogi_hook::PointerTarget>) {
        let target = self.pointer_context.target;
        if self.config.app_settings.mouse_profile_target == MouseProfileTarget::Focused
            || target == openlogi_hook::PointerTarget::Unsupported
        {
            return (self.current_app.as_deref(), None);
        }
        let app = if target == openlogi_hook::PointerTarget::Unavailable {
            self.current_app.as_deref()
        } else {
            self.pointer_context.app.as_ref().map(|app| app.id.as_str())
        };
        (app, Some(target))
    }

    /// Names the buttons that the focused application binds otherwise, so a press
    /// of any other button may send its keystrokes as focused mode does.
    fn pointer_selection(
        &self,
        key: Option<&str>,
        app: Option<&str>,
        target: Option<openlogi_hook::PointerTarget>,
    ) -> Option<PointerSelection> {
        target.map(|target| {
            let unlike_focus =
                buttons_unlike_focus(&self.config, key, app, self.current_app.as_deref());
            PointerSelection::new(target, unlike_focus)
        })
    }

    /// Both hook sub-maps are app-scoped (a per-app override can demote the gesture
    /// owner), so they're built together here and published under one lock —
    /// keeping `rebuild` and `set_current_app` from drifting into a half-populated
    /// write.
    pub(super) fn hook_maps_for(&self, selected: Option<&AgentDevice>) -> HookMaps {
        let key = selected.map(|device| device.config_key.as_str());
        // A disabled selected device gets empty maps: the OS hook then passes
        // its events through untouched instead of applying remaps to a device
        // the user asked OpenLogi to leave alone.
        if key.is_some_and(|k| !self.config.device_enabled(k)) {
            return HookMaps::default();
        }
        let (app, pointer_target) = self.mouse_context();
        let pointer = self.pointer_selection(key, app, pointer_target);
        // The OS hook only sees standard HID buttons, whose defaults no
        // G-series layout changes, so this map needs no layout.
        let mut bindings = button_bindings_for(&self.config, key, app, None);
        let mut gestures = oshook_gestures_for(&self.config, key, app);
        if cfg!(target_os = "macos")
            && let Some(key) = key
            && !self.is_spy_only(key)
        {
            for button in hidpp_side_gesture_maps_for(&self.config, key, app)
                .keys()
                .filter(|&&button| button != ButtonId::MiddleClick)
            {
                // macOS gives HID++ exclusive ownership of both edges of
                // Back/Forward. Windows and Linux, and macOS for the wheel
                // button whose raw-XY support varies by device, keep this
                // global map as a passive fallback when the physical control
                // cannot arm raw XY.
                bindings.remove(button);
                gestures.remove(button);
            }
        }
        let shift_bindings = key.map_or_else(Default::default, |key| {
            shift_bindings_for(&self.config, key)
        });
        HookMaps {
            bindings,
            gestures,
            pointer,
            selected_device: key.map(str::to_owned),
            // The selected entry's own link: another entry under the same key
            // names a link its capture session is not on.
            selected_route: selected.and_then(|device| device.route.clone()),
            shift_bindings,
            ..HookMaps::default()
        }
    }

    /// A G-series mouse has no `0x1b04` raw XY, so its gesture buttons stay with
    /// the OS hook.
    fn is_spy_only(&self, key: &str) -> bool {
        self.devices
            .iter()
            .find(|dev| dev.config_key == key)
            .is_some_and(|dev| {
                GamingButtons::for_device(&dev.model_key, dev.capabilities.as_ref()).is_some()
            })
    }

    /// Selection, capture state, and bindings share the one lock the callback
    /// reads, so a device switch cannot combine facts from two devices.
    pub(super) fn publish_hook_maps(&self, mut maps: HookMaps) {
        match self.shared.hook_maps.write() {
            Ok(mut current) => {
                maps.shift_held = std::mem::take(&mut current.shift_held);
                maps.diverted_buttons = std::mem::take(&mut current.diverted_buttons);
                *current = maps;
            }
            Err(error) => {
                warn!(%error, lock = "hook_maps", "lock poisoned — keeping stale value");
            }
        }
    }

    pub(super) fn rebuild(&self) {
        self.publish_hook_maps(self.hook_maps_for(self.current_device()));
        self.publish_scroll_inversion();
        self.publish_device_runtime();
    }

    /// None while the hook cannot reverse a wheel (it is not installed, or this
    /// platform has no software inversion), so firmware inversion takes over.
    pub(super) fn software_scroll_inversion_among(
        &self,
        devices: &[AgentDevice],
    ) -> ScrollInversion {
        if self.os_mouse_hook_available && openlogi_hook::SOFTWARE_SCROLL_INVERSION {
            software_scroll_inversion(&self.config, devices)
        } else {
            ScrollInversion::default()
        }
    }

    /// Decided per mouse from the saved settings, never from the selected device:
    /// the selection moves whenever a device sleeps or wakes, and a reversal that
    /// followed it would flip direction mid-use.
    ///
    /// Each mouse's `0x2121` invert bit is its wish XOR its source's software
    /// reversal ([`configured_wheel_mode`]), so a source whose reversal changed — a
    /// receiver whose mice now vote the other way, the hook coming or going — has
    /// every online mouse on it rewritten here, whether or not that mouse itself
    /// changed.
    ///
    /// [`configured_wheel_mode`]: super::devices::configured_wheel_mode
    pub(super) fn publish_scroll_inversion(&self) {
        let inversion = self.software_scroll_inversion_among(&self.devices);
        let previous = std::mem::replace(
            &mut *self
                .publications
                .scroll_inversion
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
            inversion.clone(),
        );
        if previous == inversion {
            return;
        }
        // Parallel unit tests each observe their own publication instead.
        #[cfg(not(test))]
        openlogi_hook::set_scroll_inversion(inversion.clone());
        self.apply_native_wheel_modes_where(|dev| {
            dev.transport.is_some_and(|(vendor, product)| {
                previous.contains(vendor, product) != inversion.contains(vendor, product)
            })
        });
    }

    /// One method so the inventory fast path (same set, fresh online flags) can't
    /// update one view and forget the other — a waking device needs both its
    /// capture session and its DPI-cycle slot.
    pub(super) fn publish_device_runtime(&self) {
        self.publish_capture_plans();
        self.rebuild_dpi_cycles(self.current_key());
        self.publish_pointer_speeds(self.current_key());
        // Keyboard F-key bindings are global (not per-device). Published here so
        // `reload_config` (GUI commit) takes effect live, not only on agent restart.
        write_value(
            &self.shared.keyboard_bindings,
            self.config.keyboard.bindings.clone(),
            "keyboard_bindings",
        );
        publish_arc_if_changed(
            &self.publications.host_switch_links,
            host_switch_links(&self.config, &self.devices),
        );
        publish_arc_if_changed(&self.publications.keyboard_specs, self.keyboard_specs_for());
        publish_arc_if_changed(&self.publications.watched_lights, self.watched_lights());
        self.publish_lights();
        publish_arc_if_changed(
            &self.publications.key_display_specs,
            self.key_display_specs_for(),
        );
        self.publish_flow();
    }

    /// Both updates are no-ops when nothing changed.
    fn publish_flow(&self) {
        self.shared.flow.update_config(&self.config.flow);
        self.shared.flow.update_devices(
            self.devices
                .iter()
                .filter_map(Self::flow_inventory_device)
                .collect(),
        );
    }

    /// Keyed like [`Self::capture_identity`].
    fn flow_inventory_device(dev: &AgentDevice) -> Option<InventoryDevice> {
        Some(InventoryDevice {
            key: dev.physical_key()?,
            route: dev.route.clone(),
            serial: dev.serial.clone(),
            unit_id: dev.unit_id,
            kind: dev.kind,
            online: dev.online,
        })
    }

    pub(super) fn publish_capture_plans(&self) {
        publish_arc_if_changed(&self.publications.capture_plans, self.capture_publication());
    }

    /// Preserves a device's live cycle index across rebuilds whose presets did not
    /// change — a config reload must not snap DPI back to `preset[0]`.
    fn rebuild_dpi_cycles(&self, selected: Option<&str>) {
        let Ok(mut guard) = self.shared.dpi_cycle.write() else {
            warn!("dpi_cycle lock poisoned — rebuild skipped");
            return;
        };
        let mut by_key = std::collections::HashMap::new();
        for dev in self
            .devices
            .iter()
            .filter(|dev| dev.online && self.config.device_enabled(&dev.config_key))
        {
            let Some(route) = dev.route.clone() else {
                continue;
            };
            let mut presets = self.config.dpi_presets(&dev.config_key);
            if presets.is_empty()
                && let Some(layout) = GamingLayout::for_model_key(&dev.model_key)
            {
                presets = layout
                    .stock_dpi_presets
                    .iter()
                    .copied()
                    .map(Dpi::new)
                    .collect();
            }
            let committed = configured_dpi(&self.config, dev);
            let previous = guard
                .by_key
                .get(&dev.config_key)
                .filter(|state| state.committed == committed);
            let current = previous.map_or(committed, |state| state.current);
            let before_shift = guard
                .by_key
                .get(&dev.config_key)
                .map_or_else(Default::default, |state| state.before_shift.clone());
            let nearest = current.and_then(|dpi| crate::dpi::nearest_preset(&presets, dpi));
            let same_presets = previous.filter(|state| state.presets == presets);
            by_key.insert(
                dev.config_key.clone(),
                DpiCycleState {
                    index: same_presets.map_or_else(|| nearest.unwrap_or(0), |state| state.index),
                    capabilities: same_presets.and_then(|state| state.capabilities.clone()),
                    presets,
                    target: Some(route),
                    current,
                    committed,
                    before_shift,
                },
            );
        }
        guard.selected = selected.map(str::to_owned);
        guard.by_key = by_key;
    }

    fn publish_pointer_speeds(&self, selected: Option<&str>) {
        self.shared
            .pointer_speeds
            .publish(selected, self.speed_mice());
    }

    pub(super) fn speed_mice(&self) -> impl Iterator<Item = SpeedMouse> + '_ {
        self.devices
            .iter()
            .filter(|dev| dev.online && self.config.device_enabled(&dev.config_key))
            .filter_map(|dev| {
                Some(SpeedMouse {
                    key: dev.config_key.clone(),
                    route: dev.route.clone()?,
                    saved: saved_speed(&self.config, dev)?,
                })
            })
    }

    /// Raw-HID devices (e.g. Litra lights) speak no HID++, so they are excluded
    /// entirely: they get neither a plan nor a route.
    ///
    /// A `0x1b04` control has one owner per device. The keyboard session owns every
    /// control the keyboard spec names, so those are released from the keyboard's
    /// own plan here: a hand-edited `Back = …` on a K380 would otherwise have both
    /// sessions divert the multiplatform Back key (`0x00bd`, a
    /// [`BACK_CIDS`](openlogi_hid::reprog_controls::BACK_CIDS) member), each
    /// reading the other's diverted state back as "original".
    fn capture_publication(&self) -> CapturePublication {
        let keyboards = self.keyboard_specs_for();
        let mut plans = Vec::new();
        let mut routes = BTreeMap::new();
        // Raw-HID devices (Litra lights) speak no HID++: a capture session on
        // one ends at once and is re-armed forever (#2797).
        for dev in self.devices.iter().filter(|dev| is_hidpp_device(dev)) {
            let Some((physical_key, route)) = Self::capture_identity(dev) else {
                continue;
            };
            routes
                .entry(physical_key.clone())
                .or_insert_with(|| route.clone());
            if !self.config.device_enabled(&dev.config_key) {
                continue;
            }
            let rearm_generation = self.reapply.capture_generation(&route);
            let (app, pointer_target) = if dev.kind.is_keyboard_family() {
                (self.current_app.as_deref(), None)
            } else {
                self.mouse_context()
            };
            let layout = GamingLayout::for_model_key(&dev.model_key);
            let mut plan = plan_for_device(
                &self.config,
                PlanDevice {
                    physical_key,
                    config_key: &dev.config_key,
                    route,
                    layout,
                },
                app,
                rearm_generation,
                self.os_mouse_hook_available,
            );
            plan.dispatch.pointer =
                self.pointer_selection(Some(&dev.config_key), app, pointer_target);
            plan.dispatch.invert_wheel = wheel_inverted(&self.config, dev);
            plan.target.spec.divert_main_wheel =
                main_wheel_divert(&self.config, dev, self.os_mouse_hook_available);
            let mut plan = plan.with_onboard(&self.config, layout);
            let keyboard = keyboards
                .iter()
                .find(|keyboard| keyboard.route == plan.target.route);
            // A keyboard session diverts and hands back its keys while this
            // one arms. Whether there is one does not depend on the app in
            // front, so an app change never restarts capture through this.
            plan.target.spec.release_leaks = keyboard.is_none();
            if let Some(keyboard) = keyboard {
                plan.release_controls(&keyboard.wanted);
            }
            plans.push(plan);
        }
        CapturePublication::new(plans, routes)
    }

    pub(super) fn capture_identity(dev: &AgentDevice) -> Option<(PhysicalDeviceKey, DeviceRoute)> {
        if !dev.online {
            return None;
        }
        Some((dev.physical_key()?, dev.route.clone()?))
    }
}

/// Logs (not panics) on poison so a background thread that panicked while
/// holding the lock can't take the agent down — it just keeps the stale value
/// until the next successful rebuild.
pub(super) fn write_value<T>(lock: &RwLock<T>, value: T, name: &str) {
    match lock.write() {
        Ok(mut guard) => *guard = value,
        Err(e) => warn!(error = %e, lock = name, "lock poisoned — keeping stale value"),
    }
}

fn publish_arc_if_changed<T: PartialEq>(publication: &watch::Sender<Arc<T>>, value: T) {
    publication.send_if_modified(|current| {
        if current.as_ref() == &value {
            return false;
        }
        *current = Arc::new(value);
        true
    });
}
