//! Startup construction: everything built *before* arming.
//!
//! [`bootstrap`] assembles the [`Core`] — pure construction plus the IPC
//! socket bind; the watcher fleets spawn later, at arming. The ladder itself
//! is `crate::lifecycle`.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use futures::stream::{self, Stream};

use openlogi_agent_core::action_ring::ActionRingManager;
use openlogi_agent_core::backlight_overlay::BacklightOverlayManager;
use openlogi_agent_core::event_monitor::EventMonitor;
use openlogi_agent_core::observable::ObservableState;
use openlogi_agent_core::orchestrator::{Orchestrator, SharedHandles};
use openlogi_agent_core::runtime::scroll::{ScrollInputHandle, ScrollRuntime};
use openlogi_agent_core::runtime::{ActionDispatcher, ActionRequest, ActionRuntime};
use openlogi_agent_core::watchers::shutdown::{StopOutcome, WatcherHandle};
use openlogi_agent_core::watchers::{self, gesture::GestureOutputs};
use openlogi_core::config::Config;
#[cfg(target_os = "macos")]
use openlogi_hook::Hook;
use tokio::sync::Mutex;
use tracing::warn;

use crate::live_keys::LiveKeyWatcher;
use crate::server::AgentServer;
use crate::{pairing, server};

pub(crate) struct Core {
    pub(crate) orchestrator: Arc<Mutex<Orchestrator>>,
    pub(crate) shared: SharedHandles,
    pub(crate) observable: Arc<ObservableState>,
    pub(crate) event_monitor: Arc<EventMonitor>,
    pub(crate) inputs: InputServices,
    pub(crate) live_keys: LiveKeyWatcher,
    pub(crate) backlight_overlay: BacklightOverlayManager,
    pub(crate) ring_haptics: server::RingHapticPlayer,
    pub(crate) pairing: Arc<pairing::PairingManager>,
    #[cfg(target_os = "macos")]
    pub(crate) server: AgentServer,
    /// The dormancy gate's demand channel. It buffers, so a declaration that lands
    /// before the gate listens is not lost.
    pub(crate) demand: tokio::sync::mpsc::UnboundedReceiver<openlogi_ipc::ClientKind>,
}

/// Everything here is safe before arming: no permission prompt, no device open,
/// no helper spawn. Binding ahead of the watchers and prompts lets a dormant
/// agent hear demand, and keeps a first-run consent dialog from blackholing the
/// GUI's connect.
pub(crate) async fn bootstrap(config: Config) -> Option<Core> {
    // The orchestrator is shared with the IPC server and mutated by the
    // select loop, so it lives behind an async mutex; locks are brief. The
    // hook facts are published by the select loop, which owns the hook.
    let observable = Arc::new(ObservableState::new(env!("CARGO_PKG_VERSION").to_string()));
    #[cfg(target_os = "macos")]
    seed_permission_facts(&observable);
    let orchestrator = Arc::new(Mutex::new(Orchestrator::new(
        config,
        Arc::clone(&observable),
    )));
    let shared = orchestrator.lock().await.shared();
    let inputs = InputServices::start(&shared)?;
    let backlight_overlay = BacklightOverlayManager::default();

    // The GUI's first poll starts the janitor that turns it back off.
    let event_monitor = Arc::new(EventMonitor::default());
    // Keypad keys that show a live value.
    let live_keys = LiveKeyWatcher::spawn(Arc::clone(&orchestrator));

    let pairing = Arc::new(pairing::PairingManager::new(
        shared.clone(),
        Arc::clone(&observable),
    ));

    let (server, demand) = spawn_ipc_server(
        Arc::clone(&orchestrator),
        &shared,
        Arc::clone(&observable),
        Arc::clone(&pairing),
        Arc::clone(&event_monitor),
        &inputs,
        backlight_overlay.clone(),
    );
    Some(Core {
        orchestrator,
        shared,
        observable,
        event_monitor,
        inputs,
        live_keys,
        backlight_overlay,
        ring_haptics: server.ring_haptics.clone(),
        pairing,
        #[cfg(target_os = "macos")]
        server,
        demand,
    })
}

fn spawn_ipc_server(
    orchestrator: Arc<Mutex<Orchestrator>>,
    shared: &SharedHandles,
    observable: Arc<ObservableState>,
    pairing: Arc<pairing::PairingManager>,
    event_monitor: Arc<EventMonitor>,
    inputs: &InputServices,
    backlight_overlay: BacklightOverlayManager,
) -> (
    AgentServer,
    tokio::sync::mpsc::UnboundedReceiver<openlogi_ipc::ClientKind>,
) {
    let (server, demand) = AgentServer::new(
        orchestrator,
        shared.clone(),
        observable,
        pairing,
        event_monitor,
        Arc::clone(&inputs.ring),
        inputs.dispatcher.clone(),
        backlight_overlay,
    );
    tokio::spawn(server::run(server.clone()));
    (server, demand)
}

/// Pure in-process workers that touch no device until an action is dispatched,
/// so [`bootstrap`] may start them.
pub(crate) struct InputServices {
    pub(crate) ring: Arc<ActionRingManager>,
    pub(crate) triggers: tokio::sync::mpsc::UnboundedReceiver<ActionRequest>,
    pub(crate) dispatcher: ActionDispatcher,
    action_runtime: ActionRuntime,
    pub(crate) scroll_input: ScrollInputHandle,
    scroll_runtime: ScrollRuntime,
}

impl InputServices {
    pub(crate) fn start(shared: &SharedHandles) -> Option<Self> {
        let ring = Arc::new(ActionRingManager::default());
        let (sender, triggers) = tokio::sync::mpsc::unbounded_channel();
        let action_runtime = match ActionRuntime::new(
            shared.dpi_cycle.clone(),
            shared.pointer_speeds(),
            shared.device_access(),
            sender,
        ) {
            Ok(runtime) => runtime,
            Err(e) => {
                warn!(error = %e, "could not start button lifecycle worker — agent exiting");
                return None;
            }
        };
        let scroll_runtime = match ScrollRuntime::spawn(Arc::clone(&shared.scroll_preferences)) {
            Ok(runtime) => runtime,
            Err(e) => {
                warn!(error = %e, "could not start smooth-scroll worker — agent exiting");
                return None;
            }
        };
        let dispatcher = action_runtime.dispatcher();
        let scroll_input = scroll_runtime.input();
        Some(Self {
            ring,
            triggers,
            dispatcher,
            action_runtime,
            scroll_input,
            scroll_runtime,
        })
    }

    pub(crate) fn shutdown(&mut self) {
        self.scroll_runtime.shutdown();
        self.action_runtime.shutdown();
    }
}

pub(crate) struct HidppWatcherHandles {
    gesture: WatcherHandle,
    host_switch: WatcherHandle,
    keyboard: WatcherHandle,
    key_display: WatcherHandle,
}

impl HidppWatcherHandles {
    /// The lifecycle retains this future and owns the terminal-exit deadline.
    pub(crate) async fn stop_and_wait(self) -> bool {
        let (gesture, host_switch, keyboard, key_display) = tokio::join!(
            self.gesture.stop_and_wait("gesture"),
            self.host_switch.stop_and_wait("host-switch"),
            self.keyboard.stop_and_wait("keyboard"),
            self.key_display.stop_and_wait("key-display"),
        );
        [gesture, host_switch, keyboard, key_display]
            .into_iter()
            .all(StopOutcome::is_stopped)
    }
}

/// None of these need Accessibility.
pub(crate) fn spawn_hidpp_watchers(
    shared: &SharedHandles,
    inputs: &InputServices,
) -> HidppWatcherHandles {
    let gesture = watchers::gesture::spawn(
        &shared.capture_plans,
        shared.device_access(),
        GestureOutputs::new(
            inputs.dispatcher.clone(),
            inputs.scroll_input.clone(),
            shared.hook_maps.clone(),
        ),
    );
    let host_switch = watchers::host_switch::spawn(
        &shared.host_switch_links,
        &shared.linked_host_switch,
        shared.channel_pool.clone(),
        shared.receiver_access.clone(),
        shared.channel_registry.clone(),
        shared.device_io.clone(),
    );
    let keyboard = watchers::keyboard::spawn(
        &shared.keyboard_specs,
        shared.keyboard_access(),
        inputs.dispatcher.clone(),
    );
    // Keypad LCD tiles go through the keyboard session's channel, like
    // Fn-lock: the keypad is the keyboard plane's device.
    let key_display =
        watchers::key_display::spawn(&shared.key_display_specs, shared.keyboard_access());
    HidppWatcherHandles {
        gesture,
        host_switch,
        keyboard,
        key_display,
    }
}

/// Everything the lifecycle's select loop listens to is low-frequency by
/// contract — that is what makes the unbounded channels safe. The input hot
/// path (hook → dispatcher → inject) never passes through it; do not route a
/// high-rate source here.
pub(crate) enum WatcherEvent {
    Inventory(watchers::inventory::InventoryEvent),
    Camera(bool),
    App(watchers::foreground_app::ForegroundUpdate),
    Pointer(openlogi_hook::PointerContext),
    Accessibility(bool),
    InputMonitoring(watchers::input_monitoring::InputMonitoring),
    SecureInput(openlogi_ipc::SecureInput),
    Light(watchers::light::LightEvent),
    /// Emitted once; the source then leaves the merge, so a dead watcher cannot
    /// busy-wake the loop.
    Lost(Watcher),
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Watcher {
    Inventory,
    Camera,
    App,
    Pointer,
    Accessibility,
    InputMonitoring,
    SecureInput,
    Light,
}

pub(crate) fn spawn_state_watchers(
    shared: &SharedHandles,
) -> (
    impl Stream<Item = WatcherEvent> + Unpin + use<>,
    watchers::inventory::InventoryRefresh,
) {
    fn tagged<T: Send + 'static>(
        rx: tokio::sync::mpsc::UnboundedReceiver<T>,
        source: Watcher,
        tag: impl Fn(T) -> WatcherEvent + Send + 'static,
    ) -> stream::BoxStream<'static, WatcherEvent> {
        stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        })
        .map(tag)
        .chain(stream::iter([WatcherEvent::Lost(source)]))
        .boxed()
    }
    /// The longest a privacy grant goes unread when macOS posts no
    /// notification for it. Every edit measured so far posts one, so this
    /// bounds a lost notification, not the status latency clients see.
    const GRANT_HEARTBEAT: Duration = Duration::from_secs(5);
    let inventory = watchers::inventory::spawn_with_hardware(
        shared.hardware(),
        shared.channel_registry.clone(),
    );
    shared.publish_inventory_refresh(inventory.refresh.clone());
    let (light_events, lights) = tokio::sync::mpsc::unbounded_channel();
    // The stream owns the light watcher's handle: dropping the stream drops
    // the handle, which stops the watcher. It only listens, so nothing on a
    // light needs restoring when it stops.
    let light_watcher =
        watchers::light::spawn(shared.hardware(), &shared.watched_lights, light_events);
    let mut pointer = watchers::pointer::spawn();
    // Publish capability even when an unsupported source has no worker and
    // closes immediately. The orchestrator starts unknown, never guessing.
    pointer.mark_changed();
    let streams = stream::select_all([
        tagged(
            inventory.events,
            Watcher::Inventory,
            WatcherEvent::Inventory,
        ),
        tagged(
            watchers::camera::spawn(Duration::from_secs(1)),
            Watcher::Camera,
            WatcherEvent::Camera,
        ),
        tagged(
            watchers::foreground_app::spawn(),
            Watcher::App,
            WatcherEvent::App,
        ),
        stream::unfold(pointer, |mut rx| async move {
            rx.changed().await.ok()?;
            let context = rx.borrow_and_update().clone();
            Some((WatcherEvent::Pointer(context), rx))
        })
        .chain(stream::iter([WatcherEvent::Lost(Watcher::Pointer)]))
        .boxed(),
        tagged(
            watchers::accessibility::spawn(GRANT_HEARTBEAT),
            Watcher::Accessibility,
            WatcherEvent::Accessibility,
        ),
        tagged(
            watchers::input_monitoring::spawn(
                GRANT_HEARTBEAT,
                std::cfg_select! {
                    target_os = "macos" => { crate::input_monitoring::fresh_grant }
                    _ => { || None }
                },
            ),
            Watcher::InputMonitoring,
            WatcherEvent::InputMonitoring,
        ),
        tagged(
            watchers::secure_input::spawn(watchers::secure_input::PERIOD),
            Watcher::SecureInput,
            WatcherEvent::SecureInput,
        ),
        stream::unfold((lights, light_watcher), |(mut rx, watcher)| async move {
            let event = rx.recv().await?;
            Some((WatcherEvent::Light(event), (rx, watcher)))
        })
        .chain(stream::iter([WatcherEvent::Lost(Watcher::Light)]))
        .boxed(),
    ]);
    (streams, inventory.refresh)
}

/// Non-prompting reads, so a client that connects before the watchers' first
/// tick doesn't see a default. No hook is installed this early — arming is what
/// may install one.
#[cfg(target_os = "macos")]
fn seed_permission_facts(observable: &ObservableState) {
    observable.set_accessibility_and_hook(Hook::has_accessibility(), false);
    observable.set_input_monitoring_granted(openlogi_hid::permissions::has_access());
}

#[cfg(test)]
mod tests {
    use super::*;
    use openlogi_core::config::ConfigRevision;
    use openlogi_ipc::{Agent, MicrophoneIndicatorObservation};
    use std::time::Duration;

    #[tokio::test(start_paused = true)]
    async fn indicator_observation_wakes_when_config_changes() {
        let observable = Arc::new(ObservableState::new("test".into()));
        let config = Config::default();
        let orchestrator = Arc::new(Mutex::new(Orchestrator::new(
            config.clone(),
            Arc::clone(&observable),
        )));
        let shared = orchestrator.lock().await.shared();
        let mut inputs = InputServices::start(&shared).expect("input services start");
        let pairing = Arc::new(pairing::PairingManager::new(
            shared.clone(),
            Arc::clone(&observable),
        ));
        let (server, _demand) = AgentServer::new(
            Arc::clone(&orchestrator),
            shared,
            Arc::clone(&observable),
            pairing,
            Arc::new(EventMonitor::default()),
            Arc::clone(&inputs.ring),
            inputs.dispatcher.clone(),
            BacklightOverlayManager::default(),
        );
        let pending = server.clone().microphone_indicator(
            tarpc::context::current(),
            MicrophoneIndicatorObservation::default(),
        );
        tokio::pin!(pending);
        assert!(
            futures::poll!(pending.as_mut()).is_pending(),
            "unchanged settings wait"
        );
        let mut changed = config;
        changed.app_settings.microphone_indicator_show_text = false;
        orchestrator.lock().await.reload_config(changed.clone());
        observable.set_config_revision(ConfigRevision::of("indicator settings changed"));
        let observed = tokio::time::timeout(Duration::from_millis(10), pending)
            .await
            .expect("config notification wakes the real server without the audio timeout");
        assert!(!observed.appearance.show_text);

        // A second save that lands before the next request must not wait either.
        changed.app_settings.microphone_indicator_show_text = true;
        orchestrator.lock().await.reload_config(changed);
        observable.set_config_revision(ConfigRevision::of("indicator settings changed again"));
        let latest = tokio::time::timeout(
            Duration::from_millis(10),
            server.microphone_indicator(tarpc::context::current(), observed),
        )
        .await
        .expect("an already-applied presentation change returns immediately");
        assert!(latest.appearance.show_text);
        inputs.shutdown();
    }
}
