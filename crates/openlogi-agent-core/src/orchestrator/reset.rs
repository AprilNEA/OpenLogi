//! Device-side portion of a saved settings reset.

use openlogi_core::config::{
    ConfigFile, ConfigRevision, DeviceResetField, SMARTSHIFT_AUTO_DISENGAGE_DEFAULT,
    ScrollResolution,
};
use openlogi_hid::{
    DeviceRoute, HidppOperation, PointerSpeed, SmartShiftAutoDisengage, SmartShiftMode,
    SmartShiftStatus, TunableTorque,
};

use openlogi_ipc::ConfigReloadError;

use super::{Orchestrator, SharedHandles};
use crate::hardware::{NativeWheelWrite, WheelModeChange, write_native_wheel_mode};

impl Orchestrator {
    /// Bind the reset to the online device while the saved revision is current.
    /// The returned hardware work owns its inputs and needs no orchestrator lock.
    pub(super) fn prepare_device_defaults(
        &self,
        path: Option<&std::path::Path>,
        key: &str,
        revision: ConfigRevision,
        fields: Vec<DeviceResetField>,
    ) -> Result<impl Future<Output = Vec<DeviceResetField>> + Send + use<>, ConfigReloadError> {
        let (_, file) = match path {
            Some(path) => ConfigFile::load_from_path(path),
            None => ConfigFile::load_or_default(),
        }
        .map_err(|error| ConfigReloadError {
            message: error.to_string(),
        })?;
        let loaded = self.observable.read(|state| state.config_revision);
        if loaded != revision || file.revision() != revision {
            return Err(ConfigReloadError {
                message: "Configuration changed before hardware defaults could be applied".into(),
            });
        }

        let target = self.devices.iter().find_map(|device| {
            if !device.online
                || device.unit_id == [0; 4]
                || device.resolve_config_key(&self.config)?.as_str() != key
            {
                return None;
            }
            let (physical_key, route) = Self::capture_identity(device)?;
            Some((
                self.shared.reaching(device.unit_id),
                physical_key,
                route,
                device.capabilities,
            ))
        });
        Ok(async move {
            let Some((shared, physical_key, route, capabilities)) = target else {
                return fields;
            };
            let mut unapplied = Vec::new();
            for field in fields {
                let applied = match field {
                    DeviceResetField::ScrollWheel => {
                        capabilities.is_some_and(|caps| caps.hires_wheel)
                            && shared
                                .reset_wheel(
                                    &physical_key,
                                    &route,
                                    WheelModeChange::Resolution(ScrollResolution::Low),
                                )
                                .await
                    }
                    DeviceResetField::ScrollInversion => match capabilities {
                        Some(caps) if caps.scroll_inversion => {
                            shared
                                .reset_wheel(
                                    &physical_key,
                                    &route,
                                    WheelModeChange::Inversion(false),
                                )
                                .await
                        }
                        // Software inversion already cleared with the config reload.
                        Some(_) => true,
                        None => false,
                    },
                    field => shared.reset_field(&route, field).await,
                };
                if !applied {
                    unapplied.push(field);
                }
            }
            unapplied
        })
    }
}

impl SharedHandles {
    async fn reset_field(&self, route: &DeviceRoute, field: DeviceResetField) -> bool {
        match field {
            DeviceResetField::Dpi => self
                .write_dpi(route, None)
                .await
                .is_ok_and(|dpi| dpi.is_some()),
            DeviceResetField::SmartShift => {
                let Ok(current) = self.read_smartshift(route).await else {
                    return false;
                };
                self.set_smartshift(
                    route,
                    SmartShiftStatus {
                        mode: SmartShiftMode::Ratchet,
                        auto_disengage: SmartShiftAutoDisengage::Threshold(
                            SMARTSHIFT_AUTO_DISENGAGE_DEFAULT,
                        ),
                        tunable_torque: current.tunable_torque.map(|_| TunableTorque::DEFAULT),
                    },
                )
                .await
                .is_ok()
            }
            DeviceResetField::PointerSpeed => self
                .set_pointer_speed(route, PointerSpeed::DEFAULT)
                .await
                .is_ok_and(|speed| speed == PointerSpeed::DEFAULT),
            DeviceResetField::FnLock => {
                let Some(default) = self
                    .read_fn_lock(route)
                    .await
                    .ok()
                    .and_then(|state| state.default_fn_lock)
                else {
                    return false;
                };
                self.set_fn_lock(route, default)
                    .await
                    .is_ok_and(|state| state.fn_lock == default)
            }
            DeviceResetField::ForceSensing => {
                let Ok(info) = self.read_force_sensing(route).await else {
                    return false;
                };
                info.current == info.default
                    || (info.changeable
                        && self
                            .set_force_sensing(route, info.default)
                            .await
                            .is_ok_and(|applied| applied.current == info.default))
            }
            DeviceResetField::Lighting
            | DeviceResetField::ReportRate
            | DeviceResetField::DisabledKeys
            | DeviceResetField::OnboardMemory
            | DeviceResetField::ScrollWheel
            | DeviceResetField::ScrollInversion => false,
        }
    }

    pub(crate) async fn reset_wheel(
        &self,
        key: &openlogi_core::device_order::PhysicalDeviceKey,
        route: &DeviceRoute,
        change: WheelModeChange,
    ) -> bool {
        let ticket = self.transport_turns.wheel_order.request(route);
        if self.capture_plans.borrow().diverts_main_wheel(route)
            || !self.captured_wheels.released(key).await
        {
            return false;
        }
        let plans = self.capture_plans.clone();
        let route = route.clone();
        self.device(&route)
            .run_in_order(
                HidppOperation::WriteWheelMode,
                ticket,
                move |shared| async move {
                    write_native_wheel_mode(change, &shared, &plans, &route).await
                },
            )
            .await
            .is_ok_and(|written| written == NativeWheelWrite::Written)
    }
}
