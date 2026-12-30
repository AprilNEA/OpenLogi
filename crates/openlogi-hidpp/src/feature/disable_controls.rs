//! Implements the `DisableControls` feature (ID `0x4523`) that a gaming
//! keyboard's Game Mode key drives.
//!
//! No public Logitech spec covers this feature. Solaar names `0x4523`
//! `KEYBOARD_DISABLE_CONTROLS`. The layout here was measured on a PRO X TKL
//! LIGHTSPEED (wireless PID `0x40b0`), not read from a spec:
//!
//! - Function `1` takes no parameters and answers with a state byte in byte
//!   `0`. Bit `0` is set while Game Mode is on. Bits `2` and `3` were set
//!   whether Game Mode was on or off, so their meaning is unknown.
//! - Pressing the Game Mode key broadcasts event `0` with byte `0` set to `1`
//!   when Game Mode turns on and `0` when it turns off.
//! - Function `0` with no parameters answered all zeros. No write was tried.

use openlogi_hidpp_derive::Feature;

use crate::{feature::FeatureEndpoint, protocol::v20::Hidpp20Error};

#[cfg(test)]
mod tests;

/// The event a keyboard broadcasts when its Game Mode turns on or off.
const GAME_MODE_EVENT: u8 = 0;

/// Implements the `DisableControls` / `0x4523` feature.
#[derive(Clone, Feature)]
#[creatable(id = 0x4523, version = 0)]
pub struct DisableControlsFeature {
    /// The endpoint this feature talks to.
    endpoint: FeatureEndpoint,
}

impl DisableControlsFeature {
    /// Reads the keyboard's state (function `1`).
    pub async fn get_state(&self) -> Result<DisableControlsState, Hidpp20Error> {
        let payload = self.endpoint.call(1, [0; 3]).await?.extend_payload();
        Ok(Self::decode_state(&payload))
    }

    /// Decodes the state from a function `1` answer.
    ///
    /// Infallible on purpose: every bit pattern is a valid state, and a bit
    /// this crate does not name is kept rather than dropped.
    #[must_use]
    pub const fn decode_state(payload: &[u8; 16]) -> DisableControlsState {
        DisableControlsState::from_bits_retain(payload[0])
    }

    /// Whether an unsolicited report on this feature's index turns Game Mode on
    /// (`Some(true)`) or off (`Some(false)`).
    ///
    /// `None` for any other event, and for a byte other than the `0` and `1`
    /// the Game Mode event was seen to carry: what such a value means is
    /// unknown, so it announces nothing.
    #[must_use]
    pub const fn decode_game_mode_broadcast(function_id: u8, payload: &[u8; 16]) -> Option<bool> {
        if function_id != GAME_MODE_EVENT {
            return None;
        }
        match payload[0] {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
}

bitflags::bitflags! {
    /// The state byte function `1` answers with.
    ///
    /// Unnamed bits are legal and kept: bits `2` and `3` were set on the
    /// measured keyboard in both Game Mode states.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    #[cfg_attr(feature = "serde", derive(serde::Serialize))]
    pub struct DisableControlsState: u8 {
        /// Game Mode is on.
        const GAME_MODE = 1 << 0;
    }
}
