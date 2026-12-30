//! Wired G512 X 75 lighting specifics.
//!
//! Generic `0x8071` effect discovery, encoding, and boot-animation updates live
//! in the sibling `rgb::effects` module. Only what is specific to the wired G512 X 75 stays
//! here: `0x8101` host-mode entry/exit around RGB control, the per-key +
//! 33-LED light-bar zone map (`frame`), switch-scan repaint (`Repaint::AfterScan`),
//! host-managed idle/sleep timers (`Repaint::{Idle, Sleep, Wake}`), and `0x4523`
//! hardware Game Mode masks (`diagnostics`).

use super::super::PerKeyV2Target;
use super::effects::{self, EffectPlan};
use super::{Claim, RgbControlLease, WriteScope, classify, device};
use crate::{
    DeviceRoute, SharedChannel,
    backend::HidBackend,
    write::{HidppOperation, WriteError, classify_hidpp_error, open_feature, with_route},
};
use futures_lite::{Stream, StreamExt};
use hidpp::{
    channel::ChannelError,
    device::Device,
    feature::{
        CreatableFeature, EmittingFeature,
        disable_controls::DisableControlsFeature,
        profile_management::ProfileManagementFeature,
        rgb_effects::{
            ActivityEventType, EventsNotificationFlags as Events, PowerModeTarget, RgbEffectsEvent,
            RgbEffectsFeature, RgbPersistence, RgbPowerModeConfig, SwControlFlags,
        },
    },
    protocol::v20::{ErrorType, Hidpp20Error},
};
use openlogi_core::config::Lighting;
use std::{pin::Pin, sync::Arc, time::Duration};
use tracing::warn;

mod diagnostics;
mod frame;
pub use diagnostics::{
    GameMode, StoredEffect, game_mode_mask, stored_effects, watch_game_mode, write_game_mode_mask,
};
#[cfg(test)]
mod tests;

/// Response budget for the hand-back `0x8071 fn5` on the G512 X 75.
const HAND_BACK_TIMEOUT: Duration = Duration::from_millis(400);

fn check_route(route: &DeviceRoute) -> Result<(), WriteError> {
    if route.is_g512_x_75() {
        Ok(())
    } else {
        Err(WriteError::DeviceNotFound)
    }
}

pub(super) fn profile_error(error: Hidpp20Error) -> WriteError {
    classify_hidpp_error(
        error,
        HidppOperation::Lighting,
        ProfileManagementFeature::ID,
    )
}

// A failed fn5 may still have reached firmware. Always attempt fn6 on
// the same live connection, even after a timeout or negative reply.
async fn hand_back(
    feature: &RgbEffectsFeature,
    profile: &ProfileManagementFeature,
    scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
) -> Result<(), WriteError> {
    scope.check_available()?;
    // The agent's exit budget must still cover 0x8101 fn6 when this reply is
    // lost; an awake keyboard answers fn5 within milliseconds.
    let control = feature
        .set_sw_control_with_timeout(SwControlFlags::empty(), Events::empty(), HAND_BACK_TIMEOUT)
        .await
        .map_err(classify);
    let onboard = async {
        scope.check_available()?;
        profile.enter_onboard_mode().await.map_err(profile_error)
    }
    .await;
    control.and(onboard)
}

/// Open `0x8101` and hand both `0x8071` software control and host mode back
/// to the keyboard's onboard profile.
pub(super) async fn release_on(
    device: &mut Device,
    feature: &RgbEffectsFeature,
    scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
) -> Result<(), WriteError> {
    let profile = scope
        .read(open_feature::<ProfileManagementFeature>(device))
        .await?;
    hand_back(feature, &profile, scope).await
}

/// A failed G512 lighting transaction.
///
/// `retained` holds the claim when the hand-back after the failure did not
/// complete either: the keyboard may still be in host mode under software
/// control, so the caller owes it a release.
#[derive(Debug)]
pub struct ConfigureError {
    /// Why the transaction failed, or why its hand-back did.
    pub error: WriteError,
    /// The claim still owed to the firmware, if the hand-back failed.
    pub retained: Option<RgbControlLease>,
    /// The failure came after host mode was entered and control was handed
    /// back: whatever an earlier claim painted is no longer on the keyboard.
    pub handed_back: bool,
}

impl From<WriteError> for ConfigureError {
    fn from(error: WriteError) -> Self {
        Self {
            error,
            retained: None,
            handed_back: false,
        }
    }
}

/// Snapshot `0x8071` control flags, enter `0x8101` host mode, claim all
/// clusters + power modes + event notifications, run `body`, and hand back on
/// any error.
async fn under_host_mode_control(
    claim: &Claim,
    profile: &ProfileManagementFeature,
    index: u8,
    scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
    body: impl AsyncFnOnce() -> Result<(), WriteError>,
) -> Result<RgbControlLease, ConfigureError> {
    let feature = &claim.feature;
    let previous = scope
        .read(async { feature.get_sw_control().await.map_err(classify) })
        .await?;
    scope.check()?;

    let result = async {
        profile.enter_host_mode().await.map_err(profile_error)?;
        scope.check()?;
        feature
            .set_sw_control(
                previous.control | SwControlFlags::all(),
                previous.events | Events::all(),
            )
            .await
            .map_err(classify)?;
        body().await?;
        scope.check()
    }
    .await;

    if let Err(error) = result {
        // A stale claim from an earlier process is still ours to clear.
        if let Err(restore_error) = hand_back(feature, profile, scope).await {
            warn!(
                index,
                ?error,
                ?restore_error,
                "G512 RGB control restoration incomplete"
            );
            // Host mode may still be on: keep the claim so the owner can
            // retry the hand-back instead of forgetting it.
            return Err(ConfigureError {
                error: restore_error,
                retained: Some(RgbControlLease::new(
                    previous.control,
                    previous.events,
                    claim.unit,
                )),
                handed_back: false,
            });
        }
        return Err(ConfigureError {
            error,
            retained: None,
            handed_back: true,
        });
    }

    Ok(RgbControlLease::new(
        previous.control,
        previous.events,
        claim.unit,
    ))
}

/// A lighting event that changes the host's desired display.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    /// Inactivity timeout expired.
    Idle,
    /// Input resumed.
    Active,
}

/// Events bound to a single connection. Dropping the associated paint plan
/// closes this stream.
pub struct Listener(Pin<Box<dyn Stream<Item = RgbEffectsEvent> + Send>>);

impl Listener {
    /// Wait for a relevant broadcast, ignoring sync events and scan start.
    pub async fn next_event(&mut self) -> Option<Event> {
        while let Some(event) = self.0.next().await {
            match event {
                RgbEffectsEvent::UserActivity(ActivityEventType::NoActivityTimeoutReached) => {
                    return Some(Event::Idle);
                }
                RgbEffectsEvent::UserActivity(ActivityEventType::UserActivityDetected) => {
                    return Some(Event::Active);
                }
                _ => {}
            }
        }
        None
    }
}

/// A host-initiated repaint. Sleep has no corresponding firmware event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Repaint {
    /// Reclaim host control after the switch scan.
    AfterScan,
    /// Dim the active effect.
    Idle,
    /// Restore the active effect.
    Wake,
    /// Turn off all discovered clusters while waiting for input.
    Sleep,
}

/// The volatile parts of a G512 X 75 lighting transaction, bound to its
/// connection.
pub struct Paint {
    profile: Arc<ProfileManagementFeature>,
    feature: Arc<RgbEffectsFeature>,
    plan: EffectPlan,
    frame: Option<frame::Frame>,
    brightness: u8,
    off: Vec<(u8, u8)>,
}

impl Paint {
    async fn draw(
        &self,
        brightness: u8,
        scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
    ) -> Result<(), WriteError> {
        self.plan.draw(&self.feature, brightness, scope).await?;
        if let Some(frame) = &self.frame {
            frame.send(brightness, scope).await?;
        }
        scope.check()
    }

    async fn turn_off(
        &self,
        scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
    ) -> Result<(), WriteError> {
        for &(cluster, index) in &self.off {
            scope.check()?;
            self.feature
                .set_rgb_cluster_effect(
                    cluster,
                    index,
                    [0; 10],
                    RgbPersistence::VOLATILE,
                    PowerModeTarget::FullPower,
                )
                .await
                .map_err(classify)?;
        }
        scope.check()
    }

    /// Drive to completion under the same route lock and publication check
    /// as [`configure`]. Never replay non-volatile settings on wake.
    pub async fn repaint(
        &self,
        action: Repaint,
        available: impl Fn() -> bool,
    ) -> Result<(), WriteError> {
        let scope = WriteScope::new(|| false, available);
        scope.check()?;
        let result = self.repaint_in_scope(action, &scope).await;
        if action == Repaint::AfterScan && result.is_err() {
            hand_back(&self.feature, &self.profile, &scope).await?;
        }
        result
    }

    async fn repaint_in_scope(
        &self,
        action: Repaint,
        scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
    ) -> Result<(), WriteError> {
        let flags = match action {
            Repaint::AfterScan => {
                self.profile
                    .enter_host_mode()
                    .await
                    .map_err(profile_error)?;
                Events::all()
            }
            Repaint::Wake => {
                // A fixed software ID quarantines an unanswered header for a
                // second. Use a short read on fn0 as the first wake request
                // so even a lost reply leaves the fn5 claim free to proceed.
                match tokio::time::timeout(
                    Duration::from_millis(120),
                    self.feature.get_device_info(),
                )
                .await
                {
                    Ok(Ok(_)) => {}
                    Err(_)
                    | Ok(Err(
                        Hidpp20Error::Channel(ChannelError::Timeout)
                        | Hidpp20Error::Feature(ErrorType::Busy),
                    )) => tokio::time::sleep(Duration::from_millis(50)).await,
                    Ok(Err(error)) => return Err(classify(error)),
                }
                Events::EFFECTS_SYNC | Events::NO_USER_ACTIVITY_TIMEOUT
            }
            Repaint::Idle => Events::EFFECTS_SYNC | Events::USER_ACTIVITY,
            Repaint::Sleep => {
                return self.turn_off(scope).await;
            }
        };
        // The first request on wake can be silently discarded. Retry only
        // this idempotent claim, retaining native write completion ordering.
        for attempt in 1..=5 {
            scope.check()?;
            match self
                .feature
                .set_sw_control_with_timeout(
                    SwControlFlags::all(),
                    flags,
                    Duration::from_millis(120),
                )
                .await
            {
                Ok(()) => break,
                Err(
                    Hidpp20Error::Channel(ChannelError::Timeout)
                    | Hidpp20Error::Feature(ErrorType::Busy),
                ) if attempt < 5 => tokio::time::sleep(Duration::from_millis(50)).await,
                Err(error) => return Err(classify(error)),
            }
        }
        let brightness = if action == Repaint::Idle {
            self.brightness / 2
        } else {
            self.brightness
        };
        self.draw(brightness, scope).await
    }
}

/// Apply settings under the caller's lighting lock. The agent retains the
/// returned listener and paint plan until the next successful configuration.
pub async fn configure(
    shared: &SharedChannel,
    lighting: &Lighting,
    cancelled: impl Fn() -> bool,
    available: impl Fn() -> bool,
) -> Result<(RgbControlLease, (Listener, Paint)), ConfigureError> {
    check_route(shared.route())?;
    apply_on(shared, lighting, &WriteScope::new(cancelled, available)).await
}

/// Standalone diagnostic. A long-running agent uses [`configure`] instead.
pub async fn apply(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    lighting: &Lighting,
) -> Result<(), WriteError> {
    check_route(route)?;
    with_route(backend, route, |channel| async move {
        standalone(
            &SharedChannel::new(channel, route.clone()),
            lighting,
            &WriteScope::new(|| false, || true),
        )
        .await
    })
    .await
}

/// A diagnostic has no persistent owner for the volatile effect.
pub(in crate::write::lighting) async fn standalone(
    shared: &SharedChannel,
    lighting: &Lighting,
    scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
) -> Result<(), WriteError> {
    let (_, (_, paint)) = apply_on(shared, lighting, scope)
        .await
        .map_err(|failed| failed.error)?;
    hand_back(&paint.feature, &paint.profile, scope).await
}

async fn apply_on(
    shared: &SharedChannel,
    lighting: &Lighting,
    scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
) -> Result<(RgbControlLease, (Listener, Paint)), ConfigureError> {
    let channel = shared.channel();
    let index = shared.device_index();
    let (mut device, claim) = super::open(channel, index, scope).await?;
    let feature = &claim.feature;
    let listener = Listener(Box::pin(feature.listen()));
    let profile = scope
        .read(open_feature::<ProfileManagementFeature>(&mut device))
        .await?;
    let plan = EffectPlan::resolve(feature, lighting, scope).await?;
    let power = lighting
        .power_saving
        .filter(openlogi_core::config::lighting::PowerSaving::enabled);
    // The keyboard shows an earlier per-key frame above any effect but off,
    // which discards it. Fixed colours cover it with a frame of their own
    // instead: turning the lights off for each colour change would flicker.
    let frame = if lighting.enabled && lighting.brightness > 0 && lighting.is_fixed() {
        Some(frame::Frame::new(
            scope.read(PerKeyV2Target::open(channel, index)).await?,
            lighting,
        )?)
    } else {
        None
    };
    let off = if frame.is_none() || power.is_some_and(|p| p.off_seconds > 0) {
        plan.resolve_off(feature, scope).await?
    } else {
        Vec::new()
    };
    let paint = Paint {
        profile,
        feature: Arc::clone(feature),
        plan,
        frame,
        brightness: lighting.brightness,
        off,
    };
    let game = if let Some(keys) = &lighting.game_mode_keys {
        Some((
            scope
                .read(open_feature::<DisableControlsFeature>(&mut device))
                .await?,
            diagnostics::encode_mask(keys),
        ))
    } else {
        None
    };
    let lease = under_host_mode_control(&claim, &paint.profile, index, scope, async || {
        if paint.frame.is_none() {
            paint.turn_off(scope).await?;
        }
        paint.draw(lighting.brightness, scope).await?;
        // Zero clears timeouts retained from an earlier host policy.
        let (idle, off) = power.map_or((0, 0), |p| (p.idle_seconds, p.off_seconds));
        feature
            .set_power_mode_config(RgbPowerModeConfig::host_timeouts(idle, off))
            .await
            .map_err(classify)?;
        if let Some((controls, mask)) = game {
            scope.check()?;
            controls
                .set_mask(mask)
                .await
                .map_err(diagnostics::game_error)?;
        }
        let startup = match lighting.startup {
            Some(animation) => effects::startup_change(feature, animation, index, scope).await?,
            None => None,
        };
        if let Some(config) = startup {
            scope.check()?;
            feature.set_nv_config(&config).await.map_err(classify)?;
        }
        Ok(())
    })
    .await?;
    Ok((lease, (listener, paint)))
}
