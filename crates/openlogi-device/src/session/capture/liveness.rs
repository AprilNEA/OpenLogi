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

/// Consecutive all-silent probes after which capture replaces the channel.
const SILENT_STRIKES_BEFORE_RESTART: u8 = 2;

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

/// Pure deadline and strike state for one capture channel.
pub(super) struct CaptureLiveness {
    activity_seq: ActivitySeq,
    power_saving: bool,
    interval: Duration,
    idle_deadline: Instant,
    silent_strikes: u8,
}

impl CaptureLiveness {
    pub(super) fn new(now: Instant, activity_seq: ActivitySeq, power_saving: bool) -> Self {
        let interval = if power_saving {
            INITIAL_IDLE
        } else {
            IDLE_INTERVAL
        };
        Self {
            activity_seq,
            power_saving,
            interval,
            idle_deadline: now + interval,
            silent_strikes: 0,
        }
    }

    pub(super) fn activity_seq(&self) -> ActivitySeq {
        self.activity_seq
    }

    pub(super) fn idle_deadline(&self) -> Instant {
        self.idle_deadline
    }

    /// Account for delivered reports and defer probing until another complete
    /// idle interval has elapsed. Any delivery also clears a silent strike.
    pub(super) fn record_activity(&mut self, now: Instant, seq: ActivitySeq) {
        let _ = self.take_activity(now, seq);
    }

    /// Re-check activity when the current timer expires. This closes the race
    /// where a report lands as the deadline becomes ready.
    pub(super) fn ping_due(&mut self, now: Instant, seq: ActivitySeq) -> bool {
        !self.take_activity(now, seq) && now >= self.idle_deadline
    }

    /// Account for a completed probe and schedule the next one after another
    /// full interval. Activity racing an all-silent result proves delivery and
    /// wins over the strike.
    pub(super) fn finish_ping(
        &mut self,
        now: Instant,
        seq: ActivitySeq,
        outcome: PingOutcome,
    ) -> LivenessDecision {
        if outcome == PingOutcome::ChannelFailed {
            return LivenessDecision::Restart;
        }
        let event = self.activity_seq.events != seq.events;
        let activity = self.take_activity(now, seq);
        if activity || outcome == PingOutcome::Delivered {
            if self.power_saving && !event && outcome == PingOutcome::Delivered {
                self.interval = (self.interval * 2).min(MAX_IDLE);
            }
            self.idle_deadline = now + self.interval;
            self.silent_strikes = 0;
            return LivenessDecision::Continue;
        }

        if self.power_saving {
            self.interval = INITIAL_IDLE;
        }
        self.idle_deadline = now
            + if self.power_saving {
                RETRY
            } else {
                IDLE_INTERVAL
            };
        self.silent_strikes = self.silent_strikes.saturating_add(1);
        if self.silent_strikes >= SILENT_STRIKES_BEFORE_RESTART {
            LivenessDecision::Restart
        } else {
            LivenessDecision::Continue
        }
    }

    fn take_activity(&mut self, now: Instant, seq: ActivitySeq) -> bool {
        if seq == self.activity_seq {
            return false;
        }
        if self.power_saving && self.activity_seq.events != seq.events {
            self.interval = INITIAL_IDLE;
        }
        self.activity_seq = seq;
        self.idle_deadline = now + self.interval;
        self.silent_strikes = 0;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn idle_backoff_survives_early_and_late_replies_but_resets_on_input() {
        let activity = ChannelActivity::default();
        let mut state = CaptureLiveness::new(Instant::now(), activity.seq(), true);
        for seconds in [60, 120, 240, 300, 300] {
            let delay = Duration::from_secs(seconds);
            assert_eq!(state.idle_deadline(), Instant::now() + delay);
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
        assert_eq!(state.idle_deadline(), Instant::now() + INITIAL_IDLE);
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
                Instant::now() + Duration::from_secs(5)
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
