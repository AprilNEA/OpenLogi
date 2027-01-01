//! Live key capture for one keyboard: divert the bound `0x1b04` controls and
//! turn their physical edges into [`CapturedInput`] the agent can dispatch.
//!
//! [`run_keyboard_capture_session`] is the keyboard counterpart of
//! [`crate::session::gesture::run_capture_session`], and runs the same channel
//! lifecycle: one open channel, one message listener, and every diverted
//! control handed back to the firmware on shutdown. What is its own is the
//! arming — diversion on exactly the controls the caller asks for (an unbound
//! key is never diverted, so it keeps its native firmware function), kept in
//! step with that request while the session runs — and the edge decoding.
//!
//! Which controls exist is the keyboard's business: the caller names them by
//! control ID ([`ButtonId::Control`]) and this session diverts whichever of
//! them the device's own `0x1b04` table reports as divertable, so a key
//! OpenLogi has no catalog row for is captured exactly like a known one.
//!
//! A keypad's grid keys join the same session through the channel's raw-report
//! listener: the MX Creative Keypad reports them
//! on a vendor report sharing its HID++ node, which never parses as a message,
//! so they cannot ride diversion. They are observed, never armed — the session
//! writes nothing on their behalf, and only the indices named in
//! [`KeyboardWanted::grid`] emit edges.
//!
//! A G-series keyboard's gaming cluster joins the same session too. Its G-key
//! column (HID++ `0x8010`) has no per-key diversion: the session takes the
//! whole row from its onboard actions only when [`KeyboardWanted::gaming`]
//! asks for it — the user's explicit opt-in, never a saved binding — and
//! hands it back on teardown. While the row is taken, the M1–M3 (`0x8020`) and
//! MR (`0x8030`) keys report too; the session listens to the ones the owner
//! names and writes nothing for them.
//!
//! Diversion works on the key's *control* — the printed media/shortcut
//! function — so it fires when Fn-lock is off (or via Fn+key when it is on).
//! The plain F1–F12 codes of an Fn-locked row travel the ordinary HID keyboard
//! interface and never reach `0x1b04`.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU8;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use hidpp::feature::CreatableFeature as _;
use hidpp::feature::gaming_g_keys::{GKeys, GamingGKeysEvent, GamingGKeysFeature};
use hidpp::feature::gaming_m_keys::{self, GamingMKeysEvent, MKeys};
use hidpp::feature::macro_record::{self, MacroRecordEvent};
use hidpp::feature::multi_roller::{
    MultiRollerFeature, RollerId, RollerReportingMode, RollerRotation,
};
use hidpp::protocol::{
    DeviceIndex,
    v20::{self, FeatureIndex},
};
use openlogi_core::binding::{ButtonId, GKey, GridKey, ModeKey, Rotary};
use openlogi_core::hid::{DialpadDescriptor, HidppOperation, paired_dialpad};
use tokio::sync::{mpsc, oneshot, watch};
use tracing::{debug, info, warn};

use crate::keypad_vendor::{VendorFunction, input_payload};

use hidpp::feature::root::RootFeature;

use super::capture::{
    ArmedCapture, CaptureHost, CaptureListeners, Liveness, ReportingChangeStream, arm_listening,
    open_device, read_until_stopped, run_listening,
};
use super::capture_restore::{
    ArmedReporting, CaptureRestorePlan, CaptureSessionStop, DivertedControls, GKeysRestore,
    RollerRestore, divert_keyboard_key,
};
use super::gesture::{
    CaptureError, CaptureSessionFailure, CaptureSessionOutcome, CapturedInput,
    PendingCaptureRestore, enumerate_controls,
};
use crate::channel::route::DeviceRoute;
use crate::inventory::went_unanswered;
use crate::{ChannelRegistry, SharedChannel};

use crate::reprog_controls::{self, CidInfo, ControlId, RawControlEvent, ReprogControlsV4};

/// Controls that are never diverted as keyboard keys, whatever a binding says.
///
/// - `0x00d1`–`0x00d3`, the Easy-Switch host keys: the host-switch session
///   owns their diversion on the same channel, and a second owner would read
///   its diverted state back as "original" and dispatch every press twice.
/// - `0x0050`/`0x0051`, the primary clicks of a keyboard with a built-in
///   touchpad: swallowing them would leave the user without a pointer, the
///   same reason the mouse hook never suppresses them.
///
/// The config layer still accepts these names — a file is not invalid for
/// naming a control — so the policy lives here, next to the hardware write,
/// and is applied again by the orchestrator so a binding that names only
/// reserved controls publishes no session at all.
pub const RESERVED_KEYBOARD_CONTROLS: [u16; 5] = [
    reprog_controls::control_ids::HOST_SWITCH_CHANNEL_1.0,
    reprog_controls::control_ids::HOST_SWITCH_CHANNEL_2.0,
    reprog_controls::control_ids::HOST_SWITCH_CHANNEL_3.0,
    0x0050,
    0x0051,
];

/// Whether `cid` is one of the [`RESERVED_KEYBOARD_CONTROLS`].
#[must_use]
pub fn is_reserved_keyboard_control(cid: u16) -> bool {
    RESERVED_KEYBOARD_CONTROLS.contains(&cid)
}

/// Which keys the keyboard session captures, by the plane each reports on.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct KeyboardWanted {
    /// `0x1b04` controls to divert. Controls the device
    /// doesn't expose (or can't divert) are skipped, so a partially-supported
    /// keyboard degrades per key rather than failing whole.
    pub controls: BTreeSet<ControlId>,
    /// Keypad grid keys to observe.
    pub grid: BTreeSet<GridKey>,
    /// What to do with the G-series gaming cluster.
    pub gaming: GamingWanted,
    /// Dialpad rotary controls to divert over `0x4610` MultiRoller. Only a
    /// known dialpad ([`DeviceRoute::dialpad`], or [`paired_dialpad`] for
    /// the model IDs a device behind a receiver reports) says which roller is
    /// which control; on any other device they are skipped with a debug log.
    ///
    /// [`DeviceRoute::dialpad`]: openlogi_core::hid::DeviceRoute::dialpad
    /// [`paired_dialpad`]: openlogi_core::hid::paired_dialpad
    pub rotary: BTreeSet<Rotary>,
}

/// What a session does with a G-series keyboard's gaming cluster.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GamingWanted {
    /// Take the whole `0x8010` G-key row from its onboard actions. Every
    /// G-key then reports as [`ButtonId::g_key`], bound or not.
    pub take_g_row: bool,
    /// The M1–M3 / MR keys whose presses to report. They report only while
    /// the row is taken.
    pub mode_keys: BTreeSet<ModeKey>,
}

/// Capture the requested keyboard controls on `route` until `host.shutdown`
/// resolves.
///
/// The session follows every new value of `wanted` in place and does not write
/// a control that stays. A per-app binding change therefore costs a few writes
/// instead of a full re-arm, during which every key would run its native
/// function (#2140).
///
/// Runs on the exact channel currently published by `host.registry`. A
/// registry miss returns [`CaptureError::DeviceNotFound`] without falling back
/// to route enumeration/opening; the agent watcher retries after a later
/// inventory publication.
pub async fn run_keyboard_capture_session(
    route: DeviceRoute,
    wanted: watch::Receiver<KeyboardWanted>,
    mut host: CaptureHost<'_>,
) -> Result<CaptureSessionOutcome, CaptureSessionFailure> {
    // Held until the keys are handed back. Waiting for it lets a leak release
    // that is still running on this keyboard finish before a key is diverted.
    let ownership = host.registry.key_ownership(&route);
    let _keys = read_until_stopped(&mut host.shutdown, async {
        Ok(ownership.lock_owned().await)
    })
    .await?;
    let shared = host.channel_for(&route)?;
    let (armed, listeners) = arm_keyboard(
        &shared,
        wanted,
        &host.sink,
        host.registry,
        &mut host.shutdown,
    )
    .await?;
    Ok(run_listening(shared, armed, listeners, host).await)
}

/// The session listens before its first diversion write: a dialpad roller
/// reports a turn as soon as the firmware has diverted it, which can be
/// before that write's reply arrives — or while the next roller is being
/// diverted. Those reports reach `sink` like any later one.
///
/// A stop on `shutdown` ends arming before the first divert. After that, the
/// caller hears it once the keys are armed.
async fn arm_keyboard(
    shared: &SharedChannel,
    wanted: watch::Receiver<KeyboardWanted>,
    sink: &mpsc::UnboundedSender<CapturedInput>,
    registry: &ChannelRegistry,
    shutdown: &mut oneshot::Receiver<CaptureSessionStop>,
) -> Result<(ArmedKeys, CaptureListeners), CaptureSessionFailure> {
    let armed = read_until_stopped(shutdown, read_keyboard(shared, wanted)).await?;
    arm_listening(armed, shared, sink, registry).await
}

/// Diverts no key and no roller yet.
async fn read_keyboard(
    shared: &SharedChannel,
    wanted: watch::Receiver<KeyboardWanted>,
) -> Result<ArmedKeys, CaptureError> {
    let mut device = open_device(shared).await?;
    let root = device.root();
    // A G713 has the gaming cluster and no `0x1b04` at all: its controls are
    // then simply never divertable.
    let controls = root
        .get_feature(reprog_controls::FEATURE_ID)
        .await?
        .map(|info| {
            ReprogControlsV4::new(
                Arc::clone(shared.channel()),
                shared.device_index(),
                info.index,
            )
        });
    let table = match &controls {
        Some(rc) => enumerate_controls(rc).await?,
        None => Vec::new(),
    };
    let rollers = arm_rollers(shared, &mut device).await?;
    Ok(ArmedKeys {
        controls: controls.map(DivertedControls::new),
        table,
        keys: Arc::default(),
        grid: Arc::default(),
        root,
        shared: shared.clone(),
        gaming: Arc::default(),
        rollers,
        wanted,
    })
}

/// Resolve a dialpad's `0x4610` rollers to its rotary controls. Writes
/// nothing: a roller is diverted only once a binding wants it. `None` when
/// the device is no known dialpad or lacks the feature. A roller the device
/// gives no resolution for is left out, so it stays native: its increments
/// cannot be told from whole steps.
async fn arm_rollers(
    shared: &SharedChannel,
    device: &mut hidpp::device::Device,
) -> Result<Option<ArmedRollers>, CaptureError> {
    let routed = shared.route().dialpad();
    if routed.is_none() && shared.device_index() == DeviceIndex::DIRECT {
        return Ok(None);
    }
    let Some(info) = device
        .root()
        .get_feature(MultiRollerFeature::ID)
        .await
        .map_err(CaptureError::from)?
    else {
        if routed.is_some() {
            warn!("dialpad exposes no 0x4610 MultiRoller — dial and roller stay native");
        }
        return Ok(None);
    };
    // A receiver slot names no product, so a device with rollers is asked.
    let dialpad = match routed {
        Some(dialpad) => dialpad,
        None => match reported_dialpad(device).await? {
            Some(dialpad) => dialpad,
            None => return Ok(None),
        },
    };
    let feature = MultiRollerFeature::new(
        Arc::clone(shared.channel()),
        shared.device_index(),
        info.index,
    );
    let mut rollers = BTreeMap::new();
    for (rotary, id) in [
        (Rotary::Dial, dialpad.dial_roller),
        (Rotary::Roller, dialpad.roller_roller),
    ] {
        let id = RollerId(id);
        let reported = match feature.get_roller_capabilities(id).await {
            Ok(caps) => NonZeroU8::new(caps.increments_per_revolution),
            // Nothing is known of the roller yet: arming again asks again.
            Err(error) if went_unanswered(&error) => return Err(error.into()),
            Err(error) => {
                debug!(?rotary, ?error, "roller refused its capabilities");
                None
            }
        };
        if let Some(per_revolution) = reported {
            rollers.insert(rotary, (id, per_revolution));
        } else {
            warn!(
                ?rotary,
                "dialpad gives no resolution for it — it stays native"
            );
        }
    }
    Ok(Some(ArmedRollers {
        feature,
        feature_index: info.index,
        rollers,
        dispatch: Arc::default(),
    }))
}

/// The known dialpad the device says it is through `0x0003`. A session has
/// no wireless PID to offer: it asks the device itself.
async fn reported_dialpad(
    device: &mut hidpp::device::Device,
) -> Result<Option<&'static DialpadDescriptor>, CaptureError> {
    let reported = crate::write::device_information(device, HidppOperation::ResolveFeature)
        .await
        .map_err(|error| CaptureError::Hidpp(error.to_string()))?;
    Ok(reported.and_then(|reported| paired_dialpad(None, &reported.model_id)))
}

/// A dialpad's `0x4610` rollers, and which of its rotary controls the session
/// diverted.
struct ArmedRollers {
    feature: MultiRollerFeature,
    feature_index: FeatureIndex,
    /// Each rotary control's roller and its increments per revolution.
    rollers: BTreeMap<Rotary, (RollerId, NonZeroU8)>,
    /// Every roller whose diversion may have been written, and what the report
    /// handler dispatches its turns as.
    dispatch: Arc<Mutex<BTreeMap<RollerId, (Rotary, NonZeroU8)>>>,
}

impl ArmedRollers {
    fn dispatch(&self) -> MutexGuard<'_, BTreeMap<RollerId, (Rotary, NonZeroU8)>> {
        self.dispatch.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Hand back the rotary controls `wanted` drops, then divert the ones it
    /// adds. A control in both is not written.
    async fn follow(&mut self, wanted: &BTreeSet<Rotary>) -> Result<(), CaptureError> {
        let hand_back: Vec<RollerId> = self
            .dispatch()
            .iter()
            .filter(|(_, (rotary, _))| !wanted.contains(rotary))
            .map(|(&id, _)| id)
            .collect();
        for id in hand_back {
            self.feature
                .set_mode(id, RollerReportingMode::Native)
                .await
                .map_err(CaptureError::from)?;
            // Forgotten only once the firmware has it back.
            self.dispatch().remove(&id);
        }
        for (&rotary, &(id, per_revolution)) in &self.rollers {
            if !wanted.contains(&rotary) || self.dispatch().contains_key(&id) {
                continue;
            }
            // Recorded before the write, so a transport failure still hands
            // it back, and a turn reported before the reply reaches the
            // session's listener, which is already installed (see
            // `arm_keyboard`).
            self.dispatch().insert(id, (rotary, per_revolution));
            self.feature
                .set_mode(id, RollerReportingMode::Diverted)
                .await
                .map_err(CaptureError::from)?;
        }
        Ok(())
    }

    fn diverted_ids(&self) -> Vec<RollerId> {
        self.dispatch().keys().copied().collect()
    }
}

/// Decode a channel message into a [`RollerRotation`] when it is the
/// unsolicited `0x4610` rotation event (function `0`, software id `0`) for
/// `(device_index, feature_index)`.
fn decode_rotation(
    msg: &v20::Message,
    device_index: DeviceIndex,
    feature_index: FeatureIndex,
) -> Option<RollerRotation> {
    let header = msg.header();
    (header.device_index == device_index
        && header.feature_index == feature_index
        && header.software_id.to_lo() == 0
        && header.function_id.to_lo() == 0)
        .then(|| RollerRotation::from_payload(&msg.extend_payload()))
}

/// The report handler reads it on the channel's read thread while a divert-set
/// change updates it, so the session and the handler share it behind a
/// `Mutex`.
#[derive(Debug, Default)]
struct DivertedKeys {
    controls: BTreeSet<ControlId>,
    held: BTreeSet<ControlId>,
}

impl DivertedKeys {
    /// Unchanged snapshots are deliberately silent.
    fn report(&mut self, cids: &[ControlId], sink: &mpsc::UnboundedSender<CapturedInput>) {
        for &cid in &self.controls {
            let button = ButtonId::control(cid.0);
            let now = cids.contains(&cid);
            let was = self.held.contains(&cid);
            if now && !was {
                let _ = sink.send(CapturedInput::ButtonDown(button));
            } else if !now && was {
                let _ = sink.send(CapturedInput::ButtonUp(button));
            }
            if now {
                self.held.insert(cid);
            } else {
                self.held.remove(&cid);
            }
        }
    }

    /// A press still held gets no release edge: the binding change that
    /// removed the key also cancels the owner's input lifecycles.
    fn remove(&mut self, cid: ControlId) {
        self.controls.remove(&cid);
        self.held.remove(&cid);
    }
}

/// A key in both sets is not written: it stays diverted, so it never runs its
/// native function in between.
#[derive(Debug, Default, PartialEq, Eq)]
struct DivertChange {
    hand_back: Vec<ControlId>,
    divert: Vec<ControlId>,
}

impl DivertChange {
    fn between(
        diverted: &BTreeSet<ControlId>,
        wanted: &BTreeSet<ControlId>,
        table: &[CidInfo],
    ) -> Self {
        Self {
            hand_back: diverted.difference(wanted).copied().collect(),
            divert: wanted
                .difference(diverted)
                .copied()
                .filter(|&cid| can_divert(cid, table))
                .collect(),
        }
    }

    fn writes_nothing(&self) -> bool {
        self.hand_back.is_empty() && self.divert.is_empty()
    }
}

fn can_divert(cid: ControlId, table: &[CidInfo]) -> bool {
    if is_reserved_keyboard_control(cid.0) {
        warn!(
            cid = format_args!("{:#06x}", cid.0),
            "reserved control requested as a keyboard key — left native"
        );
        return false;
    }
    let divertable = table
        .iter()
        .any(|c| c.cid == cid && c.flags.is_divertable());
    if !divertable {
        debug!(
            cid = format_args!("{:#06x}", cid.0),
            "bound key not divertable on this keyboard — left native"
        );
    }
    divertable
}

const GRID_ID_LIST: u8 = 0x01;

/// The MX Creative Keypad's framing, hardware-verified 2026-10: a 32-byte
/// report `13 ff 02 00 [seq] 01 [id, …]` (channel framing owned by
/// [`crate::keypad_vendor`]) whose NUL-terminated payload lists every grid key
/// held *now* — a press names the key, the release that follows names none,
/// and a chord names every held key in one frame. `seq` is a rolling counter
/// (`c0`…`cf` on a live capture) that carries no edge of its own; the
/// reference decoder (`node-logitech-mx-creative-console`) reads the payload
/// the same way.
fn grid_key_frame(bytes: &[u8]) -> Option<impl Iterator<Item = u8> + '_> {
    match input_payload(bytes, VendorFunction::GridKeys)? {
        [_seq, GRID_ID_LIST, ids @ ..] if !ids.is_empty() => {
            Some(ids.iter().copied().take_while(|id| *id != 0))
        }
        _ => None,
    }
}

/// Unbound indices never enter the state, so their firmware function is all
/// they do.
fn emit_grid_edges(
    down: &mut BTreeSet<GridKey>,
    bytes: &[u8],
    grid: &BTreeSet<GridKey>,
    sink: &mpsc::UnboundedSender<CapturedInput>,
) {
    let Some(ids) = grid_key_frame(bytes) else {
        return;
    };
    let held: BTreeSet<GridKey> = ids
        .filter_map(GridKey::from_index)
        .filter(|key| grid.contains(key))
        .collect();
    for &key in down.difference(&held) {
        let _ = sink.send(CapturedInput::ButtonUp(ButtonId::grid(key)));
    }
    for &key in held.difference(down) {
        let _ = sink.send(CapturedInput::ButtonDown(ButtonId::grid(key)));
    }
    *down = held;
}

/// Shared like [`DivertedKeys`]. No firmware state is owned here — these keys
/// report whatever the binding does.
#[derive(Debug, Default)]
struct GridKeys {
    buttons: BTreeSet<GridKey>,
    held: BTreeSet<GridKey>,
}

impl GridKeys {
    fn report(&mut self, bytes: &[u8], sink: &mpsc::UnboundedSender<CapturedInput>) {
        emit_grid_edges(&mut self.held, bytes, &self.buttons, sink);
    }

    /// A held key that left the set gets no release edge, as in
    /// [`DivertedKeys::remove`].
    fn follow(&mut self, wanted: &BTreeSet<GridKey>) {
        self.buttons.clone_from(wanted);
        self.held.retain(|key| wanted.contains(key));
    }
}

/// `None` for a feature the keyboard lacks.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct GamingFeatures {
    m_keys: Option<FeatureIndex>,
    macro_record: Option<FeatureIndex>,
}

/// A write passes through an owed state while it is in flight and stays there
/// when it fails, since a transport failure does not prove the firmware
/// ignored it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum GRow {
    /// Nothing has asked for the gaming cluster.
    #[default]
    NotLookedUp,
    NoGKeys,
    Free {
        index: FeatureIndex,
    },
    TakeOwed {
        index: FeatureIndex,
    },
    /// The firmware reports the row instead of running its onboard actions.
    Taken {
        index: FeatureIndex,
    },
    ReleaseOwed {
        index: FeatureIndex,
    },
}

impl GRow {
    fn index(self) -> Option<FeatureIndex> {
        match self {
            Self::NotLookedUp | Self::NoGKeys => None,
            Self::Free { index }
            | Self::TakeOwed { index }
            | Self::Taken { index }
            | Self::ReleaseOwed { index } => Some(index),
        }
    }

    /// The firmware has been asked to report the row. Its reports dispatch
    /// from before the take lands, so the first one is not dropped, and a wake
    /// takes it again. A row being handed back does neither: the owner no
    /// longer wants it, and a press it dispatched would lose its release once
    /// the firmware has the row back.
    fn claimed(self) -> Option<FeatureIndex> {
        match self {
            Self::TakeOwed { index } | Self::Taken { index } => Some(index),
            Self::NotLookedUp | Self::NoGKeys | Self::Free { .. } | Self::ReleaseOwed { .. } => {
                None
            }
        }
    }

    /// The firmware may hold the row in these states, so teardown hands it
    /// back.
    fn owed(self) -> Option<FeatureIndex> {
        self.release().map(RowWrite::index)
    }

    fn take(self) -> Option<RowWrite> {
        match self {
            Self::Free { index } | Self::TakeOwed { index } | Self::ReleaseOwed { index } => {
                Some(RowWrite::Take { index })
            }
            Self::NotLookedUp | Self::NoGKeys | Self::Taken { .. } => None,
        }
    }

    fn release(self) -> Option<RowWrite> {
        match self {
            Self::TakeOwed { index } | Self::Taken { index } | Self::ReleaseOwed { index } => {
                Some(RowWrite::Release { index })
            }
            Self::NotLookedUp | Self::NoGKeys | Self::Free { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowWrite {
    Take { index: FeatureIndex },
    Release { index: FeatureIndex },
}

impl RowWrite {
    fn index(self) -> FeatureIndex {
        match self {
            Self::Take { index } | Self::Release { index } => index,
        }
    }

    /// The row is owed before the write is sent, so a failed one is still
    /// handed back.
    fn owed(self) -> GRow {
        match self {
            Self::Take { index } => GRow::TakeOwed { index },
            Self::Release { index } => GRow::ReleaseOwed { index },
        }
    }

    fn landed(self) -> GRow {
        match self {
            Self::Take { index } => GRow::Taken { index },
            Self::Release { index } => GRow::Free { index },
        }
    }
}

/// Shared like [`DivertedKeys`].
#[derive(Debug, Default)]
struct GamingKeys {
    row: GRow,
    features: GamingFeatures,
    mode_keys: BTreeSet<ModeKey>,
    g_held: GKeys,
    m_held: MKeys,
    mr_held: bool,
    /// `None` until the session listens.
    sink: Option<mpsc::UnboundedSender<CapturedInput>>,
}

impl GamingKeys {
    fn report(
        &mut self,
        msg: &v20::Message,
        device_index: DeviceIndex,
        sink: &mpsc::UnboundedSender<CapturedInput>,
    ) {
        let header = msg.header();
        if header.device_index != device_index || header.software_id.to_lo() != 0 {
            return;
        }
        let index = Some(header.feature_index);
        let function = header.function_id.to_lo();
        let payload = msg.extend_payload();
        if index == self.row.index() {
            if let Some(GamingGKeysEvent::Held(held)) = GamingGKeysEvent::decode(function, &payload)
            {
                self.on_g_keys(held, sink);
            }
        } else if index == self.features.m_keys {
            if let Some(GamingMKeysEvent::Held(held)) = GamingMKeysEvent::decode(function, &payload)
            {
                self.on_m_keys(held, sink);
            }
        } else if index == self.features.macro_record
            && let Some(MacroRecordEvent::Held(held)) = MacroRecordEvent::decode(function, &payload)
        {
            self.on_macro_record(held, sink);
        }
    }

    fn on_g_keys(&mut self, held: GKeys, sink: &mpsc::UnboundedSender<CapturedInput>) {
        let held = if self.row.claimed().is_some() {
            held
        } else {
            GKeys::empty()
        };
        for key in GKey::ALL {
            let bit = GKeys::from_bits_retain(1 << (key.number() - 1));
            edge(
                self.g_held.contains(bit),
                held.contains(bit),
                ButtonId::g_key(key),
                sink,
            );
        }
        self.g_held = held;
    }

    fn on_m_keys(&mut self, held: MKeys, sink: &mpsc::UnboundedSender<CapturedInput>) {
        for (key, bit) in [
            (ModeKey::M1, MKeys::M1),
            (ModeKey::M2, MKeys::M2),
            (ModeKey::M3, MKeys::M3),
        ] {
            let now = held.contains(bit) && self.mode_keys.contains(&key);
            edge(self.m_held.contains(bit), now, ButtonId::ModeKey(key), sink);
            self.m_held.set(bit, now);
        }
    }

    fn on_macro_record(&mut self, held: bool, sink: &mpsc::UnboundedSender<CapturedInput>) {
        let now = held && self.mode_keys.contains(&ModeKey::MacroRecord);
        edge(
            self.mr_held,
            now,
            ButtonId::ModeKey(ModeKey::MacroRecord),
            sink,
        );
        self.mr_held = now;
    }

    /// A held G-key gets no release edge once the row stops dispatching, as in
    /// [`DivertedKeys::remove`].
    fn set_row(&mut self, row: GRow) {
        self.row = row;
        if row.claimed().is_none() {
            self.g_held = GKeys::empty();
        }
    }

    /// A held key that leaves the set gets no release edge, as in
    /// [`DivertedKeys::remove`].
    fn follow(&mut self, wanted: &BTreeSet<ModeKey>) {
        self.mode_keys.clone_from(wanted);
        for (key, bit) in [
            (ModeKey::M1, MKeys::M1),
            (ModeKey::M2, MKeys::M2),
            (ModeKey::M3, MKeys::M3),
        ] {
            if !wanted.contains(&key) {
                self.m_held.remove(bit);
            }
        }
        self.mr_held &= wanted.contains(&ModeKey::MacroRecord);
    }

    /// A power-cycled keyboard reports the keys up again only as a state with
    /// nothing held, which would be no edge from a stale held state, so the
    /// next press would be swallowed. With the row taken the interruption is
    /// sent even when nothing was held: the keyboard is back on M1, so the
    /// profile the agent selected for G1–G5 starts over.
    fn interrupt(&mut self) {
        let held = !self.g_held.is_empty() || !self.m_held.is_empty() || self.mr_held;
        if (held || self.row.claimed().is_some())
            && let Some(sink) = &self.sink
        {
            let _ = sink.send(CapturedInput::Interrupted);
        }
        self.g_held = GKeys::empty();
        self.m_held = MKeys::empty();
        self.mr_held = false;
    }
}

fn edge(was: bool, now: bool, button: ButtonId, sink: &mpsc::UnboundedSender<CapturedInput>) {
    if now && !was {
        let _ = sink.send(CapturedInput::ButtonDown(button));
    } else if was && !now {
        let _ = sink.send(CapturedInput::ButtonUp(button));
    }
}

struct ArmedKeys {
    controls: Option<DivertedControls>,
    /// Read once at arming, so a divert-set change writes only the keys that
    /// change.
    table: Vec<CidInfo>,
    keys: Arc<Mutex<DivertedKeys>>,
    grid: Arc<Mutex<GridKeys>>,
    /// For looking up the gaming cluster the first time the owner asks for it.
    root: Arc<RootFeature>,
    shared: SharedChannel,
    gaming: Arc<Mutex<GamingKeys>>,
    /// A dialpad's rollers, when the device is one.
    rollers: Option<ArmedRollers>,
    /// [`ArmedCapture::retarget`] marks a value seen when it applies it.
    wanted: watch::Receiver<KeyboardWanted>,
}

impl ArmedKeys {
    /// Recovered even if a prior holder panicked — every critical section is
    /// panic-free, so the data is consistent.
    fn keys(&self) -> MutexGuard<'_, DivertedKeys> {
        self.keys.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn grid(&self) -> MutexGuard<'_, GridKeys> {
        self.grid.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn gaming(&self) -> MutexGuard<'_, GamingKeys> {
        self.gaming.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The row is taken only from a keyboard whose column OpenLogi models
    /// whole; a longer one would silence keys nothing can bind.
    async fn follow_gaming(&mut self, wanted: &GamingWanted) -> Result<(), CaptureError> {
        if *wanted != GamingWanted::default() && self.gaming().row == GRow::NotLookedUp {
            let root = Arc::clone(&self.root);
            let index = |id| {
                let root = Arc::clone(&root);
                async move { Ok::<_, CaptureError>(root.get_feature(id).await?.map(|info| info.index)) }
            };
            let g_keys = index(GamingGKeysFeature::ID).await?;
            let features = GamingFeatures {
                m_keys: index(gaming_m_keys::FEATURE_ID).await?,
                macro_record: index(macro_record::FEATURE_ID).await?,
            };
            let mut gaming = self.gaming();
            gaming.features = features;
            gaming.set_row(g_keys.map_or(GRow::NoGKeys, |index| GRow::Free { index }));
        }
        // Mode keys report only while the row is taken, so they can follow
        // the new set ahead of the row's write.
        self.gaming().follow(&wanted.mode_keys);
        let row = self.gaming().row;
        let write = match (wanted.take_g_row, row) {
            (false, _) => row.release(),
            (true, GRow::Free { index }) => {
                let count = self.g_key_feature(index).key_count().await?;
                if usize::from(count) > GKey::ALL.len() {
                    warn!(
                        count,
                        "G-key column longer than OpenLogi models — left onboard"
                    );
                    None
                } else {
                    row.take()
                }
            }
            (true, _) => row.take(),
        };
        if let Some(write) = write {
            let feature = self.g_key_feature(write.index());
            self.gaming().set_row(write.owed());
            match write {
                RowWrite::Take { .. } => feature.take_row().await?,
                RowWrite::Release { .. } => feature.release_row().await?,
            }
            self.gaming().set_row(write.landed());
        }
        if wanted.take_g_row && row == GRow::NoGKeys {
            debug!("G-key row requested on a keyboard without 0x8010 — nothing to take");
        }
        Ok(())
    }

    fn g_key_feature(&self, index: FeatureIndex) -> GamingGKeysFeature {
        GamingGKeysFeature::new(
            Arc::clone(self.shared.channel()),
            self.shared.device_index(),
            index,
        )
    }

    async fn apply(&mut self, change: DivertChange) -> Result<(), CaptureError> {
        // An empty `0x1b04` table never yields a change, so a change always
        // has the feature it writes through.
        let Some(controls) = self.controls.as_mut() else {
            return Ok(());
        };
        for cid in change.hand_back {
            controls.hand_back(cid, self.shared.route()).await?;
            self.keys
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(cid);
        }
        for cid in change.divert {
            let original = controls.feature().get_cid_reporting(cid).await?;
            // Dispatched before the write lands, so the key's first diverted
            // report is not dropped.
            self.keys
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .controls
                .insert(cid);
            controls
                .divert(
                    ArmedReporting::keyboard(cid, original),
                    divert_keyboard_key(original),
                )
                .await?;
        }
        Ok(())
    }
}

impl ArmedCapture for ArmedKeys {
    const NAME: &'static str = "keyboard key";
    const LIVENESS: Liveness = Liveness::Unwatched;

    fn log_active(&self, device_index: DeviceIndex, wake_rearm: bool) {
        info!(
            index = device_index.get(),
            keys = self.keys().controls.len(),
            grid_keys = self.grid().buttons.len(),
            g_row = self.gaming().row.owed().is_some(),
            rotary = self.rollers.as_ref().map_or(0, |r| r.dispatch().len()),
            wake_rearm,
            "keyboard key capture active"
        );
    }

    fn report_handler(
        &self,
        device_index: DeviceIndex,
        sink: mpsc::UnboundedSender<CapturedInput>,
    ) -> impl Fn(&v20::Message) + Send + Sync + 'static {
        let feature_index = self
            .controls
            .as_ref()
            .map(|controls| controls.feature().feature_index());
        let keys = Arc::clone(&self.keys);
        let gaming = Arc::clone(&self.gaming);
        self.gaming().sink = Some(sink.clone());
        let rollers = self
            .rollers
            .as_ref()
            .map(|r| (r.feature_index, Arc::clone(&r.dispatch)));
        move |msg| {
            if let Some((roller_index, dispatch)) = &rollers
                && let Some(rotation) = decode_rotation(msg, device_index, *roller_index)
            {
                let target = dispatch
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(&rotation.roller)
                    .copied();
                if let Some((rotary, per_revolution)) = target
                    && rotation.delta != 0
                {
                    let _ = sink.send(CapturedInput::Rotation {
                        rotary,
                        increments: i16::from(rotation.delta),
                        per_revolution,
                        at: Instant::now(),
                    });
                }
                return;
            }
            gaming
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .report(msg, device_index, &sink);
            let Some(RawControlEvent::DivertedButtons(cids)) = feature_index
                .and_then(|index| reprog_controls::decode_event(msg, device_index, index))
            else {
                return;
            };
            // Recover the guard even if a prior holder panicked — every
            // critical section is panic-free, so the data is consistent.
            keys.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .report(&cids, &sink);
        }
    }

    fn raw_report_handler(
        &self,
        _device_index: DeviceIndex,
        sink: mpsc::UnboundedSender<CapturedInput>,
    ) -> impl Fn(&[u8]) + Send + Sync + 'static {
        let grid = Arc::clone(&self.grid);
        move |bytes| {
            grid.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .report(bytes, &sink);
        }
    }

    fn reset_input_state(&self) {
        self.gaming().interrupt();
    }

    async fn rearm(&self, withdrawn: impl Future<Output = ()>) -> Result<(), CaptureError> {
        let mut withdrawn = std::pin::pin!(withdrawn);
        if let Some(controls) = &self.controls {
            controls.rearm(withdrawn.as_mut()).await?;
        }
        if let Some(rollers) = &self.rollers {
            for id in rollers.diverted_ids() {
                tokio::select! {
                    biased;
                    () = withdrawn.as_mut() => return Err(CaptureError::DeviceNotFound),
                    diverted = rollers
                        .feature
                        .set_mode(id, RollerReportingMode::Diverted) => diverted?,
                };
            }
        }
        // The keyboard forgets a taken row when it power-cycles. Left onboard,
        // every G-key would run its onboard action instead of its binding, so
        // a failed retake ends the session and capture arms again.
        let retake = self.gaming().row.claimed();
        if let Some(index) = retake {
            let feature = self.g_key_feature(index);
            tokio::select! {
                biased;
                () = withdrawn => return Err(CaptureError::DeviceNotFound),
                taken = feature.take_row() => taken?,
            }
        }
        Ok(())
    }

    async fn retarget_requested(&self) {
        // A clone starts at the version this session last applied, so waiting
        // on it leaves that version for `retarget` to mark seen.
        let mut request = self.wanted.clone();
        if request.changed().await.is_err() {
            // The owner is gone, and its shutdown request ends the session.
            std::future::pending::<()>().await;
        }
    }

    async fn retarget(&mut self) -> Result<(), CaptureError> {
        let wanted = self.wanted.borrow_and_update().clone();
        self.grid().follow(&wanted.grid);
        self.follow_gaming(&wanted.gaming).await?;
        let change = DivertChange::between(&self.keys().controls, &wanted.controls, &self.table);
        if !change.writes_nothing() {
            debug!(
                hand_back = change.hand_back.len(),
                divert = change.divert.len(),
                "keyboard divert set changed"
            );
        }
        self.apply(change).await?;
        if let Some(rollers) = self.rollers.as_mut() {
            return rollers.follow(&wanted.rotary).await;
        }
        if !wanted.rotary.is_empty() {
            debug!("rotary controls requested on a device without dialpad rollers — skipped");
        }
        Ok(())
    }

    fn armed_reporting(&self) -> Option<(&ReprogControlsV4, &[ArmedReporting])> {
        self.controls.as_ref()?.armed_reporting()
    }

    fn take_reporting_changes(&mut self) -> Option<ReportingChangeStream> {
        // Kept while no key is diverted too: a later divert-set change may
        // divert one.
        self.controls.as_mut()?.take_changes()
    }

    fn into_pending(self, retired: &SharedChannel) -> Option<PendingCaptureRestore> {
        let g_keys = self.gaming().row.owed().map(GKeysRestore::new);
        let rollers = self
            .rollers
            .and_then(|r| RollerRestore::new(r.feature_index, r.diverted_ids()));
        PendingCaptureRestore::new(
            retired,
            CaptureRestorePlan {
                reprog: self.controls.and_then(DivertedControls::into_restore),
                g_keys,
                rollers,
                ..Default::default()
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::scripted::{
        ScriptedRawHidChannel, feature_error, ping_reply, scripted_channel,
    };
    use hidpp::feature::device_information::DeviceInformationFeature;
    use openlogi_core::binding::{GridKey, KNOWN_CONTROLS};

    /// The `0x4610` rollers a session resolves for a device in pairing slot 3
    /// of a Bolt receiver that reports `model_id` through `0x0003`, with or
    /// without `MultiRoller`, and how many `0x0003` lookups and reads the
    /// session sent.
    async fn rollers_behind_a_receiver(
        model_id: u16,
        has_rollers: bool,
    ) -> (Option<BTreeMap<Rotary, (RollerId, NonZeroU8)>>, usize) {
        let (resolved, info_requests) =
            rollers_answering(model_id, has_rollers, |request, mut reply| {
                reply[4] = if request[4] == 1 { 0xb4 } else { 0x28 };
                reply
            })
            .await;
        let resolved = resolved.expect("every lookup is answered");
        (resolved, info_requests)
    }

    /// [`rollers_behind_a_receiver`] on a device that answers a roller's
    /// capability read with what `capabilities` makes of the request and an
    /// empty reply to it.
    async fn rollers_answering(
        model_id: u16,
        has_rollers: bool,
        capabilities: impl Fn(&[u8], Vec<u8>) -> Vec<u8> + Send + Sync + 'static,
    ) -> (
        Result<Option<BTreeMap<Rotary, (RollerId, NonZeroU8)>>, CaptureError>,
        usize,
    ) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        const INFO_INDEX: u8 = 0x02;
        const ROLLER_INDEX: u8 = 0x0d;
        let info_requests = Arc::new(AtomicUsize::new(0));
        let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder({
            let info_requests = Arc::clone(&info_requests);
            move |request| {
                if let Some(reply) = ping_reply(request) {
                    return Some(reply);
                }
                let mut reply = vec![0; 20];
                reply[0] = 0x11;
                reply[1..4].copy_from_slice(&request[1..4]);
                match (request[2], request[3] >> 4) {
                    (0x00, 0) => {
                        reply[4] = match u16::from_be_bytes([request[4], request[5]]) {
                            DeviceInformationFeature::ID => {
                                info_requests.fetch_add(1, Ordering::Relaxed);
                                INFO_INDEX
                            }
                            MultiRollerFeature::ID if has_rollers => ROLLER_INDEX,
                            _ => 0,
                        };
                    }
                    (INFO_INDEX, 0) => {
                        info_requests.fetch_add(1, Ordering::Relaxed);
                        reply[11..13].copy_from_slice(&model_id.to_be_bytes());
                    }
                    (ROLLER_INDEX, 1) => return Some(capabilities(request, reply)),
                    _ => return None,
                }
                Some(reply)
            }
        });
        let resolved = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let shared = SharedChannel::new(
                scripted_channel(raw).await,
                DeviceRoute::Bolt {
                    receiver_uid: "AABBCC".into(),
                    slot: 3,
                },
            );
            let mut device = open_device(&shared).await.expect("the device answers");
            arm_rollers(&shared, &mut device)
                .await
                .map(|armed| armed.map(|armed| armed.rollers))
        })
        .await
        .expect("the rollers resolve before the test deadline");
        (resolved, info_requests.load(Ordering::Relaxed))
    }

    /// A Bolt route names no product, so the dialpad's own model ID says
    /// which roller is the dial.
    #[tokio::test]
    async fn a_dialpad_behind_a_receiver_resolves_its_dial_and_roller() {
        assert_eq!(
            rollers_behind_a_receiver(0xbc00, true).await.0,
            Some(BTreeMap::from([
                (Rotary::Dial, (RollerId(1), NonZeroU8::new(180).unwrap())),
                (Rotary::Roller, (RollerId(0), NonZeroU8::new(40).unwrap())),
            ]))
        );
    }

    /// The device's answer that it does not describe a roller, or describes it
    /// as having no increments, leaves that roller out; a busy device has not
    /// answered, so arming fails and asks again.
    #[tokio::test]
    async fn a_roller_without_a_resolution_is_left_out_unless_the_device_was_busy() {
        let dial_gets = |answer: fn(&[u8], Vec<u8>) -> Vec<u8>| {
            rollers_answering(0xbc00, true, move |request, mut reply| {
                if request[4] == 1 {
                    return answer(request, reply);
                }
                reply[4] = 0x28;
                reply
            })
        };
        let roller_only =
            BTreeMap::from([(Rotary::Roller, (RollerId(0), NonZeroU8::new(40).unwrap()))]);

        let (refused, _) = dial_gets(|request, _| feature_error(request, 0x02)).await;
        assert_eq!(refused.unwrap().as_ref(), Some(&roller_only));
        let (zero, _) = dial_gets(|_, reply| reply).await;
        assert_eq!(zero.unwrap().as_ref(), Some(&roller_only));
        let (busy, _) = dial_gets(|request, _| feature_error(request, 0x08)).await;
        assert!(busy.is_err(), "a busy device was taken for a refusal");
    }

    /// Rollers alone don't make a dialpad: an unknown product's stay native.
    #[tokio::test]
    async fn an_unknown_device_with_rollers_behind_a_receiver_stays_native() {
        assert_eq!(rollers_behind_a_receiver(0xb034, true).await.0, None);
    }

    /// A receiver keyboard without `0x4610` costs its session one feature
    /// lookup: it is never asked which product it is.
    #[tokio::test]
    async fn a_keyboard_without_rollers_behind_a_receiver_is_not_asked_its_model() {
        assert_eq!(rollers_behind_a_receiver(0xbc00, false).await, (None, 0));
    }

    /// The keyboard catalog names keys; the mouse capture path owns the
    /// standard-button, gesture-source and DPI-shift control families. One
    /// control must not be both, or a device would carry two `ButtonId`s for
    /// one key. The unclaimed ones remain bindable as `control:0x…`.
    #[test]
    fn keyboard_catalog_never_claims_a_mouse_owned_or_reserved_control() {
        let mouse_owned: Vec<u16> = reprog_controls::BACK_CIDS
            .into_iter()
            .chain(reprog_controls::FORWARD_CIDS)
            .chain(reprog_controls::DPI_MODE_SHIFT_CIDS)
            .chain([
                reprog_controls::GESTURE_BUTTON_CID,
                reprog_controls::HAPTIC_PANEL_CID,
            ])
            .chain(RESERVED_KEYBOARD_CONTROLS)
            .collect();
        let claimed: Vec<_> = KNOWN_CONTROLS
            .iter()
            .filter(|control| mouse_owned.contains(&control.id.raw()))
            .map(|control| control.name)
            .collect();
        assert!(claimed.is_empty(), "{claimed:?}");
    }

    fn gaming_report(index: FeatureIndex, held: &[u8]) -> v20::Message {
        let mut payload = [0u8; 16];
        payload[..held.len()].copy_from_slice(held);
        v20::Message::Long(
            v20::MessageHeader {
                device_index: DeviceIndex::DIRECT,
                feature_index: index,
                function_id: hidpp::nibble::U4::from_lo(0),
                software_id: hidpp::nibble::U4::from_lo(0),
            },
            payload,
        )
    }

    const G: FeatureIndex = FeatureIndex::new(3);
    const M: FeatureIndex = FeatureIndex::new(4);
    const MR: FeatureIndex = FeatureIndex::new(5);

    fn cluster(
        row: GRow,
        mode_keys: &[ModeKey],
    ) -> (GamingKeys, mpsc::UnboundedReceiver<CapturedInput>) {
        let (sink, inputs) = mpsc::unbounded_channel();
        let mut keys = GamingKeys {
            features: GamingFeatures {
                m_keys: Some(M),
                macro_record: Some(MR),
            },
            sink: Some(sink),
            ..GamingKeys::default()
        };
        keys.set_row(row);
        keys.follow(&mode_keys.iter().copied().collect());
        (keys, inputs)
    }

    fn report(keys: &mut GamingKeys, index: FeatureIndex, held: &[u8]) {
        let sink = keys.sink.clone().expect("cluster has a sink");
        keys.report(&gaming_report(index, held), DeviceIndex::DIRECT, &sink);
    }

    /// A session torn down while the write waits, or after it failed, still
    /// hands the row back.
    #[test]
    fn a_row_write_is_owed_back_from_before_it_is_sent() {
        let take = GRow::Free { index: G }
            .take()
            .expect("a free row can be taken");
        assert_eq!(take.owed().owed(), Some(G));
        assert_eq!(take.landed(), GRow::Taken { index: G });
        let release = take
            .landed()
            .release()
            .expect("a taken row can be handed back");
        assert_eq!(release.owed().owed(), Some(G));
        assert_eq!(release.landed(), GRow::Free { index: G });
    }

    #[test]
    fn a_failed_row_write_stays_owed_the_way_it_was_going() {
        let take = Some(RowWrite::Take { index: G });
        let release = Some(RowWrite::Release { index: G });
        // The row, then what it claims (dispatch and wake), what teardown
        // hands back, and the take and release writes from it.
        let table = [
            (GRow::NotLookedUp, None, None, None, None),
            (GRow::NoGKeys, None, None, None, None),
            (GRow::Free { index: G }, None, None, take, None),
            (GRow::TakeOwed { index: G }, Some(G), Some(G), take, release),
            (GRow::Taken { index: G }, Some(G), Some(G), None, release),
            (GRow::ReleaseOwed { index: G }, None, Some(G), take, release),
        ];
        for (row, claimed, owed, take, release) in table {
            assert_eq!(
                (row.claimed(), row.owed(), row.take(), row.release()),
                (claimed, owed, take, release),
                "{row:?}"
            );
        }
    }

    #[test]
    fn g_keys_dispatch_from_the_take_write_to_the_release_write() {
        let (mut keys, mut inputs) = cluster(GRow::Free { index: G }, &[]);
        report(&mut keys, G, &[0b001]);
        let take = keys.row.take().expect("a free row can be taken");
        keys.set_row(take.owed());
        report(&mut keys, G, &[0b010]);
        keys.set_row(take.landed());
        report(&mut keys, G, &[0b000]);
        report(&mut keys, G, &[0b100]);
        let release = keys.row.release().expect("a taken row can be handed back");
        keys.set_row(release.owed());
        report(&mut keys, G, &[0b000]);
        report(&mut keys, G, &[0b001]);
        keys.set_row(release.landed());
        report(&mut keys, G, &[0b000]);
        assert_eq!(
            drain(&mut inputs),
            vec![
                CapturedInput::ButtonDown(ButtonId::g_key(GKey::G2)),
                CapturedInput::ButtonUp(ButtonId::g_key(GKey::G2)),
                CapturedInput::ButtonDown(ButtonId::g_key(GKey::G3)),
            ]
        );
    }

    #[test]
    fn g_key_masks_emit_one_balanced_edge_per_key() {
        let (mut keys, mut inputs) = cluster(GRow::Taken { index: G }, &[]);
        report(&mut keys, G, &[0b0_0001]);
        report(&mut keys, G, &[0b0_0001]);
        report(&mut keys, G, &[0b1_0001]);
        // Bits past G5 belong to no modelled key.
        report(&mut keys, G, &[0b0_0000, 0x01]);
        assert_eq!(
            drain(&mut inputs),
            vec![
                CapturedInput::ButtonDown(ButtonId::g_key(GKey::G1)),
                CapturedInput::ButtonDown(ButtonId::g_key(GKey::G5)),
                CapturedInput::ButtonUp(ButtonId::g_key(GKey::G1)),
                CapturedInput::ButtonUp(ButtonId::g_key(GKey::G5)),
            ]
        );
    }

    #[test]
    fn an_untaken_row_and_unwanted_mode_keys_report_nothing() {
        let (mut keys, mut inputs) = cluster(GRow::Free { index: G }, &[ModeKey::M2]);
        report(&mut keys, G, &[0b1]);
        report(&mut keys, M, &[0b101]);
        report(&mut keys, MR, &[1]);
        report(&mut keys, M, &[0b111]);
        report(&mut keys, M, &[0]);
        // Another feature's report never decodes as a gaming key.
        report(&mut keys, FeatureIndex::new(9), &[0b1]);
        assert_eq!(
            drain(&mut inputs),
            vec![
                CapturedInput::ButtonDown(ButtonId::ModeKey(ModeKey::M2)),
                CapturedInput::ButtonUp(ButtonId::ModeKey(ModeKey::M2)),
            ]
        );
    }

    /// Without forgetting the held state on reconnect, the next press of that
    /// key would be no edge and its action would not run.
    #[test]
    fn a_reconnect_interrupts_held_keys_and_the_next_press_goes_down() {
        let (mut keys, mut inputs) = cluster(GRow::Taken { index: G }, &[ModeKey::MacroRecord]);
        report(&mut keys, G, &[0b10]);
        report(&mut keys, MR, &[1]);
        keys.interrupt();
        report(&mut keys, G, &[0b10]);
        report(&mut keys, MR, &[1]);
        assert_eq!(
            drain(&mut inputs),
            vec![
                CapturedInput::ButtonDown(ButtonId::g_key(GKey::G2)),
                CapturedInput::ButtonDown(ButtonId::ModeKey(ModeKey::MacroRecord)),
                CapturedInput::Interrupted,
                CapturedInput::ButtonDown(ButtonId::g_key(GKey::G2)),
                CapturedInput::ButtonDown(ButtonId::ModeKey(ModeKey::MacroRecord)),
            ]
        );
        keys.set_row(GRow::Free { index: G });
        keys.follow(&BTreeSet::new());
        keys.interrupt();
        assert_eq!(drain(&mut inputs), vec![]);
        // With the row taken a wake is reported even with nothing held: the
        // keyboard is back on M1, so the agent's selected profile starts over.
        keys.set_row(GRow::Taken { index: G });
        keys.interrupt();
        assert_eq!(drain(&mut inputs), vec![CapturedInput::Interrupted]);
    }

    #[test]
    fn keyboard_snapshots_emit_balanced_edges_without_duplicates() {
        let mut keys = DivertedKeys {
            controls: BTreeSet::from([ControlId(0x00d4), ControlId(0x0103)]),
            held: BTreeSet::new(),
        };
        let (sink, mut inputs) = mpsc::unbounded_channel();

        keys.report(&[ControlId(0x00d4)], &sink);
        keys.report(&[ControlId(0x00d4)], &sink);
        keys.report(&[ControlId(0x00d4), ControlId(0x0103)], &sink);
        keys.report(&[ControlId(0x0103)], &sink);
        keys.report(&[], &sink);

        assert_eq!(
            std::iter::from_fn(|| inputs.try_recv().ok()).collect::<Vec<_>>(),
            vec![
                CapturedInput::ButtonDown(ButtonId::control(0x00d4)),
                CapturedInput::ButtonDown(ButtonId::control(0x0103)),
                CapturedInput::ButtonUp(ButtonId::control(0x00d4)),
                CapturedInput::ButtonUp(ButtonId::control(0x0103)),
            ]
        );
    }

    #[test]
    fn a_removed_key_emits_no_edges() {
        let mut keys = DivertedKeys {
            controls: BTreeSet::from([ControlId(0x00d4)]),
            held: BTreeSet::new(),
        };
        let (sink, mut inputs) = mpsc::unbounded_channel();
        keys.report(&[ControlId(0x00d4)], &sink);
        keys.remove(ControlId(0x00d4));
        keys.report(&[], &sink);
        keys.controls.insert(ControlId(0x00d4));
        keys.report(&[ControlId(0x00d4)], &sink);

        assert_eq!(
            std::iter::from_fn(|| inputs.try_recv().ok()).collect::<Vec<_>>(),
            vec![
                CapturedInput::ButtonDown(ButtonId::control(0x00d4)),
                CapturedInput::ButtonDown(ButtonId::control(0x00d4)),
            ]
        );
    }

    fn control(cid: u16, divertable: bool) -> CidInfo {
        let flags = if divertable {
            reprog_controls::CidFlags::DIVERTABLE
        } else {
            reprog_controls::CidFlags::empty()
        };
        CidInfo {
            cid: ControlId(cid),
            task_id: reprog_controls::TaskId(0),
            flags,
            position: 0,
            group: 0,
            group_mask: reprog_controls::GroupMask(0),
        }
    }

    fn keys(cids: &[u16]) -> BTreeSet<ControlId> {
        cids.iter().copied().map(ControlId).collect()
    }

    #[test]
    fn a_divert_change_writes_only_the_keys_that_change() {
        let table = [
            control(0x00e7, true),
            control(0x00e8, true),
            control(0x00e9, true),
            control(0x00ea, false),
            control(0x00d1, true),
        ];
        let change = DivertChange::between(
            &keys(&[0x00e7, 0x00e8]),
            &keys(&[0x00e7, 0x00e9, 0x00ea, 0x00d1, 0x00fe]),
            &table,
        );
        assert_eq!(
            change,
            DivertChange {
                hand_back: vec![ControlId(0x00e8)],
                divert: vec![ControlId(0x00e9)],
            }
        );

        let unchanged = DivertChange::between(&keys(&[0x00e7]), &keys(&[0x00e7]), &table);
        assert!(unchanged.writes_nothing());
        assert!(DivertChange::between(&keys(&[]), &keys(&[]), &table).writes_nothing());
        assert_eq!(
            DivertChange::between(&keys(&[0x00e7, 0x00e8]), &keys(&[]), &table).hand_back,
            [ControlId(0x00e7), ControlId(0x00e8)]
        );
    }

    /// Padded to the 32 bytes the node carries.
    fn grid_pdu(seq: u8, ids: &[u8]) -> Vec<u8> {
        let mut pdu = vec![0x13, 0xff, 0x02, 0x00, seq, 0x01];
        pdu.extend_from_slice(ids);
        pdu.resize(32, 0);
        pdu
    }

    fn frame_ids(bytes: &[u8]) -> Option<Vec<u8>> {
        grid_key_frame(bytes).map(Iterator::collect)
    }

    fn drain(inputs: &mut mpsc::UnboundedReceiver<CapturedInput>) -> Vec<CapturedInput> {
        std::iter::from_fn(|| inputs.try_recv().ok()).collect()
    }

    #[test]
    fn grid_frames_decode_the_held_ids() {
        // Captured on the keypad: key 8 pressed, then released.
        assert_eq!(frame_ids(&grid_pdu(0xc8, &[8])), Some(vec![8]));
        assert_eq!(frame_ids(&grid_pdu(0xc9, &[])), Some(vec![]));
        // An HID++ long report sharing the node, and a truncated frame.
        assert_eq!(frame_ids(&[0x11, 0xff, 0x04, 0x1a, 0x0b, 0xb8, 0, 0]), None);
        assert_eq!(frame_ids(&[0x13, 0xff, 0x02, 0x00, 0x01]), None);
    }

    #[test]
    fn grid_frames_reject_wrong_payload_selectors() {
        // The `13 ff 02` prefix alone must not decode: the LCD image-write
        // ack (`13 ff 02 2b c1 00 01`) and drawing-style acks name what
        // would be a valid key byte.
        let mut ack = vec![0x13, 0xff, 0x02, 0x2b, 0xc1, 0x00, 0x01];
        ack.resize(32, 0);
        assert_eq!(frame_ids(&ack), None);
        // The id-list marker replaced.
        assert_eq!(frame_ids(&[0x13, 0xff, 0x02, 0x00, 0x01, 0x02, 0x05]), None);
    }

    /// The counter wraps from `cf` to `c0` mid-capture, and a press lands on
    /// even and odd values alike.
    #[test]
    fn a_press_and_its_empty_release_frame_make_one_edge_pair() {
        let grid = BTreeSet::from([GridKey::BottomMiddle, GridKey::BottomRight]);
        let (sink, mut inputs) = mpsc::unbounded_channel();
        let mut down = BTreeSet::new();

        for (seq, ids) in [(0xce, &[8][..]), (0xcf, &[]), (0xc0, &[9]), (0xc1, &[])] {
            emit_grid_edges(&mut down, &grid_pdu(seq, ids), &grid, &sink);
        }

        assert_eq!(
            drain(&mut inputs),
            vec![
                CapturedInput::ButtonDown(ButtonId::grid(GridKey::BottomMiddle)),
                CapturedInput::ButtonUp(ButtonId::grid(GridKey::BottomMiddle)),
                CapturedInput::ButtonDown(ButtonId::grid(GridKey::BottomRight)),
                CapturedInput::ButtonUp(ButtonId::grid(GridKey::BottomRight)),
            ]
        );
        assert_eq!(down, BTreeSet::default());
    }

    #[test]
    fn grid_edges_are_balanced_and_ignore_unbound_keys() {
        let grid = BTreeSet::from([GridKey::TopMiddle]);
        let (sink, mut inputs) = mpsc::unbounded_channel();
        let mut down = BTreeSet::new();

        emit_grid_edges(&mut down, &grid_pdu(0x01, &[2]), &grid, &sink);
        emit_grid_edges(&mut down, &grid_pdu(0x02, &[2]), &grid, &sink);
        emit_grid_edges(&mut down, &grid_pdu(0x03, &[2, 7]), &grid, &sink);
        emit_grid_edges(&mut down, &grid_pdu(0x04, &[7]), &grid, &sink);
        emit_grid_edges(&mut down, &grid_pdu(0x05, &[]), &grid, &sink);

        assert_eq!(
            drain(&mut inputs),
            vec![
                CapturedInput::ButtonDown(ButtonId::grid(GridKey::TopMiddle)),
                CapturedInput::ButtonUp(ButtonId::grid(GridKey::TopMiddle)),
            ]
        );
        assert_eq!(down, BTreeSet::default());
    }

    #[test]
    fn a_grid_key_removed_while_held_emits_no_release() {
        let mut grid = GridKeys::default();
        grid.follow(&BTreeSet::from([GridKey::TopMiddle, GridKey::TopRight]));
        let (sink, mut inputs) = mpsc::unbounded_channel();

        grid.report(&grid_pdu(0x01, &[2, 3]), &sink);
        grid.follow(&BTreeSet::from([GridKey::TopRight]));
        grid.report(&grid_pdu(0x02, &[]), &sink);

        assert_eq!(
            drain(&mut inputs),
            vec![
                CapturedInput::ButtonDown(ButtonId::grid(GridKey::TopMiddle)),
                CapturedInput::ButtonDown(ButtonId::grid(GridKey::TopRight)),
                CapturedInput::ButtonUp(ButtonId::grid(GridKey::TopRight)),
            ]
        );
        assert_eq!(grid.held, BTreeSet::default());
    }

    #[test]
    fn grid_chords_emit_one_balanced_edge_pair_per_key() {
        let grid = BTreeSet::from([GridKey::TopRight, GridKey::BottomMiddle]);
        let (sink, mut inputs) = mpsc::unbounded_channel();
        let mut down = BTreeSet::new();

        emit_grid_edges(&mut down, &grid_pdu(0x01, &[3, 8]), &grid, &sink);
        emit_grid_edges(&mut down, &grid_pdu(0x02, &[8]), &grid, &sink);
        emit_grid_edges(&mut down, &grid_pdu(0x03, &[]), &grid, &sink);

        assert_eq!(
            drain(&mut inputs),
            vec![
                CapturedInput::ButtonDown(ButtonId::grid(GridKey::TopRight)),
                CapturedInput::ButtonDown(ButtonId::grid(GridKey::BottomMiddle)),
                CapturedInput::ButtonUp(ButtonId::grid(GridKey::TopRight)),
                CapturedInput::ButtonUp(ButtonId::grid(GridKey::BottomMiddle)),
            ]
        );
        assert_eq!(down, BTreeSet::default());
    }

    #[tokio::test]
    async fn a_key_that_cannot_be_rediverted_after_wake_ends_the_session() {
        use crate::channel::scripted::{ScriptedRawHidChannel, feature_error, scripted_channel};
        use std::sync::atomic::{AtomicBool, Ordering};

        let divert_fails = Arc::new(AtomicBool::new(false));
        let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder({
            let divert_fails = Arc::clone(&divert_fails);
            move |request| {
                if request[2] == G.get() && divert_fails.load(Ordering::Relaxed) {
                    return Some(feature_error(request, 2));
                }
                let mut response = vec![0; 20];
                response[..4].copy_from_slice(&request[..4]);
                response[0] = 0x11;
                if request[2] == 0 {
                    response[4] = 4;
                }
                Some(response)
            }
        });
        let channel = scripted_channel(raw).await;
        let device = hidpp::device::Device::new(Arc::clone(&channel), DeviceIndex::DIRECT)
            .await
            .expect("the scripted keyboard answers");
        let mut controls = DivertedControls::new(ReprogControlsV4::new(
            Arc::clone(&channel),
            DeviceIndex::DIRECT,
            G,
        ));
        let reporting = ArmedReporting::keyboard(
            ControlId(0x00c7),
            crate::reprog_controls::CidReporting {
                cid: crate::reprog_controls::ControlId(0x00c7),
                diverted: false,
                persistently_diverted: false,
                force_raw_xy: false,
                raw_xy: false,
                remap: None,
                analytics_key_events: false,
                raw_wheel: false,
            },
        );
        controls
            .divert(reporting, reporting.divert_change())
            .await
            .expect("initial diversion succeeds");
        let armed = ArmedKeys {
            controls: Some(controls),
            table: Vec::new(),
            keys: Arc::default(),
            grid: Arc::default(),
            root: device.root(),
            shared: SharedChannel::new(
                channel,
                DeviceRoute::Direct {
                    vendor_id: 0x046d,
                    product_id: 0xb369,
                },
            ),
            gaming: Arc::default(),
            rollers: None,
            wanted: watch::channel(KeyboardWanted::default()).1,
        };

        armed
            .rearm(std::future::pending())
            .await
            .expect("successful diversion keeps capture active");
        divert_fails.store(true, Ordering::Relaxed);
        std::assert_matches!(
            armed.rearm(std::future::pending()).await,
            Err(_),
            "a native key must restart capture"
        );
    }

    #[tokio::test]
    async fn a_roller_that_cannot_be_rediverted_after_wake_ends_the_session() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let divert_fails = Arc::new(AtomicBool::new(false));
        let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder({
            let divert_fails = Arc::clone(&divert_fails);
            move |request| {
                if request[2] == G.get() && divert_fails.load(Ordering::Relaxed) {
                    return Some(feature_error(request, 2));
                }
                let mut response = vec![0; 20];
                response[..7].copy_from_slice(&request[..7]);
                response[0] = 0x11;
                if request[2] == 0 {
                    response[4] = 4;
                }
                Some(response)
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let channel = scripted_channel(raw).await;
            let device = hidpp::device::Device::new(Arc::clone(&channel), DeviceIndex::DIRECT)
                .await
                .expect("the scripted dialpad answers");
            let dial = (RollerId(1), NonZeroU8::new(180).unwrap());
            let armed = ArmedKeys {
                controls: None,
                table: Vec::new(),
                keys: Arc::default(),
                grid: Arc::default(),
                root: device.root(),
                shared: SharedChannel::new(
                    Arc::clone(&channel),
                    DeviceRoute::Direct {
                        vendor_id: 0x046d,
                        product_id: 0xbc00,
                    },
                ),
                gaming: Arc::default(),
                rollers: Some(ArmedRollers {
                    feature: MultiRollerFeature::new(channel, DeviceIndex::DIRECT, G),
                    feature_index: G,
                    rollers: BTreeMap::from([(Rotary::Dial, dial)]),
                    dispatch: Arc::new(Mutex::new(BTreeMap::from([(
                        dial.0,
                        (Rotary::Dial, dial.1),
                    )]))),
                }),
                wanted: watch::channel(KeyboardWanted::default()).1,
            };

            armed
                .rearm(std::future::pending())
                .await
                .expect("a diverted dial keeps the session");
            std::assert_matches!(
                armed.rearm(std::future::ready(())).await,
                Err(CaptureError::DeviceNotFound),
                "a withdrawn channel stops the dial's rearm"
            );
            divert_fails.store(true, Ordering::Relaxed);
            std::assert_matches!(
                armed.rearm(std::future::pending()).await,
                Err(_),
                "a native dial must restart capture"
            );
        })
        .await
        .expect("every rearm after the wake ends before the test deadline");
    }

    #[tokio::test]
    async fn a_g_key_row_that_cannot_be_retaken_after_wake_ends_the_session() {
        use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};
        use std::sync::atomic::{AtomicBool, Ordering};
        const TAKE_ROW: u8 = 2;
        let take_fails = Arc::new(AtomicBool::new(false));
        let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder({
            let take_fails = Arc::clone(&take_fails);
            move |request| {
                let mut response = vec![0; 20];
                response[..4].copy_from_slice(&request[..4]);
                response[0] = 0x11;
                match (request[2], request[3] >> 4) {
                    (0, 1) => response[4] = 4,
                    (index, TAKE_ROW) if index == G.get() && take_fails.load(Ordering::Relaxed) => {
                        response[2] = 0xff;
                        response[3] = G.get();
                        response[4] = request[3];
                        response[5] = 2;
                    }
                    (index, TAKE_ROW) if index == G.get() => {}
                    _ => panic!("unexpected rearm request: {request:02x?}"),
                }
                Some(response)
            }
        });
        let channel = scripted_channel(raw).await;
        let device = hidpp::device::Device::new(Arc::clone(&channel), DeviceIndex::DIRECT)
            .await
            .expect("the scripted keyboard answers");
        let armed = ArmedKeys {
            controls: None,
            table: Vec::new(),
            keys: Arc::default(),
            grid: Arc::default(),
            root: device.root(),
            shared: SharedChannel::new(
                channel,
                DeviceRoute::Direct {
                    vendor_id: 0x046d,
                    product_id: 0xb369,
                },
            ),
            gaming: Arc::default(),
            rollers: None,
            wanted: watch::channel(KeyboardWanted::default()).1,
        };
        armed.gaming().set_row(GRow::Taken { index: G });

        armed
            .rearm(std::future::pending())
            .await
            .expect("a retaken row keeps the session");
        take_fails.store(true, Ordering::Relaxed);
        std::assert_matches!(
            armed.rearm(std::future::pending()).await,
            Err(_),
            "a row left onboard ends the session"
        );
        armed.gaming().set_row(GRow::ReleaseOwed { index: G });
        armed
            .rearm(std::future::pending())
            .await
            .expect("a row owed back is not retaken");
    }
}
