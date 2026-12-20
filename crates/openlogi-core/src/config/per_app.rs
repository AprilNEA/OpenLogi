//! Per-application profiles: the button overrides a device stores for one
//! application, and how the application in front is matched to them.
//!
//! An override replaces a whole button with a single action. Editing addresses
//! a profile by its exact key; matching goes through
//! [`crate::app::overlay_for`], which also falls back from a Windows executable
//! path to that executable's `exe:<filename>` key, and then to the `app:<alias>`
//! key of the [`Config::apps`] alias that lists the application.

use std::collections::{BTreeMap, BTreeSet};

use super::{Config, KeyImageSource};
use crate::app::profile_key_for_keys;
use crate::binding::{Action, Binding, ButtonId};

impl Config {
    /// Resolve the effective binding map for `device_key`, overlaying the
    /// per-app entry for `bundle_id` (if any) on top of the global per-device
    /// `bindings`. A per-app override replaces the whole button with a
    /// [`Binding::Single`]; everything else falls through.
    ///
    /// Returns an empty map when the device has no recorded bindings yet.
    /// Callers (the GUI / hook) layer their own defaults on top.
    #[must_use]
    pub fn effective_bindings(
        &self,
        device_key: &str,
        bundle_id: Option<&str>,
    ) -> BTreeMap<ButtonId, Binding> {
        let Some(device) = self.devices.get(device_key) else {
            return BTreeMap::new();
        };
        let mut out = device.bindings.clone();
        if let Some(bid) = bundle_id
            && let Some(profile) = self.app_profile_for(device_key, bid)
            && let Some(overlay) = device.per_app_bindings.get(profile)
        {
            for (k, v) in overlay {
                out.insert(*k, Binding::Single(v.clone()));
            }
        }
        out
    }

    /// The image source for `button` under the same profile identity used by
    /// [`Self::effective_bindings`]. An app overlay wins when present; otherwise
    /// the default-profile image applies, then the action icon.
    #[must_use]
    pub fn effective_key_image_source(
        &self,
        device_key: &str,
        bundle_id: Option<&str>,
        button: ButtonId,
    ) -> KeyImageSource {
        match bundle_id.and_then(|app| self.app_profile_for(device_key, app)) {
            Some(profile) => {
                self.effective_key_image_source_for_profile(device_key, Some(profile), button)
            }
            None => self.effective_key_image_source_for_profile(device_key, None, button),
        }
    }

    /// Resolve an image for the exact editor-selected profile, without foreground
    /// app or alias matching. The exact app override wins, then the device default,
    /// then the action icon. `app = None` selects the device default directly.
    #[must_use]
    pub fn effective_key_image_source_for_profile(
        &self,
        device_key: &str,
        app: Option<&str>,
        button: ButtonId,
    ) -> KeyImageSource {
        let Some(device) = self.devices.get(device_key) else {
            return KeyImageSource::ActionIcon;
        };
        if let Some(app) = app
            && let Some(source) = device
                .per_app_key_images
                .get(app)
                .and_then(|images| images.get(&button))
        {
            return source.clone();
        }
        device
            .key_images
            .get(&button)
            .cloned()
            .unwrap_or(KeyImageSource::ActionIcon)
    }

    /// The exact stored image override for an editor, before inheritance.
    /// `None` means the default profile for `app = None`, and inheritance from
    /// the default profile for an app key.
    #[must_use]
    pub fn stored_key_image_source(
        &self,
        device_key: &str,
        app: Option<&str>,
        button: ButtonId,
    ) -> Option<&KeyImageSource> {
        let device = self.devices.get(device_key)?;
        match app {
            Some(app) => device.per_app_key_images.get(app)?.get(&button),
            None => device.key_images.get(&button),
        }
    }

    /// Set or clear an image override. Clearing an app entry restores
    /// inheritance; clearing a default entry restores the action icon. An
    /// explicit app `ActionIcon` is retained because it overrides a default
    /// custom image.
    pub fn set_key_image_source(
        &mut self,
        device_key: &str,
        app: Option<&str>,
        button: ButtonId,
        source: Option<KeyImageSource>,
    ) {
        let device = self.devices.entry(device_key.to_string()).or_default();
        match app {
            None => match source {
                Some(KeyImageSource::Custom(path)) => {
                    device
                        .key_images
                        .insert(button, KeyImageSource::Custom(path));
                }
                Some(KeyImageSource::ActionIcon) | None => {
                    device.key_images.remove(&button);
                }
            },
            Some(app) => {
                let overlays = device
                    .per_app_key_images
                    .entry(app.to_string())
                    .or_default();
                match source {
                    Some(source) => {
                        overlays.insert(button, source);
                    }
                    None => {
                        overlays.remove(&button);
                    }
                }
                if overlays.is_empty() {
                    device.per_app_key_images.remove(app);
                }
            }
        }
    }

    /// Records a per-app override. Creates the device + app entries as
    /// needed; passing an action of `None` removes the override and prunes
    /// the empty app map.
    pub fn set_per_app_binding(
        &mut self,
        device_key: &str,
        bundle_id: &str,
        button: ButtonId,
        action: Option<Action>,
    ) {
        let entry = self
            .devices
            .entry(device_key.to_string())
            .or_default()
            .per_app_bindings
            .entry(bundle_id.to_string())
            .or_default();
        match action {
            Some(a) => {
                entry.insert(button, a);
            }
            None => {
                entry.remove(&button);
            }
        }
        if let Some(d) = self.devices.get_mut(device_key) {
            d.per_app_bindings.retain(|_, m| !m.is_empty());
        }
    }

    /// The overrides `device_key` stores for the application key `app`,
    /// or `None` when it has no profile for it.
    ///
    /// Exact key, deliberately: this answers "what did the user author under
    /// this key", which is what an editor needs to show and to clear. The
    /// question [`Self::has_app_override`] answers — "will the app in front hit
    /// a profile" — is the matcher's, and goes through the same `exe:` and
    /// alias fallbacks the matcher does. The two look interchangeable and are
    /// not.
    #[must_use]
    pub fn per_app_overrides(
        &self,
        device_key: &str,
        app: &str,
    ) -> Option<&BTreeMap<ButtonId, Action>> {
        self.devices
            .get(device_key)?
            .per_app_bindings
            .get(app)
            .filter(|overrides| !overrides.is_empty())
    }

    /// Distinct buttons with a binding or image override in the exact app profile.
    #[must_use]
    pub fn per_app_override_count(&self, device_key: &str, app: &str) -> usize {
        let Some(device) = self.devices.get(device_key) else {
            return 0;
        };
        device
            .per_app_bindings
            .get(app)
            .into_iter()
            .flat_map(|overrides| overrides.keys())
            .chain(
                device
                    .per_app_key_images
                    .get(app)
                    .into_iter()
                    .flat_map(|overrides| overrides.keys()),
            )
            .collect::<BTreeSet<_>>()
            .len()
    }

    /// Every application key `device_key` has a binding or image profile for,
    /// in key order and without duplicates.
    pub fn app_profiles(&self, device_key: &str) -> impl Iterator<Item = &str> {
        let mut profiles = BTreeSet::new();
        if let Some(device) = self.devices.get(device_key) {
            profiles.extend(device.per_app_bindings.keys().map(String::as_str));
            profiles.extend(device.per_app_key_images.keys().map(String::as_str));
        }
        profiles.into_iter()
    }

    /// Drop `device_key`'s whole profile for `app`. Nothing happens when there
    /// is none.
    pub fn remove_app_profile(&mut self, device_key: &str, app: &str) {
        if let Some(device) = self.devices.get_mut(device_key) {
            device.per_app_bindings.remove(app);
            device.per_app_key_images.remove(app);
        }
    }

    /// Whether `device_key` has a non-empty per-app binding overlay for the
    /// foreground app `app`. Drives the menu-bar popover's "override
    /// active" badge — when the current app has its own bindings for this
    /// device, the global bindings are (partly) overridden.
    #[must_use]
    pub fn has_app_override(&self, device_key: &str, app: &str) -> bool {
        let Some(profile) = self.app_profile_for(device_key, app) else {
            return false;
        };
        self.devices
            .get(device_key)
            .and_then(|device| device.per_app_bindings.get(profile))
            .is_some_and(|overlay| !overlay.is_empty())
    }

    /// The key of the profile `device_key` runs the foreground application
    /// `app` under, matched as [`Self::effective_bindings`] matches it — the
    /// exact key, an `exe:<filename>` key, or an `app:<alias>` key — or `None`
    /// when the global bindings apply.
    #[must_use]
    pub fn app_profile_for(&self, device_key: &str, app: &str) -> Option<&str> {
        let device = self.devices.get(device_key)?;
        profile_key_for_keys(
            device
                .per_app_bindings
                .keys()
                .chain(device.per_app_key_images.keys())
                .map(String::as_str),
            &self.apps,
            app,
        )
    }

    /// The first per-app profile, by device and then key, whose `app:` key
    /// names an alias [`Self::apps`] does not define, as `(device, key)`.
    /// Such a profile could never apply, so loading rejects it.
    #[cfg(feature = "fs")]
    pub(super) fn undefined_app_alias(&self) -> Option<(&str, &str)> {
        self.devices.iter().find_map(|(device_key, device)| {
            device
                .per_app_bindings
                .keys()
                .chain(device.per_app_key_images.keys())
                .chain(device.action_ring.per_app.keys())
                .chain(
                    device
                        .keypad_profiles
                        .values()
                        .filter_map(|profile| profile.app.as_ref()),
                )
                .find(|key| self.apps.is_undefined_reference(key))
                .map(|key| (device_key.as_str(), key.as_str()))
        })
    }
}
