//! Device list refresh, transient adoption, and selection.

use std::collections::{BTreeMap, HashSet};

use openlogi_core::config::{Config, DeviceIdentity, Leftover, LeftoverFold, LeftoverWinner};
use openlogi_core::device::{DeviceInventory, StandaloneDevice};
use openlogi_core::device_order::{DeviceStableId, PhysicalDeviceKey};
use openlogi_core::hid::{DIRECT_DEVICE_INDEX, DeviceRoute};
use tracing::{debug, warn};

use crate::services::assets::AssetResolver;
use crate::services::assets::sync::{AssetTarget, model_key};
use crate::services::ipc::{UnpairDevice, UnpairFailure, UnpairIntent};
use crate::state::devices::{
    DeviceRecord, adopt_transient_record, build_device_list, direct_key_prefix,
    fold_by_inventory_key, persisted_display_name, record_wire_pid, sort_device_list,
};

use super::device_key::DeviceKey;
use super::events::{RemovalOrigin, StateEvents};
use super::load::Load;
use super::{AppState, StateEvent};

impl AppState {
    /// Every known device model that can be resolved to an asset depot.
    ///
    /// This reads the UI's merged device list rather than only the latest live
    /// inventory, so a temporarily incomplete probe can still download art for
    /// a device restored from its persisted identity.
    pub(crate) fn asset_models(&self) -> Vec<AssetTarget> {
        let mut seen = HashSet::new();
        self.devices
            .records
            .iter()
            .filter_map(|record| {
                let target = record
                    .registry_model_id
                    .clone()
                    .map(|registry_model_id| AssetTarget::Standalone { registry_model_id })
                    .or_else(|| {
                        record.model_info.clone().map(|model| AssetTarget::Hidpp {
                            model,
                            codename: record.codename.clone(),
                        })
                    })?;
                seen.insert(model_key(&target)).then_some(target)
            })
            .collect()
    }
    /// Replace the merged device catalog from a fresh inventory snapshot,
    /// preserving the active device by `config_key` when possible. If
    /// the previously-selected device disappeared, the selection falls back
    /// to index 0. Reports [`StateEvent::InventoryChanged`] when anything
    /// actually changed.
    ///
    /// No-op (reporting nothing) when the rebuilt list equals the current one,
    /// so the caller skips the window refresh. The comparison is whole-record,
    /// which is what lets every input tier — the agent snapshot, the camera
    /// scan, and the asset cache — share one rebuild path without any of them
    /// needing to announce which fields it might have touched.
    pub fn refresh_inventories(
        &mut self,
        inventories: &[DeviceInventory],
        standalone: &[StandaloneDevice],
        resolver: &AssetResolver,
        cameras: &[openlogi_camera::Camera],
    ) -> StateEvents {
        let new_list = build_device_list(inventories, standalone, resolver, &self.config, cameras);
        // Adoption runs before anything else touches the config, and only for
        // a record the snapshot read online (`DeviceRecord::sighting_key`).
        // The agent never writes config, so the GUI is the only adopter.
        //
        // Ordering is load-bearing: `persist_identities` keys off each
        // record's `config_key`, so running it first would write a bare
        // canonical entry beside the un-folded legacy one — and a bare entry
        // is exactly what `Config::resolve_device_key` must not let out-rank
        // the legacy entry holding the user's settings.
        let adopted = self.config.edit(|config| adopt_and_fold(config, &new_list));
        // The fold moved those settings to the canonical key, so records built
        // a moment ago still name the key it consumed. Rebuild, or
        // `persist_identities` would resurrect the entry adoption just
        // retired.
        //
        // The rebuild only fixes `new_list`; `merge_inventory_snapshot` below
        // can still re-inject a grace-kept record naming the consumed key
        // from the previous list — even one still shown online. What keeps
        // that record from getting a bare entry written back under it is
        // that `persist_identities` writes only a record's `sighting_key`,
        // and a grace-kept `Presence` is never a sighting.
        let new_list = if adopted {
            build_device_list(inventories, standalone, resolver, &self.config, cameras)
        } else {
            new_list
        };
        let merged_list = self.merge_inventory_snapshot(new_list);
        // Capture any newly-probed identity before the unchanged-check can early
        // out: a device whose capabilities just resolved keeps the same
        // config_key + route, so that guard would otherwise skip the write.
        let identities_changed = self
            .config
            .edit(|config| persist_identities(config, &merged_list));
        if adopted {
            // One write covers both: a re-keyed entry needs the agent to
            // reload, and the identity update rides along with it. A failed
            // write rolls `self.config` back to the pre-fold, legacy-keyed
            // state (`persist_config`'s `restore_config_projections`), which
            // makes `merged_list` — built from the folded config — name a
            // `config_key` that no longer exists in `self.config`. Bail out
            // before it can be assigned to the record list: the list this
            // struct is still showing (built from the pre-fold config) is the
            // truthful one, and the next tick will retry the fold.
            if !self.persist_and_reload("adopt device route") {
                return StateEvents::none();
            }
        } else if identities_changed {
            self.persist_config("device identity");
        }
        // Whole-record equality, not a field allowlist. Most fields of a
        // `DeviceRecord` are rendered somewhere, so almost any of them
        // differing is a real change; an allowlist silently drops the fields
        // nobody thought to add — `battery` and the resolved `asset` were
        // both being swallowed here. Structural comparison also makes the
        // guard immune to new fields, which is what an allowlist can never
        // be. The one exception is a grace-kept card's miss count: nothing
        // renders it, but the next merge counts on from it, so it is kept
        // without reporting a change.
        let receiver_events = self.replace_receivers(inventories, &merged_list);
        if merged_list.len() == self.devices.records.len()
            && merged_list
                .iter()
                .zip(&self.devices.records)
                .all(|(new, old)| new.shows_as(old))
        {
            self.devices.records = merged_list;
            return receiver_events;
        }

        let previous_key = self.current_record().map(DeviceRecord::inventory_key);
        let new_index = previous_key
            .as_deref()
            .and_then(|k| merged_list.iter().position(|r| r.inventory_key() == k))
            .unwrap_or(0);
        let connected_keys = merged_list
            .iter()
            .map(|r| r.config_key.as_str())
            .collect::<Vec<_>>();
        debug!(
            count = merged_list.len(),
            ?connected_keys,
            "inventory refreshed"
        );

        // A device that came back on a different route must re-run its device
        // queries — their subscriptions targeted the now-dead route.
        let rerouted: Vec<DeviceKey> = merged_list
            .iter()
            .filter(|new| {
                self.devices
                    .records
                    .iter()
                    .any(|old| old.config_key == new.config_key && old.route != new.route)
            })
            .map(DeviceRecord::device_key)
            .collect();
        let settings_moved = settings_moved(&self.devices.records, &merged_list);
        let reconnected = reconnected(&self.devices.records, &merged_list);
        let disable_keys_invalidated: Vec<DeviceKey> = merged_list
            .iter()
            .filter(|new| {
                self.devices.records.iter().any(|old| {
                    old.config_key == new.config_key
                        && (old.route != new.route || old.is_online() != new.is_online())
                })
            })
            .map(DeviceRecord::device_key)
            .collect();

        self.devices.replace(merged_list, new_index);
        for key in &rerouted {
            self.pointer.reads.remove(key);
            if let Some(entry) = self.devices.sessions.get_mut(key) {
                entry.smartshift.reset();
            }
        }
        for key in &settings_moved {
            // The old readings stay on screen until the device answers.
            self.pointer.reads.revalidate_device_settings(key);
            self.disable_keys_reads.revalidate_device_settings(key);
        }
        for key in &reconnected {
            self.pointer_speed_reconnected(key);
            self.sidetone_reconnected(key);
            self.force_sensing_reconnected(key);
        }
        for key in &disable_keys_invalidated {
            self.invalidate_disable_keys(key);
        }
        let present: HashSet<_> = self
            .devices
            .records
            .iter()
            .map(|record| record.config_key.as_str())
            .collect();
        self.pointer
            .reads
            .retain_present(|key| present.contains(key));
        self.disable_keys_reads
            .retain_present(|key| present.contains(key));
        // The active device may have changed (selection fell back to index 0
        // when the previous one vanished); re-seed the displayed DPI so it
        // tracks the now-current device rather than the old one.
        self.pointer.dpi = self.dpi_for_current();
        self.refresh_binding_projections();
        // Display state only — the agent runs its own inventory watcher and
        // rebuilds the live binding/DPI maps itself.
        StateEvent::InventoryChanged.into()
    }

    /// A receiver's slots can change while every card stays the same — a
    /// receiver plugged in with nothing on it, or a leftover pairing already
    /// gone from the list — so they are stored and compared on their own.
    fn replace_receivers(
        &mut self,
        inventories: &[DeviceInventory],
        devices: &[DeviceRecord],
    ) -> StateEvents {
        let receivers = super::receivers::build_receivers(inventories, devices);
        let changed = receivers != self.receivers;
        self.receivers = receivers;
        if changed {
            StateEvent::InventoryChanged.into()
        } else {
            StateEvents::none()
        }
    }

    pub(crate) fn merge_inventory_snapshot(
        &mut self,
        new_list: Vec<DeviceRecord>,
    ) -> Vec<DeviceRecord> {
        let mut by_key = fold_by_inventory_key(new_list);
        let mut adopted = self.adopt_transient_records(&mut by_key);
        let mut merged = Vec::with_capacity(by_key.len().max(self.devices.records.len()));
        let folded_routes: Vec<DeviceRoute> = by_key
            .values()
            .flat_map(|record| record.stale_pairings.iter().cloned())
            .collect();

        for previous in &self.devices.records {
            let inv = previous.inventory_key();
            // Listed again: the snapshot's record replaces the previous one
            // whole, presence included, which ends any grace it was in.
            if let Some(record) = by_key.remove(&inv).or_else(|| adopted.remove(&inv)) {
                merged.push(record);
                continue;
            }

            // A slot the snapshot folded into another card as a leftover
            // pairing is not missing; grace-keeping it would bring back the
            // duplicate card the fold removed.
            if previous
                .route
                .as_ref()
                .is_some_and(|route| folded_routes.contains(route))
            {
                continue;
            }

            if let Some(kept) = previous.missed() {
                debug!(
                    key = %inv,
                    presence = ?kept.presence,
                    "keeping device through transient inventory miss"
                );
                merged.push(kept);
            }
        }

        merged.extend(by_key.into_values());
        // Adopted records whose known card was never in the previous list
        // (identity known only from config) still belong in the gallery.
        merged.extend(adopted.into_values());
        let live: HashSet<DeviceKey> = merged.iter().map(DeviceRecord::device_key).collect();
        self.devices.sessions.retain(|key, _| live.contains(key));
        // `merged` is `previous-order + newly-appeared`, so re-apply the
        // canonical route order or a new device would be stuck at the end of
        // the gallery permanently.
        sort_device_list(&mut merged);
        merged
    }
    /// Pair each transient direct record in the snapshot with the device it
    /// physically is. A transient key (`…:unit:00000000`) is a half-read probe
    /// of some existing device, not a new one (#482): when exactly one known
    /// card sharing its `direct:<vid>:<pid>` wire identity is not live online —
    /// so the half-read probe can only be that device — the transient record is
    /// folded into that card instead of surfacing beside it (or evicting it).
    /// With no such card the transient is dropped as probe noise when its wire
    /// product is already live online, and an ambiguous one (two known
    /// same-model cards absent) is left alone.
    ///
    /// The wire identity is compared through [`DeviceRecord::route_key`], not
    /// `config_key`: since Task 6 a persistent record's `config_key` may
    /// already be the device's own transport-free identity (`unit:…`) rather
    /// than a `direct:<vid>:<pid>:…` runtime key, so `direct_key_prefix` can
    /// no longer be relied on to parse it back out. The persisted link index
    /// backs an offline placeholder that has already been adopted once, but
    /// two same-model direct devices can only ever have *one* owner for a
    /// shared `direct:<vid>:<pid>` route (`Config::adopt_route` is
    /// exclusive), so the absent twin also needs a route-independent proof:
    /// [`record_wire_pid`] compares the HID++ model id the offline
    /// placeholder persisted against the one the half-read probe itself
    /// reports (`model_info` survives a half read even when the unit id
    /// does not).
    pub(crate) fn adopt_transient_records(
        &self,
        by_key: &mut BTreeMap<String, DeviceRecord>,
    ) -> BTreeMap<String, DeviceRecord> {
        let transient_keys: Vec<(String, Option<String>)> = by_key
            .values()
            .filter(|record| !record.is_persistent())
            .map(|record| (record.config_key.clone(), record_wire_pid(record)))
            .collect();
        let mut adopted = BTreeMap::new();
        for (key, transient_wire_pid) in transient_keys {
            let Some(prefix) = direct_key_prefix(&key) else {
                continue;
            };
            // A live record's own `route_key` proves wire compatibility
            // directly. An offline placeholder carries no live route, so
            // fall back first to its persisted link index (the route it was
            // last adopted on) and, failing that, to a wire-pid match
            // against the transient probe itself — the only proof available
            // for a same-model sibling that has never been adopted, since a
            // shared `direct:<vid>:<pid>` route can be indexed to at most one
            // device at a time.
            let same_wire = |record: &DeviceRecord| {
                record.is_persistent()
                    && (record.route_key == prefix
                        || self
                            .config
                            .devices
                            .get(record.config_key.as_str())
                            .is_some_and(|device| device.links.contains_key(prefix))
                        || transient_wire_pid.is_some()
                            && record_wire_pid(record) == transient_wire_pid)
            };
            // A live online sibling is accounted for and never a candidate,
            // but it must not discard the transient — the half-read probe may
            // be the *other* same-model device.
            let mut candidates: Vec<String> = by_key
                .iter()
                .filter(|(_, record)| same_wire(record) && !record.is_online())
                .map(|(k, _)| k.clone())
                .collect();
            for previous in &self.devices.records {
                if same_wire(previous)
                    && !by_key.contains_key(&previous.config_key)
                    && !candidates.contains(&previous.config_key)
                {
                    candidates.push(previous.config_key.clone());
                }
            }
            let [known_key] = candidates.as_slice() else {
                if candidates.is_empty()
                    && by_key
                        .iter()
                        .any(|(_, record)| same_wire(record) && record.is_online())
                {
                    by_key.remove(&key);
                }
                continue;
            };
            // Last tick's record carries the freshest identity; the offline
            // placeholder built from config is the fallback.
            let known = self
                .devices
                .records
                .iter()
                .find(|record| record.config_key == *known_key)
                .cloned()
                .or_else(|| by_key.get(known_key).cloned());
            let Some(known) = known else {
                continue;
            };
            let known_key = known_key.clone();
            by_key.remove(&known_key);
            if let Some(live) = by_key.remove(&key) {
                adopted.insert(known_key, adopt_transient_record(&known, live));
            }
        }
        adopted
    }
    /// Make the device at `idx` active. Out-of-range indices are silently
    /// ignored so callers can pass them straight through from UI events.
    /// Persists the new selection (by config key, not index — index isn't
    /// stable across restarts), reloads bindings for the new device, and
    /// pushes the new map into the hook-shared `Arc`. Reports
    /// [`StateEvent::DeviceSelected`] only when the selection changed.
    pub fn select_device(&mut self, idx: usize) -> StateEvents {
        if !self.devices.select(idx) {
            return StateEvents::none();
        }
        let selected = self.for_current_device(StateEvent::DeviceSelected);
        // A device left in `Failed` (transient read errors exhausted its retry
        // budget) gets one fresh attempt each time it is re-selected.
        if let Some(key) = self.current_record().map(DeviceRecord::device_key) {
            if matches!(self.pointer.reads.dpi_load(&key), Some(Load::Failed(_))) {
                self.pointer.reads.retry_dpi(&key);
            }
            if matches!(
                self.pointer.reads.smartshift_load(&key),
                Some(Load::Failed(_))
            ) {
                self.retry_smartshift(&key);
            }
            if matches!(self.disable_keys_reads.load(&key), Load::Failed(_)) {
                self.disable_keys_reads.retry(&key);
            }
        }
        // The pointer editor value follows the active device; adopt the newly
        // selected device's known DPI so the panel doesn't keep showing the
        // previous device's number until a fresh read lands.
        self.pointer.dpi = self.dpi_for_current();
        self.refresh_binding_projections();
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map(str::to_string)
        else {
            debug!("transient device selection not persisted");
            return selected;
        };
        self.config
            .edit(|config| config.set_selected_device(Some(key)));
        // The agent owns the hook + device I/O; have it switch devices too.
        self.persist_and_reload("selected device");
        selected
    }
}

impl super::AppState {
    /// Forget an offline device: drop its persisted identity, custom name,
    /// and per-device settings, and remove its placeholder card. Live devices
    /// are never offered this — the next inventory snapshot would simply
    /// re-register them. Reports [`StateEvent::InventoryChanged`] once the
    /// card is gone.
    ///
    /// A receiver keeps a device's pairing until it is told to drop it, and
    /// the next inventory would bring that card back (#1581), so a device on
    /// a receiver is unpaired first; [`Self::apply_device_unpaired`] finishes
    /// once the receiver has answered. A connected receiver lists every slot
    /// it pairs, so a card without a route is one whose receiver is absent:
    /// there is nothing to unpair, and once the receiver returns its slot
    /// shows again with a route to unpair through. The card's leftover slots
    /// ([`DeviceRecord::stale_pairings`]) are unpaired first, one at a time,
    /// so none of them returns as a card without its settings.
    pub(crate) fn forget_device(&mut self, record_key: &str) -> StateEvents {
        let Some(record) = self
            .devices
            .records
            .iter()
            .find(|record| record.record_key() == record_key)
        else {
            return StateEvents::none();
        };
        if record.is_online() {
            return StateEvents::none();
        }
        let config_key = record.persistent_config_key().map(str::to_string);
        let Some(route @ (DeviceRoute::Bolt { .. } | DeviceRoute::Unifying { .. })) =
            record.route.clone()
        else {
            return self.drop_device(record_key, config_key.as_deref());
        };
        let mut pending = record.stale_pairings.clone();
        pending.push(route);
        self.send_forget_unpair(record_key.to_string(), config_key, pending)
    }

    /// Ask the receiver to drop the first of `pending`, carrying the rest so
    /// [`Self::apply_unpaired`] can continue once it is gone.
    fn send_forget_unpair(
        &mut self,
        record_key: String,
        config_key: Option<String>,
        mut pending: Vec<DeviceRoute>,
    ) -> StateEvents {
        if pending.is_empty() {
            return StateEvents::none();
        }
        let route = pending.remove(0);
        let name = self.record_name(&record_key);
        if self.send_ipc(UnpairDevice {
            route,
            intent: UnpairIntent::Forget {
                record_key,
                config_key,
                pending,
            },
        }) {
            StateEvents::none()
        } else {
            StateEvent::DeviceRemovalFailed {
                name,
                failure: UnpairFailure::AgentUnreachable,
            }
            .into()
        }
    }

    /// The display name of `record_key`'s card, or the key itself once the
    /// card is gone.
    fn record_name(&self, record_key: &str) -> String {
        self.devices
            .records
            .iter()
            .find(|record| record.record_key() == record_key)
            .map_or_else(
                || record_key.to_string(),
                |record| record.display_name.clone(),
            )
    }

    /// Ask the receiver to drop every leftover slot folded into
    /// `record_key`'s card ([`DeviceRecord::stale_pairings`]). The device, its
    /// card, and its settings stay; once the receiver lets a slot go, the
    /// agent's next inventory stops listing it.
    pub(crate) fn remove_stale_pairings(&mut self, record_key: &str) -> StateEvents {
        let Some(record) = self
            .devices
            .records
            .iter()
            .find(|record| record.record_key() == record_key)
        else {
            return StateEvents::none();
        };
        let name = record.display_name.clone();
        let routes = record.stale_pairings.clone();
        for route in routes {
            let events = self.remove_stale_pairing(route, &name, RemovalOrigin::MainWindow);
            if !events.is_empty() {
                return events;
            }
        }
        StateEvents::none()
    }

    /// Ask the receiver to drop one leftover slot of the device named `name`
    /// — the Receivers page's per-slot action. Nothing local changes; the
    /// agent's next inventory stops listing the slot. `origin` names the
    /// window that asked, so its own failure dialog answers.
    pub(crate) fn remove_stale_pairing(
        &mut self,
        route: DeviceRoute,
        name: &str,
        origin: RemovalOrigin,
    ) -> StateEvents {
        let sent = self.send_ipc(UnpairDevice {
            route,
            intent: UnpairIntent::StalePairing {
                name: name.to_string(),
                origin,
            },
        });
        if sent {
            StateEvents::none()
        } else {
            StateEvent::StalePairingRemovalFailed {
                name: name.to_string(),
                failure: UnpairFailure::AgentUnreachable,
                origin,
            }
            .into()
        }
    }

    /// The receiver's answer to an [`UnpairDevice`], dispatched on what the
    /// removal was for.
    pub(crate) fn apply_unpaired(
        &mut self,
        route: &DeviceRoute,
        intent: UnpairIntent,
        result: Result<(), UnpairFailure>,
    ) -> StateEvents {
        match intent {
            UnpairIntent::Forget {
                record_key,
                config_key,
                pending,
            } if result.is_ok() && !pending.is_empty() => {
                self.send_forget_unpair(record_key, config_key, pending)
            }
            UnpairIntent::Forget {
                record_key,
                config_key,
                ..
            } => self.apply_device_unpaired(&record_key, route, config_key.as_deref(), result),
            UnpairIntent::StalePairing { name, origin } => match result {
                Ok(()) => StateEvents::none(),
                Err(failure) => StateEvent::StalePairingRemovalFailed {
                    name,
                    failure,
                    origin,
                }
                .into(),
            },
        }
    }

    /// The receiver's answer to [`Self::forget_device`]'s unpair. The
    /// inventory rescan the unpair triggers may already have dropped the
    /// card, so the settings go by `config_key` whether it is still shown or
    /// not — unless the device is online again through another route, in
    /// which case the card and settings are that pairing's now. Online
    /// through the `route` just unpaired can only be a sighting from before
    /// the unpair, so it does not count.
    pub(crate) fn apply_device_unpaired(
        &mut self,
        record_key: &str,
        route: &DeviceRoute,
        config_key: Option<&str>,
        result: Result<(), UnpairFailure>,
    ) -> StateEvents {
        match result {
            Ok(()) if self.device_is_back(record_key, route, config_key) => StateEvents::none(),
            Ok(()) => self.drop_device(record_key, config_key),
            Err(failure) => StateEvent::DeviceRemovalFailed {
                name: self.record_name(record_key),
                failure,
            }
            .into(),
        }
    }

    /// Whether the forgotten device is online again through a route other
    /// than `unpaired` — as its old card, or as a new card that owns the same
    /// settings.
    fn device_is_back(
        &self,
        record_key: &str,
        unpaired: &DeviceRoute,
        config_key: Option<&str>,
    ) -> bool {
        self.devices.records.iter().any(|record| {
            record.is_online()
                && record.addressable_route() != Some(unpaired)
                && (record.record_key() == record_key
                    || config_key.is_some_and(|key| record.persistent_config_key() == Some(key)))
        })
    }

    /// Drop `config_key`'s settings, then the card. Dropping the config entry
    /// *is* the deletion, so the card only follows once the write lands. A
    /// failed save restores the persisted revision, so returning early keeps
    /// memory, disk, and the gallery in agreement: the device honestly stays
    /// instead of vanishing until the next inventory refresh resurrects it.
    fn drop_device(&mut self, record_key: &str, config_key: Option<&str>) -> StateEvents {
        if let Some(config_key) = config_key {
            self.config.edit(|config| config.remove_device(config_key));
            if !self.persist_and_reload("device removed") {
                return StateEvents::none();
            }
        }
        let Some(index) = self
            .devices
            .records
            .iter()
            .position(|record| record.record_key() == record_key)
        else {
            return StateEvents::none();
        };
        let device_key = self.devices.records[index].device_key();
        let mut records = self.devices.records.clone();
        records.remove(index);
        let selected = match self.devices.selected_index() {
            Some(selected) if selected > index => selected - 1,
            Some(selected) if selected == index => 0,
            Some(selected) => selected,
            None => 0,
        };
        self.devices.replace(records, selected);
        self.devices.sessions.remove(&device_key);
        self.pointer.reads.remove(&device_key);
        self.disable_keys_reads.forget(&device_key);
        StateEvent::InventoryChanged.into()
    }
}

pub(super) fn persist_identities(config: &mut Config, list: &[DeviceRecord]) -> bool {
    let mut changed = false;
    for record in list {
        let Some(config_key) = record.sighting_key() else {
            continue;
        };
        let capabilities = record.capabilities.unwrap_or_default();
        if record.light_capabilities.is_none() && record.capabilities.is_none() {
            continue;
        }
        // This runs before the asset resolver has necessarily filled
        // `record.asset`; `model_name` is then the firmware codename, not the
        // product name. Keep the name a previous pass persisted so a slow or
        // offline asset catalog cannot downgrade the device (and the card or
        // tray that read the same config) back to that codename.
        let persisted_name =
            persisted_display_name(config, config_key, record.canonical_key.as_deref());
        let display_name = if record.asset.is_some() && !record.model_name.trim().is_empty() {
            record.model_name.clone()
        } else {
            persisted_name.unwrap_or_else(|| record.model_name.clone())
        };
        let identity = DeviceIdentity {
            display_name,
            kind: record.kind,
            capabilities,
            light_capabilities: record.light_capabilities,
            model_info: record.model_info.clone(),
            codename: record.codename.clone(),
            driver_id: record.driver_id.clone(),
            registry_model_id: record.registry_model_id.clone(),
        }
        .without_unit_identifiers();
        if config.device_identity(config_key) != Some(&identity) {
            config.set_device_identity(config_key, identity);
            changed = true;
        }
    }
    changed
}

/// Fold the route of every record the snapshot read online under a
/// persistent key ([`DeviceRecord::sighting_key`]) into its canonical config
/// entry, so a device reached both ways in one snapshot resolves to the one
/// entry its settings actually live under.
///
/// A route two online records share cannot be attributed to either one —
/// `route_key` for a Direct route strips the device's own identity, so two
/// same-model direct devices seen online in the same snapshot report the
/// *same* route key. `Config::adopt_route` is exclusive per route, so
/// adopting it for one twin only gets it stolen back by the other on the
/// very next tick — a persist-and-reload storm that also churns the loser's
/// `LinkConfig` (including any per-link overrides) on every refresh. Such a
/// route is therefore skipped entirely; the route-derived key each twin
/// already falls back to is the correct answer when nothing can tell them
/// apart by route alone. Returns whether any entry changed.
///
/// The fold target is the record's *canonical* key, never its `config_key`:
/// those differ precisely in the case adoption exists to resolve — settings
/// still under a pre-schema-5 route key — so folding onto `config_key` would
/// fold the legacy entry onto itself and the branch would never converge.
pub(super) fn adopt_routes(config: &mut Config, list: &[DeviceRecord]) -> bool {
    let mut route_counts: BTreeMap<&str, usize> = BTreeMap::new();
    let sightings = || list.iter().filter(|record| record.sighting_key().is_some());
    for record in sightings() {
        *route_counts.entry(record.route_key.as_str()).or_insert(0) += 1;
    }
    let mut adopted = false;
    for record in sightings() {
        if route_counts
            .get(record.route_key.as_str())
            .is_some_and(|&count| count > 1)
        {
            continue;
        }
        let canonical = record
            .canonical_key
            .as_deref()
            .unwrap_or(&record.config_key);
        let Some(key) = PhysicalDeviceKey::parse(canonical) else {
            continue;
        };
        adopted |= config.adopt_route(&key, &record.route_key, record.capabilities);
    }
    adopted
}

/// Adopt each online route, then fold the leftovers those routes left behind.
///
/// Adoption runs first so a legacy entry is already on its canonical key when
/// the leftover fold looks for its siblings, and takes the route from the
/// leftovers without losing what they set on it. Returns whether either changed the
/// config, which is what tells the caller to rebuild and persist.
pub(super) fn adopt_and_fold(config: &mut Config, list: &[DeviceRecord]) -> bool {
    let adopted = adopt_routes(config, list);
    fold_leftovers(config, list) | adopted
}

/// Fold the `unit:` leftovers of each online classic-Bluetooth keyboard into
/// its canonical `serial:` entry. See [`Config::fold_leftovers`].
///
/// The twin rule is the one [`adopt_routes`] uses: a route two online records
/// share is skipped, so two same-model keyboards never fold into each other. A
/// fold that has to keep a leftover is logged at debug level, since it would
/// repeat on every refresh until the user resolves it.
fn fold_leftovers(config: &mut Config, list: &[DeviceRecord]) -> bool {
    let mut folded = false;
    for record in list.iter().filter(|record| record.sighting_key().is_some()) {
        let Some((stable, canonical)) = leftover_target(record, list) else {
            continue;
        };
        let (absorbed, kept) = match config.fold_leftovers(&stable, &canonical) {
            LeftoverFold::NoLeftovers => continue,
            LeftoverFold::Absorbed { keys } => (keys, Vec::new()),
            LeftoverFold::Ambiguous { absorbed, kept } => (absorbed, kept),
        };
        folded |= !absorbed.is_empty();
        if !kept.is_empty() {
            let kept: Vec<&str> = kept.iter().map(|copy| copy.key.as_str()).collect();
            debug!(
                canonical = canonical.as_str(),
                ?kept,
                "leftover entries kept: another serial entry of this model exists, or their settings differ"
            );
        }
    }
    folded
}

/// The keyboard a leftover fold and the copies dialog work on, as its route
/// identity and its `serial:` key. `None` unless `record` is listed online, is
/// a classic-Bluetooth keyboard with a `serial:` key, and is the only online
/// record on its route: two records sharing a route cannot be told apart.
pub(crate) fn leftover_target(
    record: &DeviceRecord,
    list: &[DeviceRecord],
) -> Option<(DeviceStableId, PhysicalDeviceKey)> {
    record.sighting_key()?;
    if !record
        .model_info
        .as_ref()?
        .transports
        .is_classic_bluetooth_only()
    {
        return None;
    }
    let canonical = record
        .canonical_key
        .as_deref()
        .and_then(PhysicalDeviceKey::parse)
        .filter(|key| key.as_str().starts_with("serial:"))?;
    let on_route = list
        .iter()
        .filter(|other| other.sighting_key().is_some() && other.route_key == record.route_key)
        .count();
    if on_route > 1 {
        return None;
    }
    let stable = DeviceStableId::from_parts(
        record.route.as_ref(),
        DIRECT_DEVICE_INDEX,
        record.serial_number.as_deref(),
        record.unit_id,
    );
    Some((stable, canonical))
}

impl AppState {
    /// The copies of the keyboard `key` names that still hold settings, for the
    /// merge dialog. Empty unless [`leftover_target`] names the keyboard.
    pub fn device_leftovers(&self, key: &DeviceKey) -> Vec<Leftover> {
        self.devices
            .records
            .iter()
            .find(|record| record.device_key() == *key)
            .and_then(|record| leftover_target(record, &self.devices.records))
            .map_or_else(Vec::new, |(stable, canonical)| {
                self.config.settled_leftovers(&stable, &canonical)
            })
    }

    /// Merge the copies of the keyboard `key` names into its `serial:` entry,
    /// with `winner` deciding every conflict, and persist the result. A `key`
    /// that no longer names such a keyboard, or a `winner` that is not one of
    /// its copies, changes nothing.
    pub fn commit_merge_leftovers(
        &mut self,
        key: &DeviceKey,
        winner: &LeftoverWinner,
    ) -> StateEvents {
        let Some(record) = self
            .devices
            .records
            .iter()
            .find(|record| record.device_key() == *key)
        else {
            return StateEvents::none();
        };
        let Some((stable, canonical)) = leftover_target(record, &self.devices.records) else {
            return StateEvents::none();
        };
        // The survivor's own route and Fn-lock control, as they are before the
        // merge: the merged setting is written to that keyboard, not to the
        // selected one.
        let writable_route = record.addressable_route().cloned();
        let fn_lock_capable = record
            .capabilities
            .is_some_and(|capabilities| capabilities.fn_lock);
        let previous_fn_lock = self.config.fn_lock(canonical.as_str());
        let previous_disabled_keys = self.config.disabled_keys(canonical.as_str()).cloned();
        let merged = self
            .config
            .edit(|config| config.merge_leftovers(&stable, &canonical, winner));
        let removed = match merged {
            Ok(removed) if removed.is_empty() => return StateEvents::none(),
            Ok(removed) => removed,
            Err(error) => {
                warn!(
                    key = key.as_str(),
                    ?error,
                    "merge refused: not a copy of this keyboard"
                );
                return StateEvents::none();
            }
        };
        let merged_fn_lock = self
            .config
            .fn_lock(canonical.as_str())
            .filter(|fn_lock| Some(*fn_lock) != previous_fn_lock);
        let disabled_keys_changed =
            self.config.disabled_keys(canonical.as_str()) != previous_disabled_keys.as_ref();
        let mut events = StateEvents::from(StateEvent::DeviceConfigChanged(key.clone()));
        // A changed Disable Keys policy is written in the background by the
        // agent, so the reading is re-requested only after the agent
        // acknowledges the adopted file, the same fence as an external edit.
        let saved = if !disabled_keys_changed {
            self.persist_and_reload("merge device copies")
        } else if self.persist_config("merge device copies") {
            events = events.and(self.reconcile_saved_config());
            true
        } else {
            false
        };
        if !saved {
            return events;
        }
        self.drop_merged_copy_cards(&removed);
        self.refresh_display_names(|record_key| record_key == canonical.as_str());
        self.restore_config_projections();
        if let Some(fn_lock) = merged_fn_lock
            && fn_lock_capable
            && let Some(route) = writable_route
        {
            self.show_and_write_fn_lock(key, route, fn_lock);
            events = events.and(StateEvent::FnLockChanged(key.clone()));
        }
        events.and(StateEvent::InventoryChanged)
    }

    /// Remove the cards of the copies `removed` names: their config entries
    /// are gone, so the cards must not stay as offline devices that could
    /// write settings back under a removed key.
    fn drop_merged_copy_cards(&mut self, removed: &[String]) {
        let selected = self
            .devices
            .selected_index()
            .and_then(|index| self.devices.records.get(index))
            .map(DeviceRecord::device_key);
        let mut records = self.devices.records.clone();
        let mut gone = Vec::new();
        records.retain(|record| {
            let merged = record
                .persistent_config_key()
                .is_some_and(|key| removed.iter().any(|removed| removed == key));
            if merged {
                gone.push(record.device_key());
            }
            !merged
        });
        let selected = selected
            .and_then(|key| records.iter().position(|record| record.device_key() == key))
            .unwrap_or(0);
        self.devices.replace(records, selected);
        for device_key in &gone {
            self.devices.sessions.remove(device_key);
            self.pointer.reads.remove(device_key);
            self.disable_keys_reads.forget(device_key);
        }
    }
}

/// The devices in `new` that changed a setting themselves since `old` — Fn
/// lock toggled on the keyboard, a DPI button — and whose readings must be
/// re-read. Only a record still on its route qualifies: a revision is
/// counted per channel, and a device that moved has its reads dropped
/// instead.
pub(super) fn settings_moved(old: &[DeviceRecord], new: &[DeviceRecord]) -> Vec<DeviceKey> {
    new.iter()
        .filter(|new| {
            old.iter().any(|old| {
                old.config_key == new.config_key
                    && old.route == new.route
                    && old.settings_revision != new.settings_revision
            })
        })
        .map(DeviceRecord::device_key)
        .collect()
}

/// The devices in `new` that came back online since `old`: offline before,
/// or online on another route. The agent writes their saved settings again
/// when they connect.
pub(super) fn reconnected(old: &[DeviceRecord], new: &[DeviceRecord]) -> Vec<DeviceKey> {
    new.iter()
        .filter(|new| {
            new.is_online()
                && old.iter().any(|old| {
                    old.config_key == new.config_key && (!old.is_online() || old.route != new.route)
                })
        })
        .map(DeviceRecord::device_key)
        .collect()
}
