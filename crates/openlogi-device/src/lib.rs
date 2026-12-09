//! OpenLogi's HID++ device layer: everything that knows Logitech's protocol
//! and nothing about a host.
//!
//! [`backend::HidBackend`] is the seam. Above it sits this crate — enumeration
//! and probing, the write layer, capture sessions, pairing. Below it sits one
//! implementation per host HID API: `openlogi-hid` over `async-hid`, a
//! scripted device tree in tests, WebHID under wasm if that is ever built.
//!
//! Nothing here opens a device by itself; everything that needs one is handed
//! a backend. That is what makes the layer reusable, and it is checked rather
//! than trusted — CI's `wasm (portable crates)` job builds this crate for a
//! target with no OS underneath it, so a dependency that assumes one fails
//! there and nowhere else.

#![deny(missing_docs)]
#![deny(rustdoc::bare_urls)]
#![deny(rustdoc::broken_intra_doc_links)]

mod channel;
mod device_io;
mod keypad_vendor;

pub mod backend;
pub mod backlight;
pub mod host_lock;
pub mod inventory;
pub mod pairing;
pub mod replay;
pub mod reprog_controls;
pub mod session;
pub mod thumbwheel;
pub mod write;

pub use backend::{
    BackendError, HidBackend, HotplugEvent, HotplugStream, NodeId, NodeInfo, RawWriter,
};
pub use backlight::{
    BacklightChange, BacklightControls, BacklightDuration, BacklightMode, BacklightState,
    BacklightStatus,
};
pub use channel::route::{
    DIRECT_DEVICE_INDEX, DeviceRoute, LOGITECH_VENDOR_ID, RECEIVERS, ReceiverBrand,
    ReceiverDescriptor, ReceiverProtocol, find_receiver, receiver_display_name,
    speaks_unifying_protocol,
};
pub use channel::{ChannelPool, ChannelRegistry, SharedChannel, WeakSharedChannel};
pub use device_io::{DeviceIoGate, DeviceIoSignal, IoSuspended, device_io_channel};
pub use inventory::hotplug::watch_hotplug;
pub use inventory::standalone::enumerate_standalone;
pub use inventory::{Enumerator, InventoryError, enumerate};
pub use openlogi_core::hid::FnLockState;
pub use openlogi_core::hid::smartshift;
pub use openlogi_core::hid::smartshift::{
    SmartShiftAutoDisengage, SmartShiftMode, SmartShiftStatus, SmartShiftThreshold, TunableTorque,
};
pub use openlogi_core::hid::{OnboardMode, OnboardProfile, OnboardState};
pub use pairing::{
    Click, DiscoveredDevice, PairingCommand, PairingError, PairingEvent, PairingReceiver,
    PasskeyMethod, ReceiverFamily, ReceiverSelector, list_pairing_receivers, run_pairing, unpair,
};
pub use session::gesture::{
    CaptureChannelSlot, CaptureError, CaptureHost, CaptureSessionFailure, CaptureSessionOutcome,
    CaptureSessionStop, CapturedInput, PendingCaptureRestore, run_capture_session,
};
pub use session::host_switch::{
    FollowerLink, FollowerRelease, HELD_KEY_RELEASE_TIMEOUT, HostSwitchError, HostSwitchFollowUp,
    HostSwitchRestoreOutcome, HostSwitchSessionFailure, HostSwitchSessionOutcome,
    HostSwitchStopReason, LeadCookie, PendingHostSwitchRestore, PreparedHostSwitch,
    link_follower_cookies_on, prepare_host_switch, prepare_host_switch_on,
    release_follower_cookies_on, run_host_switch_session, switch_host_on, switch_host_on_unit,
    switch_linked_hosts,
};
pub use session::keyboard::{
    GamingWanted, KeyboardWanted, RESERVED_KEYBOARD_CONTROLS, is_reserved_keyboard_control,
    run_keyboard_capture_session,
};
pub use write::{
    BackupOrigin, ButtonSpyError, ButtonSpyWatch, DisableKeysMask, DisableKeysState, Dpi,
    DpiCapabilities, DpiInfo, DpiLed, DpiTarget, EasySwitchHosts, EasySwitchSlot, FeatureEntry,
    FirmwareEntity, FirmwareEntityInfo, ForceSensingInfo, G700_PROFILE_PAGES, G700DpiSave,
    G700Edit, G700Error, G700Identity, G700Job, G700MemoryDump, G700Register, G700Sync,
    HapticRestore, HapticRestoreOutcome, HapticWaveform, HidppFeatureErrorKind, HidppOperation,
    HostConnection, HostOs, HostOsInfo, HostOsKind, KeyDisplay, KeyImageJpeg,
    LITRA_BEAM_PRODUCT_ID, LITRA_GLOW_PRODUCT_ID, LightChange, LightCommand, LightControls,
    LightWatch, LightingMethod, LitraDescriptor, LitraModel, OsLayoutOutcome, OsMask, OsVersion,
    PageRead, PointerSpeed, ProfileDpiChange, ProfileDpiWrite, ProfileRateChange, ProfileRateWrite,
    RAW_BATTERY_FEATURES, RAW_FEATURE_PARAMS, RawFeatureAnswers, RawFeatureCall, RawFeatureReply,
    ReportRate, ReportRateInfo, ReprogControlEntry, RestoreOutcome, RestoredPage,
    ScrollReportingTarget, ScrollResolution, ScrollWheelMode, SidetoneLevel, WriteError,
    activate_g700_profile_on, apply_litra, check_g700_edit, commands_for_light_settings,
    dump_features, dump_firmware_entities, dump_reprog_controls, encode_litra_command,
    ensure_haptics_armed_on, find_g700_route, find_litra, get_backlight, get_backlight_on,
    get_disable_keys, get_disable_keys_on, get_dpi, get_dpi_info, get_dpi_info_on,
    get_easy_switch_hosts, get_easy_switch_hosts_on, get_fn_lock, get_fn_lock_on,
    get_force_sensing_on, get_onboard, get_onboard_on, get_pointer_speed_on, get_report_rate_info,
    get_report_rate_info_on, get_scroll_wheel_mode, get_scroll_wheel_mode_on, get_sidetone,
    get_sidetone_on, get_smartshift_status, get_smartshift_status_on, get_unit_id_on,
    keep_os_layout_on, key_display_for, litra_model_for_route, matches_litra, play_haptic,
    play_haptic_on, raw_feature_calls, read_battery_raw, read_g700_memory,
    read_g700_played_page_on, read_g700_played_profile_on, read_g700_profiles_on, read_litra_state,
    rename_easy_switch_host, rename_easy_switch_host_on, resolve_g700_edit_on, restore_g700_pages,
    restore_haptics_on, set_disable_keys, set_disable_keys_on, set_disable_keys_write_through_on,
    set_dpi, set_dpi_led_on, set_dpi_on, set_dpi_target_on, set_fn_lock, set_fn_lock_on,
    set_force_sensing_on, set_g700_current_profile, set_g700_profile_dpi,
    set_g700_profile_report_interval, set_g700_report_interval, set_g700_resolution,
    set_keyboard_color, set_keyboard_color_on, set_keyboard_color_with, set_keyboard_color_with_on,
    set_pointer_speed_on, set_report_rate, set_report_rate_on, set_scroll_inversion,
    set_scroll_inversion_on, set_scroll_resolution, set_scroll_resolution_on,
    set_scroll_wheel_mode, set_scroll_wheel_mode_on, set_sidetone, set_sidetone_on, set_smartshift,
    set_smartshift_on, set_smartshift_sensitivity, set_smartshift_torque, sync_g700_on,
    toggle_smartshift, toggle_smartshift_on, update_backlight, update_backlight_on,
    watch_button_spy, watch_litra, with_g700_registers, write_key_image_on,
};

/// The value types and codecs of a Logitech G700's settings registers and
/// onboard memory: what a [`G700MemoryDump`] decodes into and the `set_g700_*`
/// functions take. Reading and writing the mouse stays with those functions.
pub mod g700 {
    pub use hidpp::register::battery::{ChargingState, StatusLevel, StatusReading};
    pub use hidpp::register::current_profile::CurrentProfile;
    pub use hidpp::register::onboard_memory::directory::{
        DIRECTORY_PAGE, DirectoryEntry, ProfileDirectory,
    };
    pub use hidpp::register::onboard_memory::g700::{
        BUTTON_COUNT, Binding, ButtonMask, DPI_MODE_COUNT, DPI_RAW_MAX, DpiLed, DpiMode,
        G700Profile, KeyModifiers, MacroPointer, PROFILE_COUNT, Special, dpi_from_raw,
        parse_directory, raw_from_dpi,
    };
    pub use hidpp::register::onboard_memory::{
        LAST_PAGE, PAGE_SIZE, Page, PageState, PageWriteError, RAM_PAGE, Refusal, StepError,
        UnrestorablePage, WriteStep,
    };
    pub use hidpp::register::report_rate::ReportInterval;
    pub use hidpp::register::resolution::Resolution;
}

/// Scripted transport helpers for tests in higher layers.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod test_support {
    pub use crate::channel::scripted::{
        publish_scripted_channel, republish_scripted_channel, scripted_shared_channel,
        withdraw_scripted_channel,
    };
    pub use crate::replay::ReplayChannelHandle as ScriptedRawHidHandle;
}
