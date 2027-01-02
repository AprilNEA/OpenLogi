//! Whether a headset's LOGI VOICE microphone processing is on.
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
use super::load::{LogiVoice, LogiVoiceLoad};
use super::{AppState, StateEvent};

impl AppState {
    /// Whether the active device is a headset with HID++ `0x0900`.
    #[must_use]
    pub fn current_logi_voice_supported(&self) -> bool {
        self.current_record().is_some_and(has_logi_voice)
    }

    /// The route to switch the active headset's LOGI VOICE on, or `None`
    /// when it has no `0x0900` or is offline.
    #[must_use]
    pub fn current_logi_voice_route(&self) -> Option<&DeviceRoute> {
        let record = self
            .current_record()
            .filter(|record| record.is_online() && has_logi_voice(record))?;
        record.route.as_ref()
    }

    /// What is known of whether the active headset's LOGI VOICE is on.
    #[must_use]
    pub fn current_logi_voice_load(&self) -> LogiVoiceLoad {
        self.current_record()
            .and_then(|record| self.pointer.reads.load(&record.device_key()))
            .cloned()
            .unwrap_or_default()
    }

    /// Switch the active headset's LOGI VOICE. The switch shows at once; the
    /// headset's answer arrives as [`Self::apply_logi_voice_written`].
    /// No-op without an online headset.
    pub fn commit_logi_voice(&mut self, enabled: bool) -> StateEvents {
        let events = self.for_current_device(StateEvent::LogiVoiceChanged);
        let Some(route) = self.current_logi_voice_route().cloned() else {
            return events;
        };
        let Some(key) = self.current_record().map(DeviceRecord::device_key) else {
            return events;
        };
        self.pointer.reads.set_ready(&key, LogiVoice(enabled));
        let write = self.pointer.next_audio_write;
        self.pointer.next_audio_write = write.saturating_add(1);
        self.pointer
            .pending_logi_voice_writes
            .insert(key.clone(), write);
        self.send_ipc(crate::services::ipc::SetLogiVoice {
            route,
            enabled,
            key,
            write,
        });
        events
    }

    /// The headset's answer to logi-voice write `write`: show the state it
    /// accepted, or read it again when the write did not land. An answer to
    /// a write a newer one replaced changes nothing; the newer answer will.
    pub fn apply_logi_voice_written(
        &mut self,
        key: &DeviceKey,
        write: u64,
        result: Result<bool, WriteError>,
    ) -> StateEvents {
        if self.pointer.pending_logi_voice_writes.get(key) != Some(&write) {
            debug!(key = %key, write, "answer to a replaced logi-voice write ignored");
            return StateEvents::none();
        }
        self.pointer.pending_logi_voice_writes.remove(key);
        match result {
            Ok(enabled) => self.pointer.reads.set_ready(key, LogiVoice(enabled)),
            Err(error) => {
                warn!(%error, key = %key, "logi-voice write did not land — re-reading the headset");
                self.pointer.reads.refresh::<LogiVoice>(key);
            }
        }
        StateEvent::LogiVoiceChanged(key.clone()).into()
    }

    /// Re-run `key`'s exhausted logi-voice read.
    pub(crate) fn retry_logi_voice_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.pointer.reads.retry::<LogiVoice>(key);
        StateEvent::LogiVoiceChanged(key.clone()).into()
    }

    pub(super) fn load_current_logi_voice(&mut self, cx: &mut gpui::Context<Self>) {
        let Some((key, route)) = self
            .current_record()
            .filter(|record| has_logi_voice(record))
            .and_then(|record| Some((record.device_key(), record.route.clone()?)))
        else {
            return;
        };
        debug!(key = %key, "reading the headset's LOGI VOICE");
        self.pointer
            .reads
            .ensure::<LogiVoice>(key, route, self.ipc_sender(), cx);
    }
}

fn has_logi_voice(record: &DeviceRecord) -> bool {
    record
        .capabilities
        .is_some_and(|capabilities| capabilities.logi_voice)
}
