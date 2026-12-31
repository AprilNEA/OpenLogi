//! Wire-safe state and guarded replacement semantics for HID++ `0x4521`.

use serde::{Deserialize, Serialize};

use super::{HidppOperation, WriteError};

bitflags::bitflags! {
    /// Unknown bits are retained so callers can preserve device-advertised keys
    /// introduced by newer firmware without treating them as UI-editable keys.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct DisableKeysMask: u8 {
        /// Empty mask.
        const EMPTY = 0;
        /// Caps Lock key.
        const CAPS_LOCK = 1 << 0;
        /// Num Lock key.
        const NUM_LOCK = 1 << 1;
        /// Scroll Lock key.
        const SCROLL_LOCK = 1 << 2;
        /// Insert key.
        const INSERT = 1 << 3;
        /// Windows/Command key.
        const WINDOWS_COMMAND = 1 << 4;
        /// Every key understood by this OpenLogi version.
        const KNOWN = Self::CAPS_LOCK.bits() | Self::NUM_LOCK.bits()
            | Self::SCROLL_LOCK.bits() | Self::INSERT.bits() | Self::WINDOWS_COMMAND.bits();
        // Firmware may advertise any bit; complement must retain unknown bits too.
        const _ = !0;
    }
}

impl Serialize for DisableKeysMask {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.bits().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for DisableKeysMask {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        u8::deserialize(deserializer).map(Self::from_bits_retain)
    }
}

/// Field order is IPC wire format and must remain append-only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisableKeysState {
    /// Raw mask of keys the firmware advertises as disableable.
    pub supported: DisableKeysMask,
    /// Raw mask currently reported as disabled.
    pub disabled: DisableKeysMask,
}

impl DisableKeysState {
    /// Advertised unknown disabled bits are preserved. Requested unknown bits,
    /// unsupported known bits, and unadvertised current bits are never written.
    pub fn replacement_for(
        self,
        requested: DisableKeysMask,
    ) -> Result<DisableKeysMask, WriteError> {
        let requested_unknown = requested & !DisableKeysMask::KNOWN;
        let requested_unsupported = requested & DisableKeysMask::KNOWN & !self.supported;
        if !requested_unknown.is_empty() || !requested_unsupported.is_empty() {
            return Err(WriteError::UnsupportedMask {
                operation: HidppOperation::WriteDisableKeys,
                feature_hex: 0x4521,
                requested: u64::from(requested.bits()),
                supported: u64::from(self.supported.bits()),
            });
        }

        Ok((requested & DisableKeysMask::KNOWN)
            | (self.disabled & self.supported & !DisableKeysMask::KNOWN))
    }
}

#[cfg(test)]
mod tests {
    use super::{DisableKeysMask, DisableKeysState};

    #[test]
    fn raw_mask_retains_known_and_unknown_bits() {
        assert_eq!(DisableKeysMask::CAPS_LOCK.bits(), 0x01);
        assert_eq!(DisableKeysMask::WINDOWS_COMMAND.bits(), 0x10);
        assert_eq!(DisableKeysMask::KNOWN.bits(), 0x1f);
        assert_eq!(DisableKeysMask::from_bits_retain(0xa1).bits(), 0xa1);
        for bits in u8::MIN..=u8::MAX {
            assert_eq!((!DisableKeysMask::from_bits_retain(bits)).bits(), !bits);
        }
        let state = DisableKeysState {
            supported: DisableKeysMask::from_bits_retain(0xa1),
            disabled: DisableKeysMask::from_bits_retain(0x80),
        };
        assert_eq!(
            toml::to_string(&state).unwrap(),
            "supported = 161\ndisabled = 128\n"
        );
        assert_eq!(
            toml::from_str::<DisableKeysState>(&toml::to_string(&state).unwrap()).unwrap(),
            state
        );
    }

    #[test]
    fn replacement_is_capability_bounded() {
        let state = DisableKeysState {
            supported: DisableKeysMask::from_bits_retain(0xa1),
            disabled: DisableKeysMask::from_bits_retain(0xe0),
        };

        assert_eq!(
            state
                .replacement_for(DisableKeysMask::CAPS_LOCK)
                .expect("advertised known key is valid"),
            DisableKeysMask::from_bits_retain(0xa1)
        );
    }
}
