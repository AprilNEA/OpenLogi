use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBackoff, ExponentialBuilder};
use tokio::time::Instant;

pub(super) const RETRY_DELAY: Duration = Duration::from_secs(1);

pub(super) const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);

/// For a device that keeps failing the same way.
#[derive(Debug)]
pub(super) struct RetryBackoff(ExponentialBackoff);

impl RetryBackoff {
    pub(super) fn new() -> Self {
        Self(
            ExponentialBuilder::new()
                .with_min_delay(RETRY_DELAY)
                .with_max_delay(MAX_RETRY_DELAY)
                .without_max_times()
                .build(),
        )
    }

    /// The backoff has no retry limit, so it never runs out; the cap stands in
    /// if it somehow did.
    pub(super) fn next_delay(&mut self) -> Duration {
        self.0.next().unwrap_or(MAX_RETRY_DELAY)
    }
}

/// A manager with nothing due waits here forever, leaving its `select!` to the
/// arms that can still make progress.
pub(crate) async fn wait_for_deadline(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        tokio::time::sleep_until(deadline).await;
    } else {
        std::future::pending::<()>().await;
    }
}
