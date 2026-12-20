//! Portable keypad profile commands.

#[cfg(test)]
use std::collections::BTreeMap;
use std::path::PathBuf;

use openlogi_core::binding::{ButtonId, KeypadPage};
#[cfg(test)]
use openlogi_core::config::StoredKeypadProfile;
use openlogi_core::config::{Config, KeypadProfileMetadata};
use openlogi_core::hid::KeypadDescriptor;
use openlogi_core::keypad_package::KeypadPackage;

use super::{AppState, DeviceKey, StateEvent, StateEvents};
#[cfg(test)]
use crate::state::devices::DeviceRecord;

/// Immutable export inputs that can move to a background executor.
pub(crate) struct KeypadExportSnapshot {
    config: Config,
    keypad: &'static KeypadDescriptor,
    config_dir: PathBuf,
}

impl KeypadExportSnapshot {
    pub(crate) fn export_active(
        &self,
        key: &DeviceKey,
        app: Option<&str>,
        metadata: KeypadProfileMetadata,
    ) -> Result<KeypadPackage, String> {
        self.config
            .export_active_keypad_package(
                key.as_str(),
                self.keypad,
                app,
                metadata,
                &self.config_dir,
            )
            .map_err(|error| error.to_string())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct KeypadImportReview {
    pub bindings: Vec<(ButtonId, String)>,
    pub pruned_pages: Vec<KeypadPage>,
}

impl AppState {
    /// Inactive profiles for the selected keypad, keyed by stable library ID.
    #[cfg(test)]
    #[must_use]
    pub fn keypad_profile_library(&self) -> Option<&BTreeMap<String, StoredKeypadProfile>> {
        let key = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)?;
        self.config
            .devices
            .get(key)
            .map(|device| &device.keypad_profiles)
    }

    /// Exact actions and live pages an import confirmation must show before activation.
    pub fn keypad_import_review(
        &self,
        key: &DeviceKey,
        package: &KeypadPackage,
    ) -> Result<KeypadImportReview, String> {
        self.require_current_keypad(key)?;
        let profile = &package.manifest().profile;
        let bindings = profile
            .bindings
            .iter()
            .map(|(button, action)| (*button, format!("{} = {action:?}", button.config_name())))
            .collect();
        let pruned_pages = self
            .current_keypad_pages()
            .through()
            .filter(|page| *page > profile.pages && self.current_keypad_page_binds(*page))
            .collect();
        Ok(KeypadImportReview {
            bindings,
            pruned_pages,
        })
    }

    /// Import a package, activate it, and remove the temporary library copy in
    /// one persisted transaction. A failed validation leaves the live config
    /// untouched; a failed save restores the last persisted revision.
    pub fn import_and_activate_keypad_profile(
        &mut self,
        key: &DeviceKey,
        package: &KeypadPackage,
    ) -> (StateEvents, Result<(), String>) {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        let result = (|| {
            self.require_current_keypad(key)?;
            let keypad = self
                .current_keypad()
                .ok_or_else(|| "Not a keypad".to_string())?;
            let config_dir =
                openlogi_core::paths::config_dir().map_err(|error| error.to_string())?;
            let mut outcome: Option<Result<Option<String>, String>> = None;
            self.config.edit(|config| {
                let mut candidate = config.clone();
                outcome = Some((|| {
                    let id = candidate
                        .import_keypad_package(key.as_str(), keypad, package, &config_dir)
                        .map_err(|error| error.to_string())?;
                    let app = candidate
                        .devices
                        .get(key.as_str())
                        .and_then(|device| device.keypad_profiles.get(&id))
                        .and_then(|profile| profile.app.clone());
                    candidate
                        .activate_keypad_profile(key.as_str(), keypad, &id)
                        .map_err(|error| error.to_string())?;
                    candidate
                        .remove_keypad_profile(key.as_str(), &id)
                        .map_err(|error| error.to_string())?;
                    Ok(app)
                })());
                if outcome.as_ref().is_some_and(Result::is_ok) {
                    *config = candidate;
                }
            });
            let Some(outcome) = outcome else {
                return Err("The profile import did not run".to_string());
            };
            let app = outcome?;
            if !self.persist_and_reload("keypad profile import") {
                return Err(self.profile_save_error());
            }
            self.refresh_binding_projections();
            Ok(self.set_editing_app(app))
        })();
        match result {
            Ok(selection) => (events.and(selection), Ok(())),
            Err(error) => (StateEvents::default(), Err(error)),
        }
    }

    /// Clone the immutable inputs needed to construct a package off the UI thread.
    pub(crate) fn keypad_export_snapshot(
        &self,
        key: &DeviceKey,
    ) -> Result<KeypadExportSnapshot, String> {
        self.require_current_keypad(key)?;
        let keypad = self
            .current_keypad()
            .ok_or_else(|| "Not a keypad".to_string())?;
        let config_dir = openlogi_core::paths::config_dir().map_err(|error| error.to_string())?;
        Ok(KeypadExportSnapshot {
            config: Config::clone(&self.config),
            keypad,
            config_dir,
        })
    }

    pub(crate) fn require_current_keypad(&self, key: &DeviceKey) -> Result<(), String> {
        if self.is_current_device(key) && self.current_keypad().is_some() {
            Ok(())
        } else {
            Err("The selected keypad changed before the operation completed".to_string())
        }
    }

    fn profile_save_error(&self) -> String {
        self.config_issue()
            .unwrap_or("The profile could not be saved")
            .to_string()
    }
}
