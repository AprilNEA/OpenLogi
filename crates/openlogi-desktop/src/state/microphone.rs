//! Headset microphone: whether it is live, muted or detached, and whether
//! its mute LED lights.
//!
//! Only the headset's own control mutes the microphone, so the state is shown,
//! not set. The headset stores the LED setting itself, so nothing is
//! persisted here. The reading is the swr-backed device query the device-read
//! service owns; it repeats while the headset is on screen and online, which
//! is how a press of the mute button reaches the GUI.

use openlogi_core::hid::{DeviceRoute, MicrophoneStatus, WriteError};
use tracing::{debug, warn};

use super::device_key::DeviceKey;
use super::devices::DeviceRecord;
use super::events::StateEvents;
use super::load::MicrophoneLoad;
use super::{AppState, StateEvent};

impl AppState {
    /// Whether the active device is a headset with HID++ `0x0601`.
    #[must_use]
    pub fn current_microphone_supported(&self) -> bool {
        self.current_record().is_some_and(has_microphone)
    }

    /// The route to write the active headset's mute LED on, or `None` when it
    /// has no `0x0601` or is offline.
    #[must_use]
    pub fn current_microphone_route(&self) -> Option<&DeviceRoute> {
        let record = self
            .current_record()
            .filter(|record| record.is_online() && has_microphone(record))?;
        record.route.as_ref()
    }

    /// What is known of the active headset's microphone.
    #[must_use]
    pub fn current_microphone_load(&self) -> MicrophoneLoad {
        self.current_record()
            .and_then(|record| self.pointer.reads.load(&record.device_key()))
            .cloned()
            .unwrap_or_default()
    }

    /// Set whether the active headset's mute LED lights. The switch shows
    /// `enabled` at once; the headset's answer arrives as
    /// [`Self::apply_mute_led_written`]. No-op without a readable microphone
    /// on an online headset.
    pub fn commit_mute_led(&mut self, enabled: bool) -> StateEvents {
        let events = self.for_current_device(StateEvent::MicrophoneChanged);
        let Some(route) = self.current_microphone_route().cloned() else {
            return events;
        };
        let Some(record) = self.current_record() else {
            return events;
        };
        let key = record.device_key();
        let Some(shown) = self
            .pointer
            .reads
            .load::<MicrophoneStatus>(&key)
            .and_then(|load| match load {
                MicrophoneLoad::Ready(status) => Some(**status),
                _ => None,
            })
        else {
            return events;
        };
        self.pointer.reads.set_ready(
            &key,
            MicrophoneStatus {
                mute_led: enabled,
                ..shown
            },
        );
        let write = self.pointer.next_audio_write;
        self.pointer.next_audio_write = write.saturating_add(1);
        self.pointer
            .pending_mute_led_writes
            .insert(key.clone(), write);
        self.send_ipc(crate::services::ipc::SetMuteLed {
            route,
            enabled,
            key,
            write,
        });
        events
    }

    /// The headset's answer to [`Self::commit_mute_led`] write `write`: show
    /// the microphone it read back, or read it again when the write did not
    /// land. An answer to a write a newer one replaced changes nothing; the
    /// newer answer will.
    pub fn apply_mute_led_written(
        &mut self,
        key: &DeviceKey,
        write: u64,
        result: Result<MicrophoneStatus, WriteError>,
    ) -> StateEvents {
        if self.pointer.pending_mute_led_writes.get(key) != Some(&write) {
            debug!(key = %key, write, "answer to a replaced mute-LED write ignored");
            return StateEvents::none();
        }
        self.pointer.pending_mute_led_writes.remove(key);
        match result {
            Ok(status) => self.pointer.reads.set_ready(key, status),
            Err(error) => {
                warn!(%error, key = %key, "mute LED write did not land — re-reading the headset");
                self.pointer.reads.refresh::<MicrophoneStatus>(key);
            }
        }
        StateEvent::MicrophoneChanged(key.clone()).into()
    }

    /// Re-run `key`'s exhausted microphone read.
    pub(crate) fn retry_microphone_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.pointer.reads.retry::<MicrophoneStatus>(key);
        StateEvent::MicrophoneChanged(key.clone()).into()
    }

    /// `key`'s headset came back online: read it again at once.
    pub(super) fn microphone_reconnected(&mut self, key: &DeviceKey) {
        self.pointer.reads.refresh::<MicrophoneStatus>(key);
    }

    pub(super) fn load_current_microphone(&mut self, cx: &mut gpui::Context<Self>) {
        let current = self
            .current_record()
            .filter(|record| record.is_online() && has_microphone(record))
            .and_then(|record| Some((record.device_key(), record.route.clone()?)));
        self.pointer
            .reads
            .retain_microphone(current.as_ref().map(|(key, _)| key));
        let Some((key, route)) = current else {
            return;
        };
        debug!(key = %key, "reading the headset's microphone");
        self.pointer
            .reads
            .ensure::<MicrophoneStatus>(key, route, self.ipc_sender(), cx);
    }
}

fn has_microphone(record: &DeviceRecord) -> bool {
    record
        .capabilities
        .is_some_and(|capabilities| capabilities.microphone)
}
