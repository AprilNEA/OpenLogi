use std::collections::HashSet;

use openlogi_core::hid::Dpi;
use swr_core::{Runtime, SwrClient};

use crate::services::device_reads::DeviceReads;

use super::device_key::DeviceKey;
use super::{AppState, DEFAULT_DPI};

pub(super) struct PointerState {
    pub(super) dpi: Dpi,
    pub(super) reads: DeviceReads,
    /// Also holds a mouse whose write the agent could not deliver.
    pub(super) refused_pointer_speeds: HashSet<DeviceKey>,
    /// Also holds a device whose write the agent could not deliver.
    pub(super) refused_force_sensing: HashSet<DeviceKey>,
    /// Keypads whose newest display-key brightness write did not land: the
    /// keypad refused it, or the agent could not deliver it.
    pub(super) refused_key_brightness: HashSet<DeviceKey>,
}

impl Default for PointerState {
    fn default() -> Self {
        Self {
            dpi: DEFAULT_DPI,
            reads: DeviceReads::default(),
            refused_pointer_speeds: HashSet::new(),
            refused_force_sensing: HashSet::new(),
            refused_key_brightness: HashSet::new(),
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
