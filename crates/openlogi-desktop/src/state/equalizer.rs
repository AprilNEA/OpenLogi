//! Headset playback equalizer: the curve the headset shapes its sound with.
//!
//! The headset stores the equalizer itself and keeps it across power cycles,
//! so nothing is persisted here. The reading is the swr-backed device query
//! the device-read service owns. Choosing a preset writes the headset; a
//! refusal reads it again, so the selection returns to the headset's own
//! curve.

use openlogi_core::hid::{DeviceRoute, Equalizer, EqualizerPreset, WriteError};
use tracing::{debug, warn};

use super::device_key::DeviceKey;
use super::devices::DeviceRecord;
use super::events::StateEvents;
use super::load::EqualizerLoad;
use super::{AppState, StateEvent};

impl AppState {
    /// Whether the active device is a headset with HID++ `0x020d`.
    #[must_use]
    pub fn current_equalizer_supported(&self) -> bool {
        self.current_record().is_some_and(has_equalizer)
    }

    /// The route to write the active headset's equalizer on, or `None` when
    /// it has no `0x020d` or is offline.
    #[must_use]
    pub fn current_equalizer_route(&self) -> Option<&DeviceRoute> {
        let record = self
            .current_record()
            .filter(|record| record.is_online() && has_equalizer(record))?;
        record.route.as_ref()
    }

    /// What is known of the active headset's equalizer.
    #[must_use]
    pub fn current_equalizer_load(&self) -> EqualizerLoad {
        self.current_record()
            .and_then(|record| self.pointer.reads.equalizer_load(&record.device_key()))
            .cloned()
            .unwrap_or_default()
    }

    /// Set the active headset's equalizer to `preset`. The selection shows at
    /// once; the headset's read-back arrives as
    /// [`Self::apply_equalizer_written`]. No-op when no device is selected,
    /// it has no `0x020d`, or it is offline.
    pub fn commit_equalizer_preset(&mut self, preset: EqualizerPreset) -> StateEvents {
        let events = self.for_current_device(StateEvent::EqualizerChanged);
        let Some(route) = self.current_equalizer_route().cloned() else {
            return events;
        };
        let Some(key) = self.current_record().map(DeviceRecord::device_key) else {
            return events;
        };
        let equalizer = preset.equalizer();
        self.pointer
            .reads
            .set_equalizer_ready(&key, equalizer.clone());
        let write = self.pointer.next_audio_write;
        self.pointer.next_audio_write = write.saturating_add(1);
        self.pointer
            .pending_equalizer_writes
            .insert(key.clone(), write);
        self.send_ipc(crate::services::ipc::SetEqualizer {
            route,
            equalizer,
            key,
            write,
        });
        events
    }

    /// The headset's answer to equalizer write `write`: show the curve it
    /// read back, or read it again when the write did not land. An answer to
    /// a write a newer one replaced changes nothing; the newer answer will.
    pub fn apply_equalizer_written(
        &mut self,
        key: &DeviceKey,
        write: u64,
        result: Result<Equalizer, WriteError>,
    ) -> StateEvents {
        if self.pointer.pending_equalizer_writes.get(key) != Some(&write) {
            debug!(key = %key, write, "answer to a replaced equalizer write ignored");
            return StateEvents::none();
        }
        self.pointer.pending_equalizer_writes.remove(key);
        match result {
            Ok(equalizer) => self.pointer.reads.set_equalizer_ready(key, equalizer),
            Err(error) => {
                warn!(%error, key = %key, "equalizer write did not land — re-reading the headset");
                self.pointer.reads.refresh_equalizer(key);
            }
        }
        StateEvent::EqualizerChanged(key.clone()).into()
    }

    /// Re-run `key`'s exhausted equalizer read.
    pub(crate) fn retry_equalizer_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.pointer.reads.retry_equalizer(key);
        StateEvent::EqualizerChanged(key.clone()).into()
    }

    /// `key`'s headset came back online: read it again in case another host
    /// changed its equalizer.
    pub(super) fn equalizer_reconnected(&mut self, key: &DeviceKey) {
        self.pointer.reads.refresh_equalizer(key);
    }

    pub(super) fn load_current_equalizer(&mut self, cx: &mut gpui::Context<Self>) {
        let Some((key, route)) = self
            .current_record()
            .filter(|record| has_equalizer(record))
            .and_then(|record| Some((record.device_key(), record.route.clone()?)))
        else {
            return;
        };
        debug!(key = %key, "reading the headset's equalizer");
        self.pointer
            .reads
            .ensure_equalizer(key, route, self.ipc_sender(), cx);
    }
}

fn has_equalizer(record: &DeviceRecord) -> bool {
    record
        .capabilities
        .is_some_and(|capabilities| capabilities.equalizer)
}
