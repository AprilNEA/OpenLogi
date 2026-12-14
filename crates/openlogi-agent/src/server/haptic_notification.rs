//! The motor may already have played on a missing reply. Do not retry
//! above the device layer or queue a late notification.

use std::time::{Duration, Instant};

use openlogi_hid::{DeviceRoute, HapticWaveform};
use openlogi_ipc::{
    AgentSnapshot, HapticNotificationError as Error, HapticPattern, InventoryHealth,
};
use tokio::sync::Mutex;
use tokio::time::{sleep, timeout};

use super::{AgentServer, HapticBreaker, PLAY_BUDGET, PlayOutcome, play_once};

const GAP: Duration = Duration::from_millis(265);

fn target(snapshot: &AgentSnapshot) -> Result<DeviceRoute, Error> {
    if snapshot.status.inventory != InventoryHealth::Ready {
        return Err(Error::Unavailable);
    }
    let paired = snapshot.inventory.iter().flat_map(|inventory| {
        inventory.paired.iter().filter_map(move |device| {
            if device.online && device.capabilities.is_some_and(|c| c.haptic_feedback) {
                DeviceRoute::for_slot(inventory, device.slot)
            } else {
                None
            }
        })
    });
    let standalone = snapshot
        .standalone
        .iter()
        .filter(|device| device.online && device.capabilities.is_some_and(|c| c.haptic_feedback))
        .map(openlogi_core::device::StandaloneDevice::route);
    let mut routes = paired.chain(standalone);
    let route = routes.next().ok_or(Error::Unavailable)?;
    if routes.next().is_some() {
        return Err(Error::Ambiguous);
    }
    Ok(route)
}

pub(super) async fn notify(server: &AgentServer, pattern: HapticPattern) -> Result<(), Error> {
    let route = target(&server.observable.snapshot())?;
    sequence(&server.notification_breaker, pattern, || async {
        if server.ring_haptics.sessions().paused || server.action_ring.is_showing() {
            return Err(Error::Busy);
        }
        // A disconnect during the gap must not send the second pulse to
        // whichever other mouse happens to be online now.
        if target(&server.observable.snapshot())? != route {
            return Err(Error::Unavailable);
        }
        play_once(&server.shared, &route, HapticWaveform::DampStateChange)
            .await
            .map_err(|error| {
                tracing::debug!(%error, "haptic notification failed");
                Error::Failed
            })
    })
    .await
}

async fn sequence<F: Future<Output = Result<(), Error>>>(
    gate: &Mutex<HapticBreaker>,
    pattern: HapticPattern,
    play: impl Fn() -> F,
) -> Result<(), Error> {
    // The gate spans the pair, but each play releases the device's transport
    // turn before sleeping. Ring feedback has its own failure budget.
    let mut breaker = gate.try_lock().map_err(|_| Error::Busy)?;
    if !breaker.allows(Instant::now()) {
        return Err(Error::Busy);
    }
    let result = timeout(PLAY_BUDGET, async {
        play().await?;
        if pattern == HapticPattern::Double {
            sleep(GAP).await;
            play().await?;
        }
        Ok(())
    })
    .await
    .unwrap_or(Err(Error::Failed));
    let outcome = match result {
        Ok(()) => PlayOutcome::Played,
        Err(Error::Failed) => PlayOutcome::Failed,
        Err(_) => PlayOutcome::Skipped,
    };
    breaker.record(outcome, Instant::now());
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use openlogi_agent_core::observable::ObservableState;
    use openlogi_core::device::{
        Capabilities, DeviceInventory, DeviceKind, PairedDevice, ReceiverInfo,
    };
    use std::cell::Cell;
    use std::future::{pending, ready};

    #[test]
    fn requires_one_online_advertised_target_and_a_complete_scan() {
        let mut snapshot = ObservableState::new("test".into()).snapshot();
        let mouse = PairedDevice {
            slot: 1,
            codename: None,
            wpid: None,
            kind: DeviceKind::Mouse,
            online: true,
            battery: None,
            model_info: None,
            capabilities: Some(Capabilities::from_feature_ids(&[0x19b0])),
            settings_revision: 0,
            hidpp10: false,
        };
        snapshot.inventory.push(DeviceInventory {
            receiver: ReceiverInfo {
                name: "Test receiver".into(),
                vendor_id: 0x046d,
                product_id: 0xc548,
                unique_id: Some("test-receiver".into()),
            },
            paired: vec![mouse.clone()],
        });
        snapshot.status.inventory = InventoryHealth::Scanning;
        assert_eq!(target(&snapshot), Err(Error::Unavailable));
        snapshot.status.inventory = InventoryHealth::Ready;
        let route = target(&snapshot).unwrap();
        snapshot.inventory[0]
            .paired
            .push(PairedDevice { slot: 2, ..mouse });
        assert_eq!(target(&snapshot), Err(Error::Ambiguous));
        snapshot.inventory[0].paired[1].online = false;
        assert_eq!(target(&snapshot), Ok(route));
        snapshot.inventory[0].paired[0].capabilities = Some(Capabilities::default());
        assert_eq!(target(&snapshot), Err(Error::Unavailable));
    }

    #[tokio::test(start_paused = true)]
    async fn stops_at_the_first_refusal_and_reports_a_missed_second_pulse() {
        for (pattern, first, second, expected, calls) in [
            (HapticPattern::Single, Ok(()), Err(Error::Failed), Ok(()), 1),
            (
                HapticPattern::Double,
                Err(Error::Failed),
                Ok(()),
                Err(Error::Failed),
                1,
            ),
            (
                HapticPattern::Double,
                Ok(()),
                Err(Error::Busy),
                Err(Error::Busy),
                2,
            ),
            (HapticPattern::Double, Ok(()), Ok(()), Ok(()), 2),
        ] {
            let sent = Cell::new(0);
            let start = tokio::time::Instant::now();
            let result = sequence(&Mutex::default(), pattern, || {
                sent.set(sent.get() + 1);
                ready(if sent.get() == 1 { first } else { second })
            })
            .await;
            assert_eq!(result, expected);
            assert_eq!(sent.get(), calls);
            assert_eq!(
                start.elapsed(),
                if calls == 2 { GAP } else { Duration::ZERO }
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_notifications_never_queue_and_the_budget_is_bounded() {
        let gate = Mutex::default();
        let (slow, concurrent) = tokio::join!(
            biased;
            sequence(&gate, HapticPattern::Double, pending),
            sequence(&gate, HapticPattern::Single, || ready(Ok(()))),
        );
        assert_eq!(slow, Err(Error::Failed));
        assert_eq!(concurrent, Err(Error::Busy));
        sequence(&gate, HapticPattern::Single, || ready(Ok(())))
            .await
            .unwrap();
    }
}
