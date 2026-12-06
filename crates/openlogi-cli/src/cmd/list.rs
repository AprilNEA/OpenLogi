use std::{
    fmt::{self, Write as _},
    process::ExitCode,
};

use anyhow::{Context, Result};
use clap::Args;
use openlogi_camera::Camera;
use openlogi_core::device::{
    BatteryInfo, DeviceInventory, DeviceModelInfo, HeadsetBluetooth, PairedDevice, StandaloneDevice,
};
use openlogi_hid::inventory::hid_only::HidOnlyProduct;
use openlogi_ipc::client::ConnectError;
use openlogi_ipc::{AgentSnapshot, AgentStatus};

#[derive(Debug, Args)]
pub struct ListArgs {}

/// Exit status for "the scan succeeded, but nothing is connected" — distinct
/// from the failure status a real enumeration error produces.
const NOTHING_FOUND: u8 = 2;

/// Print every connected receiver, paired device, standalone raw-HID device
/// and Logitech webcam.
///
/// Reads the running agent's inventory when one is reachable — the agent is
/// the process that actually holds device permissions, so its answer is the
/// GUI's answer and no second identity opens the same HID nodes. Falls back
/// to direct enumeration (this process's own permission identity) when no
/// agent responds; the provenance goes to stderr so scripts keep parsing
/// stdout.
///
/// Returns the `NOTHING_FOUND` status when no HID++ device, standalone device
/// or webcam is present, so scripts can tell "no hardware" apart from a failed
/// enumeration.
pub async fn run(_args: ListArgs) -> Result<ExitCode> {
    let mut standalone_error = None;
    let (inventories, standalone, agent_status) = if let Some(snapshot) = agent_snapshot().await {
        eprintln!("(inventory read from the running agent)");
        (
            snapshot.inventory,
            snapshot.standalone,
            Some(snapshot.status),
        )
    } else {
        eprintln!("({})", direct_read_note());
        let inventories = openlogi_hid::enumerate()
            .await
            .context("failed to enumerate HID++ devices")?;
        // A standalone scan failure must not hide the HID++ listing above.
        let standalone = match openlogi_hid::enumerate_standalone().await {
            Ok(devices) => devices,
            Err(error) => {
                eprintln!("(standalone device scan failed: {error})");
                standalone_error = Some(error);
                Vec::new()
            }
        };
        (inventories, standalone, None)
    };
    let cameras = openlogi_camera::enumerate_cameras();

    if inventories.is_empty() && standalone.is_empty() && cameras.is_empty() {
        // An empty list after a failed scan is a failure, not "no hardware".
        if let Some(error) = standalone_error {
            return Err(error).context("failed to enumerate standalone HID devices");
        }
        println!("No Logitech HID++ devices or webcams found.");
        let hid_only = hid_only_products().await;
        if !hid_only.is_empty() {
            println!();
            print_hid_only(&hid_only);
        }
        println!();
        print_empty_notes(agent_status.as_ref(), &hid_only);
        return Ok(ExitCode::from(NOTHING_FOUND));
    }

    for (i, inv) in inventories.iter().enumerate() {
        if i != 0 {
            println!();
        }
        print_inventory(inv);
    }

    if !standalone.is_empty() {
        if !inventories.is_empty() {
            println!();
        }
        print_standalone(&standalone);
    }

    if !cameras.is_empty() {
        if !inventories.is_empty() || !standalone.is_empty() {
            println!();
        }
        print_cameras(&cameras);
    }

    Ok(ExitCode::SUCCESS)
}

/// One agent snapshot, or `None` when the CLI should read hardware itself:
/// no agent listening, a hung handshake, a protocol mismatch, or a stalled
/// snapshot call.
async fn agent_snapshot() -> Option<AgentSnapshot> {
    let client = match crate::agent::connect().await {
        Ok(client) => client,
        Err(ConnectError::Skew(skew)) => {
            eprintln!("note: {skew} — reading hardware directly");
            return None;
        }
        Err(_) => return None,
    };
    crate::agent::snapshot(&client).await.ok()
}

/// The Logitech products this host lists without any HID++ node.
///
/// Read by this process even when the agent answered: it is a plain HID
/// listing that opens no device. A failed scan loses only this hint, so it
/// goes to stderr instead of failing the command.
async fn hid_only_products() -> Vec<HidOnlyProduct> {
    openlogi_hid::enumerate_hid_only()
        .await
        .unwrap_or_else(|error| {
            eprintln!("(scan for devices without HID++ failed: {error})");
            Vec::new()
        })
}

/// Why the list is empty. With an agent status in hand the reason is known;
/// without one, fall back to the generic checklist. A listed HID-only product
/// is a fact about the host, so its note comes first in every case.
fn print_empty_notes(status: Option<&AgentStatus>, hid_only: &[HidOnlyProduct]) {
    println!("Notes:");
    if !hid_only.is_empty() {
        println!("  - {}", hid_only_note());
    }
    match status {
        Some(status) if !status.input_monitoring_granted => {
            println!(
                "  - The agent does not hold Input Monitoring. Grant it to OpenLogi Agent: \
                 System Settings → Privacy & Security → Input Monitoring (the + picker \
                 cannot browse into the app bundle — use Go to Folder)."
            );
        }
        // Off macOS there is no Input Monitoring gate, so a failed open on
        // Linux is almost always missing hidraw access, not a stale session.
        Some(status) if status.hid_open_failures && cfg!(target_os = "linux") => {
            println!(
                "  - The agent's device opens keep failing. On Linux, HID++ access needs \
                 OpenLogi's udev rules (shipped by the packages; for a source build see \
                 docs/INSTALL-linux.md)."
            );
        }
        Some(status) if status.hid_open_failures => {
            println!(
                "  - Input Monitoring is granted, but the agent's device opens keep \
                 failing — another app may hold the devices (quit Logi Options+; for a \
                 Bluetooth keyboard, turn off \"Modify events\" for it in \
                 Karabiner-Elements → Settings → Devices), or macOS is serving a stale \
                 permission session: log out and back in."
            );
        }
        _ => {
            println!("  - On macOS, quit Logi Options+ first — both apps fight over HID++ access.");
            println!(
                "  - A Bluetooth-direct mouse (e.g. Lift, Signature) needs Input Monitoring \
                 permission: System Settings → Privacy & Security → Input Monitoring."
            );
            println!(
                "  - On Linux, HID++ access needs OpenLogi's udev rules (shipped by the \
                 packages; for a source build see docs/INSTALL-linux.md)."
            );
        }
    }
}

/// The provenance note for a listing read without the agent. Only macOS gates
/// device opens on a per-process grant, so only there does reading directly
/// change whose permission is judged.
fn direct_read_note() -> &'static str {
    if cfg!(target_os = "macos") {
        "no agent reachable — reading hardware directly; macOS judges this process's \
         Input Monitoring grant, not the agent's"
    } else {
        "no agent reachable — reading hardware directly"
    }
}

/// What a listed HID-only product means on this host.
///
/// On Windows the cause seen in #2188 is a disabled vendor-defined
/// collection (`CM_PROB_DISABLED`): the device still works as a plain mouse
/// or keyboard, and Device Manager shows the collection with an error. A
/// collection whose driver failed to start looks the same and has the same
/// fix. The fix also applies to a standalone product such as the G600, whose
/// own collection is vendor-defined too.
fn hid_only_note() -> &'static str {
    if cfg!(windows) {
        "Windows lists the devices above without a HID++ collection. If one works with \
         G HUB or Options+ on another PC, its vendor-defined collections are disabled or \
         failed to start here: in Device Manager, uninstall its \"HID-compliant \
         vendor-defined device\" entries, then replug it."
    } else {
        "The OS lists the devices above, but none of them exposes a HID++ interface, so \
         OpenLogi cannot configure them."
    }
}

fn print_hid_only(products: &[HidOnlyProduct]) {
    println!(
        "Logitech devices without a HID++ interface ({})",
        products.len()
    );
    let last = products.len() - 1;
    for (i, product) in products.iter().enumerate() {
        let prefix = if i == last { "  └─" } else { "  ├─" };
        println!("{prefix} {}", HidOnlyDisplay(product));
    }
}

struct HidOnlyDisplay<'a>(&'a HidOnlyProduct);

impl fmt::Display for HidOnlyDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} (vid={:04x} pid={:04x})",
            self.0.name,
            openlogi_hid::LOGITECH_VENDOR_ID,
            self.0.product_id
        )
    }
}

fn print_standalone(devices: &[StandaloneDevice]) {
    println!("Standalone devices ({})", devices.len());
    let last = devices.len() - 1;
    for (i, device) in devices.iter().enumerate() {
        let prefix = if i == last { "  └─" } else { "  ├─" };
        println!("{prefix} {}", StandaloneDisplay(device));
    }
}

struct StandaloneDisplay<'a>(&'a StandaloneDevice);

impl fmt::Display for StandaloneDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let device = self.0;
        let dot = if device.online { "●" } else { "○" };
        write!(
            f,
            "{dot} {} ({}, vid={:04x} pid={:04x}, driver={})",
            device.display_name,
            LowercaseDebug(device.kind),
            device.address.vendor_id,
            device.address.product_id,
            device.driver_id,
        )?;
        if let Some(battery) = &device.battery {
            write!(f, " {}", BatteryDisplay(battery))?;
        }
        if let Some(step) = device.chat_mix.filter(|_| device.online) {
            let game_end = openlogi_core::device::CHAT_MIX_GAME_END;
            write!(f, " chatmix={step}/{game_end} (Voice → Game)")?;
        }
        if let Some(step) = device.headset_volume.filter(|_| device.online) {
            let maximum = openlogi_core::device::A50_VOLUME_MAX;
            write!(f, " headset-volume={step}/{maximum}")?;
        }
        if let Some(status) = device.headset_bluetooth.filter(|_| device.online) {
            let label = match status {
                HeadsetBluetooth::Unknown => "unknown",
                HeadsetBluetooth::Disconnected => "disconnected",
                HeadsetBluetooth::Connected => "connected",
            };
            write!(f, " headset-bluetooth={label}")?;
        }
        Ok(())
    }
}

fn print_cameras(cameras: &[Camera]) {
    println!("Cameras ({} Logitech UVC)", cameras.len());
    let last = cameras.len() - 1;
    for (i, cam) in cameras.iter().enumerate() {
        let prefix = if i == last { "  └─" } else { "  ├─" };
        println!(
            "{prefix} ● {} (camera, vid={:04x} pid={:04x}{caps}, id={})",
            cam.name,
            cam.vendor_id,
            cam.product_id,
            cam.unique_id,
            caps = CameraCapabilitiesDisplay {
                resolution: cam.max_resolution,
                fps: cam.max_fps,
            },
        );
    }
}

struct CameraCapabilitiesDisplay {
    resolution: Option<(u32, u32)>,
    fps: Option<u32>,
}

impl fmt::Display for CameraCapabilitiesDisplay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.resolution, self.fps) {
            (Some((width, height)), Some(fps)) => {
                write!(f, ", up to {width}x{height}@{fps}")
            }
            (Some((width, height)), None) => write!(f, ", up to {width}x{height}"),
            _ => Ok(()),
        }
    }
}

fn print_inventory(inv: &DeviceInventory) {
    let uid = inv.receiver.unique_id.as_deref().unwrap_or("—");
    println!(
        "{} ({}, vid={:04x} pid={:04x})",
        inv.receiver.name, uid, inv.receiver.vendor_id, inv.receiver.product_id
    );

    if inv.paired.is_empty() {
        println!("  └─ no paired devices");
        return;
    }

    let last = inv.paired.len() - 1;
    for (i, d) in inv.paired.iter().enumerate() {
        let prefix = if i == last { "  └─" } else { "  ├─" };
        println!("{prefix} {}", PairedDeviceDisplay(d));
        if let Some(model) = d.model_info.as_ref() {
            let cont = if i == last { "     " } else { "  │  " };
            println!("{cont}{}", DeviceModelDisplay(model));
        }
    }
}

struct PairedDeviceDisplay<'a>(&'a PairedDevice);

impl fmt::Display for PairedDeviceDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let device = self.0;
        let dot = if device.online { "●" } else { "○" };
        let codename = device.codename.as_deref().unwrap_or("Unknown device");
        write!(
            f,
            "slot {} {dot} {codename} ({}, ",
            device.slot,
            LowercaseDebug(device.kind)
        )?;
        match device.wpid {
            Some(wpid) => write!(f, "wpid={wpid:04x}, ")?,
            None => write!(f, "wpid=?, ")?,
        }
        match device.battery.as_ref() {
            Some(battery) => write!(f, "{}", BatteryDisplay(battery))?,
            None => write!(f, "battery=—")?,
        }
        write!(f, ")")
    }
}

struct BatteryDisplay<'a>(&'a BatteryInfo);

impl fmt::Display for BatteryDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let battery = self.0;
        write!(f, "battery=")?;
        // A device without a state-of-charge gauge reports only its level.
        if let Some(percentage) = battery.percentage {
            write!(f, "{percentage}% ")?;
        }
        write!(
            f,
            "{} ({})",
            LowercaseDebug(battery.level),
            LowercaseDebug(battery.status)
        )
    }
}

struct DeviceModelDisplay<'a>(&'a DeviceModelInfo);

impl fmt::Display for DeviceModelDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let model = self.0;
        write!(f, "     model_ids=[")?;
        let mut separator = "";
        for id in model.model_ids {
            write!(f, "{separator}{id:04x}")?;
            separator = ",";
        }
        write!(
            f,
            "] ext={:02x} serial={} unit_id=",
            model.extended_model_id,
            model.serial_number.as_deref().unwrap_or("—")
        )?;
        for byte in model.unit_id {
            write!(f, "{byte:02x}")?;
        }
        write!(f, " transports=")?;

        separator = "";
        for (enabled, name) in [
            (model.transports.usb, "usb"),
            (model.transports.equad, "equad"),
            (model.transports.btle, "btle"),
            (model.transports.bluetooth, "bt"),
        ] {
            if enabled {
                write!(f, "{separator}{name}")?;
                separator = "+";
            }
        }
        if separator.is_empty() {
            write!(f, "—")?;
        }

        Ok(())
    }
}

/// The CLI historically rendered these enums by lowercasing their `Debug`
/// names. Keep that exact spelling without allocating an intermediate string.
struct LowercaseDebug<T>(T);

impl<T: fmt::Debug> fmt::Display for LowercaseDebug<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(LowercaseWriter(f), "{:?}", self.0)
    }
}

struct LowercaseWriter<'a, 'b>(&'a mut fmt::Formatter<'b>);

impl fmt::Write for LowercaseWriter<'_, '_> {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        for character in value.chars().flat_map(char::to_lowercase) {
            self.0.write_char(character)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod format_tests {
    use openlogi_core::device::{
        BatteryLevel, BatteryStatus, DeviceKind, DeviceTransports, RawDeviceAddress,
        StandaloneDevice,
    };

    use super::{
        BatteryDisplay, CameraCapabilitiesDisplay, DeviceModelDisplay, HidOnlyDisplay,
        HidOnlyProduct, PairedDevice, PairedDeviceDisplay, StandaloneDisplay,
    };

    #[test]
    fn hid_only_product_shows_name_and_ids() {
        let product = HidOnlyProduct {
            product_id: 0xc08b,
            name: "G502 HERO Gaming Mouse".into(),
        };
        assert_eq!(
            HidOnlyDisplay(&product).to_string(),
            "G502 HERO Gaming Mouse (vid=046d pid=c08b)"
        );
    }

    #[test]
    fn standalone_device_shows_name_kind_ids_and_driver() {
        let device = StandaloneDevice {
            address: RawDeviceAddress {
                vendor_id: 0x046d,
                product_id: 0xc24a,
                usage_page: 0xff80,
                usage_id: 0x0080,
                identity: "id:node".into(),
            },
            display_name: "G600 Gaming Mouse".into(),
            manufacturer: None,
            serial_number: None,
            unit_id: [0; 4],
            kind: DeviceKind::Mouse,
            online: true,
            capabilities: None,
            light_capabilities: None,
            driver_id: "logitech-g600".into(),
            registry_model_id: None,
            battery: None,
            chat_mix: None,
            headset_volume: None,
            headset_bluetooth: None,
        };

        assert_eq!(
            StandaloneDisplay(&device).to_string(),
            "● G600 Gaming Mouse (mouse, vid=046d pid=c24a, driver=logitech-g600)"
        );
    }
    use super::{BatteryInfo, DeviceModelInfo};

    fn base_device() -> PairedDevice {
        PairedDevice {
            slot: 1,
            codename: Some("MX Master 3S".to_string()),
            wpid: Some(0x4082),
            kind: DeviceKind::Mouse,
            online: true,
            battery: None,
            model_info: None,
            capabilities: None,
            settings_revision: 0,
            hidpp10: false,
        }
    }

    #[test]
    fn online_device_uses_filled_dot_and_reports_fields() {
        let d = base_device();
        let out = PairedDeviceDisplay(&d).to_string();
        assert_eq!(out, "slot 1 ● MX Master 3S (mouse, wpid=4082, battery=—)");
    }

    #[test]
    fn offline_device_uses_hollow_dot() {
        let mut d = base_device();
        d.online = false;
        let out = PairedDeviceDisplay(&d).to_string();
        assert!(out.starts_with("slot 1 ○ "));
    }

    #[test]
    fn missing_codename_and_wpid_fall_back_to_placeholders() {
        let mut d = base_device();
        d.codename = None;
        d.wpid = None;
        let out = PairedDeviceDisplay(&d).to_string();
        assert_eq!(out, "slot 1 ● Unknown device (mouse, wpid=?, battery=—)");
    }

    #[test]
    fn battery_info_is_embedded_when_present() {
        let mut d = base_device();
        d.battery = Some(BatteryInfo {
            percentage: Some(42),
            level: BatteryLevel::Low,
            status: BatteryStatus::Discharging,
        });
        let out = PairedDeviceDisplay(&d).to_string();
        assert!(out.contains("battery=42% low (discharging)"));
    }

    #[test]
    fn a_level_only_battery_prints_no_percentage() {
        let b = BatteryInfo {
            percentage: None,
            level: BatteryLevel::Good,
            status: BatteryStatus::Discharging,
        };
        assert_eq!(BatteryDisplay(&b).to_string(), "battery=good (discharging)");
    }

    #[test]
    fn battery_status_debug_names_are_lowercased_verbatim() {
        // `ChargingSlow`'s Debug form has no separator; lowercasing alone
        // yields "chargingslow", not "charging_slow" or "charging slow".
        let b = BatteryInfo {
            percentage: Some(10),
            level: BatteryLevel::Critical,
            status: BatteryStatus::ChargingSlow,
        };
        assert_eq!(
            BatteryDisplay(&b).to_string(),
            "battery=10% critical (chargingslow)"
        );
    }

    #[test]
    fn camera_capabilities_include_resolution_and_optional_fps() {
        assert_eq!(
            CameraCapabilitiesDisplay {
                resolution: Some((1920, 1080)),
                fps: Some(60),
            }
            .to_string(),
            ", up to 1920x1080@60"
        );
        assert_eq!(
            CameraCapabilitiesDisplay {
                resolution: Some((1920, 1080)),
                fps: None,
            }
            .to_string(),
            ", up to 1920x1080"
        );
        assert_eq!(
            CameraCapabilitiesDisplay {
                resolution: None,
                fps: Some(60),
            }
            .to_string(),
            ""
        );
    }

    fn base_model() -> DeviceModelInfo {
        DeviceModelInfo {
            entity_count: 1,
            serial_number: None,
            unit_id: [0x00, 0x01, 0x02, 0x03],
            transports: DeviceTransports::default(),
            model_ids: [0xb042, 0, 0],
            extended_model_id: 0x02,
        }
    }

    #[test]
    fn model_with_no_transports_shows_placeholder_and_missing_serial() {
        let m = base_model();
        let out = DeviceModelDisplay(&m).to_string();
        assert_eq!(
            out,
            "     model_ids=[b042,0000,0000] ext=02 serial=— unit_id=00010203 transports=—"
        );
    }

    #[test]
    fn standalone_headset_prints_a_measured_percentage() {
        let device = openlogi_core::device::StandaloneDevice {
            address: openlogi_core::device::RawDeviceAddress {
                vendor_id: 0x046d,
                product_id: 0x0b1c,
                usage_page: 0xff32,
                usage_id: 0x0074,
                identity: "id:astro-test".into(),
            },
            display_name: "ASTRO A50 Gen 5".into(),
            manufacturer: None,
            serial_number: None,
            unit_id: [0; 4],
            kind: openlogi_core::device::DeviceKind::Headset,
            online: true,
            capabilities: None,
            light_capabilities: None,
            driver_id: "logitech-gaming-headset".into(),
            registry_model_id: None,
            battery: Some(BatteryInfo {
                percentage: Some(93),
                level: BatteryLevel::Unknown,
                status: BatteryStatus::Unknown,
            }),
            chat_mix: Some(6),
            headset_volume: Some(17),
            headset_bluetooth: Some(openlogi_core::device::HeadsetBluetooth::Connected),
        };
        assert_eq!(
            super::StandaloneDisplay(&device).to_string(),
            "● ASTRO A50 Gen 5 (headset, vid=046d pid=0b1c, driver=logitech-gaming-headset) battery=93% unknown (unknown) chatmix=6/12 (Voice → Game) headset-volume=17/21 headset-bluetooth=connected"
        );
    }

    #[test]
    fn model_transports_join_in_declared_field_order() {
        let mut m = base_model();
        m.transports = DeviceTransports {
            usb: true,
            equad: false,
            btle: true,
            bluetooth: true,
        };
        m.serial_number = Some("SN123".to_string());
        let out = DeviceModelDisplay(&m).to_string();
        assert!(out.contains("transports=usb+btle+bt"));
        assert!(out.contains("serial=SN123"));
    }
}
