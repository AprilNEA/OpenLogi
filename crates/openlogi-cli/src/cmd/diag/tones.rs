//! `openlogi diag tones` — read whether a headset plays its HID++ 0x060B
//! status tones, or switch them.

use anyhow::{Context, Result, bail};
use clap::Args;

use crate::cmd::diag::microphone::Switch;
use crate::cmd::diag::{exclude_agent, select_device};

#[derive(Debug, Args)]
pub struct TonesArgs {
    /// Switch the headset's status tones. The headset stores it; nothing is
    /// written to config.toml.
    #[arg(long, value_name = "SWITCH")]
    pub set: Option<Switch>,

    /// Run against the device whose name contains this string
    /// (case-insensitive) instead of auto-selecting.
    #[arg(long, value_name = "NAME")]
    pub device: Option<String>,
}

pub async fn run(args: TonesArgs) -> Result<()> {
    let _agent_lock = exclude_agent().await?;
    let (route, name) = select_device(args.device.as_deref(), &[0x060b]).await?;
    println!("device: {name} ({route})");

    let before = openlogi_hid::get_headset_tones(&route)
        .await
        .context("read headset tones")?;
    println!("  tones: {}", on_off(before));

    let Some(switch) = args.set else {
        return Ok(());
    };
    let requested = matches!(switch, Switch::On);
    let after = openlogi_hid::set_headset_tones(&route, requested)
        .await
        .context("set headset tones")?;
    if after != requested {
        bail!(
            "tones write not applied: the headset still reports {}",
            on_off(after)
        );
    }
    println!("✓ tones {}", on_off(after));
    Ok(())
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}
