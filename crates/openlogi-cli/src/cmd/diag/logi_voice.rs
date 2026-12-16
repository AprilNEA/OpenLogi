//! `openlogi diag logi-voice` — read whether a headset's HID++ 0x0900 LOGI
//! VOICE microphone processing is on and which of its 0x0901–0x0907 effects
//! are, or switch one of them.

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use openlogi_core::hid::LogiVoiceEffect;

use crate::cmd::diag::microphone::Switch;
use crate::cmd::diag::{exclude_agent, select_device};

#[derive(Debug, Args)]
pub struct LogiVoiceArgs {
    /// Switch LOGI VOICE, or the effect `--effect` names. The headset stores
    /// it; nothing is written to config.toml.
    #[arg(long, value_name = "SWITCH")]
    pub set: Option<Switch>,

    /// The effect `--set` switches instead of LOGI VOICE itself.
    #[arg(long, value_name = "EFFECT", requires = "set")]
    pub effect: Option<Effect>,

    /// Run against the device whose name contains this string
    /// (case-insensitive) instead of auto-selecting.
    #[arg(long, value_name = "NAME")]
    pub device: Option<String>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Effect {
    NoiseReduction,
    NoiseGate,
    Compressor,
    DeEsser,
    DePopper,
    Limiter,
    HighPassFilter,
}

impl From<Effect> for LogiVoiceEffect {
    fn from(effect: Effect) -> Self {
        match effect {
            Effect::NoiseReduction => Self::NoiseReduction,
            Effect::NoiseGate => Self::NoiseGate,
            Effect::Compressor => Self::Compressor,
            Effect::DeEsser => Self::DeEsser,
            Effect::DePopper => Self::DePopper,
            Effect::Limiter => Self::Limiter,
            Effect::HighPassFilter => Self::HighPassFilter,
        }
    }
}

pub async fn run(args: LogiVoiceArgs) -> Result<()> {
    let _agent_lock = exclude_agent().await?;
    let (route, name) = select_device(args.device.as_deref(), &[0x0900]).await?;
    println!("device: {name} ({route})");

    let before = openlogi_hid::get_logi_voice(&route)
        .await
        .context("read LOGI VOICE")?;
    println!("  LOGI VOICE: {}", on_off(before));
    let effects = openlogi_hid::get_logi_voice_effects(&route)
        .await
        .context("read the LOGI VOICE effects")?;
    for (effect, enabled) in &effects.effects {
        println!("    {effect:?}: {}", on_off(*enabled));
    }

    let Some(switch) = args.set else {
        return Ok(());
    };
    let requested = matches!(switch, Switch::On);
    if let Some(effect) = args.effect.map(LogiVoiceEffect::from) {
        let after = openlogi_hid::set_logi_voice_effect(&route, effect, requested)
            .await
            .with_context(|| format!("set the LOGI VOICE {effect:?}"))?;
        if after != requested {
            bail!(
                "LOGI VOICE {effect:?} write not applied: the headset still reports {}",
                on_off(after)
            );
        }
        println!("✓ LOGI VOICE {effect:?} {}", on_off(after));
        return Ok(());
    }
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
