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

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use openlogi_core::config::MomentumParams;
use openlogi_core::scroll::ScrollDelta;
use openlogi_inject::SmoothScrollPhase;

use self::free_spin::{FreeSpinDetector, WheelPhase};
use self::reverse_lock::{Admit, ReverseLock};
use self::velocity::Velocity;
use crate::runtime::HidppSessionId;

const ANIMATION_DURATION: Duration = Duration::from_millis(100);
const CRISP_STEP_DURATION: Duration = Duration::from_millis(40);
/// Position is evaluated from absolute time, so delayed wakes do not slow or
/// lengthen the animation.
const FRAME_PERIOD: Duration = Duration::from_millis(8);
/// A wheel has no release event, so idleness is the only end-of-gesture signal;
/// the value sits above the gap between ratchet ticks of a continuous spin and
/// far below the pause between separate spins.
const PHASED_IDLE: Duration = Duration::from_millis(120);
/// px/s. A push after the glide has faded is ordinary scrolling again.
const REPEAT_MIN_SPEED: PageSpeed = PageSpeed(400.0);
/// A push after the peak is a repeated spin. A finger driving the wheel keeps
/// re-reaching its speed, so it stays one spin.
const FLICK_PEAKED_AFTER: Duration = Duration::from_millis(250);
/// Spans the push that follows a catch until the detector reads a free spin
/// again.
const REPEAT_WINDOW: Duration = Duration::from_millis(600);
/// A single step the other way this soon after a free-spinning wheel's last
/// tick is the wheel springing back from a finger stopping it.
const SPRING_BACK: Duration = Duration::from_millis(100);

/// Raw wheel motion, in notches per second.
#[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd)]
struct WheelSpeed(f64);

/// Page motion, in pixels per second.
#[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd)]
struct PageSpeed(f64);

#[derive(Clone, Copy, Debug, PartialEq)]
struct WheelDelta {
    x: f64,
    y: f64,
}

impl WheelDelta {
    const ZERO: Self = Self { x: 0.0, y: 0.0 };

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

#[derive(Clone, Copy, Debug, PartialEq)]
struct ScrollFrame {
    delta: WheelDelta,
    phase: SmoothScrollPhase,
    kind: FrameKind,
    unit: FrameUnit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameKind {
    Eased,
    /// The application must see these phases.
    Phased,
    /// Emitted outside the eased output stream. Posted like any pixel frame:
    /// phaseless, since a scroll phase declares a trackpad gesture (rubber-band
    /// overscroll, and WebKit gesture latching that starves sites scrolling
    /// from JS wheel handlers).
    Glide,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum FrameUnit {
    /// Each application scales these its own way.
    Ticks,
    /// Continuous pixel events. Platforms without pixel wheel events get ticks back.
    Pixels,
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

    /// Outside the shared output stream, so a phased gesture another wheel
    /// opened never changes its distance or stamps it with a phase.
    fn step(ticks: WheelDelta, per_tick: f64) -> Self {
        Self {
            delta: ticks.scale(per_tick),
            phase: SmoothScrollPhase::Changed,
            kind: FrameKind::Eased,
            unit: FrameUnit::Pixels,
        }
    }

    /// `delta` is in pixels.
    fn momentum(delta: WheelDelta) -> Self {
        Self {
            delta,
            phase: SmoothScrollPhase::Changed,
            kind: FrameKind::Glide,
            unit: FrameUnit::Pixels,
        }
    }

    /// For backends that accept fractional wheel ticks, not pixels.
    #[cfg(any(test, not(target_os = "macos")))]
    fn wheel_delta(self) -> WheelDelta {
        match self.unit {
            FrameUnit::Ticks => self.delta,
            // Use a fixed reference, not this frame's configured distance:
            // dividing by `per_tick` would cancel the distance slider out.
            // Native applications still choose how far a wheel tick moves.
            FrameUnit::Pixels => self.delta.scale(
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
            FrameUnit::Pixels => ScrollDelta::pixels(self.delta.x, self.delta.y),
            #[cfg(not(target_os = "macos"))]
            FrameUnit::Pixels => self.wheel_delta().into(),
        };
        openlogi_inject::post_smooth_scroll(delta);
    }
}

/// Linux runs one hook callback thread per grabbed mouse; macOS and Windows use
/// one global callback thread. HID++ capture sessions use their epoch-bearing
/// identity so a restarted session cannot inherit motion from the one it
/// replaced, and within a session each wheel is its own producer, so the main
/// wheel's momentum and easing never reach the thumb wheel's motion.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ScrollSource {
    OsHook(ThreadId),
    Hidpp(HidppSessionId, HidppWheel),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum HidppWheel {
    Main,
    Thumb,
}

impl ScrollSource {
    fn current_hook() -> Self {
        Self::OsHook(thread::current().id())
    }

    fn in_session(&self, session: &HidppSessionId) -> bool {
        matches!(self, Self::Hidpp(own, _) if own == session)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Easing {
    Smooth,
    /// Momentum scrolling's notch steps, kept short and direct so ratchet
    /// scrolling stays precise beside the glide.
    Crisp,
}

impl Easing {
    fn duration(self) -> Duration {
        match self {
            Self::Smooth => ANIMATION_DURATION,
            Self::Crisp => CRISP_STEP_DURATION,
        }
    }

    fn ease(self, progress: f64) -> f64 {
        let p = progress.clamp(0.0, 1.0);
        match self {
            Self::Smooth => p * p * (3.0 - 2.0 * p),
            Self::Crisp => p,
        }
    }
}

struct MotionSegment {
    from: WheelDelta,
    target: WheelDelta,
    started_at: Instant,
    easing: Easing,
}

impl MotionSegment {
    fn position_at(&self, at: Instant) -> WheelDelta {
        let elapsed = at.saturating_duration_since(self.started_at);
        let progress = elapsed.as_secs_f64() / self.easing.duration().as_secs_f64();
        let eased = self.easing.ease(progress);
        self.from.plus(self.target.minus(self.from).scale(eased))
    }

    fn ends_at(&self) -> Instant {
        self.started_at + self.easing.duration()
    }

    fn is_complete_at(&self, at: Instant) -> bool {
        at >= self.ends_at()
    }
}

/// A source exists in the state map only while it has a non-zero remaining
/// target.
struct ActiveMotion {
    segment: MotionSegment,
    emitted: WheelDelta,
    next_frame: Instant,
}

impl ActiveMotion {
    fn new(impulse: WheelDelta, at: Instant, easing: Easing) -> Self {
        Self {
            segment: MotionSegment {
                from: WheelDelta::ZERO,
                target: impulse,
                started_at: at,
                easing,
            },
            emitted: WheelDelta::ZERO,
            next_frame: at + FRAME_PERIOD,
        }
    }

    fn retarget(&mut self, impulse: WheelDelta, at: Instant, easing: Easing) -> MotionUpdate {
        let position = self.segment.position_at(at);
        let target = self.segment.target.plus(impulse);
        let delta = self.delta_to(position);
        if target == position {
            return MotionUpdate::Finished(delta);
        }

        self.segment = MotionSegment {
            from: position,
            target,
            started_at: at,
            easing,
        };
        self.next_frame = at + FRAME_PERIOD;
        MotionUpdate::Active(delta)
    }

    fn advance(&mut self, at: Instant) -> MotionUpdate {
        let complete = self.segment.is_complete_at(at);
        let position = self.segment.position_at(at);
        let delta = self.delta_to(position);
        if complete {
            MotionUpdate::Finished(delta)
        } else {
            while self.next_frame <= at {
                self.next_frame += FRAME_PERIOD;
            }
            self.next_frame = self.next_frame.min(self.segment.ends_at());
            MotionUpdate::Active(delta)
        }
    }

    fn delta_to(&mut self, position: WheelDelta) -> WheelDelta {
        let delta = position.minus(self.emitted);
        self.emitted = position;
        delta
    }
}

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

/// Source-local motions may overlap, but Core Graphics has no source identity
/// with which to pair multiple synthetic gestures; all distances therefore
/// share this single balanced lifecycle.
///
/// Whoever opens the stream decides whether it is a phased gesture, and every
/// frame up to its end keeps that choice, so the application never sees a
/// gesture that changes kind half-way.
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

/// Absence from the map represents idle, so an idle source cannot accidentally
/// retain a target or scheduled deadline.
#[derive(Default)]
struct ScrollEngine {
    active: HashMap<ScrollSource, ActiveMotion>,
    /// Each with the instant its idle window closes. Disjoint from `active`:
    /// smoothing on or off decides which map a source can enter, and a
    /// preference change cancels both.
    phased: HashMap<ScrollSource, Instant>,
    output: OutputStream,
    wheels: HashMap<ScrollSource, WheelState>,
    /// Keep Windows wheel output tied to physical reports. The glide tracks
    /// the boost without posting a second stream of fractional wheel events.
    report_driven_momentum: bool,
}

struct WheelState {
    /// As this wheel's latest report carried them.
    momentum: MomentumParams,
    spring_back: ReverseLock<WheelTick>,
    detector: FreeSpinDetector,
    glide: GlideState,
    /// Spins chained onto the glide, like repeated trackpad flicks.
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

    fn gliding(&self) -> Option<&Glide> {
        match &self.glide {
            GlideState::Gliding(glide) => Some(glide),
            GlideState::Idle { .. } => None,
        }
    }

    /// Remembers the glide for a repeated flick.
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

enum GlideState {
    /// `last` is the previous glide, which the next spin may repeat onto.
    Idle {
        last: Option<GlideEnd>,
    },
    Gliding(Glide),
}

impl GlideState {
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

#[derive(Clone, Copy)]
struct GlideEnd {
    at: Instant,
    direction: Direction,
    speed: PageSpeed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    Up,
    Down,
}

impl Direction {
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

/// `notches` is raw and signed, the unit the detector measures speed in.
#[derive(Clone, Copy)]
struct WheelTick {
    impulse: WheelDelta,
    notches: f64,
}

/// The launch separates page velocity from the wheel's sensitivity and repeat boost.
#[derive(Clone, Copy)]
struct GlideLaunch {
    direction: Direction,
    sensitivity: f64,
    boost: f64,
    pace: PageSpeed,
    speed: PageSpeed,
}

/// Velocity owns the smooth target transitions and distance integral; the engine owns frame cadence.
struct Glide {
    /// Inversion and natural scrolling included.
    direction: Direction,
    sensitivity: f64,
    /// The repeat boost for a repeated spin, else 1.
    boost: f64,
    velocity: Velocity,
    flick: Flick,
    next_frame: Instant,
    /// Tells consecutive glides apart in tests.
    #[cfg(test)]
    launched: Instant,
}

impl Glide {
    /// `pace` is how fast the page is already scrolling.
    fn new(launch: GlideLaunch, momentum: &MomentumParams, at: Instant) -> Self {
        let GlideLaunch {
            direction,
            sensitivity,
            boost,
            pace,
            speed,
        } = launch;
        Self {
            direction,
            sensitivity,
            boost,
            velocity: Velocity::new(PageSpeed(pace.0.min(speed.0)), speed, momentum, at),
            flick: Flick::start(at),
            next_frame: at + FRAME_PERIOD,
            #[cfg(test)]
            launched: at,
        }
    }

    /// px/s.
    fn speed(&self, at: Instant) -> PageSpeed {
        self.speed_with_floor(at, PageSpeed(0.0))
    }

    fn speed_with_floor(&self, at: Instant, floor: PageSpeed) -> PageSpeed {
        PageSpeed(self.velocity.speed(at).0.max(floor.0))
    }

    fn advance(&mut self, at: Instant) -> Option<ScrollFrame> {
        let distance = self.velocity.advance(at);
        (distance > 0.0 && distance.is_finite()).then(|| {
            ScrollFrame::momentum(WheelDelta {
                x: 0.0,
                y: distance * self.direction.sign(),
            })
        })
    }

    fn finished(&self, at: Instant) -> bool {
        self.velocity.finished(at)
    }

    fn retarget(&mut self, speed: PageSpeed, momentum: &MomentumParams, at: Instant) {
        self.velocity.retarget(speed, momentum, at);
    }
}

#[derive(Clone, Copy)]
enum Flick {
    /// `top` is in notches/s. A faster wheel relaunches the glide faster.
    Rising { top: WheelSpeed, at: Instant },
    /// A push from now on is a repeated spin.
    Peaked,
}

impl Flick {
    fn start(at: Instant) -> Self {
        Self::Rising {
            top: WheelSpeed(0.0),
            at,
        }
    }

    fn follow(&mut self, speed: WheelSpeed, now: Instant) {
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
    /// Momentum scrolling's smoothed wheels scroll in pixels, every other
    /// source in ticks.
    fn pixels_for(&self, source: &ScrollSource) -> Option<f64> {
        self.wheels
            .get(source)
            .map(|state| state.momentum.pixels_per_notch())
    }

    /// `momentum` is `None` while momentum scrolling is off for the wheel's
    /// device.
    fn wheel_impulse(
        &mut self,
        source: ScrollSource,
        impulse: WheelDelta,
        notches: f64,
        momentum: Option<MomentumParams>,
        at: Instant,
        emit: &mut impl FnMut(ScrollFrame),
    ) {
        let Some(momentum) = momentum else {
            self.wheels.remove(&source);
            self.impulse(source, impulse, at, emit);
            return;
        };
        if notches == 0.0 {
            self.impulse(source, impulse, at, emit);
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
            Admit::Pass(tick) => self.wheel_tick(&source, tick, at, momentum, emit),
            Admit::Hold => {}
            // Released now: replayed at their own, older instants the held
            // ticks would restart the eased motion in the past, and the page
            // would lurch to catch up.
            Admit::Release(ticks) => {
                for tick in ticks {
                    self.wheel_tick(&source, tick, at, momentum, emit);
                }
            }
        }
    }

    /// Windows eases each report and uses the glide as an acceleration envelope
    /// over the measured wheel speed.
    fn wheel_tick(
        &mut self,
        source: &ScrollSource,
        tick: WheelTick,
        at: Instant,
        momentum: MomentumParams,
        emit: &mut impl FnMut(ScrollFrame),
    ) {
        let WheelTick { impulse, notches } = tick;
        self.update_glide(source, tick, at, momentum, emit);
        if self.report_driven_momentum {
            let gain = self.wheels.get(source).and_then(|state| {
                match state.detector.phase() {
                    WheelPhase::Stopped => return None,
                    WheelPhase::Ratchet => return Some(1.0),
                    WheelPhase::FreeSpin => {}
                }
                let speed = state.detector.speed(at);
                let sensitivity = (impulse.y / notches).abs();
                let pace = glide::pace(speed, sensitivity, &momentum);
                if pace.0 <= 0.0 {
                    return Some(1.0);
                }
                let sustained = glide::launch_speed(speed, sensitivity, &momentum);
                let (desired, repeat) = state.gliding().map_or((sustained, 1.0), |glide| {
                    (glide.speed_with_floor(at, sustained), glide.boost)
                });
                // A decelerating wheel can report much less motion than the
                // curve predicts. Bound the boost by the current spin speed.
                Some((desired.0 / pace.0).clamp(1.0, glide::flick_response(speed) * repeat))
            });
            if let Some(gain) = gain {
                self.impulse(source.clone(), impulse.scale(gain), at, emit);
            }
        }
    }

    fn update_glide(
        &mut self,
        source: &ScrollSource,
        WheelTick { impulse, notches }: WheelTick,
        at: Instant,
        momentum: MomentumParams,
        emit: &mut impl FnMut(ScrollFrame),
    ) {
        let Some(state) = self.wheels.get_mut(source) else {
            return;
        };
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
                    && let Some(frame) = glide.advance(at)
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
                    self.impulse(source.clone(), impulse, at, emit);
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
                let caught = repeat.map_or(PageSpeed(0.0), |last| last.speed);
                let speed = PageSpeed((launch.0 * boost).max(caught.0));
                state.glide = GlideState::Gliding(Glide::new(
                    GlideLaunch {
                        direction,
                        sensitivity,
                        boost,
                        pace,
                        speed,
                    },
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
            (WheelPhase::Stopped, ..) => self.stop_wheel(source, at, emit),
        }
    }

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

    fn drop_motion(&mut self, source: &ScrollSource, emit: &mut impl FnMut(ScrollFrame)) {
        if self.active.remove(source).is_some() && self.stream_idle() {
            self.output.cancel(emit);
        }
    }

    /// Momentum scrolling's smoothed wheels do not count: their steps stay off
    /// the stream ([`ScrollFrame::step`]).
    fn stream_idle(&self) -> bool {
        self.phased.is_empty()
            && self
                .active
                .keys()
                .all(|source| self.pixels_for(source).is_some())
    }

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
            let phase = state.detector.tick(at);
            let wheel_speed = match phase {
                WheelPhase::Stopped => {
                    self.stop_wheel(&source, at, emit);
                    continue;
                }
                WheelPhase::Ratchet => WheelSpeed(0.0),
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
                && let Some(frame) = glide.advance(at)
            {
                emit(frame);
            }
            // A zero target uses the configured coast curve until more input or
            // a finger stop. Target changes retain distance without creating
            // extra frames.
            let target = PageSpeed(
                glide::launch_speed(wheel_speed, glide.sensitivity, &momentum).0 * glide.boost,
            );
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
        emit: &mut impl FnMut(ScrollFrame),
    ) {
        let pixels = self.pixels_for(&source);
        let easing = if pixels.is_some() {
            Easing::Crisp
        } else {
            Easing::Smooth
        };
        if self
            .active
            .get(&source)
            .is_some_and(|motion| motion.segment.is_complete_at(at))
            && let Some(mut completed) = self.active.remove(&source)
        {
            let update = completed.advance(at);
            self.emit_update(update, pixels, emit);
        }

        let update = match self.active.entry(source) {
            Entry::Occupied(mut entry) => {
                let update = entry.get_mut().retarget(impulse, at, easing);
                if update.is_finished() {
                    entry.remove();
                }
                Some(update)
            }
            Entry::Vacant(entry) => {
                entry.insert(ActiveMotion::new(impulse, at, easing));
                None
            }
        };
        if let Some(update) = update {
            self.emit_update(update, pixels, emit);
        }
    }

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

    fn advance_due(&mut self, at: Instant, emit: &mut impl FnMut(ScrollFrame)) {
        self.end_idle_phased(at, emit);
        self.advance_glides(at, emit);
        self.advance_segments(at, emit);
    }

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

    fn cancel_session(&mut self, session: &HidppSessionId, emit: &mut impl FnMut(ScrollFrame)) {
        self.cancel_where(|own| own.in_session(session), emit);
    }

    fn cancel_hooks(&mut self, emit: &mut impl FnMut(ScrollFrame)) {
        self.cancel_where(|own| matches!(own, ScrollSource::OsHook(_)), emit);
    }

    fn cancel_where(
        &mut self,
        cancelled: impl Fn(&ScrollSource) -> bool,
        emit: &mut impl FnMut(ScrollFrame),
    ) {
        self.wheels.retain(|source, _| !cancelled(source));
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
