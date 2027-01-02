use openlogi_camera::Camera;
use openlogi_core::device::DeviceInventory;
use openlogi_ipc::{AgentSnapshot, FlowStatus, ForegroundApps, InventoryHealth};

use super::events::StateEvents;
use super::{AgentLink, AppState, StateEvent};
use crate::services::assets::AssetResolver;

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

pub(super) struct AgentSession {
    link: AgentLink,
    refresh_on_ready: bool,
    foreground: ForegroundApps,
    pub(super) flow: FlowStatus,
    /// Kept until the pairing phase moves on or another command is sent.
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
            refresh_on_ready: false,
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
    /// Pairing UI, emitted GPUI events, device-read scheduling, and asset sync
    /// remain runtime effects owned by the caller.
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
        // Before the rebuild below, which files a record per microphone.
        let microphones = self.set_microphones(&snapshot.microphones);
        // A scanning agent serves an empty pre-enumeration list, which must not burn
        // the GUI's miss grace or replace the last known device set. The microphones
        // do not wait for HID: the audio stack finds them.
        let mut inventory = if inventory_ready {
            self.refresh_inventories(&snapshot.inventory, &snapshot.standalone, resolver, cameras)
        } else {
            self.refresh_microphone_records(resolver)
        };
        if inventory_ready {
            // Revisions belong to an agent lifetime. After reconnect, equal
            // counters cannot establish that a retained reading is still fresh.
            if self.agent.refresh_on_ready {
                self.agent.refresh_on_ready = false;
                let keys: Vec<_> = self
                    .devices
                    .records
                    .iter()
                    .map(super::DeviceRecord::device_key)
                    .collect();
                for key in keys {
                    self.revalidate_device_settings(&key);
                    self.pointer.reads.retry_failed(&key);
                    if matches!(self.disable_keys_reads.load(&key), super::Load::Failed(_)) {
                        self.disable_keys_reads.retry(&key);
                    }
                }
            }
            // An empty receiver still matters to Add Device even when the
            // merged paired-device list has not changed.
            if self.last_inventory() != snapshot.inventory {
                inventory = inventory.and(StateEvent::InventoryChanged);
            }
            self.store_inventory_snapshot(&snapshot.inventory);
        }

        let agent = self.set_agent_link(AgentLink::Ready(snapshot.status.clone()));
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
                .and(flow)
                .and(microphones),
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
    /// Capped so the buffer can't grow without bound while the monitor is open.
    #[cfg(all(target_os = "macos", debug_assertions))]
    fn push_monitor_events(&mut self, events: Vec<openlogi_ipc::MonitorEvent>) {
        const MAX: usize = 200;
        self.agent.monitor_events.extend(events);
        let overflow = self.agent.monitor_events.len().saturating_sub(MAX);
        self.agent.monitor_events.drain(..overflow);
    }
    /// Oldest first.
    #[cfg(all(target_os = "macos", debug_assertions))]
    #[must_use]
    pub fn monitor_events(&self) -> &std::collections::VecDeque<openlogi_ipc::MonitorEvent> {
        &self.agent.monitor_events
    }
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
    /// The agent owns the CGEventTap, so the system dialog must name and authorize
    /// the *agent* binary; prompting in the GUI process would grant the wrong
    /// binary and the hook would never install.
    pub fn request_accessibility_prompt(&self) {
        self.send_ipc(crate::services::ipc::RequestAccessibilityPrompt);
    }
    /// The agent connection state the render path branches on.
    #[must_use]
    pub fn agent_link(&self) -> &AgentLink {
        &self.agent.link
    }
    /// `None` in any non-[`AgentLink::Ready`] state, which readers like the
    /// Settings permission rows surface as "unknown", not "denied".
    #[must_use]
    pub fn agent_status(&self) -> Option<&openlogi_ipc::AgentStatus> {
        match &self.agent.link {
            AgentLink::Ready(status) => Some(status),
            _ => None,
        }
    }
    /// A link other than [`AgentLink::Ready`] has no live state to mark.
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
    /// Most observed snapshots leave the link as it was, and those must not refresh
    /// the window.
    pub fn set_agent_link(&mut self, link: AgentLink) -> StateEvents {
        if !matches!(link, AgentLink::Ready(_)) {
            self.agent.refresh_on_ready = true;
        }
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
