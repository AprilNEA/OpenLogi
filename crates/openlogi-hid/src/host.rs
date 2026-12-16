//! The route-addressed device API, wired to this host's HID stack.
//!
//! Resolving a [`DeviceRoute`] means enumerating and opening, so every function
//! here needs a backend. The layer that implements them takes one explicitly —
//! that is what lets it be driven by a scripted device tree, or by another
//! host's HID stack. These are the same functions with *this* host's backend
//! supplied, for the overwhelmingly common caller who means "this machine".
//!
//! Channel-addressed operations (the `_on` family) need no backend and are not
//! wrapped: they act on a channel the caller already holds.

use std::sync::Arc;

use openlogi_core::device::{DeviceInventory, LightState, StandaloneDevice};
use openlogi_core::hid::{FnLockState, LightCommand, OnboardState, PairingError, WriteError};

use crate::probe_cache::FileProbeCacheStore;
use crate::transport::native_backend;
use openlogi_core::hid::smartshift::{
    SmartShiftAutoDisengage, SmartShiftMode, SmartShiftStatus, TunableTorque,
};
use openlogi_device::ChannelPool;
use openlogi_device::backend::{HidBackend, HotplugStream};
use openlogi_device::backlight::{BacklightChange, BacklightState};
use openlogi_device::inventory::hid_only::HidOnlyProduct;
use openlogi_device::inventory::{Enumerator, InventoryError};
use openlogi_device::pairing::PairingReceiver;
use openlogi_device::write::{
    self as device, AutoSleep, Dpi, DpiInfo, Equalizer, EqualizerKind, FeatureEntry,
    FirmwareEntity, HapticWaveform, LightingMethod, LitraModel, LogiVoiceEffect, LogiVoiceEffects,
    MicGain, MicrophoneStatus, PointerScaling, ReprogControlEntry, ScrollResolution,
    ScrollWheelMode, SidetoneLevel,
};
use openlogi_device::{ButtonSpyError, ButtonSpyWatch, LightWatch};
use openlogi_device::{DeviceIoGate, DeviceIoSignal, DeviceRoute};

/// This host's HID stack.
///
/// Public because the entry points with a wide parameter list — a capture
/// session, a pairing flow — are clearer passed a backend than wrapped again;
/// an agent that drives them names its backend once and hands it down.
#[must_use]
pub fn backend() -> Arc<dyn HidBackend> {
    native_backend()
}

/// Control the process-wide native HID activity gate from the host lifecycle
/// observer.
#[must_use]
pub fn device_io_signal() -> DeviceIoSignal {
    crate::transport::device_io_signal()
}

/// Subscribe to the process-wide native HID activity gate.
#[must_use]
pub fn device_io_gate() -> DeviceIoGate {
    crate::transport::device_io_gate()
}

/// Read the sensor DPI of the device `route` reaches.
pub async fn get_dpi(route: &DeviceRoute) -> Result<Dpi, WriteError> {
    device::get_dpi(&*native_backend(), route).await
}

/// Read the DPI range and capabilities of the device `route` reaches.
pub async fn get_dpi_info(route: &DeviceRoute) -> Result<DpiInfo, WriteError> {
    device::get_dpi_info(&*native_backend(), route).await
}

/// Write a new sensor DPI to the device `route` reaches.
pub async fn set_dpi(route: &DeviceRoute, dpi: Dpi) -> Result<(), WriteError> {
    device::set_dpi(&*native_backend(), route, dpi).await
}

/// Read the `kind` equalizer of the headset `route` reaches.
pub async fn get_equalizer(
    route: &DeviceRoute,
    kind: EqualizerKind,
) -> Result<Equalizer, WriteError> {
    device::get_equalizer(&*native_backend(), route, kind).await
}

/// Set the `kind` equalizer of the headset `route` reaches, and return it as
/// the headset then reads it back.
pub async fn set_equalizer(
    route: &DeviceRoute,
    kind: EqualizerKind,
    equalizer: &Equalizer,
) -> Result<Equalizer, WriteError> {
    device::set_equalizer(&*native_backend(), route, kind, equalizer).await
}

/// Read the microphone of the headset `route` reaches.
pub async fn get_microphone(route: &DeviceRoute) -> Result<MicrophoneStatus, WriteError> {
    device::get_microphone(&*native_backend(), route).await
}

/// Set whether the mute LED of the headset `route` reaches lights, and return
/// the microphone as the headset then reports it.
pub async fn set_mute_led(
    route: &DeviceRoute,
    enabled: bool,
) -> Result<MicrophoneStatus, WriteError> {
    device::set_mute_led(&*native_backend(), route, enabled).await
}

/// Read whether eco mode is on in the headset `route` reaches.
pub async fn get_eco_mode(route: &DeviceRoute) -> Result<bool, WriteError> {
    device::get_eco_mode(&*native_backend(), route).await
}

/// Switch eco mode in the headset `route` reaches, and return the state the
/// headset accepted. The headset then restarts.
pub async fn set_eco_mode(route: &DeviceRoute, enabled: bool) -> Result<bool, WriteError> {
    device::set_eco_mode(&*native_backend(), route, enabled).await
}

/// Read whether LOGI VOICE is on in the headset `route` reaches.
pub async fn get_logi_voice(route: &DeviceRoute) -> Result<bool, WriteError> {
    device::get_logi_voice(&*native_backend(), route).await
}

/// Switch LOGI VOICE in the headset `route` reaches, and return what it
/// then reads back.
pub async fn set_logi_voice(route: &DeviceRoute, enabled: bool) -> Result<bool, WriteError> {
    device::set_logi_voice(&*native_backend(), route, enabled).await
}

/// Read which LOGI VOICE effects the headset `route` reaches has, and
/// whether each is on.
pub async fn get_logi_voice_effects(route: &DeviceRoute) -> Result<LogiVoiceEffects, WriteError> {
    device::get_logi_voice_effects(&*native_backend(), route).await
}

/// Switch one LOGI VOICE effect in the headset `route` reaches, and return
/// whether it then reads back as on.
pub async fn set_logi_voice_effect(
    route: &DeviceRoute,
    effect: LogiVoiceEffect,
    enabled: bool,
) -> Result<bool, WriteError> {
    device::set_logi_voice_effect(&*native_backend(), route, effect, enabled).await
}

/// Read whether the headset `route` reaches plays its tones.
pub async fn get_headset_tones(route: &DeviceRoute) -> Result<bool, WriteError> {
    device::get_headset_tones(&*native_backend(), route).await
}

/// Switch the tones of the headset `route` reaches, and return what the
/// headset then reads back.
pub async fn set_headset_tones(route: &DeviceRoute, enabled: bool) -> Result<bool, WriteError> {
    device::set_headset_tones(&*native_backend(), route, enabled).await
}

/// Read the auto-sleep timeout of the headset `route` reaches.
pub async fn get_auto_sleep(route: &DeviceRoute) -> Result<AutoSleep, WriteError> {
    device::get_auto_sleep(&*native_backend(), route).await
}

/// Set the auto-sleep timeout of the headset `route` reaches, and return the
/// timeout the headset then reads back.
pub async fn set_auto_sleep(
    route: &DeviceRoute,
    timeout: AutoSleep,
) -> Result<AutoSleep, WriteError> {
    device::set_auto_sleep(&*native_backend(), route, timeout).await
}

/// Read the microphone gain of the headset `route` reaches.
pub async fn get_mic_gain(route: &DeviceRoute) -> Result<MicGain, WriteError> {
    device::get_mic_gain(&*native_backend(), route).await
}

/// Set the microphone gain of the headset `route` reaches, and return the
/// gain the headset then reads back.
pub async fn set_mic_gain(route: &DeviceRoute, gain: i8) -> Result<MicGain, WriteError> {
    device::set_mic_gain(&*native_backend(), route, gain).await
}

/// Read the sidetone level of the headset `route` reaches.
pub async fn get_sidetone(route: &DeviceRoute) -> Result<SidetoneLevel, WriteError> {
    device::get_sidetone(&*native_backend(), route).await
}

/// Write a sidetone level to the headset `route` reaches and return the
/// level it confirms.
pub async fn set_sidetone(
    route: &DeviceRoute,
    level: SidetoneLevel,
) -> Result<SidetoneLevel, WriteError> {
    device::set_sidetone(&*native_backend(), route, level).await
}

/// Read the pointer-motion scaling of the device `route` reaches.
pub async fn get_pointer_scaling(route: &DeviceRoute) -> Result<PointerScaling, WriteError> {
    device::get_pointer_scaling(&*native_backend(), route).await
}

/// Write a pointer-motion scaling to the device `route` reaches and return the
/// value it applied.
pub async fn set_pointer_scaling(
    route: &DeviceRoute,
    scaling: PointerScaling,
) -> Result<PointerScaling, WriteError> {
    device::set_pointer_scaling(&*native_backend(), route, scaling).await
}

/// Read the SmartShift mode, threshold and torque of the device `route` reaches.
pub async fn get_smartshift_status(route: &DeviceRoute) -> Result<SmartShiftStatus, WriteError> {
    device::get_smartshift_status(&*native_backend(), route).await
}

/// Write a full SmartShift status to the device `route` reaches.
pub async fn set_smartshift(
    route: &DeviceRoute,
    status: SmartShiftStatus,
) -> Result<(), WriteError> {
    device::set_smartshift(&*native_backend(), route, status).await
}

/// Flip the device `route` reaches between free-spin and ratchet.
pub async fn toggle_smartshift(route: &DeviceRoute) -> Result<SmartShiftMode, WriteError> {
    device::toggle_smartshift(&*native_backend(), route).await
}

/// Set the SmartShift auto-disengage sensitivity of the device `route` reaches.
pub async fn set_smartshift_sensitivity(
    route: &DeviceRoute,
    value: SmartShiftAutoDisengage,
) -> Result<SmartShiftStatus, WriteError> {
    device::set_smartshift_sensitivity(&*native_backend(), route, value).await
}

/// Set the SmartShift tunable torque (scrolling force) of the device `route` reaches.
pub async fn set_smartshift_torque(
    route: &DeviceRoute,
    value: TunableTorque,
) -> Result<SmartShiftStatus, WriteError> {
    device::set_smartshift_torque(&*native_backend(), route, value).await
}

/// Read the scroll-wheel resolution and inversion of the device `route` reaches.
pub async fn get_scroll_wheel_mode(route: &DeviceRoute) -> Result<ScrollWheelMode, WriteError> {
    device::get_scroll_wheel_mode(&*native_backend(), route).await
}

/// Set the scroll-wheel resolution of the device `route` reaches.
pub async fn set_scroll_resolution(
    route: &DeviceRoute,
    resolution: ScrollResolution,
) -> Result<ScrollWheelMode, WriteError> {
    device::set_scroll_resolution(&*native_backend(), route, resolution).await
}

/// Set the scroll-wheel inversion of the device `route` reaches.
pub async fn set_scroll_inversion(route: &DeviceRoute, inverted: bool) -> Result<(), WriteError> {
    device::set_scroll_inversion(&*native_backend(), route, inverted).await
}

/// Set both scroll-wheel resolution and inversion in one pass.
pub async fn set_scroll_wheel_mode(
    route: &DeviceRoute,
    resolution: ScrollResolution,
    inverted: bool,
) -> Result<ScrollWheelMode, WriteError> {
    device::set_scroll_wheel_mode(&*native_backend(), route, resolution, inverted).await
}

/// Read the onboard memory of the device on `route`.
pub async fn get_onboard(route: &DeviceRoute) -> Result<OnboardState, WriteError> {
    device::get_onboard(&*native_backend(), route).await
}

/// Read the HID++ `0x8110` slot mapping of the mouse `route` reaches and
/// start its button spy, unless the mouse is in host mode.
pub async fn watch_button_spy(route: &DeviceRoute) -> Result<ButtonSpyWatch, ButtonSpyError> {
    device::watch_button_spy(&*native_backend(), route).await
}

/// Read the Fn-lock state of the keyboard `route` reaches.
pub async fn get_fn_lock(route: &DeviceRoute) -> Result<FnLockState, WriteError> {
    device::get_fn_lock(&*native_backend(), route).await
}

/// Set the Fn-lock of the keyboard `route` reaches and read it back.
pub async fn set_fn_lock(route: &DeviceRoute, on: bool) -> Result<FnLockState, WriteError> {
    device::set_fn_lock(&*native_backend(), route, on).await
}

/// Read the backlight state of the keyboard `route` reaches.
pub async fn get_backlight(route: &DeviceRoute) -> Result<BacklightState, WriteError> {
    device::get_backlight(&*native_backend(), route).await
}

/// Apply one change to the backlight of the keyboard `route` reaches and
/// read it back; see [`device::update_backlight`].
pub async fn update_backlight(
    route: &DeviceRoute,
    change: BacklightChange,
) -> Result<BacklightState, WriteError> {
    device::update_backlight(&*native_backend(), route, change).await
}

/// Set every key of the keyboard `route` reaches to one colour.
pub async fn set_keyboard_color(
    route: &DeviceRoute,
    r: u8,
    g: u8,
    b: u8,
) -> Result<(), WriteError> {
    set_keyboard_color_with(route, LightingMethod::Auto, r, g, b).await
}

/// Set every key to one colour over a chosen lighting feature.
pub async fn set_keyboard_color_with(
    route: &DeviceRoute,
    method: LightingMethod,
    r: u8,
    g: u8,
    b: u8,
) -> Result<(), WriteError> {
    let target = route.clone();
    let gate = device_io_gate();
    crate::lighting::LightingJob::spawn(route, move |cancel| async move {
        device::LightingWrite {
            method,
            color: openlogi_core::color::Rgb::new(r, g, b),
        }
        .apply(
            &*native_backend(),
            &target,
            || cancel.is_cancelled(),
            || gate.allows_io(),
        )
        .await
        .map(drop)
    })?
    .finish()
    .await
}

/// Light each `0x8081` zone of the keyboard `route` reaches alone, so a person
/// can name the key each zone id drives. See [`device::walk_per_key_zones`].
pub async fn walk_per_key_zones(
    route: &DeviceRoute,
    lit: openlogi_core::color::Rgb,
    observe: impl AsyncFnMut(device::LitZone) -> device::ZoneWalkStep,
) -> Result<(), WriteError> {
    device::walk_per_key_zones(&*native_backend(), route, lit, observe).await
}

/// Play a haptic waveform on the device `route` reaches.
pub async fn play_haptic(route: &DeviceRoute, waveform: HapticWaveform) -> Result<(), WriteError> {
    device::play_haptic(&*native_backend(), route, waveform).await
}

/// Apply a light command to the Litra `route` reaches, returning the state
/// it reports afterwards (`None` when only its raw report reaches it).
pub async fn apply_litra(
    route: &DeviceRoute,
    model: LitraModel,
    command: LightCommand,
) -> Result<Option<LightState>, WriteError> {
    device::apply_litra(&*native_backend(), route, model, command).await
}

/// Read the state of the Litra `route` reaches (`None` when only its raw
/// report reaches it, which reads nothing back).
pub async fn read_litra_state(
    route: &DeviceRoute,
    model: LitraModel,
) -> Result<Option<LightState>, WriteError> {
    device::read_litra_state(&*native_backend(), route, model).await
}

/// Watch the Litra `route` reaches for changes made on the light itself
/// (`None` when only its raw report reaches it, which announces nothing).
pub async fn watch_litra(
    route: &DeviceRoute,
    model: LitraModel,
) -> Result<Option<LightWatch>, WriteError> {
    device::watch_litra(&*native_backend(), route, model).await
}

/// Walk the HID++ feature table of the device `route` reaches.
pub async fn dump_features(route: &DeviceRoute) -> Result<Vec<FeatureEntry>, WriteError> {
    device::dump_features(&*native_backend(), route).await
}

/// Call one HID++ 2.0 feature of the device `route` reaches with raw
/// parameters. See [`device::raw_feature_calls`].
pub async fn raw_feature_calls(
    route: &DeviceRoute,
    feature_id: u16,
    calls: &[device::RawFeatureCall],
) -> Result<Option<device::RawFeatureAnswers>, WriteError> {
    device::raw_feature_calls(&*native_backend(), route, feature_id, calls).await
}

/// Walk the firmware entities of the device `route` reaches.
pub async fn dump_firmware_entities(
    route: &DeviceRoute,
) -> Result<Vec<FirmwareEntity>, WriteError> {
    device::dump_firmware_entities(&*native_backend(), route).await
}

/// Walk the reprogrammable controls of the device `route` reaches.
pub async fn dump_reprog_controls(
    route: &DeviceRoute,
) -> Result<Vec<ReprogControlEntry>, WriteError> {
    device::dump_reprog_controls(&*native_backend(), route).await
}

/// Read the raw battery report of the device `route` reaches.
pub async fn read_battery_raw(route: &DeviceRoute) -> Result<String, WriteError> {
    device::read_battery_raw(&*native_backend(), route).await
}

/// An enumerator over this host's HID stack, with a memory-only probe cache.
///
/// One-shot callers (the CLI) want exactly this: nothing to warm-start from and
/// nothing left behind.
#[must_use]
pub fn enumerator() -> Enumerator {
    Enumerator::with_backend(native_backend())
}

/// An enumerator over this host's HID stack whose probe cache is the on-disk
/// one, so a device fully probed once keeps its identity across restarts.
///
/// Falls back to memory-only when no data dir resolves — a warm start is an
/// optimization, never a requirement.
#[must_use]
pub fn persisted_enumerator() -> Enumerator {
    let enumerator = enumerator();
    match FileProbeCacheStore::in_data_dir() {
        Some(store) => enumerator.with_probe_cache(Arc::new(store)),
        None => enumerator,
    }
}

/// A channel pool over this host's HID stack.
#[must_use]
pub fn channel_pool() -> ChannelPool {
    ChannelPool::with_backend(native_backend())
}

/// Enumerate this host's recognized standalone devices.
pub async fn enumerate_standalone() -> Result<Vec<StandaloneDevice>, InventoryError> {
    openlogi_device::inventory::standalone::enumerate_standalone(&*native_backend()).await
}

/// List the Logitech products this host shows while it offers no HID++ node.
pub async fn enumerate_hid_only() -> Result<Vec<HidOnlyProduct>, InventoryError> {
    openlogi_device::inventory::hid_only::enumerate_hid_only(&*native_backend()).await
}

/// Subscribe to this host's HID hotplug events.
pub fn watch_hotplug() -> Result<HotplugStream, InventoryError> {
    openlogi_device::inventory::hotplug::watch_hotplug(&*native_backend())
}

/// Enumerate the HID++ receivers and paired devices on this host, once.
pub async fn enumerate() -> Result<Vec<DeviceInventory>, InventoryError> {
    openlogi_device::inventory::enumerate(native_backend()).await
}

/// List the pairing-capable receivers connected to this host.
pub async fn list_pairing_receivers() -> Result<Vec<PairingReceiver>, PairingError> {
    openlogi_device::pairing::list_pairing_receivers(&*native_backend()).await
}
