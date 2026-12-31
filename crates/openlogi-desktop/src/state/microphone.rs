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
//! the microphone again. [`DeviceReads`] owns which reading and which
//! answer count.
//!
//! [`DeviceReads`]: crate::services::device_reads::DeviceReads

use openlogi_core::hid::{DeviceRoute, HeadphoneVolume, MicBlend, MicGain, MicPattern, WriteError};
use tracing::{debug, warn};

use super::device_key::DeviceKey;
use super::devices::DeviceRecord;
use super::events::StateEvents;
use super::{
    AppState, HeadphoneVolumeLoad, MicBlendLoad, MicGainLoad, MicMuteLoad, MicPatternLoad,
    StateEvent, WriteId,
};
use crate::services::device_reads::DeviceSetting;
use crate::services::device_reads::microphone::{MicMute, MicSetting};

impl AppState {
    /// Whether the active device is a microphone with gain (field 1 of HID++
    /// `0x8370`).
    #[must_use]
    pub fn current_mic_gain_supported(&self) -> bool {
        self.current_record().is_some_and(MicGain::supported)
    }

    /// Whether the active device is a microphone with mute (field 0 of HID++
    /// `0x8370`).
    #[must_use]
    pub fn current_mic_mute_supported(&self) -> bool {
        self.current_record().is_some_and(MicMute::supported)
    }

    /// Whether the active device is a microphone with headphone volume (HID++
    /// `0x8360`).
    #[must_use]
    pub fn current_headphone_volume_supported(&self) -> bool {
        self.current_record()
            .is_some_and(HeadphoneVolume::supported)
    }

    /// Whether the active device is a microphone with blend (HID++ `0x8350`).
    #[must_use]
    pub fn current_mic_blend_supported(&self) -> bool {
        self.current_record().is_some_and(MicBlend::supported)
    }

    /// Whether the active device is a microphone with polar pattern (HID++
    /// `0x8330`).
    #[must_use]
    pub fn current_mic_pattern_supported(&self) -> bool {
        self.current_record().is_some_and(MicPattern::supported)
    }

    /// The route to write the active microphone's gain on, or `None` when it
    /// has none or is offline.
    #[must_use]
    pub fn current_mic_gain_route(&self) -> Option<&DeviceRoute> {
        self.writable::<MicGain>().map(|(_, route)| route)
    }

    /// The route to write the active microphone's mute on, or `None` when it
    /// has none or is offline.
    #[must_use]
    pub fn current_mic_mute_route(&self) -> Option<&DeviceRoute> {
        self.writable::<MicMute>().map(|(_, route)| route)
    }

    /// The route to write the active microphone's headphone volume on, or
    /// `None` when it has none or is offline.
    #[must_use]
    pub fn current_headphone_volume_route(&self) -> Option<&DeviceRoute> {
        self.writable::<HeadphoneVolume>().map(|(_, route)| route)
    }

    /// The route to write the active microphone's blend on, or `None` when it
    /// has none or is offline.
    #[must_use]
    pub fn current_mic_blend_route(&self) -> Option<&DeviceRoute> {
        self.writable::<MicBlend>().map(|(_, route)| route)
    }

    /// The route to write the active microphone's polar pattern on, or `None`
    /// when it has none or is offline.
    #[must_use]
    pub fn current_mic_pattern_route(&self) -> Option<&DeviceRoute> {
        self.writable::<MicPattern>().map(|(_, route)| route)
    }

    /// What the active microphone's gain control shows.
    #[must_use]
    pub fn current_mic_gain_load(&self) -> MicGainLoad {
        self.current_load::<MicGain>()
    }

    /// What the active microphone's mute control shows.
    #[must_use]
    pub fn current_mic_mute_load(&self) -> MicMuteLoad {
        self.current_load::<MicMute>()
    }

    /// What the active microphone's headphone volume control shows.
    #[must_use]
    pub fn current_headphone_volume_load(&self) -> HeadphoneVolumeLoad {
        self.current_load::<HeadphoneVolume>()
    }

    /// What the active microphone's blend control shows.
    #[must_use]
    pub fn current_mic_blend_load(&self) -> MicBlendLoad {
        self.current_load::<MicBlend>()
    }

    /// What the active microphone's polar pattern control shows.
    #[must_use]
    pub fn current_mic_pattern_load(&self) -> MicPatternLoad {
        self.current_load::<MicPattern>()
    }

    /// Write `gain` to the active microphone through the agent. The slider
    /// shows `gain` at once; the microphone's answer arrives as
    /// [`Self::apply_mic_gain_written`]. No-op when no device is selected, it
    /// has no gain, or it is offline.
    pub fn commit_mic_gain(&mut self, gain: MicGain) -> StateEvents {
        self.commit_mic_setting::<MicGain>(gain)
    }

    /// Mute (`true`) or unmute the active microphone through the agent. The
    /// switch shows the new state at once; the microphone's answer arrives as
    /// [`Self::apply_mic_mute_written`]. No-op when no device is selected, it
    /// has no mute, or it is offline.
    pub fn commit_mic_mute(&mut self, mute: bool) -> StateEvents {
        self.commit_mic_setting::<MicMute>(mute)
    }

    /// Write `volume` to the active microphone's headphone output through the
    /// agent. The slider shows `volume` at once; the microphone's answer
    /// arrives as [`Self::apply_headphone_volume_written`]. No-op when no
    /// device is selected, it has no headphone volume, or it is offline.
    pub fn commit_headphone_volume(&mut self, volume: HeadphoneVolume) -> StateEvents {
        self.commit_mic_setting::<HeadphoneVolume>(volume)
    }

    /// Write `blend` to the active microphone through the agent. The slider
    /// shows `blend` at once; the microphone's answer arrives as
    /// [`Self::apply_mic_blend_written`]. No-op when no device is selected, it
    /// has no blend, or it is offline.
    pub fn commit_mic_blend(&mut self, blend: MicBlend) -> StateEvents {
        self.commit_mic_setting::<MicBlend>(blend)
    }

    /// Select `pattern` on the active microphone through the agent. The picker
    /// shows `pattern` at once; the microphone's answer arrives as
    /// [`Self::apply_mic_pattern_written`]. No-op when no device is selected,
    /// it has no polar pattern, or it is offline.
    pub fn commit_mic_pattern(&mut self, pattern: MicPattern) -> StateEvents {
        self.commit_mic_setting::<MicPattern>(pattern)
    }

    /// The microphone's answer to the [`Self::commit_mic_gain`] write numbered
    /// `write`.
    pub fn apply_mic_gain_written(
        &mut self,
        key: &DeviceKey,
        write: WriteId,
        result: Result<MicGain, WriteError>,
    ) -> StateEvents {
        self.apply_mic_setting_written::<MicGain>(key, write, result)
    }

    /// The microphone's answer to the [`Self::commit_mic_mute`] write numbered
    /// `write`.
    pub fn apply_mic_mute_written(
        &mut self,
        key: &DeviceKey,
        write: WriteId,
        result: Result<bool, WriteError>,
    ) -> StateEvents {
        self.apply_mic_setting_written::<MicMute>(key, write, result)
    }

    /// The microphone's answer to the [`Self::commit_headphone_volume`] write
    /// numbered `write`.
    pub fn apply_headphone_volume_written(
        &mut self,
        key: &DeviceKey,
        write: WriteId,
        result: Result<HeadphoneVolume, WriteError>,
    ) -> StateEvents {
        self.apply_mic_setting_written::<HeadphoneVolume>(key, write, result)
    }

    /// The microphone's answer to the [`Self::commit_mic_blend`] write numbered
    /// `write`.
    pub fn apply_mic_blend_written(
        &mut self,
        key: &DeviceKey,
        write: WriteId,
        result: Result<MicBlend, WriteError>,
    ) -> StateEvents {
        self.apply_mic_setting_written::<MicBlend>(key, write, result)
    }

    /// The microphone's answer to the [`Self::commit_mic_pattern`] write
    /// numbered `write`.
    pub fn apply_mic_pattern_written(
        &mut self,
        key: &DeviceKey,
        write: WriteId,
        result: Result<MicPattern, WriteError>,
    ) -> StateEvents {
        self.apply_mic_setting_written::<MicPattern>(key, write, result)
    }

    /// Re-run `key`'s exhausted gain read, as its "click to retry" line asks.
    pub(crate) fn retry_mic_gain_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.retry_read::<MicGain>(key)
    }

    /// Re-run `key`'s exhausted mute read, as its "click to retry" line asks.
    pub(crate) fn retry_mic_mute_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.retry_read::<MicMute>(key)
    }

    /// Re-run `key`'s exhausted headphone volume read, as its "click to retry"
    /// line asks.
    pub(crate) fn retry_headphone_volume_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.retry_read::<HeadphoneVolume>(key)
    }

    /// Re-run `key`'s exhausted blend read, as its "click to retry" line asks.
    pub(crate) fn retry_mic_blend_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.retry_read::<MicBlend>(key)
    }

    /// Re-run `key`'s exhausted polar pattern read, as its "click to retry"
    /// line asks.
    pub(crate) fn retry_mic_pattern_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.retry_read::<MicPattern>(key)
    }

    /// The active microphone and the route to write its `T` on.
    fn writable<T: MicSetting>(&self) -> Option<(&DeviceRecord, &DeviceRoute)> {
        let record = self
            .current_record()
            .filter(|record| T::supported(record))?;
        Some((record, record.addressable_route()?))
    }

    fn commit_mic_setting<T: MicSetting>(&mut self, value: T) -> StateEvents {
        let events = self.for_current_device(StateEvent::MicrophoneChanged);
        let Some((key, route)) = self
            .writable::<T>()
            .map(|(record, route)| (record.device_key(), route.clone()))
        else {
            return events;
        };
        let write = self.pointer.reads.choose_microphone::<T>(&key, value);
        if !self.send_ipc(value.write(route, key.clone(), write)) {
            let unsent = Err(WriteError::AgentUnavailable);
            return self.apply_mic_setting_written::<T>(&key, write, unsent);
        }
        events
    }

    /// Only the newest choice made on the present connection waits for an
    /// answer; any other answer changes nothing. After a refusal the control
    /// returns to the microphone's last value while it is read again.
    fn apply_mic_setting_written<T: MicSetting>(
        &mut self,
        key: &DeviceKey,
        write: WriteId,
        result: Result<T, WriteError>,
    ) -> StateEvents {
        let answered =
            self.pointer
                .reads
                .answer_microphone::<T>(key, write, result.as_ref().ok().copied());
        if !answered {
            debug!(key = %key, setting = T::KIND, ?write, "microphone write is no longer current, ignoring its answer");
            return StateEvents::none();
        }
        if let Err(error) = result {
            warn!(%error, key = %key, setting = T::KIND, "microphone write did not land — re-reading the microphone");
        }
        StateEvent::MicrophoneChanged(key.clone()).into()
    }

    /// Read the active microphone's settings again, those whose read gave up
    /// included. Its knobs, mute button and pattern button change them
    /// without telling the host, so the window coming to the front asks for
    /// everything it shows. No-op unless the active device is an online
    /// microphone already being read: its return reads it again.
    pub(crate) fn refresh_current_microphone(&mut self) -> StateEvents {
        if let Some(key) = self.addressable_key() {
            self.pointer.reads.refresh_microphone(&key);
        }
        StateEvents::none()
    }

    /// Follow a change made on the active microphone itself while its page
    /// stays on screen. The microphone sends no report for its knobs or
    /// buttons, so the page asks again on a period. A read that gave up is
    /// left to its retry line: only a value on screen can be out of date.
    pub(crate) fn follow_current_microphone(&mut self) -> StateEvents {
        if let Some(key) = self.addressable_key() {
            self.pointer.reads.follow_microphone(&key);
        }
        StateEvents::none()
    }

    /// `None` while the active device is offline: its reads stay subscribed,
    /// but nothing answers them.
    fn addressable_key(&self) -> Option<DeviceKey> {
        self.current_record()
            .filter(|record| record.addressable_route().is_some())
            .map(DeviceRecord::device_key)
    }

    pub(super) fn load_current_microphone(&mut self, cx: &mut gpui::Context<Self>) {
        self.load_current::<MicGain>(cx);
        self.load_current::<MicMute>(cx);
        self.load_current::<HeadphoneVolume>(cx);
        self.load_current::<MicBlend>(cx);
        self.load_current::<MicPattern>(cx);
    }
}
