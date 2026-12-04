//! `0x8071` software control the agent took this session, owed back to the
//! firmware when it leaves.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use openlogi_core::config::Lighting;
use openlogi_hid::write::RgbControlLease;
use openlogi_hid::{DeviceRoute, WeakSharedChannel};
use tokio::sync::watch;
use tokio::time::Instant;
use tracing::warn;

/// Every route the agent's lighting writes claimed since startup, bound to the
/// connection each claim went through, with the configured lighting to paint
/// again after a wake: `None` when the config has none.
pub(crate) static SESSION: LazyLock<Leases<WeakSharedChannel, RgbControlLease, Option<Lighting>>> =
    LazyLock::new(Leases::default);

/// Leases keyed by route, each bound to the connection `B` it was taken
/// through and carrying the paint `P` last written under it, and the gate
/// that lets the exit wait for writes still running.
pub(crate) struct Leases<B, L, P> {
    held: Mutex<HashMap<String, Held<B, L, P>>>,
    gate: watch::Sender<Gate>,
}

struct Held<B, L, P> {
    route: DeviceRoute,
    binding: B,
    lease: L,
    /// Dropped with the lease, which closes the wake listener's receiver.
    painted: watch::Sender<P>,
}

#[derive(Default)]
struct Gate {
    closed: bool,
    in_flight: usize,
}

impl<B, L, P> Default for Leases<B, L, P> {
    fn default() -> Self {
        Self {
            held: Mutex::new(HashMap::new()),
            gate: watch::Sender::new(Gate::default()),
        }
    }
}

impl<B, L, P> Leases<B, L, P> {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Held<B, L, P>>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Admit one lighting write, or `None` once the agent is leaving. Hold the
    /// ticket until the write records its lease or gives up.
    pub(crate) fn admit(&self) -> Option<WriteTicket<'_, B, L, P>> {
        let mut admitted = false;
        self.gate.send_if_modified(|gate| {
            admitted = !gate.closed;
            if admitted {
                gate.in_flight += 1;
            }
            admitted
        });
        admitted.then(|| WriteTicket { leases: self })
    }

    /// Refuse new writes, wait until `deadline` for admitted ones to record
    /// their leases, then remove and return every lease. A write still running
    /// at the deadline keeps the control it takes. Each removed lease closes
    /// the receiver [`WriteTicket::record`] gave for it.
    pub(crate) async fn close(&self, deadline: Instant) -> Vec<(DeviceRoute, B, L)> {
        self.gate.send_modify(|gate| gate.closed = true);
        let mut gate = self.gate.subscribe();
        let settled = tokio::time::timeout_at(deadline, gate.wait_for(|gate| gate.in_flight == 0))
            .await
            .is_ok();
        if !settled {
            let in_flight = self.gate.borrow().in_flight;
            warn!(
                in_flight,
                "lighting writes still running at exit keep their RGB control"
            );
        }
        self.lock()
            .drain()
            .map(|(_, held)| (held.route, held.binding, held.lease))
            .collect()
    }

    /// Give the lease of `route`, if any, `painted` as its paint, for a
    /// config change that wrote nothing.
    pub(crate) fn repaint_with(&self, route: &DeviceRoute, painted: P) {
        if let Some(held) = self.lock().get(&route.to_string()) {
            held.painted.send_replace(painted);
        }
    }

    /// Wait for the admitted writes to record their leases, as
    /// [`Self::close`] does, and remove the lease of `route`.
    #[cfg(test)]
    pub(crate) async fn forget(&self, route: &DeviceRoute) {
        self.settled().await;
        self.lock().remove(&route.to_string());
    }

    /// Wait until no admitted write is running.
    #[cfg(test)]
    pub(crate) async fn settled(&self) {
        let mut gate = self.gate.subscribe();
        let _ = gate.wait_for(|gate| gate.in_flight == 0).await;
    }
}

/// One admitted lighting write. [`Leases::close`] waits until it is recorded
/// or dropped.
pub(crate) struct WriteTicket<'a, B, L, P> {
    leases: &'a Leases<B, L, P>,
}

/// A lease that knows whether it continues an earlier claim on the same
/// connection.
pub(crate) trait Claim {
    /// Whether `self` continues `earlier`'s claim rather than one taken on
    /// another device behind the same connection.
    fn continues(&self, earlier: &Self) -> bool;
}

impl Claim for RgbControlLease {
    fn continues(&self, earlier: &Self) -> bool {
        RgbControlLease::continues(self, earlier)
    }
}

impl<B: PartialEq, L: Claim, P> WriteTicket<'_, B, L, P> {
    /// Record `lease`, taken on `route` through `binding` with `painted`
    /// written under it. The first lease per
    /// claim is kept: later writes find control already held, so only the
    /// first knows the flags from before the claim. A lease through another
    /// connection replaces it, because another device now answers on the
    /// route, or the same one after a replug dropped its volatile state. So
    /// does a write to another device behind the same connection, such as
    /// one paired to the receiver slot since, even when it found control
    /// already held: that device is the one to hand back now.
    ///
    /// Nothing else voids a lease. Inventory snapshots trail the channel a
    /// write goes through, so dropping a route's lease when a snapshot shows
    /// its device gone could erase a claim already taken on its replacement.
    /// The release checks the device instead.
    ///
    /// Returns a receiver for the wake listener of the claim: it holds the
    /// paint last written under the recorded lease, and closes when that
    /// lease is replaced or released. `None` when `lease` continues the
    /// recorded claim and that claim's receiver is still held.
    pub(crate) fn record(
        self,
        route: &DeviceRoute,
        binding: B,
        lease: L,
        painted: P,
    ) -> Option<watch::Receiver<P>> {
        let mut held = self.leases.lock();
        let key = route.to_string();
        if let Some(held) = held.get_mut(&key)
            && held.binding == binding
            && lease.continues(&held.lease)
        {
            held.painted.send_replace(painted);
            // A listener that stopped with its connection gets a successor.
            return held.painted.is_closed().then(|| held.painted.subscribe());
        }
        let (painted, listener) = watch::channel(painted);
        held.insert(
            key,
            Held {
                route: route.clone(),
                binding,
                lease,
                painted,
            },
        );
        Some(listener)
    }
}

impl<B, L, P> Drop for WriteTicket<'_, B, L, P> {
    fn drop(&mut self) {
        self.leases.gate.send_modify(|gate| gate.in_flight -= 1);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn route(slot: u8) -> DeviceRoute {
        DeviceRoute::Unifying {
            receiver_uid: "rgb-lease".into(),
            slot,
        }
    }

    /// A test lease: the flags it recorded, and the unit ID of the device
    /// the write reached (`None` for one without `0x0003`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Lease(u8, Option<u8>);

    impl Claim for Lease {
        fn continues(&self, earlier: &Self) -> bool {
            self.1 == earlier.1
        }
    }

    fn sorted(mut leases: Vec<(DeviceRoute, u8, Lease)>) -> Vec<(DeviceRoute, u8, Lease)> {
        leases.sort_by_key(|(route, ..)| route.to_string());
        leases
    }

    /// The leases of these tests carry the paint `u8`.
    type TestLeases = Leases<u8, Lease, u8>;

    fn record(
        leases: &TestLeases,
        slot: u8,
        connection: u8,
        lease: Lease,
    ) -> Option<watch::Receiver<u8>> {
        leases
            .admit()
            .unwrap()
            .record(&route(slot), connection, lease, lease.0)
    }

    #[tokio::test(start_paused = true)]
    async fn keeps_the_first_lease_per_connection_and_replaces_another_connection() {
        let leases = Leases::default();
        // Only a stored lease starts a wake listener.
        let first = record(&leases, 1, 1, Lease(0x82, Some(7)));
        assert!(first.is_some());
        assert!(record(&leases, 1, 1, Lease(0x83, Some(7))).is_none());
        assert!(record(&leases, 1, 1, Lease(0x84, Some(7))).is_none());
        let mut other_slot = record(&leases, 2, 1, Lease(0x84, None)).unwrap();
        let mut replacement = record(&leases, 2, 2, Lease(0x85, None)).unwrap();
        // A replaced lease stops the listener of its claim.
        assert!(other_slot.changed().await.is_err());

        let mut first = first.unwrap();
        assert_eq!(*first.borrow_and_update(), 0x84, "the last paint");
        let closed = sorted(leases.close(Instant::now()).await);
        assert_eq!(
            closed,
            [
                (route(1), 1, Lease(0x82, Some(7))),
                (route(2), 2, Lease(0x85, None))
            ]
        );
        // The release stops every listener.
        assert!(first.changed().await.is_err());
        assert!(replacement.changed().await.is_err());
        assert!(leases.close(Instant::now()).await.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_config_change_replaces_the_paint_of_the_lease() {
        let leases = Leases::default();
        let mut listener = record(&leases, 1, 1, Lease(0x82, Some(7))).unwrap();
        leases.repaint_with(&route(1), 0x10);
        leases.repaint_with(&route(2), 0x20);
        assert_eq!(*listener.borrow_and_update(), 0x10);
    }

    #[tokio::test(start_paused = true)]
    async fn a_continued_claim_whose_listener_stopped_gets_a_new_one() {
        let leases = Leases::default();
        drop(record(&leases, 1, 1, Lease(0x82, Some(7))));
        let mut listener = record(&leases, 1, 1, Lease(0x83, Some(7))).unwrap();
        assert_eq!(*listener.borrow_and_update(), 0x83);
        assert!(record(&leases, 1, 1, Lease(0x84, Some(7))).is_none());

        let closed = leases.close(Instant::now()).await;
        assert_eq!(closed, [(route(1), 1, Lease(0x82, Some(7)))]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_write_to_another_device_replaces_the_lease() {
        // Device 7 left the receiver slot and device 9 was paired to it: the
        // connection is the receiver's, unchanged, but 9's lease is its own,
        // whether its first write claimed or found control already held.
        let leases = Leases::default();
        record(&leases, 1, 1, Lease(0x82, Some(7)));
        record(&leases, 1, 1, Lease(0x80, Some(9)));
        record(&leases, 1, 1, Lease(0x81, Some(9)));

        let closed = leases.close(Instant::now()).await;
        assert_eq!(closed, [(route(1), 1, Lease(0x80, Some(9)))]);
    }

    #[tokio::test(start_paused = true)]
    async fn close_waits_for_admitted_writes_and_refuses_new_ones() {
        let leases = Leases::default();
        let recorded = leases.admit().unwrap();
        let abandoned = leases.admit().unwrap();
        let write = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            drop(abandoned);
            tokio::time::sleep(Duration::from_millis(300)).await;
            recorded.record(&route(1), 1, Lease(0x82, None), 0);
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        let ((), closed) = tokio::join!(write, leases.close(deadline));

        assert_eq!(closed, [(route(1), 1, Lease(0x82, None))]);
        assert!(
            Instant::now() < deadline,
            "close returns once writes settle"
        );
        assert!(leases.admit().is_none(), "no write starts after close");
    }

    #[tokio::test(start_paused = true)]
    async fn close_gives_up_on_a_write_still_running_at_the_deadline() {
        let leases = TestLeases::default();
        let running = leases.admit().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);

        assert!(leases.close(deadline).await.is_empty());
        assert_eq!(Instant::now(), deadline);
        drop(running);
    }
}
