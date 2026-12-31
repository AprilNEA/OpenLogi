//! Gesture-button direction slots (swipe + click).

use std::fmt;

use serde::{Deserialize, Serialize};

/// One of the five sub-bindings on the gesture button: hold + swipe up/down/
/// left/right or a plain click without movement. Logi ships these as
/// independent assignments (`SLOT_NAME_GESTURE_*_BUTTON` in the
/// `device_gesture_buttons_image` metadata block) — OpenLogi mirrors the
/// same shape.
///
/// Variant identifiers are TOML-stable: renames are migration events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum GestureDirection {
    /// Hold + swipe up (negative raw-XY `dy`).
    Up,
    /// Hold + swipe down (positive raw-XY `dy`).
    Down,
    /// Hold + swipe left (negative raw-XY `dx`).
    Left,
    /// Hold + swipe right (positive raw-XY `dx`).
    Right,
    /// A press-and-release that never committed a swipe — the gesture
    /// button's plain-click slot.
    Click,
    /// A drawn `L` (down, then right) — see [`crate::binding::recognize_shape`].
    /// Shape slots are appended after the five direction slots and are not
    /// part of [`Self::ALL`]: a gesture map holds them only when configured.
    ShapeL,
    /// A drawn `C`, open to the right.
    ShapeC,
    /// A drawn `V`.
    ShapeV,
    /// A drawn `Z`.
    ShapeZ,
    /// A drawn circle, either way round.
    ShapeO,
}

impl GestureDirection {
    /// All five direction slots, swipes first and [`Click`](Self::Click) last.
    /// Iterated to seed or complete a full gesture map — see
    /// [`Binding::fill_gesture_defaults`](crate::binding::Binding::fill_gesture_defaults)
    /// and [`default_binding_for`](crate::binding::default_binding_for).
    pub const ALL: [GestureDirection; 5] = [
        GestureDirection::Up,
        GestureDirection::Down,
        GestureDirection::Left,
        GestureDirection::Right,
        GestureDirection::Click,
    ];

    /// Human-readable label for popovers and tooltips.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            GestureDirection::Up => "Up",
            GestureDirection::Down => "Down",
            GestureDirection::Left => "Left",
            GestureDirection::Right => "Right",
            GestureDirection::Click => "Click",
            GestureDirection::ShapeL => "Shape L",
            GestureDirection::ShapeC => "Shape C",
            GestureDirection::ShapeV => "Shape V",
            GestureDirection::ShapeZ => "Shape Z",
            GestureDirection::ShapeO => "Shape O",
        }
    }

    /// Stable catalog key for the localized direction label.
    #[must_use]
    pub fn translation_key(self) -> &'static str {
        match self {
            GestureDirection::Up => "common.up",
            GestureDirection::Down => "common.down",
            GestureDirection::Left => "common.left",
            GestureDirection::Right => "common.right",
            GestureDirection::Click => "common.click",
            GestureDirection::ShapeL => "gestures.shape_l",
            GestureDirection::ShapeC => "gestures.shape_c",
            GestureDirection::ShapeV => "gestures.shape_v",
            GestureDirection::ShapeZ => "gestures.shape_z",
            GestureDirection::ShapeO => "gestures.shape_o",
        }
    }
}

impl fmt::Display for GestureDirection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}
