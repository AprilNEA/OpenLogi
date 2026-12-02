//! Persist one device reset through the normal GUI save and reload boundary.

use openlogi_core::config::DeviceResetField;
use openlogi_core::device::DeviceKind;
use tokio::sync::oneshot;

use super::disable_keys::DisableKeysPersistenceStatus;
use super::{AppState, BindingLayer, DeviceKey, StateEvent, StateEvents};
use crate::services::ipc::ApplyDeviceDefaults;

type ResetReply = oneshot::Receiver<Option<Vec<DeviceResetField>>>;

impl AppState {
    /// The selected mouse or keyboard whose settings can be reset safely.
    pub(crate) fn device_reset_target(&self) -> Option<(DeviceKey, String)> {
        let record = self.current_record()?;
        if !matches!(
            record.kind,
            DeviceKind::Mouse | DeviceKind::Trackball | DeviceKind::Keyboard | DeviceKind::Numpad
        ) {
            return None;
        }
        record.persistent_config_key()?;
        Some((record.device_key(), record.display_name.clone()))
    }

    /// Save a confirmed reset and request the hardware verdict for that save.
    pub(crate) fn reset_device_settings(
        &mut self,
        key: &DeviceKey,
    ) -> (StateEvents, Option<ResetReply>) {
        if self
            .device_reset_target()
            .is_none_or(|(current, _)| current != *key)
        {
            return (StateEvents::none(), None);
        }
        let mut fields = self
            .config
            .edit(|config| config.reset_device_settings(key.as_str()));
        if !self.persist_and_reload("reset device settings") {
            return (StateEvent::SettingsChanged.into(), None);
        }
        self.action_ring_editing_apps.remove(key.as_str());

        // Older hardware acknowledgements must not save the settings again.
        let pointer = &mut self.pointer;
        if pointer.pending_dpi_writes.remove(key).is_some() {
            pointer
                .dpi_reset_cutoffs
                .insert(key.clone(), pointer.next_dpi_write);
            if !fields.contains(&DeviceResetField::Dpi) {
                fields.push(DeviceResetField::Dpi);
            }
        }
        if pointer.pending_force_sensing_writes.remove(key).is_some()
            && !fields.contains(&DeviceResetField::ForceSensing)
        {
            fields.push(DeviceResetField::ForceSensing);
        }
        if self.disable_keys_status(key).is_some_and(|phase| {
            matches!(
                phase,
                DisableKeysPersistenceStatus::Applying(_)
                    | DisableKeysPersistenceStatus::AppliedNotSaved { .. }
            )
        }) && !fields.contains(&DeviceResetField::DisabledKeys)
        {
            fields.push(DeviceResetField::DisabledKeys);
        }
        self.invalidate_disable_keys(key);
        if let Some(session) = self.devices.sessions.get_mut(key) {
            session.smartshift.reset();
        }

        let (reply, result) = oneshot::channel();
        self.send_ipc(ApplyDeviceDefaults {
            key: key.as_str().to_owned(),
            revision: self.config.revision(),
            fields,
            reply,
        });
        let events = self
            .set_binding_layer(BindingLayer::Normal)
            .and(StateEvent::DpiChanged(key.clone()))
            .and(StateEvent::LightingChanged(key.clone()))
            .and(StateEvent::DisableKeysChanged(key.clone()))
            .and(StateEvent::DeviceConfigChanged(key.clone()));
        (events, Some(result))
    }

    /// Discard pre-reset reads after the agent has finished its writes.
    pub(crate) fn device_defaults_applied(&mut self, key: &DeviceKey) -> StateEvents {
        self.device_reads_mut().remove(key);
        StateEvents::from(StateEvent::DpiChanged(key.clone()))
            .and(StateEvent::SmartShiftChanged(key.clone()))
            .and(StateEvent::FnLockChanged(key.clone()))
            .and(StateEvent::ReportRateChanged(key.clone()))
            .and(StateEvent::PointerSpeedChanged(key.clone()))
            .and(StateEvent::ForceSensingChanged(key.clone()))
            .and(StateEvent::DisableKeysChanged(key.clone()))
            .and(StateEvent::OnboardChanged(key.clone()))
            .and(StateEvent::DeviceConfigChanged(key.clone()))
    }
}
