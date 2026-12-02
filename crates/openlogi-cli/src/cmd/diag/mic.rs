//! `openlogi diag mic` — read or set a USB microphone's HID++ `0x8370` gain
//! and mute, `0x8360` headphone volume and `0x8330` polar pattern.

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use openlogi_hid::{HeadphoneVolume, MicGain, MicPattern};

use crate::cmd::diag::select_device;

#[derive(Debug, Args)]
pub struct MicArgs {
    /// Gain to write, in percent (0 to 100). The microphone stores it;
    /// nothing is written to config.toml.
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=100))]
    pub gain: Option<u8>,

    /// Headphone volume to write, in percent (0 to 100).
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=100))]
    pub volume: Option<u8>,

    /// Polar pattern to select.
    #[arg(long, value_enum)]
    pub pattern: Option<PatternArg>,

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

/// The `--pattern` spellings.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum PatternArg {
    Stereo,
    Cardioid,
    Bidirectional,
    Omni,
}

impl From<PatternArg> for MicPattern {
    fn from(arg: PatternArg) -> Self {
        match arg {
            PatternArg::Stereo => Self::Stereo,
            PatternArg::Cardioid => Self::Cardioid,
            PatternArg::Bidirectional => Self::Bidirectional,
            PatternArg::Omni => Self::Omnidirectional,
        }
    }
}

pub async fn run(args: MicArgs) -> Result<()> {
    let (route, name) = select_device(args.device.as_deref(), &[0x8370]).await?;
    println!("device: {name} ({route})");

    let gain = openlogi_hid::get_mic_gain(&route)
        .await
        .context("read microphone gain")?;
    let muted = openlogi_hid::get_mic_mute(&route)
        .await
        .context("read microphone mute")?;
    println!("  current gain: {gain}%");
    println!("  current mute: {}", on_off(muted));
    // Older or smaller microphones may carry only 0x8370; report the rest
    // where the device answers.
    match openlogi_hid::get_headphone_volume(&route).await {
        Ok(volume) => println!("  current headphone volume: {volume}%"),
        Err(error) => println!("  headphone volume: unavailable ({error})"),
    }
    match openlogi_hid::get_mic_pattern(&route).await {
        Ok(pattern) => println!("  current pattern: {pattern:?}"),
        Err(error) => println!("  pattern: unavailable ({error})"),
    }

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

    if let Some(raw) = args.volume {
        let requested = HeadphoneVolume::try_new(raw).context("headphone volume")?;
        let applied = openlogi_hid::set_headphone_volume(&route, requested)
            .await
            .context("set headphone volume")?;
        if applied != requested {
            bail!(
                "volume write not applied: requested {requested}%, microphone confirms {applied}%"
            );
        }
        println!("✓ headphone volume set to {applied}%");
    }

    if let Some(arg) = args.pattern {
        let requested = MicPattern::from(arg);
        let applied = openlogi_hid::set_mic_pattern(&route, requested)
            .await
            .context("set polar pattern")?;
        if applied != requested {
            bail!(
                "pattern write not applied: requested {requested:?}, microphone confirms {applied:?}"
            );
        }
        println!("✓ pattern set to {applied:?}");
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
