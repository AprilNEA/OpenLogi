//! Direct HID++ diagnostics. Persistent settings live in the per-device TOML table.
use anyhow::Result;
use clap::{Args, Subcommand};
use openlogi_core::config::analog::AnalogSettings;
use openlogi_hid::host::g512;
use serde_json::json;

use super::diag::select_device;

#[derive(Debug, Args)]
pub struct Target {
    /// Select a unique device name or substring.
    #[arg(long, global = true, value_name = "NAME")]
    device: Option<String>,
    /// Print machine-readable results.
    #[arg(long, global = true)]
    json: bool,
}

#[derive(Debug, Args)]
pub struct AnalogArgs {
    #[command(flatten)]
    target: Target,
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Read maximum travel, the current slot, key names and installed switches.
    Show,
    #[command(skip)]
    Switches,
    /// Start an asynchronous switch scan. Check the result with 'diag switches'.
    Scan,
    /// Replace all four live tags without switching profile mode. Missing fields take defaults.
    /// This does not save to config.toml. Example JSON
    /// '{"global_actuation":1.5,"rapid_trigger":true,"rt_distance":{"W":0.3}}'
    Set {
        /// Complete analog table as one JSON object.
        #[arg(value_parser=parse_settings,value_name="JSON")]
        settings: Box<AnalogSettings>,
    },
}

fn parse_settings(raw: &str) -> Result<Box<AnalogSettings>, String> {
    serde_json::from_str(raw).map_err(|error| error.to_string())
}

pub async fn switches(target: Target) -> Result<()> {
    run(AnalogArgs {
        target,
        action: Action::Switches,
    })
    .await
}

pub async fn run(AnalogArgs { target, action }: AnalogArgs) -> Result<()> {
    let _guard = crate::agent::direct_access().await?;
    let feature = match action {
        Action::Scan | Action::Switches => 0x1b20,
        _ => 0x1b08,
    };
    let (route, name) = select_device(target.device.as_deref(), &[feature]).await?;
    if !target.json {
        println!("device: {name} ({route})");
    }
    let result = match action {
        Action::Switches => {
            let switches = g512::switches(&route).await?;
            if !target.json {
                print_switches(&switches);
            }
            json!(switches)
        }
        Action::Show => {
            let info = g512::show(&route).await?;
            if !target.json {
                println!("maximum travel: {:.1} mm", info.max_travel_mm);
                if let Some(slot) = info.active_slot {
                    println!("active slot: {slot}");
                }
                print_switches(&info.switches);
            }
            json!(info)
        }
        Action::Scan => {
            g512::scan(&route).await?;
            if !target.json {
                println!("Switch scan started.");
            }
            json!({"started":true})
        }
        Action::Set { settings } => {
            g512::apply_analog(&route, &settings).await?;
            if !target.json {
                println!("Live analog settings applied until reset or disconnect.");
            }
            json!({"applied":true,"persistent":false})
        }
    };
    if target.json {
        println!(
            "{}",
            json!({"device":name,"route":route.to_string(),"result":result})
        );
    }
    Ok(())
}

fn print_switches(info: &g512::SwitchInfo) {
    println!("TMR slots: {:?}", info.analog_slots);
    for key in &info.keys {
        let marker = if info.analog_slots.contains(&key.index) {
            " TMR"
        } else {
            ""
        };
        println!("{:3}  cid:{:<4} {}{marker}", key.index, key.cid, key.name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, cmd::Command};
    use clap::Parser;

    #[test]
    fn analog_cli_parses_settings_and_rejects_bad_distances() {
        let parse = |value: &str| {
            Cli::try_parse_from([
                "openlogi", "analog", "set", value, "--device", "G512", "--json",
            ])
        };
        let cli = parse(r#"{"actuation":{"W":1.2},"rapid_trigger":true}"#).unwrap();
        let Some(Command::Analog(AnalogArgs {
            target,
            action: Action::Set { settings },
        })) = cli.cmd
        else {
            panic!("expected analog set")
        };
        assert_eq!(target.device.as_deref(), Some("G512"));
        assert!(target.json && settings.rapid_trigger);
        assert_eq!(settings.actuation["W"].tenths(), 12);
        parse(r#"{"global_rt_distance":3.0}"#).unwrap_err();
        parse(r#"{"typo":1.5}"#).unwrap_err();
        for action in ["show", "scan"] {
            Cli::try_parse_from(["openlogi", "analog", action, "--json"]).unwrap();
        }
        Cli::try_parse_from(["openlogi", "diag", "switches", "--json"]).unwrap();
    }
}
