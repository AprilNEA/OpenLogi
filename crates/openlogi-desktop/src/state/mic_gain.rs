//! Headset microphone gain.
//!
//! The headset stores the gain itself, so nothing is persisted here. The
//! reading is the swr-backed device query the device-read service owns.
//! Choosing a gain writes the headset; a refusal reads it again, so the
//! control returns to the headset's own gain.

use openlogi_core::hid::{DeviceRoute, MicGain, WriteError};
use tracing::{debug, warn};

use super::device_key::DeviceKey;
use super::devices::DeviceRecord;
use super::events::StateEvents;
use super::load::{Load, MicGainLoad};
use super::{AppState, StateEvent};

impl AppState {
    /// Whether the active device is a headset with HID++ `0x0611`.
    #[must_use]
    pub fn current_mic_gain_supported(&self) -> bool {
        self.current_record().is_some_and(has_mic_gain)
    }

    /// The route to write the active headset's microphone gain on, or `None`
    /// when it has no `0x0611` or is offline.
    #[must_use]
    pub fn current_mic_gain_route(&self) -> Option<&DeviceRoute> {
        let record = self
            .current_record()
            .filter(|record| record.is_online() && has_mic_gain(record))?;
        record.route.as_ref()
    }

    /// What is known of the active headset's microphone gain.
    #[must_use]
    pub fn current_mic_gain_load(&self) -> MicGainLoad {
        self.current_record()
            .and_then(|record| self.pointer.reads.mic_gain_load(&record.device_key()))
            .cloned()
            .unwrap_or_default()
    }

    /// Set the active headset's microphone gain to `gain` dB. The gain shows
    /// at once; the headset's read-back arrives as
    /// [`Self::apply_mic_gain_written`]. No-op without a read gain on an
    /// online headset, or for a gain outside its range.
    pub fn commit_mic_gain(&mut self, gain: i8) -> StateEvents {
        let events = self.for_current_device(StateEvent::MicGainChanged);
        let Some(route) = self.current_mic_gain_route().cloned() else {
            return events;
        };
        let Some(key) = self.current_record().map(DeviceRecord::device_key) else {
            return events;
        };
        let Load::Ready(shown) = self.current_mic_gain_load() else {
            return events;
        };
        if !shown.takes(gain) {
            return events;
        }
        self.pointer
            .reads
            .set_mic_gain_ready(&key, MicGain { gain, ..*shown });
        let write = self.pointer.next_audio_write;
        self.pointer.next_audio_write = write.saturating_add(1);
        self.pointer
            .pending_mic_gain_writes
            .insert(key.clone(), write);
        self.send_ipc(crate::services::ipc::SetMicGain {
            route,
            gain,
            key,
            write,
        });
        events
    }

    /// The headset's answer to microphone-gain write `write`: show the gain it
    /// read back, or read it again when the write did not land. An answer to
    /// a write a newer one replaced changes nothing; the newer answer will.
    pub fn apply_mic_gain_written(
        &mut self,
        key: &DeviceKey,
        write: u64,
        result: Result<MicGain, WriteError>,
    ) -> StateEvents {
        if self.pointer.pending_mic_gain_writes.get(key) != Some(&write) {
            debug!(key = %key, write, "answer to a replaced microphone-gain write ignored");
            return StateEvents::none();
        }
        self.pointer.pending_mic_gain_writes.remove(key);
        match result {
            Ok(gain) => self.pointer.reads.set_mic_gain_ready(key, gain),
            Err(error) => {
                warn!(%error, key = %key, "microphone-gain write did not land — re-reading the headset");
                self.pointer.reads.refresh_mic_gain(key);
            }
        }
        StateEvent::MicGainChanged(key.clone()).into()
    }

    /// Re-run `key`'s exhausted microphone-gain read.
    pub(crate) fn retry_mic_gain_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.pointer.reads.retry_mic_gain(key);
        StateEvent::MicGainChanged(key.clone()).into()
    }

    pub(super) fn load_current_mic_gain(&mut self, cx: &mut gpui::Context<Self>) {
        let Some((key, route)) = self
            .current_record()
            .filter(|record| has_mic_gain(record))
            .and_then(|record| Some((record.device_key(), record.route.clone()?)))
        else {
            return;
        };
        debug!(key = %key, "reading the headset's microphone gain");
        self.pointer
            .reads
            .ensure_mic_gain(key, route, self.ipc_sender(), cx);
    }
}

fn has_mic_gain(record: &DeviceRecord) -> bool {
    record
        .capabilities
        .is_some_and(|capabilities| capabilities.mic_gain)
}
