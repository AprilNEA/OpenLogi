use std::collections::BTreeSet;
use std::io;
use std::sync::{Arc, Mutex};

use futures::StreamExt as _;
use openlogi_core::app::ForegroundApp;
use openlogi_core::binding::ActionRingSlot;
use openlogi_core::config::Lighting;
use openlogi_core::device::DeviceInventory;
use openlogi_core::hid::{
    AutoSleep, BacklightChange, BacklightControls, BacklightMode, BacklightState, BacklightStatus,
    DisableKeysMask, DisableKeysState, Dpi, DpiInfo, EasySwitchHosts, EasySwitchSlot, Equalizer,
    FnLockState, ForceSensingInfo, HostConnection, LightCommand, LogiVoiceEffect, LogiVoiceEffects,
    MicGain, MicrophoneStatus, PasskeyMethod, PointerSpeed, ReceiverSelector, ReportRate,
    ReportRateInfo, ScrollWheelMode, SidetoneLevel, SmartShiftStatus,
};
use openlogi_fixture::{
    CANONICAL_DEVICE_PROFILE_JSON, SyntheticIdentityKind, classify_synthetic_identity_bytes,
    classify_synthetic_profile_identity,
};
use openlogi_ipc::client::ProtocolSkew;
use openlogi_ipc::{
    ActionRingCommandError, ActionRingInvocation, Agent, AgentStatus, BacklightObservation,
    ClientKind, ConfigReloadError, FlowIdentity, FlowPairTarget, FlowPairingCommandError,
    FlowStatus, ForegroundApps, Generation, Identity, InventoryHealth, LockKeyObservation,
    MonitorEvent, NoticeObservation, Observation, PROTOCOL_VERSION, PairingCommandError,
    PairingFailure, PairingPhase, PairingUpdate, RingObservation, SavedConfig, SavedConfigVerdict,
};
use tarpc::client::RpcError;
use tarpc::context::Context as TarpcContext;
use tarpc::server::{BaseChannel, Channel as _};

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
}

#[derive(Clone)]
struct TestAgent {
    snapshot: AgentSnapshot,
    settings: Arc<Vec<ProfileDeviceSettings>>,
    calls: Arc<Mutex<Vec<(ReadFamily, DeviceRoute)>>>,
    failure: Option<(ReadFamily, DeviceRoute, WriteError)>,
    declared: Arc<Mutex<Vec<ClientKind>>>,
    snapshots: Arc<Mutex<usize>>,
}

impl TestAgent {
    fn from_profile(profile: DeviceProfile, snapshot: AgentSnapshot) -> Self {
        Self {
            snapshot,
            settings: Arc::new(profile.settings),
            calls: Arc::new(Mutex::new(Vec::new())),
            failure: None,
            declared: Arc::new(Mutex::new(Vec::new())),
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

#[expect(
    clippy::unused_async_trait_impl,
    reason = "the in-process IPC service intentionally returns immediate scripted values"
)]
impl Agent for TestAgent {
    async fn protocol_version(self, _: TarpcContext) -> u32 {
        PROTOCOL_VERSION
    }

    async fn status(self, _: TarpcContext) -> AgentStatus {
        unreachable!("profile capture must use one snapshot")
    }

    async fn inventory(self, _: TarpcContext) -> Vec<DeviceInventory> {
        unreachable!("profile capture must use one snapshot")
    }

    async fn observe_backlight(self, _: TarpcContext, _since: Generation) -> BacklightObservation {
        unreachable!("profile capture must use one snapshot")
    }

    async fn reload_config(self, _: TarpcContext) -> Result<(), ConfigReloadError> {
        unreachable!("profile capture is read-only")
    }

    async fn set_dpi(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _dpi: Dpi,
    ) -> Result<(), WriteError> {
        unreachable!("profile capture must never write DPI")
    }

    async fn set_lighting(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _lighting: Lighting,
    ) -> Result<(), WriteError> {
        unreachable!("profile capture must never write lighting")
    }

    async fn set_smartshift(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _status: SmartShiftStatus,
    ) -> Result<(), WriteError> {
        unreachable!("profile capture must never write SmartShift")
    }

    async fn set_fn_lock(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _fn_lock: bool,
    ) -> Result<FnLockState, WriteError> {
        unreachable!("profile capture must never write Fn-lock")
    }

    async fn read_onboard(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
    ) -> Result<openlogi_core::hid::OnboardState, WriteError> {
        unreachable!("profile capture does not read onboard memory")
    }

    async fn unpair_device(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
    ) -> Result<(), PairingFailure> {
        unreachable!("profile capture must never unpair a device")
    }
    async fn read_report_rate(
        self,
        _: TarpcContext,
        route: DeviceRoute,
    ) -> Result<ReportRateInfo, WriteError> {
        self.read(
            ReadFamily::ReportRate,
            &route,
            |settings| &settings.report_rate,
            0x8061,
        )
    }
    async fn set_report_rate(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _rate: ReportRate,
    ) -> Result<ReportRateInfo, WriteError> {
        unreachable!("profile capture must never write the report rate")
    }
    async fn read_pointer_speed(
        self,
        _: TarpcContext,
        route: DeviceRoute,
    ) -> Result<PointerSpeed, WriteError> {
        self.read(
            ReadFamily::PointerSpeed,
            &route,
            |settings| &settings.pointer_speed,
            0x2205,
        )
    }
    async fn set_pointer_speed(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _speed: PointerSpeed,
    ) -> Result<PointerSpeed, WriteError> {
        unreachable!("profile capture must never write the pointer speed")
    }
    async fn set_backlight(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _change: BacklightChange,
    ) -> Result<BacklightState, WriteError> {
        unreachable!("profile capture must never write the backlight")
    }

    async fn read_dpi(self, _: TarpcContext, route: DeviceRoute) -> Result<DpiInfo, WriteError> {
        self.read(ReadFamily::Dpi, &route, |settings| &settings.dpi, 0x2201)
    }

    async fn read_smartshift(
        self,
        _: TarpcContext,
        route: DeviceRoute,
    ) -> Result<SmartShiftStatus, WriteError> {
        self.read(
            ReadFamily::Smartshift,
            &route,
            |settings| &settings.smartshift,
            0x2110,
        )
    }

    async fn request_accessibility_prompt(self, _: TarpcContext) {
        unreachable!("profile capture must not prompt")
    }

    async fn start_pairing(
        self,
        _: TarpcContext,
        _selector: ReceiverSelector,
    ) -> Result<(), PairingCommandError> {
        unreachable!("profile capture must not pair")
    }

    async fn pair_device(
        self,
        _: TarpcContext,
        _address: [u8; 6],
    ) -> Result<(), PairingCommandError> {
        unreachable!("profile capture must not pair")
    }

    async fn cancel_pairing(self, _: TarpcContext) -> Result<(), PairingCommandError> {
        unreachable!("profile capture must not change pairing")
    }

    async fn next_pairing(self, _: TarpcContext) -> Option<PairingUpdate> {
        unreachable!("profile capture must not inspect pairing")
    }

    async fn snapshot(self, _: TarpcContext) -> AgentSnapshot {
        *self.snapshots.lock().expect("snapshot lock") += 1;
        self.snapshot
    }

    async fn poll_event_monitor(self, _: TarpcContext) -> Vec<MonitorEvent> {
        unreachable!("profile capture must not poll events")
    }

    async fn set_light(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _command: LightCommand,
    ) -> Result<(), WriteError> {
        unreachable!("profile capture must never write a light")
    }

    async fn set_light_manual_power(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _enabled: bool,
    ) -> Result<(), WriteError> {
        unreachable!("profile capture must never write a light")
    }

    async fn next_action_ring(self, _: TarpcContext) -> Option<ActionRingInvocation> {
        unreachable!("profile capture must not inspect the Actions Ring")
    }

    async fn action_ring_hover(
        self,
        _: TarpcContext,
        _session_id: u64,
        _slot: ActionRingSlot,
    ) -> Result<(), ActionRingCommandError> {
        unreachable!("profile capture must not drive the Actions Ring")
    }

    async fn action_ring_activate(
        self,
        _: TarpcContext,
        _session_id: u64,
        _slot: ActionRingSlot,
    ) -> Result<(), ActionRingCommandError> {
        unreachable!("profile capture must not drive the Actions Ring")
    }

    async fn action_ring_cancel(self, _: TarpcContext, _session_id: u64) {
        unreachable!("profile capture must not drive the Actions Ring")
    }

    async fn identity(self, _: TarpcContext) -> Identity {
        unreachable!("profile capture does not need run identity")
    }

    async fn observe(self, _: TarpcContext, _since: Generation) -> Observation {
        unreachable!("profile capture must use one snapshot")
    }

    async fn observe_action_ring(self, _: TarpcContext, _since: Generation) -> RingObservation {
        unreachable!("profile capture must not inspect the Actions Ring")
    }

    async fn declare_client(self, _: TarpcContext, kind: ClientKind) {
        self.declared.lock().expect("declaration lock").push(kind);
    }

    async fn read_wheel(
        self,
        _: TarpcContext,
        route: DeviceRoute,
    ) -> Result<ScrollWheelMode, WriteError> {
        self.read(
            ReadFamily::Wheel,
            &route,
            |settings| &settings.wheel,
            0x2121,
        )
    }

    async fn read_backlight(
        self,
        _: TarpcContext,
        route: DeviceRoute,
    ) -> Result<BacklightState, WriteError> {
        self.read(
            ReadFamily::Backlight,
            &route,
            |settings| &settings.backlight,
            0x1982,
        )
    }

    async fn read_fn_lock(
        self,
        _: TarpcContext,
        route: DeviceRoute,
    ) -> Result<FnLockState, WriteError> {
        self.read(
            ReadFamily::FnLock,
            &route,
            |settings| &settings.fn_lock,
            0x40a3,
        )
    }

    async fn read_easy_switch_hosts(
        self,
        _: TarpcContext,
        route: DeviceRoute,
    ) -> Result<EasySwitchHosts, WriteError> {
        self.read(
            ReadFamily::EasySwitch,
            &route,
            |settings| &settings.easy_switch,
            0x1815,
        )
    }

    async fn rename_easy_switch_host(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _slot: u8,
        _name: String,
    ) -> Result<EasySwitchHosts, WriteError> {
        unreachable!("profile capture must never rename a host")
    }

    async fn switch_host(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _host: u8,
    ) -> Result<(), WriteError> {
        unreachable!("profile capture must never switch a host")
    }

    async fn read_flow_identity(
        self,
        _: TarpcContext,
    ) -> Result<FlowIdentity, FlowPairingCommandError> {
        unreachable!("profile capture does not read the Flow identity")
    }

    async fn start_flow_pairing(self, _: TarpcContext) -> Result<(), FlowPairingCommandError> {
        unreachable!("profile capture must never pair a computer")
    }

    async fn pair_flow_peer(
        self,
        _: TarpcContext,
        _target: FlowPairTarget,
    ) -> Result<(), FlowPairingCommandError> {
        unreachable!("profile capture must never pair a computer")
    }

    async fn confirm_flow_pairing(self, _: TarpcContext) -> Result<(), FlowPairingCommandError> {
        unreachable!("profile capture must never pair a computer")
    }

    async fn cancel_flow_pairing(self, _: TarpcContext) -> Result<(), FlowPairingCommandError> {
        unreachable!("profile capture must never pair a computer")
    }

    async fn stop_flow_pairing(self, _: TarpcContext) {
        unreachable!("profile capture must never pair a computer")
    }

    async fn action_ring_unhover(
        self,
        _: TarpcContext,
        _session_id: u64,
    ) -> Result<(), ActionRingCommandError> {
        unreachable!("profile capture must not drive the Actions Ring")
    }

    async fn reload_saved_config(
        self,
        _: TarpcContext,
        _saved: SavedConfig,
    ) -> Result<(), ConfigReloadError> {
        unreachable!("profile capture is read-only")
    }

    async fn reload_saved_config_with_verdict(
        self,
        _: TarpcContext,
        _saved: SavedConfig,
    ) -> Result<SavedConfigVerdict, ConfigReloadError> {
        unreachable!("profile capture is read-only")
    }

    async fn observe_notices(self, _: TarpcContext, _since: Generation) -> NoticeObservation {
        unreachable!("profile capture must not inspect the overlay's notices")
    }

    async fn observe_lock_keys(self, _: TarpcContext, _since: Generation) -> LockKeyObservation {
        unreachable!("profile capture must not inspect the lock-key indicator")
    }

    async fn read_force_sensing(
        self,
        _: TarpcContext,
        route: DeviceRoute,
    ) -> Result<ForceSensingInfo, WriteError> {
        self.read(
            ReadFamily::ForceSensing,
            &route,
            |settings| &settings.force_sensing,
            0x19c0,
        )
    }

    async fn set_force_sensing(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _force: u16,
    ) -> Result<ForceSensingInfo, WriteError> {
        unreachable!("profile capture must never write the press force")
    }

    async fn read_sidetone(
        self,
        _: TarpcContext,
        route: DeviceRoute,
    ) -> Result<SidetoneLevel, WriteError> {
        self.read(
            ReadFamily::Sidetone,
            &route,
            |settings| &settings.sidetone,
            0x8300,
        )
    }

    async fn set_sidetone(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _level: SidetoneLevel,
    ) -> Result<SidetoneLevel, WriteError> {
        unreachable!("profile capture must never write the sidetone")
    }

    async fn read_microphone(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
    ) -> Result<MicrophoneStatus, WriteError> {
        unreachable!("profile capture records no microphone")
    }

    async fn set_mute_led(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _enabled: bool,
    ) -> Result<MicrophoneStatus, WriteError> {
        unreachable!("profile capture must never write the mute LED")
    }

    async fn read_equalizer(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
    ) -> Result<Equalizer, WriteError> {
        unreachable!("profile capture records no equalizer")
    }

    async fn set_equalizer(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _equalizer: Equalizer,
    ) -> Result<Equalizer, WriteError> {
        unreachable!("profile capture must never write the equalizer")
    }

    async fn read_mic_gain(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
    ) -> Result<MicGain, WriteError> {
        unreachable!("profile capture records no microphone gain")
    }

    async fn set_mic_gain(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _gain: i8,
    ) -> Result<MicGain, WriteError> {
        unreachable!("profile capture must never write the microphone gain")
    }

    async fn read_auto_sleep(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
    ) -> Result<AutoSleep, WriteError> {
        unreachable!("profile capture records no auto-sleep timeout")
    }

    async fn set_auto_sleep(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _timeout: AutoSleep,
    ) -> Result<AutoSleep, WriteError> {
        unreachable!("profile capture must never write the auto-sleep timeout")
    }

    async fn read_headset_tones(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
    ) -> Result<bool, WriteError> {
        unreachable!("profile capture records no headset tones")
    }

    async fn set_headset_tones(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _enabled: bool,
    ) -> Result<bool, WriteError> {
        unreachable!("profile capture must never switch the headset tones")
    }

    async fn read_eco_mode(self, _: TarpcContext, _route: DeviceRoute) -> Result<bool, WriteError> {
        unreachable!("profile capture records no eco mode")
    }

    async fn set_eco_mode(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _enabled: bool,
    ) -> Result<bool, WriteError> {
        unreachable!("profile capture must never switch eco mode")
    }

    async fn read_logi_voice(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
    ) -> Result<bool, WriteError> {
        unreachable!("profile capture records no LOGI VOICE")
    }

    async fn set_logi_voice(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _enabled: bool,
    ) -> Result<bool, WriteError> {
        unreachable!("profile capture must never switch LOGI VOICE")
    }

    async fn read_logi_voice_effects(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
    ) -> Result<LogiVoiceEffects, WriteError> {
        unreachable!("profile capture records no LOGI VOICE effects")
    }

    async fn set_logi_voice_effect(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _effect: LogiVoiceEffect,
        _enabled: bool,
    ) -> Result<bool, WriteError> {
        unreachable!("profile capture must never switch a LOGI VOICE effect")
    }

    async fn read_disable_keys(
        self,
        _: TarpcContext,
        route: DeviceRoute,
    ) -> Result<DisableKeysState, WriteError> {
        self.read(
            ReadFamily::DisableKeys,
            &route,
            |settings| &settings.disable_keys,
            0x4521,
        )
    }

    async fn set_disable_keys(
        self,
        _: TarpcContext,
        _route: DeviceRoute,
        _desired: DisableKeysMask,
    ) -> Result<DisableKeysState, WriteError> {
        unreachable!("profile capture must never write Disable Keys")
    }
}

/// The client end of an in-process agent, past the handshake `connect_as`
/// would have run: what `capture_connected` receives.
fn test_client(agent: TestAgent) -> AgentClient {
    let (client_transport, server_transport) = tarpc::transport::channel::unbounded();
    tokio::spawn(
        BaseChannel::with_defaults(server_transport)
            .execute(agent.serve())
            .for_each(|response| async move {
                tokio::spawn(response);
            }),
    );
    AgentClient::new(tarpc::client::Config::default(), client_transport).spawn()
}

fn fixture_agent() -> TestAgent {
    fixture_agent_with(|_| {})
}

/// [`fixture_agent`], with `edit` applied to the profile before the agent's
/// snapshot is taken from it.
fn fixture_agent_with(edit: impl FnOnce(&mut DeviceProfile)) -> TestAgent {
    let mut profile: DeviceProfile =
        serde_json::from_str(CANONICAL_DEVICE_PROFILE_JSON).expect("canonical profile parses");
    profile.inventories[0]
        .paired
        .retain(|device| device.slot != 2);
    profile
        .settings
        .retain(|settings| !matches!(settings.route, DeviceRoute::Bolt { slot: 2, .. }));
    profile.inventories[0].receiver.unique_id = Some(RAW_RECEIVER_UID.to_string());
    for device in &mut profile.inventories[0].paired {
        if let Some(model) = &mut device.model_info {
            model.serial_number = Some(format!("{RAW_DEVICE_SERIAL}-{}", device.slot));
        }
    }
    for settings in &mut profile.settings {
        if let DeviceRoute::Bolt { receiver_uid, .. } = &mut settings.route {
            *receiver_uid = RAW_RECEIVER_UID.to_string();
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
        current_level: 3,
        nb_levels: 8,
        power_save: false,
        duration: None,
        controls: BacklightControls::default(),
    });
    profile.standalone[0].address.identity = RAW_STANDALONE_ID.to_string();
    profile.standalone[0].serial_number = Some("RAW-LIGHT-SERIAL".to_string());
    edit(&mut profile);

    let snapshot = AgentSnapshot {
        status: AgentStatus {
            accessibility_granted: false,
            hook_installed: false,
            launch_at_login: false,
            inventory: InventoryHealth::Ready,
            protocol_version: PROTOCOL_VERSION,
            agent_version: "/private/Agent.app".to_string(),
            input_monitoring_granted: false,
            hid_open_failures: true,
            secure_input: openlogi_ipc::SecureInput::Off,
            virtual_keyboard: openlogi_ipc::VirtualKeyboardStatus::Unsupported,
        },
        inventory: profile.inventories.clone(),
        standalone: profile.standalone.clone(),
        camera_active: true,
        pairing: Some(PairingPhase::Passkey(PasskeyMethod::Keyboard(
            "SECRET-PASSKEY".to_string(),
        ))),
        foreground: ForegroundApps {
            current: Some(ForegroundApp {
                id: RUNTIME_APP_ID.to_string(),
                display_name: "Secret App".to_string(),
            }),
            recent: Vec::new(),
        },
        lights: Vec::new(),
        flow: FlowStatus::default(),
        config_revision: openlogi_core::config::ConfigRevision::default(),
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
    // Declaring is the handshake's job in `openlogi_ipc::client`, tested there.
    let declared = inspection.declared.lock().expect("declaration lock");
    assert!(declared.is_empty(), "capture must not grow its own declare");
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
        profile.inventories[0].receiver.unique_id.as_deref(),
        Some("OL-BOLT-UID-0001")
    );
    assert!(profile.settings.iter().all(|settings| {
        matches!(
            &settings.route,
            DeviceRoute::Bolt { receiver_uid, .. } if receiver_uid == "OL-BOLT-UID-0001"
        )
    }));
    classify_synthetic_profile_identity(
        SyntheticIdentityKind::BoltReceiverUid,
        profile.inventories[0]
            .receiver
            .unique_id
            .as_deref()
            .expect("captured receiver identity"),
    )
    .expect("captured receiver follows the shared fixture policy");
    for device in &profile.inventories[0].paired {
        let model = device.model_info.as_ref().expect("captured model info");
        let unit_ordinal =
            classify_synthetic_identity_bytes(SyntheticIdentityKind::DeviceUnitId, &model.unit_id)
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
        &profile.standalone[0].unit_id,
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
        receiver_uid: RAW_RECEIVER_UID.to_string(),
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
fn profile_metadata_must_be_nonempty_before_agent_access() {
    let output = PathBuf::from("unused.json");
    for (id, name) in [("", "name"), ("   ", "name"), ("id", ""), ("id", "\t")] {
        validate_metadata(&RecordProfileArgs {
            id: id.to_string(),
            name: name.to_string(),
            output: output.clone(),
            device: None,
            force: false,
        })
        .expect_err("blank synthetic metadata must fail");
    }
}

#[tokio::test]
async fn capture_replaces_every_easy_switch_computer_name() {
    let directory = tempfile::tempdir().expect("tempdir");
    let output = directory.path().join("profile.json");
    let host = |index, name: Option<&str>, name_max_len| EasySwitchSlot {
        index,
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
            current: Some(0),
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
        model.unit_id = [0; 4];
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
