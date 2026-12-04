//! Space-switch transaction policy, independent of macOS FFI for regression tests.

use std::sync::atomic::{AtomicU8, Ordering};

#[cfg(test)]
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

const PREPARATION_TIMEOUT: Duration = Duration::from_secs(2);
const CONFIRMATION_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a confirmation sleeps before the state is read again. The
/// active-Space notification is not posted for every switch, so a host that
/// only waited for it would park on [`CONFIRMATION_TIMEOUT`] after a switch
/// that already landed.
const CONFIRMATION_POLL: Duration = Duration::from_millis(20);

/// The wait one confirmation loop iteration may block for.
pub(super) fn confirmation_wake(remaining: Duration) -> Duration {
    remaining.min(CONFIRMATION_POLL)
}

/// Logi Options+ 2.8 drives its three-finger horizontal swipe from a timer of
/// this period (`injectionPeriodInMs`, 16.6 ms), one frame per tick.
const SLIDE_PERIOD: Duration = Duration::from_micros(16_600);
/// Each frame travels this share of the distance still to go, so the slide
/// eases out the way Options+ consumes its pending swipe motion per tick.
const SLIDE_STEP: f64 = 0.15;
/// The slide lets go once less than this share of a desktop width remains;
/// the Dock finishes the switch from there.
const SLIDE_RELEASE: f64 = 0.05;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Direction {
    Previous,
    Next,
}

impl Direction {
    pub(super) fn sign(self) -> f64 {
        match self {
            Self::Previous => -1.0,
            Self::Next => 1.0,
        }
    }
}

/// The phase one frame of a slide reports to the Dock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SlidePhase {
    /// The first frame: the Dock starts moving the neighbouring Space in.
    Began,
    /// A later frame: the Dock follows to its progress.
    Changed,
    /// The release: the Dock finishes the switch.
    Ended,
}

/// One frame of a slide to the neighbouring Space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SlideFrame {
    pub phase: SlidePhase,
    /// Travel since the slide began, in desktop widths, signed like
    /// [`Direction::sign`].
    pub progress: f64,
    /// When to post the frame, counted from the first one.
    pub at: Duration,
}

/// The frames that slide one Space over in `direction`, in posting order.
///
/// One frame per [`SLIDE_PERIOD`], each covering [`SLIDE_STEP`] of the
/// distance left, until less than [`SLIDE_RELEASE`] of it remains. The
/// release then follows one period later at the same progress.
pub(super) fn slide(direction: Direction) -> Vec<SlideFrame> {
    let mut frames = Vec::new();
    let mut remaining = 1.0;
    let mut at = Duration::ZERO;
    while remaining >= SLIDE_RELEASE {
        remaining *= 1.0 - SLIDE_STEP;
        let phase = if frames.is_empty() {
            SlidePhase::Began
        } else {
            SlidePhase::Changed
        };
        frames.push(SlideFrame {
            phase,
            progress: direction.sign() * (1.0 - remaining),
            at,
        });
        at += SLIDE_PERIOD;
    }
    frames.push(SlideFrame {
        phase: SlidePhase::Ended,
        progress: direction.sign() * (1.0 - remaining),
        at,
    });
    frames
}

/// The clock a slide is paced by and the sink its frames go to.
pub(super) trait Pace<T> {
    /// Time since a fixed point of this clock.
    fn now(&self) -> Duration;
    /// Block for `duration`. A sleep can end late.
    fn sleep(&mut self, duration: Duration);
    /// Post one frame.
    fn post(&mut self, frame: &T);
}

/// Post `frames` in order, each at its time from the start of the call.
///
/// The wait targets a frame's time from the start, not from the frame
/// before, so a late wakeup does not delay the frames after it. A frame
/// that is already due goes out at once.
pub(super) fn pace<T>(frames: &[(Duration, T)], out: &mut impl Pace<T>) {
    let start = out.now();
    for (at, frame) in frames {
        let wait = start.saturating_add(*at).saturating_sub(out.now());
        if !wait.is_zero() {
            out.sleep(wait);
        }
        out.post(frame);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SpaceState {
    pub display: String,
    pub current: u64,
    /// Mission Control order, including fullscreen Spaces. Never sort by ID.
    pub ordered: Vec<u64>,
}

impl SpaceState {
    fn target(&self, direction: Direction) -> Result<Option<u64>, Failure> {
        if self.display.is_empty()
            || self.current == 0
            || self
                .ordered
                .iter()
                .enumerate()
                .any(|(i, id)| *id == 0 || self.ordered[..i].contains(id))
        {
            // #1086: this rejection needs no multi-display topology at all —
            // a zero/empty id or a duplicate in `ordered` fails it on a
            // single display too, unlike the display-match miss #1694
            // already logs in the macOS backend.
            tracing::debug!(
                display = %self.display,
                current = self.current,
                ordered = ?self.ordered,
                "Space target: the read Space list failed validation"
            );
            return Err(Failure::Unavailable);
        }
        let Some(index) = self.ordered.iter().position(|id| *id == self.current) else {
            // The current Space passed validation above (nonzero, no
            // duplicates) but isn't in `ordered` at all — e.g. a Space kind
            // the `type` filter upstream excludes (Stage Manager, a kind
            // other than the plain/fullscreen 0|4 it keeps).
            tracing::debug!(
                display = %self.display,
                current = self.current,
                ordered = ?self.ordered,
                "Space target: the current Space is not in the ordered list"
            );
            return Err(Failure::Unavailable);
        };
        let neighbor = match direction {
            Direction::Previous => index.checked_sub(1),
            Direction::Next => index.checked_add(1),
        };
        Ok(neighbor.and_then(|i| self.ordered.get(i)).copied())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Unavailable,
    ContextChanged,
    PostFailed,
    TimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Boundary,
    Reached(u64),
}

/// One native transaction owns its observer and monotonic start time.
pub(super) trait Backend {
    fn state(&mut self) -> Result<SpaceState, Failure>;
    /// Finish allocation and cursor checks before committing the gate. Never
    /// put native preparation inside the committed, non-cancellable output.
    fn post(&mut self, direction: Direction, gate: PostGate) -> Result<(), Failure>;
    fn elapsed(&self) -> Duration;
    /// Wake on a notification or the deadline, without losing notifications
    /// between `state` and this call. A wakeup alone never proves success.
    fn wait_for_change(&mut self, remaining: Duration);
}

#[repr(u8)]
enum PostState {
    Preparing,
    Posting,
    Canceled,
}

struct PostControl {
    state: AtomicU8,
    deadline: Instant,
}

impl PostControl {
    /// False means posting already won; its native calls cannot be canceled.
    fn cancel(&self) -> bool {
        match self.state.compare_exchange(
            PostState::Preparing as u8,
            PostState::Canceled as u8,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(_) => true,
            Err(state) => state == PostState::Canceled as u8,
        }
    }
}

/// Sole authority to emit a switch's frames. Cancellation and commitment
/// arbitrate atomically, so a timed-out native query cannot later produce
/// stale output.
pub(super) struct PostGate {
    control: Arc<PostControl>,
    posted: mpsc::Sender<()>,
}

struct PostWait {
    control: Arc<PostControl>,
    receive: mpsc::Receiver<()>,
}

impl PostGate {
    #[cfg(test)]
    pub(super) fn for_test() -> Self {
        Self::new(Instant::now() + PREPARATION_TIMEOUT).0
    }

    fn new(deadline: Instant) -> (Self, PostWait) {
        let control = Arc::new(PostControl {
            state: AtomicU8::new(PostState::Preparing as u8),
            deadline,
        });
        let (posted, receive) = mpsc::channel();
        (
            Self {
                control: Arc::clone(&control),
                posted,
            },
            PostWait { control, receive },
        )
    }

    /// Only the post calls belong in `emit`, plus the fixed wait between a
    /// slide's frames: no allocation, state queries, retries, or cancellation
    /// checks between the balanced phases. The caller waits until `emit`
    /// returns, so no later action is posted in the middle of a slide.
    pub(super) fn commit(self, emit: impl FnOnce()) -> Result<(), Failure> {
        if Instant::now() >= self.control.deadline {
            self.control.cancel();
            return Err(Failure::TimedOut);
        }
        self.control
            .state
            .compare_exchange(
                PostState::Preparing as u8,
                PostState::Posting as u8,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .map_err(|_| Failure::TimedOut)?;
        emit();
        release_preparation_before_post_ack();
        let _ = self.posted.send(());
        Ok(())
    }
}

impl PostWait {
    fn wait(self, now: Instant) -> Result<(), Failure> {
        let remaining = self.control.deadline.saturating_duration_since(now);
        if self.receive.recv_timeout(remaining) == Err(mpsc::RecvTimeoutError::Timeout) {
            if self.control.cancel() {
                return Err(Failure::TimedOut);
            }
            // Posting won the race. Do not release later actions before both
            // native calls return; a second timeout would allow a late swipe.
            let _ = self.receive.recv();
        }
        // Disconnection is cancellation/worker exit, not evidence of success.
        // After unwinding it can also mean partial output; never retry it.
        Ok(())
    }
}

/// Bound preparation, not native event posting. Return after irrevocable
/// cancellation, posting acknowledgement, or worker exit. Confirmation stays
/// detached; a canceled but stuck worker retains its single-flight lease.
pub(super) fn spawn_ordered(work: impl FnOnce(PostGate) + Send + 'static) -> Result<(), Failure> {
    spawn_ordered_within(PREPARATION_TIMEOUT, work)
}

/// [`spawn_ordered`] with an explicit preparation bound.
fn spawn_ordered_within(
    timeout: Duration,
    work: impl FnOnce(PostGate) + Send + 'static,
) -> Result<(), Failure> {
    let (gate, wait) = PostGate::new(Instant::now() + timeout);
    let worker = std::thread::Builder::new()
        .name("openlogi-spaces".into())
        .spawn(move || work(gate))
        .map_err(|error| {
            tracing::warn!(%error, "Space switch worker unavailable");
            Failure::Unavailable
        })?;
    match wait.wait(Instant::now()) {
        Err(Failure::TimedOut) => {
            stall_unfinished_preparation();
            // Join before returning so a worker that already exited cannot
            // drop its thread handle ahead of the stall mark and strand the
            // process in `StalledPreparation` when no joiner thread starts.
            let _ = worker.join();
            clear_stalled_preparation();
            Err(Failure::TimedOut)
        }
        other => other,
    }
}

pub(super) fn run(
    backend: &mut impl Backend,
    direction: Direction,
    gate: PostGate,
) -> Result<Outcome, Failure> {
    let initial = backend.state()?;
    let Some(target) = initial.target(direction)? else {
        return Ok(Outcome::Boundary);
    };
    // A previous switch may still be settling while this one prepares: follow
    // the newest Space instead of abandoning the plan, so a gesture that lands
    // mid-slide still moves. A changed display topology never is followed.
    let settled = backend.state()?;
    if settled.display != initial.display || settled.ordered != initial.ordered {
        return Err(Failure::ContextChanged);
    }
    let (initial, target) = if settled.current == initial.current {
        (initial, target)
    } else {
        let Some(target) = settled.target(direction)? else {
            return Ok(Outcome::Boundary);
        };
        (settled, target)
    };
    backend.post(direction, gate)?;
    loop {
        let state = backend.state()?;
        if state.display != initial.display || state.ordered != initial.ordered {
            return Err(Failure::ContextChanged);
        }
        if state.current == target {
            return Ok(Outcome::Reached(target));
        }
        if state.current != initial.current {
            return Err(Failure::ContextChanged);
        }
        // Read BEFORE checking the deadline: a missed/coalesced notification
        // still gets one authoritative final query. Never resend on timeout.
        let Some(remaining) = CONFIRMATION_TIMEOUT
            .checked_sub(backend.elapsed())
            .filter(|remaining| !remaining.is_zero())
        else {
            return Err(Failure::TimedOut);
        };
        backend.wait_for_change(remaining);
    }
}

/// Sole owner of the desktop-switch lifecycle (`Idle` / posting / preparation).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DesktopSwitchPhase {
    Idle = 0,
    /// Frames may still post; preparation has not acknowledged yet.
    PostingPreparing = 1,
    /// Preparation released; the posting slot stays until [`SwitchSession`] drops.
    Posting = 2,
    /// A preparation worker survived a posting-slot timeout without output.
    StalledPreparation = 3,
}

static DESKTOP_SWITCH_PHASE: AtomicU8 = AtomicU8::new(DesktopSwitchPhase::Idle as u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DesktopSwitchTransition {
    Claim,
    PostAck,
    PreparationTimeout,
    StalledWorkerExit,
    EndPostingSession,
}

fn load_desktop_switch_phase() -> DesktopSwitchPhase {
    match DESKTOP_SWITCH_PHASE.load(Ordering::Acquire) {
        0 => DesktopSwitchPhase::Idle,
        1 => DesktopSwitchPhase::PostingPreparing,
        2 => DesktopSwitchPhase::Posting,
        _ => DesktopSwitchPhase::StalledPreparation,
    }
}

fn compare_transition(from: DesktopSwitchPhase, to: DesktopSwitchPhase) -> bool {
    DESKTOP_SWITCH_PHASE
        .compare_exchange(from as u8, to as u8, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

/// Sole writer of [`DESKTOP_SWITCH_PHASE`].
fn apply_desktop_switch_transition(transition: DesktopSwitchTransition) -> bool {
    match transition {
        DesktopSwitchTransition::Claim => compare_transition(
            DesktopSwitchPhase::Idle,
            DesktopSwitchPhase::PostingPreparing,
        ),
        DesktopSwitchTransition::PostAck => compare_transition(
            DesktopSwitchPhase::PostingPreparing,
            DesktopSwitchPhase::Posting,
        ),
        DesktopSwitchTransition::PreparationTimeout => compare_transition(
            DesktopSwitchPhase::PostingPreparing,
            DesktopSwitchPhase::StalledPreparation,
        ),
        DesktopSwitchTransition::StalledWorkerExit => compare_transition(
            DesktopSwitchPhase::StalledPreparation,
            DesktopSwitchPhase::Idle,
        ),
        DesktopSwitchTransition::EndPostingSession => match load_desktop_switch_phase() {
            DesktopSwitchPhase::Posting | DesktopSwitchPhase::PostingPreparing => {
                DESKTOP_SWITCH_PHASE.store(DesktopSwitchPhase::Idle as u8, Ordering::Release);
                true
            }
            _ => false,
        },
    }
}

#[cfg(test)]
pub(super) fn apply_desktop_switch_transition_for_test(
    transition: DesktopSwitchTransition,
) -> bool {
    apply_desktop_switch_transition(transition)
}

pub(super) trait DesktopSwitchClock {
    fn now(&self) -> Instant;
    fn sleep(&self, duration: Duration);
}

/// Claims the desktop-switch slot after any in-flight post finishes.
pub(super) fn claim_desktop_switch(
    clock: &impl DesktopSwitchClock,
    post_wait: Duration,
    post_poll: Duration,
) -> Option<SwitchSession> {
    if load_desktop_switch_phase() == DesktopSwitchPhase::StalledPreparation {
        return None;
    }
    let deadline = clock.now() + post_wait;
    loop {
        match load_desktop_switch_phase() {
            DesktopSwitchPhase::Posting | DesktopSwitchPhase::PostingPreparing => {
                if clock.now() >= deadline {
                    return None;
                }
                clock.sleep(post_poll);
            }
            DesktopSwitchPhase::StalledPreparation => return None,
            DesktopSwitchPhase::Idle => {
                if apply_desktop_switch_transition(DesktopSwitchTransition::Claim) {
                    return Some(SwitchSession);
                }
            }
        }
    }
}

/// Posting acknowledgement path: preparation must clear before the caller wakes.
pub(super) fn release_preparation_before_post_ack() {
    let _ = apply_desktop_switch_transition(DesktopSwitchTransition::PostAck);
}

/// A timed-out preparation that never posted still counts as unfinished work.
pub(super) fn stall_unfinished_preparation() {
    let _ = apply_desktop_switch_transition(DesktopSwitchTransition::PreparationTimeout);
}

/// End of a stalled worker; frees another gesture to try again.
pub(super) fn clear_stalled_preparation() {
    let _ = apply_desktop_switch_transition(DesktopSwitchTransition::StalledWorkerExit);
}

pub(super) struct SwitchSession;

impl Drop for SwitchSession {
    fn drop(&mut self) {
        let _ = apply_desktop_switch_transition(DesktopSwitchTransition::EndPostingSession);
    }
}

/// Generic single-flight guard for tests that model their own busy flag.
#[cfg(test)]
pub(super) struct Lease<'a>(&'a AtomicBool);

#[cfg(test)]
impl<'a> Lease<'a> {
    pub(super) fn acquire(busy: &'a AtomicBool) -> Option<Self> {
        busy.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| Self(busy))
    }
}

#[cfg(test)]
impl Drop for Lease<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[cfg(test)]
pub(super) fn reset_desktop_switch_for_test() {
    DESKTOP_SWITCH_PHASE.store(DesktopSwitchPhase::Idle as u8, Ordering::Release);
}

#[cfg(test)]
pub(super) fn desktop_switch_phase_for_test() -> DesktopSwitchPhase {
    load_desktop_switch_phase()
}

/// Serialises every test that drives the process-wide desktop-switch phase.
#[cfg(test)]
static DESKTOP_SWITCH_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Lock the desktop-switch phase for one test and reset it to `Idle`.
#[cfg(test)]
pub(super) fn lock_desktop_switch_for_test() -> std::sync::MutexGuard<'static, ()> {
    let guard = DESKTOP_SWITCH_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reset_desktop_switch_for_test();
    guard
}

/// Hold the posting slot as an in-flight post would, under the test lock.
#[cfg(test)]
#[cfg(target_os = "macos")]
pub(super) fn seize_posting_slot_for_test() -> (std::sync::MutexGuard<'static, ()>, SwitchSession) {
    let guard = lock_desktop_switch_for_test();
    DESKTOP_SWITCH_PHASE.store(DesktopSwitchPhase::Posting as u8, Ordering::Release);
    (guard, SwitchSession)
}

#[cfg(test)]
mod tests;
