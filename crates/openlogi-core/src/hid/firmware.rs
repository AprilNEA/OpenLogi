//! Firmware-entity metadata carried over IPC for the device-details card.

use serde::{Deserialize, Serialize};

/// One firmware entity reported by HID++ `0x0003` (`DeviceInformation`).
///
/// Crosses the agent↔GUI IPC boundary; field order is wire format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirmwareEntry {
    /// Human-readable entity type (for example `"MainApplication"`, `"Bootloader"`).
    pub entity_type: String,
    /// Firmware prefix name (for example `"MPM"`, `"MPK"`, `"U1"`).
    pub name: String,
    /// Formatted version string (for example `"17.0.8"` or `"71.00_B0001"`).
    pub version: String,
    /// Build number reported by the entity.
    pub build: u16,
    /// Whether this entity is the active firmware image.
    pub active: bool,
    /// Optional hardware PID associated with this entity.
    pub pid: Option<u16>,
}
