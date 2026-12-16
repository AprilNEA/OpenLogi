//! SWR-backed device-setting reads (DPI, SmartShift, Fn lock, report rate,
//! pointer speed, sidetone, press force, backlight, Easy-Switch hosts) keyed by device
//! identity.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, Subscription};
use openlogi_core::hid::{
    AutoSleep, BacklightChange, BacklightState, DeviceRoute, Dpi, DpiInfo, EasySwitchHosts,
    Equalizer, FnLockState, ForceSensingInfo, LogiVoiceEffects, MicGain, MicrophoneStatus,
    OnboardState, PointerSpeed, ReportRateInfo, SidetoneLevel, SmartShiftStatus, WriteError,
};
use swr_core::{
    MaybeSend, MaybeSync, QueryHandle, QueryOptions, QueryState, Retry, RetryPolicy, Runtime,
    SwrClient,
};
use swr_gpui::Query;
use tokio::sync::mpsc;

use super::ipc::{
    Command, ReadAutoSleep, ReadBacklight, ReadDpi, ReadEasySwitchHosts, ReadEcoMode,
    ReadEqualizer, ReadFnLock, ReadForceSensing, ReadHeadsetTones, ReadLogiVoice,
    ReadLogiVoiceEffects, ReadMicGain, ReadMicrophone, ReadOnboard, ReadPointerSpeed,
    ReadReportRate, ReadSidetone, ReadSmartShift,
};
use crate::state::{
    AppState, AutoSleepLoad, BacklightLoad, DeviceKey, DpiLoad, EasySwitchLoad, EcoModeLoad,
    EqualizerLoad, FnLockLoad, ForceSensingLoad, HeadsetTonesLoad, HostRenameRefusal, Load,
    LogiVoiceEffectsLoad, LogiVoiceLoad, MicGainLoad, MicrophoneLoad, OnboardLoad,
    PointerSpeedLoad, ReportRateLoad, SidetoneLoad, SmartShiftLoad, StateEvent,
};

const ROOT: &str = "device-read";
const DPI: &str = "dpi";
const SMARTSHIFT: &str = "smartshift";
const FN_LOCK: &str = "fn-lock";
const REPORT_RATE: &str = "report-rate";
const POINTER_SPEED: &str = "pointer-speed";
const SIDETONE: &str = "sidetone";
const MICROPHONE: &str = "microphone";
const EQUALIZER: &str = "equalizer";
const MIC_GAIN: &str = "mic_gain";
const AUTO_SLEEP: &str = "auto_sleep";
const HEADSET_TONES: &str = "headset_tones";
const ECO_MODE: &str = "eco_mode";
const LOGI_VOICE: &str = "logi_voice";
const LOGI_VOICE_EFFECTS: &str = "logi_voice_effects";
const FORCE_SENSING: &str = "force-sensing";
const BACKLIGHT: &str = "backlight";
const EASY_SWITCH: &str = "easy-switch";
const ONBOARD: &str = "onboard";

/// How often the selected headset's microphone is read again. Its mute
/// button changes the state without the GUI asking, and the agent does not
/// forward the headset's notice of it.
const MICROPHONE_REFRESH: Duration = Duration::from_secs(3);

/// Preserve the old budget: one initial attempt and two retries.
const READ_RETRY_POLICY: RetryPolicy = RetryPolicy {
    // The previous cache retried immediately. Keeping a zero interval changes
    // the owner of retry policy without adding latency to device tabs.
    interval: Duration::ZERO,
    max_retries: Some(2),
};

type Cached<T> = Option<Arc<T>>;

struct DeviceRead<T: 'static> {
    route: DeviceRoute,
    /// The query flight this read belongs to: a callback from an older flight
    /// is stale and must not touch the entry that replaced it.
    flight: u64,
    load: Load<Arc<T>>,
    query: Query<Cached<T>, WriteError>,
    _observer: Subscription,
}

/// The state entity's live device-read queries.
///
/// The maps own subscriptions, not retry counters or result caches: swr owns
/// those. `Load<T>` is only the synchronous view-model projection consumed by
/// render paths.
#[derive(Default)]
pub(crate) struct DeviceReads {
    client: Option<SwrClient>,
    runtime: Option<Arc<dyn Runtime>>,
    next_flight: u64,
    dpi: BTreeMap<DeviceKey, DeviceRead<DpiInfo>>,
    smartshift: BTreeMap<DeviceKey, DeviceRead<SmartShiftStatus>>,
    fn_lock: BTreeMap<DeviceKey, DeviceRead<FnLockState>>,
    report_rate: BTreeMap<DeviceKey, DeviceRead<ReportRateInfo>>,
    pointer_speed: BTreeMap<DeviceKey, DeviceRead<PointerSpeed>>,
    sidetone: BTreeMap<DeviceKey, DeviceRead<SidetoneLevel>>,
    microphone: BTreeMap<DeviceKey, DeviceRead<MicrophoneStatus>>,
    equalizer: BTreeMap<DeviceKey, DeviceRead<Equalizer>>,
    mic_gain: BTreeMap<DeviceKey, DeviceRead<MicGain>>,
    auto_sleep: BTreeMap<DeviceKey, DeviceRead<AutoSleep>>,
    headset_tones: BTreeMap<DeviceKey, DeviceRead<bool>>,
    eco_mode: BTreeMap<DeviceKey, DeviceRead<bool>>,
    logi_voice: BTreeMap<DeviceKey, DeviceRead<bool>>,
    logi_voice_effects: BTreeMap<DeviceKey, DeviceRead<LogiVoiceEffects>>,
    force_sensing: BTreeMap<DeviceKey, DeviceRead<ForceSensingInfo>>,
    backlight: BTreeMap<DeviceKey, DeviceRead<BacklightState>>,
    /// The backlight changes sent per keyboard, for the read on the route
    /// they went out on; cleared with that read.
    backlight_writes: BTreeMap<DeviceKey, BacklightWrites>,
    next_backlight_write: u64,
    easy_switch: BTreeMap<DeviceKey, DeviceRead<EasySwitchHosts>>,
    /// The host renames sent per device, for the read on the route they went
    /// out on; cleared with that read.
    host_renames: BTreeMap<DeviceKey, HostRenames>,
    next_host_rename: u64,
    onboard: BTreeMap<DeviceKey, DeviceRead<OnboardState>>,
}

/// The Easy-Switch host renames sent to one device that have not been
/// answered yet, the newest one that has, and the device's last reading.
/// The agent applies them one at a time in the order they were sent, so the
/// answer to one also covers every earlier rename, and none of the later
/// ones.
#[derive(Default)]
struct HostRenames {
    /// Oldest first: the number, the zero-based slot and the name.
    pending: Vec<(u64, u8, String)>,
    answered: u64,
    /// The slots as the device last reported them, without the pending names.
    reading: Option<Arc<EasySwitchHosts>>,
    /// Why the newest answered rename did not land, until another is sent or
    /// one lands.
    refused: Option<HostRenameRefusal>,
}

impl HostRenames {
    /// `hosts` as the device will hold them once the unanswered renames land:
    /// each pending name over its slot, the newer over the older.
    fn shown(&self, hosts: Arc<EasySwitchHosts>) -> Arc<EasySwitchHosts> {
        if self.pending.is_empty() {
            return hosts;
        }
        let mut shown = (*hosts).clone();
        for (_, slot, name) in &self.pending {
            if let Some(entry) = shown
                .slots
                .iter_mut()
                .find(|entry| entry.index == *slot && entry.paired)
            {
                entry.name = Some(name.clone());
            }
        }
        Arc::new(shown)
    }
}

/// The backlight changes sent to one keyboard that have not been answered
/// yet, and the newest one that has. The agent applies them one at a time in
/// the order they were sent, so the answer to one also covers every earlier
/// change, and none of the later ones.
#[derive(Default)]
struct BacklightWrites {
    /// Oldest first.
    pending: Vec<(u64, BacklightChange)>,
    answered: u64,
    /// An observed revision may be newer than an outstanding RPC's readback.
    /// Read again once local intent settles rather than trusting that reply.
    refresh_after_pending: bool,
}

impl BacklightWrites {
    /// `state` as the keyboard will hold it once the unanswered changes land.
    /// Each change sets one control, so applying again one that `state`
    /// already holds changes nothing: a reading taken after some of them
    /// landed shows the same as one taken before.
    fn shown(&self, state: Arc<BacklightState>) -> Arc<BacklightState> {
        if self.pending.is_empty() {
            return state;
        }
        let shown = self.pending.iter().fold(*state, |shown, &(_, change)| {
            if shown.accepts(change) {
                shown.changed(change)
            } else {
                shown
            }
        });
        Arc::new(shown)
    }
}

impl DeviceReads {
    /// Attach the shared cache and runtime after the GPUI app exists.
    pub(crate) fn connect(&mut self, client: SwrClient, runtime: Arc<dyn Runtime>) {
        self.client = Some(client);
        self.runtime = Some(runtime);
    }

    /// Start the DPI query unless the same device route is already subscribed.
    /// A write answers through [`Self::set_dpi_current`] with the DPI the
    /// device reports, or [`Self::refresh_dpi`] when that is not known.
    pub(crate) fn ensure_dpi(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self.dpi.get(&key).is_some_and(|read| read.route == route) {
            return;
        }
        self.remove_dpi(&key);
        let Some((client, runtime)) = self.cache() else {
            return;
        };
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(move |reply| ReadDpi { route, reply }.into(), commands)
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !dpi_error_is_permanent(error));
        let handle = client.subscribe(query_key(DPI, &key), fetcher, QueryOptions::immutable());
        read_through(&client, DPI, &key, &handle);
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), dpi_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let load = project_load(query_state.read(cx), dpi_error_is_permanent);
            if state
                .device_reads_mut()
                .update_dpi(&observed_key, flight, load)
            {
                state.apply_dpi_read(&observed_key);
                cx.emit(StateEvent::DpiChanged(observed_key.clone()));
            }
        });
        self.dpi.insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                query,
                _observer: observer,
            },
        );
    }

    /// Start an initial SmartShift query unless this route is already watched.
    pub(crate) fn ensure_smartshift(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self
            .smartshift
            .get(&key)
            .is_some_and(|read| read.route == route)
        {
            return;
        }
        self.subscribe_smartshift(key, route, None, false, commands, cx);
    }

    /// Replace the active SmartShift query with a write-confirmation read.
    pub(crate) fn confirm_smartshift(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        write_id: u64,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) -> bool {
        self.subscribe_smartshift(key, route, Some(write_id), true, commands, cx)
    }

    fn subscribe_smartshift(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        write_id: Option<u64>,
        preserve_data: bool,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) -> bool {
        let Some((client, runtime)) = self.cache() else {
            return false;
        };
        let previous = self.smartshift.remove(&key);
        let had_previous = previous.is_some();
        drop(previous);
        if had_previous && !preserve_data {
            self.clear::<SmartShiftStatus>(SMARTSHIFT, &key);
        }
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(
                    move |reply| ReadSmartShift { route, reply }.into(),
                    commands,
                )
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !smartshift_error_is_permanent(error));
        let handle = client.subscribe(
            query_key(SMARTSHIFT, &key),
            fetcher,
            QueryOptions::immutable(),
        );
        if preserve_data {
            // A confirming read keeps the optimistic write visible as stale
            // data while invalidation starts the replacement query. A read
            // already in flight may predate the write, so it is discarded
            // rather than waited for.
            client.invalidate(query_key(SMARTSHIFT, &key));
        } else {
            read_through(&client, SMARTSHIFT, &key, &handle);
        }
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), smartshift_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let query_state = query_state.read(cx);
            let settled = smartshift_read_is_settled(query_state);
            let load = project_load(query_state, smartshift_error_is_permanent);
            if state
                .device_reads_mut()
                .update_smartshift(&observed_key, flight, load)
            {
                if settled {
                    state.apply_smartshift_read(&observed_key, write_id);
                }
                cx.emit(StateEvent::SmartShiftChanged(observed_key.clone()));
            }
        });
        self.smartshift.insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                query,
                _observer: observer,
            },
        );
        true
    }

    /// Start the Fn-lock query unless the same keyboard route is already
    /// subscribed. A config write invalidates it through
    /// [`Self::refresh_fn_lock`] so the row shows what the keyboard took.
    pub(crate) fn ensure_fn_lock(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self
            .fn_lock
            .get(&key)
            .is_some_and(|read| read.route == route)
        {
            return;
        }
        self.remove_fn_lock(&key);
        let Some((client, runtime)) = self.cache() else {
            return;
        };
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(move |reply| ReadFnLock { route, reply }.into(), commands)
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !fn_lock_error_is_permanent(error));
        let handle = client.subscribe(query_key(FN_LOCK, &key), fetcher, QueryOptions::immutable());
        read_through(&client, FN_LOCK, &key, &handle);
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), fn_lock_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let load = project_load(query_state.read(cx), fn_lock_error_is_permanent);
            if state
                .device_reads_mut()
                .update_fn_lock(&observed_key, flight, load)
            {
                cx.emit(StateEvent::FnLockChanged(observed_key.clone()));
            }
        });
        self.fn_lock.insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                query,
                _observer: observer,
            },
        );
    }

    pub(crate) fn ensure_onboard(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self
            .onboard
            .get(&key)
            .is_some_and(|read| read.route == route)
        {
            return;
        }
        self.remove_onboard(&key);
        let Some((client, runtime)) = self.cache() else {
            return;
        };
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(move |reply| ReadOnboard { route, reply }.into(), commands)
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !fn_lock_error_is_permanent(error));
        let handle = client.subscribe(query_key(ONBOARD, &key), fetcher, QueryOptions::immutable());
        read_through(&client, ONBOARD, &key, &handle);
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), fn_lock_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let load = project_load(query_state.read(cx), fn_lock_error_is_permanent);
            if state
                .device_reads_mut()
                .update_onboard(&observed_key, flight, load)
            {
                cx.emit(StateEvent::OnboardChanged(observed_key.clone()));
            }
        });
        self.onboard.insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                query,
                _observer: observer,
            },
        );
    }

    pub(crate) fn refresh_onboard(&mut self, key: &DeviceKey) {
        if let Some(read) = self.onboard.get_mut(key) {
            read.query.revalidate();
        }
    }

    #[must_use]
    pub(crate) fn onboard_load(&self, key: &DeviceKey) -> Option<&OnboardLoad> {
        self.onboard.get(key).map(|read| &read.load)
    }

    /// Show `state` as `key`'s Fn-lock reading now. Used for the value the
    /// GUI just asked the keyboard to take and again for the value the
    /// keyboard echoed back. A local write supersedes a fetch still in
    /// flight, so a pre-write reading cannot land on top of it.
    pub(crate) fn set_fn_lock_ready(&mut self, key: &DeviceKey, state: FnLockState) {
        let value = Arc::new(state);
        if let Some(client) = &self.client {
            client.set::<_, Cached<FnLockState>, WriteError>(
                query_key(FN_LOCK, key),
                Some(value.clone()),
            );
        }
        if let Some(read) = self.fn_lock.get_mut(key) {
            read.load = Load::Ready(value);
        }
    }

    /// Re-read `key`'s Fn-lock from the keyboard, keeping the last value on
    /// screen while it answers. The fallback after a write the keyboard
    /// refused, when the shown value is no longer known to be its own.
    pub(crate) fn refresh_fn_lock(&mut self, key: &DeviceKey) {
        if let Some(read) = self.fn_lock.get_mut(key) {
            read.query.revalidate();
        }
    }

    /// Start the report-rate query unless the same mouse route is already
    /// subscribed. A write answers through [`Self::set_report_rate_ready`], or
    /// [`Self::refresh_report_rate`] when the mouse refused it.
    pub(crate) fn ensure_report_rate(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self
            .report_rate
            .get(&key)
            .is_some_and(|read| read.route == route)
        {
            return;
        }
        self.remove_report_rate(&key);
        let Some((client, runtime)) = self.cache() else {
            return;
        };
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(
                    move |reply| ReadReportRate { route, reply }.into(),
                    commands,
                )
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !report_rate_error_is_permanent(error));
        let handle = client.subscribe(
            query_key(REPORT_RATE, &key),
            fetcher,
            QueryOptions::immutable(),
        );
        read_through(&client, REPORT_RATE, &key, &handle);
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), report_rate_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let load = project_load(query_state.read(cx), report_rate_error_is_permanent);
            if state
                .device_reads_mut()
                .update_report_rate(&observed_key, flight, load)
            {
                cx.emit(StateEvent::ReportRateChanged(observed_key.clone()));
            }
        });
        self.report_rate.insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                query,
                _observer: observer,
            },
        );
    }

    /// Show `info` as `key`'s report-rate reading now: the rate the GUI just
    /// asked for, then what the mouse read back. Like
    /// [`Self::set_fn_lock_ready`], a local write supersedes a fetch still in
    /// flight.
    ///
    /// `route` is the connection `info` was read on. The cache entry is keyed
    /// by the mouse alone, so a write answered over a connection the mouse has
    /// since left would list the wrong connection's rates: only the read
    /// subscribed on `route` takes it. Returns whether one did.
    pub(crate) fn set_report_rate_ready(
        &mut self,
        key: &DeviceKey,
        route: &DeviceRoute,
        info: ReportRateInfo,
    ) -> bool {
        let Some(read) = self.report_rate_on(key, route) else {
            return false;
        };
        let value = Arc::new(info);
        read.load = Load::Ready(value.clone());
        if let Some(client) = &self.client {
            client.set::<_, Cached<ReportRateInfo>, WriteError>(
                query_key(REPORT_RATE, key),
                Some(value),
            );
        }
        true
    }

    /// Re-read `key`'s report rate from the mouse, keeping the last value on
    /// screen while it answers — when the read is still on `route`, the
    /// connection a refused write went out on. Returns whether it was.
    pub(crate) fn refresh_report_rate(&mut self, key: &DeviceKey, route: &DeviceRoute) -> bool {
        let Some(read) = self.report_rate_on(key, route) else {
            return false;
        };
        read.query.revalidate();
        true
    }

    /// `key`'s report-rate read, if it is subscribed on `route`.
    fn report_rate_on(
        &mut self,
        key: &DeviceKey,
        route: &DeviceRoute,
    ) -> Option<&mut DeviceRead<ReportRateInfo>> {
        self.report_rate
            .get_mut(key)
            .filter(|read| read.route == *route)
    }

    /// Retry an exhausted report-rate query.
    pub(crate) fn retry_report_rate(&mut self, key: &DeviceKey) {
        let Some(read) = self.report_rate.get_mut(key) else {
            return;
        };
        if !matches!(read.load, Load::Ready(_)) {
            read.load = Load::Loading;
        }
        read.query.revalidate();
    }

    /// `key`'s report-rate load, or `None` while nothing has subscribed to it.
    #[must_use]
    pub(crate) fn report_rate_load(&self, key: &DeviceKey) -> Option<&ReportRateLoad> {
        self.report_rate.get(key).map(|read| &read.load)
    }

    /// Start the pointer-speed query unless the same mouse route is already
    /// subscribed. A write answers through [`Self::set_pointer_speed_ready`],
    /// or [`Self::refresh_pointer_speed`] when the mouse refused it.
    pub(crate) fn ensure_pointer_speed(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self
            .pointer_speed
            .get(&key)
            .is_some_and(|read| read.route == route)
        {
            return;
        }
        self.remove_pointer_speed(&key);
        let Some((client, runtime)) = self.cache() else {
            return;
        };
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(
                    move |reply| ReadPointerSpeed { route, reply }.into(),
                    commands,
                )
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !unsupported_error_is_permanent(error));
        let handle = client.subscribe(
            query_key(POINTER_SPEED, &key),
            fetcher,
            QueryOptions::immutable(),
        );
        read_through(&client, POINTER_SPEED, &key, &handle);
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), unsupported_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let load = project_load(query_state.read(cx), unsupported_error_is_permanent);
            if state
                .device_reads_mut()
                .update_pointer_speed(&observed_key, flight, load)
            {
                cx.emit(StateEvent::PointerSpeedChanged(observed_key.clone()));
            }
        });
        self.pointer_speed.insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                query,
                _observer: observer,
            },
        );
    }

    /// Show `speed` as `key`'s pointer-speed reading now: the speed the GUI
    /// just asked for, then what the mouse read back. Like
    /// [`Self::set_fn_lock_ready`], a local write supersedes a fetch still in
    /// flight. The speed belongs to the mouse, not to the connection, so an
    /// answer from a route the mouse has since left still holds.
    pub(crate) fn set_pointer_speed_ready(&mut self, key: &DeviceKey, speed: PointerSpeed) {
        let value = Arc::new(speed);
        if let Some(client) = &self.client {
            client.set::<_, Cached<PointerSpeed>, WriteError>(
                query_key(POINTER_SPEED, key),
                Some(value.clone()),
            );
        }
        if let Some(read) = self.pointer_speed.get_mut(key) {
            read.load = Load::Ready(value);
        }
    }

    /// Re-read `key`'s pointer speed from the mouse, keeping the last value
    /// on screen while it answers. The fallback after a write the mouse
    /// refused, when the shown value is no longer known to be its own.
    pub(crate) fn refresh_pointer_speed(&mut self, key: &DeviceKey) {
        if let Some(read) = self.pointer_speed.get_mut(key) {
            read.query.revalidate();
        }
    }

    /// Retry an exhausted pointer-speed query.
    pub(crate) fn retry_pointer_speed(&mut self, key: &DeviceKey) {
        let Some(read) = self.pointer_speed.get_mut(key) else {
            return;
        };
        if !matches!(read.load, Load::Ready(_)) {
            read.load = Load::Loading;
        }
        read.query.revalidate();
    }

    /// `key`'s pointer-speed load, or `None` while nothing has subscribed to
    /// it.
    #[must_use]
    pub(crate) fn pointer_speed_load(&self, key: &DeviceKey) -> Option<&PointerSpeedLoad> {
        self.pointer_speed.get(key).map(|read| &read.load)
    }

    /// Start the sidetone query unless the same headset route is already
    /// subscribed. A write answers through [`Self::set_sidetone_ready`],
    /// or [`Self::refresh_sidetone`] when the headset refused it.
    pub(crate) fn ensure_sidetone(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self
            .sidetone
            .get(&key)
            .is_some_and(|read| read.route == route)
        {
            return;
        }
        self.remove_sidetone(&key);
        let Some((client, runtime)) = self.cache() else {
            return;
        };
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(move |reply| ReadSidetone { route, reply }.into(), commands)
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !unsupported_error_is_permanent(error));
        let handle = client.subscribe(
            query_key(SIDETONE, &key),
            fetcher,
            QueryOptions::immutable(),
        );
        read_through(&client, SIDETONE, &key, &handle);
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), unsupported_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let load = project_load(query_state.read(cx), unsupported_error_is_permanent);
            if state
                .device_reads_mut()
                .update_sidetone(&observed_key, flight, load)
            {
                cx.emit(StateEvent::SidetoneChanged(observed_key.clone()));
            }
        });
        self.sidetone.insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                query,
                _observer: observer,
            },
        );
    }

    /// Show `level` as `key`'s sidetone reading now: the level the GUI
    /// just asked for, then what the headset read back. Like
    /// [`Self::set_fn_lock_ready`], a local write supersedes a fetch still in
    /// flight. The level belongs to the headset, not to the connection, so an
    /// answer from a route the headset has since left still holds.
    pub(crate) fn set_sidetone_ready(&mut self, key: &DeviceKey, level: SidetoneLevel) {
        let value = Arc::new(level);
        if let Some(client) = &self.client {
            client.set::<_, Cached<SidetoneLevel>, WriteError>(
                query_key(SIDETONE, key),
                Some(value.clone()),
            );
        }
        if let Some(read) = self.sidetone.get_mut(key) {
            read.load = Load::Ready(value);
        }
    }

    /// Re-read `key`'s sidetone level from the headset, keeping the last value
    /// on screen while it answers: after a write the headset refused, or a
    /// change the agent announced, when the shown value is no longer known to
    /// be its own.
    pub(crate) fn refresh_sidetone(&mut self, key: &DeviceKey) {
        if let Some(read) = self.sidetone.get_mut(key) {
            read.query.revalidate();
        }
    }

    /// Retry an exhausted sidetone query.
    pub(crate) fn retry_sidetone(&mut self, key: &DeviceKey) {
        let Some(read) = self.sidetone.get_mut(key) else {
            return;
        };
        if !matches!(read.load, Load::Ready(_)) {
            read.load = Load::Loading;
        }
        read.query.revalidate();
    }

    /// `key`'s sidetone load, or `None` while nothing has subscribed to
    /// it.
    #[must_use]
    pub(crate) fn sidetone_load(&self, key: &DeviceKey) -> Option<&SidetoneLoad> {
        self.sidetone.get(key).map(|read| &read.load)
    }

    /// Start the microphone query unless the same headset route is already
    /// subscribed. It reads again every [`MICROPHONE_REFRESH`] while
    /// subscribed, so a press of the headset's mute button shows. A mute-LED
    /// write answers through [`Self::set_microphone_ready`].
    pub(crate) fn ensure_microphone(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self
            .microphone
            .get(&key)
            .is_some_and(|read| read.route == route)
        {
            return;
        }
        self.remove_microphone(&key);
        let Some((client, runtime)) = self.cache() else {
            return;
        };
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(
                    move |reply| ReadMicrophone { route, reply }.into(),
                    commands,
                )
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !unsupported_error_is_permanent(error));
        let handle = client.subscribe(
            query_key(MICROPHONE, &key),
            fetcher,
            QueryOptions {
                refresh_interval: Some(MICROPHONE_REFRESH),
                ..QueryOptions::immutable()
            },
        );
        read_through(&client, MICROPHONE, &key, &handle);
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), unsupported_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let load = project_load(query_state.read(cx), unsupported_error_is_permanent);
            if state
                .device_reads_mut()
                .update_microphone(&observed_key, flight, load)
            {
                cx.emit(StateEvent::MicrophoneChanged(observed_key.clone()));
            }
        });
        self.microphone.insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                query,
                _observer: observer,
            },
        );
    }

    /// Show `status` as `key`'s microphone reading now: the LED the GUI just
    /// asked for, then what the headset read back.
    pub(crate) fn set_microphone_ready(&mut self, key: &DeviceKey, status: MicrophoneStatus) {
        let value = Arc::new(status);
        if let Some(client) = &self.client {
            client.set::<_, Cached<MicrophoneStatus>, WriteError>(
                query_key(MICROPHONE, key),
                Some(value.clone()),
            );
        }
        if let Some(read) = self.microphone.get_mut(key) {
            read.load = Load::Ready(value);
        }
    }

    /// Start the equalizer query unless the same headset route is already
    /// subscribed. A write answers through [`Self::set_equalizer_ready`], or
    /// [`Self::refresh_equalizer`] when the headset refused it.
    pub(crate) fn ensure_equalizer(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self
            .equalizer
            .get(&key)
            .is_some_and(|read| read.route == route)
        {
            return;
        }
        self.remove_equalizer(&key);
        let Some((client, runtime)) = self.cache() else {
            return;
        };
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(move |reply| ReadEqualizer { route, reply }.into(), commands)
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !unsupported_error_is_permanent(error));
        let handle = client.subscribe(
            query_key(EQUALIZER, &key),
            fetcher,
            QueryOptions::immutable(),
        );
        read_through(&client, EQUALIZER, &key, &handle);
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), unsupported_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let load = project_load(query_state.read(cx), unsupported_error_is_permanent);
            if state
                .device_reads_mut()
                .update_equalizer(&observed_key, flight, load)
            {
                cx.emit(StateEvent::EqualizerChanged(observed_key.clone()));
            }
        });
        self.equalizer.insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                query,
                _observer: observer,
            },
        );
    }

    /// Show `equalizer` as `key`'s equalizer reading now: the curve the GUI
    /// just asked for, then what the headset read back.
    pub(crate) fn set_equalizer_ready(&mut self, key: &DeviceKey, equalizer: Equalizer) {
        let value = Arc::new(equalizer);
        if let Some(client) = &self.client {
            client.set::<_, Cached<Equalizer>, WriteError>(
                query_key(EQUALIZER, key),
                Some(value.clone()),
            );
        }
        if let Some(read) = self.equalizer.get_mut(key) {
            read.load = Load::Ready(value);
        }
    }

    /// Re-read `key`'s equalizer, keeping the last value on screen while it
    /// answers.
    pub(crate) fn refresh_equalizer(&mut self, key: &DeviceKey) {
        if let Some(read) = self.equalizer.get_mut(key) {
            read.query.revalidate();
        }
    }

    /// Retry an exhausted equalizer query.
    pub(crate) fn retry_equalizer(&mut self, key: &DeviceKey) {
        let Some(read) = self.equalizer.get_mut(key) else {
            return;
        };
        if !matches!(read.load, Load::Ready(_)) {
            read.load = Load::Loading;
        }
        read.query.revalidate();
    }

    /// `key`'s equalizer load, or `None` while nothing has subscribed to it.
    #[must_use]
    pub(crate) fn equalizer_load(&self, key: &DeviceKey) -> Option<&EqualizerLoad> {
        self.equalizer.get(key).map(|read| &read.load)
    }

    /// Start the microphone-gain query unless the same headset route is already
    /// subscribed. A write answers through [`Self::set_mic_gain_ready`], or
    /// [`Self::refresh_mic_gain`] when the headset refused it.
    pub(crate) fn ensure_mic_gain(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self
            .mic_gain
            .get(&key)
            .is_some_and(|read| read.route == route)
        {
            return;
        }
        self.remove_mic_gain(&key);
        let Some((client, runtime)) = self.cache() else {
            return;
        };
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(move |reply| ReadMicGain { route, reply }.into(), commands)
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !unsupported_error_is_permanent(error));
        let handle = client.subscribe(
            query_key(MIC_GAIN, &key),
            fetcher,
            QueryOptions::immutable(),
        );
        read_through(&client, MIC_GAIN, &key, &handle);
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), unsupported_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let load = project_load(query_state.read(cx), unsupported_error_is_permanent);
            if state
                .device_reads_mut()
                .update_mic_gain(&observed_key, flight, load)
            {
                cx.emit(StateEvent::MicGainChanged(observed_key.clone()));
            }
        });
        self.mic_gain.insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                query,
                _observer: observer,
            },
        );
    }

    /// Show `mic_gain` as `key`'s microphone-gain reading now: the gain the
    /// GUI just asked for, then what the headset read back.
    pub(crate) fn set_mic_gain_ready(&mut self, key: &DeviceKey, mic_gain: MicGain) {
        let value = Arc::new(mic_gain);
        if let Some(client) = &self.client {
            client.set::<_, Cached<MicGain>, WriteError>(
                query_key(MIC_GAIN, key),
                Some(value.clone()),
            );
        }
        if let Some(read) = self.mic_gain.get_mut(key) {
            read.load = Load::Ready(value);
        }
    }

    /// Re-read `key`'s microphone gain, keeping the last value on screen while it
    /// answers.
    pub(crate) fn refresh_mic_gain(&mut self, key: &DeviceKey) {
        if let Some(read) = self.mic_gain.get_mut(key) {
            read.query.revalidate();
        }
    }

    /// Retry an exhausted microphone-gain query.
    pub(crate) fn retry_mic_gain(&mut self, key: &DeviceKey) {
        let Some(read) = self.mic_gain.get_mut(key) else {
            return;
        };
        if !matches!(read.load, Load::Ready(_)) {
            read.load = Load::Loading;
        }
        read.query.revalidate();
    }

    /// `key`'s microphone gain load, or `None` while nothing has subscribed to it.
    #[must_use]
    pub(crate) fn mic_gain_load(&self, key: &DeviceKey) -> Option<&MicGainLoad> {
        self.mic_gain.get(key).map(|read| &read.load)
    }

    /// Start the auto-sleep query unless the same headset route is already
    /// subscribed. A write answers through [`Self::set_auto_sleep_ready`], or
    /// [`Self::refresh_auto_sleep`] when the headset refused it.
    pub(crate) fn ensure_auto_sleep(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self
            .auto_sleep
            .get(&key)
            .is_some_and(|read| read.route == route)
        {
            return;
        }
        self.remove_auto_sleep(&key);
        let Some((client, runtime)) = self.cache() else {
            return;
        };
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(move |reply| ReadAutoSleep { route, reply }.into(), commands)
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !unsupported_error_is_permanent(error));
        let handle = client.subscribe(
            query_key(AUTO_SLEEP, &key),
            fetcher,
            QueryOptions::immutable(),
        );
        read_through(&client, AUTO_SLEEP, &key, &handle);
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), unsupported_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let load = project_load(query_state.read(cx), unsupported_error_is_permanent);
            if state
                .device_reads_mut()
                .update_auto_sleep(&observed_key, flight, load)
            {
                cx.emit(StateEvent::AutoSleepChanged(observed_key.clone()));
            }
        });
        self.auto_sleep.insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                query,
                _observer: observer,
            },
        );
    }

    /// Show `auto_sleep` as `key`'s auto-sleep reading now: the timeout the
    /// GUI just asked for, then what the headset read back.
    pub(crate) fn set_auto_sleep_ready(&mut self, key: &DeviceKey, auto_sleep: AutoSleep) {
        let value = Arc::new(auto_sleep);
        if let Some(client) = &self.client {
            client.set::<_, Cached<AutoSleep>, WriteError>(
                query_key(AUTO_SLEEP, key),
                Some(value.clone()),
            );
        }
        if let Some(read) = self.auto_sleep.get_mut(key) {
            read.load = Load::Ready(value);
        }
    }

    /// Re-read `key`'s auto-sleep timeout, keeping the last value on screen while it
    /// answers.
    pub(crate) fn refresh_auto_sleep(&mut self, key: &DeviceKey) {
        if let Some(read) = self.auto_sleep.get_mut(key) {
            read.query.revalidate();
        }
    }

    /// Retry an exhausted auto-sleep query.
    pub(crate) fn retry_auto_sleep(&mut self, key: &DeviceKey) {
        let Some(read) = self.auto_sleep.get_mut(key) else {
            return;
        };
        if !matches!(read.load, Load::Ready(_)) {
            read.load = Load::Loading;
        }
        read.query.revalidate();
    }

    /// `key`'s auto-sleep timeout load, or `None` while nothing has subscribed to it.
    #[must_use]
    pub(crate) fn auto_sleep_load(&self, key: &DeviceKey) -> Option<&AutoSleepLoad> {
        self.auto_sleep.get(key).map(|read| &read.load)
    }

    /// Start the headset-tones query unless the same headset route is already
    /// subscribed. A write answers through [`Self::set_headset_tones_ready`], or
    /// [`Self::refresh_headset_tones`] when the headset refused it.
    pub(crate) fn ensure_headset_tones(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self
            .headset_tones
            .get(&key)
            .is_some_and(|read| read.route == route)
        {
            return;
        }
        self.remove_headset_tones(&key);
        let Some((client, runtime)) = self.cache() else {
            return;
        };
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(
                    move |reply| ReadHeadsetTones { route, reply }.into(),
                    commands,
                )
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !unsupported_error_is_permanent(error));
        let handle = client.subscribe(
            query_key(HEADSET_TONES, &key),
            fetcher,
            QueryOptions::immutable(),
        );
        read_through(&client, HEADSET_TONES, &key, &handle);
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), unsupported_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let load = project_load(query_state.read(cx), unsupported_error_is_permanent);
            if state
                .device_reads_mut()
                .update_headset_tones(&observed_key, flight, load)
            {
                cx.emit(StateEvent::HeadsetTonesChanged(observed_key.clone()));
            }
        });
        self.headset_tones.insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                query,
                _observer: observer,
            },
        );
    }

    /// Show `headset_tones` as `key`'s tones reading now: the switch the GUI
    /// just flipped, then what the headset read back.
    pub(crate) fn set_headset_tones_ready(&mut self, key: &DeviceKey, headset_tones: bool) {
        let value = Arc::new(headset_tones);
        if let Some(client) = &self.client {
            client.set::<_, Cached<bool>, WriteError>(
                query_key(HEADSET_TONES, key),
                Some(value.clone()),
            );
        }
        if let Some(read) = self.headset_tones.get_mut(key) {
            read.load = Load::Ready(value);
        }
    }

    /// Re-read `key`'s tones, keeping the last value on screen while it
    /// answers.
    pub(crate) fn refresh_headset_tones(&mut self, key: &DeviceKey) {
        if let Some(read) = self.headset_tones.get_mut(key) {
            read.query.revalidate();
        }
    }

    /// Retry an exhausted headset-tones query.
    pub(crate) fn retry_headset_tones(&mut self, key: &DeviceKey) {
        let Some(read) = self.headset_tones.get_mut(key) else {
            return;
        };
        if !matches!(read.load, Load::Ready(_)) {
            read.load = Load::Loading;
        }
        read.query.revalidate();
    }

    /// `key`'s tones load, or `None` while nothing has subscribed to it.
    #[must_use]
    pub(crate) fn headset_tones_load(&self, key: &DeviceKey) -> Option<&HeadsetTonesLoad> {
        self.headset_tones.get(key).map(|read| &read.load)
    }

    /// Start the eco-mode query unless the same headset route is already
    /// subscribed. A write answers through [`Self::set_eco_mode_ready`], or
    /// [`Self::refresh_eco_mode`] when the headset refused it.
    pub(crate) fn ensure_eco_mode(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self
            .eco_mode
            .get(&key)
            .is_some_and(|read| read.route == route)
        {
            return;
        }
        self.remove_eco_mode(&key);
        let Some((client, runtime)) = self.cache() else {
            return;
        };
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(move |reply| ReadEcoMode { route, reply }.into(), commands)
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !unsupported_error_is_permanent(error));
        let handle = client.subscribe(
            query_key(ECO_MODE, &key),
            fetcher,
            QueryOptions::immutable(),
        );
        read_through(&client, ECO_MODE, &key, &handle);
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), unsupported_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let load = project_load(query_state.read(cx), unsupported_error_is_permanent);
            if state
                .device_reads_mut()
                .update_eco_mode(&observed_key, flight, load)
            {
                cx.emit(StateEvent::EcoModeChanged(observed_key.clone()));
            }
        });
        self.eco_mode.insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                query,
                _observer: observer,
            },
        );
    }

    /// Show `eco_mode` as `key`'s eco mode reading now: the switch the GUI
    /// just flipped, as the headset accepted it, then what the headset read back.
    pub(crate) fn set_eco_mode_ready(&mut self, key: &DeviceKey, eco_mode: bool) {
        let value = Arc::new(eco_mode);
        if let Some(client) = &self.client {
            client
                .set::<_, Cached<bool>, WriteError>(query_key(ECO_MODE, key), Some(value.clone()));
        }
        if let Some(read) = self.eco_mode.get_mut(key) {
            read.load = Load::Ready(value);
        }
    }

    /// Re-read `key`'s eco mode, keeping the last value on screen while it
    /// answers.
    pub(crate) fn refresh_eco_mode(&mut self, key: &DeviceKey) {
        if let Some(read) = self.eco_mode.get_mut(key) {
            read.query.revalidate();
        }
    }

    /// Retry an exhausted eco-mode query.
    pub(crate) fn retry_eco_mode(&mut self, key: &DeviceKey) {
        let Some(read) = self.eco_mode.get_mut(key) else {
            return;
        };
        if !matches!(read.load, Load::Ready(_)) {
            read.load = Load::Loading;
        }
        read.query.revalidate();
    }

    /// `key`'s eco mode load, or `None` while nothing has subscribed to it.
    #[must_use]
    pub(crate) fn eco_mode_load(&self, key: &DeviceKey) -> Option<&EcoModeLoad> {
        self.eco_mode.get(key).map(|read| &read.load)
    }

    /// Start the logi-voice query unless the same headset route is already
    /// subscribed. A write answers through [`Self::set_logi_voice_ready`], or
    /// [`Self::refresh_logi_voice`] when the headset refused it.
    pub(crate) fn ensure_logi_voice(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self
            .logi_voice
            .get(&key)
            .is_some_and(|read| read.route == route)
        {
            return;
        }
        self.remove_logi_voice(&key);
        let Some((client, runtime)) = self.cache() else {
            return;
        };
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(move |reply| ReadLogiVoice { route, reply }.into(), commands)
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !unsupported_error_is_permanent(error));
        let handle = client.subscribe(
            query_key(LOGI_VOICE, &key),
            fetcher,
            QueryOptions::immutable(),
        );
        read_through(&client, LOGI_VOICE, &key, &handle);
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), unsupported_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let load = project_load(query_state.read(cx), unsupported_error_is_permanent);
            if state
                .device_reads_mut()
                .update_logi_voice(&observed_key, flight, load)
            {
                cx.emit(StateEvent::LogiVoiceChanged(observed_key.clone()));
            }
        });
        self.logi_voice.insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                query,
                _observer: observer,
            },
        );
    }

    /// Show `logi_voice` as `key`'s LOGI VOICE reading now: the switch the GUI
    /// just flipped, then what the headset read back.
    pub(crate) fn set_logi_voice_ready(&mut self, key: &DeviceKey, logi_voice: bool) {
        let value = Arc::new(logi_voice);
        if let Some(client) = &self.client {
            client.set::<_, Cached<bool>, WriteError>(
                query_key(LOGI_VOICE, key),
                Some(value.clone()),
            );
        }
        if let Some(read) = self.logi_voice.get_mut(key) {
            read.load = Load::Ready(value);
        }
    }

    /// Re-read `key`'s LOGI VOICE, keeping the last value on screen while it
    /// answers.
    pub(crate) fn refresh_logi_voice(&mut self, key: &DeviceKey) {
        if let Some(read) = self.logi_voice.get_mut(key) {
            read.query.revalidate();
        }
    }

    /// Retry an exhausted logi-voice query.
    pub(crate) fn retry_logi_voice(&mut self, key: &DeviceKey) {
        let Some(read) = self.logi_voice.get_mut(key) else {
            return;
        };
        if !matches!(read.load, Load::Ready(_)) {
            read.load = Load::Loading;
        }
        read.query.revalidate();
    }

    /// `key`'s LOGI VOICE load, or `None` while nothing has subscribed to it.
    #[must_use]
    pub(crate) fn logi_voice_load(&self, key: &DeviceKey) -> Option<&LogiVoiceLoad> {
        self.logi_voice.get(key).map(|read| &read.load)
    }

    /// Start the LOGI VOICE effects query unless the same headset route is already
    /// subscribed. A write answers through [`Self::set_logi_voice_effects_ready`], or
    /// [`Self::refresh_logi_voice_effects`] when the headset refused it.
    pub(crate) fn ensure_logi_voice_effects(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self
            .logi_voice_effects
            .get(&key)
            .is_some_and(|read| read.route == route)
        {
            return;
        }
        self.remove_logi_voice_effects(&key);
        let Some((client, runtime)) = self.cache() else {
            return;
        };
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(
                    move |reply| ReadLogiVoiceEffects { route, reply }.into(),
                    commands,
                )
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !unsupported_error_is_permanent(error));
        let handle = client.subscribe(
            query_key(LOGI_VOICE_EFFECTS, &key),
            fetcher,
            QueryOptions::immutable(),
        );
        read_through(&client, LOGI_VOICE_EFFECTS, &key, &handle);
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), unsupported_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let load = project_load(query_state.read(cx), unsupported_error_is_permanent);
            if state
                .device_reads_mut()
                .update_logi_voice_effects(&observed_key, flight, load)
            {
                cx.emit(StateEvent::LogiVoiceEffectsChanged(observed_key.clone()));
            }
        });
        self.logi_voice_effects.insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                query,
                _observer: observer,
            },
        );
    }

    /// Show `logi_voice_effects` as `key`'s LOGI VOICE effects reading now:
    /// the switch the GUI just flipped, then what the headset read back.
    pub(crate) fn set_logi_voice_effects_ready(
        &mut self,
        key: &DeviceKey,
        logi_voice_effects: LogiVoiceEffects,
    ) {
        let value = Arc::new(logi_voice_effects);
        if let Some(client) = &self.client {
            client.set::<_, Cached<LogiVoiceEffects>, WriteError>(
                query_key(LOGI_VOICE_EFFECTS, key),
                Some(value.clone()),
            );
        }
        if let Some(read) = self.logi_voice_effects.get_mut(key) {
            read.load = Load::Ready(value);
        }
    }

    /// Re-read `key`'s LOGI VOICE effects, keeping the last values on screen
    /// while it answers.
    pub(crate) fn refresh_logi_voice_effects(&mut self, key: &DeviceKey) {
        if let Some(read) = self.logi_voice_effects.get_mut(key) {
            read.query.revalidate();
        }
    }

    /// Retry an exhausted LOGI VOICE effects query.
    pub(crate) fn retry_logi_voice_effects(&mut self, key: &DeviceKey) {
        let Some(read) = self.logi_voice_effects.get_mut(key) else {
            return;
        };
        if !matches!(read.load, Load::Ready(_)) {
            read.load = Load::Loading;
        }
        read.query.revalidate();
    }

    /// `key`'s LOGI VOICE effects load, or `None` while nothing has subscribed to it.
    #[must_use]
    pub(crate) fn logi_voice_effects_load(&self, key: &DeviceKey) -> Option<&LogiVoiceEffectsLoad> {
        self.logi_voice_effects.get(key).map(|read| &read.load)
    }

    /// Re-read what `key`'s headset stores of its microphone gain,
    /// auto-sleep timeout, tones, eco mode, LOGI VOICE and its effects,
    /// keeping the last values on screen. An eco-mode switch is confirmed here: the headset restarts
    /// after it, so its state is read once the headset is back.
    pub(crate) fn refresh_headset_settings(&mut self, key: &DeviceKey) {
        self.refresh_mic_gain(key);
        self.refresh_auto_sleep(key);
        self.refresh_headset_tones(key);
        self.refresh_eco_mode(key);
        self.refresh_logi_voice(key);
        self.refresh_logi_voice_effects(key);
    }

    /// Drop every microphone query but `keep`'s, so only the headset on
    /// screen, while it is online, is read every [`MICROPHONE_REFRESH`].
    pub(crate) fn retain_microphone(&mut self, keep: Option<&DeviceKey>) {
        let dropped: Vec<_> = self
            .microphone
            .keys()
            .filter(|key| Some(*key) != keep)
            .cloned()
            .collect();
        for key in dropped {
            self.remove_microphone(&key);
        }
    }

    /// Re-read `key`'s microphone, keeping the last value on screen while it
    /// answers.
    pub(crate) fn refresh_microphone(&mut self, key: &DeviceKey) {
        if let Some(read) = self.microphone.get_mut(key) {
            read.query.revalidate();
        }
    }

    /// Retry an exhausted microphone query.
    pub(crate) fn retry_microphone(&mut self, key: &DeviceKey) {
        let Some(read) = self.microphone.get_mut(key) else {
            return;
        };
        if !matches!(read.load, Load::Ready(_)) {
            read.load = Load::Loading;
        }
        read.query.revalidate();
    }

    /// `key`'s microphone load, or `None` while nothing has subscribed to it.
    #[must_use]
    pub(crate) fn microphone_load(&self, key: &DeviceKey) -> Option<&MicrophoneLoad> {
        self.microphone.get(key).map(|read| &read.load)
    }

    /// Start the press-force query unless the same device route is already
    /// subscribed. A write answers through [`Self::set_force_sensing_ready`],
    /// or [`Self::refresh_force_sensing`] when the device refused it.
    pub(crate) fn ensure_force_sensing(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self
            .force_sensing
            .get(&key)
            .is_some_and(|read| read.route == route)
        {
            return;
        }
        self.remove_force_sensing(&key);
        let Some((client, runtime)) = self.cache() else {
            return;
        };
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(
                    move |reply| ReadForceSensing { route, reply }.into(),
                    commands,
                )
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !unsupported_error_is_permanent(error));
        let handle = client.subscribe(
            query_key(FORCE_SENSING, &key),
            fetcher,
            QueryOptions::immutable(),
        );
        read_through(&client, FORCE_SENSING, &key, &handle);
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), unsupported_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let load = project_load(query_state.read(cx), unsupported_error_is_permanent);
            if state
                .device_reads_mut()
                .update_force_sensing(&observed_key, flight, load)
            {
                cx.emit(StateEvent::ForceSensingChanged(observed_key.clone()));
            }
        });
        self.force_sensing.insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                query,
                _observer: observer,
            },
        );
    }

    /// Show `info` as `key`'s press-force reading now: the force the GUI
    /// just asked for, then what the device read back. Like
    /// [`Self::set_pointer_speed_ready`], a local write supersedes a fetch
    /// still in flight, and an answer from a route the device has since left
    /// still holds: the force belongs to the device, not to the connection.
    pub(crate) fn set_force_sensing_ready(&mut self, key: &DeviceKey, info: ForceSensingInfo) {
        let value = Arc::new(info);
        if let Some(client) = &self.client {
            client.set::<_, Cached<ForceSensingInfo>, WriteError>(
                query_key(FORCE_SENSING, key),
                Some(value.clone()),
            );
        }
        if let Some(read) = self.force_sensing.get_mut(key) {
            read.load = Load::Ready(value);
        }
    }

    /// Re-read `key`'s press force from the device, keeping the last value
    /// on screen while it answers. The fallback after a write the device
    /// refused, when the shown value is no longer known to be its own.
    pub(crate) fn refresh_force_sensing(&mut self, key: &DeviceKey) {
        if let Some(read) = self.force_sensing.get_mut(key) {
            read.query.revalidate();
        }
    }

    /// Retry an exhausted press-force query.
    pub(crate) fn retry_force_sensing(&mut self, key: &DeviceKey) {
        let Some(read) = self.force_sensing.get_mut(key) else {
            return;
        };
        if !matches!(read.load, Load::Ready(_)) {
            read.load = Load::Loading;
        }
        read.query.revalidate();
    }

    /// `key`'s press-force load, or `None` while nothing has subscribed to
    /// it.
    #[must_use]
    pub(crate) fn force_sensing_load(&self, key: &DeviceKey) -> Option<&ForceSensingLoad> {
        self.force_sensing.get(key).map(|read| &read.load)
    }

    /// Start the backlight query unless the same keyboard route is already
    /// subscribed. A change goes out through [`Self::begin_backlight_write`]
    /// and is answered through [`Self::finish_backlight_write`].
    pub(crate) fn ensure_backlight(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self
            .backlight
            .get(&key)
            .is_some_and(|read| read.route == route)
        {
            return;
        }
        self.remove_backlight(&key);
        let Some((client, runtime)) = self.cache() else {
            return;
        };
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(move |reply| ReadBacklight { route, reply }.into(), commands)
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !unsupported_error_is_permanent(error));
        let handle = client.subscribe(
            query_key(BACKLIGHT, &key),
            fetcher,
            QueryOptions::immutable(),
        );
        read_through(&client, BACKLIGHT, &key, &handle);
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), unsupported_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let load = project_load(query_state.read(cx), unsupported_error_is_permanent);
            if state
                .device_reads_mut()
                .update_backlight(&observed_key, flight, load)
            {
                cx.emit(StateEvent::BacklightChanged(observed_key.clone()));
            }
        });
        self.backlight.insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                query,
                _observer: observer,
            },
        );
    }

    /// Show `shown` — what is shown now with `change` applied — as `key`'s
    /// backlight while `change` is written, and number the write. A local
    /// write supersedes a fetch still in flight. `None` when no read is
    /// subscribed on `route`, the connection the change goes out on: there is
    /// then nothing to show it on or to match its answer to.
    ///
    /// Until its answer arrives, `change` stays applied over every reading
    /// that comes in — the answer to an earlier change, or a re-read after
    /// the keyboard reported a change of its own — so a quick second click is
    /// neither hidden nor taken for a click on what is already shown.
    pub(crate) fn begin_backlight_write(
        &mut self,
        key: &DeviceKey,
        route: &DeviceRoute,
        change: BacklightChange,
        shown: BacklightState,
    ) -> Option<u64> {
        let read = self
            .backlight
            .get_mut(key)
            .filter(|read| read.route == *route)?;
        let value = Arc::new(shown);
        read.load = Load::Ready(value.clone());
        self.next_backlight_write += 1;
        let write = self.next_backlight_write;
        self.backlight_writes
            .entry(key.clone())
            .or_default()
            .pending
            .push((write, change));
        if let Some(client) = &self.client {
            client.set::<_, Cached<BacklightState>, WriteError>(
                query_key(BACKLIGHT, key),
                Some(value),
            );
        }
        Some(write)
    }

    /// The keyboard's answer to change `write`, which went out on `route`:
    /// its `read_back`, shown with the changes sent after `write` still
    /// applied, or — `None`, when it refused or could not be reached — a
    /// re-read, with the last value on screen while it answers.
    ///
    /// Like [`Self::set_report_rate_ready`], only the read subscribed on
    /// `route` takes the answer, and an answer older than one already taken
    /// is dropped: it says nothing the newer one did not. A settings revision
    /// received during local writes requires a fresh read after the last
    /// reply: that reply may predate another client's write. Returns whether
    /// the answer was taken.
    pub(crate) fn finish_backlight_write(
        &mut self,
        key: &DeviceKey,
        route: &DeviceRoute,
        write: u64,
        read_back: Option<BacklightState>,
    ) -> bool {
        let Some(read) = self
            .backlight
            .get_mut(key)
            .filter(|read| read.route == *route)
        else {
            return false;
        };
        let writes = self.backlight_writes.entry(key.clone()).or_default();
        if write <= writes.answered {
            return false;
        }
        writes.answered = write;
        writes.pending.retain(|&(pending, _)| pending > write);
        if writes.pending.is_empty() && std::mem::take(&mut writes.refresh_after_pending) {
            if let Some(client) = &self.client {
                client.invalidate(query_key(BACKLIGHT, key));
            }
            return true;
        }
        match read_back {
            Some(state) => {
                let value = Arc::new(state);
                read.load = Load::Ready(writes.shown(value.clone()));
                if let Some(client) = &self.client {
                    client.set::<_, Cached<BacklightState>, WriteError>(
                        query_key(BACKLIGHT, key),
                        Some(value),
                    );
                }
            }
            None => read.query.revalidate(),
        }
        true
    }

    /// Retry an exhausted backlight query.
    pub(crate) fn retry_backlight(&mut self, key: &DeviceKey) {
        let Some(read) = self.backlight.get_mut(key) else {
            return;
        };
        if !matches!(read.load, Load::Ready(_)) {
            read.load = Load::Loading;
        }
        read.query.revalidate();
    }

    /// `key`'s backlight load, or `None` while nothing has subscribed to it.
    #[must_use]
    pub(crate) fn backlight_load(&self, key: &DeviceKey) -> Option<&BacklightLoad> {
        self.backlight.get(key).map(|read| &read.load)
    }

    /// Start the Easy-Switch host query unless the same device route is
    /// already subscribed. A rename goes out through
    /// [`Self::begin_host_rename`] and is answered through
    /// [`Self::finish_host_rename`].
    pub(crate) fn ensure_easy_switch(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if self
            .easy_switch
            .get(&key)
            .is_some_and(|read| read.route == route)
        {
            return;
        }
        self.remove_easy_switch(&key);
        let Some((client, runtime)) = self.cache() else {
            return;
        };
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| {
                let commands = commands.clone();
                let route = fetch_route.clone();
                read_ipc(
                    move |reply| ReadEasySwitchHosts { route, reply }.into(),
                    commands,
                )
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !easy_switch_error_is_permanent(error));
        let handle = client.subscribe(
            query_key(EASY_SWITCH, &key),
            fetcher,
            QueryOptions::immutable(),
        );
        read_through(&client, EASY_SWITCH, &key, &handle);
        let query = Query::new(&client, handle, cx);
        let load = project_load(query.read(cx), easy_switch_error_is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let load = project_load(query_state.read(cx), easy_switch_error_is_permanent);
            if state
                .device_reads_mut()
                .update_easy_switch(&observed_key, flight, load)
            {
                cx.emit(StateEvent::EasySwitchChanged(observed_key.clone()));
            }
        });
        self.easy_switch.insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                query,
                _observer: observer,
            },
        );
    }

    /// Show `name` on `key`'s Easy-Switch `slot` while it is written, and
    /// number the rename. `None` when no reading is subscribed on `route`,
    /// the connection the rename goes out on: there is then nothing to show
    /// it on or to match its answer to.
    ///
    /// Until its answer arrives, `name` stays shown over every reading that
    /// comes in, so the answer to an earlier rename cannot hide a later one.
    pub(crate) fn begin_host_rename(
        &mut self,
        key: &DeviceKey,
        route: &DeviceRoute,
        slot: u8,
        name: &str,
    ) -> Option<u64> {
        let read = self
            .easy_switch
            .get_mut(key)
            .filter(|read| read.route == *route)?;
        let Load::Ready(shown) = &read.load else {
            return None;
        };
        let renames = self.host_renames.entry(key.clone()).or_default();
        if renames.pending.is_empty() {
            renames.reading = Some(shown.clone());
        }
        self.next_host_rename += 1;
        let write = self.next_host_rename;
        renames.pending.push((write, slot, name.to_owned()));
        renames.refused = None;
        if let Some(reading) = renames.reading.clone() {
            read.load = Load::Ready(renames.shown(reading));
        }
        Some(write)
    }

    /// The device's answer to rename `write`, which went out on `route`: the
    /// slots it reads back, shown with the renames sent after `write` still
    /// applied, or — when it refused or could not be reached — the refusal,
    /// kept for the card, and a re-read, with the last reading on screen
    /// while it answers.
    ///
    /// Like [`Self::finish_backlight_write`], only the read subscribed on
    /// `route` takes the answer, and an answer older than one already taken
    /// is dropped. Returns whether the answer was taken.
    pub(crate) fn finish_host_rename(
        &mut self,
        key: &DeviceKey,
        route: &DeviceRoute,
        write: u64,
        result: Result<EasySwitchHosts, WriteError>,
    ) -> bool {
        let Some(read) = self
            .easy_switch
            .get_mut(key)
            .filter(|read| read.route == *route)
        else {
            return false;
        };
        let renames = self.host_renames.entry(key.clone()).or_default();
        if write <= renames.answered {
            return false;
        }
        renames.answered = write;
        let slot = renames
            .pending
            .iter()
            .find(|&&(pending, ..)| pending == write)
            .map(|&(_, slot, _)| slot);
        renames.pending.retain(|&(pending, ..)| pending > write);
        match result {
            Ok(hosts) => {
                renames.refused = None;
                let value = Arc::new(hosts);
                renames.reading = Some(value.clone());
                read.load = Load::Ready(renames.shown(value.clone()));
                if let Some(client) = &self.client {
                    client.set::<_, Cached<EasySwitchHosts>, WriteError>(
                        query_key(EASY_SWITCH, key),
                        Some(value),
                    );
                }
            }
            Err(error) => {
                renames.refused = slot.map(|slot| HostRenameRefusal { slot, error });
                if let Some(reading) = renames.reading.clone() {
                    read.load = Load::Ready(renames.shown(reading));
                }
                read.query.revalidate();
            }
        }
        true
    }

    /// Why `key`'s newest answered host rename did not land, while no rename
    /// has been sent or landed since.
    #[must_use]
    pub(crate) fn host_rename_refusal(&self, key: &DeviceKey) -> Option<&HostRenameRefusal> {
        self.host_renames
            .get(key)
            .and_then(|renames| renames.refused.as_ref())
    }

    /// Retry an exhausted Easy-Switch host query.
    pub(crate) fn retry_easy_switch(&mut self, key: &DeviceKey) {
        let Some(read) = self.easy_switch.get_mut(key) else {
            return;
        };
        if !matches!(read.load, Load::Ready(_)) {
            read.load = Load::Loading;
        }
        read.query.revalidate();
    }

    /// `key`'s Easy-Switch load, or `None` while nothing has subscribed to it.
    #[must_use]
    pub(crate) fn easy_switch_load(&self, key: &DeviceKey) -> Option<&EasySwitchLoad> {
        self.easy_switch.get(key).map(|read| &read.load)
    }

    /// Re-read `key`'s settings after the device or agent announced a change,
    /// keeping the shown values while it answers. Covers the settings
    /// such a report can concern — DPI, Fn lock, report rate, backlight,
    /// sidetone and the SmartShift wheel mode (see
    /// [`PairedDevice::settings_revision`]); a read nothing subscribed to
    /// stays unsubscribed.
    ///
    /// [`PairedDevice::settings_revision`]: openlogi_core::device::PairedDevice::settings_revision
    pub(crate) fn revalidate_device_settings(&mut self, key: &DeviceKey) {
        if let Some(read) = self.dpi.get_mut(key) {
            read.query.revalidate();
        }
        if self.smartshift.contains_key(key)
            && let Some(client) = &self.client
        {
            // A SmartShift read already in flight may predate the change, so
            // it is discarded rather than joined. The shown mode stays until
            // the new read answers.
            client.invalidate(query_key(SMARTSHIFT, key));
        }
        self.refresh_fn_lock(key);
        self.refresh_sidetone(key);
        if let Some(read) = self.report_rate.get_mut(key) {
            read.query.revalidate();
        }
        if self.backlight.contains_key(key) {
            if let Some(writes) = self.backlight_writes.get_mut(key)
                && !writes.pending.is_empty()
            {
                writes.refresh_after_pending = true;
            }
            if let Some(client) = &self.client {
                // Do not join a read begun before this revision. Its answer
                // predates the device change, even when it arrives later.
                client.invalidate(query_key(BACKLIGHT, key));
            }
        }
    }

    /// `key`'s Fn-lock load, or `None` while nothing has subscribed to it.
    #[must_use]
    pub(crate) fn fn_lock_load(&self, key: &DeviceKey) -> Option<&FnLockLoad> {
        self.fn_lock.get(key).map(|read| &read.load)
    }

    /// `key`'s DPI load, or `None` while nothing has subscribed to it.
    #[must_use]
    pub(crate) fn dpi_load(&self, key: &DeviceKey) -> Option<&DpiLoad> {
        self.dpi.get(key).map(|read| &read.load)
    }

    /// `key`'s SmartShift load, or `None` while nothing has subscribed to it.
    #[must_use]
    pub(crate) fn smartshift_load(&self, key: &DeviceKey) -> Option<&SmartShiftLoad> {
        self.smartshift.get(key).map(|read| &read.load)
    }

    /// Retry an exhausted DPI query without changing its registered fetcher.
    pub(crate) fn retry_dpi(&mut self, key: &DeviceKey) {
        let Some(read) = self.dpi.get_mut(key) else {
            return;
        };
        if !matches!(read.load, Load::Ready(_)) {
            read.load = Load::Loading;
        }
        read.query.revalidate();
    }

    /// Show `current` as `key`'s DPI reading now: the value the device
    /// reported after a write. Like [`Self::set_fn_lock_ready`], a local
    /// write supersedes a fetch still in flight. Only a ready reading takes
    /// it, because the supported values come from the device's own read.
    pub(crate) fn set_dpi_current(&mut self, key: &DeviceKey, current: Dpi) {
        let Some(read) = self.dpi.get_mut(key) else {
            return;
        };
        let Load::Ready(info) = &read.load else {
            return;
        };
        let value = Arc::new(DpiInfo {
            current,
            capabilities: info.capabilities.clone(),
        });
        if let Some(client) = &self.client {
            client.set::<_, Cached<DpiInfo>, WriteError>(query_key(DPI, key), Some(value.clone()));
        }
        read.load = Load::Ready(value);
    }

    /// Re-read `key`'s DPI from the device, keeping the last value on screen
    /// while it answers. The fallback after a write that did not land, when
    /// the device's value is not known.
    pub(crate) fn refresh_dpi(&mut self, key: &DeviceKey) {
        if let Some(read) = self.dpi.get_mut(key) {
            read.query.revalidate();
        }
    }

    /// Retry an exhausted initial SmartShift query.
    pub(crate) fn retry_smartshift(&mut self, key: &DeviceKey) {
        let Some(read) = self.smartshift.get_mut(key) else {
            return;
        };
        if !matches!(read.load, Load::Ready(_)) {
            read.load = Load::Loading;
        }
        read.query.revalidate();
    }

    /// Publish a SmartShift write optimistically into swr and the view model.
    pub(crate) fn set_smartshift_ready(&mut self, key: &DeviceKey, status: SmartShiftStatus) {
        let value = Arc::new(status);
        if let Some(client) = &self.client {
            client.set::<_, Cached<SmartShiftStatus>, WriteError>(
                query_key(SMARTSHIFT, key),
                Some(value.clone()),
            );
        }
        if let Some(read) = self.smartshift.get_mut(key) {
            read.load = Load::Ready(value);
        }
    }

    /// Forget every feature query for a device and fence their old flights.
    pub(crate) fn remove(&mut self, key: &DeviceKey) {
        self.remove_dpi(key);
        self.remove_smartshift(key);
        self.remove_fn_lock(key);
        self.remove_report_rate(key);
        self.remove_pointer_speed(key);
        self.remove_sidetone(key);
        self.remove_microphone(key);
        self.remove_equalizer(key);
        self.remove_mic_gain(key);
        self.remove_auto_sleep(key);
        self.remove_headset_tones(key);
        self.remove_eco_mode(key);
        self.remove_logi_voice(key);
        self.remove_logi_voice_effects(key);
        self.remove_force_sensing(key);
        self.remove_backlight(key);
        self.remove_easy_switch(key);
        self.remove_onboard(key);
    }

    pub(crate) fn remove_dpi(&mut self, key: &DeviceKey) {
        if let Some(read) = self.dpi.remove(key) {
            drop(read);
            self.clear::<DpiInfo>(DPI, key);
        }
    }

    pub(crate) fn remove_smartshift(&mut self, key: &DeviceKey) {
        if let Some(read) = self.smartshift.remove(key) {
            drop(read);
            self.clear::<SmartShiftStatus>(SMARTSHIFT, key);
        }
    }

    fn remove_onboard(&mut self, key: &DeviceKey) {
        if let Some(read) = self.onboard.remove(key) {
            drop(read);
            self.clear::<OnboardState>(ONBOARD, key);
        }
    }

    fn remove_fn_lock(&mut self, key: &DeviceKey) {
        if let Some(read) = self.fn_lock.remove(key) {
            drop(read);
            self.clear::<FnLockState>(FN_LOCK, key);
        }
    }

    fn remove_report_rate(&mut self, key: &DeviceKey) {
        if let Some(read) = self.report_rate.remove(key) {
            drop(read);
            self.clear::<ReportRateInfo>(REPORT_RATE, key);
        }
    }

    fn remove_pointer_speed(&mut self, key: &DeviceKey) {
        if let Some(read) = self.pointer_speed.remove(key) {
            drop(read);
            self.clear::<PointerSpeed>(POINTER_SPEED, key);
        }
    }

    fn remove_sidetone(&mut self, key: &DeviceKey) {
        if let Some(read) = self.sidetone.remove(key) {
            drop(read);
            self.clear::<SidetoneLevel>(SIDETONE, key);
        }
    }

    fn remove_microphone(&mut self, key: &DeviceKey) {
        if let Some(read) = self.microphone.remove(key) {
            drop(read);
            self.clear::<MicrophoneStatus>(MICROPHONE, key);
        }
    }

    fn remove_equalizer(&mut self, key: &DeviceKey) {
        if let Some(read) = self.equalizer.remove(key) {
            drop(read);
            self.clear::<Equalizer>(EQUALIZER, key);
        }
    }

    fn remove_mic_gain(&mut self, key: &DeviceKey) {
        if let Some(read) = self.mic_gain.remove(key) {
            drop(read);
            self.clear::<MicGain>(MIC_GAIN, key);
        }
    }

    fn remove_auto_sleep(&mut self, key: &DeviceKey) {
        if let Some(read) = self.auto_sleep.remove(key) {
            drop(read);
            self.clear::<AutoSleep>(AUTO_SLEEP, key);
        }
    }

    fn remove_headset_tones(&mut self, key: &DeviceKey) {
        if let Some(read) = self.headset_tones.remove(key) {
            drop(read);
            self.clear::<bool>(HEADSET_TONES, key);
        }
    }

    fn remove_eco_mode(&mut self, key: &DeviceKey) {
        if let Some(read) = self.eco_mode.remove(key) {
            drop(read);
            self.clear::<bool>(ECO_MODE, key);
        }
    }

    fn remove_logi_voice(&mut self, key: &DeviceKey) {
        if let Some(read) = self.logi_voice.remove(key) {
            drop(read);
            self.clear::<bool>(LOGI_VOICE, key);
        }
    }

    fn remove_logi_voice_effects(&mut self, key: &DeviceKey) {
        if let Some(read) = self.logi_voice_effects.remove(key) {
            drop(read);
            self.clear::<LogiVoiceEffects>(LOGI_VOICE_EFFECTS, key);
        }
    }

    fn remove_force_sensing(&mut self, key: &DeviceKey) {
        if let Some(read) = self.force_sensing.remove(key) {
            drop(read);
            self.clear::<ForceSensingInfo>(FORCE_SENSING, key);
        }
    }

    fn remove_backlight(&mut self, key: &DeviceKey) {
        self.backlight_writes.remove(key);
        if let Some(read) = self.backlight.remove(key) {
            drop(read);
            self.clear::<BacklightState>(BACKLIGHT, key);
        }
    }

    fn remove_easy_switch(&mut self, key: &DeviceKey) {
        self.host_renames.remove(key);
        if let Some(read) = self.easy_switch.remove(key) {
            drop(read);
            self.clear::<EasySwitchHosts>(EASY_SWITCH, key);
        }
    }

    /// Forget every query whose device is no longer present.
    pub(crate) fn retain_present(&mut self, present: impl Fn(&str) -> bool) {
        let removed: BTreeSet<_> = self
            .dpi
            .keys()
            .chain(self.smartshift.keys())
            .chain(self.fn_lock.keys())
            .chain(self.report_rate.keys())
            .chain(self.pointer_speed.keys())
            .chain(self.sidetone.keys())
            .chain(self.microphone.keys())
            .chain(self.equalizer.keys())
            .chain(self.mic_gain.keys())
            .chain(self.auto_sleep.keys())
            .chain(self.headset_tones.keys())
            .chain(self.eco_mode.keys())
            .chain(self.logi_voice.keys())
            .chain(self.logi_voice_effects.keys())
            .chain(self.force_sensing.keys())
            .chain(self.backlight.keys())
            .chain(self.easy_switch.keys())
            .chain(self.onboard.keys())
            .filter(|key| !present(key.as_str()))
            .cloned()
            .collect();
        for key in removed {
            self.remove(&key);
        }
    }

    fn cache(&self) -> Option<(SwrClient, Arc<dyn Runtime>)> {
        Some((
            self.client.as_ref()?.clone(),
            self.runtime.as_ref()?.clone(),
        ))
    }

    fn clear<T>(&self, kind: &'static str, key: &DeviceKey)
    where
        T: MaybeSend + MaybeSync + 'static,
    {
        let Some(client) = &self.client else {
            return;
        };
        // `set(None)` fences the old flight: whatever it answers is dropped.
        // The next subscription reads afresh through [`read_through`].
        // Invalidating here would refetch at once with the dropped read's
        // fetcher — and so over the route the device just left — because a
        // dropped `Query` unsubscribes only when its watcher task next runs.
        client.set::<_, Cached<T>, WriteError>(query_key(kind, key), None);
    }

    fn take_flight(&mut self) -> u64 {
        let flight = self.next_flight;
        self.next_flight = self.next_flight.saturating_add(1);
        flight
    }

    fn update_dpi(&mut self, key: &DeviceKey, flight: u64, load: DpiLoad) -> bool {
        let Some(read) = self.dpi.get_mut(key).filter(|read| read.flight == flight) else {
            return false;
        };
        if read.load == load {
            return false;
        }
        read.load = load;
        true
    }

    fn update_fn_lock(&mut self, key: &DeviceKey, flight: u64, load: FnLockLoad) -> bool {
        let Some(read) = self
            .fn_lock
            .get_mut(key)
            .filter(|read| read.flight == flight)
        else {
            return false;
        };
        if read.load == load {
            return false;
        }
        read.load = load;
        true
    }

    fn update_report_rate(&mut self, key: &DeviceKey, flight: u64, load: ReportRateLoad) -> bool {
        let Some(read) = self
            .report_rate
            .get_mut(key)
            .filter(|read| read.flight == flight)
        else {
            return false;
        };
        if read.load == load {
            return false;
        }
        read.load = load;
        true
    }

    fn update_pointer_speed(
        &mut self,
        key: &DeviceKey,
        flight: u64,
        load: PointerSpeedLoad,
    ) -> bool {
        let Some(read) = self
            .pointer_speed
            .get_mut(key)
            .filter(|read| read.flight == flight)
        else {
            return false;
        };
        if read.load == load {
            return false;
        }
        read.load = load;
        true
    }

    fn update_sidetone(&mut self, key: &DeviceKey, flight: u64, load: SidetoneLoad) -> bool {
        let Some(read) = self
            .sidetone
            .get_mut(key)
            .filter(|read| read.flight == flight)
        else {
            return false;
        };
        if read.load == load {
            return false;
        }
        read.load = load;
        true
    }

    fn update_microphone(&mut self, key: &DeviceKey, flight: u64, load: MicrophoneLoad) -> bool {
        let Some(read) = self
            .microphone
            .get_mut(key)
            .filter(|read| read.flight == flight)
        else {
            return false;
        };
        if read.load == load {
            return false;
        }
        read.load = load;
        true
    }

    fn update_equalizer(&mut self, key: &DeviceKey, flight: u64, load: EqualizerLoad) -> bool {
        let Some(read) = self
            .equalizer
            .get_mut(key)
            .filter(|read| read.flight == flight)
        else {
            return false;
        };
        if read.load == load {
            return false;
        }
        read.load = load;
        true
    }

    fn update_mic_gain(&mut self, key: &DeviceKey, flight: u64, load: MicGainLoad) -> bool {
        let Some(read) = self
            .mic_gain
            .get_mut(key)
            .filter(|read| read.flight == flight)
        else {
            return false;
        };
        if read.load == load {
            return false;
        }
        read.load = load;
        true
    }

    fn update_auto_sleep(&mut self, key: &DeviceKey, flight: u64, load: AutoSleepLoad) -> bool {
        let Some(read) = self
            .auto_sleep
            .get_mut(key)
            .filter(|read| read.flight == flight)
        else {
            return false;
        };
        if read.load == load {
            return false;
        }
        read.load = load;
        true
    }

    fn update_headset_tones(
        &mut self,
        key: &DeviceKey,
        flight: u64,
        load: HeadsetTonesLoad,
    ) -> bool {
        let Some(read) = self
            .headset_tones
            .get_mut(key)
            .filter(|read| read.flight == flight)
        else {
            return false;
        };
        if read.load == load {
            return false;
        }
        read.load = load;
        true
    }

    fn update_eco_mode(&mut self, key: &DeviceKey, flight: u64, load: EcoModeLoad) -> bool {
        let Some(read) = self
            .eco_mode
            .get_mut(key)
            .filter(|read| read.flight == flight)
        else {
            return false;
        };
        if read.load == load {
            return false;
        }
        read.load = load;
        true
    }

    fn update_logi_voice(&mut self, key: &DeviceKey, flight: u64, load: LogiVoiceLoad) -> bool {
        let Some(read) = self
            .logi_voice
            .get_mut(key)
            .filter(|read| read.flight == flight)
        else {
            return false;
        };
        if read.load == load {
            return false;
        }
        read.load = load;
        true
    }

    fn update_logi_voice_effects(
        &mut self,
        key: &DeviceKey,
        flight: u64,
        load: LogiVoiceEffectsLoad,
    ) -> bool {
        let Some(read) = self
            .logi_voice_effects
            .get_mut(key)
            .filter(|read| read.flight == flight)
        else {
            return false;
        };
        if read.load == load {
            return false;
        }
        read.load = load;
        true
    }

    fn update_force_sensing(
        &mut self,
        key: &DeviceKey,
        flight: u64,
        load: ForceSensingLoad,
    ) -> bool {
        let Some(read) = self
            .force_sensing
            .get_mut(key)
            .filter(|read| read.flight == flight)
        else {
            return false;
        };
        if read.load == load {
            return false;
        }
        read.load = load;
        true
    }

    fn update_backlight(&mut self, key: &DeviceKey, flight: u64, load: BacklightLoad) -> bool {
        let Some(read) = self
            .backlight
            .get_mut(key)
            .filter(|read| read.flight == flight)
        else {
            return false;
        };
        let load = match (load, self.backlight_writes.get(key)) {
            (Load::Ready(state), Some(writes)) => Load::Ready(writes.shown(state)),
            (load, _) => load,
        };
        if read.load == load {
            return false;
        }
        read.load = load;
        true
    }

    fn update_easy_switch(&mut self, key: &DeviceKey, flight: u64, load: EasySwitchLoad) -> bool {
        let Some(read) = self
            .easy_switch
            .get_mut(key)
            .filter(|read| read.flight == flight)
        else {
            return false;
        };
        let load = match (load, self.host_renames.get_mut(key)) {
            (Load::Ready(hosts), Some(renames)) => {
                renames.reading = Some(hosts.clone());
                Load::Ready(renames.shown(hosts))
            }
            (load, _) => load,
        };
        if read.load == load {
            return false;
        }
        read.load = load;
        true
    }

    fn update_onboard(&mut self, key: &DeviceKey, flight: u64, load: OnboardLoad) -> bool {
        let Some(read) = self
            .onboard
            .get_mut(key)
            .filter(|read| read.flight == flight)
        else {
            return false;
        };
        if read.load == load {
            return false;
        }
        read.load = load;
        true
    }

    fn update_smartshift(&mut self, key: &DeviceKey, flight: u64, load: SmartShiftLoad) -> bool {
        let Some(read) = self
            .smartshift
            .get_mut(key)
            .filter(|read| read.flight == flight)
        else {
            return false;
        };
        // A confirmation commonly resolves to the optimistic value already in
        // `load`. It must still reach `apply_smartshift_read` so Applying can
        // transition to Confirmed; the flight check is the stale guard.
        read.load = load;
        true
    }
}

fn query_key(kind: &'static str, key: &DeviceKey) -> (&'static str, &'static str, String) {
    (ROOT, kind, key.to_string())
}

/// Have a just-made subscription read the device now, through its own
/// fetcher and so over its own route.
///
/// A subscription is made for a device new to this window, one back from
/// absence, or one on a new route. A fresh entry starts that read on its own;
/// an entry [`DeviceReads::clear`] emptied, or one holding a write's
/// optimistic value, does not, because these queries are immutable. Only now
/// that subscribing has made this fetcher the entry's — fetchers are
/// last-wins — does invalidating read over `route` rather than the last one.
fn read_through<T>(
    client: &SwrClient,
    kind: &'static str,
    key: &DeviceKey,
    handle: &QueryHandle<Cached<T>, WriteError>,
) where
    T: MaybeSend + MaybeSync + 'static,
{
    if !handle.snapshot().is_validating {
        client.invalidate(query_key(kind, key));
    }
}

async fn read_ipc<T>(
    command: impl FnOnce(tokio::sync::oneshot::Sender<Result<T, WriteError>>) -> Command,
    commands: mpsc::UnboundedSender<Command>,
) -> Result<Cached<T>, WriteError>
where
    T: MaybeSend + MaybeSync + 'static,
{
    let (reply, result) = tokio::sync::oneshot::channel();
    commands
        .send(command(reply))
        .map_err(|_| WriteError::AgentUnavailable)?;
    result
        .await
        .map_err(|_| WriteError::AgentUnavailable)?
        .map(|value| Some(Arc::new(value)))
}

fn project_load<T>(
    state: &QueryState<Cached<T>, WriteError>,
    is_permanent: impl Fn(&WriteError) -> bool,
) -> Load<Arc<T>> {
    let data = state.data.as_deref().and_then(Option::as_ref);
    if state.is_validating && data.is_none() {
        return Load::Loading;
    }
    if !state.is_validating
        && let Some(error) = state.error.as_deref()
    {
        return if is_permanent(error) {
            Load::Unsupported(error.to_string())
        } else {
            Load::Failed(error.to_string())
        };
    }
    data.cloned().map_or(Load::Unknown, Load::Ready)
}

fn dpi_error_is_permanent(error: &WriteError) -> bool {
    matches!(
        error,
        WriteError::FeatureUnsupported { .. } | WriteError::EmptyDpiList
    )
}

fn smartshift_error_is_permanent(error: &WriteError) -> bool {
    matches!(error, WriteError::FeatureUnsupported { .. })
}

fn fn_lock_error_is_permanent(error: &WriteError) -> bool {
    matches!(error, WriteError::FeatureUnsupported { .. })
}

fn report_rate_error_is_permanent(error: &WriteError) -> bool {
    matches!(error, WriteError::FeatureUnsupported { .. })
}

fn unsupported_error_is_permanent(error: &WriteError) -> bool {
    matches!(error, WriteError::FeatureUnsupported { .. })
}

fn easy_switch_error_is_permanent(error: &WriteError) -> bool {
    matches!(error, WriteError::FeatureUnsupported { .. })
}

/// Stale data remains renderable while SWR revalidates, but only the settled
/// snapshot represents the device-facing result of a confirmation read.
fn smartshift_read_is_settled(state: &QueryState<Cached<SmartShiftStatus>, WriteError>) -> bool {
    !state.is_validating
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use openlogi_core::hid::{Dpi, DpiCapabilities, SmartShiftAutoDisengage, SmartShiftMode};
    use swr_core::{Fetcher as _, Instant, RuntimeFuture};

    use super::*;

    struct TokioRuntime;

    impl Runtime for TokioRuntime {
        fn now(&self) -> Instant {
            Instant::now()
        }

        fn spawn(&self, future: RuntimeFuture) {
            tokio::spawn(future);
        }

        fn sleep_until(&self, at: Instant) -> RuntimeFuture {
            Box::pin(async move {
                tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await;
            })
        }
    }

    fn state<T>(
        data: Option<Arc<Cached<T>>>,
        error: Option<Arc<WriteError>>,
        is_loading: bool,
        is_validating: bool,
    ) -> QueryState<Cached<T>, WriteError> {
        QueryState {
            data,
            error,
            is_loading,
            is_validating,
            updated_at: None,
        }
    }

    async fn attempt_count(error: WriteError, is_permanent: fn(&WriteError) -> bool) -> u32 {
        let calls = Arc::new(AtomicU32::new(0));
        let fetcher = {
            let calls = calls.clone();
            move |_key: &'static str| {
                calls.fetch_add(1, Ordering::SeqCst);
                std::future::ready(Err::<(), _>(error.clone()))
            }
        };
        let retry = Retry::new(Arc::new(TokioRuntime), fetcher, READ_RETRY_POLICY)
            .retry_if(move |error| !is_permanent(error));

        assert!(retry.fetch("device-read").await.is_err());
        calls.load(Ordering::SeqCst)
    }

    #[test]
    fn swr_state_projects_to_the_five_load_states() {
        let info = Arc::new(DpiInfo {
            current: Dpi::new(1600),
            capabilities: DpiCapabilities::new(vec![800, 1600]).expect("valid DPI list"),
        });
        assert_eq!(
            project_load(
                &state::<DpiInfo>(None, None, false, false),
                dpi_error_is_permanent
            ),
            Load::Unknown
        );
        assert_eq!(
            project_load(
                &state::<DpiInfo>(None, None, true, true),
                dpi_error_is_permanent
            ),
            Load::Loading
        );
        assert_eq!(
            project_load(
                &state(Some(Arc::new(Some(info.clone()))), None, false, false),
                dpi_error_is_permanent,
            ),
            Load::Ready(info.clone())
        );
        assert_eq!(
            project_load(
                &state(Some(Arc::new(Some(info.clone()))), None, false, true),
                dpi_error_is_permanent,
            ),
            Load::Ready(info.clone())
        );
        assert!(matches!(
            project_load(
                &state(
                    Some(Arc::new(Some(info))),
                    Some(Arc::new(WriteError::AgentUnavailable)),
                    false,
                    false,
                ),
                dpi_error_is_permanent,
            ),
            Load::Failed(_)
        ));
        assert!(matches!(
            project_load(
                &state::<DpiInfo>(None, Some(Arc::new(WriteError::EmptyDpiList)), false, false,),
                dpi_error_is_permanent,
            ),
            Load::Unsupported(_)
        ));
    }

    #[test]
    fn validating_smartshift_data_is_visible_but_not_confirmed() {
        let optimistic = Arc::new(SmartShiftStatus {
            mode: SmartShiftMode::Ratchet,
            auto_disengage: SmartShiftAutoDisengage::Permanent,
            tunable_torque: None,
        });
        let validating = state(Some(Arc::new(Some(optimistic.clone()))), None, false, true);

        assert_eq!(
            project_load(&validating, smartshift_error_is_permanent),
            Load::Ready(optimistic.clone()),
            "the optimistic value stays visible while confirmation is in flight"
        );
        assert!(
            !smartshift_read_is_settled(&validating),
            "validating stale data is not a device confirmation"
        );

        let settled = state(Some(Arc::new(Some(optimistic))), None, false, false);
        assert!(smartshift_read_is_settled(&settled));
    }

    #[tokio::test]
    async fn transient_reads_keep_the_three_attempt_budget() {
        assert_eq!(
            attempt_count(WriteError::AgentUnavailable, smartshift_error_is_permanent).await,
            3
        );
    }

    #[tokio::test]
    async fn permanent_errors_are_not_retried() {
        assert_eq!(
            attempt_count(
                WriteError::FeatureUnsupported {
                    feature_hex: 0x2111,
                },
                smartshift_error_is_permanent,
            )
            .await,
            1
        );
        assert_eq!(
            attempt_count(WriteError::EmptyDpiList, dpi_error_is_permanent).await,
            1
        );
    }

    #[tokio::test]
    async fn a_mouse_without_a_report_rate_feature_is_asked_once() {
        assert_eq!(
            attempt_count(
                WriteError::FeatureUnsupported {
                    feature_hex: 0x8061,
                },
                report_rate_error_is_permanent,
            )
            .await,
            1
        );
        assert_eq!(
            attempt_count(WriteError::AgentUnavailable, report_rate_error_is_permanent).await,
            3
        );
    }

    #[tokio::test]
    async fn a_device_without_easy_switch_hosts_is_asked_once() {
        assert_eq!(
            attempt_count(
                WriteError::FeatureUnsupported {
                    feature_hex: 0x1815,
                },
                easy_switch_error_is_permanent,
            )
            .await,
            1
        );
        assert_eq!(
            attempt_count(WriteError::AgentUnavailable, easy_switch_error_is_permanent).await,
            3
        );
    }
}
