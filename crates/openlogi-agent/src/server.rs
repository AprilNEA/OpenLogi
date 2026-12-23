//! tarpc IPC server: backs the [`Agent`] service with the orchestrator and the
//! agent-core device-I/O helpers, listening on the agent's local IPC socket
//! (a Unix-domain socket on Unix, a named pipe on Windows).
//!
//! The agent owns all HID I/O, so the GUI never opens a HID device — it routes
//! "apply now" / "read" commands here, and observes snapshots.

pub(crate) mod backlight;
mod haptic_restore;
mod settings;

use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use openlogi_agent_core::action_ring::{ActionRingActivation, ActionRingManager};
use openlogi_agent_core::backlight_overlay::BacklightOverlayManager;
use openlogi_agent_core::event_monitor::SharedEventMonitor;
use openlogi_agent_core::observable::ObservableState;
use openlogi_agent_core::orchestrator::{self, Orchestrator, SharedHandles};
use openlogi_agent_core::runtime::ActionDispatcher;
use openlogi_core::binding::ActionRingSlot;
use openlogi_core::config::{ConfigFile, ConfigRevision, Lighting};
use openlogi_core::device::DeviceInventory;
use openlogi_core::hid::HostSlot;
use openlogi_core::microphone::{Microphone, MicrophoneChange, MicrophoneError};
use openlogi_hid::{
    BacklightChange, BacklightState, DeviceRoute, Dpi, DpiInfo, EasySwitchHosts, FnLockState,
    ForceSensingInfo, HapticRestore, HapticRestoreOutcome, HapticWaveform, HeadphoneVolume,
    HidppOperation, LightCommand, MicBlend, MicGain, MicPattern, OnboardState, PointerSpeed,
    ReceiverSelector, ReportRate, ReportRateInfo, ScrollWheelMode, SidetoneLevel, SmartShiftStatus,
    WriteError,
};
use openlogi_ipc::transport;
use openlogi_ipc::{
    ActionRingCommandError, ActionRingInvocation, ActionRingSessionId, Agent, AgentSnapshot,
    AgentStatus, BacklightObservation, ClientKind, ConfigReloadError, FlowIdentity, FlowPairTarget,
    FlowPairingCommandError, Generation, Identity, LockKeyObservation, MicrophoneMuteState,
    MonitorEvent, NoticeObservation, Observation, PROTOCOL_VERSION, PairingCommandError,
    PairingFailure, PairingUpdate, RingObservation, SavedConfig, SavedConfigVerdict,
};
use succession::Compat;

use self::haptic_restore::RestoreLedger;
use crate::pairing::PairingManager;
use interprocess::local_socket::traits::tokio::Listener as _;
use openlogi_hook::Hook;
use tarpc::context::Context;
use tarpc::server::{BaseChannel, Channel as _};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

/// Shared handle to the agent's state, cloned per connection (and per request).
#[derive(Clone)]
pub struct AgentServer {
    pub orchestrator: Arc<Mutex<Orchestrator>>,
    pub shared: SharedHandles,
    /// Everything the GUI observes is answered from here rather than recomposed per
    /// request: reads take no orchestrator lock and no permission syscall.
    pub observable: Arc<ObservableState>,
    pub pairing: Arc<PairingManager>,
    pub event_monitor: SharedEventMonitor,
    pub action_ring: Arc<ActionRingManager>,
    pub dispatcher: ActionDispatcher,
    pub ring_haptics: RingHapticPlayer,
    pub backlight_overlay: BacklightOverlayManager,
    /// Forwards each connection's [`ClientKind`] declaration to the
    /// dormancy gate.
    pub demand: tokio::sync::mpsc::UnboundedSender<ClientKind>,
    /// Held by one reload from its read of the file to its last effect.
    reloads: Arc<Mutex<()>>,
}

impl AgentServer {
    async fn microphone_indicator_state(&self) -> openlogi_ipc::MicrophoneIndicatorObservation {
        let (enabled, appearance, language) = self
            .orchestrator
            .lock()
            .await
            .microphone_indicator_settings();
        #[cfg(target_os = "macos")]
        let muted = if enabled {
            match openlogi_inject::microphone_muted() {
                Ok(true) => MicrophoneMuteState::Muted,
                Ok(false) => MicrophoneMuteState::Unmuted,
                Err(_) => MicrophoneMuteState::Unavailable,
            }
        } else {
            MicrophoneMuteState::Unavailable
        };
        #[cfg(not(target_os = "macos"))]
        let muted = {
            let _ = enabled;
            MicrophoneMuteState::Unavailable
        };
        openlogi_ipc::MicrophoneIndicatorObservation {
            state: muted,
            language,
            appearance,
        }
    }

    /// The second return is the demand channel the dormancy gate drains.
    #[expect(
        clippy::too_many_arguments,
        reason = "the IPC server owns the agent's independent runtime services"
    )]
    pub fn new(
        orchestrator: Arc<Mutex<Orchestrator>>,
        shared: SharedHandles,
        observable: Arc<ObservableState>,
        pairing: Arc<PairingManager>,
        event_monitor: SharedEventMonitor,
        action_ring: Arc<ActionRingManager>,
        dispatcher: ActionDispatcher,
        backlight_overlay: BacklightOverlayManager,
    ) -> (Self, tokio::sync::mpsc::UnboundedReceiver<ClientKind>) {
        let ring_haptics = RingHapticPlayer::spawn(shared.clone());
        let (demand, declarations) = tokio::sync::mpsc::unbounded_channel();
        (
            Self {
                orchestrator,
                shared,
                observable,
                pairing,
                event_monitor,
                action_ring,
                dispatcher,
                ring_haptics,
                backlight_overlay,
                demand,
                reloads: Arc::default(),
            },
            declarations,
        )
    }

    /// The revision is that of the text the config is parsed from, so an edit that
    /// lands after the read cannot pass for the save.
    async fn reload(
        &self,
        saved: Option<&SavedConfig>,
    ) -> Result<ConfigRevision, ConfigReloadError> {
        self.reload_from(saved, ConfigFile::load_or_default).await
    }

    async fn reload_from(
        &self,
        saved: Option<&SavedConfig>,
        load: impl FnOnce() -> Result<
            (openlogi_core::config::Config, ConfigFile),
            openlogi_core::config::ConfigError,
        >,
    ) -> Result<ConfigRevision, ConfigReloadError> {
        // Concurrent RPCs and Flow pairing must read in the same order they
        // apply and publish, including the effects below. The orchestrator is
        // locked only to apply: an effect can wait for the OS, and device work
        // must not wait with it.
        let _reload = self.reloads.lock().await;
        match load() {
            Ok((config, file)) => {
                let revision = file.revision();
                let launch_at_login = config.app_settings.launch_at_login;
                #[cfg(target_os = "macos")]
                let app_icon = config.app_settings.app_icon;
                #[cfg(target_os = "macos")]
                let show_in_menu_bar = config.app_settings.show_in_menu_bar;
                let language = config.app_settings.language.clone();
                // The menu reads the config on the main thread, from its own
                // copy.
                #[cfg(target_os = "macos")]
                crate::tray::set_config(Arc::new(config.clone()));
                match saved {
                    None => self.orchestrator.lock().await.reload_config(config),
                    Some(saved) => self
                        .orchestrator
                        .lock()
                        .await
                        .reload_saved_config(config, revision, saved),
                }
                self.observable.set_config_revision(revision);
                self.dispatcher.cancel_all_buttons();
                // The GUI's launch-at-login toggle reaches us through this
                // reload, so re-reconcile the autostart from the new config.
                crate::autostart::reconcile(launch_at_login);
                // So does the app icon, and the menu-bar item is ours to
                // restyle — the GUI can only reach the Dock and the bundle.
                #[cfg(target_os = "macos")]
                crate::tray::set_icon(app_icon);
                // The "Show in menu bar" toggle too: install or remove the
                // item now rather than at the next agent launch.
                #[cfg(target_os = "macos")]
                crate::tray::set_visible(show_in_menu_bar, app_icon);
                // Both tray menus rebuild each time they open and pick the language up alone.
                openlogi_core::locale::activate(language.as_deref());
                Ok(revision)
            }
            Err(error) => {
                warn!(error = %error, "reload_config: parse failed; keeping current config");
                Err(ConfigReloadError {
                    message: error.to_string(),
                })
            }
        }
    }
}

fn saved_config_verdict(saved: &SavedConfig, revision: ConfigRevision) -> SavedConfigVerdict {
    if saved.revision == revision {
        SavedConfigVerdict::Accepted
    } else {
        SavedConfigVerdict::FileChangedAfterSave
    }
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "the handlers that only read cached state need no await, but the RPC \
              surface reads as one thing when every method in the impl keeps the \
              `async fn` the tarpc trait declares — worth more than shaving a \
              future off a dozen of them with `std::future::ready`"
)]
impl Agent for AgentServer {
    async fn microphone_indicator(
        self,
        _: Context,
        previous: openlogi_ipc::MicrophoneIndicatorObservation,
    ) -> openlogi_ipc::MicrophoneIndicatorObservation {
        // Subscribe before reading so a reload between the read and wait cannot be lost.
        let mut updates = self.observable.subscribe();
        let revision = updates.borrow_and_update().snapshot.config_revision;
        #[cfg(target_os = "macos")]
        let audio_change = openlogi_inject::microphone_changed();
        let current = self.microphone_indicator_state().await;
        if current != previous {
            return current;
        }
        #[cfg(target_os = "macos")]
        tokio::select! {
            _ = updates.wait_for(|observation| observation.snapshot.config_revision != revision) => {}
            () = audio_change => {}
            () = tokio::time::sleep(Duration::from_secs(2)) => {}
        }
        #[cfg(not(target_os = "macos"))]
        tokio::select! {
            _ = updates.wait_for(|observation| observation.snapshot.config_revision != revision) => {}
            () = tokio::time::sleep(Duration::from_secs(2)) => {}
        }
        self.microphone_indicator_state().await
    }

    async fn protocol_version(self, _: Context) -> u32 {
        PROTOCOL_VERSION
    }

    async fn observe_backlight(self, _: Context, since: Generation) -> BacklightObservation {
        self.backlight_overlay.observe(since).await
    }

    /// `Run::mint` is process-global, so the overlay supervisor hands its
    /// child the very same run this answers with.
    async fn identity(self, _: Context) -> Identity {
        Identity::mine(Compat::from(PROTOCOL_VERSION))
    }

    async fn status(self, _: Context) -> AgentStatus {
        self.observable.read(|state| state.status.clone())
    }

    async fn inventory(self, _: Context) -> Vec<DeviceInventory> {
        self.observable.read(|state| state.inventory.clone())
    }

    async fn reload_config(self, _: Context) -> Result<(), ConfigReloadError> {
        self.reload(None).await.map(|_| ())
    }

    async fn set_dpi(self, _: Context, route: DeviceRoute, dpi: Dpi) -> Result<(), WriteError> {
        self.shared.set_dpi(&route, dpi).await
    }

    async fn set_lighting(
        self,
        _: Context,
        route: DeviceRoute,
        lighting: Lighting,
    ) -> Result<(), WriteError> {
        self.shared.device(&route).lighting(&lighting)?.wait().await
    }

    async fn set_smartshift(
        self,
        _: Context,
        route: DeviceRoute,
        status: SmartShiftStatus,
    ) -> Result<(), WriteError> {
        self.shared.set_smartshift(&route, status).await
    }

    async fn read_dpi(self, _: Context, route: DeviceRoute) -> Result<DpiInfo, WriteError> {
        self.shared.read_dpi(&route).await
    }

    async fn read_smartshift(
        self,
        _: Context,
        route: DeviceRoute,
    ) -> Result<SmartShiftStatus, WriteError> {
        self.shared.read_smartshift(&route).await
    }

    async fn read_wheel(
        self,
        _: Context,
        route: DeviceRoute,
    ) -> Result<ScrollWheelMode, WriteError> {
        self.shared
            .device(&route)
            .run(HidppOperation::ReadWheelMode, |c| async move {
                openlogi_hid::get_scroll_wheel_mode_on(&c).await
            })
            .await
    }

    async fn read_backlight(
        self,
        _: Context,
        route: DeviceRoute,
    ) -> Result<BacklightState, WriteError> {
        self.shared.read_backlight(&route).await
    }

    async fn read_fn_lock(self, _: Context, route: DeviceRoute) -> Result<FnLockState, WriteError> {
        self.shared.read_fn_lock(&route).await
    }

    async fn read_disable_keys(
        self,
        _: Context,
        route: DeviceRoute,
    ) -> Result<openlogi_hid::DisableKeysState, WriteError> {
        self.shared.read_disable_keys(&route).await
    }

    async fn set_fn_lock(
        self,
        _: Context,
        route: DeviceRoute,
        fn_lock: bool,
    ) -> Result<FnLockState, WriteError> {
        self.shared.set_fn_lock(&route, fn_lock).await
    }

    async fn set_disable_keys(
        self,
        _: Context,
        route: DeviceRoute,
        desired: openlogi_hid::DisableKeysMask,
    ) -> Result<openlogi_hid::DisableKeysState, WriteError> {
        self.shared.set_disable_keys(&route, desired).await
    }

    async fn read_onboard(
        self,
        _: Context,
        route: DeviceRoute,
    ) -> Result<OnboardState, WriteError> {
        self.shared
            .device(&route)
            .run(HidppOperation::ReadOnboard, |c| async move {
                openlogi_hid::get_onboard_on(&c).await
            })
            .await
    }

    async fn request_accessibility_prompt(self, _: Context) {
        Hook::prompt_accessibility();
    }

    async fn start_pairing(
        self,
        _: Context,
        selector: ReceiverSelector,
    ) -> Result<(), PairingCommandError> {
        self.pairing.start(selector).await
    }

    async fn pair_device(self, _: Context, address: [u8; 6]) -> Result<(), PairingCommandError> {
        self.pairing.pair(address)
    }

    async fn cancel_pairing(self, _: Context) -> Result<(), PairingCommandError> {
        self.pairing.cancel().await
    }

    async fn unpair_device(self, _: Context, route: DeviceRoute) -> Result<(), PairingFailure> {
        self.pairing.unpair(&route).await
    }
    async fn read_report_rate(
        self,
        _: Context,
        route: DeviceRoute,
    ) -> Result<ReportRateInfo, WriteError> {
        self.shared
            .device(&route)
            .run(HidppOperation::ReadReportRate, |c| async move {
                openlogi_hid::get_report_rate_info_on(&c).await
            })
            .await
    }
    async fn set_report_rate(
        self,
        _: Context,
        route: DeviceRoute,
        rate: ReportRate,
    ) -> Result<ReportRateInfo, WriteError> {
        self.shared.set_report_rate(&route, rate).await
    }
    async fn read_pointer_speed(
        self,
        _: Context,
        route: DeviceRoute,
    ) -> Result<PointerSpeed, WriteError> {
        self.shared
            .device(&route)
            .run(HidppOperation::ReadPointerScaling, |c| async move {
                openlogi_hid::get_pointer_speed_on(&c).await
            })
            .await
    }
    async fn set_pointer_speed(
        self,
        _: Context,
        route: DeviceRoute,
        speed: PointerSpeed,
    ) -> Result<PointerSpeed, WriteError> {
        self.shared.set_pointer_speed(&route, speed).await
    }
    async fn read_force_sensing(
        self,
        _: Context,
        route: DeviceRoute,
    ) -> Result<ForceSensingInfo, WriteError> {
        self.shared
            .device(&route)
            .run(HidppOperation::ReadForceSensing, |c| async move {
                openlogi_hid::get_force_sensing_on(&c).await
            })
            .await
    }
    async fn set_force_sensing(
        self,
        _: Context,
        route: DeviceRoute,
        force: u16,
    ) -> Result<ForceSensingInfo, WriteError> {
        self.shared.set_force_sensing(&route, force).await
    }
    async fn set_backlight(
        self,
        _: Context,
        route: DeviceRoute,
        change: BacklightChange,
    ) -> Result<BacklightState, WriteError> {
        backlight::write(self.orchestrator, &self.shared, route, change).await
    }

    async fn read_easy_switch_hosts(
        self,
        _: Context,
        route: DeviceRoute,
    ) -> Result<EasySwitchHosts, WriteError> {
        self.shared
            .device(&route)
            .run(HidppOperation::ReadHosts, |c| async move {
                openlogi_hid::get_easy_switch_hosts_on(&c).await
            })
            .await
    }

    async fn rename_easy_switch_host(
        self,
        _: Context,
        route: DeviceRoute,
        slot: HostSlot,
        name: String,
    ) -> Result<EasySwitchHosts, WriteError> {
        self.shared
            .rename_easy_switch_host(&route, slot, name)
            .await
    }

    async fn switch_host(
        self,
        _: Context,
        route: DeviceRoute,
        host: HostSlot,
    ) -> Result<(), WriteError> {
        self.shared
            .device(&route)
            .run(HidppOperation::ChangeHost, |c| async move {
                let changed = openlogi_hid::switch_host_on(&c, host).await?;
                info!(%route, %host, changed, "switch_host");
                Ok(())
            })
            .await
    }
    async fn reload_saved_config(
        self,
        _: Context,
        saved: SavedConfig,
    ) -> Result<(), ConfigReloadError> {
        self.reload(Some(&saved)).await.map(|_| ())
    }

    async fn reload_saved_config_with_verdict(
        self,
        _: Context,
        saved: SavedConfig,
    ) -> Result<SavedConfigVerdict, ConfigReloadError> {
        let revision = self.reload(Some(&saved)).await?;
        Ok(saved_config_verdict(&saved, revision))
    }

    async fn read_sidetone(
        self,
        _: Context,
        route: DeviceRoute,
    ) -> Result<SidetoneLevel, WriteError> {
        self.shared.read_sidetone(&route).await
    }

    async fn set_sidetone(
        self,
        _: Context,
        route: DeviceRoute,
        level: SidetoneLevel,
    ) -> Result<SidetoneLevel, WriteError> {
        self.shared.set_sidetone(&route, level).await
    }

    async fn set_microphone(
        self,
        _: Context,
        id: String,
        change: MicrophoneChange,
    ) -> Result<Microphone, MicrophoneError> {
        self.shared.microphones.apply(id, change).await
    }

    async fn observe_notices(self, _: Context, since: Generation) -> NoticeObservation {
        self.observable.notices().observe(since).await
    }

    async fn observe_lock_keys(self, _: Context, since: Generation) -> LockKeyObservation {
        self.observable.lock_keys().observe(since).await
    }

    async fn next_pairing(self, _: Context) -> Option<PairingUpdate> {
        self.pairing.next_update().await
    }

    async fn snapshot(self, _: Context) -> AgentSnapshot {
        self.observable.snapshot()
    }

    async fn observe(self, _: Context, since: Generation) -> Observation {
        self.observable.observe(since).await
    }

    async fn poll_event_monitor(self, _: Context) -> Vec<MonitorEvent> {
        self.event_monitor.poll()
    }

    async fn set_light(
        self,
        _: Context,
        route: DeviceRoute,
        command: LightCommand,
    ) -> Result<(), WriteError> {
        let hardware = self.shared.hardware();
        orchestrator::write_light(
            &self.orchestrator,
            &route,
            command,
            hardware.apply_light(&route, command),
        )
        .await
    }

    async fn set_light_manual_power(
        self,
        _: Context,
        route: DeviceRoute,
        enabled: bool,
    ) -> Result<(), WriteError> {
        orchestrator::write_manual_light_power(
            &self.orchestrator,
            &self.shared.hardware(),
            &route,
            enabled,
        )
        .await
    }

    async fn next_action_ring(self, _: Context) -> Option<ActionRingInvocation> {
        // Superseded by `observe_action_ring`; nothing calls this, and a
        // matching-version overlay never will (see the trait's note).
        None
    }

    async fn observe_action_ring(self, _: Context, since: Generation) -> RingObservation {
        self.action_ring.observe(since).await
    }

    async fn declare_client(self, _: Context, kind: ClientKind) {
        // A failed send is the designed steady state: the gate drops its
        // receiver at arming, and an armed agent no longer cares.
        let _ = self.demand.send(kind);
    }

    async fn action_ring_hover(
        self,
        _: Context,
        session_id: ActionRingSessionId,
        slot: ActionRingSlot,
    ) -> Result<(), ActionRingCommandError> {
        if let Some(hover) = self.action_ring.hover(session_id, slot)? {
            self.ring_haptics
                .play(hover.haptic_route, RingFeedback::Hover);
        }
        Ok(())
    }

    async fn action_ring_activate(
        self,
        _: Context,
        session_id: ActionRingSessionId,
        slot: ActionRingSlot,
    ) -> Result<(), ActionRingCommandError> {
        let activation = self.action_ring.activate(session_id, slot)?;
        run_ring_activation(&self.dispatcher, &self.ring_haptics, session_id, activation);
        Ok(())
    }

    async fn action_ring_cancel(self, _: Context, session_id: ActionRingSessionId) {
        self.action_ring.cancel(session_id);
        self.ring_haptics.end_session(session_id);
    }

    async fn read_flow_identity(self, _: Context) -> Result<FlowIdentity, FlowPairingCommandError> {
        self.shared.flow.pairing().identity().await
    }

    async fn start_flow_pairing(self, _: Context) -> Result<(), FlowPairingCommandError> {
        self.shared.flow.pairing().start().await
    }

    async fn pair_flow_peer(
        self,
        _: Context,
        target: FlowPairTarget,
    ) -> Result<(), FlowPairingCommandError> {
        self.shared.flow.pairing().pair(target).await
    }

    async fn confirm_flow_pairing(self, _: Context) -> Result<(), FlowPairingCommandError> {
        self.shared.flow.pairing().confirm().await
    }

    async fn cancel_flow_pairing(self, _: Context) -> Result<(), FlowPairingCommandError> {
        self.shared.flow.pairing().cancel().await
    }

    async fn stop_flow_pairing(self, _: Context) {
        self.shared.flow.pairing().stop().await;
    }

    async fn action_ring_unhover(
        self,
        _: Context,
        session_id: ActionRingSessionId,
    ) -> Result<(), ActionRingCommandError> {
        self.action_ring.unhover(session_id)
    }

    async fn read_mic_gain(self, _: Context, route: DeviceRoute) -> Result<MicGain, WriteError> {
        self.shared.read_mic_gain(&route).await
    }

    async fn set_mic_gain(
        self,
        _: Context,
        route: DeviceRoute,
        gain: MicGain,
    ) -> Result<MicGain, WriteError> {
        self.shared.set_mic_gain(&route, gain).await
    }

    async fn read_mic_mute(self, _: Context, route: DeviceRoute) -> Result<bool, WriteError> {
        self.shared.read_mic_mute(&route).await
    }

    async fn set_mic_mute(
        self,
        _: Context,
        route: DeviceRoute,
        mute: bool,
    ) -> Result<bool, WriteError> {
        self.shared.set_mic_mute(&route, mute).await
    }

    async fn read_headphone_volume(
        self,
        _: Context,
        route: DeviceRoute,
    ) -> Result<HeadphoneVolume, WriteError> {
        self.shared.read_headphone_volume(&route).await
    }

    async fn set_headphone_volume(
        self,
        _: Context,
        route: DeviceRoute,
        volume: HeadphoneVolume,
    ) -> Result<HeadphoneVolume, WriteError> {
        self.shared.set_headphone_volume(&route, volume).await
    }

    async fn read_mic_pattern(
        self,
        _: Context,
        route: DeviceRoute,
    ) -> Result<MicPattern, WriteError> {
        self.shared.read_mic_pattern(&route).await
    }

    async fn set_mic_pattern(
        self,
        _: Context,
        route: DeviceRoute,
        pattern: MicPattern,
    ) -> Result<MicPattern, WriteError> {
        self.shared.set_mic_pattern(&route, pattern).await
    }

    async fn read_mic_blend(self, _: Context, route: DeviceRoute) -> Result<MicBlend, WriteError> {
        self.shared.read_mic_blend(&route).await
    }

    async fn set_mic_blend(
        self,
        _: Context,
        route: DeviceRoute,
        blend: MicBlend,
    ) -> Result<MicBlend, WriteError> {
        self.shared.set_mic_blend(&route, blend).await
    }
}

pub(crate) fn run_ring_activation(
    dispatcher: &ActionDispatcher,
    haptics: &RingHapticPlayer,
    session_id: ActionRingSessionId,
    activation: ActionRingActivation,
) {
    dispatcher.dispatch(&activation.action, Some(&activation.device_key));
    haptics.play(activation.haptic_route, RingFeedback::Activation);
    // After the confirmation buzz, so it plays before the engine is handed
    // back.
    haptics.end_session(session_id);
}

/// Spawning one task per hover let a fast pointer queue HID++ plays faster than
/// the receiver drains them; the backlog then times out every transaction on
/// the channel for seconds at a time — dead haptics, and collateral timeouts
/// for unrelated writes (DPI, SmartShift) on the same receiver. A stale hover
/// buzz has no value, so dropping superseded requests is strictly better than
/// queueing them.
#[derive(Clone)]
pub struct RingHapticPlayer {
    tx: tokio::sync::watch::Sender<Option<(DeviceRoute, RingFeedback)>>,
    sessions: Arc<std::sync::Mutex<Sessions>>,
    /// Does not touch the play slot: an activation buzz queued just before must
    /// still play first, and a buzz that already played must not play again.
    closed: tokio::sync::watch::Sender<()>,
}

#[derive(Clone, Copy)]
enum RingFeedback {
    Hover,
    Activation,
}

impl RingFeedback {
    fn waveform(self) -> HapticWaveform {
        match self {
            Self::Hover => HapticWaveform::SubtleCollision,
            Self::Activation => HapticWaveform::DampStateChange,
        }
    }

    fn interaction(self) -> &'static str {
        match self {
            Self::Hover => "hover",
            Self::Activation => "activation",
        }
    }
}

#[derive(Debug, Default)]
struct Sessions {
    news: SessionNews,
    /// The agent is leaving, or handing over to a replacement, and an enable made
    /// now could not be handed back.
    paused: bool,
}

/// Only the newest of each matters: session ids only grow, and one session is
/// open at a time.
#[derive(Debug, Default)]
struct SessionNews {
    opened: Option<(ActionRingSessionId, DeviceRoute)>,
    closed: Option<ActionRingSessionId>,
    /// Answered once every engine is handed back.
    hand_back: Option<tokio::sync::oneshot::Sender<()>>,
}

/// The write path bounds a single call at its own 5 s, which is sized for a
/// user-visible setting write, not for feedback: three attempts of it outlast
/// the ring's own 15 s lifetime, so one hover on a lossy channel could consume
/// a whole session while every later interaction — the activation buzz
/// included — was dropped by this worker's latest-wins channel. Past a couple
/// of seconds a buzz is not feedback any more anyway.
const PLAY_BUDGET: Duration = Duration::from_secs(2);

/// Arming is a repair: a play works without it on any device that never lost
/// the state, so it must not be the thing that makes a session feel dead. Two
/// attempts at the write path's budget put 10 s in front of the first buzz.
const ARM_BUDGET: Duration = Duration::from_secs(1);

/// A restore runs after its session, but the worker is single-flight: the
/// next session's arming and buzzes wait behind it. An attempt that does not
/// finish in time is owed again, see [`haptic_restore::RESTORE_RETRY`].
const RESTORE_BUDGET: Duration = Duration::from_secs(1);

/// Enough for a buzz already in flight plus one restore. Nothing owed — the
/// usual case — answers at once; a device that does not answer in time keeps
/// the engine on, as it would if the agent crashed.
const FINISH_BUDGET: Duration = PLAY_BUDGET.saturating_add(RESTORE_BUDGET);

/// Best-effort by design: a device that never lost the state plays fine
/// without this, so a silent channel must cost the session a bounded delay
/// rather than its whole haptic budget. An arming whose reply is lost cannot
/// prove it turned the engine on, so it owes nothing: a restore without that
/// proof could turn off an engine the user turned on.
async fn arm_firmware_haptics(
    shared: &SharedHandles,
    route: &DeviceRoute,
) -> Option<HapticRestore> {
    let budget = Budget::starting_at(Instant::now(), ARM_BUDGET);
    for attempt in 1..=2u8 {
        let Some(remaining) = budget.remaining(Instant::now()) else {
            warn!("firmware haptic check ran out of time — leaving it to the buzz");
            return None;
        };
        match tokio::time::timeout(
            remaining,
            shared
                .device(route)
                .run(HidppOperation::PlayHaptic, |c| async move {
                    openlogi_hid::ensure_haptics_armed_on(&c).await
                }),
        )
        .await
        {
            Ok(Ok(Some(restore))) => {
                info!("firmware haptics were disarmed — re-enabled for the Actions Ring session");
                return Some(restore);
            }
            Ok(Ok(None)) => return None,
            Ok(Err(error)) => {
                if attempt == 2 {
                    warn!(%error, "could not verify firmware haptic state");
                }
            }
            // Out of budget mid-attempt; the loop head reports it and returns.
            Err(_elapsed) => {}
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RestoreAttempt {
    /// Also when another writer changed it, another device answers on the route, or
    /// the device refused: nothing further to try.
    Settled,
    /// A later attempt can still restore it.
    Unreached,
}

async fn restore_firmware_haptics(
    shared: &SharedHandles,
    route: &DeviceRoute,
    restore: HapticRestore,
) -> RestoreAttempt {
    match tokio::time::timeout(
        RESTORE_BUDGET,
        shared
            .device(route)
            .run(HidppOperation::PlayHaptic, |c| async move {
                openlogi_hid::restore_haptics_on(&c, restore).await
            }),
    )
    .await
    {
        Ok(Ok(HapticRestoreOutcome::Restored)) => {
            info!("firmware haptics turned back off after the Actions Ring session");
            RestoreAttempt::Settled
        }
        Ok(Ok(HapticRestoreOutcome::Superseded)) => {
            debug!("firmware haptic configuration changed since arming — left as found");
            RestoreAttempt::Settled
        }
        Ok(Ok(HapticRestoreOutcome::OtherDevice)) => {
            debug!("another device answers where haptics were armed — left as found");
            RestoreAttempt::Settled
        }
        Ok(Err(error)) if haptic_restore::is_unreached(&error) => {
            debug!(%error, "firmware haptic restore did not reach the device — owed");
            RestoreAttempt::Unreached
        }
        Ok(Err(error)) => {
            warn!(%error, "could not turn firmware haptics back off");
            RestoreAttempt::Settled
        }
        Err(_elapsed) => {
            debug!("firmware haptic restore ran out of time — owed");
            RestoreAttempt::Unreached
        }
    }
}

/// A busy receiver drops HID++ replies under concurrent pointer traffic, so a
/// single attempt fails exactly when the user is actively hovering. Retrying
/// is worth it — but only until either the budget is gone or a newer request
/// supersedes this one, since a stale buzz has no value and this worker is
/// single-flight.
async fn play_within_budget(
    shared: &SharedHandles,
    rx: &tokio::sync::watch::Receiver<Option<(DeviceRoute, RingFeedback)>>,
    route: &DeviceRoute,
    feedback: RingFeedback,
) -> PlayOutcome {
    let interaction = feedback.interaction();
    let budget = Budget::starting_at(Instant::now(), PLAY_BUDGET);
    for attempt in 1..=3u8 {
        let Some(remaining) = budget.remaining(Instant::now()) else {
            warn!(
                interaction,
                "ring haptic gave up — out of time to be feedback"
            );
            return PlayOutcome::Failed;
        };
        match tokio::time::timeout(
            remaining,
            shared
                .device(route)
                .run(HidppOperation::PlayHaptic, |c| async move {
                    openlogi_hid::play_haptic_on(&c, feedback.waveform()).await
                }),
        )
        .await
        {
            Ok(Ok(())) => return PlayOutcome::Played,
            Ok(Err(error)) if !is_worth_retrying(&error) => {
                // Nothing was sent, and every hover asks again: no warning.
                debug!(%error, interaction, "Actions Ring haptic skipped");
                return PlayOutcome::Skipped;
            }
            Ok(Err(error)) => {
                let superseded = rx.has_changed().unwrap_or(true);
                if attempt == 3 || superseded {
                    warn!(%error, interaction, attempt, superseded, "Actions Ring haptic failed");
                    return PlayOutcome::Failed;
                }
            }
            // Out of budget mid-attempt; the loop head reports it and stops,
            // so a lost reply and a slow one stay distinguishable in the log.
            Err(_elapsed) => {}
        }
    }
    PlayOutcome::Failed
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlayOutcome {
    Played,
    /// Refused before anything was sent, so it says nothing about the link.
    Skipped,
    /// Lost, refused by the device, or out of budget.
    Failed,
}

/// When replies keep getting lost, further attempts only keep the channel
/// saturated (and starve unrelated writes), so haptics pause for a short
/// cool-down while the pipe drains.
#[derive(Debug, Default)]
struct HapticBreaker {
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
}

impl HapticBreaker {
    const TRIP_AFTER: u32 = 3;
    const COOL_DOWN: Duration = Duration::from_secs(4);

    fn allows(&mut self, now: Instant) -> bool {
        match self.cooldown_until {
            Some(until) if now < until => false,
            Some(_) => {
                self.cooldown_until = None;
                true
            }
            None => true,
        }
    }

    /// `true` when it opened a cool-down. A skipped play neither counts nor resets
    /// the streak: no request went out, so it says nothing about whether replies
    /// are getting through.
    fn record(&mut self, outcome: PlayOutcome, now: Instant) -> bool {
        match outcome {
            PlayOutcome::Played => {
                self.consecutive_failures = 0;
                false
            }
            PlayOutcome::Skipped => false,
            PlayOutcome::Failed => {
                self.consecutive_failures += 1;
                if self.consecutive_failures < Self::TRIP_AFTER {
                    return false;
                }
                self.consecutive_failures = 0;
                self.cooldown_until = Some(now + Self::COOL_DOWN);
                true
            }
        }
    }
}

/// A waveform the device does not advertise, and a play while the device
/// reports a non-zero haptic status, are refused before anything is sent, so
/// retrying either would only spend the budget the next interaction is waiting
/// on.
fn is_worth_retrying(error: &WriteError) -> bool {
    !matches!(
        error,
        WriteError::HapticWaveformUnsupported { .. } | WriteError::HapticsUnavailable { .. }
    )
}

/// The worker is single-flight, so time one buzz spends retrying is time the
/// next interaction spends waiting. Attempts therefore share a budget rather
/// than each getting the write path's full one.
#[derive(Clone, Copy)]
struct Budget {
    deadline: Instant,
}

impl Budget {
    fn starting_at(now: Instant, total: Duration) -> Self {
        Self {
            deadline: now + total,
        }
    }

    /// A spent budget is deliberately `None` rather than `Some(ZERO)`:
    /// `timeout(ZERO, …)` elapses before the call it wraps can run, which
    /// would log a device failure that never happened.
    fn remaining(self, now: Instant) -> Option<Duration> {
        let left = self.deadline.saturating_duration_since(now);
        (!left.is_zero()).then_some(left)
    }
}

impl RingHapticPlayer {
    /// Must be called from a tokio runtime.
    pub fn spawn(shared: SharedHandles) -> Self {
        let (tx, mut rx) = tokio::sync::watch::channel::<Option<(DeviceRoute, RingFeedback)>>(None);
        let (closed, mut closed_rx) = tokio::sync::watch::channel(());
        let sessions = Arc::new(std::sync::Mutex::new(Sessions::default()));
        let worker_sessions = Arc::clone(&sessions);
        tokio::spawn(async move {
            let mut breaker = HapticBreaker::default();
            let mut ledger = RestoreLedger::default();
            loop {
                let due = ledger.next_due();
                let woke_for_play = tokio::select! {
                    biased;
                    changed = rx.changed() => match changed {
                        Ok(()) => true,
                        Err(_) => break,
                    },
                    changed = closed_rx.changed() => match changed {
                        Ok(()) => false,
                        Err(_) => break,
                    },
                    () = tokio::time::sleep_until(
                        due.map_or_else(tokio::time::Instant::now, tokio::time::Instant::from_std),
                    ), if due.is_some() => false,
                };
                let (news, paused) = {
                    let mut sessions = worker_sessions
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    (std::mem::take(&mut sessions.news), sessions.paused)
                };
                // Firmware arming is sequenced through this worker so it is
                // guaranteed to complete before the session's first buzz —
                // spawning it separately let the first hover race (and lose
                // to) a disarmed haptic engine. A session that already closed
                // is not armed at all, nor is one while the agent is leaving.
                if let Some((session, route)) = news.opened
                    && !paused
                    && news.closed.is_none_or(|closed| closed < session)
                {
                    // A new session starts the breaker over. It is
                    // worker-lifetime state, so without this a session that
                    // ended two failures deep makes the next session's first
                    // failure trip the cool-down, and a cool-down opened at the
                    // tail of one ring silences the opening of the next.
                    breaker = HapticBreaker::default();
                    let restore = arm_firmware_haptics(&shared, &route).await;
                    ledger.opened(session, route, restore, Instant::now());
                }
                // Plays before closes: a session's last buzz is queued before
                // its close, so it plays before the engine is handed back.
                if woke_for_play || rx.has_changed().unwrap_or(false) {
                    let request = rx.borrow_and_update().clone();
                    if let Some((route, feedback)) = request
                        && breaker.allows(Instant::now())
                    {
                        let outcome = play_within_budget(&shared, &rx, &route, feedback).await;
                        if breaker.record(outcome, Instant::now()) {
                            info!(
                                interaction = feedback.interaction(),
                                "ring haptics cooling down after repeated HID++ loss"
                            );
                        }
                    }
                }
                if let Some(session) = news.closed {
                    ledger.closed(session, Instant::now());
                }
                if news.hand_back.is_some() {
                    ledger.leaving(Instant::now());
                }
                while let Some(owed) = ledger.take_due(Instant::now()) {
                    if restore_firmware_haptics(&shared, &owed.route, owed.restore).await
                        == RestoreAttempt::Unreached
                    {
                        ledger.retry(owed, Instant::now());
                    }
                }
                if let Some(done) = news.hand_back {
                    let _ = done.send(());
                }
            }
        });
        Self {
            tx,
            sessions,
            closed,
        }
    }

    /// The wake-up send also clears any stale not-yet-played waveform from a
    /// previous session so it cannot replay.
    pub fn begin_session(&self, session: ActionRingSessionId, route: Option<DeviceRoute>) {
        let Some(route) = route else {
            return;
        };
        self.sessions().news.opened = Some((session, route));
        let _ = self.tx.send(None);
    }

    /// Call after queueing any buzz the session still plays.
    pub fn end_session(&self, session: ActionRingSessionId) {
        {
            let mut sessions = self.sessions();
            sessions.news.closed = sessions.news.closed.max(Some(session));
        }
        let _ = self.closed.send(());
    }

    /// Arms no session until [`Self::resume`]. Call it while inventory still
    /// publishes the channels the restores need.
    pub async fn finish(&self) {
        let (done, handed_back) = tokio::sync::oneshot::channel();
        {
            let mut sessions = self.sessions();
            sessions.paused = true;
            sessions.news.hand_back = Some(done);
        }
        let _ = self.closed.send(());
        if tokio::time::timeout(FINISH_BUDGET, handed_back)
            .await
            .is_err()
        {
            warn!("Actions Ring haptics did not finish handing engines back in time");
        }
    }

    /// Arm sessions again after [`Self::finish`]: a replacement did not
    /// happen, and the agent stays.
    pub fn resume(&self) {
        self.sessions().paused = false;
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, Sessions> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn play(&self, route: Option<DeviceRoute>, feedback: RingFeedback) {
        let Some(route) = route else {
            return;
        };
        let _ = self.tx.send(Some((route, feedback)));
    }
}

/// A stale socket left by a prior crash is reclaimed by the listener — `main`
/// holds the single-instance lock (`agent.lock`), so no other live agent owns
/// this socket and any leftover is from a dead instance.
pub async fn run(server: AgentServer) {
    tokio::spawn(reload_after_flow_pairing(server.clone()));
    let listener = match transport::bind() {
        Ok(listener) => listener,
        Err(e) => {
            warn!(error = %e, "could not bind IPC socket; IPC disabled");
            return;
        }
    };
    info!("IPC server listening");

    loop {
        let stream = match listener.accept().await {
            Ok(stream) => stream,
            Err(e) => {
                warn!(error = %e, "IPC accept failed");
                continue;
            }
        };
        let server = server.clone();
        let channel = BaseChannel::with_defaults(transport::wrap(stream));
        tokio::spawn(execute_requests(channel.execute(server.serve())));
    }
}

async fn execute_requests<S, F>(requests: S)
where
    S: futures::Stream<Item = F>,
    F: std::future::Future<Output = ()> + Send + 'static,
{
    requests
        .for_each(|response| async move {
            // Handlers reserve setting tickets before their first wait. Admit
            // them in transport order before handing work to Tokio's scheduler.
            let mut response = Box::pin(response);
            // Unconstrained: once this task has spent its budget, Tokio would
            // tell a handler to wait before it took its place in a queue.
            let admitted = tokio::task::unconstrained(response.as_mut());
            if futures::poll!(admitted).is_pending() {
                tokio::spawn(response);
            }
        })
        .await;
}

/// A saved peer reaches Flow and the snapshot the way a saved edit would.
async fn reload_after_flow_pairing(server: AgentServer) {
    let mut saved = server.shared.flow.pairing().saved();
    while saved.changed().await.is_ok() {
        // A failed reload logged why and kept the config it had.
        let _ = server.reload(None).await;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ARM_BUDGET, Budget, HapticBreaker, PLAY_BUDGET, PlayOutcome, RESTORE_BUDGET, WriteError,
        execute_requests, haptic_restore, is_worth_retrying,
    };
    use super::{DeviceRoute, ObservableState, Orchestrator, saved_config_verdict};
    use futures::StreamExt as _;
    use openlogi_core::config::{Config, ConfigFile};
    use openlogi_device::test_support::{in_time, publish_scripted_channel};
    use openlogi_ipc::{SavedConfig, SavedConfigVerdict};
    use std::sync::{Arc, PoisonError};
    use std::time::{Duration, Instant};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn batched_writes_keep_arrival_order_without_blocking_other_requests() {
        use openlogi_hid::SidetoneLevel;
        let observable = Arc::new(ObservableState::new("order-test".into()));
        let shared = Orchestrator::new(Config::default(), observable).shared();
        let route = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb019,
        };
        let level = std::sync::Mutex::new(0u8);
        let _channel = publish_scripted_channel(
            &shared.channel_registry,
            "ordered-headset",
            route.clone(),
            move |request| {
                let mut response = vec![0; 7];
                response[0] = 0x10;
                response[1..4].copy_from_slice(&request[1..4]);
                match (request[2], request[3] >> 4) {
                    (0, 1) => response[4] = 4,
                    (0, 0) if request[4..6] == [0x83, 0] => response[4] = 7,
                    (7, function) => {
                        let mut level = level.lock().unwrap();
                        if function == 1 {
                            *level = request[4];
                        }
                        response[4] = *level;
                    }
                    _ => return None,
                }
                Some(response)
            },
        )
        .await;
        let (done, mut finished) = tokio::sync::mpsc::unbounded_channel();
        let shared_for_requests = shared.clone();
        let route_for_requests = route.clone();
        tokio::spawn(async move {
            let responses = [10, 70].map(|level| {
                let shared = shared_for_requests.clone();
                let route = route_for_requests.clone();
                let done = done.clone();
                async move {
                    done.send(
                        shared
                            .set_sidetone(&route, SidetoneLevel::try_new(level).unwrap())
                            .await,
                    )
                    .unwrap();
                }
            });
            super::execute_requests(futures::stream::iter(responses)).await;
        })
        .await
        .unwrap();
        finished.recv().await.unwrap().unwrap();
        finished.recv().await.unwrap().unwrap();
        assert_eq!(
            shared.read_sidetone(&route).await.unwrap(),
            SidetoneLevel::try_new(70).unwrap()
        );
    }

    fn disable_keys_response(request: &[u8]) -> Option<Vec<u8>> {
        if request.len() < 7 || !matches!(request[0], 0x10 | 0x11) {
            return None;
        }
        let mut payload = [0u8; 16];
        match (request[2], request[3] >> 4) {
            (0x00, 0x01) => payload[0] = 4,
            (0x00, 0x00) => {
                if u16::from_be_bytes([request[4], request[5]]) == 0x4521 {
                    payload[0] = 0x05;
                }
            }
            (0x05, 0x00) => payload[0] = 0xa1,
            (0x05, 0x01) => payload[0] = 0x80,
            _ => return None,
        }

        let mut response = vec![0u8; 7];
        response[0] = 0x10;
        response[1..4].copy_from_slice(&request[1..4]);
        response[4..].copy_from_slice(&payload[..3]);
        Some(response)
    }

    /// A write takes its place among the others when its handler starts, so a
    /// handler left for later can be overtaken. A long batch does more work
    /// than Tokio lets a task do in one go, and still leaves none for later.
    /// None of these ever finishes: one that takes long must not hold up the
    /// next.
    #[tokio::test]
    async fn every_request_of_a_long_batch_starts_as_it_arrives() {
        let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
        let requests = futures::stream::iter(0..200).map(move |request| {
            let started = started.clone();
            async move {
                tokio::task::consume_budget().await;
                started.send(request).expect("the test is listening");
                std::future::pending::<()>().await;
            }
        });

        let served = execute_requests(requests);
        in_time("the end of the client's requests", served).await;

        let order = Vec::from_iter(std::iter::from_fn(|| starts.try_recv().ok()));
        assert_eq!(order, Vec::from_iter(0..200));
    }

    /// A client that gives up first shows an unreachable agent instead of what
    /// is wrong with the microphone.
    #[test]
    fn a_microphone_write_answers_before_its_client_gives_up() {
        let client_waits = tarpc::context::current().deadline - std::time::Instant::now();

        let spare = client_waits.checked_sub(openlogi_agent_core::microphones::LONGEST_ANSWER);

        assert!(
            spare > Some(std::time::Duration::from_secs(1)),
            "the client waits {client_waits:?}"
        );
    }

    #[test]
    fn a_file_edit_after_save_is_reported_by_its_verdict() {
        let directory = tempfile::tempdir().expect("temporary config directory");
        let path = directory.path().join(openlogi_core::paths::CONFIG_FILE);
        Config::default()
            .save_to_path(&path)
            .expect("seed config file");
        let (_, file) = ConfigFile::load_from_path(&path).expect("saved revision");
        let saved = SavedConfig {
            revision: file.revision(),
            chosen: Vec::new(),
        };
        assert_eq!(
            saved_config_verdict(&saved, file.revision()),
            SavedConfigVerdict::Accepted
        );

        let mut external = Config::load_from_path(&path).expect("external config");
        external.app_settings.smooth_scroll = true;
        external.save_to_path(&path).expect("external edit");
        let (_, edited) = ConfigFile::load_from_path(&path).expect("edited revision");

        assert_eq!(
            saved_config_verdict(&saved, edited.revision()),
            SavedConfigVerdict::FileChangedAfterSave,
            "the server must not acknowledge the earlier saved revision"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn concurrent_reloads_leave_the_latest_file_applied_and_published() {
        const CHILD: &str = "OPENLOGI_RELOAD_ORDER_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let directory = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "server::tests::concurrent_reloads_leave_the_latest_file_applied_and_published",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("XDG_CONFIG_HOME", directory.path().join("config"))
                .env("XDG_DATA_HOME", directory.path().join("data"))
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "isolated reload test failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let observable = Arc::new(ObservableState::new("reload-test".into()));
        let orchestrator = Arc::new(tokio::sync::Mutex::new(Orchestrator::new(
            Config::default(),
            Arc::clone(&observable),
        )));
        let shared = orchestrator.lock().await.shared();
        let (requests, _actions) = tokio::sync::mpsc::unbounded_channel();
        let mut runtime = openlogi_agent_core::runtime::ActionRuntime::new(
            shared.dpi_cycle.clone(),
            shared.pointer_speeds(),
            shared.device_access(),
            requests,
        )
        .unwrap();
        let pairing = Arc::new(crate::pairing::PairingManager::new(
            shared.clone(),
            Arc::clone(&observable),
        ));
        let (server, _demand) = super::AgentServer::new(
            orchestrator,
            shared,
            Arc::clone(&observable),
            pairing,
            Arc::new(openlogi_agent_core::event_monitor::EventMonitor::default()),
            Arc::default(),
            runtime.dispatcher(),
            openlogi_agent_core::backlight_overlay::BacklightOverlayManager::default(),
        );
        let path = openlogi_core::paths::config_path().unwrap();
        let mut config = Config::default();
        config.app_settings.microphone_indicator_show_text = false;
        config.save_to_path(&path).unwrap();
        let (read, was_read) = tokio::sync::oneshot::channel();
        let release = Arc::new(std::sync::Barrier::new(2));
        let older_server = server.clone();
        let older_release = Arc::clone(&release);
        let older = tokio::spawn(async move {
            tokio::task::spawn_blocking(move || {
                tokio::runtime::Handle::current().block_on(older_server.reload_from(None, || {
                    let loaded = ConfigFile::load_or_default();
                    read.send(()).unwrap();
                    // An OS thread can be descheduled after reading, before it applies.
                    older_release.wait();
                    loaded
                }))
            })
            .await
            .unwrap()
        });
        was_read.await.unwrap();
        config.app_settings.microphone_indicator_show_text = true;
        config.save_to_path(&path).unwrap();
        let (_, latest) = ConfigFile::load_from_path(&path).unwrap();
        let saved = SavedConfig {
            revision: latest.revision(),
            chosen: Vec::new(),
        };
        let newer = server.reload(Some(&saved));
        tokio::pin!(newer);
        let first_poll = futures::poll!(newer.as_mut());
        release.wait();
        older.await.unwrap().unwrap();
        let applied = match first_poll {
            std::task::Poll::Ready(result) => result.unwrap(),
            std::task::Poll::Pending => newer.await.unwrap(),
        };
        assert_eq!(applied, latest.revision());
        let (_, appearance, _) = server
            .orchestrator
            .lock()
            .await
            .microphone_indicator_settings();
        assert!(
            appearance.show_text,
            "the older load must not undo the newer one"
        );
        assert_eq!(observable.snapshot().config_revision, latest.revision());
        runtime.shutdown();
    }

    #[tokio::test]
    async fn disable_keys_real_server_route_uses_only_keyboard_channel() {
        let route = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb35b,
        };
        let observable = Arc::new(ObservableState::new("test".to_string()));
        let shared = Orchestrator::new(Config::default(), observable).shared();
        let generic_route = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb023,
        };
        let (generic, generic_reports) = publish_scripted_channel(
            &shared.channel_registry,
            "generic",
            generic_route,
            disable_keys_response,
        )
        .await;
        let (keyboard, keyboard_reports) = publish_scripted_channel(
            &shared.channel_registry,
            "keyboard",
            route.clone(),
            disable_keys_response,
        )
        .await;
        *shared
            .capture_channel
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(generic);
        *shared
            .keyboard_channel
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(keyboard);

        let state = shared
            .read_disable_keys(&route)
            .await
            .expect("real-server Disable Keys read");

        assert_eq!(state.supported.bits(), 0xa1);
        assert_eq!(state.disabled.bits(), 0x80);
        assert!(generic_reports.written_reports().is_empty());
        assert!(!keyboard_reports.written_reports().is_empty());
    }

    /// The second attempt gets what the first left — not another full one, which is
    /// how three retries came to outlast the ring they were giving feedback for.
    #[test]
    fn a_partly_spent_budget_offers_only_the_remainder() {
        let start = Instant::now();
        let budget = Budget::starting_at(start, Duration::from_secs(2));

        let left = budget
            .remaining(start + Duration::from_millis(1500))
            .unwrap();

        assert_eq!(left, Duration::from_millis(500));
    }

    #[test]
    fn a_spent_budget_offers_nothing_rather_than_zero() {
        let start = Instant::now();
        let budget = Budget::starting_at(start, Duration::from_secs(2));

        assert_eq!(budget.remaining(start + Duration::from_secs(2)), None);
        assert_eq!(budget.remaining(start + Duration::from_secs(5)), None);
    }

    /// Both budgets exist to keep one interaction from eating the 15 s session
    /// the ring is open for, and arming must not outlast the buzz it precedes.
    #[test]
    fn the_budgets_stay_within_a_ring_session() {
        assert!(ARM_BUDGET < PLAY_BUDGET);
        assert!(ARM_BUDGET + PLAY_BUDGET < Duration::from_secs(15));
    }

    /// The worker is single-flight, so a device that stays away must leave it
    /// idle most of the time between attempts, free for the next session.
    #[test]
    fn an_owed_restore_leaves_the_worker_mostly_idle() {
        assert!(RESTORE_BUDGET * 5 <= haptic_restore::RESTORE_RETRY);
    }

    /// A session that closed before the worker looked is never armed, so it
    /// owes nothing, and the exit hears back at once instead of waiting out
    /// [`super::FINISH_BUDGET`].
    #[tokio::test]
    async fn an_exit_with_nothing_owed_answers_at_once() {
        let shared = openlogi_agent_core::orchestrator::Orchestrator::new(
            openlogi_core::config::Config::default(),
            std::sync::Arc::new(openlogi_agent_core::observable::ObservableState::new(
                "test".to_owned(),
            )),
        )
        .shared();
        let player = super::RingHapticPlayer::spawn(shared);
        player.begin_session(
            openlogi_ipc::ActionRingSessionId::new(1),
            Some(openlogi_hid::DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: 0xb042,
            }),
        );
        player.end_session(openlogi_ipc::ActionRingSessionId::new(1));
        tokio::time::timeout(Duration::from_secs(1), player.finish())
            .await
            .expect("the worker answers the exit itself");
    }

    #[test]
    fn a_play_refused_before_sending_is_not_retried_but_a_lost_reply_is() {
        assert!(!is_worth_retrying(&WriteError::HapticWaveformUnsupported {
            waveform: 1
        }));
        assert!(!is_worth_retrying(&WriteError::HapticsUnavailable {
            status: 2
        }));
        assert!(is_worth_retrying(&WriteError::DeviceUnreachable {
            index: 1
        }));
    }

    #[test]
    fn unadvertised_hovers_never_cool_down_a_supported_activation() {
        let now = Instant::now();
        let mut breaker = HapticBreaker::default();
        // Three hovers the device does not advertise, then an activation
        // whose waveform it does.
        for _ in 0..3 {
            assert!(breaker.allows(now));
            assert!(!breaker.record(PlayOutcome::Skipped, now));
        }
        assert!(
            breaker.allows(now),
            "skipped hovers must not open the cool-down"
        );
        assert!(!breaker.record(PlayOutcome::Played, now));
    }

    #[test]
    fn three_lost_plays_cool_down_until_the_window_ends() {
        let now = Instant::now();
        let mut breaker = HapticBreaker::default();
        assert!(!breaker.record(PlayOutcome::Failed, now));
        assert!(!breaker.record(PlayOutcome::Failed, now));
        assert!(breaker.record(PlayOutcome::Failed, now), "the third trips");
        assert!(!breaker.allows(now + Duration::from_millis(3999)));
        assert!(breaker.allows(now + HapticBreaker::COOL_DOWN));
        assert!(breaker.allows(now + HapticBreaker::COOL_DOWN));
        assert!(!breaker.record(PlayOutcome::Failed, now + HapticBreaker::COOL_DOWN));
    }

    #[test]
    fn a_skip_neither_counts_nor_resets_a_failure_streak_but_a_play_does() {
        let now = Instant::now();
        let mut skipped = HapticBreaker::default();
        assert!(!skipped.record(PlayOutcome::Failed, now));
        assert!(!skipped.record(PlayOutcome::Failed, now));
        assert!(!skipped.record(PlayOutcome::Skipped, now));
        assert!(
            skipped.record(PlayOutcome::Failed, now),
            "the skip left the two failures standing"
        );

        let mut played = HapticBreaker::default();
        assert!(!played.record(PlayOutcome::Failed, now));
        assert!(!played.record(PlayOutcome::Failed, now));
        assert!(!played.record(PlayOutcome::Played, now));
        assert!(
            !played.record(PlayOutcome::Failed, now),
            "a play reset the streak"
        );
    }
}
