//! Zoom with a held modifier and the main wheel, as Windows and Linux apps
//! do with Ctrl + wheel.

use serde::{Deserialize, Serialize};

use super::{Config, ConfigKey, KeyModifiers};

/// Per-device wheel zoom: while [`Self::modifier`] is held alone, each main
/// wheel notch zooms one step instead of scrolling. This is the on-disk
/// shape; the agent takes [`Config::wheel_zoom_for`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WheelZoom {
    /// Whether the wheel zooms under the modifier. **Off by default.**
    pub enabled: bool,
    /// The key that turns wheel notches into zoom steps.
    pub modifier: ZoomModifier,
    /// Zoom the other way round. Off, a notch that would scroll towards the
    /// top of the page zooms in, so zooming follows the wheel's scroll
    /// direction, inversion and natural scrolling included.
    pub invert: bool,
}

impl WheelZoom {
    /// The settings the agent acts on, or `None` while wheel zoom is off.
    fn resolve(self) -> Option<WheelZoomParams> {
        self.enabled.then_some(WheelZoomParams {
            modifiers: self.modifier.held(),
            invert: self.invert,
        })
    }
}

impl Config {
    /// `device_key`'s wheel zoom, or `None` while it is off.
    #[must_use]
    pub fn wheel_zoom_for(&self, device_key: &ConfigKey) -> Option<WheelZoomParams> {
        self.device(device_key).wheel_zoom?.resolve()
    }
}

/// The modifier key that turns wheel notches into zoom steps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoomModifier {
    /// Command (⌘).
    #[default]
    Command,
    /// Control (⌃). With macOS Accessibility Zoom's scroll gesture on the
    /// same key, Accessibility Zoom keeps the wheel.
    Control,
    /// Option (⌥).
    Option,
}

impl ZoomModifier {
    /// Every modifier, in the order the GUI lists them.
    pub const ALL: [Self; 3] = [Self::Command, Self::Control, Self::Option];

    /// The exact set of held modifiers this key stands for.
    const fn held(self) -> KeyModifiers {
        KeyModifiers {
            shift: false,
            control: matches!(self, Self::Control),
            option: matches!(self, Self::Option),
            command: matches!(self, Self::Command),
        }
    }
}

/// Wheel zoom resolved for the agent. Only [`Config::wheel_zoom_for`] builds
/// one, and only while wheel zoom is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WheelZoomParams {
    modifiers: KeyModifiers,
    invert: bool,
}

impl WheelZoomParams {
    /// Whether `held` engages zoom: the modifier alone. Another modifier on
    /// top leaves the wheel to the app, as a chord it may bind itself.
    #[must_use]
    pub fn engaged_by(self, held: KeyModifiers) -> bool {
        held == self.modifiers
    }

    /// Whether a notch that would scroll towards the top of the page zooms
    /// in (`true`) or out (`false`).
    #[must_use]
    pub fn zooms_in(self, upward: bool) -> bool {
        upward != self.invert
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(control: bool, option: bool, command: bool) -> KeyModifiers {
        KeyModifiers {
            shift: false,
            control,
            option,
            command,
        }
    }

    #[test]
    fn only_the_chosen_modifier_alone_engages() {
        let zoom = |modifier| {
            let zoom = WheelZoom {
                enabled: true,
                modifier,
                ..WheelZoom::default()
            };
            zoom.resolve().expect("enabled wheel zoom resolves")
        };
        assert!(zoom(ZoomModifier::Command).engaged_by(held(false, false, true)));
        assert!(zoom(ZoomModifier::Control).engaged_by(held(true, false, false)));
        assert!(zoom(ZoomModifier::Option).engaged_by(held(false, true, false)));
        assert!(!zoom(ZoomModifier::Command).engaged_by(held(true, false, true)));
        assert!(!zoom(ZoomModifier::Command).engaged_by(KeyModifiers::default()));
        let shifted = KeyModifiers {
            shift: true,
            ..held(false, false, true)
        };
        assert!(!zoom(ZoomModifier::Command).engaged_by(shifted));
    }

    #[test]
    fn zoom_follows_the_scroll_unless_inverted() {
        let params = |invert| {
            let zoom = WheelZoom {
                enabled: true,
                invert,
                ..WheelZoom::default()
            };
            zoom.resolve().expect("enabled wheel zoom resolves")
        };
        assert!(params(false).zooms_in(true));
        assert!(!params(false).zooms_in(false));
        assert!(!params(true).zooms_in(true));
        assert!(params(true).zooms_in(false));
    }
}
