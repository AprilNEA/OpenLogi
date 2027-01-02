//! A headset's eco mode, which G HUB shows as battery protection.
//!
//! The headset stores the switch itself, so nothing is persisted here. The
//! reading is the swr-backed device query the device-read service owns.
//! Flipping the switch writes the headset, which restarts; the state it
//! accepted shows until the headset is back and is read again. A refusal
//! reads it again, so the switch returns to the headset's own state.

use openlogi_core::hid::{DeviceRoute, WriteError};
use tracing::{debug, warn};

use super::device_key::DeviceKey;
use super::devices::DeviceRecord;
use super::events::StateEvents;
use super::load::{EcoMode, EcoModeLoad};
use super::{AppState, StateEvent};

impl AppState {
    /// Whether the active device is a headset with HID++ `0x0618`.
    #[must_use]
    pub fn current_eco_mode_supported(&self) -> bool {
        self.current_record().is_some_and(has_eco_mode)
    }

    /// The route to switch the active headset's eco mode on, or `None`
    /// when it has no `0x0618` or is offline.
    #[must_use]
    pub fn current_eco_mode_route(&self) -> Option<&DeviceRoute> {
        let record = self
            .current_record()
            .filter(|record| record.is_online() && has_eco_mode(record))?;
        record.route.as_ref()
    }

    /// What is known of whether the active headset's eco mode is on.
    #[must_use]
    pub fn current_eco_mode_load(&self) -> EcoModeLoad {
        self.current_record()
            .and_then(|record| self.pointer.reads.load(&record.device_key()))
            .cloned()
            .unwrap_or_default()
    }

    /// Switch the active headset's eco mode. The switch shows at once; the
    /// headset's answer arrives as [`Self::apply_eco_mode_written`].
    /// No-op without an online headset.
    pub fn commit_eco_mode(&mut self, enabled: bool) -> StateEvents {
        let events = self.for_current_device(StateEvent::EcoModeChanged);
        let Some(route) = self.current_eco_mode_route().cloned() else {
            return events;
        };
        let Some(key) = self.current_record().map(DeviceRecord::device_key) else {
            return events;
        };
        self.pointer.reads.set_ready(&key, EcoMode(enabled));
        let write = self.pointer.next_audio_write;
        self.pointer.next_audio_write = write.saturating_add(1);
        self.pointer
            .pending_eco_mode_writes
            .insert(key.clone(), write);
        self.send_ipc(crate::services::ipc::SetEcoMode {
            route,
            enabled,
            key,
            write,
        });
        events
    }

    /// The headset's answer to eco-mode write `write`: show the state it
    /// accepted, or read it again when the write did not land. An answer to
    /// a write a newer one replaced changes nothing; the newer answer will.
    pub fn apply_eco_mode_written(
        &mut self,
        key: &DeviceKey,
        write: u64,
        result: Result<bool, WriteError>,
    ) -> StateEvents {
        if self.pointer.pending_eco_mode_writes.get(key) != Some(&write) {
            debug!(key = %key, write, "answer to a replaced eco-mode write ignored");
            return StateEvents::none();
        }
        self.pointer.pending_eco_mode_writes.remove(key);
        match result {
            Ok(enabled) => self.pointer.reads.set_ready(key, EcoMode(enabled)),
            Err(error) => {
                warn!(%error, key = %key, "eco-mode write did not land — re-reading the headset");
                self.pointer.reads.refresh::<EcoMode>(key);
            }
        }
        StateEvent::EcoModeChanged(key.clone()).into()
    }

    /// Re-run `key`'s exhausted eco-mode read.
    pub(crate) fn retry_eco_mode_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.pointer.reads.retry::<EcoMode>(key);
        StateEvent::EcoModeChanged(key.clone()).into()
    }

    pub(super) fn load_current_eco_mode(&mut self, cx: &mut gpui::Context<Self>) {
        let Some((key, route)) = self
            .current_record()
            .filter(|record| has_eco_mode(record))
            .and_then(|record| Some((record.device_key(), record.route.clone()?)))
        else {
            return;
        };
        debug!(key = %key, "reading the headset's eco mode");
        self.pointer
            .reads
            .ensure::<EcoMode>(key, route, self.ipc_sender(), cx);
    }
}

fn has_eco_mode(record: &DeviceRecord) -> bool {
    record
        .capabilities
        .is_some_and(|capabilities| capabilities.eco_mode)
}
