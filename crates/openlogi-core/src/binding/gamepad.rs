//! The buttons of the virtual gamepad that [`Action::GamepadButton`] presses.
//!
//! [`Action::GamepadButton`]: super::Action::GamepadButton

use serde::{Deserialize, Serialize};

/// One button of OpenLogi's virtual gamepad, named after its position on a
/// standard controller.
///
/// The order is the W3C Gamepad API's standard mapping, buttons 0–15, so a
/// browser lists them in the order a player expects.
///
/// **Stability contract:** variant names are the on-disk `config.toml` value
/// (`{ GamepadButton = "A" }`), and the declaration order is the IPC wire
/// encoding. Append new variants; never rename or reorder one.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    strum::VariantArray,
)]
pub enum GamepadButton {
    /// The bottom face button.
    A,
    /// The right face button.
    B,
    /// The left face button.
    X,
    /// The top face button.
    Y,
    /// The left shoulder button.
    LeftBumper,
    /// The right shoulder button.
    RightBumper,
    /// The left trigger, pressed all the way.
    LeftTrigger,
    /// The right trigger, pressed all the way.
    RightTrigger,
    /// The left center button (Back, Select, View).
    Select,
    /// The right center button (Start, Menu).
    Start,
    /// Clicking the left stick.
    LeftStick,
    /// Clicking the right stick.
    RightStick,
    /// D-pad up.
    DpadUp,
    /// D-pad down.
    DpadDown,
    /// D-pad left.
    DpadLeft,
    /// D-pad right.
    DpadRight,
}

impl GamepadButton {
    /// Every button, in [`GamepadButton`]'s order.
    pub const ALL: &[Self] = <Self as strum::VariantArray>::VARIANTS;

    /// The button's name as controllers print it. Language-neutral, so
    /// localized labels interpolate it as is.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::X => "X",
            Self::Y => "Y",
            Self::LeftBumper => "LB",
            Self::RightBumper => "RB",
            Self::LeftTrigger => "LT",
            Self::RightTrigger => "RT",
            Self::Select => "Select",
            Self::Start => "Start",
            Self::LeftStick => "L3",
            Self::RightStick => "R3",
            Self::DpadUp => "D-pad ↑",
            Self::DpadDown => "D-pad ↓",
            Self::DpadLeft => "D-pad ←",
            Self::DpadRight => "D-pad →",
        }
    }

    /// The button's position in [`Self::ALL`], which is also its index in
    /// the W3C standard gamepad mapping.
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Whether this platform can create a mouse's virtual gamepad.
///
/// Linux creates it through uinput and macOS as an `IOHIDUserDevice`. Windows
/// cannot create a HID device without a driver of its own, so the desktop app
/// shows the option switched off there, and the agent creates nothing. A
/// macOS build without the HID virtual-device entitlement, such as a build
/// from source, still cannot create it: the agent then logs that and presses
/// nothing.
pub const VIRTUAL_GAMEPAD_SUPPORTED: bool = cfg!(any(target_os = "linux", target_os = "macos"));
