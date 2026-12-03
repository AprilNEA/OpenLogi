use std::collections::{HashMap, HashSet};

use openlogi_core::hid::Dpi;
use swr_core::{Runtime, SwrClient};

use crate::services::device_reads::DeviceReads;

use super::microphone::MicSetting;
use super::{AppState, DEFAULT_DPI, WriteId};
use openlogi_core::config::ConfigKey;

pub(super) struct PointerState {
    pub(super) dpi: Dpi,
    pub(super) reads: DeviceReads,
    /// Also holds a mouse whose write the agent could not deliver.
    pub(super) refused_pointer_speeds: HashSet<ConfigKey>,
    /// Also holds a device whose write the agent could not deliver.
    pub(super) refused_force_sensing: HashSet<ConfigKey>,
    /// The newest write of each microphone setting sent to each microphone
    /// whose answer has not arrived yet. Only that write's answer may change
    /// the shown value.
    pub(super) pending_mic_writes: HashMap<(ConfigKey, MicSetting), WriteId>,
}

impl Default for PointerState {
    fn default() -> Self {
        Self {
            dpi: DEFAULT_DPI,
            reads: DeviceReads::default(),
            refused_pointer_speeds: HashSet::new(),
            refused_force_sensing: HashSet::new(),
            pending_mic_writes: HashMap::new(),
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
