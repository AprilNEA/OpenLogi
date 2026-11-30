//! Actions Ring settings and editor scope for the selected device.

use openlogi_core::binding::{
    ActionRingConfig, ActionRingDrop, ActionRingIcon, ActionRingLayout, ActionRingSize,
    ActionRingSlot, RingAction,
};

use super::events::StateEvents;
use super::{AppState, DeviceKey, DeviceRecord, StateEvent};

/// The open Actions Ring layout as a drag found it when it lifted a slot:
/// the device, the application layout open in the editor, and its slots.
/// Only [`AppState::action_ring_source`] builds one, and a drop lands only
/// while [`AppState::action_ring_source_holds`] says it still describes the
/// open layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActionRingSource {
    device: DeviceKey,
    app: Option<String>,
    layout: ActionRingLayout,
}

impl AppState {
    /// Actions Ring settings for the active device, including its implicit
    /// default layout when nothing has been persisted yet.
    #[must_use]
    pub fn current_action_ring(&self) -> ActionRingConfig {
        self.current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map_or_else(Default::default, |key| self.config.action_ring(key))
    }

    /// Application profile open in the Actions Ring editor, or `None` for the
    /// default layout.
    #[must_use]
    pub fn editing_action_ring_app(&self) -> Option<&str> {
        let key = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)?;
        self.action_ring_editing_apps.get(key).map(String::as_str)
    }

    /// Open an application-specific Actions Ring layout, or the default
    /// layout with `None`. This window-local choice is not persisted.
    pub fn set_editing_action_ring_app(&mut self, app: Option<String>) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map(str::to_string)
        else {
            return events;
        };
        if let Some(app) = app {
            self.action_ring_editing_apps.insert(key, app);
        } else {
            self.action_ring_editing_apps.remove(&key);
        }
        events
    }

    /// Complete layout shown by the Actions Ring editor: the layout saved under
    /// the profile key it edits. A key with no saved layout shows the default,
    /// which its first edit copies — never another key's layout that an alias
    /// or `exe:` key would apply to the same application.
    #[must_use]
    pub fn current_action_ring_layout(&self) -> ActionRingLayout {
        self.current_action_ring()
            .profile_layout(self.editing_action_ring_app())
    }

    /// The open layout's identity, captured when a drag lifts a slot.
    #[must_use]
    pub(crate) fn action_ring_source(&self) -> Option<ActionRingSource> {
        let device = self.current_record()?.device_key();
        Some(ActionRingSource {
            device,
            app: self.editing_action_ring_app().map(str::to_string),
            layout: self.current_action_ring_layout(),
        })
    }

    /// Whether `source` still describes the open layout. False once the
    /// device or application changes, or once the slots were saved
    /// elsewhere mid-drag.
    #[must_use]
    pub(crate) fn action_ring_source_holds(&self, source: &ActionRingSource) -> bool {
        self.action_ring_source().as_ref() == Some(source)
    }

    /// Replace or clear one slot in the open Actions Ring layout.
    pub fn commit_action_ring_slot(
        &mut self,
        slot: ActionRingSlot,
        action: Option<RingAction>,
    ) -> StateEvents {
        self.edit_action_ring_layout("Actions Ring slot", |layout| {
            layout.set_action(slot, action);
        })
    }

    /// Set or restore the action-derived icon for one slot in the open layout.
    pub fn commit_action_ring_icon(
        &mut self,
        slot: ActionRingSlot,
        icon: Option<ActionRingIcon>,
    ) -> StateEvents {
        self.edit_action_ring_layout("Actions Ring icon", |layout| {
            layout.set_icon(slot, icon);
        })
    }

    /// Rearrange the open layout as a drag-and-drop in the editor does: onto
    /// another slot to swap with it, or into a gap to shift the slots between.
    /// A drop that changes nothing saves nothing, so it cannot create an
    /// application's layout either. A drop whose `source` no longer holds is
    /// cancelled, so it cannot move an entry another writer put in its slot.
    pub(crate) fn commit_action_ring_move(
        &mut self,
        source: &ActionRingSource,
        from: ActionRingSlot,
        target: ActionRingDrop,
    ) -> StateEvents {
        if !self.action_ring_source_holds(source) {
            return StateEvents::none();
        }
        let Some(moved) = source.layout.moved(from, target) else {
            return StateEvents::none();
        };
        self.edit_action_ring_layout("Actions Ring arrangement", |layout| *layout = moved)
    }

    fn edit_action_ring_layout(
        &mut self,
        what: &str,
        edit: impl FnOnce(&mut ActionRingLayout),
    ) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map(str::to_string)
        else {
            return events;
        };
        let app = self.editing_action_ring_app().map(str::to_string);
        self.config.edit(|config| {
            let ring = &mut config.devices.entry(key).or_default().action_ring;
            let layout = match app {
                Some(app) => {
                    let inherited = ring.default.clone();
                    ring.per_app.entry(app).or_insert(inherited)
                }
                None => &mut ring.default,
            };
            edit(layout);
        });
        self.persist_and_reload(what);
        events
    }

    /// Restore live default inheritance while keeping the application's editor open.
    pub fn reset_action_ring_profile(&mut self, key: &DeviceKey, app: &str) -> StateEvents {
        self.clear_action_ring_profile(key.as_str(), app);
        StateEvent::BindingsChanged(key.clone()).into()
    }

    /// Remove the named ring profile without touching button bindings or a
    /// different editor selection. Failed saves preserve the open editor.
    pub fn remove_action_ring_profile(&mut self, key: &DeviceKey, app: &str) -> StateEvents {
        if self.clear_action_ring_profile(key.as_str(), app)
            && self
                .action_ring_editing_apps
                .get(key.as_str())
                .is_some_and(|selected| selected == app)
        {
            self.action_ring_editing_apps.remove(key.as_str());
        }
        StateEvent::BindingsChanged(key.clone()).into()
    }

    fn clear_action_ring_profile(&mut self, key: &str, app: &str) -> bool {
        if !self
            .config
            .devices
            .get(key)
            .is_some_and(|device| device.action_ring.per_app.contains_key(app))
        {
            return true;
        }
        self.config.edit(|config| {
            if let Some(device) = config.devices.get_mut(key) {
                device.action_ring.per_app.remove(app);
            }
        });
        self.persist_and_reload("Actions Ring application profile")
    }

    /// Enable or disable the active device's Actions Ring.
    pub fn commit_action_ring_enabled(&mut self, enabled: bool) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map(str::to_string)
        else {
            return events;
        };
        self.config
            .edit(|config| config.set_action_ring_enabled(&key, enabled));
        self.persist_and_reload("Actions Ring enabled state");
        events
    }

    /// Enable or disable hover and activation haptics for the active ring.
    pub fn commit_action_ring_haptics(&mut self, enabled: bool) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map(str::to_string)
        else {
            return events;
        };
        self.config
            .edit(|config| config.set_action_ring_haptics(&key, enabled));
        self.persist_and_reload("Actions Ring haptics");
        events
    }

    /// Set how large the active device's ring is drawn.
    pub fn commit_action_ring_size(&mut self, size: ActionRingSize) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map(str::to_string)
        else {
            return events;
        };
        self.config
            .edit(|config| config.set_action_ring_size(&key, size));
        self.persist_and_reload("Actions Ring size");
        events
    }
}
