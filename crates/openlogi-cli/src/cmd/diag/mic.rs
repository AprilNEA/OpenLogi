//! `openlogi diag mic` — read or set a USB microphone's HID++ `0x8370` gain
//! and mute, `0x8360` headphone volume and `0x8330` polar pattern.

use anyhow::{Context, Result, bail};
use clap::{ArgGroup, Args, ValueEnum};
use openlogi_core::hid::WriteError;
use openlogi_core::single_instance::{self, Role};
use openlogi_hid::{HeadphoneVolume, MicGain, MicPattern};
use openlogi_ipc::client::ConnectError;

use crate::cmd::diag::select_device;

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("mute_intent").args(["mute", "unmute"])))]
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
    #[arg(long)]
    mute: bool,

    /// Unmute the microphone.
    #[arg(long)]
    unmute: bool,

    /// Run against the device whose name contains this string
    /// (case-insensitive) instead of auto-selecting.
    #[arg(long, value_name = "NAME")]
    pub device: Option<String>,
}

/// What to do with the microphone's mute switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuteIntent {
    /// Leave it as it is.
    Keep,
    Mute,
    Unmute,
}

impl MicArgs {
    /// The one mute intent the flags name. Clap's `mute_intent` group makes
    /// `--mute` and `--unmute` exclusive, and this is the only reader of
    /// the two flags.
    #[must_use]
    pub fn mute_intent(&self) -> MuteIntent {
        match (self.mute, self.unmute) {
            (true, false) => MuteIntent::Mute,
            (false, true) => MuteIntent::Unmute,
            (false, false) => MuteIntent::Keep,
            (true, true) => unreachable!("clap's mute_intent group rejects both flags"),
        }
    }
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
    // The agent holds the microphone's channel and may write to it at any
    // time. It takes this lock before any HID I/O, so holding it to the end
    // keeps one from starting meanwhile; the endpoint check catches an agent
    // that is already up.
    let _agent_lock = single_instance::acquire(Role::Agent).context(
        "could not take the agent's instance lock; quit the OpenLogi agent, then run this again",
    )?;
    if !matches!(
        crate::agent::connect().await,
        Err(ConnectError::Endpoint(_))
    ) {
        bail!("the OpenLogi agent is running; quit it, then run this again");
    }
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
    // where the device has the feature. Any other failure stops the run
    // before a write follows a read the microphone did not answer.
    match optional(openlogi_hid::get_headphone_volume(&route).await)
        .context("read headphone volume")?
    {
        Some(volume) => println!("  current headphone volume: {volume}%"),
        None => println!("  headphone volume: not supported"),
    }
    match optional(openlogi_hid::get_mic_pattern(&route).await).context("read polar pattern")? {
        Some(pattern) => println!("  current pattern: {pattern:?}"),
        None => println!("  pattern: not supported"),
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

    let mute = match args.mute_intent() {
        MuteIntent::Keep => None,
        MuteIntent::Mute => Some(true),
        MuteIntent::Unmute => Some(false),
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

/// `None` when the microphone lacks the feature; every other failure is
/// an error.
fn optional<T>(result: Result<T, WriteError>) -> Result<Option<T>, WriteError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(WriteError::FeatureUnsupported { .. }) => Ok(None),
        Err(error) => Err(error),
    }
}

fn on_off(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{MicArgs, MuteIntent};

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        args: MicArgs,
    }

    fn parse(flags: &[&str]) -> Result<MicArgs, clap::Error> {
        Cli::try_parse_from(std::iter::once("mic").chain(flags.iter().copied())).map(|cli| cli.args)
    }

    #[test]
    fn the_mute_flags_name_one_intent() {
        assert_eq!(parse(&[]).unwrap().mute_intent(), MuteIntent::Keep);
        assert_eq!(parse(&["--mute"]).unwrap().mute_intent(), MuteIntent::Mute);
        assert_eq!(
            parse(&["--unmute"]).unwrap().mute_intent(),
            MuteIntent::Unmute
        );
    }

    #[test]
    fn mute_and_unmute_together_are_rejected() {
        parse(&["--mute", "--unmute"]).unwrap_err();
    }

    #[test]
    fn the_documented_examples_parse() {
        let args = parse(&[
            "--gain",
            "80",
            "--volume",
            "40",
            "--pattern",
            "omni",
            "--device",
            "yeti",
        ])
        .unwrap();
        assert_eq!(args.gain, Some(80));
        assert_eq!(args.volume, Some(40));
        assert!(args.pattern.is_some());
        assert_eq!(args.device.as_deref(), Some("yeti"));
        parse(&["--gain", "101"]).unwrap_err();
        parse(&["--pattern", "shotgun"]).unwrap_err();
    }
}
