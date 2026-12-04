use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use super::*;

fn with_desktop_switch_tests(f: impl FnOnce()) {
    let _guard = lock_desktop_switch_for_test();
    f();
}

fn run_test(backend: &mut Fake, direction: Direction, gate: PostGate) -> Result<Outcome, Failure> {
    run(backend, direction, gate)
}

fn state(current: u64) -> SpaceState {
    SpaceState {
        display: "second-display".into(),
        current,
        ordered: vec![91, 7, 42],
    }
}

struct Fake {
    states: VecDeque<Result<SpaceState, Failure>>,
    posts: Vec<Direction>,
    events: Rc<RefCell<Vec<&'static str>>>,
    elapsed: Duration,
    waits: usize,
    post_result: Result<(), Failure>,
}

impl Fake {
    fn new(states: impl IntoIterator<Item = SpaceState>) -> Self {
        Self {
            states: states.into_iter().map(Ok).collect(),
            posts: vec![],
            events: Rc::default(),
            elapsed: Duration::ZERO,
            waits: 0,
            post_result: Ok(()),
        }
    }
}

impl Backend for Fake {
    fn state(&mut self) -> Result<SpaceState, Failure> {
        self.events.borrow_mut().push("state");
        self.states.pop_front().expect("unexpected query")
    }
    fn post(&mut self, direction: Direction, gate: PostGate) -> Result<(), Failure> {
        self.post_result?;
        gate.commit(|| {
            self.events.borrow_mut().push("post");
            self.posts.push(direction);
        })
    }
    fn elapsed(&self) -> Duration {
        self.elapsed
    }
    fn wait_for_change(&mut self, remaining: Duration) {
        self.waits += 1;
        // First wake can be an unrelated notification, second is the deadline.
        self.elapsed += if self.waits == 1 {
            Duration::from_millis(10)
        } else {
            confirmation_wake(remaining)
        };
    }
}

#[test]
fn neighbors_use_display_order_not_numeric_ids_and_do_not_wrap() {
    for (current, direction, target) in [
        (7, Direction::Next, Some(42)),
        (7, Direction::Previous, Some(91)),
        (91, Direction::Previous, None),
        (42, Direction::Next, None),
    ] {
        assert_eq!(state(current).target(direction), Ok(target));
    }
    assert_eq!(Direction::Previous.sign().to_bits(), (-1.0_f64).to_bits());
    assert_eq!(Direction::Next.sign().to_bits(), 1.0_f64.to_bits());
}

#[test]
fn boundary_or_invalid_snapshot_never_posts() {
    let _lock = lock_desktop_switch_for_test();
    let mut invalid = state(7);
    invalid.ordered.push(7);
    for snapshot in [invalid, state(0), state(999)] {
        let mut backend = Fake::new([snapshot]);
        assert_eq!(
            run_test(&mut backend, Direction::Next, PostGate::for_test()),
            Err(Failure::Unavailable)
        );
        assert!(backend.posts.is_empty());
    }
    let mut backend = Fake::new([state(42)]);
    assert_eq!(
        run_test(&mut backend, Direction::Next, PostGate::for_test()),
        Ok(Outcome::Boundary)
    );
    assert!(backend.posts.is_empty());
}

#[test]
fn synchronous_completion_before_wait_is_not_lost() {
    let _lock = lock_desktop_switch_for_test();
    let mut backend = Fake::new([state(7), state(7), state(91)]);
    let events = Rc::clone(&backend.events);
    assert_eq!(
        run_test(&mut backend, Direction::Previous, PostGate::for_test()),
        Ok(Outcome::Reached(91))
    );
    assert_eq!(*events.borrow(), ["state", "state", "post", "state"]);
    assert_eq!(backend.posts, [Direction::Previous]);
    assert_eq!(backend.waits, 0);
}

#[test]
fn unrelated_notification_is_not_success_and_final_query_handles_missed_notification() {
    let _lock = lock_desktop_switch_for_test();
    let mut backend = Fake::new([state(7), state(7), state(7), state(7), state(42)]);
    assert_eq!(
        run_test(&mut backend, Direction::Next, PostGate::for_test()),
        Ok(Outcome::Reached(42))
    );
    assert_eq!(backend.posts, [Direction::Next]);
    assert_eq!(backend.waits, 2);
}

#[test]
fn timeout_never_resends() {
    let _lock = lock_desktop_switch_for_test();
    let stuck = std::iter::repeat_n(state(7), 150).collect::<Vec<_>>();
    let mut backend = Fake::new(stuck);
    assert_eq!(
        run_test(&mut backend, Direction::Next, PostGate::for_test()),
        Err(Failure::TimedOut)
    );
    assert_eq!(backend.posts, [Direction::Next]);
}

#[test]
fn preparation_race_follows_the_newest_space_instead_of_abandoning() {
    let _lock = lock_desktop_switch_for_test();
    // A previous switch was still settling: its Space change must re-target this
    // gesture, not cancel it.
    let mut backend = Fake::new([state(7), state(91), state(7)]);
    assert_eq!(
        run_test(&mut backend, Direction::Next, PostGate::for_test()),
        Ok(Outcome::Reached(7))
    );
    assert_eq!(backend.posts, [Direction::Next]);
    let mut backend = Fake::new([state(7), state(7)]);
    backend.post_result = Err(Failure::ContextChanged);
    assert_eq!(
        run_test(&mut backend, Direction::Next, PostGate::for_test()),
        Err(Failure::ContextChanged)
    );
    let mut backend = Fake::new([state(7), state(7)]);
    let (expired, _wait) = PostGate::new(Instant::now());
    assert_eq!(
        run_test(&mut backend, Direction::Next, expired),
        Err(Failure::TimedOut)
    );
    assert!(backend.posts.is_empty());
}

#[test]
fn wrong_display_topology_change_or_opposite_switch_is_not_success() {
    let _lock = lock_desktop_switch_for_test();
    let mut other = state(42);
    other.display = "first-display".into();
    let mut reordered = state(42);
    reordered.ordered.swap(0, 2);
    for observed in [other, reordered, state(91)] {
        let mut backend = Fake::new([state(7), state(7), observed]);
        assert_eq!(
            run_test(&mut backend, Direction::Next, PostGate::for_test()),
            Err(Failure::ContextChanged)
        );
        assert_eq!(backend.posts.len(), 1);
    }
}

#[test]
fn native_failure_stops_without_keyboard_fallback() {
    let _lock = lock_desktop_switch_for_test();
    let mut backend = Fake::new([state(7), state(7)]);
    backend.post_result = Err(Failure::PostFailed);
    assert_eq!(
        run_test(&mut backend, Direction::Next, PostGate::for_test()),
        Err(Failure::PostFailed)
    );
    assert!(backend.posts.is_empty());
    let mut backend = Fake::new([]);
    backend.states.push_back(Err(Failure::Unavailable));
    assert_eq!(
        run_test(&mut backend, Direction::Next, PostGate::for_test()),
        Err(Failure::Unavailable)
    );
    assert!(backend.posts.is_empty());
}

#[test]
fn only_one_transaction_can_run_and_drop_releases_the_slot() {
    let busy = AtomicBool::new(false);
    let lease = Lease::acquire(&busy).unwrap();
    assert!(Lease::acquire(&busy).is_none());
    drop(lease);
    assert!(Lease::acquire(&busy).is_some());
}

#[test]
fn dispatch_returns_after_posting_without_waiting_for_confirmation() {
    let _lock = lock_desktop_switch_for_test();
    let (did_post, posted) = mpsc::channel();
    let (confirm, confirmation) = mpsc::channel();
    let (finished, finish) = mpsc::channel();
    spawn_ordered(move |gate| {
        gate.commit(|| {
            did_post.send(()).unwrap();
        })
        .unwrap();
        // Hold confirmation until the caller has returned, with no sleep.
        confirmation.recv().unwrap();
        finished.send(()).unwrap();
    })
    .unwrap();
    posted.try_recv().expect("posting precedes dispatch return");
    assert_eq!(finish.try_recv(), Err(mpsc::TryRecvError::Empty));
    confirm.send(()).unwrap();
    finish.recv().unwrap();
}

#[test]
fn early_exit_releases_the_caller_without_acknowledging_a_post() {
    let _lock = lock_desktop_switch_for_test();
    for snapshot in [state(42), state(0)] {
        let (finished, finish) = mpsc::channel();
        spawn_ordered(move |gate| {
            let mut backend = Fake::new([snapshot]);
            let result = run_test(&mut backend, Direction::Next, gate);
            finished.send((backend.posts, result)).unwrap();
        })
        .unwrap();
        let (posts, result) = finish.recv().unwrap();
        assert!(posts.is_empty());
        assert!(matches!(
            result,
            Ok(Outcome::Boundary) | Err(Failure::Unavailable)
        ));
    }
}

#[test]
fn preparation_timeout_cancels_late_output_and_frees_the_posting_slot() {
    with_desktop_switch_tests(|| {
        let session =
            claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO).unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        let (gate, wait) = PostGate::new(deadline);
        let (resume, blocked) = mpsc::channel();
        std::thread::scope(|scope| {
            let worker = scope.spawn(move || {
                blocked
                    .recv_timeout(Duration::from_secs(5))
                    .expect("preparation timeout test worker start");
                let mut backend = Fake::new([state(7), state(7)]);
                let result = run(&mut backend, Direction::Next, gate);
                (backend.posts, result)
            });
            assert_eq!(wait.wait(deadline), Err(Failure::TimedOut));
            stall_unfinished_preparation();
            drop(session);
            assert_eq!(
                desktop_switch_phase_for_test(),
                DesktopSwitchPhase::StalledPreparation
            );
            resume.send(()).unwrap();
            assert_eq!(worker.join().unwrap(), (vec![], Err(Failure::TimedOut)));
        });
        clear_stalled_preparation();
    });
}

#[test]
fn preparation_timeout_keeps_stalled_workers_bounded() {
    with_desktop_switch_tests(|| {
        let (release, hold) = mpsc::channel();
        let session =
            claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO).unwrap();
        stall_unfinished_preparation();
        drop(session);
        let waiter = std::thread::spawn(move || {
            assert!(
                hold.recv_timeout(Duration::from_secs(5)).is_ok(),
                "the stalled worker must exit"
            );
        });
        assert_eq!(
            desktop_switch_phase_for_test(),
            DesktopSwitchPhase::StalledPreparation
        );
        for _ in 0..4 {
            assert!(
                claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO).is_none()
            );
        }
        release.send(()).unwrap();
        waiter.join().unwrap();
        clear_stalled_preparation();
        assert_eq!(desktop_switch_phase_for_test(), DesktopSwitchPhase::Idle);
    });
}

#[test]
fn preparation_timeout_restores_idle_after_worker_exit() {
    with_desktop_switch_tests(|| {
        let session =
            claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO).unwrap();
        stall_unfinished_preparation();
        drop(session);
        assert_eq!(
            desktop_switch_phase_for_test(),
            DesktopSwitchPhase::StalledPreparation
        );
        assert!(
            claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO).is_none(),
            "stalled preparation must block only until the worker exits"
        );
        clear_stalled_preparation();
        assert_eq!(desktop_switch_phase_for_test(), DesktopSwitchPhase::Idle);
        assert!(
            claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO).is_some(),
            "a timed-out preparation must not permanently disable gestures"
        );
    });
}

#[test]
fn spawn_ordered_timeout_frees_gestures_after_worker_already_exited() {
    with_desktop_switch_tests(|| {
        let session =
            claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO).unwrap();
        assert_eq!(
            spawn_ordered_within(Duration::from_millis(5), |gate| {
                drop(gate);
            }),
            Ok(())
        );
        drop(session);
        assert_eq!(desktop_switch_phase_for_test(), DesktopSwitchPhase::Idle);
        assert!(claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO).is_some());
    });
}

#[test]
fn worker_exit_before_timeout_mark_does_not_disable_gestures() {
    with_desktop_switch_tests(|| {
        let session =
            claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO).unwrap();
        assert_eq!(
            desktop_switch_phase_for_test(),
            DesktopSwitchPhase::PostingPreparing
        );
        // Main thread drops the session after a failed/partial preparation; it
        // must not leave a permanent stall.
        drop(session);
        assert_eq!(desktop_switch_phase_for_test(), DesktopSwitchPhase::Idle);
        assert!(
            claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO).is_some(),
            "session drop must not permanently disable gestures"
        );
    });
}

#[test]
fn timed_out_worker_exit_restores_idle_without_worker_cleanup() {
    with_desktop_switch_tests(|| {
        let session =
            claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO).unwrap();
        let (release, hold) = mpsc::channel::<()>();
        let prep = std::thread::spawn(move || {
            spawn_ordered_within(Duration::from_millis(10), move |gate| {
                let _ = hold.recv_timeout(Duration::from_secs(5));
                drop(gate);
            })
        });
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(
            desktop_switch_phase_for_test(),
            DesktopSwitchPhase::StalledPreparation,
            "preparation timeout must mark the stall before the worker exits"
        );
        assert!(claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO).is_none());
        release.send(()).unwrap();
        assert_eq!(prep.join().unwrap(), Err(Failure::TimedOut));
        drop(session);
        assert_eq!(desktop_switch_phase_for_test(), DesktopSwitchPhase::Idle);
        assert!(
            claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO).is_some(),
            "a timed-out worker must not disable gestures"
        );
    });
}

#[test]
fn worker_cleanup_does_not_stomp_another_switches_preparation() {
    with_desktop_switch_tests(|| {
        let first_session =
            claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO).unwrap();
        release_preparation_before_post_ack();
        drop(first_session);
        let second_session =
            claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO).unwrap();
        assert_eq!(
            desktop_switch_phase_for_test(),
            DesktopSwitchPhase::PostingPreparing
        );
        // Simulates the first worker's `StalledRecovery` after the second switch
        // already claimed preparation: only timed-out stalls may clear.
        clear_stalled_preparation();
        assert_eq!(
            desktop_switch_phase_for_test(),
            DesktopSwitchPhase::PostingPreparing,
            "another switch's reservation must survive unrelated worker cleanup"
        );
        drop(second_session);
    });
}

#[test]
fn post_ack_releases_preparation_before_next_switch() {
    with_desktop_switch_tests(|| {
        let (posted, posted_rx) = mpsc::channel();
        let (hold, release) = mpsc::channel();
        let (done, done_rx) = mpsc::channel();
        let first_session =
            claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO).unwrap();
        let worker = std::thread::spawn(move || {
            spawn_ordered(move |gate| {
                gate.commit(|| {}).unwrap();
            })
            .unwrap();
            posted.send(()).unwrap();
            release
                .recv_timeout(Duration::from_secs(5))
                .expect("post ack test releases the first worker");
            done.send(()).unwrap();
        });
        posted_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the post acknowledgement arrived");
        assert_eq!(desktop_switch_phase_for_test(), DesktopSwitchPhase::Posting);
        drop(first_session);
        assert_eq!(desktop_switch_phase_for_test(), DesktopSwitchPhase::Idle);
        let second_session =
            claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO)
                .expect("preparation must not block the next gesture after the ack");
        drop(second_session);
        hold.send(()).unwrap();
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the first worker finishes");
        worker.join().unwrap();
    });
}

#[test]
fn preparation_tests_do_not_share_reservations() {
    with_desktop_switch_tests(|| {
        assert!(
            DESKTOP_SWITCH_TEST_LOCK.try_lock().is_err(),
            "parallel preparation tests must take the shared lock first"
        );
    });
}

#[test]
fn next_switch_posts_before_prior_confirmation() {
    with_desktop_switch_tests(|| {
        let (first_ack, first_ack_rx) = mpsc::channel();
        let (hold_first, release_first) = mpsc::channel();
        let session =
            claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO).unwrap();
        let first = std::thread::spawn(move || {
            spawn_ordered(|gate| {
                gate.commit(|| {}).unwrap();
            })
            .unwrap();
            first_ack.send(()).unwrap();
            release_first
                .recv_timeout(Duration::from_secs(5))
                .expect("next switch test holds the first worker");
        });
        first_ack_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the first switch posts");
        drop(session);

        let (second_ack, second_ack_rx) = mpsc::channel();
        let second_session =
            claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO)
                .expect("the posting slot frees after the post");
        spawn_ordered(move |gate| {
            gate.commit(move || second_ack.send(()).unwrap()).unwrap();
        })
        .unwrap();
        drop(second_session);
        second_ack_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the next switch posts before the prior one confirms");
        hold_first.send(()).unwrap();
        first.join().unwrap();
    });
}

struct TestClock;

impl TestClock {
    fn new() -> Self {
        Self
    }
}

impl DesktopSwitchClock for TestClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, _duration: Duration) {}
}

struct StepClock {
    now: Cell<Instant>,
}

impl StepClock {
    fn starting_at(instant: Instant) -> Self {
        Self {
            now: Cell::new(instant),
        }
    }
}

impl DesktopSwitchClock for StepClock {
    fn now(&self) -> Instant {
        self.now.get()
    }

    fn sleep(&self, duration: Duration) {
        self.now.set(self.now.get() + duration);
    }
}

#[test]
fn post_slot_wait_expires_when_the_previous_post_never_finishes() {
    with_desktop_switch_tests(|| {
        let session =
            claim_desktop_switch(&TestClock::new(), Duration::ZERO, Duration::ZERO).unwrap();
        release_preparation_before_post_ack();
        let start = Instant::now();
        let clock = StepClock::starting_at(start);
        let post_wait = Duration::from_millis(250);
        assert!(
            claim_desktop_switch(&clock, post_wait, Duration::from_millis(2)).is_none(),
            "a held post slot must expire on a fake clock"
        );
        assert!(clock.now.get() >= start + post_wait);
        drop(session);
    });
}

#[test]
fn desktop_switch_refuses_invalid_transitions() {
    with_desktop_switch_tests(|| {
        use super::DesktopSwitchTransition;
        assert!(apply_desktop_switch_transition_for_test(
            DesktopSwitchTransition::Claim
        ));
        assert!(!apply_desktop_switch_transition_for_test(
            DesktopSwitchTransition::Claim
        ));
        assert!(!apply_desktop_switch_transition_for_test(
            DesktopSwitchTransition::StalledWorkerExit
        ));
        assert!(apply_desktop_switch_transition_for_test(
            DesktopSwitchTransition::PostAck
        ));
        assert!(!apply_desktop_switch_transition_for_test(
            DesktopSwitchTransition::PreparationTimeout
        ));
        assert!(!apply_desktop_switch_transition_for_test(
            DesktopSwitchTransition::PostAck
        ));
        assert!(apply_desktop_switch_transition_for_test(
            DesktopSwitchTransition::EndPostingSession
        ));
        assert!(!apply_desktop_switch_transition_for_test(
            DesktopSwitchTransition::EndPostingSession
        ));
        assert!(apply_desktop_switch_transition_for_test(
            DesktopSwitchTransition::Claim
        ));
        assert!(apply_desktop_switch_transition_for_test(
            DesktopSwitchTransition::PreparationTimeout
        ));
        assert!(!apply_desktop_switch_transition_for_test(
            DesktopSwitchTransition::EndPostingSession
        ));
        assert!(apply_desktop_switch_transition_for_test(
            DesktopSwitchTransition::StalledWorkerExit
        ));
        assert_eq!(desktop_switch_phase_for_test(), DesktopSwitchPhase::Idle);
    });
}

#[test]
fn silent_switch_confirms_on_poll() {
    let _lock = lock_desktop_switch_for_test();
    let confirmation_timeout = Duration::from_secs(2);
    let poll = confirmation_wake(confirmation_timeout);
    let mut backend = Fake::new([state(7), state(7), state(7), state(7), state(42)]);
    backend.elapsed = confirmation_timeout.saturating_sub(poll);
    assert_eq!(
        run_test(&mut backend, Direction::Next, PostGate::for_test()),
        Ok(Outcome::Reached(42))
    );
    assert_eq!(backend.posts, [Direction::Next]);
    assert!(
        backend.waits >= 1,
        "a silent switch must poll instead of parking on the full deadline"
    );
    assert!(
        backend.elapsed <= confirmation_timeout,
        "polling must not consume the entire confirmation window idle"
    );
}

#[test]
fn posting_wins_cancellation_and_acknowledges_only_after_both_phases() {
    let _lock = lock_desktop_switch_for_test();
    let deadline = Instant::now() + Duration::from_secs(60);
    let (gate, wait) = PostGate::new(deadline);
    let (events, sequence) = mpsc::channel();
    let (end, continue_posting) = mpsc::channel();
    std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            gate.commit(|| {
                events.send("begin").unwrap();
                continue_posting.recv().unwrap();
                events.send("end").unwrap();
            })
        });
        assert_eq!(sequence.recv().unwrap(), "begin");
        assert!(!wait.control.cancel(), "committed posts cannot be canceled");
        assert_eq!(wait.receive.try_recv(), Err(mpsc::TryRecvError::Empty));
        let waiter = scope.spawn(move || wait.wait(deadline));
        end.send(()).unwrap();
        assert_eq!(waiter.join().unwrap(), Ok(()));
        assert_eq!(sequence.try_recv().unwrap(), "end");
        assert_eq!(worker.join().unwrap(), Ok(()));
    });
}

#[test]
fn dropped_or_panicking_worker_releases_waiter_without_false_acknowledgement() {
    let _lock = lock_desktop_switch_for_test();
    let (gate, wait) = PostGate::new(Instant::now() + Duration::from_secs(60));
    // Dropping the unstarted job is also what a failed thread spawn does.
    drop(gate);
    assert_eq!(
        wait.receive.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    );
    assert_eq!(wait.wait(Instant::now()), Ok(()));

    let (gate, wait) = PostGate::new(Instant::now() + Duration::from_secs(60));
    let panic = std::panic::catch_unwind(|| gate.commit(|| panic!("post failed")));
    assert!(panic.is_err(), "the simulated posting panic must unwind");
    assert_eq!(
        wait.receive.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    );
    assert_eq!(wait.wait(Instant::now()), Ok(()));
}

const BOTH_DIRECTIONS: [Direction; 2] = [Direction::Previous, Direction::Next];

#[test]
fn slide_posts_one_frame_per_options_plus_period() {
    for direction in BOTH_DIRECTIONS {
        let frames = slide(direction);
        assert_eq!(frames[0].at, Duration::ZERO);
        for pair in frames.windows(2) {
            assert_eq!(
                pair[1].at.checked_sub(pair[0].at),
                Some(Duration::from_micros(16_600)),
                "frames are posted in time order, one period apart"
            );
        }
        // 19 moving frames, then the release one period after the last.
        assert_eq!(frames.len(), 20);
        assert_eq!(
            frames.last().map(|frame| frame.at),
            Some(Duration::from_micros(315_400))
        );
    }
}

#[test]
fn slide_begins_once_then_changes_then_ends_once() {
    for direction in BOTH_DIRECTIONS {
        let phases: Vec<_> = slide(direction).iter().map(|frame| frame.phase).collect();
        let (first, rest) = phases.split_first().expect("a slide has frames");
        let (last, middle) = rest.split_last().expect("a slide has a release");
        assert_eq!(*first, SlidePhase::Began);
        assert!(middle.iter().all(|phase| *phase == SlidePhase::Changed));
        assert_eq!(*last, SlidePhase::Ended);
    }
}

#[test]
fn slide_progress_moves_monotonically_toward_the_neighbour() {
    for direction in BOTH_DIRECTIONS {
        let frames = slide(direction);
        let travel: Vec<f64> = frames
            .iter()
            .map(|frame| frame.progress * direction.sign())
            .collect();
        // The first frame already moves: a Began at zero would not tell the
        // Dock which way to go.
        assert!((travel[0] - 0.15).abs() < 1e-12, "{travel:?}");
        let moving = &travel[..travel.len() - 1];
        for pair in moving.windows(2) {
            assert!(pair[1] > pair[0], "travel must grow: {travel:?}");
        }
        assert!(moving.iter().all(|t| *t > 0.0 && *t < 1.0), "{travel:?}");
        // The release lets go where the last frame left off, past 95%.
        assert_eq!(travel.last(), moving.last());
        assert!(travel.last().is_some_and(|t| *t > 0.95), "{travel:?}");
    }
}

#[test]
fn slide_eases_out() {
    let frames = slide(Direction::Next);
    let steps: Vec<f64> = frames[..frames.len() - 1]
        .windows(2)
        .map(|pair| pair[1].progress - pair[0].progress)
        .collect();
    for pair in steps.windows(2) {
        // Each frame covers 15% of what is left, so every step is 85% of
        // the one before it.
        assert!((pair[1] / pair[0] - 0.85).abs() < 1e-9, "{steps:?}");
    }
}

/// A clock that moves only when the slide sleeps. One sleep can end late.
struct FakePace {
    now: Duration,
    /// The index of the sleep that ends late, and by how much.
    late: Option<(usize, Duration)>,
    sleeps: usize,
    /// Each posted frame with the clock time it went out.
    posted: Vec<(Duration, usize)>,
}

impl FakePace {
    fn starting_at(now: Duration) -> Self {
        Self {
            now,
            late: None,
            sleeps: 0,
            posted: vec![],
        }
    }
}

impl Pace<usize> for FakePace {
    fn now(&self) -> Duration {
        self.now
    }
    fn sleep(&mut self, duration: Duration) {
        self.now += duration;
        if let Some((index, by)) = self.late
            && index == self.sleeps
        {
            self.now += by;
        }
        self.sleeps += 1;
    }
    fn post(&mut self, frame: &usize) {
        self.posted.push((self.now, *frame));
    }
}

/// The slide's frame times, each with its index as the frame.
fn indexed_slide() -> Vec<(Duration, usize)> {
    slide(Direction::Next)
        .iter()
        .enumerate()
        .map(|(index, frame)| (frame.at, index))
        .collect()
}

#[test]
fn pace_posts_every_frame_at_its_time_from_the_start() {
    let frames = indexed_slide();
    let start = Duration::from_secs(5);
    let mut out = FakePace::starting_at(start);
    pace(&frames, &mut out);
    let expected: Vec<_> = frames
        .iter()
        .map(|(at, index)| (start + *at, *index))
        .collect();
    assert_eq!(out.posted, expected);
    // The first frame is due at once; every later one waits one period.
    assert_eq!(out.sleeps, frames.len() - 1);
}

#[test]
fn a_late_wakeup_delays_only_the_frames_already_due() {
    let frames = indexed_slide();
    let start = Duration::from_secs(5);
    let mut out = FakePace::starting_at(start);
    // The sleep before frame 3 (due at 49.8 ms) ends 40 ms late, so the
    // clock reads 89.8 ms when it wakes.
    out.late = Some((2, Duration::from_millis(40)));
    pace(&frames, &mut out);
    let woke = start + Duration::from_micros(89_800);
    let posted_at: Vec<_> = out.posted.iter().map(|(at, _)| *at).collect();
    for (index, (at, _)) in frames.iter().enumerate() {
        let expected = match index {
            // Frames 3, 4 (66.4 ms) and 5 (83.0 ms) are due by the late
            // wakeup and go out at once, with no sleep between them.
            3..=5 => woke,
            // Every other frame keeps its time from the start, so the
            // slide still ends on time.
            _ => start + *at,
        };
        assert_eq!(posted_at[index], expected, "frame {index}: {posted_at:?}");
    }
    let order: Vec<_> = out.posted.iter().map(|(_, index)| *index).collect();
    assert_eq!(order, (0..frames.len()).collect::<Vec<_>>());
    assert_eq!(out.sleeps, frames.len() - 3);
}
