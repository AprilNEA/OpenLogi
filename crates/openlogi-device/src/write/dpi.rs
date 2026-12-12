use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use hidpp::{
    channel::{ChannelError, HidppChannel},
    device::Device,
    feature::{
        CreatableFeature,
        adjustable_dpi::AdjustableDpiFeature,
        device_information::DeviceInformationFeature,
        extended_dpi::{
            DpiDirection, DpiRange, ExtendedDpiFeature, SensorCapabilities, SetDpiParameters,
        },
        root::FeatureInformation,
    },
    protocol::v20::{ErrorType, Hidpp20Error},
};
use tokio::sync::watch;
use tokio::time::{Instant, error::Elapsed};
use tracing::debug;

use crate::SharedChannel;
use crate::backend::HidBackend;
use crate::channel::route::{DIRECT_DEVICE_INDEX, DeviceRoute};

use super::{HidppFeatureErrorKind, HidppOperation, WriteError, classify_hidpp_error, with_route};

// DpiCapabilities and DpiInfo are pure IPC wire data with no HID++ I/O, so
// they live in `openlogi_core::hid::dpi`; the DPI writes name them through
// here.
pub use openlogi_core::hid::dpi::{Dpi, DpiCapabilities, DpiInfo};

/// Sensor 0 is the only sensor OpenLogi drives: the UI exposes one DPI value
/// per device, and every Logitech pointing device reports its pointer sensor
/// first.
const SENSOR: u8 = 0;
const CHANGE_PROBE_TIMEOUT: Duration = Duration::from_millis(200);

/// Tracks the time spent on an optional sensor read separately from a DPI
/// write's ordinary timeout. One timer belongs to one write.
pub struct DpiProbeTime(watch::Sender<Duration>);

impl Default for DpiProbeTime {
    fn default() -> Self {
        Self(watch::channel(Duration::ZERO).0)
    }
}

impl DpiProbeTime {
    /// Adjust a write's start for follow-up deadlines after the write returns.
    /// The optional read spends its own time rather than that of the follow-up.
    #[must_use]
    pub fn exclude_from(&self, started: Instant) -> Instant {
        started + *self.0.borrow()
    }

    /// Run the write with its full ordinary budget plus only the time spent
    /// in the optional read. Required sensor reads spend the ordinary budget.
    pub async fn within_write_budget<T>(
        &self,
        budget: Duration,
        write: impl Future<Output = T>,
    ) -> Result<T, Elapsed> {
        let base = Instant::now() + budget;
        let mut extra = self.0.subscribe();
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

    async fn read(&self, feature: &DpiFeature) -> Option<Dpi> {
        let started = Instant::now();
        let grace = hidpp::channel::STALE_REPLY_GRACE;
        // A stale cached feature can force a second probe after rediscovery.
        let prior = *self.0.borrow();
        self.0.send_replace(prior + CHANGE_PROBE_TIMEOUT + grace);
        let reading = tokio::time::timeout(CHANGE_PROBE_TIMEOUT, feature.current_dpi()).await;
        if matches!(&reading, Err(_) | Ok(Err(Hidpp20Error::Channel(_)))) {
            // A lost reply or failed transport write can quarantine the
            // verification GET. Spend that grace in the optional phase.
            tokio::time::sleep(grace).await;
        }
        self.0.send_replace(prior + started.elapsed());
        reading.ok().and_then(Result::ok)
    }
}

/// Maximum open `(channel, device_index)` DPI descriptors retained in memory.
/// Small bounded LRU covers multi-mouse setups without unbounded growth.
const MAX_CACHED_DPI_CHANNELS: usize = 8;

/// Total budget for the optional `0x0003` identity check that qualifies or
/// verifies a receiver-slot DPI cache entry.
///
/// The check runs alongside a DPI read or write whose caller gives the whole
/// operation 5 s (`openlogi-agent-core`'s `WRITE_TIMEOUT`), the same duration
/// as [`hidpp::channel::SEND_RESPONSE_TIMEOUT`]. A live receiver slot answers
/// well inside 250 ms; bounding the optional check ensures a slot that answers
/// DPI but ignores or drops `0x0003` falls back to uncached I/O instead of
/// exhausting the caller's deadline before the DPI write is sent.
const CACHE_IDENTITY_PROBE_TIMEOUT: Duration = Duration::from_millis(250);

/// Immutable feature-table and sensor-capability facts captured once per live
/// `(HidppChannel, device_index)`.
#[derive(Clone, Copy)]
enum CachedDpiKind {
    Adjustable {
        feature_index: u8,
        version: u8,
    },
    Extended {
        feature_index: u8,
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
        info_feature_index: u8,
        unit_id: [u8; 4],
    },
}

struct CachedDpi {
    channel: Weak<HidppChannel>,
    device_index: u8,
    identity: CachedDpiIdentity,
    kind: CachedDpiKind,
    supported: DpiCapabilities,
}

/// Process-wide cache of resolved DPI feature indices and immutable supported
/// DPI lists, keyed weakly by live [`HidppChannel`] identity plus device index
/// and gated on [`CachedDpiIdentity`] for receiver slots.
/// Never keeps a retired channel alive; any identity mismatch or error evicts
/// its entry so the call self-heals through a fresh ping and feature lookup.
static DPI_CACHE: Mutex<Vec<CachedDpi>> = Mutex::new(Vec::new());

fn cached_dpi(
    channel: &Arc<HidppChannel>,
    device_index: u8,
) -> Option<(CachedDpiIdentity, CachedDpiKind, DpiCapabilities)> {
    let mut entries = DPI_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let pos = entries.iter().position(|entry| {
        entry.device_index == device_index
            && entry
                .channel
                .upgrade()
                .is_some_and(|live| Arc::ptr_eq(&live, channel))
    })?;
    let entry = entries.remove(pos);
    let hit = (entry.identity, entry.kind, entry.supported.clone());
    entries.push(entry);
    Some(hit)
}

fn store_cached_dpi(
    channel: &Arc<HidppChannel>,
    device_index: u8,
    identity: CachedDpiIdentity,
    kind: CachedDpiKind,
    supported: DpiCapabilities,
) {
    let mut entries = DPI_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    entries.retain(|entry| {
        entry.channel.upgrade().is_some_and(|live| {
            !(entry.device_index == device_index && Arc::ptr_eq(&live, channel))
        })
    });
    if entries.len() >= MAX_CACHED_DPI_CHANNELS {
        entries.remove(0);
    }
    entries.push(CachedDpi {
        channel: Arc::downgrade(channel),
        device_index,
        identity,
        kind,
        supported,
    });
}

fn update_cached_extended_capabilities(
    channel: &Arc<HidppChannel>,
    device_index: u8,
    sensor_capabilities: SensorCapabilities,
) {
    let mut entries = DPI_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(entry) = entries.iter_mut().find(|entry| {
        entry.device_index == device_index
            && entry
                .channel
                .upgrade()
                .is_some_and(|live| Arc::ptr_eq(&live, channel))
    }) && let CachedDpiKind::Extended {
        sensor_capabilities: slot,
        ..
    } = &mut entry.kind
    {
        *slot = Some(sensor_capabilities);
    }
}

fn evict_cached_dpi(channel: &Arc<HidppChannel>, device_index: u8) {
    let mut entries = DPI_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    entries.retain(|entry| {
        entry.channel.upgrade().is_some_and(|live| {
            !(entry.device_index == device_index && Arc::ptr_eq(&live, channel))
        })
    });
}

/// Whichever DPI feature a device actually exposes.
///
/// `0x2201 AdjustableDpi` is the original; `0x2202 ExtendedAdjustableDpi` is
/// its successor, and some mice expose only the latter (`openlogi diag
/// features` shows which). `Capabilities::from_feature_ids` turns the DPI panel
/// on for *either* ID, so both have to be drivable from here — otherwise a
/// `0x2202`-only mouse gets a panel that cannot read or write anything.
enum DpiFeature {
    /// `0x2201` — one DPI per sensor, described as a flat list of values.
    Adjustable {
        feature: Arc<AdjustableDpiFeature>,
        feature_index: u8,
        /// The feature version the device's feature table reports for
        /// `0x2201`.
        version: u8,
    },

    /// `0x2202` — independent X/Y DPI plus lift-off distance, described as a
    /// mix of fixed values and stepped ranges.
    Extended {
        feature: Arc<ExtendedDpiFeature>,
        feature_index: u8,
        sensor_capabilities: Option<SensorCapabilities>,
    },
}

impl DpiFeature {
    /// Construct a feature handle directly from cached channel-scoped metadata,
    /// avoiding a `Device::new` ping and `root().get_feature` lookup.
    fn from_cached(channel: &Arc<HidppChannel>, device_index: u8, kind: CachedDpiKind) -> Self {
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

    /// Opens whichever DPI feature `device` exposes, preferring `0x2201`.
    ///
    /// The preference is deliberate and not protocol-driven: `0x2201` is the
    /// path every device that works today already takes, so trying it first
    /// keeps `0x2202` support purely additive. A device exposing both behaves
    /// exactly as it did before.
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

    /// The HID++ feature ID being driven, for error reporting.
    const fn id(&self) -> u16 {
        match self {
            Self::Adjustable { .. } => AdjustableDpiFeature::ID,
            Self::Extended { .. } => ExtendedDpiFeature::ID,
        }
    }

    /// The number of motion sensors the device reports.
    async fn sensor_count(&self) -> Result<u8, Hidpp20Error> {
        match self {
            Self::Adjustable { feature, .. } => feature.get_sensor_count().await,
            Self::Extended { feature, .. } => feature.get_sensor_count().await,
        }
    }

    /// The DPI currently configured on [`SENSOR`].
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

    /// [`SENSOR`]'s default DPI, or `None` when the device reports none.
    async fn default_dpi(&self) -> Result<Option<Dpi>, Hidpp20Error> {
        let default = match self {
            Self::Adjustable {
                feature, version, ..
            } => feature.get_sensor_default_dpi(*version, SENSOR).await?,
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

    /// Every DPI value [`SENSOR`] accepts, as a flat list.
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
                Ok(expand_dpi_ranges(&ranges))
            }
        }
    }

    /// Sets [`SENSOR`]'s DPI, caching `0x2202` sensor capabilities on first
    /// read. Returns the previous DPI when preserving other sensor parameters.
    async fn set_dpi(
        &mut self,
        channel: &Arc<HidppChannel>,
        device_index: u8,
        dpi: Dpi,
    ) -> Result<Option<Dpi>, Hidpp20Error> {
        let dpi = dpi.into();
        match self {
            Self::Adjustable { feature, .. } => {
                feature.set_sensor_dpi(SENSOR, dpi).await?;
                Ok(None)
            }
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
                    update_cached_extended_capabilities(channel, device_index, caps);
                    caps
                };
                let current = feature.get_sensor_dpi_parameters(SENSOR).await?;
                feature
                    .set_sensor_dpi_parameters(
                        SENSOR,
                        SetDpiParameters::for_sensor(capabilities, dpi, dpi, current.lod),
                    )
                    .await?;
                Ok(Some(current.dpi_x.into()))
            }
        }
    }
}

/// Resolves `feature_hex` to its feature-table entry (runtime index and
/// feature version), or `None` when the device does not expose it.
///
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

/// Flattens `0x2202`'s fixed-value / stepped-range description into the flat
/// list [`DpiCapabilities`] is built from.
///
/// A stepped range's endpoints are inclusive and the high endpoint is always
/// selectable even when it is not an exact multiple of `step` from the low one.
/// Adjacent ranges may share an endpoint; `DpiCapabilities::new` deduplicates.
pub(super) fn expand_dpi_ranges(ranges: &[DpiRange]) -> Vec<u16> {
    let mut values = Vec::new();
    for range in ranges {
        match *range {
            DpiRange::Fixed(value) => values.push(value),
            DpiRange::Stepped { from, to, step } => {
                // `step` is never 0 and `to >= from` — the decoder rejects both
                // as a malformed response — so this terminates.
                let mut value = u32::from(from);
                while value < u32::from(to) {
                    if let Ok(value) = u16::try_from(value) {
                        values.push(value);
                    }
                    value += u32::from(step);
                }
                values.push(to);
            }
        }
    }
    values
}

/// Read the device's current DPI on sensor 0 — companion to [`set_dpi`].
/// Used by `openlogi diag dpi` and any future Settings → Diagnostics
/// surface that wants to display the current value without writing.
pub async fn get_dpi(backend: &dyn HidBackend, route: &DeviceRoute) -> Result<Dpi, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        get_dpi_on_channel(&channel, index).await
    })
    .await
}

async fn get_dpi_on_channel(
    channel: &Arc<hidpp::channel::HidppChannel>,
    index: u8,
) -> Result<Dpi, WriteError> {
    let mut device = Device::new(Arc::clone(channel), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
    let feature = DpiFeature::open(&mut device).await?;
    feature
        .current_dpi()
        .await
        .map_err(|e| classify_hidpp_error(e, HidppOperation::ReadDpi, feature.id()))
}

/// Classify a HID++ error from the DPI reads of `feature_hex`. The reads send
/// fixed arguments (sensor 0), so a device that announces the feature but
/// rejects a read (`Unsupported`, `InvalidFunctionId` or `InvalidArgument`) or
/// returns a structurally invalid DPI description (`UnsupportedResponse`) will
/// keep doing so. These map to the permanent [`WriteError::FeatureUnsupported`].
/// The G602 (wpid `402c`) rejects `getSensorDpiList` with `InvalidArgument`.
/// Channel, timeout, `Busy` and other errors are forwarded through
/// [`classify_hidpp_error`] as transient so callers may retry.
fn classify_dpi_error(feature_hex: u16, error: Hidpp20Error) -> WriteError {
    match error {
        Hidpp20Error::Feature(
            ErrorType::Unsupported | ErrorType::InvalidFunctionId | ErrorType::InvalidArgument,
        )
        | Hidpp20Error::UnsupportedResponse => WriteError::FeatureUnsupported { feature_hex },
        other => classify_hidpp_error(other, HidppOperation::ReadDpiCapabilities, feature_hex),
    }
}

/// Read the current DPI and the supported DPI values for sensor 0 in one
/// route/channel session.
pub async fn get_dpi_info(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<DpiInfo, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        get_dpi_info_on_channel(&channel, index).await
    })
    .await
}

/// Raw HID++ 2.0 errors that can result from a stale cached DPI feature index.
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

/// Errors from a cached `0x0003` identity check that indicate the feature table
/// at that receiver slot no longer matches the cached mouse.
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

/// Errors that can result from a stale cached feature index on the write path
/// (which classifies through [`classify_hidpp_error`] rather than
/// [`classify_dpi_error`]). Explicit device rejections (`InvalidArgument`,
/// `Busy`, etc.) and transport errors surface without issuing a duplicate write.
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

/// Look up a cached DPI descriptor and, for receiver slots, verify the live
/// `0x0003` unit ID before allowing the caller to reuse the cached feature
/// index or supported-DPI table.
async fn verify_cached_dpi(
    channel: &Arc<HidppChannel>,
    index: u8,
    operation: HidppOperation,
) -> Result<Option<(CachedDpiKind, DpiCapabilities)>, WriteError> {
    let Some((identity, kind, supported)) = cached_dpi(channel, index) else {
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
                Ok(Ok(info)) if info.unit_id == unit_id => Ok(Some((kind, supported))),
                Ok(Ok(_)) => {
                    evict_cached_dpi(channel, index);
                    Ok(None)
                }
                Ok(Err(error)) if is_stale_cached_identity_error(&error) => {
                    evict_cached_dpi(channel, index);
                    Ok(None)
                }
                Err(_) => {
                    debug!(
                        index,
                        timeout = ?CACHE_IDENTITY_PROBE_TIMEOUT,
                        "cached DPI identity check timed out; evicting cache"
                    );
                    evict_cached_dpi(channel, index);
                    Ok(None)
                }
                Ok(Err(Hidpp20Error::Channel(ChannelError::Timeout))) => {
                    evict_cached_dpi(channel, index);
                    Err(WriteError::RequestTimedOut { operation })
                }
                Ok(Err(error)) => {
                    evict_cached_dpi(channel, index);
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

/// Read the device identity required to safely cache DPI metadata for
/// `(channel, index)`. Receiver slots must report a `0x0003` unit ID within
/// [`CACHE_IDENTITY_PROBE_TIMEOUT`]; without one we skip caching rather than
/// delaying the DPI write or risking stale capabilities after a slot
/// replacement.
async fn probe_cache_identity(
    device: &mut Device,
    channel: &Arc<HidppChannel>,
    index: u8,
) -> Option<CachedDpiIdentity> {
    if index == DIRECT_DEVICE_INDEX {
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
            unit_id: dev_info.unit_id,
        })
    })
    .await
    {
        identity
    } else {
        debug!(
            index,
            timeout = ?CACHE_IDENTITY_PROBE_TIMEOUT,
            "DPI cache identity probe timed out; continuing uncached"
        );
        None
    }
}

pub(super) async fn get_dpi_info_on_channel(
    channel: &Arc<HidppChannel>,
    index: u8,
) -> Result<DpiInfo, WriteError> {
    if let Some((kind, capabilities)) =
        verify_cached_dpi(channel, index, HidppOperation::ReadDpiCapabilities).await?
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
                evict_cached_dpi(channel, index);
                if !is_stale_cached_hidpp_error(&error) {
                    return Err(classify_dpi_error(feature_hex, error));
                }
            }
        }
    }
    let mut device = Device::new(Arc::clone(channel), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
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
    if index == DIRECT_DEVICE_INDEX {
        store_cached_dpi(
            channel,
            index,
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

/// A DPI to write, resolved against what sensor 0 reports when the write
/// runs.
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
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        set_dpi_on_channel(&channel, index, dpi).await
    })
    .await
}

/// The DPI write itself, on an already-open channel at HID++ `index`. Shared by
/// [`set_dpi`] (which opens a fresh channel) and [`set_dpi_on`]
/// (which reuses one).
///
/// Fails with [`WriteError::DpiUnsupported`], without writing, when `dpi` is
/// not in the device-reported supported list, and with
/// [`WriteError::DpiNotApplied`] when the device still reads back a different
/// value after one re-write.
pub(super) async fn set_dpi_on_channel(
    channel: &Arc<hidpp::channel::HidppChannel>,
    index: u8,
    dpi: Dpi,
) -> Result<(), WriteError> {
    write_dpi_target(channel, index, DpiTarget::Value(dpi), None)
        .await
        .map(|_| ())
}

/// The source of the sensor reading before a tracked write.
#[derive(Clone, Copy)]
pub enum DpiChangeSource<'a> {
    /// A reading already taken in the same transport turn.
    Known(Dpi),
    /// Read older sensors that do not already report the value during a write.
    Probe(&'a DpiProbeTime),
}

/// What a DPI write requested and which change was confirmed by the sensor.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DpiWriteOutcome {
    /// The value written, including acknowledged writes with no read-back.
    pub written: Option<Dpi>,
    /// The new value when both sensor readings confirm a change.
    pub changed: Option<Dpi>,
}

/// The DPI write behind [`set_dpi_on_channel`] and [`set_dpi_target_on`]:
/// resolve the target against the sensor and report the write outcome.
/// A missing sensor default leaves both fields empty for [`DpiTarget::Default`].
async fn write_dpi_target(
    channel: &Arc<HidppChannel>,
    index: u8,
    target: DpiTarget,
    tracking: Option<DpiChangeSource<'_>>,
) -> Result<DpiWriteOutcome, WriteError> {
    if let Some((kind, supported)) =
        verify_cached_dpi(channel, index, HidppOperation::WriteDpi).await?
    {
        let mut feature = DpiFeature::from_cached(channel, index, kind);
        match apply_dpi_target(channel, index, &mut feature, &supported, target, tracking).await {
            Ok(written) => return Ok(written),
            // Validation / readback verdicts are facts about the device, not a
            // stale cached feature index. Keep the cache and surface directly.
            Err(error @ (WriteError::DpiUnsupported { .. } | WriteError::DpiNotApplied { .. })) => {
                return Err(error);
            }
            Err(error) if is_stale_cached_feature_error(&error) => {
                // Stale cached feature index (e.g., another mouse took the slot):
                // evict and fall through once to a fresh ping and lookup.
                evict_cached_dpi(channel, index);
            }
            Err(error) => {
                // Explicit device rejection or transport failure: evict the
                // cache conservatively, and return without sending a duplicate
                // write to the mouse.
                evict_cached_dpi(channel, index);
                return Err(error);
            }
        }
    }
    let mut device = Device::new(Arc::clone(channel), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
    let mut feature = DpiFeature::open(&mut device).await?;
    let feature_hex = feature.id();
    let write_error = |e| classify_hidpp_error(e, HidppOperation::WriteDpi, feature_hex);
    // Only a value the device itself reports is ever written. Every caller
    // reaches this with a value from somewhere else — a config file, another
    // device's settings, an IPC client — and firmware handed an unsupported
    // DPI may clamp it, ignore it or reject it, none of which the caller asked
    // for.
    let supported = DpiCapabilities::new(feature.supported_dpi().await.map_err(write_error)?)?;
    if let Some(identity) = probe_cache_identity(&mut device, channel, index).await {
        store_cached_dpi(
            channel,
            index,
            identity,
            feature.cached_kind(),
            supported.clone(),
        );
    }
    apply_dpi_target(channel, index, &mut feature, &supported, target, tracking).await
}

async fn apply_dpi_target(
    channel: &Arc<HidppChannel>,
    index: u8,
    feature: &mut DpiFeature,
    supported: &DpiCapabilities,
    target: DpiTarget,
    tracking: Option<DpiChangeSource<'_>>,
) -> Result<DpiWriteOutcome, WriteError> {
    let feature_hex = feature.id();
    let write_error = |e| classify_hidpp_error(e, HidppOperation::WriteDpi, feature_hex);
    let dpi = match target {
        DpiTarget::Value(dpi) => dpi,
        DpiTarget::Lowest => supported.min(),
        DpiTarget::Default => {
            let Some(default) = feature.default_dpi().await.map_err(write_error)? else {
                debug!(index, "sensor reports no default DPI — nothing written");
                return Ok(DpiWriteOutcome::default());
            };
            supported.nearest(default)
        }
    };
    if !supported.contains(dpi) {
        return Err(WriteError::DpiUnsupported { requested: dpi });
    }
    // Bound the optional pre-read independently. A missing reading can
    // suppress feedback, but must not prevent the user's write from running.
    let previous = match (tracking, &*feature) {
        (Some(DpiChangeSource::Known(dpi)), _) => Some(dpi),
        (Some(DpiChangeSource::Probe(time)), DpiFeature::Adjustable { .. }) => {
            time.read(feature).await
        }
        _ => None,
    };
    let before_write = feature
        .set_dpi(channel, index, dpi)
        .await
        .map_err(write_error)?;
    let previous = tracking.and_then(|_| before_write.or(previous));
    let outcome = |confirmed: Option<Dpi>| DpiWriteOutcome {
        written: Some(dpi),
        changed: confirmed.filter(|&actual| previous.is_some_and(|before| before != actual)),
    };
    // Read back to confirm the firmware accepted the value. A mismatch is a
    // silent failure mode that's otherwise invisible — a device in a low-power
    // state can ACK the write yet keep the old value. A single re-write
    // disambiguates: firmware still drowsy from a link re-establishment
    // usually takes the second write, and a device that keeps a different
    // value after that has not applied the request, which the caller is told.
    // A failed read-back leaves the acknowledged write standing.
    let Ok(actual) = feature.current_dpi().await else {
        debug!(index, %dpi, "wrote DPI (read-back skipped)");
        return Ok(outcome(None));
    };
    if actual == dpi {
        debug!(index, %dpi, "wrote DPI (verified)");
        return Ok(outcome(Some(actual)));
    }
    let _ = feature
        .set_dpi(channel, index, dpi)
        .await
        .map_err(write_error)?;
    match feature.current_dpi().await {
        Ok(retried) if retried == dpi => {
            tracing::info!(
                index,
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
            debug!(index, %dpi, "re-wrote DPI (read-back skipped)");
            Ok(outcome(None))
        }
    }
}

/// Write DPI on an already-open [`SharedChannel`] — the fast path that skips
/// enumeration and channel setup.
pub async fn set_dpi_on(shared: &SharedChannel, dpi: Dpi) -> Result<(), WriteError> {
    set_dpi_on_channel(shared.channel(), shared.device_index(), dpi).await
}

/// Write `target` to sensor 0 on an already-open [`SharedChannel`] and return
/// the DPI written, or `None` when [`DpiTarget::Default`] finds no default.
/// Resolving and writing in one call keeps both on one transport turn.
pub async fn set_dpi_target_on(
    shared: &SharedChannel,
    target: DpiTarget,
) -> Result<Option<Dpi>, WriteError> {
    write_dpi_target(shared.channel(), shared.device_index(), target, None)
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
    write_dpi_target(
        shared.channel(),
        shared.device_index(),
        target,
        Some(source),
    )
    .await
}

/// Read current DPI and supported values on an already-open [`SharedChannel`].
pub async fn get_dpi_info_on(shared: &SharedChannel) -> Result<DpiInfo, WriteError> {
    get_dpi_info_on_channel(shared.channel(), shared.device_index()).await
}

#[cfg(test)]
mod tests;
