//! Where a captured main wheel's reports can go: to the agent while Windows
//! delivers the scrolling it posts, to the OS while Windows drops it.

use std::time::Duration;

use openlogi_hid::session::gesture::MainWheelReports;
use tokio::sync::watch;
use tokio::time::{Instant, MissedTickBehavior, interval_at};

/// How soon the wheel follows the pointer or the focus into another window.
/// Windows announces neither the window under the pointer nor its integrity
/// level, so both are read this often.
const PERIOD: Duration = Duration::from_millis(50);

/// Watch where the main wheel's reports should go. Only Windows ever drops
/// posted scrolling, so elsewhere the value never changes. Needs a Tokio
/// runtime.
#[must_use]
pub fn spawn() -> watch::Receiver<MainWheelReports> {
    let arrives = openlogi_inject::posted_scroll_arrives;
    let (tx, rx) = watch::channel(reports(arrives()));
    if cfg!(target_os = "windows") {
        tokio::spawn(follow(tx, arrives));
    }
    rx
}

/// Where the reports should go when posted scrolling `arrives` or not.
fn reports(arrives: bool) -> MainWheelReports {
    if arrives {
        MainWheelReports::Diverted
    } else {
        MainWheelReports::Native
    }
}

/// Publish what `arrives` says every [`PERIOD`], until nobody listens.
async fn follow(tx: watch::Sender<MainWheelReports>, arrives: impl Fn() -> bool) {
    let mut ticker = interval_at(Instant::now() + PERIOD, PERIOD);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            () = tx.closed() => return,
        }
        let current = reports(arrives());
        tx.send_if_modified(|published| std::mem::replace(published, current) != current);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    /// The value the watch starts with was just read, so the first check comes
    /// a period later, and each next one a period after that.
    #[tokio::test(start_paused = true)]
    async fn checks_come_once_a_period_and_publish_only_changes() {
        let start = Instant::now();
        let checks = Arc::new(Mutex::new(Vec::new()));
        let (tx, mut rx) = watch::channel(MainWheelReports::Diverted);
        let seen = Arc::clone(&checks);
        let watcher = tokio::spawn(follow(tx, move || {
            let mut seen = seen.lock().unwrap();
            seen.push(start.elapsed());
            seen.len() < 3
        }));

        tokio::time::timeout(PERIOD * 10, rx.changed())
            .await
            .expect("the change is published")
            .unwrap();
        assert_eq!(*rx.borrow_and_update(), MainWheelReports::Native);
        let due = [PERIOD, PERIOD * 2, PERIOD * 3];
        assert_eq!(*checks.lock().unwrap(), due);

        drop(rx);
        tokio::time::timeout(PERIOD * 10, watcher)
            .await
            .expect("the watcher ends with its last listener")
            .unwrap();
    }
}
