use std::collections::BTreeSet;
use std::io;
use std::sync::{Arc, Mutex};

use openlogi_core::app::ForegroundApp;
use openlogi_core::device::{ReceiverUid, UnitId};
use openlogi_core::hid::{
    BacklightControls, BacklightMode, BacklightState, BacklightStatus, DpiInfo, EasySwitchHosts,
    EasySwitchSlot, ForceSensingInfo, HostConnection, HostSlot, PasskeyMethod, ScrollWheelMode,
};
use openlogi_fixture::{
    CANONICAL_DEVICE_PROFILE_JSON, SyntheticIdentityKind, classify_synthetic_identity_bytes,
    classify_synthetic_profile_identity,
};
use openlogi_ipc::client::ProtocolSkew;
use openlogi_ipc::testing::in_memory_agent;
use openlogi_ipc::{AgentRequest, AgentResponse, ForegroundApps, PROTOCOL_VERSION, PairingPhase};
use tarpc::client::RpcError;

use super::*;

const RAW_RECEIVER_UID: &str = "RAW-RECEIVER-IDENTITY";
const RAW_DEVICE_SERIAL: &str = "RAW-DEVICE-SERIAL";
const RAW_STANDALONE_ID: &str = "RAW-STANDALONE-IDENTITY";
const RUNTIME_APP_ID: &str = "/Users/private/Secret.app";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadFamily {
    Dpi,
    Smartshift,
    Wheel,
    Backlight,
    FnLock,
    ReportRate,
    EasySwitch,
    PointerSpeed,
    ForceSensing,
    DisableKeys,
    Sidetone,
    MicGain,
    MicMute,
    HeadphoneVolume,
    MicPattern,
    MicBlend,
}

#[derive(Clone)]
struct TestAgent {
    snapshot: AgentSnapshot,
    settings: Arc<Vec<ProfileDeviceSettings>>,
    calls: Arc<Mutex<Vec<(ReadFamily, DeviceRoute)>>>,
    failure: Option<(ReadFamily, DeviceRoute, WriteError)>,
    snapshots: Arc<Mutex<usize>>,
}

impl TestAgent {
    fn from_profile(profile: DeviceProfile, snapshot: AgentSnapshot) -> Self {
        Self {
            snapshot,
            settings: Arc::new(profile.settings),
            calls: Arc::new(Mutex::new(Vec::new())),
            failure: None,
            snapshots: Arc::new(Mutex::new(0)),
        }
    }

    fn fail(mut self, family: ReadFamily, route: DeviceRoute, error: WriteError) -> Self {
        self.failure = Some((family, route, error));
        self
    }

    fn read<T: Clone>(
        &self,
        family: ReadFamily,
        route: &DeviceRoute,
        setting: impl for<'a> FnOnce(&'a ProfileDeviceSettings) -> &'a ProfileSetting<T>,
        feature_hex: u16,
    ) -> Result<T, WriteError> {
        self.calls
            .lock()
            .expect("calls lock")
            .push((family, route.clone()));
        if let Some((failed_family, failed_route, error)) = &self.failure
            && *failed_family == family
            && failed_route == route
        {
            return Err(error.clone());
        }
        let settings = self
            .settings
            .iter()
            .find(|settings| settings.route == *route)
            .ok_or(WriteError::DeviceNotFound)?;
        match setting(settings) {
            ProfileSetting::Supported(value) => Ok(value.clone()),
            ProfileSetting::Unsupported => Err(WriteError::FeatureUnsupported { feature_hex }),
            ProfileSetting::Unavailable => Err(WriteError::DeviceUnreachable {
                index: route.device_index(),
            }),
        }
    }
}

/// Past the handshake `connect_as` would have run, which is what
/// `capture_connected` receives.
fn test_client(agent: TestAgent) -> AgentClient {
    in_memory_agent(
        move |request| {
            let response = match request {
                AgentRequest::Snapshot {} => {
                    *agent.snapshots.lock().expect("snapshot lock") += 1;
                    AgentResponse::Snapshot(agent.snapshot.clone())
                }
                AgentRequest::ReadDpi { route } => {
                    AgentResponse::ReadDpi(agent.read(ReadFamily::Dpi, &route, |s| &s.dpi, 0x2201))
                }
                AgentRequest::ReadSmartshift { route } => AgentResponse::ReadSmartshift(
                    agent.read(ReadFamily::Smartshift, &route, |s| &s.smartshift, 0x2110),
                ),
                AgentRequest::ReadWheel { route } => AgentResponse::ReadWheel(agent.read(
                    ReadFamily::Wheel,
                    &route,
                    |s| &s.wheel,
                    0x2121,
                )),
                AgentRequest::ReadBacklight { route } => AgentResponse::ReadBacklight(agent.read(
                    ReadFamily::Backlight,
                    &route,
                    |s| &s.backlight,
                    0x1982,
                )),
                AgentRequest::ReadFnLock { route } => AgentResponse::ReadFnLock(agent.read(
                    ReadFamily::FnLock,
                    &route,
                    |s| &s.fn_lock,
                    0x40a3,
                )),
                AgentRequest::ReadReportRate { route } => AgentResponse::ReadReportRate(
                    agent.read(ReadFamily::ReportRate, &route, |s| &s.report_rate, 0x8061),
                ),
                AgentRequest::ReadEasySwitchHosts { route } => AgentResponse::ReadEasySwitchHosts(
                    agent.read(ReadFamily::EasySwitch, &route, |s| &s.easy_switch, 0x1815),
                ),
                AgentRequest::ReadPointerSpeed { route } => {
                    AgentResponse::ReadPointerSpeed(agent.read(
                        ReadFamily::PointerSpeed,
                        &route,
                        |s| &s.pointer_speed,
                        0x2205,
                    ))
                }
                AgentRequest::ReadForceSensing { route } => {
                    AgentResponse::ReadForceSensing(agent.read(
                        ReadFamily::ForceSensing,
                        &route,
                        |s| &s.force_sensing,
                        0x19c0,
                    ))
                }
                AgentRequest::ReadDisableKeys { route } => AgentResponse::ReadDisableKeys(
                    agent.read(ReadFamily::DisableKeys, &route, |s| &s.disable_keys, 0x4521),
                ),
                AgentRequest::ReadSidetone { route } => AgentResponse::ReadSidetone(agent.read(
                    ReadFamily::Sidetone,
                    &route,
                    |s| &s.sidetone,
                    0x8300,
                )),
                AgentRequest::ReadMicGain { route } => AgentResponse::ReadMicGain(agent.read(
                    ReadFamily::MicGain,
                    &route,
                    |s| &s.mic_gain,
                    0x8370,
                )),
                AgentRequest::ReadMicMute { route } => AgentResponse::ReadMicMute(agent.read(
                    ReadFamily::MicMute,
                    &route,
                    |s| &s.mic_mute,
                    0x8370,
                )),
                AgentRequest::ReadHeadphoneVolume { route } => {
                    AgentResponse::ReadHeadphoneVolume(agent.read(
                        ReadFamily::HeadphoneVolume,
                        &route,
                        |s| &s.headphone_volume,
                        0x8360,
                    ))
                }
                AgentRequest::ReadMicPattern { route } => AgentResponse::ReadMicPattern(
                    agent.read(ReadFamily::MicPattern, &route, |s| &s.mic_pattern, 0x8330),
                ),
                AgentRequest::ReadMicBlend { route } => AgentResponse::ReadMicBlend(agent.read(
                    ReadFamily::MicBlend,
                    &route,
                    |s| &s.mic_blend,
                    0x8350,
                )),
                other => panic!("profile capture must only snapshot and read settings: {other:?}"),
            };
            Box::pin(async move { Ok(response) })
        },
        std::future::pending(),
    )
}

fn fixture_agent() -> TestAgent {
    fixture_agent_with(|_| {})
}

fn fixture_agent_with(edit: impl FnOnce(&mut DeviceProfile)) -> TestAgent {
    let mut profile: DeviceProfile =
        serde_json::from_str(CANONICAL_DEVICE_PROFILE_JSON).expect("canonical profile parses");
    profile.inventories[0]
        .paired
        .retain(|device| device.slot != 2);
    profile
        .settings
        .retain(|settings| !matches!(settings.route, DeviceRoute::Bolt { slot: 2, .. }));
    profile.inventories[0].receiver.unique_id = Some(RAW_RECEIVER_UID.into());
    for device in &mut profile.inventories[0].paired {
        if let Some(model) = &mut device.model_info {
            model.serial_number = Some(format!("{RAW_DEVICE_SERIAL}-{}", device.slot));
        }
    }
    for settings in &mut profile.settings {
        if let DeviceRoute::Bolt { receiver_uid, .. } = &mut settings.route {
            *receiver_uid = RAW_RECEIVER_UID.into();
        }
    }
    let mouse = profile
        .settings
        .iter_mut()
        .find(|settings| matches!(settings.route, DeviceRoute::Bolt { slot: 1, .. }))
        .expect("mouse settings");
    mouse.backlight = ProfileSetting::Supported(BacklightState {
        enabled: true,
        mode: BacklightMode::Automatic,
        status: BacklightStatus::AlsAutomatic,
        current_level: 3.into(),
        nb_levels: 8,
        power_save: false,
        duration: None,
        controls: BacklightControls::default(),
    });
    profile.standalone[0].address.identity = RAW_STANDALONE_ID.to_string();
    profile.standalone[0].serial_number = Some("RAW-LIGHT-SERIAL".to_string());
    edit(&mut profile);

    let mut snapshot = openlogi_ipc::testing::snapshot();
    snapshot.status.agent_version = "/private/Agent.app".to_string();
    snapshot.status.input_monitoring_granted = false;
    snapshot.status.hid_open_failures = true;
    let snapshot = AgentSnapshot {
        inventory: profile.inventories.clone(),
        standalone: profile.standalone.clone(),
        camera_active: true,
        pairing: Some(PairingPhase::Passkey(PasskeyMethod::Keyboard(
            "SECRET-PASSKEY".to_string(),
        ))),
        foreground: ForegroundApps {
            current: Some(ForegroundApp {
                id: RUNTIME_APP_ID.into(),
                display_name: "Secret App".to_string(),
            }),
            recent: Vec::new(),
        },
        ..snapshot
    };
    TestAgent::from_profile(profile, snapshot)
}

fn args(output: PathBuf, device: Option<&str>) -> RecordProfileArgs {
    RecordProfileArgs {
        id: "mx-master-3s-001".to_string(),
        name: "Synthetic receiver profile".to_string(),
        output,
        device: device.map(str::to_string),
        force: false,
    }
}

fn assert_receiver_capture_observations(inspection: &TestAgent) {
    assert_eq!(*inspection.snapshots.lock().expect("snapshot lock"), 1);
    let calls = inspection.calls.lock().expect("calls lock").clone();
    assert_eq!(
        calls.iter().map(|(family, _)| *family).collect::<Vec<_>>(),
        [
            ReadFamily::Dpi,
            ReadFamily::Smartshift,
            ReadFamily::Wheel,
            // A mouse has no `0x1982`, so no backlight read is issued.
            ReadFamily::EasySwitch,
            ReadFamily::Smartshift,
            ReadFamily::DisableKeys,
            ReadFamily::EasySwitch,
        ]
    );
}

#[tokio::test]
async fn receiver_capture_uses_agent_reads_and_writes_validated_profile_only() {
    let directory = tempfile::tempdir().expect("tempdir");
    let output = directory.path().join("nested/profile.json");
    let agent = fixture_agent();
    let inspection = agent.clone();
    let client = test_client(agent);

    capture_connected(
        args(output.clone(), Some("synthetic performance mouse")),
        client,
    )
    .await
    .expect("semantic capture succeeds");

    assert_receiver_capture_observations(&inspection);

    let bytes = std::fs::read(&output).expect("profile output");
    assert!(bytes.ends_with(b"\n"));
    assert!(bytes.windows(2).any(|window| window == b"\n "));
    let encoded = String::from_utf8(bytes.clone()).expect("profile is UTF-8 JSON");
    for secret in [
        RAW_RECEIVER_UID,
        RAW_DEVICE_SERIAL,
        RAW_STANDALONE_ID,
        RUNTIME_APP_ID,
        "SECRET-PASSKEY",
        "/private/Agent.app",
    ] {
        assert!(!encoded.contains(secret), "output leaked {secret}");
    }

    let value: serde_json::Value = serde_json::from_slice(&bytes).expect("profile JSON");
    let keys = value
        .as_object()
        .expect("profile object")
        .keys()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    assert_eq!(
        keys,
        BTreeSet::from([
            "id",
            "inventories",
            "name",
            "schema_version",
            "settings",
            "standalone",
        ])
    );
    let profile: DeviceProfile = serde_json::from_slice(&bytes).expect("typed profile");
    profile.validate().expect("published profile validates");
    assert_eq!(profile.schema_version, FIXTURE_SCHEMA_VERSION);
    assert_eq!(profile.inventories.len(), 1);
    assert_eq!(profile.inventories[0].paired.len(), 2);
    assert!(profile.standalone.is_empty());
    assert_eq!(profile.settings.len(), 2);
    assert_eq!(
        profile.inventories[0].receiver.unique_id,
        Some("OL-BOLT-UID-0001".into())
    );
    assert!(profile.settings.iter().all(|settings| {
        matches!(
            &settings.route,
            DeviceRoute::Bolt { receiver_uid, .. } if receiver_uid.as_str() == "OL-BOLT-UID-0001"
        )
    }));
    classify_synthetic_profile_identity(
        SyntheticIdentityKind::BoltReceiverUid,
        profile.inventories[0]
            .receiver
            .unique_id
            .as_ref()
            .map(ReceiverUid::as_str)
            .expect("captured receiver identity"),
    )
    .expect("captured receiver follows the shared fixture policy");
    for device in &profile.inventories[0].paired {
        let model = device.model_info.as_ref().expect("captured model info");
        let unit_ordinal = classify_synthetic_identity_bytes(
            SyntheticIdentityKind::DeviceUnitId,
            model.unit_id.as_bytes(),
        )
        .expect("captured unit ID follows the shared fixture policy");
        let serial_ordinal = classify_synthetic_profile_identity(
            SyntheticIdentityKind::DeviceSerialNumber,
            model
                .serial_number
                .as_deref()
                .expect("captured synthetic serial"),
        )
        .expect("captured serial follows the shared fixture policy");
        assert_eq!(unit_ordinal, serial_ordinal);
    }
}

#[tokio::test]
async fn standalone_capture_retains_only_the_selected_semantic_device() {
    let directory = tempfile::tempdir().expect("tempdir");
    let output = directory.path().join("profile.json");
    let agent = fixture_agent();
    let inspection = agent.clone();

    capture_connected(
        args(output.clone(), Some("synthetic studio light")),
        test_client(agent),
    )
    .await
    .expect("standalone capture succeeds");

    let profile: DeviceProfile =
        serde_json::from_slice(&std::fs::read(output).expect("profile output"))
            .expect("typed profile");
    profile.validate().expect("standalone profile validates");
    assert!(profile.inventories.is_empty());
    assert_eq!(profile.standalone.len(), 1);
    assert_eq!(profile.settings.len(), 1);
    assert_eq!(
        profile.standalone[0].address.identity,
        "OPENLOGI-FIXTURE-RAWHID-001"
    );
    classify_synthetic_profile_identity(
        SyntheticIdentityKind::RawHidProfileIdentity,
        &profile.standalone[0].address.identity,
    )
    .expect("captured raw-HID identity follows the shared fixture policy");
    let unit_ordinal = classify_synthetic_identity_bytes(
        SyntheticIdentityKind::DeviceUnitId,
        profile.standalone[0].unit_id.as_bytes(),
    )
    .expect("captured standalone unit ID follows the shared fixture policy");
    let serial_ordinal = classify_synthetic_profile_identity(
        SyntheticIdentityKind::DeviceSerialNumber,
        profile.standalone[0]
            .serial_number
            .as_deref()
            .expect("captured standalone serial"),
    )
    .expect("captured standalone serial follows the shared fixture policy");
    assert_eq!(unit_ordinal, serial_ordinal);
    assert!(profile.settings[0].light.is_supported());
    assert!(inspection.calls.lock().expect("calls lock").is_empty());
}

#[tokio::test]
async fn direct_capture_retains_only_the_selected_link() {
    let directory = tempfile::tempdir().expect("tempdir");
    let output = directory.path().join("profile.json");
    let agent = fixture_agent();

    capture_connected(
        args(output.clone(), Some("synthetic direct mouse")),
        test_client(agent),
    )
    .await
    .expect("direct capture succeeds");

    let profile: DeviceProfile =
        serde_json::from_slice(&std::fs::read(output).expect("profile output"))
            .expect("typed profile");
    profile.validate().expect("direct profile validates");
    assert_eq!(profile.inventories.len(), 1);
    assert_eq!(profile.inventories[0].paired.len(), 1);
    assert!(profile.inventories[0].receiver.unique_id.is_none());
    assert!(profile.standalone.is_empty());
    assert_eq!(profile.settings.len(), 1);
    assert!(matches!(
        profile.settings[0].route,
        DeviceRoute::Direct { .. }
    ));
}

#[tokio::test]
async fn receiver_profile_is_stable_whichever_route_selects_the_receiver() {
    let directory = tempfile::tempdir().expect("tempdir");
    let mouse_output = directory.path().join("mouse.json");
    let keyboard_output = directory.path().join("keyboard.json");

    capture_connected(
        args(mouse_output.clone(), Some("synthetic performance mouse")),
        test_client(fixture_agent()),
    )
    .await
    .expect("mouse route selects the receiver profile");
    capture_connected(
        args(keyboard_output.clone(), Some("synthetic rgb keyboard")),
        test_client(fixture_agent()),
    )
    .await
    .expect("keyboard route selects the same receiver profile");

    let mouse: DeviceProfile = serde_json::from_slice(
        &std::fs::read(mouse_output).expect("mouse-selected profile output"),
    )
    .expect("mouse-selected typed profile");
    let keyboard: DeviceProfile = serde_json::from_slice(
        &std::fs::read(keyboard_output).expect("keyboard-selected profile output"),
    )
    .expect("keyboard-selected typed profile");
    assert_eq!(mouse, keyboard);
}

#[tokio::test]
async fn online_transient_read_aborts_without_output_or_error_detail_leak() {
    let directory = tempfile::tempdir().expect("tempdir");
    let output = directory.path().join("profile.json");
    let agent = fixture_agent();
    let route = DeviceRoute::Bolt {
        receiver_uid: RAW_RECEIVER_UID.into(),
        slot: 1,
    };
    let agent = agent.fail(
        ReadFamily::Dpi,
        route,
        WriteError::Hid("SECRET-TRANSPORT-PATH".to_string()),
    );

    let error = capture_connected(
        args(output.clone(), Some("Synthetic Performance Mouse")),
        test_client(agent),
    )
    .await
    .expect_err("transient read must abort")
    .to_string();

    assert!(error.contains("online DPI semantic read"), "{error}");
    assert!(!error.contains("SECRET-TRANSPORT-PATH"));
    assert!(!error.contains(RAW_RECEIVER_UID));
    assert!(!output.exists());
}

#[tokio::test]
async fn offline_unknown_support_aborts_without_reads_or_output() {
    let directory = tempfile::tempdir().expect("tempdir");
    let output = directory.path().join("profile.json");
    let mut agent = fixture_agent();
    let direct = &mut agent.snapshot.inventory[1].paired[0];
    direct.online = false;
    assert!(
        direct
            .capabilities
            .expect("captured direct capabilities")
            .pointer,
        "offline DPI support is known"
    );
    let inspection = agent.clone();

    let error = capture_connected(
        args(output.clone(), Some("Synthetic Direct Mouse")),
        test_client(agent),
    )
    .await
    .expect_err("unknown offline SmartShift support must abort")
    .to_string();

    assert!(
        error.contains("captured SmartShift capability fact"),
        "{error}"
    );
    assert!(error.contains("refusing to guess support"), "{error}");
    assert!(inspection.calls.lock().expect("calls lock").is_empty());
    assert!(!output.exists());
}

#[test]
fn protocol_skew_is_reported_as_a_safe_agent_only_error() {
    // The version check itself is `openlogi_ipc::client`'s and tested there;
    // what this command owns is the wording, which names both versions and
    // the outcome and nothing about the host.
    let skew = ConnectError::Skew(ProtocolSkew::AgentOlder {
        agent: PROTOCOL_VERSION - 1,
    });
    let error = safe_connect_error(&skew).to_string();
    assert!(
        error.contains(&format!("protocol v{}", PROTOCOL_VERSION - 1)),
        "{error}"
    );
    assert!(error.contains(&format!("v{PROTOCOL_VERSION}")), "{error}");
    assert!(error.contains("no profile was written"), "{error}");
}

#[test]
fn unreachable_handshake_and_timeout_failures_are_safe_and_agent_only() {
    let endpoint = ConnectError::Endpoint(io::Error::other("/Users/private/agent.sock"));
    let endpoint_error = safe_connect_error(&endpoint).to_string();
    assert!(endpoint_error.contains("running OpenLogi Agent"));
    assert!(endpoint_error.contains("no direct-hardware fallback"));
    assert!(!endpoint_error.contains("/Users/private"));

    let handshake = ConnectError::Handshake(RpcError::Shutdown);
    let handshake_error = safe_connect_error(&handshake).to_string();
    assert!(handshake_error.contains("healthy IPC handshake"));
    assert!(!handshake_error.contains("shutdown"));

    let timeout_error = safe_connect_error(&ConnectError::Timeout).to_string();
    assert!(timeout_error.contains("timed out"), "{timeout_error}");
    assert!(
        timeout_error.contains("restart it and retry"),
        "{timeout_error}"
    );
    assert!(
        timeout_error.contains("no profile was written"),
        "{timeout_error}"
    );
}

#[test]
fn offline_known_support_is_unavailable_and_unknown_support_fails_closed() {
    assert_eq!(
        capability_setting::<DpiInfo>(false, true),
        Some(ProfileSetting::Unavailable)
    );
    assert_eq!(
        capability_setting::<ScrollWheelMode>(false, false),
        Some(ProfileSetting::Unsupported)
    );
    assert!(
        unknown_offline_support("SmartShift")
            .to_string()
            .contains("refusing to guess support")
    );
}

#[test]
fn target_selection_is_exact_unambiguous_and_privacy_safe() {
    let agent = fixture_agent();
    let candidates =
        selection::target_candidates(&agent.snapshot.inventory, &agent.snapshot.standalone);
    let error = selection::select_target(&candidates, None)
        .expect_err("multiple candidates require --device")
        .to_string();
    assert!(!error.contains(RAW_RECEIVER_UID));
    assert!(!error.contains(RAW_STANDALONE_ID));

    let route = format!("slot 1 on receiver {RAW_RECEIVER_UID}");
    assert!(matches!(
        selection::select_target(&candidates, Some(&route))
            .expect("exact rendered route selects")
            .location,
        TargetLocation::Inventory {
            inventory: 0,
            device: 0,
        }
    ));
    selection::select_target(&candidates, Some("performance"))
        .expect_err("substrings must not match");

    let mut duplicate = agent.snapshot.inventory.clone();
    duplicate[1].paired[0].codename = Some("Synthetic Performance Mouse".to_string());
    let duplicate_candidates = selection::target_candidates(&duplicate, &[]);
    selection::select_target(&duplicate_candidates, Some("synthetic performance mouse"))
        .expect_err("duplicate display names must be ambiguous");

    let direct = agent.snapshot.inventory[1].clone();
    let mut other_direct = direct.clone();
    other_direct.paired[0].codename = Some("Other direct device".to_string());
    let duplicate_route_candidates = selection::target_candidates(&[direct, other_direct], &[]);
    let error =
        selection::select_target(&duplicate_route_candidates, Some("Synthetic Direct Mouse"))
            .expect_err("a unique name cannot bless a duplicate route")
            .to_string();
    assert!(error.contains("selected route is duplicated"));
}

#[test]
fn fixture_metadata_must_be_nonblank_before_io() {
    use clap::Parser as _;

    for (command, fields) in [
        (vec!["fixture", "record", "profile"], ["--id", "--name"]),
        (
            vec!["fixture", "record", "case", "--operation", "dpi-info"],
            ["--name", "--channel"],
        ),
        (vec!["fixture", "contribute"], ["--id", "--name"]),
    ] {
        for field in fields {
            for blank in ["", "   ", "\t"] {
                let mut args = vec!["openlogi"];
                args.extend_from_slice(&command);
                args.extend_from_slice(&[
                    "--output",
                    "unused",
                    fields[0],
                    "synthetic",
                    fields[1],
                    "target",
                ]);
                let value = args.iter().position(|arg| *arg == field).unwrap() + 1;
                args[value] = blank;
                let error = crate::Cli::try_parse_from(args)
                    .expect_err("blank metadata must fail before I/O");
                assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
            }
        }
    }
}

#[tokio::test]
async fn capture_replaces_every_easy_switch_computer_name() {
    let directory = tempfile::tempdir().expect("tempdir");
    let output = directory.path().join("profile.json");
    let host = |index, name: Option<&str>, name_max_len| EasySwitchSlot {
        index: HostSlot::new(index).unwrap(),
        paired: name.is_some(),
        connection: HostConnection::Bluetooth,
        name: name.map(str::to_owned),
        name_max_len,
        os: None,
    };
    let agent = fixture_agent_with(|profile| {
        let mouse = profile.inventories[0]
            .paired
            .iter_mut()
            .find(|device| device.slot == 1)
            .expect("mouse");
        mouse
            .capabilities
            .as_mut()
            .expect("mouse capabilities")
            .easy_switch = true;
        let settings = profile
            .settings
            .iter_mut()
            .find(|settings| matches!(settings.route, DeviceRoute::Bolt { slot: 1, .. }))
            .expect("mouse settings");
        settings.easy_switch = ProfileSetting::Supported(EasySwitchHosts {
            current: HostSlot::new(0),
            slots: vec![
                host(0, Some("Alice's MacBook Pro"), 24),
                // Too short for "Computer 2": the synthetic name is cut.
                host(1, Some("Bob-PC"), 8),
                host(2, None, 24),
            ],
            can_rename: true,
        });
    });
    let inspection = agent.clone();
    capture_connected(
        args(output.clone(), Some("synthetic performance mouse")),
        test_client(agent),
    )
    .await
    .expect("semantic capture succeeds");

    assert!(
        inspection
            .calls
            .lock()
            .expect("calls lock")
            .iter()
            .any(|(family, _)| *family == ReadFamily::EasySwitch)
    );
    let encoded = std::fs::read_to_string(&output).expect("profile output");
    for secret in ["Alice", "Bob"] {
        assert!(!encoded.contains(secret), "output leaked {secret}");
    }
    let profile: DeviceProfile = serde_json::from_str(&encoded).expect("typed profile");
    profile.validate().expect("published profile validates");
    let hosts = profile
        .settings
        .iter()
        .find_map(|settings| settings.easy_switch.value())
        .expect("captured hosts");
    let names: Vec<_> = hosts
        .slots
        .iter()
        .map(|slot| slot.name.as_deref())
        .collect();
    assert_eq!(names, [Some("Computer 1"), Some("Computer"), None]);
}

#[tokio::test]
async fn capture_reads_the_press_force_of_a_force_sensing_mouse() {
    let directory = tempfile::tempdir().expect("tempdir");
    let output = directory.path().join("profile.json");
    let force = ForceSensingInfo {
        changeable: true,
        default: 5089,
        min: 4071,
        max: 6768,
        current: 4500,
    };
    let agent = fixture_agent_with(|profile| {
        let mouse = profile.inventories[0]
            .paired
            .iter_mut()
            .find(|device| device.slot == 1)
            .expect("mouse");
        mouse
            .capabilities
            .as_mut()
            .expect("mouse capabilities")
            .force_sensing = true;
        let settings = profile
            .settings
            .iter_mut()
            .find(|settings| matches!(settings.route, DeviceRoute::Bolt { slot: 1, .. }))
            .expect("mouse settings");
        settings.force_sensing = ProfileSetting::Supported(force);
    });
    let inspection = agent.clone();
    capture_connected(
        args(output.clone(), Some("synthetic performance mouse")),
        test_client(agent),
    )
    .await
    .expect("semantic capture succeeds");

    assert!(
        inspection
            .calls
            .lock()
            .expect("calls lock")
            .iter()
            .any(|(family, _)| *family == ReadFamily::ForceSensing)
    );
    let profile: DeviceProfile =
        serde_json::from_slice(&std::fs::read(output).expect("profile output"))
            .expect("typed profile");
    profile.validate().expect("published profile validates");
    let captured = profile
        .settings
        .iter()
        .find_map(|settings| settings.force_sensing.value())
        .expect("captured press force");
    assert_eq!(*captured, force);
}

#[tokio::test]
async fn receiver_capture_drops_a_sibling_device_with_no_identity() {
    let directory = tempfile::tempdir().expect("tempdir");
    let output = directory.path().join("profile.json");
    let agent = fixture_agent_with(|profile| {
        let keyboard = profile.inventories[0]
            .paired
            .iter_mut()
            .find(|device| device.slot == 3)
            .expect("synthetic RGB keyboard");
        let model = keyboard.model_info.as_mut().expect("keyboard model info");
        model.unit_id = UnitId::UNKNOWN;
        model.serial_number = None;
    });

    capture_connected(
        args(output.clone(), Some("synthetic performance mouse")),
        test_client(agent),
    )
    .await
    .expect("semantic capture succeeds");

    let profile: DeviceProfile =
        serde_json::from_slice(&std::fs::read(output).expect("profile output"))
            .expect("typed profile");
    profile.validate().expect("published profile validates");
    assert_eq!(
        profile.inventories[0].paired.len(),
        1,
        "the identity-less sibling has no principal and no settings route to bind \
         to, so it is dropped from the capture entirely rather than left as a \
         profile the generator can record but never verify (#1666)"
    );
    assert_eq!(profile.inventories[0].paired[0].slot, 1);
    assert_eq!(profile.settings.len(), 1);
    assert!(matches!(
        profile.settings[0].route,
        DeviceRoute::Bolt { slot: 1, .. }
    ));
}
