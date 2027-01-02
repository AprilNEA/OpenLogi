use openlogi_core::config::Lighting;
use openlogi_core::device::ModelTransport;
use openlogi_core::hid::ReceiverProtocol;

use super::disable_keys::DisableKeysDeviceState;
use super::light::LightDeviceState;
use super::smartshift::SmartShiftDeviceState;

/// An observed connection mode, without a hardware address or write authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ObservedConnection {
    Direct(ModelTransport),
    Receiver(ReceiverProtocol),
}

/// Never persisted: gone with the process. One row per device keeps
/// light-command status scoped to the device that produced it. A device absent
/// from the owning map is equivalent to every field here at its default. How
/// many snapshots in a row omitted a device is not here: it is the record's own
/// [`Presence`](super::devices::Presence).
#[derive(Debug, Default)]
pub(super) struct DeviceSession {
    /// For offline presentation only.
    pub(super) last_connection: Option<ObservedConnection>,
    pub(super) smartshift: SmartShiftDeviceState,
    pub(super) light: LightDeviceState,
    pub(super) disable_keys: DisableKeysDeviceState,
    /// Lighting last chosen for a device with no identity to save it under,
    /// such as a G522 whose unit id reads zero. Shown for the rest of this
    /// session and never written to the config.
    pub(super) unsaved_lighting: Option<Lighting>,
}
