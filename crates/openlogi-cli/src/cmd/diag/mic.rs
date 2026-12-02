//! `openlogi diag mic` — read or set a USB microphone's HID++ `0x8360` gain
//! and `0x8370` mute.

use anyhow::{Context, Result, bail};
use clap::Args;
use openlogi_hid::MicGain;

use crate::cmd::diag::select_device;

#[derive(Debug, Args)]
pub struct MicArgs {
    /// Gain to write, in percent (0 to 100). The microphone stores it;
    /// nothing is written to config.toml.
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=100))]
    pub gain: Option<u8>,

    /// Mute the microphone.
    #[arg(long, conflicts_with = "unmute")]
    pub mute: bool,

    /// Unmute the microphone.
    #[arg(long)]
    pub unmute: bool,

    /// Run against the device whose name contains this string
    /// (case-insensitive) instead of auto-selecting.
    #[arg(long, value_name = "NAME")]
    pub device: Option<String>,
}

pub async fn run(args: MicArgs) -> Result<()> {
    let (route, name) = select_device(args.device.as_deref(), &[0x8360, 0x8370]).await?;
    println!("device: {name} ({route})");

    let gain = openlogi_hid::get_mic_gain(&route)
        .await
        .context("read microphone gain")?;
    let muted = openlogi_hid::get_mic_mute(&route)
        .await
        .context("read microphone mute")?;
    println!("  current gain: {gain}%");
    println!("  current mute: {}", on_off(muted));

    if let Some(raw) = args.gain {
        let requested = MicGain::try_new(raw).context("microphone gain")?;
        let applied = openlogi_hid::set_mic_gain(&route, requested)
            .await
            .context("set microphone gain")?;
        if applied != requested {
            bail!("gain write not applied: requested {requested}%, microphone confirms {applied}%");
        }
        println!("✓ gain set to {applied}%");
    }

    let mute = match (args.mute, args.unmute) {
        (true, _) => Some(true),
        (_, true) => Some(false),
        _ => None,
    };
    if let Some(requested) = mute {
        let applied = openlogi_hid::set_mic_mute(&route, requested)
            .await
            .context("set microphone mute")?;
        if applied != requested {
            bail!(
                "mute write not applied: requested {}, microphone confirms {}",
                on_off(requested),
                on_off(applied)
            );
        }
        println!("✓ mute {}", on_off(applied));
    }
    Ok(())
}

fn on_off(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}
