//! Brightness of a keypad's display keys (HID++ `0x8040`), such as the MX
//! Creative Keypad's LCD keys: the keypad's reading and the persisted
//! preference.
//!
//! The *reading* is the swr-backed device query the device-read service
//! owns: the brightness the keys show now, as a percentage of the range the
//! keypad reports. The slider shows it. The *setting* is `config.toml`'s
//! per-device `key_display_brightness`, which the agent writes again when
//! the keypad reconnects.
//!
//! A release of the slider writes the keypad through the agent, as the
//! press force does ([`super::force_sensing`]). Only the answer to the
//! newest write counts: when the keypad reads back the brightness that
//! write asked for, it is saved, so a refused or superseded write never
//! becomes the setting. A refusal sends the query back to the keypad and
//! marks it refused until the next write lands or the keypad reconnects.

use openlogi_core::config::{ConfigKey, KeyDisplayBrightness};
use openlogi_core::hid::{DeviceRoute, WriteError};
use tracing::{debug, warn};

use super::devices::DeviceRecord;
use super::events::StateEvents;
use super::load::KeyBrightnessLoad;
use super::{AppState, StateEvent};

impl AppState {
    /// Whether the selected device measured a settable display-key
    /// brightness (HID++ `0x8040`). Being a keypad is not enough: the
    /// control shows only once the device has reported the feature.
    #[must_use]
    pub fn current_key_brightness_supported(&self) -> bool {
        self.current_record().is_some_and(has_key_brightness)
    }

    /// Whether a release of the brightness slider can reach the active
    /// keypad now: it measured `0x8040` and is online on a route. An offline
    /// keypad's slider is not offered — the app says why instead — since a
    /// release could neither be written nor saved.
    #[must_use]
    pub fn current_key_brightness_writable(&self) -> bool {
        self.writable_key_brightness().is_some()
    }

    /// The active keypad's device key and the route its brightness is
    /// written on, when [`Self::current_key_brightness_writable`].
    fn writable_key_brightness(&self) -> Option<(ConfigKey, DeviceRoute)> {
        let record = self
            .current_record()
            .filter(|record| has_key_brightness(record))?;
        Some((record.device_key(), record.addressable_route()?.clone()))
    }

    /// What is known of the active keypad's brightness reading.
    #[must_use]
    pub fn current_key_brightness_load(&self) -> KeyBrightnessLoad {
        self.current_record()
            .and_then(|record| self.pointer.reads.load(&record.device_key()))
            .cloned()
            .unwrap_or_default()
    }

    /// The brightness the slider shows for the active keypad: its reading
    /// once in, else the saved level, else `None` while neither is known.
    #[must_use]
    pub fn current_key_brightness(&self) -> Option<KeyDisplayBrightness> {
        match self.current_key_brightness_load() {
            KeyBrightnessLoad::Ready(brightness) => Some(*brightness),
            KeyBrightnessLoad::Unknown
            | KeyBrightnessLoad::Loading
            | KeyBrightnessLoad::Failed(_)
            | KeyBrightnessLoad::Unsupported(_) => self
                .current_record()
                .and_then(|record| self.device_key_display_brightness(&record.config_key)),
        }
    }

    /// Whether the active keypad refused its last brightness write, or the
    /// agent could not deliver it. The slider then shows the brightness the
    /// keypad read back, not the one asked for.
    #[must_use]
    pub fn current_key_brightness_refused(&self) -> bool {
        self.current_record().is_some_and(|record| {
            self.pointer
                .refused_key_brightness
                .contains(&record.device_key())
        })
    }

    /// Write `brightness` to the active keypad through the agent. The slider
    /// shows it at once; the keypad's read-back arrives as
    /// [`Self::apply_key_brightness_written`], which saves it if this is
    /// still the newest write and the keypad took it. No-op unless
    /// [`Self::current_key_brightness_writable`].
    pub fn commit_key_brightness(&mut self, brightness: KeyDisplayBrightness) -> StateEvents {
        let events = self.for_current_device(StateEvent::KeyBrightnessChanged);
        let Some((key, route)) = self.writable_key_brightness() else {
            debug!(%brightness, "no keypad with display-key brightness — ignoring the release");
            return events;
        };
        self.pointer.refused_key_brightness.remove(&key);
        self.pointer.reads.set_ready(&key, brightness);
        let write = self.begin_device_write::<KeyDisplayBrightness>(&key);
        self.send_ipc(crate::services::ipc::SetKeyBrightness {
            route,
            brightness,
            key,
            write,
        });
        events
    }

    /// The keypad's answer to the [`Self::commit_key_brightness`] write
    /// identified by `write`, which asked for `brightness`.
    ///
    /// Only the newest write's answer counts; an older one changes nothing,
    /// so the slider stays on the newer release. An `Ok` is saved only when
    /// the keypad reads back `brightness`; any other reading is shown and
    /// nothing is saved. A write the agent superseded before its turn — by
    /// its own reload or reconnect write — answers
    /// [`WriteError::WriteSuperseded`]: nothing is saved, it is no refusal,
    /// and the keypad is read again. When the keypad refused or could not be
    /// reached, it is asked again so the optimistic value does not stand in
    /// for its own, and marked refused for
    /// [`Self::current_key_brightness_refused`].
    pub fn apply_key_brightness_written(
        &mut self,
        key: &ConfigKey,
        write: super::WriteId,
        brightness: KeyDisplayBrightness,
        result: Result<KeyDisplayBrightness, WriteError>,
    ) -> StateEvents {
        if !self.finish_device_write::<KeyDisplayBrightness>(key, write) {
            debug!(key = %key, ?write, %brightness, "a newer brightness write is pending — ignoring this answer");
            return StateEvents::none();
        }
        match result {
            Ok(read) => {
                self.pointer.reads.set_ready(key, read);
                if read == brightness {
                    self.save_key_brightness(key, brightness);
                } else {
                    debug!(key = %key, requested = %brightness, actual = %read, "the keypad shows another brightness — not saving the request");
                }
            }
            // A newer write — the agent's own reload or reconnect write —
            // decides the level: nothing was written, and nothing refused.
            Err(WriteError::WriteSuperseded { .. }) => {
                debug!(key = %key, %brightness, "a newer brightness write superseded this one — re-reading the keypad");
                self.pointer.reads.refresh::<KeyDisplayBrightness>(key);
            }
            Err(error) => {
                warn!(%error, key = %key, "display-key brightness write did not land — re-reading the keypad");
                self.pointer.refused_key_brightness.insert(key.clone());
                self.pointer.reads.refresh::<KeyDisplayBrightness>(key);
            }
        }
        StateEvent::KeyBrightnessChanged(key.clone()).into()
    }

    /// `key`'s keypad came back online. The agent writes the saved
    /// brightness again when a keypad connects, so a refused write no longer
    /// stands, and the keypad is read again so the slider follows it.
    pub(super) fn key_brightness_reconnected(&mut self, key: &ConfigKey) {
        self.pointer.refused_key_brightness.remove(key);
        self.pointer.reads.refresh::<KeyDisplayBrightness>(key);
    }

    /// Save `brightness` as `key`'s display-key brightness when the device
    /// persists settings and the level differs from the saved one.
    fn save_key_brightness(&mut self, key: &ConfigKey, brightness: KeyDisplayBrightness) {
        let Some(persistent_key) = self
            .devices
            .records
            .iter()
            .find(|record| &record.config_key == key)
            .and_then(DeviceRecord::persistent_config_key)
            .cloned()
        else {
            return;
        };
        if self.config.device(&persistent_key).key_display_brightness == Some(brightness) {
            return;
        }
        self.config.edit(|config| {
            config.edit_device(&persistent_key, |device| {
                device.key_display_brightness = Some(brightness);
            });
        });
        self.persist_and_reload("key display brightness");
    }
}

fn has_key_brightness(record: &DeviceRecord) -> bool {
    record
        .capabilities
        .is_some_and(|capabilities| capabilities.key_brightness)
}
