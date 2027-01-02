use std::sync::{Mutex, PoisonError};

use hidpp::feature::extended_dpi::{Lod, SensorCapabilities};
use openlogi_core::device::UnitId;

use super::*;
use crate::channel::scripted::{
    ScriptedFeature, ScriptedRawHidChannel, feature_error, feature_reply, scripted_channel,
};
use crate::write::HidppFeatureErrorKind;

// Allow for the entire queue of DPI tests, including silent sensor probes.
const CACHE_SLOT_TIMEOUT: Duration = Duration::from_secs(15);

async fn wait_for_cache_slot() -> Result<tokio::sync::MutexGuard<'static, ()>, Elapsed> {
    // Parallel scripted mice can evict each other from the process-wide DPI cache
    // between writes, changing the packet counts observed by cache tests.
    static CACHE_SLOT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    tokio::time::timeout(CACHE_SLOT_TIMEOUT, CACHE_SLOT.lock()).await
}

async fn cache_slot() -> tokio::sync::MutexGuard<'static, ()> {
    wait_for_cache_slot()
        .await
        .expect("timed out waiting for the shared DPI test cache slot")
}

#[tokio::test]
async fn cache_slot_wait_times_out() {
    let _held = cache_slot().await;
    tokio::time::pause();
    let started = Instant::now();
    // The outer deadline also bounds this test if the inner timeout is removed.
    tokio::time::timeout(
        CACHE_SLOT_TIMEOUT + Duration::from_secs(1),
        wait_for_cache_slot(),
    )
    .await
    .expect("the DPI cache slot wait did not enforce its own deadline")
    .expect_err("a second waiter acquired the held DPI cache slot");
    assert!(
        started.elapsed() >= CACHE_SLOT_TIMEOUT,
        "the waiter gave up early"
    );
}

const ADJUSTABLE_INDEX: u8 = 0x04;
const GET_DPI_LIST: u8 = 1;
const GET_DPI: u8 = 2;
const SET_DPI: u8 = 3;

const EXTENDED_INDEX: u8 = 0x05;
const GET_SENSOR_COUNT: u8 = 0;
const GET_CAPABILITIES: u8 = 1;
const GET_RANGES: u8 = 2;
const GET_PARAMETERS: u8 = 5;
const SET_PARAMETERS: u8 = 6;

const INVALID_ARGUMENT: u8 = 0x02;
const BUSY: u8 = 0x08;

trait Sensor: Send + 'static {
    const FEATURE_ID: u16;
    const INDEX: u8;

    fn version(&self) -> u8 {
        0
    }

    fn rejects(&self, _request: &[u8]) -> Option<u8> {
        None
    }

    fn respond(&mut self, request: &[u8]) -> Option<[u8; 16]>;
}

#[derive(Clone, Copy)]
struct AdjustableSensor {
    /// The default DPI field exists from version 1.
    version: u8,
    current: u16,
    /// `0` reports no default.
    default: u16,
    /// When set, every write is acknowledged but the sensor keeps this value.
    stuck_at: Option<u16>,
}

impl Sensor for AdjustableSensor {
    const FEATURE_ID: u16 = 0x2201;
    const INDEX: u8 = ADJUSTABLE_INDEX;

    fn version(&self) -> u8 {
        self.version
    }

    fn respond(&mut self, request: &[u8]) -> Option<[u8; 16]> {
        let mut payload = [0u8; 16];
        payload[0] = request[4];
        match request[3] >> 4 {
            GET_SENSOR_COUNT => payload[0] = 1,
            GET_DPI_LIST => payload[1..7].copy_from_slice(&[0x03, 0x20, 0x06, 0x40, 0x00, 0x00]),
            GET_DPI => {
                payload[1..3].copy_from_slice(&self.current.to_be_bytes());
                payload[3..5].copy_from_slice(&self.default.to_be_bytes());
            }
            SET_DPI => {
                self.current = self
                    .stuck_at
                    .unwrap_or_else(|| u16::from_be_bytes([request[5], request[6]]));
                payload[..3].copy_from_slice(&request[4..7]);
            }
            _ => return None,
        }
        Some(payload)
    }
}

/// The G602 (wpid `402c`) answers `getSensorDpiList` with `InvalidArgument`.
#[derive(Clone, Copy)]
struct RejectingSensor {
    sensor: AdjustableSensor,
    function: u8,
    error: u8,
}

impl Sensor for RejectingSensor {
    const FEATURE_ID: u16 = AdjustableSensor::FEATURE_ID;
    const INDEX: u8 = AdjustableSensor::INDEX;

    fn version(&self) -> u8 {
        self.sensor.version()
    }

    fn rejects(&self, request: &[u8]) -> Option<u8> {
        (request[3] >> 4 == self.function).then_some(self.error)
    }

    fn respond(&mut self, request: &[u8]) -> Option<[u8; 16]> {
        self.sensor.respond(request)
    }
}

/// The parameters read always reports a non-zero `dpiY` and a real lift-off
/// distance, whatever the capability bits say, so a write that carries Y or
/// LOD only because a read returned them is visible on the wire.
#[derive(Clone, Copy)]
struct ExtendedSensor {
    capabilities: SensorCapabilities,
    capability_echo: u8,
    dpi_x: u16,
    dpi_y: u16,
    lod: u8,
}

impl ExtendedSensor {
    fn new(capabilities: SensorCapabilities) -> Self {
        Self {
            capabilities,
            capability_echo: SENSOR,
            dpi_x: 800,
            dpi_y: 800,
            lod: u8::from(Lod::Medium),
        }
    }
}

impl Sensor for ExtendedSensor {
    const FEATURE_ID: u16 = 0x2202;
    const INDEX: u8 = EXTENDED_INDEX;

    fn respond(&mut self, request: &[u8]) -> Option<[u8; 16]> {
        let mut payload = [0u8; 16];
        match request[3] >> 4 {
            GET_SENSOR_COUNT => payload[0] = 1,
            GET_CAPABILITIES => {
                payload[0] = self.capability_echo;
                payload[2] = self.capabilities.bits();
            }
            GET_RANGES => {
                payload[..3].copy_from_slice(&request[4..7]);
                payload[3..11].copy_from_slice(&[0x01, 0x90, 0xe1, 0x90, 0x06, 0x40, 0x00, 0x00]);
            }
            GET_PARAMETERS => {
                payload[0] = request[4];
                payload[1..3].copy_from_slice(&self.dpi_x.to_be_bytes());
                payload[3..5].copy_from_slice(&800u16.to_be_bytes());
                payload[5..7].copy_from_slice(&self.dpi_y.to_be_bytes());
                payload[7..9].copy_from_slice(&800u16.to_be_bytes());
                payload[9] = self.lod;
            }
            SET_PARAMETERS => {
                self.dpi_x = u16::from_be_bytes([request[5], request[6]]);
                self.dpi_y = u16::from_be_bytes([request[7], request[8]]);
                self.lod = request[9];
                payload[..6].copy_from_slice(&request[4..10]);
            }
            _ => return None,
        }
        Some(payload)
    }
}

fn respond<S: Sensor>(sensor: &mut S, request: &[u8]) -> Option<Vec<u8>> {
    let feature = Some(ScriptedFeature {
        id: S::FEATURE_ID,
        index: S::INDEX,
        version: sensor.version(),
    });
    feature_reply(request, feature, || {
        if request[2] != S::INDEX {
            return None;
        }
        if let Some(error) = sensor.rejects(request) {
            return Some(feature_error(request, error));
        }
        let payload = sensor.respond(request)?;
        Some(crate::channel::scripted::long_reply(request, payload))
    })
}

struct Harness {
    shared: SharedChannel,
    written: Box<dyn Fn() -> Vec<Vec<u8>>>,
}

impl Harness {
    async fn new<S: Sensor>(sensor: S) -> Self {
        let sensor = Mutex::new(sensor);
        let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
            respond(
                &mut *sensor.lock().unwrap_or_else(PoisonError::into_inner),
                request,
            )
        });
        let shared = SharedChannel::new(
            scripted_channel(raw).await,
            DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: 0xb034,
            },
        );
        Self {
            shared,
            written: Box::new(move || handle.written_reports()),
        }
    }

    fn requests_to(&self, index: u8, function: u8) -> Vec<Vec<u8>> {
        (self.written)()
            .into_iter()
            .filter(|report| report[2] == index && report[3] >> 4 == function)
            .collect()
    }

    fn dpi_writes(&self) -> Vec<u16> {
        self.requests_to(ADJUSTABLE_INDEX, SET_DPI)
            .iter()
            .map(|report| u16::from_be_bytes([report[5], report[6]]))
            .collect()
    }

    /// `(dpiX, dpiY, lod)`.
    fn parameter_writes(&self) -> Vec<(u16, u16, u8)> {
        self.requests_to(EXTENDED_INDEX, SET_PARAMETERS)
            .iter()
            .map(|report| {
                (
                    u16::from_be_bytes([report[5], report[6]]),
                    u16::from_be_bytes([report[7], report[8]]),
                    report[9],
                )
            })
            .collect()
    }
}

#[tokio::test]
async fn extended_writes_carry_y_and_lod_only_when_the_sensor_advertises_them()
-> Result<(), WriteError> {
    let _slot = cache_slot().await;
    let medium = u8::from(Lod::Medium);
    let not_supported = u8::from(Lod::NotSupported);
    let cases = [
        (SensorCapabilities::empty(), 0, not_supported),
        (SensorCapabilities::DPI_Y, 1200, not_supported),
        (SensorCapabilities::LOD, 0, medium),
        (
            SensorCapabilities::DPI_Y | SensorCapabilities::LOD,
            1200,
            medium,
        ),
    ];
    for (capabilities, dpi_y, lod) in cases {
        let harness = Harness::new(ExtendedSensor::new(capabilities)).await;

        set_dpi_on(&harness.shared, Dpi::new(1200)).await?;

        assert_eq!(
            harness.parameter_writes(),
            [(1200, dpi_y, lod)],
            "{capabilities:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_capability_reply_for_another_sensor_blocks_the_write() {
    let _slot = cache_slot().await;
    let mut sensor = ExtendedSensor::new(SensorCapabilities::DPI_Y | SensorCapabilities::LOD);
    sensor.capability_echo = 1;
    let harness = Harness::new(sensor).await;

    let result = set_dpi_on(&harness.shared, Dpi::new(1200)).await;

    assert_eq!(
        result,
        Err(WriteError::UnsupportedResponse {
            operation: HidppOperation::WriteDpi,
            feature_hex: 0x2202,
        })
    );
    assert!(harness.parameter_writes().is_empty());
}

#[tokio::test]
async fn a_dpi_outside_the_reported_list_is_rejected_before_any_write() {
    let _slot = cache_slot().await;
    let unsupported = Err(WriteError::DpiUnsupported {
        requested: Dpi::new(1000),
    });

    let adjustable = Harness::new(AdjustableSensor {
        version: 1,
        current: 800,
        default: 800,
        stuck_at: None,
    })
    .await;
    assert_eq!(
        set_dpi_on(&adjustable.shared, Dpi::new(1000)).await,
        unsupported
    );
    assert!(adjustable.dpi_writes().is_empty());

    let extended = Harness::new(ExtendedSensor::new(SensorCapabilities::LOD)).await;
    assert_eq!(
        set_dpi_on(&extended.shared, Dpi::new(1000)).await,
        unsupported
    );
    assert!(extended.parameter_writes().is_empty());
}

#[tokio::test]
async fn a_dpi_the_device_keeps_after_one_retry_is_reported_as_not_applied() {
    let _slot = cache_slot().await;
    let harness = Harness::new(AdjustableSensor {
        version: 1,
        current: 800,
        default: 800,
        stuck_at: Some(800),
    })
    .await;

    let result = set_dpi_on(&harness.shared, Dpi::new(1600)).await;

    assert_eq!(
        result,
        Err(WriteError::DpiNotApplied {
            requested: Dpi::new(1600),
            actual: Dpi::new(800),
        })
    );
    assert_eq!(harness.dpi_writes(), [1600, 1600]);
}

#[tokio::test]
async fn a_supported_dpi_the_device_applies_is_written_once() -> Result<(), WriteError> {
    let _slot = cache_slot().await;
    let harness = Harness::new(AdjustableSensor {
        version: 1,
        current: 800,
        default: 800,
        stuck_at: None,
    })
    .await;

    set_dpi_on(&harness.shared, Dpi::new(1600)).await?;

    assert_eq!(harness.dpi_writes(), [1600]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_repeated_write_does_not_inherit_the_interrupted_probe() {
    let budget = Duration::from_secs(5);
    let probe = DpiProbe::default();
    let interrupted = probe.within_write_budget(budget, async {
        probe.time.send_replace(Duration::from_secs(3));
        std::future::pending::<()>().await;
    });
    tokio::time::timeout(Duration::from_millis(1), interrupted)
        .await
        .expect_err("the first run was interrupted");

    let started = Instant::now();
    probe
        .within_write_budget(budget, std::future::pending::<()>())
        .await
        .expect_err("the second run has no answer");
    assert_eq!(started.elapsed(), budget);
    assert_eq!(probe.exclude_from(started), started);
}

#[tokio::test]
async fn dpi_change_tracking_returns_the_complete_outcome() -> Result<(), WriteError> {
    let _slot = cache_slot().await;
    let sensor = AdjustableSensor {
        version: 1,
        current: 800,
        default: 800,
        stuck_at: None,
    };
    let target = DpiTarget::Value(Dpi::new(1600));
    let harness = Harness::new(sensor).await;
    let changed = set_dpi_target_tracking_change_on(
        &harness.shared,
        target,
        DpiChangeSource::Probe(&DpiProbe::default()),
    )
    .await?;
    assert_eq!(
        changed,
        DpiWriteOutcome {
            written: Some(Dpi::new(1600)),
            changed: Some(Dpi::new(1600)),
        }
    );
    let unchanged = set_dpi_target_tracking_change_on(
        &harness.shared,
        target,
        DpiChangeSource::Probe(&DpiProbe::default()),
    )
    .await?;
    assert_eq!(
        unchanged,
        DpiWriteOutcome {
            written: Some(Dpi::new(1600)),
            changed: None,
        }
    );
    assert_eq!(harness.requests_to(ADJUSTABLE_INDEX, GET_DPI).len(), 4);

    let quiet = Harness::new(sensor).await;
    set_dpi_target_on(&quiet.shared, target).await?;
    assert_eq!(quiet.requests_to(ADJUSTABLE_INDEX, GET_DPI).len(), 1);

    let known = Harness::new(sensor).await;
    let reading = get_dpi_info_on(&known.shared).await?.current;
    let outcome =
        set_dpi_target_tracking_change_on(&known.shared, target, DpiChangeSource::Known(reading))
            .await?;
    assert_eq!(
        outcome,
        DpiWriteOutcome {
            written: Some(Dpi::new(1600)),
            changed: Some(Dpi::new(1600)),
        }
    );
    assert_eq!(known.requests_to(ADJUSTABLE_INDEX, GET_DPI).len(), 2);
    Ok(())
}

#[tokio::test]
async fn dpi_change_tracking_reuses_the_extended_sensors_parameter_read() -> Result<(), WriteError>
{
    let _slot = cache_slot().await;
    let harness = Harness::new(ExtendedSensor::new(SensorCapabilities::LOD)).await;
    let target = DpiTarget::Value(Dpi::new(1200));
    let changed = set_dpi_target_tracking_change_on(
        &harness.shared,
        target,
        DpiChangeSource::Probe(&DpiProbe::default()),
    )
    .await?;
    assert_eq!(
        changed,
        DpiWriteOutcome {
            written: Some(Dpi::new(1200)),
            changed: Some(Dpi::new(1200)),
        }
    );
    assert_eq!(harness.requests_to(EXTENDED_INDEX, GET_PARAMETERS).len(), 2);

    // A cached descriptor skips discovery, but the previous DPI must stay live.
    let before = (harness.written)().len();
    let next = set_dpi_target_tracking_change_on(
        &harness.shared,
        DpiTarget::Value(Dpi::new(800)),
        DpiChangeSource::Probe(&DpiProbe::default()),
    )
    .await?;
    assert_eq!(next.changed, Some(Dpi::new(800)));
    assert_eq!((harness.written)().len() - before, 3);
    Ok(())
}

#[tokio::test]
async fn a_repeated_tracked_write_reports_its_change_once() -> Result<(), WriteError> {
    let _slot = cache_slot().await;
    let adjustable = Harness::new(AdjustableSensor {
        version: 1,
        current: 800,
        default: 800,
        stuck_at: None,
    })
    .await;
    let extended = Harness::new(ExtendedSensor::new(SensorCapabilities::LOD)).await;
    for (harness, dpi) in [(adjustable, 1600), (extended, 1200)] {
        let dpi = Dpi::new(dpi);
        let probe = DpiProbe::default();
        let mut changes = Vec::new();
        for _ in 0..2 {
            let outcome = set_dpi_target_tracking_change_on(
                &harness.shared,
                DpiTarget::Value(dpi),
                DpiChangeSource::Probe(&probe),
            )
            .await?;
            changes.push(outcome.changed);
        }
        assert_eq!(changes, [Some(dpi), None]);
    }
    Ok(())
}

#[tokio::test]
async fn a_repeated_tracked_write_on_another_channel_reads_the_dpi_again() -> Result<(), WriteError>
{
    let _slot = cache_slot().await;
    let probe = DpiProbe::default();
    for _ in 0..2 {
        let harness = Harness::new(AdjustableSensor {
            version: 1,
            current: 800,
            default: 800,
            stuck_at: None,
        })
        .await;
        let outcome = set_dpi_target_tracking_change_on(
            &harness.shared,
            DpiTarget::Value(Dpi::new(1600)),
            DpiChangeSource::Probe(&probe),
        )
        .await?;
        assert_eq!(outcome.changed, Some(Dpi::new(1600)));
    }
    Ok(())
}

#[tokio::test]
async fn dpi_change_tracking_requires_both_readings() -> Result<(), WriteError> {
    let _slot = cache_slot().await;
    let harness = Harness::new(RejectingSensor {
        sensor: AdjustableSensor {
            version: 1,
            current: 800,
            default: 800,
            stuck_at: None,
        },
        function: GET_DPI,
        error: BUSY,
    })
    .await;
    let target = DpiTarget::Value(Dpi::new(1600));
    let probe = DpiProbe::default();
    for source in [
        DpiChangeSource::Probe(&probe),
        DpiChangeSource::Known(Dpi::new(800)),
    ] {
        assert_eq!(
            set_dpi_target_tracking_change_on(&harness.shared, target, source).await?,
            DpiWriteOutcome {
                written: Some(Dpi::new(1600)),
                changed: None,
            },
        );
    }
    assert_eq!(harness.dpi_writes(), [1600, 1600]);
    Ok(())
}

#[tokio::test]
async fn the_lowest_target_writes_the_smallest_listed_dpi() -> Result<(), WriteError> {
    let _slot = cache_slot().await;
    let adjustable = Harness::new(AdjustableSensor {
        version: 1,
        current: 1600,
        default: 1600,
        stuck_at: None,
    })
    .await;
    assert_eq!(
        set_dpi_target_on(&adjustable.shared, DpiTarget::Lowest).await?,
        Some(Dpi::new(800))
    );
    assert_eq!(adjustable.dpi_writes(), [800]);

    let extended = Harness::new(ExtendedSensor::new(SensorCapabilities::empty())).await;
    assert_eq!(
        set_dpi_target_on(&extended.shared, DpiTarget::Lowest).await?,
        Some(Dpi::new(400))
    );
    assert_eq!(
        extended.parameter_writes(),
        [(400, 0, u8::from(Lod::NotSupported))]
    );
    Ok(())
}

#[tokio::test]
async fn the_default_target_writes_the_reported_default() -> Result<(), WriteError> {
    let _slot = cache_slot().await;
    let adjustable = Harness::new(AdjustableSensor {
        version: 1,
        current: 800,
        default: 1600,
        stuck_at: None,
    })
    .await;
    assert_eq!(
        set_dpi_target_on(&adjustable.shared, DpiTarget::Default).await?,
        Some(Dpi::new(1600))
    );
    assert_eq!(adjustable.dpi_writes(), [1600]);

    // The scripted 0x2202 sensor reports 800 as its default.
    let mut sensor = ExtendedSensor::new(SensorCapabilities::empty());
    sensor.dpi_x = 1600;
    let extended = Harness::new(sensor).await;
    assert_eq!(
        set_dpi_target_on(&extended.shared, DpiTarget::Default).await?,
        Some(Dpi::new(800))
    );
    assert_eq!(
        extended.parameter_writes(),
        [(800, 0, u8::from(Lod::NotSupported))]
    );
    Ok(())
}

#[tokio::test]
async fn an_unlisted_default_writes_the_nearest_listed_dpi() -> Result<(), WriteError> {
    let _slot = cache_slot().await;
    let harness = Harness::new(AdjustableSensor {
        version: 1,
        current: 800,
        default: 1500,
        stuck_at: None,
    })
    .await;

    assert_eq!(
        set_dpi_target_on(&harness.shared, DpiTarget::Default).await?,
        Some(Dpi::new(1600))
    );
    assert_eq!(harness.dpi_writes(), [1600]);
    Ok(())
}

#[tokio::test]
async fn the_default_target_writes_nothing_without_a_reported_default() -> Result<(), WriteError> {
    let _slot = cache_slot().await;
    let harness = Harness::new(AdjustableSensor {
        version: 1,
        current: 800,
        default: 0,
        stuck_at: None,
    })
    .await;

    assert_eq!(
        set_dpi_target_on(&harness.shared, DpiTarget::Default).await?,
        None
    );
    assert!(harness.dpi_writes().is_empty());
    Ok(())
}

#[tokio::test]
async fn the_default_target_takes_the_feature_version_from_the_feature_table()
-> Result<(), WriteError> {
    let _slot = cache_slot().await;
    // Every sensor puts 1600 in the default-DPI bytes. Only the version its
    // feature lookup reports decides whether those bytes are a default.
    for (version, written) in [(0, None), (1, Some(1600)), (2, Some(1600))] {
        let harness = Harness::new(AdjustableSensor {
            version,
            current: 800,
            default: 1600,
            stuck_at: None,
        })
        .await;

        assert_eq!(
            set_dpi_target_on(&harness.shared, DpiTarget::Default).await?,
            written.map(Dpi::new),
            "version {version}"
        );
        assert_eq!(
            harness.dpi_writes(),
            Vec::from_iter(written),
            "version {version}"
        );
    }
    Ok(())
}

const LISTING_SENSOR: AdjustableSensor = AdjustableSensor {
    version: 1,
    current: 800,
    default: 800,
    stuck_at: None,
};

#[tokio::test]
async fn a_dpi_read_the_device_rejects_as_an_invalid_argument_is_unsupported() {
    let _slot = cache_slot().await;
    for function in [GET_SENSOR_COUNT, GET_DPI, GET_DPI_LIST] {
        let harness = Harness::new(RejectingSensor {
            sensor: LISTING_SENSOR,
            function,
            error: INVALID_ARGUMENT,
        })
        .await;
        assert_eq!(
            get_dpi_info_on(&harness.shared).await,
            Err(WriteError::FeatureUnsupported {
                feature_hex: 0x2201
            }),
            "function {function}"
        );
    }
}

#[tokio::test]
async fn a_busy_dpi_list_read_stays_transient() {
    let _slot = cache_slot().await;
    let harness = Harness::new(RejectingSensor {
        sensor: LISTING_SENSOR,
        function: GET_DPI_LIST,
        error: BUSY,
    })
    .await;
    assert_eq!(
        get_dpi_info_on(&harness.shared).await,
        Err(WriteError::HidppFeature {
            operation: HidppOperation::ReadDpiCapabilities,
            feature_hex: 0x2201,
            kind: HidppFeatureErrorKind::Busy,
        })
    );
}

#[tokio::test]
async fn repeated_adjustable_dpi_writes_and_reads_reuse_cached_feature_and_capabilities()
-> Result<(), WriteError> {
    let _slot = cache_slot().await;
    let harness = Harness::new(AdjustableSensor {
        version: 1,
        current: 800,
        default: 1600,
        stuck_at: None,
    })
    .await;

    // First write opens the device, resolves 0x2201, reads supported DPI,
    // writes, and reads back (5 reports).
    set_dpi_on(&harness.shared, Dpi::new(1600)).await?;
    let after_first_write = (harness.written)().len();
    assert_eq!(after_first_write, 5);

    // Second write reuses cached feature + supported list: only write + readback (2 reports).
    set_dpi_on(&harness.shared, Dpi::new(800)).await?;
    let after_second_write = (harness.written)().len();
    assert_eq!(
        after_second_write - after_first_write,
        2,
        "cached 0x2201 write should skip ping, getFeature, and getSensorDpiList"
    );

    let info = get_dpi_info_on(&harness.shared).await?;
    assert_eq!(info.current, Dpi::new(800));
    assert_eq!(
        (harness.written)().len() - after_second_write,
        1,
        "cached 0x2201 get_dpi_info should send only getSensorDpi"
    );

    let before_invalid = (harness.written)().len();
    assert_eq!(
        set_dpi_on(&harness.shared, Dpi::new(1000)).await,
        Err(WriteError::DpiUnsupported {
            requested: Dpi::new(1000)
        })
    );
    assert_eq!(
        (harness.written)().len(),
        before_invalid,
        "unsupported DPI should be rejected without sending a report"
    );
    Ok(())
}

#[tokio::test]
async fn repeated_extended_dpi_writes_cache_feature_ranges_and_sensor_capabilities()
-> Result<(), WriteError> {
    let _slot = cache_slot().await;
    let harness = Harness::new(ExtendedSensor::new(
        SensorCapabilities::DPI_Y | SensorCapabilities::LOD,
    ))
    .await;

    // First write pays discovery: ping + getFeature(0x2201) + getFeature(0x2202)
    // + getSensorDpiRanges + getSensorCapabilities + getSensorDpiParameters
    // + setSensorDpiParameters + getSensorDpiParameters readback (8 reports).
    set_dpi_on(&harness.shared, Dpi::new(1200)).await?;
    let after_first = (harness.written)().len();
    assert_eq!(after_first, 8);

    // Second write skips discovery and getSensorCapabilities: only read current
    // parameters + write + readback (3 reports).
    set_dpi_on(&harness.shared, Dpi::new(1600)).await?;
    assert_eq!(
        (harness.written)().len() - after_first,
        3,
        "cached 0x2202 write should skip ping, feature lookups, ranges, and sensor capabilities"
    );
    Ok(())
}

#[tokio::test]
async fn dpi_cache_rejects_replaced_slot_identity() -> Result<(), WriteError> {
    const INFO_INDEX: u8 = 0x02;
    const SLOT: u8 = 1;

    struct SlotMouse {
        unit_id: UnitId,
        supported: [u16; 2],
        current: u16,
    }

    let _slot = cache_slot().await;
    let mouse = Arc::new(Mutex::new(SlotMouse {
        unit_id: [0x11, 0x22, 0x33, 0x44].into(),
        supported: [800, 1600],
        current: 800,
    }));
    let responder_mouse = Arc::clone(&mouse);
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        if request.len() < 7 || !matches!(request[0], 0x10 | 0x11) || request[1] != SLOT {
            return None;
        }
        let mut mouse = responder_mouse
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut payload = [0u8; 16];
        match (request[2], request[3] >> 4) {
            (0x00, 0x01) => payload[0] = 4,
            (0x00, 0x00) => match u16::from_be_bytes([request[4], request[5]]) {
                0x0003 => payload[0] = INFO_INDEX,
                0x2201 => payload[0] = ADJUSTABLE_INDEX,
                _ => {}
            },
            (INFO_INDEX, 0x00) => {
                payload[0] = 1;
                payload[1..5].copy_from_slice(mouse.unit_id.as_bytes());
            }
            (ADJUSTABLE_INDEX, GET_SENSOR_COUNT) => payload[0] = 1,
            (ADJUSTABLE_INDEX, GET_DPI_LIST) => {
                payload[0] = request[4];
                payload[1..3].copy_from_slice(&mouse.supported[0].to_be_bytes());
                payload[3..5].copy_from_slice(&mouse.supported[1].to_be_bytes());
            }
            (ADJUSTABLE_INDEX, GET_DPI) => {
                payload[0] = request[4];
                payload[1..3].copy_from_slice(&mouse.current.to_be_bytes());
            }
            (ADJUSTABLE_INDEX, SET_DPI) => {
                mouse.current = u16::from_be_bytes([request[5], request[6]]);
                payload[..3].copy_from_slice(&request[4..7]);
            }
            _ => return None,
        }
        Some(crate::channel::scripted::long_reply(request, payload))
    });
    let shared = SharedChannel::new(
        scripted_channel(raw).await,
        DeviceRoute::Bolt {
            receiver_uid: "receiver-slot-identity".into(),
            slot: SLOT,
        },
    );

    // Warm the slot cache with mouse A (supports 800, 1600).
    set_dpi_on(&shared, Dpi::new(1600)).await?;
    let after_first = handle.written_reports().len();
    // Same mouse hits the verified cache: 0x0003 identity check + set + readback.
    set_dpi_on(&shared, Dpi::new(800)).await?;
    assert_eq!(
        handle.written_reports().len() - after_first,
        3,
        "same receiver mouse should reuse cached DPI metadata after 0x0003 unit-ID check"
    );

    // Swap in mouse B on the exact same receiver channel, slot, and 0x2201
    // feature index, but with a new unit ID and different supported DPI values.
    {
        let mut slot = mouse.lock().unwrap_or_else(PoisonError::into_inner);
        slot.unit_id = [0xAA, 0xBB, 0xCC, 0xDD].into();
        slot.supported = [1000, 2000];
        slot.current = 1000;
    }

    let info = get_dpi_info_on(&shared).await?;
    assert_eq!(info.current, Dpi::new(1000));
    assert_eq!(
        info.capabilities.values(),
        [Dpi::new(1000), Dpi::new(2000)],
        "replaced receiver mouse must not inherit the prior mouse's cached DPI list"
    );

    // Re-warm cache with mouse B, then swap back to mouse A and write a DPI
    // that mouse B does not support (1600): the cache must verify identity
    // before rejecting with DpiUnsupported.
    set_dpi_on(&shared, Dpi::new(2000)).await?;
    {
        let mut slot = mouse.lock().unwrap_or_else(PoisonError::into_inner);
        slot.unit_id = [0x11, 0x22, 0x33, 0x44].into();
        slot.supported = [800, 1600];
        slot.current = 800;
    }
    set_dpi_on(&shared, Dpi::new(1600)).await?;
    assert_eq!(
        mouse.lock().unwrap_or_else(PoisonError::into_inner).current,
        1600
    );
    Ok(())
}

/// Moves `0x2201` to another feature index, as another mouse in its slot would.
struct MovingSensor {
    active_index: u8,
    current: u16,
    /// What the other index answers to `GET_DPI`; 0 leaves it unanswered.
    stale_reading: u16,
}

const MOVED_INDEX: u8 = 0x09;

async fn moving_sensor() -> (Arc<Mutex<MovingSensor>>, SharedChannel) {
    const INVALID_FUNCTION_ID: u8 = 0x07;

    let state = Arc::new(Mutex::new(MovingSensor {
        active_index: ADJUSTABLE_INDEX,
        current: 800,
        stale_reading: 0,
    }));
    let responder_state = Arc::clone(&state);
    let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        if request.len() < 7 || !matches!(request[0], 0x10 | 0x11) {
            return None;
        }
        let mut state = responder_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut payload = [0u8; 16];
        match (request[2], request[3] >> 4) {
            (0x00, 0x01) => payload[0] = 4,
            (0x00, 0x00) => {
                if u16::from_be_bytes([request[4], request[5]]) == 0x2201 {
                    payload[0] = state.active_index;
                }
            }
            (index, _) if index == state.active_index => match request[3] >> 4 {
                GET_SENSOR_COUNT => payload[0] = 1,
                GET_DPI_LIST => {
                    payload[0] = request[4];
                    payload[1..7].copy_from_slice(&[0x03, 0x20, 0x06, 0x40, 0x00, 0x00]);
                }
                GET_DPI => {
                    payload[0] = request[4];
                    payload[1..3].copy_from_slice(&state.current.to_be_bytes());
                }
                SET_DPI => {
                    state.current = u16::from_be_bytes([request[5], request[6]]);
                    payload[..3].copy_from_slice(&request[4..7]);
                }
                _ => return None,
            },
            (_, GET_DPI) if state.stale_reading != 0 => {
                payload[0] = request[4];
                payload[1..3].copy_from_slice(&state.stale_reading.to_be_bytes());
            }
            (ADJUSTABLE_INDEX, _) | (MOVED_INDEX, SET_DPI) => {
                return Some(feature_error(request, INVALID_FUNCTION_ID));
            }
            _ => return None,
        }
        Some(crate::channel::scripted::long_reply(request, payload))
    });
    let shared = SharedChannel::new(
        scripted_channel(raw).await,
        DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb034,
        },
    );
    (state, shared)
}

#[tokio::test]
async fn cached_dpi_read_and_tracked_write_reopen_after_invalid_function() -> Result<(), WriteError>
{
    let _slot = cache_slot().await;
    let (state, shared) = moving_sensor().await;
    let first = get_dpi_info_on(&shared).await?;
    assert_eq!(first.current, Dpi::new(800));

    // Move 0x2201 to MOVED_INDEX and make the stale ADJUSTABLE_INDEX answer
    // InvalidFunctionId; the cached read must reopen instead of returning
    // permanent FeatureUnsupported.
    {
        let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
        state.active_index = MOVED_INDEX;
        state.current = 1600;
    }
    let reopened = get_dpi_info_on(&shared).await?;
    assert_eq!(reopened.current, Dpi::new(1600));
    assert_eq!(
        reopened.capabilities.values(),
        [Dpi::new(800), Dpi::new(1600)]
    );

    // Move back. The stale index drops the optional GET, then rejects SET.
    // Rediscovery probes the live feature again without losing the first wait.
    state
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .active_index = ADJUSTABLE_INDEX;
    let probe = DpiProbe::default();
    let started = Instant::now();
    let outcome = set_dpi_target_tracking_change_on(
        &shared,
        DpiTarget::Value(Dpi::new(800)),
        DpiChangeSource::Probe(&probe),
    )
    .await?;
    assert_eq!(outcome.changed, Some(Dpi::new(800)));
    assert!(probe.exclude_from(started) >= started + CHANGE_PROBE_TIMEOUT);
    Ok(())
}

#[tokio::test]
async fn a_reading_from_a_stale_index_is_not_the_previous_dpi() -> Result<(), WriteError> {
    let _slot = cache_slot().await;
    let (state, shared) = moving_sensor().await;
    get_dpi_info_on(&shared).await?;
    {
        let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
        state.active_index = MOVED_INDEX;
        state.stale_reading = 1600;
    }
    let unchanged = set_dpi_target_tracking_change_on(
        &shared,
        DpiTarget::Value(Dpi::new(800)),
        DpiChangeSource::Probe(&DpiProbe::default()),
    )
    .await?;
    assert_eq!(
        unchanged,
        DpiWriteOutcome {
            written: Some(Dpi::new(800)),
            changed: None,
        }
    );

    // A preset step brings its own reading, from the same stale index.
    state
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .active_index = ADJUSTABLE_INDEX;
    let reading = get_dpi_info_on(&shared).await?.current;
    assert_eq!(reading, Dpi::new(1600), "the stale index answered");
    let stepped = set_dpi_target_tracking_change_on(
        &shared,
        DpiTarget::Value(Dpi::new(800)),
        DpiChangeSource::Known(reading),
    )
    .await?;
    assert_eq!(stepped, unchanged);
    Ok(())
}

#[test]
fn cache_identity_probe_budget_fits_inside_write_deadline() {
    // Caller background writes (`openlogi-agent-core`'s WRITE_TIMEOUT) and
    // channel responses share the 5 s SEND_RESPONSE_TIMEOUT budget. Even a
    // worst-case timed-out cache check plus timed-out re-probe must leave
    // almost the entire write budget for the actual DPI write.
    let caller_budget = hidpp::channel::SEND_RESPONSE_TIMEOUT;
    assert!(
        CACHE_IDENTITY_PROBE_TIMEOUT >= Duration::from_millis(100),
        "probe budget too tight for live receiver slots: {CACHE_IDENTITY_PROBE_TIMEOUT:?}"
    );
    assert!(
        CACHE_IDENTITY_PROBE_TIMEOUT <= Duration::from_millis(500),
        "advisory cache identity probe should be bounded to hundreds of milliseconds: {CACHE_IDENTITY_PROBE_TIMEOUT:?}"
    );
    assert!(
        CACHE_IDENTITY_PROBE_TIMEOUT * 2 < caller_budget,
        "verify + probe budgets ({:?}) must fit well inside caller deadline ({caller_budget:?})",
        CACHE_IDENTITY_PROBE_TIMEOUT * 2
    );
}

/// The HID++ response timeout runs on the wall clock, so with tokio's clock
/// paused only [`CACHE_IDENTITY_PROBE_TIMEOUT`] can end a silent `0x0003`
/// probe quickly: without it, a silent `0x0003` exchange would hold the write
/// for the channel's full 5 s and trigger the caller's outer write timeout
/// before the DPI write is even sent.
#[tokio::test]
async fn dpi_write_survives_silent_cache_identity_probe() -> Result<(), WriteError> {
    const DEVICE_INFO_INDEX: u8 = 0x02;

    #[derive(Clone, Copy)]
    enum IdentityMode {
        SilentDeviceInfo,
        SilentFeatureLookup,
    }

    struct SlotMouse {
        identity: IdentityMode,
        current: u16,
    }

    // Wait on real time until the other tests release the process-wide slot.
    let _slot = cache_slot().await;
    tokio::time::pause();
    for initial_mode in [
        IdentityMode::SilentDeviceInfo,
        IdentityMode::SilentFeatureLookup,
    ] {
        let mouse = Arc::new(Mutex::new(SlotMouse {
            identity: initial_mode,
            current: 800,
        }));
        let responder_mouse = Arc::clone(&mouse);
        let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
            if request.len() < 7 || !matches!(request[0], 0x10 | 0x11) {
                return None;
            }
            let mut slot = responder_mouse
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut payload = [0u8; 16];
            match (request[2], request[3] >> 4) {
                (0x00, 0x01) => payload[0] = 4,
                // IRoot::getFeature.
                (0x00, 0x00) => match u16::from_be_bytes([request[4], request[5]]) {
                    0x2201 => payload[0] = ADJUSTABLE_INDEX,
                    0x0003 => match slot.identity {
                        IdentityMode::SilentFeatureLookup => return None,
                        IdentityMode::SilentDeviceInfo => payload[0] = DEVICE_INFO_INDEX,
                    },
                    _ => {}
                },
                // 0x0003 DeviceInformation::getDeviceInfo stays silent (falls
                // into the wildcard below).
                (ADJUSTABLE_INDEX, GET_DPI_LIST) => {
                    payload[0] = request[4];
                    payload[1..7].copy_from_slice(&[0x03, 0x20, 0x06, 0x40, 0x00, 0x00]);
                }
                (ADJUSTABLE_INDEX, GET_DPI) => {
                    payload[0] = request[4];
                    payload[1..3].copy_from_slice(&slot.current.to_be_bytes());
                }
                (ADJUSTABLE_INDEX, SET_DPI) => {
                    slot.current = u16::from_be_bytes([request[5], request[6]]);
                    payload[0] = request[4];
                    payload[1..3].copy_from_slice(&slot.current.to_be_bytes());
                }
                _ => return None,
            }
            Some(crate::channel::scripted::long_reply(request, payload))
        });
        let shared = SharedChannel::new(
            scripted_channel(raw).await,
            DeviceRoute::Bolt {
                receiver_uid: "rx-silent-0003".into(),
                slot: 1,
            },
        );

        let wall_started = std::time::Instant::now();
        let paused_started = tokio::time::Instant::now();
        set_dpi_on(&shared, Dpi::new(1600)).await?;
        assert!(
            wall_started.elapsed() < Duration::from_secs(1),
            "silent 0x0003 probe must not wait on channel SEND_RESPONSE_TIMEOUT, took {:?}",
            wall_started.elapsed()
        );
        assert!(
            paused_started.elapsed() >= CACHE_IDENTITY_PROBE_TIMEOUT
                && paused_started.elapsed() < Duration::from_secs(1),
            "probe should expire at CACHE_IDENTITY_PROBE_TIMEOUT and leave the caller budget intact, took {:?}",
            paused_started.elapsed()
        );
        assert_eq!(
            mouse.lock().unwrap_or_else(PoisonError::into_inner).current,
            1600,
            "DPI write must still land after a silent cache identity probe"
        );
        assert!(
            cached_dpi(&shared).is_none(),
            "slot must remain uncached when 0x0003 identity probe times out"
        );
    }

    Ok(())
}

#[tokio::test]
async fn cached_dpi_write_survives_silent_identity_recheck() -> Result<(), WriteError> {
    const DEVICE_INFO_INDEX: u8 = 0x02;

    struct SlotMouse {
        silent_info: bool,
        current: u16,
    }

    let _slot = cache_slot().await;
    let mouse = Arc::new(Mutex::new(SlotMouse {
        silent_info: false,
        current: 800,
    }));
    let responder_mouse = Arc::clone(&mouse);
    let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        if request.len() < 7 || !matches!(request[0], 0x10 | 0x11) {
            return None;
        }
        let mut slot = responder_mouse
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut payload = [0u8; 16];
        match (request[2], request[3] >> 4) {
            (0x00, 0x01) => payload[0] = 4,
            (0x00, 0x00) => match u16::from_be_bytes([request[4], request[5]]) {
                0x2201 => payload[0] = ADJUSTABLE_INDEX,
                0x0003 => payload[0] = DEVICE_INFO_INDEX,
                _ => {}
            },
            (DEVICE_INFO_INDEX, 0x00) => {
                if slot.silent_info {
                    return None;
                }
                payload[0] = 1;
                payload[1..5].copy_from_slice(&[0x11, 0x22, 0x33, 0x44]);
            }
            (ADJUSTABLE_INDEX, GET_SENSOR_COUNT) => payload[0] = 1,
            (ADJUSTABLE_INDEX, GET_DPI_LIST) => {
                payload[0] = request[4];
                payload[1..7].copy_from_slice(&[0x03, 0x20, 0x06, 0x40, 0x00, 0x00]);
            }
            (ADJUSTABLE_INDEX, GET_DPI) => {
                payload[0] = request[4];
                payload[1..3].copy_from_slice(&slot.current.to_be_bytes());
            }
            (ADJUSTABLE_INDEX, SET_DPI) => {
                slot.current = u16::from_be_bytes([request[5], request[6]]);
                payload[0] = request[4];
                payload[1..3].copy_from_slice(&slot.current.to_be_bytes());
            }
            _ => return None,
        }
        Some(crate::channel::scripted::long_reply(request, payload))
    });
    let shared = SharedChannel::new(
        scripted_channel(raw).await,
        DeviceRoute::Bolt {
            receiver_uid: "rx-silent-verify".into(),
            slot: 2,
        },
    );
    set_dpi_on(&shared, Dpi::new(1600)).await?;
    assert!(cached_dpi(&shared).is_some());

    mouse
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .silent_info = true;
    let started = std::time::Instant::now();
    tokio::time::timeout(
        hidpp::channel::SEND_RESPONSE_TIMEOUT,
        set_dpi_on(&shared, Dpi::new(800)),
    )
    .await
    .expect("DPI write must finish inside caller write deadline when cached 0x0003 check stalls")?;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "verify + re-probe timeout must stay well inside 5 s write deadline, took {:?}",
        started.elapsed()
    );
    assert_eq!(
        mouse.lock().unwrap_or_else(PoisonError::into_inner).current,
        800
    );
    assert!(cached_dpi(&shared).is_none());
    Ok(())
}
