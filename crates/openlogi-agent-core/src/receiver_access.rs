//! Shared and exclusive access coordination for receiver HID++ sessions.
//!
//! HID++ sessions and device writes hold a shared lease on the devices they
//! talk to. Pairing takes every device, and a host transition takes the devices
//! it moves. Both announce their request first: from then on nobody gets a new
//! shared lease on those devices, their sessions stop, and the request is
//! granted once the last shared lease is gone. The other devices carry on.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use openlogi_hid::DeviceRoute;
use tokio::sync::{Notify, watch};

/// Coordinates exclusive access to the devices behind the receiver HID nodes.
#[derive(Clone, Default)]
pub struct ReceiverAccess {
    inner: Arc<ReceiverAccessInner>,
}

#[derive(Default)]
struct ReceiverAccessInner {
    state: Mutex<AccessState>,
    /// Woken when a request starts and when a lease or a request ends.
    changed: Notify,
}

/// Every lease and request. One lock guards both, so a shared lease is never
/// granted next to a request that did not see it.
#[derive(Default)]
struct AccessState {
    requests: watch::Sender<ReceiverRequestState>,
    /// How many shared leases each device has. A device without one is absent.
    shared: HashMap<DeviceRoute, usize>,
    next_request: u64,
}

/// The exclusive requests, queued and active, oldest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReceiverRequestState {
    requests: Vec<ExclusiveRequest>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExclusiveRequest {
    id: u64,
    reason: ExclusiveAccessReason,
}

/// Operation requiring sole ownership of a receiver transport or of some of
/// the devices on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExclusiveAccessReason {
    /// Receiver discovery and pairing, which takes every device.
    Pairing,
    /// Coordinated movement of these devices to another host.
    HostTransition(Vec<DeviceRoute>),
}

impl ExclusiveAccessReason {
    fn covers(&self, route: &DeviceRoute) -> bool {
        match self {
            Self::Pairing => true,
            Self::HostTransition(routes) => routes.contains(route),
        }
    }

    fn overlaps(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::HostTransition(routes), Self::HostTransition(_)) => {
                routes.iter().any(|route| other.covers(route))
            }
            _ => true,
        }
    }
}

impl ReceiverRequestState {
    /// Whether any exclusive operation is queued or active.
    #[must_use]
    pub fn any(&self) -> bool {
        !self.requests.is_empty()
    }

    /// Whether an exclusive operation that takes `route` is queued or active.
    #[must_use]
    pub fn covers(&self, route: &DeviceRoute) -> bool {
        self.requests
            .iter()
            .any(|request| request.reason.covers(route))
    }
}

impl AccessState {
    /// Count one more shared lease on each of `routes`, unless an exclusive
    /// request takes one of them.
    fn share(&mut self, routes: &[DeviceRoute]) -> bool {
        if routes
            .iter()
            .any(|route| self.requests.borrow().covers(route))
        {
            return false;
        }
        for route in routes {
            *self.shared.entry(route.clone()).or_default() += 1;
        }
        true
    }

    fn unshare(&mut self, routes: &[DeviceRoute]) {
        for route in routes {
            if let Some(count) = self.shared.get_mut(route) {
                *count -= 1;
                if *count == 0 {
                    self.shared.remove(route);
                }
            }
        }
    }

    fn request(&mut self, reason: ExclusiveAccessReason) -> u64 {
        let id = self.next_request;
        self.next_request += 1;
        self.requests
            .send_modify(|state| state.requests.push(ExclusiveRequest { id, reason }));
        id
    }

    fn withdraw(&mut self, id: u64) {
        self.requests
            .send_modify(|state| state.requests.retain(|request| request.id != id));
    }

    /// Whether the exclusive request `id` may run: no older request takes one
    /// of its devices, and no shared lease on them is left.
    fn is_granted(&self, id: u64) -> bool {
        let state = self.requests.borrow();
        let mut older = state.requests.iter().take_while(|request| request.id != id);
        state
            .requests
            .iter()
            .find(|request| request.id == id)
            .is_some_and(|request| {
                !older.any(|other| other.reason.overlaps(&request.reason))
                    && !self.shared.keys().any(|route| request.reason.covers(route))
            })
    }
}

impl ReceiverAccessInner {
    /// Counts and ids: a panic while they were held leaves nothing torn.
    fn state(&self) -> MutexGuard<'_, AccessState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update<T>(&self, change: impl FnOnce(&mut AccessState) -> T) -> T {
        let changed = change(&mut self.state());
        self.changed.notify_waiters();
        changed
    }

    /// Wait until `ready` holds.
    async fn wait_until(&self, mut ready: impl FnMut(&mut AccessState) -> bool) {
        loop {
            // Listening starts before the check, so no change falls between.
            let mut changed = std::pin::pin!(self.changed.notified());
            changed.as_mut().enable();
            if ready(&mut self.state()) {
                return;
            }
            changed.await;
        }
    }
}

/// Shared lease on the devices one HID++ session or device write talks to.
pub struct SessionReceiverLease {
    access: Arc<ReceiverAccessInner>,
    routes: Vec<DeviceRoute>,
}

impl Drop for SessionReceiverLease {
    fn drop(&mut self) {
        self.access.update(|state| state.unshare(&self.routes));
    }
}

/// Exclusive lease held by a pairing or host-transition operation. Its request
/// stays announced until the lease is dropped.
pub struct ExclusiveReceiverLease {
    access: Arc<ReceiverAccessInner>,
    request: u64,
}

impl Drop for ExclusiveReceiverLease {
    fn drop(&mut self) {
        self.access.update(|state| state.withdraw(self.request));
    }
}

impl ReceiverAccess {
    /// Whether a shared lease on the device at `route` is held, so a test can
    /// tell that a queued write got as far as its lease.
    #[cfg(test)]
    pub(crate) fn is_shared(&self, route: &DeviceRoute) -> bool {
        self.inner.state().shared.contains_key(route)
    }

    /// Subscribe to exclusive-request changes, starting with the current ones.
    ///
    /// Do not call back into this type while a value is borrowed from the
    /// receiver: a request that starts meanwhile holds the lock that the call
    /// needs, and waits for the borrow to end.
    #[must_use]
    pub fn subscribe_requests(&self) -> watch::Receiver<ReceiverRequestState> {
        self.inner.state().requests.subscribe()
    }

    /// Wait until an exclusive operation wants the device at `route`. Returns
    /// at once when one already does.
    pub async fn requested_for(&self, route: &DeviceRoute) {
        self.inner
            .wait_until(|state| state.requests.borrow().covers(route))
            .await;
    }

    /// Try to acquire receiver access for a HID++ session with the devices at
    /// `routes`.
    ///
    /// Capture is opportunistic: if an exclusive operation takes one of the
    /// devices, capture should stay idle until the next requested-state
    /// reconciliation.
    #[must_use]
    pub fn try_acquire_for_session(&self, routes: &[DeviceRoute]) -> Option<SessionReceiverLease> {
        self.inner
            .state()
            .share(routes)
            .then(|| self.shared_lease(routes))
    }

    /// Wait for shared access for a bounded I/O operation on the device at
    /// `route`.
    ///
    /// Unlike long-running sessions, ordinary reads and writes must not be
    /// dropped merely because an exclusive operation is queued. They wait
    /// behind that operation instead.
    pub async fn acquire_for_io(&self, route: &DeviceRoute) -> SessionReceiverLease {
        let routes = std::slice::from_ref(route);
        self.inner.wait_until(|state| state.share(routes)).await;
        self.shared_lease(routes)
    }

    /// The lease for a share that [`AccessState::share`] just counted.
    fn shared_lease(&self, routes: &[DeviceRoute]) -> SessionReceiverLease {
        SessionReceiverLease {
            access: Arc::clone(&self.inner),
            routes: routes.to_vec(),
        }
    }

    /// Request and acquire exclusive receiver access for `reason`.
    ///
    /// If the returned future is cancelled while waiting, the request is
    /// withdrawn automatically so capture can resume.
    pub async fn acquire_exclusive(&self, reason: ExclusiveAccessReason) -> ExclusiveReceiverLease {
        let request = self.inner.update(|state| state.request(reason));
        let lease = ExclusiveReceiverLease {
            access: Arc::clone(&self.inner),
            request,
        };
        self.inner
            .wait_until(|state| state.is_granted(request))
            .await;
        lease
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_lite::future::poll_once;

    use super::*;

    fn route(slot: u8) -> DeviceRoute {
        DeviceRoute::Bolt {
            receiver_uid: "cafe".to_owned(),
            slot,
        }
    }

    fn moving(slots: &[u8]) -> ExclusiveAccessReason {
        ExclusiveAccessReason::HostTransition(slots.iter().copied().map(route).collect())
    }

    /// Acquire for `reason`, which nothing holds up: fails instead of waiting.
    async fn acquire_at_once(
        access: &ReceiverAccess,
        reason: ExclusiveAccessReason,
    ) -> ExclusiveReceiverLease {
        poll_once(access.acquire_exclusive(reason))
            .await
            .expect("nothing holds the request up")
    }

    #[tokio::test]
    async fn pairing_request_blocks_new_capture_until_pairing_lease_drops() {
        let access = ReceiverAccess::default();

        let pairing = acquire_at_once(&access, ExclusiveAccessReason::Pairing).await;

        assert!(access.subscribe_requests().borrow().any());
        assert!(access.try_acquire_for_session(&[route(1)]).is_none());

        drop(pairing);

        assert!(!access.subscribe_requests().borrow().any());
        assert!(access.try_acquire_for_session(&[route(1)]).is_some());
    }

    #[tokio::test]
    async fn pooled_sessions_share_access_before_pairing() {
        let access = ReceiverAccess::default();

        let first = access
            .try_acquire_for_session(&[route(1)])
            .expect("fresh receiver access should grant first session lease");
        let second = access
            .try_acquire_for_session(&[route(1)])
            .expect("pooled sessions should share receiver access");
        let mut pairing = std::pin::pin!(access.acquire_exclusive(ExclusiveAccessReason::Pairing));

        assert!(poll_once(&mut pairing).await.is_none());
        drop(first);
        assert!(
            poll_once(&mut pairing).await.is_none(),
            "one lease on the device is left"
        );
        drop(second);
        assert!(poll_once(&mut pairing).await.is_some());
    }

    #[tokio::test]
    async fn cancelled_pairing_wait_withdraws_request() {
        let access = ReceiverAccess::default();
        let capture = access
            .try_acquire_for_session(&[route(1)])
            .expect("fresh receiver access should grant capture lease");

        let waiting = tokio::spawn({
            let access = access.clone();
            async move {
                access
                    .acquire_exclusive(ExclusiveAccessReason::Pairing)
                    .await
            }
        });
        tokio::time::timeout(Duration::from_secs(1), access.requested_for(&route(1)))
            .await
            .expect("the request is announced while it waits");

        waiting.abort();
        let _ = waiting.await;
        assert!(!access.subscribe_requests().borrow().any());
        drop(capture);
        assert!(access.try_acquire_for_session(&[route(1)]).is_some());
    }

    #[tokio::test]
    async fn request_begin_and_end_publish_immediately() {
        let access = ReceiverAccess::default();
        let mut requests = access.subscribe_requests();

        assert!(!requests.borrow_and_update().any());
        let pairing = acquire_at_once(&access, ExclusiveAccessReason::Pairing).await;
        assert!(requests.has_changed().expect("access is alive"));
        assert!(requests.borrow_and_update().any());

        drop(pairing);
        assert!(requests.has_changed().expect("access is alive"));
        assert!(!requests.borrow_and_update().any());
    }

    #[tokio::test]
    async fn a_host_transition_takes_only_the_devices_it_moves() {
        let access = ReceiverAccess::default();
        let _stays = access
            .try_acquire_for_session(&[route(3)])
            .expect("nothing is requested yet");
        // The session on the other device does not hold the transition up.
        let _moving = acquire_at_once(&access, moving(&[1, 2])).await;

        let requests = access.subscribe_requests().borrow().clone();
        assert!(requests.covers(&route(1)) && requests.covers(&route(2)));
        assert!(!requests.covers(&route(3)));
        assert!(access.try_acquire_for_session(&[route(3)]).is_some());
        assert!(
            access
                .try_acquire_for_session(&[route(3), route(2)])
                .is_none(),
            "a session that also talks to a moving device waits"
        );
        assert!(
            poll_once(access.acquire_for_io(&route(1))).await.is_none(),
            "a write to a moving device waits behind the transition"
        );
        assert!(poll_once(access.acquire_for_io(&route(3))).await.is_some());
    }

    /// Two operations that want the same device run one after the other, in the
    /// order they asked. Any others do not wait for each other.
    #[tokio::test]
    async fn exclusive_operations_queue_only_behind_ones_that_share_a_device() {
        let access = ReceiverAccess::default();
        let first = acquire_at_once(&access, moving(&[1, 2])).await;
        let mut overlapping = std::pin::pin!(access.acquire_exclusive(moving(&[2, 3])));
        let mut pairing = std::pin::pin!(access.acquire_exclusive(ExclusiveAccessReason::Pairing));

        assert!(poll_once(&mut overlapping).await.is_none());
        assert!(poll_once(&mut pairing).await.is_none());
        drop(first);
        let overlapping = poll_once(&mut overlapping)
            .await
            .expect("the older of the two waiting requests goes first");
        assert!(poll_once(&mut pairing).await.is_none());
        drop(overlapping);
        let _pairing = poll_once(&mut pairing).await.expect("pairing is next");
    }

    #[tokio::test]
    async fn disjoint_host_transitions_run_together() {
        let access = ReceiverAccess::default();
        let _first = acquire_at_once(&access, moving(&[1])).await;
        let _second = acquire_at_once(&access, moving(&[2])).await;
    }
}
