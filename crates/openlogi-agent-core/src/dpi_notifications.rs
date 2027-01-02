//! Confirmed manual DPI changes for the agent's native notification backend.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use openlogi_hid::{ChannelRegistry, DeviceRoute, Dpi, SharedChannel, WeakSharedChannel};
use tokio::sync::broadcast;

use crate::hardware::{ConnectedSensor, WriteTicket};

/// A sensor change that can become stale while waiting to be displayed.
#[derive(Clone)]
pub struct DpiNotice {
    /// Mouse whose sensor confirmed the change.
    pub route: DeviceRoute,
    /// The confirmed DPI.
    pub dpi: Dpi,
    ticket: WriteTicket,
    registry: ChannelRegistry,
    connection: WeakSharedChannel,
    sensor: ConnectedSensor,
    created: Instant,
}

impl DpiNotice {
    /// A notification should never appear long after the change, after a
    /// newer write has been requested for this mouse, or after the mouse
    /// reconnected, which can reset its DPI.
    #[must_use]
    pub(crate) fn is_current(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.created) < Duration::from_secs(2)
            && self.ticket.is_current()
            && self.sensor.is_current()
            && self
                .connection
                .upgrade()
                .is_some_and(|channel| self.registry.is_current(&channel))
    }
}

#[derive(Default)]
enum NoticeClock {
    #[default]
    System,
    #[cfg(test)]
    Manual(std::sync::Mutex<Instant>),
}

impl NoticeClock {
    fn now(&self) -> Instant {
        match self {
            Self::System => Instant::now(),
            #[cfg(test)]
            Self::Manual(now) => *now
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        }
    }
}

/// Publishes native DPI feedback independently of the existing overlay.
#[derive(Default)]
pub struct DpiNotifications {
    enabled: AtomicBool,
    changes: OnceLock<broadcast::Sender<DpiNotice>>,
    clock: NoticeClock,
}

impl DpiNotifications {
    pub(crate) fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    /// Whether to collect and display notification feedback. With no native
    /// backend attached, the normal write needs no additional sensor read.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.active_sender().is_some()
    }

    /// Whether the notice is still eligible for delivery at the current time.
    #[must_use]
    pub fn should_show(&self, notice: &DpiNotice) -> bool {
        self.enabled() && notice.is_current(self.clock.now())
    }

    fn active_sender(&self) -> Option<&broadcast::Sender<DpiNotice>> {
        if !self.enabled.load(Ordering::Relaxed) {
            return None;
        }
        self.changes
            .get()
            .filter(|sender| sender.receiver_count() != 0)
    }

    /// Subscribe to new changes. A slow backend keeps only the newest events.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<DpiNotice> {
        self.changes
            .get_or_init(|| broadcast::channel(16).0)
            .subscribe()
    }

    pub(crate) fn publish(
        &self,
        channel: &SharedChannel,
        registry: &ChannelRegistry,
        sensor: ConnectedSensor,
        dpi: Dpi,
        ticket: &WriteTicket,
    ) {
        if let Some(sender) = self.active_sender()
            && ticket.is_current()
        {
            let _ = sender.send(DpiNotice {
                route: channel.route().clone(),
                dpi,
                ticket: ticket.clone(),
                registry: registry.clone(),
                connection: channel.downgrade(),
                sensor,
                created: self.clock.now(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::hardware::{SensorDpis, WriteOrder};
    use crate::test_support::publish_dpi_mouse;

    #[tokio::test]
    async fn dpi_notice_expiry_boundary() {
        let registry = ChannelRegistry::default();
        let route = DeviceRoute::Bolt {
            receiver_uid: "test".into(),
            slot: 1,
        };
        publish_dpi_mouse(&registry, route.clone(), || true).await;
        let channel = registry.lookup(&route).unwrap();
        let ticket = WriteOrder::default().request(&route);
        // Offset the fake clock so either use of the system clock would fail.
        let published_at = Instant::now() + Duration::from_secs(60);
        let notifications = DpiNotifications {
            clock: NoticeClock::Manual(Mutex::new(published_at)),
            ..DpiNotifications::default()
        };
        let NoticeClock::Manual(now) = &notifications.clock else {
            panic!("expected the manual clock");
        };
        notifications.set_enabled(true);
        let mut notices = notifications.subscribe();
        let sensor = SensorDpis::default().connected(&channel);
        notifications.publish(&channel, &registry, sensor, Dpi::new(1600), &ticket);

        let notice = notices.try_recv().unwrap();
        let deadline = published_at + Duration::from_secs(2);
        *now.lock().unwrap() = deadline.checked_sub(Duration::from_nanos(1)).unwrap();
        assert!(
            notifications.should_show(&notice),
            "fresh just before two seconds"
        );
        *now.lock().unwrap() = deadline;
        assert!(
            !notifications.should_show(&notice),
            "expired at two seconds"
        );
    }
}
