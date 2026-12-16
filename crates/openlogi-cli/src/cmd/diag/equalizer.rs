//! `openlogi diag equalizer` — read a headset's HID++ 0x020d playback
//! equalizer or, with `--mic`, its 0x0908 microphone equalizer, or set it to
//! one of OpenLogi's presets.

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use openlogi_hid::{Equalizer, EqualizerKind, EqualizerPreset};

use crate::cmd::diag::{exclude_agent, select_device};

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Preset {
    Flat,
    Bass,
    Vocal,
    Treble,
}

impl From<Preset> for EqualizerPreset {
    fn from(preset: Preset) -> Self {
        match preset {
            Preset::Flat => Self::Flat,
            Preset::Bass => Self::BassBoost,
            Preset::Vocal => Self::Vocal,
            Preset::Treble => Self::TrebleBoost,
        }
    }
}

#[derive(Debug, Args)]
pub struct EqualizerArgs {
    /// Set the equalizer to this preset. The headset stores it; nothing is
    /// written to config.toml.
    #[arg(long, value_name = "PRESET")]
    pub preset: Option<Preset>,

    /// Address the microphone's LOGI VOICE equalizer (0x0908) instead of
    /// the playback one.
    #[arg(long)]
    pub mic: bool,

    /// Run against the device whose name contains this string
    /// (case-insensitive) instead of auto-selecting.
    #[arg(long, value_name = "NAME")]
    pub device: Option<String>,
}

pub async fn run(args: EqualizerArgs) -> Result<()> {
    let _agent_lock = exclude_agent().await?;
    let kind = if args.mic {
        EqualizerKind::Microphone
    } else {
        EqualizerKind::Playback
    };
    let (route, name) = select_device(args.device.as_deref(), &[kind.feature_id()]).await?;
    println!("device: {name} ({route}), {kind:?} equalizer");

    let before = openlogi_hid::get_equalizer(&route, kind)
        .await
        .context("read equalizer")?;
    print_equalizer(&before);

    let Some(preset) = args.preset else {
        return Ok(());
    };
    let requested = EqualizerPreset::from(preset).equalizer();
    let after = openlogi_hid::set_equalizer(&route, kind, &requested)
        .await
        .context("set equalizer")?;
    if after != requested {
        print_equalizer(&after);
        bail!("equalizer write not applied: the headset reads back other bands");
    }
    println!("✓ equalizer set to {preset:?}");
    Ok(())
}

fn print_equalizer(equalizer: &Equalizer) {
    let preset = EqualizerPreset::matching(equalizer)
        .map_or_else(|| "custom".to_owned(), |preset| format!("{preset:?}"));
    println!("  preset: {preset}");
    for band in &equalizer.bands {
        println!(
            "  {:>5} Hz  Q {:.2}  {:+.2} dB",
            band.frequency_hz,
            f32::from(band.q_x32) / 32.0,
            f32::from(band.gain_x20) / 20.0
        );
    }
}
