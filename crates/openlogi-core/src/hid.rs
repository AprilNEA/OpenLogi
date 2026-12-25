//! Wire-format types for HID++ device control that need no device I/O.
//!
//! These are the addressing scheme ([`route`]), read-back snapshots (DPI,
//! SmartShift), and command/error vocabularies that cross the agent↔GUI IPC
//! boundary. The actual HID++ transport lives in the sibling `openlogi-hid`
//! crate, which re-exports every type here unchanged so its existing callers
//! keep using `openlogi_hid::X`; the GUI (a pure IPC client with no device
//! I/O of its own) depends on this module directly instead of linking the
//! HID stack.

pub mod auto_sleep;
pub mod backlight;
pub mod disable_keys;
pub mod dpi;
pub mod easy_switch;
pub mod equalizer;
pub mod error;
pub mod fn_lock;
pub mod force_sensing;
pub mod light;
pub mod logi_voice;
pub mod microphone;
pub mod onboard;
pub mod pairing;
pub mod pointer_speed;
pub mod report_rate;
pub mod route;
pub mod scroll;
pub mod sidetone;
pub mod smartshift;

pub use auto_sleep::AutoSleep;
pub use backlight::{
    BacklightChange, BacklightControls, BacklightDuration, BacklightMode, BacklightState,
    BacklightStatus,
};
pub use disable_keys::{DisableKeysMask, DisableKeysState};
pub use dpi::{Dpi, DpiCapabilities, DpiInfo};
pub use easy_switch::{EasySwitchHosts, EasySwitchSlot, HostConnection, HostOsInfo, HostOsKind};
pub use equalizer::{
    EQUALIZER_GAIN_LIMIT_X20, Equalizer, EqualizerBand, EqualizerKind, EqualizerPreset,
};
pub use error::{HidppFeatureErrorKind, HidppOperation, WriteError};
pub use fn_lock::FnLockState;
pub use force_sensing::ForceSensingInfo;
pub use light::{LightCommand, commands_for_light_settings};
pub use logi_voice::{LogiVoiceEffect, LogiVoiceEffects};
pub use microphone::{MicGain, MicrophoneState, MicrophoneStatus};
pub use onboard::{OnboardMode, OnboardProfile, OnboardState, ProfileIndex};
pub use pairing::{Click, PairingError, PasskeyMethod, ReceiverSelector};
pub use pointer_speed::PointerSpeed;
pub use report_rate::{ReportRate, ReportRateInfo};
pub use route::{
    DIRECT_DEVICE_INDEX, DeviceRoute, KeypadDescriptor, LOGITECH_VENDOR_ID, RECEIVERS,
    ReceiverBrand, ReceiverDescriptor, ReceiverProtocol, find_receiver, is_receiver_pid,
    receiver_display_name, speaks_unifying_protocol,
};
pub use scroll::{ScrollReportingTarget, ScrollWheelMode};
pub use sidetone::SidetoneLevel;
pub use smartshift::{
    SmartShiftAutoDisengage, SmartShiftMode, SmartShiftStatus, SmartShiftThreshold, TunableTorque,
};
