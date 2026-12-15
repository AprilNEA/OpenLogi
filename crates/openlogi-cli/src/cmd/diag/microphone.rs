//! `openlogi diag microphone` — read a headset's HID++ 0x0601 microphone
//! state and 0x0611 gain, or set whether its mute LED lights and its gain.

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use openlogi_hid::{MicGain, MicrophoneState, MicrophoneStatus, WriteError};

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

    /// Set the microphone gain in dB, within the range the headset reports.
    /// The headset stores it; nothing is written to config.toml.
    #[arg(long, value_name = "DB", allow_hyphen_values = true)]
    pub gain: Option<i8>,

    /// Run against the device whose name contains this string
    /// (case-insensitive) instead of auto-selecting.
    #[arg(long, value_name = "NAME")]
    pub device: Option<String>,
}

pub async fn run(args: MicrophoneArgs) -> Result<()> {
    let _agent_lock = exclude_agent().await?;
    let (route, name) = select_device(args.device.as_deref(), &[0x0601, 0x0611]).await?;
    println!("device: {name} ({route})");

    let before = openlogi_hid::get_microphone(&route)
        .await
        .context("read microphone")?;
    print_status(before);
    let gain = match openlogi_hid::get_mic_gain(&route).await {
        Ok(gain) => Some(gain),
        Err(WriteError::FeatureUnsupported { .. }) if args.gain.is_none() => None,
        Err(error) => return Err(error).context("read microphone gain"),
    };
    if let Some(gain) = gain {
        print_gain(gain);
    }

    if let Some(requested) = args.gain {
        let after = openlogi_hid::set_mic_gain(&route, requested)
            .await
            .context("set microphone gain")?;
        if after.gain != requested {
            bail!(
                "microphone gain write not applied: the headset still reports {} dB",
                after.gain
            );
        }
        println!("✓ microphone gain {} dB", after.gain);
    }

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

fn print_gain(gain: MicGain) {
    println!(
        "  gain: {} dB (range {} to {} dB)",
        gain.gain, gain.min, gain.max
    );
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}
