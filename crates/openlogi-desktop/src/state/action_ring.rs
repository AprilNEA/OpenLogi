//! Actions Ring settings and editor scope for the selected device.

use openlogi_core::binding::{
    ActionRingConfig, ActionRingIcon, ActionRingItem, ActionRingLayout, ActionRingPath,
    ActionRingSize, NamedActionRing, RingAction, ShortcutLabel,
};

use super::events::StateEvents;
use super::{AppState, DeviceKey, DeviceRecord, StateEvent};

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

    /// The device and application profile the Actions Ring editor edits, as
    /// `(device config key, application)`: a draft typed in the editor
    /// belongs to this owner and must not carry over to another.
    #[must_use]
    pub fn action_ring_editor_owner(&self) -> (Option<String>, Option<String>) {
        (
            self.current_record()
                .and_then(DeviceRecord::persistent_config_key)
                .map(str::to_owned),
            self.editing_action_ring_app().map(str::to_owned),
        )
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

    /// Complete layout of `ring` (the main ring for `None`) shown by the
    /// Actions Ring editor: the layout saved under the profile key it edits.
    /// A key with no saved layout shows the default, which its first edit
    /// copies — never another key's layout that an alias or `exe:` key would
    /// apply to the same application.
    #[must_use]
    pub fn current_ring_layout(&self, ring: Option<&str>) -> ActionRingLayout {
        self.current_action_ring()
            .ring_profile_layout(ring, self.editing_action_ring_app())
    }

    /// Make the item at `path` of `ring` run `action`.
    pub fn commit_action_ring_action(
        &mut self,
        ring: Option<&str>,
        path: &[u16],
        action: RingAction,
    ) -> StateEvents {
        self.edit_action_ring_layout(ring, "Actions Ring item", |layout| {
            layout.set_action(path, action);
        })
    }

    /// Append `item` to the level `folder` opens in `ring`, and return the
    /// path it took, or `None` when the level is full or nothing was saved.
    pub fn add_action_ring_item(
        &mut self,
        ring: Option<&str>,
        folder: &[u16],
        item: ActionRingItem,
    ) -> (StateEvents, Option<ActionRingPath>) {
        let mut added = None;
        let events = self.edit_action_ring_layout(ring, "Actions Ring item", |layout| {
            added = layout.push(folder, item);
        });
        (events, added)
    }

    /// Remove the item at `path` of `ring`, with everything inside it.
    pub fn remove_action_ring_item(&mut self, ring: Option<&str>, path: &[u16]) -> StateEvents {
        self.edit_action_ring_layout(ring, "Actions Ring item", |layout| {
            layout.remove(path);
        })
    }

    /// Move the item at `path` of `ring` one place clockwise (`later`) or
    /// back, returning its new path.
    pub fn shift_action_ring_item(
        &mut self,
        ring: Option<&str>,
        path: &[u16],
        later: bool,
    ) -> (StateEvents, Option<ActionRingPath>) {
        let mut moved = None;
        let events = self.edit_action_ring_layout(ring, "Actions Ring order", |layout| {
            moved = layout.shift(path, later);
        });
        (events, moved)
    }

    /// Move the item at `path` of `ring` to position `to` of its level and
    /// return its new path.
    pub fn move_action_ring_item(
        &mut self,
        ring: Option<&str>,
        path: &[u16],
        to: usize,
    ) -> (StateEvents, Option<ActionRingPath>) {
        let mut moved = None;
        let events = self.edit_action_ring_layout(ring, "Actions Ring order", |layout| {
            moved = layout.move_to(path, to);
        });
        (events, moved)
    }

    /// Set or restore the derived icon of the item at `path` of `ring`.
    pub fn commit_action_ring_icon(
        &mut self,
        ring: Option<&str>,
        path: &[u16],
        icon: Option<ActionRingIcon>,
    ) -> StateEvents {
        self.edit_action_ring_layout(ring, "Actions Ring icon", |layout| {
            layout.set_icon(path, icon);
        })
    }

    /// Draw the picture at `image` for the item at `path` of `ring`, or no
    /// picture with `None`.
    pub fn commit_action_ring_image(
        &mut self,
        ring: Option<&str>,
        path: &[u16],
        image: Option<String>,
    ) -> StateEvents {
        self.edit_action_ring_layout(ring, "Actions Ring picture", |layout| {
            layout.set_image(path, image);
        })
    }

    /// Name the item at `path` of `ring`, or restore its action-derived name
    /// with `None`. A folder keeps a name: clearing it names it "Folder".
    pub fn commit_action_ring_label(
        &mut self,
        ring: Option<&str>,
        path: &[u16],
        label: Option<ShortcutLabel>,
    ) -> StateEvents {
        self.edit_action_ring_layout(ring, "Actions Ring label", |layout| {
            let is_folder = layout.item(path).is_some_and(ActionRingItem::is_folder);
            let label = label
                .map(ShortcutLabel::into_inner)
                .or_else(|| is_folder.then(|| rust_i18n::t!("action_ring.folder").into_owned()));
            layout.set_label(path, label);
        })
    }

    /// Add an empty ring named `name` to the active device. False when the
    /// name is blank or taken, or nothing was saved.
    pub fn create_action_ring(&mut self, name: &str) -> (StateEvents, bool) {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        let name = name.trim();
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map(str::to_string)
        else {
            return (events, false);
        };
        if name.is_empty() || self.current_action_ring().rings.contains_key(name) {
            return (events, false);
        }
        self.config.edit(|config| {
            config
                .devices
                .entry(key)
                .or_default()
                .action_ring
                .rings
                .insert(name.to_owned(), NamedActionRing::empty());
        });
        let saved = self.persist_and_reload("Actions Ring");
        (events, saved)
    }

    /// Remove the active device's ring named `name`. Buttons bound to it
    /// keep their binding, which opens nothing until a ring of that name
    /// exists again.
    pub fn delete_action_ring(&mut self, name: &str) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map(str::to_string)
        else {
            return events;
        };
        self.config.edit(|config| {
            if let Some(device) = config.devices.get_mut(&key) {
                device.action_ring.rings.remove(name);
            }
        });
        self.persist_and_reload("Actions Ring");
        events
    }

    fn edit_action_ring_layout(
        &mut self,
        ring: Option<&str>,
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
        let mut edited = false;
        self.config.edit(|config| {
            let rings = &mut config.devices.entry(key).or_default().action_ring;
            let Some((default, per_app)) = rings.layouts_mut(ring) else {
                return;
            };
            let layout = match app {
                Some(app) => {
                    let inherited = default.clone();
                    per_app.entry(app).or_insert(inherited)
                }
                None => default,
            };
            edit(layout);
            edited = true;
        });
        if edited {
            self.persist_and_reload(what);
        }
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
        let holds = |ring: &ActionRingConfig| {
            ring.per_app.contains_key(app)
                || ring
                    .rings
                    .values()
                    .any(|named| named.per_app.contains_key(app))
        };
        if !self
            .config
            .devices
            .get(key)
            .is_some_and(|device| holds(&device.action_ring))
        {
            return true;
        }
        self.config.edit(|config| {
            if let Some(device) = config.devices.get_mut(key) {
                device.action_ring.per_app.remove(app);
                for named in device.action_ring.rings.values_mut() {
                    named.per_app.remove(app);
                }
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
