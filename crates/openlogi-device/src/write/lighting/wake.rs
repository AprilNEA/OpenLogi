//! Wake an `0x8071` effect engine on the first key press after the firmware
//! dimmed it for inactivity.
//!
//! A lighting claim takes power-mode control and turns on both user-activity
//! events, so the firmware dims and turns off the lighting by itself after its
//! idle timeouts. With power modes held, it does not wake the lighting again:
//! the host must send full power. [`RgbWakeListener`] reports when, and
//! [`wake_rgb`] sends it.

use std::sync::Arc;
use std::time::Duration;

use futures_lite::StreamExt as _;
use futures_lite::stream::Boxed;
use hidpp::feature::EmittingFeature as _;
use hidpp::feature::rgb_effects::{
    ActivityEventType, RgbEffectsEvent, RgbEffectsFeature, RgbPowerMode,
};
use tracing::debug;

use super::rgb::{classify, device};
use super::{HidppOperation, WriteError, WriteScope, open_feature};
use crate::SharedChannel;
use crate::write::unit_id::unit_id;

#[cfg(test)]
mod tests;

/// The `0x8071` user-activity events of one device, and whether it went idle
/// since the last wake.
pub struct RgbWakeListener {
    events: Boxed<RgbEffectsEvent>,
    idle: bool,
    /// Keeps the event subscription registered on the channel.
    _feature: Option<Arc<RgbEffectsFeature>>,
}

impl RgbWakeListener {
    /// Treat the device as idle now, so the next user activity is a wake. A
    /// caller that reopens a listener after a gap calls this: the idle event
    /// can have come while no subscription existed.
    #[must_use]
    pub fn assume_idle(mut self) -> Self {
        self.idle = true;
        self
    }

    /// Subscribe to the `0x8071` events of the device on `shared`. Events
    /// that arrive before this call are not seen. `available` must reject
    /// retired publications and suspended host I/O.
    pub async fn open(
        shared: &SharedChannel,
        available: impl Fn() -> bool,
    ) -> Result<Self, WriteError> {
        let feature = open_engine(shared, &scope(available)).await?;
        Ok(Self {
            events: feature.listen().boxed(),
            idle: false,
            _feature: Some(feature),
        })
    }

    /// Wait for the next wake: the first user activity after the
    /// no-activity timeout. Later activity gives no wake until the device
    /// times out again, so a burst of key presses wakes it once. A listener
    /// from [`Self::open`] keeps its subscription, and so the channel, for as
    /// long as it lives: drop it to stop listening.
    pub async fn next_wake(&mut self) -> Option<()> {
        loop {
            match self.events.next().await? {
                RgbEffectsEvent::UserActivity(ActivityEventType::NoActivityTimeoutReached) => {
                    debug!("0x8071 lighting idle");
                    self.idle = true;
                }
                RgbEffectsEvent::UserActivity(ActivityEventType::UserActivityDetected) => {
                    debug!(wake = self.idle, "0x8071 user activity");
                    if std::mem::take(&mut self.idle) {
                        return Some(());
                    }
                }
                _ => {}
            }
        }
    }
}

/// The time a caller gives one whole wake, from its request to the end of the
/// full-power write: the waits for the route and the receiver lease, the
/// unit-ID read, the feature discovery and the write. It is the distance from
/// the start of the request to the `deadline` of [`wake_rgb`].
pub const WAKE_BUDGET: Duration = Duration::from_secs(3);

/// Send full power to the `0x8071` effect engine of the device on `shared`,
/// when that device still reports `unit` (`0x0003`; `None` for a device with no
/// `0x0003`). Another device on the route, such as one paired to the same
/// receiver slot since the claim, gets nothing and the call returns
/// [`WriteError::DeviceNotFound`]. The unit-ID read, the feature discovery and
/// the write share `deadline`: the write gets only the time that is left, and
/// the call returns [`WriteError::RequestTimedOut`] when `deadline` passes.
/// `available` must reject retired publications and suspended host I/O.
pub async fn wake_rgb(
    shared: &SharedChannel,
    unit: Option<[u8; 4]>,
    deadline: tokio::time::Instant,
    available: impl Fn() -> bool,
) -> Result<(), WriteError> {
    let scope = WriteScope {
        deadline,
        cancelled: || false,
        available,
    };
    let (mut device, feature) = scope
        .read(async {
            let mut device = device(shared.channel(), shared.device_index()).await?;
            let feature = open_feature::<RgbEffectsFeature>(&mut device).await?;
            Ok((device, feature))
        })
        .await?;
    if scope
        .read(unit_id(&mut device, HidppOperation::Lighting))
        .await?
        != unit
    {
        debug!("another device answers on the route; not waking its lighting");
        return Err(WriteError::DeviceNotFound);
    }
    scope.check()?;
    // No check after the reply: a write that went out is a wake, whatever the clock says now.
    tokio::time::timeout_at(deadline, feature.set_power_mode(RgbPowerMode::FullRgb))
        .await
        .map_err(|_| WriteError::RequestTimedOut {
            operation: HidppOperation::Lighting,
        })?
        .map_err(classify)
}

async fn open_engine(
    shared: &SharedChannel,
    scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
) -> Result<Arc<RgbEffectsFeature>, WriteError> {
    scope
        .read(async {
            let mut device = device(shared.channel(), shared.device_index()).await?;
            open_feature::<RgbEffectsFeature>(&mut device).await
        })
        .await
}

fn scope<A: Fn() -> bool>(available: A) -> WriteScope<impl Fn() -> bool, A> {
    WriteScope {
        deadline: tokio::time::Instant::now() + Duration::from_secs(5),
        cancelled: || false,
        available,
    }
}
