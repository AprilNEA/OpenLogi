//! Zoom with a held modifier and the main wheel ([`WheelZoomParams`]): each
//! notch sends the front app's Zoom In or Zoom Out shortcut instead of
//! scrolling. Two paths reach here — the HID++ capture session for a diverted
//! wheel, and the OS hook for a native one — and both take every decision
//! from this module.

use std::time::{Duration, Instant};

use openlogi_core::binding::KeyCombo;
use openlogi_core::config::{KeyModifiers, WheelZoomParams};
use tracing::warn;

/// The shortest time between two zoom steps. A ratchet notch never comes
/// this fast; a free-spinning wheel would otherwise zoom dozens of steps.
const MIN_STEP_INTERVAL: Duration = Duration::from_millis(30);

/// Which way one zoom step goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ZoomStep {
    In,
    Out,
}

impl ZoomStep {
    /// The step for a notch that would scroll `upward` (towards the top of
    /// the page) under `params`.
    pub(crate) fn of_notch(params: WheelZoomParams, upward: bool) -> Self {
        if params.zooms_in(upward) {
            Self::In
        } else {
            Self::Out
        }
    }

    /// The shortcut this step sends: Command with `=` (zoom in) or `-` (zoom
    /// out), the Zoom In and Zoom Out menu items of macOS apps.
    fn shortcut(self) -> Option<KeyCombo> {
        match self {
            Self::In => "Cmd+=",
            Self::Out => "Cmd+-",
        }
        .parse()
        .ok()
    }

    /// Send this step now, leaving the user's modifier held; never from the
    /// OS hook's callback.
    pub(crate) fn tap(self) {
        let Some(combo) = self.shortcut() else {
            warn!(step = ?self, "the zoom shortcut did not parse — zoom skipped");
            return;
        };
        openlogi_inject::tap_under_held_modifiers(&combo);
    }
}

/// The keys that decide what a main-wheel notch does.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WheelKeys {
    pub(crate) held: KeyModifiers,
    /// macOS Accessibility Zoom's scroll gesture claims `held`.
    pub(crate) accessibility_zoom: bool,
}

impl WheelKeys {
    /// The keys held right now.
    pub(crate) fn now() -> Self {
        Self {
            held: openlogi_hook::held_modifiers(),
            accessibility_zoom: cfg_select! {
                target_os = "macos" => { openlogi_inject::zoom_gesture_engaged() }
                _ => { false }
            },
        }
    }
}

/// `params` while `keys` make the wheel zoom, `None` while it scrolls: wheel
/// zoom is on and its modifier is held alone, and Accessibility Zoom does not
/// claim the same modifiers for its own scroll gesture.
pub(crate) fn engaged(params: Option<WheelZoomParams>, keys: WheelKeys) -> Option<WheelZoomParams> {
    params.filter(|params| params.engaged_by(keys.held) && !keys.accessibility_zoom)
}

/// Admits a zoom step at most every [`MIN_STEP_INTERVAL`]; each path that
/// zooms owns one.
#[derive(Debug, Default)]
pub(crate) struct StepPace {
    last: Option<Instant>,
}

impl StepPace {
    pub(crate) fn admit(&mut self, now: Instant) -> bool {
        let admitted = self
            .last
            .is_none_or(|last| now.saturating_duration_since(last) >= MIN_STEP_INTERVAL);
        if admitted {
            self.last = Some(now);
        }
        admitted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_steps_send_a_command_shortcut() {
        for step in [ZoomStep::In, ZoomStep::Out] {
            let combo = step.shortcut().expect("the zoom shortcut parses");
            assert!(combo.has_command(), "{step:?}");
        }
    }

    #[test]
    fn steps_closer_than_the_interval_are_dropped() {
        let mut pace = StepPace::default();
        let start = Instant::now();
        assert!(pace.admit(start));
        assert!(!pace.admit(start + MIN_STEP_INTERVAL / 2));
        assert!(pace.admit(start + MIN_STEP_INTERVAL));
        // A dropped step does not push the next one back.
        assert!(!pace.admit(start + MIN_STEP_INTERVAL * 3 / 2));
        assert!(pace.admit(start + MIN_STEP_INTERVAL * 2));
    }
}
