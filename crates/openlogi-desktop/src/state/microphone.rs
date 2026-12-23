//! Microphone gain, mute, headphone volume, blend and polar pattern: a USB
//! microphone's input level, whether it is muted, the level of the
//! headphones plugged into it, how those mix the microphone with the
//! computer's sound, and the directions it picks sound up from.
//!
//! OpenLogi saves none of the five and does not write them again after a
//! reconnect. The Audio tab shows what the microphone reads, as for headset
//! sidetone.
//!
//! A release of a slider, a flip of the mute switch or a pick of a pattern
//! writes the microphone. The control shows that choice until the microphone
//! answers it, and then the value the microphone confirms. A refusal reads
//! the microphone again. [`MicrophoneReads`] owns which reading and which
//! answer count.
//!
//! [`MicrophoneReads`]: crate::services::device_reads::microphone::MicrophoneReads

use std::sync::Arc;

use openlogi_core::hid::{DeviceRoute, HeadphoneVolume, MicBlend, MicGain, MicPattern, WriteError};
use tracing::{debug, warn};

use super::device_key::DeviceKey;
use super::devices::DeviceRecord;
use super::events::StateEvents;
use super::{
    AppState, HeadphoneVolumeLoad, Load, MicBlendLoad, MicGainLoad, MicMuteLoad, MicPatternLoad,
    StateEvent,
};
use crate::services::device_reads::microphone::{Blend, Gain, MicSetting, Mute, Pattern, Volume};

impl AppState {
    /// Whether the active device is a microphone with gain (field 1 of HID++
    /// `0x8370`).
    #[must_use]
    pub fn current_mic_gain_supported(&self) -> bool {
        self.current_record().is_some_and(supports::<Gain>)
    }

    /// Whether the active device is a microphone with mute (field 0 of HID++
    /// `0x8370`).
    #[must_use]
    pub fn current_mic_mute_supported(&self) -> bool {
        self.current_record().is_some_and(supports::<Mute>)
    }

    /// Whether the active device is a microphone with headphone volume (HID++
    /// `0x8360`).
    #[must_use]
    pub fn current_headphone_volume_supported(&self) -> bool {
        self.current_record().is_some_and(supports::<Volume>)
    }

    /// Whether the active device is a microphone with blend (HID++ `0x8350`).
    #[must_use]
    pub fn current_mic_blend_supported(&self) -> bool {
        self.current_record().is_some_and(supports::<Blend>)
    }

    /// Whether the active device is a microphone with polar pattern (HID++
    /// `0x8330`).
    #[must_use]
    pub fn current_mic_pattern_supported(&self) -> bool {
        self.current_record().is_some_and(supports::<Pattern>)
    }

    /// The route to write the active microphone's gain on, or `None` when it
    /// has none or is offline.
    #[must_use]
    pub fn current_mic_gain_route(&self) -> Option<&DeviceRoute> {
        self.writable::<Gain>().map(|(_, route)| route)
    }

    /// The route to write the active microphone's mute on, or `None` when it
    /// has none or is offline.
    #[must_use]
    pub fn current_mic_mute_route(&self) -> Option<&DeviceRoute> {
        self.writable::<Mute>().map(|(_, route)| route)
    }

    /// The route to write the active microphone's headphone volume on, or
    /// `None` when it has none or is offline.
    #[must_use]
    pub fn current_headphone_volume_route(&self) -> Option<&DeviceRoute> {
        self.writable::<Volume>().map(|(_, route)| route)
    }

    /// The route to write the active microphone's blend on, or `None` when it
    /// has none or is offline.
    #[must_use]
    pub fn current_mic_blend_route(&self) -> Option<&DeviceRoute> {
        self.writable::<Blend>().map(|(_, route)| route)
    }

    /// The route to write the active microphone's polar pattern on, or `None`
    /// when it has none or is offline.
    #[must_use]
    pub fn current_mic_pattern_route(&self) -> Option<&DeviceRoute> {
        self.writable::<Pattern>().map(|(_, route)| route)
    }

    /// What the active microphone's gain control shows.
    #[must_use]
    pub fn current_mic_gain_load(&self) -> MicGainLoad {
        self.current_record().map_or_default(|record| {
            self.pointer
                .reads
                .microphone_load::<Gain>(&record.device_key())
        })
    }

    /// What the active microphone's mute control shows.
    #[must_use]
    pub fn current_mic_mute_load(&self) -> MicMuteLoad {
        self.current_record().map_or_default(|record| {
            self.pointer
                .reads
                .microphone_load::<Mute>(&record.device_key())
        })
    }

    /// What the active microphone's headphone volume control shows.
    #[must_use]
    pub fn current_headphone_volume_load(&self) -> HeadphoneVolumeLoad {
        self.current_record().map_or_default(|record| {
            self.pointer
                .reads
                .microphone_load::<Volume>(&record.device_key())
        })
    }

    /// What the active microphone's blend control shows.
    #[must_use]
    pub fn current_mic_blend_load(&self) -> MicBlendLoad {
        self.current_record().map_or_default(|record| {
            self.pointer
                .reads
                .microphone_load::<Blend>(&record.device_key())
        })
    }

    /// What the active microphone's polar pattern control shows.
    #[must_use]
    pub fn current_mic_pattern_load(&self) -> MicPatternLoad {
        self.current_record().map_or_default(|record| {
            self.pointer
                .reads
                .microphone_load::<Pattern>(&record.device_key())
        })
    }

    /// Write `gain` to the active microphone through the agent. The slider
    /// shows `gain` at once; the microphone's answer arrives as
    /// [`Self::apply_mic_gain_written`]. No-op when no device is selected, it
    /// has no gain, or it is offline.
    pub fn commit_mic_gain(&mut self, gain: MicGain) -> StateEvents {
        self.commit_mic_setting::<Gain>(gain)
    }

    /// Mute (`true`) or unmute the active microphone through the agent. The
    /// switch shows the new state at once; the microphone's answer arrives as
    /// [`Self::apply_mic_mute_written`]. No-op when no device is selected, it
    /// has no mute, or it is offline.
    pub fn commit_mic_mute(&mut self, mute: bool) -> StateEvents {
        self.commit_mic_setting::<Mute>(mute)
    }

    /// Write `volume` to the active microphone's headphone output through the
    /// agent. The slider shows `volume` at once; the microphone's answer
    /// arrives as [`Self::apply_headphone_volume_written`]. No-op when no
    /// device is selected, it has no headphone volume, or it is offline.
    pub fn commit_headphone_volume(&mut self, volume: HeadphoneVolume) -> StateEvents {
        self.commit_mic_setting::<Volume>(volume)
    }

    /// Write `blend` to the active microphone through the agent. The slider
    /// shows `blend` at once; the microphone's answer arrives as
    /// [`Self::apply_mic_blend_written`]. No-op when no device is selected, it
    /// has no blend, or it is offline.
    pub fn commit_mic_blend(&mut self, blend: MicBlend) -> StateEvents {
        self.commit_mic_setting::<Blend>(blend)
    }

    /// Select `pattern` on the active microphone through the agent. The picker
    /// shows `pattern` at once; the microphone's answer arrives as
    /// [`Self::apply_mic_pattern_written`]. No-op when no device is selected,
    /// it has no polar pattern, or it is offline.
    pub fn commit_mic_pattern(&mut self, pattern: MicPattern) -> StateEvents {
        self.commit_mic_setting::<Pattern>(pattern)
    }

    /// The microphone's answer to the [`Self::commit_mic_gain`] write numbered
    /// `write`.
    pub fn apply_mic_gain_written(
        &mut self,
        key: &DeviceKey,
        write: u64,
        result: Result<MicGain, WriteError>,
    ) -> StateEvents {
        self.apply_mic_setting_written::<Gain>(key, write, result)
    }

    /// The microphone's answer to the [`Self::commit_mic_mute`] write numbered
    /// `write`.
    pub fn apply_mic_mute_written(
        &mut self,
        key: &DeviceKey,
        write: u64,
        result: Result<bool, WriteError>,
    ) -> StateEvents {
        self.apply_mic_setting_written::<Mute>(key, write, result)
    }

    /// The microphone's answer to the [`Self::commit_headphone_volume`] write
    /// numbered `write`.
    pub fn apply_headphone_volume_written(
        &mut self,
        key: &DeviceKey,
        write: u64,
        result: Result<HeadphoneVolume, WriteError>,
    ) -> StateEvents {
        self.apply_mic_setting_written::<Volume>(key, write, result)
    }

    /// The microphone's answer to the [`Self::commit_mic_blend`] write numbered
    /// `write`.
    pub fn apply_mic_blend_written(
        &mut self,
        key: &DeviceKey,
        write: u64,
        result: Result<MicBlend, WriteError>,
    ) -> StateEvents {
        self.apply_mic_setting_written::<Blend>(key, write, result)
    }

    /// The microphone's answer to the [`Self::commit_mic_pattern`] write
    /// numbered `write`.
    pub fn apply_mic_pattern_written(
        &mut self,
        key: &DeviceKey,
        write: u64,
        result: Result<MicPattern, WriteError>,
    ) -> StateEvents {
        self.apply_mic_setting_written::<Pattern>(key, write, result)
    }

    /// Re-run `key`'s exhausted gain read, as its "click to retry" line asks.
    pub(crate) fn retry_mic_gain_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.retry_mic_setting_read::<Gain>(key)
    }

    /// Re-run `key`'s exhausted mute read, as its "click to retry" line asks.
    pub(crate) fn retry_mic_mute_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.retry_mic_setting_read::<Mute>(key)
    }

    /// Re-run `key`'s exhausted headphone volume read, as its "click to retry"
    /// line asks.
    pub(crate) fn retry_headphone_volume_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.retry_mic_setting_read::<Volume>(key)
    }

    /// Re-run `key`'s exhausted blend read, as its "click to retry" line asks.
    pub(crate) fn retry_mic_blend_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.retry_mic_setting_read::<Blend>(key)
    }

    /// Re-run `key`'s exhausted polar pattern read, as its "click to retry"
    /// line asks.
    pub(crate) fn retry_mic_pattern_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.retry_mic_setting_read::<Pattern>(key)
    }

    /// The active microphone and the route to write its `S` on.
    fn writable<S: MicSetting>(&self) -> Option<(&DeviceRecord, &DeviceRoute)> {
        let record = self
            .current_record()
            .filter(|record| supports::<S>(record))?;
        Some((record, record.addressable_route()?))
    }

    fn commit_mic_setting<S: MicSetting>(&mut self, value: S::Value) -> StateEvents {
        let events = self.for_current_device(StateEvent::MicrophoneChanged);
        let Some((key, route)) = self
            .writable::<S>()
            .map(|(record, route)| (record.device_key(), route.clone()))
        else {
            return events;
        };
        let write = self.pointer.reads.choose_microphone::<S>(&key, value);
        if !self.send_ipc(S::write(route, value, key.clone(), write)) {
            let unsent = Err(WriteError::AgentUnavailable);
            return self.apply_mic_setting_written::<S>(&key, write, unsent);
        }
        events
    }

    /// Only the newest choice made on the present connection waits for an
    /// answer; any other answer changes nothing. After a refusal the control
    /// returns to the microphone's last value while it is read again.
    fn apply_mic_setting_written<S: MicSetting>(
        &mut self,
        key: &DeviceKey,
        write: u64,
        result: Result<S::Value, WriteError>,
    ) -> StateEvents {
        let answered =
            self.pointer
                .reads
                .answer_microphone::<S>(key, write, result.as_ref().ok().copied());
        if !answered {
            debug!(key = %key, setting = S::KIND, write, "microphone write is no longer current, ignoring its answer");
            return StateEvents::none();
        }
        if let Err(error) = result {
            warn!(%error, key = %key, setting = S::KIND, "microphone write did not land — re-reading the microphone");
        }
        StateEvent::MicrophoneChanged(key.clone()).into()
    }

    /// Take a reading that arrived on the connection numbered `flight`.
    pub(crate) fn apply_mic_setting_read<S: MicSetting>(
        &mut self,
        key: &DeviceKey,
        flight: u64,
        load: Load<Arc<S::Value>>,
    ) -> StateEvents {
        self.pointer
            .reads
            .read_microphone::<S>(key, flight, load)
            .then(|| StateEvent::MicrophoneChanged(key.clone()))
            .into()
    }

    fn retry_mic_setting_read<S: MicSetting>(&mut self, key: &DeviceKey) -> StateEvents {
        self.pointer.reads.retry_microphone::<S>(key);
        StateEvent::MicrophoneChanged(key.clone()).into()
    }

    /// Read the active microphone's settings again, those whose read gave up
    /// included. Its knobs, mute button and pattern button change them
    /// without telling the host, so the window coming to the front asks for
    /// everything it shows. No-op unless the active device is a microphone
    /// already being read.
    pub(crate) fn refresh_current_microphone(&mut self) -> StateEvents {
        if let Some(key) = self.current_record().map(DeviceRecord::device_key) {
            self.pointer.reads.refresh_microphone(&key);
        }
        StateEvents::none()
    }

    /// Follow a change made on the active microphone itself while its page
    /// stays on screen. The microphone sends no report for its knobs or
    /// buttons, so the page asks again on a period. A read that gave up is
    /// left to its retry line: only a value on screen can be out of date.
    pub(crate) fn follow_current_microphone(&mut self) -> StateEvents {
        if let Some(key) = self.current_record().map(DeviceRecord::device_key) {
            self.pointer.reads.follow_microphone(&key);
        }
        StateEvents::none()
    }

    pub(super) fn load_current_microphone(&mut self, cx: &mut gpui::Context<Self>) {
        self.load_current_mic_setting::<Gain>(cx);
        self.load_current_mic_setting::<Mute>(cx);
        self.load_current_mic_setting::<Volume>(cx);
        self.load_current_mic_setting::<Blend>(cx);
        self.load_current_mic_setting::<Pattern>(cx);
    }

    fn load_current_mic_setting<S: MicSetting>(&mut self, cx: &mut gpui::Context<Self>) {
        let Some((key, route)) = self
            .current_record()
            .filter(|record| supports::<S>(record))
            .and_then(|record| Some((record.device_key(), record.route.clone()?)))
        else {
            return;
        };
        debug!(key = %key, setting = S::KIND, "reading the microphone");
        let commands = self.ipc_sender();
        self.pointer
            .reads
            .ensure_microphone::<S>(key, route, commands, cx);
    }
}

fn supports<S: MicSetting>(record: &DeviceRecord) -> bool {
    record.capabilities.is_some_and(S::supported)
}
