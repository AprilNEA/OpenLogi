//! The macro library: saved macros, the bindings that play them, and the
//! edits the Macros window makes.

use std::collections::BTreeMap;

use openlogi_core::binding::KeyMacro;
use openlogi_core::config::{MacroLibraryError, MacroUse};

use super::{AppState, StateEvent, StateEvents};

/// One place a saved macro is bound, with the device named as the app shows
/// it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MacroUseRow {
    /// The device's name, or `None` for the device-independent keyboard map.
    pub device: Option<String>,
    pub usage: MacroUse,
}

impl AppState {
    /// The macro library, by name.
    pub(crate) fn saved_macros(&self) -> &BTreeMap<String, KeyMacro> {
        self.config.saved_macros()
    }

    /// The names of the saved macros, in the order pickers list them.
    pub(crate) fn saved_macro_names(&self) -> Vec<String> {
        self.saved_macros().keys().cloned().collect()
    }

    /// Every place the macro saved as `name` is bound.
    pub(crate) fn macro_uses(&self, name: &str) -> Vec<MacroUseRow> {
        self.config
            .macro_uses(name)
            .into_iter()
            .map(|usage| MacroUseRow {
                device: usage.device.as_deref().map(|key| self.device_name(key)),
                usage,
            })
            .collect()
    }

    /// The name the app shows for the device stored under `key`.
    fn device_name(&self, key: &str) -> String {
        let device = self.config.devices.get(key);
        device
            .and_then(|device| device.custom_name.clone())
            .or_else(|| {
                device
                    .and_then(|device| device.identity.as_ref())
                    .map(|identity| identity.display_name.clone())
            })
            .unwrap_or_else(|| key.to_string())
    }

    /// Save `key_macro` to the library as `name`, replacing — and, when the
    /// name differs, renaming — the macro saved as `previous`.
    ///
    /// # Errors
    ///
    /// The library refused the name; nothing changed.
    pub(crate) fn commit_macro_save(
        &mut self,
        previous: Option<&str>,
        name: &str,
        key_macro: KeyMacro,
    ) -> Result<StateEvents, MacroLibraryError> {
        self.config
            .edit(|config| config.save_macro(previous, name, key_macro))?;
        Ok(self.macro_library_changed("macro library"))
    }

    /// Add `macros` to the library in one save, each under its name or the
    /// next free variant of it (see [`Config::add_macro`]). Returns the
    /// names they were saved under; a macro whose name the library refuses
    /// is left out.
    ///
    /// [`Config::add_macro`]: openlogi_core::config::Config::add_macro
    pub(crate) fn commit_macros_import(
        &mut self,
        macros: Vec<(String, KeyMacro)>,
    ) -> (StateEvents, Vec<String>) {
        let added: Vec<String> = self.config.edit(|config| {
            macros
                .into_iter()
                .filter_map(|(name, key_macro)| config.add_macro(&name, key_macro).ok())
                .collect()
        });
        if added.is_empty() {
            return (StateEvents::none(), added);
        }
        (self.macro_library_changed("macro import"), added)
    }

    /// Delete the macro saved as `name` and unbind everything that played it.
    pub(crate) fn commit_macro_delete(&mut self, name: &str) -> StateEvents {
        if self.config.edit(|config| config.remove_macro(name)) {
            self.macro_library_changed("macro removal")
        } else {
            StateEvents::none()
        }
    }

    /// Persist a library edit. A rename or a deletion rewrites bindings, so
    /// the binding projections are rebuilt and the device on screen repaints.
    fn macro_library_changed(&mut self, what: &str) -> StateEvents {
        self.persist_and_reload(what);
        self.restore_binding_projections();
        self.for_current_device(StateEvent::BindingsChanged)
    }
}
