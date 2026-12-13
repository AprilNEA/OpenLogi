//! `0x8071` software control the agent took this session, owed back to the
//! firmware when it leaves.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use openlogi_hid::write::RgbControlLease;
use openlogi_hid::{DeviceRoute, WeakSharedChannel};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;
use tracing::warn;

pub(super) type Session = Leases<WeakSharedChannel, RgbControlLease>;

/// How long the exit waits for an analog transfer to finish its current tag
/// before it gives up on the transport: one tag's worst case, a few blocks
/// each bounded by the HID++ response timeout.
pub(super) const TRANSFER_DRAIN_LIMIT: Duration = Duration::from_secs(6);
type HeldRoutes<B, L> = Arc<Mutex<HashMap<String, Held<B, L>>>>;

/// Leases keyed by route, each bound to the connection `B` it was taken
/// through, and the gate that lets the exit wait for writes still running.
#[derive(Clone)]
pub(crate) struct Leases<B, L> {
    held: HeldRoutes<B, L>,
    gate: watch::Sender<Gate>,
    // Config changes and release requests can reach the route lock in
    // either order. Only the latest intent may claim or retire a lease.
    order: super::WriteOrder,
}

struct Held<B, L> {
    route: DeviceRoute,
    binding: B,
    lease: L,
    // Each successful write supersedes the last paint, even if it
    // continues the original claim. Dropping this sender retires it.
    painting: Option<watch::Sender<()>>,
}

#[derive(Default)]
struct Gate {
    closed: bool,
    in_flight: usize,
    transfers: usize,
}

impl<B, L> Default for Leases<B, L> {
    fn default() -> Self {
        Self {
            held: Arc::default(),
            gate: watch::Sender::new(Gate::default()),
            order: super::WriteOrder::default(),
        }
    }
}

impl<B, L> Leases<B, L> {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Held<B, L>>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Admit only after acquiring the transport. An upload already in a
    /// native call must finish the tag or get an explicit transport error.
    pub(super) fn admit_transfer(&self) -> Option<Transfer<'_>> {
        self.enter(|gate| gate.transfers += 1)
            .then(|| Transfer(&self.gate))
    }

    fn enter(&self, count: impl FnOnce(&mut Gate)) -> bool {
        self.gate.send_if_modified(|gate| {
            if gate.closed {
                return false;
            }
            count(gate);
            true
        })
    }

    /// Admit one lighting write, or `None` once the agent is leaving. Hold the
    /// ticket until the write records its lease or gives up.
    pub(crate) fn admit(&self) -> Option<WriteTicket<B, L>>
    where
        B: Clone,
        L: Clone,
    {
        self.enter(|gate| gate.in_flight += 1).then(|| WriteTicket {
            leases: self.clone(),
        })
    }

    pub(super) fn configure(&self, route: &DeviceRoute) -> super::WriteTicket {
        self.order.latest_request(route)
    }

    pub(super) fn closed(&self) -> bool {
        self.gate.borrow().closed
    }

    /// Retire pending configurations and painters immediately. Take the
    /// lease under the route lock, after earlier native writes have drained.
    pub(super) fn stop_repaints(&self, route: &DeviceRoute) -> super::WriteTicket {
        let intent = self.order.latest_request(route);
        if let Some(held) = self.lock().get_mut(&route.to_string()) {
            held.painting = None;
        }
        intent
    }

    /// Wake only the painter that still owns this connection. The watch
    /// sender coalesces scans while a redraw is already in progress.
    pub(super) fn scan_complete(&self, route: &DeviceRoute, binding: &B)
    where
        B: PartialEq,
    {
        if let Some(held) = self.lock().get(&route.to_string())
            && &held.binding == binding
            && let Some(painter) = &held.painting
        {
            painter.send_replace(());
        }
    }

    /// Stop the painter of `binding`'s claim on `route` without touching the
    /// claim itself: a failed configuration must not leave the previous
    /// paint to be redrawn after the next switch scan.
    pub(super) fn retire_painter(&self, route: &DeviceRoute, binding: &B)
    where
        B: PartialEq,
    {
        if let Some(held) = self.lock().get_mut(&route.to_string())
            && &held.binding == binding
        {
            held.painting = None;
        }
    }

    /// Look up the debt without consuming it. The route lock serializes
    /// release completion with new claims, even during shutdown.
    pub(super) fn pending(
        &self,
        route: &DeviceRoute,
        intent: Option<&super::WriteTicket>,
    ) -> Option<(B, L)>
    where
        B: Clone,
        L: Clone,
    {
        let held = self.lock();
        if intent.is_some_and(|intent| !intent.is_current() || self.closed()) {
            return None;
        }
        held.get(&route.to_string())
            .map(|entry| (entry.binding.clone(), entry.lease.clone()))
    }

    pub(super) fn released(&self, route: &DeviceRoute, binding: &B, lease: &L)
    where
        B: PartialEq,
        L: PartialEq,
    {
        let mut held = self.lock();
        let key = route.to_string();
        if held
            .get(&key)
            .is_some_and(|entry| entry.binding == *binding && entry.lease == *lease)
        {
            held.remove(&key);
        }
    }

    /// Refuse new writes and snapshot outstanding claims after settlement.
    /// Even a failed exit worker must leave its claim recoverable.
    pub(crate) async fn close(&self, deadline: Instant) -> Vec<(DeviceRoute, B, L)>
    where
        B: Clone,
        L: Clone,
    {
        self.gate.send_modify(|gate| gate.closed = true);
        for held in self.lock().values_mut() {
            held.painting = None;
        }
        let mut gate = self.gate.subscribe();
        // The sender is alive throughout close. The release deadline
        // starts only after the last active transfer has drained, but a
        // native write that never completes must not hold the exit forever.
        let drained = tokio::time::timeout(
            TRANSFER_DRAIN_LIMIT,
            gate.wait_for(|gate| gate.transfers == 0),
        )
        .await
        .is_ok();
        if !drained {
            warn!(
                "an analog transfer still owns the transport at exit; its RGB release may not run"
            );
        }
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
            .values()
            .map(|held| (held.route.clone(), held.binding.clone(), held.lease.clone()))
            .collect()
    }
}

pub(super) struct Transfer<'a>(&'a watch::Sender<Gate>);

impl Drop for Transfer<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|gate| gate.transfers -= 1);
    }
}

/// One admitted lighting write. [`Leases::close`] waits until it is recorded
/// or dropped.
pub(crate) struct WriteTicket<B, L> {
    leases: Leases<B, L>,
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

impl<B: PartialEq, L: Claim> WriteTicket<B, L> {
    /// Record `lease`, taken on `route` through `binding`. The first lease per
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
    pub(crate) fn record(
        self,
        route: &DeviceRoute,
        binding: B,
        lease: L,
        intent: &super::WriteTicket,
    ) -> watch::Receiver<()> {
        let mut held = self.leases.lock();
        let key = route.to_string();
        let (sender, listener) = watch::channel(());
        // Retirement can race the last successful report. Keep the claim
        // for hand-back, but never resurrect its listener after retirement.
        let painting = (intent.is_current() && !self.leases.closed()).then_some(sender);
        if let Some(earlier) = held.get_mut(&key)
            && earlier.binding == binding
            && lease.continues(&earlier.lease)
        {
            earlier.painting = painting;
        } else {
            held.insert(
                key,
                Held {
                    route: route.clone(),
                    binding,
                    lease,
                    painting,
                },
            );
        }
        listener
    }
}

impl<B, L> Drop for WriteTicket<B, L> {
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

    fn record(leases: &Leases<u8, Lease>, slot: u8, connection: u8, lease: Lease) {
        leases.admit().unwrap().record(
            &route(slot),
            connection,
            lease,
            &leases.configure(&route(slot)),
        );
    }

    #[test]
    fn late_claim_after_retirement_still_owes_release_without_a_painter() {
        let leases = Leases::default();
        let intent = leases.configure(&route(1));
        let admitted = leases.admit().unwrap();
        let removal = leases.stop_repaints(&route(1));
        let listener = admitted.record(&route(1), 1, Lease(0x82, None), &intent);
        listener.has_changed().unwrap_err();
        assert_eq!(
            leases.pending(&route(1), Some(&removal)),
            Some((1, Lease(0x82, None)))
        );
    }

    #[test]
    fn a_failed_configuration_retires_only_its_own_painter_and_keeps_the_claim() {
        let leases = Leases::default();
        let paint = leases.admit().unwrap().record(
            &route(1),
            1,
            Lease(0, None),
            &leases.configure(&route(1)),
        );
        leases.retire_painter(&route(1), &2);
        assert!(
            !paint.has_changed().unwrap(),
            "another connection's failure"
        );
        leases.retire_painter(&route(1), &1);
        assert!(paint.has_changed().is_err(), "painter retired");
        assert_eq!(leases.pending(&route(1), None), Some((1, Lease(0, None))));
    }

    #[tokio::test(start_paused = true)]
    async fn a_transfer_that_never_drains_does_not_hold_the_exit() {
        let leases: Leases<u8, Lease> = Leases::default();
        record(&leases, 1, 1, Lease(0, None));
        let transfer = leases.admit_transfer().unwrap();
        let close = leases.close(Instant::now() + Duration::from_secs(2));
        let held = tokio::time::timeout(TRANSFER_DRAIN_LIMIT + Duration::from_secs(3), close)
            .await
            .expect("close gives up on the transfer after its limit");
        assert_eq!(held.len(), 1, "the claim is still reported for release");
        drop(transfer);
    }

    #[tokio::test]
    async fn latest_paint_expires_on_replacement_disable_or_close() {
        let leases = Leases::default();
        let paint = || {
            leases.admit().unwrap().record(
                &route(1),
                1,
                Lease(0, None),
                &leases.configure(&route(1)),
            )
        };
        let first = paint();
        let next = paint();
        assert!(first.has_changed().is_err(), "superseded paint");
        assert!(!next.has_changed().unwrap());
        let removal = leases.stop_repaints(&route(1));
        let _successor = leases.configure(&route(1));
        assert!(leases.pending(&route(1), Some(&removal)).is_none());
        assert!(next.has_changed().is_err(), "unmanaged device");
        let last = paint();
        leases.close(Instant::now()).await;
        assert!(last.has_changed().is_err(), "shutdown");
    }

    #[tokio::test(start_paused = true)]
    async fn close_retires_the_painter_before_waiting_for_its_ticket() {
        let leases = Leases::default();
        let mut active = leases.admit().unwrap().record(
            &route(1),
            1,
            Lease(0, None),
            &leases.configure(&route(1)),
        );
        let in_flight = leases.admit().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let repaint = async {
            active.changed().await.unwrap_err();
            drop(in_flight);
        };
        let (closed, ()) = tokio::join!(leases.close(deadline), repaint);
        assert!(Instant::now() < deadline);
        assert_eq!(closed.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn keeps_the_first_lease_per_connection_and_replaces_another_connection() {
        let leases = Leases::default();
        record(&leases, 1, 1, Lease(0x82, Some(7)));
        record(&leases, 1, 1, Lease(0x83, Some(7)));
        record(&leases, 1, 1, Lease(0x84, Some(7)));
        record(&leases, 2, 1, Lease(0x84, None));
        record(&leases, 2, 2, Lease(0x85, None));

        let closed = sorted(leases.close(Instant::now()).await);
        assert_eq!(
            closed,
            [
                (route(1), 1, Lease(0x82, Some(7))),
                (route(2), 2, Lease(0x85, None))
            ]
        );
        assert_eq!(sorted(leases.close(Instant::now()).await), closed);
        for (route, binding, lease) in closed {
            leases.released(&route, &binding, &lease);
        }
        assert!(leases.close(Instant::now()).await.is_empty());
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
        let intent = leases.configure(&route(1));
        let recorded = leases.admit().unwrap();
        let abandoned = leases.admit().unwrap();
        let write = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            drop(abandoned);
            tokio::time::sleep(Duration::from_millis(300)).await;
            recorded.record(&route(1), 1, Lease(0x82, None), &intent);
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
        let leases = Leases::<u8, Lease>::default();
        let running = leases.admit().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);

        assert!(leases.close(deadline).await.is_empty());
        assert_eq!(Instant::now(), deadline);
        drop(running);
    }
}
