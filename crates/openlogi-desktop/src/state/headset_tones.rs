//! Whether a headset plays its own status tones.
//!
//! The headset stores the switch itself, so nothing is persisted here. The
//! reading is the swr-backed device query the device-read service owns.
//! Flipping the switch writes the headset; a refusal reads it again, so the
//! switch returns to the headset's own state.

use openlogi_core::hid::{DeviceRoute, WriteError};
use tracing::{debug, warn};

use super::device_key::DeviceKey;
use super::devices::DeviceRecord;
use super::events::StateEvents;
use super::load::{HeadsetTones, HeadsetTonesLoad};
use super::{AppState, StateEvent};

impl AppState {
    /// Whether the active device is a headset with HID++ `0x060B`.
    #[must_use]
    pub fn current_headset_tones_supported(&self) -> bool {
        self.current_record().is_some_and(has_headset_tones)
    }

    /// The route to switch the active headset's tones on, or `None`
    /// when it has no `0x060B` or is offline.
    #[must_use]
    pub fn current_headset_tones_route(&self) -> Option<&DeviceRoute> {
        let record = self
            .current_record()
            .filter(|record| record.is_online() && has_headset_tones(record))?;
        record.route.as_ref()
    }

    /// What is known of whether the active headset plays its tones.
    #[must_use]
    pub fn current_headset_tones_load(&self) -> HeadsetTonesLoad {
        self.current_record()
            .and_then(|record| self.pointer.reads.load(&record.device_key()))
            .cloned()
            .unwrap_or_default()
    }

    /// Switch the active headset's tones. The switch shows at once; the
    /// headset's read-back arrives as [`Self::apply_headset_tones_written`].
    /// No-op without an online headset.
    pub fn commit_headset_tones(&mut self, enabled: bool) -> StateEvents {
        let events = self.for_current_device(StateEvent::HeadsetTonesChanged);
        let Some(route) = self.current_headset_tones_route().cloned() else {
            return events;
        };
        let Some(key) = self.current_record().map(DeviceRecord::device_key) else {
            return events;
        };
        self.pointer.reads.set_ready(&key, HeadsetTones(enabled));
        let write = self.pointer.next_audio_write;
        self.pointer.next_audio_write = write.saturating_add(1);
        self.pointer
            .pending_headset_tones_writes
            .insert(key.clone(), write);
        self.send_ipc(crate::services::ipc::SetHeadsetTones {
            route,
            enabled,
            key,
            write,
        });
        events
    }

    /// The headset's answer to tones write `write`: show the state it read
    /// back, or read it again when the write did not land. An answer to
    /// a write a newer one replaced changes nothing; the newer answer will.
    pub fn apply_headset_tones_written(
        &mut self,
        key: &DeviceKey,
        write: u64,
        result: Result<bool, WriteError>,
    ) -> StateEvents {
        if self.pointer.pending_headset_tones_writes.get(key) != Some(&write) {
            debug!(key = %key, write, "answer to a replaced headset-tones write ignored");
            return StateEvents::none();
        }
        self.pointer.pending_headset_tones_writes.remove(key);
        match result {
            Ok(enabled) => self.pointer.reads.set_ready(key, HeadsetTones(enabled)),
            Err(error) => {
                warn!(%error, key = %key, "headset-tones write did not land — re-reading the headset");
                self.pointer.reads.refresh::<HeadsetTones>(key);
            }
        }
        StateEvent::HeadsetTonesChanged(key.clone()).into()
    }

    /// Re-run `key`'s exhausted headset-tones read.
    pub(crate) fn retry_headset_tones_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.pointer.reads.retry::<HeadsetTones>(key);
        StateEvent::HeadsetTonesChanged(key.clone()).into()
    }

    pub(super) fn load_current_headset_tones(&mut self, cx: &mut gpui::Context<Self>) {
        let Some((key, route)) = self
            .current_record()
            .filter(|record| has_headset_tones(record))
            .and_then(|record| Some((record.device_key(), record.route.clone()?)))
        else {
            return;
        };
        debug!(key = %key, "reading whether the headset plays its tones");
        self.pointer
            .reads
            .ensure::<HeadsetTones>(key, route, self.ipc_sender(), cx);
    }
}

fn has_headset_tones(record: &DeviceRecord) -> bool {
    record
        .capabilities
        .is_some_and(|capabilities| capabilities.headset_tones)
}
