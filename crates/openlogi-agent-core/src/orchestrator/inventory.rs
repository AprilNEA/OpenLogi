//! Applying an inventory snapshot, and publishing the devices it holds.

use std::borrow::Cow;

use openlogi_core::device::{DeviceInventory, StandaloneDevice, prettify_codename};
use openlogi_hid::DeviceRoute;
use openlogi_ipc::{InventoryHealth, NoticeKind};
use tracing::info;

use super::devices::{
    build_devices, os_layout_appeared, pick_current, same_device_lifecycle, settings_moved,
};
use super::{AgentDevice, Orchestrator};

/// What the last enumeration found, and what clients must read again.
///
/// Kept so the IPC server can answer the GUI's `inventory()` polls without
/// re-enumerating (the agent owns all device I/O).
#[derive(Default)]
pub(super) struct Inventory {
    state: InventoryState,
    /// Added to the published
    /// [`PairedDevice::settings_revision`](openlogi_core::device::PairedDevice::settings_revision).
    /// Disable Keys recovery and backlight writes can change the keyboard, and a
    /// DPI action the mouse, without a firmware broadcast, so clients need this
    /// move to read again.
    settings_epochs: Vec<(DeviceRoute, u64)>,
}

/// Keeps "nothing checked yet" and "enumeration broken" distinct from "checked
/// and empty" so the GUI can tell them apart.
#[derive(Default)]
enum InventoryState {
    #[default]
    Pending,
    /// Empty means "checked, no devices".
    Ready {
        inventories: Vec<DeviceInventory>,
        standalone: Vec<StandaloneDevice>,
        /// Travels with the device set so no observation pairs a fresh set with a stale
        /// flag.
        hid_open_failures: bool,
    },
    /// Enumeration has never succeeded (broken HID backend / dead watcher).
    Unavailable,
}

impl Inventory {
    pub(super) fn bump_settings_epoch(&mut self, route: &DeviceRoute) {
        match self
            .settings_epochs
            .iter_mut()
            .find(|(known, _)| known == route)
        {
            Some((_, epoch)) => *epoch = epoch.wrapping_add(1),
            None => self.settings_epochs.push((route.clone(), 1)),
        }
    }

    /// Agent decisions keep the raw snapshot, whose revision only a device report
    /// moves.
    fn published<'a>(&self, inventories: &'a [DeviceInventory]) -> Cow<'a, [DeviceInventory]> {
        let epochs = &self.settings_epochs;
        if epochs.is_empty() {
            return Cow::Borrowed(inventories);
        }
        Cow::Owned(
            inventories
                .iter()
                .map(|inventory| {
                    let mut published = inventory.clone();
                    for paired in &mut published.paired {
                        let epoch =
                            DeviceRoute::for_slot(inventory, paired.slot).and_then(|route| {
                                epochs
                                    .iter()
                                    .find(|(known, _)| *known == route)
                                    .map(|(_, epoch)| *epoch)
                            });
                        if let Some(epoch) = epoch {
                            paired.settings_revision = paired.settings_revision.wrapping_add(epoch);
                        }
                    }
                    published
                })
                .collect(),
        )
    }
}

impl Orchestrator {
    /// Goes through the normal inventory lifecycle without waiting for other slot
    /// probes.
    pub fn apply_confirmed_links(&mut self) {
        let InventoryState::Ready {
            inventories,
            standalone,
            hid_open_failures,
        } = &self.inventory.state
        else {
            return;
        };
        self.refresh_inventory(
            &inventories.clone(),
            &standalone.clone(),
            *hid_open_failures,
        );
    }

    /// Always refreshes the snapshot the IPC `inventory()` poll serves (battery /
    /// online state changes without altering the device *set*), but only re-picks
    /// the selection and rebuilds the shared maps when the device set or runtime
    /// selection changed — `rebuild()` is driven by `config_key` + route and resets
    /// the live DPI-cycle index, so running it on every steady reconciliation would
    /// snap DPI back to `preset[0]` (and burn three `RwLock` writes) for nothing.
    pub fn refresh_inventory(
        &mut self,
        inventories: &[DeviceInventory],
        standalone: &[StandaloneDevice],
        hid_open_failures: bool,
    ) {
        self.refresh_inventory_inner(inventories, standalone, hid_open_failures, false);
    }

    /// Only this path consumes one bounded confirmation attempt; ordinary HID and
    /// hotplug snapshots may arrive much sooner and must not exhaust the retry run
    /// while a device's feature path is still booting.
    pub fn refresh_inventory_for_settings_confirmation(
        &mut self,
        inventories: &[DeviceInventory],
        standalone: &[StandaloneDevice],
        hid_open_failures: bool,
    ) {
        self.refresh_inventory_inner(inventories, standalone, hid_open_failures, true);
    }

    fn refresh_inventory_inner(
        &mut self,
        inventories: &[DeviceInventory],
        standalone: &[StandaloneDevice],
        hid_open_failures: bool,
        confirm_reapply: bool,
    ) {
        // A finished scan may have queued its snapshot just before a radio
        // transition. Read the newest confirmed state before rebuilding maps.
        let mut merged = inventories.to_vec();
        let returned = self.shared.channel_registry.reconcile_links(&mut merged);
        // The physical link went down and came back, even when coalesced
        // inventory events left the previous published row online. Supply
        // that fact to the normal reconnect planner and capture rearming.
        for previous in &mut self.devices {
            if returned.iter().any(|(route, unit)| {
                previous.route.as_ref() == Some(route) && previous.unit_id == *unit
            }) {
                previous.online = false;
            }
        }
        let devices = build_devices(&self.config, &merged, standalone);
        // Even an empty snapshot is a *completed* enumeration — the watcher
        // skips failed ticks — so the device set is now known either way (and
        // a recovered backend upgrades `Unavailable` back to live data).
        self.inventory.state = InventoryState::Ready {
            inventories: merged,
            standalone: standalone.to_vec(),
            hid_open_failures,
        };
        self.publish_inventory();
        // Retire departing routes before forgetting them. Offline routes that
        // remain in inventory still observe config changes without doing I/O.
        for old in &self.devices {
            if let Some(route) = &old.route
                && !devices.iter().any(|dev| same_device_lifecycle(old, dev))
            {
                self.shared.write_orders.disabled_keys.retire(route);
            }
        }
        self.reapply
            .carry_disabled_keys_recovery(&self.devices, &devices);
        for dev in &devices {
            self.sync_disabled_keys_policy(dev);
        }
        self.announce_low_batteries(&devices);
        // Before any cookie plan below: a keyboard that goes to sleep or
        // leaves later keeps its byte for the clears and links that name it.
        self.follower_cookies().remember_leads(&devices);
        // Volatile settings (lighting colour, sensor DPI, SmartShift, native
        // wheel mode) live in device RAM and reset on a power cycle. Every
        // reconnect shape re-applies the persisted values (#189): a first
        // sighting, a replug (new route), a wake from device sleep
        // (offline→online), or — via the forced budget — a system wake, a
        // device's own `0x1d4b` reconnect broadcast, or a channel the
        // enumerator replaced after retiring it, where none of those
        // transitions are observable.
        let forced = self.reapply.take_forced();
        let next_current = pick_current(&devices, self.config.selected_device());
        self.reapply.capture_generations.refresh(
            &self.devices,
            &devices,
            forced.rearms_every_capture(),
        );
        self.reapply
            .panel_generations
            .refresh(&self.devices, &devices, forced.budget().is_some());
        // Manual cancellation can happen long after the boot/reconnect ladder
        // drained. Its owner requests only a Disable Keys recovery, and does
        // not consume a request while a successor still owns the setting.
        for dev in &devices {
            if dev.online
                && let Some(route) = &dev.route
                && self
                    .shared
                    .write_orders
                    .disabled_keys
                    .schedule_recovery(route)
            {
                self.reapply.start_disabled_keys_recovery(dev);
            }
        }
        let targets = self
            .reapply
            .plan(&self.devices, &devices, forced, confirm_reapply);
        // A keyboard switched to another platform on the device (a platform
        // key combination) is put back, as Logi Options+ does on its
        // platform-change report. So is one whose `0x4531` support shows up
        // only after it came online. A reapply below already covers both.
        let mut layout_checks = settings_moved(&self.devices, &devices);
        layout_checks.extend(os_layout_appeared(&self.devices, &devices));
        layout_checks.sort_unstable();
        layout_checks.dedup();
        for idx in layout_checks {
            if !targets.volatile.contains(&idx) {
                self.keep_os_layout(&devices[idx]);
            }
        }
        for &idx in &targets.volatile {
            self.reapply_volatile_settings(&devices[idx], &devices);
        }
        self.drive_disabled_keys_recovery(&devices, &targets);
        let changed = next_current != self.current
            || devices.len() != self.devices.len()
            || devices.iter().zip(&self.devices).any(|(a, b)| {
                a.config_key != b.config_key
                    || a.route != b.route
                    || a.capabilities != b.capabilities
                    || a.light_capabilities != b.light_capabilities
            });
        if !changed {
            // Same set, routes, and runtime selection — but keep the fresh
            // `online` flags, or a device that woke this tick would read as a
            // transition forever. The runtime views key on `online`, so
            // republish them even here or a woken device would get neither its
            // capture session nor its DPI-cycle slot. A rearm generation bump
            // also lands through this republish.
            self.devices = devices;
            self.publish_device_runtime();
            return;
        }
        self.devices = devices;
        self.current = next_current;
        self.rebuild();
    }

    /// An offline device's reading is only its last known one, and says nothing
    /// new.
    fn announce_low_batteries(&mut self, devices: &[AgentDevice]) {
        for device in devices.iter().filter(|device| device.online) {
            let Some(battery) = device.battery.as_ref() else {
                continue;
            };
            if !self.low_battery.take_reading(
                &self.config.app_settings,
                &device.config_key,
                battery,
            ) {
                continue;
            }
            // The same precedence the tray and the GUI use.
            let name = self
                .config
                .device_custom_name(&device.config_key)
                .map(str::to_owned)
                .or_else(|| {
                    self.config
                        .device_identity(&device.config_key)
                        .map(|identity| identity.display_name.trim().to_owned())
                        .filter(|name| !name.is_empty())
                })
                .or_else(|| device.codename.as_deref().map(prettify_codename));
            info!(device = %device.config_key, ?battery, "announcing a low battery");
            self.observable.notices().post(
                NoticeKind::LowBattery {
                    name,
                    kind: device.kind,
                    battery: battery.clone(),
                },
                self.config.app_settings.language.clone(),
            );
        }
    }

    /// Empty until the first enumeration completes — pair it with
    /// [`Self::inventory_health`] to tell "unknown" from "none".
    #[must_use]
    pub fn inventory(&self) -> Vec<DeviceInventory> {
        match &self.inventory.state {
            InventoryState::Ready { inventories, .. } => inventories.clone(),
            InventoryState::Pending | InventoryState::Unavailable => Vec::new(),
        }
    }

    /// The latest standalone raw-HID inventory snapshot.
    #[must_use]
    pub fn standalone(&self) -> Vec<StandaloneDevice> {
        match &self.inventory.state {
            InventoryState::Ready { standalone, .. } => standalone.clone(),
            InventoryState::Pending | InventoryState::Unavailable => Vec::new(),
        }
    }

    /// Where enumeration stands, as the IPC `AgentStatus` reports it.
    #[must_use]
    pub fn inventory_health(&self) -> InventoryHealth {
        match self.inventory.state {
            InventoryState::Pending => InventoryHealth::Scanning,
            InventoryState::Ready { .. } => InventoryHealth::Ready,
            InventoryState::Unavailable => InventoryHealth::Unavailable,
        }
    }

    /// An error can follow a successful device write, so this announces
    /// invalidation, not success or a returned value. A disappeared route
    /// stays absent; a replacement route can only publish its own fresh read.
    /// This does not rescan inventory or re-apply persisted settings.
    pub fn announce_settings_changed(&mut self, route: &DeviceRoute) {
        let InventoryState::Ready { inventories, .. } = &self.inventory.state else {
            return;
        };
        if inventories.iter().any(|inventory| {
            inventory.paired.iter().any(|device| {
                device.online
                    && DeviceRoute::for_slot(inventory, device.slot).as_ref() == Some(route)
            })
        }) {
            self.inventory.bump_settings_epoch(route);
            self.publish_inventory();
        }
    }

    /// Reads the one field that holds these facts so this can never disagree with
    /// the `inventory` / `standalone` / `inventory_health` accessors.
    pub(super) fn publish_inventory(&self) {
        let health = self.inventory_health();
        match &self.inventory.state {
            InventoryState::Ready {
                inventories,
                standalone,
                hid_open_failures,
            } => {
                let inventories = self.inventory.published(inventories);
                self.observable
                    .set_inventory(health, &inventories, standalone, *hid_open_failures);
            }
            InventoryState::Pending | InventoryState::Unavailable => {
                self.observable.set_inventory(health, &[], &[], false);
            }
        }
    }

    /// Downgrades only the pending state: once a snapshot exists the last good
    /// device set stays authoritative — the same policy as the watcher skipping
    /// failed mid-session ticks.
    pub fn mark_inventory_unavailable(&mut self) {
        if matches!(self.inventory.state, InventoryState::Pending) {
            self.inventory.state = InventoryState::Unavailable;
            self.publish_inventory();
        }
    }
}
