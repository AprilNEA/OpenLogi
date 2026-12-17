//! The standalone-headset readouts each inventory pass refills: the battery,
//! the firmware/hardware version, and whether the headset behind its dongle
//! is still there.
//!
//! The mic-mute switch is not read here. The fast watcher
//! ([`crate::watchers::mic_mute`]) is its only reader, and the orchestrator
//! carries its last reading across the snapshots this pass publishes.
//!
//! The dongle stays enumerated at the OS level while the wireless headset
//! behind it sleeps or is powered off, so the raw-node ledger never sees it
//! vanish and never clears `online`. Every readout goes through the dongle's
//! bridge, which turns "the headset isn't there" into
//! [`WriteError::DeviceOffline`], so these readouts are the one place that
//! can tell the headset went to sleep and reflect it in `online`.

use std::collections::HashMap;
use std::time::Duration;

use openlogi_core::device::{BatteryInfo, CenturionVersion, HeadsetCapabilities, StandaloneDevice};
use openlogi_core::hid::WriteError;
use openlogi_hid::DeviceRoute;
use tracing::debug;

use crate::hardware::HardwareContext;

/// The longest one readout may hold the inventory pass. The driver bounds
/// each exchange itself; this bounds the whole read, including its wait for
/// the route lock, so a dongle that answers slowly cannot hold back the
/// snapshot every other device rides in. Each readout has its own budget, so
/// one that runs over drops only its own reading — never one that already
/// finished — and a battery read that waited for the lock behind other reads
/// still has its full budget to reach the bridge's offline answer.
const READOUT_BUDGET: Duration = Duration::from_secs(2);

/// What the headset readouts keep between inventory passes.
#[derive(Default)]
pub(super) struct HeadsetReadouts {
    /// The version each connected headset reported. It is static for the
    /// life of a connection, so it is read once and forgotten when the
    /// headset goes offline or leaves — a firmware update needs a power
    /// cycle, which reads it afresh.
    versions: HashMap<DeviceRoute, CenturionVersion>,
}

impl HeadsetReadouts {
    /// Refill the battery and hardware version of every standalone headset
    /// whose driver reads each, and clear `online` for one the bridge
    /// reports gone. A failed battery read leaves the field absent — never a
    /// stale value — so the next pass simply carries the next reading.
    pub(super) async fn poll(
        &mut self,
        hardware: &HardwareContext,
        devices: &mut [StandaloneDevice],
    ) {
        for device in devices.iter_mut() {
            let Some(capabilities) = device.headset_capabilities else {
                continue;
            };
            let route = device.route();
            let read_version = !self.versions.contains_key(&route);
            let readouts = read_headset(hardware, &route, capabilities, read_version).await;
            self.apply(device, readouts);
        }
        self.forget_departed(devices);
    }

    /// Fold one headset's readouts into its snapshot entry and the version
    /// cache. An entry that is already offline takes no reading: whatever
    /// was read describes no connection it has.
    fn apply(&mut self, device: &mut StandaloneDevice, readouts: Readouts) {
        let route = device.route();
        if !device.online {
            device.disconnect();
            self.versions.remove(&route);
            return;
        }
        let mut outcome = ReadoutOutcome::NoReadings;
        if let Some(result) = readouts.battery {
            outcome = outcome.record(&result);
            match result {
                Ok(battery) => device.battery = Some(battery),
                Err(error) => debug!(
                    %route,
                    ?error,
                    "Centurion battery read failed — this pass carries no reading"
                ),
            }
        }
        if let Some(result) = readouts.version {
            outcome = outcome.record(&result);
            match result {
                Ok(version) => {
                    self.versions.insert(route.clone(), version);
                }
                Err(error) => debug!(
                    %route,
                    ?error,
                    "Centurion version read failed — this pass carries no reading"
                ),
            }
        }
        if outcome == ReadoutOutcome::AllOffline {
            device.disconnect();
            self.versions.remove(&route);
            return;
        }
        device.hardware_version = self.versions.get(&route).cloned();
    }

    /// Forget the version of every headset that left the snapshot or is
    /// offline in it.
    fn forget_departed(&mut self, devices: &[StandaloneDevice]) {
        self.versions.retain(|route, _| {
            devices
                .iter()
                .any(|device| device.online && device.route() == *route)
        });
    }
}

/// What one pass read from a headset; `None` where it attempted no read.
#[derive(Default)]
struct Readouts {
    battery: Option<Result<BatteryInfo, WriteError>>,
    version: Option<Result<CenturionVersion, WriteError>>,
}

/// Run the readouts `capabilities` ask for, the version only when
/// `read_version` says none is known for this connection.
async fn read_headset(
    hardware: &HardwareContext,
    route: &DeviceRoute,
    capabilities: HeadsetCapabilities,
    read_version: bool,
) -> Readouts {
    let battery = if capabilities.battery {
        within_budget(route, "battery", hardware.read_centurion_battery(route)).await
    } else {
        None
    };
    // The bridge already said the headset is gone; a second read would only
    // wait out the same answer.
    let gone = matches!(battery, Some(Err(WriteError::DeviceOffline)));
    let version = if capabilities.hardware_version && read_version && !gone {
        within_budget(route, "version", hardware.read_centurion_version(route)).await
    } else {
        None
    };
    Readouts { battery, version }
}

/// One readout bounded by [`READOUT_BUDGET`], or `None` — no reading, and no
/// evidence either way — when it runs over.
async fn within_budget<T>(
    route: &DeviceRoute,
    readout: &'static str,
    read: impl Future<Output = Result<T, WriteError>>,
) -> Option<Result<T, WriteError>> {
    let result = tokio::time::timeout(READOUT_BUDGET, read).await.ok();
    if result.is_none() {
        debug!(
            %route,
            readout,
            "Centurion readout ran past its budget — this pass carries no reading of it"
        );
    }
    result
}

/// What one pass's standalone-headset readouts, taken together, say about
/// whether the headset is still there.
///
/// Only unanimous [`WriteError::DeviceOffline`] across every attempted
/// readout means the headset went offline. A reading proves it answered,
/// and a single ambiguous failure (a timeout the bridge itself could not
/// confirm, a malformed frame) does not prove it gone — either settles the
/// pass as [`Self::Inconclusive`] for good.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadoutOutcome {
    /// No readout was attempted: no evidence either way.
    NoReadings,
    /// Every readout attempted so far reported the headset offline.
    AllOffline,
    /// At least one readout did something other than report offline.
    Inconclusive,
}

impl ReadoutOutcome {
    /// The outcome once `result` is recorded too. Record every
    /// capability-gated read attempted this pass, whether or not its value is
    /// kept.
    #[must_use]
    fn record<T>(self, result: &Result<T, WriteError>) -> Self {
        let offline = matches!(result, Err(WriteError::DeviceOffline));
        match (self, offline) {
            (Self::NoReadings | Self::AllOffline, true) => Self::AllOffline,
            (Self::Inconclusive, _) | (_, false) => Self::Inconclusive,
        }
    }
}

#[cfg(test)]
mod tests {
    use openlogi_core::device::{
        BatteryInfo, BatteryLevel, BatteryStatus, CenturionVersion, DeviceKind,
        HeadsetCapabilities, RawDeviceAddress, StandaloneDevice,
    };
    use openlogi_core::hid::WriteError;

    use super::{HeadsetReadouts, READOUT_BUDGET, ReadoutOutcome, Readouts, within_budget};

    fn headset(identity: &str) -> StandaloneDevice {
        StandaloneDevice {
            address: RawDeviceAddress {
                vendor_id: 0x046d,
                product_id: 0x0b45,
                usage_page: 0xffa0,
                usage_id: 0x0001,
                identity: identity.to_string(),
            },
            display_name: "G PRO X3 LIGHTSPEED Gaming Headset".to_string(),
            manufacturer: Some("Logitech".to_string()),
            serial_number: None,
            unit_id: [0; 4],
            kind: DeviceKind::Headset,
            online: true,
            capabilities: None,
            light_capabilities: None,
            headset_capabilities: Some(HeadsetCapabilities {
                battery: true,
                hardware_version: true,
                ..HeadsetCapabilities::default()
            }),
            battery: None,
            mic_mute_status: None,
            hardware_version: None,
            driver_id: "logitech-gaming-headset".to_string(),
            registry_model_id: Some("0b45".to_string()),
        }
    }

    fn battery() -> BatteryInfo {
        BatteryInfo {
            percentage: Some(80),
            level: BatteryLevel::Good,
            status: BatteryStatus::Discharging,
        }
    }

    fn version() -> CenturionVersion {
        CenturionVersion(vec![0x01, 0x02])
    }

    /// Each pass classifies the headset from scratch, so its entry arrives
    /// with no version; one read serves every later pass of the connection.
    #[test]
    fn a_version_read_once_rides_every_later_pass() {
        let mut readouts = HeadsetReadouts::default();
        let mut first = headset("cached");
        readouts.apply(
            &mut first,
            Readouts {
                battery: Some(Ok(battery())),
                version: Some(Ok(version())),
            },
        );
        assert_eq!(first.hardware_version, Some(version()));

        let mut next = headset("cached");
        readouts.apply(
            &mut next,
            Readouts {
                battery: Some(Ok(battery())),
                version: None,
            },
        );
        assert_eq!(next.hardware_version, Some(version()));
        assert!(next.online);
    }

    #[test]
    fn a_headset_the_bridge_reports_gone_goes_offline_and_drops_its_version() {
        let mut readouts = HeadsetReadouts::default();
        let mut first = headset("asleep");
        readouts.apply(
            &mut first,
            Readouts {
                battery: Some(Ok(battery())),
                version: Some(Ok(version())),
            },
        );

        let mut asleep = headset("asleep");
        readouts.apply(
            &mut asleep,
            Readouts {
                battery: Some(Err(WriteError::DeviceOffline)),
                version: None,
            },
        );
        assert!(!asleep.online);
        assert_eq!(asleep.battery, None);
        assert_eq!(asleep.hardware_version, None);
        assert!(
            readouts.versions.is_empty(),
            "the next connection reads it again"
        );
    }

    /// A pass that ran past its budget, or one whose only failure is
    /// ambiguous, proves nothing: the headset stays online and keeps the
    /// version its connection reported.
    #[test]
    fn an_inconclusive_pass_keeps_the_headset_online_with_its_version() {
        let mut readouts = HeadsetReadouts::default();
        let mut first = headset("slow");
        readouts.apply(
            &mut first,
            Readouts {
                battery: Some(Ok(battery())),
                version: Some(Ok(version())),
            },
        );

        let mut timed_out = headset("slow");
        readouts.apply(&mut timed_out, Readouts::default());
        assert!(timed_out.online);
        assert_eq!(timed_out.hardware_version, Some(version()));

        let mut ambiguous = headset("slow");
        readouts.apply(
            &mut ambiguous,
            Readouts {
                battery: Some(Err(WriteError::Hid("dropped".into()))),
                version: None,
            },
        );
        assert!(ambiguous.online);
        assert_eq!(ambiguous.battery, None);
        assert_eq!(ambiguous.hardware_version, Some(version()));
    }

    #[test]
    fn a_headset_that_left_the_snapshot_forgets_its_version() {
        let mut readouts = HeadsetReadouts::default();
        let mut gone = headset("unplugged");
        readouts.apply(
            &mut gone,
            Readouts {
                battery: Some(Ok(battery())),
                version: Some(Ok(version())),
            },
        );

        readouts.forget_departed(&[headset("other")]);
        assert!(readouts.versions.is_empty());
    }

    /// Every state against both kinds of result: offline reports keep a
    /// pass offline only while nothing else has happened, and anything else
    /// settles it as inconclusive for good.
    #[test]
    fn the_readout_outcome_transition_table() {
        use ReadoutOutcome::{AllOffline, Inconclusive, NoReadings};
        let offline = Err::<u8, _>(WriteError::DeviceOffline);
        let reading = Ok::<_, WriteError>(100u8);
        let ambiguous = Err::<u8, _>(WriteError::Hid("dropped".into()));
        for (from, result, to) in [
            (NoReadings, &offline, AllOffline),
            (NoReadings, &reading, Inconclusive),
            (NoReadings, &ambiguous, Inconclusive),
            (AllOffline, &offline, AllOffline),
            (AllOffline, &reading, Inconclusive),
            (AllOffline, &ambiguous, Inconclusive),
            (Inconclusive, &offline, Inconclusive),
            (Inconclusive, &reading, Inconclusive),
            (Inconclusive, &ambiguous, Inconclusive),
        ] {
            assert_eq!(from.record(result), to, "{from:?} + {result:?}");
        }
    }

    /// A dongle the raw-node ledger replays as missing arrives offline. Its
    /// last connection's readings must not ride along, and a reading taken
    /// anyway cannot bring it back online.
    #[test]
    fn an_offline_entry_takes_no_reading_and_stays_offline() {
        let mut readouts = HeadsetReadouts::default();
        let mut first = headset("detached");
        readouts.apply(
            &mut first,
            Readouts {
                battery: Some(Ok(battery())),
                version: Some(Ok(version())),
            },
        );

        let mut replayed = first.clone();
        replayed.disconnect();
        assert_eq!(
            (
                replayed.battery.as_ref(),
                replayed.hardware_version.as_ref()
            ),
            (None, None),
            "a disconnect clears the readings with `online`"
        );
        readouts.apply(
            &mut replayed,
            Readouts {
                battery: Some(Ok(battery())),
                version: Some(Ok(version())),
            },
        );
        assert!(!replayed.online, "a reading does not revive it");
        assert_eq!(replayed.battery, None);
        assert_eq!(replayed.hardware_version, None);
        assert!(
            readouts.versions.is_empty(),
            "the next connection reads it again"
        );
    }

    /// A readout that runs over its budget yields no reading, while one that
    /// finishes inside it keeps its result: the budget is per readout, so a
    /// slow version read cannot take an already-finished battery reading
    /// down with it.
    #[tokio::test(start_paused = true)]
    async fn only_the_readout_that_runs_over_loses_its_reading() {
        let route = headset("serial:budget").route();
        let finished = within_budget(&route, "battery", async { Ok::<_, WriteError>(7_u8) }).await;
        let stuck = within_budget(&route, "version", async {
            tokio::time::sleep(READOUT_BUDGET * 2).await;
            Ok::<_, WriteError>(9_u8)
        })
        .await;

        assert!(
            matches!(finished, Some(Ok(7))),
            "the finished reading stands"
        );
        assert!(stuck.is_none(), "the overrun carries no reading");
    }
}
