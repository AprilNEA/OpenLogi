//! One [`Rearm`] per route is the only record of a retry episode. A route
//! without one is idle and may arm at once. Firmware restores are not paced
//! here: a slot that owes one blocks arming on its own.

use std::collections::HashMap;

use openlogi_hid::DeviceRoute;
use tokio::time::Instant;

use super::super::retry::{RETRY_DELAY, RetryBackoff};

#[derive(Debug)]
enum Rearm {
    /// `offline` is the backoff of a keyboard that failed while offline; an
    /// online one has none.
    Waiting {
        offline: Option<RetryBackoff>,
        until: Instant,
    },
    Attempting {
        offline: RetryBackoff,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Failure {
    /// The first of its episode, or any failure of an online keyboard.
    First,
    StillOffline,
}

#[derive(Debug, Default)]
pub(super) struct RearmPacing(HashMap<DeviceRoute, Rearm>);

impl RearmPacing {
    pub(super) fn started(&mut self, route: &DeviceRoute) {
        if let Some(Rearm::Waiting {
            offline: Some(offline),
            ..
        }) = self.0.remove(route)
        {
            self.0.insert(route.clone(), Rearm::Attempting { offline });
        }
    }

    pub(super) fn failed_online(&mut self, route: &DeviceRoute, now: Instant) -> Failure {
        self.wait(route, None, now + RETRY_DELAY);
        Failure::First
    }

    pub(super) fn failed_offline(&mut self, route: &DeviceRoute, now: Instant) -> Failure {
        let (mut offline, failure) = match self.0.remove(route) {
            Some(Rearm::Attempting { offline }) => (offline, Failure::StillOffline),
            Some(Rearm::Waiting { .. }) | None => (RetryBackoff::new(), Failure::First),
        };
        let until = now + offline.next_delay();
        self.wait(route, Some(offline), until);
        failure
    }

    /// The session was asked to end, or ended while device I/O was suspended.
    /// Neither says anything about the keyboard.
    pub(super) fn stopped(&mut self, route: &DeviceRoute) {
        self.0.remove(route);
    }

    /// The receiver was busy, which does not count as a failure.
    pub(super) fn postponed(&mut self, route: &DeviceRoute, now: Instant) {
        let offline = match self.0.remove(route) {
            Some(Rearm::Waiting { offline, .. }) => offline,
            Some(Rearm::Attempting { offline }) => Some(offline),
            None => None,
        };
        self.wait(route, offline, now + RETRY_DELAY);
    }

    /// `online` is what the publication says about a route. An unpublished
    /// route has nothing to arm. A keyboard back online ends its backoff and is
    /// due at once.
    pub(super) fn follow(&mut self, online: impl Fn(&DeviceRoute) -> Option<bool>, now: Instant) {
        self.0.retain(|route, rearm| match online(route) {
            None => false,
            Some(false) => true,
            Some(true) => match rearm {
                Rearm::Attempting { .. } => false,
                Rearm::Waiting { offline, until } => {
                    if offline.take().is_some() {
                        *until = now;
                    }
                    true
                }
            },
        });
    }

    pub(super) fn blocks(&self, route: &DeviceRoute, now: Instant) -> bool {
        matches!(self.0.get(route), Some(Rearm::Waiting { until, .. }) if *until > now)
    }

    pub(super) fn contains(&self, route: &DeviceRoute) -> bool {
        self.0.contains_key(route)
    }

    pub(super) fn deadlines(&self) -> impl Iterator<Item = (&DeviceRoute, Instant)> {
        self.0.iter().filter_map(|(route, rearm)| match rearm {
            Rearm::Waiting { until, .. } => Some((route, *until)),
            Rearm::Attempting { .. } => None,
        })
    }

    fn wait(&mut self, route: &DeviceRoute, offline: Option<RetryBackoff>, until: Instant) {
        self.0
            .insert(route.clone(), Rearm::Waiting { offline, until });
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn route() -> DeviceRoute {
        DeviceRoute::Bolt {
            receiver_uid: "AA00".into(),
            slot: 1,
        }
    }

    fn waits(pacing: &RearmPacing, now: Instant) -> Option<Duration> {
        pacing.deadlines().next().map(|(_, until)| until - now)
    }

    #[test]
    fn only_an_attempt_after_a_failure_continues_the_backoff() {
        let now = Instant::now();
        let mut pacing = RearmPacing::default();

        pacing.started(&route());
        assert!(!pacing.contains(&route()), "a first attempt has no history");
        assert_eq!(pacing.failed_offline(&route(), now), Failure::First);
        assert_eq!(waits(&pacing, now), Some(RETRY_DELAY));
        assert!(pacing.blocks(&route(), now));
        assert!(!pacing.blocks(&route(), now + RETRY_DELAY));

        pacing.started(&route());
        assert_eq!(waits(&pacing, now), None, "an attempt has no deadline");
        assert_eq!(pacing.failed_offline(&route(), now), Failure::StillOffline);
        assert_eq!(waits(&pacing, now), Some(RETRY_DELAY * 2));
    }

    #[test]
    fn a_stopped_session_leaves_no_history() {
        let now = Instant::now();
        let mut pacing = RearmPacing::default();
        pacing.failed_offline(&route(), now);
        pacing.started(&route());
        pacing.stopped(&route());

        assert!(!pacing.contains(&route()));
        assert_eq!(pacing.failed_offline(&route(), now), Failure::First);
    }

    #[test]
    fn a_busy_receiver_neither_advances_nor_ends_the_backoff() {
        let now = Instant::now();
        let mut pacing = RearmPacing::default();
        pacing.failed_offline(&route(), now);
        pacing.postponed(&route(), now);
        assert_eq!(waits(&pacing, now), Some(RETRY_DELAY));

        pacing.started(&route());
        assert_eq!(pacing.failed_offline(&route(), now), Failure::StillOffline);
        assert_eq!(waits(&pacing, now), Some(RETRY_DELAY * 2));
    }

    #[test]
    fn a_publication_ends_only_the_waits_it_answers() {
        let now = Instant::now();
        let mut pacing = RearmPacing::default();

        pacing.failed_offline(&route(), now);
        pacing.follow(|_| Some(false), now);
        assert!(pacing.blocks(&route(), now), "still offline keeps waiting");
        pacing.follow(|_| Some(true), now);
        assert!(!pacing.blocks(&route(), now), "back online is due at once");

        pacing.failed_online(&route(), now);
        pacing.follow(|_| Some(true), now);
        assert!(
            pacing.blocks(&route(), now),
            "a keyboard that failed online keeps its delay"
        );

        pacing.follow(|_| None, now);
        assert!(!pacing.contains(&route()), "unpublished has nothing to arm");
    }
}
