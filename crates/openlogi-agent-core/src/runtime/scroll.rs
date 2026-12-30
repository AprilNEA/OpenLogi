//! Traditional wheel output owned by one dedicated worker.
//!
//! Hook callbacks submit typed wheel impulses through [`ScrollInputHandle`]
//! without blocking. The worker either scales and emits them directly,
//! evaluates finite smooth motion from absolute timestamps, or, with smoothing
//! off, wraps a diverted horizontal wheel in a phased gesture. Pixel-precise
//! input never enters this runtime, so native trackpad and continuous wheel
//! streams cannot be mixed with wheel ticks.
//!
//! With momentum scrolling on
//! ([`MomentumScrolling`](openlogi_core::config::MomentumScrolling)), a
//! smoothed main wheel tracks velocity: its free-spin detector tells ratchet
//! scrolling from a SmartShift free spin, active input updates a smoothly
//! followed speed target, and quiet input uses the configured coast curve.
//! On Windows the same curve shapes a gain applied to incoming wheel reports,
//! so the page keeps moving after the coast ends while reports are still
//! arriving. A finger stopping the wheel ends the motion at once.
//! Off, the wheel eases exactly as any other wheel does.

mod free_spin;
mod glide;
mod reverse_lock;
mod velocity;
mod worker;

pub use worker::{ScrollInputHandle, ScrollPreferences, ScrollRuntime};

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use openlogi_core::config::MomentumParams;
use openlogi_core::scroll::ScrollDelta;
use openlogi_inject::SmoothScrollPhase;

use self::free_spin::{FreeSpinDetector, WheelPhase};
use self::reverse_lock::{Admit, ReverseLock};
use self::velocity::Velocity;
use crate::runtime::HidppSessionId;

/// Duration of every crisp segment: momentum scrolling's notch steps.
const CRISP_STEP_DURATION: Duration = Duration::from_millis(40);
/// Output cadence. Position is evaluated from absolute time, so delayed wakes
/// do not slow or lengthen the animation.
const FRAME_PERIOD: Duration = Duration::from_millis(8);
/// Quiet time after the last phased tick that ends the gesture. A wheel has no
/// release event, so idleness is the only end-of-gesture signal; the value sits
/// above the gap between ratchet ticks of a continuous spin and far below the
/// pause between separate spins.
const PHASED_IDLE: Duration = Duration::from_millis(120);
/// A push repeats onto a glide only while it is still at least this fast,
/// px/s; a push after the glide has faded is ordinary scrolling again.
const REPEAT_MIN_SPEED: f64 = 400.0;
/// A spin has peaked once the wheel has gone this long without reaching a
/// new top speed; a push after that is a repeated spin. A finger driving the
/// wheel keeps re-reaching its speed, so it stays one spin.
const FLICK_PEAKED_AFTER: Duration = Duration::from_millis(250);
/// A spin within this long of the last glide being caught by a finger,
/// the same way, is a repeat. It spans the push that follows a
/// catch until the detector reads a free spin again.
const REPEAT_WINDOW: Duration = Duration::from_millis(600);
/// How long after a free-spinning wheel's last tick a single step the other
/// way is held back as the wheel springing back from a finger stopping it.
const SPRING_BACK: Duration = Duration::from_millis(100);
/// Sliding window over which a source's recent tick distance becomes its
/// wheel rate for acceleration. Sized so a notched wheel emitting one full
/// tick every `dt < ACCEL_WINDOW` reproduces the classic per-interval gain.
const ACCEL_WINDOW: Duration = Duration::from_millis(70);
/// Numerator of the tick-rate acceleration curve, in milliseconds: a source
/// whose window holds one tick per `dt` ms gains `(1 + ACCEL_RATE_MS/dt) / 2`,
/// clamped between 1 and the configured cap.
const ACCEL_RATE_MS: f64 = 30.0;
/// Upper bound on remembered window entries; overflow drops the oldest, which
/// can only understate the rate. 128 entries cover ~1.8 kHz reporting across
/// the full window — beyond any real wheel.
const ACCEL_WINDOW_MAX_TICKS: usize = 128;
/// Ratio of the pulse curve's viscous tail to its damped-force head.
const PULSE_TAIL_RATIO: f64 = 3.0;
/// Upper bound on in-flight pulses per source, which keeps frame evaluation
/// bounded. Wheel input never reaches it: a steady stream starts one pulse
/// per frame (ticks inside the frame window merge, see
/// [`ActiveMotion::add_tick`]) and a merge restarts a pulse at most one frame
/// after it began, so even the longest duration (1000 ms) holds at most 127
/// at once. Only a run of live duration changes, each giving its tick a pulse
/// of its own, gets here, and ticks then merge into the newest pulse. The
/// bound must stay above that count: merging while older pulses are still
/// gliding restarts the newest pulse at the slow head of its curve again and
/// again, and steady input then scrolls in surges.
const MAX_PULSES: usize = 128;
/// How long the OS acceleration baked into pre-accelerated input takes to
/// decay after the wheel changes direction. Measured on macOS 15.7 with an
/// MX Master 4: a flip 68 ms after the opposing stream arrived with its
/// first tick 14× the cold-start magnitude, while flips ≥ 435 ms after it
/// started cold like every from-rest burst.
const REVERSAL_COOLDOWN: Duration = Duration::from_millis(400);
/// Raw opposing distance (in the input's own units) a flip must accumulate
/// before the tracked direction changes. Free-spin wheels jitter a fraction
/// of a tick backwards at the end of a flick; below this floor the opposing
/// ticks are attenuated but the resumed main direction stays untouched.
const REVERSAL_COMMIT: f64 = 0.5;
/// Slack on [`REVERSAL_COMMIT`]. A tick reaches the cooldown with its
/// queue-side sensitivity divided back out, which can leave it a float step
/// short of the distance the hook reported, so a run of exactly the commit
/// distance would commit at one sensitivity and stay jitter at another. The
/// hook reports 16.16 fixed-point lines; half of one such step absorbs the
/// rounding without admitting any shorter run it can report.
const REVERSAL_COMMIT_SLACK: f64 = 0.5 / 65536.0;
/// Per-tick line magnitude above which a corrective burst is compressed.
/// The OS acceleration curve reaches ~8 lines per tick within half a second
/// even from a cold start; that speed reads as intended travel when the
/// direction is sustained but as overshoot when it follows a reversal
/// (measured 2026-08-29: physically identical bursts were flagged as
/// overshoot only in the reversal context).
const REVERSAL_KNEE: f64 = 3.0;
/// Compression slope above [`REVERSAL_KNEE`] at the moment of the flip.
const REVERSAL_KNEE_RATIO: f64 = 4.0;
/// How long after the first opposing tick the corrective compression takes
/// to fade back to unity, so a reversal that turns into sustained scrolling
/// regains full throughput.
const REVERSAL_RECOVERY: Duration = Duration::from_millis(2000);

/// Normalized two-phase pulse: a damped-force head (`u − 1 + e^(−u)`) blending
/// C¹-continuously into an exponential viscous tail at one part head to
/// [`PULSE_TAIL_RATIO`] parts tail, rescaled so `P(0) = 0` and `P(1) = 1`.
/// Monotone in between; clamped outside.
fn pulse_curve(progress: f64) -> f64 {
    fn raw(u: f64) -> f64 {
        if u < 1.0 {
            u - 1.0 + (-u).exp()
        } else {
            let head_end = (-1.0_f64).exp();
            head_end + (1.0 - head_end) * (1.0 - (1.0 - u).exp())
        }
    }
    let scale = 1.0 + PULSE_TAIL_RATIO;
    (raw(progress.clamp(0.0, 1.0) * scale) / raw(scale)).clamp(0.0, 1.0)
}

/// Amplitude gain for a source whose ticks summed to `window_ticks` of raw
/// wheel distance across the trailing [`ACCEL_WINDOW`]. Rate-based rather
/// than interval-based: a high-resolution or free-spin wheel reports many
/// tiny deltas milliseconds apart, so the gap between events says nothing
/// about how fast the wheel is actually turning — only the distance covered
/// per unit time does. A notched wheel (one full tick per report, `dt`
/// apart) fills the window with `ACCEL_WINDOW/dt` ticks and lands on the
/// classic `(1 + ACCEL_RATE_MS/dt) / 2` within one tick's worth of rate.
/// Deliberately deterministic so traces are exactly testable.
fn accel_gain(window_ticks: f64, max_gain: f64) -> f64 {
    let rate_per_ms = window_ticks / (ACCEL_WINDOW.as_secs_f64() * 1000.0);
    f64::midpoint(1.0, ACCEL_RATE_MS * rate_per_ms).clamp(1.0, max_gain)
}

/// Motion settings resolved when the worker takes a tick off its queue and
/// kept with that tick's pulse, so a live settings change never re-times or
/// rescales motion already under way. A tick still queued when a setting
/// changes takes the new value, exactly as the smoothing toggle does.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MotionTuning {
    /// Amplitude multiplier per wheel tick, in native wheel steps (lines on
    /// macOS, notches on Windows and Linux).
    pub(crate) step: f64,
    /// Animation length of one tick's pulse.
    pub(crate) duration: Duration,
    /// Cap on [`accel_gain`]; `1.0` disables acceleration.
    pub(crate) max_gain: f64,
    /// Per-axis sensitivity already applied to the tick before it was queued
    /// (an OS hook's vertical wheel sensitivity, a thumb wheel's own
    /// sensitivity; [`WheelDelta::UNIT`] otherwise). The rate window divides
    /// it back out, so sensitivity scales distance only and never how fast
    /// the wheel appears to turn.
    pub(crate) distance_scale: WheelDelta,
    /// Whether the source's distances already carry an OS acceleration curve
    /// keyed on unsigned wheel speed. Such input stays hot across a quick
    /// direction flip, so opposing ticks get a cold start re-imposed via
    /// [`ReversalCooldown`].
    pub(crate) preaccelerated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WheelDelta {
    x: f64,
    y: f64,
}

impl WheelDelta {
    const ZERO: Self = Self { x: 0.0, y: 0.0 };
    const UNIT: Self = Self { x: 1.0, y: 1.0 };

    fn is_zero(self) -> bool {
        self.x == 0.0 && self.y == 0.0
    }

    fn plus(self, other: Self) -> Self {
        Self {
            x: self.x + other.x,
            y: self.y + other.y,
        }
    }

    fn minus(self, other: Self) -> Self {
        Self {
            x: self.x - other.x,
            y: self.y - other.y,
        }
    }

    fn scale(self, factor: f64) -> Self {
        Self {
            x: self.x * factor,
            y: self.y * factor,
        }
    }

    /// Scale each axis by its own factor.
    fn scale_axes(self, factors: Self) -> Self {
        Self {
            x: self.x * factors.x,
            y: self.y * factors.y,
        }
    }

    fn with_vertical_scale(self, factor: f64) -> Option<Self> {
        let y = self.y * factor;
        y.is_finite().then_some(Self { x: self.x, y })
    }

    fn post(self) {
        openlogi_inject::post_scroll(self.into());
    }
}

impl TryFrom<ScrollDelta> for WheelDelta {
    type Error = ();

    fn try_from(delta: ScrollDelta) -> Result<Self, Self::Error> {
        let ScrollDelta::WheelTicks { x, y } = delta else {
            return Err(());
        };
        let delta = Self { x, y };
        if x.is_finite() && y.is_finite() && !delta.is_zero() {
            Ok(delta)
        } else {
            Err(())
        }
    }
}

impl From<WheelDelta> for ScrollDelta {
    fn from(delta: WheelDelta) -> Self {
        Self::wheel_ticks(delta.x, delta.y)
    }
}

/// One output frame from the pure motion model.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ScrollFrame {
    delta: WheelDelta,
    phase: SmoothScrollPhase,
    kind: FrameKind,
    unit: FrameUnit,
}

/// What a frame belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameKind {
    /// Smoothed wheel output.
    Eased,
    /// A phased gesture whose phases the application must see.
    Phased,
    /// A momentum-scrolling glide frame, emitted outside the eased output
    /// stream. Posted like any pixel frame: phaseless, since a scroll phase
    /// declares a trackpad gesture (rubber-band overscroll, and WebKit gesture
    /// latching that starves sites scrolling from JS wheel handlers).
    Glide,
}

/// What a frame's `delta` counts.
#[derive(Clone, Copy, Debug, PartialEq)]
enum FrameUnit {
    /// Wheel ticks, which each application scales its own way.
    Ticks,
    /// Pixels, `per_tick` to a wheel tick: momentum scrolling's output, sent
    /// as continuous pixel events so every application scrolls the same
    /// distance. Platforms without pixel wheel events get ticks back.
    Pixels { per_tick: f64 },
}

impl ScrollFrame {
    fn new(delta: WheelDelta, phase: SmoothScrollPhase, phased: bool) -> Self {
        Self {
            delta,
            phase,
            kind: if phased {
                FrameKind::Phased
            } else {
                FrameKind::Eased
            },
            unit: FrameUnit::Ticks,
        }
    }

    /// One phaseless eased step of momentum scrolling's smoothed wheel,
    /// `ticks` in wheel ticks posted as pixels at `per_tick`. Outside the
    /// shared output stream, so a phased gesture another wheel opened never
    /// changes its distance or stamps it with a phase.
    fn step(ticks: WheelDelta, per_tick: f64) -> Self {
        Self {
            delta: ticks.scale(per_tick),
            phase: SmoothScrollPhase::Changed,
            kind: FrameKind::Eased,
            unit: FrameUnit::Pixels { per_tick },
        }
    }

    /// One phaseless frame of glide, `delta` in pixels.
    fn momentum(delta: WheelDelta, per_tick: f64) -> Self {
        Self {
            delta,
            phase: SmoothScrollPhase::Changed,
            kind: FrameKind::Glide,
            unit: FrameUnit::Pixels { per_tick },
        }
    }

    /// Distance for backends that accept fractional wheel ticks, not pixels.
    #[cfg(any(test, not(target_os = "macos")))]
    fn wheel_delta(self) -> WheelDelta {
        match self.unit {
            FrameUnit::Ticks => self.delta,
            // Use a fixed reference, not this frame's configured distance:
            // dividing by `per_tick` would cancel the distance slider out.
            // Native applications still choose how far a wheel tick moves.
            FrameUnit::Pixels { .. } => self.delta.scale(
                f64::from(openlogi_core::config::MomentumScrolling::default().pixels_per_notch)
                    .recip(),
            ),
        }
    }

    fn post(self) {
        if self.kind == FrameKind::Phased {
            openlogi_inject::post_phased_scroll(self.delta.into(), self.phase);
            return;
        }
        let delta = match self.unit {
            FrameUnit::Ticks => self.delta.into(),
            #[cfg(target_os = "macos")]
            FrameUnit::Pixels { .. } => ScrollDelta::pixels(self.delta.x, self.delta.y),
            #[cfg(not(target_os = "macos"))]
            FrameUnit::Pixels { .. } => self.wheel_delta().into(),
        };
        openlogi_inject::post_smooth_scroll(delta, self.phase);
    }
}

/// One physical producer. Linux runs one hook callback thread per grabbed
/// mouse; macOS and Windows use one global callback thread. HID++ capture
/// sessions use their epoch-bearing identity so a restarted session cannot
/// inherit motion from the one it replaced, and within a session each wheel
/// is its own producer, so the main wheel's momentum, easing and wheel rate
/// never reach the thumb wheel's motion. Cancelling a session cancels both.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ScrollSource {
    OsHook(ThreadId),
    Hidpp(HidppSessionId, HidppWheel),
}

/// Which wheel of a HID++ capture session a motion belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum HidppWheel {
    /// The main wheel, diverted by its Smooth wheel switch.
    Main,
    /// The horizontal thumb wheel.
    Thumb,
}

impl ScrollSource {
    fn current_hook() -> Self {
        Self::OsHook(thread::current().id())
    }

    /// Whether this is one of `session`'s wheels.
    fn in_session(&self, session: &HidppSessionId) -> bool {
        matches!(self, Self::Hidpp(own, _) if own == session)
    }
}

/// A finite linear segment between two cumulative positions over
/// [`CRISP_STEP_DURATION`]: momentum scrolling's notch steps, kept short and
/// direct so ratchet scrolling stays precise beside the glide.
struct CrispSegment {
    from: WheelDelta,
    target: WheelDelta,
    started_at: Instant,
}

impl CrispSegment {
    fn position_at(&self, at: Instant) -> WheelDelta {
        let elapsed = at.saturating_duration_since(self.started_at);
        let progress = (elapsed.as_secs_f64() / CRISP_STEP_DURATION.as_secs_f64()).clamp(0.0, 1.0);
        self.from.plus(self.target.minus(self.from).scale(progress))
    }

    fn ends_at(&self) -> Instant {
        self.started_at + CRISP_STEP_DURATION
    }

    fn is_complete_at(&self, at: Instant) -> bool {
        at >= self.ends_at()
    }
}

/// One tick's finite animation: `amplitude × pulse_curve(elapsed/duration)`.
struct Pulse {
    amplitude: WheelDelta,
    started_at: Instant,
    duration: Duration,
    /// Arrival of the first tick this pulse absorbed. The frame-window merge
    /// in [`ActiveMotion::add_tick`] is measured from here rather than from
    /// `started_at`, which a merge moves forward — so a steady stream still
    /// hands off to a fresh pulse one frame after each pulse began instead of
    /// restarting the same pulse forever.
    anchor: Instant,
}

impl Pulse {
    fn position_at(&self, at: Instant) -> WheelDelta {
        let elapsed = at.saturating_duration_since(self.started_at);
        let progress = elapsed.as_secs_f64() / self.duration.as_secs_f64();
        self.amplitude.scale(pulse_curve(progress))
    }

    fn ends_at(&self) -> Instant {
        self.started_at + self.duration
    }

    fn is_complete_at(&self, at: Instant) -> bool {
        at >= self.ends_at()
    }
}

/// The two instants a reversal is measured from.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Flip {
    /// Last tick of the direction scrolled away from: the cooldown ramp's
    /// reference.
    departed_at: Instant,
    /// The flip's first opposing tick: the corrective burst's own age, from
    /// which the knee compression fades.
    started_at: Instant,
}

/// Which way an axis scrolls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Heading {
    Positive,
    Negative,
}

impl Heading {
    fn of(value: f64) -> Self {
        if value > 0.0 {
            Self::Positive
        } else {
            Self::Negative
        }
    }

    fn opposite(self) -> Self {
        match self {
            Self::Positive => Self::Negative,
            Self::Negative => Self::Positive,
        }
    }
}

/// Ticks one way that have not yet taken the direction.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Run {
    /// Raw distance so far, always short of [`REVERSAL_COMMIT`].
    distance: f64,
    /// Arrival of the latest tick. A run that stops for a full
    /// [`REVERSAL_COOLDOWN`] was jitter, and is dropped.
    last_at: Instant,
}

impl Run {
    /// Add one tick to `run`, or start a run with it. `None` once the run
    /// has crossed the commit floor, and so takes the direction.
    fn extend(run: Option<Self>, value: f64, at: Instant) -> Option<Self> {
        let distance = run.map_or(0.0, |run| run.distance) + value.abs();
        (distance < REVERSAL_COMMIT - REVERSAL_COMMIT_SLACK).then_some(Self {
            distance,
            last_at: at,
        })
    }
}

/// A committed scroll direction.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Travel {
    heading: Heading,
    /// Arrival of this direction's latest tick. The axis goes cold when it is
    /// a full [`REVERSAL_COOLDOWN`] old, however busy the source's other axis
    /// has been meanwhile: sub-commit jitter back the other way is not
    /// scrolling, so it never refreshes this.
    last_at: Instant,
    /// The flip that took this direction, while the burst it started is
    /// still recovering ([`REVERSAL_RECOVERY`]).
    recovering: Option<Flip>,
}

/// One axis of cold-start attenuation for quick direction reversals of
/// pre-accelerated input.
///
/// The OS acceleration baked into such input is keyed on unsigned wheel
/// speed, so the first ticks after a fast flip arrive as hot as the stream
/// they interrupt instead of ramping from rest — amplified by the step
/// multiplier, that is felt as reversal overshoot. Scaling an opposing tick
/// by the time elapsed since the departed direction's last tick, relative to
/// [`REVERSAL_COOLDOWN`], reproduces the measured cold-start ramp on quick
/// flips and leaves leisurely reversals (which arrive cold anyway) exactly
/// unscaled.
///
/// [`Self::attenuate`] is the only writer: every tick first lets time pass
/// ([`Self::settled`]), then moves the axis on ([`Self::ticked`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum ReversalCooldown {
    /// No direction and no run toward one: before any input, and again once
    /// the axis has gone cold.
    #[default]
    Cold,
    /// No direction yet, but ticks toward one. There is nothing to reverse,
    /// so they pass whole.
    Starting { heading: Heading, run: Run },
    /// Scrolling in a committed direction.
    Scrolling(Travel),
    /// Ticks against a direction that is still warm. They are cooled, but
    /// until they cross the commit floor they may be free-spin jitter, so
    /// `from` is kept, a recovery of its own included.
    Flipping {
        from: Travel,
        /// Arrival of the flip's first tick.
        started_at: Instant,
        run: Run,
    },
}

impl ReversalCooldown {
    /// Scale one tick of a reversal in progress: the cooldown ramp re-imposes
    /// a cold start relative to the departed direction's last tick (the OS
    /// acceleration stays hot across a quick flip), and the knee compression
    /// tames the corrective burst's peak speed, fading out over
    /// [`REVERSAL_RECOVERY`] from the burst's first opposing tick.
    fn rescale(value: f64, flip: Flip, at: Instant) -> f64 {
        let ramp = (at.saturating_duration_since(flip.departed_at).as_secs_f64()
            / REVERSAL_COOLDOWN.as_secs_f64())
        .min(1.0);
        let recovery = (at.saturating_duration_since(flip.started_at).as_secs_f64()
            / REVERSAL_RECOVERY.as_secs_f64())
        .min(1.0);
        let magnitude = value.abs() * ramp;
        let compressed = if magnitude > REVERSAL_KNEE {
            REVERSAL_KNEE + (magnitude - REVERSAL_KNEE) / REVERSAL_KNEE_RATIO
        } else {
            magnitude
        };
        value.signum() * (compressed + (magnitude - compressed) * recovery)
    }

    /// Take one tick and return what is left of it.
    fn attenuate(&mut self, value: f64, at: Instant) -> f64 {
        if value == 0.0 {
            return value;
        }
        let (next, scaled) = self.settled(at).ticked(value, at);
        *self = next;
        scaled
    }

    /// The state once time alone has passed, up to `at`.
    fn settled(self, at: Instant) -> Self {
        let cold = |last: Instant| at.saturating_duration_since(last) >= REVERSAL_COOLDOWN;
        match self {
            Self::Starting { run, .. } if cold(run.last_at) => Self::Cold,
            Self::Scrolling(travel) if cold(travel.last_at) => Self::Cold,
            // The departed direction's acceleration has decayed, so there is
            // nothing left to reverse. The run keeps its distance, though not
            // its warm references, so a slow flip still commits. The worker's
            // clock never runs backwards, so a run is never older than the
            // direction it opposes and cannot go cold before it.
            Self::Flipping { from, run, .. } if cold(from.last_at) => {
                if cold(run.last_at) {
                    Self::Cold
                } else {
                    Self::Starting {
                        heading: from.heading.opposite(),
                        run,
                    }
                }
            }
            warm => warm,
        }
    }

    /// The state after a nonzero tick, and what is left of the tick.
    fn ticked(self, value: f64, at: Instant) -> (Self, f64) {
        let heading = Heading::of(value);
        let (from, started_at, run) = match self {
            Self::Cold => return (Self::start(None, value, at), value),
            Self::Starting { heading: way, run } => {
                let run = (way == heading).then_some(run);
                return (Self::start(run, value, at), value);
            }
            // The direction goes on. Opposing ticks that never committed
            // were free-spin jitter, and are dropped; a reversal still
            // recovering keeps rescaling until its compression has faded.
            Self::Scrolling(travel) | Self::Flipping { from: travel, .. }
                if travel.heading == heading =>
            {
                let recovering = travel.recovering.filter(|flip| {
                    at.saturating_duration_since(flip.started_at) < REVERSAL_RECOVERY
                });
                let next = Self::Scrolling(Travel {
                    heading,
                    last_at: at,
                    recovering,
                });
                let scaled = recovering.map_or(value, |flip| Self::rescale(value, flip, at));
                return (next, scaled);
            }
            Self::Scrolling(from) => (from, at, None),
            Self::Flipping {
                from,
                started_at,
                run,
            } => (from, started_at, Some(run)),
        };
        let flip = Flip {
            departed_at: from.last_at,
            started_at,
        };
        let next = match Run::extend(run, value, at) {
            Some(run) => Self::Flipping {
                from,
                started_at,
                run,
            },
            None => Self::Scrolling(Travel {
                heading,
                last_at: at,
                recovering: Some(flip),
            }),
        };
        (next, Self::rescale(value, flip, at))
    }

    /// The state after a tick with no direction to reverse: still a run
    /// toward one, or committed with nothing to recover from.
    fn start(run: Option<Run>, value: f64, at: Instant) -> Self {
        let heading = Heading::of(value);
        match Run::extend(run, value, at) {
            Some(run) => Self::Starting { heading, run },
            None => Self::Scrolling(Travel {
                heading,
                last_at: at,
                recovering: None,
            }),
        }
    }
}

/// Both axes' reversal state for one source, kept apart from its pulses: a
/// pulse can finish well inside [`REVERSAL_COOLDOWN`] (the 80 ms minimum
/// and the 360 ms default both do), and an opposing tick arriving after the
/// animation ended but while the OS curve is still hot must still be cooled.
/// Each axis starts fresh once it has gone a full cooldown without a tick in
/// its committed direction — by then any flip is cold, which is exactly
/// unscaled — and the entry is dropped once the whole source has gone that
/// long without any tick.
#[derive(Default)]
struct SourceCooldown {
    x: ReversalCooldown,
    y: ReversalCooldown,
    last_tick: Option<Instant>,
}

impl SourceCooldown {
    fn attenuate(&mut self, impulse: WheelDelta, at: Instant) -> WheelDelta {
        self.last_tick = Some(at);
        let cooled = WheelDelta {
            x: self.x.attenuate(impulse.x, at),
            y: self.y.attenuate(impulse.y, at),
        };
        if cooled != impulse {
            tracing::trace!(
                raw_x = impulse.x,
                raw_y = impulse.y,
                cooled_x = cooled.x,
                cooled_y = cooled.y,
                "reversal cooldown attenuated a tick"
            );
        }
        cooled
    }

    fn is_expired(&self, at: Instant) -> bool {
        self.last_tick
            .is_none_or(|last| at.saturating_duration_since(last) >= REVERSAL_COOLDOWN)
    }
}

/// How one source's motion moves.
///
/// A motion keeps its shape in practice: the shape follows the device's
/// momentum setting, and a capture session cancels its motion when that
/// setting changes. The engine still converts between the two when a tick
/// asks for the other shape, keeping the position and the distance left in
/// wheel ticks; it does not close or re-base the frames already emitted.
enum MotionShape {
    /// Every smoothed wheel: one pulse per tick, superposed. The position is
    /// the settled distance of completed pulses plus every live pulse's
    /// current contribution. Opposite ticks superpose too — free-spin wheels
    /// jitter a tick backwards at the end of a flick, and a finite pulse set
    /// already bounds how long any direction change takes to win.
    Pulses {
        pulses: Vec<Pulse>,
        /// Sum of completed pulses' full amplitudes, so pruning never moves
        /// the position.
        settled: WheelDelta,
    },
    /// Momentum scrolling's wheel: one crisp segment toward the cumulative
    /// target, restarted by every tick.
    Crisp(CrispSegment),
}

/// A source exists in the state map only while it still has distance to
/// deliver.
struct ActiveMotion {
    shape: MotionShape,
    emitted: WheelDelta,
    next_frame: Instant,
    /// Trailing [`ACCEL_WINDOW`] of accepted pulse ticks — `(arrival,
    /// signed raw wheel distance per axis)` — from which [`accel_gain`]
    /// derives a rate for each axis and each direction on its own, so a fast
    /// spin never accelerates slow movement on the other axis or a tick the
    /// other way.
    recent_ticks: VecDeque<(Instant, WheelDelta)>,
}

impl ActiveMotion {
    fn idle(shape: MotionShape, at: Instant) -> Self {
        Self {
            shape,
            emitted: WheelDelta::ZERO,
            next_frame: at + FRAME_PERIOD,
            recent_ticks: VecDeque::new(),
        }
    }

    /// A smoothed wheel's first tick.
    fn eased(impulse: WheelDelta, at: Instant, tuning: MotionTuning) -> Self {
        let mut motion = Self::idle(
            MotionShape::Pulses {
                pulses: Vec::new(),
                settled: WheelDelta::ZERO,
            },
            at,
        );
        let gain = motion.windowed_gain(impulse, at, tuning);
        if let MotionShape::Pulses { pulses, .. } = &mut motion.shape {
            pulses.push(Pulse {
                amplitude: impulse.scale(tuning.step).scale_axes(gain),
                started_at: at,
                duration: tuning.duration,
                anchor: at,
            });
        }
        motion
    }

    /// A momentum wheel's first crisp step.
    fn crisp(impulse: WheelDelta, at: Instant) -> Self {
        Self::idle(
            MotionShape::Crisp(CrispSegment {
                from: WheelDelta::ZERO,
                target: impulse,
                started_at: at,
            }),
            at,
        )
    }

    /// Record one tick in the rate window and return each axis's amplitude
    /// gain. The window holds the wheel's own distance, with any queue-side
    /// sensitivity divided back out. A tick is rated by the distance the
    /// window holds in its own direction only: one against a fast spin (a
    /// flick back, or a free-spin wheel's backward jitter) would otherwise
    /// inherit the spin's gain and overshoot.
    fn windowed_gain(
        &mut self,
        impulse: WheelDelta,
        at: Instant,
        tuning: MotionTuning,
    ) -> WheelDelta {
        while self
            .recent_ticks
            .front()
            .is_some_and(|(tick_at, _)| at.saturating_duration_since(*tick_at) > ACCEL_WINDOW)
        {
            self.recent_ticks.pop_front();
        }
        let tick = WheelDelta {
            x: impulse.x / tuning.distance_scale.x,
            y: impulse.y / tuning.distance_scale.y,
        };
        self.recent_ticks.push_back((at, tick));
        if self.recent_ticks.len() > ACCEL_WINDOW_MAX_TICKS {
            self.recent_ticks.pop_front();
        }
        let same_way = |axis: fn(WheelDelta) -> f64| -> f64 {
            self.recent_ticks
                .iter()
                .map(|(_, recent)| axis(*recent))
                .filter(|recent| recent * axis(tick) > 0.0)
                .map(f64::abs)
                .sum()
        };
        WheelDelta {
            x: accel_gain(same_way(|delta| delta.x), tuning.max_gain),
            y: accel_gain(same_way(|delta| delta.y), tuning.max_gain),
        }
    }

    /// Superpose one smoothed tick's pulse and evaluate the position at its
    /// timestamp.
    ///
    /// Ticks landing within one frame of the newest pulse's first tick merge
    /// into that pulse when both run the same duration — but never by
    /// inheriting its clock. The merge settles whatever the pulse has
    /// delivered so far and restarts its remainder together with the new tick
    /// from `at`: position is continuous, net distance is conserved, and the
    /// tick neither starts partially progressed nor ends at an older pulse's
    /// deadline. A tick accepted under a freshly reloaded duration gets its
    /// own pulse instead, so a reload never re-times motion accepted under
    /// the previous configuration. Only the [`MAX_PULSES`] bound merges
    /// unconditionally; that is the one place the model approximates, and it
    /// still conserves distance and continuity.
    ///
    /// A crisp step still in flight (momentum scrolling just switched off)
    /// becomes one pulse carrying its remaining distance, so the switch
    /// neither jumps nor loses distance.
    fn add_tick(&mut self, impulse: WheelDelta, at: Instant, tuning: MotionTuning) -> MotionUpdate {
        if let MotionShape::Crisp(segment) = &self.shape {
            let position = segment.position_at(at);
            let remaining = segment.target.minus(position);
            let pulses = if remaining.is_zero() {
                Vec::new()
            } else {
                vec![Pulse {
                    amplitude: remaining,
                    started_at: at,
                    duration: tuning.duration,
                    anchor: at,
                }]
            };
            self.shape = MotionShape::Pulses {
                pulses,
                settled: position,
            };
        }
        let gain = self.windowed_gain(impulse, at, tuning);
        let amplitude = impulse.scale(tuning.step).scale_axes(gain);
        let MotionShape::Pulses { pulses, settled } = &mut self.shape else {
            unreachable!("a crisp segment was converted to pulses above");
        };
        let merge = pulses.len() >= MAX_PULSES
            || pulses.last().is_some_and(|pulse| {
                pulse.duration == tuning.duration
                    && at.saturating_duration_since(pulse.anchor) < FRAME_PERIOD
            });
        if merge && let Some(last) = pulses.last_mut() {
            let delivered = last.position_at(at);
            *settled = settled.plus(delivered);
            let remainder = last.amplitude.minus(delivered).plus(amplitude);
            if remainder.is_zero() {
                pulses.pop();
            } else {
                last.amplitude = remainder;
                last.started_at = at;
                last.duration = tuning.duration;
            }
        } else {
            pulses.push(Pulse {
                amplitude,
                started_at: at,
                duration: tuning.duration,
                anchor: at,
            });
        }
        let update = self.evaluate(at);
        if !update.is_finished() {
            // Never re-evaluate before the tick's own timestamp: an already
            // due frame deadline would read an earlier position and emit an
            // opposing delta.
            self.next_frame = at + FRAME_PERIOD;
        }
        update
    }

    /// Evaluate the motion at the impulse timestamp, then restart one crisp
    /// segment toward the cumulative target. Pulses still in flight (momentum
    /// scrolling just switched on) hand their undelivered distance to it.
    fn retarget_crisp(&mut self, impulse: WheelDelta, at: Instant) -> MotionUpdate {
        let position = self.position_at(at);
        let target = self.target().plus(impulse);
        let delta = self.delta_to(position);
        if target == position {
            return MotionUpdate::Finished(delta);
        }

        self.shape = MotionShape::Crisp(CrispSegment {
            from: position,
            target,
            started_at: at,
        });
        self.next_frame = at + FRAME_PERIOD;
        MotionUpdate::Active(delta)
    }

    /// Evaluate the position at `at` and report whether the source remains
    /// active after this update.
    fn advance(&mut self, at: Instant) -> MotionUpdate {
        let update = self.evaluate(at);
        if !update.is_finished() {
            while self.next_frame <= at {
                self.next_frame += FRAME_PERIOD;
            }
            if let Some(ends_at) = self.ends_at() {
                self.next_frame = self.next_frame.min(ends_at);
            }
        }
        update
    }

    fn evaluate(&mut self, at: Instant) -> MotionUpdate {
        let position = self.position_at(at);
        let delta = self.delta_to(position);
        if self.prune(at) {
            MotionUpdate::Finished(delta)
        } else {
            MotionUpdate::Active(delta)
        }
    }

    fn position_at(&self, at: Instant) -> WheelDelta {
        match &self.shape {
            MotionShape::Pulses { pulses, settled } => pulses
                .iter()
                .fold(*settled, |sum, pulse| sum.plus(pulse.position_at(at))),
            MotionShape::Crisp(segment) => segment.position_at(at),
        }
    }

    /// The cumulative position the motion comes to rest at.
    fn target(&self) -> WheelDelta {
        match &self.shape {
            MotionShape::Pulses { pulses, settled } => pulses
                .iter()
                .fold(*settled, |sum, pulse| sum.plus(pulse.amplitude)),
            MotionShape::Crisp(segment) => segment.target,
        }
    }

    /// Settle what has completed by `at`; `true` once nothing is left moving.
    fn prune(&mut self, at: Instant) -> bool {
        match &mut self.shape {
            MotionShape::Pulses { pulses, settled } => {
                pulses.retain(|pulse| {
                    if pulse.is_complete_at(at) {
                        *settled = settled.plus(pulse.amplitude);
                        false
                    } else {
                        true
                    }
                });
                pulses.is_empty()
            }
            MotionShape::Crisp(segment) => segment.is_complete_at(at),
        }
    }

    fn is_complete_at(&self, at: Instant) -> bool {
        self.ends_at().is_none_or(|ends_at| at >= ends_at)
    }

    fn ends_at(&self) -> Option<Instant> {
        match &self.shape {
            MotionShape::Pulses { pulses, .. } => pulses.iter().map(Pulse::ends_at).max(),
            MotionShape::Crisp(segment) => Some(segment.ends_at()),
        }
    }

    fn delta_to(&mut self, position: WheelDelta) -> WheelDelta {
        let delta = position.minus(self.emitted);
        self.emitted = position;
        delta
    }
}

/// Result of evaluating one source-local motion.
#[derive(Clone, Copy)]
enum MotionUpdate {
    Active(WheelDelta),
    Finished(WheelDelta),
}

impl MotionUpdate {
    fn is_finished(&self) -> bool {
        matches!(self, Self::Finished(_))
    }
}

/// The one phase stream visible to the foreground application. Source-local
/// motions may overlap, but Core Graphics has no source identity with which to
/// pair multiple synthetic gestures; all distances therefore share this single
/// balanced lifecycle.
///
/// Whoever opens the stream decides whether it is a phased gesture (`phased`
/// on the opening frame), and every frame up to its end keeps that choice, so
/// the application never sees a gesture that changes kind half-way.
#[derive(Default)]
enum OutputStream {
    #[default]
    Idle,
    Active {
        phased: bool,
    },
}

impl OutputStream {
    fn progress(&mut self, delta: WheelDelta, phased: bool, emit: &mut impl FnMut(ScrollFrame)) {
        if delta.is_zero() {
            return;
        }
        let (phase, phased) = match *self {
            Self::Idle => {
                *self = Self::Active { phased };
                (SmoothScrollPhase::Began, phased)
            }
            Self::Active { phased } => (SmoothScrollPhase::Changed, phased),
        };
        emit(ScrollFrame::new(delta, phase, phased));
    }

    fn finish(&mut self, delta: WheelDelta, phased: bool, emit: &mut impl FnMut(ScrollFrame)) {
        match *self {
            Self::Idle if !delta.is_zero() => {
                emit(ScrollFrame::new(delta, SmoothScrollPhase::Began, phased));
                emit(ScrollFrame::new(
                    WheelDelta::ZERO,
                    SmoothScrollPhase::Ended,
                    phased,
                ));
            }
            Self::Active { phased } => {
                emit(ScrollFrame::new(delta, SmoothScrollPhase::Ended, phased));
            }
            Self::Idle => {}
        }
        *self = Self::Idle;
    }

    fn cancel(&mut self, emit: &mut impl FnMut(ScrollFrame)) {
        if let Self::Active { phased } = *self {
            emit(ScrollFrame::new(
                WheelDelta::ZERO,
                SmoothScrollPhase::Cancelled,
                phased,
            ));
        }
        *self = Self::Idle;
    }
}

/// Pure per-source state machine. Absence from the map represents idle, so an
/// idle source cannot accidentally retain a target or scheduled deadline. All
/// source-local distances feed one application-visible [`OutputStream`].
#[derive(Default)]
struct ScrollEngine {
    active: HashMap<ScrollSource, ActiveMotion>,
    /// Sources inside an unsmoothed phased gesture, each with the instant its
    /// idle window closes. Disjoint from `active`: smoothing on or off decides
    /// which map a source can enter, and a preference change cancels both.
    phased: HashMap<ScrollSource, Instant>,
    /// Reversal state of pre-accelerated sources; outlives `active` entries
    /// (see [`SourceCooldown`]).
    cooldowns: HashMap<ScrollSource, SourceCooldown>,
    output: OutputStream,
    /// Smoothed main wheels under momentum scrolling, each with its device's
    /// settings, its free-spin detector and, while it glides, its glide.
    wheels: HashMap<ScrollSource, WheelState>,
    /// Keep Windows wheel output tied to physical reports. The glide tracks
    /// the boost without posting a second stream of fractional wheel events.
    report_driven_momentum: bool,
}

/// One smoothed main wheel's momentum-scrolling state.
struct WheelState {
    /// The momentum-scrolling settings of the device this wheel belongs to,
    /// as its latest report carried them.
    momentum: MomentumParams,
    spring_back: ReverseLock<WheelTick>,
    detector: FreeSpinDetector,
    glide: GlideState,
    /// Spins chained onto the glide, like repeated trackpad flicks: each
    /// one speeds it up ([`glide::chain_boost`]).
    chain: u32,
}

impl WheelState {
    fn new(momentum: MomentumParams) -> Self {
        Self {
            momentum,
            spring_back: ReverseLock::default(),
            detector: FreeSpinDetector::default(),
            glide: GlideState::default(),
            chain: 0,
        }
    }

    /// The running glide, if any.
    fn gliding(&self) -> Option<&Glide> {
        match &self.glide {
            GlideState::Gliding(glide) => Some(glide),
            GlideState::Idle { .. } => None,
        }
    }

    /// End a running glide at `at`, remembering it for a repeated flick.
    fn end_glide(&mut self, at: Instant) {
        let GlideState::Gliding(glide) = &self.glide else {
            return;
        };
        let last = GlideEnd {
            at,
            direction: glide.direction,
            speed: glide.speed(at),
        };
        self.glide = GlideState::Idle { last: Some(last) };
    }
}

/// A smoothed main wheel's glide, from one free spin to the next.
enum GlideState {
    /// No glide; `last` is the previous glide caught by a finger, which
    /// the next spin may repeat onto.
    Idle { last: Option<GlideEnd> },
    /// A free-spinning wheel's glide.
    Gliding(Glide),
}

impl GlideState {
    /// When the wheel's detector is next due a tick: every frame while
    /// gliding, never while idle.
    fn next_tick(&self) -> Option<Instant> {
        match self {
            Self::Gliding(glide) => Some(glide.next_frame),
            Self::Idle { .. } => None,
        }
    }
}

impl Default for GlideState {
    fn default() -> Self {
        Self::Idle { last: None }
    }
}

/// When, which way and how fast a glide was going as it ended.
#[derive(Clone, Copy)]
struct GlideEnd {
    at: Instant,
    direction: Direction,
    speed: f64,
}

/// Which way a glide scrolls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Up,
    Down,
}

impl Direction {
    /// The direction of a vertical distance; `None` for zero.
    fn of(y: f64) -> Option<Self> {
        if y > 0.0 {
            Some(Self::Up)
        } else if y < 0.0 {
            Some(Self::Down)
        } else {
            None
        }
    }

    fn sign(self) -> f64 {
        match self {
            Self::Up => 1.0,
            Self::Down => -1.0,
        }
    }
}

/// One main-wheel tick: the scaled impulse and the raw signed notches the
/// detector measures speed in.
#[derive(Clone, Copy)]
struct WheelTick {
    impulse: WheelDelta,
    notches: f64,
}

/// One direction of wheel-driven scrolling. Velocity owns the smooth
/// target transitions and distance integral; the engine owns frame cadence.
struct Glide {
    /// The scroll direction of the impulse that started the spin, inversion
    /// and natural scrolling included.
    direction: Direction,
    /// The vertical sensitivity multiplier the wheel's speed is scaled by.
    sensitivity: f64,
    /// The speed-up on the wheel's speed: the repeat boost for a repeated
    /// spin, else 1.
    boost: f64,
    velocity: Velocity,
    flick: Flick,
    next_frame: Instant,
    /// When the glide began, which tells consecutive glides apart in tests.
    #[cfg(test)]
    launched: Instant,
}

impl Glide {
    /// A glide launching at `speed` off a page already scrolling at `pace`.
    fn new(
        direction: Direction,
        sensitivity: f64,
        boost: f64,
        (pace, speed): (f64, f64),
        momentum: &MomentumParams,
        at: Instant,
    ) -> Self {
        Self {
            direction,
            sensitivity,
            boost,
            velocity: Velocity::new(pace.min(speed), speed, momentum, at),
            flick: Flick::start(at),
            next_frame: at + FRAME_PERIOD,
            #[cfg(test)]
            launched: at,
        }
    }

    /// Its speed at `at`, px/s.
    fn speed(&self, at: Instant) -> f64 {
        self.speed_with_floor(at, 0.0)
    }

    fn speed_with_floor(&self, at: Instant, floor: f64) -> f64 {
        self.velocity.speed(at).max(floor)
    }

    /// Take the distance since the previous frame, in this wheel's direction.
    fn advance(&mut self, at: Instant, per_tick: f64) -> Option<ScrollFrame> {
        let distance = self.velocity.advance(at);
        (distance > 0.0 && distance.is_finite()).then(|| {
            ScrollFrame::momentum(
                WheelDelta {
                    x: 0.0,
                    y: distance * self.direction.sign(),
                },
                per_tick,
            )
        })
    }

    /// Whether the quiet-input coast has finished.
    fn finished(&self, at: Instant) -> bool {
        self.velocity.finished(at)
    }

    /// Update the desired wheel speed without dropping un-emitted distance.
    fn retarget(&mut self, speed: f64, momentum: &MomentumParams, at: Instant) {
        self.velocity.retarget(speed, momentum, at);
    }
}

/// How far the spin launching a glide has got.
#[derive(Clone, Copy)]
enum Flick {
    /// Still speeding up: its top wheel speed so far, notches/s, and when
    /// that was reached. A faster wheel relaunches the glide faster.
    Rising { top: f64, at: Instant },
    /// Peaked: a push from now on is a repeated spin.
    Peaked,
}

impl Flick {
    fn start(at: Instant) -> Self {
        Self::Rising { top: 0.0, at }
    }

    /// Follow the wheel turning at `speed`: a new top speed, or peaked once
    /// none has come for [`FLICK_PEAKED_AFTER`].
    fn follow(&mut self, speed: f64, now: Instant) {
        if let Self::Rising { top, at } = *self {
            if speed > top {
                *self = Self::Rising {
                    top: speed,
                    at: now,
                };
            } else if now.saturating_duration_since(at) >= FLICK_PEAKED_AFTER {
                *self = Self::Peaked;
            }
        }
    }
}

impl ScrollEngine {
    /// Pixels per tick `source`'s frames are posted in: momentum scrolling's
    /// smoothed wheels scroll in pixels, every other source in ticks.
    fn pixels_for(&self, source: &ScrollSource) -> Option<f64> {
        self.wheels
            .get(source)
            .map(|state| state.momentum.pixels_per_notch())
    }

    /// One smoothed main-wheel impulse of `notches` raw wheel notches.
    ///
    /// `momentum` is the settings of the wheel's device, `None` while momentum
    /// scrolling is off for it. Without momentum scrolling it eases as any
    /// impulse does, and the wheel's glide state is dropped. With it, a
    /// single step back right after a finger stops a free spin is held as a
    /// possible spring-back, ratchet scrolling still eases, and once the
    /// detector sees a free spin the page glides off at the wheel's speed
    /// instead.
    #[expect(
        clippy::too_many_arguments,
        reason = "the momentum settings and the pulse tuning are separate snapshots of one tick"
    )]
    fn wheel_impulse(
        &mut self,
        source: ScrollSource,
        impulse: WheelDelta,
        notches: f64,
        momentum: Option<MomentumParams>,
        at: Instant,
        tuning: MotionTuning,
        emit: &mut impl FnMut(ScrollFrame),
    ) {
        let Some(momentum) = momentum else {
            // Off for this wheel's device: it eases exactly as any other
            // wheel from this tick on.
            self.wheels.remove(&source);
            self.impulse(source, impulse, at, tuning, emit);
            return;
        };
        if notches == 0.0 {
            self.impulse(source, impulse, at, tuning, emit);
            return;
        }
        let state = self
            .wheels
            .entry(source.clone())
            .and_modify(|state| state.momentum = momentum)
            .or_insert_with(|| WheelState::new(momentum));
        // Only a free-spinning wheel springs back as a finger stops it: a
        // step back while ratcheting is the user's correction.
        let lock = if state.detector.phase() == WheelPhase::Ratchet {
            Duration::ZERO
        } else {
            SPRING_BACK
        };
        match state
            .spring_back
            .admit(notches, at, lock, WheelTick { impulse, notches })
        {
            Admit::Pass(tick) => self.wheel_tick(&source, tick, at, momentum, tuning, emit),
            Admit::Hold => {}
            // Released now: replayed at their own, older instants the held
            // ticks would restart the eased motion in the past, and the page
            // would lurch to catch up.
            Admit::Release(ticks) => {
                for tick in ticks {
                    self.wheel_tick(&source, tick, at, momentum, tuning, emit);
                }
            }
        }
    }

    /// One admitted main-wheel report. Windows eases each report and uses
    /// the glide as an acceleration envelope over the measured wheel speed.
    fn wheel_tick(
        &mut self,
        source: &ScrollSource,
        tick: WheelTick,
        at: Instant,
        momentum: MomentumParams,
        tuning: MotionTuning,
        emit: &mut impl FnMut(ScrollFrame),
    ) {
        let WheelTick { impulse, notches } = tick;
        self.update_glide(source, tick, at, momentum, tuning, emit);
        if self.report_driven_momentum {
            let gain = self.wheels.get(source).and_then(|state| {
                match state.detector.phase() {
                    WheelPhase::Stopped(_) => return None,
                    WheelPhase::Ratchet => return Some(1.0),
                    WheelPhase::FreeSpin => {}
                }
                let speed = state.detector.speed(at);
                let sensitivity = (impulse.y / notches).abs();
                let pace = glide::pace(speed, sensitivity, &momentum);
                if pace <= 0.0 {
                    return Some(1.0);
                }
                let sustained = glide::launch_speed(speed, sensitivity, &momentum);
                let (desired, repeat) = state.gliding().map_or((sustained, 1.0), |glide| {
                    (glide.speed_with_floor(at, sustained), glide.boost)
                });
                // A decelerating wheel can report much less motion than the
                // curve predicts. Bound the boost by the current spin speed.
                Some((desired / pace).clamp(1.0, glide::flick_response(speed) * repeat))
            });
            if let Some(gain) = gain {
                self.impulse(source.clone(), impulse.scale(gain), at, tuning, emit);
            }
        }
    }

    /// Update the free-spin detector and the glide from an admitted report.
    fn update_glide(
        &mut self,
        source: &ScrollSource,
        WheelTick { impulse, notches }: WheelTick,
        at: Instant,
        momentum: MomentumParams,
        tuning: MotionTuning,
        emit: &mut impl FnMut(ScrollFrame),
    ) {
        let state = self
            .wheels
            .entry(source.clone())
            .or_insert_with(|| WheelState::new(momentum));
        let phase = state.detector.report(at, notches);
        // A push the detector reads as a finger driving the wheel, landing on
        // a glide still going strong the same way, is a repeated spin: keep
        // gliding, faster once the spin before it has peaked.
        let direction = Direction::of(impulse.y);
        let pushed_while_gliding = phase == WheelPhase::Ratchet
            && state.gliding().is_some_and(|glide| {
                glide.speed(at) >= REPEAT_MIN_SPEED && direction == Some(glide.direction)
            });
        if pushed_while_gliding {
            state.detector.resume_free_spin(at);
            if let GlideState::Gliding(glide) = &mut state.glide
                && let Flick::Peaked = glide.flick
            {
                if !self.report_driven_momentum
                    && let Some(frame) = glide.advance(at, momentum.pixels_per_notch())
                {
                    emit(frame);
                }
                state.chain += 1;
                glide.boost = glide::chain_boost(&momentum, state.chain);
                glide.flick = Flick::start(at);
            }
            return;
        }
        match (phase, &state.glide, direction) {
            (WheelPhase::Ratchet, ..) => {
                state.end_glide(at);
                if !self.report_driven_momentum {
                    self.impulse(source.clone(), impulse, at, tuning, emit);
                }
            }
            (WheelPhase::FreeSpin, &GlideState::Idle { last }, Some(direction)) => {
                // `notches` is the raw count in the same direction as
                // `impulse`, so their ratio is the unsigned sensitivity.
                let sensitivity = (impulse.y / notches).abs();
                let wheel_speed = state.detector.speed(at);
                // The page is moving at the ratchet steps' pace: the glide
                // eases up from it rather than jumping to its launch speed.
                let pace = glide::pace(wheel_speed, sensitivity, &momentum);
                let launch = glide::launch_speed(wheel_speed, sensitivity, &momentum);
                // A spin soon after the last glide ended, the same way, is a
                // repeat like repeated flicks on a trackpad: it builds on
                // the chain instead of starting over, and never glides slower
                // than the glide it caught.
                let repeat = last.filter(|last| {
                    at.saturating_duration_since(last.at) <= REPEAT_WINDOW
                        && last.direction == direction
                });
                state.chain = if repeat.is_some() { state.chain + 1 } else { 0 };
                let boost = glide::chain_boost(&momentum, state.chain);
                let caught = repeat.map_or(0.0, |last| last.speed);
                let speed = (launch * boost).max(caught);
                state.glide = GlideState::Gliding(Glide::new(
                    direction,
                    sensitivity,
                    boost,
                    (pace, speed),
                    &momentum,
                    at,
                ));
                // The glide takes over from here: the eased tail still in
                // flight would double up with its first frames.
                if !self.report_driven_momentum {
                    self.drop_motion(source, emit);
                }
            }
            (WheelPhase::FreeSpin, ..) => {}
            (WheelPhase::Stopped(_), ..) => self.stop_wheel(source, at, emit),
        }
    }

    /// Drop every pending motion of a wheel a finger just stopped.
    fn stop_wheel(
        &mut self,
        source: &ScrollSource,
        at: Instant,
        emit: &mut impl FnMut(ScrollFrame),
    ) {
        // A finger catching the wheel to spin again: the next spin may
        // repeat onto this glide.
        if let Some(state) = self.wheels.get_mut(source) {
            state.end_glide(at);
        }
        if !self.report_driven_momentum {
            self.drop_motion(source, emit);
        }
    }

    /// Drop `source`'s eased motion unfinished, cancelling the shared stream
    /// if nothing on it is left moving.
    fn drop_motion(&mut self, source: &ScrollSource, emit: &mut impl FnMut(ScrollFrame)) {
        if self.active.remove(source).is_some() && self.stream_idle() {
            self.output.cancel(emit);
        }
    }

    /// Whether nothing on the shared output stream is moving: no phased
    /// gesture, and no eased motion but momentum scrolling's smoothed
    /// wheels, whose steps stay off the stream ([`ScrollFrame::step`]).
    fn stream_idle(&self) -> bool {
        self.phased.is_empty()
            && self
                .active
                .keys()
                .all(|source| self.pixels_for(source).is_some())
    }

    /// Emit and retarget due wheel frames, ending motion on a finger stop.
    fn advance_glides(&mut self, at: Instant, emit: &mut impl FnMut(ScrollFrame)) {
        let ticking: Vec<ScrollSource> = self
            .wheels
            .iter()
            .filter(|(_, state)| state.glide.next_tick().is_some())
            .map(|(source, _)| source.clone())
            .collect();
        for source in ticking {
            let Some(state) = self.wheels.get_mut(&source) else {
                continue;
            };
            let momentum = state.momentum;
            let per_tick = momentum.pixels_per_notch();
            let phase = state.detector.tick(at);
            let wheel_speed = match phase {
                WheelPhase::Stopped(_) => {
                    self.stop_wheel(&source, at, emit);
                    continue;
                }
                WheelPhase::Ratchet => 0.0,
                WheelPhase::FreeSpin => state.detector.speed(at),
            };
            let GlideState::Gliding(glide) = &mut state.glide else {
                continue;
            };
            if at < glide.next_frame {
                continue;
            }
            glide.next_frame = at + FRAME_PERIOD;
            if !self.report_driven_momentum
                && let Some(frame) = glide.advance(at, per_tick)
            {
                emit(frame);
            }
            // Active input tracks wheel velocity. A zero target uses the
            // configured coast curve until more input or a finger stop.
            // Target changes retain distance without creating extra frames.
            let target =
                glide::launch_speed(wheel_speed, glide.sensitivity, &momentum) * glide.boost;
            glide.retarget(target, &momentum, at);
            glide.flick.follow(wheel_speed, at);
            if glide.finished(at) {
                state.end_glide(at);
            }
        }
    }

    fn impulse(
        &mut self,
        source: ScrollSource,
        impulse: WheelDelta,
        at: Instant,
        tuning: MotionTuning,
        emit: &mut impl FnMut(ScrollFrame),
    ) {
        let impulse = self.cooled(&source, impulse, at, tuning);
        let pixels = self.pixels_for(&source);
        // Momentum scrolling's wheel steps crisply; every other wheel eases
        // through the pulse model.
        let crisp = pixels.is_some();
        if self
            .active
            .get(&source)
            .is_some_and(|motion| motion.is_complete_at(at))
            && let Some(mut completed) = self.active.remove(&source)
        {
            let update = completed.advance(at);
            self.emit_update(update, pixels, emit);
        }
        // A tick the cooldown scaled to nothing has nothing to animate, and
        // must not start a motion, or stretch one, that holds the output
        // open.
        if impulse.is_zero() {
            return;
        }

        let update = match self.active.entry(source) {
            Entry::Occupied(mut entry) => {
                let motion = entry.get_mut();
                let update = if crisp {
                    motion.retarget_crisp(impulse, at)
                } else {
                    motion.add_tick(impulse, at, tuning)
                };
                if update.is_finished() {
                    entry.remove();
                }
                Some(update)
            }
            Entry::Vacant(entry) => {
                entry.insert(if crisp {
                    ActiveMotion::crisp(impulse, at)
                } else {
                    ActiveMotion::eased(impulse, at, tuning)
                });
                None
            }
        };
        if let Some(update) = update {
            self.emit_update(update, pixels, emit);
        }
    }

    /// Emit one tick immediately inside a phased gesture and push back the
    /// idle deadline that ends it. The first tick of a gesture is `Began`.
    fn phased_impulse(
        &mut self,
        source: ScrollSource,
        impulse: WheelDelta,
        at: Instant,
        emit: &mut impl FnMut(ScrollFrame),
    ) {
        self.end_idle_phased(at, emit);
        self.output.progress(impulse, true, emit);
        self.phased.insert(source, at + PHASED_IDLE);
    }

    /// Attenuate quick direction reversals of pre-accelerated input; raw
    /// sources pass through untouched. Expired state is dropped on the way
    /// so the map only ever holds sources that ticked within one cooldown.
    ///
    /// The cooldown's thresholds are in the OS's own line units, so any
    /// queue-side sensitivity is divided out before it sees the tick and
    /// re-applied to the result: a jitter commits, and a burst is
    /// compressed, at the same physical motion whatever the sensitivity.
    fn cooled(
        &mut self,
        source: &ScrollSource,
        impulse: WheelDelta,
        at: Instant,
        tuning: MotionTuning,
    ) -> WheelDelta {
        self.cooldowns
            .retain(|_, cooldown| !cooldown.is_expired(at));
        if !tuning.preaccelerated {
            return impulse;
        }
        let scale = tuning.distance_scale;
        let native = WheelDelta {
            x: impulse.x / scale.x,
            y: impulse.y / scale.y,
        };
        let cooled = self
            .cooldowns
            .entry(source.clone())
            .or_default()
            .attenuate(native, at);
        if cooled == native {
            impulse
        } else {
            cooled.scale_axes(scale)
        }
    }

    fn advance_due(&mut self, at: Instant, emit: &mut impl FnMut(ScrollFrame)) {
        self.end_idle_phased(at, emit);
        self.advance_glides(at, emit);
        self.advance_segments(at, emit);
    }

    /// Advance the segments whose frame is due.
    fn advance_segments(&mut self, at: Instant, emit: &mut impl FnMut(ScrollFrame)) {
        let due: Vec<ScrollSource> = self
            .active
            .iter()
            .filter(|(_, motion)| motion.next_frame <= at)
            .map(|(source, _)| source.clone())
            .collect();
        for source in due {
            let Some(update) = self
                .active
                .get_mut(&source)
                .map(|motion| motion.advance(at))
            else {
                continue;
            };
            if update.is_finished() {
                self.active.remove(&source);
            }
            let pixels = self.pixels_for(&source);
            self.emit_update(update, pixels, emit);
        }
    }

    /// Close the gesture once every phased source has been idle past its
    /// deadline. Sources still inside their window keep the gesture open.
    fn end_idle_phased(&mut self, at: Instant, emit: &mut impl FnMut(ScrollFrame)) {
        let before = self.phased.len();
        self.phased.retain(|_, deadline| *deadline > at);
        if self.phased.len() != before && self.stream_idle() {
            self.output.finish(WheelDelta::ZERO, true, emit);
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let frame = self
            .active
            .values()
            .map(|motion| motion.next_frame)
            .chain(
                self.wheels
                    .values()
                    .filter_map(|state| state.glide.next_tick()),
            )
            .min();
        frame.into_iter().chain(self.phased.values().copied()).min()
    }

    fn cancel_source(&mut self, source: &ScrollSource, emit: &mut impl FnMut(ScrollFrame)) {
        self.cancel_where(|own| own == source, emit);
    }

    /// Cancel both wheels of a HID++ capture session.
    fn cancel_session(&mut self, session: &HidppSessionId, emit: &mut impl FnMut(ScrollFrame)) {
        self.cancel_where(|own| own.in_session(session), emit);
    }

    fn cancel_where(
        &mut self,
        cancelled: impl Fn(&ScrollSource) -> bool,
        emit: &mut impl FnMut(ScrollFrame),
    ) {
        self.wheels.retain(|source, _| !cancelled(source));
        self.cooldowns.retain(|source, _| !cancelled(source));
        let before = (self.active.len(), self.phased.len());
        self.active.retain(|source, _| !cancelled(source));
        self.phased.retain(|source, _| !cancelled(source));
        let removed = (self.active.len(), self.phased.len()) != before;
        if removed && self.stream_idle() {
            self.output.cancel(emit);
        }
    }

    fn cancel_all(&mut self, emit: &mut impl FnMut(ScrollFrame)) {
        self.wheels.clear();
        self.cooldowns.clear();
        self.active.clear();
        self.phased.clear();
        self.output.cancel(emit);
    }

    fn emit_update(
        &mut self,
        update: MotionUpdate,
        pixels: Option<f64>,
        emit: &mut impl FnMut(ScrollFrame),
    ) {
        if let Some(per_tick) = pixels {
            let (MotionUpdate::Active(delta) | MotionUpdate::Finished(delta)) = update;
            if !delta.is_zero() {
                emit(ScrollFrame::step(delta, per_tick));
            }
            return;
        }
        match update {
            // A phased gesture still open (after a smoothing toggle) owns the
            // stream's end, so a motion finishing under it only progresses it.
            MotionUpdate::Finished(delta) if self.stream_idle() => {
                self.output.finish(delta, false, emit);
            }
            MotionUpdate::Active(delta) | MotionUpdate::Finished(delta) => {
                self.output.progress(delta, false, emit);
            }
        }
    }
}

#[cfg(test)]
mod tests;
