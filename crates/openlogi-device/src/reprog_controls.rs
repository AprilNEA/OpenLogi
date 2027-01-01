//! HID++ `ReprogControlsV4` (feature `0x1b04`) — temporary control diversion
//! and raw-XY reporting, the mechanism behind MX-line reprogrammable controls.
//!
//! The full protocol wrapper lives in `openlogi-hidpp`; this module keeps the
//! typed accessor the capture and host-switch sessions drive: `getCount` /
//! `getCtrlIdInfo` (walk the control table and confirm a control can divert or
//! report raw XY), `getCidReporting` (snapshot a control before arming it) and
//! `setCidReporting` (turn diversion on or off, and hand the control back).
//! While a control is diverted, the device emits these unsolicited events,
//! the first two decoded by [`decode_event`] and the third by
//! [`decode_raw_wheel_event`]:
//!
//! - function `0` `divertedButtonsEvent` — up to four currently-pressed CIDs.
//! - function `1` `rawXYEvent` — signed `dx`/`dy` while a raw-XY control is held.
//! - function `4` `divertedRawWheel` — the main wheel's movement while a
//!   control diverted with raw-wheel reporting is held, in place of scrolling.
//!
//! Wire formats cross-checked against Solaar's `hidpp20.py` and
//! `notifications.py`.

use std::sync::Arc;

use futures_lite::{Stream, StreamExt as _};
use hidpp::{
    channel::{ChannelError, HidppChannel},
    feature::{CreatableFeature, EmittingFeature as _, reprog_controls as hidpp_reprog},
    protocol::{
        DeviceIndex,
        v20::{FeatureIndex, Hidpp20Error},
    },
};

mod event;

pub use event::{RawControlEvent, RawWheelEvent, decode_event, decode_raw_wheel_event};
pub use hidpp_reprog::{
    AnalyticsKeyEvent, CidFlags, CidInfo, CidReporting, CidReportingChange, CidReportingChangeEcho,
    ControlId, GroupMask, RawWheelResolution, ReprogControlsCapabilities, ReprogControlsEvent,
    TaskId, decode_event as decode_full_event,
};
pub use hidpp_reprog::{control_ids, task_ids};

/// `ReprogControlsV4` HID++ feature ID.
pub const FEATURE_ID: u16 = 0x1b04;

/// Control ID of the MX-line dedicated gesture button (`Mouse_Gesture_Button`,
/// Logitech "App_Switch_Gesture").
///
/// MX Master 4 also has a separate Haptic Sense Panel in the thumb area; that
/// panel is [`HAPTIC_PANEL_CID`], not this CID.
pub const GESTURE_BUTTON_CID: u16 = 0x00c3;

/// Control ID of the multiplatform mice's thumb gesture button
/// (`Multiplatform gesture button`) — the M720 Triathlon's thumb button,
/// which reports this CID instead of [`GESTURE_BUTTON_CID`].
///
/// Confirmed on real hardware (M720, Bluetooth): divertable with raw-XY, task
/// `0x00ad`. Undiverted, the firmware runs its own host action, so every
/// binding on the button was ignored until this CID was a gesture source.
pub const MULTIPLATFORM_GESTURE_BUTTON_CID: u16 = control_ids::MULTIPLATFORM_GESTURE_BUTTON.0;

/// Control ID of the MX Master 4 Haptic Sense Panel — the touch-sensitive
/// thumb rest that replaces the dedicated gesture button on that model.
///
/// Reverse-engineered on real hardware (MX Master 4, Bolt receiver); not in
/// the published `0x1b04` control-ID lists. Press/release arrive as
/// `divertedButtonsEvent` with this CID, and while touched the panel streams
/// relative raw-XY at ~125 Hz exactly like the dedicated gesture button. Its
/// first raw-XY sample after contact is a large position jump; like every
/// gesture source's first sample, it is discarded before feeding a swipe
/// accumulator.
pub const HAPTIC_PANEL_CID: u16 = control_ids::HAPTIC_PANEL.0;

/// Control IDs of the "DPI / ModeShift" button family: the MX wheel-mode
/// "Smart Shift" button, plus the dedicated "DPI Change" / "DPI Switch"
/// buttons on other models. Values from the `0x1b04` control-ID list,
/// cross-checked against Solaar `special_keys.py`.
pub const DPI_MODE_SHIFT_CIDS: [u16; 3] = [0x00c4, 0x00ed, 0x00fd];

/// Control IDs of the Back button family. MX Vertical and similar devices
/// report Back via HID++ `0x1b04` rather than a standard OS mouse button,
/// so macOS never translates them into `OtherMouseDown` events.
///
/// Known CIDs (from the `0x1b04` control-ID list / Solaar `special_keys.py`):
/// - `0x0053` — Back (classic mouse CID, used by MX Vertical)
/// - `0x00BD` — MultiPlatform Back
/// - `0x00CE` — Multiplatform Back (alternate)
/// - `0x00DB` — Back (generic)
pub const BACK_CIDS: [u16; 4] = [0x0053, 0x00BD, 0x00CE, 0x00DB];

/// Control IDs of the Forward button family. Counterpart to [`BACK_CIDS`].
///
/// Known CIDs:
/// - `0x0056` — Forward (classic mouse CID, used by MX Vertical)
/// - `0x00CF` — Multiplatform Forward
pub const FORWARD_CIDS: [u16; 2] = [0x0056, 0x00CF];

/// `ReprogControlsV4` accessor bound to one device + resolved feature index.
#[derive(Clone)]
pub struct ReprogControlsV4 {
    inner: Arc<hidpp_reprog::ReprogControlsFeature>,
    feature_index: FeatureIndex,
    drain_writes: bool,
}

impl ReprogControlsV4 {
    /// Bind the feature to `(device_index, feature_index)` on `chan`.
    #[must_use]
    pub fn new(
        chan: Arc<HidppChannel>,
        device_index: DeviceIndex,
        feature_index: FeatureIndex,
    ) -> Self {
        Self {
            inner: Arc::new(hidpp_reprog::ReprogControlsFeature::new(
                chan,
                device_index,
                feature_index,
            )),
            feature_index,
            drain_writes: false,
        }
    }

    /// Gesture owners retain their task and lease until native writes finish.
    pub(crate) fn drain_writes(mut self) -> Self {
        self.drain_writes = true;
        self
    }

    /// The feature index this accessor talks to.
    #[must_use]
    pub fn feature_index(&self) -> FeatureIndex {
        self.feature_index
    }

    /// Number of reprogrammable controls the device exposes.
    pub async fn get_count(&self) -> Result<u8, Hidpp20Error> {
        self.inner.get_count().await
    }

    /// Identity + capabilities of the control at `index` (`0..get_count`).
    pub async fn get_cid_info(&self, index: u8) -> Result<CidInfo, Hidpp20Error> {
        self.inner.get_cid_info(index).await
    }

    /// Current reporting/remapping state for `cid`.
    pub async fn get_cid_reporting(&self, cid: ControlId) -> Result<CidReporting, Hidpp20Error> {
        self.inner.get_cid_reporting(cid).await
    }

    /// Apply the full `setCidReporting` packet.
    pub async fn set_cid_reporting(
        &self,
        cid: ControlId,
        change: CidReportingChange,
    ) -> Result<CidReportingChangeEcho, Hidpp20Error> {
        self.set_cid_reporting_until(cid, change, std::future::pending())
            .await
    }

    /// As [`Self::set_cid_reporting`], but ends with [`ChannelError::Timeout`]
    /// once `withdrawn` resolves. A draining accessor first lets the native
    /// write finish, so the owner must drive the future to completion.
    pub(crate) async fn set_cid_reporting_until(
        &self,
        cid: ControlId,
        change: CidReportingChange,
        withdrawn: impl Future<Output = ()>,
    ) -> Result<CidReportingChangeEcho, Hidpp20Error> {
        if self.drain_writes {
            return self
                .inner
                .set_cid_reporting_write_through(cid, change, withdrawn)
                .await;
        }
        tokio::select! {
            biased;
            () = withdrawn => Err(ChannelError::Timeout.into()),
            echo = self.inner.set_cid_reporting(cid, change) => echo,
        }
    }

    /// The reporting changes that other clients make on this feature. Another
    /// client is another application (Logi Options+, for example) or another
    /// OpenLogi channel to the same HID node. This channel's own writes never
    /// appear, and only the changes made after this call arrive.
    pub fn reporting_changes(
        &self,
    ) -> impl Stream<Item = CidReportingChangeEcho> + Send + Sync + use<> {
        self.inner.listen().filter_map(|event| match event {
            ReprogControlsEvent::ReportingChangedElsewhere(echo) => Some(echo),
            ReprogControlsEvent::DivertedButtons(_)
            | ReprogControlsEvent::DivertedRawMouseXy { .. }
            | ReprogControlsEvent::AnalyticsKeyEvents(_)
            | ReprogControlsEvent::DivertedRawWheel { .. } => None,
        })
    }
}
