//! When to reinstall an OS input hook that stopped under the agent.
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

/// The reinstall schedule for a hook that stopped on its own.
#[derive(Debug, Default)]
pub(super) struct HookRetry {
    /// When the next reinstall is due; `None` while none is wanted.
    due_at: Option<Instant>,
    /// The delay the last loss waited.
    delay: Duration,
    /// When the hook was last installed.
    installed_at: Option<Instant>,
}

impl HookRetry {
    /// The hook stopped on its own, or a reinstall failed: schedule the next
    /// attempt. A hook that ran for longer than the longest delay since it
    /// was installed starts the backoff over.
    pub(super) fn lost(&mut self, now: Instant) {
        let healthy_run = self
            .installed_at
            .is_some_and(|installed| now.saturating_duration_since(installed) > MAX_DELAY);
        self.delay = if self.delay.is_zero() || healthy_run {
            FIRST_DELAY
        } else {
            (self.delay * 2).min(MAX_DELAY)
        };
        self.installed_at = None;
        self.due_at = Some(now + self.delay);
    }

    /// Whether a reinstall is due at `now`. Consumes the attempt.
    pub(super) fn take_due(&mut self, now: Instant) -> bool {
        if self.due_at.is_some_and(|due| now >= due) {
            self.due_at = None;
            return true;
        }
        false
    }

    /// The hook is off on purpose (its grant was revoked): nothing is due.
    pub(super) fn cancel(&mut self) {
        self.due_at = None;
    }

    /// A hook was installed, by a reinstall or otherwise: nothing is due.
    pub(super) fn installed(&mut self, now: Instant) {
        self.due_at = None;
        self.installed_at = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_due_until_the_hook_is_lost() {
        let now = Instant::now();
        let mut retry = HookRetry::default();
        assert!(!retry.take_due(now + MAX_DELAY));
    }

    /// Each loss in a row waits twice as long, up to the cap, and an attempt
    /// is handed out once.
    #[test]
    fn repeated_losses_back_off_to_the_cap() {
        let mut now = Instant::now();
        let mut retry = HookRetry::default();
        let mut expected = FIRST_DELAY;
        for _ in 0..10 {
            retry.lost(now);
            assert!(!retry.take_due(now + expected.saturating_sub(Duration::from_millis(1))));
            now += expected;
            assert!(retry.take_due(now));
            assert!(!retry.take_due(now), "one attempt per loss");
            retry.installed(now);
            expected = (expected * 2).min(MAX_DELAY);
        }
        assert_eq!(retry.delay, MAX_DELAY);
    }

    /// A hook that stayed up longer than the cap is not penalised for the
    /// losses before it.
    #[test]
    fn a_long_healthy_run_resets_the_backoff() {
        let now = Instant::now();
        let mut retry = HookRetry::default();
        retry.lost(now);
        retry.lost(now);
        assert_eq!(retry.delay, FIRST_DELAY * 2);
        retry.installed(now);
        retry.lost(now + MAX_DELAY + Duration::from_secs(1));
        assert_eq!(retry.delay, FIRST_DELAY);
    }

    /// Installing the hook another way, such as an Accessibility grant,
    /// cancels a pending reinstall.
    #[test]
    fn an_installed_hook_cancels_the_pending_attempt() {
        let now = Instant::now();
        let mut retry = HookRetry::default();
        retry.lost(now);
        retry.installed(now);
        assert!(!retry.take_due(now + MAX_DELAY));
    }

    /// A hook turned off on purpose is not reinstalled behind the user's back.
    #[test]
    fn a_cancelled_retry_is_never_due() {
        let now = Instant::now();
        let mut retry = HookRetry::default();
        retry.lost(now);
        retry.cancel();
        assert!(!retry.take_due(now + MAX_DELAY));
    }
}
