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
use std::time::Duration;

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
/// Weight of the newest tick in the hand's current speed.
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

/// One progress update, positive toward the desktop being switched to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Frame {
    /// Share of the switch completed, in `0.0..=1.0`.
    pub progress: f64,
    /// Progress per second at this update.
    pub velocity: f64,
}

/// Sans-I/O state of one held desktop swipe. Feed it the travel that follows
/// the commit with [`Self::travel`], take one [`Frame`] per [`TICK`] from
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
    /// Hand movement since the last tick, in desktops.
    moved: f64,
    /// The hand's current speed, in desktops per second.
    speed: f64,
    /// The fastest recent speed toward the target, decaying each tick.
    flick: f64,
}

impl SwipeModel {
    pub(super) fn new(dpi: NonZeroU16) -> Self {
        Self {
            dpi,
            hand: 0.0,
            progress: 0.0,
            moved: 0.0,
            speed: 0.0,
            flick: 0.0,
        }
    }

    /// Record `along` units of travel on the committed direction; negative
    /// travel retraces it.
    pub(super) fn travel(&mut self, along: i32) {
        let moved = f64::from(along) / f64::from(self.dpi.get());
        self.hand = (self.hand + moved).clamp(0.0, 1.0);
        self.moved += moved;
    }

    /// Advance one [`TICK`] and return the progress to post for it.
    pub(super) fn tick(&mut self) -> Frame {
        let moved = std::mem::take(&mut self.moved) / TICK.as_secs_f64();
        self.speed += (moved - self.speed) * SPEED_WEIGHT;
        self.flick = (self.flick * FLICK_MEMORY).max(self.speed);

        let step = (self.hand - self.progress) * GLIDE_SHARE;
        self.progress += step;
        Frame {
            progress: self.progress,
            velocity: step / TICK.as_secs_f64(),
        }
    }

    /// Whether releasing now completes the switch or springs back. Judged on
    /// where the hand is, not on how far the glide has caught up with it.
    pub(super) fn release(&self) -> Release {
        let needed = if self.speed <= -RETRACING_SPEED {
            COMPLETE_FROM_RETRACING
        } else if self.flick >= FLICK_SPEED {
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
pub(super) struct Posted {
    pub phase: Phase,
    pub progress: f64,
    /// Finishing velocity in progress per second, on the phases that carry one.
    /// On macOS 27.0.1 an ended swipe switched at every progress and velocity
    /// probed, so the terminal phase alone decides the outcome.
    pub velocity: Option<f64>,
}

impl Posted {
    /// The finished gesture a one-shot switch posts: the whole distance at
    /// once, with a velocity no Dock threshold can reject.
    pub(super) const ONE_SHOT: [Self; 2] = [
        Self {
            phase: Phase::Began,
            progress: 1.0,
            velocity: Some(ONE_SHOT_VELOCITY),
        },
        Self {
            phase: Phase::Ended,
            progress: 1.0,
            velocity: Some(ONE_SHOT_VELOCITY),
        },
    ];
}

const ONE_SHOT_VELOCITY: f64 = 9999.0;
/// Progress changes smaller than this are not worth an event.
const PROGRESS_EPSILON: f64 = 1e-4;

/// The balanced event sequence of one held swipe: exactly one
/// [`Phase::Began`], any number of [`Phase::Changed`], then exactly one
/// terminal phase. Timing and posting belong to the caller.
#[derive(Debug)]
pub(super) struct SwipeSequence {
    model: SwipeModel,
    posted: f64,
    velocity: f64,
}

impl SwipeSequence {
    pub(super) fn new(dpi: NonZeroU16) -> Self {
        Self {
            model: SwipeModel::new(dpi),
            posted: 0.0,
            velocity: 0.0,
        }
    }

    /// The opening event, posted before any travel is applied.
    pub(super) const BEGIN: Posted = Posted {
        phase: Phase::Began,
        progress: 0.0,
        velocity: None,
    };

    /// See [`SwipeModel::travel`].
    pub(super) fn travel(&mut self, along: i32) {
        self.model.travel(along);
    }

    /// Advance one [`TICK`]. `None` when the desktop has not moved.
    pub(super) fn tick(&mut self) -> Option<Posted> {
        let frame = self.model.tick();
        self.velocity = frame.velocity;
        if (frame.progress - self.posted).abs() < PROGRESS_EPSILON {
            return None;
        }
        self.posted = frame.progress;
        Some(Posted {
            phase: Phase::Changed,
            progress: frame.progress,
            velocity: None,
        })
    }

    /// The terminal event for a release at the current state.
    pub(super) fn finish(self) -> Posted {
        match self.model.release() {
            Release::Complete => Posted {
                phase: Phase::Ended,
                progress: self.posted,
                // A flick has usually stopped by the release; finish at the
                // speed the hand asked for, not at the tail of the glide.
                velocity: Some(self.velocity.max(self.model.flick)),
            },
            Release::Cancel => self.cancel(),
        }
    }

    /// Abort an interrupted hold regardless of its travel.
    pub(super) fn cancel(self) -> Posted {
        Posted {
            phase: Phase::Cancelled,
            progress: self.posted,
            velocity: None,
        }
    }
}

#[cfg(test)]
pub(super) mod simulation;
#[cfg(test)]
mod tests;
