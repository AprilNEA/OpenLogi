//! The handles the orchestrator hands to the hook, the watchers and the IPC
//! server, and the device reads and writes made through them.

use std::sync::atomic::AtomicU64;
use std::sync::{Arc, PoisonError, RwLock};

use openlogi_core::config::Config;
use openlogi_hid::{
    AutoSleep, BacklightChange, BacklightState, CaptureChannelSlot, ChannelPool, ChannelRegistry,
    DeviceIoGate, DeviceRoute, DisableKeysMask, Dpi, DpiInfo, EasySwitchHosts, Equalizer,
    EqualizerKind, FnLockState, ForceSensingInfo, HidppOperation, LogiVoiceEffect, MicGain,
    MicrophoneStatus, PointerSpeed, ReportRate, ReportRateInfo, SidetoneLevel, SmartShiftStatus,
    WriteError,
};
use tracing::warn;

use crate::capture_plan::SharedCapturePlans;
use crate::flow::FlowController;
use crate::hardware::{DeviceAccess, DeviceOp, HardwareContext, WriteOrder, show_precision_led};
use crate::observable::ObservableState;
use crate::pointer_speed::{AppWrite, SavedSpeed};
use crate::receiver_access::ReceiverAccess;
use crate::runtime::hook::SharedHookMaps;
use crate::runtime::scroll::ScrollPreferences;
use crate::watchers::host_switch::{HostSwitchLinks, LinkedHostSwitch};
use crate::watchers::inventory::InventoryRefresh;
use crate::watchers::key_display::SharedKeyDisplaySpecs;
use crate::watchers::keyboard::SharedKeyboardSpecs;
use crate::watchers::light::WatchedLights;
use crate::{DpiCycles, PointerSpeeds};

use super::publish::{Publications, write_value};

/// The orchestrator remains the sole producer for its watch-backed projections;
/// consumers receive only read capabilities through this type.
#[derive(Clone)]
pub struct SharedHandles {
    pub(super) hardware: HardwareContext,
    /// Behind one lock so a rebuild publishes both maps atomically (see
    /// [`HookMaps`]).
    ///
    /// [`HookMaps`]: crate::runtime::hook::HookMaps
    pub hook_maps: SharedHookMaps,
    /// Not per-app-profile in M1 (spec non-goal), so a single shared map.
    pub keyboard_bindings: crate::runtime::hook::SharedKeyboardBindings,
    /// Read without taking the orchestrator/config lock.
    pub scroll_preferences: Arc<ScrollPreferences>,
    pub dpi_cycle: Arc<RwLock<DpiCycles>>,
    /// Capture plans for online enabled devices, plus the latest route of
    /// every online physical device. A disabled device stays out of the plans
    /// so capture leaves it native, but its route remains for restoration.
    pub capture_plans: SharedCapturePlans,
    pub capture_channel: CaptureChannelSlot,
    /// Exact-route channels owned and published by the inventory enumerator.
    pub channel_registry: ChannelRegistry,
    /// Host-lifecycle gate shared by every producer of proactive device I/O.
    pub device_io: DeviceIoGate,
    /// Shared transport pool used by long-running host-switch sessions.
    pub channel_pool: ChannelPool,
    /// The keyboard key-capture watcher's targets + bindings: one per enabled
    /// keyboard-family device with bound keys, empty while none has any.
    pub keyboard_specs: SharedKeyboardSpecs,
    /// The mouse-oriented [`Self::capture_channel`] points elsewhere. Last writer
    /// wins; a write uses it only when it matches the write's route.
    pub keyboard_channel: CaptureChannelSlot,
    /// What every online keypad's LCD keys should show; empty while no
    /// keypad with display keys is present.
    pub key_display_specs: SharedKeyDisplaySpecs,
    /// Incremented when a device reconnects or the system wakes, so capture
    /// sessions re-arm volatile HID++ control diversion even when route and
    /// online flags look unchanged.
    pub capture_rearm_generation: Arc<AtomicU64>,
    /// Pairing/host transitions are exclusive; capture sessions share under read
    /// leases.
    pub receiver_access: ReceiverAccess,
    /// Dormant until the agent arms it.
    pub flow: FlowController,
    /// Shared by every device access built from these handles, so two slots of one
    /// receiver queue behind each other before either starts its response timeout.
    transport_turns: crate::hardware::TransportTurns,
    /// Keyboard → pointing-device routes resolved from `config.toml`.
    pub host_switch_links: HostSwitchLinks,
    /// Moves a linked keyboard and its pointing devices together, for an
    /// Easy-Switch action fired on either.
    pub linked_host_switch: LinkedHostSwitch,
    /// The online lights to watch for changes made on the light itself.
    pub watched_lights: WatchedLights,
    pub(super) pointer_speeds: Arc<PointerSpeeds>,
    pub(super) write_orders: WriteOrders,
    /// `None` while no watcher runs.
    inventory_refresh: Arc<RwLock<Option<InventoryRefresh>>>,
    /// The `0x0003` unit ID of the one device these handles reach; `None` for the
    /// agent's own handles, which reach whichever device is on a route.
    reaching: Option<[u8; 4]>,
}

/// Each order numbers the writes of one setting per device, so a later request
/// never lands before an earlier one.
#[derive(Clone, Default)]
pub(super) struct WriteOrders {
    pub(super) fn_lock: WriteOrder,
    pub(super) report_rate: WriteOrder,
    /// Shared by the reconnect reapply and the pushes after a config reload or a
    /// change to the published software reversal.
    pub(super) wheel: WriteOrder,
    force_sensing: WriteOrder,
    sidetone: WriteOrder,
    mute_led: WriteOrder,
    mic_gain: WriteOrder,
    auto_sleep: WriteOrder,
    headset_tones: WriteOrder,
    eco_mode: WriteOrder,
    logi_voice: WriteOrder,
    /// One order per LOGI VOICE effect, in [`LogiVoiceEffect::ALL`] order: a
    /// newer switch of one effect supersedes only that effect's older switch.
    logi_voice_effects: [WriteOrder; LogiVoiceEffect::ALL.len()],
    equalizer: WriteOrder,
    backlight: WriteOrder,
    host_name: WriteOrder,
    pub(super) host_switch: WriteOrder,
    pub(super) follower_cookies: WriteOrder,
    /// Saved policy and manual writes share intent identity, not retry order.
    pub(super) disabled_keys: WriteOrder<Option<DisableKeysMask>>,
}

impl SharedHandles {
    /// Every backend-dependent handle is derived from `hardware`.
    pub(super) fn new(
        config: &Config,
        observable: &Arc<ObservableState>,
        hardware: HardwareContext,
        publications: &Publications,
    ) -> Self {
        let receiver_access = ReceiverAccess::default();
        let channel_registry = ChannelRegistry::default();
        let flow = FlowController::new(
            &config.flow,
            Arc::clone(observable),
            channel_registry.clone(),
            hardware.channel_pool(),
            receiver_access.clone(),
            hardware.device_io(),
        );
        let host_switch_links = publications.host_switch_links.subscribe();
        Self {
            device_io: hardware.device_io(),
            channel_pool: hardware.channel_pool(),
            hardware,
            hook_maps: Arc::default(),
            keyboard_bindings: Arc::new(RwLock::new(config.keyboard.bindings.clone())),
            scroll_preferences: Arc::new(ScrollPreferences::new(
                config.app_settings.smooth_scroll,
                config.app_settings.vertical_scroll_sensitivity,
            )),
            dpi_cycle: Arc::default(),
            capture_plans: publications.capture_plans.subscribe(),
            capture_channel: Arc::default(),
            channel_registry,
            keyboard_specs: publications.keyboard_specs.subscribe(),
            keyboard_channel: Arc::default(),
            key_display_specs: publications.key_display_specs.subscribe(),
            capture_rearm_generation: Arc::default(),
            receiver_access,
            flow,
            transport_turns: crate::hardware::TransportTurns::default(),
            linked_host_switch: LinkedHostSwitch::new(&host_switch_links),
            host_switch_links,
            watched_lights: publications.watched_lights.subscribe(),
            pointer_speeds: Arc::default(),
            write_orders: WriteOrders::default(),
            inventory_refresh: Arc::default(),
            reaching: None,
        }
    }

    /// The hardware context these handles were built on.
    #[must_use]
    pub fn hardware(&self) -> HardwareContext {
        self.hardware.clone()
    }

    /// Device access through the mouse/pointer capture channel — the
    /// registry-confirmed capture channel or the exact current inventory
    /// channel that every device write already resolves through.
    #[must_use]
    pub fn device_access(&self) -> DeviceAccess {
        self.access_through(&self.capture_channel)
    }

    /// Same, but through the keyboard capture channel — Fn-lock writes run on
    /// the keyboard's own capture session, not the mouse-oriented
    /// [`Self::capture_channel`].
    #[must_use]
    pub fn keyboard_access(&self) -> DeviceAccess {
        self.access_through(&self.keyboard_channel)
    }

    fn access_through(&self, channel: &CaptureChannelSlot) -> DeviceAccess {
        DeviceAccess {
            channel: channel.clone(),
            registry: self.channel_registry.clone(),
            receiver_access: self.receiver_access.clone(),
            device_io: self.device_io.clone(),
            transport_turns: self.transport_turns.clone(),
        }
    }

    /// A write confirms that the device reporting `unit` through HID++ `0x0003` is
    /// still the one on the route before it writes, and refuses another one with
    /// [`WriteError::DeviceNotFound`] (see `DeviceOp::confirming`). An all-zero
    /// `unit`, which a device never probed has, names no device: the operations
    /// then reach whichever device is on the route.
    #[must_use]
    pub fn reaching(&self, unit: [u8; 4]) -> Self {
        Self {
            reaching: crate::hardware::known_unit(unit),
            ..self.clone()
        }
    }

    /// Bind a device operation to `route` through [`Self::device_access`].
    #[must_use]
    pub fn device(&self, route: &DeviceRoute) -> DeviceOp {
        self.device_access().op(route).confirming(self.reaching)
    }

    /// Bind a device operation to `route` through [`Self::keyboard_access`].
    #[must_use]
    pub fn keyboard_device(&self, route: &DeviceRoute) -> DeviceOp {
        self.keyboard_access().op(route).confirming(self.reaching)
    }

    /// The agent calls this once on a terminal exit, while inventory still
    /// publishes its channels. A handover or replacement skips it: the successor
    /// repaints on arrival, and its own exit hands control back.
    pub async fn release_rgb_control(&self) {
        crate::hardware::release_session_rgb_control(&self.device_access()).await;
    }

    /// Read the Fn-lock state of the keyboard at `route`, through the
    /// keyboard's own capture channel, as its writes go.
    pub async fn read_fn_lock(&self, route: &DeviceRoute) -> Result<FnLockState, WriteError> {
        self.keyboard_device(route)
            .run(HidppOperation::ReadFnLock, |c| async move {
                openlogi_hid::get_fn_lock_on(&c).await
            })
            .await
    }

    /// Read the backlight of the keyboard at `route`.
    pub async fn read_backlight(&self, route: &DeviceRoute) -> Result<BacklightState, WriteError> {
        self.device(route)
            .run(HidppOperation::ReadBacklight, |c| async move {
                openlogi_hid::get_backlight_on(&c).await
            })
            .await
    }

    /// Read the sidetone level of the headset at `route`.
    pub async fn read_sidetone(&self, route: &DeviceRoute) -> Result<SidetoneLevel, WriteError> {
        self.device(route)
            .run(HidppOperation::ReadSidetone, |c| async move {
                openlogi_hid::get_sidetone_on(&c).await
            })
            .await
    }

    /// Read the DPI and the DPI values of the mouse at `route`.
    pub async fn read_dpi(&self, route: &DeviceRoute) -> Result<DpiInfo, WriteError> {
        self.device(route)
            .run(HidppOperation::ReadDpiCapabilities, |c| async move {
                openlogi_hid::get_dpi_info_on(&c).await
            })
            .await
    }

    /// Read the SmartShift wheel of the mouse at `route`.
    pub async fn read_smartshift(
        &self,
        route: &DeviceRoute,
    ) -> Result<SmartShiftStatus, WriteError> {
        self.device(route)
            .run(HidppOperation::ReadSmartShift, |c| async move {
                openlogi_hid::get_smartshift_status_on(&c).await
            })
            .await
    }

    /// A write superseded before its turn writes nothing and answers
    /// [`WriteError::WriteSuperseded`], so its caller saves nothing: the newer
    /// write decides the state. Waiting for the turn does not count against the
    /// write's deadline.
    pub async fn set_fn_lock(
        &self,
        route: &DeviceRoute,
        fn_lock: bool,
    ) -> Result<FnLockState, WriteError> {
        let ticket = self.write_orders.fn_lock.request(route);
        self.keyboard_device(route)
            .run_in_turn(
                HidppOperation::WriteFnLock,
                &ticket,
                |c| async move { openlogi_hid::set_fn_lock_on(&c, fn_lock).await },
                |_| async {
                    Err(WriteError::WriteSuperseded {
                        operation: HidppOperation::WriteFnLock,
                    })
                },
            )
            .await
    }

    /// A write superseded before its turn reads the mouse instead of writing a rate
    /// that is about to be replaced. A reconnect reapply numbers its write when it
    /// is scheduled, so it never lands over a pick made after that, and a pick
    /// queued behind a reapply still gets the whole deadline once its turn comes.
    pub async fn set_report_rate(
        &self,
        route: &DeviceRoute,
        rate: ReportRate,
    ) -> Result<ReportRateInfo, WriteError> {
        let ticket = self.write_orders.report_rate.request(route);
        self.device(route)
            .run_in_turn(
                HidppOperation::WriteReportRate,
                &ticket,
                |c| async move { openlogi_hid::set_report_rate_on(&c, rate).await },
                |c| async move { openlogi_hid::get_report_rate_info_on(&c).await },
            )
            .await
    }

    /// The precision-mode state the action runtime toggles.
    #[must_use]
    pub fn pointer_speeds(&self) -> Arc<PointerSpeeds> {
        Arc::clone(&self.pointer_speeds)
    }

    /// The write ends the mouse's precision mode, so the pointer moves at the speed
    /// the settings app shows. It is ordered with the precision button and the
    /// reconnect reapply as [`Self::set_report_rate`] is ordered: a write
    /// superseded before its turn reads the mouse instead.
    pub async fn set_pointer_speed(
        &self,
        route: &DeviceRoute,
        speed: PointerSpeed,
    ) -> Result<PointerSpeed, WriteError> {
        let AppWrite { ticket, restore } = self
            .pointer_speeds
            .app_write(route, SavedSpeed::Scaled(Some(speed)));
        let speeds = Arc::clone(&self.pointer_speeds);
        self.device(route)
            .run_in_turn(
                HidppOperation::WritePointerScaling,
                &ticket,
                |c| async move {
                    let started = tokio::time::Instant::now();
                    let applied = openlogi_hid::set_pointer_speed_on(&c, speed).await?;
                    if let Some(restore) = restore {
                        show_precision_led(&c, false, started).await;
                        speeds.restored(&restore);
                    }
                    Ok(applied)
                },
                |c| async move { openlogi_hid::get_pointer_speed_on(&c).await },
            )
            .await
    }

    /// A write superseded before its turn reads the device instead of writing a
    /// force that is about to be replaced; its `Ok` then carries the device's
    /// force, which need not be `force`. Waiting for the turn does not count
    /// against the write's deadline.
    pub async fn set_force_sensing(
        &self,
        route: &DeviceRoute,
        force: u16,
    ) -> Result<ForceSensingInfo, WriteError> {
        let ticket = self.write_orders.force_sensing.request(route);
        self.device(route)
            .run_in_turn(
                HidppOperation::WriteForceSensing,
                &ticket,
                |c| async move { openlogi_hid::set_force_sensing_on(&c, force).await },
                |c| async move { openlogi_hid::get_force_sensing_on(&c).await },
            )
            .await
    }

    /// A write superseded before its turn reads the headset instead of writing a
    /// level that is about to be replaced.
    pub async fn set_sidetone(
        &self,
        route: &DeviceRoute,
        level: SidetoneLevel,
    ) -> Result<SidetoneLevel, WriteError> {
        let ticket = self.write_orders.sidetone.request(route);
        self.device(route)
            .run_in_turn(
                HidppOperation::WriteSidetone,
                &ticket,
                |c| async move { openlogi_hid::set_sidetone_on(&c, level).await },
                |c| async move { openlogi_hid::get_sidetone_on(&c).await },
            )
            .await
    }

    /// Switch the headset's mute LED at `route` and return the microphone
    /// state it reads back. A write superseded before its turn reads the
    /// headset instead.
    pub async fn set_mute_led(
        &self,
        route: &DeviceRoute,
        enabled: bool,
    ) -> Result<MicrophoneStatus, WriteError> {
        let ticket = self.write_orders.mute_led.request(route);
        self.device(route)
            .run_in_turn(
                HidppOperation::WriteMuteLed,
                &ticket,
                |c| async move { openlogi_hid::set_mute_led_on(&c, enabled).await },
                |c| async move { openlogi_hid::get_microphone_on(&c).await },
            )
            .await
    }

    /// Write `equalizer` to the headset at `route` and return the curve it
    /// reads back. A write superseded before its turn reads the headset
    /// instead.
    pub async fn set_equalizer(
        &self,
        route: &DeviceRoute,
        equalizer: Equalizer,
    ) -> Result<Equalizer, WriteError> {
        let ticket = self.write_orders.equalizer.request(route);
        self.device(route)
            .run_in_turn(
                HidppOperation::WriteEqualizer,
                &ticket,
                |c| async move {
                    openlogi_hid::set_equalizer_on(&c, EqualizerKind::Playback, &equalizer).await
                },
                |c| async move { openlogi_hid::get_equalizer_on(&c, EqualizerKind::Playback).await },
            )
            .await
    }

    /// Write `gain` to the headset microphone at `route` and return the gain
    /// it reads back. A write superseded before its turn reads the headset
    /// instead.
    pub async fn set_mic_gain(&self, route: &DeviceRoute, gain: i8) -> Result<MicGain, WriteError> {
        let ticket = self.write_orders.mic_gain.request(route);
        self.device(route)
            .run_in_turn(
                HidppOperation::WriteMicGain,
                &ticket,
                |c| async move { openlogi_hid::set_mic_gain_on(&c, gain).await },
                |c| async move { openlogi_hid::get_mic_gain_on(&c).await },
            )
            .await
    }

    /// Write `timeout` to the headset at `route` and return the timeout it
    /// reads back. A write superseded before its turn reads the headset
    /// instead.
    pub async fn set_auto_sleep(
        &self,
        route: &DeviceRoute,
        timeout: AutoSleep,
    ) -> Result<AutoSleep, WriteError> {
        let ticket = self.write_orders.auto_sleep.request(route);
        self.device(route)
            .run_in_turn(
                HidppOperation::WriteAutoSleep,
                &ticket,
                |c| async move { openlogi_hid::set_auto_sleep_on(&c, timeout).await },
                |c| async move { openlogi_hid::get_auto_sleep_on(&c).await },
            )
            .await
    }

    /// Switch the status tones of the headset at `route` and return what it
    /// reads back. A write superseded before its turn reads the headset
    /// instead.
    pub async fn set_headset_tones(
        &self,
        route: &DeviceRoute,
        enabled: bool,
    ) -> Result<bool, WriteError> {
        let ticket = self.write_orders.headset_tones.request(route);
        self.device(route)
            .run_in_turn(
                HidppOperation::WriteHeadsetTones,
                &ticket,
                |c| async move { openlogi_hid::set_headset_tones_on(&c, enabled).await },
                |c| async move { openlogi_hid::get_headset_tones_on(&c).await },
            )
            .await
    }

    /// Switch eco mode in the headset at `route` and return the state it
    /// accepted; the headset restarts after the switch. A write superseded
    /// before its turn reads the headset instead.
    pub async fn set_eco_mode(
        &self,
        route: &DeviceRoute,
        enabled: bool,
    ) -> Result<bool, WriteError> {
        let ticket = self.write_orders.eco_mode.request(route);
        self.device(route)
            .run_in_turn(
                HidppOperation::WriteEcoMode,
                &ticket,
                |c| async move { openlogi_hid::set_eco_mode_on(&c, enabled).await },
                |c| async move { openlogi_hid::get_eco_mode_on(&c).await },
            )
            .await
    }

    /// Switch LOGI VOICE in the headset at `route` and return what it reads
    /// back. A write superseded before its turn reads the headset instead.
    pub async fn set_logi_voice(
        &self,
        route: &DeviceRoute,
        enabled: bool,
    ) -> Result<bool, WriteError> {
        let ticket = self.write_orders.logi_voice.request(route);
        self.device(route)
            .run_in_turn(
                HidppOperation::WriteLogiVoice,
                &ticket,
                |c| async move { openlogi_hid::set_logi_voice_on(&c, enabled).await },
                |c| async move { openlogi_hid::get_logi_voice_on(&c).await },
            )
            .await
    }

    /// Switch one LOGI VOICE effect in the headset at `route` and return what
    /// it reads back. A write superseded by a newer switch of the same effect
    /// before its turn reads that effect instead.
    pub async fn set_logi_voice_effect(
        &self,
        route: &DeviceRoute,
        effect: LogiVoiceEffect,
        enabled: bool,
    ) -> Result<bool, WriteError> {
        let ticket = self.write_orders.logi_voice_effects[effect.slot()].request(route);
        self.device(route)
            .run_in_turn(
                HidppOperation::WriteLogiVoiceEffect,
                &ticket,
                |c| async move { openlogi_hid::set_logi_voice_effect_on(&c, effect, enabled).await },
                |c| async move { openlogi_hid::get_logi_voice_effect_on(&c, effect).await },
            )
            .await
    }

    /// On a DPI mouse the write ends precision mode, so the pointer moves at the
    /// DPI the settings app shows. It is ordered with the precision button, the DPI
    /// preset actions and the reconnect reapply. A write superseded before its turn
    /// writes nothing and answers [`WriteError::WriteSuperseded`], so its caller
    /// saves nothing: the newer write decides the DPI.
    pub async fn set_dpi(&self, route: &DeviceRoute, dpi: Dpi) -> Result<(), WriteError> {
        let AppWrite { ticket, restore } = self
            .pointer_speeds
            .app_write(route, SavedSpeed::Dpi(Some(dpi)));
        // A DPI shift returns here, not to the last preset picked. Recorded
        // when the write is requested, as a preset pick is, so a pick made
        // while this write runs is not overwritten when it finishes.
        if let Ok(mut cycles) = self.dpi_cycle.write() {
            cycles.reapplied_at(route, dpi);
        }
        let speeds = Arc::clone(&self.pointer_speeds);
        let result = self
            .device(route)
            .run_in_turn(
                HidppOperation::WriteDpi,
                &ticket,
                |c| async move {
                    let started = tokio::time::Instant::now();
                    openlogi_hid::set_dpi_on(&c, dpi).await?;
                    if let Some(restore) = restore {
                        show_precision_led(&c, false, started).await;
                        speeds.restored(&restore);
                    }
                    Ok(())
                },
                |_| async {
                    Err(WriteError::WriteSuperseded {
                        operation: HidppOperation::WriteDpi,
                    })
                },
            )
            .await;
        // A rejected write leaves the mouse where it was, and a superseded
        // one where the newer write puts it, which only a reading of it can
        // tell.
        if result.is_err()
            && let Ok(mut cycles) = self.dpi_cycle.write()
        {
            cycles.rejected_at(route, dpi);
        }
        result
    }

    /// Write `status` to the SmartShift wheel of the mouse at `route`.
    pub async fn set_smartshift(
        &self,
        route: &DeviceRoute,
        status: SmartShiftStatus,
    ) -> Result<(), WriteError> {
        self.device(route)
            .run(HidppOperation::WriteSmartShift, |c| async move {
                openlogi_hid::set_smartshift_on(&c, status).await
            })
            .await
    }

    /// Every change is applied, one at a time in request order: each rewrites the
    /// whole configuration it read, so two that overlapped would undo one another,
    /// and a newer change to another control does not make an older one moot.
    /// Waiting for the earlier changes does not count against the write's deadline.
    /// Reserves its place before returning, so an owned task cannot reorder
    /// admission by polling a later request first.
    pub fn set_backlight(
        &self,
        route: &DeviceRoute,
        change: BacklightChange,
    ) -> impl Future<Output = Result<BacklightState, WriteError>> + Send + 'static + use<> {
        let ticket = self.write_orders.backlight.request(route);
        let device = self.device(route);
        async move {
            device
                .run_in_order(
                    HidppOperation::WriteBacklight,
                    ticket,
                    move |c| async move { openlogi_hid::update_backlight_on(&c, change).await },
                )
                .await
        }
    }

    /// Renames run one at a time in request order, so the name asked for last is
    /// the one the device keeps. Waiting for the earlier renames does not count
    /// against the write's deadline.
    pub async fn rename_easy_switch_host(
        &self,
        route: &DeviceRoute,
        slot: u8,
        name: String,
    ) -> Result<EasySwitchHosts, WriteError> {
        let ticket = self.write_orders.host_name.request(route);
        self.device(route)
            .run_in_order(HidppOperation::RenameHost, ticket, move |c| async move {
                openlogi_hid::rename_easy_switch_host_on(&c, slot, &name).await
            })
            .await
    }

    /// Retains priority over old reconnect attempts until config acknowledges the
    /// confirmed choice. Failed/cancelled RPCs release only their own pending
    /// intent.
    pub async fn set_disable_keys(
        &self,
        route: &DeviceRoute,
        desired: DisableKeysMask,
    ) -> Result<openlogi_hid::DisableKeysState, WriteError> {
        let refresh = Arc::clone(&self.inventory_refresh);
        let pending = self
            .write_orders
            .disabled_keys
            .begin(route, Some(desired))
            .on_abandoned(move || {
                let refresh = refresh.read().unwrap_or_else(PoisonError::into_inner);
                if let Some(refresh) = refresh.as_ref() {
                    refresh.request_settings_confirmation();
                }
            });
        crate::hardware::write_manual_disable_keys(self.keyboard_device(route), pending, desired)?
            .wait()
            .await
    }

    /// Waits for previously admitted Disable Keys workers, including background
    /// policy writes queued by config reload. This does not create a new user
    /// intent or block independent routes/settings.
    pub async fn read_disable_keys(
        &self,
        route: &DeviceRoute,
    ) -> Result<openlogi_hid::DisableKeysState, WriteError> {
        let reservation = self.write_orders.disabled_keys.reserve(route);
        reservation.wait().await;
        self.keyboard_device(route)
            .run(HidppOperation::ReadDisableKeys, |channel| async move {
                openlogi_hid::get_disable_keys_on(&channel).await
            })
            .await
    }

    pub(super) fn reapply_disabled_keys(
        &self,
        route: &DeviceRoute,
    ) -> Option<std::thread::JoinHandle<()>> {
        let (desired, ticket) = self.write_orders.disabled_keys.policy(route)?;
        crate::hardware::write_disabled_keys_in_background(
            self.keyboard_device(route),
            ticket,
            desired?,
        )
    }

    /// Hand requests to the inventory watcher started at arming.
    pub fn publish_inventory_refresh(&self, refresh: InventoryRefresh) {
        write_value(&self.inventory_refresh, Some(refresh), "inventory refresh");
    }

    /// Nothing is scanning while the agent is unarmed, and arming starts with a
    /// full scan, so there is then nothing to ask.
    pub fn request_receiver_rescan(&self) {
        let Ok(refresh) = self.inventory_refresh.read() else {
            warn!("inventory refresh handle poisoned — receiver rescan skipped");
            return;
        };
        if let Some(refresh) = refresh.as_ref() {
            refresh.request_receiver_rescan();
        }
    }

    pub(super) fn write_fn_lock_in_background(&self, route: &DeviceRoute, fn_lock: bool) {
        crate::hardware::write_fn_lock_in_background(
            self.keyboard_device(route),
            self.write_orders.fn_lock.request(route),
            fn_lock,
        );
    }

    pub(super) fn write_force_sensing_in_background(&self, route: &DeviceRoute, force: u16) {
        crate::hardware::write_force_sensing_in_background(
            self.device(route),
            self.write_orders.force_sensing.request(route),
            force,
        );
    }
}
