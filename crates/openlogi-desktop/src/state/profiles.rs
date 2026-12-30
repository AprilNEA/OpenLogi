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
use std::sync::Arc;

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

pub(crate) struct KeypadImportSnapshot {
    config: Config,
    keypad: &'static KeypadDescriptor,
    config_dir: PathBuf,
    key: DeviceKey,
    package: Arc<KeypadPackage>,
}

pub(crate) struct KeypadImportOutcome {
    config: Config,
    app: Option<String>,
}

impl KeypadImportSnapshot {
    /// Materialize test packages under an isolated asset root.
    #[cfg(test)]
    pub(crate) fn prepare_in(
        mut self,
        config_dir: &std::path::Path,
    ) -> Result<KeypadImportOutcome, String> {
        config_dir.clone_into(&mut self.config_dir);
        self.prepare()
    }

    pub(crate) fn prepare(mut self) -> Result<KeypadImportOutcome, String> {
        let id = self
            .config
            .import_keypad_package(
                self.key.as_str(),
                self.keypad,
                &self.package,
                &self.config_dir,
            )
            .map_err(|error| error.to_string())?;
        let app = self
            .config
            .devices
            .get(self.key.as_str())
            .and_then(|device| device.keypad_profiles.get(&id))
            .and_then(|profile| profile.app.clone());
        self.config
            .activate_keypad_profile(self.key.as_str(), self.keypad, &id)
            .map_err(|error| error.to_string())?;
        self.config
            .remove_keypad_profile(self.key.as_str(), &id)
            .map_err(|error| error.to_string())?;
        Ok(KeypadImportOutcome {
            config: self.config,
            app,
        })
    }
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

    /// Clone the immutable inputs needed to prepare an import off the UI thread.
    pub(crate) fn keypad_import_snapshot(
        &self,
        key: &DeviceKey,
        package: &Arc<KeypadPackage>,
    ) -> Result<KeypadImportSnapshot, String> {
        self.require_current_keypad(key)?;
        let keypad = self
            .current_keypad()
            .ok_or_else(|| "Not a keypad".to_string())?;
        let config_dir = openlogi_core::paths::config_dir().map_err(|error| error.to_string())?;
        Ok(KeypadImportSnapshot {
            config: Config::clone(&self.config),
            keypad,
            config_dir,
            key: key.clone(),
            package: Arc::clone(package),
        })
    }

    /// Import a package, activate it, and remove the temporary library copy in
    /// one persisted transaction. A failed validation leaves the live config
    /// untouched; a failed save restores the last persisted revision.
    #[cfg(test)]
    pub fn import_and_activate_keypad_profile(
        &mut self,
        key: &DeviceKey,
        package: &KeypadPackage,
    ) -> (StateEvents, Result<(), String>) {
        let outcome = (|| {
            let snapshot = self.keypad_import_snapshot(key, &Arc::new(package.clone()))?;
            snapshot.prepare()
        })();
        match outcome {
            Ok(outcome) => self.commit_keypad_import(outcome),
            Err(error) => (StateEvents::default(), Err(error)),
        }
    }

    /// Apply a prepared import if its captured scope is still current.
    pub(crate) fn commit_keypad_import(
        &mut self,
        outcome: KeypadImportOutcome,
    ) -> (StateEvents, Result<(), String>) {
        let KeypadImportOutcome { config, app } = outcome;
        let events = self.for_current_device(StateEvent::BindingsChanged);
        self.config.edit(|current| *current = config);
        if !self.persist_and_reload("keypad profile import") {
            return (StateEvents::default(), Err(self.profile_save_error()));
        }
        self.refresh_binding_projections();
        (events.and(self.set_editing_app(app)), Ok(()))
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
