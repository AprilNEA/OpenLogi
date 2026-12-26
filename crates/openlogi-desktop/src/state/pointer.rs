//! Pointer-device query and active-editor state.

use std::collections::{HashMap, HashSet};

use openlogi_core::hid::Dpi;
use swr_core::{Runtime, SwrClient};

use crate::services::device_reads::DeviceReads;

use super::device_key::DeviceKey;
use super::{AppState, DEFAULT_DPI};

pub(super) struct PointerState {
    pub(super) dpi: Dpi,
    pub(super) reads: DeviceReads,
    pub(super) next_smartshift_write_id: u64,
    pub(super) dpi_writes: DpiWrites,
    /// The mice whose last pointer-speed write the mouse refused or the agent
    /// could not deliver.
    pub(super) refused_pointer_speeds: HashSet<DeviceKey>,
    /// The devices whose last press-force write the device refused or the
    /// agent could not deliver.
    pub(super) refused_force_sensing: HashSet<DeviceKey>,
    /// The newest press-force write sent to each device whose answer has not
    /// arrived yet. Only that write's answer may change the shown force or
    /// save it.
    pub(super) pending_force_sensing_writes: HashMap<DeviceKey, u64>,
    pub(super) next_force_sensing_write: u64,
}

impl Default for PointerState {
    fn default() -> Self {
        Self {
            dpi: DEFAULT_DPI,
            reads: DeviceReads::default(),
            next_smartshift_write_id: 0,
            dpi_writes: DpiWrites::default(),
            refused_pointer_speeds: HashSet::new(),
            refused_force_sensing: HashSet::new(),
            pending_force_sensing_writes: HashMap::new(),
            next_force_sensing_write: 0,
        }
    }
}

impl AppState {
    pub(crate) fn connect_device_reads(
        &mut self,
        client: SwrClient,
        runtime: std::sync::Arc<dyn Runtime>,
    ) {
        self.pointer.reads.connect(client.clone(), runtime.clone());
        self.disable_keys_reads.connect(client, runtime);
    }
}

/// Tickets from before a reset must never persist the old device settings.
#[derive(Default)]
pub(super) struct DpiWrites {
    devices: HashMap<DeviceKey, DpiWriteState>,
    next: u64,
}

#[derive(Clone, Copy)]
enum DpiWriteState {
    Idle { generation: u64 },
    Pending { generation: u64, newest: u64 },
}

#[derive(Clone, Copy)]
enum DpiWriteEvent {
    Start(u64),
    Reply(u64),
    Reset,
}

impl DpiWriteState {
    fn first_ticket(self) -> u64 {
        match self {
            Self::Idle { generation } | Self::Pending { generation, .. } => generation,
        }
    }

    fn newest(self) -> Option<u64> {
        match self {
            Self::Idle { .. } => None,
            Self::Pending { newest, .. } => Some(newest),
        }
    }
}

impl DpiWrites {
    fn transition(&mut self, key: &DeviceKey, event: DpiWriteEvent) -> DpiWriteState {
        let state = self
            .devices
            .entry(key.clone())
            .or_insert(DpiWriteState::Idle { generation: 0 });
        let previous = *state;
        let generation = previous.first_ticket();
        *state = match event {
            DpiWriteEvent::Start(newest) => DpiWriteState::Pending { generation, newest },
            DpiWriteEvent::Reset => DpiWriteState::Idle {
                generation: self.next,
            },
            DpiWriteEvent::Reply(write) if previous.newest() == Some(write) => {
                DpiWriteState::Idle { generation }
            }
            DpiWriteEvent::Reply(_) => previous,
        };
        previous
    }

    pub(super) fn pending(&self, key: &DeviceKey) -> bool {
        matches!(self.devices.get(key), Some(DpiWriteState::Pending { .. }))
    }

    pub(super) fn start(&mut self, key: &DeviceKey) -> u64 {
        let write = self.next;
        self.next += 1;
        self.transition(key, DpiWriteEvent::Start(write));
        write
    }

    pub(super) fn reset(&mut self, key: &DeviceKey) -> bool {
        self.transition(key, DpiWriteEvent::Reset)
            .newest()
            .is_some()
    }

    /// Older replies in this generation still record the device's actual value.
    pub(super) fn finish(&mut self, key: &DeviceKey, write: u64) -> Option<bool> {
        let previous = self.transition(key, DpiWriteEvent::Reply(write));
        (write >= previous.first_ticket()).then_some(previous.newest() == Some(write))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_replies_stay_invalid_across_new_writes_and_repeated_resets() {
        let mut writes = DpiWrites::default();
        let key = DeviceKey::from("mouse");
        let before = writes.start(&key);
        assert!(writes.reset(&key));
        assert_eq!(writes.finish(&key, before), None);
        let after = writes.start(&key);
        assert_eq!(writes.finish(&key, before), None);
        assert!(writes.pending(&key));
        assert!(writes.reset(&key));
        assert!(!writes.reset(&key));
        assert_eq!(writes.finish(&key, after), None);
        let latest = writes.start(&key);
        assert_eq!(writes.finish(&key, latest), Some(true));
    }
}
