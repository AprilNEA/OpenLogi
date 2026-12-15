//! `openlogi diag eco-mode` — read whether a headset's HID++ 0x0618 eco mode
//! (G HUB's battery protection) is on, or switch it. The headset restarts
//! after a switch.

use anyhow::{Context, Result, bail};
use clap::Args;

use crate::cmd::diag::microphone::Switch;
use crate::cmd::diag::{exclude_agent, select_device};

#[derive(Debug, Args)]
pub struct EcoModeArgs {
    /// Switch eco mode. The headset restarts, then stores it; nothing is
    /// written to config.toml.
    #[arg(long, value_name = "SWITCH")]
    pub set: Option<Switch>,

    /// Run against the device whose name contains this string
    /// (case-insensitive) instead of auto-selecting.
    #[arg(long, value_name = "NAME")]
    pub device: Option<String>,
}

pub async fn run(args: EcoModeArgs) -> Result<()> {
    let _agent_lock = exclude_agent().await?;
    let (route, name) = select_device(args.device.as_deref(), &[0x0618]).await?;
    println!("device: {name} ({route})");

    let before = openlogi_hid::get_eco_mode(&route)
        .await
        .context("read eco mode")?;
    println!("  eco mode: {}", on_off(before));

    let Some(switch) = args.set else {
        return Ok(());
    };
    let requested = matches!(switch, Switch::On);
    let after = openlogi_hid::set_eco_mode(&route, requested)
        .await
        .context("set eco mode")?;
    if after != requested {
        bail!(
            "eco-mode write not applied: the headset answered {}",
            on_off(after)
        );
    }
    println!("✓ eco mode {} — the headset restarts", on_off(after));
    Ok(())
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}
