//! Keypad image sources and the relative-path policy shared by config,
//! portable profiles, and the agent renderer.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

#[cfg(feature = "fs")]
use super::Config;
#[cfg(feature = "fs")]
use crate::binding::ButtonId;

/// What a keypad key shows instead of its action's built-in icon.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum KeyImageSource {
    /// Use the bound action's icon. In an app overlay this explicitly overrides
    /// a custom image inherited from the default profile.
    ActionIcon,
    /// Use an image at this config-relative path.
    Custom(PathBuf),
}

impl KeyImageSource {
    /// The custom image's path, or `None` for the action icon.
    #[must_use]
    pub fn custom_path(&self) -> Option<&Path> {
        match self {
            Self::ActionIcon => None,
            Self::Custom(path) => Some(path),
        }
    }
}

/// Whether `path` is a non-empty relative path made only of normal components.
/// Absolute paths, prefixes, `.` and `..` are rejected so config and community
/// packages cannot escape their image directory.
#[must_use]
pub fn is_safe_relative_image_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

#[cfg(feature = "fs")]
impl Config {
    /// The first device button whose custom image path escapes the config's
    /// image directory, as `(device, button, path)`.
    pub(super) fn invalid_key_image(&self) -> Option<(&str, ButtonId, &Path)> {
        self.devices.iter().find_map(|(device_key, device)| {
            device
                .key_images
                .iter()
                .chain(device.per_app_key_images.values().flatten())
                .chain(
                    device
                        .keypad_profiles
                        .values()
                        .flat_map(|profile| profile.images.iter()),
                )
                .find_map(|(button, source)| {
                    let KeyImageSource::Custom(path) = source else {
                        return None;
                    };
                    (!is_safe_relative_image_path(path)).then_some((
                        device_key.as_str(),
                        *button,
                        path.as_path(),
                    ))
                })
        })
    }
}
