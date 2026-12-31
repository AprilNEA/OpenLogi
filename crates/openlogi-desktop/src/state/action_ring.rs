use openlogi_core::binding::{
    ActionRingConfig, ActionRingLayout, ActionRingSize, ActionRingSlot, RingAction, RingIcon,
};

use super::events::StateEvents;
use super::{AppState, DeviceKey, DeviceRecord, StateEvent};

/// The layout an Actions Ring edit lands in: one device's default layout, or
/// one of its application profiles.
///
/// Edits made straight from a click resolve it at the moment they apply. An
/// edit that finishes later — an icon import waits on a file dialog and a
/// copy — captures it when it starts, so switching device or profile in the
/// meantime cannot send the result into a layout the user never picked it for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionRingEditTarget {
    device_key: String,
    app: Option<String>,
}

impl AppState {
    /// The layout the Actions Ring editor is showing, or `None` when no
    /// device with a persistent config key is selected.
    #[must_use]
    pub fn action_ring_edit_target(&self) -> Option<ActionRingEditTarget> {
        let device_key = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)?
            .to_string();
        Some(ActionRingEditTarget {
            device_key,
            app: self.editing_action_ring_app().map(str::to_string),
        })
    }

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

    /// This window-local choice is not persisted.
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

    /// A key with no saved layout shows the default, which its first edit copies —
    /// never another key's layout that an alias or `exe:` key would apply to the
    /// same application.
    #[must_use]
    pub fn current_action_ring_layout(&self) -> ActionRingLayout {
        self.current_action_ring()
            .profile_layout(self.editing_action_ring_app())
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

    /// `None` restores the action-derived icon.
    pub fn commit_action_ring_icon(
        &mut self,
        slot: ActionRingSlot,
        icon: Option<RingIcon>,
    ) -> StateEvents {
        self.edit_action_ring_layout("Actions Ring icon", |layout| {
            layout.set_icon(slot, icon);
        })
    }

    /// [`Self::commit_action_ring_icon`] into `target`, whichever layout the
    /// editor shows by now.
    pub fn commit_action_ring_icon_to(
        &mut self,
        target: &ActionRingEditTarget,
        slot: ActionRingSlot,
        icon: Option<RingIcon>,
    ) -> StateEvents {
        self.edit_action_ring_layout_at(target.clone(), "Actions Ring icon", |layout| {
            layout.set_icon(slot, icon);
        })
    }

    fn edit_action_ring_layout(
        &mut self,
        what: &str,
        edit: impl FnOnce(&mut ActionRingLayout),
    ) -> StateEvents {
        match self.action_ring_edit_target() {
            Some(target) => self.edit_action_ring_layout_at(target, what, edit),
            None => self.for_current_device(StateEvent::BindingsChanged),
        }
    }

    fn edit_action_ring_layout_at(
        &mut self,
        target: ActionRingEditTarget,
        what: &str,
        edit: impl FnOnce(&mut ActionRingLayout),
    ) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        let ActionRingEditTarget { device_key, app } = target;
        self.config.edit(|config| {
            let ring = &mut config.devices.entry(device_key).or_default().action_ring;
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

    /// Restores live default inheritance while keeping the application's editor
    /// open.
    pub fn reset_action_ring_profile(&mut self, key: &DeviceKey, app: &str) -> StateEvents {
        self.clear_action_ring_profile(key.as_str(), app);
        StateEvent::BindingsChanged(key.clone()).into()
    }

    /// Failed saves preserve the open editor.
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
