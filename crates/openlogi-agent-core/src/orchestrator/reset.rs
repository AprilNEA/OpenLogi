//! Device-side portion of a saved settings reset.

use openlogi_core::config::{
    ConfigFile, ConfigRevision, DeviceResetField, SMARTSHIFT_AUTO_DISENGAGE_DEFAULT,
    ScrollResolution,
};
use openlogi_core::device::Capabilities;
use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_hid::{
    DeviceRoute, HidppOperation, PointerSpeed, SmartShiftAutoDisengage, SmartShiftMode,
    SmartShiftStatus, TunableTorque,
};

use openlogi_ipc::ConfigReloadError;

use super::{Orchestrator, SharedHandles};
use crate::hardware::{NativeWheelWrite, WheelModeChange, WriteTicket, write_native_wheel_mode};
use crate::pointer_speed::SavedSpeed;

enum ResetWrite {
    Dpi(WriteTicket),
    PointerSpeed(WriteTicket),
    SmartShift(WriteTicket),
    Wheel(WheelModeChange, WriteTicket),
    FnLock(WriteTicket),
    ForceSensing(WriteTicket),
    Done(bool),
}

impl ResetWrite {
    fn reserve(
        shared: &SharedHandles,
        route: &DeviceRoute,
        capabilities: Option<Capabilities>,
        field: DeviceResetField,
        pointer_ticket: &mut Option<WriteTicket>,
    ) -> Self {
        let mut pointer = || {
            pointer_ticket
                .get_or_insert_with(|| shared.pointer_speeds.reserve_reset(route))
                .clone()
        };
        let wheel = || shared.transport_turns.wheel_order.request(route);
        match field {
            DeviceResetField::Dpi => Self::Dpi(pointer()),
            DeviceResetField::PointerSpeed => Self::PointerSpeed(pointer()),
            DeviceResetField::SmartShift => Self::SmartShift(wheel()),
            DeviceResetField::ScrollWheel if capabilities.is_some_and(|c| c.hires_wheel) => {
                Self::Wheel(WheelModeChange::Resolution(ScrollResolution::Low), wheel())
            }
            DeviceResetField::ScrollInversion
                if capabilities.is_some_and(|c| c.scroll_inversion) =>
            {
                Self::Wheel(WheelModeChange::Inversion(false), wheel())
            }
            // Software inversion already cleared with the config reload.
            DeviceResetField::ScrollInversion => Self::Done(capabilities.is_some()),
            DeviceResetField::FnLock => Self::FnLock(shared.fn_lock_order.request(route)),
            DeviceResetField::ForceSensing => {
                Self::ForceSensing(shared.force_sensing_order.request(route))
            }
            DeviceResetField::ScrollWheel
            | DeviceResetField::Lighting
            | DeviceResetField::ReportRate
            | DeviceResetField::DisabledKeys
            | DeviceResetField::OnboardMemory => Self::Done(false),
        }
    }
}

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
        let prepared = target.map(|(shared, key, route, capabilities)| {
            let mut pointer_ticket = None;
            let writes: Vec<_> = fields
                .iter()
                .map(|&field| {
                    ResetWrite::reserve(&shared, &route, capabilities, field, &mut pointer_ticket)
                })
                .collect();
            (shared, key, route, writes)
        });

        Ok(async move {
            let Some((shared, key, route, writes)) = prepared else {
                return fields;
            };
            let mut unapplied = Vec::new();
            for (field, write) in fields.into_iter().zip(writes) {
                let applied = shared.reset_field(&key, &route, write).await;
                if !applied {
                    unapplied.push(field);
                }
            }
            unapplied
        })
    }
}

impl SharedHandles {
    async fn reset_field(
        &self,
        key: &PhysicalDeviceKey,
        route: &DeviceRoute,
        write: ResetWrite,
    ) -> bool {
        match write {
            ResetWrite::Dpi(ticket) => {
                let Some(write) =
                    self.pointer_speeds
                        .reset_write(route, SavedSpeed::Dpi(None), ticket)
                else {
                    return false;
                };
                self.write_dpi(route, None, write)
                    .await
                    .is_ok_and(|dpi| dpi.is_some())
            }
            ResetWrite::PointerSpeed(ticket) => {
                let speed = PointerSpeed::DEFAULT;
                let Some(write) =
                    self.pointer_speeds
                        .reset_write(route, SavedSpeed::Scaled(Some(speed)), ticket)
                else {
                    return false;
                };
                self.write_pointer_speed(route, speed, write)
                    .await
                    .is_ok_and(|applied| applied == speed)
            }
            ResetWrite::SmartShift(ticket) => self
                .device(route)
                .run_in_order(HidppOperation::WriteSmartShift, ticket, |c| async move {
                    let current = openlogi_hid::get_smartshift_status_on(&c).await?;
                    openlogi_hid::set_smartshift_on(
                        &c,
                        SmartShiftStatus {
                            mode: SmartShiftMode::Ratchet,
                            auto_disengage: SmartShiftAutoDisengage::Threshold(
                                SMARTSHIFT_AUTO_DISENGAGE_DEFAULT,
                            ),
                            tunable_torque: current.tunable_torque.map(|_| TunableTorque::DEFAULT),
                        },
                    )
                    .await
                })
                .await
                .is_ok(),
            ResetWrite::FnLock(ticket) => {
                let Some(default) = self
                    .read_fn_lock(route)
                    .await
                    .ok()
                    .and_then(|state| state.default_fn_lock)
                else {
                    return false;
                };
                self.write_fn_lock(route, default, &ticket)
                    .await
                    .is_ok_and(|state| state.fn_lock == default)
            }
            ResetWrite::ForceSensing(ticket) => {
                let Ok(info) = self.read_force_sensing(route).await else {
                    return false;
                };
                ticket.is_current()
                    && (info.current == info.default
                        || (info.changeable
                            && self
                                .write_force_sensing(route, info.default, &ticket)
                                .await
                                .is_ok_and(|applied| applied.current == info.default)))
            }
            ResetWrite::Wheel(change, ticket) => self.reset_wheel(key, route, change, ticket).await,
            ResetWrite::Done(done) => done,
        }
    }

    pub(crate) async fn reset_wheel(
        &self,
        key: &PhysicalDeviceKey,
        route: &DeviceRoute,
        change: WheelModeChange,
        ticket: WriteTicket,
    ) -> bool {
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
