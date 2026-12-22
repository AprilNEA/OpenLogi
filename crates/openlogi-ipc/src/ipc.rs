//! tarpc service contract between the GUI (client) and the agent (server).
//!
//! tarpc generates the `AgentClient` and the `serve` glue from this trait. tarpc
//! is strict request/response — no server push — so anything the agent needs to
//! *tell* a client is shaped as a request the client leaves open, and the agent
//! holds it until there is something to say or its hold window elapses.
//! [`Agent::observe`] is that channel for state: it answers the moment the
//! agent's observable state changes, and answers with the whole of it, so a
//! client needs no subscription and no replay to converge. `next_pairing` and
//! `next_action_ring` are the same shape for their own streams.

use std::collections::BTreeMap;
use std::time::Duration;

use openlogi_core::app::ForegroundApp;
use openlogi_core::binding::{ActionRingIcon, ActionRingSize, ActionRingSlot};
use openlogi_core::config::{
    ConfigKey, ConfigRevision, FlowPeerName, FlowPublicKey, Lighting, MicrophoneIndicatorAppearance,
};
use openlogi_core::device::{
    BatteryInfo, ChangedOnLight, DeviceInventory, DeviceKind, LightState, LockKey, StandaloneDevice,
};
use openlogi_core::hid::{
    BacklightChange, BacklightLevel, BacklightState, DeviceRoute, DisableKeysMask,
    DisableKeysState, Dpi, DpiInfo, EasySwitchHosts, FnLockState, ForceSensingInfo,
    HeadphoneVolume, HostSlot, LightCommand, MicBlend, MicGain, MicPattern, OnboardState,
    PairingError, PasskeyMethod, PointerSpeed, ReceiverSelector, ReportRate, ReportRateInfo,
    ScrollWheelMode, SidetoneLevel, SmartShiftStatus, WriteError,
};
use openlogi_core::microphone::{Microphone, MicrophoneChange, MicrophoneError};
use serde::{Deserialize, Serialize};
pub use succession::Identity;

/// Wire-protocol version. Bumped on a breaking change to the types below, at
/// most once per release: a change made while this is already above the latest
/// release's value joins that unreleased version (`crates/openlogi-ipc/AGENTS.md`).
/// Independent of the crate version. The GUI checks it via
/// [`Agent::protocol_version`] on connect and refuses to drive a mismatch
/// (transient only: both binaries ship in one `.app` and update atomically).
/// The note below covers the current version only; git history has the earlier
/// ones.
///
/// v49: `Capabilities::drag_hold` appended — Back/Forward can play a trackpad
///      swipe while held and dragged.
///      `Capabilities::{mic_gain, mic_mute, headphone_volume, mic_pattern}`
///      appended after it — a USB microphone's HID++ `0x8370` gain (field 1)
///      and mute (field 0), its `0x8360` headphone volume and its `0x8330`
///      polar pattern (Yeti X).
///      `HidppOperation::{ReadMicGain, WriteMicGain, ReadMicMute, WriteMicMute,
///      ReadHeadphoneVolume, WriteHeadphoneVolume, ReadMicPattern,
///      WriteMicPattern}` and `Agent::{read_mic_gain, set_mic_gain,
///      read_mic_mute, set_mic_mute, read_headphone_volume,
///      set_headphone_volume, read_mic_pattern, set_mic_pattern}` appended
///      after them — the gain as a [`MicGain`], the mute as a `bool`
///      (`true` = muted), the volume as a [`HeadphoneVolume`], the pattern as
///      a [`MicPattern`].
///      `AgentSnapshot::microphones`, `DeviceKind::Microphone` and
///      `Agent::set_microphone` appended after those — USB microphones
///      (the Blue Yeti) and their gain, mute, headphone and monitoring
///      controls.
///      `Capabilities::mic_blend`, `HidppOperation::{ReadMicBlend,
///      WriteMicBlend}` and `Agent::{read_mic_blend, set_mic_blend}`
///      appended after those — the Yeti X's `0x8350` blend as a
///      [`MicBlend`].
///      Explicit Easy-Switch slots reject the current-host sentinel `0xff`.
pub const PROTOCOL_VERSION: u32 = 49;

/// The agent hands a supervised helper the run token it will serve, so the
/// helper knows which agent it belongs to before it has spoken to one. Absent
/// for a hand-started helper, which then adopts whichever run answers first.
pub const RUN_ENV: &str = "OPENLOGI_RUN";

/// Why the agent refused to adopt the config currently on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigReloadError {
    /// Includes the path and TOML location when known.
    pub message: String,
}

/// An empty inventory list is ambiguous on its own: the GUI must keep its
/// scanning state while the answer simply isn't in yet, show the empty state
/// only for a *completed* scan that found nothing, and surface an error —
/// rather than scan forever — when enumeration itself is broken.
///
/// bincode encodes the variant *index*, so variants are append-only, like the
/// [`Agent`] trait methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InventoryHealth {
    /// The first enumeration hasn't completed yet — the device set is unknown.
    Scanning,
    /// The inventory list is authoritative (an empty list really means no
    /// devices).
    Ready,
    /// Enumeration has never succeeded and has stopped being retried as a
    /// startup condition (the HID backend is broken or inaccessible, or the
    /// watcher died). Details are in the agent log.
    Unavailable,
}

/// While macOS Secure Event Input is on, macOS delivers no key presses to any
/// event tap, so key bindings made through the OS hook do not fire; mouse
/// buttons, scrolling, gestures and HID++-diverted controls keep working.
/// Always [`Self::Off`] on Linux and Windows.
///
/// The agent reports `On` only once it has stayed on for two consecutive
/// reads (about 2 s), so focusing a password field for a moment does not
/// flash a notice. Variants are append-only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SecureInput {
    #[default]
    Off,
    /// `None` when macOS names no running app. The attribution is the window
    /// server's: a background process that turns it on is attributed to the
    /// frontmost app.
    On(Option<ForegroundApp>),
}

/// macOS handles keys from the agent's virtual HID keyboard as keys from a USB
/// keyboard; keys the agent posts as `CGEvent`s instead are ignored by some
/// apps and system shortcuts. Variants are append-only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VirtualKeyboardStatus {
    /// Linux and Windows, which inject keys through their own interfaces.
    #[default]
    Unsupported,
    /// macOS without the device: the agent may not create one (a build without
    /// the `com.apple.developer.hid.virtual.device` entitlement), is not armed
    /// yet, or removed it after it rejected a report.
    Unavailable,
    /// macOS, and synthesized keys type on the device.
    Active,
}

/// Agent health the GUI surfaces: the Accessibility gate, whether the hook is
/// live, the autostart toggle state, and enumeration progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "AgentStatus is a serialized health DTO; bools keep the IPC shape explicit"
)]
pub struct AgentStatus {
    pub accessibility_granted: bool,
    pub hook_installed: bool,
    pub launch_at_login: bool,
    /// See [`InventoryHealth`]; the GUI picks its empty-state body off this.
    pub inventory: InventoryHealth,
    pub protocol_version: u32,
    pub agent_version: String,
    /// Whether the agent process holds Input Monitoring (HID) access.
    pub input_monitoring_granted: bool,
    /// Covers the last enumeration tick. Paired with
    /// [`Self::input_monitoring_granted`] it distinguishes a missing grant from an
    /// exclusive open or a stale permission session.
    pub hid_open_failures: bool,
    /// See [`SecureInput`].
    pub secure_input: SecureInput,
    /// See [`VirtualKeyboardStatus`].
    pub virtual_keyboard: VirtualKeyboardStatus,
}

impl AgentStatus {
    /// The inner `None` means that macOS names no app.
    ///
    /// Mouse buttons, scrolling, gestures and HID++-diverted controls keep
    /// working under Secure Event Input, so it pauses something only when the
    /// user bound a key through the OS hook and that hook is installed.
    #[must_use]
    pub fn secure_input_pausing_keys(
        &self,
        has_key_bindings: bool,
    ) -> Option<Option<&ForegroundApp>> {
        match &self.secure_input {
            SecureInput::On(app) if has_key_bindings && self.hook_installed => Some(app.as_ref()),
            SecureInput::On(_) | SecureInput::Off => None,
        }
    }
}

/// Kept together so the GUI never pairs inventory readiness from one
/// orchestrator state with the inventory list from another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSnapshot {
    pub status: AgentStatus,
    pub inventory: Vec<DeviceInventory>,
    /// Recognized standalone raw-HID devices, kept separate from receiver
    /// pairing inventories.
    pub standalone: Vec<StandaloneDevice>,
    /// Whether at least one host camera stream is currently in use.
    /// Runtime-only state used by camera-linked light rendering.
    pub camera_active: bool,
    /// The pairing session the agent has open, if any. See [`PairingPhase`].
    pub pairing: Option<PairingPhase>,
    /// Which application per-app profiles are resolving against. See
    /// [`ForegroundApps`].
    pub foreground: ForegroundApps,
    /// Read over HID++ `0x1990`. A light reached only through its raw report
    /// reads nothing back and is not listed.
    pub lights: Vec<ObservedLight>,
    /// Whether cross-machine Flow is enabled, and the coarse link state of
    /// each configured peer. See [`FlowStatus`].
    pub flow: FlowStatus,
    /// Moves when the agent reloads any writer's save. The default revision until
    /// the agent first reloads the file. A client holding the file at another
    /// revision reads the file to tell whether it is the one behind.
    pub config_revision: ConfigRevision,
    /// The recognized USB microphones connected now, and what each of their
    /// controls reads. Re-read about once a second, so a change made on the
    /// microphone or in the system's sound settings shows up too.
    pub microphones: Vec<Microphone>,
}

/// A standalone light as it reported itself to the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedLight {
    /// The route the light is reached on, as in [`AgentSnapshot::standalone`].
    pub route: DeviceRoute,
    /// Read back when its watch began, after each of its notifications, and
    /// after each write OpenLogi made.
    pub state: LightState,
    /// The saved settings do not hold these yet. The agent already uses them;
    /// the GUI saves them.
    pub changed_on_light: ChangedOnLight,
}

/// Ping sequence numbers, round-trip times, and last-seen timestamps stay out
/// of IPC. They change every few seconds without changing what the UI shows,
/// and each change would publish a new observation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowStatus {
    /// The loaded config enables Flow.
    pub enabled: bool,
    /// In config order.
    pub peers: Vec<FlowPeerStatus>,
    /// Set whether or not Flow is enabled. `None` while pairing is closed: never
    /// started, stopped, expired, or lost with an agent restart.
    pub pairing: Option<FlowPairingPhase>,
    /// `None` while nothing is known to stop a switch from this computer. Other
    /// computers can switch to this one either way.
    pub edge_off: Option<FlowEdgeOff>,
}

/// Append new variants only: the enum crosses the bincode IPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlowEdgeOff {
    /// A Wayland session, or no display.
    NoPointer,
    /// `capture_mouse_events = false` keeps the OS mouse hook off, so
    /// pointer motion never reaches Flow.
    MouseCaptureOff,
    /// Accessibility is not granted on macOS, or the hook could not start.
    NoMouseHook,
}

/// One configured Flow peer and the state of its session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowPeerStatus {
    /// The peer's name in `[[flow.peers]]`.
    pub name: FlowPeerName,
    /// The peer's pinned identity key.
    pub public_key: FlowPublicKey,
    /// The state of the application session with the peer.
    pub state: FlowLinkState,
}

/// Append new variants only: the enum crosses the bincode IPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlowLinkState {
    /// QUIC and the Flow `Hello` exchange are complete, and the peer answers
    /// pings.
    Connected,
    /// The QUIC connection stays open, but the peer's pongs are late.
    Degraded,
    /// No Flow connection to the peer exists.
    Lost,
}

/// This computer's Flow identity: what another computer shows and pins for
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowIdentity {
    /// This computer's host name.
    pub machine_name: String,
    /// The key other computers pin for this one.
    pub public_key: FlowPublicKey,
}

/// `name` and `platform` are what the computer says about itself, for
/// display. Once connected, `public_key` is the key the connection proved; in
/// [`FlowPairingPhase::Found`] it is the key the computer advertises.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowPairingPeer {
    /// Possibly empty.
    pub name: String,
    /// The computer's Flow identity key.
    pub public_key: FlowPublicKey,
    /// The operating system the computer runs.
    pub platform: FlowPlatform,
}

/// Append new variants only: the enum crosses the bincode IPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlowPlatform {
    /// The computer did not say, or named a platform this build does not know.
    Unknown,
    /// macOS.
    Macos,
    /// Windows.
    Windows,
    /// Linux, on X11 or Wayland.
    Linux,
}

/// Append new variants only: the enum crosses the bincode IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlowPairTarget {
    /// A key that [`FlowPairingPhase::Found`] lists.
    Nearby(FlowPublicKey),
    /// A host name or IP address, optionally with a port, for a computer
    /// that the local network cannot find, such as one across a VPN. The
    /// agent saves the host as the peer's address once pairing succeeds.
    Address(String),
}

/// The agent saves the peer only after both users confirm the code.
///
/// Append new variants only: the enum crosses the bincode IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlowPairingPhase {
    /// Pairing is open and no other computer with pairing open is found.
    Searching,
    /// In the order they appeared.
    Found(Vec<FlowPairingPeer>),
    /// Also while another computer is connecting to this one. `peer` is `None`
    /// until an address answers.
    Connecting { peer: Option<FlowPairingPeer> },
    /// `code` is six ASCII digits.
    ShowingCode { peer: FlowPairingPeer, code: String },
    /// This computer's user confirmed `code`; the other computer's user has
    /// not yet.
    WaitingForPeer { peer: FlowPairingPeer, code: String },
    /// The agent saved the computer in `config.toml` as the `[[flow.peers]]`
    /// entry `name`, with no screen edge.
    Paired {
        peer: FlowPairingPeer,
        name: FlowPeerName,
    },
    /// This computer saved nothing. `peer` is `None` when no computer answered.
    /// When the connection ends just after the other user confirmed second, the
    /// other computer may have saved this one already.
    Failed {
        peer: Option<FlowPairingPeer>,
        reason: FlowPairingFailure,
    },
}

/// Append new variants only: the enum crosses the bincode IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlowPairingFailure {
    /// The other computer's user cancelled or declined.
    PeerCancelled,
    /// The other computer reported that the codes differ, or its reply did
    /// not match what it had committed to.
    CodeMismatch,
    /// The users did not both confirm within the two minutes the code is
    /// valid, or the other computer stopped answering before a code showed.
    TimedOut,
    /// Also when the address did not resolve.
    Unreachable,
    /// The other computer is pairing with another computer.
    PeerBusy,
    /// One of the two computers needs an update.
    IncompatibleVersion,
    /// The connection closed, or the other computer broke the pairing
    /// protocol, before both users confirmed.
    ConnectionLost,
    /// Both users confirmed, but this computer could not save the other in
    /// `config.toml`.
    SaveFailed { message: String },
}

/// Progress after an accepted command shows in [`FlowStatus::pairing`].
///
/// Append new variants only: the enum crosses the bincode IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlowPairingCommandError {
    /// Pairing is not open.
    NotStarted,
    /// A pairing attempt is already in progress.
    Busy,
    /// The key is not among the computers [`FlowPairingPhase::Found`] lists.
    UnknownPeer,
    /// No code is waiting for this computer's answer.
    NothingToConfirm,
    /// The Flow identity or the pairing endpoint is unavailable.
    Unavailable { message: String },
}

/// The user set these controls in the GUI without a write to the light. A
/// change made on the light to one of them gives way to the saved value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChosenLight {
    /// The `[lights.<key>]` config key, which names the light whether it is
    /// online or not.
    pub device: ConfigKey,
    /// The user set the power.
    pub power: bool,
    /// The user set the brightness.
    pub brightness: bool,
    /// The user set the colour temperature.
    pub temperature: bool,
}

/// A save of the GUI, which [`Agent::reload_saved_config`] reloads.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedConfig {
    /// The revision that the GUI wrote. A file at another revision was edited
    /// after the save, so the agent loads it as [`Agent::reload_config`] does.
    pub revision: ConfigRevision,
    /// The controls of lights the user set in the save without a write.
    pub chosen: Vec<ChosenLight>,
}

/// Variants are append-only because this type crosses the IPC boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SavedConfigVerdict {
    /// The agent read the exact revision the GUI saved.
    Accepted,
    /// The agent applied the external revision without restoring the GUI's
    /// older save.
    FileChangedAfterSave,
}

/// `recent` carries identifiers defined by [`ForegroundApp::id`] that the agent
/// observed in front. These are the exact keys the matcher compares, so a client
/// can create a profile without guessing an installed application's runtime
/// identifier.
///
/// It also answers the case [`Self::current`] cannot: while a client's own
/// window is in front, *it* is the foreground application, so the app the user
/// means is the previous entry, not the current one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForegroundApps {
    /// `None` when nothing is frontmost or the platform cannot say (a
    /// pure-Wayland session with no usable backend). OpenLogi's own processes
    /// are reported here like any other application — this is the matcher's view,
    /// not a filtered one.
    pub current: Option<ForegroundApp>,
    /// Newest first, deduplicated by identifier and capped at [`RECENT_APPS`].
    /// Excludes OpenLogi's own processes, which are never a sensible profile
    /// target. Includes [`Self::current`] when it is not one of them.
    pub recent: Vec<ForegroundApp>,
}

/// Enough to fill a picker with what the user was just doing, few enough that
/// the list stays a rounding error in every observation.
pub const RECENT_APPS: usize = 12;

/// State, not a stream of steps, and the GUI renders it directly. That is what
/// makes an agent restart mid-session self-healing: the replacement agent has no
/// session, so a window left on "Searching…" resolves itself instead of needing
/// a terminal event synthesized on its behalf.
///
/// A terminal phase ([`Self::Paired`], [`Self::Failed`]) stays until the session
/// is cancelled or a new one starts, so a result cannot fall between two
/// observations the way an event can.
///
/// bincode encodes the variant *index*, so variants are append-only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PairingPhase {
    /// Discovery (Bolt) or the pairing lock (Unifying) is open.
    Searching,
    /// Bolt only, in discovery order.
    Found(Vec<FoundDevice>),
    /// A discovered device was picked; the agent is driving the receiver.
    Pairing,
    /// Bolt only.
    Passkey(PasskeyMethod),
    /// A device paired into `slot`.
    Paired { slot: u8 },
    /// The session ended without pairing.
    Failed(PairingFailure),
}

/// Exported so a client can set its request deadline above it — tarpc cancels a
/// handler whose deadline passes, so a shorter deadline would kill the hold
/// instead of waiting it out.
pub const OBSERVE_HOLD: Duration = Duration::from_secs(20);

/// Bumped only when something in the agent's observable state actually changes.
///
/// `0` is the client's "I have seen nothing" sentinel and the agent's cell
/// starts at 1, so a first [`Agent::observe`] answers immediately instead of
/// waiting out the hold for a change that already happened.
pub type Generation = u64;

/// The agent's observable state together with the generation it belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    /// See [`Generation`]. Pass it back to the next [`Agent::observe`].
    pub generation: Generation,
    /// The complete state at that generation — never a delta.
    pub snapshot: AgentSnapshot,
}

/// The agent keeps the full `openlogi_hid::DiscoveredDevice` (kind, auth bits)
/// internally, keyed by this address, so the wire form needs neither the
/// non-serializable device-kind nor the auth bitfield.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundDevice {
    pub address: [u8; 6],
    pub name: String,
}

/// Kept typed across the agent↔GUI boundary so the GUI can choose recovery UI,
/// telemetry, and localized copy without matching human-readable strings.
///
/// bincode encodes the variant *index*, so variants are append-only, like the
/// [`Agent`] trait methods.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PairingFailure {
    /// The HID transport returned an error.
    Hid { message: String },
    /// No connected receiver supports pairing.
    ReceiverNotFound,
    /// HID++ receiver register access failed.
    Register { message: String },
    /// The device or receiver did not complete pairing before its deadline.
    Timeout,
    /// The receiver reported a protocol-level pairing error code.
    Device { code: u8 },
    /// The user cancelled the pairing session.
    Cancelled,
    /// The agent could not obtain exclusive receiver ownership for pairing.
    ReceiverBusy,
    /// The pairing watcher is unavailable inside the agent process.
    WatcherUnavailable,
    /// No longer produced by the agent: a restart is now visible as the absence
    /// of a session in [`PairingPhase`], so nothing has to synthesize this. The
    /// GUI still reports it locally when a pairing command cannot be delivered.
    AgentRestarted,
    /// The agent could not store its exclusive receiver ownership lease.
    ReceiverAccessUnavailable,
    /// A pairing session is already active.
    AlreadyActive,
    /// The GUI asked to pair an address that is not in the current discovery cache.
    UnknownDevice,
    /// There is no pairing session to receive this command.
    NoActiveSession,
    /// The receiver has no free slot.
    ReceiverFull,
}

/// Progress after a command is accepted shows in [`AgentSnapshot::pairing`].
/// This type only covers failures that prevent the agent from accepting the
/// command in the first place.
///
/// bincode encodes the variant *index*, so variants are append-only, like the
/// [`Agent`] trait methods.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PairingCommandError {
    /// A pairing session is already active.
    AlreadyActive,
    /// The agent could not obtain exclusive receiver ownership for pairing.
    ReceiverBusy,
    /// The pairing watcher is unavailable inside the agent process.
    WatcherUnavailable,
    /// The GUI asked to pair an address that is not in the current discovery cache.
    UnknownDevice,
    /// There is no pairing session to receive this command.
    NoActiveSession,
}

impl From<PairingCommandError> for PairingFailure {
    fn from(error: PairingCommandError) -> Self {
        match error {
            PairingCommandError::AlreadyActive => Self::AlreadyActive,
            PairingCommandError::ReceiverBusy => Self::ReceiverBusy,
            PairingCommandError::WatcherUnavailable => Self::WatcherUnavailable,
            PairingCommandError::UnknownDevice => Self::UnknownDevice,
            PairingCommandError::NoActiveSession => Self::NoActiveSession,
        }
    }
}

impl From<PairingError> for PairingFailure {
    fn from(error: PairingError) -> Self {
        match error {
            PairingError::Hid(message) => Self::Hid { message },
            PairingError::ReceiverNotFound => Self::ReceiverNotFound,
            PairingError::Register(message) => Self::Register { message },
            PairingError::Timeout => Self::Timeout,
            PairingError::Device(code) => Self::Device { code },
            PairingError::Cancelled => Self::Cancelled,
            // The public agent API prevents this library-boundary rejection;
            // retain the existing wire enum if an in-process caller violates it.
            PairingError::UnsupportedCommand => Self::Hid {
                message: "pairing command is not supported by the active receiver".into(),
            },
            // Carried as the generic transport-failure message so the wire
            // format stays unchanged (PairingFailure variants are append-only).
            PairingError::MalformedNotification(what) => Self::Hid {
                message: format!("malformed pairing notification ({what})"),
            },
            PairingError::ReceiverFull => Self::ReceiverFull,
        }
    }
}

/// Mirrors `openlogi_hid::PairingEvent` in a wire-safe form.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum PairingUpdate {
    /// Discovery (Bolt) / the pairing lock (Unifying) is open.
    Searching,
    /// Bolt only.
    DeviceFound(FoundDevice),
    /// Bolt only.
    Passkey(PasskeyMethod),
    /// A device paired into `slot`.
    Paired { slot: u8 },
    /// The flow ended without pairing a device.
    Failed(PairingFailure),
}

/// Pointer-move events are deliberately excluded — they would flood the
/// buffer.
///
/// bincode encodes the variant *index*, so variants are append-only.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MonitorEvent {
    /// `button` is the display label (e.g. `Back`).
    Button { button: String, pressed: bool },
    /// Positive `delta_x` = right, positive `delta_y` = down.
    Scroll { delta_x: f32, delta_y: f32 },
    /// The tap was disabled by a timeout or by competing user input. Surfaced
    /// because it explains a momentary gap.
    CaptureInterrupted,
}

/// Non-executable presentation data for one populated Actions Ring slot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionRingPresentation {
    /// Localization key or user-defined label.
    pub label: String,
    /// When set, `label` is user-authored free text and renders verbatim —
    /// without this a custom label that collides with a localization key
    /// ("Copy") would be translated on non-English locales.
    pub literal: bool,
    /// Fully resolved; the overlay does not need the executable action.
    pub icon: ActionRingIcon,
}

/// Opaque Actions Ring identity, distinct from pairing and input sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ActionRingSessionId(u64);

impl ActionRingSessionId {
    /// Wrap the agent's session counter without changing its wire representation.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// Read the counter at an atomic-storage boundary.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// One request for the overlay helper to display an Actions Ring.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionRingInvocation {
    /// Opaque session identity used by hover/activate/cancel commands.
    pub session_id: ActionRingSessionId,
    /// Executable actions never cross into the overlay helper and remain in the
    /// agent-owned session.
    pub slots: BTreeMap<ActionRingSlot, ActionRingPresentation>,
    /// `None` to follow the overlay host's system locale.
    pub language: Option<String>,
    /// How large the overlay draws this ring.
    pub size: ActionRingSize,
}

/// Its own cell rather than a field of [`AgentSnapshot`]: the overlay is a
/// different observer with a different working set, and waking it on every
/// device hotplug to hand it a full device inventory would be wrong for a
/// helper whose only job is to paint a ring the instant a button goes down.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RingObservation {
    /// See [`Generation`]. Pass it back to the next [`Agent::observe_action_ring`].
    pub generation: Generation,
    /// `None` is also how a dismissal arrives, so there is no "closed" message
    /// to invent.
    pub invocation: Option<ActionRingInvocation>,
}

/// A transient keyboard backlight level indicator.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklightObservation {
    /// Generation of this observation on the backlight channel.
    pub generation: Generation,
    /// Zero is off.
    pub current_level: BacklightLevel,
    /// Includes level zero.
    pub levels: u8,
    /// Whether the firmware reports a visible backlight state.
    pub visible: bool,
}

/// Observed mute state of the default microphone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MicrophoneMuteState {
    /// The indicator is disabled or the input mute state cannot be read.
    #[default]
    Unavailable,
    /// The default input reports that it is not muted.
    Unmuted,
    /// The default input reports that it is muted.
    Muted,
}

/// The mute state and presentation the overlay should currently show.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MicrophoneIndicatorObservation {
    /// Current input state.
    pub state: MicrophoneMuteState,
    /// Configured locale, or the system locale.
    pub language: Option<String>,
    /// Display options.
    pub appearance: MicrophoneIndicatorAppearance,
}

/// The agent owns how long the indicator shows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockKeyObservation {
    /// See [`Generation`]. Pass it back to the next [`Agent::observe_lock_keys`].
    pub generation: Generation,
    /// `None` is also how the indicator ends.
    pub shown: Option<LockKeyChange>,
    /// `None` to follow the overlay host's system locale.
    pub language: Option<String>,
}

/// A lock key that a keyboard reported turning on or off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockKeyChange {
    /// The key that changed.
    pub key: LockKey,
    /// Whether the key is now on.
    pub engaged: bool,
}

/// Variants are append-only because this enum crosses bincode IPC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NoticeKind {
    /// A device's battery came to need attention
    /// ([`BatteryInfo::needs_attention`]).
    LowBattery {
        /// The name the user gave the device, else the name it reports. `None` when
        /// it has neither, and the overlay names it by its kind.
        name: Option<String>,
        /// For that fallback name.
        kind: DeviceKind,
        /// The reading that made the battery low.
        battery: BatteryInfo,
    },
}

/// One notice the overlay is showing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    /// Unique among the notices of one agent run, so a notice that is still
    /// showing keeps its place while others come and go.
    pub id: u64,
    /// What the notice says.
    pub kind: NoticeKind,
}

/// The agent owns how long a notice shows: it posts the notice and removes it
/// when its time is up, so an overlay that starts or reconnects shows only what
/// is still current.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoticeObservation {
    /// See [`Generation`]. Pass it back to the next [`Agent::observe_notices`].
    pub generation: Generation,
    /// Oldest first. Empty is also how the last one ends.
    pub notices: Vec<Notice>,
    /// `None` to follow the overlay host's system locale.
    pub language: Option<String>,
}

/// Variants are append-only because this enum crosses bincode IPC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActionRingCommandError {
    /// Replaced, cancelled, expired, or never existed.
    SessionNotFound,
    /// The selected position has no action.
    SlotEmpty,
}

/// Variants are append-only because this enum crosses bincode IPC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientKind {
    /// The only kind whose declaration arms a dormant agent.
    Gui,
    /// The `openlogi` CLI reading a snapshot; served without arming.
    Cli,
    /// Served without arming — one that connects on its own is an orphan of a
    /// previous run.
    Overlay,
}

#[tarpc::service]
pub trait Agent {
    /// Method *order* is part of the wire format: tarpc generates one request
    /// enum from this trait and bincode encodes the variant index, so this
    /// method must stay **first** — and new methods must be appended at the
    /// end, never inserted — or the handshake itself stops decoding across a
    /// version skew and a mismatch can no longer be detected and reported.
    /// There is deliberately no minor version / compat negotiation: GUI and
    /// agent ship in one bundle and the agent re-execs itself when its binary
    /// is replaced, so strict equality plus a clean refusal is the whole
    /// contract (see [`PROTOCOL_VERSION`]).
    async fn protocol_version() -> u32;
    /// Accessibility / hook / autostart state for the GUI gate + settings.
    async fn status() -> AgentStatus;
    /// Latest device inventory snapshot.
    async fn inventory() -> Vec<DeviceInventory>;
    /// A saved light value that differs from the one the agent had replaces a
    /// change made on the light, as a hand edit does.
    async fn reload_config() -> Result<(), ConfigReloadError>;
    /// Apply a DPI value to `route` now (slider preview / commit).
    async fn set_dpi(route: DeviceRoute, dpi: Dpi) -> Result<(), WriteError>;
    /// Apply a lighting config to `route` now.
    async fn set_lighting(route: DeviceRoute, lighting: Lighting) -> Result<(), WriteError>;
    /// Apply a full SmartShift config to `route` now.
    async fn set_smartshift(route: DeviceRoute, status: SmartShiftStatus)
    -> Result<(), WriteError>;
    /// A permanent error (`FeatureUnsupported` / `EmptyDpiList`) reaches the GUI
    /// intact so it can stop re-probing a device that genuinely lacks the
    /// feature.
    async fn read_dpi(route: DeviceRoute) -> Result<DpiInfo, WriteError>;
    /// Read the current SmartShift config from `route`.
    async fn read_smartshift(route: DeviceRoute) -> Result<SmartShiftStatus, WriteError>;
    /// Prompts from the agent, so the system dialog names the agent — the
    /// actually-trusted binary — rather than the GUI.
    async fn request_accessibility_prompt();
    /// The agent owns all device I/O, so pairing (which opens the receiver) runs
    /// here, not in the GUI — the GUI opening a receiver channel would clash with
    /// the agent's live capture session on the same Bolt receiver.
    async fn start_pairing(selector: ReceiverSelector) -> Result<(), PairingCommandError>;
    /// Bolt: `address` is one that [`PairingPhase::Found`] lists.
    async fn pair_device(address: [u8; 6]) -> Result<(), PairingCommandError>;
    /// Abort the in-progress pairing session.
    async fn cancel_pairing() -> Result<(), PairingCommandError>;
    /// `None` when the agent's hold window elapses with no event.
    ///
    /// Superseded by [`PairingPhase`] in [`AgentSnapshot::pairing`], which the
    /// GUI observes instead — a session's progress is state, so it survives a
    /// missed poll and a reconnect. The agent still serves this faithfully; the
    /// method stays because trait order is wire format.
    async fn next_pairing() -> Option<PairingUpdate>;
    /// Appended for protocol v4. Keep future methods append-only; method order
    /// is wire-sensitive (see [`Self::protocol_version`]).
    async fn snapshot() -> AgentSnapshot;
    /// Drains the events observed since the last poll. The first poll enables
    /// monitoring; the agent auto-disables it once polls stop (the GUI closed the
    /// panel or died), so there is no explicit stop. Its position is retained
    /// before the Actions Ring methods appended by protocol v13/v14.
    async fn poll_event_monitor() -> Vec<MonitorEvent>;
    /// Apply a semantic standalone-light command to a raw HID route.
    async fn set_light(route: DeviceRoute, command: LightCommand) -> Result<(), WriteError>;
    /// Overrides a camera-linked light until the next aggregate camera-use
    /// transition.
    async fn set_light_manual_power(route: DeviceRoute, enabled: bool) -> Result<(), WriteError>;
    /// Superseded by [`Agent::observe_action_ring`], which reports the showing
    /// ring as state: an overlay that restarts mid-ring then paints the live one
    /// instead of having missed its invocation. The method stays because trait
    /// order is wire format.
    async fn next_action_ring() -> Option<ActionRingInvocation>;
    /// Releasing the held trigger chooses the slot last reported here; a changed
    /// slot also plays optional haptic feedback.
    async fn action_ring_hover(
        session_id: ActionRingSessionId,
        slot: ActionRingSlot,
    ) -> Result<(), ActionRingCommandError>;
    /// Executes the snapshotted action and consumes the session.
    async fn action_ring_activate(
        session_id: ActionRingSessionId,
        slot: ActionRingSlot,
    ) -> Result<(), ActionRingCommandError>;
    /// Close a ring without executing an action.
    async fn action_ring_cancel(session_id: ActionRingSessionId);
    /// The Actions Ring overlay latches this identity of the agent *run* and exits
    /// when it changes, so a helper orphaned by an agent restart yields the
    /// `overlay.lock` role instead of wedging its replacement out of it (#621,
    /// #644).
    ///
    /// **Frozen.** Both halves of [`Identity`] are plain `u64`s and this
    /// method's position never changes, so any past or future build can read
    /// it. New facts about the agent go on a new method or in [`AgentStatus`],
    /// never in here — an identity a helper cannot decode is an identity that
    /// cannot tell it to leave.
    async fn identity() -> Identity;
    /// The *timing* is edge-driven — the agent answers the moment one of its
    /// watchers changes something — but the *content* is always the complete
    /// current state, never a delta, so a client converges from any starting point
    /// (a fresh window, a reconnect, an agent restart) by asking once with the last
    /// generation it saw, or `0`. That is what keeps the protocol free of
    /// subscriptions, replay, and gap detection: nothing has to be remembered on
    /// either side.
    ///
    /// With nothing to report the agent answers after [`OBSERVE_HOLD`] with the
    /// unchanged state, which doubles as a liveness heartbeat — an agent that is
    /// hung rather than gone stops answering, while a dead one drops the socket.
    async fn observe(since: Generation) -> Observation;
    /// Same contract as [`Agent::observe`], over the ring's own cell.
    async fn observe_action_ring(since: Generation) -> RingObservation;
    /// Informational for an armed agent, load-bearing for a dormant one: the
    /// macOS dormancy gate arms only on [`ClientKind::Gui`]. The takeover probe
    /// never declares — it speaks only [`Agent::protocol_version`] — and so never
    /// arms.
    async fn declare_client(kind: ClientKind);
    /// Read the current HiResWheel reporting mode from `route`.
    async fn read_wheel(route: DeviceRoute) -> Result<ScrollWheelMode, WriteError>;
    /// Read the current keyboard-backlight state from `route`.
    async fn read_backlight(route: DeviceRoute) -> Result<BacklightState, WriteError>;
    /// Read the current keyboard Fn-lock state from `route`.
    async fn read_fn_lock(route: DeviceRoute) -> Result<FnLockState, WriteError>;
    /// Answers with the state the keyboard echoes back, so the GUI shows what the
    /// keyboard took rather than what it asked for.
    async fn set_fn_lock(route: DeviceRoute, fn_lock: bool) -> Result<FnLockState, WriteError>;
    /// A forgotten device then stops coming back with the next inventory. It must
    /// pair again to reach this host through that receiver. Refused with
    /// [`PairingFailure::ReceiverBusy`] while a pairing session holds the
    /// receiver, and with [`PairingFailure::ReceiverNotFound`] for a route that
    /// names no receiver slot or a receiver that is not connected.
    async fn unpair_device(route: DeviceRoute) -> Result<(), PairingFailure>;
    /// The listed rates are those of the current connection.
    async fn read_report_rate(route: DeviceRoute) -> Result<ReportRateInfo, WriteError>;
    /// A rate the mouse does not list is refused with
    /// [`WriteError::ReportRateUnsupported`] before anything is written; one it
    /// acknowledges but does not keep — an onboard profile owns the rate — with
    /// [`WriteError::ReportRateNotApplied`]. Answers with the rate the mouse reads
    /// back, which need not be `rate`.
    async fn set_report_rate(
        route: DeviceRoute,
        rate: ReportRate,
    ) -> Result<ReportRateInfo, WriteError>;
    /// A change the keyboard does not offer is refused with
    /// [`WriteError::BacklightChangeUnsupported`] before anything is written; one
    /// it acknowledges but does not keep with [`WriteError::BacklightNotApplied`].
    /// The keyboard stores the result itself, so nothing is persisted or
    /// replayed.
    async fn set_backlight(
        route: DeviceRoute,
        change: BacklightChange,
    ) -> Result<BacklightState, WriteError>;

    /// HID++ `0x1815 HostsInfo`.
    async fn read_easy_switch_hosts(route: DeviceRoute) -> Result<EasySwitchHosts, WriteError>;

    /// `slot` is zero-based. A device that cannot rename, an empty slot and a name
    /// that does not fit are refused with [`WriteError::HostRenameUnsupported`],
    /// [`WriteError::HostSlotEmpty`] and [`WriteError::HostNameRejected`] before
    /// anything is written; a name the device acknowledges but does not keep with
    /// [`WriteError::HostNameNotApplied`]. The device stores the name itself, so
    /// nothing is persisted or replayed.
    async fn rename_easy_switch_host(
        route: DeviceRoute,
        slot: HostSlot,
        name: String,
    ) -> Result<EasySwitchHosts, WriteError>;
    /// Reloads as [`Agent::reload_config`] does, except for changes made on
    /// lights. The GUI writes a light it changes, and that write already takes the
    /// change on the light. So this reload keeps such a change unless the save
    /// holds its value, the save removes the control's value, or `saved.chosen`
    /// names the control: the user set it while the light could not be written.
    /// This holds only for the file the GUI wrote: a file at another revision than
    /// `saved.revision` was edited since, and loads as [`Agent::reload_config`]
    /// loads it.
    async fn reload_saved_config(saved: SavedConfig) -> Result<(), ConfigReloadError>;
    /// Blocks until the indicator changes, at most for [`OBSERVE_HOLD`].
    async fn observe_backlight(since: Generation) -> BacklightObservation;

    /// Same contract as [`Agent::observe`].
    async fn observe_notices(since: Generation) -> NoticeObservation;

    /// Same contract as [`Agent::observe`].
    async fn observe_lock_keys(since: Generation) -> LockKeyObservation;

    /// HID++ `0x2205`. A reading outside [`PointerSpeed`]'s range comes back
    /// clamped into it.
    async fn read_pointer_speed(route: DeviceRoute) -> Result<PointerSpeed, WriteError>;
    /// Answers with the speed the mouse reads back, which need not be `speed`. The
    /// write ends precision mode on that mouse, so the pointer moves at the speed
    /// the settings app shows.
    async fn set_pointer_speed(
        route: DeviceRoute,
        speed: PointerSpeed,
    ) -> Result<PointerSpeed, WriteError>;

    /// HID++ `0x19c0`.
    async fn read_force_sensing(route: DeviceRoute) -> Result<ForceSensingInfo, WriteError>;
    /// A force outside the device's range is clamped into it. A button that does
    /// not let software change its force is refused with
    /// [`WriteError::ForceSensingUnchangeable`] before anything is written; a force
    /// the device acknowledges but does not keep with
    /// [`WriteError::ForceSensingNotApplied`]. Answers with the force the device
    /// reads back, which need not be `force`.
    async fn set_force_sensing(
        route: DeviceRoute,
        force: u16,
    ) -> Result<ForceSensingInfo, WriteError>;
    /// Read raw Disable Keys capabilities and current state for `route`.
    async fn read_disable_keys(route: DeviceRoute) -> Result<DisableKeysState, WriteError>;
    /// Replace the desired known disabled-key set for `route`.
    async fn set_disable_keys(
        route: DeviceRoute,
        desired: DisableKeysMask,
    ) -> Result<DisableKeysState, WriteError>;
    /// Unlike [`Self::reload_saved_config`], callers use this to reconcile
    /// presentation after another writer replaced the saved file.
    ///
    /// This method is appended to preserve the existing service-method order.
    async fn reload_saved_config_with_verdict(
        saved: SavedConfig,
    ) -> Result<SavedConfigVerdict, ConfigReloadError>;

    /// Read a G-series mouse's onboard memory.
    async fn read_onboard(route: DeviceRoute) -> Result<OnboardState, WriteError>;

    /// `host` is zero-based. HID++ `0x1814 ChangeHost`.
    ///
    /// The agent refuses a slot beyond the device's channel count with
    /// [`WriteError::HostOutOfRange`], and a slot `0x1815 HostsInfo` reports
    /// as unpaired with [`WriteError::HostSlotEmpty`]; nothing is written
    /// then. `Ok` means the device already used `host` or the fire-and-forget
    /// write was issued. It does not mean the device arrived: once the write
    /// takes effect, its radio link has left this computer.
    async fn switch_host(route: DeviceRoute, host: HostSlot) -> Result<(), WriteError>;

    /// HID++ `0x8300`.
    async fn read_sidetone(route: DeviceRoute) -> Result<SidetoneLevel, WriteError>;
    /// Answers with the level the headset confirms, which need not be `level`. The
    /// headset keeps it across power cycles, so nothing is saved to the config.
    async fn set_sidetone(
        route: DeviceRoute,
        level: SidetoneLevel,
    ) -> Result<SidetoneLevel, WriteError>;

    /// The agent creates the machine key on first use, so this works before
    /// pairing is opened or Flow enabled.
    async fn read_flow_identity() -> Result<FlowIdentity, FlowPairingCommandError>;
    /// While pairing is open, this computer appears in the nearby list of other
    /// computers with pairing open, and accepts one of them pairing with it.
    /// Pairing closes itself after ten minutes without an attempt; calling this
    /// again while it is open keeps it open and changes nothing else.
    async fn start_flow_pairing() -> Result<(), FlowPairingCommandError>;
    /// Refused while another attempt runs; after [`FlowPairingPhase::Paired`] or
    /// [`FlowPairingPhase::Failed`] it starts a new attempt.
    async fn pair_flow_peer(target: FlowPairTarget) -> Result<(), FlowPairingCommandError>;
    /// The user confirmed that both computers show the same code.
    async fn confirm_flow_pairing() -> Result<(), FlowPairingCommandError>;
    /// Tells the other computer the user cancelled, or dismisses the result of an
    /// ended attempt. Pairing stays open and shows the nearby computers again.
    async fn cancel_flow_pairing() -> Result<(), FlowPairingCommandError>;
    /// Cancels an attempt in progress.
    async fn stop_flow_pairing();
    /// Releasing the held trigger then cancels instead of choosing the slot last
    /// reported by [`Agent::action_ring_hover`].
    async fn action_ring_unhover(
        session_id: ActionRingSessionId,
    ) -> Result<(), ActionRingCommandError>;

    /// Wait for the microphone state or presentation to differ from `previous`.
    /// Returns the current observation after a bounded reconciliation interval.
    /// `Unavailable` means disabled or unreadable and must hide the badge.
    async fn microphone_indicator(
        previous: MicrophoneIndicatorObservation,
    ) -> MicrophoneIndicatorObservation;

    /// Read the input gain of the microphone on `route` (field 1 of HID++
    /// `0x8370`).
    async fn read_mic_gain(route: DeviceRoute) -> Result<MicGain, WriteError>;
    /// Write the input gain of the microphone on `route` now and answer with
    /// the gain the microphone confirms. The microphone keeps it, so nothing
    /// is saved to the config.
    async fn set_mic_gain(route: DeviceRoute, gain: MicGain) -> Result<MicGain, WriteError>;
    /// Read whether the microphone on `route` is muted (field 0 of HID++
    /// `0x8370`).
    async fn read_mic_mute(route: DeviceRoute) -> Result<bool, WriteError>;
    /// Mute (`true`) or unmute (`false`) the microphone on `route` now and
    /// answer with the state the microphone confirms. The microphone keeps
    /// it, so nothing is saved to the config.
    async fn set_mic_mute(route: DeviceRoute, mute: bool) -> Result<bool, WriteError>;

    /// Read the headphone output level of the microphone on `route` (HID++
    /// `0x8360`).
    async fn read_headphone_volume(route: DeviceRoute) -> Result<HeadphoneVolume, WriteError>;
    /// Write the headphone output level of the microphone on `route` now and
    /// answer with the level the microphone confirms. The microphone keeps
    /// it, so nothing is saved to the config.
    async fn set_headphone_volume(
        route: DeviceRoute,
        volume: HeadphoneVolume,
    ) -> Result<HeadphoneVolume, WriteError>;
    /// Read the polar pattern of the microphone on `route` (HID++ `0x8330`).
    async fn read_mic_pattern(route: DeviceRoute) -> Result<MicPattern, WriteError>;
    /// Select the polar pattern of the microphone on `route` now and answer
    /// with the pattern the microphone confirms. The microphone keeps it, so
    /// nothing is saved to the config.
    async fn set_mic_pattern(
        route: DeviceRoute,
        pattern: MicPattern,
    ) -> Result<MicPattern, WriteError>;

    /// Apply `change` to the microphone [`Microphone::id`] names and answer
    /// with what it reads back, which the next snapshot carries too.
    async fn set_microphone(
        id: String,
        change: MicrophoneChange,
    ) -> Result<Microphone, MicrophoneError>;

    /// Read what the headphone output of the microphone on `route` plays,
    /// from only the microphone to only the computer (HID++ `0x8350`).
    async fn read_mic_blend(route: DeviceRoute) -> Result<MicBlend, WriteError>;
    /// Write what the headphone output of the microphone on `route` plays now
    /// and answer with the blend the microphone confirms. The microphone
    /// keeps it, so nothing is saved to the config.
    async fn set_mic_blend(route: DeviceRoute, blend: MicBlend) -> Result<MicBlend, WriteError>;
}
