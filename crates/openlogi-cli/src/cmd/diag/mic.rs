//! `openlogi diag mic` — read or set a USB microphone's HID++ `0x8370` gain
//! and mute, `0x8360` headphone volume, `0x8350` blend and `0x8330` polar
//! pattern.

use anyhow::{Context, Result, bail};
use clap::{Arg, ArgAction, ArgGroup, ArgMatches, Args, Command, FromArgMatches, Id, ValueEnum};
use openlogi_core::hid::WriteError;
use openlogi_core::single_instance::{self, Role};
use openlogi_hid::{HeadphoneVolume, MicBlend, MicGain, MicPattern};
use openlogi_ipc::client::ConnectError;

use crate::cmd::diag::select_device;

#[derive(Debug, Args)]
pub struct MicArgs {
    /// Gain to write, in percent (0 to 100). It goes to the microphone only;
    /// nothing is written to config.toml.
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=100))]
    pub gain: Option<u8>,

    /// Headphone volume to write, in percent (0 to 100).
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=100))]
    pub volume: Option<u8>,

    /// What the microphone's headphone output plays, from 0 (only the
    /// microphone) to 100 (only the computer).
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=100))]
    pub blend: Option<u8>,

    /// Polar pattern to select.
    #[arg(long, value_enum)]
    pub pattern: Option<PatternArg>,

    #[command(flatten)]
    pub mute: MuteIntent,

    /// Run against the device whose name contains this string
    /// (case-insensitive) instead of auto-selecting.
    #[arg(long, value_name = "NAME")]
    pub device: Option<String>,
}

/// What to do with the microphone's mute switch: the one meaning of
/// `--mute` and `--unmute`, which clap rejects together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuteIntent {
    /// Leave it as it is.
    Keep,
    Mute,
    Unmute,
}

impl MuteIntent {
    const GROUP: &str = "mute_intent";
    const MUTE: &str = "mute";
    const UNMUTE: &str = "unmute";

    /// The mute state to write, if any.
    fn requested(self) -> Option<bool> {
        match self {
            Self::Keep => None,
            Self::Mute => Some(true),
            Self::Unmute => Some(false),
        }
    }
}

impl Args for MuteIntent {
    fn augment_args(command: Command) -> Command {
        command
            .arg(
                Arg::new(Self::MUTE)
                    .long(Self::MUTE)
                    .help("Mute the microphone")
                    .action(ArgAction::SetTrue),
            )
            .arg(
                Arg::new(Self::UNMUTE)
                    .long(Self::UNMUTE)
                    .help("Unmute the microphone")
                    .action(ArgAction::SetTrue),
            )
            .group(ArgGroup::new(Self::GROUP).args([Self::MUTE, Self::UNMUTE]))
    }

    fn augment_args_for_update(command: Command) -> Command {
        Self::augment_args(command)
    }
}

impl FromArgMatches for MuteIntent {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        Ok(match matches.get_one::<Id>(Self::GROUP).map(Id::as_str) {
            Some(Self::MUTE) => Self::Mute,
            Some(Self::UNMUTE) => Self::Unmute,
            _ => Self::Keep,
        })
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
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
    match optional(openlogi_hid::get_mic_blend(&route).await).context("read microphone blend")? {
        Some(blend) => println!("  current blend: {blend}% computer"),
        None => println!("  blend: not supported"),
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

    if let Some(raw) = args.blend {
        let requested = MicBlend::try_new(raw).context("microphone blend")?;
        let applied = openlogi_hid::set_mic_blend(&route, requested)
            .await
            .context("set microphone blend")?;
        if applied != requested {
            bail!(
                "blend write not applied: requested {requested}%, microphone confirms {applied}%"
            );
        }
        println!("✓ blend set to {applied}% computer");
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

    if let Some(requested) = args.mute.requested() {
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
        assert_eq!(parse(&[]).unwrap().mute, MuteIntent::Keep);
        assert_eq!(parse(&["--mute"]).unwrap().mute, MuteIntent::Mute);
        assert_eq!(parse(&["--unmute"]).unwrap().mute, MuteIntent::Unmute);
    }

    #[test]
    fn mute_and_unmute_together_are_rejected() {
        let error = parse(&["--mute", "--unmute"]).unwrap_err();

        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn the_documented_examples_parse() {
        let args = parse(&[
            "--gain",
            "80",
            "--volume",
            "40",
            "--blend",
            "30",
            "--pattern",
            "omni",
            "--device",
            "yeti",
        ])
        .unwrap();
        assert_eq!(args.gain, Some(80));
        assert_eq!(args.volume, Some(40));
        assert_eq!(args.blend, Some(30));
        assert!(args.pattern.is_some());
        assert_eq!(args.device.as_deref(), Some("yeti"));
        parse(&["--gain", "101"]).unwrap_err();
        parse(&["--blend", "101"]).unwrap_err();
        parse(&["--pattern", "shotgun"]).unwrap_err();
    }
}
