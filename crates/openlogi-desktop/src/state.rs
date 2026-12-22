//! App-wide UI state owned by a GPUI entity.
//!
//! Anything that more than one view needs to read (current device, currently
//! armed button, the DPI value the panel and the dot-preview share) lives
//! here. Per-component scratch state (hover index) stays
//! in the owning entity.
//!
//! [`AppState::new`] resolves every paired device's asset + DPI target up
//! front so views can switch instantly when the active device changes — no
//! synchronous I/O during the device switch.
//!
//! A mutator's prefix says where the change goes: `commit_*` persists it to
//! `config.toml` (and tells the agent or the device when they care), `set_*`
//! changes this process's memory and nothing else.

use std::collections::BTreeMap;

use gpui::{App, Context, Entity, Global};
use openlogi_core::app::{AppAliases, ForegroundApp, profile_applies_to};
use openlogi_core::binding::GamingLayout;
use openlogi_core::config::Config;
use openlogi_core::device::{DeviceInventory, StandaloneDevice};
use openlogi_core::hid::{
    DeviceLightingInfo, Dpi, EqualizerState, FirmwareEntry, LightingPowerConfig, SmartShiftStatus,
};
use tokio::sync::mpsc;
use tracing::warn;

pub use backlight::DurationSteps;
pub use config::ConfigPersistence;
pub(crate) use device_key::DeviceKey;
pub(crate) use device_session::ObservedConnection;
pub use devices::DeviceRecord;
/// For test fixtures that build a record by hand.
#[cfg(test)]
pub(crate) use devices::{Link, Presence};
pub(crate) use easy_switch::HostRenameRefusal;
pub(crate) use events::{RemovalOrigin, StateEvent, StateEvents};
pub(crate) use flow::{
    FlowDeviceRow, FlowHealth, FlowHost, FlowIssue, FlowPairingRefusal, FlowReadiness,
};
pub(crate) use gaming_keys::GamingKeys;
pub use light::LightCommandStatus;
pub use lighting::{LightingSyncDevice, LightingSyncStatus, LightingSyncSummary};
pub(crate) use load::Load;
pub use load::{
    BacklightLoad, DisableKeysLoad, DpiLoad, EasySwitchLoad, FnLockLoad, ForceSensingLoad,
    OnboardLoad, PointerSpeedLoad, ReportRateLoad, SidetoneLoad, SmartShiftLoad,
};
pub(crate) use receivers::{ReceiverSlot, ReceiverSlots, SlotOccupant};

/// Result of confirming a SmartShift write by reading the value back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmartShiftWriteStatus {
    /// The optimistic value is visible while the confirming read runs.
    Applying {
        /// Value written optimistically.
        expected: SmartShiftStatus,
        /// Identity used to reject replies from older writes.
        write_id: u64,
    },
    /// The device returned the value that was written.
    Confirmed,
    /// The confirming read failed, closed, or returned a different value.
    Failed,
}

use agent::AgentSession;
use bindings::BindingState;
use device_store::DeviceStore;
pub(crate) use devices::camera_model_info;
pub(crate) use disable_keys::{DisableKeysError, DisableKeysPersistenceStatus};
use light::LightSession;
use pointer::PointerState;

use crate::services::assets::AssetResolver;
use crate::services::device_reads::DeviceReads;
pub(crate) use crate::services::disable_keys_reads::ConfigReconciliation;
use crate::services::disable_keys_reads::DisableKeysReads;
use crate::state::config::ConfigState;
use crate::state::devices::{build_device_list, pick_initial_device};

mod action_ring;
mod agent;
mod backlight;
mod bindings;
pub use bindings::BindingLayer;
mod camera;
mod config;
mod device_extras;
mod device_key;
mod device_session;
mod device_store;
mod devices;
mod disable_keys;
mod dpi;
mod easy_switch;
mod events;
mod flow;
mod fn_lock;
mod force_sensing;
mod gaming_keys;
mod host_switch;
mod inventory;
mod light;
mod lighting;
mod load;
mod onboard;
mod os_layout;
mod pointer;
mod pointer_speed;
mod receivers;
mod reconciliation;
mod report_rate;
mod scroll;
mod settings;
mod sidetone;
mod smartshift;

#[cfg(test)]
pub(crate) mod tests;

/// Default DPI value applied to a fresh AppState. Matches a common Logitech
/// mid-range mouse and keeps the dot-preview visually obvious from frame one.
pub const DEFAULT_DPI: Dpi = Dpi::new(1600);

/// Everything a fresh [`AppState`] is built from.
pub struct Sources<'a> {
    /// The configuration as loaded.
    pub config: Config,
    /// The receivers and paired devices the agent has enumerated so far.
    pub inventories: &'a [DeviceInventory],
    /// The standalone raw-HID devices the agent has recognized so far.
    pub standalone: &'a [StandaloneDevice],
    /// Resolves each device's art.
    pub resolver: &'a AssetResolver,
    /// The webcams this process enumerated itself; they never come over IPC.
    pub cameras: &'a [openlogi_camera::Camera],
    /// Where changes to `config` may be written.
    pub persistence: ConfigPersistence,
    /// Sender to the IPC client thread.
    pub ipc_commands: mpsc::UnboundedSender<crate::services::ipc::Command>,
}

#[cfg(test)]
impl<'a> Sources<'a> {
    /// No devices and nothing written to disk: where most state tests start.
    pub(crate) fn in_memory(
        config: Config,
        resolver: &'a AssetResolver,
        ipc_commands: mpsc::UnboundedSender<crate::services::ipc::Command>,
    ) -> Self {
        Self {
            config,
            inventories: &[],
            standalone: &[],
            resolver,
            cameras: &[],
            persistence: ConfigPersistence::MemoryOnly,
            ipc_commands,
        }
    }
}

struct GlobalAppState(Entity<AppState>);

impl Global for GlobalAppState {}

/// The GUI's view of the agent connection: the latest status snapshot, or the
/// reason there isn't one. One value instead of per-fact mirror fields
/// (granted / scanning / …) so a future writer can't update half of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentLink {
    /// No snapshot yet — the window just opened, or the agent is still
    /// starting. Render a neutral connecting frame: claiming "denied" or "no
    /// devices" before the first snapshot flashed both at every
    /// already-set-up user (the original startup bug).
    Connecting,
    /// The connection to a running agent dropped and the IPC client is
    /// reconnecting — an update's self-exec or a supervised restart is back
    /// within seconds. Carries the agent's last status, so the window keeps
    /// its screens but says the state is not live.
    Reconnecting(openlogi_ipc::AgentStatus),
    /// Still no snapshot well past startup or a loss: the agent is genuinely
    /// unreachable (binary missing, repeated spawn failures). Rendered as a
    /// static notice under the Home header; polling continues and a snapshot
    /// upgrades this back to [`Self::Ready`]. `retrying` while an attempt the
    /// user asked for is under way.
    Unreachable { retrying: bool },
    /// The agent answered the handshake with a *newer* protocol than this
    /// process speaks — the app was updated on disk while this GUI stayed
    /// running. Only relaunching helps; without this state the window would
    /// keep showing a live-looking but frozen UI.
    OutdatedGui,
    /// Connected and current: the agent's latest status snapshot.
    Ready(openlogi_ipc::AgentStatus),
}

pub struct AppState {
    /// Live configuration and its last persisted rollback point.
    config: ConfigState,
    /// Agent-owned observations accepted by this GUI session.
    agent: AgentSession,
    /// Merged device catalog, valid active selection, and per-device sessions.
    devices: DeviceStore,
    /// Every slot of each connected receiver, derived alongside `devices`.
    receivers: Vec<ReceiverSlots>,
    /// Binding-editor scope and projections derived from config.
    bindings: BindingState,
    /// Per-device Actions Ring profile open in this window's editor.
    action_ring_editing_apps: BTreeMap<String, String>,
    /// Cached `0x0003` firmware entries per device.
    firmware_cache: BTreeMap<DeviceKey, Load<Vec<FirmwareEntry>>>,
    /// Cached `0x8070`/`0x8071` lighting capabilities and state per device.
    lighting_info_cache: BTreeMap<DeviceKey, Load<DeviceLightingInfo>>,
    /// Cached `0x8310` equalizer table and mic noise-reduction state per device.
    equalizer_cache: BTreeMap<DeviceKey, Load<EqualizerState>>,
    /// Last read/written `0x8070` startup effect flag per device.
    startup_effect_state: BTreeMap<DeviceKey, bool>,
    /// Last read/written `0x8071` inactivity timeout config per device.
    power_config_state: BTreeMap<DeviceKey, LightingPowerConfig>,
    /// Tracks active `(kind, device)` read flights so stale replies arriving
    /// after a reconnect or route change are discarded.
    extras_reads: device_extras::ExtrasReadFlights,
    /// DPI/SmartShift reads and the active pointer editor value.
    pointer: PointerState,
    /// Dedicated generation-fenced Disable Keys read owner.
    disable_keys_reads: DisableKeysReads,
    /// Monotonic identity for Disable Keys write/reload transactions.
    next_disable_keys_request_id: u64,
    /// Standalone-light sequencing and aggregate camera activity.
    lights: LightSession,
    /// Which timer steps the backlight card is showing. A disclosure, not a
    /// keyboard setting: the keyboard keeps whatever duration was last
    /// written, and switching this writes nothing.
    duration_steps: DurationSteps,
    /// Sender to the IPC client thread. The agent owns the hook and device I/O.
    ipc_commands: mpsc::UnboundedSender<crate::services::ipc::Command>,
    /// Camera-consent poll started by an in-app macOS prompt. The app-state
    /// entity owns it because permission can resolve after the initiating view
    /// or window closes; dropping the entity at process shutdown cancels it.
    #[cfg(target_os = "macos")]
    camera_permission_poll: Option<gpui::Task<()>>,
}

impl AppState {
    /// Return the shared state entity when runtime initialization has installed it.
    pub(crate) fn try_global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalAppState>()
            .map(|state| state.0.clone())
    }

    /// Return the shared state entity.
    #[track_caller]
    pub(crate) fn global(cx: &App) -> Entity<Self> {
        cx.global::<GlobalAppState>().0.clone()
    }

    /// Borrow the shared state when runtime initialization has installed it.
    pub(crate) fn try_read(cx: &App) -> Option<&Self> {
        cx.try_global::<GlobalAppState>()
            .map(|state| state.0.read(cx))
    }

    /// Update the shared state with its entity context.
    pub(crate) fn update<R>(
        cx: &mut App,
        update: impl FnOnce(&mut Self, &mut Context<Self>) -> R,
    ) -> R {
        Self::global(cx).update(cx, update)
    }

    /// Start any pending device-setting read for the selected device. Called
    /// after inventory or selection changes; render paths only consume caches.
    pub(crate) fn load_current_device_reads(cx: &mut App) {
        Self::update(cx, |state, cx| {
            state.load_current_dpi(cx);
            state.load_current_smartshift(cx);
            state.confirm_current_smartshift(cx);
            state.load_current_fn_lock(cx);
            state.load_current_report_rate(cx);
            state.load_current_pointer_speed(cx);
            state.load_current_sidetone(cx);
            state.load_current_equalizer(cx);
            state.load_current_force_sensing(cx);
            state.load_current_backlight(cx);
            state.load_current_easy_switch(cx);
            state.load_current_disable_keys(cx);
            state.load_current_onboard(cx);
            state.load_current_firmware(cx);
            state.load_current_lighting_info(cx);
        });
    }

    /// Install the shared state entity behind its private global handle.
    pub(crate) fn set_global(state: Entity<Self>, cx: &mut App) {
        cx.set_global(GlobalAppState(state));
    }

    /// Build the state from a loaded config + enumerated inventories.
    ///
    /// The initial selection prefers [`Config::selected_device`] if it still
    /// matches one of the paired devices; otherwise it falls back to index 0.
    #[must_use]
    pub fn new(sources: Sources<'_>) -> Self {
        let Sources {
            config,
            inventories,
            standalone,
            resolver,
            cameras,
            persistence,
            ipc_commands,
        } = sources;
        let mut config = ConfigState::new(config, persistence);
        let device_list = build_device_list(inventories, standalone, resolver, &config, cameras);
        // Fold each online device's route into its canonical entry before
        // anything writes to the config — the first frame after a schema-5
        // upgrade is the earliest moment this can happen, and the ordering
        // against `persist_identities` matters for the same reason it does in
        // `refresh_inventories`: identities keyed off a legacy `config_key`
        // would leave a bare canonical entry beside the un-folded legacy one.
        let adopted = config.edit(|config| inventory::adopt_routes(config, &device_list));
        // Adoption re-keyed entries, so rebuild before reading the list again.
        let device_list = if adopted {
            build_device_list(inventories, standalone, resolver, &config, cameras)
        } else {
            device_list
        };
        // Record any device probed at launch so it survives the next cold start.
        let identities_changed =
            config.edit(|config| inventory::persist_identities(config, &device_list));
        let current_device = pick_initial_device(&device_list, config.selected_device());
        let current_record = device_list.get(current_device);
        let bindings = BindingState::new(
            &config,
            current_record.and_then(DeviceRecord::persistent_config_key),
            current_record.and_then(|record| GamingLayout::for_model_key(&record.model_key)),
        );
        let receivers = receivers::build_receivers(inventories, &device_list);
        let mut state = Self {
            config,
            agent: AgentSession::default(),
            devices: DeviceStore::new(device_list, current_device),
            receivers,
            bindings,
            action_ring_editing_apps: BTreeMap::new(),
            firmware_cache: BTreeMap::new(),
            lighting_info_cache: BTreeMap::new(),
            equalizer_cache: BTreeMap::new(),
            startup_effect_state: BTreeMap::new(),
            power_config_state: BTreeMap::new(),
            extras_reads: device_extras::ExtrasReadFlights::default(),
            pointer: PointerState::default(),
            lights: LightSession::default(),
            duration_steps: DurationSteps::Short,
            disable_keys_reads: DisableKeysReads::default(),
            next_disable_keys_request_id: 0,
            ipc_commands,
            #[cfg(target_os = "macos")]
            camera_permission_poll: None,
        };
        // Plain `persist_config`, not `persist_and_reload` as
        // `refresh_inventories` uses for the same fold: there is no agent
        // connection to reload yet this early in startup, and the
        // unconditional `LoadConfig` send at the end of this constructor
        // (below) already covers both branches once `state` is fully built —
        // sending it here too would just queue a second, redundant reload.
        if adopted {
            state.persist_config("adopt device route");
        } else if identities_changed {
            state.persist_config("device identity");
        }
        if state.config.should_reload_agent() {
            state.send_ipc(crate::services::ipc::LoadConfig);
        }
        state
    }
    /// Send a device command to the agent over IPC, logging a dropped channel
    /// (the client thread is gone) rather than surfacing it.
    fn send_ipc(&self, command: impl Into<crate::services::ipc::Command>) -> bool {
        if self.ipc_commands.send(command.into()).is_err() {
            warn!("IPC client thread is gone — device command dropped");
            return false;
        }
        true
    }
    /// Persist the in-memory config and — only if the write actually landed —
    /// have the agent reload it. `what` names the setting for the failure log.
    ///
    /// The order matters: on a failed write the on-disk file still holds the
    /// *previous* config, so a reload would hand the agent stale values and
    /// (for volatile settings) silently re-apply the old DPI/SmartShift on the
    /// next reconnect or wake. A failed write restores the last persisted
    /// config and surfaces the persistence error in the GUI.
    fn persist_and_reload(&mut self, what: &str) -> bool {
        self.persist_and_reload_choosing(what, Vec::new())
    }

    /// [`Self::persist_and_reload`] for a save in which the user set controls
    /// of lights without a write to the light. `chosen` names them, so the
    /// agent drops the changes made on the lights for those controls
    /// ([`openlogi_ipc::Agent::reload_saved_config`]). The reload carries the
    /// revision of the file this save wrote, so the agent can tell an edit
    /// made after the save.
    fn persist_and_reload_choosing(
        &mut self,
        what: &str,
        chosen: Vec<openlogi_ipc::ChosenLight>,
    ) -> bool {
        if self.persist_config(what) {
            let revision = self.config.revision();
            let mut reload = crate::services::ipc::ReloadConfig {
                chosen,
                revision,
                ..Default::default()
            };
            self.track_external_config_reload(&mut reload);
            self.send_config_reload(reload);
            true
        } else {
            false
        }
    }
    fn persist_config(&mut self, what: &str) -> bool {
        if self.config.persist(what) {
            true
        } else {
            self.restore_config_projections();
            false
        }
    }

    fn restore_config_projections(&mut self) {
        self.restore_binding_projections();
        // A DPI the mouse has not answered yet keeps showing; its answer
        // decides what shows next (`apply_dpi_written`).
        if let Some(dpi) = self
            .current_record()
            .filter(|record| {
                !self
                    .pointer
                    .pending_dpi_writes
                    .contains_key(&record.device_key())
            })
            .and_then(|record| {
                record
                    .persistent_config_key()
                    .and_then(|key| self.config.devices.get(key))
                    .and_then(|device| device.effective_dpi(&record.route_key))
            })
        {
            self.pointer.dpi = dpi;
        }
    }

    /// Replace local projections after another writer replaced a GUI save,
    /// without persisting the GUI's older choice. A recovery retry must still
    /// confirm the refreshed revision with the agent and then re-read hardware.
    /// Both outcomes carry invalidation events; only `Ok` confirms that the
    /// local projections adopted the external file.
    fn reconcile_external_config(&mut self) -> Result<StateEvents, StateEvents> {
        let mut events = StateEvents::none();
        for key in self.disable_keys_reads.reconcile_external_config() {
            events = events.and(StateEvent::DisableKeysChanged(key));
        }
        let events = events.and(self.disable_keys_config_events());
        let previous_language = self.config.app_settings.language.clone();
        if let Err(error) = self.config.refresh_feature() {
            warn!(%error, "could not reconcile externally edited configuration");
            return Err(events.and(StateEvent::SettingsChanged));
        }
        self.disable_keys_reads.external_config_refreshed();
        let language_changed = self.config.app_settings.language != previous_language;
        self.restore_config_projections();
        let events = events
            .and(StateEvent::SettingsChanged)
            .and(self.for_current_device(StateEvent::BindingsChanged))
            .and(self.for_current_device(StateEvent::DpiChanged));
        Ok(if language_changed {
            openlogi_core::locale::activate(self.config.app_settings.language.as_deref());
            StateEvents::from(StateEvent::LanguageChanged).and(events)
        } else {
            events
        })
    }

    /// Current config failure, shown as a fail-closed whole-window notice.
    #[must_use]
    pub fn config_issue(&self) -> Option<&str> {
        self.config.issue()
    }

    /// Record whether the agent adopted the last saved config.
    pub fn apply_config_reload_result(
        &mut self,
        result: Result<(), openlogi_ipc::ConfigReloadError>,
    ) -> StateEvents {
        if self.config.apply_reload_result(result) {
            StateEvent::SettingsChanged.into()
        } else {
            StateEvents::none()
        }
    }

    /// Apply the agent's acknowledgement of a GUI save.
    pub fn apply_saved_config_reload_result(
        &mut self,
        result: Result<openlogi_ipc::SavedConfigVerdict, openlogi_ipc::ConfigReloadError>,
    ) -> StateEvents {
        match result {
            Ok(openlogi_ipc::SavedConfigVerdict::Accepted) => {
                self.apply_config_reload_result(Ok(()))
            }
            Ok(openlogi_ipc::SavedConfigVerdict::FileChangedAfterSave) => {
                let _ = self.config.apply_reload_result(Ok(()));
                self.reconcile_saved_config()
            }
            Err(error) => self.apply_config_reload_result(Err(error)),
        }
    }
    /// A clone of the IPC command sender used by the state entity to issue
    /// device reads and writes through the agent.
    #[must_use]
    pub fn ipc_sender(&self) -> mpsc::UnboundedSender<crate::services::ipc::Command> {
        self.ipc_commands.clone()
    }

    pub(crate) fn device_reads_mut(&mut self) -> &mut DeviceReads {
        &mut self.pointer.reads
    }
    /// Config schema version and the number of devices with saved configuration.
    #[must_use]
    pub fn config_summary(&self) -> (u32, usize) {
        (self.config.schema_version, self.config.devices.len())
    }
    /// All devices in deterministic gallery order.
    #[must_use]
    pub fn devices(&self) -> &[DeviceRecord] {
        &self.devices.records
    }

    /// Every slot of each connected receiver, in inventory order.
    #[must_use]
    pub(crate) fn receivers(&self) -> &[ReceiverSlots] {
        &self.receivers
    }

    /// The selected gallery index, or `None` when there are no devices.
    #[must_use]
    pub fn selected_device_index(&self) -> Option<usize> {
        self.devices.selected_index()
    }

    /// The active device, or `None` when the catalog is empty.
    #[must_use]
    pub fn current_record(&self) -> Option<&DeviceRecord> {
        self.devices.current()
    }

    /// Whether the active device can carry saved configuration at all. A
    /// transient probe — one with no stable unit id — cannot, so nothing that
    /// would write to `config.toml` for it should be offered.
    #[must_use]
    pub fn current_device_is_persistent(&self) -> bool {
        self.current_record()
            .is_some_and(DeviceRecord::is_persistent)
    }

    /// Every application profile the active device has, as
    /// `(identifier, override count)` in identifier order.
    pub fn app_profiles(&self) -> impl Iterator<Item = (&str, usize)> {
        self.current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .into_iter()
            .flat_map(move |key| {
                self.config.app_profiles(key).map(move |app| {
                    let count = self
                        .config
                        .per_app_overrides(key, app)
                        .map_or(0, BTreeMap::len);
                    (app, count)
                })
            })
    }

    /// Applications the agent recently saw in front, newest first, as
    /// `(identifier, display name)`. The only identifiers a picker may offer —
    /// see [`openlogi_ipc::ForegroundApps`].
    pub fn recent_apps(&self) -> impl Iterator<Item = (&str, &str)> {
        self.foreground()
            .recent
            .iter()
            .map(|app| (app.id.as_str(), app.display_name.as_str()))
    }

    /// The name the agent last reported for an application the profile keyed
    /// `key` applies to — the application itself, one whose executable an
    /// `exe:` key names, or one an `app:` alias lists — or `None` when it has
    /// seen none this session: a hand-written profile, or one carried in from
    /// another machine.
    #[must_use]
    pub fn recent_app_name(&self, key: &str) -> Option<&str> {
        self.foreground()
            .recent
            .iter()
            .find(|seen| profile_applies_to(key, &self.config.apps, &seen.id))
            .map(|seen| seen.display_name.as_str())
    }

    /// The `[apps]` alias table, which names the application an `app:<alias>`
    /// profile key stands for.
    #[must_use]
    pub fn app_aliases(&self) -> &AppAliases {
        &self.config.apps
    }

    /// The application whose profile the user is asking about.
    ///
    /// Not [`openlogi_ipc::ForegroundApps::current`]: while this window has
    /// focus *OpenLogi* is the frontmost application, so the app the user means
    /// is the one they came from. The recent list is exactly that — it excludes
    /// OpenLogi's own processes, so its head is the frontmost application
    /// whenever one is, and the previous one whenever this window is.
    #[must_use]
    fn profile_app(&self) -> Option<&ForegroundApp> {
        self.foreground().recent.first()
    }

    /// The name of the per-app profile the active device runs under, or `None`
    /// when it falls back to the device's global bindings — which is also what
    /// a device with no saved config, or a host with no readable foreground
    /// app, reports.
    #[must_use]
    pub fn active_profile_name(&self) -> Option<&str> {
        let key = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)?;
        let app = self.profile_app()?;
        self.config
            .has_app_override(key, &app.id)
            .then_some(app.display_name.as_str())
    }
}
