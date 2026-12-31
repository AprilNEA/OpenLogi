use std::num::NonZeroU8;

use openlogi_core::binding::{ButtonId, GestureDirection, SwipeAccumulator};
use tokio::sync::mpsc;
use tracing::{debug, trace};

use super::{CaptureRole, CapturedControl, CapturedInput};
use crate::reprog_controls::{ControlId, RawControlEvent, RawWheelEvent, RawWheelResolution};

/// Raw-XY reports carry no source attribution, so the first held source owns
/// the accumulated motion until it is released (first hold wins); the per-hold
/// qualifiers live inside the variant so none can outlive the hold it belongs
/// to.
#[derive(Default)]
enum HoldState {
    /// Raw-XY reports are stray and dropped.
    #[default]
    Idle,
    Holding {
        cid: ControlId,
        button: ButtonId,
        swipe: SwipeAccumulator,
        /// Overlap motion could belong to either control — dropped until the
        /// overlap ends.
        overlap: bool,
        /// The first sample of a fresh hold is not travel made during it. It
        /// carries whatever the sensor accumulated since the previous raw-XY
        /// report — on an MX Master 3S, the hand's return stroke since the last
        /// gesture, thousands of units pointing the wrong way — and on the
        /// haptic panel a contact jump (see
        /// [`crate::reprog_controls::HAPTIC_PANEL_CID`]).
        skip_first_raw_xy: bool,
    },
}

fn begin_hold(
    cid: ControlId,
    button: ButtonId,
    overlap: bool,
    skip_first_raw_xy: bool,
) -> HoldState {
    let mut swipe = SwipeAccumulator::default();
    swipe.begin();
    HoldState::Holding {
        cid,
        button,
        swipe,
        overlap,
        skip_first_raw_xy,
    }
}

#[derive(Default)]
pub(super) struct CaptureAccum {
    hold: HoldState,
    gestures_down: Vec<ControlId>,
    dpi_down: bool,
    /// In press order.
    buttons_down: Vec<ControlId>,
}

#[cfg(test)]
impl CaptureAccum {
    pub(super) fn backdate_hold_for_test(&mut self) {
        if let HoldState::Holding { swipe, .. } = &mut self.hold {
            swipe.backdate_hold_for_test();
        }
    }
}

impl CaptureAccum {
    /// Commits a gesture swipe the instant it crosses the threshold (mid-swipe,
    /// like Options+) rather than on release.
    pub(super) fn on_event(
        &mut self,
        event: RawControlEvent,
        controls: &[CapturedControl],
        sink: &mpsc::UnboundedSender<CapturedInput>,
    ) {
        match event {
            RawControlEvent::DivertedButtons(cids) => {
                // The swipe accumulator belongs to the gesture-mode diverts:
                // raw-XY, or plain for a source without raw XY, whose holds
                // never move and so always end as a click.
                // Plain presses do not enter this hold or also emit a click.
                let held: Vec<(ControlId, ButtonId)> = controls
                    .iter()
                    .filter(|control| {
                        matches!(control.role, CaptureRole::Source | CaptureRole::Gesture)
                            && cids.contains(&control.cid)
                    })
                    .map(|control| (control.cid, control.button))
                    .collect();
                self.hold = match std::mem::take(&mut self.hold) {
                    HoldState::Holding {
                        cid,
                        button,
                        swipe,
                        skip_first_raw_xy,
                        ..
                    } if cids.contains(&cid) => HoldState::Holding {
                        cid,
                        button,
                        swipe,
                        overlap: held.len() > 1,
                        skip_first_raw_xy,
                    },
                    previous => {
                        if let HoldState::Holding {
                            button, mut swipe, ..
                        } = previous
                            && swipe.end()
                        {
                            debug!(%button, "gesture click");
                            let _ =
                                sink.send(CapturedInput::Gesture(button, GestureDirection::Click));
                        }
                        // A source not down in the previous event is a fresh touch, so its
                        // stale first sample is discarded; one that was already held has
                        // had that sample dropped during the overlap.
                        match held.first() {
                            Some(&(cid, button)) => begin_hold(
                                cid,
                                button,
                                held.len() > 1,
                                !self.gestures_down.contains(&cid),
                            ),
                            None => HoldState::Idle,
                        }
                    }
                };
                // Gesture semantics stay separate from the physical lifecycle:
                // click/swipe remains one completed action, while every armed
                // source also contributes one rising and one falling edge to the
                // shared button runtime.
                for &cid in &self.gestures_down {
                    if !held.iter().any(|(held_cid, _)| *held_cid == cid)
                        && let Some(control) = controls.iter().find(|control| control.cid == cid)
                    {
                        let _ = sink.send(CapturedInput::ButtonUp(control.button));
                    }
                }
                for &(cid, button) in &held {
                    if !self.gestures_down.contains(&cid) {
                        let _ = sink.send(CapturedInput::ButtonDown(button));
                    }
                }
                self.gestures_down = held.into_iter().map(|(cid, _)| cid).collect();

                let dpi_down = controls
                    .iter()
                    .any(|control| control.role == CaptureRole::Dpi && cids.contains(&control.cid));
                if dpi_down && !self.dpi_down {
                    let _ = sink.send(CapturedInput::ButtonDown(ButtonId::DpiToggle));
                } else if !dpi_down && self.dpi_down {
                    let _ = sink.send(CapturedInput::ButtonUp(ButtonId::DpiToggle));
                }
                self.dpi_down = dpi_down;

                // A wheel fallback belongs with presses, before supported
                // wheel holds, even when the requests were interleaved.
                for control in [CaptureRole::Press, CaptureRole::WheelHold]
                    .into_iter()
                    .flat_map(|role| controls.iter().filter(move |control| control.role == role))
                {
                    let CapturedControl { cid, button, .. } = *control;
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
        let HoldState::Holding {
            button,
            swipe,
            overlap,
            skip_first_raw_xy,
            ..
        } = &mut self.hold
        else {
            return;
        };
        trace!(dx, dy, %button, "gesture travel");
        // Summing it would commit a bogus direction instantly. It is spent
        // whether or not an overlap would have dropped it anyway.
        if *skip_first_raw_xy {
            *skip_first_raw_xy = false;
            return;
        }
        if *overlap {
            return;
        }
        let _ = sink.send(CapturedInput::Motion {
            button: *button,
            dx,
            dy,
            at: std::time::Instant::now(),
        });
        // The accumulator gates on hold duration internally and drops travel that
        // arrives outside a hold.
        if let Some(direction) = swipe.accumulate(i32::from(dx), i32::from(dy)) {
            debug!(?direction, %button, "gesture committed");
            let _ = sink.send(CapturedInput::Gesture(*button, direction));
        }
    }

    /// Raw wheel carries no source, and the firmware sends it only while a
    /// wheel-hold control is held; a report with none held (a release that
    /// crossed it in flight) is dropped, as is a high-resolution report from a
    /// wheel whose multiplier is unknown, which cannot be scaled to notches.
    pub(super) fn on_raw_wheel(
        &self,
        event: RawWheelEvent,
        controls: &[CapturedControl],
        hires_per_notch: Option<NonZeroU8>,
        sink: &mpsc::UnboundedSender<CapturedInput>,
    ) {
        if event.delta == 0 {
            return;
        }
        let Some(button) = self.buttons_down.iter().find_map(|&down| {
            controls
                .iter()
                .find(|control| control.cid == down && control.role == CaptureRole::WheelHold)
                .map(|control| control.button)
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
