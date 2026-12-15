//! `openlogi diag microphone` — read a headset's HID++ 0x0601 microphone
//! state, or set whether its mute LED lights.

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use openlogi_hid::{MicrophoneState, MicrophoneStatus};

use crate::cmd::diag::{exclude_agent, select_device};

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Switch {
    On,
    Off,
}

#[derive(Debug, Args)]
pub struct MicrophoneArgs {
    /// Set whether the mute LED lights while the microphone is muted. The
    /// headset stores it; nothing is written to config.toml.
    #[arg(long, value_name = "SWITCH")]
    pub mute_led: Option<Switch>,

    /// Run against the device whose name contains this string
    /// (case-insensitive) instead of auto-selecting.
    #[arg(long, value_name = "NAME")]
    pub device: Option<String>,
}

pub async fn run(args: MicrophoneArgs) -> Result<()> {
    let _agent_lock = exclude_agent().await?;
    let (route, name) = select_device(args.device.as_deref(), &[0x0601]).await?;
    println!("device: {name} ({route})");

    let before = openlogi_hid::get_microphone(&route)
        .await
        .context("read microphone")?;
    print_status(before);

    let Some(switch) = args.mute_led else {
        return Ok(());
    };
    let requested = matches!(switch, Switch::On);
    let after = openlogi_hid::set_mute_led(&route, requested)
        .await
        .context("set mute LED")?;
    if after.mute_led != requested {
        bail!(
            "mute LED write not applied: the headset still reports {}",
            on_off(after.mute_led)
        );
    }
    println!("✓ mute LED {}", on_off(after.mute_led));
    Ok(())
}

fn print_status(status: MicrophoneStatus) {
    let state = match status.state {
        MicrophoneState::Live => "live",
        MicrophoneState::Muted => "muted",
        MicrophoneState::Detached => "detached",
    };
    println!("  microphone: {state}");
    println!("  mute LED: {}", on_off(status.mute_led));
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}
