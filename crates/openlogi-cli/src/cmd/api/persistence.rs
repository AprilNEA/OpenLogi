//! Stage a config edit before hardware I/O; commit only after verified readback.

use std::path::Path;

use openlogi_core::config::{ConfigError, DeviceEdit, DeviceEditError, DeviceSetting};
use openlogi_core::device_order::{DeviceIdentity, DeviceStableId};
use openlogi_core::hid::Dpi;
use openlogi_ipc::{AgentClient, AgentSnapshot};
use tarpc::context;

use super::{ApiCommand, ApiError, Code, Persistence, select_device};
use crate::agent;

pub(super) struct Save(DeviceEdit);

impl Save {
    pub(super) fn prepare(
        path: &Path,
        snapshot: &AgentSnapshot,
        command: &ApiCommand,
    ) -> Result<Self, ApiError> {
        let device = match command {
            ApiCommand::Dpi {
                device,
                set: Some(_),
            }
            | ApiCommand::FnLock {
                device,
                set: Some(_),
            }
            | ApiCommand::ReportRate {
                device,
                set: Some(_),
            }
            | ApiCommand::OsLayout { device, .. }
            | ApiCommand::KeyBrightness { device, .. } => device,
            ApiCommand::Smartshift(args)
                if args.mode.is_some() || args.auto_disengage.is_some() =>
            {
                &args.device
            }
            ApiCommand::EasySwitch { .. } => {
                return Err(ApiError::new(
                    Code::InvalidValue,
                    "the device keeps Easy-Switch names itself; drop --save",
                ));
            }
            _ => {
                return Err(ApiError::new(
                    Code::InvalidValue,
                    "--save requires an explicit setting change",
                ));
            }
        };
        let route = select_device(snapshot, device)?;
        let (slot, model) = route
            .find_in(&snapshot.inventory)
            .and_then(|paired| paired.model_info.as_ref().map(|model| (paired.slot, model)))
            .ok_or_else(|| {
                ApiError::new(
                    Code::IdentityUnavailable,
                    "saving requires a probed HID++ device identity",
                )
            })?;
        let identity = DeviceIdentity::from_parts(model.serial_number.as_deref(), model.unit_id);
        if identity.physical_key().is_none() {
            return Err(ApiError::new(
                Code::IdentityUnavailable,
                "device has no persistent physical identity",
            ));
        }
        let stable = DeviceStableId::from_parts(
            Some(&route),
            slot,
            model.serial_number.as_deref(),
            model.unit_id,
        );
        let mut edit = DeviceEdit::load(path, &stable, Some(&identity)).map_err(refused)?;
        // Stage the DPI the command names now, so a per-link override refuses
        // it before any hardware I/O.
        if let ApiCommand::Dpi {
            set: Some(value), ..
        } = command
        {
            edit.set(DeviceSetting::Dpi(Dpi::from(*value)))
                .map_err(refused)?;
        }
        Ok(Self(edit))
    }

    pub(super) fn stage(&mut self, setting: DeviceSetting) -> Result<(), ApiError> {
        self.0.set(setting).map_err(refused)
    }

    pub(super) async fn commit(self, client: &AgentClient) -> Result<(), ApiError> {
        self.0.commit().map_err(|error| {
            let code = match &error {
                ConfigError::Conflict { .. } => Code::ConfigConflict,
                ConfigError::Write { source, .. }
                    if source.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    Code::ConfigBusy
                }
                _ => Code::ConfigSaveFailed,
            };
            ApiError::new(
                code,
                format!("hardware readback succeeded, but configuration was not saved: {error}"),
            )
            .after_write(Persistence::NotSaved)
        })?;
        match agent::call(client.reload_config(context::current())).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(ApiError::new(
                Code::ConfigReloadFailed,
                format!(
                    "configuration was saved, but the agent rejected reload: {}",
                    error.message
                ),
            )
            .after_write(Persistence::Saved)),
            Err(error) => Err(ApiError::new(
                Code::ConfigReloadUnknown,
                format!("configuration was saved, but reload acknowledgement was lost: {error:?}"),
            )
            .after_write(Persistence::Saved)),
        }
    }
}

fn refused(error: DeviceEditError) -> ApiError {
    match error {
        DeviceEditError::Config(error) => ApiError::new(Code::ConfigError, error.to_string()),
        DeviceEditError::NoConfigKey => ApiError::new(Code::IdentityUnavailable, error.to_string()),
        DeviceEditError::LinkOverride => ApiError::new(Code::LinkOverride, error.to_string()),
        DeviceEditError::SmartShiftThreshold => ApiError::new(
            Code::InvalidValue,
            "SmartShift threshold is below the supported configuration floor; specify --auto-disengage",
        ),
    }
}
