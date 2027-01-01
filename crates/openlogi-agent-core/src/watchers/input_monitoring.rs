//! macOS answers a running process's Input Monitoring check from what that
//! process saw when it first asked. A grant the user makes in System Settings
//! after the agent's launch prompt therefore reads as missing for the rest of
//! the agent's life, and `IOHIDDeviceOpen` keeps failing with it (#1304) —
//! re-reading in this process cannot observe it. A process started after the
//! grant does see it, so while this process lacks the grant each sample also
//! asks a newly started one, and the agent relaunches once that one holds it.
//!
//! A revoke is the same blind spot the other way round: this process keeps
//! reading the grant it first saw, so the agent would report a grant the user
//! has already taken away, and Settings would offer nothing to fix. While the
//! grant reads as held, a privacy notification therefore asks a newly started
//! process too, and its "missing" is believed over this process's "held".

use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use super::poll::{self, Cause, Poll};

/// Each probe launches a process, and an agent that is never granted Input
/// Monitoring would otherwise launch one every heartbeat for as long as it runs.
/// A privacy notification, which a grant edit posts, still asks at once.
const PROBE_HEARTBEAT: Duration = Duration::from_secs(60);

/// A newly started process's Input Monitoring answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeAnswer {
    /// The process can open HID devices.
    Granted,
    /// The process lacks Input Monitoring.
    Missing,
}

impl ProbeAnswer {
    /// Complete file contents published by the throwaway probe process.
    #[must_use]
    pub const fn encode(self) -> &'static str {
        match self {
            Self::Granted => "granted\n",
            Self::Missing => "missing\n",
        }
    }

    /// Reject incomplete or unrecognized probe answers.
    #[must_use]
    pub fn decode(text: &str) -> Option<Self> {
        match text.trim_end() {
            "granted" => Some(Self::Granted),
            "missing" => Some(Self::Missing),
            _ => None,
        }
    }
}

/// Where the agent stands with Input Monitoring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputMonitoring {
    /// This process holds the grant and can open HID devices.
    Held,
    /// The grant exists, but this process asked before it was made, and macOS
    /// applies it only to a process started after it. Only a relaunched
    /// agent can open HID devices.
    NeedsRelaunch,
    /// No grant.
    Missing,
}

impl InputMonitoring {
    /// Whether this process holds the grant — what
    /// `AgentStatus::input_monitoring_granted` reports.
    #[must_use]
    pub fn held(self) -> bool {
        matches!(self, Self::Held)
    }
}

#[derive(Debug)]
enum Sampler {
    /// `last` is the latest fresh-process answer, if one was asked for.
    Trusted { last: Option<Probe> },
    /// A fresh process, in `last`, denied a grant this process still read as
    /// held: the user revoked it after this process asked. This process's
    /// reading is never trusted again; only a relaunched agent, with a new
    /// sampler, trusts its own.
    Stale { last: Probe },
}

impl Default for Sampler {
    fn default() -> Self {
        Self::Trusted { last: None }
    }
}

impl Sampler {
    /// `fresh` costs a process launch, so it runs only where its answer can
    /// change the result: on every sample while this process lacks the grant or
    /// its reading is stale (heartbeats rate-limited by [`Probe::after`]), and
    /// on a privacy notification while it holds one — a revoke posts one, and
    /// probing a held grant on every heartbeat would launch a process each
    /// minute for as long as the agent runs.
    fn sample(
        &mut self,
        cause: Cause,
        now: Instant,
        held_here: bool,
        fresh: impl FnOnce() -> Option<ProbeAnswer>,
    ) -> InputMonitoring {
        let (next, state) = match *self {
            Self::Trusted { last } if held_here => {
                if cause != Cause::Notification {
                    return InputMonitoring::Held;
                }
                let probe = Probe::after(last, cause, now, fresh);
                // An unanswered probe keeps the grant: only a definite
                // "missing" overrides what this process reads.
                if probe.answer == Some(ProbeAnswer::Missing) {
                    (Self::Stale { last: probe }, InputMonitoring::Missing)
                } else {
                    (Self::Trusted { last: Some(probe) }, InputMonitoring::Held)
                }
            }
            Self::Trusted { last } => {
                let probe = Probe::after(last, cause, now, fresh);
                (Self::Trusted { last: Some(probe) }, probe.without_grant())
            }
            Self::Stale { last } => {
                let probe = Probe::after(Some(last), cause, now, fresh);
                (Self::Stale { last: probe }, probe.without_grant())
            }
        };
        *self = next;
        state
    }
}

#[derive(Clone, Copy, Debug)]
struct Probe {
    at: Instant,
    answer: Option<ProbeAnswer>,
}

impl Probe {
    /// A heartbeat within [`PROBE_HEARTBEAT`] of `last` reuses it: repeating it
    /// keeps the reported state from flapping between probes.
    fn after(
        last: Option<Self>,
        cause: Cause,
        now: Instant,
        ask: impl FnOnce() -> Option<ProbeAnswer>,
    ) -> Self {
        match last {
            Some(last)
                if cause == Cause::Heartbeat
                    && now.saturating_duration_since(last.at) < PROBE_HEARTBEAT =>
            {
                last
            }
            _ => Self {
                at: now,
                answer: ask(),
            },
        }
    }

    fn without_grant(self) -> InputMonitoring {
        match self.answer {
            Some(ProbeAnswer::Granted) => InputMonitoring::NeedsRelaunch,
            Some(ProbeAnswer::Missing) | None => InputMonitoring::Missing,
        }
    }
}

/// `fresh` reads the grant as a newly started agent would, or returns
/// `None` when it could not tell. It runs on the watcher thread and must return
/// within a bounded time.
pub fn spawn<F>(heartbeat: Duration, fresh: F) -> mpsc::UnboundedReceiver<InputMonitoring>
where
    F: Fn() -> Option<ProbeAnswer> + Send + 'static,
{
    if !cfg!(target_os = "macos") {
        // Only macOS gates HID access behind a privacy grant.
        return poll::constant(InputMonitoring::Held);
    }
    let mut sampler = Sampler::default();
    Poll {
        name: "openlogi-input-monitoring-watcher",
        heartbeat,
        degrades: "the permission status won't auto-refresh",
    }
    .on_change(move |cause| {
        sampler.sample(
            cause,
            Instant::now(),
            openlogi_hid::permissions::has_access(),
            &fresh,
        )
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    use super::{Cause, InputMonitoring, PROBE_HEARTBEAT, Probe, ProbeAnswer, Sampler};

    #[test]
    fn a_sample_asks_a_fresh_process_only_without_the_grant() {
        let now = Instant::now();
        for cause in [Cause::Start, Cause::Heartbeat] {
            assert_eq!(
                Sampler::default().sample(cause, now, true, || panic!(
                    "a held grant needs no fresh process on {cause:?}"
                )),
                InputMonitoring::Held
            );
        }
        let cases = [
            (Some(ProbeAnswer::Granted), InputMonitoring::NeedsRelaunch),
            (Some(ProbeAnswer::Missing), InputMonitoring::Missing),
            // An unanswered probe must not relaunch the agent.
            (None, InputMonitoring::Missing),
        ];
        for (fresh, expected) in cases {
            assert_eq!(
                Sampler::default().sample(Cause::Start, now, false, || fresh),
                expected,
                "fresh process answered {fresh:?}"
            );
        }
    }

    #[test]
    fn a_revoke_after_launch_reads_as_missing_until_a_relaunch() {
        let now = Instant::now();
        let mut sampler = Sampler::default();
        assert_eq!(
            sampler.sample(Cause::Notification, now, true, || Some(
                ProbeAnswer::Granted
            )),
            InputMonitoring::Held
        );
        assert_eq!(
            sampler.sample(Cause::Notification, now, true, || None),
            InputMonitoring::Held
        );
        // The user revoked it: this process still reads it as held, a fresh
        // process does not.
        assert_eq!(
            sampler.sample(Cause::Notification, now, true, || Some(
                ProbeAnswer::Missing
            )),
            InputMonitoring::Missing
        );
        // From here on this process's own answer is stale, so a heartbeat
        // keeps the revoke instead of reverting to "held".
        assert_eq!(
            sampler.sample(Cause::Heartbeat, now, true, || panic!(
                "a heartbeat within the period reuses the last answer"
            )),
            InputMonitoring::Missing
        );
        assert_eq!(
            sampler.sample(Cause::Notification, now, true, || None),
            InputMonitoring::Missing
        );
        assert_eq!(
            sampler.sample(Cause::Heartbeat, now + PROBE_HEARTBEAT, true, || None),
            InputMonitoring::Missing
        );
        // A re-grant needs a relaunch to take effect, like any grant made after
        // this process asked.
        assert_eq!(
            sampler.sample(Cause::Notification, now, true, || Some(
                ProbeAnswer::Granted
            )),
            InputMonitoring::NeedsRelaunch
        );
        assert!(matches!(sampler, Sampler::Stale { .. }));
    }

    #[test]
    fn only_a_held_grant_counts_as_held() {
        assert!(InputMonitoring::Held.held());
        assert!(!InputMonitoring::NeedsRelaunch.held());
        assert!(!InputMonitoring::Missing.held());
    }

    #[test]
    fn a_heartbeat_reuses_a_recent_answer_and_anything_else_asks() {
        let start = Instant::now();
        let asked = Cell::new(0);
        let mut last = None;
        let mut answer = |cause, after: Duration, reply: Option<ProbeAnswer>| {
            let probe = Probe::after(last, cause, start + after, || {
                asked.set(asked.get() + 1);
                reply
            });
            last = Some(probe);
            probe.answer
        };

        // A first heartbeat has nothing to reuse.
        assert_eq!(answer(Cause::Heartbeat, Duration::ZERO, None), None);
        assert_eq!(asked.get(), 1);
        let second = Duration::from_secs(1);
        let soon = PROBE_HEARTBEAT.saturating_sub(second);
        assert_eq!(
            answer(Cause::Heartbeat, soon, Some(ProbeAnswer::Granted)),
            None
        );
        assert_eq!(asked.get(), 1);
        assert_eq!(
            answer(Cause::Notification, soon, Some(ProbeAnswer::Granted)),
            Some(ProbeAnswer::Granted)
        );
        assert_eq!(
            answer(Cause::Start, soon, Some(ProbeAnswer::Missing)),
            Some(ProbeAnswer::Missing)
        );
        assert_eq!(asked.get(), 3);
        // The period counts from the latest answer, and expires on time.
        let latest = soon + PROBE_HEARTBEAT;
        assert_eq!(
            answer(
                Cause::Heartbeat,
                latest.saturating_sub(second),
                Some(ProbeAnswer::Granted)
            ),
            Some(ProbeAnswer::Missing)
        );
        assert_eq!(asked.get(), 3);
        assert_eq!(
            answer(Cause::Heartbeat, latest, Some(ProbeAnswer::Granted)),
            Some(ProbeAnswer::Granted)
        );
        assert_eq!(asked.get(), 4);
    }
}
