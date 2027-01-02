use std::sync::Arc;

use openlogi_core::hid::{
    AutoSleep, BacklightState, DisableKeysState, DpiInfo, EasySwitchHosts, Equalizer, FnLockState,
    ForceSensingInfo, LogiVoiceEffects, MicGain, MicrophoneStatus, OnboardState, PointerSpeed,
    ReportRateInfo, SidetoneLevel, SmartShiftStatus,
};

/// State projected from an swr-backed device query: unqueried, in flight,
/// resolved, transiently failed, or permanently unsupported.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Load<T> {
    /// The selected device has not been queried yet. Also what a device
    /// nobody has asked about reads as.
    #[default]
    Unknown,
    /// A background HID++ read is in flight.
    Loading,
    /// The device reported its value.
    Ready(T),
    /// Transient errors (read timeouts, busy device) exhausted the retry budget.
    /// Distinct from [`Self::Unsupported`] because the device may well support
    /// the feature — re-selecting it grants a fresh attempt.
    Failed(String),
    /// Never retried.
    Unsupported(String),
}

/// Per-device DPI capability load state. See [`Load`].
pub type DpiLoad = Load<Arc<DpiInfo>>;

/// HID++ `0x2111`.
pub type SmartShiftLoad = Load<Arc<SmartShiftStatus>>;

/// HID++ `0x40a2` / `0x40a3`.
pub type FnLockLoad = Load<Arc<FnLockState>>;

/// HID++ `0x8060` / `0x8061`. The offered rates change when the mouse moves
/// between a receiver and a cable.
pub type ReportRateLoad = Load<Arc<ReportRateInfo>>;
/// HID++ `0x2205`. The persisted `pointer_speed`, or the slowest speed while
/// precision mode is on.
pub type PointerSpeedLoad = Load<Arc<PointerSpeed>>;
/// HID++ `0x8300`. The headset stores the level itself, so the read is the only
/// record.
pub type SidetoneLoad = Load<Arc<SidetoneLevel>>;
/// HID++ `0x0601`. The headset stores the mute LED setting itself.
pub type MicrophoneLoad = Load<Arc<MicrophoneStatus>>;
/// HID++ `0x020d`. The headset stores the equalizer itself, so the read is the
/// only record.
pub type EqualizerLoad = Load<Arc<Equalizer>>;
/// HID++ `0x0611`. The headset stores the gain itself, so the read is the only
/// record.
pub type MicGainLoad = Load<Arc<MicGain>>;
/// HID++ `0x0108`. The headset stores the timeout itself, so the read is the
/// only record.
pub type AutoSleepLoad = Load<Arc<AutoSleep>>;
/// Whether a headset's status tones (`0x060B`) play. Wrapped so each `bool`
/// headset setting is its own [`DeviceSetting`](crate::services::device_reads::DeviceSetting).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeadsetTones(pub bool);
/// HID++ `0x060B`. The headset stores the switch itself, so the read is the
/// only record.
pub type HeadsetTonesLoad = Load<Arc<HeadsetTones>>;
/// Whether a headset's eco mode (`0x0618`) is on. Wrapped so each `bool`
/// headset setting is its own [`DeviceSetting`](crate::services::device_reads::DeviceSetting).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EcoMode(pub bool);
/// HID++ `0x0618`. The headset stores the switch itself, so the read is the
/// only record.
pub type EcoModeLoad = Load<Arc<EcoMode>>;
/// Whether a headset's LOGI VOICE (`0x0900`) is on. Wrapped so each `bool`
/// headset setting is its own [`DeviceSetting`](crate::services::device_reads::DeviceSetting).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogiVoice(pub bool);
/// HID++ `0x0900`. The headset stores the switch itself, so the read is the
/// only record.
pub type LogiVoiceLoad = Load<Arc<LogiVoice>>;
/// HID++ `0x0901`–`0x0907`. The headset stores the switches itself, so the read
/// is the only record.
pub type LogiVoiceEffectsLoad = Load<Arc<LogiVoiceEffects>>;
/// HID++ `0x19c0`.
pub type ForceSensingLoad = Load<Arc<ForceSensingInfo>>;
/// HID++ `0x1982`. The keyboard stores its backlight itself and changes it on
/// its own, so the read is the only record.
pub type BacklightLoad = Load<Arc<BacklightState>>;

/// HID++ `0x1815`. The device stores each slot's host name and OS itself, so
/// the read is the only record.
pub type EasySwitchLoad = Load<Arc<EasySwitchHosts>>;

/// Per-device Disable Keys capability/current-state load.
pub type DisableKeysLoad = Load<Arc<DisableKeysState>>;

pub type OnboardLoad = Load<Arc<OnboardState>>;
