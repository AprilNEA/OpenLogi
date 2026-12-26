//! Wired G512 X 75 diagnostics. Lighting can use the live agent so it
//! keeps managing idle timeouts and repainting after a scan.

use crate::agent;
use anyhow::{Context, Result, anyhow, bail};
use clap::Subcommand;
use openlogi_core::config::{Lighting, lighting::ControlIndex};
use openlogi_hid::host::g512;
use openlogi_ipc::client::ConnectError;
use std::{collections::BTreeSet, path::PathBuf};

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Unique substring of the online keyboard name.
    #[arg(long, default_value = "G512 X 75", global = true)]
    device: String,
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Apply a complete lighting table without saving config.toml. Startup writes firmware settings.
    Lighting {
        /// Inline TOML, for example 'keys = { W = "ff0000" }'.
        #[arg(required_unless_present = "file", conflicts_with = "file")]
        settings: Option<Lighting>,
        /// Read the fields of a lighting table from this TOML file (no table header).
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// List on-device effect slots, UUIDs and names. Requires a stopped agent.
    Slots,
    /// Read stored locks, replace live locks, or watch the hardware button. Requires a stopped agent.
    #[command(group=clap::ArgGroup::new("operation").args(["lock","clear","watch","reset"]))]
    GameMode {
        /// Replace all locked controls with these decimal ControlList indices.
        #[arg(long, value_delimiter = ',', value_name = "INDEX,...")]
        lock: Vec<ControlIndex>,
        /// Empty the live mask.
        #[arg(long)]
        clear: bool,
        /// Restore the default live mask (left Windows key only).
        #[arg(long)]
        reset: bool,
        /// Report button state changes until disconnected.
        #[arg(long)]
        watch: bool,
    },
}

fn settings(inline: Option<Lighting>, file: Option<PathBuf>) -> Result<Lighting> {
    match (inline, file) {
        (Some(value), None) => Ok(value),
        (None, Some(path)) => std::fs::read_to_string(&path)
            .with_context(|| format!("could not read {}", path.display()))?
            .parse()
            .context("invalid lighting settings"),
        _ => bail!("supply inline lighting settings or --file"),
    }
}

pub async fn run(args: Args) -> Result<()> {
    let client = match agent::connect().await {
        Ok(client) if matches!(args.action, Action::Lighting { .. }) => Some(client),
        Ok(_) => bail!("quit the OpenLogi agent before using direct G512 diagnostics"),
        Err(ConnectError::Endpoint(_)) => None,
        Err(error) => return Err(error.into()),
    };
    let _guard = if client.is_none() {
        Some(agent::direct_access().await?)
    } else {
        None
    };
    let (route, name) = if let Some(client) = &client {
        let snapshot = agent::snapshot(client).await?;
        super::select_inventory_device(&snapshot.inventory, &args.device)?
    } else {
        super::select_device(Some(&args.device), &[]).await?
    };
    if !route.is_g512_x_75() {
        bail!("{name} is not a wired G512 X 75");
    }
    match args.action {
        Action::Lighting {
            settings: inline,
            file,
        } => {
            let light = settings(inline, file)?;
            if let Some(client) = client {
                agent::call(client.set_lighting(tarpc::context::current(), route, light))
                    .await
                    .map_err(|failure| {
                        anyhow!("agent did not confirm the lighting change ({failure:?})")
                    })??;
                println!("Applied lighting to {name} via the agent.");
            } else {
                g512::apply(&route, &light).await?;
                println!(
                    "Tested lighting on {name} and restored onboard mode. Run the agent for persistent control."
                );
            }
        }
        Action::Slots => {
            for entry in g512::stored_effects(&route).await? {
                println!(
                    "{}  {}  {:?}",
                    entry.slot,
                    openlogi_fixture::format_hex(&entry.uuid),
                    entry.name
                );
            }
        }
        Action::GameMode { watch: true, .. } => {
            println!("Waiting for the Game Mode button on {name}.");
            g512::watch_game_mode(&route, |state| println!("Game Mode {state:?}")).await?;
        }
        Action::GameMode {
            lock, clear, reset, ..
        } => {
            if lock.is_empty() && !clear && !reset {
                let keys = g512::game_mode_mask(&route).await?;
                let indices: Vec<_> = keys.into_iter().map(ControlIndex::into_inner).collect();
                println!("Onboard profile locked controls {indices:?}");
            } else {
                let keys: BTreeSet<_> = if reset {
                    [ControlIndex::try_new(0x47)?].into()
                } else {
                    lock.into_iter().collect()
                };
                g512::write_game_mode_mask(&route, &keys).await?;
                println!("Updated the live mask on {name}. Use its button to toggle Game Mode.");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::Cli;
    use clap::Parser;

    #[test]
    fn g512_diagnostics_accept_lighting_and_reject_invalid_masks_and_effects() {
        let parse = |args: &[&str]| {
            Cli::try_parse_from(
                ["openlogi", "diag", "g512"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
        };
        parse(&[
            "lighting",
            "effect = { wave = { direction = 'center_in' } }",
        ])
        .unwrap();
        parse(&["lighting", "--file", "settings.toml"]).unwrap();
        parse(&["game-mode", "--lock", "3,71"]).unwrap();
        parse(&["game-mode", "--watch", "--clear"]).unwrap_err();
        parse(&["game-mode", "--lock", "128"]).unwrap_err();
        parse(&["lighting", "effect = { ripple = { rate_ms = 1 } }"]).unwrap_err();
        parse(&["lighting"]).unwrap_err();
    }
}
