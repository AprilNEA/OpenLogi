//! `openlogi diag logi-voice` — read whether a headset's HID++ 0x0900 LOGI
//! VOICE microphone processing is on, or switch it.

use anyhow::{Context, Result, bail};
use clap::Args;

use crate::cmd::diag::microphone::Switch;
use crate::cmd::diag::{exclude_agent, select_device};

#[derive(Debug, Args)]
pub struct LogiVoiceArgs {
    /// Switch LOGI VOICE. The headset stores it; nothing is
    /// written to config.toml.
    #[arg(long, value_name = "SWITCH")]
    pub set: Option<Switch>,

    /// Run against the device whose name contains this string
    /// (case-insensitive) instead of auto-selecting.
    #[arg(long, value_name = "NAME")]
    pub device: Option<String>,
}

pub async fn run(args: LogiVoiceArgs) -> Result<()> {
    let _agent_lock = exclude_agent().await?;
    let (route, name) = select_device(args.device.as_deref(), &[0x0900]).await?;
    println!("device: {name} ({route})");

    let before = openlogi_hid::get_logi_voice(&route)
        .await
        .context("read LOGI VOICE")?;
    println!("  LOGI VOICE: {}", on_off(before));

    let Some(switch) = args.set else {
        return Ok(());
    };
    let requested = matches!(switch, Switch::On);
    let after = openlogi_hid::set_logi_voice(&route, requested)
        .await
        .context("set LOGI VOICE")?;
    if after != requested {
        bail!(
            "LOGI VOICE write not applied: the headset still reports {}",
            on_off(after)
        );
    }
    println!("✓ LOGI VOICE {}", on_off(after));
    Ok(())
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}
