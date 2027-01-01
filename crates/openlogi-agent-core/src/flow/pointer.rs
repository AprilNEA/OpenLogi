//! Flow's pointer thread: the one place that reads and moves the cursor.
//!
//! The OS hook callback must never wait, so it only marks the pointer as
//! moved and wakes this thread through a [`PointerWaker`]. The thread then
//! asks the session's [`PointerProbe`] once per wake what it sees, feeds the edge
//! detector, and reports each crossing to the Flow runtime without waiting for
//! it. A session that decides on its own that the cursor left skips the detector.
//! The hook reports motion before the desktop applies it, so the thread asks once
//! more [`MOTION_SETTLE`] after the last motion. A cursor resting on an edge sends
//! no motion, so the thread also wakes itself when a pending dwell is due.
//!
//! Every [`GEOMETRY_REFRESH`] it reads the display layout again. It replaces the
//! edges, and tells the session which of them to watch, only when the layout
//! changed. It also places the cursor when a handoff arrives, so one thread reads
//! and moves the cursor in one coordinate space, and tells [`ModifierKeys`] when
//! the keyboard is free to leave.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, TryRecvError};
use std::thread::{self, JoinHandle, Thread};
use std::time::{Duration, Instant};

use openlogi_core::config::FlowEdge;
use openlogi_hook::{
    DesktopPoint, EdgeSegment, ExposedEdges, KeyModifiers, PointerProbe, PointerState, Sighting,
    WarpError, connect_pointer_probe,
};
use tokio::sync::{mpsc as async_mpsc, oneshot, watch};
use tracing::{debug, warn};

use super::edge::{ArmedSides, EdgeCrossing, EdgeDetector, EdgeDetectorParams, EntrySpot};
use super::handoff::LATE_ARRIVAL;

pub(crate) const GEOMETRY_REFRESH: Duration = Duration::from_secs(2);
/// The hook reports motion before the desktop applies it, and on Linux before
/// it sends the movement back through uinput, so the read a motion wakes can
/// see the old position. A read this long after the last motion sees where the
/// cursor stopped.
const MOTION_SETTLE: Duration = Duration::from_millis(50);
/// Exceeds the detector's 1 px contact tolerance, so an arrival cannot cross
/// straight back.
const ENTRY_INSET: f64 = 2.0;
/// A mouse that reconnects sends the motion it gathered meanwhile within a few
/// reports: 900 to 4900 px on a Bolt receiver (#1882). A hand covers less than
/// [`ARRIVAL_REACH`] in this time.
const ARRIVAL_BURST: Duration = Duration::from_millis(50);
const ARRIVAL_REACH: f64 = 300.0;
/// Includes the read that follows the last wake of the burst: only then has the
/// desktop caught up for certain.
const ARRIVAL_HOLD: Duration = ARRIVAL_BURST.saturating_add(MOTION_SETTLE);
/// A desktop with whole pixels rounds both coordinates of the entry point. Less than
/// one pixel, because from some entry points the edge is only one pixel away.
const PLACEMENT_ERROR: f64 = 0.75;
/// No session announces that a modifier came up to a process without focus.
const MODIFIER_POLL: Duration = Duration::from_millis(10);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PointerSettings {
    /// [`ArmedSides::NONE`] stops detection.
    pub(crate) sides: ArmedSides,
    /// Whether Control must be held for a crossing.
    pub(crate) require_modifier: bool,
}

enum Command {
    Configure(PointerSettings),
    Place(EntrySpot),
    /// Answered once no modifier is held.
    AwaitRelease(oneshot::Sender<()>),
    Stop,
}

/// Never blocks, so the OS hook callback may call it.
#[derive(Clone, Debug)]
pub(crate) struct PointerWaker {
    moved: Arc<AtomicBool>,
    thread: Thread,
}

impl PointerWaker {
    pub(crate) fn moved(&self) {
        // Only the first motion since the last sample needs to wake the
        // thread; later ones fold into the same sample.
        if !self.moved.swap(true, Ordering::AcqRel) {
            self.thread.unpark();
        }
    }
}

/// Asks the pointer thread about the modifier keys.
#[derive(Clone, Debug)]
pub(crate) struct ModifierKeys {
    commands: mpsc::Sender<Command>,
    thread: Thread,
}

impl ModifierKeys {
    /// Returns once no modifier is held, and at once in a session that cannot
    /// tell. Dropping the future ends the wait.
    pub(crate) async fn released(&self) {
        let (released, answer) = oneshot::channel();
        // A thread that has exited drops the sender, which ends the wait too.
        let _ = self.commands.send(Command::AwaitRelease(released));
        self.thread.unpark();
        let _ = answer.await;
    }
}

/// Dropping the handle asks the thread to stop without waiting for it;
/// [`Self::stop`] also waits.
pub(crate) struct PointerThread {
    commands: mpsc::Sender<Command>,
    waker: PointerWaker,
    join: Option<JoinHandle<()>>,
}

impl PointerThread {
    /// With `probe` off the thread has no pointer at all, as in a session that has
    /// no probe. It then exits and drops `crossings`. `sees_edges` tells whether
    /// the session can see the cursor reach an edge, first when the thread knows
    /// and then on every change.
    pub(crate) fn start(
        probe: bool,
        crossings: async_mpsc::Sender<EdgeCrossing>,
        sees_edges: watch::Sender<bool>,
    ) -> std::io::Result<Self> {
        let connect = move |waker: PointerWaker| {
            probe
                .then(|| connect_pointer_probe(Arc::new(move || waker.moved())))
                .flatten()
        };
        Self::spawn_with(connect, crossings, sees_edges)
    }

    pub(in crate::flow) fn spawn_with(
        connect: impl FnOnce(PointerWaker) -> Option<Box<dyn PointerProbe>> + Send + 'static,
        crossings: async_mpsc::Sender<EdgeCrossing>,
        sees_edges: watch::Sender<bool>,
    ) -> std::io::Result<Self> {
        let (commands, receiver) = mpsc::channel();
        let moved = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&moved);
        let join = thread::Builder::new()
            .name("openlogi-flow-pointer".to_owned())
            .spawn(move || {
                let waker = PointerWaker {
                    moved: Arc::clone(&flag),
                    thread: thread::current(),
                };
                let Some(probe) = connect(waker) else {
                    let _ = sees_edges.send(false);
                    warn!("Flow cannot read the pointer in this session; edge handoff is off");
                    return;
                };
                run(probe, &receiver, &flag, &crossings, &sees_edges);
            })?;
        let waker = PointerWaker {
            moved,
            thread: join.thread().clone(),
        };
        Ok(Self {
            commands,
            waker,
            join: Some(join),
        })
    }

    pub(crate) fn waker(&self) -> PointerWaker {
        self.waker.clone()
    }

    pub(crate) fn modifier_keys(&self) -> ModifierKeys {
        ModifierKeys {
            commands: self.commands.clone(),
            thread: self.waker.thread.clone(),
        }
    }

    pub(crate) fn configure(&self, settings: PointerSettings) {
        self.send(Command::Configure(settings));
    }

    pub(crate) fn place(&self, entry: EntrySpot) {
        self.send(Command::Place(entry));
    }

    /// Blocks for at most one pointer query.
    pub(crate) fn stop(mut self) {
        self.send(Command::Stop);
        if let Some(join) = self.join.take()
            && join.join().is_err()
        {
            warn!("Flow pointer thread panicked");
        }
    }

    fn send(&self, command: Command) {
        // A thread that could not open the pointer has exited; its commands
        // have nowhere to go.
        let _ = self.commands.send(command);
        self.waker.thread.unpark();
    }
}

impl Drop for PointerThread {
    fn drop(&mut self) {
        if self.join.is_some() {
            self.send(Command::Stop);
        }
    }
}

fn run(
    probe: Box<dyn PointerProbe>,
    commands: &mpsc::Receiver<Command>,
    moved: &AtomicBool,
    crossings: &async_mpsc::Sender<EdgeCrossing>,
    sees_edges: &watch::Sender<bool>,
) {
    let epoch = Instant::now();
    let mut state = PointerLoop::new(probe, Duration::ZERO);
    let _ = sees_edges.send(state.sees_edges);
    let mut settle_at = None;
    loop {
        loop {
            match commands.try_recv() {
                Ok(Command::Configure(settings)) => state.configure(settings),
                Ok(Command::Place(entry)) => state.place(&entry, epoch.elapsed()),
                Ok(Command::AwaitRelease(released)) => state.awaiting_release.push(released),
                Ok(Command::Stop) | Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => break,
            }
        }
        let now = epoch.elapsed();
        state.refresh(now);
        sees_edges.send_if_modified(|seen| std::mem::replace(seen, state.sees_edges) != *seen);
        let motion = moved.swap(false, Ordering::AcqRel);
        let settled = settle_at.is_some_and(|due| due <= now);
        // Each motion pushes the follow-up read back, so a burst of motion
        // ends with one read after the desktop has caught up.
        if motion {
            settle_at = Some(now + MOTION_SETTLE);
        } else if settled {
            settle_at = None;
        }
        let sample_due = state.next_sample().is_some_and(|due| due <= now);
        if (motion || settled || sample_due)
            && let Some(crossing) = state.sample(now)
            && crossings.try_send(crossing).is_err()
        {
            debug!("the Flow runtime is busy; dropped an edge crossing");
        }
        let modifiers_due = state.answer_release().then(|| now + MODIFIER_POLL);
        // A wake that lands between the swap and the park leaves a token, so
        // the park returns at once.
        let wake_at = [state.next_sample(), settle_at, modifiers_due]
            .into_iter()
            .flatten()
            .fold(state.next_refresh(), Duration::min);
        thread::park_timeout(wake_at.saturating_sub(epoch.elapsed()));
    }
}

/// A mouse on its way here.
#[derive(Clone, Copy, Default)]
enum Arrival {
    #[default]
    Over,
    /// The cursor waits at `entry` for it, for as long as the transfer does. Motion
    /// after that is another mouse's.
    Waiting {
        entry: DesktopPoint,
        until: Duration,
    },
    /// It moves the cursor. For [`ARRIVAL_HOLD`] that can be motion it gathered on
    /// the way.
    Holding {
        entry: DesktopPoint,
        since: Duration,
    },
}

fn distance(from: DesktopPoint, to: DesktopPoint) -> f64 {
    (to.x - from.x).hypot(to.y - from.y)
}

/// Where a cursor at `position` belongs when it went further than `reach` from
/// `entry`.
fn held_back(entry: DesktopPoint, position: DesktopPoint, reach: f64) -> Option<DesktopPoint> {
    let share = reach / distance(entry, position);
    (share < 1.0).then_some(DesktopPoint {
        x: entry.x + (position.x - entry.x) * share,
        y: entry.y + (position.y - entry.y) * share,
    })
}

/// Time is a duration from the thread's own epoch, passed in so tests control
/// it.
struct PointerLoop {
    probe: Box<dyn PointerProbe>,
    params: EdgeDetectorParams,
    settings: PointerSettings,
    /// The last layout the session showed.
    edges: ExposedEdges,
    /// Whether the session showed its displays when last asked.
    sees_edges: bool,
    detector: EdgeDetector,
    arrival: Arrival,
    gate_open: bool,
    warned_unreadable_keys: bool,
    awaiting_release: Vec<oneshot::Sender<()>>,
    next_refresh: Duration,
}

impl PointerLoop {
    fn new(probe: Box<dyn PointerProbe>, now: Duration) -> Self {
        let params = EdgeDetectorParams::default();
        let mut state = Self {
            probe,
            params,
            settings: PointerSettings::default(),
            edges: ExposedEdges::default(),
            sees_edges: false,
            detector: EdgeDetector::new(ExposedEdges::default(), ArmedSides::NONE, params),
            arrival: Arrival::Over,
            gate_open: true,
            warned_unreadable_keys: false,
            awaiting_release: Vec::new(),
            next_refresh: now + GEOMETRY_REFRESH,
        };
        state.read_layout();
        state
    }

    fn configure(&mut self, settings: PointerSettings) {
        let rearm = settings.sides != self.settings.sides;
        self.settings = settings;
        if rearm {
            self.detector = EdgeDetector::new(self.edges.clone(), settings.sides, self.params);
            self.arm();
        }
    }

    fn arm(&mut self) {
        let armed: Vec<EdgeSegment> = self
            .edges
            .segments()
            .iter()
            .copied()
            .filter(|segment| self.settings.sides.contains(segment.side()))
            .collect();
        self.probe.arm(&armed);
    }

    const fn next_refresh(&self) -> Duration {
        self.next_refresh
    }

    /// When to sample next without motion: a cursor at rest can have to cross, or
    /// to stop being held back.
    fn next_sample(&self) -> Option<Duration> {
        match self.arrival {
            Arrival::Holding { since, .. } => Some(since + ARRIVAL_HOLD),
            Arrival::Over | Arrival::Waiting { .. } => self.detector.dwell_deadline(),
        }
    }

    fn refresh(&mut self, now: Duration) {
        if now < self.next_refresh {
            return;
        }
        self.next_refresh = now + GEOMETRY_REFRESH;
        self.read_layout();
    }

    fn read_layout(&mut self) {
        let edges = ExposedEdges::from_displays(&self.probe.displays());
        self.sees_edges = !edges.segments().is_empty();
        // Keep the last layout while there is none: it is most likely still the
        // layout when the session answers again.
        if !self.sees_edges || edges == self.edges {
            return;
        }
        self.edges = edges;
        self.detector.set_edges(self.edges.clone());
        self.arm();
    }

    fn sample(&mut self, now: Duration) -> Option<EdgeCrossing> {
        if self.arrives(now) || self.settings.sides == ArmedSides::NONE {
            return None;
        }
        let Some(sighting) = self.probe.observe() else {
            // Without a position the approach cannot continue, and a pending
            // dwell must not keep the thread waking for it.
            self.detector.forget_approach();
            return None;
        };
        match sighting {
            Sighting::At(state) => {
                if !self.gate(state.modifiers) {
                    return None;
                }
                self.detector.update(state.position, now)
            }
            Sighting::OffEdges => {
                self.detector.leave_edges();
                None
            }
            Sighting::Crossed { side, state } => {
                if !self.gate(state.modifiers) {
                    return None;
                }
                self.detector.crossing_at(side, state.position)
            }
        }
    }

    /// Returns whether the mouse is still arriving. Its first motion is no
    /// approach to an edge, and must not carry the cursor across the screen.
    fn arrives(&mut self, now: Duration) -> bool {
        let arrival = std::mem::take(&mut self.arrival);
        let (entry, since) = match arrival {
            Arrival::Over => return false,
            Arrival::Waiting { until, .. } if now >= until => return false,
            Arrival::Waiting { entry, .. } => (entry, now),
            Arrival::Holding { entry, since } => (entry, since),
        };
        let Some(Sighting::At(PointerState { position, .. })) = self.probe.observe() else {
            return false;
        };
        if matches!(arrival, Arrival::Waiting { .. })
            && distance(entry, position) <= PLACEMENT_ERROR
        {
            self.arrival = arrival;
            return true;
        }
        let moving = now.saturating_sub(since);
        // Further with time, so a hand that goes on is never held back. The sample
        // that ends the hold counts too: the jump can show only then.
        let reach = ARRIVAL_REACH * moving.div_duration_f64(ARRIVAL_BURST).max(1.0);
        if let Some(nearer) = held_back(entry, position, reach) {
            let displays = self.probe.displays();
            let on_display = |point: &DesktopPoint| {
                displays.iter().any(|display| {
                    (display.x..display.x + display.width).contains(&point.x)
                        && (display.y..display.y + display.height).contains(&point.y)
                })
            };
            // The display of the entry point can be gone by now.
            let Some(target) = [nearer, entry].into_iter().find(on_display) else {
                return false;
            };
            if let Err(error) = self.probe.warp(target) {
                debug!(%error, "Flow could not hold the cursor back");
            }
        }
        if moving >= ARRIVAL_HOLD {
            return false;
        }
        self.arrival = Arrival::Holding { entry, since };
        true
    }

    /// Returns whether somebody still waits for a modifier to come up.
    fn answer_release(&mut self) -> bool {
        self.awaiting_release.retain(|waiting| !waiting.is_closed());
        if self.awaiting_release.is_empty() {
            return false;
        }
        if self
            .probe
            .modifiers()
            .is_some_and(|modifiers| !modifiers.is_empty())
        {
            return true;
        }
        for waiting in self.awaiting_release.drain(..) {
            let _ = waiting.send(());
        }
        false
    }

    /// Whether the held keys allow a crossing.
    fn gate(&mut self, modifiers: Option<KeyModifiers>) -> bool {
        if self.settings.require_modifier && modifiers.is_none() && !self.warned_unreadable_keys {
            self.warned_unreadable_keys = true;
            warn!("Flow cannot read Control in this session, so require_modifier stops every edge");
        }
        let open =
            !self.settings.require_modifier || modifiers.is_some_and(|modifiers| modifiers.control);
        if !open && self.gate_open {
            // Forget an approach made with Control held, so releasing and
            // pressing it again cannot complete a stale dwell.
            self.detector.forget_approach();
        }
        self.gate_open = open;
        open
    }

    fn place(&mut self, entry: &EntrySpot, now: Duration) {
        // A session that just became usable has not shown its layout yet, and
        // the entry point must not come from an outdated one.
        self.read_layout();
        if !self.sees_edges {
            warn!("the session does not show its displays; the cursor stays");
            return;
        }
        let Some(target) = entry_position(&self.edges, entry) else {
            warn!("no exposed display edge for the Flow entry point; the cursor stays");
            return;
        };
        match self.probe.warp(target) {
            // The cursor comes back from another computer: the crossing that took it
            // there is over, and the jump is not motion.
            Ok(()) => {
                self.detector.leave_edges();
                self.arrival = Arrival::Waiting {
                    entry: target,
                    until: now + LATE_ARRIVAL,
                };
            }
            Err(error @ WarpError::Unsupported) => debug!(%error, "the cursor stays"),
            Err(error) => warn!(%error, "Flow could not place the cursor"),
        }
    }
}

/// `t` is mapped with the detector's rule: a proportion of the side's
/// cumulative exposed length, in [`ExposedEdges::for_side`] order. The point
/// lands [`ENTRY_INSET`] inside the display and at least as far from either
/// end of its segment, so it touches no edge: at a corner, the neighboring
/// edge could otherwise start a dwell toward another peer.
fn entry_position(edges: &ExposedEdges, entry: &EntrySpot) -> Option<DesktopPoint> {
    let side = entry.side();
    let segments: Vec<_> = edges.for_side(side).copied().collect();
    let total: f64 = segments.iter().map(|segment| segment.length()).sum();
    if total <= 0.0 {
        return None;
    }
    let mut remaining = entry.fraction() * total;
    let mut chosen = *segments.last()?;
    let mut offset = chosen.length();
    for segment in &segments {
        let length = segment.length();
        if remaining <= length {
            chosen = *segment;
            offset = remaining;
            break;
        }
        remaining -= length;
    }
    let along = if chosen.length() > 2.0 * ENTRY_INSET {
        (chosen.start() + offset).clamp(chosen.start() + ENTRY_INSET, chosen.end() - ENTRY_INSET)
    } else {
        f64::midpoint(chosen.start(), chosen.end())
    };
    let across = match side {
        FlowEdge::Left | FlowEdge::Top => chosen.coordinate() + ENTRY_INSET,
        FlowEdge::Right | FlowEdge::Bottom => chosen.coordinate() - ENTRY_INSET,
    };
    Some(match side {
        FlowEdge::Left | FlowEdge::Right => DesktopPoint {
            x: across,
            y: along,
        },
        FlowEdge::Top | FlowEdge::Bottom => DesktopPoint {
            x: along,
            y: across,
        },
    })
}

#[cfg(test)]
mod tests;
