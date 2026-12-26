//! The main wheel's `0x2121` diversion for a capture session: arming moves its
//! movement reports from native HID to HID++, so the agent can post smoothed
//! scrolling in their place, and teardown hands them back to native HID.
//!
//! Logi Options+ 2.8 "Smooth scrolling" works the same way
//! (`devio_feature_x2121_gesture`): with Accessibility granted it
//! read-modify-writes the wheel mode to diverted, decodes each movement report,
//! and otherwise leaves the wheel native.

use std::num::NonZeroU8;
use std::sync::Arc;
use std::time::Duration;

use hidpp::channel::{ChannelError, HidppChannel};
use hidpp::feature::CreatableFeature as _;
use hidpp::feature::device_information::DeviceInformationFeature;
use hidpp::feature::hires_wheel::{
    HiResWheelEvent, HiResWheelFeature, WheelEventTarget, WheelMode, WheelResolution,
};
use hidpp::feature::root::RootFeature;
use hidpp::protocol::v20::{ErrorType, Hidpp20Error};
use openlogi_core::config::ScrollResolution;
use tokio::sync::watch;
use tokio::time::Instant;
use tracing::{debug, warn};

use super::CapturedInput;

/// How long the wheel has to answer what a move asks first, and then the write.
/// The session cannot stop while it waits, so this stays far below the time
/// every HID++ request has. Only a native write may take longer: one that is
/// given up on can still land, after cleanup handed the wheel back.
const ANSWER_BUDGET: Duration = Duration::from_millis(500);
/// How long to wait before moving them again after the wheel did not answer.
const RETRY_DELAY: Duration = Duration::from_secs(1);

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
}

/// Where a captured main wheel's movement reports go. Changing it leaves the
/// session's other controls alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MainWheelReports {
    /// To the agent, which posts the scrolling.
    #[default]
    Diverted,
    /// To the OS, for a window that would not receive what the agent posts.
    Native,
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
    /// Where the reports go now, so a wake re-arm sends them there again.
    reports: MainWheelReports,
    /// When to move them again, after an attempt the wheel did not answer.
    retry_at: Option<Instant>,
    /// Which mouse the wheel is on.
    unit: Unit,
}

/// The mouse a session armed, told apart from another one paired into its
/// receiver slot since.
struct Unit {
    chan: Arc<HidppChannel>,
    slot: u8,
    /// `None` for a device that does not report one.
    id: Option<[u8; 4]>,
}

impl Unit {
    async fn open(chan: &Arc<HidppChannel>, slot: u8) -> Result<Self, Hidpp20Error> {
        let chan = Arc::clone(chan);
        let id = unit_id(&chan, slot).await?;
        Ok(Self { chan, slot, id })
    }

    async fn is_still_there(&self) -> Result<bool, Hidpp20Error> {
        Ok(self.id.is_none() || unit_id(&self.chan, self.slot).await? == self.id)
    }
}

/// The `0x0003` unit ID of the device in `slot`, if it reports one.
async fn unit_id(chan: &Arc<HidppChannel>, slot: u8) -> Result<Option<[u8; 4]>, Hidpp20Error> {
    let root = RootFeature::new(Arc::clone(chan), slot, 0);
    let Some(info) = root.get_feature(DeviceInformationFeature::ID).await? else {
        return Ok(None);
    };
    let information = DeviceInformationFeature::new(Arc::clone(chan), slot, info.index);
    Ok(Some(information.get_device_info().await?.unit_id))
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
            reports: MainWheelReports::default(),
            retry_at: None,
            unit: Unit::open(chan, slot).await?,
            // A wheel reporting no multiplier cannot report in high
            // resolution; one unit per notch keeps its reports exact anyway.
            per_notch: NonZeroU8::new(capabilities.multiplier).unwrap_or(NonZeroU8::MIN),
        })
    }

    /// Resolve once the reports should move to where `wanted` says, or are due
    /// another try.
    pub(super) async fn move_due(&self, mut wanted: watch::Receiver<MainWheelReports>) {
        let moved = async {
            let moved = wanted.wait_for(|reports| *reports != self.reports).await;
            moved.is_ok()
        };
        let retry = async {
            match self.retry_at {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            true = moved => {}
            () = retry => {}
        }
    }

    /// Send the movement reports to `reports` from now on, a wake re-arm
    /// included, even when this attempt fails.
    pub(super) async fn send_to(&mut self, reports: MainWheelReports) {
        self.reports = reports;
        let retrying = self.retry_at.take().is_some();
        match self.try_move().await {
            Ok(true) => debug!(?reports, "main wheel reports moved"),
            Ok(false) => warn!("another device took the mouse's place — its wheel is left alone"),
            Err(error) if refused(&error) => {
                warn!(?error, ?reports, "main wheel refused to move its reports");
            }
            // The mouse may be asleep or out of reach, which is no reason to
            // give up its other controls.
            Err(error) => {
                if !retrying {
                    warn!(
                        ?error,
                        ?reports,
                        "moving the main wheel's reports failed — retrying"
                    );
                }
                self.retry_at = Some(Instant::now() + RETRY_DELAY);
            }
        }
    }

    /// Move the reports if the armed mouse is still in its slot, and say
    /// whether it is.
    async fn try_move(&self) -> Result<bool, Hidpp20Error> {
        let reads = async {
            if self.unit.is_still_there().await? {
                self.modes().await.map(Some)
            } else {
                Ok(None)
            }
        };
        let modes = tokio::time::timeout(ANSWER_BUDGET, reads)
            .await
            .unwrap_or(Err(Hidpp20Error::Channel(ChannelError::Timeout)))?;
        let Some((current, request)) = modes else {
            return Ok(false);
        };
        if documented(current) != documented(request) {
            let write = self
                .feature
                .set_wheel_mode_write_through(request, ANSWER_BUDGET);
            applied(write.await?, request)?;
        }
        Ok(true)
    }

    /// Write the mode that sends the reports where they should go.
    pub(super) async fn apply(&self) -> Result<(), Hidpp20Error> {
        let (current, request) = self.modes().await?;
        write_mode(&self.feature, current, request).await
    }

    /// The wheel's current mode, and the one that sends the reports where they
    /// should go, keeping every firmware-owned field. Native reports come in
    /// the configured mode, which a power cycle drops and nothing else writes
    /// while a session owns the wheel.
    async fn modes(&self) -> Result<(WheelMode, WheelMode), Hidpp20Error> {
        let current = self.feature.get_wheel_mode().await?;
        let mut request = diverted_mode(current, self.divert);
        if self.reports == MainWheelReports::Native {
            request.target = WheelEventTarget::Native;
            if let Some(resolution) = self.restore_resolution {
                request.resolution = resolution;
            }
        }
        Ok((current, request))
    }
}

/// Write `request` unless the wheel's `current` mode already matches it, and
/// check the echo.
async fn write_mode(
    feature: &HiResWheelFeature,
    current: WheelMode,
    request: WheelMode,
) -> Result<(), Hidpp20Error> {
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
    let mut request = current;
    request.target = WheelEventTarget::Native;
    request.resolution = resolution.unwrap_or(current.resolution);
    write_mode(feature, current, request).await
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

/// Whether the wheel answered `error` itself, so that asking again would get
/// the same answer.
fn refused(error: &Hidpp20Error) -> bool {
    match error {
        Hidpp20Error::Feature(kind) => *kind != ErrorType::Busy,
        Hidpp20Error::UnsupportedResponse => true,
        _ => false,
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
    })
}
