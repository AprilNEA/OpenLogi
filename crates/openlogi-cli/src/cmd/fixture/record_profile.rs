//! `openlogi fixture record profile` Agent-only semantic capture.

use std::future::Future;
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use clap::Args;
use openlogi_core::device::{Capabilities, DeviceInventory, PairedDevice, StandaloneDevice};
use openlogi_core::hid::{
    DeviceRoute, HeadphoneVolume, MicBlend, MicGain, MicPattern, SidetoneLevel, WriteError,
};
use openlogi_fixture::{
    DeviceProfile, FIXTURE_SCHEMA_VERSION, ProfileDeviceSettings, ProfileSetting, ProfileSupport,
};
use openlogi_ipc::client::ConnectError;
use openlogi_ipc::{AgentClient, AgentSnapshot};
use tarpc::context;

use crate::agent::{self, CallFailure};

mod sanitize;
mod selection;

use selection::TargetLocation;

/// Arguments for one privacy-safe semantic device profile capture.
#[derive(Debug, Args)]
pub struct RecordProfileArgs {
    /// Synthetic fixture profile ID; never use a hardware serial or host identifier.
    #[arg(long)]
    pub id: String,
    /// Human-readable synthetic profile name.
    #[arg(long)]
    pub name: String,
    /// Final version-1 JSON profile path.
    #[arg(long)]
    pub output: PathBuf,
    /// Case-insensitive exact display name, or exact rendered device route.
    #[arg(long)]
    pub device: Option<String>,
    /// Replace an existing output only after capture and validation succeed.
    #[arg(long)]
    pub force: bool,
}

/// Capture only through the running Agent. This path deliberately has no
/// native-enumeration import, fallback, or process-spawn branch.
pub async fn run(args: RecordProfileArgs) -> Result<()> {
    validate_metadata(&args)?;
    super::output::ensure_output_available(&args.output, args.force)?;
    let client = connect_to_agent().await?;
    capture_connected(args, client).await
}

pub(super) struct CapturedProfile {
    pub(super) profile: DeviceProfile,
    pub(super) selected_route: DeviceRoute,
}

type ProfileCaptureParts = (
    Vec<DeviceInventory>,
    Vec<StandaloneDevice>,
    Vec<ProfileDeviceSettings>,
    DeviceRoute,
);

pub(super) async fn capture_for_contribution(
    id: String,
    name: String,
    selector: Option<&str>,
) -> Result<CapturedProfile> {
    let connection = connect_to_agent().await?;
    capture_connected_profile(&connection, selector, id, name).await
}

async fn connect_to_agent() -> Result<AgentClient> {
    agent::connect()
        .await
        .map_err(|error| safe_connect_error(&error))
}

fn safe_connect_error(error: &ConnectError) -> anyhow::Error {
    match error {
        ConnectError::Endpoint(_) => anyhow!(
            "could not reach the running OpenLogi Agent; start the Agent and retry (semantic \
             profile capture has no direct-hardware fallback)"
        ),
        ConnectError::Handshake(_) => anyhow!(
            "the running OpenLogi Agent did not complete a healthy IPC handshake; restart it and \
             retry (no profile was written)"
        ),
        ConnectError::Skew(skew) => anyhow!(
            "{skew}; update or restart OpenLogi so both processes match (no profile was written)"
        ),
        ConnectError::Timeout => anyhow!(
            "timed out reaching the running OpenLogi Agent; restart it and retry (semantic \
             profile capture has no direct-hardware fallback, and no profile was written)"
        ),
    }
}

async fn capture_connected(args: RecordProfileArgs, client: AgentClient) -> Result<()> {
    let captured =
        capture_connected_profile(&client, args.device.as_deref(), args.id, args.name).await?;
    let profile = captured.profile;
    super::output::write_json_atomically(&args.output, &profile, args.force, "device profile")?;

    println!(
        "Recorded semantic profile `{}` to {} through the running Agent.",
        profile.id,
        args.output.display()
    );
    println!(
        "The captured values are semantic review candidates, not proof of physical or protocol \
         correctness. Review the profile before committing it."
    );
    Ok(())
}

async fn capture_connected_profile(
    client: &AgentClient,
    selector: Option<&str>,
    id: String,
    name: String,
) -> Result<CapturedProfile> {
    let snapshot = agent::snapshot(client).await?;

    let captured = capture_profile(client, snapshot, selector, id, name).await?;
    captured
        .profile
        .validate()
        .context("captured semantic profile failed version-1 validation; no profile was written")?;
    Ok(captured)
}

fn validate_metadata(args: &RecordProfileArgs) -> Result<()> {
    if args.id.trim().is_empty() {
        bail!("--id must be a nonempty synthetic identifier");
    }
    if args.name.trim().is_empty() {
        bail!("--name must be a nonempty synthetic profile name");
    }
    Ok(())
}

async fn capture_profile(
    client: &AgentClient,
    snapshot: AgentSnapshot,
    selector: Option<&str>,
    id: String,
    name: String,
) -> Result<CapturedProfile> {
    // Runtime status, camera, foreground-app, and pairing facts are dropped at
    // this boundary and can never enter the serializable profile value.
    let AgentSnapshot {
        inventory,
        standalone,
        ..
    } = snapshot;
    let candidates = selection::target_candidates(&inventory, &standalone);
    let selected = selection::select_target(&candidates, selector)?;

    let (inventories, standalone, settings, selected_route) = match selected.location {
        TargetLocation::Inventory {
            inventory: inventory_index,
            device: device_index,
        } => {
            let source = inventory
                .get(inventory_index)
                .ok_or_else(|| anyhow!("the Agent snapshot changed during target selection"))?;
            capture_inventory(client, source, device_index).await?
        }
        TargetLocation::Standalone { device } => {
            let source = standalone
                .get(device)
                .ok_or_else(|| anyhow!("the Agent snapshot changed during target selection"))?;
            capture_standalone(source)?
        }
    };

    Ok(CapturedProfile {
        profile: DeviceProfile {
            schema_version: FIXTURE_SCHEMA_VERSION,
            id,
            name,
            inventories,
            standalone,
            settings,
        },
        selected_route,
    })
}

async fn capture_inventory(
    client: &AgentClient,
    source: &DeviceInventory,
    selected_device: usize,
) -> Result<ProfileCaptureParts> {
    let mut retained = source.clone();
    if retained.receiver.unique_id.is_none() {
        retained.paired = vec![source.paired.get(selected_device).cloned().ok_or_else(|| {
            anyhow!("the selected direct device is absent from the Agent snapshot")
        })?];
    }

    let source_routes = retained
        .paired
        .iter()
        .map(|device| {
            DeviceRoute::for_slot(&retained, device.slot).ok_or_else(|| {
                anyhow!("a retained Agent inventory route is not safely addressable")
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let retained_selected = if retained.receiver.unique_id.is_none() {
        0
    } else {
        selected_device
    };
    sanitize::inventory(&mut retained)?;

    // A paired device with a zero unit id and no serial number gets no identity
    // representation in the fixture's ledger (openlogi-fixture's generate step
    // skips it on this exact condition), so it has no principal for a settings
    // route — or even a presence in `inventories.paired` — to resolve to.
    // Leaving it in the capture produces a profile the generator can record
    // but never verify; drop it instead (#1666), never the selected device.
    let selected_slot = retained
        .paired
        .get(retained_selected)
        .ok_or_else(|| anyhow!("the selected device is absent from the retained inventory"))?
        .slot;
    let mut paired_with_routes: Vec<(DeviceRoute, PairedDevice)> =
        source_routes.into_iter().zip(retained.paired).collect();
    paired_with_routes.retain(|(_, device)| {
        device.slot == selected_slot
            || device
                .model_info
                .as_ref()
                .is_some_and(|model| model.unit_id != [0; 4] || model.serial_number.is_some())
    });
    let (source_routes, paired): (Vec<_>, Vec<_>) = paired_with_routes.into_iter().unzip();
    retained.paired = paired;

    let profile_routes = retained
        .paired
        .iter()
        .map(|device| {
            DeviceRoute::for_slot(&retained, device.slot)
                .ok_or_else(|| anyhow!("a sanitized profile route is not addressable"))
        })
        .collect::<Result<Vec<_>>>()?;
    let retained_selected = retained
        .paired
        .iter()
        .position(|device| device.slot == selected_slot)
        .ok_or_else(|| anyhow!("the selected device did not survive capture filtering"))?;
    let selected_route = profile_routes
        .get(retained_selected)
        .cloned()
        .ok_or_else(|| anyhow!("the sanitized selected profile route is absent"))?;

    let mut settings = Vec::with_capacity(retained.paired.len());
    for ((source_route, profile_route), device) in source_routes
        .iter()
        .zip(profile_routes)
        .zip(&retained.paired)
    {
        settings.push(capture_hidpp_settings(client, source_route, profile_route, device).await?);
    }
    Ok((vec![retained], Vec::new(), settings, selected_route))
}

async fn capture_hidpp_settings(
    client: &AgentClient,
    source_route: &DeviceRoute,
    profile_route: DeviceRoute,
    device: &PairedDevice,
) -> Result<ProfileDeviceSettings> {
    let capabilities = device.capabilities.ok_or_else(|| {
        anyhow!(
            "a retained HID++ route has no captured capability facts; refusing to guess setting \
             support (no profile was written)"
        )
    })?;

    let dpi = gated_read("DPI", device.online, capabilities.pointer, || {
        agent::call(client.read_dpi(context::current(), source_route.clone()))
    })
    .await?;
    let smartshift = if device.online {
        semantic_read(
            "SmartShift",
            agent::call(client.read_smartshift(context::current(), source_route.clone())),
        )
        .await?
    } else {
        return Err(unknown_offline_support("SmartShift"));
    };
    let wheel = gated_read("wheel", device.online, capabilities.hires_wheel, || {
        agent::call(client.read_wheel(context::current(), source_route.clone()))
    })
    .await?;
    let backlight = gated_read("backlight", device.online, capabilities.backlight, || {
        agent::call(client.read_backlight(context::current(), source_route.clone()))
    })
    .await?;
    let disable_keys = gated_read(
        "Disable Keys",
        device.online,
        capabilities.disable_keys,
        || agent::call(client.read_disable_keys(context::current(), source_route.clone())),
    )
    .await?;

    let fn_lock = gated_read("fn-lock", device.online, capabilities.fn_lock, || {
        agent::call(client.read_fn_lock(context::current(), source_route.clone()))
    })
    .await?;
    let report_rate = gated_read(
        "report-rate",
        device.online,
        capabilities.report_rate,
        || agent::call(client.read_report_rate(context::current(), source_route.clone())),
    )
    .await?;
    let mut easy_switch = gated_read(
        "Easy-Switch",
        device.online,
        capabilities.easy_switch,
        || agent::call(client.read_easy_switch_hosts(context::current(), source_route.clone())),
    )
    .await?;
    if let Some(hosts) = easy_switch.value_mut() {
        sanitize::easy_switch_hosts(hosts);
    }
    let pointer_speed = gated_read(
        "pointer-speed",
        device.online,
        capabilities.pointer_scaling,
        || agent::call(client.read_pointer_speed(context::current(), source_route.clone())),
    )
    .await?;
    let force_sensing = gated_read(
        "press-force",
        device.online,
        capabilities.force_sensing,
        || agent::call(client.read_force_sensing(context::current(), source_route.clone())),
    )
    .await?;
    let AudioSettings {
        sidetone,
        mic_gain,
        mic_mute,
        headphone_volume,
        mic_pattern,
        mic_blend,
    } = capture_audio_settings(client, source_route, device.online, capabilities).await?;

    Ok(ProfileDeviceSettings {
        route: profile_route,
        dpi,
        smartshift,
        wheel,
        backlight,
        fn_lock,
        report_rate,
        easy_switch,
        pointer_speed,
        force_sensing,
        disable_keys,
        sidetone,
        mic_gain,
        mic_mute,
        headphone_volume,
        mic_pattern,
        mic_blend,
        lighting: profile_support(capabilities.lighting),
        light: ProfileSupport::Unsupported,
    })
}

/// The audio families of one HID++ device: a headset's sidetone and a
/// microphone's gain, mute, headphone volume, polar pattern and blend.
struct AudioSettings {
    sidetone: ProfileSetting<SidetoneLevel>,
    mic_gain: ProfileSetting<MicGain>,
    mic_mute: ProfileSetting<bool>,
    headphone_volume: ProfileSetting<HeadphoneVolume>,
    mic_pattern: ProfileSetting<MicPattern>,
    mic_blend: ProfileSetting<MicBlend>,
}

async fn capture_audio_settings(
    client: &AgentClient,
    source_route: &DeviceRoute,
    online: bool,
    capabilities: Capabilities,
) -> Result<AudioSettings> {
    let sidetone = gated_read("sidetone", online, capabilities.sidetone, || {
        agent::call(client.read_sidetone(context::current(), source_route.clone()))
    })
    .await?;
    let mic_gain = gated_read("microphone gain", online, capabilities.mic_gain, || {
        agent::call(client.read_mic_gain(context::current(), source_route.clone()))
    })
    .await?;
    let mic_mute = gated_read("microphone mute", online, capabilities.mic_mute, || {
        agent::call(client.read_mic_mute(context::current(), source_route.clone()))
    })
    .await?;
    let headphone_volume = gated_read(
        "headphone volume",
        online,
        capabilities.headphone_volume,
        || agent::call(client.read_headphone_volume(context::current(), source_route.clone())),
    )
    .await?;
    let mic_pattern = gated_read("polar pattern", online, capabilities.mic_pattern, || {
        agent::call(client.read_mic_pattern(context::current(), source_route.clone()))
    })
    .await?;
    let mic_blend = gated_read("microphone blend", online, capabilities.mic_blend, || {
        agent::call(client.read_mic_blend(context::current(), source_route.clone()))
    })
    .await?;
    Ok(AudioSettings {
        sidetone,
        mic_gain,
        mic_mute,
        headphone_volume,
        mic_pattern,
        mic_blend,
    })
}

/// One setting family: what the capability facts settle without asking, else
/// what the agent reads from the online device. `read` runs only in the
/// second case, so no request goes out for a setting the facts settle.
async fn gated_read<T, Fut>(
    family: &'static str,
    online: bool,
    supported: bool,
    read: impl FnOnce() -> Fut,
) -> Result<ProfileSetting<T>>
where
    Fut: Future<Output = Result<Result<T, WriteError>, CallFailure>>,
{
    match capability_setting(online, supported) {
        Some(setting) => Ok(setting),
        None => semantic_read(family, read()).await,
    }
}

fn capability_setting<T>(online: bool, supported: bool) -> Option<ProfileSetting<T>> {
    if !supported {
        Some(ProfileSetting::Unsupported)
    } else if online {
        None
    } else {
        Some(ProfileSetting::Unavailable)
    }
}

fn unknown_offline_support(family: &str) -> anyhow::Error {
    anyhow!(
        "a retained offline HID++ route has no captured {family} capability fact; refusing to \
         guess support (no profile was written)"
    )
}

async fn semantic_read<T>(
    family: &'static str,
    call: impl Future<Output = Result<Result<T, WriteError>, CallFailure>>,
) -> Result<ProfileSetting<T>> {
    let result = call.await.map_err(|_| safe_read_error(family))?;
    match result {
        Ok(value) => Ok(ProfileSetting::Supported(value)),
        Err(WriteError::FeatureUnsupported { .. }) => Ok(ProfileSetting::Unsupported),
        Err(_) => Err(safe_read_error(family)),
    }
}

fn safe_read_error(family: &str) -> anyhow::Error {
    anyhow!(
        "the running Agent could not complete the online {family} semantic read; transient, \
         transport, protocol, timeout, open, and disconnect errors abort capture (no profile was \
         written)"
    )
}

fn capture_standalone(source: &StandaloneDevice) -> Result<ProfileCaptureParts> {
    let mut retained = source.clone();
    sanitize::standalone(&mut retained)?;
    let route = retained.route();
    let light_supported = retained.light_capabilities.is_some_and(|capabilities| {
        capabilities.power
            || capabilities.brightness.is_some()
            || capabilities.temperature.is_some()
    });
    let settings = ProfileDeviceSettings {
        route: route.clone(),
        dpi: ProfileSetting::Unsupported,
        smartshift: ProfileSetting::Unsupported,
        wheel: ProfileSetting::Unsupported,
        backlight: ProfileSetting::Unsupported,
        fn_lock: ProfileSetting::Unsupported,
        report_rate: ProfileSetting::Unsupported,
        easy_switch: ProfileSetting::Unsupported,
        pointer_speed: ProfileSetting::Unsupported,
        force_sensing: ProfileSetting::Unsupported,
        disable_keys: ProfileSetting::Unsupported,
        sidetone: ProfileSetting::Unsupported,
        mic_gain: ProfileSetting::Unsupported,
        mic_mute: ProfileSetting::Unsupported,
        headphone_volume: ProfileSetting::Unsupported,
        mic_pattern: ProfileSetting::Unsupported,
        mic_blend: ProfileSetting::Unsupported,
        lighting: ProfileSupport::Unsupported,
        light: profile_support(light_supported),
    };
    Ok((Vec::new(), vec![retained], vec![settings], route))
}

const fn profile_support(supported: bool) -> ProfileSupport {
    if supported {
        ProfileSupport::Supported
    } else {
        ProfileSupport::Unsupported
    }
}

#[cfg(test)]
#[path = "record_profile/tests.rs"]
mod tests;
