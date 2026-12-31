use std::fmt;

use serde::{Deserialize, Serialize};

/// A four-byte HID++ physical unit identity. All zeros means unknown.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct UnitId([u8; 4]);

impl UnitId {
    /// No physical identity was reported.
    pub const UNKNOWN: Self = Self::new([0; 4]);

    /// Preserve the four bytes reported by the device.
    #[must_use]
    pub const fn new(bytes: [u8; 4]) -> Self {
        Self(bytes)
    }

    /// Borrow the protocol bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 4] {
        &self.0
    }

    /// Return the protocol bytes.
    #[must_use]
    pub const fn into_inner(self) -> [u8; 4] {
        self.0
    }

    /// Whether the value can distinguish a physical unit.
    #[must_use]
    pub const fn is_known(self) -> bool {
        u32::from_be_bytes(self.0) != 0
    }

    /// Discard an unknown identity when binding an operation to one device.
    #[must_use]
    pub const fn known(self) -> Option<Self> {
        if self.is_known() { Some(self) } else { None }
    }
}

impl From<[u8; 4]> for UnitId {
    fn from(bytes: [u8; 4]) -> Self {
        Self::new(bytes)
    }
}

impl fmt::Display for UnitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:08x}", u32::from_be_bytes(self.0))
    }
}

/// An opaque receiver identity, retaining the reported spelling for storage and IPC.
/// Exact equality remains case-sensitive; transport matching uses [`Self::same_receiver`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ReceiverUid(String);

impl ReceiverUid {
    /// Borrow the reported spelling.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether a receiver reported no identity text.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Compare identities when selecting a physical receiver.
    #[must_use]
    pub fn same_receiver(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }

    /// Return the spelling used by stable device keys and receiver grouping.
    #[must_use]
    pub fn case_folded(&self) -> Self {
        Self(self.0.to_ascii_lowercase())
    }
}

impl From<String> for ReceiverUid {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for ReceiverUid {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl fmt::Display for ReceiverUid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::{ReceiverUid, UnitId};

    #[test]
    fn receiver_matching_ignores_ascii_case_without_changing_stored_spelling() {
        let upper = ReceiverUid::from("OL-BOLT-UID-00Af");
        let lower = ReceiverUid::from("ol-bolt-uid-00af");
        assert_ne!(upper, lower);
        assert!(upper.same_receiver(&lower));
        assert_eq!(upper.case_folded(), lower);
        assert_eq!(upper.as_str(), "OL-BOLT-UID-00Af");
        assert!(!upper.same_receiver(&ReceiverUid::from("OL-BOLT-UID-00A0")));
    }

    #[test]
    fn only_all_zero_bytes_are_unknown() {
        assert_eq!(UnitId::UNKNOWN.known(), None);
        for index in 0..4 {
            let mut bytes = [0; 4];
            bytes[index] = 1;
            let unit = UnitId::new(bytes);
            assert_eq!(unit.known(), Some(unit));
        }
    }

    #[test]
    fn display_keeps_leading_zeros_and_byte_order() {
        assert_eq!(UnitId::new([0, 0x80, 1, 0xff]).to_string(), "008001ff");
    }
}
