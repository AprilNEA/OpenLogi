//! Sans-I/O accumulator for diverted `0x1b04` reports: which armed source
//! holds the raw-XY stream, the button edges and gestures that follow, and
//! which held wheel-hold button the raw wheel belongs to.

use std::num::NonZeroU8;

use openlogi_core::binding::{
    ButtonId, GESTURE_SWIPE_THRESHOLD, GestureDirection, SwipeAccumulator,
};
use tokio::sync::mpsc;
use tracing::{debug, trace};

use super::{CapturedInput, GESTURE_SOURCE_BUTTONS};
use crate::reprog_controls::{RawControlEvent, RawWheelEvent, RawWheelResolution};

/// The hold that owns raw-XY motion, or the absence of one. Raw-XY reports
/// carry no source attribution, so the first held source owns the accumulated
/// motion until it is released (first hold wins); the per-hold qualifiers live
/// inside the variant so none can outlive the hold it belongs to.
#[derive(Default)]
enum HoldState {
    /// No armed gesture source is held: raw-XY reports are stray and dropped.
    #[default]
    Idle,
    /// `cid` began the current hold; its events dispatch as `button`. When the
    /// holder releases, a still-held source takes the hold over.
    Holding {
        /// The `0x1b04` control that owns this hold.
        cid: u16,
        /// The [`ButtonId`] the hold's gestures dispatch as.
        button: ButtonId,
        /// Mid-swipe travel accumulated over this hold.
        swipe: SwipeAccumulator,
        /// A second armed source is held alongside the holder. Overlap motion
        /// could belong to either control — dropped until the overlap ends.
        overlap: bool,
        /// Rejects raw-XY reports that carry an absolute position instead of a
        /// delta (see [`JumpFilter`]).
        jump: JumpFilter,
    },
}

/// Per-hold jump-rejection phase. [`JumpFilter::admit`] is the only transition
/// writer.
#[derive(Debug)]
enum JumpPhase {
    /// A touch-sensor source's first report after contact is an absolute
    /// position — drop the next raw-XY report, then enter [`JumpPhase::Filtering`].
    AwaitingContact,
    /// Peak-based bound active (opening reports use [`RAW_XY_JUMP_FLOOR`] until
    /// `peak` is set).
    Filtering {
        peak: i32,
        consecutive_discards: u32,
    },
    /// The magnitude bound was wrong for this hold; admit the rest.
    Disengaged,
}

/// Per-hold rejection of raw-XY reports that carry an absolute position rather
/// than a delta — a firmware artifact of the MX Master 4 gesture sensors, seen
/// on real hardware under both the haptic panel's CID and the mechanical
/// gesture button's (raw-XY reports carry no CID on the wire, so a jump under
/// either is the same touch-sensor quirk). Summed into [`SwipeAccumulator`]
/// such a report commits a bogus direction — or the wrong axis — before real
/// motion is ever read.
///
/// Two rules:
///
/// * The first report of a hold on a touch-sensor gesture source (the haptic
///   panel or the mechanical gesture button) is dropped outright. On real
///   hardware *every* hold opens with one — an absolute position hundreds to
///   thousands of units off, discardable by position in the hold because
///   there is exactly one and it is always first. A standard button
///   repurposed as a raw-XY gesture source reports the relative pointer sensor
///   from its first sample, so its first report is not pre-emptively dropped.
/// * A later report whose dominant axis exceeds the hold's bound is dropped.
///   The bound is [`RAW_XY_JUMP_RATIO`]× the largest report admitted so far
///   this hold, floored at [`RAW_XY_JUMP_FLOOR`]. Raw-XY travel scales with
///   the pointer resolution — measured ≤ ~35 units/report on an MX Master 4
///   at 400 DPI, up to ~550 for a fast swipe at 8000 — so a fixed unit bound
///   cannot fit both ends; keying it on the hold's own peak makes it
///   proportional without reading the DPI. The peak is used rather than a
///   mean because the contact jump is followed by a handful of ~1-unit
///   settling reports: a mean keyed on those starves the real swipe that
///   follows (observed on hardware); a peak only ever grows. The floor
///   governs a hold's opening reports, before its peak is set, and clears the
///   fastest opening reports seen at 8000 DPI. A run of
///   [`RAW_XY_JUMP_DISENGAGE_AFTER`] reports all tripping the bound means it
///   is wrong for the device, so the filter disengages for the rest of the
///   hold rather than starve it — the worst case is a few reports of latency,
///   never a lost gesture.
#[derive(Debug)]
struct JumpFilter {
    phase: JumpPhase,
}

/// Multiple of a hold's largest admitted report past which a single raw-XY
/// report is an absolute-position artifact rather than real motion.
const RAW_XY_JUMP_RATIO: i32 = 5;

/// Lower bound on [`JumpFilter`]'s per-hold bound, for the opening reports
/// before a peak is established: twelve times a whole swipe's commit travel
/// ([`GESTURE_SWIPE_THRESHOLD`]). A swipe ramping from zero does not reach this
/// in one report at any resolution — the fastest opening reports measured on an
/// MX Master 4 at 8000 DPI ran to ~550.
const RAW_XY_JUMP_FLOOR: i32 = 12 * GESTURE_SWIPE_THRESHOLD;

/// An unbroken run of dropped reports this long means the bound is wrong for
/// the device; [`JumpFilter`] then stops filtering the hold.
const RAW_XY_JUMP_DISENGAGE_AFTER: u32 = 4;

impl JumpFilter {
    /// `contact_source`: touch-sensor gesture control whose first report after
    /// contact is a jump. `contact_spent`: that report was already seen (during
    /// overlap on a prior holder, or ticked before takeover) — skip
    /// [`JumpPhase::AwaitingContact`].
    fn new(contact_source: bool, contact_spent: bool) -> Self {
        let phase = if contact_source && !contact_spent {
            JumpPhase::AwaitingContact
        } else {
            JumpPhase::Filtering {
                peak: 0,
                consecutive_discards: 0,
            }
        };
        Self { phase }
    }

    /// Whether this raw-XY report is real motion for the swipe accumulator to
    /// sum. `false` drops it as an absolute-position artifact.
    fn admit(&mut self, dx: i16, dy: i16) -> bool {
        match &mut self.phase {
            JumpPhase::AwaitingContact => {
                self.phase = JumpPhase::Filtering {
                    peak: 0,
                    consecutive_discards: 0,
                };
                false
            }
            JumpPhase::Disengaged => true,
            JumpPhase::Filtering {
                peak,
                consecutive_discards,
            } => {
                let dominant = i32::from(dx.unsigned_abs().max(dy.unsigned_abs()));
                let bound = RAW_XY_JUMP_FLOOR.max(RAW_XY_JUMP_RATIO.saturating_mul(*peak));
                if dominant <= bound {
                    *peak = (*peak).max(dominant);
                    *consecutive_discards = 0;
                    true
                } else {
                    *consecutive_discards = consecutive_discards.saturating_add(1);
                    if *consecutive_discards >= RAW_XY_JUMP_DISENGAGE_AFTER {
                        self.phase = JumpPhase::Disengaged;
                        true
                    } else {
                        false
                    }
                }
            }
        }
    }
}

/// Begin a hold for `cid`, its swipe accumulator started fresh.
fn begin_hold(cid: u16, button: ButtonId, overlap: bool, contact_spent: bool) -> HoldState {
    let mut swipe = SwipeAccumulator::default();
    swipe.begin();
    HoldState::Holding {
        cid,
        button,
        swipe,
        overlap,
        jump: JumpFilter::new(gesture_source_button(cid).is_some(), contact_spent),
    }
}

/// Movement + button state accumulated across messages. Lives behind a `Mutex`
/// because the channel's read thread invokes the listener by shared reference.
#[derive(Default)]
pub(super) struct CaptureAccum {
    /// The hold owning raw-XY motion, if any (see [`HoldState`]).
    hold: HoldState,
    /// The armed gesture sources held in the last event, for rising/falling
    /// button-edge detection.
    gestures_down: Vec<u16>,
    /// Whether any DPI/ModeShift control was held in the last event — for
    /// rising-edge press detection.
    dpi_down: bool,
    /// Diverted standard-button and wheel-hold CIDs held in the last event,
    /// in press order.
    buttons_down: Vec<u16>,
    /// A raw-XY report arrived while two armed sources were held. Used at
    /// takeover to decide whether a touch-sensor source's contact sample was
    /// already ticked on the prior holder's filter — not merely whether the
    /// source was held (held alone does not consume contact).
    overlap_raw_xy_seen: bool,
}

#[cfg(test)]
impl CaptureAccum {
    /// Test-only seam mirroring [`SwipeAccumulator::backdate_hold_for_test`]
    /// for the current hold. A no-op while idle.
    pub(super) fn backdate_hold_for_test(&mut self) {
        if let HoldState::Holding { swipe, .. } = &mut self.hold {
            swipe.backdate_hold_for_test();
        }
    }
}

/// The [`ButtonId`] a gesture-source CID dispatches as, per
/// [`GESTURE_SOURCE_BUTTONS`]; `None` for a CID that is not a gesture source.
/// A spec listing an unknown CID therefore never begins a hold — the press is
/// dropped rather than misattributed.
fn gesture_source_button(cid: u16) -> Option<ButtonId> {
    GESTURE_SOURCE_BUTTONS
        .into_iter()
        .find(|&(c, _)| c == cid)
        .map(|(_, button)| button)
}

fn captured_gesture_button(cid: u16, gesture_button_cids: &[(u16, ButtonId)]) -> Option<ButtonId> {
    gesture_source_button(cid).or_else(|| {
        gesture_button_cids
            .iter()
            .find(|&&(candidate, _)| candidate == cid)
            .map(|&(_, button)| button)
    })
}

impl CaptureAccum {
    /// Update the accumulator and emit on a decoded `0x1b04` event: preserve
    /// physical button edges, and commit a gesture swipe the instant it
    /// crosses the threshold (mid-swipe, like Options+) rather than on release.
    pub(super) fn on_event(
        &mut self,
        event: RawControlEvent,
        gesture_cids: &[u16],
        dpi_cids: &[u16],
        gesture_button_cids: &[(u16, ButtonId)],
        button_cids: &[(u16, ButtonId)],
        sink: &mpsc::UnboundedSender<CapturedInput>,
    ) {
        match event {
            RawControlEvent::DivertedButtons(cids) => {
                // The swipe accumulator belongs to the gesture-mode diverts:
                // raw-XY, or plain for a source without raw XY, whose holds
                // never move and so always end as a click.
                // When a gesture-source control is instead diverted as a plain
                // button (a single binding, not gesture mode), its press must flow
                // through the `button_cids` loop only — not also emit a click.
                let held: Vec<(u16, ButtonId)> = gesture_cids
                    .iter()
                    .filter(|cid| cids.contains(cid))
                    .filter_map(|&cid| gesture_source_button(cid).map(|b| (cid, b)))
                    .chain(
                        gesture_button_cids
                            .iter()
                            .copied()
                            .filter(|(cid, _)| cids.contains(cid)),
                    )
                    .collect();
                self.hold = match std::mem::take(&mut self.hold) {
                    // The holder is still down. While a second armed source is
                    // held alongside it, unattributed raw-XY motion is dropped
                    // (see [`HoldState::Holding::overlap`]).
                    HoldState::Holding {
                        cid,
                        button,
                        swipe,
                        jump,
                        ..
                    } if cids.contains(&cid) => HoldState::Holding {
                        cid,
                        button,
                        swipe,
                        overlap: held.len() > 1,
                        jump,
                    },
                    previous => {
                        // No holder, or the holder released: a released hold that
                        // never committed a direction is a plain click...
                        if let HoldState::Holding {
                            button, mut swipe, ..
                        } = previous
                            && swipe.end()
                        {
                            debug!(%button, "gesture click");
                            let _ =
                                sink.send(CapturedInput::Gesture(button, GestureDirection::Click));
                        }
                        // ...and the first still-held source begins (or takes
                        // over) the hold with a fresh [`JumpFilter`] keyed to that
                        // source. A freshly touched touch-sensor source still
                        // discards its contact report; one already held during
                        // overlap has spent that sample on the prior holder's
                        // filter ticks.
                        if let Some(&(cid, button)) = held.first() {
                            let contact_spent =
                                self.overlap_raw_xy_seen && self.gestures_down.contains(&cid);
                            self.overlap_raw_xy_seen = false;
                            begin_hold(cid, button, held.len() > 1, contact_spent)
                        } else {
                            self.overlap_raw_xy_seen = false;
                            HoldState::Idle
                        }
                    }
                };
                // Gesture semantics stay separate from the physical lifecycle:
                // click/swipe remains one completed action, while every armed
                // source also contributes one rising and one falling edge to the
                // shared button runtime.
                for &cid in &self.gestures_down {
                    if !held.iter().any(|(held_cid, _)| *held_cid == cid)
                        && let Some(button) = captured_gesture_button(cid, gesture_button_cids)
                    {
                        let _ = sink.send(CapturedInput::ButtonUp(button));
                    }
                }
                for &(cid, button) in &held {
                    if !self.gestures_down.contains(&cid) {
                        let _ = sink.send(CapturedInput::ButtonDown(button));
                    }
                }
                self.gestures_down = held.into_iter().map(|(cid, _)| cid).collect();

                let dpi_down = dpi_cids.iter().any(|cid| cids.contains(cid));
                if dpi_down && !self.dpi_down {
                    let _ = sink.send(CapturedInput::ButtonDown(ButtonId::DpiToggle));
                } else if !dpi_down && self.dpi_down {
                    let _ = sink.send(CapturedInput::ButtonUp(ButtonId::DpiToggle));
                }
                self.dpi_down = dpi_down;

                for &(cid, button) in button_cids {
                    let down = cids.contains(&cid);
                    let was_down = self.buttons_down.contains(&cid);
                    if down && !was_down {
                        let _ = sink.send(CapturedInput::ButtonDown(button));
                        self.buttons_down.push(cid);
                    } else if !down && was_down {
                        let _ = sink.send(CapturedInput::ButtonUp(button));
                        self.buttons_down.retain(|&c| c != cid);
                    }
                }
            }
            RawControlEvent::RawXy { dx, dy } => {
                self.on_raw_xy(dx, dy, sink);
            }
        }
    }

    fn on_raw_xy(&mut self, dx: i16, dy: i16, sink: &mpsc::UnboundedSender<CapturedInput>) {
        // Every raw-XY report as it arrives off the wire, before any filtering —
        // the sequence to capture when characterising the jump artifact or a
        // gesture's feel on a given device and DPI (`…gesture=trace`).
        trace!(dx, dy, "gesture: raw-XY report");
        // Motion is attributed to the holding source; outside a hold the report
        // is stray and dropped.
        let HoldState::Holding {
            button,
            swipe,
            overlap,
            jump,
            ..
        } = &mut self.hold
        else {
            return;
        };
        // Tick the jump filter on every raw-XY report of the hold — including one
        // dropped for overlap below — so its "first report after contact" and its
        // per-report scale track the whole hold, not just its unambiguous stretch.
        let real_motion = jump.admit(dx, dy);
        // While two armed sources are held the report could belong to either
        // control — drop it rather than miscommit a swipe through the holder's map.
        if *overlap {
            // Record that raw-XY was seen during overlap so a later takeover
            // knows a touch-sensor contact sample may already have been ticked.
            // Held-state membership alone is not contact consumption.
            self.overlap_raw_xy_seen = true;
            return;
        }
        // Drop a report that carries an absolute position instead of a delta:
        // summing it would let one report commit a bogus direction (see
        // [`JumpFilter`]).
        if !real_motion {
            debug!(dx, dy, %button, "gesture: discarded raw-XY jump artifact");
            return;
        }
        // Commit the instant a clean direction emerges (mid-swipe, repeatable per hold);
        // the accumulator gates on hold duration internally and drops travel that
        // arrives outside a hold.
        if let Some(direction) = swipe.accumulate(i32::from(dx), i32::from(dy)) {
            debug!(?direction, %button, "gesture committed");
            let _ = sink.send(CapturedInput::Gesture(*button, direction));
        }
    }

    /// Attribute one raw wheel report to the earliest-pressed wheel-hold
    /// button still held. Raw wheel carries no source, and the firmware sends
    /// it only while such a control is held; a report with none held (a
    /// release that crossed it in flight) is dropped, as is a high-resolution
    /// report from a wheel whose multiplier is unknown, which cannot be
    /// scaled to notches.
    pub(super) fn on_raw_wheel(
        &self,
        event: RawWheelEvent,
        wheel_button_cids: &[(u16, ButtonId)],
        hires_per_notch: Option<NonZeroU8>,
        sink: &mpsc::UnboundedSender<CapturedInput>,
    ) {
        if event.delta == 0 {
            return;
        }
        let Some(button) = self.buttons_down.iter().find_map(|&down| {
            wheel_button_cids
                .iter()
                .find(|&&(cid, _)| cid == down)
                .map(|&(_, button)| button)
        }) else {
            trace!(
                delta = event.delta,
                "raw wheel with no wheel-hold button held — dropped"
            );
            return;
        };
        let per_notch = match event.resolution {
            RawWheelResolution::Low => NonZeroU8::MIN,
            RawWheelResolution::High => {
                let Some(per_notch) = hires_per_notch else {
                    debug!(%button, "high-resolution raw wheel without a known multiplier — dropped");
                    return;
                };
                per_notch
            }
        };
        let _ = sink.send(CapturedInput::HeldWheel {
            button,
            delta: event.delta,
            per_notch,
        });
    }
}

/// Test seam for the pre-existing raw-XY/plain-button cases, none of which
/// carries a standard-button gesture hold.
#[cfg(test)]
pub(super) fn handle_reprog(
    acc: &mut CaptureAccum,
    event: RawControlEvent,
    gesture_cids: &[u16],
    dpi_cids: &[u16],
    button_cids: &[(u16, ButtonId)],
    sink: &mpsc::UnboundedSender<CapturedInput>,
) {
    acc.on_event(event, gesture_cids, dpi_cids, &[], button_cids, sink);
}

#[cfg(test)]
mod jump_filter_tests {
    use super::{JumpFilter, RAW_XY_JUMP_DISENGAGE_AFTER, RAW_XY_JUMP_FLOOR};

    fn jump_floor() -> i16 {
        i16::try_from(RAW_XY_JUMP_FLOOR).unwrap()
    }

    #[test]
    fn jump_filter_drops_a_contact_sources_first_report_always() {
        let mut f = JumpFilter::new(true, false);
        assert!(!f.admit(4, 2));
        assert!(f.admit(4, 2));
    }

    #[test]
    fn jump_filter_skips_awaiting_contact_when_contact_was_already_spent() {
        let mut f = JumpFilter::new(true, true);
        assert!(f.admit(120, 5));
    }

    /// Reverted line (pre-fix): `contact_spent = self.gestures_down.contains(&cid)`.
    /// After overlap consumed a contact jump on the holder's filter, takeover with
    /// `contact_spent: false` re-enters [`JumpPhase::AwaitingContact`] and drops the
    /// first real motion report — which is why
    /// `overlap_contact_then_takeover_does_not_redrop_real_motion` fails when that
    /// line is restored.
    #[test]
    fn overlap_takeover_counter_proof_held_membership_redrops_real_motion() {
        let mut reverted = JumpFilter::new(true, false);
        assert!(
            !reverted.admit(120, 5),
            "takeover without contact_spent wrongly drops the first real motion"
        );
        let mut fixed = JumpFilter::new(true, true);
        assert!(
            fixed.admit(120, 5),
            "overlap raw-XY must mark contact spent so real motion is admitted"
        );
    }

    #[test]
    fn jump_filter_keeps_a_non_contact_sources_first_report() {
        let mut f = JumpFilter::new(false, false);
        assert!(f.admit(30, 2));
    }

    #[test]
    fn jump_filter_still_rejects_a_first_report_jump_from_a_non_contact_source() {
        let mut f = JumpFilter::new(false, false);
        assert!(!f.admit(jump_floor() + 1, 0));
    }

    #[test]
    fn jump_filter_drops_a_stray_mid_hold_jump() {
        let mut f = JumpFilter::new(false, false);
        assert!(f.admit(40, 3));
        assert!(f.admit(55, 4));
        assert!(!f.admit(jump_floor() + 900, 40));
        assert!(f.admit(60, 5));
    }

    #[test]
    fn jump_filter_bound_grows_with_the_hold_so_a_fast_swipe_is_never_filtered() {
        let mut f = JumpFilter::new(true, false);
        assert!(!f.admit(1500, 90));
        let mut prev = 30i16;
        for _ in 0..12 {
            let step = prev + prev / 2;
            assert!(
                f.admit(step, step / 8),
                "ramping step {step} must be admitted"
            );
            prev = step;
        }
        assert!(
            prev > jump_floor(),
            "the ramp climbed past the opening floor"
        );
    }

    #[test]
    fn jump_filter_tiny_settling_reports_do_not_poison_the_bound() {
        let mut f = JumpFilter::new(true, false);
        assert!(!f.admit(3200, 180));
        for _ in 0..8 {
            assert!(f.admit(-1, 0));
        }
        for step in [-11, -28, -46, -75, -99, -60] {
            assert!(
                f.admit(step, -4),
                "real motion after settling must be admitted"
            );
        }
    }

    #[test]
    fn jump_filter_disengages_when_every_report_trips_the_bound() {
        let mut f = JumpFilter::new(false, false);
        let big = jump_floor() / 3 * 4;
        for _ in 0..RAW_XY_JUMP_DISENGAGE_AFTER - 1 {
            assert!(!f.admit(big, 10));
        }
        assert!(f.admit(big, 10));
        assert!(f.admit(big, 10));
    }

    #[test]
    fn jump_filter_an_isolated_jump_never_disengages() {
        let mut f = JumpFilter::new(false, false);
        for _ in 0..6 {
            assert!(!f.admit(jump_floor() + 500, 30));
            assert!(f.admit(40, 3));
        }
        assert!(!f.admit(jump_floor() + 500, 30));
    }

    #[test]
    fn jump_filter_does_not_return_to_awaiting_contact_after_disengaging() {
        let mut f = JumpFilter::new(true, false);
        assert!(!f.admit(1500, 90));
        let big = jump_floor() / 3 * 4;
        for _ in 0..RAW_XY_JUMP_DISENGAGE_AFTER - 1 {
            assert!(!f.admit(big, 10));
        }
        assert!(f.admit(big, 10));
        assert!(f.admit(1, 0));
        assert!(f.admit(9999, 9999));
    }
}
