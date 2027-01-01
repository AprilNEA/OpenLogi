//! Implements `SpecialKeysMseButtons` / `ReprogControlsV4` (feature `0x1b04`).
//!
//! Logitech's v6 document names this feature `SpecialKeysMseButtons`: it
//! enumerates physical and virtual controls, lets host software divert or remap
//! them, and emits notifications for diverted buttons, raw XY, analytics key
//! events, and raw wheel movement. The event stream also reports a reporting
//! change that another client made (see
//! [`ReprogControlsEvent::ReportingChangedElsewhere`]).

use openlogi_hidpp_derive::Feature;

use crate::{
    feature::{EventSource, FeatureEndpoint},
    protocol::v20::Hidpp20Error,
};

pub mod control_ids;
mod event;
pub mod task_ids;

pub use event::{AnalyticsKeyEvent, RawWheelResolution, ReprogControlsEvent, decode_event};

/// Implements the `SpecialKeysMseButtons` / `0x1b04` feature.
#[derive(Feature)]
#[creatable(id = 0x1b04, version = 0)]
pub struct ReprogControlsFeature {
    endpoint: FeatureEndpoint,
    events: EventSource<ReprogControlsEvent>,
}

impl ReprogControlsFeature {
    /// Returns the number of rows in the control ID table.
    pub async fn get_count(&self) -> Result<u8, Hidpp20Error> {
        Ok(self.endpoint.read_fixed(0, [0; 3]).await?.extend_payload()[0])
    }

    /// Returns one row from the control ID table.
    pub async fn get_cid_info(&self, index: u8) -> Result<CidInfo, Hidpp20Error> {
        let mut params = [0u8; 16];
        params[0] = index;
        let payload = self
            .endpoint
            .read_table_row(1, params)
            .await?
            .extend_payload();
        Ok(CidInfo::from_payload(payload))
    }

    /// A reply echoing another control yields
    /// [`Hidpp20Error::UnsupportedResponse`]: its state is that control's. Every
    /// `getCidReporting` shares one header, so a reply that arrives after its
    /// request was given up on can answer the read of the next control.
    pub async fn get_cid_reporting(&self, cid: ControlId) -> Result<CidReporting, Hidpp20Error> {
        let [cid_hi, cid_lo] = cid.0.to_be_bytes();
        let payload = self
            .endpoint
            .call(2, [cid_hi, cid_lo, 0])
            .await?
            .extend_payload();
        let reporting = CidReporting::from_payload(payload);
        if reporting.cid != cid {
            return Err(Hidpp20Error::UnsupportedResponse);
        }
        Ok(reporting)
    }

    /// Optional boolean fields in [`CidReportingChange`] map to the corresponding
    /// `*-valid` bit in Logitech's packet. Remapping is carried as a value field
    /// rather than a valid/value pair; `None` sends `0`, which keeps the current
    /// remap.
    pub async fn set_cid_reporting(
        &self,
        cid: ControlId,
        change: CidReportingChange,
    ) -> Result<CidReportingChangeEcho, Hidpp20Error> {
        self.set_reporting(
            cid,
            change,
            crate::protocol::WriteCompletion::Bounded,
            std::future::pending(),
        )
        .await
    }

    /// Reporting write for a task that must drain every accepted native write
    /// before releasing firmware ownership. The caller must drive this future
    /// to completion, even when its requester stops waiting. `withdrawn` ends
    /// only the response wait after the native write completes.
    pub async fn set_cid_reporting_write_through(
        &self,
        cid: ControlId,
        change: CidReportingChange,
        withdrawn: impl Future<Output = ()>,
    ) -> Result<CidReportingChangeEcho, Hidpp20Error> {
        self.set_reporting(
            cid,
            change,
            crate::protocol::WriteCompletion::Drain,
            withdrawn,
        )
        .await
    }

    async fn set_reporting(
        &self,
        cid: ControlId,
        change: CidReportingChange,
        completion: crate::protocol::WriteCompletion,
        withdrawn: impl Future<Output = ()>,
    ) -> Result<CidReportingChangeEcho, Hidpp20Error> {
        let function = 3;
        let args = change.to_payload(cid);
        let response = match completion {
            crate::protocol::WriteCompletion::Bounded => {
                self.endpoint.call_long(function, args).await
            }
            crate::protocol::WriteCompletion::Drain => {
                self.endpoint
                    .call_long_write_through_until(function, args, withdrawn)
                    .await
            }
        }?;
        let payload = response.extend_payload();
        Ok(CidReportingChangeEcho::from_payload(payload))
    }

    /// This function exists on v6 devices. Older firmware may return
    /// `InvalidFunctionId`.
    pub async fn get_capabilities(&self) -> Result<ReprogControlsCapabilities, Hidpp20Error> {
        let payload = self.endpoint.call(4, [0; 3]).await?.extend_payload();
        Ok(ReprogControlsCapabilities {
            reset_all_cid_report_settings: payload[0] & 1 != 0,
        })
    }

    /// This function exists on v6 devices that report
    /// [`ReprogControlsCapabilities::reset_all_cid_report_settings`].
    pub async fn reset_all_cid_report_settings(&self) -> Result<(), Hidpp20Error> {
        self.endpoint.call(5, [0; 3]).await?;
        Ok(())
    }
}

/// A HID++ control ID.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    derive_more::From,
    derive_more::Into,
)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct ControlId(pub u16);

impl ControlId {
    fn from_payload(bytes: &[u8]) -> Self {
        Self(u16_from_be_payload(bytes))
    }
}

fn u16_from_be_payload(bytes: &[u8]) -> u16 {
    u16::from_be_bytes([bytes[0], bytes[1]])
}

/// A HID++ task ID.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    derive_more::From,
    derive_more::Into,
)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct TaskId(pub u16);

/// One `getCidInfo` row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct CidInfo {
    /// Control ID.
    pub cid: ControlId,
    /// Default task ID currently associated with the control.
    pub task_id: TaskId,
    /// Capability and classification flags.
    pub flags: CidFlags,
    /// Physical position value reported by the device.
    pub position: u8,
    /// Control group number.
    pub group: u8,
    /// Bit mask of groups this control belongs to.
    pub group_mask: GroupMask,
}

impl CidInfo {
    fn from_payload(payload: [u8; 16]) -> Self {
        Self {
            cid: ControlId::from_payload(&payload[0..=1]),
            task_id: TaskId(u16_from_be_payload(&payload[2..=3])),
            flags: CidFlags::from_bytes(payload[4], payload[8]),
            position: payload[5],
            group: payload[6],
            group_mask: GroupMask(payload[7]),
        }
    }
}

bitflags::bitflags! {
    /// Capability and classification flags for one control ID.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    #[cfg_attr(feature = "serde", derive(serde::Serialize))]
    pub struct CidFlags: u16 {
        /// Control belongs to a mouse/pointer device.
        const MOUSE = 1 << 0;
        /// Control is a keyboard function key.
        const FUNCTION_KEY = 1 << 1;
        /// Control is a hotkey.
        const HOTKEY = 1 << 2;
        /// Control toggles Fn behavior.
        const FN_TOGGLE = 1 << 3;
        /// Control can be reprogrammed.
        const REPROGRAMMABLE = 1 << 4;
        /// Control can be temporarily diverted to HID++ events.
        const DIVERTABLE = 1 << 5;
        /// Control can be persistently diverted.
        const PERSISTENTLY_DIVERTABLE = 1 << 6;
        /// Control is virtual rather than a physical input.
        const VIRTUAL_CONTROL = 1 << 7;
        /// Control supports raw XY reporting.
        const RAW_XY = 1 << 8;
        /// Control supports force raw XY reporting.
        const FORCE_RAW_XY = 1 << 9;
        /// Control supports analytics key events.
        const ANALYTICS_KEY_EVENTS = 1 << 10;
        /// Control supports raw wheel events.
        const RAW_WHEEL = 1 << 11;
    }
}

impl CidFlags {
    fn from_bytes(primary: u8, additional: u8) -> Self {
        Self::from_bits_retain(u16::from(primary) | (u16::from(additional) << 8))
    }

    /// Primary flags in the low byte, additional flags in the high byte.
    #[must_use]
    pub fn raw(self) -> u16 {
        self.bits()
    }

    /// Whether this is a mouse control.
    #[must_use]
    pub fn is_mouse(self) -> bool {
        self.contains(Self::MOUSE)
    }

    /// Whether this control can be temporarily diverted to HID++ events.
    #[must_use]
    pub fn is_divertable(self) -> bool {
        self.contains(Self::DIVERTABLE)
    }

    /// Whether this control can be persistently diverted.
    #[must_use]
    pub fn is_persistently_divertable(self) -> bool {
        self.contains(Self::PERSISTENTLY_DIVERTABLE)
    }

    /// Whether this is a virtual control.
    #[must_use]
    pub fn is_virtual_control(self) -> bool {
        self.contains(Self::VIRTUAL_CONTROL)
    }

    /// Whether this control can report raw XY movement while held.
    #[must_use]
    pub fn supports_raw_xy(self) -> bool {
        self.contains(Self::RAW_XY)
    }

    /// Whether this control can report force raw XY movement while held.
    #[must_use]
    pub fn supports_force_raw_xy(self) -> bool {
        self.contains(Self::FORCE_RAW_XY)
    }

    /// Whether this control can report analytics key events.
    #[must_use]
    pub fn supports_analytics_key_events(self) -> bool {
        self.contains(Self::ANALYTICS_KEY_EVENTS)
    }

    /// Whether this control can report raw wheel events.
    #[must_use]
    pub fn supports_raw_wheel(self) -> bool {
        self.contains(Self::RAW_WHEEL)
    }
}

/// Group mask `g1..g8` from `getCidInfo`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct GroupMask(pub u8);

/// Current reporting/remapping state returned by `getCidReporting`.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each field is an independent wire flag from getCidReporting, not a state machine"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct CidReporting {
    /// Control ID whose reporting state was read.
    pub cid: ControlId,
    /// Whether temporary diversion is enabled.
    pub diverted: bool,
    /// Whether persistent diversion is enabled.
    pub persistently_diverted: bool,
    /// Whether force raw XY reporting is enabled.
    pub force_raw_xy: bool,
    /// Whether raw XY reporting is enabled.
    pub raw_xy: bool,
    /// The device reports `0` for a control mapped to itself, which reads as
    /// `None`.
    pub remap: Option<ControlId>,
    /// Whether analytics key events are enabled.
    pub analytics_key_events: bool,
    /// Whether raw wheel reporting is enabled.
    pub raw_wheel: bool,
}

impl CidReporting {
    fn from_payload(payload: [u8; 16]) -> Self {
        let remap = ControlId::from_payload(&payload[3..=4]);
        Self {
            cid: ControlId::from_payload(&payload[0..=1]),
            diverted: payload[2] & (1 << 0) != 0,
            persistently_diverted: payload[2] & (1 << 2) != 0,
            raw_xy: payload[2] & (1 << 4) != 0,
            force_raw_xy: payload[2] & (1 << 6) != 0,
            remap: (remap.0 != 0).then_some(remap),
            analytics_key_events: payload[5] & (1 << 0) != 0,
            raw_wheel: payload[5] & (1 << 2) != 0,
        }
    }
}

/// Every `None` field leaves that setting unchanged, `remap` included: its
/// wire value `0` keeps the current remap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct CidReportingChange {
    /// New temporary diversion state, or `None` to leave unchanged.
    pub diverted: Option<bool>,
    /// New persistent diversion state, or `None` to leave unchanged.
    pub persistently_diverted: Option<bool>,
    /// New force raw XY state, or `None` to leave unchanged.
    pub force_raw_xy: Option<bool>,
    /// New raw XY state, or `None` to leave unchanged.
    pub raw_xy: Option<bool>,
    /// `None` sends `0`, which `setCidReporting` reads as "keep the previously
    /// configured remap", so it does not clear a remap. To clear one, remap the
    /// control to its own control ID.
    pub remap: Option<ControlId>,
    /// New analytics key event state, or `None` to leave unchanged.
    pub analytics_key_events: Option<bool>,
    /// New raw wheel state, or `None` to leave unchanged.
    pub raw_wheel: Option<bool>,
}

impl CidReportingChange {
    fn to_payload(self, cid: ControlId) -> [u8; 16] {
        let mut payload = [0u8; 16];
        let [cid_hi, cid_lo] = cid.0.to_be_bytes();
        payload[0] = cid_hi;
        payload[1] = cid_lo;

        if let Some(value) = self.diverted {
            payload[2] |= 1 << 1;
            payload[2] |= u8::from(value);
        }
        if let Some(value) = self.persistently_diverted {
            payload[2] |= 1 << 3;
            payload[2] |= u8::from(value) << 2;
        }
        if let Some(value) = self.raw_xy {
            payload[2] |= 1 << 5;
            payload[2] |= u8::from(value) << 4;
        }
        if let Some(value) = self.force_raw_xy {
            payload[2] |= 1 << 7;
            payload[2] |= u8::from(value) << 6;
        }
        if let Some(remap) = self.remap {
            let [remap_hi, remap_lo] = remap.0.to_be_bytes();
            payload[3] = remap_hi;
            payload[4] = remap_lo;
        }
        if let Some(value) = self.analytics_key_events {
            payload[5] |= 1 << 1;
            payload[5] |= u8::from(value);
        }
        if let Some(value) = self.raw_wheel {
            payload[5] |= 1 << 3;
            payload[5] |= u8::from(value) << 2;
        }

        payload
    }
}

/// Echo returned by `setCidReporting`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct CidReportingChangeEcho {
    /// Control ID whose reporting state was changed.
    pub cid: ControlId,
    /// Changes echoed by the device; absent fields kept their previous values.
    pub change: CidReportingChange,
}

impl CidReportingChangeEcho {
    fn from_payload(payload: [u8; 16]) -> Self {
        let remap = ControlId::from_payload(&payload[3..=4]);
        Self {
            cid: ControlId::from_payload(&payload[0..=1]),
            change: CidReportingChange {
                diverted: (payload[2] & (1 << 1) != 0).then_some(payload[2] & (1 << 0) != 0),
                persistently_diverted: (payload[2] & (1 << 3) != 0)
                    .then_some(payload[2] & (1 << 2) != 0),
                raw_xy: (payload[2] & (1 << 5) != 0).then_some(payload[2] & (1 << 4) != 0),
                force_raw_xy: (payload[2] & (1 << 7) != 0).then_some(payload[2] & (1 << 6) != 0),
                remap: (remap.0 != 0).then_some(remap),
                analytics_key_events: (payload[5] & (1 << 1) != 0)
                    .then_some(payload[5] & (1 << 0) != 0),
                raw_wheel: (payload[5] & (1 << 3) != 0).then_some(payload[5] & (1 << 2) != 0),
            },
        }
    }
}

/// Feature-level capabilities returned by `getCapabilities` on v6 devices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct ReprogControlsCapabilities {
    /// Whether `resetAllCidReportSettings` is supported.
    pub reset_all_cid_report_settings: bool,
}

#[cfg(test)]
mod tests;
