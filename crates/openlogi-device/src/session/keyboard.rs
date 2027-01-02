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
//! hands it back on teardown. A keyboard with onboard profiles (`0x8100`) is
//! in host mode for as long. While the row is taken, the M1–M3 (`0x8020`) and
//! MR (`0x8030`) keys report too; the session listens to the ones the owner
//! names and writes nothing for them.
//!
//! Diversion works on the key's *control* — the printed media/shortcut
//! function — so it fires when Fn-lock is off (or via Fn+key when it is on).
//! The plain F1–F12 codes of an Fn-locked row travel the ordinary HID keyboard
//! interface and never reach `0x1b04`.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use hidpp::feature::CreatableFeature as _;
use hidpp::feature::gaming_g_keys::{GKeys, GamingGKeysEvent, GamingGKeysFeature};
use hidpp::feature::gaming_m_keys::{self, GamingMKeysEvent, MKeys};
use hidpp::feature::macro_record::{self, MacroRecordEvent};
use hidpp::feature::onboard_profiles::OnboardProfilesFeature;
use hidpp::protocol::{
    DeviceIndex,
    v20::{self, FeatureIndex},
};
use openlogi_core::binding::{ButtonId, GKey, GridKey, ModeKey};
use tokio::sync::{mpsc, oneshot, watch};
use tracing::{debug, info, warn};

use crate::keypad_vendor::{VendorFunction, input_payload};

use hidpp::feature::root::RootFeature;

use super::capture::{
    ArmedCapture, CaptureHost, Liveness, ReportingChangeStream, open_device, read_until_stopped,
    run_capture,
};
use super::capture_restore::{
    ArmedReporting, CaptureRestorePlan, CaptureSessionStop, DivertedControls, GKeyRow, ModeMoves,
    divert_keyboard_key,
};
use super::gesture::{
    CaptureError, CaptureSessionFailure, CaptureSessionOutcome, CapturedInput,
    PendingCaptureRestore, enumerate_controls,
};
use super::restore::rollback_start;
use crate::channel::route::DeviceRoute;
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
    // A failed arming's rollback and a teardown move the keyboard too, so
    // each is reported whatever else became of it.
    let moves = ModeMoves::default();
    let sink = host.sink.clone();
    let armed = arm_keyboard(
        &shared,
        wanted,
        host.registry,
        &mut host.shutdown,
        moves.clone(),
    )
    .await;
    report_move(&moves, &sink);
    let outcome = run_capture(shared, armed?, host).await;
    report_move(&moves, &sink);
    Ok(outcome)
}

/// Tell the owner about a mode move nobody reported yet.
fn report_move(moves: &ModeMoves, sink: &mpsc::UnboundedSender<CapturedInput>) {
    if let Some(moved) = moves.take() {
        let _ = sink.send(CapturedInput::OnboardModeSet(moved));
    }
}

/// A stop on `shutdown` ends arming before the first divert. After that, the
/// caller hears it once the keys are armed.
async fn arm_keyboard(
    shared: &SharedChannel,
    wanted: watch::Receiver<KeyboardWanted>,
    registry: &ChannelRegistry,
    shutdown: &mut oneshot::Receiver<CaptureSessionStop>,
    moves: ModeMoves,
) -> Result<ArmedKeys, CaptureSessionFailure> {
    let mut armed = read_until_stopped(shutdown, read_keyboard(shared, wanted, moves)).await?;
    // Arming is the first change, from no key captured to the wanted set.
    if let Err(error) = armed.retarget().await {
        let pending = armed.into_pending(shared);
        return Err(rollback_start(error, pending, registry).await);
    }
    Ok(armed)
}

async fn read_keyboard(
    shared: &SharedChannel,
    wanted: watch::Receiver<KeyboardWanted>,
    moves: ModeMoves,
) -> Result<ArmedKeys, CaptureError> {
    let device = open_device(shared).await?;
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
    Ok(ArmedKeys {
        controls: controls.map(DivertedControls::new),
        table,
        keys: Arc::default(),
        grid: Arc::default(),
        root,
        shared: shared.clone(),
        gaming: Arc::default(),
        moves,
        wanted,
    })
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
    /// `0x8100`, whose mode the row is taken in.
    onboard: Option<FeatureIndex>,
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
    moves: ModeMoves,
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
                onboard: index(OnboardProfilesFeature::ID).await?,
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
            let row = self.g_key_row(write.index());
            self.gaming().set_row(write.owed());
            let written = match write {
                RowWrite::Take { .. } => {
                    row.take(self.shared.channel(), self.shared.device_index())
                        .await
                }
                RowWrite::Release { .. } => {
                    row.release(self.shared.channel(), self.shared.device_index())
                        .await
                }
            };
            self.report_move_in_place();
            written?;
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

    /// [`report_move`] once the session listens. Before that, whoever arms it
    /// reports the move.
    fn report_move_in_place(&self) {
        let sink = self.gaming().sink.clone();
        if let Some(sink) = sink {
            report_move(&self.moves, &sink);
        }
    }

    /// The row at `0x8010` index `index`, with the mode it is taken in.
    fn g_key_row(&self, index: FeatureIndex) -> GKeyRow {
        GKeyRow::new(index, self.gaming().features.onboard, self.moves.clone())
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
        move |msg| {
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
        // The keyboard forgets a taken row and its host mode when it
        // power-cycles. Left onboard, every G-key would run its onboard action
        // instead of its binding, so a failed retake ends the session and
        // capture arms again.
        let retake = self.gaming().row.claimed();
        if let Some(index) = retake {
            let row = self.g_key_row(index);
            let taken = tokio::select! {
                biased;
                () = withdrawn => return Err(CaptureError::DeviceNotFound),
                taken = row.take(self.shared.channel(), self.shared.device_index()) => taken,
            };
            self.report_move_in_place();
            taken?;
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
        self.apply(change).await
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
        let owed = self.gaming().row.owed();
        let g_keys = owed.map(|index| self.g_key_row(index));
        PendingCaptureRestore::new(
            retired,
            CaptureRestorePlan {
                reprog: self.controls.and_then(DivertedControls::into_restore),
                g_keys,
                ..Default::default()
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ModeMove;
    use openlogi_core::binding::{GridKey, KNOWN_CONTROLS};
    use openlogi_core::hid::OnboardMode;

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
                onboard: None,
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
            moves: ModeMoves::default(),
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
            moves: ModeMoves::default(),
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

    const ROW: u8 = G.get();
    const ONBOARD: u8 = 6;
    const HOST_MODE: (u8, u8) = (ONBOARD, 2);
    const ONBOARD_MODE: (u8, u8) = (ONBOARD, 1);
    const TAKE: (u8, u8) = (ROW, 1);
    const RELEASE: (u8, u8) = (ROW, 0);

    /// `future`, or a failure that names the step that never finished.
    async fn bounded<T>(step: &str, future: impl Future<Output = T>) -> T {
        tokio::time::timeout(std::time::Duration::from_secs(10), future)
            .await
            .unwrap_or_else(|_| panic!("timed out: {step}"))
    }

    /// A scripted keyboard with a five-key `0x8010` row.
    struct Scripted {
        armed: ArmedKeys,
        shared: SharedChannel,
        want: watch::Sender<KeyboardWanted>,
        /// Every ownership write sent, as `(feature index, value)`.
        writes: Arc<Mutex<Vec<(u8, u8)>>>,
        /// The write the keyboard refuses.
        refused: Arc<Mutex<Option<(u8, u8)>>>,
    }

    impl Scripted {
        async fn new(onboard_profiles: bool) -> Self {
            use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};
            let writes = Arc::new(Mutex::new(Vec::new()));
            let refused = Arc::new(Mutex::new(None));
            let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder({
                let (writes, refused) = (Arc::clone(&writes), Arc::clone(&refused));
                move |request| {
                    let mut response = vec![0; 20];
                    response[..4].copy_from_slice(&request[..4]);
                    response[0] = 0x11;
                    match (request[2], request[3] >> 4) {
                        (0, 0) => {
                            response[4] = match u16::from_be_bytes([request[4], request[5]]) {
                                0x8010 => ROW,
                                0x8100 if onboard_profiles => ONBOARD,
                                _ => 0,
                            }
                        }
                        (0, 1) => response[4] = 4,
                        (ROW, 0) => response[4] = 5,
                        (feature @ ROW, 2) | (feature @ ONBOARD, 1) => {
                            let write = (feature, request[4]);
                            writes.lock().unwrap().push(write);
                            if *refused.lock().unwrap() == Some(write) {
                                response[2] = 0xff;
                                response[3] = feature;
                                response[4] = request[3];
                                response[5] = 2;
                            }
                        }
                        _ => panic!("unexpected request: {request:02x?}"),
                    }
                    Some(response)
                }
            });
            let channel = bounded("opening the channel", scripted_channel(raw)).await;
            let device = hidpp::device::Device::new(Arc::clone(&channel), DeviceIndex::DIRECT);
            let device = bounded("opening the keyboard", device)
                .await
                .expect("the scripted keyboard answers");
            let (want, wanted) = watch::channel(KeyboardWanted::default());
            let route = DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: 0xc33f,
            };
            let shared = SharedChannel::new(channel, route);
            Self {
                armed: ArmedKeys {
                    controls: None,
                    table: Vec::new(),
                    keys: Arc::default(),
                    grid: Arc::default(),
                    root: device.root(),
                    shared: shared.clone(),
                    gaming: Arc::default(),
                    moves: ModeMoves::default(),
                    wanted,
                },
                shared,
                want,
                writes,
                refused,
            }
        }

        async fn take_row(&mut self, take_g_row: bool) -> Result<(), CaptureError> {
            self.want.send_modify(|wanted| {
                wanted.gaming = GamingWanted {
                    take_g_row,
                    mode_keys: BTreeSet::new(),
                };
            });
            let step = if take_g_row {
                "taking the row"
            } else {
                "handing the row back"
            };
            bounded(step, self.armed.retarget()).await
        }

        async fn rearm(&self) -> bool {
            bounded(
                "rearming after a wake",
                self.armed.rearm(std::future::pending()),
            )
            .await
            .is_ok()
        }

        fn refuse(&self, write: (u8, u8)) {
            *self.refused.lock().unwrap() = Some(write);
        }

        /// A registry publishing this keyboard.
        fn published(&self) -> ChannelRegistry {
            let registry = ChannelRegistry::default();
            registry.replace_node(
                crate::backend::NodeId::from("keyboard-node".to_owned()),
                [self.shared.route().clone()],
                Arc::clone(self.shared.channel()),
            );
            registry
        }

        fn written(&self) -> Vec<(u8, u8)> {
            std::mem::take(&mut *self.writes.lock().unwrap())
        }

        fn move_to_host(&self) -> ModeMove {
            ModeMove::through(&self.shared, OnboardMode::Host)
        }

        fn move_to_onboard(&self) -> ModeMove {
            ModeMove::through(&self.shared, OnboardMode::Onboard)
        }
    }

    /// Measured on a G815: in onboard mode a taken row still sends its onboard
    /// F1–F5 beside each report, and the M keys and MR report nothing.
    #[tokio::test]
    async fn a_row_is_taken_in_host_mode_and_handed_back_in_onboard_mode() {
        let mut keyboard = Scripted::new(true).await;
        keyboard.take_row(true).await.expect("the row is taken");
        assert_eq!(keyboard.written(), [HOST_MODE, TAKE]);
        keyboard.take_row(false).await.expect("the row goes back");
        assert_eq!(keyboard.written(), [RELEASE, ONBOARD_MODE]);
    }

    #[tokio::test]
    async fn a_row_without_onboard_profiles_is_taken_as_it_is() {
        let mut keyboard = Scripted::new(false).await;
        keyboard.take_row(true).await.expect("the row is taken");
        keyboard.take_row(false).await.expect("the row goes back");
        assert_eq!(keyboard.written(), [TAKE, RELEASE]);
    }

    /// A power cycle puts the keyboard back in onboard mode with its row.
    #[tokio::test]
    async fn a_wake_enters_host_mode_again_before_it_retakes_the_row() {
        let mut keyboard = Scripted::new(true).await;
        keyboard.take_row(true).await.expect("the row is taken");
        keyboard.written();
        assert!(keyboard.rearm().await);
        assert_eq!(keyboard.written(), [HOST_MODE, TAKE]);
        keyboard.refuse(HOST_MODE);
        assert!(
            !keyboard.rearm().await,
            "in onboard mode the row would run its onboard actions too"
        );
    }

    /// Teardown writes both, so a failed one does not strand the keyboard in
    /// the other, and any failure leaves the whole owed.
    #[tokio::test]
    async fn teardown_hands_back_the_row_and_the_mode() {
        for refused in [None, Some(RELEASE), Some(ONBOARD_MODE)] {
            let mut keyboard = Scripted::new(true).await;
            keyboard.take_row(true).await.expect("the row is taken");
            keyboard.written();
            assert_eq!(keyboard.armed.moves.take(), Some(keyboard.move_to_host()));
            if let Some(write) = refused {
                keyboard.refuse(write);
            }
            let registry = keyboard.published();
            let onboard = keyboard.move_to_onboard();
            let Scripted {
                armed,
                shared,
                writes,
                ..
            } = keyboard;
            let pending = armed
                .into_pending(&shared)
                .expect("a taken row is owed back");
            let moves = pending.mode_moves().expect("the restore moves the mode");
            let restore = pending.allow_current_channel();
            let outcome = bounded("restoring the row", restore.retry(&registry)).await;
            let landed = (refused != Some(ONBOARD_MODE)).then_some(onboard);
            assert_eq!(moves.take(), landed, "{refused:?}: each write stands alone");
            assert_eq!(moves.take(), None, "a move is reported once");
            assert_eq!(
                matches!(outcome, CaptureSessionOutcome::Restored),
                refused.is_none(),
                "{refused:?}"
            );
            assert_eq!(
                *writes.lock().unwrap(),
                [RELEASE, ONBOARD_MODE],
                "{refused:?}"
            );
        }
    }

    /// A restore the keyboard's replacement takes moves the replacement: the
    /// connection the session armed on did not move.
    #[tokio::test]
    async fn a_late_restore_moves_the_keyboard_it_was_written_to() {
        let mut gone = Scripted::new(true).await;
        gone.take_row(true).await.expect("the row is taken");
        let replacement = Scripted::new(true).await;
        let registry = replacement.published();
        let Scripted { armed, shared, .. } = gone;
        let pending = armed
            .into_pending(&shared)
            .expect("a taken row is owed back");
        let moves = pending.mode_moves().expect("the restore moves the mode");
        assert!(moves.take().is_some(), "arming moved the keyboard");
        let outcome = bounded("restoring the row", pending.retry(&registry)).await;
        assert!(matches!(outcome, CaptureSessionOutcome::Restored));
        let restored = moves.take().expect("the restore moved a keyboard");
        assert_eq!(restored, replacement.move_to_onboard());
        assert!(!restored.is_through(&shared));
    }

    /// Each landed move is reported in place, so the owner can write the
    /// colour the keyboard lost with it.
    #[tokio::test]
    async fn every_mode_move_of_a_running_session_is_reported() {
        for onboard_profiles in [true, false] {
            let mut keyboard = Scripted::new(onboard_profiles).await;
            let host = CapturedInput::OnboardModeSet(keyboard.move_to_host());
            let onboard = CapturedInput::OnboardModeSet(keyboard.move_to_onboard());
            let expected = if onboard_profiles {
                vec![host, host, onboard]
            } else {
                Vec::new()
            };
            let (sink, mut inputs) = mpsc::unbounded_channel();
            keyboard.armed.gaming().sink = Some(sink);
            keyboard.take_row(true).await.expect("the row is taken");
            assert!(keyboard.rearm().await);
            keyboard.take_row(false).await.expect("the row goes back");
            assert_eq!(drain(&mut inputs), expected);
            keyboard.refuse(HOST_MODE);
            keyboard.take_row(true).await.ok();
            assert_eq!(drain(&mut inputs), [], "a refused move is no move");
        }
        let mut keyboard = Scripted::new(true).await;
        keyboard.take_row(true).await.expect("the row is taken");
        assert_eq!(keyboard.armed.moves.take(), Some(keyboard.move_to_host()));
        let onboard = CapturedInput::OnboardModeSet(keyboard.move_to_onboard());
        let (sink, mut inputs) = mpsc::unbounded_channel();
        keyboard.armed.gaming().sink = Some(sink);
        keyboard.refuse(RELEASE);
        keyboard
            .take_row(false)
            .await
            .expect_err("the row refuses its release");
        assert_eq!(drain(&mut inputs), [onboard], "the mode moved regardless");
    }

    /// Run one session that stops as soon as it is armed, on a keyboard that
    /// refuses `refused`: the moves it reported, all through the keyboard's
    /// connection, and whether it armed and restored.
    /// Run `session` to its end and send `stop` once it has reported its first
    /// input, which arming does when it moves the keyboard. Returns the inputs
    /// seen while it ran.
    async fn stop_after_first_input<F: std::future::Future + Unpin>(
        mut session: F,
        inputs: &mut mpsc::UnboundedReceiver<CapturedInput>,
        stop: tokio::sync::oneshot::Sender<crate::CaptureSessionStop>,
    ) -> (F::Output, Vec<CapturedInput>) {
        let mut stop = Some(stop);
        let mut seen = Vec::new();
        loop {
            tokio::select! {
                outcome = &mut session => return (outcome, seen),
                Some(input) = inputs.recv() => {
                    seen.push(input);
                    if let Some(stop) = stop.take() {
                        let _ = stop.send(crate::CaptureSessionStop::Shutdown);
                    }
                }
            }
        }
    }

    async fn session_moves(refused: Option<(u8, u8)>) -> (Vec<OnboardMode>, Option<bool>) {
        let keyboard = Scripted::new(true).await;
        *keyboard.refused.lock().unwrap() = refused;
        let registry = keyboard.published();
        let wanted = watch::channel(KeyboardWanted {
            gaming: GamingWanted {
                take_g_row: true,
                mode_keys: BTreeSet::new(),
            },
            ..KeyboardWanted::default()
        });
        let (sink, mut inputs) = mpsc::unbounded_channel();
        let (stop, shutdown) = tokio::sync::oneshot::channel();
        let (_signal, device_io) = crate::device_io_channel();
        let session = run_keyboard_capture_session(
            keyboard.shared.route().clone(),
            wanted.1,
            CaptureHost {
                sink,
                shutdown,
                channel_slot: crate::CaptureChannelSlot::default(),
                registry: &registry,
                device_io,
            },
        );
        // A stop that is already there ends arming before the first write, so
        // it goes out once arming has reported its move.
        let (outcome, mut seen) = bounded(
            "running the capture session",
            stop_after_first_input(Box::pin(session), &mut inputs, stop),
        )
        .await;
        let restored = outcome
            .ok()
            .map(|outcome| matches!(outcome, CaptureSessionOutcome::Restored));
        seen.extend(drain(&mut inputs));
        let moves = seen.into_iter().map(|input| match input {
            CapturedInput::OnboardModeSet(moved) => {
                assert!(moved.is_through(&keyboard.shared));
                moved.mode
            }
            other => panic!("only mode moves are expected, not {other:?}"),
        });
        (moves.collect(), restored)
    }

    /// The moves of arming and teardown are reported too, each once it landed
    /// and whatever became of the writes beside it: a row that refuses its
    /// release, and a failed arming whose rollback returned the mode.
    #[tokio::test]
    async fn a_session_reports_the_mode_moves_of_its_arming_and_teardown() {
        let (host, onboard) = (OnboardMode::Host, OnboardMode::Onboard);
        for (refused, expected) in [
            (None, (vec![host, onboard], Some(true))),
            (Some(RELEASE), (vec![host, onboard], Some(false))),
            (Some(ONBOARD_MODE), (vec![host], Some(false))),
            (Some(TAKE), (vec![onboard], None)),
        ] {
            assert_eq!(
                Box::pin(session_moves(refused)).await,
                expected,
                "{refused:?}"
            );
        }
    }

    /// A refused host mode leaves the row untaken but owed back: a transport
    /// failure does not prove the firmware stayed in onboard mode.
    #[tokio::test]
    async fn a_refused_host_mode_leaves_the_row_untaken_and_owed_back() {
        let mut keyboard = Scripted::new(true).await;
        keyboard.refuse(HOST_MODE);
        keyboard
            .take_row(true)
            .await
            .expect_err("the keyboard refused host mode");
        assert_eq!(keyboard.written(), [HOST_MODE]);
        assert_eq!(keyboard.armed.gaming().row.owed(), Some(G));
    }
}
