//! Wake the `0x8071` lighting of a device the agent holds, on the first key
//! press after the firmware dimmed it for inactivity, and paint it again.

use openlogi_core::config::Lighting;
use openlogi_hid::lighting::LightingJob;
use openlogi_hid::write::{RgbWakeListener, wake_rgb};
use openlogi_hid::{ChannelRegistry, DeviceRoute, HidppOperation, SharedChannel};
use tokio::sync::watch;
use tracing::{debug, info, warn};

use super::{DeviceAccess, WRITE_TIMEOUT};

#[cfg(test)]
mod tests;

/// Listen on its own thread, outside the lighting write that claimed: each
/// wake sends full power to the device on `channel` under the route's
/// lighting lock, then writes the lighting `painted` holds, if any, again
/// through [`super::DeviceOp::lighting`]. The listener stops when `painted`
/// closes, because its lease was replaced or released, or when another
/// connection is published on the route.
pub(super) fn spawn(
    route: &DeviceRoute,
    channel: SharedChannel,
    access: DeviceAccess,
    painted: watch::Receiver<Option<Lighting>>,
) {
    let name = "openlogi-rgb-wake".to_owned();
    let spawned = std::thread::Builder::new().name(name).spawn({
        let route = route.clone();
        move || match openlogi_core::worker::runtime() {
            Ok(runtime) => runtime.block_on(listen(route, channel, access, painted)),
            Err(error) => warn!(%route, %error, "could not start the RGB wake listener"),
        }
    });
    if let Err(error) = spawned {
        warn!(%route, %error, "could not start the RGB wake listener");
    }
}

async fn listen(
    route: DeviceRoute,
    channel: SharedChannel,
    access: DeviceAccess,
    mut painted: watch::Receiver<Option<Lighting>>,
) {
    let opened = async {
        let _lease = tokio::time::timeout(WRITE_TIMEOUT, access.receiver_access.acquire_for_io())
            .await
            .map_err(|_| openlogi_hid::WriteError::RequestTimedOut {
                operation: HidppOperation::Lighting,
            })?;
        RgbWakeListener::open(&channel, || {
            access.device_io.allows_io() && access.registry.is_current(&channel)
        })
        .await
    };
    let mut listener = match opened.await {
        Ok(listener) => listener,
        Err(error) => {
            warn!(%route, ?error, "could not listen for 0x8071 user activity");
            return;
        }
    };
    debug!(%route, "listening for 0x8071 user activity");
    let replaced = replaced(&access.registry, &channel);
    tokio::pin!(replaced);
    loop {
        tokio::select! {
            wake = listener.next_wake() => {
                if wake.is_none() {
                    debug!(%route, "0x8071 user-activity events stopped");
                    break;
                }
                // The select can take an event that came with the end of the lease.
                if painted.has_changed().is_err() {
                    break;
                }
                info!(%route, "user activity after idle: waking the lighting");
                if wake_up(&route, &channel, &access).await {
                    // The repaint replaces this paint, so no borrow may live across it.
                    let lighting = painted.borrow_and_update().clone();
                    if let Some(lighting) = lighting {
                        repaint(&route, &access, &lighting).await;
                    }
                }
            }
            released = painted.changed() => if released.is_err() {
                debug!(%route, "RGB lease ended: no more wakes");
                break;
            },
            () = &mut replaced => {
                debug!(%route, "another connection took the route: no more wakes");
                break;
            }
        }
    }
}

/// Send full power to the device on `channel`. Returns whether it went out.
async fn wake_up(route: &DeviceRoute, channel: &SharedChannel, access: &DeviceAccess) -> bool {
    let job = LightingJob::spawn(route, {
        let channel = channel.clone();
        let registry = access.registry.clone();
        let receiver_access = access.receiver_access.clone();
        let device_io = access.device_io.clone();
        move |_| async move {
            let _lease = tokio::time::timeout(WRITE_TIMEOUT, receiver_access.acquire_for_io())
                .await
                .map_err(|_| openlogi_hid::WriteError::RequestTimedOut {
                    operation: HidppOperation::Lighting,
                })?;
            wake_rgb(&channel, || {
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

/// Write `lighting` again, as any lighting write: full power alone shows the
/// onboard effect, not the colours the agent painted. Refused once the agent
/// is leaving.
async fn repaint(route: &DeviceRoute, access: &DeviceAccess, lighting: &Lighting) {
    let result = match access.op(route).lighting(lighting) {
        Ok(job) => job.wait().await,
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => info!(%route, "painted the lighting again after the wake"),
        Err(error) => warn!(%route, ?error, "could not paint the lighting again"),
    }
}

/// Resolves once another connection is published on the route of `channel`.
/// An empty route keeps the listener: inventory can unpublish a node for one
/// pass and publish the same connection again (#2674), and no lighting write,
/// which would start a new listener, need follow.
async fn replaced(registry: &ChannelRegistry, channel: &SharedChannel) {
    let mut changes = registry.subscribe();
    while registry.lookup(channel.route()).is_none() || registry.is_current(channel) {
        if changes.changed().await.is_err() {
            // why: the listener's own registry clone keeps the sender, so this never closes.
            std::future::pending::<()>().await;
        }
    }
}
