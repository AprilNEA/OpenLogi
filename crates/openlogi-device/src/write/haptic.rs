use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use hidpp::{
    channel::HidppChannel,
    device::Device,
    feature::{
        CreatableFeature,
        haptic_feedback::{
            HapticConfigFlags, HapticConfiguration, HapticFeedbackFeature, HapticStatus,
            HapticWaveform, SupportedWaveforms,
        },
    },
};
use tracing::debug;

use crate::SharedChannel;
use crate::backend::HidBackend;
use crate::channel::route::DeviceRoute;

use super::unit_id::unit_id;
use super::{HidppOperation, WriteError, classify_hidpp_error, with_route};

/// How long the advisory haptic-status read may take.
///
/// It follows a capabilities read the device has just answered, so a device
/// that serves function 3 answers well inside this. Without its own deadline,
/// a device that never answers would hold the open for the channel's 5 s
/// response timeout. That is past the agent's 1 s arming and 2 s play
/// budgets, so the play would be cancelled before falling back, and no
/// location would ever be cached.
const STATUS_READ_TIMEOUT: Duration = Duration::from_millis(250);

/// How long each discovery read of a hover play may take: the ping, the
/// feature lookup and the capabilities read on a channel's first tick.
///
/// Under the channel's own 5 s per request, those three reads alone could
/// take 15 s, three times the deadline the agent gives the whole play. A slow
/// link would then see the play cancelled before the location it found was
/// cached, and every later tick would start the discovery over. With this
/// limit the whole play fits: see [`hover_play_worst_case`].
const HOVER_READ_TIMEOUT: Duration = Duration::from_secs(1);

/// The longest a [`play_hover_haptic_on`] given `reply_timeout` can take once
/// its caller holds the channel: a cold open's three discovery reads at
/// `HOVER_READ_TIMEOUT` each, its status read, and the play's reply.
#[must_use]
pub const fn hover_play_worst_case(reply_timeout: Duration) -> Duration {
    HOVER_READ_TIMEOUT
        .saturating_mul(3)
        .saturating_add(STATUS_READ_TIMEOUT)
        .saturating_add(reply_timeout)
}

/// The haptic feature on one device, the waveforms it advertises, and
/// whether it reports that it can play.
struct Haptics {
    feature: Arc<HapticFeedbackFeature>,
    /// Where the feature was found — the part worth caching, see
    /// [`FeatureLocation`].
    feature_index: u8,
    /// The function-0 capability mask.
    waveforms: SupportedWaveforms,
    /// The function-3 haptic status, or `None` when the device did not
    /// answer it within [`STATUS_READ_TIMEOUT`].
    status: Option<HapticStatus>,
}

impl Haptics {
    /// Refuse, before anything is sent, a play this device would not serve:
    /// a waveform it does not advertise, or any play while it reports a
    /// non-zero haptic status.
    fn check(&self, waveform: HapticWaveform) -> Result<(), WriteError> {
        ensure_advertised(self.waveforms, waveform)?;
        ensure_ready(self.status)
    }
}

/// Open the device at `device_index` on `channel`: a device ping.
async fn open_device(channel: &Arc<HidppChannel>, device_index: u8) -> Result<Device, WriteError> {
    Device::new(Arc::clone(channel), device_index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable {
            index: device_index,
        })
}

/// Resolve the haptic feature on `device`: a root lookup. Returns the
/// accessor and the feature index.
async fn resolve_feature(
    device: &mut Device,
) -> Result<(Arc<HapticFeedbackFeature>, u8), WriteError> {
    let info = device
        .root()
        .get_feature(HapticFeedbackFeature::ID)
        .await
        .map_err(|e| {
            classify_hidpp_error(e, HidppOperation::ResolveFeature, HapticFeedbackFeature::ID)
        })?
        .ok_or(WriteError::FeatureUnsupported {
            feature_hex: HapticFeedbackFeature::ID,
        })?;
    Ok((
        device.add_feature::<HapticFeedbackFeature>(info.index),
        info.index,
    ))
}

/// `read` within `limit`, failing as [`WriteError::RequestTimedOut`] for
/// `operation` past it. `None` leaves `read` to the channel's own
/// per-request limit.
async fn read_within<T>(
    limit: Option<Duration>,
    operation: HidppOperation,
    read: impl Future<Output = Result<T, WriteError>>,
) -> Result<T, WriteError> {
    let Some(limit) = limit else {
        return read.await;
    };
    tokio::time::timeout(limit, read)
        .await
        .map_err(|_| WriteError::RequestTimedOut { operation })?
}

/// Resolve the haptic feature on `channel`, read which waveforms it
/// advertises and its haptic status. Logi Options+ reads the same mask when
/// it starts the feature. `read_limit` bounds each of the ping, the feature
/// lookup and the capabilities read; `None` leaves them to the channel's own
/// per-request limit.
async fn open_haptics(
    channel: &Arc<HidppChannel>,
    device_index: u8,
    read_limit: Option<Duration>,
) -> Result<Haptics, WriteError> {
    let mut device = read_within(
        read_limit,
        HidppOperation::ResolveFeature,
        open_device(channel, device_index),
    )
    .await?;
    let (feature, feature_index) = read_within(
        read_limit,
        HidppOperation::ResolveFeature,
        resolve_feature(&mut device),
    )
    .await?;
    let capabilities = read_within(read_limit, HidppOperation::PlayHaptic, async {
        feature.get_capabilities().await.map_err(|error| {
            classify_hidpp_error(error, HidppOperation::PlayHaptic, HapticFeedbackFeature::ID)
        })
    })
    .await?;
    // Advisory: a device that does not answer function 3 plays as before.
    // Logi Options+ starts from a zero status and refuses only after the
    // device reports a non-zero one.
    let status = match tokio::time::timeout(STATUS_READ_TIMEOUT, feature.get_haptic_status()).await
    {
        Ok(Ok(status)) => Some(status),
        Ok(Err(error)) => {
            debug!(%error, "haptic status unreadable; playing without it");
            None
        }
        Err(_) => {
            debug!(timeout = ?STATUS_READ_TIMEOUT, "haptic status read timed out; playing without it");
            None
        }
    };
    Ok(Haptics {
        feature,
        feature_index,
        waveforms: capabilities.waveforms,
        status,
    })
}

/// Refuse, before anything is sent, a waveform the device does not
/// advertise. Logi Options+ refuses it the same way ("Waveform is not
/// supported."); sending it anyway would spend a round-trip, and the play's
/// retries, on a request the firmware never offered to serve.
fn ensure_advertised(
    waveforms: SupportedWaveforms,
    waveform: HapticWaveform,
) -> Result<(), WriteError> {
    if waveforms.supports(waveform) {
        Ok(())
    } else {
        Err(WriteError::HapticWaveformUnsupported {
            waveform: waveform.into(),
        })
    }
}

/// Refuse, before anything is sent, a play while the device reports a
/// non-zero haptic status. Logi Options+ refuses every play while the status
/// it last read is non-zero, without naming any value: the status is passed
/// on raw. An unread status refuses nothing, as Options+ starts from zero.
fn ensure_ready(status: Option<HapticStatus>) -> Result<(), WriteError> {
    match status {
        Some(status) if !status.is_ready() => Err(WriteError::HapticsUnavailable {
            status: status.raw(),
        }),
        _ => Ok(()),
    }
}

/// Where the haptic feature lives, what it advertises, and the status it
/// reported: enough to rebuild the accessor and check a play without I/O. Haptic plays are fired per ring hover, and resolving the feature
/// (device ping + root lookup) costs two extra HID++ round-trips per play —
/// on a busy receiver each round-trip is a fresh chance to lose the reply
/// under concurrent pointer traffic. One entry suffices: haptics come from
/// one pointing device at a time.
///
/// The channel is held **weakly** on purpose. A strong `Arc` here once pinned
/// a retired channel past the enumerator's reopen gate
/// (`Arc::strong_count == 1`), wedging the node forever — the Actions Ring
/// trigger died with capture, so no later haptic call arrived to invalidate
/// the entry, and every retire path had to remember a manual cache clear. A
/// `Weak` cannot pin, so that deadlock class is unrepresentable rather than
/// re-checked: a stale entry simply fails its identity check on the next play
/// (the `Weak` keeps the allocation alive, so the address cannot be recycled
/// into a false match) and the feature is re-resolved.
struct FeatureLocation {
    channel: Weak<HidppChannel>,
    device_index: u8,
    feature_index: u8,
    waveforms: SupportedWaveforms,
    status: Option<HapticStatus>,
}

static CACHED_LOCATION: Mutex<Option<FeatureLocation>> = Mutex::new(None);

/// Rebuild the cached accessor for exactly `channel`, without I/O, with the
/// waveforms and status the open read. `None` when nothing is cached, the
/// entry belongs to another (or a dead) channel, or the device index differs.
fn cached_feature(channel: &Arc<HidppChannel>, index: u8) -> Option<Haptics> {
    let guard = CACHED_LOCATION.lock().ok()?;
    let location = guard.as_ref()?;
    (location.device_index == index
        && location
            .channel
            .upgrade()
            .is_some_and(|live| Arc::ptr_eq(&live, channel)))
    .then(|| Haptics {
        feature: Arc::new(<HapticFeedbackFeature as CreatableFeature>::new(
            Arc::clone(channel),
            index,
            location.feature_index,
        )),
        feature_index: location.feature_index,
        waveforms: location.waveforms,
        status: location.status,
    })
}

/// Remember where a successful open found the feature. Unconditional: an
/// entry for a channel the enumerator retires later holds nothing alive and
/// can never match another channel, so no store/retire ordering can produce
/// wreckage.
fn store_cached_location(channel: &Arc<HidppChannel>, device_index: u8, haptics: &Haptics) {
    if let Ok(mut guard) = CACHED_LOCATION.lock() {
        *guard = Some(FeatureLocation {
            channel: Arc::downgrade(channel),
            device_index,
            feature_index: haptics.feature_index,
            waveforms: haptics.waveforms,
            status: haptics.status,
        });
    }
}

/// Forget the cached location — called when I/O through it fails, so the next
/// play re-resolves instead of replaying a location the device disowned.
fn clear_cached_location() {
    if let Ok(mut guard) = CACHED_LOCATION.lock() {
        *guard = None;
    }
}

/// Proof that [`ensure_haptics_armed_on`] turned the device-wide enable flag
/// on: which device it turned on, and the configuration that device
/// reported after the write.
///
/// Only arming creates one, and only when its own write set the flag, so
/// [`restore_haptics_on`] can undo nothing but an enable OpenLogi made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HapticRestore {
    /// The `0x0003` unit ID, or `None` for a device without that feature.
    unit: Option<[u8; 4]>,
    armed: HapticConfiguration,
}

/// What [`restore_haptics_on`] found on the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HapticRestoreOutcome {
    /// The configuration was still the one arming left, and the enable flag
    /// is clear again.
    Restored,
    /// The configuration differs from the one arming left: another writer
    /// (another app or host, or the firmware) changed it after OpenLogi, so
    /// it is theirs now. Nothing was written.
    Superseded,
    /// Another device answers on the route: one paired to the same receiver
    /// slot since, or another unit of the same model. Arming did not turn
    /// its engine on. Nothing was written.
    OtherDevice,
}

/// Ensure the firmware haptic engine is armed: the enable flag set. Returns
/// the [`HapticRestore`] the caller owes the device when this call turned the
/// flag on, and `None` when it wrote nothing.
///
/// Nothing else in the stack ever asserts this state — devices historically
/// inherited it from Logi Options+, and some power transitions clear the
/// enable flag, after which `play` calls are accepted but produce no physical
/// feedback. The repair sets that flag only: intensity, power save, and
/// unnamed bits are the user's (Options+ writes them) and are written back as
/// read. A zero intensity is the user's "off" and is left alone. The enable
/// flag is device-wide, so a clear flag may also be the user's choice in
/// another app: hand the returned restore to [`restore_haptics_on`] when the
/// session that needed the engine is over.
///
/// Callers arm once per Actions Ring session, before the first hover —
/// which is why this deliberately bypasses the cached location and
/// re-resolves the feature: the cache key (channel identity + device index)
/// cannot see a *different device* re-paired into the same receiver slot, so
/// each session starts by overwriting the entry with a freshly-proven
/// location, and the per-hover plays then reuse it for the session's
/// lifetime. The fresh open also re-reads the haptic status, so each session
/// plays, or refuses to, by what the device reports when it starts.
///
/// The repair counts only once the device's reply to the write reports the
/// enable flag. The reply is the device's state after the write, so a
/// device that kept the engine off answers without it, and reporting that
/// as a repair would leave the session playing into a disabled engine. The
/// rest of the reply is the firmware's to settle: a normalized intensity or
/// a changed power-save bit is accepted, as Logi Options+ adopts the reply.
///
/// Before the write, the repair reads the device's `0x0003` unit ID for the
/// restore to check. When that read fails, nothing is written: an enable
/// with no record of which device it went to could not be handed back.
pub async fn ensure_haptics_armed_on(
    shared: &SharedChannel,
) -> Result<Option<HapticRestore>, WriteError> {
    let channel = shared.channel();
    let index = shared.device_index();
    let haptics = open_haptics(channel, index, None).await?;
    store_cached_location(channel, index, &haptics);
    let feature = haptics.feature;
    let config = feature.get_configuration().await.map_err(|error| {
        clear_cached_location();
        classify_hidpp_error(error, HidppOperation::PlayHaptic, HapticFeedbackFeature::ID)
    })?;
    if config.flags.contains(HapticConfigFlags::ENABLED) || config.intensity.get() == 0 {
        return Ok(None);
    }
    let mut device = open_device(channel, index)
        .await
        .inspect_err(|_| clear_cached_location())?;
    let unit = unit_id(&mut device, HidppOperation::PlayHaptic)
        .await
        .inspect_err(|_| clear_cached_location())?;
    let applied = feature
        .set_configuration(config.flags | HapticConfigFlags::ENABLED, config.intensity)
        .await
        .map_err(|error| {
            clear_cached_location();
            classify_hidpp_error(error, HidppOperation::PlayHaptic, HapticFeedbackFeature::ID)
        })?;
    if !applied.flags.contains(HapticConfigFlags::ENABLED) {
        clear_cached_location();
        return Err(WriteError::UnsupportedResponse {
            operation: HidppOperation::PlayHaptic,
            feature_hex: HapticFeedbackFeature::ID,
        });
    }
    Ok(Some(HapticRestore {
        unit,
        armed: applied,
    }))
}

/// Undo the enable that `restore` proves: clear the device-wide enable flag
/// again, and write power save, unnamed bits, and intensity back as read.
///
/// The device is read first. Another device on the route, which reports
/// another `0x0003` unit ID, is left alone
/// ([`HapticRestoreOutcome::OtherDevice`]). The device is written only while
/// its configuration is still exactly the one arming left. Any difference
/// means another writer changed it since, so the state is no longer
/// OpenLogi's to undo and is left alone
/// ([`HapticRestoreOutcome::Superseded`]). The restore counts only once the
/// device's reply reports the flag clear; a reply that still shows it set
/// fails with [`WriteError::UnsupportedResponse`].
///
/// The feature is resolved fresh and the plays' cached location is neither
/// used nor changed: a restore runs after the session that played from it.
pub async fn restore_haptics_on(
    shared: &SharedChannel,
    restore: HapticRestore,
) -> Result<HapticRestoreOutcome, WriteError> {
    let classify =
        |error| classify_hidpp_error(error, HidppOperation::PlayHaptic, HapticFeedbackFeature::ID);
    let mut device = open_device(shared.channel(), shared.device_index()).await?;
    if unit_id(&mut device, HidppOperation::PlayHaptic).await? != restore.unit {
        return Ok(HapticRestoreOutcome::OtherDevice);
    }
    let (feature, _) = resolve_feature(&mut device).await?;
    let config = feature.get_configuration().await.map_err(classify)?;
    if config != restore.armed {
        return Ok(HapticRestoreOutcome::Superseded);
    }
    let applied = feature
        .set_configuration(
            config.flags.difference(HapticConfigFlags::ENABLED),
            config.intensity,
        )
        .await
        .map_err(classify)?;
    if applied.flags.contains(HapticConfigFlags::ENABLED) {
        return Err(WriteError::UnsupportedResponse {
            operation: HidppOperation::PlayHaptic,
            feature_hex: HapticFeedbackFeature::ID,
        });
    }
    Ok(HapticRestoreOutcome::Restored)
}

/// Play a waveform immediately on an open capture channel.
///
/// Reuses the cached feature handle when it belongs to this channel (one
/// round-trip); any I/O error invalidates the cache and the play is retried
/// once through a fresh open, so a rebuilt channel or stale index self-heals.
///
/// A waveform the device does not advertise fails with
/// [`WriteError::HapticWaveformUnsupported`], and a play while the device
/// reports a non-zero haptic status with [`WriteError::HapticsUnavailable`],
/// before anything is sent. The cache is kept: the mask and status, read
/// once per open, are facts about the device, not signs the location went
/// stale.
pub async fn play_haptic_on(
    shared: &SharedChannel,
    waveform: HapticWaveform,
) -> Result<(), WriteError> {
    let channel = shared.channel();
    let index = shared.device_index();
    if let Some(haptics) = cached_feature(channel, index) {
        haptics.check(waveform)?;
        if haptics.feature.play(waveform).await.is_ok() {
            return Ok(());
        }
        clear_cached_location();
    }
    let haptics = open_haptics(channel, index, None).await?;
    store_cached_location(channel, index, &haptics);
    haptics.check(waveform)?;
    haptics.feature.play(waveform).await.map_err(|error| {
        clear_cached_location();
        classify_hidpp_error(error, HidppOperation::PlayHaptic, HapticFeedbackFeature::ID)
    })
}

/// [`play_haptic_on`] for high-rate feedback such as pointer hover: one
/// attempt whose acknowledgement is awaited for at most `reply_timeout`.
///
/// Only the play is bounded by `reply_timeout`. Locating the feature on a
/// channel's first play bounds each of its reads by `HOVER_READ_TIMEOUT`
/// instead, so a slow link still caches the location instead of starting
/// over on every tick, and the whole call ends within
/// [`hover_play_worst_case`] of `reply_timeout`. A play left unanswered is an
/// ordinary abandoned request: the channel keeps its header reserved until
/// the late reply lands or
/// [`STALE_REPLY_GRACE`](hidpp::channel::STALE_REPLY_GRACE) passes, so that
/// reply can never answer a later play with the same header, such as an
/// Actions Ring confirmation. A play that is not acknowledged within
/// `reply_timeout` reports success, whether its report went out unanswered or
/// was still waiting for that reserved header and never went out: a lost tick
/// is simply not felt, and the next hover ticks again.
///
/// `fresh_status` re-reads the haptic status first (read-only: the engine is
/// not armed). A caller that has no ring session to refresh the cached status
/// passes it after a [`WriteError::HapticsUnavailable`] refusal, so feedback
/// resumes once the device reports ready again.
pub async fn play_hover_haptic_on(
    shared: &SharedChannel,
    waveform: HapticWaveform,
    fresh_status: bool,
    reply_timeout: Duration,
) -> Result<(), WriteError> {
    let channel = shared.channel();
    let index = shared.device_index();
    let cached = if fresh_status {
        None
    } else {
        cached_feature(channel, index)
    };
    let haptics = if let Some(haptics) = cached {
        haptics
    } else {
        let haptics = open_haptics(channel, index, Some(HOVER_READ_TIMEOUT)).await?;
        store_cached_location(channel, index, &haptics);
        haptics
    };
    haptics.check(waveform)?;
    match tokio::time::timeout(reply_timeout, haptics.feature.play(waveform)).await {
        Ok(Ok(())) | Err(_) => Ok(()),
        Ok(Err(error)) => {
            clear_cached_location();
            Err(classify_hidpp_error(
                error,
                HidppOperation::PlayHaptic,
                HapticFeedbackFeature::ID,
            ))
        }
    }
}

/// Play a waveform immediately by route. A waveform the device does not
/// advertise fails with [`WriteError::HapticWaveformUnsupported`], and a play
/// while the device reports a non-zero haptic status with
/// [`WriteError::HapticsUnavailable`], before anything is sent.
pub async fn play_haptic(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    waveform: HapticWaveform,
) -> Result<(), WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        let haptics = open_haptics(&channel, index, None).await?;
        haptics.check(waveform)?;
        haptics.feature.play(waveform).await.map_err(|error| {
            classify_hidpp_error(error, HidppOperation::PlayHaptic, HapticFeedbackFeature::ID)
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::sync::Mutex as StdMutex;

    use hidpp::feature::device_information::DeviceInformationFeature;

    use super::*;
    use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};

    /// Serializes the tests that touch the one process-wide cache slot.
    static CACHE_SLOT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    const HAPTIC_INDEX: u8 = 0x0b;
    /// What an MX Master 4 needs for the Actions Ring: both ring waveforms.
    const RING_WAVEFORMS: u32 = (1 << 1) | (1 << 4);

    async fn silent_channel() -> Arc<HidppChannel> {
        let (raw, _reports) = ScriptedRawHidChannel::with_responder(|_| None);
        Arc::new(
            HidppChannel::from_raw_channel(raw)
                .await
                .expect("the scripted channel must support HID++"),
        )
    }

    /// A haptic device that advertises `waveforms`, stores what
    /// `setConfiguration` sends, lets `firmware` adjust it, answers with the
    /// result, reports a zero haptic status, and accepts every play.
    fn stateful_haptics(
        initial: [u8; 3],
        firmware: fn(&mut [u8; 3]),
        waveforms: u32,
    ) -> (ScriptedRawHidChannel, crate::replay::ReplayChannelHandle) {
        haptics_reporting(initial, firmware, waveforms, StatusReply::Status(0))
    }

    /// How a scripted device answers `getHapticInfo`.
    #[derive(Clone, Copy)]
    enum StatusReply {
        /// Reports this status byte.
        Status(u8),
        /// Answers with an invalid-function error.
        Error,
        /// Never answers.
        Silent,
        /// Reports whatever status byte the cell holds at the time of the read.
        Live(&'static std::sync::atomic::AtomicU8),
    }

    /// [`stateful_haptics`] whose `getHapticInfo` answers as `status` says.
    fn haptics_reporting(
        initial: [u8; 3],
        firmware: fn(&mut [u8; 3]),
        waveforms: u32,
        status: StatusReply,
    ) -> (ScriptedRawHidChannel, crate::replay::ReplayChannelHandle) {
        haptics_identified(initial, firmware, waveforms, status, None)
    }

    /// Where the scripted device keeps `0x0003`.
    const DEVICE_INFO_INDEX: u8 = 0x02;

    /// The unit ID a scripted device reports through `0x0003`. Holding
    /// `None`, `getDeviceInfo` answers with an error.
    type Unit = Arc<StdMutex<Option<[u8; 4]>>>;

    /// [`haptics_reporting`] that also has `0x0003` when `unit` is given, and
    /// reports the unit ID it holds at the time of each read.
    fn haptics_identified(
        initial: [u8; 3],
        firmware: fn(&mut [u8; 3]),
        waveforms: u32,
        status: StatusReply,
        unit: Option<Unit>,
    ) -> (ScriptedRawHidChannel, crate::replay::ReplayChannelHandle) {
        let state = StdMutex::new(initial);
        ScriptedRawHidChannel::with_dynamic_responder(move |request| {
            if request.len() < 7 || request[0] != 0x10 {
                return None;
            }
            if let Some(unit) = &unit {
                let lookup = u16::from_be_bytes([request[4], request[5]]);
                if (request[2], request[3] >> 4) == (0x00, 0x00)
                    && lookup == DeviceInformationFeature::ID
                {
                    let mut response = request[..4].to_vec();
                    response.extend_from_slice(&[DEVICE_INFO_INDEX, 0, 0]);
                    return Some(response);
                }
                if (request[2], request[3] >> 4) == (DEVICE_INFO_INDEX, 0x00) {
                    let Some(id) = *unit.lock().expect("unit") else {
                        // A HID++ 2.0 error: InvalidArgument (2).
                        return Some(vec![0x10, request[1], 0xff, request[2], request[3], 2, 0]);
                    };
                    // getDeviceInfo: a long reply, the unit ID in payload
                    // bytes 1..5.
                    let mut response = vec![0x11, request[1], request[2], request[3], 1];
                    response.extend_from_slice(&id);
                    response.resize(20, 0);
                    return Some(response);
                }
            }
            if (request[2], request[3] >> 4) == (HAPTIC_INDEX, 0x03) {
                let raw = match status {
                    StatusReply::Status(raw) => raw,
                    // A HID++ 2.0 error: InvalidFunctionId (7).
                    StatusReply::Error => {
                        return Some(vec![0x10, request[1], 0xff, request[2], request[3], 7, 0]);
                    }
                    StatusReply::Silent => return None,
                    StatusReply::Live(cell) => cell.load(std::sync::atomic::Ordering::SeqCst),
                };
                let mut response = request[..4].to_vec();
                response.extend_from_slice(&[raw, 0, 0]);
                return Some(response);
            }
            if (request[2], request[3] >> 4) == (HAPTIC_INDEX, 0x00) {
                // getCapabilities: a long reply, the mask in bytes 4..8.
                let mut response = vec![0x11, request[1], request[2], request[3]];
                response.extend_from_slice(&[0; 4]);
                response.extend_from_slice(&waveforms.to_be_bytes());
                response.resize(20, 0);
                return Some(response);
            }
            let mut payload = [0u8; 3];
            match (request[2], request[3] >> 4) {
                (0x00, 0x01) => payload[0] = 4,
                (0x00, 0x00) => {
                    if u16::from_be_bytes([request[4], request[5]]) == HapticFeedbackFeature::ID {
                        payload[0] = HAPTIC_INDEX;
                    }
                }
                (HAPTIC_INDEX, 0x01) => payload = *state.lock().expect("haptic state"),
                (HAPTIC_INDEX, 0x02) => {
                    let mut current = state.lock().expect("haptic state");
                    current[..2].copy_from_slice(&request[4..6]);
                    firmware(&mut current);
                    payload = *current;
                }
                (HAPTIC_INDEX, 0x04) => {}
                _ => return None,
            }
            let mut response = request[..4].to_vec();
            response.extend_from_slice(&payload);
            Some(response)
        })
    }

    /// Arm a device holding `initial` whose firmware applies `firmware` to
    /// each write. Returns the result, the `setConfiguration` payloads, and
    /// whether the feature location is still cached afterwards.
    async fn arm_with(
        initial: [u8; 3],
        firmware: fn(&mut [u8; 3]),
    ) -> (
        Result<Option<HapticRestore>, WriteError>,
        Vec<[u8; 3]>,
        bool,
    ) {
        let (raw, handle) = stateful_haptics(initial, firmware, RING_WAVEFORMS);
        let shared = shared_channel(raw).await;
        let result = ensure_haptics_armed_on(&shared).await;
        let writes = config_writes(&handle);
        let cached = cached_feature(shared.channel(), shared.device_index()).is_some();
        (result, writes, cached)
    }

    /// The `setConfiguration` payloads `handle` saw, in order.
    fn config_writes(handle: &crate::replay::ReplayChannelHandle) -> Vec<[u8; 3]> {
        handle
            .written_reports()
            .into_iter()
            .filter(|report| report[2] == HAPTIC_INDEX && report[3] >> 4 == 0x02)
            .map(|report| [report[4], report[5], report[6]])
            .collect()
    }

    /// What the device behind `shared` reports as its configuration now.
    async fn configuration(shared: &SharedChannel) -> HapticConfiguration {
        let (feature, _) = resolve_feature(&mut scripted_device(shared).await)
            .await
            .expect("the scripted device resolves");
        feature
            .get_configuration()
            .await
            .expect("the scripted device answers")
    }

    /// Another app or host writing the configuration after OpenLogi armed.
    async fn write_elsewhere(shared: &SharedChannel, flags: u8, intensity: u8) {
        let (feature, _) = resolve_feature(&mut scripted_device(shared).await)
            .await
            .expect("the scripted device resolves");
        feature
            .set_configuration(
                HapticConfigFlags::from_bits_retain(flags),
                hidpp::feature::haptic_feedback::HapticIntensity::new(intensity)
                    .expect("a valid intensity"),
            )
            .await
            .expect("the scripted device accepts the write");
    }

    async fn scripted_device(shared: &SharedChannel) -> Device {
        open_device(shared.channel(), shared.device_index())
            .await
            .expect("the scripted device answers the ping")
    }

    async fn shared_channel(raw: ScriptedRawHidChannel) -> SharedChannel {
        SharedChannel::new(
            scripted_channel(raw).await,
            DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: 0xb042,
            },
        )
    }

    /// How many `getHapticInfo` requests `handle` saw.
    fn status_reads(handle: &crate::replay::ReplayChannelHandle) -> usize {
        handle
            .written_reports()
            .iter()
            .filter(|report| report[2] == HAPTIC_INDEX && report[3] >> 4 == 0x03)
            .count()
    }

    /// The waveform IDs `handle` saw played, in order.
    fn plays(handle: &crate::replay::ReplayChannelHandle) -> Vec<u8> {
        handle
            .written_reports()
            .into_iter()
            .filter(|report| report[2] == HAPTIC_INDEX && report[3] >> 4 == 0x04)
            .map(|report| report[4])
            .collect()
    }

    async fn arm(initial: [u8; 3]) -> (bool, Vec<[u8; 3]>) {
        let (result, writes, _) = arm_with(initial, |_| {}).await;
        let repaired = result.expect("the scripted device answers every haptic call");
        (repaired.is_some(), writes)
    }

    #[tokio::test]
    async fn arming_sets_only_the_enable_bit() {
        let _slot = CACHE_SLOT.lock().await;
        // Disabled with power save on (Options+ sets byte 0 bit 1) and an
        // unnamed bit: arming keeps both and the user's intensity.
        assert_eq!(arm([0x82, 60, 0x34]).await, (true, vec![[0x83, 60, 0]]));
    }

    #[tokio::test]
    async fn arming_leaves_a_zero_intensity_and_an_armed_engine_alone() {
        let _slot = CACHE_SLOT.lock().await;
        // Zero is the user's "off"; it is never replaced by a guessed level.
        assert_eq!(arm([0x00, 0, 0x34]).await, (false, vec![]));
        assert_eq!(arm([0x03, 40, 0x34]).await, (false, vec![]));
    }

    #[tokio::test]
    async fn arming_fails_when_the_reply_shows_the_engine_still_off() {
        let _slot = CACHE_SLOT.lock().await;
        // The firmware keeps the engine disabled whatever is written.
        let (result, writes, cached) = arm_with([0x82, 60, 0x34], |state| state[0] &= !0x01).await;
        assert_matches!(
            result,
            Err(WriteError::UnsupportedResponse {
                operation: HidppOperation::PlayHaptic,
                feature_hex: HapticFeedbackFeature::ID,
            })
        );
        assert_eq!(writes, vec![[0x83, 60, 0]], "the repair was attempted once");
        assert!(!cached, "a refused repair leaves no cached location behind");
    }

    #[tokio::test]
    async fn arming_accepts_a_firmware_normalized_intensity() {
        let _slot = CACHE_SLOT.lock().await;
        // The firmware rounds the intensity to its level step and clears
        // power save; the engine is on, so the repair holds.
        let (result, writes, cached) = arm_with([0x82, 63, 0x34], |state| {
            state[1] = 60;
            state[0] &= !0x02;
        })
        .await;
        assert_matches!(result, Ok(Some(_)));
        assert_eq!(writes, vec![[0x83, 63, 0]]);
        assert!(
            cached,
            "a confirmed repair keeps the location for the plays"
        );
    }

    #[tokio::test]
    async fn restoring_clears_only_the_enable_bit_arming_set() {
        let _slot = CACHE_SLOT.lock().await;
        // The user turned haptics off elsewhere; power save and an unnamed
        // bit are on. The session turns the engine on, and its end turns it
        // off again with everything else as the user left it.
        let (raw, handle) = stateful_haptics([0x82, 60, 0x34], |_| {}, RING_WAVEFORMS);
        let shared = shared_channel(raw).await;
        let before = configuration(&shared).await;
        let restore = ensure_haptics_armed_on(&shared)
            .await
            .expect("arming succeeds")
            .expect("arming turned the engine on");
        assert_matches!(
            restore_haptics_on(&shared, restore).await,
            Ok(HapticRestoreOutcome::Restored)
        );
        assert_eq!(config_writes(&handle), vec![[0x83, 60, 0], [0x82, 60, 0]]);
        assert_eq!(configuration(&shared).await, before);
        clear_cached_location();
    }

    #[tokio::test]
    async fn a_configuration_changed_after_arming_is_left_alone() {
        let _slot = CACHE_SLOT.lock().await;
        // Another writer changed the intensity, or turned the engine off
        // itself: either way the state is theirs, and nothing is written.
        for (flags, intensity) in [(0x83, 40), (0x82, 60)] {
            let (raw, handle) = stateful_haptics([0x82, 60, 0x34], |_| {}, RING_WAVEFORMS);
            let shared = shared_channel(raw).await;
            let restore = ensure_haptics_armed_on(&shared)
                .await
                .expect("arming succeeds")
                .expect("arming turned the engine on");
            write_elsewhere(&shared, flags, intensity).await;
            assert_matches!(
                restore_haptics_on(&shared, restore).await,
                Ok(HapticRestoreOutcome::Superseded)
            );
            assert_eq!(
                config_writes(&handle),
                vec![[0x83, 60, 0], [flags, intensity, 0]],
                "the restore wrote nothing after {flags:#04x}/{intensity}"
            );
        }
        clear_cached_location();
    }

    #[tokio::test]
    async fn a_restore_fails_when_the_reply_shows_the_engine_still_on() {
        let _slot = CACHE_SLOT.lock().await;
        // The firmware keeps the engine enabled whatever is written.
        let (raw, handle) =
            stateful_haptics([0x82, 60, 0x34], |state| state[0] |= 0x01, RING_WAVEFORMS);
        let shared = shared_channel(raw).await;
        let restore = ensure_haptics_armed_on(&shared)
            .await
            .expect("arming succeeds")
            .expect("arming turned the engine on");
        assert_matches!(
            restore_haptics_on(&shared, restore).await,
            Err(WriteError::UnsupportedResponse {
                operation: HidppOperation::PlayHaptic,
                feature_hex: HapticFeedbackFeature::ID,
            })
        );
        assert_eq!(config_writes(&handle), vec![[0x83, 60, 0], [0x82, 60, 0]]);
        clear_cached_location();
    }

    #[tokio::test]
    async fn a_restore_leaves_another_device_on_the_route_alone() {
        let _slot = CACHE_SLOT.lock().await;
        // Another mouse took the receiver slot after the session, with the
        // same configuration. It is left alone; the mouse arming turned on
        // is handed its engine back once it answers on the route again.
        let armed_unit = Some([0x12, 0x34, 0x56, 0x78]);
        let unit: Unit = Arc::new(StdMutex::new(armed_unit));
        let (raw, handle) = haptics_identified(
            [0x82, 60, 0x34],
            |_| {},
            RING_WAVEFORMS,
            StatusReply::Status(0),
            Some(Arc::clone(&unit)),
        );
        let shared = shared_channel(raw).await;
        let restore = ensure_haptics_armed_on(&shared)
            .await
            .expect("arming succeeds")
            .expect("arming turned the engine on");
        *unit.lock().expect("unit") = Some([0x9a, 0xbc, 0xde, 0xf0]);
        assert_matches!(
            restore_haptics_on(&shared, restore).await,
            Ok(HapticRestoreOutcome::OtherDevice)
        );
        assert_eq!(config_writes(&handle), vec![[0x83, 60, 0]]);
        *unit.lock().expect("unit") = armed_unit;
        assert_matches!(
            restore_haptics_on(&shared, restore).await,
            Ok(HapticRestoreOutcome::Restored)
        );
        assert_eq!(config_writes(&handle), vec![[0x83, 60, 0], [0x82, 60, 0]]);
        clear_cached_location();
    }

    #[tokio::test]
    async fn arming_writes_nothing_when_the_device_does_not_say_which_it_is() {
        let _slot = CACHE_SLOT.lock().await;
        // `0x0003` is there but refuses the read: an enable with no record of
        // its device could not be handed back, so it is never made.
        let (raw, handle) = haptics_identified(
            [0x82, 60, 0x34],
            |_| {},
            RING_WAVEFORMS,
            StatusReply::Status(0),
            Some(Arc::new(StdMutex::new(None))),
        );
        let shared = shared_channel(raw).await;
        assert_matches!(
            ensure_haptics_armed_on(&shared).await,
            Err(WriteError::HidppFeature {
                operation: HidppOperation::PlayHaptic,
                feature_hex: DeviceInformationFeature::ID,
                ..
            })
        );
        assert!(config_writes(&handle).is_empty(), "nothing was written");
        assert!(
            cached_feature(shared.channel(), shared.device_index()).is_none(),
            "a refused repair leaves no cached location behind"
        );
    }

    /// Holds [`CACHE_SLOT`]: every check below reads the shared cache slot.
    #[tokio::test]
    async fn the_cache_matches_exactly_the_channel_it_was_stored_for() {
        let _slot = CACHE_SLOT.lock().await;
        let channel = silent_channel().await;
        let haptics = Haptics {
            feature: Arc::new(HapticFeedbackFeature::new(Arc::clone(&channel), 2, 7)),
            feature_index: 7,
            waveforms: SupportedWaveforms::empty(),
            status: None,
        };
        store_cached_location(&channel, 2, &haptics);
        assert!(
            cached_feature(&channel, 2).is_some(),
            "the stored channel at the stored index is a hit"
        );
        assert!(
            cached_feature(&channel, 3).is_none(),
            "another device index is a miss"
        );

        let other = silent_channel().await;
        assert!(
            cached_feature(&other, 2).is_none(),
            "another channel is a miss — identity, not address, decides"
        );

        // The enumerator retires the stored channel: nothing pins it (the
        // whole point of the Weak), and the entry can never match again —
        // including a fresh channel that might reuse the allocation, which
        // the surviving Weak makes impossible.
        drop(channel);
        let replacement = silent_channel().await;
        assert!(
            cached_feature(&replacement, 2).is_none(),
            "a dead entry must not match any later channel"
        );

        clear_cached_location();
        assert!(cached_feature(&replacement, 2).is_none());
    }

    #[tokio::test]
    async fn a_waveform_the_device_does_not_advertise_is_never_sent() {
        let _slot = CACHE_SLOT.lock().await;
        clear_cached_location();
        // Only the subtle collision is advertised.
        let (raw, handle) = stateful_haptics([0x03, 40, 0x34], |_| {}, 1 << 4);
        let shared = shared_channel(raw).await;

        // A fresh open reads the mask and refuses without a play request.
        assert_matches!(
            play_haptic_on(&shared, HapticWaveform::DampStateChange).await,
            Err(WriteError::HapticWaveformUnsupported { waveform: 1 })
        );
        assert_eq!(plays(&handle), Vec::<u8>::new());
        assert!(
            cached_feature(shared.channel(), shared.device_index()).is_some(),
            "a refusal is a fact about the device; the location stays cached"
        );

        // The cached mask refuses the same waveform without any I/O at all.
        let sent = handle.written_reports().len();
        assert_matches!(
            play_haptic_on(&shared, HapticWaveform::DampStateChange).await,
            Err(WriteError::HapticWaveformUnsupported { waveform: 1 })
        );
        assert_eq!(handle.written_reports().len(), sent);

        // The advertised waveform still plays through the cached location.
        assert_matches!(
            play_haptic_on(&shared, HapticWaveform::SubtleCollision).await,
            Ok(())
        );
        assert_eq!(plays(&handle), vec![4]);
        clear_cached_location();
    }

    #[tokio::test]
    async fn unnamed_capability_bits_advertise_no_ring_waveform() {
        let _slot = CACHE_SLOT.lock().await;
        clear_cached_location();
        let (raw, handle) = stateful_haptics([0x03, 40, 0x34], |_| {}, !RING_WAVEFORMS);
        let shared = shared_channel(raw).await;
        for waveform in [
            HapticWaveform::DampStateChange,
            HapticWaveform::SubtleCollision,
        ] {
            assert_matches!(
                play_haptic_on(&shared, waveform).await,
                Err(WriteError::HapticWaveformUnsupported { .. })
            );
        }
        assert_eq!(plays(&handle), Vec::<u8>::new());
        clear_cached_location();
    }

    #[tokio::test]
    async fn an_armed_session_plays_both_ring_waveforms_from_the_cached_mask() {
        let _slot = CACHE_SLOT.lock().await;
        let (raw, handle) = stateful_haptics([0x03, 40, 0x34], |_| {}, RING_WAVEFORMS);
        let shared = shared_channel(raw).await;
        assert_matches!(ensure_haptics_armed_on(&shared).await, Ok(None));
        let capability_reads = |handle: &crate::replay::ReplayChannelHandle| {
            handle
                .written_reports()
                .iter()
                .filter(|report| report[2] == HAPTIC_INDEX && report[3] >> 4 == 0x00)
                .count()
        };
        assert_eq!(capability_reads(&handle), 1, "arming reads the mask once");
        for waveform in [
            HapticWaveform::SubtleCollision,
            HapticWaveform::DampStateChange,
        ] {
            assert_matches!(play_haptic_on(&shared, waveform).await, Ok(()));
        }
        assert_eq!(plays(&handle), vec![4, 1]);
        assert_eq!(
            capability_reads(&handle),
            1,
            "the plays reuse the mask cached with the location"
        );
        clear_cached_location();
    }

    #[tokio::test]
    async fn a_non_zero_status_refuses_every_play_before_it_is_sent() {
        let _slot = CACHE_SLOT.lock().await;
        clear_cached_location();
        let (raw, handle) = haptics_reporting(
            [0x03, 40, 0x34],
            |_| {},
            RING_WAVEFORMS,
            StatusReply::Status(2),
        );
        let shared = shared_channel(raw).await;

        // A fresh open reads the status and refuses without a play request.
        assert_matches!(
            play_haptic_on(&shared, HapticWaveform::SubtleCollision).await,
            Err(WriteError::HapticsUnavailable { status: 2 })
        );
        assert_eq!(plays(&handle), Vec::<u8>::new());
        assert!(
            cached_feature(shared.channel(), shared.device_index()).is_some(),
            "a refusal is a fact about the device; the location stays cached"
        );

        // The cached status refuses again without any I/O at all.
        let sent = handle.written_reports().len();
        assert_matches!(
            play_haptic_on(&shared, HapticWaveform::DampStateChange).await,
            Err(WriteError::HapticsUnavailable { status: 2 })
        );
        assert_eq!(handle.written_reports().len(), sent);
        clear_cached_location();
    }

    /// How long the hover tests let a play's acknowledgement take.
    const HOVER_REPLY: Duration = Duration::from_millis(250);

    /// How long the hover tests wait for a held request to be written before
    /// failing instead of hanging.
    const REQUEST_WAIT: Duration = Duration::from_secs(2);

    /// A hover play's short request as the scripted device sees it, software
    /// id cleared.
    fn hover_play_request(waveform: HapticWaveform) -> [u8; 7] {
        [0x10, 0xff, HAPTIC_INDEX, 0x40, u8::from(waveform), 0, 0]
    }

    /// The cold open's feature lookup and capability read as the scripted
    /// device sees them, software id cleared.
    fn discovery_reads() -> [[u8; 7]; 2] {
        let [high, low] = HapticFeedbackFeature::ID.to_be_bytes();
        [
            [0x10, 0xff, 0x00, 0x00, high, low, 0],
            [0x10, 0xff, HAPTIC_INDEX, 0x00, 0, 0, 0],
        ]
    }

    #[tokio::test]
    async fn hover_cold_open_fits_play_budget() {
        let _slot = CACHE_SLOT.lock().await;
        clear_cached_location();
        let (raw, handle) = stateful_haptics([0x03, 40, 0x34], |_| {}, RING_WAVEFORMS);
        let shared = shared_channel(raw).await;
        let reply = Duration::from_millis(50);
        // Each discovery read of the first play answers well after the play's
        // own reply budget, yet inside its own read limit.
        let delay = reply * 4;
        assert!(delay < HOVER_READ_TIMEOUT);
        let held = discovery_reads().map(|request| {
            handle.hold_next_response(openlogi_fixture::RequestMatch::Hidpp20, &request)
        });
        let started = std::time::Instant::now();
        let play = tokio::spawn({
            let shared = shared.clone();
            async move {
                play_hover_haptic_on(&shared, HapticWaveform::SubtleCollision, false, reply).await
            }
        });
        for slow in &held {
            tokio::time::timeout(REQUEST_WAIT, slow.request_written())
                .await
                .expect("the cold open sends each discovery read within 2 s");
            tokio::time::sleep(delay).await;
            slow.release();
        }

        tokio::time::timeout(REQUEST_WAIT, play)
            .await
            .expect("the slow discovery finishes within 2 s of its last reply")
            .expect("the play task joins")
            .expect("a slow discovery still plays");
        assert!(
            started.elapsed() <= hover_play_worst_case(reply),
            "the slow discovery ends within the hover play's worst case"
        );
        assert!(
            cached_feature(shared.channel(), shared.device_index()).is_some(),
            "the location found slowly is cached, so later ticks do not start over"
        );
        assert_eq!(
            plays(&handle),
            vec![u8::from(HapticWaveform::SubtleCollision)]
        );
        clear_cached_location();
    }

    /// A discovery read the device never answers ends the hover play at its
    /// own limit, not at the channel's 5 s, so the play never outlasts
    /// [`hover_play_worst_case`] and the deadline the agent sizes from it.
    #[tokio::test]
    async fn hover_cold_open_read_gives_up_within_worst_case() {
        let _slot = CACHE_SLOT.lock().await;
        clear_cached_location();
        let (raw, handle) = stateful_haptics([0x03, 40, 0x34], |_| {}, RING_WAVEFORMS);
        let shared = shared_channel(raw).await;
        let [_, capabilities] = discovery_reads();
        let silent =
            handle.hold_next_response(openlogi_fixture::RequestMatch::Hidpp20, &capabilities);
        let worst_case = hover_play_worst_case(HOVER_REPLY);
        let started = std::time::Instant::now();

        let result = tokio::time::timeout(
            worst_case,
            play_hover_haptic_on(&shared, HapticWaveform::SubtleCollision, false, HOVER_REPLY),
        )
        .await
        .expect("an unanswered discovery read gives up within the worst case");
        assert_matches!(
            result,
            Err(WriteError::RequestTimedOut {
                operation: HidppOperation::PlayHaptic
            })
        );
        assert!(started.elapsed() >= HOVER_READ_TIMEOUT);
        assert!(
            cached_feature(shared.channel(), shared.device_index()).is_none(),
            "nothing was found, so nothing is cached"
        );
        assert_eq!(plays(&handle), Vec::<u8>::new());
        drop(silent);
        clear_cached_location();
    }

    #[tokio::test]
    async fn late_hover_reply_does_not_complete_ring_play() {
        let _slot = CACHE_SLOT.lock().await;
        clear_cached_location();
        let (raw, handle) = stateful_haptics([0x03, 40, 0x34], |_| {}, RING_WAVEFORMS);
        let shared = shared_channel(raw).await;
        let hover = HapticWaveform::SubtleCollision;
        let ring = HapticWaveform::DampStateChange;
        play_hover_haptic_on(&shared, hover, false, HOVER_REPLY)
            .await
            .expect("the first hover tick locates the feature and plays");

        // The next tick's reply is late: the tick gives up waiting for it.
        let late = handle.hold_next_response(
            openlogi_fixture::RequestMatch::Hidpp20,
            &hover_play_request(hover),
        );
        play_hover_haptic_on(&shared, hover, false, Duration::from_millis(20))
            .await
            .expect("an unanswered tick still counts as sent");
        tokio::time::timeout(REQUEST_WAIT, late.request_written())
            .await
            .expect("the late tick's play request is written within 2 s");

        let ring_play = tokio::spawn({
            let shared = shared.clone();
            async move { play_haptic_on(&shared, ring).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !ring_play.is_finished(),
            "the ring play waits while the hover reply is still owed"
        );
        assert_eq!(
            plays(&handle),
            vec![u8::from(hover); 2],
            "nor is it sent yet"
        );

        late.release();
        tokio::time::timeout(REQUEST_WAIT, ring_play)
            .await
            .expect("the ring play finishes within 2 s of the late reply")
            .expect("the ring task joins")
            .expect("the ring play gets its own reply");
        assert_eq!(
            plays(&handle),
            vec![u8::from(hover), u8::from(hover), u8::from(ring)]
        );
        clear_cached_location();
    }

    #[tokio::test]
    async fn hover_status_recovers_without_ring() {
        static STATUS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(2);
        let _slot = CACHE_SLOT.lock().await;
        clear_cached_location();
        STATUS.store(2, std::sync::atomic::Ordering::SeqCst);
        let (raw, handle) = haptics_reporting(
            [0x03, 40, 0x34],
            |_| {},
            RING_WAVEFORMS,
            StatusReply::Live(&STATUS),
        );
        let shared = shared_channel(raw).await;
        let hover = HapticWaveform::SubtleCollision;

        assert_matches!(
            play_hover_haptic_on(&shared, hover, false, HOVER_REPLY).await,
            Err(WriteError::HapticsUnavailable { status: 2 })
        );
        STATUS.store(0, std::sync::atomic::Ordering::SeqCst);
        // The cached refusal still holds without a fresh read.
        assert_matches!(
            play_hover_haptic_on(&shared, hover, false, HOVER_REPLY).await,
            Err(WriteError::HapticsUnavailable { status: 2 })
        );
        assert_eq!(plays(&handle), Vec::<u8>::new());

        // A fresh read sees the device ready again and plays, arming nothing.
        play_hover_haptic_on(&shared, hover, true, HOVER_REPLY)
            .await
            .expect("a ready device plays");
        assert_eq!(plays(&handle), vec![u8::from(hover)]);
        assert_eq!(config_writes(&handle), Vec::<[u8; 3]>::new());
        // Later ticks reuse the refreshed cache.
        play_hover_haptic_on(&shared, hover, false, HOVER_REPLY)
            .await
            .expect("the refreshed status is cached");
        assert_eq!(status_reads(&handle), 2);
        clear_cached_location();
    }

    #[tokio::test]
    async fn an_armed_session_plays_by_the_status_read_when_it_starts() {
        let _slot = CACHE_SLOT.lock().await;
        let (raw, handle) = stateful_haptics([0x03, 40, 0x34], |_| {}, RING_WAVEFORMS);
        let shared = shared_channel(raw).await;
        assert_matches!(ensure_haptics_armed_on(&shared).await, Ok(None));
        assert_eq!(status_reads(&handle), 1, "arming reads the status once");
        for waveform in [
            HapticWaveform::SubtleCollision,
            HapticWaveform::DampStateChange,
        ] {
            assert_matches!(play_haptic_on(&shared, waveform).await, Ok(()));
        }
        assert_eq!(plays(&handle), vec![4, 1]);
        assert_eq!(
            status_reads(&handle),
            1,
            "the plays reuse the status cached with the location"
        );

        // A session that starts while the device reports it cannot play
        // refuses its plays.
        let (raw, handle) = haptics_reporting(
            [0x03, 40, 0x34],
            |_| {},
            RING_WAVEFORMS,
            StatusReply::Status(1),
        );
        let shared = shared_channel(raw).await;
        assert_matches!(ensure_haptics_armed_on(&shared).await, Ok(None));
        assert_matches!(
            play_haptic_on(&shared, HapticWaveform::SubtleCollision).await,
            Err(WriteError::HapticsUnavailable { status: 1 })
        );
        assert_eq!(plays(&handle), Vec::<u8>::new());
        clear_cached_location();
    }

    #[tokio::test]
    async fn a_device_that_does_not_answer_the_status_still_plays() {
        let _slot = CACHE_SLOT.lock().await;
        clear_cached_location();
        let (raw, handle) =
            haptics_reporting([0x03, 40, 0x34], |_| {}, RING_WAVEFORMS, StatusReply::Error);
        let shared = shared_channel(raw).await;
        assert_matches!(
            play_haptic_on(&shared, HapticWaveform::SubtleCollision).await,
            Ok(())
        );
        assert_eq!(status_reads(&handle), 1, "the status was asked for");
        assert_eq!(plays(&handle), vec![4]);
        clear_cached_location();
    }

    /// The HID++ response timeout runs on the wall clock, so with tokio's
    /// clock paused only [`STATUS_READ_TIMEOUT`] can end the silent read
    /// quickly: without it the open would wait the channel's full 5 s. The
    /// paused clock still advances by the deadline itself, which bounds it.
    #[tokio::test(start_paused = true)]
    async fn a_status_that_never_arrives_stops_neither_arming_nor_play() {
        let _slot = CACHE_SLOT.lock().await;
        clear_cached_location();
        let (raw, handle) = haptics_reporting(
            [0x03, 40, 0x34],
            |_| {},
            RING_WAVEFORMS,
            StatusReply::Silent,
        );
        let shared = shared_channel(raw).await;
        let started = std::time::Instant::now();
        let started_paused = tokio::time::Instant::now();
        assert_matches!(ensure_haptics_armed_on(&shared).await, Ok(None));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "arming does not wait for the channel's response timeout, took {:?}",
            started.elapsed()
        );
        assert!(
            started_paused.elapsed() < Duration::from_millis(500),
            "the status deadline leaves most of the agent's 1 s arming budget, took {:?}",
            started_paused.elapsed()
        );
        assert_eq!(status_reads(&handle), 1, "arming asked for the status");
        assert_matches!(
            play_haptic_on(&shared, HapticWaveform::SubtleCollision).await,
            Ok(())
        );
        assert_matches!(
            play_haptic_on(&shared, HapticWaveform::SubtleCollision).await,
            Ok(())
        );
        assert_eq!(
            status_reads(&handle),
            1,
            "the plays reuse the location cached despite the missing status"
        );
        assert_eq!(plays(&handle), vec![4, 4]);
        clear_cached_location();
    }
}
