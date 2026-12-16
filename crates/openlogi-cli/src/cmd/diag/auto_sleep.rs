//! `openlogi diag auto-sleep` — read a headset's HID++ 0x0108 auto-sleep
//! timeout, or set it.

use anyhow::{Context, Result, bail};
use clap::Args;
use openlogi_hid::AutoSleep;

use crate::cmd::diag::{exclude_agent, select_device};

#[derive(Debug, Args)]
pub struct AutoSleepArgs {
    /// Set how many idle minutes the headset stays on, 0 for never. The
    /// headset stores it; nothing is written to config.toml.
    #[arg(long, value_name = "MINUTES")]
    pub minutes: Option<u8>,

    /// Run against the device whose name contains this string
    /// (case-insensitive) instead of auto-selecting.
    #[arg(long, value_name = "NAME")]
    pub device: Option<String>,
}

pub async fn run(args: AutoSleepArgs) -> Result<()> {
    let _agent_lock = exclude_agent().await?;
    let (route, name) = select_device(args.device.as_deref(), &[0x0108]).await?;
    println!("device: {name} ({route})");

    let before = openlogi_hid::get_auto_sleep(&route)
        .await
        .context("read auto sleep")?;
    println!("  auto sleep: {}", describe(before));

    let Some(minutes) = args.minutes else {
        return Ok(());
    };
    let requested = AutoSleep::from_minutes(minutes);
    let after = openlogi_hid::set_auto_sleep(&route, requested)
        .await
        .context("set auto sleep")?;
    if after != requested {
        bail!(
            "auto-sleep write not applied: the headset still reports {}",
            describe(after)
        );
    }
    println!("✓ auto sleep {}", describe(after));
    Ok(())
}

fn describe(timeout: AutoSleep) -> String {
    match timeout {
        AutoSleep::Never => "never".to_owned(),
        AutoSleep::After(minutes) => format!("after {minutes} min"),
    }
}
