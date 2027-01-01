//! When to retry an OS input hook that failed to install or stopped.
//!
//! A hook can end without being asked to: the macOS tap gives itself up when
//! the system keeps disabling it, and a Windows message pump can fail. Losing
//! it hands scroll inversion back to the wheels' firmware and leaves every
//! remapped button native, so the agent installs it again — after a delay
//! that grows while the hook keeps dying, so a system that keeps disabling
//! the tap is not fought over.

use std::time::{Duration, Instant};

/// The first delay before reinstalling a lost hook.
const FIRST_DELAY: Duration = Duration::from_secs(5);
/// The longest delay between reinstalls.
const MAX_DELAY: Duration = Duration::from_secs(300);

/// Where the reinstall schedule stands. One phase at a time, and the methods
/// below are its only transitions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum HookRetry {
    /// Nothing to reinstall: no hook was lost, or it is off on purpose.
    #[default]
    Off,
    /// The hook is installed. `delay` is what the losses before it had backed
    /// off to; zero when it has not been lost since the schedule was off.
    Installed { at: Instant, delay: Duration },
    /// The hook was lost; a reinstall is due at `due`.
    Waiting { due: Instant, delay: Duration },
    /// A reinstall was handed out and has not reported back.
    Attempting { delay: Duration },
}

impl HookRetry {
    /// Records every installation result, including the first attempt.
    pub(super) fn after_install<T>(&mut self, hook: Option<T>, now: Instant) -> Option<T> {
        if hook.is_some() {
            self.installed(now);
        } else {
            self.lost(now);
        }
        hook
    }

    /// The hook stopped on its own, or a reinstall failed: schedule the next
    /// attempt. Each loss in a row waits twice as long, up to the cap; a hook
    /// that ran for longer than the cap starts the backoff over.
    pub(super) fn lost(&mut self, now: Instant) {
        let delay = match *self {
            Self::Off => FIRST_DELAY,
            Self::Installed { at, delay } => {
                if delay.is_zero() || now.saturating_duration_since(at) > MAX_DELAY {
                    FIRST_DELAY
                } else {
                    doubled(delay)
                }
            }
            Self::Waiting { delay, .. } | Self::Attempting { delay } => doubled(delay),
        };
        *self = Self::Waiting {
            due: now + delay,
            delay,
        };
    }

    /// Resolves when the scheduled reinstall is due, and never while none is.
    pub(super) async fn until_due(self) {
        match self {
            Self::Waiting { due, .. } => tokio::time::sleep_until(due.into()).await,
            Self::Off | Self::Installed { .. } | Self::Attempting { .. } => {
                std::future::pending::<()>().await;
            }
        }
    }

    /// Whether a reinstall is due at `now`. Hands out one attempt per loss.
    pub(super) fn take_due(&mut self, now: Instant) -> bool {
        match *self {
            Self::Waiting { due, delay } if now >= due => {
                *self = Self::Attempting { delay };
                true
            }
            _ => false,
        }
    }

    /// The hook is off on purpose (its grant was revoked): nothing is due.
    pub(super) fn cancel(&mut self) {
        *self = Self::Off;
    }

    /// A hook was installed, by a reinstall or otherwise: nothing is due.
    fn installed(&mut self, now: Instant) {
        let delay = match *self {
            Self::Off => Duration::ZERO,
            Self::Installed { delay, .. }
            | Self::Waiting { delay, .. }
            | Self::Attempting { delay } => delay,
        };
        *self = Self::Installed { at: now, delay };
    }
}

fn doubled(delay: Duration) -> Duration {
    (delay * 2).min(MAX_DELAY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_first_install_is_retried_without_another_permission_event() {
        let now = Instant::now();
        let mut retry = HookRetry::default();
        assert_eq!(retry.after_install(None::<()>, now), None);
        assert!(!retry.take_due(now + FIRST_DELAY.saturating_sub(Duration::from_nanos(1))));
        assert!(retry.take_due(now + FIRST_DELAY));
        assert_eq!(retry.after_install(Some(()), now + FIRST_DELAY), Some(()));
        assert!(!retry.take_due(now + MAX_DELAY));
    }

    #[test]
    fn a_failed_install_after_revocation_starts_a_new_retry_schedule() {
        let now = Instant::now();
        let mut retry = HookRetry::default();
        assert_eq!(retry.after_install(Some(()), now), Some(()));
        retry.cancel();
        assert!(!retry.take_due(now + MAX_DELAY));

        let granted_at = now + MAX_DELAY;
        assert_eq!(retry.after_install(None::<()>, granted_at), None);
        assert!(!retry.take_due(granted_at + FIRST_DELAY.saturating_sub(Duration::from_nanos(1))));
        assert!(retry.take_due(granted_at + FIRST_DELAY));
        assert_eq!(
            retry.after_install(None::<()>, granted_at + FIRST_DELAY),
            None
        );
        assert!(
            !retry.take_due(granted_at + (FIRST_DELAY * 3).saturating_sub(Duration::from_nanos(1)))
        );
        assert!(retry.take_due(granted_at + FIRST_DELAY * 3));

        retry.cancel();
        assert!(!retry.take_due(granted_at + MAX_DELAY));
    }

    fn waited(retry: HookRetry) -> Duration {
        match retry {
            HookRetry::Waiting { delay, .. } => delay,
            other => panic!("expected a scheduled reinstall, got {other:?}"),
        }
    }

    /// Nothing is handed out while nothing was lost, while the hook is
    /// installed, or twice for one loss.
    #[test]
    fn an_attempt_is_due_only_after_a_loss() {
        let now = Instant::now();
        let mut retry = HookRetry::default();
        assert!(!retry.take_due(now + MAX_DELAY), "off");
        retry.installed(now);
        assert!(!retry.take_due(now + MAX_DELAY), "installed");
        retry.lost(now);
        assert!(!retry.take_due(now + FIRST_DELAY.saturating_sub(Duration::from_millis(1))));
        assert!(retry.take_due(now + FIRST_DELAY));
        assert!(!retry.take_due(now + MAX_DELAY), "one attempt per loss");
        assert_eq!(retry, HookRetry::Attempting { delay: FIRST_DELAY });
    }

    /// The schedule itself says when to look again, so a reinstall does not
    /// wait for an unrelated event: an idle agent may see none for half a
    /// minute.
    #[tokio::test(start_paused = true)]
    async fn hook_retry_runs_without_watcher_events() {
        let mut retry = HookRetry::default();
        let idle = tokio::time::timeout(MAX_DELAY, retry.until_due()).await;
        assert!(idle.is_err(), "nothing is scheduled");

        let lost_at = tokio::time::Instant::now();
        retry.lost(lost_at.into_std());
        tokio::time::timeout(FIRST_DELAY + Duration::from_secs(1), retry.until_due())
            .await
            .expect("a lost hook wakes the loop when its reinstall is due");
        let woke = tokio::time::Instant::now();
        assert!(retry.take_due(woke.into_std()));

        retry.installed(woke.into_std());
        let installed = tokio::time::timeout(MAX_DELAY, retry.until_due()).await;
        assert!(installed.is_err(), "an installed hook schedules nothing");
    }

    /// Each loss in a row waits twice as long, up to the cap, whether the
    /// reinstall failed or the reinstalled hook died again soon.
    #[test]
    fn repeated_losses_back_off_to_the_cap() {
        let mut now = Instant::now();
        let mut retry = HookRetry::default();
        let mut expected = FIRST_DELAY;
        for round in 0..10 {
            retry.lost(now);
            assert_eq!(waited(retry), expected);
            now += expected;
            assert!(retry.take_due(now));
            if round % 2 == 0 {
                retry.installed(now);
            }
            expected = doubled(expected);
        }
        assert_eq!(expected, MAX_DELAY);
    }

    /// A hook that stayed up longer than the cap is not penalised for the
    /// losses before it.
    #[test]
    fn a_long_healthy_run_resets_the_backoff() {
        let now = Instant::now();
        let mut retry = HookRetry::default();
        retry.lost(now);
        retry.lost(now);
        assert_eq!(waited(retry), FIRST_DELAY * 2);
        retry.installed(now);
        retry.lost(now + MAX_DELAY + Duration::from_secs(1));
        assert_eq!(waited(retry), FIRST_DELAY);
    }

    /// Installing the hook another way, such as an Accessibility grant,
    /// cancels a pending reinstall but keeps the backoff it had reached.
    #[test]
    fn an_installed_hook_cancels_the_pending_attempt() {
        let now = Instant::now();
        let mut retry = HookRetry::default();
        retry.lost(now);
        retry.lost(now);
        retry.installed(now);
        assert!(!retry.take_due(now + MAX_DELAY));
        retry.lost(now + Duration::from_secs(1));
        assert_eq!(waited(retry), FIRST_DELAY * 4);
    }

    /// A hook turned off on purpose is not reinstalled behind the user's back,
    /// and the next loss after it starts the backoff over.
    #[test]
    fn a_cancelled_retry_is_never_due() {
        let now = Instant::now();
        let mut retry = HookRetry::default();
        retry.lost(now);
        retry.lost(now);
        retry.cancel();
        assert!(!retry.take_due(now + MAX_DELAY));
        retry.lost(now);
        assert_eq!(waited(retry), FIRST_DELAY);
    }
}
