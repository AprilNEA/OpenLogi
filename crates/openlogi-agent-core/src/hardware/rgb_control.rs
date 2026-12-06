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

/// What a wake paints on a route, as the latest config and the latest lighting
/// write ask for it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WakePaint {
    /// The lighting to paint again after a wake: `None` when the config has none.
    pub(crate) lighting: Option<Lighting>,
    /// `false` when the config disables the device: its listener parks.
    pub(crate) enabled: bool,
}

impl Default for WakePaint {
    fn default() -> Self {
        Self {
            lighting: None,
            enabled: true,
        }
    }
}

/// Every route the agent's lighting writes claimed since startup, bound to the
/// connection each claim went through, with the paint a wake writes again.
pub(crate) static SESSION: LazyLock<Leases<WeakSharedChannel, RgbControlLease, WakePaint>> =
    LazyLock::new(Leases::default);

/// Leases keyed by route, each bound to the connection `B` it was taken
/// through. The desired paint `P` of each route lives beside them: a config
/// reload and a lighting write both edit it, also when no lease exists yet,
/// and a write that records its lease takes the latest paint, not its own.
/// The gate lets the exit wait for writes still running.
pub(crate) struct Leases<B, L, P> {
    state: Mutex<State<B, L, P>>,
    gate: watch::Sender<Gate>,
}

struct State<B, L, P> {
    held: HashMap<String, Held<B, L, P>>,
    desired: HashMap<String, P>,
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
            state: Mutex::new(State {
                held: HashMap::new(),
                desired: HashMap::new(),
            }),
            gate: watch::Sender::new(Gate::default()),
        }
    }
}

impl<B, L, P> Leases<B, L, P> {
    fn lock(&self) -> MutexGuard<'_, State<B, L, P>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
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
            .held
            .drain()
            .map(|(_, held)| (held.route, held.binding, held.lease))
            .collect()
    }

    /// Change the desired paint of `route` with `edit`, a newer one than any
    /// write that started before this call records, and give it to the lease
    /// of `route`, if any. A config reload and a lighting write call this.
    pub(crate) fn desire(&self, route: &DeviceRoute, edit: impl FnOnce(&mut P))
    where
        P: Default + Clone,
    {
        let mut state = self.lock();
        let key = route.to_string();
        let desired = state.desired.entry(key.clone()).or_default();
        edit(desired);
        let desired = desired.clone();
        if let Some(held) = state.held.get(&key) {
            held.painted.send_replace(desired);
        }
    }

    /// Wait for the admitted writes to record their leases, as
    /// [`Self::close`] does, and remove the lease of `route`.
    #[cfg(test)]
    pub(crate) async fn forget(&self, route: &DeviceRoute) {
        self.settled().await;
        self.lock().held.remove(&route.to_string());
    }

    /// Wait until no admitted write is running.
    #[cfg(test)]
    pub(crate) async fn settled(&self) {
        let mut gate = self.gate.subscribe();
        let _ = gate.wait_for(|gate| gate.in_flight == 0).await;
    }

    /// The desired paint of `route`, if a reload or a write set one.
    #[cfg(test)]
    pub(crate) fn desired(&self, route: &DeviceRoute) -> Option<P>
    where
        P: Clone,
    {
        self.lock().desired.get(&route.to_string()).cloned()
    }
}

/// One admitted lighting write. [`Leases::close`] waits until it is recorded
/// or dropped.
pub(crate) struct WriteTicket<'a, B, L, P> {
    leases: &'a Leases<B, L, P>,
}

/// A lease that knows whether it continues an earlier claim on the same
/// connection.
pub(crate) trait Claim: Clone {
    /// Whether `self` continues `earlier`'s claim rather than one taken on
    /// another device behind the same connection.
    fn continues(&self, earlier: &Self) -> bool;
}

impl Claim for RgbControlLease {
    fn continues(&self, earlier: &Self) -> bool {
        RgbControlLease::continues(self, earlier)
    }
}

impl<B: PartialEq, L: Claim, P: Default + Clone> WriteTicket<'_, B, L, P> {
    /// Record `lease`, taken on `route` through `binding`. The lease takes the
    /// desired paint of the route as it is now, not the paint of the write: a
    /// reload or a newer write that came while this one ran wins, also when
    /// this is the first claim of the route. The first lease per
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
    /// Returns the wake listener of the claim, `None` when `lease` continues
    /// the recorded claim and that claim's listener is still held. The
    /// listener is a receiver of the desired paint, which closes when the
    /// lease is replaced or released, and the lease of the claim: the first
    /// one, with the flags from before the claim.
    pub(crate) fn record(
        self,
        route: &DeviceRoute,
        binding: B,
        lease: L,
    ) -> Option<(watch::Receiver<P>, L)> {
        let mut state = self.leases.lock();
        let key = route.to_string();
        let desired = state.desired.entry(key.clone()).or_default().clone();
        if let Some(held) = state.held.get_mut(&key)
            && held.binding == binding
            && lease.continues(&held.lease)
        {
            held.painted.send_replace(desired);
            // A listener that stopped with its connection gets a successor.
            return held
                .painted
                .is_closed()
                .then(|| (held.painted.subscribe(), held.lease.clone()));
        }
        let (painted, listener) = watch::channel(desired);
        state.held.insert(
            key,
            Held {
                route: route.clone(),
                binding,
                lease: lease.clone(),
                painted,
            },
        );
        Some((listener, lease))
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
        let route = route(slot);
        leases.desire(&route, |paint| *paint = lease.0);
        leases
            .admit()
            .unwrap()
            .record(&route, connection, lease)
            .map(|(listener, _)| listener)
    }

    /// Wait, at most 5 s, until the lease behind `listener` ends.
    async fn lease_ends(what: &str, listener: &mut watch::Receiver<u8>) {
        // Paint changes arrive first; the end of the lease is the error.
        let ended = tokio::time::timeout(Duration::from_secs(5), async {
            while listener.changed().await.is_ok() {}
        })
        .await;
        assert!(
            ended.is_ok(),
            "timed out after 5 s waiting for the {what} to end"
        );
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
        lease_ends("replaced lease of slot 2", &mut other_slot).await;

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
        lease_ends("released lease of slot 1", &mut first).await;
        lease_ends("released lease of slot 2", &mut replacement).await;
        assert!(leases.close(Instant::now()).await.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_config_change_replaces_the_paint_of_the_lease() {
        let leases = Leases::default();
        let mut listener = record(&leases, 1, 1, Lease(0x82, Some(7))).unwrap();
        leases.desire(&route(1), |paint| *paint = 0x10);
        leases.desire(&route(2), |paint| *paint = 0x20);
        assert_eq!(*listener.borrow_and_update(), 0x10);
    }

    #[tokio::test(start_paused = true)]
    async fn a_write_records_the_newest_paint_also_on_a_first_claim() {
        let leases = TestLeases::default();
        let ticket = leases.admit().unwrap();
        leases.desire(&route(1), |paint| *paint = 0xa0);
        // A reload changes the paint while the write of the old one still runs.
        leases.desire(&route(1), |paint| *paint = 0xb0);
        let (mut listener, claim) = ticket
            .record(&route(1), 1, Lease(0x82, Some(7)))
            .expect("a first claim");
        assert_eq!(*listener.borrow_and_update(), 0xb0);
        assert_eq!(claim, Lease(0x82, Some(7)));

        // A continued claim keeps the first lease and gives it back to a successor.
        drop(listener);
        let (_, claim) = leases
            .admit()
            .unwrap()
            .record(&route(1), 1, Lease(0x83, Some(7)))
            .expect("a successor");
        assert_eq!(
            claim,
            Lease(0x82, Some(7)),
            "the flags from before the claim"
        );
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
        let leases = TestLeases::default();
        let recorded = leases.admit().unwrap();
        let abandoned = leases.admit().unwrap();
        let write = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            drop(abandoned);
            tokio::time::sleep(Duration::from_millis(300)).await;
            recorded.record(&route(1), 1, Lease(0x82, None));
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
