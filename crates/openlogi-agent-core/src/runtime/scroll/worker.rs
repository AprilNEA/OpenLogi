//! Worker ownership and non-blocking producer capability for wheel output.

use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use openlogi_core::config::{
    MomentumParams, SmoothScrollAcceleration, SmoothScrollDurationMs, SmoothScrollStep,
    SmoothScrollTuning, VerticalScrollSensitivity,
};
use openlogi_core::scroll::ScrollDelta;
use tracing::warn;

use super::{HidppWheel, MotionTuning, ScrollEngine, ScrollFrame, ScrollSource, WheelDelta};
use crate::runtime::{HidppSessionId, receive_command};

/// OS-hook callbacks must fail open rather than wait for the worker.
const INPUT_QUEUE_CAPACITY: usize = 128;
/// Bounds graceful process shutdown if platform injection stops returning.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);
const SMOOTH_SCROLL_FLAG: u64 = 1 << 63;
const SENSITIVITY_SHIFT: u32 = 48;
const DURATION_SHIFT: u32 = 32;
const STEP_SHIFT: u32 = 16;
const ACCELERATION_SHIFT: u32 = 8;

#[derive(Clone, Copy)]
struct ScrollPreferenceSnapshot {
    smooth_scroll: bool,
    vertical_sensitivity: VerticalScrollSensitivity,
    tuning: SmoothScrollTuning,
}

impl ScrollPreferenceSnapshot {
    fn motion_tuning(self, source: &ScrollSource) -> MotionTuning {
        let preaccelerated = os_hook_input_is_preaccelerated(source);
        MotionTuning {
            step: self.tuning.step.multiplier(),
            duration: Duration::from_millis(u64::from(u16::from(self.tuning.duration))),
            max_gain: if preaccelerated {
                1.0
            } else {
                self.tuning.acceleration.max_gain()
            },
            distance_scale: WheelDelta::UNIT,
            preaccelerated,
        }
    }
}

/// Whether `source` delivers wheel distance with an OS acceleration curve
/// already applied. macOS bakes its scroll-acceleration curve into the
/// fractional line deltas the hook reports — a fast spin arrives an order of
/// magnitude longer than the wheel's physical rotation — so applying
/// tick-rate gain on top would accelerate twice. Diverted HID++ wheels
/// report raw counts and keep the configured gain, as do the raw-delta
/// hooks on other platforms.
fn os_hook_input_is_preaccelerated(source: &ScrollSource) -> bool {
    cfg!(target_os = "macos") && matches!(source, ScrollSource::OsHook(_))
}

/// Atomically published settings read from input callbacks and the scroll
/// worker without taking the orchestrator's config lock.
///
/// The smooth-scroll flag occupies the high bit and the validated sensitivity,
/// duration, step, and acceleration values occupy fixed byte lanes below it.
/// One word therefore publishes a consistent settings snapshot instead of
/// independently changing values.
pub struct ScrollPreferences {
    encoded: AtomicU64,
}

impl ScrollPreferences {
    /// Create a live settings cell from validated config values.
    #[must_use]
    pub fn new(
        smooth_scroll: bool,
        vertical_sensitivity: VerticalScrollSensitivity,
        tuning: SmoothScrollTuning,
    ) -> Self {
        Self {
            encoded: AtomicU64::new(Self::encode(smooth_scroll, vertical_sensitivity, tuning)),
        }
    }

    /// Publish every scroll setting as one snapshot.
    pub fn publish(
        &self,
        smooth_scroll: bool,
        vertical_sensitivity: VerticalScrollSensitivity,
        tuning: SmoothScrollTuning,
    ) {
        self.encoded.store(
            Self::encode(smooth_scroll, vertical_sensitivity, tuning),
            Ordering::Relaxed,
        );
    }

    /// Whether finite smooth scrolling is currently enabled.
    #[must_use]
    pub fn smooth_scroll_enabled(&self) -> bool {
        self.load().smooth_scroll
    }

    /// The current traditional vertical wheel sensitivity.
    #[must_use]
    pub fn vertical_sensitivity(&self) -> VerticalScrollSensitivity {
        self.load().vertical_sensitivity
    }

    /// The current smooth-scroll motion settings.
    #[must_use]
    pub fn smooth_scroll_tuning(&self) -> SmoothScrollTuning {
        self.load().tuning
    }

    fn encode(
        smooth_scroll: bool,
        vertical_sensitivity: VerticalScrollSensitivity,
        tuning: SmoothScrollTuning,
    ) -> u64 {
        u64::from(u8::from(vertical_sensitivity)) << SENSITIVITY_SHIFT
            | u64::from(u16::from(tuning.duration)) << DURATION_SHIFT
            | u64::from(u8::from(tuning.step)) << STEP_SHIFT
            | u64::from(u8::from(tuning.acceleration)) << ACCELERATION_SHIFT
            | if smooth_scroll { SMOOTH_SCROLL_FLAG } else { 0 }
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "each lane is masked to the width its validated value was encoded from"
    )]
    fn load(&self) -> ScrollPreferenceSnapshot {
        let encoded = self.encoded.load(Ordering::Relaxed);
        let lane = |shift: u32| (encoded >> shift) as u8;
        let (Ok(vertical_sensitivity), Ok(step), Ok(duration), Ok(acceleration)) = (
            VerticalScrollSensitivity::try_new(lane(SENSITIVITY_SHIFT)),
            SmoothScrollStep::try_new(lane(STEP_SHIFT)),
            SmoothScrollDurationMs::try_new((encoded >> DURATION_SHIFT) as u16),
            SmoothScrollAcceleration::try_new(lane(ACCELERATION_SHIFT)),
        ) else {
            unreachable!("ScrollPreferences is initialized and published from validated values");
        };
        ScrollPreferenceSnapshot {
            smooth_scroll: encoded & SMOOTH_SCROLL_FLAG != 0,
            vertical_sensitivity,
            tuning: SmoothScrollTuning {
                step,
                duration,
                acceleration,
            },
        }
    }
}

#[derive(Clone, Copy)]
enum ScrollOutputMode {
    Smooth {
        at: Instant,
    },
    /// Smoothing is off and the impulse is a diverted horizontal wheel tick,
    /// emitted at once inside a phased gesture.
    Phased {
        at: Instant,
    },
    /// Eased whatever the app-wide smoothing setting: a diverted main wheel,
    /// whose own per-device switch asked for smoothing by diverting it.
    Eased {
        at: Instant,
        /// The raw signed wheel notches before sensitivity scaling, which
        /// momentum scrolling's free-spin detector measures speed in.
        notches: f64,
        /// The momentum-scrolling settings of the wheel's device, resolved;
        /// `None` while momentum scrolling is off for it.
        momentum: Option<MomentumParams>,
    },
    Direct,
}

impl ScrollOutputMode {
    /// Output for a diverted HID++ impulse under the given smoothing setting.
    /// `None` leaves the distance to direct, unphased wheel output.
    fn hidpp(smoothing: bool, impulse: WheelDelta, at: Instant) -> Option<Self> {
        if smoothing {
            Some(Self::Smooth { at })
        } else if impulse.y == 0.0 {
            Some(Self::Phased { at })
        } else {
            None
        }
    }
}

struct ScrollInput {
    generation: u64,
    source: ScrollSource,
    impulse: WheelDelta,
    /// Per-axis sensitivity already applied to `impulse`, carried so the
    /// motion model can rate the wheel by its own distance.
    distance_scale: WheelDelta,
    output: ScrollOutputMode,
}

impl ScrollInput {
    /// The output this input gets under the current smoothing setting.
    ///
    /// A toggle can land between enqueue and dequeue. The physical event was
    /// already consumed by then, so input queued under the other setting is
    /// reclassified as if it were submitted now rather than dropped; a
    /// horizontal HID++ tick thereby keeps the scroll phases AppKit's swipe
    /// recognizers need.
    fn output_under(&self, smoothing: bool) -> ScrollOutputMode {
        match (self.output, &self.source) {
            (
                ScrollOutputMode::Eased {
                    at,
                    notches,
                    momentum,
                },
                _,
            ) => ScrollOutputMode::Eased {
                at,
                notches,
                momentum,
            },
            (
                ScrollOutputMode::Smooth { at } | ScrollOutputMode::Phased { at },
                ScrollSource::Hidpp(..),
            ) => ScrollOutputMode::hidpp(smoothing, self.impulse, at)
                .unwrap_or(ScrollOutputMode::Direct),
            (
                ScrollOutputMode::Smooth { at } | ScrollOutputMode::Phased { at },
                ScrollSource::OsHook(_),
            ) if smoothing => ScrollOutputMode::Smooth { at },
            _ => ScrollOutputMode::Direct,
        }
    }
}

enum ScrollCommand {
    Input(ScrollInput),
    /// Cancel both wheels of a HID++ capture session.
    CancelSession(HidppSessionId),
    Wake,
}

struct ShutdownRequest {
    done: mpsc::SyncSender<()>,
}

/// Lossless fallback for overflow cancellation and graceful shutdown.
enum ScrollControl {
    CancelOverflowSession {
        session: HidppSessionId,
        generation: u64,
    },
    Shutdown(ShutdownRequest),
}

/// Highest overflow-cancelled HID++ session epoch per device in this worker
/// generation. A successor may emit while late input from its predecessor
/// remains rejected, and repeated session restarts replace one watermark.
struct OverflowCancellations {
    generation: u64,
    sessions: HashMap<String, u64>,
}

impl OverflowCancellations {
    fn new(generation: u64) -> Self {
        Self {
            generation,
            sessions: HashMap::new(),
        }
    }

    fn cancel(&mut self, session: &HidppSessionId, generation: u64) -> bool {
        if generation != self.generation {
            return false;
        }
        self.sessions
            .entry(session.device_key().to_owned())
            .and_modify(|epoch| *epoch = (*epoch).max(session.epoch()))
            .or_insert_with(|| session.epoch());
        true
    }

    fn advance_to(&mut self, generation: u64) -> bool {
        if generation == self.generation {
            return false;
        }
        self.generation = generation;
        self.sessions.clear();
        true
    }

    fn accepts(&self, input: &ScrollInput) -> bool {
        input.generation == self.generation
            && match &input.source {
                ScrollSource::OsHook(_) => true,
                ScrollSource::Hidpp(session, _) => self
                    .sessions
                    .get(session.device_key())
                    .is_none_or(|cancelled_epoch| session.epoch() > *cancelled_epoch),
            }
    }
}

/// Cloneable, non-owning capability for physical input producers.
///
/// Submission is always non-blocking. `false` asks each producer to use its
/// source-appropriate direct-output fallback.
#[derive(Clone)]
pub struct ScrollInputHandle {
    commands: mpsc::SyncSender<ScrollCommand>,
    controls: mpsc::Sender<ScrollControl>,
    generation: Arc<AtomicU64>,
    accepting: Arc<AtomicBool>,
    preferences: Arc<ScrollPreferences>,
}

impl ScrollInputHandle {
    /// Queue one ordinary wheel impulse from the current OS-hook thread.
    ///
    /// Pixel input, zero/non-finite distance, a full queue, or an unavailable
    /// worker are rejected so the callback fails open. With smoothing disabled,
    /// only a changed vertical distance is accepted; the worker emits that
    /// distance directly and the callback remains injection-free.
    #[must_use]
    pub fn try_hook_scroll(&self, delta: ScrollDelta) -> bool {
        if !self.accepting.load(Ordering::Acquire) {
            return false;
        }
        let Ok(impulse) = WheelDelta::try_from(delta) else {
            return false;
        };
        let preferences = self.preferences.load();
        let vertical_scale = preferences.vertical_sensitivity.scroll_multiplier();
        let Some(scaled) = impulse.with_vertical_scale(vertical_scale) else {
            return false;
        };
        let output = if preferences.smooth_scroll {
            ScrollOutputMode::Smooth { at: Instant::now() }
        } else if scaled != impulse {
            ScrollOutputMode::Direct
        } else {
            return false;
        };
        let distance_scale = WheelDelta {
            x: 1.0,
            y: vertical_scale,
        };
        self.try_enqueue(ScrollSource::current_hook(), scaled, distance_scale, output)
    }

    /// Queue one diverted thumb-wheel impulse from an active HID++ session.
    ///
    /// With smoothing on the impulse is eased. With it off, a horizontal-only
    /// impulse becomes a phased gesture, because AppKit's swipe recognizers
    /// (e.g. Messages revealing timestamps) ignore horizontal scrolls that
    /// carry no scroll phase. `sensitivity` is the wheel's own multiplier,
    /// already applied to `delta`.
    ///
    /// # Errors
    ///
    /// The distance the already-diverted caller must inject directly; unlike
    /// an OS hook, there is no physical event to pass through. Anything the
    /// runtime would not animate comes back as given. An impulse it would
    /// have eased, refused because the runtime is stopped or its queue is
    /// full, comes back scaled by the configured step, so it scrolls as far
    /// as a queued one would without acceleration, which only the worker's
    /// rate window can supply.
    pub(crate) fn try_hidpp_scroll(
        &self,
        session: &HidppSessionId,
        delta: ScrollDelta,
        sensitivity: f64,
    ) -> Result<(), ScrollDelta> {
        let Ok(impulse) = WheelDelta::try_from(delta) else {
            return Err(delta);
        };
        let preferences = self.preferences.load();
        let Some(output) =
            ScrollOutputMode::hidpp(preferences.smooth_scroll, impulse, Instant::now())
        else {
            return Err(delta);
        };
        let distance_scale = WheelDelta {
            x: sensitivity,
            y: sensitivity,
        };
        let queued = self.accepting.load(Ordering::Acquire)
            && self.try_enqueue(
                ScrollSource::Hidpp(session.clone(), HidppWheel::Thumb),
                impulse,
                distance_scale,
                output,
            );
        match output {
            _ if queued => Ok(()),
            ScrollOutputMode::Smooth { .. } => {
                Err(impulse.scale(preferences.tuning.step.multiplier()).into())
            }
            _ => Err(delta),
        }
    }

    /// Queue one diverted main-wheel impulse from an active HID++ session.
    ///
    /// Always eased, whatever the app-wide smoothing setting says: the
    /// device's own smooth-wheel switch is what diverted the wheel. The
    /// vertical distance is scaled by the main-wheel sensitivity, as the hook
    /// scales a native wheel. `momentum` is the device's resolved
    /// momentum-scrolling settings, `None` while it is off for the device.
    ///
    /// # Errors
    ///
    /// The distance the already-diverted caller must inject directly when the
    /// runtime is stopped or its queue is full. It carries the same
    /// sensitivity scaling. A tick that would have been eased also carries
    /// the configured step, so it scrolls as far as a queued one would
    /// without acceleration, which only the worker's rate window can supply.
    /// Under momentum scrolling the wheel steps crisply by its own distance
    /// per notch, never by the step, and a refused tick comes back with its
    /// sensitivity only. A delta that cannot be eased (not finite wheel
    /// ticks, or zero) comes back as given.
    pub(crate) fn try_hidpp_wheel_scroll(
        &self,
        session: &HidppSessionId,
        delta: ScrollDelta,
        momentum: Option<MomentumParams>,
    ) -> Result<(), ScrollDelta> {
        let Ok(impulse) = WheelDelta::try_from(delta) else {
            return Err(delta);
        };
        let preferences = self.preferences.load();
        let multiplier = preferences.vertical_sensitivity.scroll_multiplier();
        let Some(scaled) = impulse.with_vertical_scale(multiplier) else {
            return Err(delta);
        };
        let queued = self.accepting.load(Ordering::Acquire)
            && self.try_enqueue(
                ScrollSource::Hidpp(session.clone(), HidppWheel::Main),
                scaled,
                WheelDelta {
                    x: 1.0,
                    y: multiplier,
                },
                ScrollOutputMode::Eased {
                    at: Instant::now(),
                    notches: impulse.y,
                    momentum,
                },
            );
        if queued {
            Ok(())
        } else if momentum.is_some() {
            // Momentum scrolling steps the wheel crisply, without the step.
            Err(scaled.into())
        } else {
            Err(scaled.scale(preferences.tuning.step.multiplier()).into())
        }
    }

    fn try_enqueue(
        &self,
        source: ScrollSource,
        impulse: WheelDelta,
        distance_scale: WheelDelta,
        output: ScrollOutputMode,
    ) -> bool {
        let input = ScrollInput {
            generation: self.generation.load(Ordering::Acquire),
            source,
            impulse,
            distance_scale,
            output,
        };
        match self.commands.try_send(ScrollCommand::Input(input)) {
            Ok(()) => true,
            Err(mpsc::TrySendError::Full(_)) => {
                warn!("scroll output queue full — input rejected");
                false
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                warn!("scroll output worker unavailable — input rejected");
                false
            }
        }
    }

    /// Invalidate every accepted OS-hook animation without blocking.
    pub fn cancel_hooks(&self) {
        self.cancel_all();
    }

    /// Cancel output belonging to one HID++ capture-session incarnation.
    pub(crate) fn cancel_hidpp_session(&self, session: &HidppSessionId) {
        let generation = self.generation.load(Ordering::Acquire);
        match self
            .commands
            .try_send(ScrollCommand::CancelSession(session.clone()))
        {
            Ok(()) | Err(mpsc::TrySendError::Disconnected(_)) => {}
            Err(mpsc::TrySendError::Full(_)) => {
                if self
                    .controls
                    .send(ScrollControl::CancelOverflowSession {
                        session: session.clone(),
                        generation,
                    })
                    .is_ok()
                {
                    self.wake();
                }
            }
        }
    }

    fn cancel_all(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.wake();
    }

    fn wake(&self) {
        let _ = self.commands.try_send(ScrollCommand::Wake);
    }

    fn stop_accepting(&self) {
        self.accepting.store(false, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
}

/// Unique owner of the scroll output worker and its graceful shutdown.
pub struct ScrollRuntime {
    input: ScrollInputHandle,
    controls: mpsc::Sender<ScrollControl>,
    worker: Option<JoinHandle<()>>,
}

impl ScrollRuntime {
    /// Start the dedicated output worker using the live scroll settings.
    pub fn spawn(preferences: Arc<ScrollPreferences>) -> io::Result<Self> {
        Self::spawn_with(preferences, ScrollFrame::post, WheelDelta::post)
    }

    pub(super) fn spawn_with(
        preferences: Arc<ScrollPreferences>,
        mut emit_smooth: impl FnMut(ScrollFrame) + Send + 'static,
        mut emit_direct: impl FnMut(WheelDelta) + Send + 'static,
    ) -> io::Result<Self> {
        let (commands, command_rx) = mpsc::sync_channel(INPUT_QUEUE_CAPACITY);
        let (controls, control_rx) = mpsc::channel();
        let generation = Arc::new(AtomicU64::new(0));
        let input = ScrollInputHandle {
            commands,
            controls: controls.clone(),
            generation: Arc::clone(&generation),
            accepting: Arc::new(AtomicBool::new(true)),
            preferences: Arc::clone(&preferences),
        };
        let worker = thread::Builder::new()
            .name("openlogi-scroll".into())
            .spawn(move || {
                run_worker(
                    |deadline| receive_command(&command_rx, deadline),
                    &control_rx,
                    &generation,
                    &preferences,
                    &mut emit_smooth,
                    &mut emit_direct,
                );
            })?;
        Ok(Self {
            input,
            controls,
            worker: Some(worker),
        })
    }

    /// Clone the non-owning input capability for physical input producers.
    #[must_use]
    pub fn input(&self) -> ScrollInputHandle {
        self.input.clone()
    }

    /// Reject new input, cancel active output, and join the worker.
    pub fn shutdown(&mut self) {
        let _ = self.shutdown_with_timeout(SHUTDOWN_TIMEOUT);
    }

    fn shutdown_with_timeout(&mut self, timeout: Duration) -> bool {
        let Some(worker) = self.worker.take() else {
            return true;
        };
        self.input.stop_accepting();
        let (done, wait) = mpsc::sync_channel(0);
        if self
            .controls
            .send(ScrollControl::Shutdown(ShutdownRequest { done }))
            .is_err()
        {
            let _ = worker.join();
            return false;
        }
        // Send the wake only after the shutdown request is visible. Otherwise
        // an idle worker could consume it first and block again on `commands`.
        self.input.wake();
        if wait.recv_timeout(timeout).is_err() {
            warn!("smooth-scroll worker did not shut down before the deadline");
            return false;
        }
        if worker.join().is_err() {
            warn!("smooth-scroll worker panicked during shutdown");
            return false;
        }
        true
    }
}

impl Drop for ScrollRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The worker's view of time, which never runs backwards.
///
/// A producer stamps a tick with its own `Instant::now()` before queueing it,
/// so a tick can arrive stamped a moment before a frame the worker already
/// advanced to on its own clock. Evaluated at that earlier instant, a motion
/// sits behind what it has already emitted, and the tick would emit a small
/// step backwards. Every instant the engine sees passes through here instead.
#[derive(Default)]
struct MonotonicClock {
    last: Option<Instant>,
}

impl MonotonicClock {
    fn stamp(&mut self, at: Instant) -> Instant {
        let at = self.last.map_or(at, |last| last.max(at));
        self.last = Some(at);
        at
    }
}

fn run_worker(
    mut receive: impl FnMut(Option<Instant>) -> Result<ScrollCommand, mpsc::RecvTimeoutError>,
    controls: &mpsc::Receiver<ScrollControl>,
    shared_generation: &AtomicU64,
    preferences: &ScrollPreferences,
    emit_smooth: &mut impl FnMut(ScrollFrame),
    emit_direct: &mut impl FnMut(WheelDelta),
) {
    let mut engine = ScrollEngine {
        report_driven_momentum: cfg!(windows),
        ..ScrollEngine::default()
    };
    let mut observed_smoothing = preferences.smooth_scroll_enabled();
    let mut clock = MonotonicClock::default();
    // An overflow-cancelled incarnation stays tombstoned so accepted input that
    // was already queued when control overtook the saturated queue is ignored.
    let mut cancellations = OverflowCancellations::new(shared_generation.load(Ordering::Acquire));
    loop {
        while let Ok(control) = controls.try_recv() {
            match control {
                ScrollControl::CancelOverflowSession {
                    session,
                    generation: cancelled_generation,
                } => {
                    // A control from a generation this worker has not observed
                    // yet is not stale: catch up first, or it is dropped and
                    // the cancelled session's queued input is accepted below.
                    if cancelled_generation > cancellations.generation
                        && cancellations.advance_to(shared_generation.load(Ordering::Acquire))
                    {
                        engine.cancel_all(emit_smooth);
                    }
                    if cancellations.cancel(&session, cancelled_generation) {
                        engine.cancel_session(&session, emit_smooth);
                    }
                }
                ScrollControl::Shutdown(request) => {
                    engine.cancel_all(emit_smooth);
                    let _ = request.done.send(());
                    return;
                }
            }
        }

        let command = receive(engine.next_deadline());

        // Settings can change while an idle worker waits for input. Observe the
        // new setting after receiving, so a toggle cancels the previous gesture
        // before the first input under the new setting starts another one.
        // One snapshot serves the toggle check and the motion tuning below, so
        // the two can never disagree about a setting published in between.
        let snapshot = preferences.load();
        let smoothing = snapshot.smooth_scroll;
        let toggled = smoothing != observed_smoothing;
        observed_smoothing = smoothing;
        if cancellations.advance_to(shared_generation.load(Ordering::Acquire)) {
            // Every accepted command from before the transition carries the
            // old generation and is rejected below, so its source tombstone
            // can no longer protect anything. A delayed old-generation control
            // is also ignored above instead of recreating it.
            engine.cancel_all(emit_smooth);
        } else if toggled {
            engine.cancel_all(emit_smooth);
        }

        match command {
            Ok(ScrollCommand::Input(input)) if cancellations.accepts(&input) => {
                match input.output_under(smoothing) {
                    ScrollOutputMode::Smooth { at } => {
                        let at = clock.stamp(at);
                        let tuning = MotionTuning {
                            distance_scale: input.distance_scale,
                            ..snapshot.motion_tuning(&input.source)
                        };
                        tracing::trace!(
                            x = input.impulse.x,
                            y = input.impulse.y,
                            queued_us = at.elapsed().as_micros(),
                            "smooth wheel impulse"
                        );
                        engine.impulse(input.source, input.impulse, at, tuning, emit_smooth);
                    }
                    ScrollOutputMode::Eased {
                        at,
                        notches,
                        momentum,
                    } => {
                        let at = clock.stamp(at);
                        let tuning = MotionTuning {
                            distance_scale: input.distance_scale,
                            ..snapshot.motion_tuning(&input.source)
                        };
                        engine.wheel_impulse(
                            input.source,
                            input.impulse,
                            notches,
                            momentum,
                            at,
                            tuning,
                            emit_smooth,
                        );
                    }
                    ScrollOutputMode::Phased { at } => {
                        let at = clock.stamp(at);
                        engine.phased_impulse(input.source, input.impulse, at, emit_smooth);
                    }
                    ScrollOutputMode::Direct => {
                        engine.cancel_source(&input.source, emit_smooth);
                        emit_direct(input.impulse);
                    }
                }
            }
            Ok(ScrollCommand::CancelSession(session)) => {
                engine.cancel_session(&session, emit_smooth);
            }
            Ok(ScrollCommand::Input(_) | ScrollCommand::Wake) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                engine.advance_due(clock.stamp(Instant::now()), emit_smooth);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                engine.cancel_all(emit_smooth);
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::PHASED_IDLE;
    use super::*;

    fn sensitivity(raw: u8) -> VerticalScrollSensitivity {
        VerticalScrollSensitivity::try_new(raw).expect("test sensitivity is valid")
    }

    /// Step 1× with acceleration off, so worker traces animate exactly the
    /// distances they queue.
    fn neutral_tuning() -> SmoothScrollTuning {
        SmoothScrollTuning {
            step: SmoothScrollStep::MIN,
            duration: SmoothScrollDurationMs::MIN,
            acceleration: SmoothScrollAcceleration::MIN,
        }
    }

    fn preferences(smooth_scroll: bool, sensitivity: u8) -> Arc<ScrollPreferences> {
        Arc::new(ScrollPreferences::new(
            smooth_scroll,
            self::sensitivity(sensitivity),
            neutral_tuning(),
        ))
    }

    #[test]
    fn preaccelerated_os_hook_input_forfeits_configured_gain() {
        let snapshot = ScrollPreferenceSnapshot {
            smooth_scroll: true,
            vertical_sensitivity: sensitivity(14),
            tuning: SmoothScrollTuning {
                step: SmoothScrollStep::MAX,
                duration: SmoothScrollDurationMs::MIN,
                acceleration: SmoothScrollAcceleration::MAX,
            },
        };
        let configured = SmoothScrollAcceleration::MAX.max_gain();
        let hook = ScrollSource::OsHook(thread::current().id());
        let hidpp =
            ScrollSource::Hidpp(HidppSessionId::with_epoch("mouse-a", 1), HidppWheel::Thumb);

        let hook_gain = snapshot.motion_tuning(&hook).max_gain;
        if cfg!(target_os = "macos") {
            assert!((hook_gain - 1.0).abs() < f64::EPSILON);
        } else {
            assert!((hook_gain - configured).abs() < f64::EPSILON);
        }
        assert!((snapshot.motion_tuning(&hidpp).max_gain - configured).abs() < f64::EPSILON);
    }

    #[test]
    fn preferences_round_trip_every_published_lane() {
        let tuning = SmoothScrollTuning {
            step: SmoothScrollStep::try_new(12).expect("valid step"),
            duration: SmoothScrollDurationMs::try_new(500).expect("valid duration"),
            acceleration: SmoothScrollAcceleration::try_new(9).expect("valid acceleration"),
        };
        let preferences = ScrollPreferences::new(false, sensitivity(28), neutral_tuning());
        preferences.publish(true, sensitivity(28), tuning);

        assert!(preferences.smooth_scroll_enabled());
        assert_eq!(preferences.vertical_sensitivity(), sensitivity(28));
        assert_eq!(preferences.smooth_scroll_tuning(), tuning);

        preferences.publish(false, sensitivity(100), neutral_tuning());
        assert!(!preferences.smooth_scroll_enabled());
        assert_eq!(preferences.vertical_sensitivity(), sensitivity(100));
        assert_eq!(preferences.smooth_scroll_tuning(), neutral_tuning());
    }

    fn standalone_input(
        capacity: usize,
        preferences: Arc<ScrollPreferences>,
    ) -> (
        ScrollInputHandle,
        mpsc::Receiver<ScrollCommand>,
        mpsc::Receiver<ScrollControl>,
    ) {
        let (commands, receiver) = mpsc::sync_channel(capacity);
        let (controls, control_rx) = mpsc::channel();
        (
            ScrollInputHandle {
                commands,
                controls,
                generation: Arc::new(AtomicU64::new(0)),
                accepting: Arc::new(AtomicBool::new(true)),
                preferences,
            },
            receiver,
            control_rx,
        )
    }

    fn queued_input(receiver: &mpsc::Receiver<ScrollCommand>) -> ScrollInput {
        let ScrollCommand::Input(input) = receiver.recv().expect("queued input") else {
            panic!("expected scroll input");
        };
        input
    }

    #[test]
    fn callback_submission_rejects_ineligible_input_and_fails_open_when_full() {
        let (disabled, _commands, _controls) = standalone_input(
            1,
            preferences(false, u8::from(VerticalScrollSensitivity::DEFAULT)),
        );
        assert!(!disabled.try_hook_scroll(ScrollDelta::wheel_ticks(0.0, 1.0)));

        let (input, _commands, _controls) = standalone_input(
            1,
            preferences(true, u8::from(VerticalScrollSensitivity::DEFAULT)),
        );
        assert!(!input.try_hook_scroll(ScrollDelta::pixels(0.0, 1.0)));
        assert!(input.try_hook_scroll(ScrollDelta::wheel_ticks(0.0, 1.0)));
        assert!(!input.try_hook_scroll(ScrollDelta::wheel_ticks(0.0, 1.0)));
    }

    #[test]
    fn hook_scales_only_vertical_wheel_distance_and_selects_direct_output() {
        let (input, receiver, _controls) = standalone_input(2, preferences(false, 7));
        assert!(!input.try_hook_scroll(ScrollDelta::wheel_ticks(2.0, 0.0)));
        assert!(input.try_hook_scroll(ScrollDelta::wheel_ticks(2.0, 2.0)));

        let queued = queued_input(&receiver);
        assert_eq!(queued.impulse, WheelDelta { x: 2.0, y: 1.0 });
        assert!(matches!(queued.output, ScrollOutputMode::Direct));
    }

    #[test]
    fn hook_scales_vertical_distance_before_smoothing() {
        let (input, receiver, _controls) = standalone_input(1, preferences(true, 7));
        assert!(input.try_hook_scroll(ScrollDelta::wheel_ticks(2.0, 2.0)));

        let queued = queued_input(&receiver);
        assert_eq!(queued.impulse, WheelDelta { x: 2.0, y: 1.0 });
        assert!(matches!(queued.output, ScrollOutputMode::Smooth { .. }));
    }

    #[test]
    fn queued_ticks_carry_the_sensitivity_already_applied() {
        let (input, receiver, _controls) = standalone_input(2, preferences(true, 28));
        assert!(input.try_hook_scroll(ScrollDelta::wheel_ticks(0.0, 1.0)));
        let hook = queued_input(&receiver);
        assert_eq!(hook.impulse, WheelDelta { x: 0.0, y: 2.0 });
        assert_eq!(hook.distance_scale, WheelDelta { x: 1.0, y: 2.0 });

        let session = HidppSessionId::with_epoch("mouse-a", 7);
        assert_eq!(
            input.try_hidpp_scroll(&session, ScrollDelta::wheel_ticks(3.0, 0.0), 3.0),
            Ok(())
        );
        let hidpp = queued_input(&receiver);
        assert_eq!(hidpp.impulse, WheelDelta { x: 3.0, y: 0.0 });
        assert_eq!(hidpp.distance_scale, WheelDelta { x: 3.0, y: 3.0 });

        assert_eq!(
            input.try_hidpp_wheel_scroll(&session, ScrollDelta::wheel_ticks(0.0, 1.0), None),
            Ok(())
        );
        let main_wheel = queued_input(&receiver);
        assert_eq!(main_wheel.impulse, WheelDelta { x: 0.0, y: 2.0 });
        assert_eq!(main_wheel.distance_scale, WheelDelta { x: 1.0, y: 2.0 });
    }

    #[test]
    fn hidpp_smoothing_does_not_apply_main_wheel_sensitivity() {
        let (input, receiver, _controls) = standalone_input(1, preferences(true, 7));
        let session = HidppSessionId::with_epoch("mouse-a", 7);
        assert_eq!(
            input.try_hidpp_scroll(&session, ScrollDelta::wheel_ticks(0.0, 2.0), 1.0),
            Ok(())
        );

        let queued = queued_input(&receiver);
        assert_eq!(queued.impulse, WheelDelta { x: 0.0, y: 2.0 });
        assert!(matches!(queued.output, ScrollOutputMode::Smooth { .. }));
    }

    #[test]
    fn hidpp_without_smoothing_phases_only_horizontal_ticks() {
        let (input, receiver, _controls) = standalone_input(3, preferences(false, 14));
        let session = HidppSessionId::with_epoch("mouse-a", 7);
        assert_eq!(
            input.try_hidpp_scroll(&session, ScrollDelta::wheel_ticks(2.0, 0.0), 1.0),
            Ok(())
        );
        assert_eq!(
            input.try_hidpp_scroll(&session, ScrollDelta::wheel_ticks(0.0, 2.0), 1.0),
            Err(ScrollDelta::wheel_ticks(0.0, 2.0)),
            "a vertical tick keeps the caller's direct, unphased wheel output"
        );
        assert_eq!(
            input.try_hidpp_scroll(&session, ScrollDelta::wheel_ticks(2.0, 1.0), 1.0),
            Err(ScrollDelta::wheel_ticks(2.0, 1.0)),
            "a mixed tick is not a horizontal wheel"
        );

        let queued = queued_input(&receiver);
        assert_eq!(queued.impulse, WheelDelta { x: 2.0, y: 0.0 });
        assert!(matches!(queued.output, ScrollOutputMode::Phased { .. }));
    }

    /// The device's own switch diverted the wheel to ease it, so its input
    /// eases and takes the main-wheel sensitivity under either app-wide
    /// smoothing setting, at submission and after a toggle while queued.
    #[test]
    fn a_diverted_main_wheel_is_eased_and_scaled_whatever_the_app_setting() {
        for smoothing in [false, true] {
            let (input, receiver, _controls) = standalone_input(1, preferences(smoothing, 7));
            let session = HidppSessionId::with_epoch("mouse-a", 7);
            assert_eq!(
                input.try_hidpp_wheel_scroll(&session, ScrollDelta::wheel_ticks(0.0, 2.0), None),
                Ok(())
            );
            let queued = queued_input(&receiver);
            assert_eq!(queued.impulse, WheelDelta { x: 0.0, y: 1.0 });
            for dequeued_under in [false, true] {
                assert!(
                    matches!(
                        queued.output_under(dequeued_under),
                        ScrollOutputMode::Eased { .. }
                    ),
                    "queued with smoothing {smoothing}, dequeued with {dequeued_under}"
                );
            }
        }
    }

    /// A diverted main wheel's input carries its device's momentum settings
    /// to the worker, so each mouse glides by its own.
    #[test]
    fn a_diverted_main_wheel_carries_its_devices_momentum_settings() {
        let (input, receiver, _controls) = standalone_input(1, preferences(true, 14));
        let session = HidppSessionId::with_epoch("mouse-a", 7);
        let on = openlogi_core::config::MomentumScrolling {
            enabled: true,
            ..Default::default()
        }
        .resolve();
        assert!(on.is_some(), "sanity: an enabled setting resolves");
        for momentum in [on, None] {
            input
                .try_hidpp_wheel_scroll(&session, ScrollDelta::wheel_ticks(0.0, 1.0), momentum)
                .expect("the main wheel's tick is queued");
            let queued = queued_input(&receiver);
            assert!(matches!(
                queued.output_under(true),
                ScrollOutputMode::Eased { momentum: carried, .. } if carried == momentum
            ));
        }
    }

    /// What the runtime cannot ease comes back as given; what it cannot
    /// queue comes back scaled (here by sensitivity alone, at step 1).
    #[test]
    fn a_diverted_main_wheel_hands_back_what_it_cannot_take() {
        let (input, receiver, _controls) = standalone_input(1, preferences(true, 7));
        let session = HidppSessionId::with_epoch("mouse-a", 7);
        let pixels = ScrollDelta::pixels(0.0, 1.0);
        assert_eq!(
            input.try_hidpp_wheel_scroll(&session, pixels, None),
            Err(pixels)
        );
        let zero = ScrollDelta::wheel_ticks(0.0, 0.0);
        assert_eq!(
            input.try_hidpp_wheel_scroll(&session, zero, None),
            Err(zero)
        );

        let tick = ScrollDelta::wheel_ticks(0.0, 2.0);
        let scaled = ScrollDelta::wheel_ticks(0.0, 1.0);
        assert_eq!(input.try_hidpp_wheel_scroll(&session, tick, None), Ok(()));
        assert_eq!(
            input.try_hidpp_wheel_scroll(&session, tick, None),
            Err(scaled),
            "a full queue hands back the scaled distance"
        );
        queued_input(&receiver);
        input.accepting.store(false, Ordering::Release);
        assert_eq!(
            input.try_hidpp_wheel_scroll(&session, tick, None),
            Err(scaled),
            "a stopped runtime hands back the scaled distance"
        );
    }

    /// A refused main-wheel tick comes back at the configured step only when
    /// it would have been eased: momentum scrolling steps the wheel crisply,
    /// without the step.
    #[test]
    fn a_refused_momentum_tick_is_handed_back_without_the_step() {
        let tuning = SmoothScrollTuning {
            step: SmoothScrollStep::try_new(3).expect("valid step"),
            ..neutral_tuning()
        };
        let preferences = Arc::new(ScrollPreferences::new(true, sensitivity(7), tuning));
        let (input, _receiver, _controls) = standalone_input(1, preferences);
        input.accepting.store(false, Ordering::Release);
        let session = HidppSessionId::with_epoch("mouse-a", 7);
        let tick = ScrollDelta::wheel_ticks(0.0, 2.0);
        let momentum = openlogi_core::config::MomentumScrolling {
            enabled: true,
            ..Default::default()
        }
        .resolve();
        assert_eq!(
            input.try_hidpp_wheel_scroll(&session, tick, momentum),
            Err(ScrollDelta::wheel_ticks(0.0, 1.0)),
            "sensitivity only"
        );
        assert_eq!(
            input.try_hidpp_wheel_scroll(&session, tick, None),
            Err(ScrollDelta::wheel_ticks(0.0, 3.0)),
            "sensitivity and step"
        );
    }

    #[test]
    fn the_worker_clock_never_runs_backwards() {
        let mut clock = MonotonicClock::default();
        let base = Instant::now();
        let later = base + Duration::from_millis(8);
        assert_eq!(clock.stamp(base), base);
        assert_eq!(clock.stamp(later), later);
        assert_eq!(
            clock.stamp(base + Duration::from_millis(3)),
            later,
            "a tick stamped before the last frame is taken at that frame"
        );
    }

    /// A refused thumb-wheel tick is handed back at the configured step when
    /// it would have been eased, and as given when it would have been a phased
    /// gesture, whose distance the step never touches.
    #[test]
    fn a_refused_thumb_wheel_tick_takes_the_step_only_when_it_would_ease() {
        let session = HidppSessionId::with_epoch("mouse-a", 7);
        let tick = ScrollDelta::wheel_ticks(2.0, 0.0);
        for (smoothing, handed_back) in [(true, ScrollDelta::wheel_ticks(6.0, 0.0)), (false, tick)]
        {
            let tuning = SmoothScrollTuning {
                step: SmoothScrollStep::try_new(3).expect("valid step"),
                ..neutral_tuning()
            };
            let preferences = Arc::new(ScrollPreferences::new(smoothing, sensitivity(14), tuning));
            let (input, receiver, _controls) = standalone_input(1, preferences);
            assert_eq!(input.try_hidpp_scroll(&session, tick, 1.0), Ok(()));
            assert_eq!(
                input.try_hidpp_scroll(&session, tick, 1.0),
                Err(handed_back),
                "a full queue, smoothing {smoothing}"
            );
            queued_input(&receiver);
            input.accepting.store(false, Ordering::Release);
            assert_eq!(
                input.try_hidpp_scroll(&session, tick, 1.0),
                Err(handed_back),
                "a stopped runtime, smoothing {smoothing}"
            );
        }
    }

    /// A refused tick is handed back at the configured step, so the caller's
    /// direct injection travels as far as the eased output of the same
    /// isolated tick.
    #[test]
    fn a_refused_main_wheel_tick_travels_as_far_as_an_eased_one() {
        let tuning = SmoothScrollTuning {
            step: SmoothScrollStep::try_new(3).expect("valid step"),
            ..neutral_tuning()
        };
        let preferences = || Arc::new(ScrollPreferences::new(true, sensitivity(7), tuning));
        let session = HidppSessionId::with_epoch("mouse-a", 7);
        let tick = ScrollDelta::wheel_ticks(0.0, 2.0);

        let (frames, eased_frames) = mpsc::channel();
        let mut runtime = ScrollRuntime::spawn_with(
            preferences(),
            move |frame| {
                frames
                    .send(frame)
                    .expect("test frame receiver remains open");
            },
            |_| {},
        )
        .expect("spawn scroll worker");
        assert_eq!(
            runtime.input().try_hidpp_wheel_scroll(&session, tick, None),
            Ok(())
        );
        let mut eased = 0.0;
        while let Ok(frame) = eased_frames.recv_timeout(Duration::from_secs(1)) {
            eased += frame.delta.y;
            if matches!(
                frame.phase,
                openlogi_inject::SmoothScrollPhase::Ended
                    | openlogi_inject::SmoothScrollPhase::Cancelled
            ) {
                break;
            }
        }
        runtime.shutdown();

        let (input, receiver, _controls) = standalone_input(1, preferences());
        assert_eq!(input.try_hidpp_wheel_scroll(&session, tick, None), Ok(()));
        let Err(ScrollDelta::WheelTicks { x, y }) =
            input.try_hidpp_wheel_scroll(&session, tick, None)
        else {
            panic!("a full queue hands the tick back as wheel ticks");
        };
        queued_input(&receiver);
        assert!(x.abs() < f64::EPSILON);
        assert!((y - 3.0).abs() < 1e-9, "handed back {y}");
        assert!((eased - y).abs() < 1e-6, "eased {eased}, handed back {y}");
    }

    #[test]
    fn phased_horizontal_ticks_begin_and_end_through_the_worker() {
        let (frames, received) = mpsc::channel();
        let mut runtime = ScrollRuntime::spawn_with(
            preferences(false, 14),
            move |frame| {
                frames
                    .send(frame)
                    .expect("test frame receiver remains open");
            },
            |_| {},
        )
        .expect("spawn scroll worker");
        let input = runtime.input();
        let session = HidppSessionId::with_epoch("mouse-a", 1);
        assert_eq!(
            input.try_hidpp_scroll(&session, ScrollDelta::wheel_ticks(1.0, 0.0), 1.0),
            Ok(())
        );
        assert_eq!(
            input.try_hidpp_scroll(&session, ScrollDelta::wheel_ticks(1.0, 0.0), 1.0),
            Ok(())
        );

        let wait = PHASED_IDLE * 20;
        let first = received.recv_timeout(wait).expect("first tick");
        let second = received.recv_timeout(wait).expect("second tick");
        assert_eq!(first.phase, openlogi_inject::SmoothScrollPhase::Began);
        assert_eq!(second.phase, openlogi_inject::SmoothScrollPhase::Changed);
        assert_eq!(first.delta, WheelDelta { x: 1.0, y: 0.0 });

        let end = received.recv_timeout(wait).expect("idle end");
        assert_eq!(end.phase, openlogi_inject::SmoothScrollPhase::Ended);
        assert!(end.delta.is_zero());
        assert!(
            received.recv_timeout(PHASED_IDLE * 2).is_err(),
            "gesture ends once"
        );
        runtime.shutdown();
    }

    #[test]
    fn shutdown_cancels_an_open_phased_gesture() {
        let (frames, received) = mpsc::channel();
        let mut runtime = ScrollRuntime::spawn_with(
            preferences(false, 14),
            move |frame| {
                frames
                    .send(frame)
                    .expect("test frame receiver remains open");
            },
            |_| {},
        )
        .expect("spawn scroll worker");
        let session = HidppSessionId::with_epoch("mouse-a", 1);
        assert_eq!(
            runtime
                .input()
                .try_hidpp_scroll(&session, ScrollDelta::wheel_ticks(1.0, 0.0), 1.0),
            Ok(())
        );
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(1))
                .expect("gesture begins")
                .phase,
            openlogi_inject::SmoothScrollPhase::Began
        );

        runtime.shutdown();
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(1))
                .expect("shutdown terminates the gesture")
                .phase,
            openlogi_inject::SmoothScrollPhase::Cancelled
        );
    }

    #[test]
    fn toggling_smoothing_cancels_an_open_phased_gesture() {
        let preferences = preferences(false, 14);
        let (frames, received) = mpsc::channel();
        let mut runtime = ScrollRuntime::spawn_with(
            Arc::clone(&preferences),
            move |frame| {
                frames
                    .send(frame)
                    .expect("test frame receiver remains open");
            },
            |_| {},
        )
        .expect("spawn scroll worker");
        let input = runtime.input();
        let session = HidppSessionId::with_epoch("mouse-a", 1);
        assert_eq!(
            input.try_hidpp_scroll(&session, ScrollDelta::wheel_ticks(1.0, 0.0), 1.0),
            Ok(())
        );
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(1))
                .expect("gesture begins")
                .phase,
            openlogi_inject::SmoothScrollPhase::Began
        );

        preferences.publish(true, sensitivity(14), neutral_tuning());
        input.wake();
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(1))
                .expect("toggle terminates the gesture")
                .phase,
            openlogi_inject::SmoothScrollPhase::Cancelled
        );
        runtime.shutdown();
    }

    fn first_horizontal_tick_after_idle_toggle(initial_smoothing: bool) {
        let preferences = preferences(initial_smoothing, 14);
        let (input, commands, controls) = standalone_input(1, Arc::clone(&preferences));
        let generation = Arc::clone(&input.generation);
        let (idle, waiting) = mpsc::sync_channel(0);
        let (resume, resumed) = mpsc::sync_channel(0);
        let (frames, received) = mpsc::channel();
        let worker_preferences = Arc::clone(&preferences);
        let worker = thread::spawn(move || {
            let mut first_receive = true;
            run_worker(
                |deadline| {
                    if first_receive {
                        first_receive = false;
                        assert_eq!(deadline, None, "the worker starts idle");
                        idle.send(()).expect("test waits for the idle worker");
                        resumed.recv().expect("test releases the idle worker");
                    }
                    receive_command(&commands, deadline)
                },
                &controls,
                &generation,
                &worker_preferences,
                &mut |frame| {
                    frames
                        .send(frame)
                        .expect("test frame receiver remains open");
                },
                &mut |_| panic!("horizontal HID++ input must carry scroll phases"),
            );
        });

        waiting
            .recv_timeout(Duration::from_secs(1))
            .expect("worker reaches its idle receive before the setting changes");
        preferences.publish(!initial_smoothing, sensitivity(14), neutral_tuning());
        resume.send(()).expect("worker resumes its receive");
        let session = HidppSessionId::with_epoch("mouse-a", 1);
        assert_eq!(
            input.try_hidpp_scroll(&session, ScrollDelta::wheel_ticks(1.0, 0.0), 1.0),
            Ok(())
        );

        let mut output = Vec::new();
        while let Ok(frame) = received.recv_timeout(Duration::from_secs(1)) {
            let terminal = matches!(
                frame.phase,
                openlogi_inject::SmoothScrollPhase::Ended
                    | openlogi_inject::SmoothScrollPhase::Cancelled
            );
            output.push(frame);
            if terminal {
                break;
            }
        }
        drop(input);
        worker.join().expect("worker exits after input disconnects");

        assert_eq!(
            output.first().map(|frame| frame.phase),
            Some(openlogi_inject::SmoothScrollPhase::Began),
            "the first tick after a smoothing toggle must start a gesture"
        );
        assert_eq!(
            output.last().map(|frame| frame.phase),
            Some(openlogi_inject::SmoothScrollPhase::Ended),
            "the new gesture must finish without a stale toggle cancellation"
        );
        let distance = output
            .iter()
            .fold(WheelDelta::ZERO, |sum, frame| sum.plus(frame.delta));
        assert!(
            (distance.x - 1.0).abs() < 1.0e-12 && distance.y.abs() < 1.0e-12,
            "the first tick must retain its full distance: {distance:?}"
        );
    }

    #[test]
    fn idle_worker_keeps_first_tick_when_smoothing_is_enabled_without_wake() {
        first_horizontal_tick_after_idle_toggle(false);
    }

    #[test]
    fn idle_worker_keeps_first_tick_when_smoothing_is_disabled_without_wake() {
        first_horizontal_tick_after_idle_toggle(true);
    }

    fn horizontal_tick_queued_before_a_smoothing_toggle(initial_smoothing: bool) {
        let preferences = preferences(initial_smoothing, 14);
        let (input, commands, controls) = standalone_input(1, Arc::clone(&preferences));
        let generation = Arc::clone(&input.generation);
        let session = HidppSessionId::with_epoch("mouse-a", 1);
        assert_eq!(
            input.try_hidpp_scroll(&session, ScrollDelta::wheel_ticks(1.0, 0.0), 1.0),
            Ok(())
        );
        preferences.publish(!initial_smoothing, sensitivity(14), neutral_tuning());

        let (frames, received) = mpsc::channel();
        let worker_preferences = Arc::clone(&preferences);
        let worker = thread::spawn(move || {
            run_worker(
                |deadline| receive_command(&commands, deadline),
                &controls,
                &generation,
                &worker_preferences,
                &mut |frame| {
                    frames
                        .send(frame)
                        .expect("test frame receiver remains open");
                },
                &mut |_| panic!("a horizontal HID++ tick must keep its scroll phases"),
            );
        });

        let mut output = Vec::new();
        while let Ok(frame) = received.recv_timeout(Duration::from_secs(1)) {
            let terminal = matches!(
                frame.phase,
                openlogi_inject::SmoothScrollPhase::Ended
                    | openlogi_inject::SmoothScrollPhase::Cancelled
            );
            output.push(frame);
            if terminal {
                break;
            }
        }
        drop(input);
        worker.join().expect("worker exits after input disconnects");

        assert_eq!(
            output.first().map(|frame| frame.phase),
            Some(openlogi_inject::SmoothScrollPhase::Began),
            "a tick queued under the old setting must start a gesture"
        );
        assert_eq!(
            output.last().map(|frame| frame.phase),
            Some(openlogi_inject::SmoothScrollPhase::Ended),
            "the gesture must finish rather than be dropped or cancelled"
        );
        let distance = output
            .iter()
            .fold(WheelDelta::ZERO, |sum, frame| sum.plus(frame.delta));
        assert!(
            (distance.x - 1.0).abs() < 1.0e-12 && distance.y.abs() < 1.0e-12,
            "the tick must keep its full distance: {distance:?}"
        );
    }

    #[test]
    fn horizontal_tick_queued_before_smoothing_is_disabled_becomes_a_phased_gesture() {
        horizontal_tick_queued_before_a_smoothing_toggle(true);
    }

    #[test]
    fn horizontal_tick_queued_before_smoothing_is_enabled_is_smoothed() {
        horizontal_tick_queued_before_a_smoothing_toggle(false);
    }

    #[test]
    fn stale_input_is_reclassified_as_if_submitted_now() {
        let at = Instant::now();
        let hidpp =
            ScrollSource::Hidpp(HidppSessionId::with_epoch("mouse-a", 1), HidppWheel::Thumb);
        let hook = ScrollSource::current_hook();
        let input = |source: &ScrollSource, x, y, output| ScrollInput {
            generation: 0,
            source: source.clone(),
            impulse: WheelDelta { x, y },
            distance_scale: WheelDelta { x: 1.0, y: 1.0 },
            output,
        };

        // Queued with smoothing on, dequeued with it off.
        assert!(matches!(
            input(&hidpp, 1.0, 0.0, ScrollOutputMode::Smooth { at }).output_under(false),
            ScrollOutputMode::Phased { at: kept } if kept == at
        ));
        assert!(matches!(
            input(&hidpp, 0.0, 1.0, ScrollOutputMode::Smooth { at }).output_under(false),
            ScrollOutputMode::Direct
        ));
        assert!(matches!(
            input(&hook, 0.0, 1.0, ScrollOutputMode::Smooth { at }).output_under(false),
            ScrollOutputMode::Direct
        ));
        // Queued with smoothing off, dequeued with it on.
        assert!(matches!(
            input(&hidpp, 1.0, 0.0, ScrollOutputMode::Phased { at }).output_under(true),
            ScrollOutputMode::Smooth { at: kept } if kept == at
        ));
        assert!(matches!(
            input(&hook, 0.0, 1.0, ScrollOutputMode::Direct).output_under(true),
            ScrollOutputMode::Direct
        ));
        // Input that still fits the setting is unchanged.
        assert!(matches!(
            input(&hidpp, 1.0, 0.0, ScrollOutputMode::Phased { at }).output_under(false),
            ScrollOutputMode::Phased { at: kept } if kept == at
        ));
        assert!(matches!(
            input(&hidpp, 0.0, 1.0, ScrollOutputMode::Smooth { at }).output_under(true),
            ScrollOutputMode::Smooth { at: kept } if kept == at
        ));
        assert!(matches!(
            input(&hook, 0.0, 1.0, ScrollOutputMode::Smooth { at }).output_under(true),
            ScrollOutputMode::Smooth { at: kept } if kept == at
        ));
        assert!(matches!(
            input(&hook, 0.0, 1.0, ScrollOutputMode::Direct).output_under(false),
            ScrollOutputMode::Direct
        ));
    }

    #[test]
    fn unphased_ticks_queued_before_smoothing_is_disabled_are_emitted_directly() {
        let preferences = preferences(true, 14);
        let (input, commands, controls) = standalone_input(2, Arc::clone(&preferences));
        let generation = Arc::clone(&input.generation);
        let session = HidppSessionId::with_epoch("mouse-a", 1);
        assert!(input.try_hook_scroll(ScrollDelta::wheel_ticks(0.0, 1.0)));
        assert_eq!(
            input.try_hidpp_scroll(&session, ScrollDelta::wheel_ticks(0.0, 2.0), 1.0),
            Ok(())
        );
        preferences.publish(false, sensitivity(14), neutral_tuning());
        drop(input);

        let mut frames = Vec::new();
        let mut direct = Vec::new();
        run_worker(
            |deadline| receive_command(&commands, deadline),
            &controls,
            &generation,
            &preferences,
            &mut |frame| frames.push(frame),
            &mut |delta| direct.push(delta),
        );

        assert!(
            frames.is_empty(),
            "no gesture for unphased output: {frames:?}"
        );
        assert_eq!(
            direct,
            [WheelDelta { x: 0.0, y: 1.0 }, WheelDelta { x: 0.0, y: 2.0 }],
            "hook and vertical HID++ ticks keep their distance as direct output"
        );
    }

    #[test]
    fn live_preferences_change_hook_admission_and_output_mode() {
        let preferences = preferences(false, u8::from(VerticalScrollSensitivity::DEFAULT));
        let (input, receiver, _controls) = standalone_input(2, Arc::clone(&preferences));
        assert!(!input.try_hook_scroll(ScrollDelta::wheel_ticks(0.0, 1.0)));

        preferences.publish(false, sensitivity(7), neutral_tuning());
        assert!(input.try_hook_scroll(ScrollDelta::wheel_ticks(0.0, 2.0)));
        assert!(matches!(
            queued_input(&receiver).output,
            ScrollOutputMode::Direct
        ));

        preferences.publish(true, sensitivity(28), neutral_tuning());
        assert!(input.try_hook_scroll(ScrollDelta::wheel_ticks(0.0, 1.0)));
        let queued = queued_input(&receiver);
        assert_eq!(queued.impulse, WheelDelta { x: 0.0, y: 2.0 });
        assert!(matches!(queued.output, ScrollOutputMode::Smooth { .. }));
    }

    /// The thumb wheel and the diverted main wheel of one session are
    /// separate sources, so one's momentum, easing and wheel rate never
    /// reach the other's motion — whichever axis the thumb wheel scrolls —
    /// and both belong to the session its cancellation ends.
    #[test]
    fn the_main_and_thumb_wheels_are_separate_sources_of_one_session() {
        let (input, commands, _controls) = standalone_input(3, preferences(true, 14));
        let session = HidppSessionId::with_epoch("mouse-a", 7);
        for thumb_tick in [
            ScrollDelta::wheel_ticks(1.0, 0.0),
            ScrollDelta::wheel_ticks(0.0, 1.0),
        ] {
            assert_eq!(input.try_hidpp_scroll(&session, thumb_tick, 1.0), Ok(()));
        }
        input
            .try_hidpp_wheel_scroll(&session, ScrollDelta::wheel_ticks(0.0, 1.0), None)
            .expect("the main wheel's tick is queued");
        let source = |command| match command {
            Ok(ScrollCommand::Input(input)) => input.source,
            _ => panic!("expected queued input"),
        };
        let thumb = source(commands.recv());
        let thumb_vertical = source(commands.recv());
        let main = source(commands.recv());
        assert_eq!(thumb, thumb_vertical);
        assert_ne!(thumb, main);
        assert!(thumb.in_session(&session) && main.in_session(&session));
    }

    #[test]
    fn hidpp_cancellation_targets_its_session() {
        let (input, commands, _controls) = standalone_input(1, preferences(true, 14));
        let session = HidppSessionId::with_epoch("mouse-a", 7);
        input.cancel_hidpp_session(&session);

        let ScrollCommand::CancelSession(cancelled) = commands.recv().expect("queued cancellation")
        else {
            panic!("expected HID++ session cancellation");
        };
        assert_eq!(cancelled, session);
        assert_eq!(input.generation.load(Ordering::Acquire), 0);
    }

    #[test]
    fn cancellation_overtakes_a_full_queue_without_discarding_another_source() {
        let preferences = preferences(true, 14);
        let (input, commands, controls) = standalone_input(2, Arc::clone(&preferences));
        let cancelled = HidppSessionId::with_epoch("mouse-a", 7);
        let survivor = HidppSessionId::with_epoch("mouse-b", 3);
        assert_eq!(
            input.try_hidpp_scroll(&cancelled, ScrollDelta::wheel_ticks(1.0, 0.0), 1.0),
            Ok(())
        );
        assert_eq!(
            input.try_hidpp_scroll(&survivor, ScrollDelta::wheel_ticks(0.0, 1.0), 1.0),
            Ok(())
        );

        input.cancel_hidpp_session(&cancelled);
        assert_eq!(
            input.generation.load(Ordering::Acquire),
            0,
            "source-local cancellation must not invalidate unrelated accepted input"
        );

        let generation = Arc::clone(&input.generation);
        let (emitted, frames) = mpsc::channel();
        let worker = thread::spawn(move || {
            run_worker(
                |deadline| receive_command(&commands, deadline),
                &controls,
                &generation,
                &preferences,
                &mut |frame| {
                    emitted.send(frame).expect("frame receiver remains open");
                },
                &mut |_| {},
            );
        });

        let mut output = Vec::new();
        loop {
            let frame = frames
                .recv_timeout(Duration::from_secs(1))
                .expect("surviving source completes");
            output.push(frame);
            if frame.phase == openlogi_inject::SmoothScrollPhase::Ended {
                break;
            }
        }

        let (done, wait) = mpsc::sync_channel(0);
        input
            .controls
            .send(ScrollControl::Shutdown(ShutdownRequest { done }))
            .expect("worker control channel remains open");
        input.wake();
        wait.recv_timeout(Duration::from_secs(1))
            .expect("worker acknowledges shutdown");
        worker.join().expect("worker exits cleanly");

        let total = output
            .iter()
            .fold(WheelDelta::ZERO, |sum, frame| sum.plus(frame.delta));
        assert!(total.x.abs() < f64::EPSILON, "cancelled source emitted");
        assert!((total.y - 1.0).abs() < f64::EPSILON);
        assert!(
            output
                .iter()
                .all(|frame| frame.phase != openlogi_inject::SmoothScrollPhase::Cancelled)
        );
    }

    #[test]
    fn generation_transition_retires_overflow_tombstone_without_reviving_late_input() {
        let cancelled = HidppSessionId::with_epoch("mouse-a", 7);
        let successor = HidppSessionId::with_epoch("mouse-a", 8);
        let input = |session: &HidppSessionId, generation| ScrollInput {
            generation,
            source: ScrollSource::Hidpp(session.clone(), HidppWheel::Thumb),
            impulse: WheelDelta { x: 0.0, y: 1.0 },
            distance_scale: WheelDelta::UNIT,
            output: ScrollOutputMode::Direct,
        };
        let mut cancellations = OverflowCancellations::new(0);
        cancellations.cancel(&cancelled, 0);
        assert!(!cancellations.accepts(&input(&cancelled, 0)));
        assert!(cancellations.accepts(&input(&successor, 0)));
        assert!(
            !cancellations.accepts(&input(&cancelled, 0)),
            "a newer session must not resurrect late accepted input from its predecessor"
        );

        cancellations.cancel(&successor, 0);
        assert_eq!(
            cancellations.sessions.len(),
            1,
            "new session epochs replace rather than accumulate tombstones"
        );

        assert!(cancellations.advance_to(1));
        assert!(cancellations.sessions.is_empty());
        assert!(!cancellations.accepts(&input(&successor, 0)));
        assert!(cancellations.accepts(&input(&successor, 1)));

        assert!(!cancellations.cancel(&successor, 0));
        assert!(
            cancellations.accepts(&input(&successor, 1)),
            "a delayed old-generation control must not recreate its tombstone"
        );
    }

    #[test]
    fn stale_overflow_control_does_not_cancel_current_generation_motion() {
        let preferences = preferences(true, 14);
        let (commands, command_rx) = mpsc::sync_channel(2);
        let (controls, control_rx) = mpsc::channel();
        let generation = Arc::new(AtomicU64::new(1));
        let session = HidppSessionId::with_epoch("mouse-a", 7);
        let (emitted, frames) = mpsc::channel();
        let worker_generation = Arc::clone(&generation);
        let worker = thread::spawn(move || {
            run_worker(
                |deadline| receive_command(&command_rx, deadline),
                &control_rx,
                &worker_generation,
                &preferences,
                &mut |frame| emitted.send(frame).expect("frame receiver remains open"),
                &mut |_| {},
            );
        });

        commands
            .send(ScrollCommand::Input(ScrollInput {
                generation: 1,
                source: ScrollSource::Hidpp(session.clone(), HidppWheel::Thumb),
                impulse: WheelDelta { x: 0.0, y: 1.0 },
                distance_scale: WheelDelta::UNIT,
                output: ScrollOutputMode::Smooth { at: Instant::now() },
            }))
            .expect("worker command channel remains open");
        assert_eq!(
            frames
                .recv_timeout(Duration::from_secs(1))
                .expect("current-generation motion begins")
                .phase,
            openlogi_inject::SmoothScrollPhase::Began
        );

        controls
            .send(ScrollControl::CancelOverflowSession {
                session,
                generation: 0,
            })
            .expect("worker control channel remains open");
        commands
            .send(ScrollCommand::Wake)
            .expect("wake reaches the worker");

        let terminal = loop {
            let phase = frames
                .recv_timeout(Duration::from_secs(1))
                .expect("current-generation motion reaches a terminal phase")
                .phase;
            if matches!(
                phase,
                openlogi_inject::SmoothScrollPhase::Ended
                    | openlogi_inject::SmoothScrollPhase::Cancelled
            ) {
                break phase;
            }
        };
        assert_eq!(
            terminal,
            openlogi_inject::SmoothScrollPhase::Ended,
            "a stale control must not cancel current-generation engine state"
        );

        drop(commands);
        drop(controls);
        worker.join().expect("worker exits cleanly");
    }

    #[test]
    fn overflow_control_from_an_unobserved_generation_still_cancels_its_session() {
        let cancelled = HidppSessionId::with_epoch("mouse-a", 7);
        let survivor = HidppSessionId::with_epoch("mouse-b", 3);
        let direct = |session: &HidppSessionId, generation, y| {
            Ok(ScrollCommand::Input(ScrollInput {
                generation,
                source: ScrollSource::Hidpp(session.clone(), HidppWheel::Thumb),
                impulse: WheelDelta { x: 0.0, y },
                distance_scale: WheelDelta { x: 1.0, y: 1.0 },
                output: ScrollOutputMode::Direct,
            }))
        };
        let mut script = [
            direct(&survivor, 0, 1.0),
            direct(&cancelled, 1, 2.0),
            direct(&survivor, 1, 3.0),
        ]
        .into_iter();
        let (controls, control_rx) = mpsc::channel();
        let generation = AtomicU64::new(0);
        let mut emitted = Vec::new();

        run_worker(
            |_| {
                script
                    .next()
                    .unwrap_or(Err(mpsc::RecvTimeoutError::Disconnected))
            },
            &control_rx,
            &generation,
            &preferences(false, 14),
            &mut |_| {},
            &mut |delta| {
                if emitted.is_empty() {
                    // While the worker is still inside a generation-0 output
                    // callback, hooks are cancelled and new-generation input
                    // from `cancelled` saturates the queue.
                    generation.fetch_add(1, Ordering::AcqRel);
                    controls
                        .send(ScrollControl::CancelOverflowSession {
                            session: cancelled.clone(),
                            generation: 1,
                        })
                        .expect("worker control channel remains open");
                }
                emitted.push(delta);
            },
        );

        assert_eq!(
            emitted,
            [WheelDelta { x: 0.0, y: 1.0 }, WheelDelta { x: 0.0, y: 3.0 }],
            "the cancelled session must not emit, and other sources must"
        );
    }

    #[test]
    fn worker_rates_a_tick_by_the_sensitivity_it_was_queued_with() {
        // A thumb-wheel tick scaled by sensitivity 100 (100/14) before it was
        // queued is still one notch of wheel rate, so with acceleration at its
        // maximum it must gain nothing. (A HID++ source keeps the configured
        // gain on every platform; macOS forces OS-hook input to gain 1.)
        let scale = 100.0 / 14.0;
        let preferences = Arc::new(ScrollPreferences::new(
            true,
            sensitivity(14),
            SmoothScrollTuning {
                acceleration: SmoothScrollAcceleration::MAX,
                ..neutral_tuning()
            },
        ));
        let (commands, command_rx) = mpsc::sync_channel(1);
        let (controls, control_rx) = mpsc::channel();
        let generation = Arc::new(AtomicU64::new(1));
        let (emitted, frames) = mpsc::channel();
        let worker_generation = Arc::clone(&generation);
        let worker = thread::spawn(move || {
            run_worker(
                |deadline| receive_command(&command_rx, deadline),
                &control_rx,
                &worker_generation,
                &preferences,
                &mut |frame| emitted.send(frame).expect("frame receiver remains open"),
                &mut |_| {},
            );
        });

        commands
            .send(ScrollCommand::Input(ScrollInput {
                generation: 1,
                source: ScrollSource::Hidpp(
                    HidppSessionId::with_epoch("mouse-a", 7),
                    HidppWheel::Thumb,
                ),
                impulse: WheelDelta { x: scale, y: 0.0 },
                distance_scale: WheelDelta { x: scale, y: scale },
                output: ScrollOutputMode::Smooth { at: Instant::now() },
            }))
            .expect("worker command channel remains open");
        let mut travelled = 0.0;
        loop {
            let frame = frames
                .recv_timeout(Duration::from_secs(1))
                .expect("the tick's motion reaches its end");
            travelled += frame.delta.x;
            if frame.phase == openlogi_inject::SmoothScrollPhase::Ended {
                break;
            }
        }
        assert!(
            (travelled - scale).abs() < 1.0e-9,
            "travelled {travelled}, expected {scale}"
        );

        drop(commands);
        drop(controls);
        worker.join().expect("worker exits cleanly");
    }

    #[test]
    fn idle_worker_shutdown_wakes_after_publishing_its_request() {
        let mut runtime = ScrollRuntime::spawn_with(preferences(false, 14), |_| {}, |_| {})
            .expect("spawn scroll worker");
        assert!(runtime.shutdown_with_timeout(Duration::from_millis(100)));
    }

    #[test]
    fn direct_scaled_output_is_emitted_by_the_worker() {
        let (outputs, received) = mpsc::channel();
        let smooth_outputs = outputs.clone();
        let mut runtime = ScrollRuntime::spawn_with(
            preferences(false, 7),
            move |frame| {
                smooth_outputs
                    .send(Err(frame))
                    .expect("test output receiver remains open");
            },
            move |delta| {
                outputs
                    .send(Ok(delta))
                    .expect("test output receiver remains open");
            },
        )
        .expect("spawn scroll worker");
        assert!(
            runtime
                .input()
                .try_hook_scroll(ScrollDelta::wheel_ticks(3.0, 2.0))
        );

        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(1))
                .expect("direct worker output")
                .expect("output must be direct"),
            WheelDelta { x: 3.0, y: 1.0 }
        );
        runtime.shutdown();
    }

    #[test]
    fn generation_invalidation_cancels_started_output_out_of_band() {
        let (frames, received) = mpsc::channel();
        let mut runtime = ScrollRuntime::spawn_with(
            preferences(true, 14),
            move |frame| {
                frames
                    .send(frame)
                    .expect("test frame receiver remains open");
            },
            |_| {},
        )
        .expect("spawn scroll worker");
        let input = runtime.input();
        assert!(input.try_hook_scroll(ScrollDelta::wheel_ticks(0.0, 1.0)));
        assert_eq!(
            received
                .recv_timeout(Duration::from_secs(1))
                .expect("first animation frame")
                .phase,
            openlogi_inject::SmoothScrollPhase::Began
        );

        input.cancel_hooks();
        loop {
            let phase = received
                .recv_timeout(Duration::from_secs(1))
                .expect("cancellation frame")
                .phase;
            if phase == openlogi_inject::SmoothScrollPhase::Cancelled {
                break;
            }
            assert_eq!(phase, openlogi_inject::SmoothScrollPhase::Changed);
        }
        runtime.shutdown();
    }
}
