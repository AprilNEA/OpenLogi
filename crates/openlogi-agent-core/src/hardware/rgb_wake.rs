//! Wake the `0x8071` lighting of a device the agent holds, on the first key
//! press after the firmware dimmed it for inactivity.

use openlogi_hid::lighting::LightingJob;
use openlogi_hid::write::{RgbWakeListener, wake_rgb};
use openlogi_hid::{ChannelRegistry, DeviceIoGate, DeviceRoute, HidppOperation, SharedChannel};
use tracing::{debug, info, warn};

use super::WRITE_TIMEOUT;
use crate::receiver_access::ReceiverAccess;

/// The handles a wake write goes through, as a lighting write does.
pub(super) struct WakeAccess {
    pub(super) registry: ChannelRegistry,
    pub(super) receiver_access: ReceiverAccess,
    pub(super) device_io: DeviceIoGate,
}

/// Listen on its own thread, outside the lighting write that claimed: each
/// wake sends full power to the device on `channel` under the route's
/// lighting lock.
pub(super) fn spawn(route: &DeviceRoute, channel: SharedChannel, access: WakeAccess) {
    let name = "openlogi-rgb-wake".to_owned();
    let spawned = std::thread::Builder::new().name(name).spawn({
        let route = route.clone();
        move || match openlogi_core::worker::runtime() {
            Ok(runtime) => runtime.block_on(listen(route, channel, access)),
            Err(error) => warn!(%route, %error, "could not start the RGB wake listener"),
        }
    });
    if let Err(error) = spawned {
        warn!(%route, %error, "could not start the RGB wake listener");
    }
}

async fn listen(route: DeviceRoute, channel: SharedChannel, access: WakeAccess) {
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
    while listener.next_wake().await.is_some() {
        info!(%route, "user activity after idle: waking the lighting");
        let job = LightingJob::spawn(&route, {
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
        match job {
            Ok(job) => match job.wait().await {
                Ok(()) => info!(%route, "sent full RGB power"),
                Err(error) => warn!(%route, ?error, "could not wake the lighting"),
            },
            Err(error) => warn!(%route, ?error, "could not start the lighting wake"),
        }
    }
    debug!(%route, "0x8071 user-activity events stopped");
}
