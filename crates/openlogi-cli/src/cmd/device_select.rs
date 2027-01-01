//! Human-readable HID++ selection shared by direct diagnostics and agent commands.

use anyhow::{Context, Result, anyhow};
use openlogi_core::device::{Capabilities, DeviceInventory};
use openlogi_core::hid::DeviceRoute;

pub(super) struct Candidate {
    pub route: Option<DeviceRoute>,
    pub name: String,
    pub capabilities: Option<Capabilities>,
    pub hidpp10: bool,
}

pub(super) fn online_candidates(inventory: &DeviceInventory) -> Vec<Candidate> {
    inventory
        .paired
        .iter()
        .filter(|paired| paired.online)
        .map(|paired| Candidate {
            route: DeviceRoute::for_slot(inventory, paired.slot),
            name: paired
                .codename
                .clone()
                .unwrap_or_else(|| format!("Slot {}", paired.slot)),
            capabilities: paired.capabilities,
            hidpp10: paired.hidpp10,
        })
        .collect()
}

/// A unique exact name wins over longer substring matches. A shared route never
/// addresses one device safely, even when the name is unique.
pub(super) fn select_named_device(
    devices: &[Candidate],
    query: &str,
) -> Result<(DeviceRoute, String)> {
    let matches: Vec<_> = devices
        .iter()
        .filter(|candidate| {
            candidate
                .name
                .to_lowercase()
                .contains(&query.to_lowercase())
        })
        .collect();
    let chosen = match matches.as_slice() {
        [] => return Err(no_match_err(devices, query)),
        [only] => *only,
        several => {
            let mut exact = several
                .iter()
                .filter(|candidate| candidate.name.eq_ignore_ascii_case(query));
            match (exact.next(), exact.next()) {
                (Some(only), None) => *only,
                _ => {
                    return Err(anyhow!(
                        "ambiguous device selection: several online devices match `--device {query}`:\n{}\n  pass a longer or exact name to choose one.",
                        candidate_list(several)
                    ));
                }
            }
        }
    };
    let route = chosen
        .route
        .as_ref()
        .context("selected device has no resolvable agent route")?;
    let sharing: Vec<_> = devices
        .iter()
        .filter(|candidate| candidate.route.as_ref() == Some(route))
        .collect();
    if sharing.len() > 1 {
        return Err(anyhow!(
            "ambiguous agent route: several online devices share the route {route}:\n{}\n  it cannot address `{}` alone; no operation was attempted.",
            candidate_list(&sharing),
            chosen.name
        ));
    }
    Ok((route.clone(), chosen.name.clone()))
}

fn candidate_list(candidates: &[&Candidate]) -> String {
    candidates
        .iter()
        .map(|candidate| {
            format!(
                "    - {} ({})",
                candidate.name,
                candidate
                    .route
                    .as_ref()
                    .map_or_else(|| "route unavailable".into(), ToString::to_string)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn no_match_err(devices: &[Candidate], query: &str) -> anyhow::Error {
    if devices.is_empty() {
        return anyhow!("no online HID++ device found — is a Logi device paired and awake?");
    }
    let list = candidate_list(&devices.iter().collect::<Vec<_>>());
    anyhow!("no online device matches `--device {query}`.\n  online devices:\n{list}")
}
