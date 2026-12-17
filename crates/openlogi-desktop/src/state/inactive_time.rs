//! Headset inactive time: how many minutes of silence the headset waits
//! before it auto-sleeps.
//!
//! The headset stores the value itself and keeps it across power cycles, so
//! nothing is persisted here. The reading is the swr-backed device query the
//! device-read service owns, and the slider shows it.
//!
//! A release of the slider writes the headset. Its answer is the minutes the
//! headset confirms. A refusal reads the headset again, so the slider returns
//! to the headset's own value.

use openlogi_core::hid::{DeviceRoute, WriteError};
use tracing::{debug, warn};

use super::device_key::DeviceKey;
use super::devices::DeviceRecord;
use super::events::StateEvents;
use super::load::InactiveTimeLoad;
use super::{AppState, StateEvent};

impl AppState {
    /// Whether the active device is a headset with an inactive-time control.
    #[must_use]
    pub fn current_inactive_time_supported(&self) -> bool {
        self.current_record().is_some_and(has_inactive_time)
    }

    /// The route to write the active headset's inactive time on, or `None`
    /// when it has no control or is offline. A wireless headset that is
    /// switched off keeps its dongle's route, so the route alone does not say
    /// it answers.
    #[must_use]
    pub fn current_inactive_time_route(&self) -> Option<&DeviceRoute> {
        self.writable_inactive_time().map(|(_, route)| route)
    }

    fn writable_inactive_time(&self) -> Option<(&DeviceRecord, &DeviceRoute)> {
        let record = self
            .current_record()
            .filter(|record| has_inactive_time(record))?;
        Some((record, record.addressable_route()?))
    }

    /// What is known of the active headset's inactive-time reading.
    #[must_use]
    pub fn current_inactive_time_load(&self) -> InactiveTimeLoad {
        self.current_record()
            .and_then(|record| self.pointer.reads.inactive_time_load(&record.device_key()))
            .cloned()
            .unwrap_or_default()
    }

    /// Write `minutes` to the active headset through the agent. The slider
    /// shows `minutes` at once; the headset's confirmation arrives as
    /// [`Self::apply_inactive_time_written`]. No-op when no device is selected,
    /// it has no control, or it is offline.
    pub fn commit_inactive_time(&mut self, minutes: u8) -> StateEvents {
        let events = self.for_current_device(StateEvent::InactiveTimeChanged);
        let Some((key, route)) = self
            .writable_inactive_time()
            .map(|(record, route)| (record.device_key(), route.clone()))
        else {
            return events;
        };
        self.pointer.reads.set_inactive_time_ready(&key, minutes);
        let write = self.pointer.next_inactive_time_write;
        self.pointer.next_inactive_time_write = write.saturating_add(1);
        self.pointer
            .pending_inactive_time_writes
            .insert(key.clone(), write);
        self.send_ipc(crate::services::ipc::SetInactiveTime {
            route,
            minutes,
            key,
            write,
        });
        events
    }

    /// The headset's answer to a [`Self::commit_inactive_time`] write: show
    /// the confirmed minutes, or — when the headset refused or could not be
    /// reached — read it again so the optimistic value does not stand in for
    /// its own.
    ///
    /// Each release is its own IPC call, so answers can arrive out of order;
    /// only the answer to the newest write still pending for `key` counts.
    pub fn apply_inactive_time_written(
        &mut self,
        key: &DeviceKey,
        write: u64,
        result: Result<u8, WriteError>,
    ) -> StateEvents {
        if self.pointer.pending_inactive_time_writes.get(key) != Some(&write) {
            debug!(key = %key, write, "a newer inactive-time write is pending — ignoring this answer");
            return StateEvents::none();
        }
        self.pointer.pending_inactive_time_writes.remove(key);
        match result {
            Ok(minutes) => self.pointer.reads.set_inactive_time_ready(key, minutes),
            Err(error) => {
                warn!(%error, key = %key, "inactive-time write did not land — re-reading the headset");
                self.pointer.reads.refresh_inactive_time(key);
            }
        }
        StateEvent::InactiveTimeChanged(key.clone()).into()
    }

    /// Re-run `key`'s exhausted inactive-time read — the "click to retry"
    /// affordance on a [`InactiveTimeLoad::Failed`] headset.
    pub(crate) fn retry_inactive_time_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.pointer.reads.retry_inactive_time(key);
        StateEvent::InactiveTimeChanged(key.clone()).into()
    }

    /// `key`'s headset came back online: read it again in case another host
    /// changed its value.
    pub(super) fn inactive_time_reconnected(&mut self, key: &DeviceKey) {
        self.pointer.reads.refresh_inactive_time(key);
    }

    pub(super) fn load_current_inactive_time(&mut self, cx: &mut gpui::Context<Self>) {
        let Some((key, route)) = self
            .current_record()
            .filter(|record| has_inactive_time(record))
            .and_then(|record| Some((record.device_key(), record.route.clone()?)))
        else {
            return;
        };
        debug!(key = %key, "reading the headset's inactive time");
        self.pointer
            .reads
            .ensure_inactive_time(key, route, self.ipc_sender(), cx);
    }
}

fn has_inactive_time(record: &DeviceRecord) -> bool {
    record
        .headset_capabilities
        .is_some_and(|capabilities| capabilities.inactive_time)
}
