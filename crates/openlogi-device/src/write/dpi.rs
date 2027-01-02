use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use openlogi_core::device::UnitId;

use std::time::Duration;

use hidpp::{
    channel::HidppChannel,
    device::Device,
    feature::{
        CreatableFeature,
        adjustable_dpi::{AdjustableDpiFeature, DefaultDpiQuery},
        device_information::DeviceInformationFeature,
        extended_dpi::{
            DpiDirection, DpiRange, ExtendedDpiFeature, SensorCapabilities, SetDpiParameters,
        },
        root::FeatureInformation,
    },
    protocol::{
        DeviceIndex,
        v20::{ErrorType, FeatureIndex, Hidpp20Error},
    },
};
use tokio::sync::watch;
use tokio::time::{Instant, error::Elapsed};
use tracing::debug;

use crate::backend::HidBackend;
use crate::channel::route::DeviceRoute;
use crate::{SharedChannel, WeakSharedChannel};

use super::{HidppFeatureErrorKind, HidppOperation, WriteError, classify_hidpp_error, with_route};

// DpiCapabilities and DpiInfo are pure IPC wire data with no HID++ I/O, so
// they live in `openlogi_core::hid::dpi`.
pub use openlogi_core::hid::dpi::{Dpi, DpiCapabilities, DpiInfo};

/// Sensor 0 is the only sensor OpenLogi drives: the UI exposes one DPI value
/// per device, and every Logitech pointing device reports its pointer sensor
/// first.
const SENSOR: u8 = 0;
const CHANGE_PROBE_TIMEOUT: Duration = Duration::from_millis(200);

/// The DPI before one write, and the time spent reading it, which is separate
/// from the write's ordinary timeout. An interrupted write that runs again
/// keeps the first reading: the mouse may already have taken the new DPI.
pub struct DpiProbe {
    time: watch::Sender<Duration>,
    /// With the channel it was read on: another one may reach another mouse.
    previous: Mutex<Option<(Weak<HidppChannel>, Dpi)>>,
}

impl Default for DpiProbe {
    fn default() -> Self {
        Self {
            time: watch::channel(Duration::ZERO).0,
            previous: Mutex::default(),
        }
    }
}

impl DpiProbe {
    /// A mouse that reconnected may be at another DPI.
    pub fn forget_previous(&self) {
        *self.lock_previous() = None;
    }

    fn previous(&self, shared: &SharedChannel) -> Option<Dpi> {
        self.lock_previous()
            .as_ref()
            .filter(|(channel, _)| channel.ptr_eq(&Arc::downgrade(shared.channel())))
            .map(|&(_, dpi)| dpi)
    }

    fn remember_first(&self, shared: &SharedChannel, dpi: Dpi) {
        if self.previous(shared).is_none() {
            self.remember(shared, dpi);
        }
    }

    fn remember(&self, shared: &SharedChannel, dpi: Dpi) {
        *self.lock_previous() = Some((Arc::downgrade(shared.channel()), dpi));
    }

    fn lock_previous(&self) -> MutexGuard<'_, Option<(Weak<HidppChannel>, Dpi)>> {
        self.previous.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adjust a write's start for follow-up deadlines after the write returns.
    /// The optional read spends its own time rather than that of the follow-up.
    #[must_use]
    pub fn exclude_from(&self, started: Instant) -> Instant {
        started + *self.time.borrow()
    }

    /// Run the write with its full ordinary budget plus only the time spent
    /// in the optional read. Required sensor reads spend the ordinary budget.
    /// An interrupted write can run again, so each run starts from zero.
    pub async fn within_write_budget<T>(
        &self,
        budget: Duration,
        write: impl Future<Output = T>,
    ) -> Result<T, Elapsed> {
        self.time.send_replace(Duration::ZERO);
        let base = Instant::now() + budget;
        let mut extra = self.time.subscribe();
        tokio::pin!(write);
        loop {
            let deadline = base + *extra.borrow_and_update();
            tokio::select! {
                biased;
                _ = extra.changed() => {},
                result = tokio::time::timeout_at(deadline, &mut write) => {
                    if result.is_ok() || !extra.has_changed().unwrap_or(false) {
                        return result;
                    }
                }
            }
        }
    }

    async fn read(&self, shared: &SharedChannel, feature: &DpiFeature) {
        let started = Instant::now();
        let grace = hidpp::channel::STALE_REPLY_GRACE;
        // A stale cached feature can force a second probe after rediscovery.
        let prior = *self.time.borrow();
        self.time.send_replace(prior + CHANGE_PROBE_TIMEOUT + grace);
        let reading = tokio::time::timeout(CHANGE_PROBE_TIMEOUT, feature.current_dpi()).await;
        if matches!(&reading, Err(_) | Ok(Err(Hidpp20Error::Channel(_)))) {
            // A lost reply or failed transport write can quarantine the
            // verification GET. Spend that grace in the optional phase.
            tokio::time::sleep(grace).await;
        }
        self.time.send_replace(prior + started.elapsed());
        if let Ok(Ok(dpi)) = reading {
            self.remember_first(shared, dpi);
        }
    }
}

/// Small bounded LRU covers multi-mouse setups without unbounded growth.
const MAX_CACHED_DPI_CHANNELS: usize = 8;

/// The optional `0x0003` identity check runs alongside a DPI read or write whose
/// caller gives the whole operation 5 s (`openlogi-agent-core`'s
/// `WRITE_TIMEOUT`), the same duration as
/// [`hidpp::channel::SEND_RESPONSE_TIMEOUT`]. A live receiver slot answers
/// well inside 250 ms; bounding the optional check ensures a slot that answers
/// DPI but ignores or drops `0x0003` falls back to uncached I/O instead of
/// exhausting the caller's deadline before the DPI write is sent.
const CACHE_IDENTITY_PROBE_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone, Copy)]
enum CachedDpiKind {
    Adjustable {
        feature_index: FeatureIndex,
        version: u8,
    },
    Extended {
        feature_index: FeatureIndex,
        sensor_capabilities: Option<SensorCapabilities>,
    },
}

/// How a cached DPI descriptor proves the same physical device still sits on
/// `(channel, device_index)`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CachedDpiIdentity {
    /// A direct USB/Bluetooth HID++ channel is bound 1:1 to one physical
    /// device; swapping devices closes the OS handle and allocates a new
    /// [`HidppChannel`].
    Direct,
    /// A receiver slot (`1..=6`) shares one long-lived receiver channel across
    /// pairing changes. Every cache hit verifies this `0x0003` unit ID before
    /// reusing the cached feature index or supported-DPI table.
    ReceiverUnit {
        info_feature_index: FeatureIndex,
        unit_id: UnitId,
    },
}

struct CachedDpi {
    channel: WeakSharedChannel,
    identity: CachedDpiIdentity,
    kind: CachedDpiKind,
    supported: DpiCapabilities,
}

/// Keyed weakly, so it never keeps a retired channel alive; an identity mismatch
/// or an error other than `DpiUnsupported` and `DpiNotApplied` evicts its entry,
/// so a stale one self-heals through a fresh ping and feature lookup.
static DPI_CACHE: Mutex<Vec<CachedDpi>> = Mutex::new(Vec::new());

fn cached_dpi(
    shared: &SharedChannel,
) -> Option<(CachedDpiIdentity, CachedDpiKind, DpiCapabilities)> {
    let mut entries = DPI_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let pos = entries.iter().position(|entry| entry.channel.is(shared))?;
    let entry = entries.remove(pos);
    let hit = (entry.identity, entry.kind, entry.supported.clone());
    entries.push(entry);
    Some(hit)
}

fn store_cached_dpi(
    shared: &SharedChannel,
    identity: CachedDpiIdentity,
    kind: CachedDpiKind,
    supported: DpiCapabilities,
) {
    let mut entries = DPI_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    entries.retain(|entry| entry.channel.upgrade().is_some() && !entry.channel.is(shared));
    if entries.len() >= MAX_CACHED_DPI_CHANNELS {
        entries.remove(0);
    }
    entries.push(CachedDpi {
        channel: shared.downgrade(),
        identity,
        kind,
        supported,
    });
}

fn update_cached_extended_capabilities(
    shared: &SharedChannel,
    sensor_capabilities: SensorCapabilities,
) {
    let mut entries = DPI_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(entry) = entries.iter_mut().find(|entry| entry.channel.is(shared))
        && let CachedDpiKind::Extended {
            sensor_capabilities: slot,
            ..
        } = &mut entry.kind
    {
        *slot = Some(sensor_capabilities);
    }
}

fn evict_cached_dpi(shared: &SharedChannel) {
    let mut entries = DPI_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    entries.retain(|entry| entry.channel.upgrade().is_some() && !entry.channel.is(shared));
}

/// `0x2201 AdjustableDpi` is the original; `0x2202 ExtendedAdjustableDpi` is
/// its successor, and some mice expose only the latter.
/// `Capabilities::from_feature_ids` turns the DPI panel on for *either* ID, so
/// both have to be drivable from here — otherwise a `0x2202`-only mouse gets a
/// panel that cannot read or write anything.
enum DpiFeature {
    /// `0x2201` — one DPI per sensor, described as a flat list of values.
    Adjustable {
        feature: Arc<AdjustableDpiFeature>,
        feature_index: FeatureIndex,
        version: u8,
    },

    /// `0x2202` — independent X/Y DPI plus lift-off distance, described as a
    /// mix of fixed values and stepped ranges.
    Extended {
        feature: Arc<ExtendedDpiFeature>,
        feature_index: FeatureIndex,
        sensor_capabilities: Option<SensorCapabilities>,
    },
}

impl DpiFeature {
    /// Avoids a `Device::new` ping and `root().get_feature` lookup.
    fn from_cached(
        channel: &Arc<HidppChannel>,
        device_index: DeviceIndex,
        kind: CachedDpiKind,
    ) -> Self {
        match kind {
            CachedDpiKind::Adjustable {
                feature_index,
                version,
            } => Self::Adjustable {
                feature: Arc::new(AdjustableDpiFeature::new(
                    Arc::clone(channel),
                    device_index,
                    feature_index,
                )),
                feature_index,
                version,
            },
            CachedDpiKind::Extended {
                feature_index,
                sensor_capabilities,
            } => Self::Extended {
                feature: Arc::new(ExtendedDpiFeature::new(
                    Arc::clone(channel),
                    device_index,
                    feature_index,
                )),
                feature_index,
                sensor_capabilities,
            },
        }
    }

    const fn cached_kind(&self) -> CachedDpiKind {
        match *self {
            Self::Adjustable {
                feature_index,
                version,
                ..
            } => CachedDpiKind::Adjustable {
                feature_index,
                version,
            },
            Self::Extended {
                feature_index,
                sensor_capabilities,
                ..
            } => CachedDpiKind::Extended {
                feature_index,
                sensor_capabilities,
            },
        }
    }

    /// The preference for `0x2201` is deliberate and not protocol-driven: it is
    /// the path every device that works today already takes, so trying it first
    /// keeps `0x2202` support purely additive.
    async fn open(device: &mut Device) -> Result<Self, WriteError> {
        if let Some(info) = feature_info(device, AdjustableDpiFeature::ID).await? {
            return Ok(Self::Adjustable {
                feature: device.add_feature(info.index),
                feature_index: info.index,
                version: info.version,
            });
        }
        if let Some(info) = feature_info(device, ExtendedDpiFeature::ID).await? {
            return Ok(Self::Extended {
                feature: device.add_feature(info.index),
                feature_index: info.index,
                sensor_capabilities: None,
            });
        }
        // Neither ID is present. Name the canonical one in the error: a caller
        // reading "0x2201 unsupported" is being told this device has no DPI
        // feature at all, which is what happened.
        Err(WriteError::FeatureUnsupported {
            feature_hex: AdjustableDpiFeature::ID,
        })
    }

    const fn id(&self) -> u16 {
        match self {
            Self::Adjustable { .. } => AdjustableDpiFeature::ID,
            Self::Extended { .. } => ExtendedDpiFeature::ID,
        }
    }

    async fn sensor_count(&self) -> Result<u8, Hidpp20Error> {
        match self {
            Self::Adjustable { feature, .. } => feature.get_sensor_count().await,
            Self::Extended { feature, .. } => feature.get_sensor_count().await,
        }
    }

    async fn current_dpi(&self) -> Result<Dpi, Hidpp20Error> {
        match self {
            Self::Adjustable { feature, .. } => feature.get_sensor_dpi(SENSOR).await.map(Dpi::from),
            Self::Extended { feature, .. } => Ok(feature
                .get_sensor_dpi_parameters(SENSOR)
                .await?
                .dpi_x
                .into()),
        }
    }

    async fn default_dpi(&self) -> Result<Option<Dpi>, Hidpp20Error> {
        let default = match self {
            Self::Adjustable {
                feature, version, ..
            } => {
                feature
                    .get_sensor_default_dpi(DefaultDpiQuery {
                        feature_version: *version,
                        sensor_index: SENSOR,
                    })
                    .await?
            }
            Self::Extended { feature, .. } => {
                let dpi = feature
                    .get_sensor_dpi_parameters(SENSOR)
                    .await?
                    .default_dpi_x;
                (dpi != 0).then_some(dpi)
            }
        };
        Ok(default.map(Dpi::from))
    }

    async fn supported_dpi(&self) -> Result<Vec<u16>, Hidpp20Error> {
        match self {
            Self::Adjustable { feature, .. } => feature.get_sensor_dpi_list(SENSOR).await,
            Self::Extended { feature, .. } => {
                // `getSensorDpiList` (function 3) only answers on sensors that
                // support profiles; the range description is the one every
                // 0x2202 sensor reports. X is the axis the UI drives.
                let ranges = feature
                    .get_sensor_dpi_ranges(SENSOR, DpiDirection::X)
                    .await?;
                DpiRange::expand(&ranges)
            }
        }
    }

    /// Caches `0x2202` sensor capabilities on first read so subsequent writes
    /// skip `getSensorCapabilities`. An `0x2202` write reads the current DPI
    /// anyway, so `probe` takes it from there.
    async fn set_dpi(
        &mut self,
        shared: &SharedChannel,
        dpi: Dpi,
        probe: Option<&DpiProbe>,
    ) -> Result<(), Hidpp20Error> {
        let dpi = dpi.into();
        match self {
            Self::Adjustable { feature, .. } => feature.set_sensor_dpi(SENSOR, dpi).await,
            Self::Extended {
                feature,
                sensor_capabilities,
                ..
            } => {
                // `setSensorDpiParameters` writes DPI X, DPI Y and lift-off
                // distance in one packet with no "leave unchanged" encoding.
                // Which of Y and LOD the packet may carry is the sensor's
                // capability bits, not a guess from the values a parameters
                // read returns. The current LOD is put back so the write does
                // not retune the lift-off height, and an independent Y axis is
                // kept locked to X — the UI exposes a single DPI.
                let capabilities = if let Some(caps) = *sensor_capabilities {
                    caps
                } else {
                    let caps = feature.get_sensor_capabilities(SENSOR).await?.capabilities;
                    *sensor_capabilities = Some(caps);
                    update_cached_extended_capabilities(shared, caps);
                    caps
                };
                let current = feature.get_sensor_dpi_parameters(SENSOR).await?;
                if let Some(probe) = probe {
                    probe.remember_first(shared, current.dpi_x.into());
                }
                feature
                    .set_sensor_dpi_parameters(
                        SENSOR,
                        SetDpiParameters::for_sensor(capabilities, dpi, dpi, current.lod),
                    )
                    .await
            }
        }
    }
}

/// Unlike [`open_feature`](super::open_feature) an absent feature is not an
/// error here — [`DpiFeature::open`] uses absence to fall through to the next
/// candidate, and only a transport failure should abort the probe.
async fn feature_info(
    device: &mut Device,
    feature_hex: u16,
) -> Result<Option<FeatureInformation>, WriteError> {
    device
        .root()
        .get_feature(feature_hex)
        .await
        .map_err(|e| classify_hidpp_error(e, HidppOperation::ResolveFeature, feature_hex))
}

/// Read the current DPI on sensor 0.
pub async fn get_dpi(backend: &dyn HidBackend, route: &DeviceRoute) -> Result<Dpi, WriteError> {
    with_route(backend, route, move |channel| async move {
        get_dpi_on(&channel).await
    })
    .await
}

async fn get_dpi_on(shared: &SharedChannel) -> Result<Dpi, WriteError> {
    let mut device = shared.open().await?;
    let feature = DpiFeature::open(&mut device).await?;
    feature
        .current_dpi()
        .await
        .map_err(|e| classify_hidpp_error(e, HidppOperation::ReadDpi, feature.id()))
}

/// The DPI reads send fixed arguments (sensor 0), so a device that announces the
/// feature but rejects a read or returns a structurally invalid DPI description
/// will keep doing so: that maps to the permanent
/// [`WriteError::FeatureUnsupported`]. The G602 (wpid `402c`) rejects
/// `getSensorDpiList` with `InvalidArgument`. Other errors are forwarded as
/// transient so callers may retry.
fn classify_dpi_error(feature_hex: u16, error: Hidpp20Error) -> WriteError {
    match error {
        Hidpp20Error::Feature(
            ErrorType::Unsupported | ErrorType::InvalidFunctionId | ErrorType::InvalidArgument,
        )
        | Hidpp20Error::UnsupportedResponse => WriteError::FeatureUnsupported { feature_hex },
        other => classify_hidpp_error(other, HidppOperation::ReadDpiCapabilities, feature_hex),
    }
}

/// Read the current DPI and the supported DPI values for sensor 0.
pub async fn get_dpi_info(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<DpiInfo, WriteError> {
    with_route(backend, route, move |channel| async move {
        get_dpi_info_on(&channel).await
    })
    .await
}

/// Checked before [`classify_dpi_error`], which folds `InvalidFunctionId`,
/// `Unsupported`, and `UnsupportedResponse` into permanent
/// [`WriteError::FeatureUnsupported`].
fn is_stale_cached_hidpp_error(error: &Hidpp20Error) -> bool {
    matches!(
        error,
        Hidpp20Error::Feature(
            ErrorType::InvalidFeatureIndex | ErrorType::InvalidFunctionId | ErrorType::Unsupported
        ) | Hidpp20Error::UnsupportedResponse
    )
}

/// These errors indicate the feature table at that receiver slot no longer
/// matches the cached mouse.
fn is_stale_cached_identity_error(error: &Hidpp20Error) -> bool {
    matches!(
        error,
        Hidpp20Error::Feature(
            ErrorType::Unknown
                | ErrorType::InvalidArgument
                | ErrorType::OutOfRange
                | ErrorType::InvalidFeatureIndex
                | ErrorType::InvalidFunctionId
                | ErrorType::Unsupported
        ) | Hidpp20Error::UnsupportedResponse
    )
}

/// The write path classifies through [`classify_hidpp_error`] rather than
/// [`classify_dpi_error`]. Explicit device rejections (`InvalidArgument`, `Busy`,
/// etc.) and transport errors surface without issuing a duplicate write.
fn is_stale_cached_feature_error(error: &WriteError) -> bool {
    matches!(
        error,
        WriteError::HidppFeature {
            kind: HidppFeatureErrorKind::InvalidFeatureIndex
                | HidppFeatureErrorKind::InvalidFunctionId
                | HidppFeatureErrorKind::Unsupported,
            ..
        } | WriteError::UnsupportedResponse { .. }
    )
}

async fn verify_cached_dpi(
    shared: &SharedChannel,
    operation: HidppOperation,
) -> Result<Option<(CachedDpiKind, DpiCapabilities)>, WriteError> {
    let channel = shared.channel();
    let index = shared.device_index();
    let Some((identity, kind, supported)) = cached_dpi(shared) else {
        return Ok(None);
    };
    match identity {
        CachedDpiIdentity::Direct => Ok(Some((kind, supported))),
        CachedDpiIdentity::ReceiverUnit {
            info_feature_index,
            unit_id,
        } => {
            let feature =
                DeviceInformationFeature::new(Arc::clone(channel), index, info_feature_index);
            match tokio::time::timeout(CACHE_IDENTITY_PROBE_TIMEOUT, feature.get_device_info())
                .await
            {
                Ok(Ok(info)) if info.unit_id == unit_id.into_inner() => Ok(Some((kind, supported))),
                Ok(Ok(_)) => {
                    evict_cached_dpi(shared);
                    Ok(None)
                }
                Ok(Err(error)) if is_stale_cached_identity_error(&error) => {
                    evict_cached_dpi(shared);
                    Ok(None)
                }
                Err(_) => {
                    debug!(
                        index = index.get(),
                        timeout = ?CACHE_IDENTITY_PROBE_TIMEOUT,
                        "cached DPI identity check timed out; evicting cache"
                    );
                    evict_cached_dpi(shared);
                    Ok(None)
                }
                Ok(Err(error)) => {
                    evict_cached_dpi(shared);
                    Err(classify_hidpp_error(
                        error,
                        operation,
                        DeviceInformationFeature::ID,
                    ))
                }
            }
        }
    }
}

/// Without a `0x0003` unit ID within [`CACHE_IDENTITY_PROBE_TIMEOUT`] we skip
/// caching a receiver slot rather than delaying the DPI write or risking stale
/// capabilities after a slot replacement.
async fn probe_cache_identity(
    device: &mut Device,
    shared: &SharedChannel,
) -> Option<CachedDpiIdentity> {
    let channel = shared.channel();
    let index = shared.device_index();
    if shared.is_direct() {
        return Some(CachedDpiIdentity::Direct);
    }
    if let Ok(identity) = tokio::time::timeout(CACHE_IDENTITY_PROBE_TIMEOUT, async {
        let info = feature_info(device, DeviceInformationFeature::ID)
            .await
            .ok()??;
        let feature = DeviceInformationFeature::new(Arc::clone(channel), index, info.index);
        let dev_info = feature.get_device_info().await.ok()?;
        Some(CachedDpiIdentity::ReceiverUnit {
            info_feature_index: info.index,
            unit_id: dev_info.unit_id.into(),
        })
    })
    .await
    {
        identity
    } else {
        debug!(
            index = index.get(),
            timeout = ?CACHE_IDENTITY_PROBE_TIMEOUT,
            "DPI cache identity probe timed out; continuing uncached"
        );
        None
    }
}

/// Read current DPI and supported values on an already-open [`SharedChannel`].
pub async fn get_dpi_info_on(shared: &SharedChannel) -> Result<DpiInfo, WriteError> {
    let channel = shared.channel();
    let index = shared.device_index();
    if let Some((kind, capabilities)) =
        verify_cached_dpi(shared, HidppOperation::ReadDpiCapabilities).await?
    {
        let feature = DpiFeature::from_cached(channel, index, kind);
        let feature_hex = feature.id();
        match feature.current_dpi().await {
            Ok(current) => {
                return Ok(DpiInfo {
                    current,
                    capabilities,
                });
            }
            Err(error) => {
                evict_cached_dpi(shared);
                if !is_stale_cached_hidpp_error(&error) {
                    return Err(classify_dpi_error(feature_hex, error));
                }
            }
        }
    }
    let mut device = shared.open().await?;
    let feature = DpiFeature::open(&mut device).await?;
    let feature_hex = feature.id();
    let sensor_count = feature
        .sensor_count()
        .await
        .map_err(|e| classify_dpi_error(feature_hex, e))?;
    if sensor_count == 0 {
        // The device claims a DPI feature but exposes no sensor — it cannot
        // report DPI, and that won't change on retry.
        return Err(WriteError::FeatureUnsupported { feature_hex });
    }
    let current = feature
        .current_dpi()
        .await
        .map_err(|e| classify_dpi_error(feature_hex, e))?;
    let values = feature
        .supported_dpi()
        .await
        .map_err(|e| classify_dpi_error(feature_hex, e))?;
    let capabilities = DpiCapabilities::new(values)?;
    // Direct channels are bound 1:1 to a single physical device and can cache
    // immediately without extra HID++ traffic. Receiver slots require a live
    // `0x0003` unit ID (populated on the write path so one-shot read probes do
    // not add extra packets to receiver discovery).
    if shared.is_direct() {
        store_cached_dpi(
            shared,
            CachedDpiIdentity::Direct,
            feature.cached_kind(),
            capabilities.clone(),
        );
    }
    Ok(DpiInfo {
        current,
        capabilities,
    })
}

/// Resolved against what sensor 0 reports when the write runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DpiTarget {
    /// This DPI. The write fails when the sensor does not list it.
    Value(Dpi),
    /// The lowest DPI the sensor lists.
    Lowest,
    /// The sensor's default DPI, or the listed DPI nearest to it. Nothing is
    /// written when the sensor reports no default.
    Default,
}

/// Set sensor 0's DPI for the device addressed by `route`.
pub async fn set_dpi(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    dpi: Dpi,
) -> Result<(), WriteError> {
    with_route(backend, route, move |channel| async move {
        set_dpi_on(&channel, dpi).await
    })
    .await
}

/// Fails with [`WriteError::DpiUnsupported`], without writing, when `dpi` is
/// not in the device-reported supported list, and with
/// [`WriteError::DpiNotApplied`] when the device still reads back a different
/// value after one re-write.
pub async fn set_dpi_on(shared: &SharedChannel, dpi: Dpi) -> Result<(), WriteError> {
    set_dpi_target_on(shared, DpiTarget::Value(dpi))
        .await
        .map(|_| ())
}

/// Returns the DPI written, or `None` when [`DpiTarget::Default`] finds no
/// default. Resolving and writing in one call keeps both on one transport turn.
pub async fn set_dpi_target_on(
    shared: &SharedChannel,
    target: DpiTarget,
) -> Result<Option<Dpi>, WriteError> {
    write_dpi_target(shared, target, None)
        .await
        .map(|outcome| outcome.written)
}

/// As [`set_dpi_target_on`], also reporting whether the sensor confirmed a
/// change from its previous setting. An unavailable reading suppresses the
/// change report without changing the write's result.
pub async fn set_dpi_target_tracking_change_on(
    shared: &SharedChannel,
    target: DpiTarget,
    source: DpiChangeSource<'_>,
) -> Result<DpiWriteOutcome, WriteError> {
    write_dpi_target(shared, target, Some(source)).await
}

/// The source of the sensor reading before a tracked write.
#[derive(Clone, Copy)]
pub enum DpiChangeSource<'a> {
    /// A reading already taken in the same transport turn.
    Known(Dpi),
    /// Read older sensors that do not already report the value during a write.
    Probe(&'a DpiProbe),
}

/// What a DPI write requested and which change was confirmed by the sensor.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DpiWriteOutcome {
    /// The value written, including acknowledged writes with no read-back.
    pub written: Option<Dpi>,
    /// The new value when both sensor readings confirm a change.
    pub changed: Option<Dpi>,
}

/// The DPI write behind [`set_dpi_target_on`] and
/// [`set_dpi_target_tracking_change_on`]: resolve the target against the
/// sensor and report the write outcome. A missing sensor default leaves both
/// fields empty for [`DpiTarget::Default`].
async fn write_dpi_target(
    shared: &SharedChannel,
    target: DpiTarget,
    tracking: Option<DpiChangeSource<'_>>,
) -> Result<DpiWriteOutcome, WriteError> {
    let channel = shared.channel();
    let index = shared.device_index();
    let was_cached = cached_dpi(shared).is_some();
    if let Some((kind, supported)) = verify_cached_dpi(shared, HidppOperation::WriteDpi).await? {
        let mut feature = DpiFeature::from_cached(channel, index, kind);
        match apply_dpi_target(shared, &mut feature, &supported, target, tracking).await {
            Ok(written) => return Ok(written),
            // Validation / readback verdicts are facts about the device, not a
            // stale cached feature index. Keep the cache and surface directly.
            Err(error @ (WriteError::DpiUnsupported { .. } | WriteError::DpiNotApplied { .. })) => {
                return Err(error);
            }
            Err(error) if is_stale_cached_feature_error(&error) => {
                // Stale cached feature index (e.g., another mouse took the slot):
                // evict and fall through once to a fresh ping and lookup.
                evict_cached_dpi(shared);
            }
            Err(error) => {
                // Explicit device rejection or transport failure: evict the
                // cache conservatively, and return without sending a duplicate
                // write to the mouse.
                evict_cached_dpi(shared);
                return Err(error);
            }
        }
    }
    // Another mouse took the slot, or the feature moved and something else
    // answered the reading, so the DPI before this write is not known.
    let tracking = match tracking {
        Some(DpiChangeSource::Known(_)) if was_cached => None,
        Some(DpiChangeSource::Probe(probe)) if was_cached => {
            probe.forget_previous();
            tracking
        }
        other => other,
    };
    let mut device = shared.open().await?;
    let mut feature = DpiFeature::open(&mut device).await?;
    let feature_hex = feature.id();
    let write_error = |e| classify_hidpp_error(e, HidppOperation::WriteDpi, feature_hex);
    // Only a value the device itself reports is ever written. Every caller
    // reaches this with a value from somewhere else — a config file, another
    // device's settings, an IPC client — and firmware handed an unsupported
    // DPI may clamp it, ignore it or reject it, none of which the caller asked
    // for.
    let supported = DpiCapabilities::new(feature.supported_dpi().await.map_err(write_error)?)?;
    if let Some(identity) = probe_cache_identity(&mut device, shared).await {
        store_cached_dpi(shared, identity, feature.cached_kind(), supported.clone());
    }
    apply_dpi_target(shared, &mut feature, &supported, target, tracking).await
}

async fn apply_dpi_target(
    shared: &SharedChannel,
    feature: &mut DpiFeature,
    supported: &DpiCapabilities,
    target: DpiTarget,
    tracking: Option<DpiChangeSource<'_>>,
) -> Result<DpiWriteOutcome, WriteError> {
    let index = shared.device_index();
    let feature_hex = feature.id();
    let write_error = |e| classify_hidpp_error(e, HidppOperation::WriteDpi, feature_hex);
    let dpi = match target {
        DpiTarget::Value(dpi) => dpi,
        DpiTarget::Lowest => supported.min(),
        DpiTarget::Default => {
            let Some(default) = feature.default_dpi().await.map_err(write_error)? else {
                debug!(
                    index = index.get(),
                    "sensor reports no default DPI — nothing written"
                );
                return Ok(DpiWriteOutcome::default());
            };
            supported.nearest(default)
        }
    };
    if !supported.contains(dpi) {
        return Err(WriteError::DpiUnsupported { requested: dpi });
    }
    let probe = match tracking {
        Some(DpiChangeSource::Probe(probe)) => Some(probe),
        Some(DpiChangeSource::Known(_)) | None => None,
    };
    // Bound the optional pre-read independently. A missing reading can
    // suppress feedback, but must not prevent the user's write from running.
    if let (Some(probe), DpiFeature::Adjustable { .. }) = (probe, &*feature)
        && probe.previous(shared).is_none()
    {
        probe.read(shared, feature).await;
    }
    feature
        .set_dpi(shared, dpi, probe)
        .await
        .map_err(write_error)?;
    let previous = match tracking {
        Some(DpiChangeSource::Known(dpi)) => Some(dpi),
        Some(DpiChangeSource::Probe(probe)) => probe.previous(shared),
        None => None,
    };
    let outcome = |confirmed: Option<Dpi>| {
        if let (Some(probe), Some(actual)) = (probe, confirmed) {
            // Reported now, so a repeated write is not another change.
            probe.remember(shared, actual);
        }
        DpiWriteOutcome {
            written: Some(dpi),
            changed: confirmed.filter(|&actual| previous.is_some_and(|before| before != actual)),
        }
    };
    // Read back to confirm the firmware accepted the value. A mismatch is a
    // silent failure mode that's otherwise invisible — a device in a low-power
    // state can ACK the write yet keep the old value. A single re-write
    // disambiguates: firmware still drowsy from a link re-establishment
    // usually takes the second write, and a device that keeps a different
    // value after that has not applied the request, which the caller is told.
    // A failed read-back leaves the acknowledged write standing.
    let Ok(actual) = feature.current_dpi().await else {
        debug!(index = index.get(), %dpi, "wrote DPI (read-back skipped)");
        return Ok(outcome(None));
    };
    if actual == dpi {
        debug!(index = index.get(), %dpi, "wrote DPI (verified)");
        return Ok(outcome(Some(actual)));
    }
    feature
        .set_dpi(shared, dpi, probe)
        .await
        .map_err(write_error)?;
    match feature.current_dpi().await {
        Ok(retried) if retried == dpi => {
            tracing::info!(
                index = index.get(),
                %dpi,
                first_readback = %actual,
                "DPI write landed on retry — first write was ACKed but dropped \
                 (device likely mid link re-establishment)"
            );
            Ok(outcome(Some(retried)))
        }
        Ok(retried) => Err(WriteError::DpiNotApplied {
            requested: dpi,
            actual: retried,
        }),
        Err(_) => {
            debug!(index = index.get(), %dpi, "re-wrote DPI (read-back skipped)");
            Ok(outcome(None))
        }
    }
}

#[cfg(test)]
mod tests;
