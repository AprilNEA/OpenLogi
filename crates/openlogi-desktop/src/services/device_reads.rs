//! SWR-backed device-setting reads keyed by device identity.
//!
//! [`DeviceSetting`] names what sets one setting's read apart from the
//! others; [`DeviceReads`] subscribes, retries, projects and forgets them all
//! the same way.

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
    IntoKeyPrefix, MaybeSend, MaybeSync, QueryHandle, QueryOptions, QueryState, Retry, RetryPolicy,
    Runtime, SwrClient,
};
use swr_gpui::Query;
use tokio::sync::{mpsc, oneshot};

use super::ipc::{
    Command, ReadAutoSleep, ReadBacklight, ReadDpi, ReadEasySwitchHosts, ReadEcoMode,
    ReadEqualizer, ReadFnLock, ReadForceSensing, ReadHeadsetTones, ReadLogiVoice,
    ReadLogiVoiceEffects, ReadMicGain, ReadMicrophone, ReadOnboard, ReadPointerSpeed,
    ReadReportRate, ReadSidetone, ReadSmartShift,
};
use crate::state::{
    AppState, DeviceKey, EcoMode, HeadsetTones, HostRenameRefusal, Load, LogiVoice, StateEvent,
};

const ROOT: &str = "device-read";

/// How often the selected headset's microphone is read again. Its mute button
/// changes the state without the GUI asking.
const MICROPHONE_REFRESH: Duration = Duration::from_secs(3);

const READ_RETRY_POLICY: RetryPolicy = RetryPolicy {
    // Retry at once: a wait would add latency to device tabs.
    interval: Duration::ZERO,
    max_retries: Some(2),
};

type Cached<T> = Option<Arc<T>>;
type Reply<T> = oneshot::Sender<Result<T, WriteError>>;
type Reads<T> = BTreeMap<DeviceKey, DeviceRead<T>>;

/// A setting [`DeviceReads`] reads, identified by the value the device
/// answers with.
pub(crate) trait DeviceSetting: PartialEq + MaybeSend + MaybeSync + Sized + 'static {
    /// This setting's part of the cache key, so unique to it.
    const KIND: &'static str;

    const REPORTS_UNCHANGED: bool = false;

    const REFRESH_INTERVAL: Option<Duration> = None;

    /// Local writes the device has not answered yet, shown over its readings.
    /// `()` for a setting that shows a reading as it is.
    type Writes: Default;

    fn reads(reads: &DeviceReads) -> &Reads<Self>;

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self>;

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command;

    fn changed(key: DeviceKey) -> StateEvent;

    /// A permanent error is not retried and shows the setting as unsupported.
    fn is_permanent(error: &WriteError) -> bool {
        matches!(error, WriteError::FeatureUnsupported { .. })
    }

    fn shown(_writes: &mut Self::Writes, reading: Arc<Self>) -> Arc<Self> {
        reading
    }

    /// Called before [`Self::changed`] goes out. `confirms` is the write the
    /// query was started to confirm.
    fn answered(
        _state: &mut AppState,
        _key: &DeviceKey,
        _query: &QueryState<Cached<Self>, WriteError>,
        _confirms: Option<u64>,
    ) {
    }
}

impl DeviceSetting for DpiInfo {
    const KIND: &'static str = "dpi";
    type Writes = ();

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.dpi
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.dpi
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadDpi { route, reply }.into()
    }

    fn changed(key: DeviceKey) -> StateEvent {
        StateEvent::DpiChanged(key)
    }

    fn is_permanent(error: &WriteError) -> bool {
        matches!(
            error,
            WriteError::FeatureUnsupported { .. } | WriteError::EmptyDpiList
        )
    }

    fn answered(
        state: &mut AppState,
        key: &DeviceKey,
        _query: &QueryState<Cached<Self>, WriteError>,
        _confirms: Option<u64>,
    ) {
        state.apply_dpi_read(key);
    }
}

impl DeviceSetting for SmartShiftStatus {
    const KIND: &'static str = "smartshift";
    /// A confirmation commonly resolves to the optimistic value already
    /// shown. It must still reach [`AppState::apply_smartshift_read`] so
    /// Applying can transition to Confirmed.
    const REPORTS_UNCHANGED: bool = true;
    type Writes = ();

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.smartshift
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.smartshift
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadSmartShift { route, reply }.into()
    }

    fn changed(key: DeviceKey) -> StateEvent {
        StateEvent::SmartShiftChanged(key)
    }

    fn answered(
        state: &mut AppState,
        key: &DeviceKey,
        query: &QueryState<Cached<Self>, WriteError>,
        confirms: Option<u64>,
    ) {
        if smartshift_read_is_settled(query) {
            state.apply_smartshift_read(key, confirms);
        }
    }
}

impl DeviceSetting for FnLockState {
    const KIND: &'static str = "fn-lock";
    type Writes = ();

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.fn_lock
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.fn_lock
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadFnLock { route, reply }.into()
    }

    fn changed(key: DeviceKey) -> StateEvent {
        StateEvent::FnLockChanged(key)
    }
}

impl DeviceSetting for ReportRateInfo {
    const KIND: &'static str = "report-rate";
    type Writes = ();

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.report_rate
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.report_rate
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadReportRate { route, reply }.into()
    }

    fn changed(key: DeviceKey) -> StateEvent {
        StateEvent::ReportRateChanged(key)
    }
}

impl DeviceSetting for PointerSpeed {
    const KIND: &'static str = "pointer-speed";
    type Writes = ();

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.pointer_speed
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.pointer_speed
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadPointerSpeed { route, reply }.into()
    }

    fn changed(key: DeviceKey) -> StateEvent {
        StateEvent::PointerSpeedChanged(key)
    }
}

impl DeviceSetting for SidetoneLevel {
    const KIND: &'static str = "sidetone";
    type Writes = ();

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.sidetone
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.sidetone
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadSidetone { route, reply }.into()
    }

    fn changed(key: DeviceKey) -> StateEvent {
        StateEvent::SidetoneChanged(key)
    }
}

impl DeviceSetting for ForceSensingInfo {
    const KIND: &'static str = "force-sensing";
    type Writes = ();

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.force_sensing
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.force_sensing
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadForceSensing { route, reply }.into()
    }

    fn changed(key: DeviceKey) -> StateEvent {
        StateEvent::ForceSensingChanged(key)
    }
}

impl DeviceSetting for BacklightState {
    const KIND: &'static str = "backlight";
    type Writes = BacklightWrites;

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.backlight
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.backlight
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadBacklight { route, reply }.into()
    }

    fn changed(key: DeviceKey) -> StateEvent {
        StateEvent::BacklightChanged(key)
    }

    fn shown(writes: &mut Self::Writes, reading: Arc<Self>) -> Arc<Self> {
        writes.shown(reading)
    }
}

impl DeviceSetting for EasySwitchHosts {
    const KIND: &'static str = "easy-switch";
    /// `None` until a rename is sent or answered on the read. Before that, a
    /// refusal has no earlier reading to show again.
    type Writes = Option<HostRenames>;

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.easy_switch
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.easy_switch
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadEasySwitchHosts { route, reply }.into()
    }

    fn changed(key: DeviceKey) -> StateEvent {
        StateEvent::EasySwitchChanged(key)
    }

    fn shown(writes: &mut Self::Writes, reading: Arc<Self>) -> Arc<Self> {
        let Some(renames) = writes else {
            return reading;
        };
        renames.reading = Some(reading.clone());
        renames.shown(reading)
    }
}

impl DeviceSetting for OnboardState {
    const KIND: &'static str = "onboard";
    type Writes = ();

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.onboard
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.onboard
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadOnboard { route, reply }.into()
    }

    fn changed(key: DeviceKey) -> StateEvent {
        StateEvent::OnboardChanged(key)
    }
}

impl DeviceSetting for MicrophoneStatus {
    const KIND: &'static str = "microphone";
    const REFRESH_INTERVAL: Option<Duration> = Some(MICROPHONE_REFRESH);
    type Writes = ();

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.microphone
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.microphone
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadMicrophone { route, reply }.into()
    }

    fn changed(key: DeviceKey) -> StateEvent {
        StateEvent::MicrophoneChanged(key)
    }
}

impl DeviceSetting for Equalizer {
    const KIND: &'static str = "equalizer";
    type Writes = ();

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.equalizer
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.equalizer
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadEqualizer { route, reply }.into()
    }

    fn changed(key: DeviceKey) -> StateEvent {
        StateEvent::EqualizerChanged(key)
    }
}

impl DeviceSetting for MicGain {
    const KIND: &'static str = "mic_gain";
    type Writes = ();

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.mic_gain
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.mic_gain
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadMicGain { route, reply }.into()
    }

    fn changed(key: DeviceKey) -> StateEvent {
        StateEvent::MicGainChanged(key)
    }
}

impl DeviceSetting for AutoSleep {
    const KIND: &'static str = "auto_sleep";
    type Writes = ();

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.auto_sleep
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.auto_sleep
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadAutoSleep { route, reply }.into()
    }

    fn changed(key: DeviceKey) -> StateEvent {
        StateEvent::AutoSleepChanged(key)
    }
}

impl DeviceSetting for HeadsetTones {
    const KIND: &'static str = "headset_tones";
    type Writes = ();

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.headset_tones
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.headset_tones
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadHeadsetTones { route, reply }.into()
    }

    fn changed(key: DeviceKey) -> StateEvent {
        StateEvent::HeadsetTonesChanged(key)
    }
}

impl DeviceSetting for EcoMode {
    const KIND: &'static str = "eco_mode";
    type Writes = ();

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.eco_mode
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.eco_mode
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadEcoMode { route, reply }.into()
    }

    fn changed(key: DeviceKey) -> StateEvent {
        StateEvent::EcoModeChanged(key)
    }
}

impl DeviceSetting for LogiVoice {
    const KIND: &'static str = "logi_voice";
    type Writes = ();

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.logi_voice
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.logi_voice
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadLogiVoice { route, reply }.into()
    }

    fn changed(key: DeviceKey) -> StateEvent {
        StateEvent::LogiVoiceChanged(key)
    }
}

impl DeviceSetting for LogiVoiceEffects {
    const KIND: &'static str = "logi_voice_effects";
    type Writes = ();

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.logi_voice_effects
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.logi_voice_effects
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadLogiVoiceEffects { route, reply }.into()
    }

    fn changed(key: DeviceKey) -> StateEvent {
        StateEvent::LogiVoiceEffectsChanged(key)
    }
}

pub(crate) struct DeviceRead<T: DeviceSetting> {
    route: DeviceRoute,
    /// The query flight this read belongs to: a callback from an older flight
    /// is stale and must not touch the entry that replaced it.
    flight: u64,
    load: Load<Arc<T>>,
    /// Sent on `route`, and so dropped with this read when the device moves.
    writes: T::Writes,
    query: Query<Cached<T>, WriteError>,
    _observer: Subscription,
}

/// The maps own subscriptions, not retry counters or result caches: swr owns
/// those. `Load<T>` is only the synchronous view-model projection consumed by
/// render paths.
#[derive(Default)]
pub(crate) struct DeviceReads {
    client: Option<SwrClient>,
    runtime: Option<Arc<dyn Runtime>>,
    next_flight: u64,
    dpi: Reads<DpiInfo>,
    smartshift: Reads<SmartShiftStatus>,
    fn_lock: Reads<FnLockState>,
    report_rate: Reads<ReportRateInfo>,
    pointer_speed: Reads<PointerSpeed>,
    sidetone: Reads<SidetoneLevel>,
    microphone: Reads<MicrophoneStatus>,
    equalizer: Reads<Equalizer>,
    mic_gain: Reads<MicGain>,
    auto_sleep: Reads<AutoSleep>,
    headset_tones: Reads<HeadsetTones>,
    eco_mode: Reads<EcoMode>,
    logi_voice: Reads<LogiVoice>,
    logi_voice_effects: Reads<LogiVoiceEffects>,
    force_sensing: Reads<ForceSensingInfo>,
    backlight: Reads<BacklightState>,
    next_backlight_write: u64,
    easy_switch: Reads<EasySwitchHosts>,
    next_host_rename: u64,
    onboard: Reads<OnboardState>,
}

/// The agent applies renames one at a time in the order they were sent, so the
/// answer to one also covers every earlier rename, and none of the later ones.
#[derive(Default)]
pub(crate) struct HostRenames {
    /// Oldest first: the number, the zero-based slot and the name.
    pending: Vec<(u64, u8, String)>,
    answered: u64,
    /// Without the pending names.
    reading: Option<Arc<EasySwitchHosts>>,
    /// Kept until another rename is sent or one lands.
    refused: Option<HostRenameRefusal>,
}

impl HostRenames {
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

/// The agent applies changes one at a time in the order they were sent, so the
/// answer to one also covers every earlier change, and none of the later ones.
#[derive(Default)]
pub(crate) struct BacklightWrites {
    /// Oldest first.
    pending: Vec<(u64, BacklightChange)>,
    answered: u64,
    /// An observed revision may be newer than an outstanding RPC's readback.
    /// Read again once local intent settles rather than trusting that reply.
    refresh_after_pending: bool,
}

impl BacklightWrites {
    /// Each change sets one control, so applying again one that `state` already
    /// holds changes nothing: a reading taken after some of them landed shows the
    /// same as one taken before.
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
    /// Called after the GPUI app exists.
    pub(crate) fn connect(&mut self, client: SwrClient, runtime: Arc<dyn Runtime>) {
        self.client = Some(client);
        self.runtime = Some(runtime);
    }

    pub(crate) fn ensure<T: DeviceSetting>(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) {
        if T::reads(self)
            .get(&key)
            .is_some_and(|read| read.route == route)
        {
            return;
        }
        self.subscribe::<T>(key, route, None, commands, cx);
    }

    pub(crate) fn confirm_smartshift(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        write_id: u64,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) -> bool {
        self.subscribe::<SmartShiftStatus>(key, route, Some(write_id), commands, cx)
    }

    /// `confirms` is the local write this read confirms, or `None` to read the
    /// device afresh.
    fn subscribe<T: DeviceSetting>(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        confirms: Option<u64>,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) -> bool {
        let Some((client, runtime)) = self.cache() else {
            return false;
        };
        if confirms.is_some() {
            drop(T::reads_mut(self).remove(&key));
        } else {
            self.forget::<T>(&key);
        }
        let flight = self.take_flight();
        let fetch_route = route.clone();
        let fetcher = Retry::new(
            runtime,
            move |_| read_ipc::<T>(fetch_route.clone(), commands.clone()),
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !T::is_permanent(error));
        let options = QueryOptions {
            refresh_interval: T::REFRESH_INTERVAL,
            ..QueryOptions::immutable()
        };
        let handle = client.subscribe(query_key::<T>(&key), fetcher, options);
        if confirms.is_some() {
            // A confirming read keeps the optimistic write visible as stale
            // data while invalidation starts the replacement query. A read
            // already in flight may predate the write, so it is discarded
            // rather than waited for.
            client.invalidate(query_key::<T>(&key));
        } else {
            read_through(&client, query_key::<T>(&key), &handle);
        }
        let query = Query::from_handle(handle, cx);
        let load = project_load(query.read(cx));
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let query_state = query_state.read(cx);
            let load = project_load::<T>(query_state);
            if state.device_reads_mut().update(&observed_key, flight, load) {
                T::answered(state, &observed_key, query_state, confirms);
                cx.emit(T::changed(observed_key.clone()));
            }
        });
        T::reads_mut(self).insert(
            key,
            DeviceRead {
                route,
                flight,
                load,
                writes: T::Writes::default(),
                query,
                _observer: observer,
            },
        );
        true
    }

    #[must_use]
    pub(crate) fn load<T: DeviceSetting>(&self, key: &DeviceKey) -> Option<&Load<Arc<T>>> {
        T::reads(self).get(key).map(|read| &read.load)
    }

    /// A local write supersedes a fetch still in flight, so a pre-write reading
    /// cannot land on top of it.
    ///
    /// An answer from a route the device has since left still holds, because
    /// the value belongs to the device. A report rate depends on the
    /// connection and goes through [`Self::set_report_rate_ready`] instead.
    pub(crate) fn set_ready<T: DeviceSetting<Writes = ()>>(&mut self, key: &DeviceKey, value: T) {
        let value = Arc::new(value);
        publish(self.client.as_ref(), key, Some(value.clone()));
        if let Some(read) = T::reads_mut(self).get_mut(key) {
            read.load = Load::Ready(value);
        }
    }

    /// For after a write the device refused, or a change it announced, when the
    /// shown value is no longer known to be its own. The last value stays on
    /// screen while it answers.
    pub(crate) fn refresh<T: DeviceSetting>(&mut self, key: &DeviceKey) {
        if let Some(read) = T::reads_mut(self).get_mut(key) {
            read.query.revalidate();
        }
    }

    pub(crate) fn retry<T: DeviceSetting>(&mut self, key: &DeviceKey) {
        let Some(read) = T::reads_mut(self).get_mut(key) else {
            return;
        };
        if !matches!(read.load, Load::Ready(_)) {
            read.load = Load::Loading;
        }
        read.query.revalidate();
    }

    fn update<T: DeviceSetting>(
        &mut self,
        key: &DeviceKey,
        flight: u64,
        load: Load<Arc<T>>,
    ) -> bool {
        let Some(read) = T::reads_mut(self)
            .get_mut(key)
            .filter(|read| read.flight == flight)
        else {
            return false;
        };
        let load = match load {
            Load::Ready(reading) => Load::Ready(T::shown(&mut read.writes, reading)),
            load => load,
        };
        if read.load == load && !T::REPORTS_UNCHANGED {
            return false;
        }
        read.load = load;
        true
    }

    fn forget<T: DeviceSetting>(&mut self, key: &DeviceKey) {
        if let Some(read) = T::reads_mut(self).remove(key) {
            drop(read);
            // Publishing `None` fences the old flight: whatever it answers is
            // dropped. The next subscription reads afresh through
            // [`read_through`]. Invalidating here would refetch at once with
            // the dropped read's fetcher — and so over the route the device
            // just left — because a dropped `Query` unsubscribes only when its
            // watcher task next runs.
            publish::<T>(self.client.as_ref(), key, None);
        }
    }

    pub(crate) fn remove(&mut self, key: &DeviceKey) {
        self.forget::<DpiInfo>(key);
        self.forget::<SmartShiftStatus>(key);
        self.forget::<FnLockState>(key);
        self.forget::<ReportRateInfo>(key);
        self.forget::<PointerSpeed>(key);
        self.forget::<SidetoneLevel>(key);
        self.forget::<MicrophoneStatus>(key);
        self.forget::<Equalizer>(key);
        self.forget::<MicGain>(key);
        self.forget::<AutoSleep>(key);
        self.forget::<HeadsetTones>(key);
        self.forget::<EcoMode>(key);
        self.forget::<LogiVoice>(key);
        self.forget::<LogiVoiceEffects>(key);
        self.forget::<ForceSensingInfo>(key);
        self.forget::<BacklightState>(key);
        self.forget::<EasySwitchHosts>(key);
        self.forget::<OnboardState>(key);
    }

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

    /// Covers only the settings such a report can concern (see
    /// [`PairedDevice::settings_revision`]).
    ///
    /// [`PairedDevice::settings_revision`]: openlogi_core::device::PairedDevice::settings_revision
    pub(crate) fn revalidate_device_settings(&mut self, key: &DeviceKey) {
        self.refresh::<DpiInfo>(key);
        if self.smartshift.contains_key(key)
            && let Some(client) = &self.client
        {
            // A SmartShift read already in flight may predate the change, so
            // it is discarded rather than joined. The shown mode stays until
            // the new read answers.
            client.invalidate(query_key::<SmartShiftStatus>(key));
        }
        self.refresh::<FnLockState>(key);
        self.refresh::<SidetoneLevel>(key);
        self.refresh::<ReportRateInfo>(key);
        if let Some(read) = self.backlight.get_mut(key) {
            if !read.writes.pending.is_empty() {
                read.writes.refresh_after_pending = true;
            }
            if let Some(client) = &self.client {
                // Do not join a read begun before this revision. Its answer
                // predates the device change, even when it arrives later.
                client.invalidate(query_key::<BacklightState>(key));
            }
        }
    }

    /// Re-read what `key`'s headset stores of its microphone gain, auto-sleep
    /// timeout, tones, eco mode, LOGI VOICE and its effects. An eco-mode
    /// switch is confirmed here: the headset restarts after it.
    pub(crate) fn refresh_headset_settings(&mut self, key: &DeviceKey) {
        self.refresh::<MicGain>(key);
        self.refresh::<AutoSleep>(key);
        self.refresh::<HeadsetTones>(key);
        self.refresh::<EcoMode>(key);
        self.refresh::<LogiVoice>(key);
        self.refresh::<LogiVoiceEffects>(key);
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
            self.forget::<MicrophoneStatus>(&key);
        }
    }

    /// Only a ready reading takes the value, because the supported values come from
    /// the device's own read.
    pub(crate) fn set_dpi_current(&mut self, key: &DeviceKey, current: Dpi) {
        let Some(Load::Ready(info)) = self.load::<DpiInfo>(key) else {
            return;
        };
        let capabilities = info.capabilities.clone();
        self.set_ready(
            key,
            DpiInfo {
                current,
                capabilities,
            },
        );
    }

    /// The cache entry is keyed by the mouse alone, so a write answered over a
    /// connection the mouse has since left would list the wrong connection's rates:
    /// only the read subscribed on `route` takes it.
    pub(crate) fn set_report_rate_ready(
        &mut self,
        key: &DeviceKey,
        route: &DeviceRoute,
        info: ReportRateInfo,
    ) -> bool {
        if !self.report_rate_is_on(key, route) {
            return false;
        }
        self.set_ready(key, info);
        true
    }

    /// `route` is the connection a refused write went out on.
    pub(crate) fn refresh_report_rate(&mut self, key: &DeviceKey, route: &DeviceRoute) -> bool {
        if !self.report_rate_is_on(key, route) {
            return false;
        }
        self.refresh::<ReportRateInfo>(key);
        true
    }

    fn report_rate_is_on(&self, key: &DeviceKey, route: &DeviceRoute) -> bool {
        self.report_rate
            .get(key)
            .is_some_and(|read| read.route == *route)
    }

    /// `shown` is what is shown now with `change` applied. `None` when no read is
    /// subscribed on `route`, the connection the change goes out on: there is then
    /// nothing to show it on or to match its answer to.
    ///
    /// Until its answer arrives, `change` stays applied over every reading that
    /// comes in — the answer to an earlier change, or a re-read after the keyboard
    /// reported a change of its own — so a quick second click is neither hidden nor
    /// taken for a click on what is already shown.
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
        read.writes.pending.push((write, change));
        publish(self.client.as_ref(), key, Some(value));
        Some(write)
    }

    /// `read_back` is `None` when the keyboard refused the change or could not be
    /// reached.
    ///
    /// Like [`Self::set_report_rate_ready`], only the read subscribed on `route`
    /// takes the answer, and an answer older than one already taken is dropped: it
    /// says nothing the newer one did not. A settings revision received during
    /// local writes requires a fresh read after the last reply: that reply may
    /// predate another client's write.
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
        let writes = &mut read.writes;
        if write <= writes.answered {
            return false;
        }
        writes.answered = write;
        writes.pending.retain(|&(pending, _)| pending > write);
        if writes.pending.is_empty() && std::mem::take(&mut writes.refresh_after_pending) {
            if let Some(client) = &self.client {
                client.invalidate(query_key::<BacklightState>(key));
            }
            return true;
        }
        match read_back {
            Some(state) => {
                let value = Arc::new(state);
                read.load = Load::Ready(writes.shown(value.clone()));
                publish(self.client.as_ref(), key, Some(value));
            }
            None => {
                read.query.revalidate();
            }
        }
        true
    }

    /// `None` when no reading is subscribed on `route`, the connection the rename
    /// goes out on: there is then nothing to show it on or to match its answer to.
    ///
    /// Until its answer arrives, `name` stays shown over every reading that comes
    /// in, so the answer to an earlier rename cannot hide a later one.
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
        let renames = read.writes.get_or_insert_default();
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

    /// Like [`Self::finish_backlight_write`], only the read subscribed on `route`
    /// takes the answer, and an answer older than one already taken is dropped.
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
        let renames = read.writes.get_or_insert_default();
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
                publish(self.client.as_ref(), key, Some(value));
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

    #[must_use]
    pub(crate) fn host_rename_refusal(&self, key: &DeviceKey) -> Option<&HostRenameRefusal> {
        self.easy_switch
            .get(key)
            .and_then(|read| read.writes.as_ref())
            .and_then(|renames| renames.refused.as_ref())
    }

    fn cache(&self) -> Option<(SwrClient, Arc<dyn Runtime>)> {
        Some((
            self.client.as_ref()?.clone(),
            self.runtime.as_ref()?.clone(),
        ))
    }

    fn take_flight(&mut self) -> u64 {
        let flight = self.next_flight;
        self.next_flight = self.next_flight.saturating_add(1);
        flight
    }
}

fn query_key<T: DeviceSetting>(key: &DeviceKey) -> (&'static str, &'static str, String) {
    (ROOT, T::KIND, key.to_string())
}

/// Discards a fetch still in flight.
fn publish<T: DeviceSetting>(client: Option<&SwrClient>, key: &DeviceKey, value: Cached<T>) {
    if let Some(client) = client {
        client.set::<_, Cached<T>, WriteError>(query_key::<T>(key), value);
    }
}

/// A subscription is made for a device new to this window, one back from
/// absence, or one on a new route. A fresh entry starts that read on its own;
/// an entry [`DeviceReads::forget`] emptied, or one holding a write's optimistic
/// value, does not, because these queries are immutable. Only now that
/// subscribing has made this fetcher the entry's — fetchers are last-wins —
/// does invalidating read over the subscription's own route rather than the
/// last one.
pub(super) fn read_through<T>(
    client: &SwrClient,
    key: impl IntoKeyPrefix,
    handle: &QueryHandle<Cached<T>, WriteError>,
) where
    T: MaybeSend + MaybeSync + 'static,
{
    if !handle.snapshot().is_validating {
        client.invalidate(key);
    }
}

async fn read_ipc<T: DeviceSetting>(
    route: DeviceRoute,
    commands: mpsc::UnboundedSender<Command>,
) -> Result<Cached<T>, WriteError> {
    let (reply, result) = oneshot::channel();
    commands
        .send(T::request(route, reply))
        .map_err(|_| WriteError::AgentUnavailable)?;
    result
        .await
        .map_err(|_| WriteError::AgentUnavailable)?
        .map(|value| Some(Arc::new(value)))
}

fn project_load<T: DeviceSetting>(state: &QueryState<Cached<T>, WriteError>) -> Load<Arc<T>> {
    let data = state.data.as_deref().and_then(Option::as_ref);
    if state.is_validating && data.is_none() {
        return Load::Loading;
    }
    if !state.is_validating
        && let Some(error) = state.error.as_deref()
    {
        return if T::is_permanent(error) {
            Load::Unsupported(error.to_string())
        } else {
            Load::Failed(error.to_string())
        };
    }
    data.cloned().map_or(Load::Unknown, Load::Ready)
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
            is_optimistic: false,
            is_mutating: false,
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
            project_load(&state::<DpiInfo>(None, None, false, false)),
            Load::Unknown
        );
        assert_eq!(
            project_load(&state::<DpiInfo>(None, None, true, true)),
            Load::Loading
        );
        assert_eq!(
            project_load(&state(
                Some(Arc::new(Some(info.clone()))),
                None,
                false,
                false
            )),
            Load::Ready(info.clone())
        );
        assert_eq!(
            project_load(&state(
                Some(Arc::new(Some(info.clone()))),
                None,
                false,
                true
            )),
            Load::Ready(info.clone())
        );
        assert!(matches!(
            project_load(&state(
                Some(Arc::new(Some(info))),
                Some(Arc::new(WriteError::AgentUnavailable)),
                false,
                false,
            )),
            Load::Failed(_)
        ));
        assert!(matches!(
            project_load(&state::<DpiInfo>(
                None,
                Some(Arc::new(WriteError::EmptyDpiList)),
                false,
                false,
            )),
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
            project_load(&validating),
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
            attempt_count(WriteError::AgentUnavailable, SmartShiftStatus::is_permanent).await,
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
                SmartShiftStatus::is_permanent,
            )
            .await,
            1
        );
        assert_eq!(
            attempt_count(WriteError::EmptyDpiList, DpiInfo::is_permanent).await,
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
                ReportRateInfo::is_permanent,
            )
            .await,
            1
        );
        assert_eq!(
            attempt_count(WriteError::AgentUnavailable, ReportRateInfo::is_permanent).await,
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
                EasySwitchHosts::is_permanent,
            )
            .await,
            1
        );
        assert_eq!(
            attempt_count(WriteError::AgentUnavailable, EasySwitchHosts::is_permanent).await,
            3
        );
    }
}
