//! Inactive keypad profiles and their explicit activation operations.
//!
//! Library entries live beside, but never participate in, the active default
//! and per-application maps. Each entry owns its page count and compatibility
//! identity; importing or shrinking the active keypad therefore cannot rewrite
//! an inactive profile.

use std::collections::BTreeMap;

use openlogi_device_registry::keypad::KeypadDescriptor;
use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;

use super::button_map::deserialize_button_map;
use super::{Config, KeyImageSource, is_safe_relative_image_path};
use crate::binding::{Action, Binding, ButtonId, KeypadPage};

/// Human-facing metadata carried by a stored or portable keypad profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeypadProfileMetadata {
    /// Display name. Names need not be unique; library IDs provide identity.
    pub name: String,
    /// Optional author or source attribution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Optional description shown before import.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// One validated, inactive keypad profile.
///
/// Bindings are [`Action`] snapshots rather than [`Binding`] values, so every
/// imported binding activates as [`Binding::Single`]. Only grid buttons on
/// pages `1..=pages` and safe config-relative image paths are representable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawStoredKeypadProfile")]
pub struct StoredKeypadProfile {
    /// Human-facing profile metadata.
    pub metadata: KeypadProfileMetadata,
    /// Stable registry model identifier this profile was made for.
    pub model: String,
    /// Registry-owned LCD geometry revision.
    pub geometry_version: u32,
    /// Exact application profile key, or `None` for the device default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// This profile's own last page, independent of the active device pages.
    pub pages: KeypadPage,
    /// Keypad-only single-action binding snapshot.
    pub bindings: BTreeMap<ButtonId, Action>,
    /// Keypad-only image snapshot. `ActionIcon` is significant in app profiles.
    pub images: BTreeMap<ButtonId, KeyImageSource>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStoredKeypadProfile {
    metadata: KeypadProfileMetadata,
    model: String,
    geometry_version: u32,
    #[serde(default)]
    app: Option<String>,
    pages: KeypadPage,
    #[serde(default, deserialize_with = "deserialize_button_map")]
    bindings: BTreeMap<ButtonId, Action>,
    #[serde(default, deserialize_with = "deserialize_button_map")]
    images: BTreeMap<ButtonId, KeyImageSource>,
}

impl TryFrom<RawStoredKeypadProfile> for StoredKeypadProfile {
    type Error = String;

    fn try_from(raw: RawStoredKeypadProfile) -> Result<Self, Self::Error> {
        let profile = Self {
            metadata: raw.metadata,
            model: raw.model,
            geometry_version: raw.geometry_version,
            app: raw.app,
            pages: raw.pages,
            bindings: raw.bindings,
            images: raw.images,
        };
        profile.validation_error().map_or(Ok(profile), Err)
    }
}

impl StoredKeypadProfile {
    pub(crate) fn validation_error(&self) -> Option<String> {
        if self.metadata.name.trim().is_empty() {
            return Some("profile name is empty".to_string());
        }
        if self.metadata.name.len() > 256 {
            return Some("profile name exceeds 256 bytes".to_string());
        }
        if self
            .metadata
            .author
            .as_ref()
            .is_some_and(|author| author.len() > 4096)
            || self
                .metadata
                .description
                .as_ref()
                .is_some_and(|description| description.len() > 4096)
        {
            return Some("profile author or description exceeds 4096 bytes".to_string());
        }
        if self.model.is_empty() || self.model.len() > 128 {
            return Some("profile model is empty or exceeds 128 bytes".to_string());
        }
        if self.geometry_version == 0 {
            return Some("profile geometry_version must be positive".to_string());
        }
        if self
            .app
            .as_deref()
            .is_some_and(|app| app.trim().is_empty() || app.len() > 512)
        {
            return Some("profile app key is empty or exceeds 512 bytes".to_string());
        }
        for button in self.bindings.keys().chain(self.images.keys()) {
            let Some(slot) = button.grid_slot() else {
                return Some(format!(
                    "button `{}` is not a keypad grid key",
                    button.config_name()
                ));
            };
            if slot.page > self.pages {
                return Some(format!(
                    "button `{}` is on page {}, beyond profile page count {}",
                    button.config_name(),
                    slot.page,
                    self.pages
                ));
            }
        }
        for source in self.images.values() {
            if let KeyImageSource::Custom(path) = source
                && !is_safe_relative_image_path(path)
            {
                return Some(format!("unsafe image path `{}`", path.display()));
            }
        }
        None
    }
}

/// Why an explicit library operation could not be completed.
#[derive(Debug, Error)]
pub enum KeypadProfileError {
    /// The device has no existing config entry to hold or export the profile.
    #[error("device `{device_key}` has no configuration entry")]
    DeviceNotFound {
        /// The requested device config key.
        device_key: String,
    },
    /// The requested inactive profile ID is absent.
    #[error("keypad profile `{profile_id}` does not exist on `{device_key}`")]
    ProfileNotFound {
        /// The device config key.
        device_key: String,
        /// The requested stable library ID.
        profile_id: String,
    },
    /// The profile and target keypad name different registry models.
    #[error("profile model `{actual}` does not match target model `{expected}`")]
    ModelMismatch {
        /// Target registry model.
        expected: String,
        /// Profile registry model.
        actual: String,
    },
    /// The profile and target keypad name different geometry revisions.
    #[error("profile geometry {actual} does not match {model} geometry {expected}")]
    GeometryMismatch {
        /// Shared registry model.
        model: String,
        /// Target geometry revision.
        expected: u32,
        /// Profile geometry revision.
        actual: u32,
    },
    /// A programmatically constructed profile violates the stored invariant.
    #[error("invalid keypad profile `{profile_id}`: {reason}")]
    InvalidProfile {
        /// Profile ID, or `active` for an active snapshot.
        profile_id: String,
        /// Validation failure.
        reason: String,
    },
    /// An active keypad binding cannot be represented as a Single snapshot.
    #[error("keypad binding for `{button}` must be a single action")]
    UnsupportedBindingShape {
        /// Button with the unsupported shape.
        button: String,
    },
}

impl Config {
    /// Activate one inactive profile as an explicit replacement of its target
    /// active keypad map. Non-keypad bindings and images are preserved.
    ///
    /// Page count is device-wide once active, so out-of-range entries in other
    /// active maps are pruned. Other inactive profiles retain their own pages.
    pub fn activate_keypad_profile(
        &mut self,
        device_key: &str,
        keypad: &KeypadDescriptor,
        profile_id: &str,
    ) -> Result<(), KeypadProfileError> {
        let profile = self
            .devices
            .get(device_key)
            .ok_or_else(|| KeypadProfileError::DeviceNotFound {
                device_key: device_key.to_string(),
            })?
            .keypad_profiles
            .get(profile_id)
            .cloned()
            .ok_or_else(|| KeypadProfileError::ProfileNotFound {
                device_key: device_key.to_string(),
                profile_id: profile_id.to_string(),
            })?;
        validate_profile(profile_id, &profile)?;
        ensure_app_defined(self, profile_id, &profile)?;
        ensure_compatible(&profile, keypad)?;
        let device =
            self.devices
                .get_mut(device_key)
                .ok_or_else(|| KeypadProfileError::DeviceNotFound {
                    device_key: device_key.to_string(),
                })?;

        match profile.app.as_deref() {
            None => {
                replace_default_bindings(&mut device.bindings, &profile.bindings);
                device
                    .disabled_gestures
                    .retain(|button, _| !is_grid(*button));
                replace_images(&mut device.key_images, &profile.images, false);
            }
            Some(app) => {
                replace_app_bindings(
                    device.per_app_bindings.entry(app.to_string()).or_default(),
                    &profile.bindings,
                );
                replace_images(
                    device
                        .per_app_key_images
                        .entry(app.to_string())
                        .or_default(),
                    &profile.images,
                    true,
                );
            }
        }
        self.set_keypad_pages(device_key, profile.pages);
        Ok(())
    }

    /// Remove one inactive profile without changing active bindings or images.
    /// Asset files are deliberately left in place; config persistence owns
    /// their lifecycle and orphaned files are safer than missing referenced ones.
    pub fn remove_keypad_profile(
        &mut self,
        device_key: &str,
        profile_id: &str,
    ) -> Result<StoredKeypadProfile, KeypadProfileError> {
        let device =
            self.devices
                .get_mut(device_key)
                .ok_or_else(|| KeypadProfileError::DeviceNotFound {
                    device_key: device_key.to_string(),
                })?;
        device.keypad_profiles.remove(profile_id).ok_or_else(|| {
            KeypadProfileError::ProfileNotFound {
                device_key: device_key.to_string(),
                profile_id: profile_id.to_string(),
            }
        })
    }
}

pub(crate) fn validate_profile(
    profile_id: &str,
    profile: &StoredKeypadProfile,
) -> Result<(), KeypadProfileError> {
    profile.validation_error().map_or(Ok(()), |reason| {
        Err(KeypadProfileError::InvalidProfile {
            profile_id: profile_id.to_string(),
            reason,
        })
    })
}

pub(crate) fn ensure_app_defined(
    config: &Config,
    profile_id: &str,
    profile: &StoredKeypadProfile,
) -> Result<(), KeypadProfileError> {
    if let Some(app) = profile.app.as_deref()
        && config.apps.is_undefined_reference(app)
    {
        return Err(KeypadProfileError::InvalidProfile {
            profile_id: profile_id.to_string(),
            reason: format!("undefined application alias `{app}`"),
        });
    }
    Ok(())
}

pub(crate) fn ensure_compatible(
    profile: &StoredKeypadProfile,
    keypad: &KeypadDescriptor,
) -> Result<(), KeypadProfileError> {
    if profile.model != keypad.model {
        return Err(KeypadProfileError::ModelMismatch {
            expected: keypad.model.to_string(),
            actual: profile.model.clone(),
        });
    }
    if profile.geometry_version != keypad.geometry_version {
        return Err(KeypadProfileError::GeometryMismatch {
            model: keypad.model.to_string(),
            expected: keypad.geometry_version,
            actual: profile.geometry_version,
        });
    }
    Ok(())
}

fn is_grid(button: ButtonId) -> bool {
    button.grid_slot().is_some()
}

fn replace_default_bindings(
    active: &mut BTreeMap<ButtonId, Binding>,
    profile: &BTreeMap<ButtonId, Action>,
) {
    active.retain(|button, _| !is_grid(*button));
    active.extend(
        profile
            .iter()
            .map(|(button, action)| (*button, Binding::Single(action.clone()))),
    );
}

fn replace_app_bindings(
    active: &mut BTreeMap<ButtonId, Action>,
    profile: &BTreeMap<ButtonId, Action>,
) {
    active.retain(|button, _| !is_grid(*button));
    active.extend(profile.clone());
}

/// Replace grid images; Default drops implicit icons, while app overlays can mask inherited art.
fn replace_images(
    active: &mut BTreeMap<ButtonId, KeyImageSource>,
    profile: &BTreeMap<ButtonId, KeyImageSource>,
    keep_action_icon: bool,
) {
    active.retain(|button, _| !is_grid(*button));
    active.extend(
        profile
            .iter()
            .filter(|&(_, source)| keep_action_icon || *source != KeyImageSource::ActionIcon)
            .map(|(button, source)| (*button, source.clone())),
    );
}

pub(super) fn deserialize_keypad_profiles<'de, D>(
    deserializer: D,
) -> Result<BTreeMap<String, StoredKeypadProfile>, D::Error>
where
    D: Deserializer<'de>,
{
    let profiles = BTreeMap::<String, StoredKeypadProfile>::deserialize(deserializer)?;
    for id in profiles.keys() {
        if !valid_profile_id(id) {
            return Err(serde::de::Error::custom(format_args!(
                "invalid keypad profile ID `{id}`; use 1-128 ASCII letters, digits, `-`, or `_`"
            )));
        }
    }
    Ok(profiles)
}

const MAX_PROFILE_ID_LEN: usize = 128;

pub(crate) fn valid_profile_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_PROFILE_ID_LEN
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// Keep a valid library ID when possible, reserving suffix space on collisions.
pub(crate) fn unique_profile_id(mut base: String, occupied: impl Fn(&str) -> bool) -> String {
    if !occupied(&base) {
        return base;
    }
    let base_len = base.len();
    let mut suffix = 2_u64;
    loop {
        let ending = format!("-{suffix}");
        // IDs contain only ASCII, so truncation always lands on a character boundary.
        base.truncate(base_len.min(MAX_PROFILE_ID_LEN - ending.len()));
        base.push_str(&ending);
        if !occupied(&base) {
            return base;
        }
        suffix += 1;
    }
}

#[cfg(test)]
mod tests;
