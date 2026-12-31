use openlogi_core::config::ConfigKey;
use openlogi_core::device::DeviceKind;

use super::events::StateEvents;
use super::{AppState, DeviceRecord, StateEvent};

/// `key` is the stable identity used by the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HostSwitchTarget {
    pub(crate) key: ConfigKey,
    pub(crate) name: String,
    pub(crate) online: bool,
    pub(crate) selected: bool,
}

/// Switching needs only `0x1814 ChangeHost`: the engine reads `0x1815
/// HostsInfo` slot names when a device has them and otherwise moves it to the
/// keyboard's slot number.
fn supports_host_switch(record: &DeviceRecord) -> bool {
    record
        .capabilities
        .is_some_and(|capabilities| capabilities.change_host)
}

impl DeviceRecord {
    /// A measured pointer makes a keyboard a target instead.
    pub(crate) fn is_host_switch_keyboard(&self) -> bool {
        self.kind == DeviceKind::Keyboard
            && !self
                .capabilities
                .is_some_and(|capabilities| capabilities.pointer)
            && supports_host_switch(self)
    }
}

fn is_pointing_device(record: &DeviceRecord) -> bool {
    record
        .capabilities
        .is_some_and(|capabilities| capabilities.pointer)
        || record.kind.is_pointing()
}

impl AppState {
    /// Offline known devices remain configurable and apply later.
    #[must_use]
    pub(crate) fn current_host_switch_targets(&self) -> Vec<HostSwitchTarget> {
        let Some(keyboard_key) = self
            .current_record()
            .filter(|record| record.is_host_switch_keyboard())
            .and_then(DeviceRecord::persistent_config_key)
        else {
            return Vec::new();
        };
        let selected = self
            .config
            .device(keyboard_key)
            .host_switch_targets
            .as_slice();
        self.devices
            .records
            .iter()
            .filter_map(|record| {
                let key = record.persistent_config_key()?;
                let selected = selected.iter().any(|selected| selected == key);
                // A target that lost ChangeHost stays listed while selected,
                // so it can still be removed.
                if !is_pointing_device(record) || !(selected || supports_host_switch(record)) {
                    return None;
                }
                Some(HostSwitchTarget {
                    key: key.clone(),
                    name: record.display_name.clone(),
                    online: record.is_online(),
                    selected,
                })
            })
            .collect()
    }

    /// The agent is reloaded so its existing host-switch watcher uses the new
    /// relationship.
    pub(crate) fn link_host_switch_target(&mut self, target_key: &ConfigKey) -> StateEvents {
        let events = self.for_current_device(StateEvent::DeviceConfigChanged);
        let Some((keyboard_key, _)) = self
            .listed_host_switch_target(target_key)
            .filter(|(_, target)| !target.selected)
        else {
            return events;
        };
        self.config.edit(|config| {
            config.edit_device(&keyboard_key, |device| {
                device.link_host_switch_target(target_key);
            });
        });
        self.persist_and_reload("Easy-Switch target");
        events
    }

    pub(crate) fn unlink_host_switch_target(&mut self, target_key: &ConfigKey) -> StateEvents {
        let events = self.for_current_device(StateEvent::DeviceConfigChanged);
        let Some((keyboard_key, _)) = self
            .listed_host_switch_target(target_key)
            .filter(|(_, target)| target.selected)
        else {
            return events;
        };
        self.config.edit(|config| {
            config.edit_device(&keyboard_key, |device| {
                device.unlink_host_switch_target(target_key);
            });
        });
        self.persist_and_reload("Easy-Switch target");
        events
    }

    /// Only a listed row is ever written.
    fn listed_host_switch_target(
        &self,
        target_key: &ConfigKey,
    ) -> Option<(ConfigKey, HostSwitchTarget)> {
        let target = self
            .current_host_switch_targets()
            .into_iter()
            .find(|target| &target.key == target_key)?;
        let keyboard_key = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)?
            .clone();
        Some((keyboard_key, target))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::assets::AssetResolver;
    use crate::services::ipc::Command;
    use crate::state::ConfigKey;
    use crate::state::{ConfigPersistence, Sources};
    use openlogi_core::config::Config;
    use openlogi_core::device::{
        Capabilities, DeviceInventory, DeviceModelInfo, DeviceTransports, PairedDevice,
        ReceiverInfo, UnitId,
    };

    const CHANGE_HOST: u16 = 0x1814;
    const HOSTS_INFO: u16 = 0x1815;

    fn inventory(
        name: &str,
        kind: DeviceKind,
        unit_id: UnitId,
        host_features: &[u16],
    ) -> DeviceInventory {
        let measured = Capabilities::from_feature_ids(host_features);
        let mut capabilities = Capabilities::presumed_from_kind(kind);
        capabilities.easy_switch = measured.easy_switch;
        capabilities.change_host = measured.change_host;
        DeviceInventory {
            receiver: ReceiverInfo {
                name: format!("{name} receiver"),
                vendor_id: 0x046d,
                product_id: 0xc548,
                unique_id: Some(format!("receiver-{name}").into()),
            },
            paired: vec![PairedDevice {
                slot: 1,
                codename: Some(name.to_string()),
                wpid: None,
                kind,
                online: true,
                battery: None,
                model_info: Some(DeviceModelInfo {
                    entity_count: 1,
                    serial_number: None,
                    unit_id,
                    transports: DeviceTransports::default(),
                    model_ids: [0, 0, 0],
                    extended_model_id: 0,
                }),
                capabilities: Some(capabilities),
                settings_revision: 0,
                hidpp10: false,
            }],
        }
    }

    fn state() -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
        state_with_keyboard(&[CHANGE_HOST, HOSTS_INFO])
    }

    fn state_with_keyboard(
        keyboard_features: &[u16],
    ) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
        let inventories = [
            inventory(
                "MX Keys",
                DeviceKind::Keyboard,
                [1, 2, 3, 4].into(),
                keyboard_features,
            ),
            inventory(
                "MX Master",
                DeviceKind::Mouse,
                [5, 6, 7, 8].into(),
                &[CHANGE_HOST, HOSTS_INFO],
            ),
            inventory(
                "Basic Mouse",
                DeviceKind::Mouse,
                [9, 10, 11, 12].into(),
                &[],
            ),
            // The MX Master 3 has ChangeHost but no HostsInfo.
            inventory(
                "MX Master 3",
                DeviceKind::Mouse,
                [13, 14, 15, 16].into(),
                &[CHANGE_HOST],
            ),
            inventory(
                "Names Only",
                DeviceKind::Mouse,
                [17, 18, 19, 20].into(),
                &[HOSTS_INFO],
            ),
        ];
        let mut config = Config::default();
        config.set_selected_device(Some(ConfigKey::legacy_model("unit:01020304")));
        let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(Sources {
            config,
            inventories: &inventories,
            standalone: &[],
            resolver: &AssetResolver::new(),
            cameras: &[],
            persistence: ConfigPersistence::MemoryOnly,
            ipc_commands: commands,
        });
        (state, receiver)
    }

    #[test]
    fn only_change_host_pointing_devices_are_offered() {
        let (state, _receiver) = state();

        assert_eq!(
            state.current_host_switch_targets(),
            [
                HostSwitchTarget {
                    key: ConfigKey::legacy_model("unit:05060708"),
                    name: "MX Master".to_string(),
                    online: true,
                    selected: false,
                },
                HostSwitchTarget {
                    key: ConfigKey::legacy_model("unit:0d0e0f10"),
                    name: "MX Master 3".to_string(),
                    online: true,
                    selected: false,
                },
            ]
        );
    }

    #[test]
    fn a_keyboard_needs_change_host_but_not_hosts_info() {
        let (state, _receiver) = state_with_keyboard(&[CHANGE_HOST]);
        assert!(!state.current_host_switch_targets().is_empty());

        let (state, _receiver) = state_with_keyboard(&[HOSTS_INFO]);
        assert!(state.current_host_switch_targets().is_empty());
    }

    #[test]
    fn target_toggle_persists_and_reloads_the_agent() {
        let (mut state, mut receiver) = state();
        while receiver.try_recv().is_ok() {}

        let events = state.link_host_switch_target(&ConfigKey::legacy_model("unit:05060708"));

        assert_eq!(
            events,
            [StateEvent::DeviceConfigChanged(ConfigKey::legacy_model(
                "unit:01020304"
            ))]
        );
        assert_eq!(
            state
                .config
                .device(&ConfigKey::legacy_model("unit:01020304"))
                .host_switch_targets
                .as_slice(),
            [ConfigKey::legacy_model("unit:05060708")]
        );
        assert!(matches!(receiver.try_recv(), Ok(Command::ReloadConfig(_))));
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn an_old_unsupported_target_stays_visible_and_can_be_removed() {
        let (mut state, mut receiver) = state();
        while receiver.try_recv().is_ok() {}
        state.config.edit(|config| {
            config.edit_device(&ConfigKey::legacy_model("unit:01020304"), |device| {
                device.link_host_switch_target(&ConfigKey::legacy_model("unit:090a0b0c"));
            });
        });

        let targets = state.current_host_switch_targets();
        assert!(targets.iter().any(|target| {
            target.key == ConfigKey::legacy_model("unit:090a0b0c")
                && target.name == "Basic Mouse"
                && target.selected
        }));

        let _ = state.unlink_host_switch_target(&ConfigKey::legacy_model("unit:090a0b0c"));
        assert!(
            !state
                .config
                .device(&ConfigKey::legacy_model("unit:01020304"))
                .host_switch_targets
                .iter()
                .any(|target| target.as_str() == "unit:090a0b0c")
        );
        assert!(matches!(receiver.try_recv(), Ok(Command::ReloadConfig(_))));
    }
}
