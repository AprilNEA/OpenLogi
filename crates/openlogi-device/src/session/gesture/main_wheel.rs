//! The main wheel's `0x2121` diversion for a capture session: arming moves its
//! movement reports from native HID to HID++, so the agent can post smoothed
//! scrolling in their place, and teardown hands them back to native HID.
//!
//! Logi Options+ 2.8 "Smooth scrolling" works the same way
//! (`devio_feature_x2121_gesture`): with Accessibility granted it
//! read-modify-writes the wheel mode to diverted, decodes each movement report,
//! and otherwise leaves the wheel native.

use std::num::NonZeroU8;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use hidpp::channel::{ChannelError, HidppChannel};
use hidpp::feature::CreatableFeature as _;
use hidpp::feature::hires_wheel::{
    HiResWheelEvent, HiResWheelFeature, WheelEventTarget, WheelMode, WheelRatchetState,
    WheelResolution,
};
use hidpp::protocol::v20::Hidpp20Error;
use openlogi_core::config::{self, ScrollResolution};
use tracing::warn;

use super::CapturedInput;

/// How long a ratchet read may take. The state only refines how the wheel
/// scrolls, and the session answers nobody while it waits, so this stays far
/// below the time a HID++ request has.
const RATCHET_READ_BUDGET: Duration = Duration::from_millis(500);

/// The wheel mode a session writes along with the divert. The agent's own
/// resolution and inversion re-apply stands down while a session owns the
/// wheel, so these carry the same configured values: handing the wheel back
/// then leaves it exactly as that re-apply would have.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MainWheelDivert {
    /// Resolution to select; `None` keeps the device's current one.
    pub resolution: Option<ScrollResolution>,
    /// Native inversion to leave in place for when the wheel is handed back
    /// (it has no effect on diverted reports); `None` keeps the device's
    /// current flag. Ignored on a wheel without the invert capability.
    pub inverted: Option<bool>,
    /// Report in high resolution while diverted, so the agent sees fractions
    /// of a notch. Handing the wheel back restores the resolution native
    /// reporting gets: `resolution`, else the device's own. Ignored on a
    /// wheel without a high-resolution multiplier.
    pub high_resolution: bool,
    /// Learn whether the wheel ratchets or spins freely, for
    /// [`CapturedInput::MainWheel`] to carry, by asking the wheel as well as
    /// hearing its announcements. Ignored on a wheel without a ratchet switch.
    pub track_ratchet: bool,
}

/// Whether the wheel ratchets, shared with the report handler on the channel's
/// read thread. The wheel announces every switch made by a button or a
/// setting, so its state is only read where one may have been missed: before
/// the session listens, and across a power cycle.
#[derive(Clone, Debug, Default)]
pub(super) struct LiveWheelMode(Arc<Mutex<Ratchet>>);

#[derive(Debug)]
struct Ratchet {
    mode: config::WheelMode,
    /// How many switches the wheel has announced.
    announced: u64,
}

impl Default for Ratchet {
    fn default() -> Self {
        Self {
            mode: config::WheelMode::Ratchet,
            announced: 0,
        }
    }
}

impl LiveWheelMode {
    fn ratchet(&self) -> MutexGuard<'_, Ratchet> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Record a switch the wheel announced.
    pub(super) fn announce(&self, mode: config::WheelMode) {
        let mut ratchet = self.ratchet();
        ratchet.mode = mode;
        ratchet.announced += 1;
    }

    /// How many switches the wheel has announced, for [`Self::settle`].
    pub(super) fn announced(&self) -> u64 {
        self.ratchet().announced
    }

    /// Record a `mode` read from the wheel, asked for after `asked`
    /// announcements. One that arrived since is at least as new.
    pub(super) fn settle(&self, asked: u64, mode: config::WheelMode) {
        let mut ratchet = self.ratchet();
        if ratchet.announced == asked {
            ratchet.mode = mode;
        }
    }

    pub(super) fn get(&self) -> config::WheelMode {
        self.ratchet().mode
    }
}

/// What a wheel in ratchet `state` does.
pub(super) fn ratchet_mode(state: WheelRatchetState) -> Result<config::WheelMode, Hidpp20Error> {
    match state {
        WheelRatchetState::Ratchet => Ok(config::WheelMode::Ratchet),
        WheelRatchetState::Freespin => Ok(config::WheelMode::Free),
        _ => Err(Hidpp20Error::UnsupportedResponse),
    }
}

/// How a session learns whether its wheel ratchets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RatchetTracking {
    /// From announcements alone; the wheel is never asked.
    AnnouncementsOnly,
    /// The wheel is asked once the session listens, so no switch falls between
    /// the answer and the first announcement.
    NeedsInitialRead,
    /// Asked already, and again only after a power cycle.
    Tracking,
}

impl RatchetTracking {
    /// The initial read is over, whatever it answered.
    pub(super) fn after_initial_read(self) -> Self {
        match self {
            Self::NeedsInitialRead => Self::Tracking,
            Self::AnnouncementsOnly | Self::Tracking => self,
        }
    }
}

/// The diverted main wheel of an armed session.
pub(super) struct ArmedMainWheel {
    pub(super) feature: HiResWheelFeature,
    pub(super) feature_index: u8,
    /// What arming wrote besides the target, already limited to what the
    /// wheel supports, so a wake re-arm writes the same mode.
    divert: MainWheelDivert,
    /// Units a high-resolution report carries per notch.
    pub(super) per_notch: NonZeroU8,
    /// The resolution to restore when the wheel is handed back, when the
    /// divert switches it to high for its own reports.
    pub(super) restore_resolution: Option<WheelResolution>,
    pub(super) mode: LiveWheelMode,
    pub(super) tracking: RatchetTracking,
}

impl ArmedMainWheel {
    /// Open the wheel at `feature_index` and read what arming needs, without
    /// writing anything yet.
    pub(super) async fn open(
        chan: &Arc<HidppChannel>,
        slot: u8,
        feature_index: u8,
        requested: MainWheelDivert,
    ) -> Result<Self, Hidpp20Error> {
        let feature = HiResWheelFeature::new(Arc::clone(chan), slot, feature_index);
        let capabilities = feature.get_wheel_capabilities().await?;
        let divert = MainWheelDivert {
            resolution: requested.resolution,
            inverted: requested.inverted.filter(|_| capabilities.has_invert),
            high_resolution: requested.high_resolution && capabilities.multiplier > 1,
            track_ratchet: requested.track_ratchet && capabilities.has_switch,
        };
        let restore_resolution = if divert.high_resolution {
            let native = match divert.resolution {
                Some(resolution) => hidpp_resolution(resolution),
                None => native_resolution(feature.get_wheel_mode().await?),
            };
            Some(native)
        } else {
            None
        };
        Ok(Self {
            feature,
            feature_index,
            divert,
            restore_resolution,
            mode: LiveWheelMode::default(),
            tracking: if divert.track_ratchet {
                RatchetTracking::NeedsInitialRead
            } else {
                RatchetTracking::AnnouncementsOnly
            },
            // A wheel reporting no multiplier cannot report in high
            // resolution; one unit per notch keeps its reports exact anyway.
            per_notch: NonZeroU8::new(capabilities.multiplier).unwrap_or(NonZeroU8::MIN),
        })
    }

    /// Divert the wheel's movement reports to HID++.
    pub(super) async fn divert(&self) -> Result<(), Hidpp20Error> {
        divert(&self.feature, self.divert).await
    }

    /// Divert again after a power cycle, which may have switched the ratchet
    /// too.
    pub(super) async fn rearm(&self) -> Result<(), Hidpp20Error> {
        self.divert().await?;
        self.read_ratchet().await
    }

    /// Read the ratchet the session arms with.
    pub(super) async fn read_initial_ratchet(&mut self) -> Result<(), Hidpp20Error> {
        self.read_ratchet().await?;
        self.tracking = self.tracking.after_initial_read();
        Ok(())
    }

    /// Read the ratchet of a tracked wheel. One that refuses, or whose answer
    /// is lost, keeps the state it last announced: the mode only refines how
    /// the wheel scrolls, and is no reason to give up the other controls.
    async fn read_ratchet(&self) -> Result<(), Hidpp20Error> {
        if self.tracking == RatchetTracking::AnnouncementsOnly {
            return Ok(());
        }
        let asked = self.mode.announced();
        let read = async { ratchet_mode(self.feature.get_ratchet_switch_state().await?) };
        let answer = tokio::time::timeout(RATCHET_READ_BUDGET, read)
            .await
            .unwrap_or(Err(Hidpp20Error::Channel(ChannelError::Timeout)));
        match answer {
            Ok(mode) => self.mode.settle(asked, mode),
            Err(
                error @ (Hidpp20Error::Channel(ChannelError::Timeout | ChannelError::NoResponse)
                | Hidpp20Error::Feature(_)
                | Hidpp20Error::UnsupportedResponse),
            ) => warn!(?error, "main-wheel ratchet unreadable"),
            Err(error) => return Err(error),
        }
        Ok(())
    }
}

/// Read-modify-write `feature`'s mode to diverted reporting with `divert`'s
/// fields, keeping every firmware-owned field, and check the echo. A wheel
/// already in that mode is left untouched.
pub(super) async fn divert(
    feature: &HiResWheelFeature,
    divert: MainWheelDivert,
) -> Result<(), Hidpp20Error> {
    let current = feature.get_wheel_mode().await?;
    let request = diverted_mode(current, divert);
    if documented(current) == documented(request) {
        return Ok(());
    }
    let echo = feature.set_wheel_mode(request).await?;
    applied(echo, request)
}

/// Hand `feature`'s movement reports back to native HID: read-modify-write the
/// target, and the resolution when the divert switched it (`resolution`), so
/// the inversion arming left stays in place. A wheel already reporting
/// natively at that resolution is left untouched.
pub(crate) async fn undivert(
    feature: &HiResWheelFeature,
    resolution: Option<WheelResolution>,
) -> Result<(), Hidpp20Error> {
    let current = feature.get_wheel_mode().await?;
    let resolution = resolution.unwrap_or(current.resolution);
    if current.target == WheelEventTarget::Native && current.resolution == resolution {
        return Ok(());
    }
    let mut request = current;
    request.target = WheelEventTarget::Native;
    request.resolution = resolution;
    let echo = feature.set_wheel_mode(request).await?;
    applied(echo, request)
}

/// The resolution native reporting had before this session, read from the
/// wheel's `current` mode. A wheel found already diverted was left so by an
/// agent that stopped without handing it back, at whatever resolution that
/// divert chose, so its current resolution is not the native one. The
/// hand-back then assumes low resolution, the mode a wheel scrolls in without
/// host software, rather than keep the leftover.
fn native_resolution(current: WheelMode) -> WheelResolution {
    if current.target == WheelEventTarget::Diverted {
        WheelResolution::Low
    } else {
        current.resolution
    }
}

fn diverted_mode(current: WheelMode, divert: MainWheelDivert) -> WheelMode {
    let mut mode = current;
    mode.target = WheelEventTarget::Diverted;
    if divert.high_resolution {
        mode.resolution = WheelResolution::High;
    } else if let Some(resolution) = divert.resolution {
        mode.resolution = hidpp_resolution(resolution);
    }
    if let Some(inverted) = divert.inverted {
        mode.inverted = inverted;
    }
    mode
}

fn hidpp_resolution(resolution: ScrollResolution) -> WheelResolution {
    match resolution {
        ScrollResolution::Low => WheelResolution::Low,
        ScrollResolution::High => WheelResolution::High,
    }
}

/// A mode write took effect only if the echo matches the request in the
/// fields OpenLogi writes. The firmware owns the rest, as the agent's own
/// wheel-mode write also treats them.
fn applied(echo: WheelMode, request: WheelMode) -> Result<(), Hidpp20Error> {
    if documented(echo) == documented(request) {
        Ok(())
    } else {
        Err(Hidpp20Error::UnsupportedResponse)
    }
}

/// The documented mode fields: target, resolution and native inversion.
fn documented(mode: WheelMode) -> (WheelEventTarget, WheelResolution, bool) {
    (mode.target, mode.resolution, mode.inverted)
}

/// The input one diverted main-wheel movement report stands for: `None` for
/// a report that turned the wheel by nothing, which Options+ does not
/// dispatch either.
///
/// Only the vertical delta is kept. No wheel OpenLogi knows reports
/// horizontal movement over `0x2121` — tilt arrives as `0x1b04` controls —
/// and nothing documents which way its sign points, so scrolling it could
/// only guess.
pub(super) fn movement_input(
    event: HiResWheelEvent,
    per_notch: NonZeroU8,
    mode: config::WheelMode,
    at: Instant,
) -> Option<CapturedInput> {
    let HiResWheelEvent::WheelMovement(movement) = event else {
        return None;
    };
    if movement.delta_vertical == 0 {
        return None;
    }
    Some(CapturedInput::MainWheel {
        delta: movement.delta_vertical,
        per_notch: match movement.resolution {
            WheelResolution::High => per_notch,
            _ => NonZeroU8::MIN,
        },
        mode,
        at,
    })
}
