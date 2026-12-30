//! HID++ `0x4531`, the "keep keyboard in OS layout" setting of Logi Options+.
//! The app only persists the choice and reloads the agent; there is no keyboard
//! reading to show.

use tracing::debug;

use super::events::StateEvents;
use super::{AppState, StateEvent};
use crate::state::devices::DeviceRecord;

impl AppState {
    #[must_use]
    pub fn current_os_layout_supported(&self) -> bool {
        self.current_record()
            .and_then(|record| record.capabilities)
            .is_some_and(|capabilities| capabilities.os_layout)
    }

    /// On unless the user turned it off, as in Logi Options+.
    #[must_use]
    pub fn current_keep_os_layout(&self) -> bool {
        self.current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .is_none_or(|key| self.config.keep_os_layout(key))
    }

    pub fn commit_keep_os_layout(&mut self, keep: bool) -> StateEvents {
        let events = self.for_current_device(StateEvent::DeviceConfigChanged);
        if !self.current_os_layout_supported() {
            debug!("active device cannot have its key layout set");
            return events;
        }
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map(str::to_string)
        else {
            debug!("no persistent device key — keep-OS-layout change ignored");
            return events;
        };
        self.config
            .edit(|config| config.set_keep_os_layout(&key, keep));
        self.persist_and_reload("keep OS layout");
        events
    }
}
