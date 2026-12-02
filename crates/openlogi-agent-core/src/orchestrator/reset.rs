//! Device-side portion of a saved settings reset.

use openlogi_core::config::{
    DeviceResetField, SMARTSHIFT_AUTO_DISENGAGE_DEFAULT, ScrollResolution,
};
use openlogi_hid::{
    DeviceRoute, HidppOperation, PointerSpeed, SmartShiftAutoDisengage, SmartShiftMode,
    SmartShiftStatus, TunableTorque,
};

use super::{Orchestrator, SharedHandles};
use crate::hardware::{NativeWheelWrite, WheelModeChange, write_native_wheel_mode};

impl Orchestrator {
    /// Apply known defaults to the online device owning this configuration
    /// key. Return the fields left at their previous or unconfirmed values.
    pub async fn apply_device_defaults(
        &self,
        key: &str,
        fields: Vec<DeviceResetField>,
    ) -> Vec<DeviceResetField> {
        let Some(device) = self.devices.iter().find(|device| {
            device.online
                && device
                    .resolve_config_key(&self.config)
                    .is_some_and(|resolved| resolved.as_str() == key)
        }) else {
            return fields;
        };
        let Some(route) = &device.route else {
            return fields;
        };
        // Receiver slots and direct routes can point to a different device
        // after a disconnect. Confirm the unit on the channel before writing.
        if device.unit_id == [0; 4] {
            return fields;
        }
        let shared = self.shared.reaching(device.unit_id);
        let mut unapplied = Vec::new();
        for field in fields {
            let applied = match field {
                DeviceResetField::ScrollWheel => {
                    device.capabilities.is_some_and(|caps| caps.hires_wheel)
                        && shared
                            .reset_wheel(route, WheelModeChange::Resolution(ScrollResolution::Low))
                            .await
                }
                DeviceResetField::ScrollInversion => match device.capabilities {
                    Some(caps) if caps.scroll_inversion => {
                        shared
                            .reset_wheel(route, WheelModeChange::Inversion(false))
                            .await
                    }
                    // Software inversion already cleared with the config reload.
                    Some(_) => true,
                    None => false,
                },
                field => shared.reset_field(route, field).await,
            };
            if !applied {
                unapplied.push(field);
            }
        }
        unapplied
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

    async fn reset_wheel(&self, route: &DeviceRoute, change: WheelModeChange) -> bool {
        let plans = self.capture_plans.clone();
        let route = route.clone();
        self.device(&route)
            .run(HidppOperation::WriteWheelMode, move |shared| async move {
                write_native_wheel_mode(change, &shared, &plans, &route).await
            })
            .await
            .is_ok_and(|written| written == NativeWheelWrite::Written)
    }
}
