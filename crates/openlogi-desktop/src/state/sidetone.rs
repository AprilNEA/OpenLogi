//! The headset stores the level itself and keeps it across power cycles, so
//! nothing is persisted here.
//!
//! A refusal reads the headset again, so the slider returns to the headset's
//! own level; as for a mouse with no saved pointer speed, nothing else needs
//! marking.

use openlogi_core::hid::{DeviceRoute, SidetoneLevel, WriteError};
use tracing::warn;

use super::devices::DeviceRecord;
use super::events::StateEvents;
use super::load::SidetoneLoad;
use super::{AppState, StateEvent};
use openlogi_core::config::ConfigKey;

impl AppState {
    /// Whether the active device is a headset with HID++ `0x8300` sidetone.
    #[must_use]
    pub fn current_sidetone_supported(&self) -> bool {
        self.current_record().is_some_and(has_sidetone)
    }

    /// A wireless headset that is switched off keeps its dongle's route, so the
    /// route alone does not say it answers.
    #[must_use]
    pub fn current_sidetone_route(&self) -> Option<&DeviceRoute> {
        self.writable_sidetone().map(|(_, route)| route)
    }

    fn writable_sidetone(&self) -> Option<(&DeviceRecord, &DeviceRoute)> {
        let record = self
            .current_record()
            .filter(|record| has_sidetone(record))?;
        Some((record, record.addressable_route()?))
    }

    /// What is known of the active headset's sidetone reading.
    #[must_use]
    pub fn current_sidetone_load(&self) -> SidetoneLoad {
        self.current_load()
    }

    /// Write `level` to the active headset through the agent. The slider
    /// shows `level` at once; the headset's confirmation arrives as
    /// [`Self::apply_sidetone_written`]. No-op when no device is selected,
    /// it has no `0x8300`, or it is offline.
    pub fn commit_sidetone(&mut self, level: SidetoneLevel) -> StateEvents {
        let events = self.for_current_device(StateEvent::SidetoneChanged);
        let Some((key, route)) = self
            .writable_sidetone()
            .map(|(record, route)| (record.device_key(), route.clone()))
        else {
            return events;
        };
        self.pointer.reads.set_ready(&key, level);
        let write = self.begin_device_write::<SidetoneLevel>(&key);
        self.send_ipc(crate::services::ipc::SetSidetone {
            route,
            level,
            key,
            write,
        });
        events
    }

    /// The headset's answer to a [`Self::commit_sidetone`] write: show the
    /// confirmed level, or — when the headset refused or could not be
    /// reached — read it again so the optimistic value does not stand in for
    /// its own.
    pub fn apply_sidetone_written(
        &mut self,
        key: &ConfigKey,
        write: super::WriteId,
        result: Result<SidetoneLevel, WriteError>,
    ) -> StateEvents {
        if !self.finish_device_write::<SidetoneLevel>(key, write) {
            return StateEvents::none();
        }
        match result {
            Ok(level) => self.pointer.reads.set_ready(key, level),
            Err(error) => {
                warn!(%error, key = %key, "sidetone write did not land — re-reading the headset");
                self.pointer.reads.refresh::<SidetoneLevel>(key);
            }
        }
        StateEvent::SidetoneChanged(key.clone()).into()
    }

    pub(crate) fn retry_sidetone_read(&mut self, key: &ConfigKey) -> StateEvents {
        self.retry_read::<SidetoneLevel>(key)
    }

    /// Read again in case another host changed its level.
    pub(super) fn sidetone_reconnected(&mut self, key: &ConfigKey) {
        self.pointer.reads.refresh::<SidetoneLevel>(key);
    }
}

fn has_sidetone(record: &DeviceRecord) -> bool {
    record
        .capabilities
        .is_some_and(|capabilities| capabilities.sidetone)
}
