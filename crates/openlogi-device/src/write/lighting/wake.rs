//! Wake an `0x8071` effect engine on the first key press after the firmware
//! dimmed it for inactivity.
//!
//! A lighting claim takes power-mode control and turns on both user-activity
//! events, so the firmware dims and turns off the lighting by itself after its
//! idle timeouts. With power modes held, it does not wake the lighting again:
//! the host must send full power. [`RgbWakeListener`] reports when, and
//! [`wake_rgb`] sends it. Another client can set the power mode again after a
//! wake, as Logitech's LampArray service does on Windows, and the onboard
//! effect can then replace the lighting. The listener reports that too, so the
//! caller can write its lighting again.

use std::sync::Arc;
use std::time::Duration;

use futures_lite::StreamExt as _;
use futures_lite::stream::Boxed;
use hidpp::feature::EmittingFeature as _;
use hidpp::feature::rgb_effects::{
    ActivityEventType, RgbEffectsEvent, RgbEffectsFeature, RgbPowerMode,
};
use openlogi_core::device::UnitId;
use tracing::debug;

use super::rgb::classify;
use super::{HidppOperation, WriteError, WriteScope, open_feature};
use crate::SharedChannel;
use crate::write::unit_id::unit_id;

#[cfg(test)]
mod tests;

/// What the lighting of a device needs after it was idle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RgbWake {
    /// The first user activity after the no-activity timeout: send full power
    /// with [`wake_rgb`], then write the lighting again.
    Activity,
    /// Something else set full power after a wake, which can bring back the
    /// onboard effect: write the lighting again, with no full-power write.
    PowerReset,
}

/// The most [`RgbWake::PowerReset`]s after one wake. Logitech's LampArray
/// service on Windows causes one or two. The limit ends the exchange with a
/// client that answers each lighting write with full power.
const MAX_POWER_RESETS: u8 = 4;

/// What a device's `0x8071` events say about its lighting so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WakeState {
    /// The device timed out, or may have: the next user activity is a wake.
    Idle,
    /// The device is awake. The last wake allows this many more
    /// [`RgbWake::PowerReset`]s.
    Active { power_resets_left: u8 },
}

impl WakeState {
    /// Take in `event`, and return what the lighting needs now.
    fn advance(&mut self, event: &RgbEffectsEvent) -> Option<RgbWake> {
        match (*self, event) {
            (_, RgbEffectsEvent::UserActivity(ActivityEventType::NoActivityTimeoutReached)) => {
                *self = Self::Idle;
                None
            }
            (
                Self::Idle,
                RgbEffectsEvent::UserActivity(ActivityEventType::UserActivityDetected),
            ) => {
                *self = Self::Active {
                    power_resets_left: MAX_POWER_RESETS,
                };
                Some(RgbWake::Activity)
            }
            (
                Self::Active { power_resets_left },
                RgbEffectsEvent::PowerModeSetElsewhere {
                    mode: None | Some(RgbPowerMode::FullRgb),
                },
            ) => {
                *self = Self::Active {
                    power_resets_left: power_resets_left.checked_sub(1)?,
                };
                Some(RgbWake::PowerReset)
            }
            _ => None,
        }
    }
}

/// The `0x8071` events of one device that decide when its lighting needs a
/// wake or a new lighting write.
pub struct RgbWakeListener {
    events: Boxed<RgbEffectsEvent>,
    state: WakeState,
    /// Keeps the event subscription registered on the channel.
    _feature: Option<Arc<RgbEffectsFeature>>,
}

impl RgbWakeListener {
    /// Subscribe to the `0x8071` events of the device on `shared`. Events
    /// that arrive before this call are not seen, so the device can be idle
    /// already: the first user activity the listener sees is a wake.
    /// `available` must reject retired publications and suspended host I/O.
    pub async fn open(
        shared: &SharedChannel,
        available: impl Fn() -> bool,
    ) -> Result<Self, WriteError> {
        let feature = open_engine(shared, &scope(available)).await?;
        Ok(Self {
            events: feature.listen().boxed(),
            state: WakeState::Idle,
            _feature: Some(feature),
        })
    }

    /// Wait for the next [`RgbWake`]. The first user activity after the open or
    /// the no-activity timeout is a wake. Later activity gives no wake until the
    /// device times out again, so a burst of key presses wakes it once; after a
    /// wake that did not go through, call [`Self::wake_failed`]. Full
    /// power that this channel did not set counts only between a wake and the
    /// next timeout, a limited number of times. A listener from [`Self::open`]
    /// keeps its subscription, and so the channel, for as long as it lives:
    /// drop it to stop listening.
    pub async fn next_wake(&mut self) -> Option<RgbWake> {
        loop {
            let event = self.events.next().await?;
            let before = self.state;
            let wake = self.state.advance(&event);
            match event {
                RgbEffectsEvent::UserActivity(ActivityEventType::NoActivityTimeoutReached) => {
                    debug!("0x8071 lighting idle");
                }
                RgbEffectsEvent::UserActivity(ActivityEventType::UserActivityDetected) => {
                    debug!(wake = wake.is_some(), "0x8071 user activity");
                }
                RgbEffectsEvent::PowerModeSetElsewhere { mode } => {
                    debug!(?mode, ?before, "0x8071 power mode set elsewhere");
                }
                _ => {}
            }
            if wake.is_some() {
                return wake;
            }
        }
    }

    /// Take back the last [`RgbWake::Activity`], because full power did not
    /// reach the device: the next user activity is a wake again, with no
    /// no-activity timeout in between.
    pub fn wake_failed(&mut self) {
        self.state = WakeState::Idle;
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
    unit: Option<UnitId>,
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
            let mut device = shared.open().await?;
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
            let mut device = shared.open().await?;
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
