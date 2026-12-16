//! A headset's auto-sleep timeout — pure data, no I/O.
//!
//! The HID++ reads and writes that carry an [`AutoSleep`] live in
//! `openlogi_device::write::auto_sleep`.

use std::num::NonZeroU8;

use serde::{Deserialize, Serialize};

/// How long an idle headset waits before it turns itself off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AutoSleep {
    /// The headset stays on.
    Never,
    /// The headset turns off after this many idle minutes.
    After(NonZeroU8),
}

impl AutoSleep {
    /// The timeouts the settings offer: G HUB's two headset lists together.
    /// A G522 takes any number of minutes; these are the ones worth a click.
    pub const CHOICES: [Self; 8] = [
        Self::Never,
        Self::after(1),
        Self::after(2),
        Self::after(5),
        Self::after(10),
        Self::after(15),
        Self::after(30),
        Self::after(60),
    ];

    const fn after(minutes: u8) -> Self {
        match NonZeroU8::new(minutes) {
            Some(minutes) => Self::After(minutes),
            None => Self::Never,
        }
    }

    /// The timeout `minutes` encodes on the wire, where 0 is never.
    #[must_use]
    pub const fn from_minutes(minutes: u8) -> Self {
        Self::after(minutes)
    }

    /// The timeout in minutes as the wire encodes it, 0 for never.
    #[must_use]
    pub const fn minutes(self) -> u8 {
        match self {
            Self::Never => 0,
            Self::After(minutes) => minutes.get(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AutoSleep;

    #[test]
    fn zero_minutes_is_never_and_round_trips() {
        assert_eq!(AutoSleep::from_minutes(0), AutoSleep::Never);
        for minutes in 0..=u8::MAX {
            assert_eq!(AutoSleep::from_minutes(minutes).minutes(), minutes);
        }
    }
}
