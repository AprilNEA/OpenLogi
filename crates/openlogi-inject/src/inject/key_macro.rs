//! Plays a [`KeyMacro`]: posts each key edge of its timeline at its offset.
//!
//! `openlogi-core` decides *when* every edge happens; this module waits and
//! posts. It is platform-independent because it posts through the held-chord
//! owners ([`press_hold`] and [`press_hold_modifier`]): a macro's `down` is a
//! hold that the matching `up` drops, so a key a macro holds shares the
//! reference-counted ownership every other held chord uses, and is released
//! even if the player unwinds.
//!
//! One macro plays at a time. A trigger that arrives while a macro is playing
//! is dropped, not queued: a macro bound to a wheel fires once however many
//! events one turn of the wheel sends, and two macros can never interleave
//! their keys.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use openlogi_core::binding::{HeldKeys, KeyEdge, KeyMacro, MacroKey, MacroTimeline};

use super::{HeldChord, press_hold, press_hold_modifier};

/// The single-player rule: at most one [`Playing`] exists at a time.
struct PlayGate(AtomicBool);

impl PlayGate {
    const fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    /// Claim the player, or `None` while a macro is playing.
    fn try_begin(&'static self) -> Option<Playing> {
        self.0
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Playing(self))
    }
}

/// The claim on the player. Dropping it, on any path out of the player
/// thread, lets the next trigger play.
struct Playing(&'static PlayGate);

impl Drop for Playing {
    fn drop(&mut self) {
        self.0.0.store(false, Ordering::Release);
    }
}

static GATE: PlayGate = PlayGate::new();

/// Time as the player sees it, measured from the start of the macro.
trait Clock {
    fn now(&self) -> Duration;
    /// Wait about `duration`. Waking early or late are both fine: the player
    /// reads [`Self::now`] again.
    fn sleep(&mut self, duration: Duration);
    /// Whether the macro must end now, with edges still to come.
    fn stopped(&self) -> bool {
        false
    }
}

/// Where the player posts key edges.
trait Output {
    fn post(&mut self, key: &MacroKey, edge: KeyEdge);
}

/// Post every edge of `timeline` at its offset, then wait out the rest of
/// the macro's duration.
///
/// Every wait is to a deadline on the macro's own clock, never a gap after
/// the previous edge, so the time an edge takes to post is not added to
/// every edge after it. An edge whose deadline has already passed is posted
/// at once, and edges are never reordered.
///
/// A clock that reports [`Clock::stopped`] ends the run before the next edge;
/// releasing the keys still down is then up to the `output`'s owner.
fn run(timeline: &MacroTimeline, clock: &mut impl Clock, output: &mut impl Output) {
    for edge in timeline.edges() {
        if wait_until(clock, edge.at) == Waited::Stopped {
            return;
        }
        output.post(&edge.key, edge.edge);
    }
    wait_until(clock, timeline.duration());
}

/// How a wait for a deadline ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waited {
    Reached,
    Stopped,
}

fn wait_until(clock: &mut impl Clock, deadline: Duration) -> Waited {
    loop {
        if clock.stopped() {
            return Waited::Stopped;
        }
        let remaining = deadline.saturating_sub(clock.now());
        if remaining.is_zero() {
            return Waited::Reached;
        }
        clock.sleep(remaining);
    }
}

/// How close to a deadline the player stops sleeping and spins instead. A
/// sleep may overshoot by about a scheduler tick; the spin keeps an edge
/// within a fraction of a millisecond of its offset.
const SPIN_WINDOW: Duration = Duration::from_millis(1);

/// The longest single sleep, and so about how long a stop can take to be
/// noticed. A timed wait on a condition variable would notice at once, but
/// on Windows it is only as precise as the 15.6 ms system tick, which
/// `thread::sleep` is not bound to.
const STOP_POLL: Duration = Duration::from_millis(50);

struct SystemClock {
    start: Instant,
    stop: &'static AtomicBool,
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn sleep(&mut self, duration: Duration) {
        match duration.checked_sub(SPIN_WINDOW) {
            Some(coarse) if !coarse.is_zero() => std::thread::sleep(coarse.min(STOP_POLL)),
            _ => std::hint::spin_loop(),
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
}

/// The keys the macro holds down right now, each with the owner that
/// releases it. Dropping this releases whatever is left.
#[derive(Default)]
struct HeldOutputs {
    held: Vec<(MacroKey, HeldChord)>,
}

impl Output for HeldOutputs {
    fn post(&mut self, key: &MacroKey, edge: KeyEdge) {
        match edge {
            KeyEdge::Down => {
                let hold = match key {
                    MacroKey::Chord(combo) => press_hold(combo, HeldKeys::WholeChord),
                    MacroKey::Modifiers(mods) => press_hold_modifier(*mods),
                };
                self.held.push((key.clone(), hold));
            }
            KeyEdge::Up => {
                // The parser pairs every `up` with a `down`, so a miss here
                // means only that there is nothing to release.
                if let Some(position) = self.held.iter().position(|(held, _)| held == key) {
                    drop(self.held.remove(position));
                }
            }
        }
    }
}

/// Set once, by [`stop`]: ends the macro in progress and refuses later ones.
static STOP: AtomicBool = AtomicBool::new(false);

/// The latest player thread. Held while starting one, so [`stop`] cannot miss
/// a player that is just being spawned.
static PLAYER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

/// End the macro in progress, wait until the keys it holds are released, and
/// play no macro from here on. For a process about to exit: `process::exit`
/// ends the player thread without running the destructors that release keys.
pub(super) fn stop() {
    let player = {
        let mut player = PLAYER.lock().unwrap_or_else(PoisonError::into_inner);
        STOP.store(true, Ordering::Release);
        player.take()
    };
    if let Some(player) = player
        && player.join().is_err()
    {
        tracing::warn!("the macro player had panicked");
    }
}

/// Start playing `key_macro` on its own thread and return at once.
///
/// The caller is the action worker behind the input hook or a HID++ capture
/// session, and a macro can run for minutes. While a macro is playing, this
/// does nothing: see the module docs.
pub(super) fn play(key_macro: &KeyMacro) {
    let mut player = PLAYER.lock().unwrap_or_else(PoisonError::into_inner);
    if STOP.load(Ordering::Acquire) {
        return;
    }
    let Some(playing) = GATE.try_begin() else {
        tracing::debug!(
            label = key_macro.label(),
            "a macro is already playing: trigger ignored"
        );
        return;
    };
    let key_macro = key_macro.clone();
    let spawned = std::thread::Builder::new()
        .name("openlogi-macro".into())
        .spawn(move || {
            // Held for the whole run; unwinding drops it after the keys.
            let _playing = playing;
            let mut output = HeldOutputs::default();
            // Before the clock starts: what the output spends getting ready
            // must not come out of the first key's hold.
            super::prepare_key_output();
            let mut clock = SystemClock {
                start: Instant::now(),
                stop: &STOP,
            };
            run(key_macro.timeline(), &mut clock, &mut output);
        });
    match spawned {
        Ok(handle) => *player = Some(handle),
        // The closure, and the claim inside it, were dropped with the error.
        Err(error) => tracing::warn!(%error, "could not start the macro player thread"),
    }
}

/// The saved macros [`play_saved`] plays from, by name.
static LIBRARY: RwLock<BTreeMap<String, KeyMacro>> = RwLock::new(BTreeMap::new());

/// Replace the saved macros. A macro already playing keeps its own copy.
pub(super) fn set_library(library: BTreeMap<String, KeyMacro>) {
    *LIBRARY.write().unwrap_or_else(PoisonError::into_inner) = library;
}

/// The macro saved as `name`, if the library holds one.
fn saved(name: &str) -> Option<KeyMacro> {
    LIBRARY
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(name)
        .cloned()
}

/// [`play`] the macro saved as `name`. A name the library does not hold, as
/// after a hand edit removed the macro but left a binding, plays nothing.
pub(super) fn play_saved(name: &str) {
    if let Some(key_macro) = saved(name) {
        play(&key_macro);
    } else {
        tracing::warn!(name, "no saved macro has this name: nothing played");
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use super::*;

    fn timeline(source: &str) -> KeyMacro {
        source.parse().expect("a valid macro")
    }

    /// A clock that only moves when the player sleeps or the test moves it.
    #[derive(Clone, Default)]
    struct FakeClock {
        now: Rc<Cell<Duration>>,
        sleeps: Rc<RefCell<Vec<Duration>>>,
        /// Wake after this fraction of each requested sleep.
        wake_after_percent: u32,
    }

    impl FakeClock {
        fn exact() -> Self {
            Self {
                wake_after_percent: 100,
                ..Self::default()
            }
        }

        fn advance(&self, by: Duration) {
            self.now.set(self.now.get() + by);
        }
    }

    impl Clock for FakeClock {
        fn now(&self) -> Duration {
            self.now.get()
        }

        fn sleep(&mut self, duration: Duration) {
            self.sleeps.borrow_mut().push(duration);
            // Always move a little, so a short wake still ends.
            let slept = (duration * self.wake_after_percent / 100).max(Duration::from_micros(1));
            self.advance(slept);
        }
    }

    /// Records each edge with the time it was posted, and takes
    /// `post_cost` to post it.
    struct Posted {
        clock: FakeClock,
        post_cost: Duration,
        edges: Vec<(Duration, String, KeyEdge)>,
    }

    impl Posted {
        fn on(clock: &FakeClock) -> Self {
            Self {
                clock: clock.clone(),
                post_cost: Duration::ZERO,
                edges: Vec::new(),
            }
        }
    }

    impl Output for Posted {
        fn post(&mut self, key: &MacroKey, edge: KeyEdge) {
            self.edges.push((self.clock.now(), key.to_string(), edge));
            self.clock.advance(self.post_cost);
        }
    }

    /// Stamps each edge with the real time it was posted.
    struct Stamps {
        start: Instant,
        at: Vec<Duration>,
    }

    impl Output for Stamps {
        fn post(&mut self, _key: &MacroKey, _edge: KeyEdge) {
            self.at.push(self.start.elapsed());
        }
    }

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    fn expected(key_macro: &KeyMacro) -> Vec<(Duration, String, KeyEdge)> {
        key_macro
            .timeline()
            .edges()
            .iter()
            .map(|edge| (edge.at, edge.key.to_string(), edge.edge))
            .collect()
    }

    #[test]
    fn every_edge_is_posted_at_its_offset_and_the_macro_lasts_its_duration() {
        let key_macro =
            timeline("tap 4 hold=30\nwait 100\ntap Up hold=40 delay=50\ntap Up\nwait 25");
        let mut clock = FakeClock::exact();
        let mut output = Posted::on(&clock);
        run(key_macro.timeline(), &mut clock, &mut output);
        assert_eq!(
            output.edges,
            [
                (ms(0), "4".to_string(), KeyEdge::Down),
                (ms(30), "4".to_string(), KeyEdge::Up),
                (ms(130), "Up".to_string(), KeyEdge::Down),
                (ms(170), "Up".to_string(), KeyEdge::Up),
                (ms(220), "Up".to_string(), KeyEdge::Down),
                (ms(260), "Up".to_string(), KeyEdge::Up),
            ]
        );
        assert_eq!(clock.now(), ms(285), "the trailing wait is waited out");
        assert_eq!(
            *clock.sleeps.borrow(),
            [ms(30), ms(100), ms(40), ms(50), ms(40), ms(25)],
            "edges that share a deadline need no sleep between them"
        );
    }

    #[test]
    fn the_time_an_edge_takes_to_post_does_not_push_later_edges_back() {
        let key_macro = timeline("tap A hold=20 delay=20\ntap B hold=20 delay=20\ntap C hold=20");
        let mut clock = FakeClock::exact();
        let mut output = Posted::on(&clock);
        output.post_cost = ms(3);
        run(key_macro.timeline(), &mut clock, &mut output);
        assert_eq!(output.edges, expected(&key_macro));
        assert_eq!(*clock.sleeps.borrow(), [ms(17); 5]);
    }

    #[test]
    fn waking_early_never_posts_an_edge_before_its_offset() {
        let key_macro = timeline("tap A hold=40 delay=60\ndown Shift delay=10\ntap B hold=7");
        let mut clock = FakeClock {
            wake_after_percent: 35,
            ..FakeClock::default()
        };
        let mut output = Posted::on(&clock);
        run(key_macro.timeline(), &mut clock, &mut output);
        let posted: Vec<_> = output
            .edges
            .iter()
            .map(|(_, key, edge)| (key.clone(), *edge))
            .collect();
        let planned: Vec<_> = expected(&key_macro)
            .into_iter()
            .map(|(_, key, edge)| (key, edge))
            .collect();
        assert_eq!(posted, planned);
        for ((posted_at, key, _), (planned_at, ..)) in output.edges.iter().zip(expected(&key_macro))
        {
            assert!(
                *posted_at >= planned_at,
                "{key} posted at {posted_at:?}, before {planned_at:?}"
            );
            assert!(
                posted_at.saturating_sub(planned_at) < ms(1),
                "{key} posted at {posted_at:?}, long after {planned_at:?}"
            );
        }
    }

    #[test]
    fn a_player_that_falls_behind_posts_the_overdue_edges_at_once_and_in_order() {
        let key_macro = timeline("tap A hold=10 delay=10\ntap B hold=10 delay=10\ntap C hold=10");
        let mut clock = FakeClock::exact();
        let mut output = Posted::on(&clock);
        // The first post stalls for longer than the next three deadlines.
        output.post_cost = ms(35);
        run(key_macro.timeline(), &mut clock, &mut output);
        let keys: Vec<_> = output
            .edges
            .iter()
            .map(|(_, key, edge)| (key.as_str(), *edge))
            .collect();
        assert_eq!(
            keys,
            [
                ("A", KeyEdge::Down),
                ("A", KeyEdge::Up),
                ("B", KeyEdge::Down),
                ("B", KeyEdge::Up),
                ("C", KeyEdge::Down),
                ("C", KeyEdge::Up),
            ]
        );
        assert!(
            clock.sleeps.borrow().is_empty(),
            "an overdue edge is not waited for"
        );
    }

    #[test]
    fn keys_a_macro_leaves_down_are_released_by_its_last_edges() {
        let key_macro = timeline("down Ctrl delay=5\ndown A delay=5\nwait 10");
        let mut clock = FakeClock::exact();
        let mut output = Posted::on(&clock);
        run(key_macro.timeline(), &mut clock, &mut output);
        assert_eq!(
            output.edges,
            [
                (ms(0), "Ctrl".to_string(), KeyEdge::Down),
                (ms(5), "A".to_string(), KeyEdge::Down),
                (ms(20), "A".to_string(), KeyEdge::Up),
                (ms(20), "Ctrl".to_string(), KeyEdge::Up),
            ]
        );
    }

    #[test]
    fn a_trigger_is_refused_while_a_macro_plays_and_accepted_after_it_ends() {
        static GATE: PlayGate = PlayGate::new();
        let playing = GATE.try_begin().expect("an idle player accepts a trigger");
        assert!(
            GATE.try_begin().is_none() && GATE.try_begin().is_none(),
            "every trigger during the run is dropped, however many arrive"
        );
        drop(playing);
        let again = GATE.try_begin().expect("the next trigger plays");
        assert!(GATE.try_begin().is_none());
        drop(again);
    }

    #[test]
    fn a_player_that_panics_still_frees_the_player() {
        static GATE: PlayGate = PlayGate::new();
        let playing = GATE.try_begin().expect("an idle player accepts a trigger");
        let crashed = std::thread::spawn(move || {
            let _playing = playing;
            panic!("the player thread died");
        })
        .join();
        assert!(crashed.is_err());
        assert!(GATE.try_begin().is_some());
    }

    #[test]
    fn the_real_clock_keeps_edges_close_to_their_offsets() {
        static STOP: AtomicBool = AtomicBool::new(false);
        let key_macro = timeline("tap A hold=15 delay=20\ntap B hold=15 delay=20\ntap C hold=15");
        let start = Instant::now();
        let mut clock = SystemClock { start, stop: &STOP };
        let mut output = Stamps {
            start,
            at: Vec::new(),
        };
        run(key_macro.timeline(), &mut clock, &mut output);
        for (posted, edge) in output.at.iter().zip(key_macro.timeline().edges()) {
            assert!(*posted >= edge.at, "{posted:?} is before {:?}", edge.at);
            // Generous: a loaded CI machine may deschedule the test thread.
            assert!(
                posted.saturating_sub(edge.at) < ms(15),
                "{posted:?} is long after {:?}",
                edge.at
            );
        }
    }

    #[test]
    fn a_stop_ends_a_long_wait_without_posting_the_edges_after_it() {
        static STOP: AtomicBool = AtomicBool::new(false);
        let player = std::thread::spawn(|| {
            let key_macro = timeline("down Shift\nwait 60s\nup Shift");
            let start = Instant::now();
            let mut clock = SystemClock { start, stop: &STOP };
            let mut output = Stamps {
                start,
                at: Vec::new(),
            };
            run(key_macro.timeline(), &mut clock, &mut output);
            (output.at.len(), start.elapsed())
        });
        std::thread::sleep(ms(100));
        STOP.store(true, Ordering::Release);
        let (posted, took) = player.join().expect("the player ends");
        assert_eq!(posted, 1, "only the press was posted");
        assert!(took < Duration::from_secs(10), "stopped after {took:?}");
    }

    #[test]
    fn a_saved_macro_is_found_by_name_until_the_library_is_replaced() {
        let greet: KeyMacro = "tap H".parse().expect("valid macro");
        set_library(BTreeMap::from([("Greet".to_string(), greet.clone())]));
        assert_eq!(saved("Greet"), Some(greet));
        assert_eq!(saved("greet"), None, "names are matched exactly");
        set_library(BTreeMap::new());
        assert_eq!(saved("Greet"), None);
        // A name the library lacks plays nothing and does not panic.
        play_saved("Greet");
    }
}
