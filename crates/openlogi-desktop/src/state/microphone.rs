//! Microphone gain, mute, headphone volume and polar pattern: a USB
//! microphone's input level, whether it is muted, the level of the
//! headphones plugged into it, and the directions it picks sound up from.
//!
//! The microphone stores all four itself, so nothing is persisted here. Each
//! reading is the swr-backed device query the device-read service owns, and
//! the Audio tab shows it, as for headset sidetone.
//!
//! A release of a slider, a flip of the mute switch or a pick of a pattern
//! writes the microphone. Each write is numbered per setting, and only the
//! newest write's answer counts: an older answer arriving after a newer
//! choice changes nothing, so the control stays on the newer choice. That
//! answer is the value the microphone confirms. A refusal reads the
//! microphone again, so the control returns to the microphone's own value.

use openlogi_core::hid::{DeviceRoute, HeadphoneVolume, MicGain, MicPattern, WriteError};
use tracing::{debug, warn};

use super::device_key::DeviceKey;
use super::devices::DeviceRecord;
use super::events::StateEvents;
use super::{
    AppState, HeadphoneVolumeLoad, MicGainLoad, MicMuteLoad, MicPatternLoad, StateEvent, WriteId,
};
use crate::services::device_reads::MicMute;

/// The four microphone settings, each written and answered on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum MicSetting {
    Gain,
    Mute,
    HeadphoneVolume,
    Pattern,
}

impl AppState {
    /// Whether the active device is a microphone with gain (field 1 of HID++
    /// `0x8370`).
    #[must_use]
    pub fn current_mic_gain_supported(&self) -> bool {
        self.current_record().is_some_and(has_mic_gain)
    }

    /// Whether the active device is a microphone with mute (field 0 of HID++
    /// `0x8370`).
    #[must_use]
    pub fn current_mic_mute_supported(&self) -> bool {
        self.current_record().is_some_and(has_mic_mute)
    }

    /// Whether the active device is a microphone with HID++ `0x8360`
    /// headphone volume.
    #[must_use]
    pub fn current_headphone_volume_supported(&self) -> bool {
        self.current_record().is_some_and(has_headphone_volume)
    }

    /// Whether the active device is a microphone with HID++ `0x8330` polar
    /// pattern.
    #[must_use]
    pub fn current_mic_pattern_supported(&self) -> bool {
        self.current_record().is_some_and(has_mic_pattern)
    }

    /// The route to write the active microphone's gain on, or `None` when it
    /// has no gain or is offline.
    #[must_use]
    pub fn current_mic_gain_route(&self) -> Option<&DeviceRoute> {
        self.writable(has_mic_gain).map(|(_, route)| route)
    }

    /// The route to write the active microphone's mute on, or `None` when it
    /// has no mute or is offline.
    #[must_use]
    pub fn current_mic_mute_route(&self) -> Option<&DeviceRoute> {
        self.writable(has_mic_mute).map(|(_, route)| route)
    }

    /// The route to write the active microphone's headphone volume on, or
    /// `None` when it has no `0x8360` or is offline.
    #[must_use]
    pub fn current_headphone_volume_route(&self) -> Option<&DeviceRoute> {
        self.writable(has_headphone_volume).map(|(_, route)| route)
    }

    /// The route to write the active microphone's polar pattern on, or
    /// `None` when it has no `0x8330` or is offline.
    #[must_use]
    pub fn current_mic_pattern_route(&self) -> Option<&DeviceRoute> {
        self.writable(has_mic_pattern).map(|(_, route)| route)
    }

    fn writable(
        &self,
        supports: fn(&DeviceRecord) -> bool,
    ) -> Option<(&DeviceRecord, &DeviceRoute)> {
        let record = self.current_record().filter(|record| supports(record))?;
        Some((record, record.addressable_route()?))
    }

    /// What is known of the active microphone's gain reading.
    #[must_use]
    pub fn current_mic_gain_load(&self) -> MicGainLoad {
        self.current_record()
            .and_then(|record| self.pointer.reads.load::<MicGain>(&record.device_key()))
            .cloned()
            .unwrap_or_default()
    }

    /// What is known of the active microphone's mute reading.
    #[must_use]
    pub fn current_mic_mute_load(&self) -> MicMuteLoad {
        self.current_record()
            .and_then(|record| self.pointer.reads.load::<MicMute>(&record.device_key()))
            .cloned()
            .unwrap_or_default()
    }

    /// What is known of the active microphone's headphone volume reading.
    #[must_use]
    pub fn current_headphone_volume_load(&self) -> HeadphoneVolumeLoad {
        self.current_record()
            .and_then(|record| {
                self.pointer
                    .reads
                    .load::<HeadphoneVolume>(&record.device_key())
            })
            .cloned()
            .unwrap_or_default()
    }

    /// What is known of the active microphone's polar pattern reading.
    #[must_use]
    pub fn current_mic_pattern_load(&self) -> MicPatternLoad {
        self.current_record()
            .and_then(|record| self.pointer.reads.load::<MicPattern>(&record.device_key()))
            .cloned()
            .unwrap_or_default()
    }

    /// Write `gain` to the active microphone through the agent. The slider
    /// shows `gain` at once; the microphone's confirmation arrives as
    /// [`Self::apply_mic_gain_written`]. No-op when no device is selected,
    /// it has no gain, or it is offline.
    pub fn commit_mic_gain(&mut self, gain: MicGain) -> StateEvents {
        let events = self.for_current_device(StateEvent::MicrophoneChanged);
        let Some((key, route)) = self
            .writable(has_mic_gain)
            .map(|(record, route)| (record.device_key(), route.clone()))
        else {
            return events;
        };
        self.pointer.reads.set_ready::<MicGain>(&key, gain);
        let write = self.next_mic_write(&key, MicSetting::Gain);
        self.send_ipc(crate::services::ipc::SetMicGain {
            route,
            gain,
            key,
            write,
        });
        events
    }

    /// Mute (`true`) or unmute the active microphone through the agent. The
    /// switch shows the new state at once; the microphone's confirmation
    /// arrives as [`Self::apply_mic_mute_written`]. No-op when no device is
    /// selected, it has no mute, or it is offline.
    pub fn commit_mic_mute(&mut self, mute: bool) -> StateEvents {
        let events = self.for_current_device(StateEvent::MicrophoneChanged);
        let Some((key, route)) = self
            .writable(has_mic_mute)
            .map(|(record, route)| (record.device_key(), route.clone()))
        else {
            return events;
        };
        self.pointer.reads.set_ready::<MicMute>(&key, mute);
        let write = self.next_mic_write(&key, MicSetting::Mute);
        self.send_ipc(crate::services::ipc::SetMicMute {
            route,
            mute,
            key,
            write,
        });
        events
    }

    /// Write `volume` to the active microphone's headphone output through
    /// the agent. The slider shows `volume` at once; the microphone's
    /// confirmation arrives as [`Self::apply_headphone_volume_written`].
    /// No-op when no device is selected, it has no `0x8360`, or it is
    /// offline.
    pub fn commit_headphone_volume(&mut self, volume: HeadphoneVolume) -> StateEvents {
        let events = self.for_current_device(StateEvent::MicrophoneChanged);
        let Some((key, route)) = self
            .writable(has_headphone_volume)
            .map(|(record, route)| (record.device_key(), route.clone()))
        else {
            return events;
        };
        self.pointer
            .reads
            .set_ready::<HeadphoneVolume>(&key, volume);
        let write = self.next_mic_write(&key, MicSetting::HeadphoneVolume);
        self.send_ipc(crate::services::ipc::SetHeadphoneVolume {
            route,
            volume,
            key,
            write,
        });
        events
    }

    /// Select `pattern` on the active microphone through the agent. The
    /// picker shows `pattern` at once; the microphone's confirmation arrives
    /// as [`Self::apply_mic_pattern_written`]. No-op when no device is
    /// selected, it has no `0x8330`, or it is offline.
    pub fn commit_mic_pattern(&mut self, pattern: MicPattern) -> StateEvents {
        let events = self.for_current_device(StateEvent::MicrophoneChanged);
        let Some((key, route)) = self
            .writable(has_mic_pattern)
            .map(|(record, route)| (record.device_key(), route.clone()))
        else {
            return events;
        };
        self.pointer.reads.set_ready::<MicPattern>(&key, pattern);
        let write = self.next_mic_write(&key, MicSetting::Pattern);
        self.send_ipc(crate::services::ipc::SetMicPattern {
            route,
            pattern,
            key,
            write,
        });
        events
    }

    /// The microphone's answer to the [`Self::commit_mic_gain`] write
    /// numbered `write`. Only the newest write's answer counts; an older one
    /// changes nothing. The newest shows the confirmed gain, or — when the microphone refused or could not be
    /// reached — read it again so the optimistic value does not stand in for
    /// its own.
    pub fn apply_mic_gain_written(
        &mut self,
        key: &DeviceKey,
        write: WriteId,
        result: Result<MicGain, WriteError>,
    ) -> StateEvents {
        if !self.take_mic_write(key, MicSetting::Gain, write) {
            debug!(key = %key, ?write, "a newer microphone gain write is pending — ignoring this answer");
            return StateEvents::none();
        }
        match result {
            Ok(gain) => self.pointer.reads.set_ready::<MicGain>(key, gain),
            Err(error) => {
                warn!(%error, key = %key, "microphone gain write did not land — re-reading the microphone");
                self.pointer.reads.refresh::<MicGain>(key);
            }
        }
        StateEvent::MicrophoneChanged(key.clone()).into()
    }

    /// The microphone's answer to a [`Self::commit_mic_mute`] write, handled
    /// as [`Self::apply_mic_gain_written`] handles a gain write.
    pub fn apply_mic_mute_written(
        &mut self,
        key: &DeviceKey,
        write: WriteId,
        result: Result<bool, WriteError>,
    ) -> StateEvents {
        if !self.take_mic_write(key, MicSetting::Mute, write) {
            debug!(key = %key, ?write, "a newer microphone mute write is pending — ignoring this answer");
            return StateEvents::none();
        }
        match result {
            Ok(muted) => self.pointer.reads.set_ready::<MicMute>(key, muted),
            Err(error) => {
                warn!(%error, key = %key, "microphone mute write did not land — re-reading the microphone");
                self.pointer.reads.refresh::<MicMute>(key);
            }
        }
        StateEvent::MicrophoneChanged(key.clone()).into()
    }

    /// The microphone's answer to a [`Self::commit_headphone_volume`] write,
    /// handled as [`Self::apply_mic_gain_written`] handles a gain write.
    pub fn apply_headphone_volume_written(
        &mut self,
        key: &DeviceKey,
        write: WriteId,
        result: Result<HeadphoneVolume, WriteError>,
    ) -> StateEvents {
        if !self.take_mic_write(key, MicSetting::HeadphoneVolume, write) {
            debug!(key = %key, ?write, "a newer microphone headphone volume write is pending — ignoring this answer");
            return StateEvents::none();
        }
        match result {
            Ok(volume) => self.pointer.reads.set_ready::<HeadphoneVolume>(key, volume),
            Err(error) => {
                warn!(%error, key = %key, "headphone volume write did not land — re-reading the microphone");
                self.pointer.reads.refresh::<HeadphoneVolume>(key);
            }
        }
        StateEvent::MicrophoneChanged(key.clone()).into()
    }

    /// The microphone's answer to a [`Self::commit_mic_pattern`] write,
    /// handled as [`Self::apply_mic_gain_written`] handles a gain write.
    pub fn apply_mic_pattern_written(
        &mut self,
        key: &DeviceKey,
        write: WriteId,
        result: Result<MicPattern, WriteError>,
    ) -> StateEvents {
        if !self.take_mic_write(key, MicSetting::Pattern, write) {
            debug!(key = %key, ?write, "a newer microphone polar pattern write is pending — ignoring this answer");
            return StateEvents::none();
        }
        match result {
            Ok(pattern) => self.pointer.reads.set_ready::<MicPattern>(key, pattern),
            Err(error) => {
                warn!(%error, key = %key, "polar pattern write did not land — re-reading the microphone");
                self.pointer.reads.refresh::<MicPattern>(key);
            }
        }
        StateEvent::MicrophoneChanged(key.clone()).into()
    }

    /// Identify a new write of `setting` to `key` and remember it as the
    /// newest, so [`Self::take_mic_write`] can tell its answer from an
    /// older one's.
    fn next_mic_write(&mut self, key: &DeviceKey, setting: MicSetting) -> WriteId {
        let write = WriteId::next();
        self.pointer
            .pending_mic_writes
            .insert((key.clone(), setting), write);
        write
    }

    /// Whether `write` is the newest pending write of `setting` to `key`; if
    /// so it is no longer pending.
    fn take_mic_write(&mut self, key: &DeviceKey, setting: MicSetting, write: WriteId) -> bool {
        let slot = (key.clone(), setting);
        if self.pointer.pending_mic_writes.get(&slot) != Some(&write) {
            return false;
        }
        self.pointer.pending_mic_writes.remove(&slot);
        true
    }

    /// Re-run `key`'s exhausted gain read — the "click to retry" affordance
    /// on a [`MicGainLoad::Failed`] microphone.
    pub(crate) fn retry_mic_gain_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.pointer.reads.retry::<MicGain>(key);
        StateEvent::MicrophoneChanged(key.clone()).into()
    }

    /// Re-run `key`'s exhausted mute read.
    pub(crate) fn retry_mic_mute_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.pointer.reads.retry::<MicMute>(key);
        StateEvent::MicrophoneChanged(key.clone()).into()
    }

    /// Re-run `key`'s exhausted headphone volume read.
    pub(crate) fn retry_headphone_volume_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.pointer.reads.retry::<HeadphoneVolume>(key);
        StateEvent::MicrophoneChanged(key.clone()).into()
    }

    /// Re-run `key`'s exhausted polar pattern read.
    pub(crate) fn retry_mic_pattern_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.pointer.reads.retry::<MicPattern>(key);
        StateEvent::MicrophoneChanged(key.clone()).into()
    }

    /// Read the active microphone's settings again. Its knobs, mute button
    /// and pattern button change them without telling the host, so the
    /// window coming to the front re-reads whatever it shows. No-op unless
    /// the active device is a microphone already being read.
    pub(crate) fn refresh_current_microphone(&mut self) -> StateEvents {
        let Some(key) = self
            .current_record()
            .filter(|record| {
                has_mic_gain(record)
                    || has_mic_mute(record)
                    || has_headphone_volume(record)
                    || has_mic_pattern(record)
            })
            .map(DeviceRecord::device_key)
        else {
            return StateEvents::none();
        };
        debug!(key = %key, "window active — re-reading the microphone");
        self.microphone_reconnected(&key);
        StateEvents::none()
    }

    /// `key`'s microphone came back online: read it again in case another
    /// host or its own knobs changed a setting meanwhile.
    pub(super) fn microphone_reconnected(&mut self, key: &DeviceKey) {
        self.pointer.reads.refresh::<MicGain>(key);
        self.pointer.reads.refresh::<MicMute>(key);
        self.pointer.reads.refresh::<HeadphoneVolume>(key);
        self.pointer.reads.refresh::<MicPattern>(key);
    }

    pub(super) fn load_current_microphone(&mut self, cx: &mut gpui::Context<Self>) {
        let Some(record) = self.current_record() else {
            return;
        };
        let (gain, mute, volume, pattern) = (
            has_mic_gain(record),
            has_mic_mute(record),
            has_headphone_volume(record),
            has_mic_pattern(record),
        );
        if !(gain || mute || volume || pattern) {
            return;
        }
        let Some(route) = record.route.clone() else {
            return;
        };
        let key = record.device_key();
        let commands = self.ipc_sender();
        let reads = &mut self.pointer.reads;
        if gain {
            debug!(key = %key, "reading the microphone's gain");
            reads.ensure::<MicGain>(key.clone(), route.clone(), commands.clone(), cx);
        }
        if mute {
            debug!(key = %key, "reading the microphone's mute");
            reads.ensure::<MicMute>(key.clone(), route.clone(), commands.clone(), cx);
        }
        if volume {
            debug!(key = %key, "reading the microphone's headphone volume");
            reads.ensure::<HeadphoneVolume>(key.clone(), route.clone(), commands.clone(), cx);
        }
        if pattern {
            debug!(key = %key, "reading the microphone's polar pattern");
            reads.ensure::<MicPattern>(key, route, commands, cx);
        }
    }
}

fn has_mic_gain(record: &DeviceRecord) -> bool {
    record
        .capabilities
        .is_some_and(|capabilities| capabilities.mic_gain)
}

fn has_mic_mute(record: &DeviceRecord) -> bool {
    record
        .capabilities
        .is_some_and(|capabilities| capabilities.mic_mute)
}

fn has_headphone_volume(record: &DeviceRecord) -> bool {
    record
        .capabilities
        .is_some_and(|capabilities| capabilities.headphone_volume)
}

fn has_mic_pattern(record: &DeviceRecord) -> bool {
    record
        .capabilities
        .is_some_and(|capabilities| capabilities.mic_pattern)
}
