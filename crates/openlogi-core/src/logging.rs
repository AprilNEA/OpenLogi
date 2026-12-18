//! The `tracing` setup every OpenLogi process shares.
//!
//! Which variable holds the filter and what a process logs without it are one
//! decision ([`crate::env::LOG`], [`crate::env::LOG_DEFAULT`]); so is turning
//! the two into a filter. A process that spells that step itself can fall back
//! to something else, or to nothing, and nobody would notice until a bug report
//! arrives without logs. Behind the `logging` feature so the portable core
//! stays free of `tracing-subscriber`.

use std::fmt::Write as _;
use std::sync::{Mutex, PoisonError};

use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt as _};
use tracing_subscriber::util::SubscriberInitExt as _;

/// How many times in a row the same event still reaches the log.
pub const REPEATS_KEPT: u32 = 10;

/// Drops an event that repeats the previous one (same level, target and
/// fields) more than [`REPEATS_KEPT`] times in a row, until a different event
/// arrives.
///
/// A loop that fails the same way on every iteration otherwise writes one line
/// per pass: a dead Wayland connection filled journals with tens of gigabytes
/// of one `Protocol error` line in minutes (#1989). Consecutive identical lines
/// carry nothing new, so keeping the first few loses no diagnosis.
#[derive(Default)]
pub struct RepeatGate {
    last: Mutex<(String, u32)>,
}

impl<S: Subscriber> Layer<S> for RepeatGate {
    fn event_enabled(&self, event: &Event<'_>, _ctx: Context<'_, S>) -> bool {
        let metadata = event.metadata();
        let mut key = format!("{} {}", metadata.level(), metadata.target());
        event.record(&mut FieldText(&mut key));
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if last.0 == key {
            last.1 = last.1.saturating_add(1);
            last.1 < REPEATS_KEPT
        } else {
            *last = (key, 0);
            true
        }
    }
}

/// Appends each field of an event as ` name=value`.
struct FieldText<'a>(&'a mut String);

impl Visit for FieldText<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let _ = write!(self.0, " {}={value:?}", field.name());
    }
}

/// The filter every process installs: [`crate::env::LOG`] when it is set and
/// parses, otherwise [`crate::env::LOG_DEFAULT`].
#[must_use]
pub fn env_filter() -> EnvFilter {
    EnvFilter::try_from_env(crate::env::LOG)
        .unwrap_or_else(|_| EnvFilter::new(crate::env::LOG_DEFAULT))
}

/// Log to stderr through [`env_filter`] — the whole setup for a process that,
/// unlike the agent, keeps no log file of its own.
///
/// # Panics
///
/// If a global `tracing` subscriber is already installed; call it once, first
/// thing in `main`.
pub fn init_stderr() {
    tracing_subscriber::registry()
        .with(env_filter())
        .with(RepeatGate::default())
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .init();
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// Counts the events that reach it.
    struct Count(Arc<AtomicUsize>);

    impl<S: Subscriber> Layer<S> for Count {
        fn on_event(&self, _event: &Event<'_>, _ctx: Context<'_, S>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn logged(emit: impl FnOnce()) -> usize {
        let seen = Arc::new(AtomicUsize::new(0));
        let subscriber = tracing_subscriber::registry()
            .with(RepeatGate::default())
            .with(Count(Arc::clone(&seen)));
        tracing::subscriber::with_default(subscriber, emit);
        seen.load(Ordering::Relaxed)
    }

    #[test]
    fn a_repeating_event_reaches_the_log_only_repeats_kept_times() {
        let count = logged(|| {
            for _ in 0..50 {
                tracing::error!("Protocol error 0 on object wp_viewport@35");
            }
            tracing::error!("a different line");
            tracing::error!("Protocol error 0 on object wp_viewport@35");
        });
        assert_eq!(count, REPEATS_KEPT as usize + 2);
    }

    #[test]
    fn events_that_differ_in_a_field_all_reach_the_log() {
        let count = logged(|| {
            for attempt in 0..50 {
                tracing::warn!(attempt, "retrying");
            }
        });
        assert_eq!(count, 50);
    }
}
