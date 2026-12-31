//! `openlogi diag dpi` — DPI write round-trip.

use std::fmt;

use anyhow::{Context, Result};
use clap::Args;
use openlogi_hid::DpiCapabilities;
use openlogi_hid::write::WriteError;

use crate::cmd::diag::select_device;

#[derive(Debug, Args)]
pub struct DpiArgs {
    /// DPI to set during the test. Must be one of the values reported by the
    /// device's HID++ AdjustableDpi feature.
    #[arg(long)]
    pub target: Option<u16>,

    /// Run against the device whose name contains this string
    /// (case-insensitive) instead of auto-selecting. Useful when several
    /// devices are paired (e.g. a mouse and a keyboard over Bluetooth).
    #[arg(long, value_name = "NAME")]
    pub device: Option<String>,
}

pub async fn run(args: DpiArgs) -> Result<()> {
    // 0x2201 AdjustableDpi / 0x2202 ExtendedAdjustableDpi — auto-skip devices
    // (keyboards) that expose neither. Newer mice ship only 0x2202.
    let (route, name) = select_device(args.device.as_deref(), &[0x2201, 0x2202]).await?;
    println!("device: {name} ({route})");

    let info = openlogi_hid::get_dpi_info(&route)
        .await
        .context("read DPI capabilities")?;
    let before = info.current;
    println!("  current DPI: {before}");
    println!("  supported DPI: {}", DpiSummaryDisplay(&info.capabilities));

    let target = match args.target {
        Some(target) => {
            let target = target.into();
            if !info.capabilities.contains(target) {
                anyhow::bail!(
                    "target {target} is not in the device-reported DPI list ({})",
                    DpiSummaryDisplay(&info.capabilities)
                );
            }
            target
        }
        None => info
            .capabilities
            .adjacent_test_target(before)
            .context("device reports fewer than two DPI values; pass --target to choose one")?,
    };
    if target == before {
        println!(
            "  target {target} equals current — pick a different --target to exercise the write"
        );
        return Ok(());
    }

    println!("  writing DPI: {target}");
    let written = async {
        match openlogi_hid::set_dpi(&route, target).await {
            Ok(()) => openlogi_hid::get_dpi(&route)
                .await
                .context("read DPI after write"),
            // The write path already re-wrote once and reports the value the
            // device kept; whether that is a fault is decided below, and a device
            // that snapped to another supported value still gets restored.
            Err(WriteError::DpiNotApplied { actual, .. }) => Ok(actual),
            Err(error) => Err(error).context("write DPI"),
        }
    };
    let after = super::restore_after(written, async {
        println!("  restoring DPI: {before}");
        openlogi_hid::set_dpi(&route, before)
            .await
            .context("restore DPI")
    })
    .await?;
    println!("  read-back DPI: {after}");

    // `target` is always a device-reported value, so a mismatch means the
    // device adjusted it — fine if it landed on another supported value, but a
    // no-op write (`after == before`) or an off-list read-back is a real fault.
    // (`target != before` is guaranteed by the early return above.)
    if after == before {
        anyhow::bail!("DPI write failed: requested {target}, device still reports {before}");
    }
    if after != target {
        if info.capabilities.contains(after) {
            println!("  note: device snapped {target} → {after}");
        } else {
            anyhow::bail!(
                "DPI write failed: requested {target}, device reports {after} \
                 which is not in its supported list"
            );
        }
    }

    println!("✓ DPI round-trip OK");
    Ok(())
}

struct DpiSummaryDisplay<'a>(&'a DpiCapabilities);

impl fmt::Display for DpiSummaryDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let capabilities = self.0;
        let values = capabilities.values();
        if values.len() <= 12 {
            let mut separator = "";
            for value in values {
                write!(f, "{separator}{value}")?;
                separator = ", ";
            }
            return Ok(());
        }
        write!(
            f,
            "{}..{} (step ≈ {}, {} values)",
            capabilities.min(),
            capabilities.max(),
            capabilities.step_hint(),
            values.len()
        )
    }
}

#[cfg(test)]
mod summarize_dpi_tests {
    use openlogi_hid::DpiCapabilities;

    use super::DpiSummaryDisplay;

    #[test]
    fn lists_values_verbatim_at_the_twelve_value_boundary() {
        let values: Vec<u16> = (1..=12).map(|n| n * 100).collect();
        let caps = DpiCapabilities::new(values).expect("non-empty");

        assert_eq!(
            DpiSummaryDisplay(&caps).to_string(),
            "100, 200, 300, 400, 500, 600, 700, 800, 900, 1000, 1100, 1200"
        );
    }

    #[test]
    fn switches_to_a_range_summary_past_twelve_values() {
        let values: Vec<u16> = (1..=13).map(|n| n * 100).collect();
        let caps = DpiCapabilities::new(values).expect("non-empty");

        assert_eq!(
            DpiSummaryDisplay(&caps).to_string(),
            "100..1300 (step ≈ 100, 13 values)"
        );
    }
}
