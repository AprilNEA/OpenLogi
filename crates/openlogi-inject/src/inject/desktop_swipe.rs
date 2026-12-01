//! Hand-following desktop-swipe model, independent of macOS FFI for regression tests.
//!
//! A one-shot Space switch posts a finished gesture: the desktop jumps the
//! instant a direction commits and ignores the rest of the hold. This model
//! instead turns the travel that follows the commit into a progress curve the
//! Dock can track, and decides on release whether the swipe completes or
//! springs back.
//!
//! The lifecycle follows the desktop-swipe handler shipped in Logitech
//! Options+ 2.8.98 (`gesture_handler_desktop_swipe`, read from the agent's
//! disassembly): open at the direction lock, update on an 11 ms timer that
//! glides toward the hand, and complete or cancel on release. The scale from
//! travel to progress is OpenLogi's own. Feeding raw-XY counts through that
//! handler's arithmetic crossed a whole desktop in a few millimetres on an
//! MX Master 3S, so the desktop snapped across instead of moving with the hand.

use std::num::NonZeroU16;
use std::sync::atomic::Ordering;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use super::{DesktopSwipeTravel, SwipeInput};

/// Period of the progress updates posted while a swipe is held.
pub(super) const TICK: Duration = Duration::from_millis(11);

/// Share of the remaining distance to the hand the desktop covers each tick.
/// The remainder carries over, which smooths the 8 ms report cadence into the
/// 11 ms update cadence without the desktop visibly trailing the hand.
const GLIDE_SHARE: f64 = 0.25;
/// A release at least this far across completes the switch.
const COMPLETE_FROM: f64 = 0.25;
/// A release that is retracing the swipe needs to be this far across instead.
const COMPLETE_FROM_RETRACING: f64 = 0.6;
/// A flick completes from much nearer the start: the hand was recently moving
/// this fast toward the target, in desktops per second.
const FLICK_SPEED: f64 = 1.5;
const COMPLETE_FROM_FLICK: f64 = 0.06;
/// Per-tick decay of the remembered flick speed. A flick is usually over a
/// tenth of a second or two before the button comes up, so it has to outlive
/// the stop; a second later it no longer counts.
const FLICK_MEMORY: f64 = 0.97;
/// How much a tick of movement contributes to the estimated hand speed.
const SPEED_WEIGHT: f64 = 0.3;
/// Hand speed back toward the start, in desktops per second, that counts as
/// retracing rather than settling.
const RETRACING_SPEED: f64 = 0.5;

/// What a release does with the swipe in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Release {
    /// Finish the switch to the adjacent desktop.
    Complete,
    /// Spring back to the desktop the swipe started on.
    Cancel,
}

/// Sans-I/O state of one held desktop swipe. Feed it the travel that follows
/// the commit with [`Self::travel`], take progress once per [`TICK`] from
/// [`Self::tick`], and ask [`Self::release`] when the button comes up.
#[derive(Debug)]
pub(super) struct SwipeModel {
    /// One inch of sensor travel, in counts at the DPI captured on admission.
    dpi: NonZeroU16,
    /// Where the hand has asked the desktop to be, in `0.0..=1.0`. One hold
    /// switches at most one desktop and never past the one it started on.
    hand: f64,
    /// Where the desktop is: it glides toward `hand`.
    progress: f64,
    /// Capture time of the most recent movement report.
    last_motion: Option<Instant>,
    /// The hand's current speed, in desktops per second.
    speed: f64,
    /// The fastest recent speed toward the target, decaying with elapsed time.
    flick: f64,
}

impl SwipeModel {
    pub(super) fn new(dpi: NonZeroU16) -> Self {
        Self {
            dpi,
            hand: 0.0,
            progress: 0.0,
            last_motion: None,
            speed: 0.0,
            flick: 0.0,
        }
    }

    /// Record `along` units of travel on the committed direction; negative
    /// travel retraces it.
    pub(super) fn travel(&mut self, along: i32, at: Instant) {
        let moved = f64::from(along) / f64::from(self.dpi.get());
        self.hand = (self.hand + moved).clamp(0.0, 1.0);
        let (speed, flick) = self.motion_at(at);
        self.last_motion = Some(at);
        self.speed = speed + moved * SPEED_WEIGHT / TICK.as_secs_f64();
        self.flick = flick.max(self.speed);
    }

    fn motion_at(&self, at: Instant) -> (f64, f64) {
        let ticks = self.last_motion.map_or(0.0, |last| {
            at.saturating_duration_since(last).as_secs_f64() / TICK.as_secs_f64()
        });
        (
            self.speed * (1.0 - SPEED_WEIGHT).powf(ticks),
            self.flick * FLICK_MEMORY.powf(ticks),
        )
    }

    /// Advance one [`TICK`] and return the progress to post for it.
    pub(super) fn tick(&mut self) -> f64 {
        let step = (self.hand - self.progress) * GLIDE_SHARE;
        self.progress += step;
        self.progress
    }

    /// Whether releasing now completes the switch or springs back. Judged on
    /// where the hand is, not on how far the glide has caught up with it.
    fn release(&self, at: Instant) -> Release {
        let (speed, flick) = self.motion_at(at);
        let needed = if speed <= -RETRACING_SPEED {
            COMPLETE_FROM_RETRACING
        } else if flick >= FLICK_SPEED {
            COMPLETE_FROM_FLICK
        } else {
            COMPLETE_FROM
        };
        if self.hand >= needed {
            Release::Complete
        } else {
            Release::Cancel
        }
    }
}

/// Gesture phase of one posted swipe event, as the Dock numbers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum Phase {
    Began = 1,
    Changed = 2,
    Ended = 4,
    Cancelled = 8,
}

/// One swipe event to post, positive toward the desktop being switched to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Posted {
    Began {
        progress: f64,
        legacy_velocity: Option<f64>,
    },
    Changed(f64),
    Ended {
        progress: f64,
        velocity: f64,
    },
    Cancelled(f64),
}

impl Posted {
    /// The finished gesture a one-shot switch posts: the whole distance at
    /// once, with a velocity no Dock threshold can reject.
    pub(super) const ONE_SHOT: [Self; 2] = [
        Self::Began {
            progress: 1.0,
            legacy_velocity: Some(ONE_SHOT_VELOCITY),
        },
        Self::Ended {
            progress: 1.0,
            velocity: ONE_SHOT_VELOCITY,
        },
    ];

    pub(super) fn phase(self) -> Phase {
        match self {
            Self::Began { .. } => Phase::Began,
            Self::Changed(_) => Phase::Changed,
            Self::Ended { .. } => Phase::Ended,
            Self::Cancelled(_) => Phase::Cancelled,
        }
    }

    pub(super) fn progress(self) -> f64 {
        match self {
            Self::Began { progress, .. }
            | Self::Ended { progress, .. }
            | Self::Changed(progress)
            | Self::Cancelled(progress) => progress,
        }
    }

    pub(super) fn legacy_velocity(self) -> Option<f64> {
        match self {
            Self::Began {
                legacy_velocity, ..
            } => legacy_velocity,
            Self::Ended { velocity, .. } => Some(velocity),
            Self::Changed(_) | Self::Cancelled(_) => None,
        }
    }
}

pub(super) const ONE_SHOT_VELOCITY: f64 = 9999.0;
/// Progress changes smaller than this are not worth an event.
const PROGRESS_EPSILON: f64 = 1e-4;

/// The balanced event sequence of one held swipe: exactly one
/// [`Phase::Began`], any number of [`Phase::Changed`], then exactly one
/// terminal phase. Timing and posting belong to the caller.
#[derive(Debug)]
pub(super) struct SwipeSequence {
    model: SwipeModel,
    posted: f64,
}

impl SwipeSequence {
    /// Construct the running swipe and its opening event together.
    pub(super) fn begin(dpi: NonZeroU16) -> (Self, Posted) {
        (
            Self {
                model: SwipeModel::new(dpi),
                posted: 0.0,
            },
            Posted::Began {
                progress: 0.0,
                legacy_velocity: None,
            },
        )
    }

    /// See [`SwipeModel::travel`].
    pub(super) fn travel(&mut self, along: i32, at: Instant) {
        self.model.travel(along, at);
    }

    /// Advance one [`TICK`]. `None` when the desktop has not moved.
    pub(super) fn tick(&mut self) -> Option<Posted> {
        let progress = self.model.tick();
        if (progress - self.posted).abs() < PROGRESS_EPSILON {
            return None;
        }
        self.posted = progress;
        Some(Posted::Changed(progress))
    }

    /// The terminal event for a release at the physical button-up time.
    pub(super) fn finish(self, at: Instant) -> Posted {
        match self.model.release(at) {
            Release::Complete => Posted::Ended {
                progress: self.posted,
                // Preserve the flick through the tail of the glide.
                velocity: self.model.motion_at(at).1,
            },
            Release::Cancel => self.cancel(),
        }
    }

    /// Abort an interrupted hold regardless of its travel.
    pub(super) fn cancel(self) -> Posted {
        Posted::Cancelled(self.posted)
    }
}

/// Drive one physical hold. A timeout requests a progress frame; input
/// reports carry their own capture times for the release decision.
pub(super) fn follow(
    input: &DesktopSwipeTravel,
    mut next: impl FnMut() -> Result<SwipeInput, RecvTimeoutError>,
    mut post: impl FnMut(Posted) -> bool,
) -> Phase {
    // Claim the opening after native preparation. A dropped track wins even
    // when its queued movement has not been read yet.
    if input.start_gate.swap(true, Ordering::AcqRel) {
        return Phase::Cancelled;
    }
    let (mut sequence, began) = SwipeSequence::begin(input.dpi);
    if !post(began) {
        return Phase::Cancelled;
    }
    let terminal = loop {
        match next() {
            Ok(SwipeInput::Travel { along, at }) => sequence.travel(along, at),
            Ok(SwipeInput::Release(at)) => break sequence.finish(at),
            Err(RecvTimeoutError::Timeout) => {
                if let Some(frame) = sequence.tick() {
                    post(frame);
                }
            }
            Err(RecvTimeoutError::Disconnected) => break sequence.cancel(),
        }
    };
    post(terminal);
    terminal.phase()
}

#[cfg(test)]
pub(super) mod simulation;
#[cfg(test)]
mod tests;
