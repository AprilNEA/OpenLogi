//! Which LOGI VOICE effects a headset has, and whether each is on.
//!
//! The headset stores the switches itself, so nothing is persisted here. The
//! reading is the swr-backed device query the device-read service owns.
//! Flipping a switch writes that one effect; a refusal reads the headset
//! again, so the switch returns to the headset's own state.

use std::sync::Arc;

use openlogi_core::hid::{DeviceRoute, LogiVoiceEffect, LogiVoiceEffects, WriteError};
use tracing::{debug, warn};

use super::device_key::DeviceKey;
use super::devices::DeviceRecord;
use super::events::StateEvents;
use super::load::{Load, LogiVoiceEffectsLoad};
use super::{AppState, StateEvent};

impl AppState {
    /// Whether the active device is a headset with any of HID++
    /// `0x0901`–`0x0907`.
    #[must_use]
    pub fn current_logi_voice_effects_supported(&self) -> bool {
        self.current_record().is_some_and(has_logi_voice_effects)
    }

    /// The route to switch the active headset's LOGI VOICE effects on, or
    /// `None` when it has none or is offline.
    #[must_use]
    pub fn current_logi_voice_effects_route(&self) -> Option<&DeviceRoute> {
        let record = self
            .current_record()
            .filter(|record| record.is_online() && has_logi_voice_effects(record))?;
        record.route.as_ref()
    }

    /// What is known of the active headset's LOGI VOICE effects.
    #[must_use]
    pub fn current_logi_voice_effects_load(&self) -> LogiVoiceEffectsLoad {
        self.current_record()
            .and_then(|record| {
                self.pointer
                    .reads
                    .logi_voice_effects_load(&record.device_key())
            })
            .cloned()
            .unwrap_or_default()
    }

    /// Switch one of the active headset's LOGI VOICE effects. The switch shows
    /// at once; the headset's answer arrives as
    /// [`Self::apply_logi_voice_effect_written`]. No-op without an online
    /// headset whose effects have been read.
    pub fn commit_logi_voice_effect(
        &mut self,
        effect: LogiVoiceEffect,
        enabled: bool,
    ) -> StateEvents {
        let events = self.for_current_device(StateEvent::LogiVoiceEffectsChanged);
        let Some(route) = self.current_logi_voice_effects_route().cloned() else {
            return events;
        };
        let Some(key) = self.current_record().map(DeviceRecord::device_key) else {
            return events;
        };
        let Some(shown) = self.shown_logi_voice_effects(&key) else {
            return events;
        };
        self.pointer
            .reads
            .set_logi_voice_effects_ready(&key, with_switch(&shown, effect, enabled));
        let write = self.pointer.next_audio_write;
        self.pointer.next_audio_write = write.saturating_add(1);
        self.pointer
            .pending_logi_voice_effect_writes
            .insert((key.clone(), effect), write);
        self.send_ipc(crate::services::ipc::SetLogiVoiceEffect {
            route,
            effect,
            enabled,
            key,
            write,
        });
        events
    }

    /// The headset's answer to write `write` of `effect`: show the state the
    /// headset read back for it, or read the headset again when the write
    /// did not land. Only that effect changes, so a switch of another effect
    /// still waiting for its answer keeps showing. An answer to a write a
    /// newer switch of the same effect replaced changes nothing.
    pub fn apply_logi_voice_effect_written(
        &mut self,
        key: &DeviceKey,
        effect: LogiVoiceEffect,
        write: u64,
        result: Result<bool, WriteError>,
    ) -> StateEvents {
        let pending = (key.clone(), effect);
        if self.pointer.pending_logi_voice_effect_writes.get(&pending) != Some(&write) {
            debug!(key = %key, ?effect, write, "answer to a replaced LOGI VOICE effect write ignored");
            return StateEvents::none();
        }
        self.pointer
            .pending_logi_voice_effect_writes
            .remove(&pending);
        match result {
            Ok(enabled) => {
                if let Some(shown) = self.shown_logi_voice_effects(key) {
                    self.pointer
                        .reads
                        .set_logi_voice_effects_ready(key, with_switch(&shown, effect, enabled));
                }
            }
            Err(error) => {
                warn!(%error, key = %key, ?effect, "LOGI VOICE effect write did not land — re-reading the headset");
                self.pointer.reads.refresh_logi_voice_effects(key);
            }
        }
        StateEvent::LogiVoiceEffectsChanged(key.clone()).into()
    }

    fn shown_logi_voice_effects(&self, key: &DeviceKey) -> Option<Arc<LogiVoiceEffects>> {
        match self.pointer.reads.logi_voice_effects_load(key)? {
            Load::Ready(effects) => Some(Arc::clone(effects)),
            _ => None,
        }
    }

    /// Re-run `key`'s exhausted LOGI VOICE effects read.
    pub(crate) fn retry_logi_voice_effects_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.pointer.reads.retry_logi_voice_effects(key);
        StateEvent::LogiVoiceEffectsChanged(key.clone()).into()
    }

    pub(super) fn load_current_logi_voice_effects(&mut self, cx: &mut gpui::Context<Self>) {
        let Some((key, route)) = self
            .current_record()
            .filter(|record| has_logi_voice_effects(record))
            .and_then(|record| Some((record.device_key(), record.route.clone()?)))
        else {
            return;
        };
        debug!(key = %key, "reading the headset's LOGI VOICE effects");
        self.pointer
            .reads
            .ensure_logi_voice_effects(key, route, self.ipc_sender(), cx);
    }
}

fn has_logi_voice_effects(record: &DeviceRecord) -> bool {
    record
        .capabilities
        .is_some_and(|capabilities| capabilities.logi_voice_effects)
}

/// `effects` with `effect` switched to `enabled`.
fn with_switch(
    effects: &LogiVoiceEffects,
    effect: LogiVoiceEffect,
    enabled: bool,
) -> LogiVoiceEffects {
    let effects = effects
        .effects
        .iter()
        .map(|&(candidate, on)| (candidate, if candidate == effect { enabled } else { on }))
        .collect();
    LogiVoiceEffects { effects }
}
