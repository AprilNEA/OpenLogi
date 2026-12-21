//! Testable state and timing for the macOS HID tap safety watchdogs.

use std::panic::Location;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::Thread;
use std::time::{Duration, Instant};

use tracing::error;

pub(super) const CALLBACK_STUCK_BUDGET: Duration = Duration::from_millis(200);
/// How often the callback watchdog polls while input is active.
pub(super) const CALLBACK_POLL_INTERVAL: Duration = Duration::from_millis(20);
/// How long the callback watchdog stays warm after the last callback before
/// parking at zero wakeups until the next callback entry unparks it.
pub(super) const CALLBACK_IDLE_PARK_AFTER: Duration = Duration::from_millis(250);
/// The callback watchdog's [`OBSERVATION_GAP`]: the most stall one poll may
/// charge for a gap that spanned a kernel sleep or wake. The freeze that
/// leaves the lifecycle watchdog unscheduled leaves this thread unscheduled
/// too, and a callback that was entered when it began is not stuck for having
/// been frozen with the rest of the process. Every other gap is charged in
/// full; [`CallbackWatchdog`] documents which epoch read a gap is judged by.
pub(super) const CALLBACK_OBSERVATION_GAP: Duration = CALLBACK_POLL_INTERVAL.saturating_mul(5);
pub(super) const TAP_SHUTDOWN_BUDGET: Duration = Duration::from_millis(1_500);
/// How long the tap thread may stay inside one between-slice capability probe
/// before the watchdog treats it as wedged.
///
/// [`TapPhase::Probing`] time is not the freeze hazard [`TAP_SHUTDOWN_BUDGET`]
/// guards: the thread is inside CoreGraphics/TCC calls that are slow rather
/// than stuck, and an active tap whose thread is not servicing its run loop is
/// already bounded by CoreGraphics' own tap timeout, which disables the tap and
/// lets events through. Only a probe that never returns is hazardous, so this
/// budget is generous enough to clear the seconds WindowServer can go without
/// answering around a sleep transition (#952) and still bounded.
pub(super) const TAP_PROBE_BUDGET: Duration = Duration::from_secs(10);
/// How often the lifecycle watchdog evaluates.
pub(super) const LIFECYCLE_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// The most stall one evaluation may charge for a gap that spanned a kernel
/// sleep or wake ([`PowerEpoch`]). Around such a transition the watchdog
/// thread has fired 1.0 s and 4.8 s past its budget (#952), which a thread
/// evaluating every poll cannot do: it was not running, and neither was the
/// tap thread it judges, so the excess is no evidence against it. A gap with
/// no transition in it is charged in full — a watchdog merely delayed by
/// scheduling still catches a wedged tap on schedule — and the cap still
/// charges every discounted gap, so repeated sleep cycles cannot hide a
/// wedged tap thread indefinitely.
pub(super) const OBSERVATION_GAP: Duration = LIFECYCLE_POLL_INTERVAL.saturating_mul(5);
/// How many re-arms the hook grants inside [`REARM_WINDOW`] before it gives
/// the tap up.
pub(super) const REARM_LIMIT: u32 = 10;
/// The rolling window [`REARM_LIMIT`] applies to. Re-arming happens at most
/// once per run-loop slice, so a spent budget means the OS has been disabling
/// the tap for seconds on end.
pub(super) const REARM_WINDOW: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub(super) enum TapPhase {
    /// The tap thread has not begun CoreGraphics tap creation, so no tap can exist.
    Starting,
    /// The tap thread is creating or activating a tap that may already exist.
    Arming,
    Armed,
    /// The tap is live and its thread is between run-loop slices, inside the
    /// CoreGraphics and TCC calls that re-check the Accessibility grant and
    /// re-arm the tap. Those are WindowServer round trips, not the tap's own
    /// event servicing, so they are budgeted by [`TAP_PROBE_BUDGET`].
    Probing,
    TapStopped,
    ThreadExited,
}

impl TapPhase {
    /// The phase `byte` encodes, or `None` for a byte no phase encodes. Every
    /// byte has its own arm, so no byte falls through to a phase it does not
    /// encode.
    const fn decode(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Starting),
            1 => Some(Self::Arming),
            2 => Some(Self::Armed),
            3 => Some(Self::Probing),
            4 => Some(Self::TapStopped),
            5 => Some(Self::ThreadExited),
            6..=u8::MAX => None,
        }
    }

    /// Whether a HID tap may be installed while the tap thread is judged by
    /// its progress mark: creating or activating the tap, servicing it, or
    /// probing between slices.
    const fn judged_by_progress(self) -> bool {
        matches!(self, Self::Arming | Self::Armed | Self::Probing)
    }
}

/// A step the hook publishes in the tap lifecycle. Each compare-and-swaps
/// from the phases it may follow ([`Self::edge`]), so a step out of order is
/// refused instead of overwriting the phase both watchdogs rely on.
///
/// The thread-exit edge is not one of these: only [`TapThreadExitGuard`]
/// publishes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Transition {
    /// The tap thread is about to enter CoreGraphics, which may install the
    /// HID tap before it returns.
    BeginArming,
    /// The tap is enabled: first after creation, then again after each probe.
    Arm,
    /// The run-loop slice returned, and the thread enters the between-slice
    /// capability probe.
    EnterProbing,
    /// The slice loop ended, on either side of a probe. Publishing `Armed`
    /// again gives the teardown the short budget — also after a revoked grant
    /// or a spent re-arm budget, which leave the loop in `Probing`.
    BeginTeardown,
    /// The tap was disabled and destroyed on its own thread.
    TapDestroyed,
    /// The tap thread was never spawned, so no tap can exist.
    SpawnFailed,
}

impl Transition {
    /// The phases this step may follow, and the phase it publishes.
    const fn edge(self) -> (&'static [TapPhase], TapPhase) {
        match self {
            Self::BeginArming => (&[TapPhase::Starting], TapPhase::Arming),
            Self::Arm => (&[TapPhase::Arming, TapPhase::Probing], TapPhase::Armed),
            Self::EnterProbing => (&[TapPhase::Armed], TapPhase::Probing),
            Self::BeginTeardown => (&[TapPhase::Armed, TapPhase::Probing], TapPhase::Armed),
            Self::TapDestroyed => (&[TapPhase::Armed], TapPhase::TapStopped),
            Self::SpawnFailed => (&[TapPhase::Starting], TapPhase::ThreadExited),
        }
    }
}

/// The phases the tap thread may exit from: every one but `ThreadExited`.
const THREAD_EXIT_FROM: &[TapPhase] = &[
    TapPhase::Starting,
    TapPhase::Arming,
    TapPhase::Armed,
    TapPhase::Probing,
    TapPhase::TapStopped,
];

/// What a refused step found in the phase cell: a phase the step may not
/// follow, or (`None`) a byte no phase encodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OutOfOrder {
    found: Option<TapPhase>,
}

/// High bit set while the tap callback is executing; the lower 63 bits hold
/// the most recent entry timestamp in monotonic milliseconds.
const CALLBACK_ACTIVE_BIT: u64 = 1 << 63;
const CALLBACK_TIMESTAMP_MASK: u64 = !CALLBACK_ACTIVE_BIT;

/// Whether the tap callback is idle or the monotonic millisecond when it entered,
/// plus the lock-free park/unpark handoff for the callback watchdog thread.
///
/// Zero means no callback has entered yet; [`WatchdogSignals::now_millis`]
/// reserves nonzero 63-bit values for entries. The high bit marks an active
/// callback and the lower 63 bits retain the latest entry timestamp after
/// `exit()`, so one atomic store publishes each whole state (no torn
/// flag/timestamp pair) while also letting the watchdog see recent fast
/// callbacks that completed between 20 ms polls.
///
/// While input is active `watchdog_parked` stays `false`, so `enter` performs
/// no syscall. Once the watchdog parks after [`CALLBACK_IDLE_PARK_AFTER`] of
/// silence, `SeqCst` ordering between `enter` (`state` store then
/// `watchdog_parked` load) and `enter_park_if_idle` (`watchdog_parked` store
/// then `state` load) guarantees no callback entry can miss a wake.
#[derive(Debug, Default)]
pub(super) struct CallbackActivity {
    state: AtomicU64,
    watchdog_parked: AtomicBool,
    watchdog: OnceLock<Thread>,
}

impl CallbackActivity {
    pub fn register_watchdog(&self, thread: Thread) {
        let _ = self.watchdog.set(thread);
    }

    pub fn enter(&self, entered_at_ms: u64) {
        debug_assert_ne!(entered_at_ms, 0);
        debug_assert_eq!(entered_at_ms & CALLBACK_ACTIVE_BIT, 0);
        self.state.store(
            CALLBACK_ACTIVE_BIT | (entered_at_ms & CALLBACK_TIMESTAMP_MASK),
            Ordering::SeqCst,
        );
        if self.watchdog_parked.load(Ordering::SeqCst) {
            self.wake_watchdog();
        }
    }

    pub fn exit(&self) {
        // Single writer (tap thread): clearing the active bit preserves the
        // latest entry timestamp without an RMW instruction.
        let latest = self.state.load(Ordering::Relaxed) & CALLBACK_TIMESTAMP_MASK;
        self.state.store(latest, Ordering::Release);
    }

    pub fn entered_at_ms(&self) -> Option<u64> {
        let raw = self.state.load(Ordering::Acquire);
        ((raw & CALLBACK_ACTIVE_BIT) != 0).then_some(raw & CALLBACK_TIMESTAMP_MASK)
    }

    /// Monotonic millisecond of the most recent callback entry, even after it
    /// has already exited, or `None` before the first callback runs.
    pub fn last_activity_ms(&self) -> Option<u64> {
        let ts = self.state.load(Ordering::Acquire) & CALLBACK_TIMESTAMP_MASK;
        (ts != 0).then_some(ts)
    }

    /// Arm the parked flag and verify no callback entered concurrently. Returns
    /// `true` when it is safe for the watchdog to `thread::park()`.
    pub fn enter_park_if_idle(&self) -> bool {
        self.watchdog_parked.store(true, Ordering::SeqCst);
        if (self.state.load(Ordering::SeqCst) & CALLBACK_ACTIVE_BIT) != 0 {
            self.watchdog_parked.store(false, Ordering::Release);
            return false;
        }
        true
    }

    pub fn leave_park(&self) {
        self.watchdog_parked.store(false, Ordering::Release);
    }

    pub fn wake_watchdog(&self) {
        if let Some(thread) = self.watchdog.get() {
            thread.unpark();
        }
    }
}

/// The tap thread's lifecycle, shared lock-free by the tap, stopper, and
/// watchdog threads: the one owner of the phase encoding and of every write
/// to it.
///
/// The phase moves only by [`Self::publish`] and the thread-exit guard, each
/// a compare-and-swap from the phases the step may follow: `Starting →
/// Arming → Armed ⇄ Probing → Armed → TapStopped → ThreadExited`, plus
/// `Starting → ThreadExited` when the thread was never spawned, and
/// `ThreadExited` from any phase when the thread returns early or unwinds.
/// That last edge is sound because the guard drops after every other
/// tap-thread local, the `CGEventTap` among them, whose `Drop` invalidates
/// the tap's Mach port: an exited thread has no tap left installed. A step
/// out of order is refused and logged, and the phase keeps its value.
///
/// Two latches sit beside the phase rather than inside it. Each has its own
/// single writer and neither moves the phase; packing them into the phase
/// byte would make every tap-thread step retry against another thread's
/// write, and no decision reads them together with it:
///
/// - The stop latch belongs to the stopper. It never implies that the active
///   HID tap was detached: while it is set, only `ThreadExited` completes the
///   lifecycle watch. `HookInner` exists only after the first
///   [`Transition::Arm`], so a stop lands in `Armed` or later. A stop in
///   `Starting` or `Arming` cannot happen, and would still be well defined:
///   the lifecycle watchdog ignores it until arming begins, then times it
///   like any other.
/// - The OS-disabled latch belongs to the tap callback. CoreGraphics runs the
///   callback only inside a run-loop slice, on the tap thread under `Armed`,
///   and the slice loop consumes the latch under `Probing` on the same
///   thread. No watchdog reads it.
#[derive(Debug)]
pub(super) struct WatchdogSignals {
    // `Instant` uses CLOCK_UPTIME_RAW on macOS: monotonic, and paused while
    // the system sleeps. The transition around sleep is not paused, and the
    // watchdog thread has been observed not running for seconds of it — which
    // is why the lifecycle watchdog discounts a gap in its own schedule that
    // spanned such a transition.
    origin: Instant,
    /// Written only by [`Self::advance`].
    phase: AtomicU8,
    stop_requested: AtomicBool,
    os_disabled: AtomicBool,
    tap_progress_at_ms: AtomicU64,
}

impl Default for WatchdogSignals {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
            phase: AtomicU8::new(TapPhase::Starting as u8),
            stop_requested: AtomicBool::new(false),
            os_disabled: AtomicBool::new(false),
            tap_progress_at_ms: AtomicU64::new(0),
        }
    }
}

impl WatchdogSignals {
    pub fn now(&self) -> Duration {
        self.origin.elapsed()
    }

    pub fn now_millis(&self) -> u64 {
        u64::try_from(self.now().as_millis())
            .unwrap_or(CALLBACK_TIMESTAMP_MASK - 1)
            .min(CALLBACK_TIMESTAMP_MASK - 1)
            .saturating_add(1)
    }

    pub fn phase(&self) -> TapPhase {
        // `advance` stores only bytes a phase encodes, so an unknown byte is
        // no lifecycle step, and it cannot prove that the HID tap was
        // destroyed. Treat it as hazardous so both watchdogs remain armed and
        // the lifecycle timeout can fail safe instead of panicking or disarming.
        TapPhase::decode(self.phase.load(Ordering::Acquire)).unwrap_or(TapPhase::Armed)
    }

    /// Take `transition`, or refuse it when the phase is not one it may
    /// follow: the phase keeps its value and the refusal is logged with the
    /// caller's location.
    #[track_caller]
    pub fn publish(&self, transition: Transition) {
        if let Err(OutOfOrder { found }) = self.try_publish(transition) {
            error!(
                ?transition,
                ?found,
                at = %Location::caller(),
                "tap lifecycle step out of order — refused, phase unchanged"
            );
        }
    }

    fn try_publish(&self, transition: Transition) -> Result<(), OutOfOrder> {
        let (from, to) = transition.edge();
        if to.judged_by_progress() {
            // The watchdog reads phase before progress. Publishing the phase
            // first could charge a completed probe against its old mark.
            self.mark_tap_progress();
        }
        self.advance(from, to)
    }

    /// The phase cell's one write: `to`, when the cell holds a phase in `from`.
    fn advance(&self, from: &[TapPhase], to: TapPhase) -> Result<(), OutOfOrder> {
        self.phase
            .try_update(Ordering::Release, Ordering::Acquire, |byte| {
                TapPhase::decode(byte)
                    .filter(|phase| from.contains(phase))
                    .map(|_| to as u8)
            })
            .map(|_| ())
            .map_err(|byte| OutOfOrder {
                found: TapPhase::decode(byte),
            })
    }

    pub fn request_stop(&self) {
        self.stop_requested.store(true, Ordering::Release);
    }

    pub fn stop_requested(&self) -> bool {
        self.stop_requested.load(Ordering::Acquire)
    }

    /// Latch that the OS disabled the tap, for the next slice to re-arm.
    pub fn note_os_disabled(&self) {
        self.os_disabled.store(true, Ordering::Release);
    }

    /// Whether the OS disabled the tap since the last call, which consumes it.
    pub fn take_os_disabled(&self) -> bool {
        self.os_disabled.swap(false, Ordering::AcqRel)
    }

    pub fn mark_tap_progress(&self) {
        self.tap_progress_at_ms
            .store(self.now_millis(), Ordering::Release);
    }

    pub fn tap_progress_at(&self) -> Duration {
        Duration::from_millis(
            self.tap_progress_at_ms
                .load(Ordering::Acquire)
                .saturating_sub(1),
        )
    }

    pub fn thread_exit_guard(self: &Arc<Self>) -> TapThreadExitGuard {
        TapThreadExitGuard(Arc::clone(self))
    }
}

/// Publishes `ThreadExited` when the tap thread ends, however it ends. The
/// thread declares it first, so it drops after every other local.
pub(super) struct TapThreadExitGuard(Arc<WatchdogSignals>);

impl Drop for TapThreadExitGuard {
    fn drop(&mut self) {
        if let Err(OutOfOrder { found }) = self.0.advance(THREAD_EXIT_FROM, TapPhase::ThreadExited)
        {
            error!(
                ?found,
                "tap thread exit out of order — refused, phase unchanged"
            );
        }
    }
}

/// The kernel's last sleep and wake instants — `kern.sleeptime` and
/// `kern.waketime`, as microseconds since the epoch — compared for equality
/// only. A change between two readings means the time between them contained
/// a system sleep or wake, the one kind of gap the watchdogs discount: both
/// late #952 exits on the reporting host straddled one (5 ms after
/// `System Wake`, and within the second of a DarkWake). `kern.waketime` moves
/// on every wake from sleep, dark or full, not on a DarkWake's promotion to a
/// full wake.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PowerEpoch {
    pub slept_us: i64,
    pub woke_us: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LifecycleObservation {
    pub phase: TapPhase,
    pub stop_requested: bool,
    pub tap_progress_at: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LifecycleExitReason {
    TapThreadStalled,
    StopTimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LifecycleDecision {
    Continue,
    Complete,
    Exit {
        reason: LifecycleExitReason,
        /// Stall the watchdog was awake to see; what the budget is judged on.
        watched: Duration,
        /// Uptime since the stall began. The excess over `watched` is time the
        /// watchdog itself was not running.
        stalled: Duration,
    },
}

#[derive(Debug, Default)]
pub(super) struct LifecycleWatchdog {
    stop_at: Option<Duration>,
    /// When the previous evaluation ran.
    last_evaluated: Option<Duration>,
    /// The power epoch read at spawn or on the latest gap exceeding [`OBSERVATION_GAP`].
    power: Option<PowerEpoch>,
    /// The stall being timed, if any.
    stall: Option<Stall>,
}

/// One stall under watch: what it would exit for, when it began, which budget
/// judges it, and how much of it the watchdog was awake to see.
#[derive(Clone, Copy, Debug)]
struct Stall {
    reason: LifecycleExitReason,
    started: Duration,
    /// A budget change is a new stall: a stop that waited out a slow probe
    /// under [`TAP_PROBE_BUDGET`] gets [`TAP_SHUTDOWN_BUDGET`] for the
    /// teardown that follows, instead of being exited the moment the probe
    /// returns because the probe alone outlasted the short budget.
    budget: Duration,
    watched: Duration,
    /// The longest the watchdog went between two looks at this stall, before
    /// any sleep discount. Far above [`LIFECYCLE_POLL_INTERVAL`] means the
    /// watchdog thread itself was not scheduled for that long.
    largest_gap: Duration,
}

/// The budget a stall observed in `phase` is judged by.
///
/// A thread that published `Probing` reached that store, so it is alive and
/// inside a named CoreGraphics/TCC call rather than wedged servicing the tap.
/// Judge it against the probe budget for either exit reason — a stop request
/// landing on a slow probe is the same situation.
const fn budget_for(phase: TapPhase) -> Duration {
    if matches!(phase, TapPhase::Probing) {
        TAP_PROBE_BUDGET
    } else {
        TAP_SHUTDOWN_BUDGET
    }
}

impl LifecycleWatchdog {
    /// A watchdog seeded with the kernel's power epoch at spawn, so normal
    /// polls within [`OBSERVATION_GAP`] need zero `sysctlbyname` calls.
    pub fn watching_since(power: PowerEpoch) -> Self {
        Self {
            power: Some(power),
            ..Self::default()
        }
    }

    pub fn evaluate(
        &mut self,
        now: Duration,
        observation: LifecycleObservation,
        read_power: impl FnOnce() -> PowerEpoch,
    ) -> LifecycleDecision {
        // The whole gap counts, unless it exceeded `OBSERVATION_GAP` and a
        // kernel sleep or wake fell inside it: then the process was frozen for
        // an unknown part of it, and at most `OBSERVATION_GAP` is charged.
        // Gaps at or below `OBSERVATION_GAP` are unchanged by capping, so
        // ordinary 100 ms polls skip `read_power` (two sysctl calls each).
        let gap = self
            .last_evaluated
            .map_or(Duration::ZERO, |last| now.saturating_sub(last));
        let credit = if gap > OBSERVATION_GAP {
            let power = read_power();
            if self.power.replace(power).is_some_and(|prev| prev != power) {
                OBSERVATION_GAP
            } else {
                gap
            }
        } else {
            if self.power.is_none() {
                self.power = Some(read_power());
            }
            gap
        };
        self.last_evaluated = Some(now);

        match observation.phase {
            TapPhase::Starting => return LifecycleDecision::Continue,
            TapPhase::ThreadExited => return LifecycleDecision::Complete,
            TapPhase::Arming | TapPhase::Armed | TapPhase::Probing | TapPhase::TapStopped => {}
        }

        if observation.stop_requested {
            self.stop_at.get_or_insert(now);
        }
        if observation.phase == TapPhase::TapStopped && !observation.stop_requested {
            return LifecycleDecision::Complete;
        }

        let timeout = if let Some(stopped) = self.stop_at {
            Some((LifecycleExitReason::StopTimedOut, stopped))
        } else if observation.phase.judged_by_progress() {
            Some((
                LifecycleExitReason::TapThreadStalled,
                observation.tap_progress_at,
            ))
        } else {
            None
        };
        let Some((reason, started)) = timeout else {
            self.stall = None;
            return LifecycleDecision::Continue;
        };
        let budget = budget_for(observation.phase);
        // A stall seen for the first time is charged at most one credit for
        // whatever preceded this evaluation.
        let (watched, largest_gap) = match self.stall {
            Some(stall)
                if stall.reason == reason && stall.started == started && stall.budget == budget =>
            {
                (stall.watched + credit, stall.largest_gap.max(gap))
            }
            _ => {
                let since_started = now.saturating_sub(started);
                (since_started.min(credit), since_started.min(gap))
            }
        };
        self.stall = Some(Stall {
            reason,
            started,
            budget,
            watched,
            largest_gap,
        });
        if watched >= budget {
            LifecycleDecision::Exit {
                reason,
                watched,
                stalled: now.saturating_sub(started),
            }
        } else {
            LifecycleDecision::Continue
        }
    }

    /// Whether the stall the latest [`LifecycleDecision::Exit`] was made on
    /// still stands in `fresh`, an observation read after that decision.
    ///
    /// The tap thread keeps running while this one decides. It can tear the
    /// tap down or exit, and it can come back from a late run-loop slice: it
    /// then marks progress and publishes `Probing`, or re-arms, before the
    /// exit lands. Under heavy CPU load both threads are woken late together,
    /// and an exit decided on the pre-slice mark force-exited agents whose tap
    /// thread had just returned (#2210). A thread that marked progress since
    /// the decided stall began is not wedged, so the exit is withdrawn and the
    /// next evaluation times whatever follows as a new stall. A wedged thread
    /// cannot mark progress, so this never spares one.
    pub fn still_stalled(&self, fresh: LifecycleObservation) -> bool {
        let Some(stall) = self.stall else {
            return false;
        };
        if budget_for(fresh.phase) != stall.budget {
            return false;
        }
        match stall.reason {
            LifecycleExitReason::TapThreadStalled => {
                fresh.phase.judged_by_progress() && fresh.tap_progress_at == stall.started
            }
            LifecycleExitReason::StopTimedOut => fresh.phase != TapPhase::ThreadExited,
        }
    }

    /// The longest gap between two evaluations of the stall being timed;
    /// zero when there is none.
    pub fn largest_gap(&self) -> Duration {
        self.stall.map_or(Duration::ZERO, |stall| stall.largest_gap)
    }
}

/// Bounded re-arming of a tap the OS has disabled.
///
/// `TapDisabledByUserInput` fires during ordinary heavy input and self-heals,
/// so a burst has to be re-armed or the hook goes deaf. A tap the OS disables
/// again slice after slice is a different animal: nothing is servicing it, and
/// re-enabling it keeps an active HID tap gating events it will never answer
/// for. Give the burst room, then stop fighting and let the tap go.
#[derive(Debug, Default)]
pub(super) struct RearmBudget {
    window_start: Option<Duration>,
    used: u32,
}

impl RearmBudget {
    /// Charge a re-arm at `now`; `false` once this window's budget is spent.
    pub fn allow(&mut self, now: Duration) -> bool {
        match self.window_start {
            Some(start) if now.saturating_sub(start) < REARM_WINDOW => self.used += 1,
            _ => {
                self.window_start = Some(now);
                self.used = 1;
            }
        }
        self.used <= REARM_LIMIT
    }
}

/// A callback entry the watchdog was awake to see outlast [`CALLBACK_STUCK_BUDGET`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StuckCallback {
    /// Stall the watchdog was awake to see; what the budget is judged on.
    pub watched: Duration,
    /// Uptime since the callback was entered.
    pub stalled: Duration,
}

/// The callback watchdog's decision state: the same watched-time rule as
/// [`LifecycleWatchdog`], over the callback's entry time instead of the tap
/// thread's progress mark.
///
/// Unlike the lifecycle watchdog it reads the [`PowerEpoch`] only on a poll
/// that finds a callback entered: an idle poll charges nothing, so the two
/// `sysctlbyname` calls it would make on each of 50 polls a second judge
/// nothing (#2096). The first entered poll after idle ones therefore compares
/// against the epoch it read last, not the previous poll's, so a sleep or wake
/// anywhere since that read discounts its gap. That charges no gap more than
/// a read on every poll would — a transition inside the gap still moves the
/// epoch — and costs at most one capped [`CALLBACK_OBSERVATION_GAP`] on a
/// callback first seen after a transition.
#[derive(Debug, Default)]
pub(super) struct CallbackWatchdog {
    /// When the previous poll ran.
    last_polled_ms: Option<u64>,
    /// The power epoch the newest entered poll (or the spawn) read.
    power: Option<PowerEpoch>,
    /// The entry being timed and how much of it the watchdog was awake to see.
    entry: Option<(u64, Duration)>,
    /// First idle poll timestamp since the last callback sighting, used to park
    /// the watchdog after [`CALLBACK_IDLE_PARK_AFTER`] of silence.
    idle_since_ms: Option<u64>,
}

impl CallbackWatchdog {
    /// A watchdog that began watching at `now_ms`. Its thread sleeps one poll
    /// interval before the first poll, so that poll's gap — and any
    /// scheduling delay in it — is charged like every later one, instead of
    /// a first poll with no predecessor crediting nothing.
    pub fn watching_since(now_ms: u64, power: PowerEpoch) -> Self {
        Self {
            last_polled_ms: Some(now_ms),
            power: Some(power),
            entry: None,
            idle_since_ms: Some(now_ms),
        }
    }

    /// Fold one poll at `now_ms`; `entered_at_ms` is the callback's entry time
    /// while it is inside the callback, `None` while it is idle. `read_power`
    /// runs only when a callback is entered.
    pub fn evaluate(
        &mut self,
        now_ms: u64,
        entered_at_ms: Option<u64>,
        read_power: impl FnOnce() -> PowerEpoch,
    ) -> Option<StuckCallback> {
        let gap = self.last_polled_ms.map_or(Duration::ZERO, |last| {
            Duration::from_millis(now_ms.saturating_sub(last))
        });
        self.last_polled_ms = Some(now_ms);
        let Some(entered_at_ms) = entered_at_ms else {
            self.entry = None;
            self.idle_since_ms.get_or_insert(now_ms);
            return None;
        };
        self.idle_since_ms = None;
        let power = read_power();
        let credit = if self.power.replace(power) == Some(power) {
            gap
        } else {
            gap.min(CALLBACK_OBSERVATION_GAP)
        };
        let stalled = Duration::from_millis(now_ms.saturating_sub(entered_at_ms));
        // An entry seen for the first time is charged at most one credit: a
        // fresh high-frequency event must not inherit an older entry's stall.
        let watched = match self.entry {
            Some((entered, watched)) if entered == entered_at_ms => watched + credit,
            _ => stalled.min(credit),
        };
        self.entry = Some((entered_at_ms, watched));
        (watched >= CALLBACK_STUCK_BUDGET).then_some(StuckCallback { watched, stalled })
    }

    /// Whether the watchdog has stayed idle long enough to park until the next
    /// callback entry unparks it. `last_activity_ms` prevents parking mid-stream
    /// when fast callbacks enter and finish between 20 ms polls.
    pub fn should_park(&self, now_ms: u64, last_activity_ms: Option<u64>) -> bool {
        if self.entry.is_some() {
            return false;
        }
        let Some(idle_since) = self.idle_since_ms else {
            return false;
        };
        let quiet_since = last_activity_ms.map_or(idle_since, |last| idle_since.max(last));
        Duration::from_millis(now_ms.saturating_sub(quiet_since)) >= CALLBACK_IDLE_PARK_AFTER
    }

    /// Reset the poll clock after waking from an idle park so the parked time
    /// is never charged as scheduling delay, while keeping the last observed
    /// power epoch so a sleep while parked still discounts a first sighting.
    pub fn note_unparked(&mut self, now_ms: u64) {
        self.last_polled_ms = Some(now_ms);
        self.idle_since_ms = None;
        self.entry = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHASES: [TapPhase; 6] = [
        TapPhase::Starting,
        TapPhase::Arming,
        TapPhase::Armed,
        TapPhase::Probing,
        TapPhase::TapStopped,
        TapPhase::ThreadExited,
    ];

    const TRANSITIONS: [Transition; 6] = [
        Transition::BeginArming,
        Transition::Arm,
        Transition::EnterProbing,
        Transition::BeginTeardown,
        Transition::TapDestroyed,
        Transition::SpawnFailed,
    ];

    /// Signals in `phase` with no progress marked, on a clock started 2 s
    /// ago: past the short budget, so a fresh mark stands apart from none.
    fn signals_at(phase: TapPhase) -> WatchdogSignals {
        WatchdogSignals {
            origin: Instant::now().checked_sub(Duration::from_secs(2)).unwrap(),
            phase: AtomicU8::new(phase as u8),
            ..WatchdogSignals::default()
        }
    }

    #[test]
    fn tap_phase_decoder_is_total_and_fails_safe() {
        for (byte, phase) in (0..).zip(PHASES) {
            assert_eq!(TapPhase::decode(byte), Some(phase));
            assert_eq!(phase as u8, byte);
        }
        for byte in 6..=u8::MAX {
            assert_eq!(TapPhase::decode(byte), None);
        }

        // An unknown byte reads as a live tap, and no step can overwrite it
        // with a phase that would disarm either watchdog.
        let signals = Arc::new(WatchdogSignals {
            phase: AtomicU8::new(u8::MAX),
            ..WatchdogSignals::default()
        });
        assert_eq!(signals.phase(), TapPhase::Armed);
        for transition in TRANSITIONS {
            assert_eq!(
                signals.try_publish(transition),
                Err(OutOfOrder { found: None })
            );
        }
        drop(signals.thread_exit_guard());
        assert_eq!(signals.phase.load(Ordering::Acquire), u8::MAX);
    }

    #[test]
    fn the_lifecycle_admits_exactly_the_paths_the_hook_takes() {
        use Transition::{Arm, BeginArming, BeginTeardown, EnterProbing, TapDestroyed};

        // `Backend::start` publishes this one when the tap thread was never spawned.
        let signals = signals_at(TapPhase::Starting);
        assert_eq!(signals.try_publish(Transition::SpawnFailed), Ok(()));
        assert_eq!(signals.phase(), TapPhase::ThreadExited);
        let mut taken = vec![(Transition::SpawnFailed, TapPhase::Starting)];

        // Every way `thread_main` and `service_tap` leave the tap thread.
        let paths: [&[Transition]; 6] = [
            // Tap creation, its run-loop source, or the callback watchdog failed.
            &[BeginArming],
            // Unwinding while armed, or inside a probe.
            &[BeginArming, Arm],
            &[BeginArming, Arm, EnterProbing],
            // The parent dropped before the run loop was ready.
            &[BeginArming, Arm, TapDestroyed],
            // A stop, or a stopped run loop, between probes.
            &[
                BeginArming,
                Arm,
                EnterProbing,
                Arm,
                BeginTeardown,
                TapDestroyed,
            ],
            // A revoked grant or a spent re-arm budget, inside a probe.
            &[BeginArming, Arm, EnterProbing, BeginTeardown, TapDestroyed],
        ];
        for path in paths {
            let signals = Arc::new(signals_at(TapPhase::Starting));
            let thread_exit = signals.thread_exit_guard();
            for &transition in path {
                let from = signals.phase();
                assert_eq!(
                    signals.try_publish(transition),
                    Ok(()),
                    "{transition:?} from {from:?} in {path:?}"
                );
                taken.push((transition, from));
            }
            drop(thread_exit);
            assert_eq!(signals.phase(), TapPhase::ThreadExited, "{path:?}");
        }

        // Every other step is refused, and leaves the phase where it was.
        for transition in TRANSITIONS {
            for from in PHASES {
                if taken.contains(&(transition, from)) {
                    continue;
                }
                let signals = signals_at(from);
                assert_eq!(
                    signals.try_publish(transition),
                    Err(OutOfOrder { found: Some(from) }),
                    "{transition:?} from {from:?}"
                );
                assert_eq!(signals.phase(), from);
            }
        }
    }

    #[test]
    fn every_step_into_a_progress_judged_phase_marks_progress_first() {
        for transition in TRANSITIONS {
            let (from, to) = transition.edge();
            let signals = signals_at(from[0]);
            signals.publish(transition);
            assert_eq!(signals.phase(), to);
            // Only the steps out of the live tap leave the mark alone.
            let marks = !matches!(
                transition,
                Transition::TapDestroyed | Transition::SpawnFailed
            );
            assert_eq!(
                signals.tap_progress_at() >= Duration::from_secs(2),
                marks,
                "{transition:?}"
            );
        }
    }

    #[test]
    fn the_latches_never_move_the_phase_or_each_other() {
        use Transition::{Arm, BeginArming, BeginTeardown, EnterProbing, TapDestroyed};
        let path = [
            BeginArming,
            Arm,
            EnterProbing,
            Arm,
            EnterProbing,
            BeginTeardown,
            TapDestroyed,
        ];
        // A stop may land before any step; before `Arm` only in principle,
        // since `HookInner` exists only once the tap is armed. Either way it
        // blocks no step, and no step clears it.
        for stop_at in 0..=path.len() {
            let signals = Arc::new(signals_at(TapPhase::Starting));
            let thread_exit = signals.thread_exit_guard();
            for (step, &transition) in path.iter().enumerate() {
                if step == stop_at {
                    let phase = signals.phase();
                    signals.request_stop();
                    assert_eq!(signals.phase(), phase);
                }
                assert_eq!(signals.stop_requested(), step >= stop_at);
                assert_eq!(signals.try_publish(transition), Ok(()));
            }
            if stop_at == path.len() {
                signals.request_stop();
            }
            drop(thread_exit);
            assert_eq!(signals.phase(), TapPhase::ThreadExited);
            assert!(signals.stop_requested());
            assert!(!signals.take_os_disabled(), "a stop is no OS disable");
        }

        // An OS disable is reported to exactly one slice, however often the
        // callback saw it, and touches neither the phase nor the stop latch.
        let signals = signals_at(TapPhase::Armed);
        signals.note_os_disabled();
        signals.note_os_disabled();
        assert_eq!(signals.phase(), TapPhase::Armed);
        assert!(!signals.stop_requested());
        assert!(signals.take_os_disabled());
        assert!(!signals.take_os_disabled());
    }

    #[test]
    fn callback_activity_publishes_one_complete_state() {
        let activity = CallbackActivity::default();
        assert_eq!(activity.entered_at_ms(), None);

        activity.enter(42);
        assert_eq!(activity.entered_at_ms(), Some(42));

        activity.enter(43);
        assert_eq!(activity.entered_at_ms(), Some(43));

        activity.exit();
        assert_eq!(activity.entered_at_ms(), None);
    }

    fn observation(
        phase: TapPhase,
        stop_requested: bool,
        tap_progress_at: Duration,
    ) -> LifecycleObservation {
        LifecycleObservation {
            phase,
            stop_requested,
            tap_progress_at,
        }
    }

    /// Drive `watchdog` the way its thread does: one evaluation per poll tick
    /// after the previous one, each of which must keep watching, then one at
    /// `until`, whose decision is returned.
    fn watched(
        watchdog: &mut LifecycleWatchdog,
        until: Duration,
        observation: LifecycleObservation,
    ) -> LifecycleDecision {
        watched_with_epoch(watchdog, until, observation, epoch(0))
    }

    fn watched_with_epoch(
        watchdog: &mut LifecycleWatchdog,
        until: Duration,
        observation: LifecycleObservation,
        power: PowerEpoch,
    ) -> LifecycleDecision {
        let mut tick = watchdog
            .last_evaluated
            .map_or(Duration::ZERO, |last| last + LIFECYCLE_POLL_INTERVAL);
        while tick < until {
            assert_eq!(
                watchdog.evaluate(tick, observation, || power),
                LifecycleDecision::Continue,
                "no decision before {until:?} (tick {tick:?})"
            );
            tick += LIFECYCLE_POLL_INTERVAL;
        }
        watchdog.evaluate(until, observation, || power)
    }

    fn exit(
        reason: LifecycleExitReason,
        watched: Duration,
        stalled: Duration,
    ) -> LifecycleDecision {
        LifecycleDecision::Exit {
            reason,
            watched,
            stalled,
        }
    }

    #[test]
    fn armed_tap_stall_exits_at_budget_unless_tap_stops() {
        let mut watchdog = LifecycleWatchdog::default();
        let stalled = observation(TapPhase::Armed, false, Duration::ZERO);
        assert_eq!(
            watched(&mut watchdog, Duration::from_nanos(1_499_999_999), stalled),
            LifecycleDecision::Continue
        );
        assert_eq!(
            watched(&mut watchdog, TAP_SHUTDOWN_BUDGET, stalled),
            exit(
                LifecycleExitReason::TapThreadStalled,
                TAP_SHUTDOWN_BUDGET,
                TAP_SHUTDOWN_BUDGET
            )
        );

        let mut completed = LifecycleWatchdog::default();
        let _ = completed.evaluate(Duration::ZERO, stalled, || epoch(0));
        assert_eq!(
            completed.evaluate(
                LIFECYCLE_POLL_INTERVAL,
                observation(TapPhase::TapStopped, false, Duration::ZERO),
                || epoch(0),
            ),
            LifecycleDecision::Complete
        );
    }

    #[test]
    fn a_slow_capability_probe_is_not_a_wedged_tap_thread() {
        // #952: a between-slice `has_accessibility` probe (a WindowServer
        // round trip) that took ~1.6 s around a sleep transition was charged
        // against the 1.5 s stall budget and force-exited the agent. The
        // probe has its own budget.
        let mut watchdog = LifecycleWatchdog::default();
        let probing = observation(TapPhase::Probing, false, Duration::ZERO);
        assert_eq!(
            watched(&mut watchdog, TAP_SHUTDOWN_BUDGET, probing),
            LifecycleDecision::Continue
        );
        assert_eq!(
            watched(&mut watchdog, Duration::from_millis(1_740), probing),
            LifecycleDecision::Continue
        );
        // The probe returning re-marks progress; the tap is healthy again.
        assert_eq!(
            watched(
                &mut watchdog,
                Duration::from_millis(1_800),
                observation(TapPhase::Armed, false, Duration::from_millis(1_750))
            ),
            LifecycleDecision::Continue
        );

        // A probe that never returns is still the freeze hazard.
        let mut wedged = LifecycleWatchdog::default();
        assert_eq!(
            watched(&mut wedged, TAP_PROBE_BUDGET, probing),
            exit(
                LifecycleExitReason::TapThreadStalled,
                TAP_PROBE_BUDGET,
                TAP_PROBE_BUDGET
            )
        );
    }

    #[test]
    fn a_stop_request_landing_on_a_probe_waits_for_the_probe_budget() {
        // Releasing the hook when the session or display gate closes lands the
        // stop exactly when the probes are slowest; the shorter stop budget
        // would kill the agent for the teardown it just asked for.
        let mut watchdog = LifecycleWatchdog::default();
        let probing = observation(TapPhase::Probing, true, Duration::ZERO);
        assert_eq!(
            watched(&mut watchdog, TAP_SHUTDOWN_BUDGET, probing),
            LifecycleDecision::Continue
        );
        assert_eq!(
            watched(&mut watchdog, TAP_PROBE_BUDGET, probing),
            exit(
                LifecycleExitReason::StopTimedOut,
                TAP_PROBE_BUDGET,
                TAP_PROBE_BUDGET
            )
        );
    }

    #[test]
    fn a_probe_return_between_watchdog_polls_refreshes_the_stall() {
        let signals = signals_at(TapPhase::Probing);
        let mut watchdog = LifecycleWatchdog::default();
        assert_eq!(
            watchdog.evaluate(
                Duration::ZERO,
                observation(TapPhase::Armed, false, signals.tap_progress_at()),
                || epoch(0),
            ),
            LifecycleDecision::Continue
        );
        let probe_returned = signals.now();
        signals.publish(Transition::Arm);

        // No poll saw `Probing`, so the fresh mark must distinguish this
        // return from an armed tap that stalled for the whole interval.
        assert_eq!(
            watchdog.evaluate(
                probe_returned,
                observation(signals.phase(), false, signals.tap_progress_at()),
                || epoch(0),
            ),
            LifecycleDecision::Continue
        );
    }

    #[test]
    fn probe_teardown_keeps_the_short_budget_with_or_without_a_stop() {
        for (stop_requested, reason) in [
            (false, LifecycleExitReason::TapThreadStalled),
            (true, LifecycleExitReason::StopTimedOut),
        ] {
            let signals = signals_at(TapPhase::Probing);
            if stop_requested {
                signals.request_stop();
            }
            let probing = observation(
                signals.phase(),
                signals.stop_requested(),
                signals.tap_progress_at(),
            );
            signals.publish(Transition::BeginTeardown);
            let teardown = observation(
                signals.phase(),
                signals.stop_requested(),
                signals.tap_progress_at(),
            );
            let probe_returned = teardown.tap_progress_at;
            let probe_duration = Duration::from_millis(1_600);
            let mut watchdog = LifecycleWatchdog::default();
            assert_eq!(
                watchdog.evaluate(
                    probe_returned.checked_sub(probe_duration).unwrap(),
                    probing,
                    || epoch(0),
                ),
                LifecycleDecision::Continue
            );
            assert_eq!(
                watched(&mut watchdog, probe_returned, probing),
                LifecycleDecision::Continue
            );
            assert_eq!(
                watchdog.evaluate(probe_returned, teardown, || epoch(0)),
                LifecycleDecision::Continue,
                "a completed probe must not consume the teardown budget"
            );
            let deadline = probe_returned + TAP_SHUTDOWN_BUDGET;
            assert_eq!(
                watched(
                    &mut watchdog,
                    deadline.checked_sub(LIFECYCLE_POLL_INTERVAL).unwrap(),
                    teardown
                ),
                LifecycleDecision::Continue
            );
            let stalled = if stop_requested {
                probe_duration + TAP_SHUTDOWN_BUDGET
            } else {
                TAP_SHUTDOWN_BUDGET
            };
            assert_eq!(
                watched(&mut watchdog, deadline, teardown),
                exit(reason, TAP_SHUTDOWN_BUDGET, stalled),
                "teardown must not retain the probe budget"
            );
        }
    }

    #[test]
    fn a_teardown_after_a_slow_probe_gets_the_short_stop_budget_afresh() {
        // A stop that waited out a 1.6 s probe has already outlived the short
        // budget when the probe returns. The teardown that follows (a few
        // CoreGraphics calls, then the tap is destroyed) is what the short
        // budget is for, so it starts over there instead of exiting the agent
        // before the teardown can begin.
        let mut watchdog = LifecycleWatchdog::default();
        let probing = observation(TapPhase::Probing, true, Duration::ZERO);
        let probe_returned = Duration::from_millis(1_600);
        assert_eq!(
            watched(&mut watchdog, probe_returned, probing),
            LifecycleDecision::Continue
        );
        // The thread re-arms, notices the stop at the top of the loop, and
        // starts the synchronous teardown.
        let back_in_the_loop = probe_returned + LIFECYCLE_POLL_INTERVAL;
        assert_eq!(
            watchdog.evaluate(
                back_in_the_loop,
                observation(TapPhase::Armed, true, probe_returned),
                || epoch(0),
            ),
            LifecycleDecision::Continue,
            "1.6 s under the probe budget does not exhaust the stop budget"
        );
        let tap_stopped = observation(TapPhase::TapStopped, true, probe_returned);
        // The short budget counts from the last tick before the probe was seen
        // to have returned: the tick that sees the return charges the whole gap
        // it straddles, so this is conservative by at most one poll interval.
        let teardown_deadline = probe_returned + TAP_SHUTDOWN_BUDGET;
        assert_eq!(
            watched(
                &mut watchdog,
                probe_returned + Duration::from_millis(1_400),
                tap_stopped
            ),
            LifecycleDecision::Continue
        );
        // The thread must still exit after the tap is destroyed, on the short
        // budget counted from leaving the probe.
        assert_eq!(
            watched(&mut watchdog, teardown_deadline, tap_stopped),
            exit(
                LifecycleExitReason::StopTimedOut,
                TAP_SHUTDOWN_BUDGET,
                teardown_deadline
            )
        );
    }

    #[test]
    fn a_frozen_process_is_not_a_wedged_tap_thread() {
        // #952, the other half: around a sleep transition the watchdog thread
        // itself has fired 1.0 s and 4.8 s past its budget, so it was not
        // running for at least that long — and neither was the tap thread it
        // judges. The freeze they shared is not charged to the tap thread.
        let mut watchdog = LifecycleWatchdog::default();
        let before_freeze = observation(TapPhase::Armed, false, Duration::ZERO);
        let _ = watched(&mut watchdog, Duration::from_millis(300), before_freeze);
        // The 11:54:19 exit on the reporting host: 2515 ms since the mark,
        // with the kernel's System Sleep and System Wake inside the gap.
        let thawed = Duration::from_millis(2_815);
        assert_eq!(
            watchdog.evaluate(thawed, before_freeze, || epoch(1)),
            LifecycleDecision::Continue,
            "300 ms watched + one capped gap is under budget"
        );
        // The thawed tap thread marks progress on its next slice boundary.
        assert_eq!(
            watched_with_epoch(
                &mut watchdog,
                thawed + TAP_SHUTDOWN_BUDGET,
                observation(TapPhase::Armed, false, thawed + Duration::from_millis(40)),
                epoch(1),
            ),
            LifecycleDecision::Continue
        );

        // A tap thread that stays silent after the thaw is still wedged: the
        // budget runs out once the stall the watchdog saw reaches it.
        let mut wedged = LifecycleWatchdog::default();
        let _ = watched(&mut wedged, Duration::from_millis(300), before_freeze);
        let _ = wedged.evaluate(thawed, before_freeze, || epoch(1));
        // 1.5 s budget, less the 300 ms watched and the 500 ms capped gap.
        let remaining = Duration::from_millis(700);
        assert_eq!(
            watched_with_epoch(&mut wedged, thawed + remaining, before_freeze, epoch(1)),
            exit(
                LifecycleExitReason::TapThreadStalled,
                TAP_SHUTDOWN_BUDGET,
                thawed + remaining
            )
        );
    }

    #[test]
    fn a_late_poll_within_the_observation_gap_still_counts() {
        // Scheduling jitter up to the gap is ordinary watching: the stall it
        // spans is charged in full, so a wedged tap gains no time from it.
        let mut watchdog = LifecycleWatchdog::default();
        let stalled = observation(TapPhase::Armed, false, Duration::ZERO);
        let _ = watched(&mut watchdog, Duration::from_millis(1_000), stalled);
        let late = Duration::from_millis(1_000) + OBSERVATION_GAP;
        assert_eq!(
            watchdog.evaluate(late, stalled, || epoch(0)),
            exit(LifecycleExitReason::TapThreadStalled, late, late)
        );
    }

    #[test]
    fn a_gap_with_no_sleep_in_it_is_charged_in_full() {
        // A watchdog delayed by scheduling alone, with the tap thread wedged
        // the whole time, must not read the delay as a freeze: without a
        // kernel sleep or wake in the gap every millisecond counts, and the
        // exit lands on the first poll past the budget.
        let mut watchdog = LifecycleWatchdog::default();
        let stalled = observation(TapPhase::Armed, false, Duration::ZERO);
        assert_eq!(
            watchdog.evaluate(Duration::ZERO, stalled, || epoch(0)),
            LifecycleDecision::Continue
        );
        let delayed = Duration::from_secs(3);
        assert_eq!(
            watchdog.evaluate(delayed, stalled, || epoch(0)),
            exit(LifecycleExitReason::TapThreadStalled, delayed, delayed)
        );
    }

    #[test]
    fn repeated_sleep_cycles_still_accumulate_a_wedged_tap() {
        // The cap discounts each transition gap, never all of it: a tap thread
        // wedged across a DarkWake cycle is still caught after a few cycles.
        let mut watchdog = LifecycleWatchdog::default();
        let cycle = Duration::from_secs(3);
        let stalled = observation(TapPhase::Armed, false, Duration::ZERO);
        assert_eq!(
            watchdog.evaluate(Duration::ZERO, stalled, || epoch(0)),
            LifecycleDecision::Continue
        );
        for n in 1..3 {
            assert_eq!(
                watchdog.evaluate(cycle * n, stalled, || epoch(i64::from(n))),
                LifecycleDecision::Continue,
                "cycle {n}: {n} capped gaps are under budget"
            );
        }
        assert_eq!(
            watchdog.evaluate(cycle * 3, stalled, || epoch(3)),
            exit(
                LifecycleExitReason::TapThreadStalled,
                OBSERVATION_GAP * 3,
                cycle * 3
            )
        );
    }

    #[test]
    fn a_stop_that_straddles_a_freeze_gets_a_watched_budget() {
        let mut watchdog = LifecycleWatchdog::default();
        let stopping = observation(TapPhase::Armed, true, Duration::ZERO);
        let _ = watched(&mut watchdog, Duration::from_millis(200), stopping);
        let thawed = Duration::from_secs(5);
        assert_eq!(
            watchdog.evaluate(thawed, stopping, || epoch(1)),
            LifecycleDecision::Continue
        );
        // 1.5 s budget, less the 200 ms watched and the 500 ms capped gap.
        let remaining = Duration::from_millis(800);
        assert_eq!(
            watched_with_epoch(&mut watchdog, thawed + remaining, stopping, epoch(1)),
            exit(
                LifecycleExitReason::StopTimedOut,
                TAP_SHUTDOWN_BUDGET,
                thawed + remaining
            )
        );
    }

    #[test]
    fn tap_creation_or_activation_stall_exits_at_budget() {
        let mut watchdog = LifecycleWatchdog::default();
        let arming = observation(TapPhase::Arming, false, Duration::ZERO);
        assert_eq!(
            watched(&mut watchdog, Duration::from_nanos(1_499_999_999), arming),
            LifecycleDecision::Continue
        );
        assert_eq!(
            watched(&mut watchdog, TAP_SHUTDOWN_BUDGET, arming),
            exit(
                LifecycleExitReason::TapThreadStalled,
                TAP_SHUTDOWN_BUDGET,
                TAP_SHUTDOWN_BUDGET
            )
        );
    }

    #[test]
    fn stop_requires_thread_exit_even_after_tap_stops() {
        let mut watchdog = LifecycleWatchdog::default();
        let _ = watchdog.evaluate(
            Duration::ZERO,
            observation(TapPhase::Armed, true, Duration::ZERO),
            || epoch(0),
        );
        let tap_stopped = observation(TapPhase::TapStopped, true, Duration::ZERO);
        assert_eq!(
            watched(&mut watchdog, Duration::from_millis(500), tap_stopped),
            LifecycleDecision::Continue
        );
        assert_eq!(
            watched(&mut watchdog, TAP_SHUTDOWN_BUDGET, tap_stopped),
            exit(
                LifecycleExitReason::StopTimedOut,
                TAP_SHUTDOWN_BUDGET,
                TAP_SHUTDOWN_BUDGET
            )
        );

        let mut completed = LifecycleWatchdog::default();
        let _ = completed.evaluate(
            Duration::ZERO,
            observation(TapPhase::Armed, true, Duration::ZERO),
            || epoch(0),
        );
        assert_eq!(
            completed.evaluate(
                LIFECYCLE_POLL_INTERVAL,
                observation(TapPhase::ThreadExited, true, Duration::ZERO),
                || epoch(0),
            ),
            LifecycleDecision::Complete
        );
    }

    #[test]
    fn progress_after_an_exit_decision_withdraws_it() {
        // #2210: under load the tap thread came back from a late slice between
        // the decision and the exit and published `Probing`, and the agent was
        // exited anyway, logging a 2.0 s probe stall against a 10 s budget.
        let mut watchdog = LifecycleWatchdog::default();
        let stalled = observation(TapPhase::Armed, false, Duration::ZERO);
        assert_eq!(
            watched(&mut watchdog, TAP_SHUTDOWN_BUDGET, stalled),
            exit(
                LifecycleExitReason::TapThreadStalled,
                TAP_SHUTDOWN_BUDGET,
                TAP_SHUTDOWN_BUDGET
            )
        );
        assert!(
            watchdog.still_stalled(stalled),
            "nothing moved: the exit stands"
        );
        assert!(
            watchdog.still_stalled(LifecycleObservation {
                stop_requested: true,
                ..stalled
            }),
            "a stop request is no progress"
        );

        let returned = TAP_SHUTDOWN_BUDGET + Duration::from_millis(1);
        assert!(
            !watchdog.still_stalled(observation(TapPhase::Probing, false, returned)),
            "the slice returned and the thread entered its probe"
        );
        assert!(
            !watchdog.still_stalled(observation(TapPhase::Armed, false, returned)),
            "the slice returned and the thread re-armed"
        );
        assert!(!watchdog.still_stalled(observation(TapPhase::TapStopped, false, Duration::ZERO)));
        assert!(!watchdog.still_stalled(observation(
            TapPhase::ThreadExited,
            false,
            Duration::ZERO
        )));

        // The withdrawn exit leaves a fresh stall that gets the full budget.
        let fresh = observation(TapPhase::Armed, false, returned);
        assert_eq!(
            watchdog.evaluate(returned, fresh, || epoch(0)),
            LifecycleDecision::Continue
        );
        assert_eq!(
            watched(&mut watchdog, returned + TAP_SHUTDOWN_BUDGET, fresh),
            exit(
                LifecycleExitReason::TapThreadStalled,
                TAP_SHUTDOWN_BUDGET,
                TAP_SHUTDOWN_BUDGET
            )
        );
    }

    #[test]
    fn a_stop_exit_stands_until_the_thread_exits() {
        let mut watchdog = LifecycleWatchdog::default();
        let stopping = observation(TapPhase::Armed, true, Duration::ZERO);
        assert_eq!(
            watched(&mut watchdog, TAP_SHUTDOWN_BUDGET, stopping),
            exit(
                LifecycleExitReason::StopTimedOut,
                TAP_SHUTDOWN_BUDGET,
                TAP_SHUTDOWN_BUDGET
            )
        );
        assert!(watchdog.still_stalled(stopping));
        assert!(
            watchdog.still_stalled(observation(TapPhase::TapStopped, true, Duration::ZERO)),
            "a destroyed tap still owes the thread exit"
        );
        assert!(
            !watchdog.still_stalled(observation(TapPhase::Probing, true, Duration::ZERO)),
            "a stop that lands on a probe is judged by the probe budget"
        );
        assert!(!watchdog.still_stalled(observation(TapPhase::ThreadExited, true, Duration::ZERO)));
    }

    #[test]
    fn largest_gap_reports_the_longest_look_away() {
        let mut watchdog = LifecycleWatchdog::default();
        assert_eq!(watchdog.largest_gap(), Duration::ZERO);
        let stalled = observation(TapPhase::Armed, false, Duration::ZERO);
        assert_eq!(
            watched(&mut watchdog, Duration::from_millis(600), stalled),
            LifecycleDecision::Continue
        );
        assert_eq!(watchdog.largest_gap(), LIFECYCLE_POLL_INTERVAL);

        // Descheduled for 450 ms under load (#2210): charged in full, and
        // reported so an exit log tells a starved process from a wedged tap.
        let late = Duration::from_millis(1_050);
        assert_eq!(
            watchdog.evaluate(late, stalled, || epoch(0)),
            LifecycleDecision::Continue
        );
        assert_eq!(watchdog.largest_gap(), Duration::from_millis(450));

        // A new stall keeps its own record, from where it began.
        let restarted = late + Duration::from_millis(50);
        assert_eq!(
            watchdog.evaluate(
                late + LIFECYCLE_POLL_INTERVAL,
                observation(TapPhase::Armed, false, restarted),
                || epoch(0),
            ),
            LifecycleDecision::Continue
        );
        assert_eq!(watchdog.largest_gap(), Duration::from_millis(50));
    }

    #[test]
    fn starting_and_healthy_states_never_time_out() {
        let mut watchdog = LifecycleWatchdog::default();
        let starting = observation(TapPhase::Starting, false, Duration::ZERO);
        assert_eq!(
            watched(&mut watchdog, TAP_SHUTDOWN_BUDGET * 2, starting),
            LifecycleDecision::Continue
        );
        // Progress marked every slice keeps an armed tap healthy indefinitely.
        let mut progress = TAP_SHUTDOWN_BUDGET * 2;
        while progress < TAP_SHUTDOWN_BUDGET * 4 {
            progress += Duration::from_millis(500);
            assert_eq!(
                watched(
                    &mut watchdog,
                    progress,
                    observation(TapPhase::Armed, false, progress)
                ),
                LifecycleDecision::Continue
            );
        }
        assert_eq!(
            watchdog.evaluate(
                progress + LIFECYCLE_POLL_INTERVAL,
                observation(TapPhase::ThreadExited, false, Duration::ZERO),
                || epoch(0),
            ),
            LifecycleDecision::Complete
        );
    }

    #[test]
    fn normal_lifecycle_polls_do_not_read_the_power_epoch() {
        let reads = std::cell::Cell::new(0_u32);
        let read = || {
            reads.set(reads.get() + 1);
            epoch(1)
        };
        let mut watchdog = LifecycleWatchdog::watching_since(epoch(0));
        for tick in 0..50_u32 {
            let now = LIFECYCLE_POLL_INTERVAL * tick;
            assert_eq!(
                watchdog.evaluate(now, observation(TapPhase::Armed, false, now), read),
                LifecycleDecision::Continue
            );
        }
        assert_eq!(
            reads.get(),
            0,
            "polls within OBSERVATION_GAP never need a power-epoch sysctl"
        );
        let after_freeze = LIFECYCLE_POLL_INTERVAL * 49 + Duration::from_secs(3);
        assert_eq!(
            watchdog.evaluate(
                after_freeze,
                observation(TapPhase::Armed, false, LIFECYCLE_POLL_INTERVAL * 49),
                read,
            ),
            LifecycleDecision::Continue
        );
        assert_eq!(reads.get(), 1, "a gap past OBSERVATION_GAP reads the epoch");
    }

    #[test]
    fn callback_watchdog_parks_after_idle_and_catches_stuck_callback_after_unpark() {
        let poll = u64::try_from(CALLBACK_POLL_INTERVAL.as_millis()).unwrap();
        let mut watchdog = CallbackWatchdog::watching_since(0, epoch(0));
        assert!(!watchdog.should_park(0, None));
        for tick in 1..=12 {
            let now = tick * poll;
            assert_eq!(watchdog.evaluate(now, None, || epoch(0)), None);
            assert!(!watchdog.should_park(now, None));
        }
        let idle_boundary = 13 * poll; // 260 ms >= 250 ms
        assert_eq!(watchdog.evaluate(idle_boundary, None, || epoch(0)), None);
        // Fast callbacks completing between polls keep the watchdog warm so
        // continuous mouse motion never incurs park/unpark syscalls.
        assert!(!watchdog.should_park(idle_boundary, Some(idle_boundary - 10)));
        assert!(watchdog.should_park(idle_boundary, None));
        assert!(watchdog.should_park(idle_boundary + 250, Some(idle_boundary)));

        // After an hour parked, waking up for a fresh callback must not charge
        // the parked hour, and must still catch a genuinely stuck callback at 200 ms.
        let wake = idle_boundary + 3_600_000;
        watchdog.note_unparked(wake);
        assert!(!watchdog.should_park(wake, Some(wake)));
        let entered = wake;
        let mut now = wake + poll;
        while now.saturating_sub(entered) < 200 {
            assert_eq!(watchdog.evaluate(now, Some(entered), || epoch(0)), None);
            now += poll;
        }
        assert_eq!(
            watchdog.evaluate(now, Some(entered), || epoch(0)),
            Some(StuckCallback {
                watched: Duration::from_millis(200),
                stalled: Duration::from_millis(200),
            })
        );
    }

    #[test]
    fn callback_activity_tracks_active_entry_and_preserves_last_timestamp() {
        let activity = CallbackActivity::default();
        assert_eq!(activity.entered_at_ms(), None);
        assert_eq!(activity.last_activity_ms(), None);
        assert!(activity.enter_park_if_idle());
        activity.leave_park();

        activity.enter(42);
        assert_eq!(activity.entered_at_ms(), Some(42));
        assert_eq!(activity.last_activity_ms(), Some(42));
        assert!(
            !activity.enter_park_if_idle(),
            "must refuse parking while a callback is entered"
        );

        activity.exit();
        assert_eq!(activity.entered_at_ms(), None);
        assert_eq!(activity.last_activity_ms(), Some(42));
        assert!(activity.enter_park_if_idle());
        activity.leave_park();
    }

    #[test]
    fn a_burst_of_re_arms_is_allowed_and_then_bounded() {
        let mut budget = RearmBudget::default();
        for i in 0..REARM_LIMIT {
            assert!(
                budget.allow(Duration::from_millis(u64::from(i) * 500)),
                "re-arm {i} is within the budget"
            );
        }
        assert!(!budget.allow(Duration::from_millis(u64::from(REARM_LIMIT) * 500)));
    }

    #[test]
    fn a_new_window_restores_the_budget() {
        let mut budget = RearmBudget::default();
        for _ in 0..=REARM_LIMIT {
            let _ = budget.allow(Duration::ZERO);
        }
        assert!(!budget.allow(Duration::ZERO));
        // A re-arm past the window opens a fresh one, anchored at that re-arm
        // rather than at the first one ever charged.
        for _ in 0..REARM_LIMIT {
            assert!(budget.allow(REARM_WINDOW));
        }
        let just_inside = REARM_WINDOW + REARM_WINDOW.saturating_sub(Duration::from_millis(1));
        assert!(!budget.allow(just_inside));
    }

    fn epoch(n: i64) -> PowerEpoch {
        PowerEpoch {
            slept_us: n,
            woke_us: n,
        }
    }

    #[test]
    fn the_first_poll_is_charged_from_spawn() {
        // The thread sleeps before its first poll. A callback that wedged in
        // that window, with the poll itself delayed past the budget, exits on
        // that poll rather than being granted a second budget.
        let mut watchdog = CallbackWatchdog::watching_since(0, epoch(0));
        assert_eq!(
            watchdog.evaluate(300, Some(5), || epoch(0)),
            Some(StuckCallback {
                watched: Duration::from_millis(295),
                stalled: Duration::from_millis(295),
            })
        );
        // Unless the kernel slept and woke inside that first gap.
        let mut slept = CallbackWatchdog::watching_since(0, epoch(0));
        assert_eq!(slept.evaluate(300, Some(5), || epoch(1)), None);
    }

    #[test]
    fn callback_timeout_keeps_the_200ms_boundary() {
        // Warm polling, then a callback entered 5 ms before a poll and never
        // left: the exit lands on the first poll at or past the budget.
        let mut watchdog = CallbackWatchdog::default();
        let poll = u64::try_from(CALLBACK_POLL_INTERVAL.as_millis()).unwrap();
        for tick in 0..=50 {
            assert_eq!(watchdog.evaluate(tick * poll, None, || epoch(0)), None);
        }
        let entered = 50 * poll + 15;
        let mut now = 51 * poll;
        while now.saturating_sub(entered) < 200 {
            assert_eq!(
                watchdog.evaluate(now, Some(entered), || epoch(0)),
                None,
                "{} ms inside the callback is within budget",
                now - entered
            );
            now += poll;
        }
        assert_eq!(
            watchdog.evaluate(now, Some(entered), || epoch(0)),
            Some(StuckCallback {
                watched: Duration::from_millis(now - entered),
                stalled: Duration::from_millis(now - entered),
            })
        );
        assert_eq!(now - entered, 205, "budget + the poll that sees it");

        // A fresh high-frequency event must not inherit an older entry time.
        let mut fresh = CallbackWatchdog::default();
        assert_eq!(fresh.evaluate(9_800, Some(9_600), || epoch(0)), None);
        assert_eq!(fresh.evaluate(9_820, Some(9_801), || epoch(0)), None);
    }

    #[test]
    fn a_frozen_process_is_not_a_stuck_callback() {
        // The same freeze that leaves the lifecycle watchdog unscheduled leaves
        // this thread and the tap thread unscheduled: an entry from before the
        // freeze is charged at most one capped gap for a gap the kernel slept
        // and woke in.
        let mut watchdog = CallbackWatchdog::default();
        let poll = u64::try_from(CALLBACK_POLL_INTERVAL.as_millis()).unwrap();
        for tick in 0..=50 {
            assert_eq!(watchdog.evaluate(tick * poll, None, || epoch(0)), None);
        }
        let entered = 50 * poll + 15;
        assert_eq!(
            watchdog.evaluate(51 * poll, Some(entered), || epoch(0)),
            None
        );
        let thawed = 51 * poll + 2_500;
        assert_eq!(
            watchdog.evaluate(thawed, Some(entered), || epoch(1)),
            None,
            "5 ms watched + one capped gap is under budget"
        );
        // The thawed callback returns; the next entry starts over.
        assert_eq!(watchdog.evaluate(thawed + poll, None, || epoch(1)), None);
        assert_eq!(
            watchdog.evaluate(thawed + 2 * poll, Some(thawed + poll + 3), || epoch(1)),
            None
        );

        // A callback that stays entered after the thaw is still stuck.
        let mut wedged = CallbackWatchdog::default();
        for tick in 0..=50 {
            assert_eq!(wedged.evaluate(tick * poll, None, || epoch(0)), None);
        }
        assert_eq!(wedged.evaluate(51 * poll, Some(entered), || epoch(0)), None);
        assert_eq!(wedged.evaluate(thawed, Some(entered), || epoch(1)), None);
        // 200 ms budget, less the 5 ms watched and the 100 ms capped gap.
        let mut now = thawed;
        for _ in 0..4 {
            now += poll;
            assert_eq!(wedged.evaluate(now, Some(entered), || epoch(1)), None);
        }
        now += poll;
        assert_eq!(
            wedged.evaluate(now, Some(entered), || epoch(1)),
            Some(StuckCallback {
                watched: Duration::from_millis(205),
                stalled: Duration::from_millis(now - entered),
            })
        );
    }

    #[test]
    fn a_callback_gap_with_no_sleep_in_it_is_charged_in_full() {
        // A poll delayed by scheduling alone, with the callback stuck the whole
        // time, is not a freeze: the exit lands on that poll.
        let mut watchdog = CallbackWatchdog::default();
        assert_eq!(watchdog.evaluate(0, Some(0), || epoch(0)), None);
        assert_eq!(
            watchdog.evaluate(3_000, Some(0), || epoch(0)),
            Some(StuckCallback {
                watched: Duration::from_millis(3_000),
                stalled: Duration::from_millis(3_000),
            })
        );
    }

    #[test]
    fn repeated_sleep_cycles_still_accumulate_a_stuck_callback() {
        let mut watchdog = CallbackWatchdog::default();
        assert_eq!(watchdog.evaluate(0, Some(0), || epoch(0)), None);
        assert_eq!(watchdog.evaluate(3_000, Some(0), || epoch(1)), None);
        assert_eq!(
            watchdog.evaluate(6_000, Some(0), || epoch(2)),
            Some(StuckCallback {
                watched: CALLBACK_OBSERVATION_GAP * 2,
                stalled: Duration::from_millis(6_000),
            })
        );
    }

    #[test]
    fn an_idle_poll_does_not_read_the_power_epoch() {
        // Two sysctls on every 20 ms poll judged nothing while no callback
        // was entered (#2096): only a poll that finds one entered reads them.
        let reads = std::cell::Cell::new(0_u32);
        let read = || {
            reads.set(reads.get() + 1);
            epoch(0)
        };
        let mut watchdog = CallbackWatchdog::watching_since(0, epoch(0));
        let poll = u64::try_from(CALLBACK_POLL_INTERVAL.as_millis()).unwrap();
        for tick in 1..=50 {
            assert_eq!(watchdog.evaluate(tick * poll, None, read), None);
        }
        assert_eq!(reads.get(), 0, "idle polls read no epoch");
        assert_eq!(
            watchdog.evaluate(51 * poll, Some(51 * poll - 5), read),
            None
        );
        assert_eq!(reads.get(), 1, "an entered poll reads it once");
    }

    #[test]
    fn a_sleep_while_idle_still_discounts_the_next_entry() {
        // Idle polls keep the spawn's epoch as the reference. The kernel
        // slept and woke during them, unread; a callback entered 5 ms after
        // the last one and a poll delayed 300 ms then sees epoch 1.
        let poll = u64::try_from(CALLBACK_POLL_INTERVAL.as_millis()).unwrap();
        let idle_until = 50 * poll;
        let entered = idle_until + 5;
        let first_sighting = idle_until + 300;
        let mut slept = CallbackWatchdog::watching_since(0, epoch(0));
        for tick in 1..=50 {
            assert_eq!(slept.evaluate(tick * poll, None, || epoch(1)), None);
        }
        assert_eq!(
            slept.evaluate(first_sighting, Some(entered), || epoch(1)),
            None,
            "a transition since the last read caps the first sighting"
        );
        // Later polls compare consecutive reads and charge in full again, so
        // a callback that stays entered is still caught.
        let mut now = first_sighting;
        for _ in 0..4 {
            now += poll;
            assert_eq!(slept.evaluate(now, Some(entered), || epoch(1)), None);
        }
        now += poll;
        assert_eq!(
            slept.evaluate(now, Some(entered), || epoch(1)),
            Some(StuckCallback {
                watched: CALLBACK_OBSERVATION_GAP + CALLBACK_POLL_INTERVAL * 5,
                stalled: Duration::from_millis(now - entered),
            })
        );
        // With no transition at all, the same delayed sighting is charged in
        // full, as before the epoch read became lazy.
        let mut awake = CallbackWatchdog::watching_since(0, epoch(0));
        for tick in 1..=50 {
            assert_eq!(awake.evaluate(tick * poll, None, || epoch(0)), None);
        }
        assert_eq!(
            awake.evaluate(first_sighting, Some(entered), || epoch(0)),
            Some(StuckCallback {
                watched: Duration::from_millis(295),
                stalled: Duration::from_millis(295),
            })
        );
    }
}
