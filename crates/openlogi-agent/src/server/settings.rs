use std::sync::Arc;

use openlogi_agent_core::orchestrator::{ConfigReload, DeviceSettings};
use openlogi_ipc::ConfigReloadError;

use super::AgentServer;

impl ConfigReload for AgentServer {
    async fn reload_config_file(&self) -> Result<(), ConfigReloadError> {
        self.reload(None).await.map(|_| ())
    }
}

impl AgentServer {
    #[cfg_attr(
        not(target_os = "macos"),
        expect(dead_code, reason = "only the macOS menu-bar item has device controls")
    )]
    pub fn device_settings(&self) -> DeviceSettings<Self> {
        DeviceSettings::new(
            Arc::clone(&self.orchestrator),
            self.shared.clone(),
            self.clone(),
        )
    }
}
