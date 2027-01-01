//! A very simple u4/nibble implementation.

/// Represents an unsigned 4-bit value (nibble) encoded as a byte.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct U4(u8);

impl U4 {
    /// Constructs a nibble without truncating; rejects values above 15.
    #[must_use]
    pub const fn new(raw: u8) -> Option<Self> {
        if raw <= 0x0f { Some(Self(raw)) } else { None }
    }

    /// Constructs a nibble from the 4 low/rightmost bits of a byte.
    #[must_use]
    pub fn from_lo(raw: u8) -> Self {
        Self(raw & 0x0f)
    }

    /// Constructs a nibble from the 4 high/leftmost bits of a byte.
    #[must_use]
    pub fn from_hi(raw: u8) -> Self {
        Self(raw >> 4)
    }

    /// Constructs a byte with the nibble set as the 4 low/rightmost bits.
    #[must_use]
    pub fn to_lo(self) -> u8 {
        self.0
    }

    /// Constructs a byte with the nibble set as the 4 high/leftmost bits.
    #[must_use]
    pub fn to_hi(self) -> u8 {
        self.0 << 4
    }
}

/// `a` becomes the 4 leftmost and `b` the 4 rightmost bits.
#[must_use]
pub fn combine(a: U4, b: U4) -> u8 {
    a.to_hi() | b.to_lo()
}

#[cfg(test)]
mod tests {
    use super::U4;

    #[test]
    fn checked_construction_never_truncates() {
        for raw in 0..=u8::MAX {
            assert_eq!(
                U4::new(raw).map(U4::to_lo),
                (0..16).contains(&raw).then_some(raw)
            );
        }
    }
}
