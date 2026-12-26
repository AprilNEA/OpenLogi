//! Pointer-following Dock gestures: a live DockSwipe the caller feeds raw
//! motion, like a trackpad swipe, instead of the discrete one-Space action.

use openlogi_core::config::PanTuning;

/// Which Dock gesture a [`DockPan`] drives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanAxis {
    /// Left/right: follow the pointer across Spaces.
    Spaces,
    /// Up/down: Mission Control (up) and App Exposé (down).
    Mission,
}

/// A DockSwipe in progress; ends when dropped, so a disconnect cannot strand the
/// Dock. macOS 27+ only: elsewhere [`DockPan::begin`] returns `None` and callers
/// keep the discrete action.
pub struct DockPan {
    #[cfg(target_os = "macos")]
    inner: super::macos::Pan,
}

impl DockPan {
    /// Whether this Mac can pan: macOS 27's HID-backed DockSwipe, with every
    /// private piece it needs present. Where it cannot, a gesture keeps its
    /// discrete action and pan settings have no effect.
    #[must_use]
    pub fn supported() -> bool {
        cfg_select! {
            target_os = "macos" => super::macos::Pan::supported(),
            _ => false,
        }
    }

    /// Start a pan on the display under the cursor.
    #[must_use]
    pub fn begin(axis: PanAxis, tuning: PanTuning) -> Option<Self> {
        cfg_select! {
            target_os = "macos" => super::macos::Pan::begin(axis, tuning).map(|inner| Self { inner }),
            _ => {
                let _ = (axis, tuning);
                None
            }
        }
    }

    /// Feed raw device motion (`+x` right, `+y` down).
    pub fn push(&mut self, dx: i32, dy: i32) {
        cfg_select! {
            target_os = "macos" => { self.inner.push(dx, dy); }
            _ => {
                let _ = (dx, dy);
            }
        }
    }

    /// The hand stopped: letting go from here is no flick.
    pub fn rest(&mut self) {
        cfg_select! {
            target_os = "macos" => { self.inner.rest(); }
            _ => {}
        }
    }

    /// Let go: settle on the neighbouring Space or return.
    pub fn end(self) {
        cfg_select! {
            target_os = "macos" => { self.inner.end(); }
            _ => {}
        }
    }
}
