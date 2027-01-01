//! The agent's lifecycle as an explicit state machine.
//!
//! Every process start walks the same ladder, and each state is a type:
//!
//! ```text
//! startup::bootstrap ──► Booted ──gate──► Wanted ──arm──► Armed ──► Running ──► exit
//!         │                 │                                         │
//!         └─ init failed    └─ dormant start nobody wanted            └─ signal / process request
//! ```
//!
//! The moves are the type protection for these lifecycle contracts: the
//! shutdown-request receiver travels inside the states (gate consumes it first,
//! then the run loop — no third consumer can exist), the demand channel dies at
//! [`Wanted::arm`], and arming without settling the dormancy question is
//! unrepresentable — `arm` exists only on [`Wanted`], whose sole producer is the
//! gate. Moving `Armed` into `Running` also hands the single-consumer resume
//! stream to inventory exactly once. The gate *waits* only on macOS, where the
//! sunk launch-at-login switch makes an unwanted login start possible; Windows
//! and Linux only ever start wanted, so their gate passes unconditionally.

#[cfg(target_os = "macos")]
pub(crate) mod armed_session;
mod hook_retry;
mod transition;

use std::sync::Arc;
#[cfg(target_os = "macos")]
use std::time::Duration;
use std::time::Instant;

use futures::StreamExt as _;
use hook_retry::HookRetry;
use openlogi_agent_core::action_ring::ActionRingRelease;
use openlogi_agent_core::backlight_overlay::BacklightOverlayManager;
use openlogi_agent_core::event_monitor::EventMonitor;
use openlogi_agent_core::observable::{HookState, ObservableState};
use openlogi_agent_core::orchestrator::{Orchestrator, SharedHandles};
use openlogi_agent_core::runtime::{ActionRequest, hook};
use openlogi_agent_core::watchers::foreground_app::ForegroundUpdate;
use openlogi_agent_core::watchers::input_monitoring::InputMonitoring;
use openlogi_agent_core::watchers::inventory::{InventoryEvent, InventoryRefresh};
use openlogi_agent_core::watchers::light::LightEvent;
use openlogi_agent_core::watchers::shutdown::StopOutcome;
use openlogi_core::config::{Config, ConfigKey};
use openlogi_hook::Hook;
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

#[cfg(target_os = "macos")]
use openlogi_ipc::ClientKind;

use self::transition::{Replacement, WatcherFleet};
use crate::pairing::PairingManager;
use crate::shutdown::{self, ShutdownRequest, ShutdownRequests, ShutdownSignals};
use crate::startup::{self, Core, InputServices};
use crate::virtual_keyboard::VirtualKeyboard;
use crate::{autostart, overlay, server};

/// The file, under the state directory, recording what the agent last wrote
/// to each onboard profile of a flash mouse (the G700): which profiles'
/// configuration it applied, and the agent buttons it gave their slots.
const FLASH_RECORDS_FILE: &str = "flash-profiles.json";

/// Generous next to the seconds a kickstarting GUI needs, and the window costs
/// only an idle process that has opened no device and prompted for nothing.
#[cfg(target_os = "macos")]
const DORMANT_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) async fn run(
    config: Config,
    shutdown_requests: ShutdownRequests,
    #[cfg(target_os = "macos")] armed_tx: std::sync::mpsc::Sender<crate::tray::Backend>,
) {
    autostart::reconcile(config.app_settings.launch_at_login);

    let Some(booted) = Booted::bootstrap(
        config,
        shutdown_requests,
        #[cfg(target_os = "macos")]
        armed_tx,
    )
    .await
    else {
        return;
    };
    #[cfg(target_os = "macos")]
    let Some(wanted) = booted.gate().await else {
        return;
    };
    #[cfg(not(target_os = "macos"))]
    let wanted = booted.gate();
    wanted.arm().run().await;
}

/// The IPC socket is serving, nothing user-visible has happened. The only ways
/// out are [`Self::gate`] and being dropped (exit).
struct Booted {
    core: Core,
    signals: ShutdownSignals,
    shutdown_requests: ShutdownRequests,
    /// Startup-only on purpose: flipping it requires an agent restart, which the
    /// config docs state.
    capture_mouse_events: bool,
    #[cfg(target_os = "macos")]
    launch_at_login: bool,
    /// Releases the main thread's tray loop once the agent arms.
    #[cfg(target_os = "macos")]
    armed_tx: std::sync::mpsc::Sender<crate::tray::Backend>,
}

impl Booted {
    async fn bootstrap(
        config: Config,
        shutdown_requests: ShutdownRequests,
        #[cfg(target_os = "macos")] armed_tx: std::sync::mpsc::Sender<crate::tray::Backend>,
    ) -> Option<Self> {
        let capture_mouse_events = config.app_settings.capture_mouse_events;
        #[cfg(target_os = "macos")]
        let launch_at_login = config.app_settings.launch_at_login;
        let core = startup::bootstrap(config).await?;
        Some(Self {
            core,
            signals: ShutdownSignals::install(),
            shutdown_requests,
            capture_mouse_events,
            #[cfg(target_os = "macos")]
            launch_at_login,
            #[cfg(target_os = "macos")]
            armed_tx,
        })
    }

    /// The service plist always carries the login trigger (`SuccessfulExit` implies
    /// `RunAtLoad`), so preference-off plus no client in sight means "launchd ran
    /// us at login the user opted out of" — wait briefly, then leave with the
    /// `exit(0)` launchd will not respawn. Demand is a [`ClientKind::Gui`]
    /// declaration, not a mere connection: other clients are served without waking
    /// anything, and the takeover probe never declares at all.
    ///
    /// The same trigger also fires after a crash, and that start was wanted:
    /// an agent armed earlier in this login session that did not leave
    /// through a final exit re-arms at once (see [`armed_session`]).
    #[cfg(target_os = "macos")]
    async fn gate(mut self) -> Option<Wanted> {
        if self.launch_at_login {
            return Some(Wanted(self));
        }
        if armed_session::rearm() {
            info!(
                "launch_at_login is off, but this login armed an agent that did not quit — re-arming"
            );
            return Some(Wanted(self));
        }
        info!("launch_at_login is off — dormant until a client demands arming");
        // The deadline is absolute: a served-but-not-arming client does not
        // buy the dormant agent more time.
        let deadline = tokio::time::sleep(DORMANT_TIMEOUT);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                Some(kind) = self.core.demand.recv() => match kind {
                    ClientKind::Gui => {
                        info!("GUI connected — arming");
                        return Some(Wanted(self));
                    }
                    kind => info!(client = ?kind, "served while dormant — not arming"),
                },
                () = &mut deadline => {
                    info!("no arming demand — exiting until wanted");
                    return None;
                }
                () = self.signals.recv() => {
                    info!("shutdown signal while dormant — exiting");
                    return None;
                }
                Some(request) = self.shutdown_requests.recv() => match request {
                    ShutdownRequest::TrayQuit { core_guard } => {
                        let _core_guard = core_guard;
                        info!("tray quit while dormant — exiting");
                        return None;
                    }
                    ShutdownRequest::Uninstalled => {
                        info!("uninstalled while dormant — exiting");
                        return None;
                    }
                    ShutdownRequest::Restart { path, retry } => {
                        info!(path = %path.display(), "executable changed while dormant — scheduling relaunch");
                        if let Err(error) = crate::binary_watch::schedule(&path) {
                            warn!(%error, "could not schedule updated agent relaunch — keeping the current image and retrying");
                            let _ = retry.send(());
                        } else {
                            return None;
                        }
                    }
                }
            }
        }
    }

    /// Windows and Linux have no login trigger to second-guess: every start
    /// was asked for, so the gate passes unconditionally.
    #[cfg(not(target_os = "macos"))]
    fn gate(self) -> Wanted {
        Wanted(self)
    }
}

struct Wanted(Booted);

impl Wanted {
    /// The arming point: the tray may show, the overlay may start,
    /// permissions may prompt, devices may open.
    fn arm(self) -> Armed {
        let Booted {
            core,
            signals,
            shutdown_requests,
            capture_mouse_events,
            #[cfg(target_os = "macos")]
            armed_tx,
            ..
        } = self.0;
        #[cfg(target_os = "macos")]
        {
            let _ = armed_tx.send(crate::tray::Backend {
                observable: Arc::clone(&core.observable),
                runtime: tokio::runtime::Handle::current(),
                server: core.server.clone(),
            });
            tokio::spawn(crate::tray::watch_attention(core.observable.subscribe()));
        }
        #[cfg(target_os = "macos")]
        armed_session::record();
        overlay::spawn();
        prompt_missing_accessibility(capture_mouse_events);
        let virtual_keyboard = VirtualKeyboard::install();

        let Core {
            orchestrator,
            shared,
            observable,
            event_monitor,
            inputs,
            backlight_overlay,
            ring_haptics,
            pairing,
            #[cfg(target_os = "macos")]
                server: _,
            demand,
        } = core;
        observable.set_virtual_keyboard(virtual_keyboard.status());
        observable.set_mouse_capture(capture_mouse_events);
        // Closing the channel turns post-arming declarations into no-ops in
        // the server's `declare_client` handler.
        drop(demand);
        Armed {
            running: Running {
                orchestrator,
                shared,
                observable,
                event_monitor,
                inputs,
                backlight_overlay,
                ring_haptics,
                pairing,
                signals,
                shutdown_requests,
                hidpp_watchers: WatcherFleet::Inactive,
                hook: None,
                hook_retry: HookRetry::default(),
                capture_mouse_events,
                held_pointer: None,
                virtual_keyboard,
                flash_profile_watch: None,
            },
        }
    }
}

struct Armed {
    running: Running,
}

/// Separate from [`Armed`] so watcher startup and the steady-state event loop
/// remain distinct lifecycle phases.
struct Running {
    orchestrator: Arc<Mutex<Orchestrator>>,
    shared: SharedHandles,
    observable: Arc<ObservableState>,
    event_monitor: Arc<EventMonitor>,
    inputs: InputServices,
    backlight_overlay: BacklightOverlayManager,
    ring_haptics: server::RingHapticPlayer,
    pairing: Arc<PairingManager>,
    signals: ShutdownSignals,
    shutdown_requests: ShutdownRequests,
    hidpp_watchers: WatcherFleet,
    /// Dropping the handle stops its thread.
    hook: Option<Hook>,
    /// When to retry a hook that failed to install or stopped on its own.
    hook_retry: HookRetry,
    capture_mouse_events: bool,
    /// Applied when the ring closes. The watcher publishes only transitions, so a
    /// pointer that left the ring for another unidentifiable surface sends nothing
    /// more.
    held_pointer: Option<openlogi_hook::PointerContext>,
    /// Without it macOS posts synthesized keys as `CGEvent`s. The exit path
    /// releases it only after the action workers that press keys stopped.
    virtual_keyboard: VirtualKeyboard,
    /// The task following the profile each flash mouse plays, once armed.
    flash_profile_watch: Option<tokio::task::JoinHandle<()>>,
}

impl Armed {
    /// The control-plane sources are low-frequency by contract; see
    /// [`startup::WatcherEvent`].
    async fn run(self) {
        let Self { mut running } = self;
        #[cfg(target_os = "macos")]
        if request_input_monitoring_and_schedule_relaunch().await {
            running
                .hand_over("Input Monitoring permission relaunch")
                .await;
        }

        match openlogi_core::paths::state_dir() {
            Ok(directory) => running
                .shared
                .flash_writes
                .keep_records_in(directory.join(FLASH_RECORDS_FILE)),
            Err(error) => warn!(
                %error,
                "no state directory — flash writes are recorded for this run only"
            ),
        }
        running
            .shared
            .flash_writes
            .start(running.shared.flash_executor());
        running.flash_profile_watch = Some(tokio::spawn(
            openlogi_agent_core::orchestrator::watch_played_flash_profiles(
                running.orchestrator.clone(),
                running.shared.clone(),
            ),
        ));
        // HID++ watchers need no Accessibility — start them up front.
        running.restart_hidpp_watchers();
        running.shared.flow.arm();
        let (mut watchers, inventory_refresh) = startup::spawn_state_watchers(&running.shared);
        let mut ring = running.inputs.ring.subscribe();
        let mut links = running.shared.channel_registry.subscribe_links();

        info!("openlogi-agent started");
        loop {
            tokio::select! {
                biased;

                // Logout, a developer, or the stale-agent takeover — each
                // means "stop". The takeover's successor would rather find
                // the armed session, but it is GUI-started and armed by that
                // GUI's declaration, so nothing is lost by treating it alike.
                () = running.signals.recv() => {
                    running.shut_down("shutdown signal", None).await;
                }
                Some(request) = running.shutdown_requests.recv() => {
                    running.handle_shutdown_request(request).await;
                }
                (request, stopped) = running.hidpp_watchers.replacement_ready() => {
                    running.complete_replacement(request, stopped);
                }
                () = running.hook_retry.until_due() => {
                    running.apply_hook_health().await;
                }
                Some(event) = watchers.next() => {
                    running.apply_watcher(event, &inventory_refresh).await;
                }
                Some(request) = running.inputs.triggers.recv() => match request {
                    ActionRequest::ShowActionsRing { device_key } => {
                        running.begin_action_ring(device_key.as_ref()).await;
                    }
                    ActionRequest::ActionsRingTriggerReleased => running.release_action_ring(),
                    ActionRequest::TurnKeypadPage { device_key, turn } => {
                        running
                            .orchestrator
                            .lock()
                            .await
                            .turn_keypad_page(device_key.as_ref(), turn);
                    }
                    ActionRequest::SwitchHost { device_key, slot } => {
                        running
                            .orchestrator
                            .lock()
                            .await
                            .switch_host_for_action(device_key.as_ref(), slot);
                    }
                    ActionRequest::SettingsWritten { route } => {
                        running
                            .orchestrator
                            .lock()
                            .await
                            .announce_settings_changed(&route);
                    }
                },
                Ok(()) = links.changed() => {
                    let mut orchestrator = running.orchestrator.lock().await;
                    orchestrator.apply_confirmed_links();
                    if orchestrator.needs_reapply_confirmation() {
                        inventory_refresh.request_settings_confirmation();
                    }
                }
                Ok(()) = ring.changed() => {
                    running.apply_held_pointer().await;
                }
                () = running.virtual_keyboard.lost() => {
                    info!("virtual HID keyboard is gone — reporting it unavailable");
                    // Already removed: dropping the handle removes nothing.
                    running.virtual_keyboard = VirtualKeyboard::default();
                    running
                        .observable
                        .set_virtual_keyboard(running.virtual_keyboard.status());
                }
                else => break,
            }
        }
    }
}

impl Running {
    /// The native callbacks have already been cleared — on macOS the tap thread
    /// disables its tap before it exits — so the interval before this check
    /// remains pass-through rather than suppressing input without a consumer.
    /// Publishing the loss hands scroll inversion back to the wheels' firmware.
    ///
    /// A lost hook is installed again once [`HookRetry`] says it is due, so
    /// remapping and software scroll inversion come back without a restart.
    async fn apply_hook_health(&mut self) {
        let now = Instant::now();
        let granted = self
            .observable
            .read(|snapshot| snapshot.status.accessibility_granted);
        let Some(hook) = self.hook.as_ref() else {
            if self.hook_retry.take_due(now) {
                info!("retrying input hook installation");
                self.apply_accessibility(granted).await;
            }
            return;
        };
        if hook.is_running() {
            return;
        }
        warn!("input hook stopped — marking input capture unavailable");
        self.stop_hook();
        if self.capture_mouse_events && granted {
            self.hook_retry.lost(now);
        } else {
            self.hook_retry.cancel();
        }
        self.publish_hook(granted).await;
    }

    /// The Linux hook only grabs mice present at start, so retry on inventory changes.
    #[cfg(target_os = "linux")]
    async fn reinstall_hook(&mut self) {
        if self.hook.is_none() && self.capture_mouse_events {
            let granted = self
                .observable
                .read(|snapshot| snapshot.status.accessibility_granted);
            self.apply_accessibility(granted).await;
        }
    }

    async fn publish_hook(&self, granted: bool) {
        let state = if !granted {
            HookState::PermissionMissing
        } else if self.hook.is_some() {
            HookState::Installed
        } else {
            HookState::Available
        };
        self.orchestrator
            .lock()
            .await
            .set_os_mouse_hook_available(state == HookState::Installed);
        self.observable.set_hook_state(state);
    }

    async fn apply_watcher(
        &mut self,
        event: startup::WatcherEvent,
        inventory_refresh: &InventoryRefresh,
    ) {
        use startup::{Watcher, WatcherEvent};

        // Inventory and foreground-app samples notice a hook that died
        // without polling it; only a scheduled reinstall has its own timer.
        self.apply_hook_health().await;

        match event {
            WatcherEvent::Inventory(event) => {
                #[cfg(target_os = "linux")]
                let has_devices = matches!(
                    &event,
                    InventoryEvent::Snapshot { snapshot, .. } if !snapshot.inventories.is_empty()
                );
                self.apply_inventory(event, inventory_refresh).await;
                #[cfg(target_os = "linux")]
                if has_devices {
                    self.reinstall_hook().await;
                }
            }
            WatcherEvent::Camera(active) => {
                self.orchestrator.lock().await.set_camera_active(active);
            }
            WatcherEvent::App(app) => self.apply_foreground(app).await,
            WatcherEvent::Pointer(context) if self.pointer_is_over_the_ring(context.target) => {
                debug!("pointer is over the Actions Ring — keeping the profile that opened it");
                self.held_pointer = Some(context);
            }
            WatcherEvent::Pointer(context) => self.apply_pointer_context(context).await,
            WatcherEvent::Accessibility(granted) => self.apply_accessibility(granted).await,
            WatcherEvent::InputMonitoring(state) => self.apply_input_monitoring(state).await,
            WatcherEvent::SecureInput(state) => self.observable.set_secure_input(state),
            WatcherEvent::Light(LightEvent::Read { route, state }) => {
                self.orchestrator.lock().await.light_read(&route, state);
            }
            WatcherEvent::Light(LightEvent::Changed { route, change }) => {
                self.orchestrator.lock().await.light_changed(&route, change);
            }
            // Without a snapshot the GUI would scan forever.
            WatcherEvent::Lost(Watcher::Inventory) => {
                warn!("inventory watcher channel closed — marking enumeration unavailable");
                self.orchestrator.lock().await.mark_inventory_unavailable();
            }
            WatcherEvent::Lost(Watcher::Camera) => {
                #[cfg(target_os = "macos")]
                warn!("camera watcher channel closed — disabling camera automation updates");
            }
            // Off macOS the channel closes at once and this changes nothing. On
            // macOS a dead watcher must not leave a stale notice up.
            WatcherEvent::Lost(Watcher::SecureInput) => {
                #[cfg(target_os = "macos")]
                warn!("secure-input watcher channel closed — reporting Secure Event Input as off");
                self.observable
                    .set_secure_input(openlogi_ipc::SecureInput::Off);
            }
            WatcherEvent::Lost(Watcher::Pointer) if openlogi_hook::pointer_context_supported() => {
                warn!("pointer watcher channel closed — using an unidentified pointer context");
                self.apply_pointer_context(openlogi_hook::PointerContext {
                    app: None,
                    target: openlogi_hook::PointerTarget::Unavailable,
                })
                .await;
            }
            WatcherEvent::Lost(source) => debug!(?source, "state watcher channel closed"),
        }
    }

    async fn apply_inventory(&self, event: InventoryEvent, refresh: &InventoryRefresh) {
        match event {
            InventoryEvent::Snapshot {
                snapshot,
                refresh: kind,
            } => {
                let mut orchestrator = self.orchestrator.lock().await;
                orchestrator.refresh_inventory(snapshot, kind);
                let confirm_settings = orchestrator.needs_reapply_confirmation();
                drop(orchestrator);
                if confirm_settings {
                    refresh.request_settings_confirmation();
                }
            }
            InventoryEvent::Unavailable => {
                self.orchestrator.lock().await.mark_inventory_unavailable();
            }
            // Devices likely power-cycled during the sleep; the next snapshot
            // re-applies their volatile settings (#189).
            InventoryEvent::SystemWake => {
                self.orchestrator.lock().await.reapply_after_system_resume();
            }
            InventoryEvent::BacklightChanged {
                current_level,
                levels,
                visible,
            } => {
                self.backlight_overlay.show(current_level, levels, visible);
            }
            InventoryEvent::LockKeyChanged(change) => {
                self.orchestrator.lock().await.announce_lock_key(change);
            }
            // A device broadcast its own reconnection (`0x1d4b`): reconfigure
            // it on the next snapshot even if no reconciliation ever saw it
            // offline.
            InventoryEvent::DeviceWake => {
                self.orchestrator
                    .lock()
                    .await
                    .reapply_reconnected_on_next_refresh();
            }
        }
    }

    /// Cancels button lifecycles whose bindings were resolved against the previous
    /// app profile.
    async fn apply_foreground(&self, app: ForegroundUpdate) {
        if self.orchestrator.lock().await.set_current_app(app) {
            self.inputs.dispatcher.cancel_all_buttons();
        }
    }

    /// While the ring is showing, the pointer is over the ring's own floating
    /// window, which classifies as `PointerTarget::Unavailable`. Publishing
    /// that context would rebuild the bindings without the per-app profile, so
    /// a ring bound only in that app's profile would hear its second trigger
    /// press as the button's global action and never close. The ring belongs
    /// to the app it was opened over; its window is not a profile change.
    fn pointer_is_over_the_ring(&self, target: openlogi_hook::PointerTarget) -> bool {
        target == openlogi_hook::PointerTarget::Unavailable && self.inputs.ring.is_showing()
    }

    /// An `Unavailable` surface is not always the ring: the pointer may have moved
    /// onto another floating window and stayed there, and without this the opening
    /// app's bindings would outlive the ring.
    async fn apply_held_pointer(&mut self) {
        if self.held_pointer.is_none() || self.inputs.ring.is_showing() {
            return;
        }
        if let Some(context) = self.held_pointer.take() {
            debug!("Actions Ring closed — applying the pointer context held while it showed");
            self.apply_pointer_context(context).await;
        }
    }

    async fn apply_pointer_context(&mut self, context: openlogi_hook::PointerContext) {
        // Anything newer supersedes what the ring held back.
        self.held_pointer = None;
        let current = context.target;
        if self.orchestrator.lock().await.set_pointer_context(context) {
            self.inputs
                .dispatcher
                .cancel_pointer_buttons_except(current);
        }
    }

    async fn begin_action_ring(&self, device_key: Option<&ConfigKey>) {
        // A second trigger press while the ring is showing closes it.
        if let Some(dismissed) = self.inputs.ring.dismiss_active() {
            self.ring_haptics.end_session(dismissed);
            return;
        }
        if let Some(session) = self
            .orchestrator
            .lock()
            .await
            .action_ring_session(device_key)
        {
            let haptic_route = session.haptic_route.clone();
            let invocation = self.inputs.ring.begin(session);
            // Re-arm the firmware haptic engine before the first buzz: power
            // transitions can clear it, after which plays are accepted
            // without feedback. This still precedes every hover, because the
            // overlay can only hover once it has observed the invocation.
            self.ring_haptics
                .begin_session(invocation.session_id, haptic_route);
        }
    }

    fn release_action_ring(&self) {
        match self.inputs.ring.release() {
            ActionRingRelease::Kept => {}
            ActionRingRelease::Cancelled { session_id } => {
                self.ring_haptics.end_session(session_id);
            }
            ActionRingRelease::Activated {
                session_id,
                activation,
            } => server::run_ring_activation(
                &self.inputs.dispatcher,
                &self.ring_haptics,
                session_id,
                activation,
            ),
        }
    }

    /// Published as one generation, so no observation can claim the hook is
    /// installed without the permission it requires.
    async fn apply_accessibility(&mut self, granted: bool) {
        if !granted || !self.capture_mouse_events {
            self.stop_hook();
            self.hook_retry.cancel();
        } else if self.hook.is_none() {
            let hook = self.start_hook();
            self.hook = self.hook_retry.after_install(hook, Instant::now());
        }
        self.publish_hook(granted).await;
    }

    /// macOS applies a late grant only to a process started after it, hence the
    /// relaunch.
    #[cfg_attr(
        not(target_os = "macos"),
        expect(
            clippy::unused_async,
            reason = "only the macOS relaunch awaits the handover"
        )
    )]
    async fn apply_input_monitoring(&mut self, state: InputMonitoring) {
        self.observable.set_input_monitoring_granted(state.held());
        #[cfg(target_os = "macos")]
        if state == InputMonitoring::NeedsRelaunch
            && crate::input_monitoring::schedule_relaunch_for_late_grant()
        {
            self.hand_over("Input Monitoring granted after launch")
                .await;
        }
    }

    fn start_hook(&self) -> Option<Hook> {
        if !self.capture_mouse_events {
            info!(
                "OS mouse hook disabled by app_settings.capture_mouse_events — \
                 button remapping is off"
            );
            return None;
        }
        info!("accessibility granted — installing OS mouse hook");
        hook::start(
            self.shared.hook_maps.clone(),
            self.shared.keyboard_bindings.clone(),
            self.inputs.dispatcher.clone(),
            self.inputs.scroll_input.clone(),
            Arc::clone(&self.event_monitor),
            self.shared.flow.input(),
        )
    }

    /// The hook stops first so no new edge can race the lifecycle cancellation.
    fn stop_hook(&mut self) {
        self.hook = None;
        self.inputs.dispatcher.cancel_hook_buttons();
        self.inputs.scroll_input.cancel_hooks();
    }

    async fn handle_shutdown_request(&mut self, request: ShutdownRequest) {
        match request {
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            ShutdownRequest::TrayQuit { core_guard } => {
                self.shut_down("tray quit", Some(core_guard)).await;
            }
            // Uninstalled while running — leave through the same door so the
            // event tap and firmware diversions go with us (#807, #1097).
            ShutdownRequest::Uninstalled => {
                self.shut_down("the app was uninstalled", None).await;
            }
            ShutdownRequest::Restart { path, retry } => {
                // A replacement ends pairing and the ring session as an exit
                // does, and the successor knows nothing of an enable this agent owes:
                // hand it back while inventory still publishes the channels.
                // No session arms until the agent stays, see
                // `restart_hidpp_watchers`.
                self.pairing.finish().await;
                self.ring_haptics.finish().await;
                // A flash write cut off by the drain would leave the mouse on
                // its factory profile: let the one in progress end first.
                self.shared.flash_writes.hold().await;
                self.hidpp_watchers
                    .begin_replacement(Replacement { path, retry });
            }
        }
    }

    /// Called only after the old fleet has acknowledged teardown.
    fn complete_replacement(&mut self, request: Replacement, stopped: StopOutcome) {
        if !stopped.is_stopped() {
            warn!(
                ?stopped,
                "HID++ teardown was unclean — refusing replacement and retrying"
            );
            self.restart_hidpp_watchers();
            let _ = request.retry.send(());
            return;
        }
        self.restart(request);
    }

    fn restart_hidpp_watchers(&mut self) {
        // The agent stays — at startup, or after a replacement that did not
        // happen — so pairing and ring sessions may start again, and flash
        // writes too.
        self.pairing.resume();
        self.ring_haptics.resume();
        self.shared.flash_writes.resume();
        self.hidpp_watchers =
            WatcherFleet::Running(startup::spawn_hidpp_watchers(&self.shared, &self.inputs));
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn restart(&mut self, Replacement { path, retry }: Replacement) {
        let error = crate::binary_watch::replace_process(&path);
        warn!(%error, path = %path.display(), "exec of the updated agent failed — restoring the current image and retrying");
        self.restart_hidpp_watchers();
        let _ = retry.send(());
    }

    #[cfg(target_os = "macos")]
    fn restart(&mut self, Replacement { path, retry }: Replacement) {
        if let Err(error) = crate::binary_watch::schedule(&path) {
            warn!(%error, "could not schedule updated agent relaunch — keeping the current image and retrying");
            self.restart_hidpp_watchers();
            let _ = retry.send(());
            return;
        }
        self.exit_after_replacement_teardown("binary update");
    }

    #[cfg(not(unix))]
    fn restart(&mut self, _request: Replacement) {
        self.exit_after_replacement_teardown("binary update");
    }

    /// Leave for good: nobody wants the agent until asked again, so the next
    /// start in this login is a GUI demand, never a respawn to re-arm.
    ///
    /// Hands `0x8071` RGB control back first, as G HUB and Solaar do on exit,
    /// while inventory still publishes the channels it needs. A handover or
    /// replacement keeps it: the successor repaints on arrival.
    async fn shut_down(
        &mut self,
        reason: &str,
        tray_guard: Option<tokio::sync::oneshot::Sender<()>>,
    ) -> ! {
        #[cfg(target_os = "macos")]
        armed_session::clear();
        // A pairing session holds every receiver, so it ends before anything
        // else needs a device.
        self.pairing.finish().await;
        self.shared.release_rgb_control().await;
        self.leave(reason, tray_guard).await
    }

    /// Leave for a successor that is already scheduled and must start armed:
    /// the armed-session record stays for it to find.
    #[cfg(target_os = "macos")]
    async fn hand_over(&mut self, reason: &str) -> ! {
        self.pairing.finish().await;
        self.leave(reason, None).await
    }

    /// Leaving ends the ring session whether or not a successor follows, and a
    /// successor knows nothing of the haptic enable that session may owe. The
    /// restore runs before the HID++ fleet drains, while inventory still publishes
    /// the channels it needs. A flash write in progress is waited for too.
    async fn leave(
        &mut self,
        reason: &str,
        tray_guard: Option<tokio::sync::oneshot::Sender<()>>,
    ) -> ! {
        // Flow holds receiver leases and device I/O, so it stops first.
        self.shared.flow.shutdown().await;
        self.ring_haptics.finish().await;
        if let Some(watch) = self.flash_profile_watch.take() {
            watch.abort();
        }
        // Before the channels close: a flash page rewrite cut short leaves
        // the mouse on its factory profile.
        self.shared.flash_writes.shutdown().await;
        std::mem::replace(&mut self.hidpp_watchers, WatcherFleet::Inactive)
            .stop_for_exit()
            .await;
        self.release_and_exit(reason, tray_guard)
    }

    /// End after [`Self::complete_replacement`] resolved firmware
    /// ownership, so a successor starts from native device state. A handover
    /// like `hand_over`: the successor finds the armed session.
    #[cfg(any(target_os = "macos", not(unix)))]
    fn exit_after_replacement_teardown(&mut self, reason: &str) -> ! {
        self.release_and_exit(reason, None)
    }

    fn release_and_exit(
        &mut self,
        reason: &str,
        tray_guard: Option<tokio::sync::oneshot::Sender<()>>,
    ) -> ! {
        shutdown::release_hook_and_exit(
            self.hook.take(),
            &mut self.inputs,
            std::mem::take(&mut self.virtual_keyboard),
            reason,
            tray_guard,
        )
    }
}

fn prompt_missing_accessibility(capture_mouse_events: bool) {
    // With the hook disabled the agent needs no Accessibility at all, so the
    // opt-out also silences that prompt.
    if capture_mouse_events && !Hook::has_accessibility() {
        Hook::prompt_accessibility();
    }
}

/// The agent (not the GUI) owns every HID++ device open, so it must be the
/// binary the user authorizes. A newly granted permission requires a process
/// relaunch before macOS lets the agent open HID devices.
#[cfg(target_os = "macos")]
async fn request_input_monitoring_and_schedule_relaunch() -> bool {
    // Without this, macOS never registers a decision at all:
    // `IOHIDDeviceOpen` is silently denied, the permission never appears in
    // System Settings for the user to grant, and no HID++ device is ever
    // discovered. Wait for the blocking consent dialog before starting the
    // inventory so it cannot cache the pre-grant access state.
    if !openlogi_hid::permissions::has_access() {
        let access_after_prompt = tokio::task::spawn_blocking(|| {
            openlogi_hid::permissions::request_access();
            openlogi_hid::permissions::has_access()
        })
        .await;
        match access_after_prompt {
            Ok(true) => return crate::binary_watch::schedule_after_input_monitoring_grant(),
            Ok(false) => {}
            Err(e) => {
                warn!(error = %e, "Input Monitoring permission request task failed");
            }
        }
    }
    false
}
