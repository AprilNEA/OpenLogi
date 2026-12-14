//! What this GUI session knows about one device and never persists.

use openlogi_core::config::Lighting;
use openlogi_core::device::ModelTransport;
use openlogi_core::hid::ReceiverProtocol;

use super::disable_keys::DisableKeysDeviceState;
use super::light::LightDeviceState;
use super::smartshift::SmartShiftDeviceState;

/// An observed connection mode, without a hardware address or write authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ObservedConnection {
    /// A directly attached USB or Bluetooth HID++ device.
    Direct(ModelTransport),
    /// A paired device reached through this receiver protocol.
    Receiver(ReceiverProtocol),
}

/// Everything `AppState` tracks per device outside persisted configuration and
/// the swr-backed DPI/SmartShift reads: the per-device counterpart of
/// [`AgentSession`](super::agent::AgentSession), gone with the process.
///
/// Replaces parallel `BTreeMap<String, _>` fields that all shared the same
/// device-key domain — manual camera-light override, volatile light
/// settings, an in-flight light command, a SmartShift write lifecycle, and
/// its confirmation status — with one row per device. The row also keeps
/// light-command status scoped to the device that produced it. A device
/// absent from the owning map is equivalent to every field here at its
/// default. How many snapshots in a row omitted a device is not here: it is
/// the record's own [`Presence`](super::devices::Presence).
#[derive(Debug, Default)]
pub(super) struct DeviceSession {
    /// Last observed connection mode, for offline presentation only.
    pub(super) last_connection: Option<ObservedConnection>,
    pub(super) smartshift: SmartShiftDeviceState,
    pub(super) light: LightDeviceState,
    pub(super) disable_keys: DisableKeysDeviceState,
    /// Lighting last chosen for a device with no identity to save it under,
    /// such as a G522 whose unit id reads zero. Shown for the rest of this
    /// session and never written to the config.
    pub(super) unsaved_lighting: Option<Lighting>,
}
