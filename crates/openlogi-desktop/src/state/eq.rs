//! Headset 10-band playback EQ.
//!
//! Unlike every other headset control, the EQ's own device read never
//! reflects what was last written (confirmed by extensive hardware
//! probing — see `docs/HEADSET-CENTURION-FEATURES.md`), so OpenLogi treats
//! it as config-authoritative, the same way keyboard RGB lighting is:
//! [`AppState::eq`] reads straight from `config.toml`, synchronously, with
//! no agent round trip and no [`crate::state::load::Load`]. A commit
//! persists the curve and pushes it to the device best-effort; the agent
//! re-applies the saved curve again on every reconnect regardless of
//! whether this push landed. A headset with no persistent key has nothing
//! saved for the agent to replay, so this state resends the curve the
//! session chose for it each time it comes back online.

use std::collections::BTreeMap;

use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_core::hid::EqBands;
use tracing::debug;

use super::device_key::DeviceKey;
use super::devices::DeviceRecord;
use super::events::StateEvents;
use super::{AppState, StateEvent};

/// Whether `record`'s capabilities say its driver can take an EQ write.
fn has_eq(record: &DeviceRecord) -> bool {
    record
        .headset_capabilities
        .is_some_and(|capabilities| capabilities.eq)
}

impl AppState {
    /// Whether the active device has an EQ control.
    #[must_use]
    pub fn current_eq_supported(&self) -> bool {
        self.current_record().is_some_and(has_eq)
    }

    /// The EQ curve for the active device, or flat when none is stored / no
    /// device is selected. A non-persistent headset's curve is the one this
    /// session last pushed: it has no config entry, and reading flat would
    /// snap every slider back and send flat for the other bands on the next
    /// edit.
    #[must_use]
    pub fn eq(&self) -> EqBands {
        self.current_record()
            .and_then(|record| match record.persistent_config_key() {
                Some(key) => self.eq_for(key),
                None => self.transient_eq.get(&record.config_key).copied(),
            })
            .unwrap_or_default()
    }

    /// The stored EQ curve for `key`, or `None` when unset (or `key` is
    /// transient, which never persists).
    #[must_use]
    pub fn eq_for(&self, key: &str) -> Option<EqBands> {
        if PhysicalDeviceKey::is_transient(key)
            || self
                .devices
                .records
                .iter()
                .any(|record| record.config_key == key && !record.is_persistent())
        {
            return None;
        }
        self.config.eq(key)
    }

    /// Persist a new EQ curve for the active device and push it to the
    /// hardware (best-effort). No-op when no device is selected. An offline
    /// headset keeps its dongle's route, so only an addressable one is
    /// pushed; the curve reaches it on reconnect — from the agent's config
    /// for a persistent headset, from [`Self::eq_reconnected`] otherwise.
    pub fn commit_eq(&mut self, eq: EqBands) -> StateEvents {
        let events = self.for_current_device(StateEvent::EqChanged);
        let Some(record) = self.current_record() else {
            debug!("no active device — EQ change ignored");
            return events;
        };
        let key = record.persistent_config_key().map(str::to_string);
        let transient_key = record.config_key.clone();
        let target = record.addressable_route().cloned();
        if let Some(key) = key {
            self.config.edit(|config| config.set_eq(&key, eq));
            // Keep the agent's config copy fresh: it re-applies the saved
            // curve when the headset reconnects, and without the reload it
            // would replay whatever was saved the last time something
            // *else* reloaded.
            if !self.persist_and_reload("eq") {
                return events;
            }
        } else {
            debug!("transient device EQ applied without persistence");
            self.transient_eq.insert(transient_key, eq);
        }
        if let Some(route) = target {
            self.send_ipc(crate::services::ipc::SetEq { route, eq });
        }
        events
    }

    /// `key`'s headset came back online. A persistent headset's curve is the
    /// agent's to replay from `config.toml`; one without a persistent key has
    /// only the curve this session chose — perhaps while it was offline — so
    /// that curve is sent again here, as its EQ lives in the headset's RAM.
    pub(super) fn eq_reconnected(&mut self, key: &DeviceKey) {
        let Some(record) = self.devices.record(key) else {
            return;
        };
        if !has_eq(record) || record.is_persistent() {
            return;
        }
        let Some(&eq) = self.transient_eq.get(&record.config_key) else {
            return;
        };
        let Some(route) = record.addressable_route().cloned() else {
            return;
        };
        self.send_ipc(crate::services::ipc::SetEq { route, eq });
    }

    /// The user's saved EQ curves, by name. Global, not per-device: see
    /// [`openlogi_core::config::Config::custom_eq_presets`].
    #[must_use]
    pub fn custom_eq_presets(&self) -> &BTreeMap<String, EqBands> {
        self.config.custom_eq_presets()
    }

    /// Save `eq` as a named preset, persisting immediately. Replaces any
    /// existing preset of the same name.
    pub fn save_eq_preset(&mut self, name: String, eq: EqBands) -> StateEvents {
        self.config.edit(|config| config.save_eq_preset(name, eq));
        self.persist_and_reload("eq preset save");
        StateEvent::SettingsChanged.into()
    }

    /// Remove a saved preset, persisting immediately. No-op (including no
    /// write) when `name` was not saved.
    pub fn delete_eq_preset(&mut self, name: &str) -> StateEvents {
        let removed = self.config.edit(|config| config.delete_eq_preset(name));
        if removed {
            self.persist_and_reload("eq preset delete");
        }
        StateEvent::SettingsChanged.into()
    }
}
