//! The macro library: saved macros, the bindings that play them, and the
//! edits the Macros window makes.

use std::collections::BTreeMap;

use openlogi_core::binding::KeyMacro;
use openlogi_core::config::{MacroLibraryError, MacroUse};

use super::{AppState, StateEvent, StateEvents};

/// Why an edit to the macro library did not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MacroCommitError {
    /// The library refused the name.
    Refused(MacroLibraryError),
    /// The config could not be written.
    NotWritten,
}

/// What [`AppState::commit_macros_import`] did with each macro.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MacroImport {
    /// The names the imported macros were saved under.
    pub added: Vec<String>,
    /// Each macro the library refused: its position in the request, and why.
    pub refused: Vec<(usize, MacroLibraryError)>,
}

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
    /// The outcome is an error when the library refused the name or the
    /// config could not be written; the library is then as it was.
    pub(crate) fn commit_macro_save(
        &mut self,
        previous: Option<&str>,
        name: &str,
        key_macro: KeyMacro,
    ) -> (StateEvents, Result<(), MacroCommitError>) {
        let saved = self
            .config
            .edit(|config| config.save_macro(previous, name, key_macro));
        match saved {
            Ok(()) => self.macro_library_changed("macro library"),
            Err(error) => (StateEvents::none(), Err(MacroCommitError::Refused(error))),
        }
    }

    /// Add `macros` to the library in one save, each under its name or the
    /// next free variant of it (see [`Config::add_macro`]).
    ///
    /// The outcome lists the names the macros were saved under and, by its
    /// position in `macros`, each one the library refused. It is an error
    /// when the config could not be written, and nothing was added.
    ///
    /// [`Config::add_macro`]: openlogi_core::config::Config::add_macro
    pub(crate) fn commit_macros_import(
        &mut self,
        macros: Vec<(String, KeyMacro)>,
    ) -> (StateEvents, Result<MacroImport, MacroCommitError>) {
        let import = self.config.edit(|config| {
            let mut import = MacroImport::default();
            for (index, (name, key_macro)) in macros.into_iter().enumerate() {
                match config.add_macro(&name, key_macro) {
                    Ok(name) => import.added.push(name),
                    Err(error) => import.refused.push((index, error)),
                }
            }
            import
        });
        if import.added.is_empty() {
            return (StateEvents::none(), Ok(import));
        }
        let (events, written) = self.macro_library_changed("macro import");
        (events, written.map(|()| import))
    }

    /// Delete the macro saved as `name` and unbind everything that played it.
    /// Deleting a name the library does not hold changes nothing and is not
    /// an error.
    pub(crate) fn commit_macro_delete(
        &mut self,
        name: &str,
    ) -> (StateEvents, Result<(), MacroCommitError>) {
        if self.config.edit(|config| config.remove_macro(name)) {
            self.macro_library_changed("macro removal")
        } else {
            (StateEvents::none(), Ok(()))
        }
    }

    /// Persist a library edit. A rename or a deletion rewrites bindings, so
    /// the binding projections are rebuilt and the device on screen repaints.
    /// A write that fails has already put the previous config back; the root
    /// view shows the persistence error.
    fn macro_library_changed(&mut self, what: &str) -> (StateEvents, Result<(), MacroCommitError>) {
        let written = self.persist_and_reload(what);
        self.restore_binding_projections();
        let events = self.for_current_device(StateEvent::BindingsChanged);
        if written {
            (events, Ok(()))
        } else {
            (
                events.and(StateEvent::SettingsChanged),
                Err(MacroCommitError::NotWritten),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use openlogi_core::config::Config;

    use super::*;
    use crate::services::assets::AssetResolver;
    use crate::state::{ConfigPersistence, Sources};

    fn key_macro(text: &str) -> KeyMacro {
        text.parse().expect("valid macro")
    }

    fn state(config: Config, persistence: Option<ConfigPersistence>) -> AppState {
        let resolver = AssetResolver::new();
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let sources = Sources::in_memory(config, &resolver, commands);
        AppState::new(match persistence {
            Some(persistence) => Sources {
                persistence,
                ..sources
            },
            None => sources,
        })
    }

    #[test]
    fn a_refused_write_is_reported_and_leaves_the_library_as_it_was() {
        let mut config = Config::ephemeral();
        config
            .save_macro(None, "Greet", key_macro("tap H"))
            .expect("saved");
        let mut state = state(
            config,
            Some(ConfigPersistence::ReadOnly("read-only".into())),
        );

        let (_, saved) = state.commit_macro_save(Some("Greet"), "Hello", key_macro("tap I"));
        assert_eq!(saved, Err(MacroCommitError::NotWritten));
        let (_, deleted) = state.commit_macro_delete("Greet");
        assert_eq!(deleted, Err(MacroCommitError::NotWritten));
        let (_, imported) = state.commit_macros_import(vec![("New".into(), key_macro("tap N"))]);
        assert_eq!(imported, Err(MacroCommitError::NotWritten));

        assert_eq!(state.saved_macro_names(), ["Greet"]);
        assert_eq!(state.saved_macros()["Greet"].source(), "tap H");
        assert_eq!(state.config_issue(), Some("read-only"));
    }

    #[test]
    fn a_refused_name_is_reported_without_a_write() {
        let mut state = state(Config::ephemeral(), None);
        let (events, saved) = state.commit_macro_save(None, "  ", key_macro("tap A"));
        assert!(events.is_empty());
        assert_eq!(
            saved,
            Err(MacroCommitError::Refused(MacroLibraryError::EmptyName))
        );
    }

    /// A name already at the length limit has no room for the `(2)` an
    /// import would add: that macro is reported, and the others still land.
    #[test]
    fn import_name_collision_at_limit() {
        let long = "n".repeat(openlogi_core::config::MACRO_NAME_MAX);
        let mut config = Config::ephemeral();
        config
            .save_macro(None, &long, key_macro("tap N"))
            .expect("saved");
        let mut state = state(config, None);

        let (_, imported) = state.commit_macros_import(vec![
            ("Fits".into(), key_macro("tap F")),
            (long.clone(), key_macro("tap X")),
        ]);
        let imported = imported.expect("written");
        assert_eq!(imported.added, ["Fits"]);
        assert_eq!(imported.refused, [(1, MacroLibraryError::NameTooLong)]);
        assert_eq!(state.saved_macros()[&long].source(), "tap N");
    }
}
