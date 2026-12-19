//! Camera-use observation and the manual light choices it scopes.
//!
//! A host either cannot observe camera use, is waiting for its first sample,
//! or has observed one. Manual power choices for camera-linked lights exist
//! only while observation is possible; on a host that cannot observe, a
//! button press is an ordinary change on the light.

use std::collections::BTreeMap;

/// The camera automation policy of one agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CameraAutomation {
    /// This host cannot observe camera use. `auto_camera` stays inert and
    /// camera-linked lights keep manual power.
    Unavailable,
    /// A provider exists but has not produced its first sample.
    Awaiting {
        /// Manual power choices, by config key.
        overrides: BTreeMap<String, bool>,
    },
    /// The last camera-use sample, and the manual power choices made since.
    Observed {
        /// Whether a camera was in use at the last sample.
        active: bool,
        /// Manual power choices, by config key.
        overrides: BTreeMap<String, bool>,
    },
}

impl CameraAutomation {
    /// A provider exists and has not sampled yet.
    pub(crate) fn available() -> Self {
        Self::Awaiting {
            overrides: BTreeMap::new(),
        }
    }

    /// No provider on this host.
    pub(crate) fn unavailable() -> Self {
        Self::Unavailable
    }

    /// Whether this host can observe camera use at all.
    pub(crate) fn is_available(&self) -> bool {
        !matches!(self, Self::Unavailable)
    }

    /// The last camera-use sample, or `None` before the first one.
    pub(crate) fn active(&self) -> Option<bool> {
        match self {
            Self::Observed { active, .. } => Some(*active),
            Self::Unavailable | Self::Awaiting { .. } => None,
        }
    }

    /// The transient manual power choice for `key`, if one stands.
    pub(crate) fn override_for(&self, key: &str) -> Option<bool> {
        match self {
            Self::Unavailable => None,
            Self::Awaiting { overrides } | Self::Observed { overrides, .. } => {
                overrides.get(key).copied()
            }
        }
    }

    /// Apply one camera-use sample. Returns whether the policy changed and
    /// the caller should apply it to lights. The first sample replaces any
    /// manual choices made while waiting, as every later transition does.
    pub(crate) fn observe(&mut self, active: bool) -> bool {
        match self {
            Self::Unavailable => false,
            Self::Awaiting { .. } => {
                *self = Self::Observed {
                    active,
                    overrides: BTreeMap::new(),
                };
                true
            }
            Self::Observed {
                active: current,
                overrides,
            } => {
                if *current == active {
                    return false;
                }
                *current = active;
                overrides.clear();
                true
            }
        }
    }

    /// Record a transient manual power choice. Refused on a host that cannot
    /// observe camera use: there the caller records an ordinary change on the
    /// light instead.
    pub(crate) fn set_manual_power(&mut self, key: String, enabled: bool) -> bool {
        match self {
            Self::Unavailable => false,
            Self::Awaiting { overrides } | Self::Observed { overrides, .. } => {
                overrides.insert(key, enabled);
                true
            }
        }
    }

    /// Drop the manual choices `keep` rejects. `Unavailable` holds none.
    pub(crate) fn retain_overrides(&mut self, mut keep: impl FnMut(&str) -> bool) {
        match self {
            Self::Unavailable => {}
            Self::Awaiting { overrides } | Self::Observed { overrides, .. } => {
                overrides.retain(|key, _| keep(key));
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::CameraAutomation;

    #[test]
    fn unavailable_refuses_samples_and_manual_choices() {
        let mut camera = CameraAutomation::unavailable();
        assert!(!camera.is_available());
        assert_eq!(camera.active(), None);
        assert_eq!(camera.override_for("light"), None);

        assert!(!camera.observe(true));
        assert_eq!(camera.active(), None);
        assert!(!camera.set_manual_power("light".to_string(), false));
        assert_eq!(camera.override_for("light"), None);

        camera.retain_overrides(|_| false);
        assert_eq!(camera, CameraAutomation::Unavailable);
    }

    #[test]
    fn the_first_sample_replaces_choices_made_while_awaiting() {
        let mut camera = CameraAutomation::available();
        assert!(camera.is_available());
        assert_eq!(camera.active(), None);

        assert!(camera.set_manual_power("light".to_string(), false));
        assert_eq!(camera.override_for("light"), Some(false));

        assert!(camera.observe(true));
        assert_eq!(camera.active(), Some(true));
        assert_eq!(camera.override_for("light"), None);
    }

    #[test]
    fn a_repeated_sample_is_refused_and_keeps_choices() {
        let mut camera = CameraAutomation::available();
        assert!(camera.observe(false));
        assert!(camera.set_manual_power("light".to_string(), true));

        assert!(!camera.observe(false));
        assert_eq!(camera.override_for("light"), Some(true));
    }

    #[test]
    fn a_new_sample_clears_choices() {
        let mut camera = CameraAutomation::available();
        assert!(camera.observe(true));
        assert!(camera.set_manual_power("light".to_string(), false));

        assert!(camera.observe(false));
        assert_eq!(camera.active(), Some(false));
        assert_eq!(camera.override_for("light"), None);
    }

    #[test]
    fn retain_overrides_drops_only_rejected_keys() {
        let mut camera = CameraAutomation::available();
        assert!(camera.set_manual_power("keep".to_string(), true));
        assert!(camera.set_manual_power("drop".to_string(), false));

        camera.retain_overrides(|key| key == "keep");

        assert_eq!(camera.override_for("keep"), Some(true));
        assert_eq!(camera.override_for("drop"), None);
    }
}
