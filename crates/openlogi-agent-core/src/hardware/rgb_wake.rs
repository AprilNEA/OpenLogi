//! Wake the `0x8071` lighting of a device the agent holds, on the first key
//! press after the firmware dimmed it for inactivity, and paint it again, also
//! when another client sets the power mode after the wake.

use openlogi_core::device::UnitId;
use openlogi_hid::lighting::LightingJob;
use openlogi_hid::write::{
    RgbControlLease, RgbWake, RgbWakeListener, WAKE_BUDGET, release_power_control, wake_rgb,
};
use openlogi_hid::{
    ChannelRegistry, DeviceRoute, HidppOperation, SharedChannel, WeakSharedChannel,
};
use tokio::sync::watch;
use tracing::{debug, info, warn};

use std::sync::atomic::{AtomicBool, Ordering};

use super::rgb_control::{SESSION, WakePaint, current_paint, may_wake};
use super::{DeviceAccess, WRITE_TIMEOUT};

// why: the wake budget covers the route lock, the receiver lease and the writes, and must end before the agent wait.
const _: () = assert!(WAKE_BUDGET.as_nanos() < WRITE_TIMEOUT.as_nanos());

#[cfg(test)]
mod tests;

/// Listen on its own thread, outside the lighting write that claimed: each
/// wake sends full power to the device on `connection` under the route's
/// lighting lock, then writes the lighting `painted` holds, if any, again
/// through [`super::DeviceOp::repaint_lighting`]. Both check that the device
/// on the route still reports the unit ID of `claim`, and send nothing to
/// another one. When something else sets full power after a wake, only the
/// lighting is written again. `claim` is the lease of the claim, with the
/// flags from before it.
///
/// The listener keeps the connection open only while inventory publishes it:
/// a connection that inventory retires has no other holder, so inventory can
/// open a replacement. The listener stops when `painted` closes, because its
/// lease was replaced or released, or when another connection is published on
/// the route. While the device is disabled in `painted`, it sends nothing.
pub(super) fn spawn(
    route: &DeviceRoute,
    connection: WeakSharedChannel,
    access: DeviceAccess,
    claim: RgbControlLease,
    painted: watch::Receiver<WakePaint>,
) {
    let name = "openlogi-rgb-wake".to_owned();
    let spawned = std::thread::Builder::new().name(name).spawn({
        let route = route.clone();
        move || match openlogi_core::worker::runtime() {
            Ok(runtime) => runtime.block_on(listen(route, connection, access, claim, painted)),
            Err(error) => warn!(%route, %error, "could not start the RGB wake listener"),
        }
    });
    if let Err(error) = spawned {
        warn!(%route, %error, "could not start the RGB wake listener");
    }
}

async fn listen(
    route: DeviceRoute,
    connection: WeakSharedChannel,
    access: DeviceAccess,
    claim: RgbControlLease,
    mut painted: watch::Receiver<WakePaint>,
) {
    let unit = claim.unit();
    let replaced = replaced(&access.registry, &route, &connection);
    tokio::pin!(replaced);
    loop {
        // Waiting holds no strong handle: only a published connection is held.
        let channel = tokio::select! {
            channel = published(&access.registry, &connection) => channel,
            ended = painted.changed() => {
                if ended.is_err() {
                    debug!(%route, "RGB lease ended: no more wakes");
                    return;
                }
                continue;
            }
            () = &mut replaced => {
                debug!(%route, "another connection took the route: no more wakes");
                return;
            }
        };
        let (opened, withdrawn) = open_listener(&route, &access, &channel).await;
        let mut listener = match opened {
            Ok(listener) => listener,
            Err(error) if withdrawn || !access.registry.is_current(&channel) => {
                debug!(%route, ?error, "connection unpublished while the wake listener opened: waiting");
                continue;
            }
            Err(error) if !access.device_io.allows_io() => {
                debug!(%route, ?error, "host device I/O suspended while the wake listener opened: trying again");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                continue;
            }
            Err(error) => {
                warn!(%route, ?error, "could not listen for 0x8071 user activity");
                give_power_back(&route, &channel, &access, claim).await;
                return;
            }
        };
        debug!(%route, "listening for 0x8071 user activity");
        loop {
            tokio::select! {
                wake = listener.next_wake() => {
                    let Some(wake) = wake else {
                        debug!(%route, "0x8071 user-activity events stopped");
                        return;
                    };
                    // The select can take an event that came with the end of the lease.
                    if painted.has_changed().is_err() {
                        return;
                    }
                    if !painted.borrow_and_update().enabled {
                        debug!(%route, "device disabled: wake ignored");
                        continue;
                    }
                    let powered = match wake {
                        RgbWake::Activity => {
                            info!(%route, "user activity after idle: waking the lighting");
                            let powered = wake_up(&route, &channel, &access, unit, &painted).await;
                            if !powered {
                                // The lights are still dark, so the next key press tries again.
                                listener.wake_failed();
                            }
                            powered
                        }
                        RgbWake::PowerReset => {
                            info!(%route, "full power set again after the wake: painting again");
                            true
                        }
                    };
                    if powered && current_paint(&painted).is_some() {
                        repaint(&route, &access, unit, &painted).await;
                    }
                }
                released = painted.changed() => if released.is_err() {
                    debug!(%route, "RGB lease ended: no more wakes");
                    return;
                },
                () = &mut replaced => {
                    debug!(%route, "another connection took the route: no more wakes");
                    return;
                }
                () = unpublished(&access.registry, &channel) => {
                    debug!(%route, "connection no longer published: letting it go");
                    break;
                }
            }
        }
    }
}

/// Open the listener on `channel`. The flag tells whether the connection was
/// unpublished at any check of the open, also when it is published again now.
async fn open_listener(
    route: &DeviceRoute,
    access: &DeviceAccess,
    channel: &SharedChannel,
) -> (Result<RgbWakeListener, openlogi_hid::WriteError>, bool) {
    let withdrawn = AtomicBool::new(false);
    let opened = async {
        let _lease =
            tokio::time::timeout(WRITE_TIMEOUT, access.receiver_access.acquire_for_io(route))
                .await
                .map_err(|_| openlogi_hid::WriteError::RequestTimedOut {
                    operation: HidppOperation::Lighting,
                })?;
        RgbWakeListener::open(channel, || {
            let current = access.registry.is_current(channel);
            if !current {
                withdrawn.store(true, Ordering::SeqCst);
            }
            access.device_io.allows_io() && current
        })
        .await
    }
    .await;
    (opened, withdrawn.load(Ordering::SeqCst))
}

/// Give power-mode control and the activity events back to the firmware and
/// keep the lighting, once, when the listener cannot open on a published
/// connection: the firmware then wakes the lights by itself.
async fn give_power_back(
    route: &DeviceRoute,
    channel: &SharedChannel,
    access: &DeviceAccess,
    claim: RgbControlLease,
) {
    // The ticket makes the exit release wait for this write, and refuses it once the agent leaves.
    let Some(_ticket) = SESSION.admit() else {
        debug!(%route, "the agent is leaving: power control stays for the release");
        return;
    };
    let job = LightingJob::spawn(route, {
        let route = route.clone();
        let channel = channel.clone();
        let registry = access.registry.clone();
        let receiver_access = access.receiver_access.clone();
        let device_io = access.device_io.clone();
        move |_| async move {
            let _lease =
                tokio::time::timeout(WRITE_TIMEOUT, receiver_access.acquire_for_io(&route))
                    .await
                    .map_err(|_| openlogi_hid::WriteError::RequestTimedOut {
                        operation: HidppOperation::Lighting,
                    })?;
            release_power_control(&channel, claim, || {
                device_io.allows_io() && registry.is_current(&channel)
            })
            .await
        }
    });
    let result = match job {
        Ok(job) => job.wait().await,
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => info!(%route, "gave power control back to the firmware"),
        Err(error) => warn!(%route, ?error, "could not give power control back"),
    }
}

/// Send full power to the device on `channel`, when it reports `unit` and
/// `painted` still has it enabled once the route is free. Returns whether it
/// went out.
async fn wake_up(
    route: &DeviceRoute,
    channel: &SharedChannel,
    access: &DeviceAccess,
    unit: Option<UnitId>,
    painted: &watch::Receiver<WakePaint>,
) -> bool {
    // The budget starts before the job waits for the route lock, so the whole wake ends in time.
    let deadline = tokio::time::Instant::now() + WAKE_BUDGET;
    let job = LightingJob::spawn(route, {
        let route = route.clone();
        let channel = channel.clone();
        let registry = access.registry.clone();
        let receiver_access = access.receiver_access.clone();
        let device_io = access.device_io.clone();
        let painted = painted.clone();
        move |_| async move {
            let _lease = tokio::time::timeout_at(deadline, receiver_access.acquire_for_io(&route))
                .await
                .map_err(|_| openlogi_hid::WriteError::RequestTimedOut {
                    operation: HidppOperation::Lighting,
                })?;
            if !may_wake(&painted) {
                return Err(openlogi_hid::WriteError::WriteSuperseded {
                    operation: HidppOperation::Lighting,
                });
            }
            wake_rgb(&channel, unit, deadline, || {
                device_io.allows_io() && registry.is_current(&channel)
            })
            .await
        }
    });
    let result = match job {
        Ok(job) => job.wait().await,
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => {
            info!(%route, "sent full RGB power");
            true
        }
        Err(error) => {
            warn!(%route, ?error, "could not wake the lighting");
            false
        }
    }
}

/// Write the lighting of `painted` again, as any lighting write: full power
/// alone shows the onboard effect, not the colours the agent painted. The
/// write reads `painted` itself, so a colour change or a disable that comes
/// while it waits wins. Refused once the agent is leaving.
async fn repaint(
    route: &DeviceRoute,
    access: &DeviceAccess,
    unit: Option<UnitId>,
    painted: &watch::Receiver<WakePaint>,
) {
    let result = match access.op(route).repaint_lighting(painted.clone(), unit) {
        Ok(job) => job.wait().await,
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => info!(%route, "painted the lighting again after the wake"),
        Err(openlogi_hid::WriteError::WriteSuperseded { .. }) => {
            debug!(%route, "nothing to paint any more after the wake");
        }
        Err(error) => warn!(%route, ?error, "could not paint the lighting again"),
    }
}

/// Resolves with `connection` once inventory publishes it as the connection of
/// its route. A connection that was withdrawn for one pass, and published
/// again (#2674), is the same one.
async fn published(registry: &ChannelRegistry, connection: &WeakSharedChannel) -> SharedChannel {
    let mut changes = registry.subscribe();
    loop {
        if let Some(channel) = connection.upgrade()
            && registry.is_current(&channel)
        {
            return channel;
        }
        if changes.changed().await.is_err() {
            // why: the listener's own registry clone keeps the sender, so this never closes.
            std::future::pending::<()>().await;
        }
    }
}

/// Resolves once inventory no longer publishes `channel` as the connection of
/// its route.
async fn unpublished(registry: &ChannelRegistry, channel: &SharedChannel) {
    let mut changes = registry.subscribe();
    while registry.is_current(channel) {
        if changes.changed().await.is_err() {
            // why: the listener's own registry clone keeps the sender, so this never closes.
            std::future::pending::<()>().await;
        }
    }
}

/// Resolves once another connection is published on `route`, or `connection`
/// closed for good. An empty route keeps the listener: inventory can
/// unpublish a node for one pass and publish the same connection again
/// (#2674), and no lighting write, which would start a new listener, need
/// follow.
async fn replaced(registry: &ChannelRegistry, route: &DeviceRoute, connection: &WeakSharedChannel) {
    let mut changes = registry.subscribe();
    loop {
        let closed = connection.upgrade().is_none();
        let other = registry
            .lookup(route)
            .is_some_and(|published| published.downgrade() != *connection);
        if closed || other {
            return;
        }
        if changes.changed().await.is_err() {
            // why: the listener's own registry clone keeps the sender, so this never closes.
            std::future::pending::<()>().await;
        }
    }
}
