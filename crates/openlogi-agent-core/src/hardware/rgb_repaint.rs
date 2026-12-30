//! G512 X 75 host-managed power-saving and switch-scan repaint listener.
//!
//! One listener per successful G512 lighting write. It owns no receiver lease
//! between events; repaints take the same route lock as normal writes.
//!
//! Kept G512-specific because the wired G512 X 75 needs `0x8101` host-mode
//! re-entry after a `0x1b20` switch scan and host-driven dim/off timers
//! (`Repaint::{Idle, Sleep, Wake}`), whereas other `0x8071` keyboards let
//! firmware time idle/sleep and only wake via `0x8071` user-activity events.

use super::{DeviceAccess, WRITE_TIMEOUT, submit_background_write};
use openlogi_core::config::lighting::PowerSaving;
use openlogi_hid::{
    SharedChannel, WriteError,
    lighting::LightingJob,
    write::g512::{Event, Listener, Paint, Repaint},
};
use std::{sync::Arc, time::Duration};
use tokio::{sync::watch, time::Instant};
use tracing::warn;

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    #[default]
    Active,
    Idle(Option<Instant>),
    Asleep,
    // The post-scan reconfiguration was refused. Wait for the next switch
    // scan; new settings or a new connection install a fresh listener.
    Refused,
    // The device may have accepted the subscription and only part of
    // the frame. Either direction of activity can now be meaningful.
    Incomplete {
        action: Repaint,
        retry_at: Option<Instant>,
    },
}

impl State {
    fn event(self, event: Event, power: Option<PowerSaving>) -> Option<Repaint> {
        match event {
            Event::Idle
                if matches!(self, Self::Active | Self::Incomplete { .. })
                    && power.is_some_and(|p| p.enabled()) =>
            {
                Some(Repaint::Idle)
            }
            Event::Active if !matches!(self, Self::Active | Self::Refused) => Some(Repaint::Wake),
            _ => None,
        }
    }

    async fn timer(self) -> Repaint {
        let (deadline, action) = match self {
            Self::Idle(Some(deadline)) => (deadline, Repaint::Sleep),
            Self::Incomplete {
                action,
                retry_at: Some(deadline),
            } => (deadline, action),
            _ => return std::future::pending().await,
        };
        tokio::time::sleep_until(deadline).await;
        action
    }

    fn complete(
        &mut self,
        action: Repaint,
        power: Option<PowerSaving>,
        result: Result<(), WriteError>,
    ) {
        *self = match result {
            Ok(()) => match action {
                Repaint::AfterScan | Repaint::Wake => Self::Active,
                Repaint::Sleep => Self::Asleep,
                Repaint::Idle => Self::Idle(
                    power
                        .filter(|p| p.off_seconds != 0)
                        .map(|p| Instant::now() + Duration::from_secs(u64::from(p.off_seconds))),
                ),
            },
            // Only the post-scan repaint re-applies the whole configuration,
            // so only its permanent rejection refuses the settings (and
            // LightingJob has already reported it). A listener exists because
            // these settings were accepted once; a rejected idle, sleep or
            // wake step stays incomplete so activity can still wake the lights.
            Err(error) if action == Repaint::AfterScan && super::lighting::permanent(&error) => {
                Self::Refused
            }
            Err(error) => {
                warn!(?error, ?action, "G512 repaint incomplete");
                // One full reconciliation, never just the failed cluster.
                // Remain receptive to both events after retry exhaustion.
                let repeated =
                    matches!(*self, Self::Incomplete { action: prior, .. } if prior == action);
                Self::Incomplete {
                    action,
                    retry_at: (!repeated).then(|| Instant::now() + Duration::from_millis(200)),
                }
            }
        };
    }
}

pub(super) fn start(
    access: DeviceAccess,
    channel: SharedChannel,
    mut listener: Listener,
    paint: Paint,
    power: Option<PowerSaving>,
    mut current: watch::Receiver<()>,
) {
    submit_background_write("G512 lighting events", move || {
        tokio::task::spawn_local(async move {
            let paint = Arc::new(paint);
            let mut state = State::default();
            let mut publications = access.registry.subscribe();
            while current.has_changed().is_ok() && access.registry.is_current(&channel) {
                let transition = tokio::select! {
                    biased;
                    scan = current.changed() => {
                        if scan.is_err() { break; }
                        Repaint::AfterScan
                    },
                    _ = publications.changed() => continue,
                    event = listener.next_event() => {
                        let Some(event) = event else { break };
                        let Some(action) = state.event(event, power) else { continue };
                        action
                    }
                    action = state.timer() => action,
                };
                let Some(ticket) = access.transport_turns.rgb.admit() else {
                    break;
                };
                let owner = access.clone();
                let target = channel.clone();
                let plan = Arc::clone(&paint);
                let active = current.clone();
                let job = LightingJob::spawn(channel.route(), move |cancel| async move {
                    let _ticket = ticket;
                    let _lease =
                        tokio::time::timeout(WRITE_TIMEOUT, owner.receiver_access.acquire_for_io())
                            .await
                            .map_err(|_| WriteError::DeviceNotFound)?;
                    let _turn = owner
                        .transport_turns
                        .turn_for(target.route())
                        .lock_owned()
                        .await;
                    plan.repaint(transition, || {
                        !cancel.is_cancelled()
                            && active.has_changed().is_ok()
                            && owner.device_io.allows_io()
                            && owner.registry.is_current(&target)
                    })
                    .await
                });
                let result = match job {
                    Ok(job) => job.finish().await,
                    Err(error) => Err(error),
                };
                state.complete(transition, power, result);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabled_policy_never_wakes_on_input() {
        let state = State::default();
        for policy in [
            None,
            Some(PowerSaving {
                idle_seconds: 0,
                off_seconds: 5,
            }),
        ] {
            assert_eq!(state.event(Event::Idle, policy), None);
            assert_eq!(state.event(Event::Active, policy), None);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn failed_transitions_are_retryable_and_only_successful_idle_arms_sleep() {
        let policy = Some(PowerSaving {
            idle_seconds: 60,
            off_seconds: 120,
        });
        let mut state = State::Active;
        let start = Instant::now();
        let idle = state.event(Event::Idle, policy).unwrap();
        assert_eq!(idle, Repaint::Idle);
        state.complete(idle, policy, Err(WriteError::DeviceNotFound));
        assert_eq!(state.event(Event::Active, policy), Some(Repaint::Wake));
        state.complete(state.event(Event::Idle, policy).unwrap(), policy, Ok(()));
        tokio::time::advance(Duration::from_secs(30)).await;
        assert_eq!(state.event(Event::Idle, policy), None);
        let sleep = state.timer().await;
        assert_eq!(sleep, Repaint::Sleep);
        assert_eq!(start.elapsed(), Duration::from_secs(120));
        state.complete(sleep, policy, Ok(()));
        let wake = state.event(Event::Active, policy).unwrap();
        assert_eq!(wake, Repaint::Wake);
        state.complete(wake, policy, Err(WriteError::DeviceNotFound));
        assert!(state.event(Event::Idle, policy).is_some());
        assert_eq!(state.event(Event::Active, policy), Some(wake));
        assert_eq!(state.timer().await, wake);
        state.complete(wake, policy, Err(WriteError::DeviceNotFound));
        tokio::time::timeout(Duration::from_secs(60), state.timer())
            .await
            .unwrap_err();
        assert_eq!(state.event(Event::Active, policy), Some(wake));
        state.complete(wake, policy, Ok(()));
        assert_eq!(state.event(Event::Active, policy), None);
    }

    #[tokio::test(start_paused = true)]
    async fn refused_repaint_waits_for_a_scan_instead_of_retrying_on_timer_or_activity() {
        let power = Some(PowerSaving {
            idle_seconds: 30,
            off_seconds: 60,
        });
        let mut state = State::Active;
        let error = WriteError::HidppFeature {
            operation: openlogi_hid::HidppOperation::Lighting,
            feature_hex: 0x8071,
            kind: openlogi_core::hid::HidppFeatureErrorKind::InvalidArgument,
        };
        state.complete(Repaint::AfterScan, power, Err(error));
        tokio::time::timeout(Duration::from_secs(60), state.timer())
            .await
            .unwrap_err();
        assert_eq!(state.event(Event::Active, power), None);
        assert_eq!(state.event(Event::Idle, power), None);
        state.complete(Repaint::AfterScan, power, Ok(()));
        assert_eq!(state.event(Event::Idle, power), Some(Repaint::Idle));
    }

    #[tokio::test(start_paused = true)]
    async fn a_rejected_power_step_still_wakes_on_activity() {
        let power = Some(PowerSaving {
            idle_seconds: 30,
            off_seconds: 60,
        });
        let rejected = || WriteError::HidppFeature {
            operation: openlogi_hid::HidppOperation::Lighting,
            feature_hex: 0x8071,
            kind: openlogi_core::hid::HidppFeatureErrorKind::InvalidArgument,
        };
        for step in [Repaint::Idle, Repaint::Sleep] {
            let mut state = State::Asleep;
            state.complete(step, power, Err(rejected()));
            assert!(matches!(state, State::Incomplete { .. }), "{step:?}");
            assert_eq!(
                state.event(Event::Active, power),
                Some(Repaint::Wake),
                "{step:?}"
            );
        }
    }

    #[tokio::test]
    async fn failed_second_cluster_reconciles_subscription_and_entire_frame() {
        use crate::hardware::tests::g512;
        use openlogi_device::test_support::{feature_error, scripted_shared_channel};
        use std::sync::atomic::{AtomicBool, Ordering};
        let fail = Arc::new(AtomicBool::new(false));
        let armed = Arc::clone(&fail);
        let (channel, handle) = scripted_shared_channel(g512::route(), move |r| {
            if r[2] == 8 && r[3] >> 4 == 1 && r[4] == 1 && armed.swap(false, Ordering::SeqCst) {
                return Some(feature_error(r, 2)); // InvalidArgument on the second cluster.
            }
            g512::reply(r)
        })
        .await;
        let power = Some(PowerSaving {
            idle_seconds: 60,
            off_seconds: 0,
        });
        let lighting = openlogi_core::config::Lighting {
            power_saving: power,
            ..Default::default()
        };
        let (_, (_, paint)) =
            openlogi_hid::write::g512::configure(&channel, &lighting, || false, || true)
                .await
                .unwrap();
        let mut state = State::Active;
        for (event, subscription, level) in [(Event::Idle, 3, 127), (Event::Active, 5, 255)] {
            let before = handle.written_reports().len();
            let action = state.event(event, power).unwrap();
            fail.store(true, Ordering::SeqCst);
            let error = paint.repaint(action, || true).await.unwrap_err();
            state.complete(action, power, Err(error));
            assert!(matches!(state, State::Incomplete { .. }));
            tokio::time::pause();
            assert_eq!(state.timer().await, action);
            tokio::time::resume();
            paint.repaint(action, || true).await.unwrap();
            state.complete(action, power, Ok(()));
            let reports = handle.written_reports();
            let writes = reports[before..]
                .iter()
                .filter(|r| r[2] == 8 && matches!(r[3] >> 4, 1 | 5))
                .map(|r| (r[3] >> 4, r[4], r[6]))
                .collect::<Vec<_>>();
            assert_eq!(
                writes,
                [(5, 1, subscription), (1, 0, level), (1, 1, level)].repeat(2)
            );
        }
        assert_eq!(state, State::Active);
    }

    #[tokio::test(start_paused = true)]
    async fn zero_or_cancelled_deadlines_never_turn_the_lights_off() {
        for off_seconds in [0, 5] {
            let policy = Some(PowerSaving {
                idle_seconds: 10,
                off_seconds,
            });
            let mut state = State::Active;
            let idle = state.event(Event::Idle, policy).unwrap();
            state.complete(idle, policy, Ok(()));
            if off_seconds > 0 {
                let scan = Repaint::AfterScan;
                state.complete(scan, policy, Ok(()));
            }
            assert!(
                tokio::time::timeout(Duration::from_secs(60), state.timer())
                    .await
                    .is_err(),
                "sleep should be disarmed"
            );
        }
    }
}
