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
use openlogi_core::hid::{LightCommand, OnboardState, WriteError};

use crate::transport::native_backend;
use openlogi_core::hid::smartshift::{
    SmartShiftAutoDisengage, SmartShiftMode, SmartShiftStatus, TunableTorque,
};
use openlogi_device::ChannelPool;
use openlogi_device::backend::HidBackend;
use openlogi_device::inventory::InventoryError;
use openlogi_device::inventory::hid_only::HidOnlyProduct;
use openlogi_device::write::{
    self as device, Dpi, DpiInfo, FeatureEntry, FirmwareEntity, HeadphoneVolume, LightingMethod,
    MicBlend, MicGain, MicPattern, PointerScaling, ReprogControlReporting, ScrollResolution,
    ScrollWheelMode, SidetoneLevel,
};
use openlogi_device::{ButtonSpyError, ButtonSpyWatch, LightWatch};
use openlogi_device::{DeviceIoGate, DeviceIoSignal, DeviceRoute};

/// Public because the entry points with a wide parameter list — a capture
/// session, a pairing flow — are clearer passed a backend than wrapped again;
/// an agent that drives them names its backend once and hands it down.
#[must_use]
pub fn backend() -> Arc<dyn HidBackend> {
    native_backend()
}

/// Control the process-wide native HID activity gate.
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

/// Read the sidetone level of the headset `route` reaches.
pub async fn get_sidetone(route: &DeviceRoute) -> Result<SidetoneLevel, WriteError> {
    device::get_sidetone(&*native_backend(), route).await
}

/// Write a sidetone level to the headset `route` reaches.
pub async fn set_sidetone(
    route: &DeviceRoute,
    level: SidetoneLevel,
) -> Result<SidetoneLevel, WriteError> {
    device::set_sidetone(&*native_backend(), route, level).await
}

/// Read the gain of the microphone `route` reaches.
pub async fn get_mic_gain(route: &DeviceRoute) -> Result<MicGain, WriteError> {
    device::get_mic_gain(&*native_backend(), route).await
}

/// Write a gain to the microphone `route` reaches and return the gain it
/// confirms.
pub async fn set_mic_gain(route: &DeviceRoute, gain: MicGain) -> Result<MicGain, WriteError> {
    device::set_mic_gain(&*native_backend(), route, gain).await
}

/// Read the headphone volume of the microphone `route` reaches.
pub async fn get_headphone_volume(route: &DeviceRoute) -> Result<HeadphoneVolume, WriteError> {
    device::get_headphone_volume(&*native_backend(), route).await
}

/// Write a headphone volume to the microphone `route` reaches and return
/// the volume it confirms.
pub async fn set_headphone_volume(
    route: &DeviceRoute,
    volume: HeadphoneVolume,
) -> Result<HeadphoneVolume, WriteError> {
    device::set_headphone_volume(&*native_backend(), route, volume).await
}

/// Read the polar pattern of the microphone `route` reaches.
pub async fn get_mic_pattern(route: &DeviceRoute) -> Result<MicPattern, WriteError> {
    device::get_mic_pattern(&*native_backend(), route).await
}

/// Select a polar pattern on the microphone `route` reaches and return the
/// pattern it confirms.
pub async fn set_mic_pattern(
    route: &DeviceRoute,
    pattern: MicPattern,
) -> Result<MicPattern, WriteError> {
    device::set_mic_pattern(&*native_backend(), route, pattern).await
}

/// Read what the headphone output of the microphone `route` reaches plays.
pub async fn get_mic_blend(route: &DeviceRoute) -> Result<MicBlend, WriteError> {
    device::get_mic_blend(&*native_backend(), route).await
}

/// Write a blend to the microphone `route` reaches and return the blend it
/// confirms.
pub async fn set_mic_blend(route: &DeviceRoute, blend: MicBlend) -> Result<MicBlend, WriteError> {
    device::set_mic_blend(&*native_backend(), route, blend).await
}

/// Read whether the microphone `route` reaches is muted.
pub async fn get_mic_mute(route: &DeviceRoute) -> Result<bool, WriteError> {
    device::get_mic_mute(&*native_backend(), route).await
}

/// Mute or unmute the microphone `route` reaches and return the state it
/// confirms.
pub async fn set_mic_mute(route: &DeviceRoute, mute: bool) -> Result<bool, WriteError> {
    device::set_mic_mute(&*native_backend(), route, mute).await
}

/// Read the pointer-motion scaling of the device `route` reaches.
pub async fn get_pointer_scaling(route: &DeviceRoute) -> Result<PointerScaling, WriteError> {
    device::get_pointer_scaling(&*native_backend(), route).await
}

/// Write a pointer-motion scaling to the device `route` reaches.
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

/// Read the onboard memory of the device on `route`.
pub async fn get_onboard(route: &DeviceRoute) -> Result<OnboardState, WriteError> {
    device::get_onboard(&*native_backend(), route).await
}

/// Start the button spy of the mouse `route` reaches, unless it is in host
/// mode.
pub async fn watch_button_spy(route: &DeviceRoute) -> Result<ButtonSpyWatch, ButtonSpyError> {
    device::watch_button_spy(&*native_backend(), route).await
}

/// Set every key to one colour over a chosen lighting feature.
pub async fn set_keyboard_color_with(
    route: &DeviceRoute,
    method: LightingMethod,
    color: openlogi_core::color::Rgb,
) -> Result<(), WriteError> {
    let target = route.clone();
    let gate = device_io_gate();
    crate::lighting::LightingJob::spawn(route, move |cancel| async move {
        device::LightingWrite { method, color }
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

/// Light each `0x8081` zone alone, so a person can name the key it drives.
pub async fn walk_per_key_zones(
    route: &DeviceRoute,
    lit: openlogi_core::color::Rgb,
    observe: impl AsyncFnMut(device::LitZone) -> device::ZoneWalkStep,
) -> Result<(), WriteError> {
    device::walk_per_key_zones(&*native_backend(), route, lit, observe).await
}

/// `None` when only the Litra's raw report reaches it.
pub async fn apply_litra(
    route: &DeviceRoute,
    command: LightCommand,
) -> Result<Option<LightState>, WriteError> {
    device::apply_litra(&*native_backend(), route, command).await
}

/// `None` when only the Litra's raw report reaches it, which reads nothing
/// back.
pub async fn read_litra_state(route: &DeviceRoute) -> Result<Option<LightState>, WriteError> {
    device::read_litra_state(&*native_backend(), route).await
}

/// `None` when only the Litra's raw report reaches it, which announces nothing.
pub async fn watch_litra(route: &DeviceRoute) -> Result<Option<LightWatch>, WriteError> {
    device::watch_litra(&*native_backend(), route).await
}

/// Walk the HID++ feature table of the device `route` reaches.
pub async fn dump_features(route: &DeviceRoute) -> Result<Vec<FeatureEntry>, WriteError> {
    device::dump_features(&*native_backend(), route).await
}

/// Call one HID++ 2.0 feature of the device `route` reaches with raw
/// parameters.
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

/// Read every reprogrammable control with its current reporting state.
pub async fn dump_reprog_reporting(
    route: &DeviceRoute,
) -> Result<Vec<ReprogControlReporting>, WriteError> {
    device::dump_reprog_reporting(&*native_backend(), route).await
}

/// Returns the controls that were not already on native reporting, as found.
pub async fn release_reprog_controls(
    route: &DeviceRoute,
) -> Result<Vec<ReprogControlReporting>, WriteError> {
    device::release_reprog_controls(&*native_backend(), route).await
}

/// Read the raw battery report of the device `route` reaches.
pub async fn read_battery_raw(route: &DeviceRoute) -> Result<String, WriteError> {
    device::read_battery_raw(&*native_backend(), route).await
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

/// Enumerate the HID++ receivers and paired devices on this host, once.
pub async fn enumerate() -> Result<Vec<DeviceInventory>, InventoryError> {
    openlogi_device::inventory::enumerate(native_backend()).await
}
