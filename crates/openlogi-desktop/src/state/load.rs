use std::sync::Arc;

use openlogi_core::hid::{
    BacklightState, DisableKeysState, DpiInfo, EasySwitchHosts, FnLockState, ForceSensingInfo,
    OnboardState, PointerSpeed, ReportRateInfo, SidetoneLevel, SmartShiftStatus,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Load<T> {
    #[default]
    Unknown,
    Loading,
    Ready(T),
    /// Transient errors (read timeouts, busy device) exhausted the retry budget.
    /// Distinct from [`Self::Unsupported`] because the device may well support
    /// the feature — re-selecting it grants a fresh attempt.
    Failed(String),
    /// Never retried.
    Unsupported(String),
}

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
/// HID++ `0x19c0`.
pub type ForceSensingLoad = Load<Arc<ForceSensingInfo>>;
/// HID++ `0x1982`. The keyboard stores its backlight itself and changes it on
/// its own, so the read is the only record.
pub type BacklightLoad = Load<Arc<BacklightState>>;

/// HID++ `0x1815`. The device stores each slot's host name and OS itself, so
/// the read is the only record.
pub type EasySwitchLoad = Load<Arc<EasySwitchHosts>>;

pub type DisableKeysLoad = Load<Arc<DisableKeysState>>;

pub type OnboardLoad = Load<Arc<OnboardState>>;
