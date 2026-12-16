//! Headset auto-sleep timeout.
//!
//! The headset stores the timeout itself, so nothing is persisted here. The
//! reading is the swr-backed device query the device-read service owns.
//! Choosing a timeout writes the headset; a refusal reads it again, so the
//! control returns to the headset's own timeout.

use openlogi_core::hid::{AutoSleep, DeviceRoute, WriteError};
use tracing::{debug, warn};

use super::device_key::DeviceKey;
use super::devices::DeviceRecord;
use super::events::StateEvents;
use super::load::AutoSleepLoad;
use super::{AppState, StateEvent};

impl AppState {
    /// Whether the active device is a headset with HID++ `0x0108`.
    #[must_use]
    pub fn current_auto_sleep_supported(&self) -> bool {
        self.current_record().is_some_and(has_auto_sleep)
    }

    /// The route to write the active headset's auto-sleep timeout on, or `None`
    /// when it has no `0x0108` or is offline.
    #[must_use]
    pub fn current_auto_sleep_route(&self) -> Option<&DeviceRoute> {
        let record = self
            .current_record()
            .filter(|record| record.is_online() && has_auto_sleep(record))?;
        record.route.as_ref()
    }

    /// What is known of the active headset's auto-sleep timeout.
    #[must_use]
    pub fn current_auto_sleep_load(&self) -> AutoSleepLoad {
        self.current_record()
            .and_then(|record| self.pointer.reads.auto_sleep_load(&record.device_key()))
            .cloned()
            .unwrap_or_default()
    }

    /// Set the active headset's auto-sleep timeout. The timeout shows at once;
    /// the headset's read-back arrives as [`Self::apply_auto_sleep_written`].
    /// No-op without an online headset.
    pub fn commit_auto_sleep(&mut self, timeout: AutoSleep) -> StateEvents {
        let events = self.for_current_device(StateEvent::AutoSleepChanged);
        let Some(route) = self.current_auto_sleep_route().cloned() else {
            return events;
        };
        let Some(key) = self.current_record().map(DeviceRecord::device_key) else {
            return events;
        };
        self.pointer.reads.set_auto_sleep_ready(&key, timeout);
        let write = self.pointer.next_audio_write;
        self.pointer.next_audio_write = write.saturating_add(1);
        self.pointer
            .pending_auto_sleep_writes
            .insert(key.clone(), write);
        self.send_ipc(crate::services::ipc::SetAutoSleep {
            route,
            timeout,
            key,
            write,
        });
        events
    }

    /// The headset's answer to auto-sleep write `write`: show the timeout it
    /// read back, or read it again when the write did not land. An answer to
    /// a write a newer one replaced changes nothing; the newer answer will.
    pub fn apply_auto_sleep_written(
        &mut self,
        key: &DeviceKey,
        write: u64,
        result: Result<AutoSleep, WriteError>,
    ) -> StateEvents {
        if self.pointer.pending_auto_sleep_writes.get(key) != Some(&write) {
            debug!(key = %key, write, "answer to a replaced auto-sleep write ignored");
            return StateEvents::none();
        }
        self.pointer.pending_auto_sleep_writes.remove(key);
        match result {
            Ok(timeout) => self.pointer.reads.set_auto_sleep_ready(key, timeout),
            Err(error) => {
                warn!(%error, key = %key, "auto-sleep write did not land — re-reading the headset");
                self.pointer.reads.refresh_auto_sleep(key);
            }
        }
        StateEvent::AutoSleepChanged(key.clone()).into()
    }

    /// Re-run `key`'s exhausted auto-sleep read.
    pub(crate) fn retry_auto_sleep_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.pointer.reads.retry_auto_sleep(key);
        StateEvent::AutoSleepChanged(key.clone()).into()
    }

    pub(super) fn load_current_auto_sleep(&mut self, cx: &mut gpui::Context<Self>) {
        let Some((key, route)) = self
            .current_record()
            .filter(|record| has_auto_sleep(record))
            .and_then(|record| Some((record.device_key(), record.route.clone()?)))
        else {
            return;
        };
        debug!(key = %key, "reading the headset's auto-sleep timeout");
        self.pointer
            .reads
            .ensure_auto_sleep(key, route, self.ipc_sender(), cx);
    }
}

fn has_auto_sleep(record: &DeviceRecord) -> bool {
    record
        .capabilities
        .is_some_and(|capabilities| capabilities.auto_sleep)
}
