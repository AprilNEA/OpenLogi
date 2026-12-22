//! The agent's observable state: one cell holding everything the GUI can see.
//!
//! Every fact in [`AgentSnapshot`] already has an event source inside the
//! agent — the inventory watcher, the camera watcher, the accessibility
//! watcher, a config reload, the hook being installed or dropped. Those edges
//! used to stop at the process boundary: the IPC server recomposed its answer
//! from five orchestrator accessors plus a fresh `AXIsProcessTrusted()` call on
//! every request, so a reader could only learn *whether* anything had changed
//! by asking again. Holding the composed value here keeps the edges as well:
//! a write that changes nothing notifies nobody, so a reader can be told
//! *when* to look instead of resampling on a timer.
//!
//! The cell has more than one writer — [`Orchestrator`](crate::orchestrator::Orchestrator)
//! for the device and config facts, the agent binary for the hook ones — so it
//! is shared as an `Arc` and every setter takes `&self`.
//!
//! The overlay's notices ride beside the snapshot in a cell of their own,
//! [`NoticeBoard`]: a notice comes and goes without moving the GUI's
//! generation. The lock-key indicator has its own cell for the same reason,
//! [`LockKeyIndicator`].

use std::sync::{Mutex, MutexGuard, PoisonError};

use openlogi_core::app::ForegroundApp;
use openlogi_core::brand::is_openlogi_foreground_id;
use openlogi_core::config::ConfigRevision;
use openlogi_core::device::{DeviceInventory, StandaloneDevice};
use openlogi_core::microphone::Microphone;
use openlogi_hook::Hook;
use openlogi_ipc::{
    AgentSnapshot, AgentStatus, FlowEdgeOff, FlowPairingPhase, FlowPeerStatus, FlowStatus,
    ForegroundApps, Generation, InventoryHealth, OBSERVE_HOLD, Observation, ObservedLight,
    PROTOCOL_VERSION, PairingPhase, RECENT_APPS, SecureInput, VirtualKeyboardStatus,
};
use tokio::sync::watch;

use crate::lock_keys::LockKeyIndicator;
use crate::notices::NoticeBoard;

/// The agent's observable state, and the notification that it changed.
pub struct ObservableState {
    tx: watch::Sender<Observation>,
    /// What [`FlowStatus::edge_off`] is decided from besides the hook state
    /// in the snapshot. Each writer holds it across its write, so the
    /// published value always matches every fact it was decided from.
    flow_edge: Mutex<FlowEdge>,
    notices: NoticeBoard,
    lock_keys: LockKeyIndicator,
}

/// The facts besides the hook state that decide [`FlowStatus::edge_off`].
struct FlowEdge {
    /// The last Flow generation found no pointer in this session. Only a
    /// generation's own probe changes it, so one starting on Wayland does
    /// not show Ready before its probe fails again, and one whose X11
    /// display came back clears it.
    no_pointer: bool,
    /// `app_settings.capture_mouse_events` as the agent started with it.
    mouse_capture: bool,
}

impl FlowEdge {
    /// Without a pointer the hook does not matter: the motion it reports
    /// cannot be read back as a position.
    fn edge_off(&self, hook_installed: bool) -> Option<FlowEdgeOff> {
        if self.no_pointer {
            Some(FlowEdgeOff::NoPointer)
        } else if hook_installed {
            None
        } else if self.mouse_capture {
            Some(FlowEdgeOff::NoMouseHook)
        } else {
            Some(FlowEdgeOff::MouseCaptureOff)
        }
    }
}

impl ObservableState {
    /// Seed the cell for a starting agent: nothing enumerated yet, no hook, and
    /// the Accessibility trust this process currently holds.
    ///
    /// `agent_version` comes from the binary because only the binary knows
    /// which version is serving. `launch_at_login` starts `false` and is
    /// republished by [`Orchestrator::new`](crate::orchestrator::Orchestrator::new)
    /// from the loaded config, which runs before the IPC socket is bound — no
    /// reader can observe the placeholder.
    #[must_use]
    pub fn new(agent_version: String) -> Self {
        let flow_edge = FlowEdge {
            no_pointer: false,
            mouse_capture: true,
        };
        // Generation 1, not 0: 0 is the client sentinel for "I have seen
        // nothing", so a first `observe(0)` must differ from whatever is here.
        let (tx, _) = watch::channel(Observation {
            generation: 1,
            snapshot: AgentSnapshot {
                status: AgentStatus {
                    accessibility_granted: Hook::has_accessibility(),
                    hook_installed: false,
                    launch_at_login: false,
                    inventory: InventoryHealth::Scanning,
                    protocol_version: PROTOCOL_VERSION,
                    agent_version,
                    input_monitoring_granted: openlogi_hid::permissions::has_access(),
                    hid_open_failures: false,
                    secure_input: SecureInput::Off,
                    // macOS has no device until the agent arms.
                    virtual_keyboard: if cfg!(target_os = "macos") {
                        VirtualKeyboardStatus::Unavailable
                    } else {
                        VirtualKeyboardStatus::Unsupported
                    },
                },
                inventory: Vec::new(),
                standalone: Vec::new(),
                camera_active: false,
                pairing: None,
                foreground: ForegroundApps::default(),
                lights: Vec::new(),
                flow: FlowStatus {
                    edge_off: flow_edge.edge_off(false),
                    ..FlowStatus::default()
                },
                config_revision: ConfigRevision::default(),
                microphones: Vec::new(),
            },
        });
        Self {
            tx,
            flow_edge: Mutex::new(flow_edge),
            notices: NoticeBoard::default(),
            lock_keys: LockKeyIndicator::default(),
        }
    }

    /// The notices the overlay shows.
    #[must_use]
    pub fn notices(&self) -> &NoticeBoard {
        &self.notices
    }

    /// The lock-key indicator the overlay shows.
    #[must_use]
    pub fn lock_keys(&self) -> &LockKeyIndicator {
        &self.lock_keys
    }

    /// Clone the whole current state.
    #[must_use]
    pub fn snapshot(&self) -> AgentSnapshot {
        self.tx.borrow().snapshot.clone()
    }

    /// Read part of the current state without cloning the rest. The closure
    /// runs under the cell's read lock, so it must not block or await.
    pub fn read<R>(&self, read: impl FnOnce(&AgentSnapshot) -> R) -> R {
        let state = self.tx.borrow();
        read(&state.snapshot)
    }

    /// Observe changes. The receiver starts out seeing the current value as
    /// already delivered, and is notified only when a write actually changes
    /// something.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<Observation> {
        self.tx.subscribe()
    }

    /// Serve one [`Agent::observe`](openlogi_ipc::Agent::observe): wait until
    /// the state differs from `since`, then answer with all of it. With nothing
    /// to report the hold elapses and the caller gets the unchanged state, which
    /// is how it learns the agent is still alive.
    pub async fn observe(&self, since: Generation) -> Observation {
        let mut rx = self.tx.subscribe();
        let changed = rx.wait_for(|state| state.generation != since);
        match tokio::time::timeout(OBSERVE_HOLD, changed).await {
            Ok(Ok(state)) => state.clone(),
            // The hold elapsed, or every sender is gone (the agent is shutting
            // down). Answer with what we have; the caller compares generations.
            Ok(Err(_)) | Err(_) => self.tx.borrow().clone(),
        }
    }

    /// Apply `change`, and stamp the next generation if it reported a real
    /// difference. A change that reports `false` notifies nobody — that is what
    /// lets a reader block on this cell instead of resampling it.
    fn update(&self, change: impl FnOnce(&mut AgentSnapshot) -> bool) {
        self.tx.send_if_modified(|state| {
            if !change(&mut state.snapshot) {
                return false;
            }
            state.generation += 1;
            true
        });
    }

    /// Publish where enumeration stands together with the device set it
    /// produced — and whether that pass failed to open HID++ nodes — so none
    /// of the three can be read from different generations.
    ///
    /// Reconciliations often carry the same devices as the last one; those
    /// notify nobody.
    pub fn set_inventory(
        &self,
        health: InventoryHealth,
        inventories: &[DeviceInventory],
        standalone: &[StandaloneDevice],
        hid_open_failures: bool,
    ) {
        self.update(|snapshot| {
            if snapshot.status.inventory == health
                && snapshot.inventory == inventories
                && snapshot.standalone == standalone
                && snapshot.status.hid_open_failures == hid_open_failures
            {
                return false;
            }
            snapshot.status.inventory = health;
            snapshot.inventory = inventories.to_vec();
            snapshot.standalone = standalone.to_vec();
            snapshot.status.hid_open_failures = hid_open_failures;
            true
        });
    }

    /// Publish the latest aggregate camera-use sample.
    pub fn set_camera_active(&self, active: bool) {
        self.update(|snapshot| {
            if snapshot.camera_active == active {
                return false;
            }
            snapshot.camera_active = active;
            true
        });
    }

    /// Publish what the online standalone lights read back, and what was
    /// changed on them. The same lights read the same way notify nobody.
    pub fn set_lights(&self, lights: Vec<ObservedLight>) {
        self.update(|snapshot| {
            if snapshot.lights == lights {
                return false;
            }
            snapshot.lights = lights;
            true
        });
    }

    /// Publish whether Flow is enabled and each configured peer's link state,
    /// leaving the pairing session alone. The same state twice notifies
    /// nobody.
    pub fn set_flow_peers(&self, enabled: bool, peers: Vec<FlowPeerStatus>) {
        self.update(|snapshot| {
            if snapshot.flow.enabled == enabled && snapshot.flow.peers == peers {
                return false;
            }
            snapshot.flow.enabled = enabled;
            snapshot.flow.peers = peers;
            true
        });
    }

    /// Publish where Flow pairing stands, or `None` while it is closed.
    pub fn set_flow_pairing(&self, pairing: Option<FlowPairingPhase>) {
        self.update(|snapshot| {
            if snapshot.flow.pairing == pairing {
                return false;
            }
            snapshot.flow.pairing = pairing;
            true
        });
    }

    /// Publish the revision of the `config.toml` the agent just loaded. A
    /// reload of the same file notifies nobody.
    pub fn set_config_revision(&self, revision: ConfigRevision) {
        self.update(|snapshot| {
            if snapshot.config_revision == revision {
                return false;
            }
            snapshot.config_revision = revision;
            true
        });
    }

    /// Publish the microphones and what their controls read, as the
    /// microphone watcher last found them.
    pub fn set_microphones(&self, microphones: Vec<Microphone>) {
        self.update(|snapshot| {
            if snapshot.microphones == microphones {
                return false;
            }
            snapshot.microphones = microphones;
            true
        });
    }

    /// Publish what one microphone read back after a write, so a client sees
    /// the result before the watcher's next read. A microphone the snapshot
    /// does not list (it was unplugged meanwhile) is left out.
    pub fn set_microphone(&self, microphone: Microphone) {
        self.update(|snapshot| {
            let Some(listed) = snapshot
                .microphones
                .iter_mut()
                .find(|listed| listed.id == microphone.id)
            else {
                return false;
            };
            if *listed == microphone {
                return false;
            }
            *listed = microphone;
            true
        });
    }

    /// Publish the autostart state the current config asks for.
    pub fn set_launch_at_login(&self, enabled: bool) {
        self.update(|snapshot| {
            if snapshot.status.launch_at_login == enabled {
                return false;
            }
            snapshot.status.launch_at_login = enabled;
            true
        });
    }

    /// Publish an Accessibility trust change (as observed by
    /// [`watchers::accessibility`](crate::watchers::accessibility)) together
    /// with the hook state it produced. One generation on purpose: published
    /// separately, a revoke would briefly serve a state claiming the hook is
    /// installed without the permission it requires.
    ///
    /// Whether Flow can switch at a screen edge follows the hook in the same
    /// generation.
    pub fn set_accessibility_and_hook(&self, granted: bool, hook_installed: bool) {
        let edge = self.flow_edge();
        self.update(|snapshot| {
            let edge_off = edge.edge_off(hook_installed);
            if snapshot.status.accessibility_granted == granted
                && snapshot.status.hook_installed == hook_installed
                && snapshot.flow.edge_off == edge_off
            {
                return false;
            }
            snapshot.status.accessibility_granted = granted;
            snapshot.status.hook_installed = hook_installed;
            snapshot.flow.edge_off = edge_off;
            true
        });
    }

    /// Record `app_settings.capture_mouse_events` as the agent started with
    /// it, which tells a hook switched off apart from one that is missing.
    pub fn set_mouse_capture(&self, capture: bool) {
        let mut edge = self.flow_edge();
        edge.mouse_capture = capture;
        self.publish_flow_edge(&edge);
    }

    /// Record whether a Flow generation's pointer thread opened this
    /// session's pointer. Without one, moving the pointer off an edge cannot
    /// switch from this computer.
    pub fn set_flow_pointer(&self, found: bool) {
        let mut edge = self.flow_edge();
        edge.no_pointer = !found;
        self.publish_flow_edge(&edge);
    }

    fn flow_edge(&self) -> MutexGuard<'_, FlowEdge> {
        self.flow_edge
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn publish_flow_edge(&self, edge: &FlowEdge) {
        self.update(|snapshot| {
            let edge_off = edge.edge_off(snapshot.status.hook_installed);
            if snapshot.flow.edge_off == edge_off {
                return false;
            }
            snapshot.flow.edge_off = edge_off;
            true
        });
    }

    /// Publish an Input Monitoring trust change, as observed by
    /// [`watchers::input_monitoring`](crate::watchers::input_monitoring).
    pub fn set_input_monitoring_granted(&self, granted: bool) {
        self.update(|snapshot| {
            if snapshot.status.input_monitoring_granted == granted {
                return false;
            }
            snapshot.status.input_monitoring_granted = granted;
            true
        });
    }

    /// Publish a Secure Event Input change, as observed by
    /// [`watchers::secure_input`](crate::watchers::secure_input).
    pub fn set_secure_input(&self, secure_input: SecureInput) {
        self.update(|snapshot| {
            if snapshot.status.secure_input == secure_input {
                return false;
            }
            snapshot.status.secure_input = secure_input;
            true
        });
    }

    /// Publish whether synthesized keys type on the virtual HID keyboard.
    pub fn set_virtual_keyboard(&self, status: VirtualKeyboardStatus) {
        self.update(|snapshot| {
            if snapshot.status.virtual_keyboard == status {
                return false;
            }
            snapshot.status.virtual_keyboard = status;
            true
        });
    }

    /// Publish where the pairing session stands, or `None` for no session.
    ///
    /// The value is a projection, not state of its own: the agent's pairing
    /// session owner publishes it after every transition, under its own lock,
    /// and decides how long a terminal result stays.
    pub fn set_pairing(&self, phase: Option<PairingPhase>) {
        self.update(|snapshot| {
            if snapshot.pairing == phase {
                return false;
            }
            snapshot.pairing = phase;
            true
        });
    }

    /// Publish which application is frontmost, as observed by
    /// [`watchers::foreground_app`](crate::watchers::foreground_app).
    ///
    /// `current` mirrors the matcher exactly, OpenLogi's own processes
    /// included; the recent list filters them out, because a per-app profile
    /// for OpenLogi is never what a user means. The list grows only here, so a
    /// client that reconnects mid-session inherits whatever the agent has seen
    /// since it started rather than an empty picker.
    pub fn set_foreground(&self, app: Option<ForegroundApp>) {
        self.update(|snapshot| {
            if snapshot.foreground.current == app {
                return false;
            }
            if let Some(app) = &app
                && !is_openlogi_foreground_id(&app.id)
            {
                let recent = &mut snapshot.foreground.recent;
                recent.retain(|seen| seen.id != app.id);
                recent.insert(0, app.clone());
                recent.truncate(RECENT_APPS);
            }
            snapshot.foreground.current = app;
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use super::ObservableState;
    use openlogi_core::app::ForegroundApp;
    use openlogi_core::brand::APP_ID;
    use openlogi_core::device::{DeviceInventory, DeviceKind, PairedDevice, ReceiverInfo};
    use openlogi_hid::DIRECT_DEVICE_INDEX;
    use openlogi_ipc::{FlowEdgeOff, InventoryHealth, RECENT_APPS, VirtualKeyboardStatus};
    use std::sync::Arc;
    use std::time::Duration;

    fn state() -> ObservableState {
        ObservableState::new("test".to_string())
    }

    /// One directly attached mouse, `online` being the only thing a caller varies.
    fn inventory(online: bool) -> DeviceInventory {
        DeviceInventory {
            receiver: ReceiverInfo {
                name: "MX Master 3S".to_string(),
                vendor_id: 0x046d,
                product_id: 0xb023,
                unique_id: None,
            },
            paired: vec![PairedDevice {
                slot: DIRECT_DEVICE_INDEX,
                codename: Some("MX Master 3S".to_string()),
                wpid: None,
                kind: DeviceKind::Mouse,
                online,
                battery: None,
                model_info: None,
                capabilities: None,
                settings_revision: 0,
                hidpp10: false,
            }],
        }
    }

    /// Drive the watcher's edge for one application id.
    fn front(state: &ObservableState, id: &str) {
        state.set_foreground(Some(ForegroundApp::unnamed(id.to_string())));
    }

    /// Identifiers of the recent list, newest first.
    fn recent(state: &ObservableState) -> Vec<String> {
        state
            .snapshot()
            .foreground
            .recent
            .into_iter()
            .map(|app| app.id)
            .collect()
    }

    /// A control put back by hand after a write reads as it did in the poll
    /// before the write. That poll is not news, but it still replaces the
    /// read-back.
    #[test]
    fn a_poll_equal_to_the_last_one_replaces_the_read_back_between_them() {
        use openlogi_core::microphone::{Microphone, MicrophoneControls};

        let yeti = |muted| Microphone {
            id: "yeti".into(),
            vendor_id: 0x046d,
            product_id: 0x0ab7,
            name: "Yeti".into(),
            registry_model_id: Some("0ab7".into()),
            controls: MicrophoneControls {
                muted: Some(muted),
                ..MicrophoneControls::default()
            },
        };
        let state = state();
        state.set_microphones(vec![yeti(true)]);
        state.set_microphone(yeti(false));
        assert_eq!(state.snapshot().microphones, vec![yeti(false)]);

        state.set_microphones(vec![yeti(true)]);
        assert_eq!(state.snapshot().microphones, vec![yeti(true)]);
    }

    #[test]
    fn revisiting_an_app_moves_it_to_the_front_instead_of_repeating_it() {
        let state = state();
        front(&state, "com.apple.Safari");
        front(&state, "com.microsoft.VSCode");
        front(&state, "com.apple.Safari");

        assert_eq!(recent(&state), ["com.apple.Safari", "com.microsoft.VSCode"]);
    }

    #[test]
    fn our_own_windows_never_become_a_profile_target() {
        let state = state();
        front(&state, "com.apple.Safari");
        // The user clicked over to OpenLogi to edit Safari's profile: the
        // matcher must see the switch, but the picker must still offer Safari.
        front(&state, APP_ID);

        assert_eq!(
            state.snapshot().foreground.current.map(|app| app.id),
            Some(APP_ID.to_string()),
            "current mirrors the matcher, unfiltered"
        );
        assert_eq!(recent(&state), ["com.apple.Safari"]);
    }

    #[test]
    fn the_recent_list_is_capped() {
        let state = state();
        for n in 0..RECENT_APPS + 5 {
            front(&state, &format!("app.{n}"));
        }
        let recent = recent(&state);
        assert_eq!(recent.len(), RECENT_APPS);
        assert_eq!(
            recent[0],
            format!("app.{}", RECENT_APPS + 4),
            "newest first"
        );
    }

    #[test]
    fn a_renamed_app_is_still_news_but_does_not_duplicate_the_entry() {
        let state = state();
        front(&state, "com.example.App");
        let mut rx = state.subscribe();
        rx.mark_unchanged();

        state.set_foreground(Some(ForegroundApp {
            id: "com.example.App".to_string(),
            display_name: "Renamed".to_string(),
        }));

        assert!(
            rx.has_changed().unwrap(),
            "the name a client renders changed"
        );
        assert_eq!(recent(&state), ["com.example.App"]);
    }

    #[test]
    fn a_repeated_enumeration_notifies_nobody() {
        let state = state();
        let mut rx = state.subscribe();

        state.set_inventory(InventoryHealth::Ready, &[inventory(true)], &[], false);
        assert!(rx.has_changed().unwrap(), "the first enumeration is news");
        rx.mark_unchanged();

        // What the inventory watcher does every couple of seconds on a steady desk.
        state.set_inventory(InventoryHealth::Ready, &[inventory(true)], &[], false);
        assert!(
            !rx.has_changed().unwrap(),
            "an identical enumeration must not wake a reader"
        );
    }

    #[test]
    fn a_device_waking_inside_an_otherwise_identical_set_is_news() {
        let state = state();
        let mut rx = state.subscribe();
        state.set_inventory(InventoryHealth::Ready, &[inventory(false)], &[], false);
        rx.mark_unchanged();

        state.set_inventory(InventoryHealth::Ready, &[inventory(true)], &[], false);
        assert!(rx.has_changed().unwrap());
    }

    #[test]
    fn a_completed_scan_that_found_nothing_moves_health_alone() {
        let state = state();
        let rx = state.subscribe();

        // "Checked, no devices" differs from "not checked yet" only in health —
        // the distinction the GUI's empty state reads.
        state.set_inventory(InventoryHealth::Ready, &[], &[], false);
        assert!(rx.has_changed().unwrap());
        let snapshot = state.snapshot();
        assert_eq!(snapshot.status.inventory, InventoryHealth::Ready);
        assert!(snapshot.inventory.is_empty());
    }

    #[test]
    fn a_hook_write_leaves_the_device_facts_alone() {
        let state = state();
        state.set_inventory(InventoryHealth::Ready, &[inventory(true)], &[], false);

        state.set_accessibility_and_hook(true, true);

        let snapshot = state.snapshot();
        assert!(snapshot.status.hook_installed);
        assert!(snapshot.status.accessibility_granted);
        assert_eq!(snapshot.inventory.len(), 1);
        assert_eq!(snapshot.status.inventory, InventoryHealth::Ready);
    }

    /// Edge switching needs both the pointer and the hook, and the snapshot
    /// names the one the user can act on.
    #[test]
    fn flow_edge_off_names_what_stops_edge_switching() {
        let state = state();
        let edge_off = || state.snapshot().flow.edge_off;

        state.set_mouse_capture(false);
        assert_eq!(edge_off(), Some(FlowEdgeOff::MouseCaptureOff));
        state.set_mouse_capture(true);
        assert_eq!(edge_off(), Some(FlowEdgeOff::NoMouseHook));
        state.set_accessibility_and_hook(true, true);
        assert_eq!(edge_off(), None);
        state.set_flow_pointer(false);
        assert_eq!(edge_off(), Some(FlowEdgeOff::NoPointer));
        state.set_accessibility_and_hook(false, false);
        assert_eq!(edge_off(), Some(FlowEdgeOff::NoPointer));
        // A later generation whose display came back clears the reason.
        state.set_accessibility_and_hook(true, true);
        state.set_flow_pointer(true);
        assert_eq!(edge_off(), None);
    }

    #[test]
    fn a_revoke_retires_the_hook_in_the_same_generation() {
        let state = state();
        state.set_accessibility_and_hook(true, true);
        let before = state.subscribe().borrow().generation;

        state.set_accessibility_and_hook(false, false);

        let after = state.subscribe().borrow().generation;
        assert_eq!(
            after,
            before + 1,
            "no intermediate generation may claim the hook without its permission"
        );
    }

    #[test]
    fn only_a_virtual_keyboard_change_moves_the_generation() {
        let state = state();
        state.set_virtual_keyboard(VirtualKeyboardStatus::Active);
        let before = state.subscribe().borrow().generation;

        state.set_virtual_keyboard(VirtualKeyboardStatus::Active);
        assert_eq!(state.subscribe().borrow().generation, before);

        state.set_virtual_keyboard(VirtualKeyboardStatus::Unavailable);
        assert_eq!(state.subscribe().borrow().generation, before + 1);
        assert_eq!(
            state.snapshot().status.virtual_keyboard,
            VirtualKeyboardStatus::Unavailable
        );
    }

    #[tokio::test]
    async fn a_client_that_has_seen_nothing_gets_the_current_state_at_once() {
        let state = state();
        let observed = state.observe(0).await;
        assert_eq!(observed.generation, 1, "the cell starts past the sentinel");
        assert_eq!(
            observed.snapshot.status.inventory,
            InventoryHealth::Scanning
        );
    }

    #[tokio::test]
    async fn a_stale_generation_gets_the_current_state_at_once() {
        let state = state();
        state.set_inventory(InventoryHealth::Ready, &[inventory(true)], &[], false);

        let observed = state.observe(1).await;
        assert_eq!(observed.generation, 2);
        assert_eq!(observed.snapshot.inventory.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn an_up_to_date_client_is_woken_by_the_next_change() {
        let state = Arc::new(state());
        let writer = Arc::clone(&state);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            writer.set_accessibility_and_hook(true, true);
        });

        let observed = state.observe(1).await;
        assert_eq!(observed.generation, 2);
        assert!(observed.snapshot.status.hook_installed);
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_to_report_answers_with_the_unchanged_state() {
        let state = state();
        // Up to date and nobody writes: the hold elapses and the caller learns
        // the agent is alive without learning anything new.
        let observed = state.observe(1).await;
        assert_eq!(observed.generation, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_write_does_not_end_the_hold() {
        let state = Arc::new(state());
        state.set_accessibility_and_hook(true, true);
        let writer = Arc::clone(&state);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            // Same values: this must not be mistaken for news.
            writer.set_accessibility_and_hook(true, true);
        });

        let observed = state.observe(2).await;
        assert_eq!(observed.generation, 2, "the hold ran out, nothing changed");
    }

    #[test]
    fn an_unchanged_flag_notifies_nobody() {
        let state = state();
        state.set_accessibility_and_hook(true, true);
        let rx = state.subscribe();

        state.set_accessibility_and_hook(true, true);
        assert!(!rx.has_changed().unwrap());

        state.set_accessibility_and_hook(true, false);
        assert!(rx.has_changed().unwrap());
    }
}
