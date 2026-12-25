//! Where a captured main wheel's reports can go: to the agent while Windows
//! delivers the scrolling it posts, to the OS while Windows drops it.

use std::thread;
use std::time::Duration;

use openlogi_hid::session::gesture::MainWheelReports;
use tokio::sync::watch;
use tracing::warn;

/// How soon the wheel follows the pointer or the focus into another window.
/// Windows announces neither the window under the pointer nor its integrity
/// level, so both are read this often.
const PERIOD: Duration = Duration::from_millis(50);

/// Watch where the main wheel's reports should go. Only Windows ever drops
/// posted scrolling, so elsewhere the value never changes.
#[must_use]
pub fn spawn() -> watch::Receiver<MainWheelReports> {
    let (tx, rx) = watch::channel(MainWheelReports::default());
    if !cfg!(target_os = "windows") {
        return rx;
    }
    let spawned = thread::Builder::new()
        .name("openlogi-wheel-reports".into())
        .spawn(move || {
            while !tx.is_closed() {
                let current = if openlogi_inject::posted_scroll_arrives() {
                    MainWheelReports::Diverted
                } else {
                    MainWheelReports::Native
                };
                tx.send_if_modified(|published| std::mem::replace(published, current) != current);
                thread::sleep(PERIOD);
            }
        });
    if let Err(error) = spawned {
        warn!(
            %error,
            "could not spawn watcher — a smooth wheel will not scroll elevated windows"
        );
    }
    rx
}
