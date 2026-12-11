//! The macro library: `[macros]`, and the bindings that name its entries.
//!
//! A saved macro is stored once, under its name; a binding plays it through
//! [`Action::SavedMacro`], which holds only that name. Renaming or deleting a
//! saved macro therefore has to visit every place the config stores an
//! action, which is what this module knows.

use std::collections::BTreeMap;

use super::{Config, KeyTrigger};
use crate::binding::{
    Action, ActionRingLayout, ActionRingSlot, Binding, ButtonId, KeyMacro, RingAction,
};

/// Longest name a saved macro may have, in characters.
pub const MACRO_NAME_MAX: usize = 60;

/// Why a change to the macro library was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MacroLibraryError {
    /// The name is empty once surrounding spaces are dropped.
    #[error("a saved macro needs a name")]
    EmptyName,
    /// The name is longer than [`MACRO_NAME_MAX`] characters.
    #[error("a saved macro's name can be at most {MACRO_NAME_MAX} characters")]
    NameTooLong,
    /// Another saved macro already has the name.
    #[error("another saved macro is already named {0:?}")]
    NameTaken(String),
    /// No saved macro has the name.
    #[error("no saved macro is named {0:?}")]
    Missing(String),
}

/// The control a [`MacroUse`] is bound to.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MacroUseControl {
    /// A button, wheel direction or key of the device, in any arm of its
    /// binding.
    Button(ButtonId),
    /// A button while G-Shift is held.
    GShift(ButtonId),
    /// A slot of the device's Actions Ring.
    RingSlot(ActionRingSlot),
    /// A key in the device-independent `[keyboard]` map.
    Key(KeyTrigger),
}

/// One place a saved macro is bound.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MacroUse {
    /// The device's config key; `None` for the `[keyboard]` map.
    pub device: Option<String>,
    /// The application whose profile holds the binding; `None` for the
    /// device's own bindings.
    pub app: Option<String>,
    /// The control within that device and profile.
    pub control: MacroUseControl,
}

fn names(action: &Action, name: &str) -> bool {
    matches!(action, Action::SavedMacro(saved) if saved == name)
}

fn saved(name: &str) -> Action {
    Action::SavedMacro(name.to_string())
}

/// Point every action in `map` that names `from` at `to`, or drop its entry
/// when there is no `to`.
fn rewrite_map<K: Ord>(map: &mut BTreeMap<K, Action>, from: &str, to: Option<&str>) {
    match to {
        Some(to) => {
            for action in map.values_mut().filter(|action| names(action, from)) {
                *action = saved(to);
            }
        }
        None => map.retain(|_, action| !names(action, from)),
    }
}

/// [`rewrite_map`] for a ring layout, keeping a renamed slot's icon and label.
fn rewrite_ring(layout: &mut ActionRingLayout, from: &str, to: Option<&str>) {
    let slots: Vec<ActionRingSlot> = layout
        .slots
        .iter()
        .filter(|(_, entry)| names(entry.action(), from))
        .map(|(slot, _)| *slot)
        .collect();
    for slot in slots {
        // A saved macro is always a valid ring action, so `ok()` only ever
        // yields `None` for a deletion.
        let action = to.and_then(|to| RingAction::new(saved(to)).ok());
        layout.set_action(slot, action);
    }
}

impl Config {
    /// The macro library, by name.
    #[must_use]
    pub fn saved_macros(&self) -> &BTreeMap<String, KeyMacro> {
        &self.macros
    }

    /// The name a saved macro would be stored under: `name` without its
    /// surrounding spaces.
    ///
    /// # Errors
    ///
    /// [`MacroLibraryError::EmptyName`] or [`MacroLibraryError::NameTooLong`].
    pub fn macro_name(name: &str) -> Result<&str, MacroLibraryError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(MacroLibraryError::EmptyName);
        }
        if name.chars().count() > MACRO_NAME_MAX {
            return Err(MacroLibraryError::NameTooLong);
        }
        Ok(name)
    }

    /// Save `key_macro` as `name`.
    ///
    /// With `previous`, the macro saved under that name is replaced: its text
    /// changes, and when `name` differs every binding that named `previous`
    /// now names `name`. Without it, a new macro is added.
    ///
    /// # Errors
    ///
    /// The name is unusable, already belongs to another macro, or `previous`
    /// is not in the library. The config is unchanged on error.
    pub fn save_macro(
        &mut self,
        previous: Option<&str>,
        name: &str,
        key_macro: KeyMacro,
    ) -> Result<(), MacroLibraryError> {
        let name = Self::macro_name(name)?;
        if previous != Some(name) && self.macros.contains_key(name) {
            return Err(MacroLibraryError::NameTaken(name.to_string()));
        }
        if let Some(previous) = previous {
            if self.macros.remove(previous).is_none() {
                return Err(MacroLibraryError::Missing(previous.to_string()));
            }
            if previous != name {
                self.rewrite_saved_macro(previous, Some(name));
            }
        }
        self.macros.insert(name.to_string(), key_macro);
        Ok(())
    }

    /// Add `key_macro` to the library under `name`, or under `name (2)`,
    /// `name (3)`, … when that name is taken: an import never replaces a macro
    /// the library already holds. Returns the name it was saved under.
    ///
    /// # Errors
    ///
    /// The name is empty or too long. The config is unchanged on error.
    pub fn add_macro(
        &mut self,
        name: &str,
        key_macro: KeyMacro,
    ) -> Result<String, MacroLibraryError> {
        let name = Self::macro_name(name)?;
        let mut free = name.to_string();
        let mut copy = 2usize;
        while self.macros.contains_key(&free) {
            free = format!("{name} ({copy})");
            copy += 1;
        }
        Self::macro_name(&free)?;
        self.macros.insert(free.clone(), key_macro);
        Ok(free)
    }

    /// Delete the macro saved as `name` and unbind everything that played it.
    ///
    /// A button, key, G-Shift or per-application binding that was the macro
    /// goes back to its default; an Actions Ring slot is emptied; one arm of
    /// a gesture, long-press or wheel-hold binding becomes
    /// [`Action::None`], leaving the binding's other arms alone.
    ///
    /// Returns whether a macro was deleted.
    pub fn remove_macro(&mut self, name: &str) -> bool {
        if self.macros.remove(name).is_none() {
            return false;
        }
        self.rewrite_saved_macro(name, None);
        true
    }

    /// Every place the macro saved as `name` is bound, each listed once.
    #[must_use]
    pub fn macro_uses(&self, name: &str) -> Vec<MacroUse> {
        let mut uses = Vec::new();
        for (key, device) in &self.devices {
            let mut add = |app: Option<&String>, control: MacroUseControl| {
                uses.push(MacroUse {
                    device: Some(key.clone()),
                    app: app.cloned(),
                    control,
                });
            };
            for (button, binding) in &device.bindings {
                if binding.actions().any(|action| names(action, name)) {
                    add(None, MacroUseControl::Button(*button));
                }
            }
            for (button, arms) in &device.disabled_gestures {
                if arms.values().any(|action| names(action, name)) {
                    add(None, MacroUseControl::Button(*button));
                }
            }
            for (app, bindings) in &device.per_app_bindings {
                for (button, action) in bindings {
                    if names(action, name) {
                        add(Some(app), MacroUseControl::Button(*button));
                    }
                }
            }
            for (button, action) in &device.gshift_bindings {
                if names(action, name) {
                    add(None, MacroUseControl::GShift(*button));
                }
            }
            let ring = &device.action_ring;
            let layouts = std::iter::once((None, &ring.default))
                .chain(ring.per_app.iter().map(|(app, layout)| (Some(app), layout)));
            for (app, layout) in layouts {
                for (slot, entry) in &layout.slots {
                    if names(entry.action(), name) {
                        add(app, MacroUseControl::RingSlot(*slot));
                    }
                }
            }
        }
        for (trigger, action) in &self.keyboard.bindings {
            if names(action, name) {
                uses.push(MacroUse {
                    device: None,
                    app: None,
                    control: MacroUseControl::Key(trigger.clone()),
                });
            }
        }
        uses.sort();
        uses.dedup();
        uses
    }

    /// Point every binding that names the saved macro `from` at `to`, or
    /// unbind it when there is no `to` (see [`Self::remove_macro`]).
    fn rewrite_saved_macro(&mut self, from: &str, to: Option<&str>) {
        let replacement = to.map_or(Action::None, saved);
        for device in self.devices.values_mut() {
            device.bindings.retain(|_, binding| {
                let whole = matches!(binding, Binding::Single(action) if names(action, from));
                if whole && to.is_none() {
                    return false;
                }
                for action in binding.actions_mut() {
                    if names(action, from) {
                        *action = replacement.clone();
                    }
                }
                true
            });
            for arms in device.disabled_gestures.values_mut() {
                for action in arms.values_mut().filter(|action| names(action, from)) {
                    *action = replacement.clone();
                }
            }
            for bindings in device.per_app_bindings.values_mut() {
                rewrite_map(bindings, from, to);
            }
            device
                .per_app_bindings
                .retain(|_, bindings| !bindings.is_empty());
            rewrite_map(&mut device.gshift_bindings, from, to);
            rewrite_ring(&mut device.action_ring.default, from, to);
            for layout in device.action_ring.per_app.values_mut() {
                rewrite_ring(layout, from, to);
            }
        }
        rewrite_map(&mut self.keyboard.bindings, from, to);
    }
}
