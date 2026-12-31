//! Changes land in the camera's own registers, so other apps (Google Meet,
//! Zoom, OBS) see them too.

use anyhow::{Result, anyhow};
use clap::{Args, Subcommand};
use openlogi_camera::{AutoToggle, CameraControl, CameraId};

#[derive(Debug, Clone, Copy)]
pub enum Control {
    Value(CameraControl),
    Auto(AutoToggle),
}

impl std::str::FromStr for Control {
    type Err = anyhow::Error;

    fn from_str(raw: &str) -> Result<Self> {
        raw.parse()
            .map(Self::Value)
            .or_else(|_| raw.parse().map(Self::Auto))
            .map_err(|_| {
                let names: Vec<_> = CameraControl::ALL
                    .into_iter()
                    .map(CameraControl::name)
                    .chain(AutoToggle::ALL.into_iter().map(AutoToggle::name))
                    .collect();
                anyhow!("unknown control {raw:?} ({})", names.join("|"))
            })
    }
}

#[derive(Debug, Args)]
pub struct CameraArgs {
    #[command(subcommand)]
    pub cmd: Option<CameraCmd>,
    /// Operate on the camera with this unique id (default: first Logitech).
    #[arg(long, global = true)]
    pub camera: Option<CameraId>,
}

#[derive(Debug, Subcommand)]
pub enum CameraCmd {
    /// Show each control's min/max/default/current and each auto mode's state
    /// (the default action).
    Get,
    /// Set a control to a value (or an auto toggle to 0/1); persists on the
    /// device.
    Set {
        /// Camera control name; an invalid name lists the available controls.
        control: Control,
        value: i32,
    },
}

pub fn run(args: CameraArgs) -> Result<()> {
    let uid = camera_or_first(args.camera)?;

    match args.cmd.unwrap_or(CameraCmd::Get) {
        CameraCmd::Get => {
            println!("controls for {uid}:");
            let state = openlogi_camera::read_camera_state(&uid)?;
            if state.controls.is_empty() && state.autos.is_empty() {
                println!("  (no adjustable controls)");
            } else {
                for (control, r) in &state.controls {
                    println!(
                        "  {}: min={} max={} default={} current={}",
                        control.name(),
                        r.min(),
                        r.max(),
                        r.default,
                        r.current
                    );
                }
                for (toggle, st) in &state.autos {
                    println!(
                        "  {}: current={} default={}",
                        toggle.name(),
                        st.current,
                        st.default
                    );
                }
            }
        }
        CameraCmd::Set { control, value } => match control {
            Control::Auto(toggle) => {
                openlogi_camera::set_auto(&uid, toggle, value != 0)?;
                println!("set {} = {}", toggle.name(), value != 0);
            }
            Control::Value(control) => {
                openlogi_camera::set_control(&uid, control, value)?;
                println!("set {} = {value}", control.name());
            }
        },
    }
    Ok(())
}

pub(super) fn camera_or_first(camera: Option<CameraId>) -> Result<CameraId> {
    camera.map_or_else(
        || {
            openlogi_camera::enumerate_cameras()
                .into_iter()
                .next()
                .map(|camera| camera.unique_id)
                .ok_or_else(|| anyhow!("no Logitech camera found"))
        },
        Ok,
    )
}
