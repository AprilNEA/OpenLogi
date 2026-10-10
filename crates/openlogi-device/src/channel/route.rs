//! [`DeviceRoute`] itself is pure addressing data with no I/O — it lives in
//! `openlogi_core::hid::route` so the GUI can depend on it without linking
//! this crate's transport.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use hidpp::{
    channel::HidppChannel,
    receiver::{self, Receiver},
};
use openlogi_core::device::ReceiverUid;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

pub use openlogi_core::hid::route::{
    DIRECT_DEVICE_INDEX, DeviceRoute, LOGITECH_VENDOR_ID, RECEIVERS, ReceiverBrand,
    ReceiverDescriptor, ReceiverProtocol, find_receiver, is_receiver_pid, receiver_display_name,
    speaks_unifying_protocol,
};

use tracing::{debug, warn};

use crate::backend::{BackendError, HidBackend, NodeInfo};
use crate::host_lock::{RECEIVER_REGISTER_TIMEOUT, lock_receiver_registers};
use crate::write::WriteError;

/// Independent asynchronous locks keyed by complete device addresses.
///
/// Each instance defines one transaction domain. The map lock is held only
/// while finding a route's lock, never while waiting for device I/O.
pub struct RouteLocks(LazyLock<Mutex<HashMap<DeviceRoute, Arc<AsyncMutex<()>>>>>);

impl RouteLocks {
    /// An empty transaction domain, suitable for a process-wide static.
    #[must_use]
    pub const fn new() -> Self {
        Self(LazyLock::new(Mutex::default))
    }

    /// The shared lock for `route`, for a worker that must own its wait.
    #[must_use]
    pub fn get(&self, route: &DeviceRoute) -> Arc<AsyncMutex<()>> {
        Arc::clone(
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(route.clone())
                .or_default(),
        )
    }

    /// Acquire the route's lock without holding the map lock across the wait.
    pub async fn lock(&self, route: &DeviceRoute) -> OwnedMutexGuard<()> {
        self.get(route).lock_owned().await
    }
}

impl Default for RouteLocks {
    fn default() -> Self {
        Self::new()
    }
}

/// The Bolt-vs-direct branch lives in exactly this one place. For a Bolt route
/// this is the receiver channel (the caller addresses the device through its slot
/// via [`DeviceRoute::device_index`]).
///
/// Matching a receiver route reads the receiver's unique id, a HID++ 1.0
/// register read, so it takes the receiver's register phase
/// ([`lock_receiver_registers`]) like every other register caller. A
/// receiver whose phase another OpenLogi process still holds after
/// [`RECEIVER_REGISTER_TIMEOUT`] is passed over this time — the caller sees the
/// same `None` as for a receiver that is not there — rather than read
/// unlocked into the holder's replies.
pub(crate) async fn open_route_channel(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<Option<Arc<HidppChannel>>, BackendError> {
    if matches!(route, DeviceRoute::RawHid { .. }) {
        return Ok(None);
    }
    for node in backend.enumerate_hidpp().await? {
        let addressed = match route {
            DeviceRoute::Direct {
                vendor_id,
                product_id,
            } => node.vendor_id == *vendor_id && node.product_id == *product_id,
            DeviceRoute::Bolt { .. } => find_receiver(node.vendor_id, node.product_id)
                .is_some_and(|receiver| receiver.protocol == ReceiverProtocol::Bolt),
            DeviceRoute::Unifying { .. } => find_receiver(node.vendor_id, node.product_id)
                .is_some_and(|receiver| receiver.protocol == ReceiverProtocol::Unifying),
            DeviceRoute::Hidpp20Receiver { .. } => find_receiver(node.vendor_id, node.product_id)
                .is_some_and(|receiver| receiver.protocol == ReceiverProtocol::Hidpp20),
            DeviceRoute::RawHid { .. } => false,
        };
        if !addressed {
            continue;
        }
        let Some(channel) = backend.open_hidpp(&node).await? else {
            continue;
        };
        match route {
            DeviceRoute::Bolt { receiver_uid, .. } | DeviceRoute::Unifying { receiver_uid, .. } => {
                let Some(receiver) = receiver::detect(Arc::clone(&channel)) else {
                    continue;
                };
                let Some(_registers) =
                    lock_receiver_registers(&node.id, RECEIVER_REGISTER_TIMEOUT).await
                else {
                    debug!(node = %node.id, "receiver register phase held elsewhere — passing the node over");
                    continue;
                };
                if let Ok(uid) = receiver.get_unique_id().await
                    && ReceiverUid::from(uid).same_receiver(receiver_uid)
                {
                    return Ok(Some(channel));
                }
            }
            DeviceRoute::Hidpp20Receiver { receiver_uid, .. } => {
                // No HID++ 1.0 register phase to take: this receiver is only
                // ever addressed with HID++ 2.0 requests.
                let Some(Receiver::Hidpp20(hidpp20)) = receiver::detect(Arc::clone(&channel))
                else {
                    continue;
                };
                if let Ok(uid) = hidpp20.get_unique_id().await
                    && ReceiverUid::from(uid).same_receiver(receiver_uid)
                {
                    return Ok(Some(channel));
                }
            }
            DeviceRoute::Direct { .. } => return Ok(Some(channel)),
            DeviceRoute::RawHid { .. } => unreachable!("raw HID route entered HID++ channel path"),
        }
    }
    Ok(None)
}

/// `None` also when `route` is not a raw-HID route. Two nodes answering to the
/// same HID identity tuple cannot be told apart — that is an error, not a coin
/// toss.
pub(crate) async fn find_raw_route_node(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<Option<NodeInfo>, WriteError> {
    let DeviceRoute::RawHid {
        vendor_id,
        product_id,
        usage_page,
        usage_id,
        identity,
    } = route
    else {
        return Ok(None);
    };
    let mut matched = None;
    for node in backend.enumerate().await? {
        let addressed = node.vendor_id == *vendor_id
            && node.product_id == *product_id
            && node.usage_page == *usage_page
            && node.usage_id == *usage_id
            && node.identity() == *identity;
        if !addressed {
            continue;
        }
        if matched.is_some() {
            warn!("multiple raw HID nodes matched one route");
            return Err(WriteError::AmbiguousRawDevice);
        }
        matched = Some(node);
    }
    Ok(matched)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, PoisonError, TryLockError, mpsc};
    use std::time::Duration;

    use super::{DeviceRoute, RouteLocks};

    #[tokio::test]
    async fn locks_share_complete_routes_and_release_on_drop() {
        let locks = RouteLocks::new();
        let bolt = DeviceRoute::Bolt {
            receiver_uid: "route-lock-test".into(),
            slot: 1,
        };
        let unifying = DeviceRoute::Unifying {
            receiver_uid: "route-lock-test".into(),
            slot: 1,
        };
        assert_eq!(bolt.to_string(), unifying.to_string());
        let first = locks.get(&bolt);
        assert!(Arc::ptr_eq(&first, &locks.get(&bolt.clone())));
        let held = locks.lock(&bolt).await;
        first.try_lock().unwrap_err();
        let _other_protocol = locks.lock(&unifying).await;
        drop(held);
        let _available = first.try_lock().unwrap();
    }

    /// Another runtime holding the map must not leave this one idle:
    /// paused time would then run on past the command (#2446).
    #[tokio::test(start_paused = true)]
    async fn a_lock_map_held_by_another_runtime_does_not_let_paused_time_run() {
        let locks = Arc::new(RouteLocks::new());
        let route = DeviceRoute::RawHid {
            vendor_id: 0x046d,
            product_id: 0xc900,
            usage_page: 0xff43,
            usage_id: 0x0202,
            identity: "serial:device-lock-map".into(),
        };
        for _round in 0..5 {
            let (held, holding) = mpsc::channel();
            let held_locks = Arc::clone(&locks);
            let holder = std::thread::spawn(move || {
                let _map = held_locks.0.lock().unwrap_or_else(PoisonError::into_inner);
                held.send(()).expect("the test waits for the held map");
                std::thread::sleep(Duration::from_millis(200));
            });
            holding.recv().expect("the holder takes the map");
            let contended = matches!(locks.0.try_lock(), Err(TryLockError::WouldBlock));
            if contended {
                tokio::select! {
                    biased;
                    _guard = locks.lock(&route) => {}
                    () = tokio::time::sleep(Duration::from_secs(5)) => {
                        panic!("paused time ran on while the command waited for the lock map");
                    }
                }
            }
            holder.join().expect("the holder does not panic");
            if contended {
                return;
            }
        }
        panic!("the lock map was already free each time the command looked it up");
    }
}
