//! Per-application profiles: the button overrides a device stores for one
//! application, and how the application in front is matched to them.
//!
//! An override replaces a whole button with a single action; a profile may
//! also give a keypad's LCD keys their own faces. A profile's overrides and
//! faces share its key and apply as one. Editing addresses a profile by its
//! exact key; matching goes through [`profile_key_across`], which also falls
//! back from a Windows executable path to that executable's `exe:<filename>`
//! key, and then to the `app:<alias>` key of the [`Config::apps`] alias that
//! lists the application.

use std::collections::BTreeMap;

use super::{Config, DeviceConfig, KeyFaceStyle};
use crate::app::profile_key_across;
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
        if let Some(overlay) = bundle_id
            .and_then(|bid| self.running_profile(device, bid))
            .and_then(|profile| device.per_app_bindings.get(profile))
        {
            for (k, v) in overlay {
                out.insert(*k, Binding::Single(v.clone()));
            }
        }
        out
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

    /// Every application key `device_key` has a profile for — button
    /// overrides, key faces, or both — in key order.
    pub fn app_profiles(&self, device_key: &str) -> impl Iterator<Item = &str> {
        let keys: std::collections::BTreeSet<&str> = self
            .devices
            .get(device_key)
            .into_iter()
            .flat_map(|device| {
                device
                    .per_app_bindings
                    .keys()
                    .chain(device.per_app_key_faces.keys())
                    .map(String::as_str)
            })
            .collect();
        keys.into_iter()
    }

    /// Drop `device_key`'s whole profile for `app`: its button overrides and
    /// its key faces. Nothing happens when there is none.
    pub fn remove_app_profile(&mut self, device_key: &str, app: &str) {
        if let Some(device) = self.devices.get_mut(device_key) {
            device.per_app_bindings.remove(app);
            device.per_app_key_faces.remove(app);
        }
    }

    /// The face the LCD key at grid `slot` of `device_key` shows while `app`
    /// is in front (`None`: no application known), under the profile whose
    /// overrides [`Self::effective_bindings`] applies. `None` is the default
    /// face: the icon of the action the key runs.
    ///
    /// A profile's own face for the key wins. A key whose action the profile
    /// overrides without giving it a face shows that action's icon, not the
    /// device-wide face, whose label names a different action. Every other
    /// key, and a live key in every profile, shows the device-wide face.
    #[must_use]
    pub fn key_face_in_front(
        &self,
        device_key: &str,
        slot: ButtonId,
        app: Option<&str>,
    ) -> Option<&KeyFaceStyle> {
        let device = self.devices.get(device_key)?;
        let profile = app.and_then(|app| self.running_profile(device, app));
        let faces = profile.and_then(|profile| device.per_app_key_faces.get(profile));
        let overrides = profile.and_then(|profile| device.per_app_bindings.get(profile));
        face_under_profile(device, slot, faces, overrides)
    }

    /// The face the LCD key at grid `slot` of `device_key` shows under the
    /// profile keyed exactly `profile` — the one an editor has open — or
    /// device-wide with `None`. Decided as [`Self::key_face_in_front`] decides.
    #[must_use]
    pub fn key_face_in_profile(
        &self,
        device_key: &str,
        slot: ButtonId,
        profile: Option<&str>,
    ) -> Option<&KeyFaceStyle> {
        let device = self.devices.get(device_key)?;
        let faces = profile.and_then(|profile| device.per_app_key_faces.get(profile));
        let overrides = profile.and_then(|profile| device.per_app_bindings.get(profile));
        face_under_profile(device, slot, faces, overrides)
    }

    /// Store `style` as the face of the LCD key at grid `slot` under the
    /// profile keyed exactly `profile`, or device-wide with `None`. A live key
    /// has one face in every profile, so its face is always stored
    /// device-wide. `None`, or a style that changes nothing, removes the
    /// entry — under a profile the key then falls back as
    /// [`Self::key_face_in_profile`] says — and prunes an emptied profile.
    pub fn set_key_face_in_profile(
        &mut self,
        device_key: &str,
        slot: ButtonId,
        profile: Option<&str>,
        style: Option<KeyFaceStyle>,
    ) {
        let live = self
            .devices
            .get(device_key)
            .is_some_and(|device| device.live_keys.contains_key(&slot));
        let Some(profile) = profile.filter(|_| !live) else {
            self.set_key_face_style(device_key, slot, style);
            return;
        };
        let device = self.devices.entry(device_key.to_owned()).or_default();
        match style.filter(|style| !style.is_default()) {
            Some(style) => {
                device
                    .per_app_key_faces
                    .entry(profile.to_owned())
                    .or_default()
                    .insert(slot, style);
            }
            None => {
                if let Some(faces) = device.per_app_key_faces.get_mut(profile) {
                    faces.remove(&slot);
                    if faces.is_empty() {
                        device.per_app_key_faces.remove(profile);
                    }
                }
            }
        }
    }

    /// Whether `device_key` has a non-empty per-app binding overlay for the
    /// foreground app `app`. Drives the menu-bar popover's "override
    /// active" badge — when the current app has its own bindings for this
    /// device, the global bindings are (partly) overridden.
    #[must_use]
    pub fn has_app_override(&self, device_key: &str, app: &str) -> bool {
        self.devices.get(device_key).is_some_and(|d| {
            self.running_profile(d, app)
                .and_then(|profile| d.per_app_bindings.get(profile))
                .is_some_and(|overlay| !overlay.is_empty())
        })
    }

    /// The key of the profile `device_key` runs the foreground application
    /// `app` under — the exact key, an `exe:<filename>` key, or an
    /// `app:<alias>` key, of its button overrides or key faces — or `None`
    /// when the global bindings and faces apply.
    #[must_use]
    pub fn app_profile_for(&self, device_key: &str, app: &str) -> Option<&str> {
        self.running_profile(self.devices.get(device_key)?, app)
    }

    /// The key of the one profile `device` runs `app` under: the most
    /// specific key that holds its button overrides or its key faces. Both
    /// halves are read from that profile alone, so a key it rebinds never
    /// shows a face a less specific profile gave it for another action.
    fn running_profile<'a>(&self, device: &'a DeviceConfig, app: &str) -> Option<&'a str> {
        profile_key_across(
            &device.per_app_bindings,
            &device.per_app_key_faces,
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
                .chain(device.per_app_key_faces.keys())
                .chain(device.action_ring.per_app.keys())
                .find(|key| self.apps.is_undefined_reference(key))
                .map(|key| (device_key.as_str(), key.as_str()))
        })
    }
}

/// Which face `slot` of `device` shows under a profile whose key faces are
/// `faces` and whose button overrides are `overrides` (both `None` outside a
/// profile): the one decision [`Config::key_face_in_front`] and
/// [`Config::key_face_in_profile`] share.
fn face_under_profile<'a>(
    device: &'a DeviceConfig,
    slot: ButtonId,
    faces: Option<&'a BTreeMap<ButtonId, KeyFaceStyle>>,
    overrides: Option<&BTreeMap<ButtonId, Action>>,
) -> Option<&'a KeyFaceStyle> {
    // A live key runs its activation and shows its value in every profile.
    if device.live_keys.contains_key(&slot) {
        return device.key_faces.get(&slot);
    }
    if let Some(face) = faces.and_then(|faces| faces.get(&slot)) {
        return Some(face);
    }
    if overrides.is_some_and(|overrides| overrides.contains_key(&slot)) {
        return None;
    }
    device.key_faces.get(&slot)
}
