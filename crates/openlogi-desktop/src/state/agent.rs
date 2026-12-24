//! Agent connection status, snapshot projection, and debug monitor state.

use openlogi_camera::Camera;
use openlogi_core::device::DeviceInventory;
use openlogi_ipc::{AgentSnapshot, FlowStatus, ForegroundApps, InventoryHealth};

use super::events::StateEvents;
use super::{AgentLink, AppState, StateEvent};
use crate::services::assets::AssetResolver;

/// State transitions produced by applying one complete agent snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SnapshotChanges {
    pub(crate) inventory_ready: bool,
    pub(crate) events: StateEvents,
}

impl SnapshotChanges {
    pub(crate) fn inventory_changed(&self) -> bool {
        self.events.contains(&StateEvent::InventoryChanged)
    }
}

/// Agent-owned observations accepted by the GUI for this process session.
pub(super) struct AgentSession {
    link: AgentLink,
    foreground: ForegroundApps,
    /// Whether Flow runs and the link state of each configured peer.
    pub(super) flow: FlowStatus,
    /// Why the agent did not take the last Flow pairing command, until the
    /// pairing phase moves on or another command is sent.
    pub(super) flow_pairing_refusal: Option<super::FlowPairingRefusal>,
    last_ready_inventory: Vec<DeviceInventory>,
    #[cfg(all(target_os = "macos", debug_assertions))]
    monitor_events: std::collections::VecDeque<openlogi_ipc::MonitorEvent>,
    #[cfg(all(target_os = "macos", debug_assertions))]
    event_taps: Vec<openlogi_hook::EventTapInfo>,
}

impl Default for AgentSession {
    fn default() -> Self {
        Self {
            link: AgentLink::Connecting,
            foreground: ForegroundApps::default(),
            flow: FlowStatus::default(),
            flow_pairing_refusal: None,
            last_ready_inventory: Vec::new(),
            #[cfg(all(target_os = "macos", debug_assertions))]
            monitor_events: std::collections::VecDeque::new(),
            #[cfg(all(target_os = "macos", debug_assertions))]
            event_taps: Vec::new(),
        }
    }
}

impl AppState {
    /// Apply one complete agent snapshot through the desktop's production
    /// state projection, without requiring GPUI or an IPC connection.
    ///
    /// Pairing UI, emitted GPUI events, device-read scheduling, and asset sync
    /// remain runtime effects owned by the caller. This method owns only the
    /// durable snapshot-to-state merge shared by runtime delivery and tests.
    pub(crate) fn apply_agent_snapshot(
        &mut self,
        snapshot: &AgentSnapshot,
        resolver: &AssetResolver,
        cameras: &[Camera],
    ) -> SnapshotChanges {
        let inventory_ready = snapshot.status.inventory == InventoryHealth::Ready;
        // Before anything below saves: a save on top of a file another
        // writer changed would conflict with it.
        let config = self.adopt_saved_elsewhere(snapshot.config_revision);
        // Before the inventory merge, which reads the virtual gamepads the
        // status reports.
        let agent = self.set_agent_link(AgentLink::Ready(snapshot.status.clone()));
        // Merge only completed enumerations. A scanning agent serves an empty
        // pre-enumeration list, which must not burn the GUI's miss grace or
        // replace the last known device set.
        let mut inventory = if inventory_ready {
            self.refresh_inventories(&snapshot.inventory, &snapshot.standalone, resolver, cameras)
        } else {
            StateEvents::none()
        };
        if inventory_ready {
            // An empty receiver still matters to Add Device even when the
            // merged paired-device list has not changed.
            if self.last_inventory() != snapshot.inventory {
                inventory = inventory.and(StateEvent::InventoryChanged);
            }
            self.store_inventory_snapshot(&snapshot.inventory);
        }

        let camera = self.set_camera_active(snapshot.camera_active);
        let foreground = self.set_foreground(snapshot.foreground.clone());
        let lights = self.adopt_changes_on_lights(&snapshot.lights);
        let flow = self.set_flow_status(&snapshot.flow);

        SnapshotChanges {
            inventory_ready,
            events: config
                .and(inventory)
                .and(agent)
                .and(camera)
                .and(foreground)
                .and(lights)
                .and(flow),
        }
    }

    /// Fold one live-monitor poll into what the Diagnostics page renders: the
    /// refreshed event-tap snapshot, and whatever events arrived since the
    /// last poll.
    #[cfg(all(target_os = "macos", debug_assertions))]
    pub fn record_monitor_poll(
        &mut self,
        taps: Vec<openlogi_hook::EventTapInfo>,
        events: Vec<openlogi_ipc::MonitorEvent>,
    ) -> StateEvents {
        self.set_event_taps(taps);
        if !events.is_empty() {
            self.push_monitor_events(events);
        }
        StateEvent::DiagnosticsChanged.into()
    }
    /// Append a batch of live-monitor events, capping the retained history so the
    /// buffer can't grow without bound while the monitor is open.
    #[cfg(all(target_os = "macos", debug_assertions))]
    fn push_monitor_events(&mut self, events: Vec<openlogi_ipc::MonitorEvent>) {
        const MAX: usize = 200;
        self.agent.monitor_events.extend(events);
        let overflow = self.agent.monitor_events.len().saturating_sub(MAX);
        self.agent.monitor_events.drain(..overflow);
    }
    /// Recent live-monitor events, oldest first.
    #[cfg(all(target_os = "macos", debug_assertions))]
    #[must_use]
    pub fn monitor_events(&self) -> &std::collections::VecDeque<openlogi_ipc::MonitorEvent> {
        &self.agent.monitor_events
    }
    /// Replace the cached event-tap snapshot the Diagnostics page renders.
    /// Refreshed on the live-monitor poll tick; see [`Self::event_taps`].
    #[cfg(all(target_os = "macos", debug_assertions))]
    fn set_event_taps(&mut self, taps: Vec<openlogi_hook::EventTapInfo>) {
        self.agent.event_taps = taps;
    }
    /// The cached event-tap snapshot for the Diagnostics page.
    #[cfg(all(target_os = "macos", debug_assertions))]
    #[must_use]
    pub fn event_taps(&self) -> &[openlogi_hook::EventTapInfo] {
        &self.agent.event_taps
    }
    /// Ask the agent to fire the macOS Accessibility prompt. The agent owns the
    /// CGEventTap, so the system dialog must name and authorize the *agent*
    /// binary; prompting in the GUI process (as the pre-split build did) would
    /// grant the wrong binary and the hook would never install.
    pub fn request_accessibility_prompt(&self) {
        self.send_ipc(crate::services::ipc::RequestAccessibilityPrompt);
    }
    /// The mice whose virtual gamepad the agent last reported present, or
    /// `None` without a status from it.
    pub(super) fn present_virtual_gamepads(&self) -> Option<&[String]> {
        match &self.agent.link {
            AgentLink::Ready(status) | AgentLink::Reconnecting(status) => {
                Some(&status.virtual_gamepads)
            }
            AgentLink::Connecting | AgentLink::Unreachable { .. } | AgentLink::OutdatedGui => None,
        }
    }

    /// The agent connection state the render path branches on.
    #[must_use]
    pub fn agent_link(&self) -> &AgentLink {
        &self.agent.link
    }
    /// The latest agent status snapshot — `None` while not connected (any
    /// non-[`AgentLink::Ready`] state), which readers like the Settings
    /// permission rows surface as "unknown", not "denied".
    #[must_use]
    pub fn agent_status(&self) -> Option<&openlogi_ipc::AgentStatus> {
        match &self.agent.link {
            AgentLink::Ready(status) => Some(status),
            _ => None,
        }
    }
    /// The IPC client lost its connection to the agent. A window showing a
    /// live agent keeps its last status but marks it as reconnecting; any
    /// other link has no live state to mark.
    pub fn agent_link_lost(&mut self) -> StateEvents {
        match &self.agent.link {
            AgentLink::Ready(status) => {
                let status = status.clone();
                self.set_agent_link(AgentLink::Reconnecting(status))
            }
            _ => StateEvents::none(),
        }
    }
    /// Ask the IPC client to try the agent now — connecting, and launching it
    /// if needed — and show the attempt until a snapshot or a fresh
    /// unreachable verdict answers it.
    pub fn retry_agent_connection(&mut self) -> StateEvents {
        if !self.send_ipc(crate::services::ipc::RetryConnection) {
            return StateEvents::none();
        }
        self.set_agent_link(AgentLink::Unreachable { retrying: true })
    }
    /// Replace the link, reporting it only when it actually changed — most
    /// observed snapshots leave the link as it was, and those must not refresh
    /// the window.
    pub fn set_agent_link(&mut self, link: AgentLink) -> StateEvents {
        if self.agent.link == link {
            return StateEvents::none();
        }
        self.agent.link = link;
        StateEvent::AgentChanged.into()
    }

    /// Cache a completed inventory snapshot for diagnostics.
    pub fn store_inventory_snapshot(&mut self, inventory: &[DeviceInventory]) {
        self.agent.last_ready_inventory = inventory.to_vec();
    }

    /// The last completed inventory snapshot, used by diagnostics.
    #[must_use]
    pub fn last_inventory(&self) -> &[DeviceInventory] {
        &self.agent.last_ready_inventory
    }

    /// Adopt the agent's foreground application snapshot.
    pub fn set_foreground(&mut self, foreground: ForegroundApps) -> StateEvents {
        if self.agent.foreground == foreground {
            return StateEvents::none();
        }
        self.agent.foreground = foreground;
        StateEvent::ForegroundChanged.into()
    }

    pub(super) fn foreground(&self) -> &ForegroundApps {
        &self.agent.foreground
    }
}
