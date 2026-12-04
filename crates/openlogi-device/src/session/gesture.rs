//! Live control capture for one device: divert the device's gesture sources
//! (DPI/ModeShift, the MX dedicated gesture button and/or the MX Master 4
//! haptic panel), and the thumb wheel over HID++ and turn their events
//! into [`CapturedInput`] the GUI can dispatch.
//!
//! [`run_capture_session`] runs on the HID++ channel inventory already holds
//! open for one device, enables diversion on whichever of those controls it
//! exposes, registers one message listener, and restores every control's
//! default mapping on shutdown. Using that one channel matters: a second
//! channel to the same device would split its input-report stream, so all
//! captured controls share this session. The channel lifecycle itself is
//! `session::capture`'s, shared with the keyboard session; this module owns
//! what is armed (`arm`) and what its reports mean (`accum`).
//!
//! The session is transport-only — it has no opinion on what an input *does*.
//! The GUI maps each [`CapturedInput`] to the user's bound action and dispatches
//! it, mirroring how the CGEventTap hook handles the side buttons. The thumb
//! wheel is special: diverting it stops native horizontal scroll, so the GUI
//! re-synthesises scroll from the [`CapturedInput::Scroll`] deltas — the wheel
//! is therefore only diverted when the user's thumbwheel config leaves its
//! defaults (click bound, rotation rebound, or sensitivity changed).
//! The main wheel (`0x2121`) is diverted the same way, but only when the
//! device's smooth-wheel switch asks for it: the GUI then posts eased scrolling
//! from the [`CapturedInput::MainWheel`] reports (`main_wheel`).

mod accum;
mod arm;
pub(super) mod main_wheel;
mod spy;

use std::num::NonZeroU8;
use std::sync::{Arc, Mutex, PoisonError};

use hidpp::feature::hires_wheel::{self, HiResWheelEvent};
use hidpp::protocol::v20;
use openlogi_core::binding::{ButtonId, GestureDirection};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info};

use crate::SharedChannel;
use crate::channel::route::DeviceRoute;

pub use super::capture::CaptureHost;
use super::capture::{ArmedCapture, Liveness, ReportingChangeStream, run_capture};
use accum::CaptureAccum;
pub(crate) use arm::enumerate_controls;
use arm::{ArmedControls, ArmedThumb, ArmedThumbwheel, arm_controls};
pub use main_wheel::MainWheelDivert;
pub(crate) use spy::HostRestore;
use spy::{ArmedOnboard, SpyEdges};
pub use spy::{HostMode, OnboardTarget, SlotRoute};

use super::capture_restore::ArmedReporting;
pub use super::capture_restore::{
    CaptureChannelSlot, CaptureError, CaptureSessionFailure, CaptureSessionOutcome,
    CaptureSessionStop, PendingCaptureRestore,
};
use crate::reprog_controls::{self, ReprogControlsV4};
use crate::thumbwheel::{self, RotationStatus, WheelResolution};

/// One input captured from the active device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapturedInput {
    /// A completed swipe (or tap click) from a diverted gesture source,
    /// tagged with the source control so dispatch resolves it against that
    /// button's own direction map.
    Gesture(ButtonId, GestureDirection),
    /// A diverted button's physical down edge.
    ButtonDown(ButtonId),
    /// Thumb-wheel rotation to re-synthesise on the configured scroll axis.
    /// Emitted while the wheel is diverted (click bound, rotation rebound, or
    /// sensitivity changed).
    Scroll {
        /// Rotation in the wheel's diverted increments. Positive is always
        /// physical forward/up: arming normalises the model-specific polarity
        /// reported by `0x2150 default_dir`.
        increments: i16,
        /// What one revolution measures in each mode, so the dispatcher can
        /// scale those increments back to the wheel's native scroll amount
        /// instead of scrolling by however finely this wheel happens to
        /// report.
        resolution: WheelResolution,
    },
    /// A button this session diverted while arming, reported once per button
    /// before any of its presses. This is a session fact rather than user
    /// input: once a control is diverted, its presses belong to this session,
    /// so an OS hook that still sees the control on the same device is seeing
    /// an echo. Linux 7.3's `hid-logitech-hidpp` re-reports a diverted
    /// Back/Forward on a Bluetooth Signature M650 as evdev buttons (#2158).
    ButtonDiverted(ButtonId),
    /// A button this session no longer diverts after a live reload. The hook
    /// forgets the diversion it recorded at arming so native edges pass again.
    ButtonUndiverted(ButtonId),
    /// A diverted button's physical up edge.
    ButtonUp(ButtonId),
    /// An instantaneous firmware-reported tap with no observable hold
    /// duration, such as the thumb-wheel touch sensor.
    ButtonPulse(ButtonId),
    /// Main-wheel movement while a wheel-hold button is held. The firmware
    /// reports it over `0x1b04` instead of scrolling, so the agent can scroll
    /// horizontally in its place.
    HeldWheel {
        /// The held button the movement belongs to.
        button: ButtonId,
        /// Wheel movement; positive is away from the user.
        delta: i16,
        /// Units of `delta` per wheel notch: 1 for a low-resolution report,
        /// the wheel's `0x2121` multiplier for a high-resolution one.
        per_notch: NonZeroU8,
    },
    /// Main-wheel movement the firmware reports over `0x2121` instead of
    /// scrolling, while the session diverts the wheel so the agent can post
    /// smoothed scrolling for it.
    MainWheel {
        /// Wheel movement; positive is away from the user.
        delta: i16,
        /// Units of `delta` per wheel notch: 1 for a low-resolution report,
        /// the wheel's `0x2121` multiplier for a high-resolution one.
        per_notch: NonZeroU8,
    },
    /// The device power-cycled. Presses still held are over, but nobody let
    /// go: they end without the action a release would run. State the device
    /// forgot with the power cycle, such as a keyboard's G-key profile, starts
    /// over.
    Interrupted,
    /// The session put the mouse in host mode. A session it replaced left
    /// onboard mode, which loads the stored profile's DPI, so the agent
    /// writes the saved one again.
    HostModeEntered,
}

/// HID++-divertable standard buttons: the `0x1b04` control ID and the
/// [`ButtonId`] its press dispatches as. A button is diverted per device only
/// when its binding leaves the default, so an unbound button keeps its native
/// HID behavior (no re-synthesis needed). The Haptic Sense Panel is a gesture
/// source ([`GESTURE_SOURCE_BUTTONS`]), not a member of this table.
///
/// The two wheel-tilt CIDs are the classic "Left/Right Scroll" controls that
/// MX-line mice with a tilting main wheel (MX Anywhere 2S and friends) expose
/// as divertable — the same mechanism Options+ uses to rebind a tilt. Arming
/// only ever diverts what a device's own `getCtrlIdInfo` reports, so listing
/// them here is inert on a mouse whose wheel does not tilt.
pub const DIVERTABLE_STANDARD_BUTTONS: [(u16, ButtonId); 9] = {
    // Destructured rather than indexed: a family that gains a CID stops
    // compiling here instead of silently staying out of the table.
    let [
        back,
        back_multiplatform,
        back_multiplatform_alt,
        back_generic,
    ] = reprog_controls::BACK_CIDS;
    let [forward, forward_multiplatform] = reprog_controls::FORWARD_CIDS;
    [
        (0x0052, ButtonId::MiddleClick),
        (back, ButtonId::Back),
        (back_multiplatform, ButtonId::Back),
        (back_multiplatform_alt, ButtonId::Back),
        (back_generic, ButtonId::Back),
        (forward, ButtonId::Forward),
        (forward_multiplatform, ButtonId::Forward),
        (0x005b, ButtonId::WheelTiltLeft),
        (0x005d, ButtonId::WheelTiltRight),
    ]
};

/// HID++ gesture sources: the `0x1b04` control ID and the [`ButtonId`] it
/// delivers — the dedicated gesture button on most MX mice (and its
/// multiplatform CID on the M720 Triathlon), and the Haptic
/// Sense Panel on MX Master 4 (two distinct physical controls). Each source in
/// gesture mode is diverted with raw-XY, or plainly for its click alone when
/// the control reports no raw XY; one with a non-default single binding
/// instead is plain-diverted like a standard button.
pub const GESTURE_SOURCE_BUTTONS: [(u16, ButtonId); 3] = [
    (reprog_controls::GESTURE_BUTTON_CID, ButtonId::GestureButton),
    (
        reprog_controls::MULTIPLATFORM_GESTURE_BUTTON_CID,
        ButtonId::GestureButton,
    ),
    (reprog_controls::HAPTIC_PANEL_CID, ButtonId::HapticPanel),
];

/// Which of one device's controls a capture session should divert.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaptureSpec {
    /// Divert the thumb wheel over `0x2150`, or Gestures2 gesture 46 on a
    /// device without it (rotation rebind / sensitivity / click bound).
    pub capture_thumbwheel: bool,
    /// Gesture-source CIDs ([`GESTURE_SOURCE_BUTTONS`] members) to divert
    /// with raw-XY — one per source in gesture mode; empty when no HID++
    /// control gestures. A control without raw XY is diverted plainly and
    /// delivers only its click.
    pub divert_gesture_sources: Vec<u16>,
    /// Standard-button CIDs requested as raw-XY gesture sources. A control is
    /// armed only when its HID++ capability flags advertise raw-XY support.
    pub divert_gesture_buttons: Vec<(u16, ButtonId)>,
    /// Buttons to divert as plain presses (no raw-XY): the
    /// [`DIVERTABLE_STANDARD_BUTTONS`] and non-gesturing
    /// [`GESTURE_SOURCE_BUTTONS`] whose binding leaves the default.
    pub divert_buttons: Vec<(u16, ButtonId)>,
    /// Standard-button CIDs bound to wheel-hold. A control advertising
    /// raw-wheel support is diverted with it, so the main wheel reports to the
    /// agent while the button is held; any other divertable control is
    /// diverted as a plain press, so its click still works.
    pub divert_wheel_buttons: Vec<(u16, ButtonId)>,
    /// Divert the main wheel's movement reports over `0x2121`, writing this
    /// mode along with the divert; `None` leaves the wheel native. Inert on a
    /// device without the feature.
    pub divert_main_wheel: Option<MainWheelDivert>,
    /// G-series host mode or onboard profile.
    pub onboard: Option<OnboardTarget>,
}

/// Capture the controls selected by `spec` on `route` until `host.shutdown`
/// resolves, forwarding each event to `host.sink`.
///
/// Each gesture source in `spec.divert_gesture_sources` is diverted with
/// raw-XY, or plainly when the control reports no raw XY: it then cannot
/// swipe, but its click still replaces the firmware action. A source not in
/// gesture mode keeps its native behavior — unless a non-default single
/// binding puts it in `spec.divert_buttons`, in which case it is diverted as
/// a plain button (the OS hook never sees a gesture-source CID, so this is
/// the binding's only delivery path). The DPI/ModeShift capture and the
/// channel-reuse slot are independent of this.
///
/// Runs on the inventory-owned channel `host.registry` currently publishes
/// for `route`: sharing that connection avoids splitting HID++ replies and
/// input reports across two readers, and a registry miss
/// ([`CaptureError::DeviceNotFound`]) is retried by the caller after a later
/// inventory publication. Diverts whichever of those controls the device
/// exposes, and listens. Returns once `host.shutdown` fires (or its sender is
/// dropped). A normal stop restores every diverted control before returning;
/// transport replacement or loss may return
/// [`CaptureSessionOutcome::RestorePending`] for the caller to retry on the
/// current inventory channel.
///
/// `spec` is followed live: a new value is applied on the open channel
/// instead of restarting the session, so a control both specs divert the same
/// way keeps its diversion throughout.
pub async fn run_capture_session(
    route: DeviceRoute,
    mut spec: watch::Receiver<CaptureSpec>,
    host: CaptureHost<'_>,
) -> Result<CaptureSessionOutcome, CaptureSessionFailure> {
    let shared = host.channel_for(&route)?;
    let armed_spec = spec.borrow_and_update().clone();
    let armed = arm_controls(&shared, &armed_spec, host.registry).await?;
    for button in armed.diverted_buttons() {
        let _ = host.sink.send(CapturedInput::ButtonDiverted(button));
    }
    if armed.onboard.as_ref().is_some_and(ArmedOnboard::is_host) {
        let _ = host.sink.send(CapturedInput::HostModeEntered);
    }
    let capture = GestureCapture::new(armed, armed_spec, spec, host.sink.clone(), shared.clone());
    Ok(run_capture(shared, capture, host).await)
}

/// Gesture capture as [`run_capture`] drives it: the armed controls, and the
/// accumulator their reports feed.
struct GestureCapture {
    armed: ArmedControls,
    /// Decode tables for the report handler and the phase a reload is in.
    /// Behind a `Mutex` because the channel's read thread invokes the report
    /// handler by shared reference.
    capture_state: Arc<Mutex<CaptureState>>,
    /// Behind a `Mutex` for the same reason as `capture_state`.
    accum: Arc<Mutex<CaptureAccum>>,
    /// The status of the last thumb-wheel report, for [`thumbwheel_input`].
    /// Behind a `Mutex` for the same reason as `capture_state`.
    thumb_status: Arc<Mutex<RotationStatus>>,
    /// The spec `armed` matches.
    armed_spec: CaptureSpec,
    /// The owner's latest spec for this session.
    requested: watch::Receiver<CaptureSpec>,
    sink: mpsc::UnboundedSender<CapturedInput>,
    spy_edges: Arc<Mutex<SpyEdges>>,
    shared: SharedChannel,
}

type SpyRoutes = Option<(u8, Vec<(u8, ButtonId)>)>;

/// Reprogrammed-control and host-mode spy decode tables the listener reads.
#[derive(Clone)]
struct CaptureRoutes {
    report: ReportRoutes,
    spy: SpyRoutes,
}

impl CaptureRoutes {
    fn from_armed(armed: &ArmedControls) -> Self {
        Self {
            report: ReportRoutes::new(armed),
            spy: armed.onboard.as_ref().and_then(ArmedOnboard::spy),
        }
    }

    fn matches_armed(&self, armed: &ArmedControls) -> bool {
        Self::from_armed(armed) == *self
    }
}

impl PartialEq for CaptureRoutes {
    fn eq(&self, other: &Self) -> bool {
        self.spy == other.spy
            && self.report.reprog_index == other.report.reprog_index
            && self.report.gesture_cids == other.report.gesture_cids
            && self.report.gesture_button_set == other.report.gesture_button_set
            && self.report.thumb_index == other.report.thumb_index
            && self.report.gesture_thumb_index == other.report.gesture_thumb_index
            && self.report.thumb_resolution == other.report.thumb_resolution
            && self.report.dpi_set == other.report.dpi_set
            && self.report.button_set == other.report.button_set
            && self.report.wheel_set == other.report.wheel_set
            && self.report.hires_per_notch == other.report.hires_per_notch
            && self.report.main_wheel == other.report.main_wheel
    }
}

/// Whether the listener decodes against the armed controls or a reload-frozen
/// snapshot while firmware is being rewritten.
enum CaptureState {
    Active(CaptureRoutes),
    Reloading(CaptureRoutes),
}

impl CaptureState {
    fn handler_routes(&self) -> &CaptureRoutes {
        match self {
            Self::Active(routes) | Self::Reloading(routes) => routes,
        }
    }

    fn begin_reload(&mut self) -> CaptureRoutes {
        let before = self.handler_routes().clone();
        *self = Self::Reloading(before.clone());
        before
    }

    fn finish_reload(&mut self, armed: &ArmedControls) -> CaptureRoutes {
        let after = CaptureRoutes::from_armed(armed);
        debug_assert!(after.matches_armed(armed));
        *self = Self::Active(after.clone());
        after
    }
}

impl GestureCapture {
    fn new(
        armed: ArmedControls,
        armed_spec: CaptureSpec,
        requested: watch::Receiver<CaptureSpec>,
        sink: mpsc::UnboundedSender<CapturedInput>,
        shared: SharedChannel,
    ) -> Self {
        Self {
            capture_state: Arc::new(Mutex::new(CaptureState::Active(CaptureRoutes::from_armed(
                &armed,
            )))),
            armed,
            accum: Arc::default(),
            thumb_status: Arc::new(Mutex::new(RotationStatus::Inactive)),
            armed_spec,
            requested,
            sink,
            spy_edges: Arc::default(),
            shared,
        }
    }
}

/// Which armed control each `0x1b04`, `0x2150` and `0x2121` report belongs to.
#[derive(Clone)]
struct ReportRoutes {
    reprog_index: Option<u8>,
    gesture_cids: Vec<u16>,
    gesture_button_set: Vec<(u16, ButtonId)>,
    thumb_index: Option<u8>,
    gesture_thumb_index: Option<u8>,
    thumb_resolution: WheelResolution,
    dpi_set: Vec<u16>,
    button_set: Vec<(u16, ButtonId)>,
    wheel_set: Vec<(u16, ButtonId)>,
    hires_per_notch: Option<NonZeroU8>,
    main_wheel: Option<(u8, NonZeroU8)>,
}

impl ReportRoutes {
    fn new(armed: &ArmedControls) -> Self {
        Self {
            reprog_index: armed.reprog.as_ref().map(ReprogControlsV4::feature_index),
            gesture_cids: armed.gesture_cids.clone(),
            gesture_button_set: armed.gesture_button_cids.clone(),
            thumb_index: armed
                .thumb
                .as_ref()
                .and_then(ArmedThumb::as_thumbwheel)
                .map(|thumb| thumb.wheel.feature_index()),
            gesture_thumb_index: armed.thumb.as_ref().and_then(ArmedThumb::gesture46_index),
            thumb_resolution: armed
                .thumb
                .as_ref()
                .map_or(WheelResolution::UNKNOWN, |thumb| {
                    thumb
                        .as_thumbwheel()
                        .map_or(WheelResolution::UNKNOWN, ArmedThumbwheel::resolution)
                }),
            dpi_set: armed.dpi_cids.clone(),
            // A wheel-hold button's press and release are ordinary button
            // edges; only the raw wheel it unlocks needs its own attribution.
            button_set: armed
                .button_cids
                .iter()
                .chain(&armed.wheel_button_cids)
                .copied()
                .collect(),
            wheel_set: armed.wheel_button_cids.clone(),
            hires_per_notch: armed.hires_per_notch,
            main_wheel: armed
                .main_wheel
                .as_ref()
                .map(|wheel| (wheel.feature_index, wheel.per_notch)),
        }
    }
}

impl ArmedCapture for GestureCapture {
    const NAME: &'static str = "control";
    const LIVENESS: Liveness = Liveness::Watched;

    fn log_active(&self, device_index: u8, wake_rearm: bool) {
        let armed = &self.armed;
        info!(
            index = device_index,
            gesture_sources = armed.gesture_cids.len(),
            gesture_buttons = armed.gesture_button_cids.len(),
            dpi_buttons = armed.dpi_cids.len(),
            buttons = armed.button_cids.len(),
            wheel_buttons = armed.wheel_button_cids.len(),
            thumbwheel = armed.thumb.is_some(),
            gesture_thumbwheel = matches!(armed.thumb, Some(ArmedThumb::Gesture46(_))),
            main_wheel = armed.main_wheel.is_some(),
            spy_buttons = armed
                .onboard
                .as_ref()
                .map_or(0, ArmedOnboard::captured_count),
            wake_rearm,
            "control capture active"
        );
    }

    fn report_handler(
        &self,
        device_index: u8,
        sink: mpsc::UnboundedSender<CapturedInput>,
    ) -> impl Fn(&v20::Message) + Send + Sync + 'static {
        let capture_state = Arc::clone(&self.capture_state);
        let accum = Arc::clone(&self.accum);
        let thumb_status = Arc::clone(&self.thumb_status);
        let spy_edges = Arc::clone(&self.spy_edges);
        spy_edges
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .attach(sink.clone());
        move |msg| {
            let routes = capture_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .handler_routes()
                .clone();
            let spy = routes.spy;
            if let Some((spy_index, captured)) = spy
                && let Some(mask) = spy::decode_mask(msg, device_index, spy_index)
            {
                spy_edges
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .on_mask(mask, &captured, &sink);
                return;
            }
            let ReportRoutes {
                reprog_index,
                ref gesture_cids,
                ref gesture_button_set,
                thumb_index,
                gesture_thumb_index,
                thumb_resolution,
                ref dpi_set,
                ref button_set,
                ref wheel_set,
                hires_per_notch,
                main_wheel,
            } = routes.report;
            if let Some(idx) = reprog_index
                && let Some(event) = reprog_controls::decode_event(msg, device_index, idx)
            {
                // Recover the guard even if a prior holder panicked — the
                // critical section is panic-free, so the data is consistent.
                let mut acc = accum.lock().unwrap_or_else(PoisonError::into_inner);
                acc.on_event(
                    event,
                    gesture_cids,
                    dpi_set,
                    gesture_button_set,
                    button_set,
                    &sink,
                );
                return;
            }
            if let Some(idx) = reprog_index
                && let Some(event) = reprog_controls::decode_raw_wheel_event(msg, device_index, idx)
            {
                accum
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .on_raw_wheel(event, wheel_set, hires_per_notch, &sink);
                return;
            }
            if let Some(idx) = thumb_index
                && let Some(event) = thumbwheel::decode_event(msg, device_index, idx)
            {
                let previous = std::mem::replace(
                    &mut *thumb_status.lock().unwrap_or_else(PoisonError::into_inner),
                    event.rotation_status,
                );
                if let Some(input) = thumbwheel_input(event, previous, thumb_resolution) {
                    let _ = sink.send(input);
                }
                return;
            }
            if let Some(idx) = gesture_thumb_index
                && let Some(step) = thumbwheel::decode_gesture46_step(msg, device_index, idx)
            {
                // Gesture 46 reports no resolution, so its steps pass through
                // as increments; the sign already reads positive-is-up.
                let _ = sink.send(CapturedInput::Scroll {
                    increments: step,
                    resolution: WheelResolution::UNKNOWN,
                });
                return;
            }
            if let Some((idx, per_notch)) = main_wheel
                && let Some(event) = hires_wheel::decode_event(msg, device_index, idx)
            {
                if let HiResWheelEvent::RatchetSwitch(state) = event {
                    // Not input. The inventory's listener on this channel
                    // counts it as a setting change, so clients re-read
                    // SmartShift.
                    debug!(index = device_index, ?state, "wheel ratchet switched");
                } else if let Some(input) = main_wheel::movement_input(event, per_notch) {
                    let _ = sink.send(input);
                }
            }
        }
    }

    fn reset_input_state(&self) {
        *self.accum.lock().unwrap_or_else(PoisonError::into_inner) = CaptureAccum::default();
        // A power cycle ends any roll in progress; carrying it over would
        // swallow the first tap after the reconnect.
        *self
            .thumb_status
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = RotationStatus::Inactive;
        self.spy_edges
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .interrupt();
    }

    async fn retarget_requested(&self) {
        let mut request = self.requested.clone();
        loop {
            if *request.borrow_and_update() != self.armed_spec {
                return;
            }
            if request.changed().await.is_err() {
                // The owner is gone; only shutdown ends the session now.
                std::future::pending::<()>().await;
            }
        }
    }

    async fn retarget(&mut self) -> Result<(), CaptureError> {
        let spec = self.requested.borrow_and_update().clone();
        let before_buttons = self.armed.diverted_buttons();
        let before = {
            let mut state = self
                .capture_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            state.begin_reload()
        };
        if !self.armed.reconfigure(&self.shared, &spec).await {
            *self
                .capture_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = CaptureState::Active(before);
            return Err(super::capture_restore::CaptureError::Hidpp(
                "control capture reload failed".into(),
            ));
        }
        let after_buttons = self.armed.diverted_buttons();
        // Published before the routes that decode their first press.
        for button in after_buttons.difference(&before_buttons).copied() {
            let _ = self.sink.send(CapturedInput::ButtonDiverted(button));
        }
        let after = {
            let mut state = self
                .capture_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            state.finish_reload(&self.armed)
        };
        self.reconcile_input_after_reload(&before.report, &after.report);
        for button in before_buttons.difference(&after_buttons).copied() {
            let _ = self.sink.send(CapturedInput::ButtonUndiverted(button));
        }
        self.armed_spec = spec;
        debug!(
            index = self.shared.device_index(),
            "control capture reloaded"
        );
        Ok(())
    }

    async fn rearm(&self) -> bool {
        self.armed.rearm().await
    }

    fn armed_reporting(&self) -> Option<(&ReprogControlsV4, &[ArmedReporting])> {
        self.armed.armed_reporting()
    }

    fn take_reporting_changes(&mut self) -> Option<ReportingChangeStream> {
        self.armed.take_reporting_changes()
    }

    fn into_pending(self, retired: &SharedChannel) -> Option<PendingCaptureRestore> {
        self.armed.into_pending(retired)
    }
}

impl GestureCapture {
    fn reconcile_input_after_reload(&self, before: &ReportRoutes, after: &ReportRoutes) {
        let mut acc = self.accum.lock().unwrap_or_else(PoisonError::into_inner);
        let after_buttons = after.button_set.clone();
        let after_gestures = after.gesture_cids.clone();
        let after_gesture_buttons = after.gesture_button_set.clone();
        acc.reconcile_after_reload(
            |cid| ReportRoutes::reconcile_capture_unchanged(cid, before, after),
            |cid| {
                after_buttons
                    .iter()
                    .find(|(c, _)| *c == cid)
                    .map(|&(_, button)| button)
                    .or_else(|| {
                        if after_gestures.contains(&cid)
                            || after_gesture_buttons.iter().any(|(c, _)| *c == cid)
                        {
                            GESTURE_SOURCE_BUTTONS
                                .into_iter()
                                .find(|&(c, _)| c == cid)
                                .map(|(_, button)| button)
                                .or_else(|| {
                                    after_gesture_buttons
                                        .iter()
                                        .find(|&&(c, _)| c == cid)
                                        .map(|&(_, button)| button)
                                })
                        } else {
                            None
                        }
                    })
            },
            !after.dpi_set.is_empty(),
            &self.sink,
        );
        if before.thumb_index != after.thumb_index
            || before.gesture_thumb_index != after.gesture_thumb_index
        {
            *self
                .thumb_status
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = RotationStatus::Inactive;
        }
    }
}

impl ReportRoutes {
    fn reconcile_capture_unchanged(cid: u16, before: &Self, after: &Self) -> bool {
        let before_gesture = before.gesture_cids.contains(&cid);
        let after_gesture = after.gesture_cids.contains(&cid);
        let before_gesture_button = before
            .gesture_button_set
            .iter()
            .find(|(c, _)| *c == cid)
            .map(|(_, button)| *button);
        let after_gesture_button = after
            .gesture_button_set
            .iter()
            .find(|(c, _)| *c == cid)
            .map(|(_, button)| *button);
        let before_button = before
            .button_set
            .iter()
            .find(|(c, _)| *c == cid)
            .map(|(_, button)| *button);
        let after_button = after
            .button_set
            .iter()
            .find(|(c, _)| *c == cid)
            .map(|(_, button)| *button);
        (before_gesture && after_gesture)
            || (before_gesture_button == after_gesture_button && before_gesture_button.is_some())
            || (before_button == after_button && before_button.is_some())
    }
}

/// The single input one diverted thumb-wheel report stands for, if any.
///
/// A report is a roll *or* a tap, never both, and `0x2150` says which: the
/// wheel's touch sensor sets `single_tap` for the finger that turned the
/// wheel, so every report from `Start` through `Stop` carries a tap bit that
/// belongs to the roll rather than to the user. `Stop` is the one that needs
/// the status field — it is the release, so it reports no rotation of its own
/// and is otherwise indistinguishable from a tap on a settled wheel.
///
/// A report's own rotation is checked alongside the status rather than
/// through it: both are direct statements that this report is part of a roll,
/// and taking either keeps the roll recognised on a wheel whose firmware
/// leaves byte 4 at zero.
///
/// `previous` is the status of the report before this one. A report with no
/// rotation that follows a roll still open (`Start` or `Active`) ends that
/// roll even when its own status says `Inactive`: the firmware did not report
/// the roll's `Stop`, and this report is the release in its place, tap bit
/// included. Logi Options+ reads the same sequence as a `Stop`
/// (`devio_feature_2150::convert`, "Inconsistent transition from ACTIVE to
/// INACTIVE. Consider this a STOP.").
///
/// A status byte the spec does not define never delivers a tap: only
/// `Inactive` says the wheel is settled. Its rotation still scrolls.
fn thumbwheel_input(
    event: thumbwheel::ThumbwheelEvent,
    previous: RotationStatus,
    resolution: WheelResolution,
) -> Option<CapturedInput> {
    if event.rotation != 0 {
        return Some(CapturedInput::Scroll {
            increments: event.rotation,
            resolution,
        });
    }
    if !event.rotation_status.is_at_rest() || previous.leaves_roll_open() {
        return None;
    }
    event
        .single_tap
        .then_some(CapturedInput::ButtonPulse(ButtonId::Thumbwheel))
}

#[cfg(test)]
mod tests;
