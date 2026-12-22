//! Event-aware liveness state for the gesture capture channel.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;

/// A channel must be wholly idle for this long before capture probes it.
pub(super) const IDLE_INTERVAL: Duration = Duration::from_secs(20);
const INITIAL_IDLE: Duration = Duration::from_secs(60);
const MAX_IDLE: Duration = Duration::from_secs(300);
const RETRY: Duration = Duration::from_secs(5);

// A matched reply proves delivery but must not reset the backoff. The read
// thread can dispatch it to the listener after the ping future completes.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct ActivitySeq {
    replies: u64,
    events: u64,
}

/// Coalescing signal that the HID++ read thread delivered at least one report.
///
/// Recording activity is one atomic increment plus a notification: routine
/// captured input never takes a lock, blocks the read thread, or builds an
/// unbounded queue. The sequence number preserves activity that races waiter
/// setup; `Notify` only avoids waiting for the next change to it.
#[derive(Default)]
pub(super) struct ChannelActivity {
    replies: AtomicU64,
    events: AtomicU64,
    changed: Notify,
}

impl ChannelActivity {
    /// Record one or more inbound reports as the next sequence number.
    pub(super) fn record(&self, matched: bool) {
        let counter = if matched { &self.replies } else { &self.events };
        counter.fetch_add(1, Ordering::Release);
        self.changed.notify_one();
    }

    /// Return the latest coalesced activity sequence number.
    pub(super) fn seq(&self) -> ActivitySeq {
        ActivitySeq {
            replies: self.replies.load(Ordering::Acquire),
            events: self.events.load(Ordering::Acquire),
        }
    }

    /// Wait until activity differs from `observed`, including activity that
    /// lands immediately before or during waiter registration.
    pub(super) async fn changed_after(&self, observed: ActivitySeq) -> ActivitySeq {
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);

            // Register before checking the sequence number. An activity report
            // between these operations either changes it or makes this
            // already-registered future ready, so no wakeup is lost.
            let _ = notified.as_mut().enable();
            let current = self.seq();
            if current != observed {
                return current;
            }
            notified.await;
        }
    }
}

/// Whether one completed probe observed delivery on the capture channel.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PingOutcome {
    /// A response arrived, regardless of whether it was a pong or HID++ error.
    Delivered,
    /// Neither a response nor any other report arrived before the timeout.
    AllSilent,
    /// The channel failed before delivery could be established.
    ChannelFailed,
}

/// What capture should do after accounting for a completed probe.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LivenessDecision {
    Continue,
    Restart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backoff {
    Initial,
    TwoMinutes,
    FourMinutes,
    Maximum,
}

impl Backoff {
    fn next(self) -> Self {
        match self {
            Self::Initial => Self::TwoMinutes,
            Self::TwoMinutes => Self::FourMinutes,
            Self::FourMinutes | Self::Maximum => Self::Maximum,
        }
    }

    fn delay(self) -> Duration {
        match self {
            Self::Initial => INITIAL_IDLE,
            Self::TwoMinutes => Duration::from_secs(120),
            Self::FourMinutes => Duration::from_secs(240),
            Self::Maximum => MAX_IDLE,
        }
    }
}

/// Each timestamp is the start of the phase. Only saving idle can back off.
/// A second silent probe retires the channel permanently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeState {
    Normal(Instant),
    Saving(Instant, Backoff),
    NormalRetry(Instant),
    SavingRetry(Instant),
    Restart,
}

#[derive(Clone, Copy)]
enum Signal {
    Input,
    Reply,
    Pong,
    Silence,
    Failure,
}

impl ProbeState {
    fn deadline(self) -> Option<Instant> {
        match self {
            Self::Normal(start) | Self::NormalRetry(start) => Some(start + IDLE_INTERVAL),
            Self::Saving(start, step) => Some(start + step.delay()),
            Self::SavingRetry(start) => Some(start + RETRY),
            Self::Restart => None,
        }
    }

    fn transition(self, now: Instant, signal: Signal) -> Self {
        use Signal::{Failure, Input, Pong, Reply, Silence};
        match (self, signal) {
            (Self::Restart, _)
            | (_, Failure)
            | (Self::NormalRetry(_) | Self::SavingRetry(_), Silence) => Self::Restart,
            (Self::Normal(_), Silence) => Self::NormalRetry(now),
            (Self::Saving(..), Silence) => Self::SavingRetry(now),
            (Self::Normal(_) | Self::NormalRetry(_), Input | Reply | Pong) => Self::Normal(now),
            (Self::SavingRetry(_), Input | Reply | Pong) | (Self::Saving(..), Input) => {
                Self::Saving(now, Backoff::Initial)
            }
            (Self::Saving(_, step), Reply) => Self::Saving(now, step),
            (Self::Saving(_, step), Pong) => Self::Saving(now, step.next()),
        }
    }
}

/// One activity cursor and one phase per capture channel.
pub(super) struct CaptureLiveness {
    activity_seq: ActivitySeq,
    state: ProbeState,
}

impl CaptureLiveness {
    pub(super) fn new(now: Instant, activity_seq: ActivitySeq, power_saving: bool) -> Self {
        let state = if power_saving {
            ProbeState::Saving(now, Backoff::Initial)
        } else {
            ProbeState::Normal(now)
        };
        Self {
            activity_seq,
            state,
        }
    }

    pub(super) fn activity_seq(&self) -> ActivitySeq {
        self.activity_seq
    }

    pub(super) fn idle_deadline(&self) -> Option<Instant> {
        self.state.deadline()
    }

    pub(super) fn record_activity(&mut self, now: Instant, seq: ActivitySeq) {
        if seq != self.activity_seq {
            self.advance(now, seq, None);
        }
    }

    pub(super) fn ping_due(&mut self, now: Instant, seq: ActivitySeq) -> bool {
        self.record_activity(now, seq);
        self.idle_deadline().is_some_and(|deadline| now >= deadline)
    }

    pub(super) fn finish_ping(
        &mut self,
        now: Instant,
        seq: ActivitySeq,
        outcome: PingOutcome,
    ) -> LivenessDecision {
        self.advance(now, seq, Some(outcome));
        if self.state == ProbeState::Restart {
            LivenessDecision::Restart
        } else {
            LivenessDecision::Continue
        }
    }

    /// A racing event wins over a pong. Matched replies alone prove delivery
    /// without treating the watchdog's own request as fresh input.
    fn advance(&mut self, now: Instant, seq: ActivitySeq, outcome: Option<PingOutcome>) {
        let signal = match outcome {
            Some(PingOutcome::ChannelFailed) => Signal::Failure,
            _ if seq.events != self.activity_seq.events => Signal::Input,
            Some(PingOutcome::Delivered) => Signal::Pong,
            Some(PingOutcome::AllSilent) if seq == self.activity_seq => Signal::Silence,
            Some(PingOutcome::AllSilent) | None => Signal::Reply,
        };
        self.activity_seq = seq;
        self.state = self.state.transition(now, signal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_failure_is_terminal_and_retry_never_inherits_backoff() {
        let now = Instant::now();
        for state in [
            ProbeState::Normal(now),
            ProbeState::NormalRetry(now),
            ProbeState::Saving(now, Backoff::Maximum),
            ProbeState::SavingRetry(now),
        ] {
            assert_eq!(state.transition(now, Signal::Failure), ProbeState::Restart);
        }
        for signal in [
            Signal::Input,
            Signal::Reply,
            Signal::Pong,
            Signal::Silence,
            Signal::Failure,
        ] {
            assert_eq!(
                ProbeState::Restart.transition(now, signal),
                ProbeState::Restart
            );
        }
        assert_eq!(ProbeState::Restart.deadline(), None);
        let retry = ProbeState::Saving(now, Backoff::Maximum).transition(now, Signal::Silence);
        assert_eq!(retry.deadline(), Some(now + RETRY));
        for signal in [Signal::Input, Signal::Reply, Signal::Pong] {
            assert_eq!(
                retry.transition(now, signal).deadline(),
                Some(now + INITIAL_IDLE)
            );
            assert_eq!(
                ProbeState::NormalRetry(now).transition(now, signal),
                ProbeState::Normal(now)
            );
        }
    }

    #[test]
    fn input_during_probe_resets_backoff_even_with_a_pong() {
        let now = Instant::now();
        let activity = ChannelActivity::default();
        let mut state = CaptureLiveness::new(now, activity.seq(), true);
        state.finish_ping(now, activity.seq(), PingOutcome::Delivered);
        activity.record(false);
        activity.record(true);
        state.finish_ping(now, activity.seq(), PingOutcome::Delivered);
        assert_eq!(state.idle_deadline(), Some(now + INITIAL_IDLE));
    }

    #[tokio::test(start_paused = true)]
    async fn idle_backoff_survives_early_and_late_replies_but_resets_on_input() {
        let activity = ChannelActivity::default();
        let mut state = CaptureLiveness::new(Instant::now(), activity.seq(), true);
        for seconds in [60, 120, 240, 300, 300] {
            let delay = Duration::from_secs(seconds);
            assert_eq!(state.idle_deadline(), Some(Instant::now() + delay));
            tokio::time::advance(delay).await;
            assert!(state.ping_due(Instant::now(), activity.seq()));
            if seconds == 120 {
                activity.record(true);
            }
            state.finish_ping(Instant::now(), activity.seq(), PingOutcome::Delivered);
            if seconds != 120 {
                activity.record(true);
                state.record_activity(Instant::now(), activity.seq());
            }
        }
        activity.record(false);
        state.record_activity(Instant::now(), activity.seq());
        assert_eq!(state.idle_deadline(), Some(Instant::now() + INITIAL_IDLE));
    }

    #[tokio::test(start_paused = true)]
    async fn idle_failure_retries_quickly_and_racing_input_prevents_restart() {
        let activity = ChannelActivity::default();
        let mut state = CaptureLiveness::new(Instant::now(), activity.seq(), true);
        for racing_input in [true, false] {
            tokio::time::advance(INITIAL_IDLE).await;
            assert!(state.ping_due(Instant::now(), activity.seq()));
            assert!(matches!(
                state.finish_ping(Instant::now(), activity.seq(), PingOutcome::AllSilent),
                LivenessDecision::Continue
            ));
            assert_eq!(
                state.idle_deadline(),
                Some(Instant::now() + Duration::from_secs(5))
            );
            tokio::time::advance(RETRY).await;
            assert!(state.ping_due(Instant::now(), activity.seq()));
            if racing_input {
                activity.record(false);
            }
            let decision =
                state.finish_ping(Instant::now(), activity.seq(), PingOutcome::AllSilent);
            assert_eq!(decision == LivenessDecision::Continue, racing_input);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn active_traffic_defers_the_idle_ping() {
        let activity = ChannelActivity::default();
        let mut liveness = CaptureLiveness::new(Instant::now(), activity.seq(), false);
        let almost_idle = IDLE_INTERVAL
            .checked_sub(Duration::from_secs(1))
            .expect("the test offset is shorter than the idle interval");

        tokio::time::advance(almost_idle).await;
        activity.record(false);
        liveness.record_activity(Instant::now(), activity.seq());
        tokio::time::advance(Duration::from_secs(1)).await;

        assert!(!liveness.ping_due(Instant::now(), activity.seq()));
        tokio::time::advance(almost_idle).await;
        assert!(liveness.ping_due(Instant::now(), activity.seq()));
    }

    #[tokio::test(start_paused = true)]
    async fn idle_ping_is_scheduled_after_each_full_interval() {
        let activity = ChannelActivity::default();
        let mut liveness = CaptureLiveness::new(Instant::now(), activity.seq(), false);
        let almost_idle = IDLE_INTERVAL
            .checked_sub(Duration::from_millis(1))
            .expect("the test offset is shorter than the idle interval");

        tokio::time::advance(almost_idle).await;
        assert!(!liveness.ping_due(Instant::now(), activity.seq()));
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(liveness.ping_due(Instant::now(), activity.seq()));
        assert!(matches!(
            liveness.finish_ping(Instant::now(), activity.seq(), PingOutcome::AllSilent,),
            LivenessDecision::Continue
        ));

        tokio::time::advance(almost_idle).await;
        assert!(!liveness.ping_due(Instant::now(), activity.seq()));
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(liveness.ping_due(Instant::now(), activity.seq()));
    }

    #[tokio::test(start_paused = true)]
    async fn delivery_resets_a_silent_strike() {
        let activity = ChannelActivity::default();
        let mut liveness = CaptureLiveness::new(Instant::now(), activity.seq(), false);

        tokio::time::advance(IDLE_INTERVAL).await;
        assert!(matches!(
            liveness.finish_ping(Instant::now(), activity.seq(), PingOutcome::AllSilent,),
            LivenessDecision::Continue
        ));

        tokio::time::advance(IDLE_INTERVAL).await;
        assert!(matches!(
            liveness.finish_ping(Instant::now(), activity.seq(), PingOutcome::Delivered,),
            LivenessDecision::Continue
        ));

        tokio::time::advance(IDLE_INTERVAL).await;
        assert!(matches!(
            liveness.finish_ping(Instant::now(), activity.seq(), PingOutcome::AllSilent,),
            LivenessDecision::Continue
        ));
        tokio::time::advance(IDLE_INTERVAL).await;
        assert!(matches!(
            liveness.finish_ping(Instant::now(), activity.seq(), PingOutcome::AllSilent,),
            LivenessDecision::Restart
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn channel_failure_restarts_without_a_second_probe() {
        let activity = ChannelActivity::default();
        let mut liveness = CaptureLiveness::new(Instant::now(), activity.seq(), false);

        tokio::time::advance(IDLE_INTERVAL).await;
        assert!(matches!(
            liveness.finish_ping(Instant::now(), activity.seq(), PingOutcome::ChannelFailed,),
            LivenessDecision::Restart
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn activity_before_wait_registration_is_not_lost() {
        let activity = ChannelActivity::default();
        activity.record(false);

        let seq = tokio::time::timeout(
            Duration::from_secs(1),
            activity.changed_after(ActivitySeq::default()),
        )
        .await
        .expect("pre-existing activity must make the waiter ready");

        assert_eq!(seq, activity.seq());
    }
}
