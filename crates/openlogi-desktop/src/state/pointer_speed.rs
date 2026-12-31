//! The saved setting and the mouse's own reading (HID++ `0x2205`) differ while
//! precision mode is on, because the agent then moves the pointer at
//! [`PointerSpeed::MIN`] and keeps the setting. So the slider shows the
//! setting, and shows the reading only for a mouse with no saved speed.
//!
//! A write ends precision mode on the mouse. A refusal marks the mouse refused,
//! because the slider keeps showing the saved setting. The mark stands until
//! the next write is sent, a reading matches the setting, or the mouse
//! reconnects.

use openlogi_core::hid::{PointerSpeed, WriteError};
use tracing::warn;

use super::device_key::DeviceKey;
use super::events::StateEvents;
use super::load::PointerSpeedLoad;
use super::{AppState, StateEvent};

impl AppState {
    /// Whether the active mouse scales its pointer with HID++ `0x2205`
    /// instead of adjustable DPI.
    #[must_use]
    pub fn current_pointer_speed_supported(&self) -> bool {
        self.current_record()
            .and_then(|record| record.capabilities)
            .is_some_and(|capabilities| capabilities.pointer_scaling)
    }

    /// What is known of the active mouse's pointer-speed reading.
    #[must_use]
    pub fn current_pointer_speed_load(&self) -> PointerSpeedLoad {
        self.current_load()
    }

    /// The speed the slider shows for the active mouse: its saved speed, or
    /// its reading when nothing is saved. `None` while it has neither.
    #[must_use]
    pub fn current_pointer_speed(&self) -> Option<PointerSpeed> {
        let record = self.current_record()?;
        record
            .persistent_config_key()
            .and_then(|key| self.config.device(key).pointer_speed)
            .or_else(|| match self.current_pointer_speed_load() {
                PointerSpeedLoad::Ready(speed) => Some(*speed),
                PointerSpeedLoad::Unknown
                | PointerSpeedLoad::Loading
                | PointerSpeedLoad::Failed(_)
                | PointerSpeedLoad::Unsupported(_) => None,
            })
    }

    /// The slider then shows a speed the mouse does not move at.
    #[must_use]
    pub fn current_pointer_speed_refused(&self) -> bool {
        let Some(record) = self.current_record() else {
            return false;
        };
        if !self
            .pointer
            .refused_pointer_speeds
            .contains(&record.device_key())
        {
            return false;
        }
        let Some(saved) = record
            .persistent_config_key()
            .and_then(|key| self.config.device(key).pointer_speed)
        else {
            // With nothing saved the slider shows the reading itself.
            return false;
        };
        match self.current_pointer_speed_load() {
            PointerSpeedLoad::Ready(reading) => *reading != saved,
            PointerSpeedLoad::Unknown
            | PointerSpeedLoad::Loading
            | PointerSpeedLoad::Failed(_)
            | PointerSpeedLoad::Unsupported(_) => true,
        }
    }

    /// Persist `speed` for the active mouse and write it through the agent.
    /// The slider shows `speed` at once; the mouse's read-back arrives as
    /// [`Self::apply_pointer_speed_written`]. No-op when no device is
    /// selected or it has no `0x2205`.
    pub fn commit_pointer_speed(&mut self, speed: PointerSpeed) -> StateEvents {
        let events = self.for_current_device(StateEvent::PointerSpeedChanged);
        if !self.current_pointer_speed_supported() {
            return events;
        }
        let Some(record) = self.current_record() else {
            return events;
        };
        let device_key = record.device_key();
        let persistent_key = record.persistent_config_key().map(str::to_string);
        let route = record.route.clone();
        if let Some(persistent_key) = persistent_key {
            self.config.edit(|config| {
                config.edit_device(&persistent_key, |device| device.pointer_speed = Some(speed));
            });
            if !self.persist_and_reload("pointer speed") {
                return events;
            }
        }
        let Some(route) = route else {
            return events;
        };
        self.pointer.refused_pointer_speeds.remove(&device_key);
        self.pointer.reads.set_ready(&device_key, speed);
        let write = self.begin_device_write::<PointerSpeed>(&device_key);
        self.send_ipc(crate::services::ipc::SetPointerSpeed {
            route,
            speed,
            key: device_key,
            write,
        });
        events
    }

    /// When the mouse refused or could not be reached, it is asked again so the
    /// optimistic value does not stand in for its own.
    pub fn apply_pointer_speed_written(
        &mut self,
        key: &DeviceKey,
        write: super::WriteId,
        result: Result<PointerSpeed, WriteError>,
    ) -> StateEvents {
        if !self.finish_device_write::<PointerSpeed>(key, write) {
            return StateEvents::none();
        }
        match result {
            Ok(speed) => {
                self.pointer.refused_pointer_speeds.remove(key);
                self.pointer.reads.set_ready(key, speed);
            }
            Err(error) => {
                warn!(%error, key = %key, "pointer-speed write did not land — re-reading the mouse");
                self.pointer.refused_pointer_speeds.insert(key.clone());
                self.pointer.reads.refresh::<PointerSpeed>(key);
            }
        }
        StateEvent::PointerSpeedChanged(key.clone()).into()
    }

    pub(crate) fn retry_pointer_speed_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.retry_read::<PointerSpeed>(key)
    }

    /// The agent writes the saved speed again when a mouse connects, so a refused
    /// write no longer stands, and the mouse is read again so the slider follows
    /// it.
    pub(super) fn pointer_speed_reconnected(&mut self, key: &DeviceKey) {
        self.pointer.refused_pointer_speeds.remove(key);
        self.pointer.reads.refresh::<PointerSpeed>(key);
    }
}
