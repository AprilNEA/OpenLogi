//! `openlogi diag equalizer` — read a headset's HID++ `0x8310` equalizer and
//! optional hardware microphone noise reduction.

use anyhow::{Context, Result};
use clap::Args;

use crate::cmd::diag::select_device;

#[derive(Debug, Args)]
pub struct EqualizerArgs {
    /// Run against the device whose name contains this string
    /// (case-insensitive) instead of auto-selecting.
    #[arg(long, value_name = "NAME")]
    pub device: Option<String>,
}

pub async fn run(args: EqualizerArgs) -> Result<()> {
    let (route, name) = select_device(args.device.as_deref(), &[0x8310]).await?;
    println!("device: {name} ({route})");

    let eq = openlogi_hid::get_equalizer(&route)
        .await
        .context("read equalizer")?;
    println!("  range: {}..={} dB", eq.db_min, eq.db_max);
    for band in &eq.bands {
        println!("  {:>5} Hz: {:>+3} dB", band.freq_hz, band.gain_db);
    }
    match eq.mic_noise_reduction {
        Some(enabled) => println!("  mic noise reduction: {enabled}"),
        None => println!("  mic noise reduction: unsupported"),
    }
    Ok(())
}
