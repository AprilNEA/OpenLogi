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
use super::{WriteError, WriteScope, open_feature};
use crate::SharedChannel;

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

/// Send full power to the `0x8071` effect engine of the device on `shared`.
/// `available` must reject retired publications and suspended host I/O.
pub async fn wake_rgb(
    shared: &SharedChannel,
    available: impl Fn() -> bool,
) -> Result<(), WriteError> {
    let scope = scope(available);
    let feature = open_engine(shared, &scope).await?;
    scope.check()?;
    feature
        .set_power_mode(RgbPowerMode::FullRgb)
        .await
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
