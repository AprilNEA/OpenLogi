//! SWR-backed device-setting reads keyed by device identity.
//!
//! [`DeviceSetting`] names what sets one setting's read apart from the
//! others; [`DeviceReads`] subscribes, retries, projects and forgets them all
//! the same way.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, Subscription};
use openlogi_core::binding::{FlashBindingsState, FlashWrite};
use openlogi_core::hid::{
    BacklightChange, BacklightState, DeviceRoute, Dpi, DpiInfo, EasySwitchHosts, FlashProfiles,
    FnLockState, ForceSensingInfo, HostSlot, OnboardState, PointerSpeed, ReportRateInfo,
    SidetoneLevel, SmartShiftStatus, WriteError,
};
use swr_core::{
    IntoKeyPrefix, MaybeSend, MaybeSync, QueryHandle, QueryOptions, QueryState, Retry, RetryPolicy,
    Runtime, SwrClient,
};
use swr_gpui::Query;
use tokio::sync::{mpsc, oneshot};

use super::ipc::{
    Command, ReadBacklight, ReadDpi, ReadEasySwitchHosts, ReadFlashBindings, ReadFlashProfiles,
    ReadFnLock, ReadForceSensing, ReadOnboard, ReadPointerSpeed, ReadReportRate, ReadSidetone,
    ReadSmartShift,
};
use crate::state::{
    AppState, ConfigKey, DeviceRecord, HostRenameRefusal, Load, StateEvent, WriteId, WriteTracker,
};

const ROOT: &str = "device-read";

pub(super) const READ_RETRY_POLICY: RetryPolicy = RetryPolicy {
    // Retry at once: a wait would add latency to device tabs.
    interval: Duration::ZERO,
    max_retries: Some(2),
};

/// How long after an answer a setting the agent is still changing is read
/// again (see [`DeviceSetting::settling`]).
const REREAD_WAIT: Duration = Duration::from_millis(600);

type Cached<T> = Option<Arc<T>>;
type Reply<T> = oneshot::Sender<Result<T, WriteError>>;
type Reads<T> = BTreeMap<ConfigKey, DeviceRead<T>>;

/// A setting [`DeviceReads`] reads, identified by the value the device
/// answers with.
pub(crate) trait DeviceSetting: PartialEq + MaybeSend + MaybeSync + Sized + 'static {
    /// This setting's part of the cache key, so unique to it.
    const KIND: &'static str;

    const REPORTS_UNCHANGED: bool = false;

    fn supported(record: &DeviceRecord) -> bool;

    /// Local writes the device has not answered yet, shown over its readings.
    /// `()` for a setting that shows a reading as it is.
    type Writes: Default;

    fn reads(reads: &DeviceReads) -> &Reads<Self>;

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self>;

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command;

    fn changed(key: ConfigKey) -> StateEvent;

    /// A permanent error is not retried and shows the setting as unsupported.
    fn is_permanent(error: &WriteError) -> bool {
        feature_unsupported(error)
    }

    fn shown(_writes: &mut Self::Writes, reading: Arc<Self>) -> Arc<Self> {
        reading
    }

    /// Called before [`Self::changed`] goes out. `confirms` is the write the
    /// query was started to confirm.
    fn answered(
        _state: &mut AppState,
        _key: &ConfigKey,
        _query: &QueryState<Cached<Self>, WriteError>,
        _confirms: Option<WriteId>,
    ) {
    }

    /// Called for every state of the query, before it is shown. Whether
    /// [`Self::changed`] goes out even when nothing shown changes.
    fn observed(
        _state: &mut AppState,
        _key: &ConfigKey,
        _load: &Load<Arc<Self>>,
        _query: &QueryState<Cached<Self>, WriteError>,
    ) -> bool {
        false
    }

    /// Whether the agent is still changing the value shown, so it is read
    /// again until it settles.
    fn settling(_state: &mut AppState, _key: &ConfigKey) -> bool {
        false
    }
}

impl DeviceSetting for DpiInfo {
    const KIND: &'static str = "dpi";
    type Writes = ();

    fn supported(record: &DeviceRecord) -> bool {
        record.capabilities_or_presumed().pointer
    }

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.dpi
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.dpi
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadDpi { route, reply }.into()
    }

    fn changed(key: ConfigKey) -> StateEvent {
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
        key: &ConfigKey,
        _query: &QueryState<Cached<Self>, WriteError>,
        _confirms: Option<WriteId>,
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

    fn supported(_record: &DeviceRecord) -> bool {
        true
    }

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.smartshift
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.smartshift
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadSmartShift { route, reply }.into()
    }

    fn changed(key: ConfigKey) -> StateEvent {
        StateEvent::SmartShiftChanged(key)
    }

    fn answered(
        state: &mut AppState,
        key: &ConfigKey,
        query: &QueryState<Cached<Self>, WriteError>,
        confirms: Option<WriteId>,
    ) {
        if smartshift_read_is_settled(query)
            && let Some(write_id) = confirms
        {
            state.apply_smartshift_read(key, write_id);
        }
    }
}

impl DeviceSetting for FnLockState {
    const KIND: &'static str = "fn-lock";
    type Writes = ();

    fn supported(record: &DeviceRecord) -> bool {
        record.capabilities.is_some_and(|caps| caps.fn_lock)
    }

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.fn_lock
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.fn_lock
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadFnLock { route, reply }.into()
    }

    fn changed(key: ConfigKey) -> StateEvent {
        StateEvent::FnLockChanged(key)
    }
}

impl DeviceSetting for ReportRateInfo {
    const KIND: &'static str = "report-rate";
    type Writes = ();

    fn supported(record: &DeviceRecord) -> bool {
        record.capabilities.is_some_and(|caps| caps.report_rate)
    }

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.report_rate
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.report_rate
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadReportRate { route, reply }.into()
    }

    fn changed(key: ConfigKey) -> StateEvent {
        StateEvent::ReportRateChanged(key)
    }
}

impl DeviceSetting for PointerSpeed {
    const KIND: &'static str = "pointer-speed";
    type Writes = ();

    fn supported(record: &DeviceRecord) -> bool {
        record.capabilities.is_some_and(|caps| caps.pointer_scaling)
    }

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.pointer_speed
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.pointer_speed
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadPointerSpeed { route, reply }.into()
    }

    fn changed(key: ConfigKey) -> StateEvent {
        StateEvent::PointerSpeedChanged(key)
    }
}

impl DeviceSetting for SidetoneLevel {
    const KIND: &'static str = "sidetone";
    type Writes = ();

    fn supported(record: &DeviceRecord) -> bool {
        record.capabilities.is_some_and(|caps| caps.sidetone)
    }

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.sidetone
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.sidetone
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadSidetone { route, reply }.into()
    }

    fn changed(key: ConfigKey) -> StateEvent {
        StateEvent::SidetoneChanged(key)
    }
}

impl DeviceSetting for ForceSensingInfo {
    const KIND: &'static str = "force-sensing";
    type Writes = ();

    fn supported(record: &DeviceRecord) -> bool {
        record.capabilities.is_some_and(|caps| caps.force_sensing)
    }

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.force_sensing
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.force_sensing
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadForceSensing { route, reply }.into()
    }

    fn changed(key: ConfigKey) -> StateEvent {
        StateEvent::ForceSensingChanged(key)
    }
}

impl DeviceSetting for BacklightState {
    const KIND: &'static str = "backlight";
    type Writes = BacklightWrites;

    fn supported(record: &DeviceRecord) -> bool {
        record.capabilities.is_some_and(|caps| caps.backlight)
    }

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.backlight
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.backlight
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadBacklight { route, reply }.into()
    }

    fn changed(key: ConfigKey) -> StateEvent {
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

    fn supported(record: &DeviceRecord) -> bool {
        record.capabilities.is_some_and(|caps| caps.easy_switch)
    }

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.easy_switch
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.easy_switch
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadEasySwitchHosts { route, reply }.into()
    }

    fn changed(key: ConfigKey) -> StateEvent {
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

    fn supported(record: &DeviceRecord) -> bool {
        record
            .capabilities
            .is_some_and(|caps| caps.onboard_profiles)
    }

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.onboard
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.onboard
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadOnboard { route, reply }.into()
    }

    fn changed(key: ConfigKey) -> StateEvent {
        StateEvent::OnboardChanged(key)
    }
}

/// The bindings a flash mouse (the G700) holds.
impl DeviceSetting for FlashBindingsState {
    const KIND: &'static str = "flash-bindings";
    type Writes = ();

    fn supported(record: &DeviceRecord) -> bool {
        record.flash_layout().is_some()
    }

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.flash_slots
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.flash_slots
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadFlashBindings { route, reply }.into()
    }

    fn changed(key: ConfigKey) -> StateEvent {
        StateEvent::BindingsChanged(key)
    }

    fn answered(
        state: &mut AppState,
        key: &ConfigKey,
        _query: &QueryState<Cached<Self>, WriteError>,
        _confirms: Option<WriteId>,
    ) {
        // The Buttons panel edits the profile the mouse plays.
        if let Some(page) = state
            .device_reads_mut()
            .ready::<Self>(key)
            .and_then(|reading| reading.page)
        {
            state.follow_flash_profile(key, page);
        }
    }

    fn settling(state: &mut AppState, key: &ConfigKey) -> bool {
        state
            .device_reads_mut()
            .ready::<Self>(key)
            .is_some_and(|reading| flash_writing(&reading.write))
    }
}

/// The onboard profiles of a flash mouse (the G700).
impl DeviceSetting for FlashProfiles {
    const KIND: &'static str = "flash-profiles";
    type Writes = ();

    fn supported(record: &DeviceRecord) -> bool {
        record.flash_layout().is_some()
    }

    fn reads(reads: &DeviceReads) -> &Reads<Self> {
        &reads.flash_profiles
    }

    fn reads_mut(reads: &mut DeviceReads) -> &mut Reads<Self> {
        &mut reads.flash_profiles
    }

    fn request(route: DeviceRoute, reply: Reply<Self>) -> Command {
        ReadFlashProfiles { route, reply }.into()
    }

    fn changed(key: ConfigKey) -> StateEvent {
        StateEvent::OnboardChanged(key)
    }

    /// A reading that finds the mouse playing another profile than the last
    /// one re-reads everything that profile decides: the bindings, the DPI
    /// and the report rate. One that ends a wait for DPI modes re-reads the
    /// DPI when none of them holds the one shown: the mouse left a mode that
    /// was removed.
    fn observed(
        state: &mut AppState,
        key: &ConfigKey,
        load: &Load<Arc<Self>>,
        query: &QueryState<Cached<Self>, WriteError>,
    ) -> bool {
        let awaited = state.flash_modes_awaited(key);
        // A reading still in flight shows what was cached before it: only
        // a completed one tells where a profile copy stands.
        if let Load::Ready(reading) = load
            && let Some(read_at) = query.updated_at.filter(|_| !query.is_validating)
        {
            state.settle_flash_copy(key, reading, read_at);
        }
        let modes_settled = awaited && !state.flash_modes_awaited(key);
        if let Load::Ready(reading) = load {
            let reads = state.device_reads_mut();
            if reads
                .ready::<Self>(key)
                .is_some_and(|shown| shown.played_page() != reading.played_page())
            {
                reads.refresh::<FlashBindingsState>(key);
                reads.refresh::<DpiInfo>(key);
                reads.refresh::<ReportRateInfo>(key);
            } else if modes_settled
                && let Some(active) = &reading.active
                && reads
                    .ready::<DpiInfo>(key)
                    .is_some_and(|dpi| !active.enabled_dpi_modes().contains(&dpi.current))
            {
                reads.refresh::<DpiInfo>(key);
            }
        }
        // The reading that ends a wait may show nothing new, yet the DPI
        // presets it locked are free again.
        modes_settled
    }

    /// A wait for DPI modes ends only on a later reading, idle or not.
    fn settling(state: &mut AppState, key: &ConfigKey) -> bool {
        state.flash_modes_awaited(key)
            || state
                .device_reads_mut()
                .ready::<Self>(key)
                .is_some_and(|reading| flash_writing(&reading.write))
    }
}

/// Whether a write of a mouse's flash is queued or running.
fn flash_writing(write: &FlashWrite) -> bool {
    matches!(write, FlashWrite::Pending | FlashWrite::Writing)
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
    force_sensing: Reads<ForceSensingInfo>,
    backlight: Reads<BacklightState>,
    easy_switch: Reads<EasySwitchHosts>,
    onboard: Reads<OnboardState>,
    flash_slots: Reads<FlashBindingsState>,
    flash_profiles: Reads<FlashProfiles>,
    /// The settings a read of which is already waiting to be repeated, by
    /// [`DeviceSetting::KIND`]: one at a time, however often a query reports.
    rereads: BTreeSet<(&'static str, ConfigKey)>,
}

/// The agent applies renames one at a time in the order they were sent, so the
/// answer to one also covers every earlier rename, and none of the later ones.
#[derive(Default)]
pub(crate) struct HostRenames {
    writes: WriteTracker<(HostSlot, String)>,
    /// Without the pending names.
    reading: Option<Arc<EasySwitchHosts>>,
    /// Kept until another rename is sent or one lands.
    refused: Option<HostRenameRefusal>,
}

impl HostRenames {
    fn shown(&self, hosts: Arc<EasySwitchHosts>) -> Arc<EasySwitchHosts> {
        if !self.writes.has_pending() {
            return hosts;
        }
        let mut shown = (*hosts).clone();
        for (slot, name) in self.writes.pending() {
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
    writes: WriteTracker<BacklightChange>,
    /// An observed revision may be newer than an outstanding RPC's readback.
    /// Read again once local intent settles rather than trusting that reply.
    refresh_after_pending: bool,
}

impl BacklightWrites {
    /// Each change sets one control, so applying again one that `state` already
    /// holds changes nothing: a reading taken after some of them landed shows the
    /// same as one taken before.
    fn shown(&self, state: Arc<BacklightState>) -> Arc<BacklightState> {
        if !self.writes.has_pending() {
            return state;
        }
        let shown = self.writes.pending().fold(*state, |shown, &change| {
            if shown.accepts(change) {
                shown.changed(change)
            } else {
                shown
            }
        });
        Arc::new(shown)
    }
}

/// Expands `$body` once per setting, with `$setting` naming it.
macro_rules! for_each_setting {
    ($setting:ident => $body:expr) => {
        for_each_setting!(@ $setting $body;
            DpiInfo SmartShiftStatus FnLockState ReportRateInfo PointerSpeed
            SidetoneLevel ForceSensingInfo BacklightState EasySwitchHosts OnboardState
            FlashBindingsState FlashProfiles)
    };
    (@ $setting:ident $body:expr; $($read:ident)*) => {
        $({
            type $setting = $read;
            $body;
        })*
    };
}

impl DeviceReads {
    /// Called after the GPUI app exists.
    pub(crate) fn connect(&mut self, client: SwrClient, runtime: Arc<dyn Runtime>) {
        self.client = Some(client);
        self.runtime = Some(runtime);
    }

    pub(crate) fn ensure<T: DeviceSetting>(
        &mut self,
        key: ConfigKey,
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
        key: ConfigKey,
        route: DeviceRoute,
        write_id: WriteId,
        commands: mpsc::UnboundedSender<Command>,
        cx: &mut Context<AppState>,
    ) -> bool {
        self.subscribe::<SmartShiftStatus>(key, route, Some(write_id), commands, cx)
    }

    /// `confirms` is the local write this read confirms, or `None` to read the
    /// device afresh.
    fn subscribe<T: DeviceSetting>(
        &mut self,
        key: ConfigKey,
        route: DeviceRoute,
        confirms: Option<WriteId>,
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
            move |_| {
                let route = fetch_route.clone();
                read_ipc(move |reply| T::request(route, reply), commands.clone())
            },
            READ_RETRY_POLICY,
        )
        .retry_if(|error| !T::is_permanent(error));
        let handle = client.subscribe(query_key::<T>(&key), fetcher, QueryOptions::immutable());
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
        let load = project_load(query.read(cx), T::is_permanent);
        let observed_key = key.clone();
        let observer = cx.observe(query.state(), move |state, query_state, cx| {
            let query_state = query_state.read(cx);
            let load = project_load(query_state, T::is_permanent);
            if !state
                .device_reads_mut()
                .is_current::<T>(&observed_key, flight)
            {
                return;
            }
            let announced = T::observed(state, &observed_key, &load, query_state);
            if state.device_reads_mut().update(&observed_key, flight, load) || announced {
                T::answered(state, &observed_key, query_state, confirms);
                cx.emit(T::changed(observed_key.clone()));
            }
            if T::settling(state, &observed_key) {
                Self::reread_later::<T>(state, &observed_key, cx);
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
    pub(crate) fn load<T: DeviceSetting>(&self, key: &ConfigKey) -> Option<&Load<Arc<T>>> {
        T::reads(self).get(key).map(|read| &read.load)
    }

    /// The value shown, when one is.
    fn ready<T: DeviceSetting>(&self, key: &ConfigKey) -> Option<Arc<T>> {
        match self.load::<T>(key)? {
            Load::Ready(reading) => Some(Arc::clone(reading)),
            _ => None,
        }
    }

    fn is_current<T: DeviceSetting>(&self, key: &ConfigKey, flight: u64) -> bool {
        T::reads(self)
            .get(key)
            .is_some_and(|read| read.flight == flight)
    }

    /// Joins a read in flight, unlike [`Self::refresh`]: a read slower than
    /// [`REREAD_WAIT`] would otherwise be discarded by each repeat and never
    /// answer.
    fn reread_later<T: DeviceSetting>(
        state: &mut AppState,
        key: &ConfigKey,
        cx: &mut Context<AppState>,
    ) {
        let reread = (T::KIND, key.clone());
        if !state.device_reads_mut().rereads.insert(reread.clone()) {
            return;
        }
        cx.spawn(async move |state, cx| {
            cx.background_executor().timer(REREAD_WAIT).await;
            state
                .update(cx, |state, _| {
                    state.device_reads_mut().rereads.remove(&reread);
                    if T::settling(state, &reread.1)
                        && let Some(read) = T::reads(state.device_reads_mut()).get(&reread.1)
                    {
                        read.query.revalidate();
                    }
                })
                .ok();
        })
        .detach();
    }

    /// A local write supersedes a fetch still in flight, so a pre-write reading
    /// cannot land on top of it.
    ///
    /// An answer from a route the device has since left still holds, because
    /// the value belongs to the device. A report rate depends on the
    /// connection and goes through [`Self::set_report_rate_ready`] instead.
    pub(crate) fn set_ready<T: DeviceSetting<Writes = ()>>(&mut self, key: &ConfigKey, value: T) {
        let value = Arc::new(value);
        publish(self.client.as_ref(), key, Some(value.clone()));
        if let Some(read) = T::reads_mut(self).get_mut(key) {
            read.load = Load::Ready(value);
        }
    }

    /// For after a write the device refused, or a change it announced, when the
    /// shown value is no longer known to be its own. The last value stays on
    /// screen while it answers.
    pub(crate) fn refresh<T: DeviceSetting>(&mut self, key: &ConfigKey) {
        if T::reads(self).contains_key(key)
            && let Some(client) = &self.client
        {
            // A revision can arrive after the old fetch sampled hardware.
            // Invalidation fences that result instead of joining its flight.
            client.invalidate(query_key::<T>(key));
        }
    }

    pub(crate) fn retry<T: DeviceSetting>(&mut self, key: &ConfigKey) {
        let Some(read) = T::reads_mut(self).get_mut(key) else {
            return;
        };
        if !matches!(read.load, Load::Ready(_)) {
            read.load = Load::Loading;
        }
        read.query.revalidate();
    }

    /// SmartShift's failure may also be a write's, which
    /// [`AppState::retry_smartshift`] settles, so call that first.
    pub(crate) fn retry_failed(&mut self, key: &ConfigKey) {
        for_each_setting!(Setting => {
            if matches!(self.load::<Setting>(key), Some(Load::Failed(_))) {
                self.retry::<Setting>(key);
            }
        });
    }

    fn update<T: DeviceSetting>(
        &mut self,
        key: &ConfigKey,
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

    fn forget<T: DeviceSetting>(&mut self, key: &ConfigKey) {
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

    pub(crate) fn remove(&mut self, key: &ConfigKey) {
        for_each_setting!(Setting => self.forget::<Setting>(key));
    }

    pub(crate) fn retain_present(&mut self, present: impl Fn(&ConfigKey) -> bool) {
        let mut keys = BTreeSet::new();
        for_each_setting!(Setting => keys.extend(Setting::reads(self).keys().cloned()));
        for key in keys.into_iter().filter(|key| !present(key)) {
            self.remove(&key);
        }
    }

    /// Covers only the settings such a report can concern (see
    /// [`PairedDevice::settings_revision`]).
    ///
    /// [`PairedDevice::settings_revision`]: openlogi_core::device::PairedDevice::settings_revision
    pub(crate) fn revalidate_device_settings(&mut self, key: &ConfigKey) {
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
        // A flash mouse that switched profile plays that profile's buttons.
        self.refresh::<FlashProfiles>(key);
        self.refresh::<FlashBindingsState>(key);
        self.refresh::<ReportRateInfo>(key);
        self.refresh::<PointerSpeed>(key);
        self.refresh::<ForceSensingInfo>(key);
        if let Some(read) = self.backlight.get_mut(key) {
            if read.writes.writes.has_pending() {
                read.writes.refresh_after_pending = true;
            }
            if let Some(client) = &self.client {
                // Do not join a read begun before this revision. Its answer
                // predates the device change, even when it arrives later.
                client.invalidate(query_key::<BacklightState>(key));
            }
        }
    }

    /// Only a ready reading takes the value, because the supported values come from
    /// the device's own read.
    pub(crate) fn set_dpi_current(&mut self, key: &ConfigKey, current: Dpi) {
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
        key: &ConfigKey,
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
    pub(crate) fn refresh_report_rate(&mut self, key: &ConfigKey, route: &DeviceRoute) -> bool {
        if !self.report_rate_is_on(key, route) {
            return false;
        }
        self.refresh::<ReportRateInfo>(key);
        true
    }

    fn report_rate_is_on(&self, key: &ConfigKey, route: &DeviceRoute) -> bool {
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
        key: &ConfigKey,
        route: &DeviceRoute,
        change: BacklightChange,
        shown: BacklightState,
    ) -> Option<WriteId> {
        let read = self
            .backlight
            .get_mut(key)
            .filter(|read| read.route == *route)?;
        let value = Arc::new(shown);
        read.load = Load::Ready(value.clone());
        let write = read.writes.writes.begin(change);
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
        key: &ConfigKey,
        route: &DeviceRoute,
        write: WriteId,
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
        if !writes.writes.finish(write) {
            return false;
        }
        if !writes.writes.has_pending() && std::mem::take(&mut writes.refresh_after_pending) {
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
        key: &ConfigKey,
        route: &DeviceRoute,
        slot: HostSlot,
        name: &str,
    ) -> Option<WriteId> {
        let read = self
            .easy_switch
            .get_mut(key)
            .filter(|read| read.route == *route)?;
        let Load::Ready(shown) = &read.load else {
            return None;
        };
        let renames = read.writes.get_or_insert_default();
        if !renames.writes.has_pending() {
            renames.reading = Some(shown.clone());
        }
        let write = renames.writes.begin((slot, name.to_owned()));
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
        key: &ConfigKey,
        route: &DeviceRoute,
        write: WriteId,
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
        let slot = renames.writes.get(write).map(|(slot, _)| *slot);
        if !renames.writes.finish(write) {
            return false;
        }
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
    pub(crate) fn host_rename_refusal(&self, key: &ConfigKey) -> Option<&HostRenameRefusal> {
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

fn query_key<T: DeviceSetting>(key: &ConfigKey) -> (&'static str, &'static str, String) {
    (ROOT, T::KIND, key.to_string())
}

/// Discards a fetch still in flight.
fn publish<T: DeviceSetting>(client: Option<&SwrClient>, key: &ConfigKey, value: Cached<T>) {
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

pub(super) async fn read_ipc<T>(
    request: impl FnOnce(Reply<T>) -> Command,
    commands: mpsc::UnboundedSender<Command>,
) -> Result<Cached<T>, WriteError> {
    let (reply, result) = oneshot::channel();
    commands
        .send(request(reply))
        .map_err(|_| WriteError::AgentUnavailable)?;
    result
        .await
        .map_err(|_| WriteError::AgentUnavailable)?
        .map(|value| Some(Arc::new(value)))
}

pub(super) fn feature_unsupported(error: &WriteError) -> bool {
    matches!(error, WriteError::FeatureUnsupported { .. })
}

pub(super) fn project_load<T>(
    state: &QueryState<Cached<T>, WriteError>,
    is_permanent: impl FnOnce(&WriteError) -> bool,
) -> Load<Arc<T>> {
    let data = state.data.as_deref().and_then(Option::as_ref);
    if state.is_validating && data.is_none() {
        return Load::Loading;
    }
    if !state.is_validating
        && let Some(error) = state.error.as_deref()
    {
        return if is_permanent(error) {
            Load::Unsupported(error.clone())
        } else {
            Load::Failed(error.clone())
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
        let project_load = |state: &QueryState<Cached<DpiInfo>, WriteError>| {
            super::project_load(state, DpiInfo::is_permanent)
        };
        let info = Arc::new(DpiInfo {
            current: Dpi::new(1600),
            capabilities: DpiCapabilities::new(vec![800, 1600]).expect("valid DPI list"),
        });
        assert_eq!(
            project_load(&state(None, None, false, false)),
            Load::Unknown
        );
        assert_eq!(project_load(&state(None, None, true, true)), Load::Loading);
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
        assert_eq!(
            project_load(&state(
                Some(Arc::new(Some(info))),
                Some(Arc::new(WriteError::AgentUnavailable)),
                false,
                false,
            )),
            Load::Failed(WriteError::AgentUnavailable)
        );
        assert_eq!(
            project_load(&state(
                None,
                Some(Arc::new(WriteError::EmptyDpiList)),
                false,
                false,
            )),
            Load::Unsupported(WriteError::EmptyDpiList)
        );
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
            project_load(&validating, SmartShiftStatus::is_permanent),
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
