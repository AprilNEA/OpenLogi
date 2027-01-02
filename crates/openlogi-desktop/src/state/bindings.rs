use std::collections::{BTreeMap, BTreeSet};

use openlogi_core::app::{AppContext, AppId, AppProfileKey};
use openlogi_core::binding::{
    Action, Binding, ButtonId, DragHoldBinding, GamingLayout, GestureDirection, HeldDrag,
    KeypadPage, LongPressBinding, WheelHoldBinding,
};
use openlogi_core::bindings::{
    BACKLIGHT_CYCLE_CONTROL, bindings_for_with_software_defaults, button_bindings_for,
    hidpp_gesture_maps_for, oshook_gestures_for,
};
use openlogi_core::config::{Config, KeyTrigger};
use tracing::debug;

use crate::features::mouse::thumbwheel::{ThumbwheelPair, ThumbwheelPreset};
use crate::state::devices::DeviceRecord;

use super::events::StateEvents;
use super::{AppState, ConfigKey, StateEvent};

/// Tied to the device it was opened for so it never carries over to another
/// mouse.
struct EditingScope {
    persistent_key: ConfigKey,
    layer: Layer,
}

#[derive(PartialEq, Eq)]
enum Layer {
    App(AppProfileKey),
    GShift,
}

pub(super) struct BindingState {
    editing_scope: Option<EditingScope>,
    active_button: Option<ButtonId>,
    button_bindings: BTreeMap<ButtonId, Action>,
    gesture_bindings: BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>>,
    /// Device-global like the gesture maps: a per-app entry holds one `Action`, so
    /// wheel-hold lives only in the global profile.
    wheel_hold_buttons: BTreeSet<ButtonId>,
    /// Device-global for the same reason as `wheel_hold_buttons`.
    drag_hold_buttons: BTreeMap<ButtonId, HeldDrag>,
    /// Esc + F1-F19.
    keyboard_bindings: BTreeMap<KeyTrigger, Action>,
}

impl BindingState {
    pub(super) fn new(
        config: &Config,
        persistent_key: Option<&ConfigKey>,
        layout: Option<&GamingLayout>,
        software_backlight: bool,
    ) -> Self {
        let mut state = Self {
            editing_scope: None,
            active_button: None,
            button_bindings: BTreeMap::new(),
            gesture_bindings: BTreeMap::new(),
            wheel_hold_buttons: BTreeSet::new(),
            drag_hold_buttons: BTreeMap::new(),
            keyboard_bindings: config.keyboard.bindings.clone(),
        };
        state.refresh_device(config, persistent_key, layout, software_backlight);
        state
    }

    fn layer(&self, persistent_key: Option<&ConfigKey>) -> Option<&Layer> {
        let key = persistent_key?;
        self.editing_scope
            .as_ref()
            .filter(|scope| &scope.persistent_key == key)
            .map(|scope| &scope.layer)
    }

    fn editing_app<'a>(&'a self, persistent_key: Option<&ConfigKey>) -> Option<&'a AppProfileKey> {
        match self.layer(persistent_key)? {
            Layer::App(app) => Some(app),
            Layer::GShift => None,
        }
    }

    fn editing_gshift(&self, persistent_key: Option<&ConfigKey>) -> bool {
        self.layer(persistent_key) == Some(&Layer::GShift)
    }

    fn set_layer(
        &mut self,
        config: &Config,
        persistent_key: Option<&ConfigKey>,
        layout: Option<&GamingLayout>,
        layer: Option<Layer>,
        software_backlight: bool,
    ) {
        self.editing_scope = layer
            .zip(persistent_key.cloned())
            .map(|(layer, persistent_key)| EditingScope {
                persistent_key,
                layer,
            });
        self.refresh_device(config, persistent_key, layout, software_backlight);
    }

    /// `layout` names the stock functions of the unset G buttons.
    fn refresh_device(
        &mut self,
        config: &Config,
        persistent_key: Option<&ConfigKey>,
        layout: Option<&GamingLayout>,
        software_backlight: bool,
    ) {
        let mut button_bindings = bindings_for_with_software_defaults(
            config,
            persistent_key,
            self.editing_app(persistent_key).map(AppContext::Profile),
            layout,
            software_backlight,
        );
        if self.editing_gshift(persistent_key)
            && let Some(layer) =
                persistent_key.and_then(|key| config.device(key).gshift_overrides())
        {
            button_bindings.extend(layer.clone());
        }
        self.button_bindings = button_bindings;
        self.gesture_bindings = persistent_key.map_or_else(BTreeMap::new, |key| {
            let mut maps = hidpp_gesture_maps_for(config, Some(key), None);
            maps.extend(oshook_gestures_for(config, Some(key), None));
            maps
        });
        self.wheel_hold_buttons = persistent_key.map_or_else(BTreeSet::new, |key| {
            ButtonId::ALL
                .into_iter()
                .filter(|button| config.device(key).is_wheel_hold(*button))
                .collect()
        });
        self.drag_hold_buttons = persistent_key.map_or_else(BTreeMap::new, |key| {
            ButtonId::ALL
                .into_iter()
                .filter_map(|button| Some((button, config.device(key).drag_hold(button)?)))
                .collect()
        });
    }

    fn restore(
        &mut self,
        config: &Config,
        persistent_key: Option<&ConfigKey>,
        layout: Option<&GamingLayout>,
        software_backlight: bool,
    ) {
        self.refresh_device(config, persistent_key, layout, software_backlight);
        self.keyboard_bindings = config.keyboard.bindings.clone();
    }
}

pub(super) fn apply_thumbwheel_pair(
    button_bindings: &mut BTreeMap<ButtonId, Action>,
    config: &mut openlogi_core::config::Config,
    persistent_key: Option<&ConfigKey>,
    app: Option<&AppProfileKey>,
    pair: ThumbwheelPair,
) -> bool {
    button_bindings.insert(ButtonId::ThumbwheelScrollDown, pair.backward.clone());
    button_bindings.insert(ButtonId::ThumbwheelScrollUp, pair.forward.clone());

    let Some(key) = persistent_key else {
        return false;
    };
    for (button, action) in [
        (ButtonId::ThumbwheelScrollDown, pair.backward),
        (ButtonId::ThumbwheelScrollUp, pair.forward),
    ] {
        match app {
            Some(app) => config.edit_device(key, |device| {
                device.set_per_app_binding(app, button, Some(action));
            }),
            None => config.edit_device(key, |device| {
                device.bindings.insert(button, Binding::Single(action));
            }),
        }
    }
    true
}

/// Which bindings the mouse editor edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingLayer {
    /// The normal bindings, or an app profile's.
    Normal,
    /// The bindings used while G-Shift is held.
    GShift,
}

impl AppState {
    /// The application whose profile the binding panels are editing, or `None`
    /// for the device's global profile.
    #[must_use]
    pub fn editing_app(&self) -> Option<&AppProfileKey> {
        self.bindings.editing_app(
            self.current_record()
                .and_then(DeviceRecord::persistent_config_key),
        )
    }

    /// This window-local choice is not persisted.
    pub fn set_editing_app(&mut self, app: Option<AppProfileKey>) -> StateEvents {
        self.set_editing_layer(app.map(Layer::App))
    }

    /// Matched as the agent matches it, so an `exe:` or alias profile that already
    /// covers `app` opens rather than a new draft keyed by `app` itself.
    pub fn open_app_profile(&mut self, app: &AppId) -> StateEvents {
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
        else {
            return StateEvents::none();
        };
        let buttons = self
            .config
            .app_profile_for(key, app)
            .cloned()
            .unwrap_or_else(|| app.into());
        let ring = self
            .config
            .device(key)
            .action_ring
            .profile_for(&self.config.apps, app)
            .cloned()
            .unwrap_or_else(|| app.into());
        self.set_editing_app(Some(buttons))
            .and(self.set_editing_action_ring_app(Some(ring)))
    }

    /// Which bindings the mouse editor edits.
    #[must_use]
    pub fn binding_layer(&self) -> BindingLayer {
        if self.bindings.editing_gshift(
            self.current_record()
                .and_then(DeviceRecord::persistent_config_key),
        ) {
            BindingLayer::GShift
        } else {
            BindingLayer::Normal
        }
    }

    pub fn set_binding_layer(&mut self, layer: BindingLayer) -> StateEvents {
        self.set_editing_layer((layer == BindingLayer::GShift).then_some(Layer::GShift))
    }

    fn set_editing_layer(&mut self, layer: Option<Layer>) -> StateEvents {
        let key = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .cloned();
        let layout = self.current_gaming_layout();
        let software_backlight = self.software_backlight();
        self.bindings.set_layer(
            &self.config,
            key.as_ref(),
            layout,
            layer,
            software_backlight,
        );
        self.for_current_device(StateEvent::BindingsChanged)
    }

    /// The hotspot most recently armed in the mouse editor.
    #[must_use]
    pub fn active_button(&self) -> Option<ButtonId> {
        self.bindings.active_button
    }

    /// Effective mouse bindings for the selected device and open profile.
    #[must_use]
    pub fn button_bindings(&self) -> &BTreeMap<ButtonId, Action> {
        &self.bindings.button_bindings
    }

    /// Device-global gesture direction maps for the selected device.
    #[must_use]
    pub fn gesture_bindings(&self) -> &BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>> {
        &self.bindings.gesture_bindings
    }

    /// Device-level like [`Self::gesture_bindings`], so it does not vary with the
    /// profile this window has open.
    #[must_use]
    pub fn wheel_hold_buttons(&self) -> &BTreeSet<ButtonId> {
        &self.bindings.wheel_hold_buttons
    }

    /// The selected device's buttons whose hold and drag plays a trackpad
    /// swipe, and which swipe. Device-level like [`Self::wheel_hold_buttons`].
    #[must_use]
    pub fn drag_hold_buttons(&self) -> &BTreeMap<ButtonId, HeldDrag> {
        &self.bindings.drag_hold_buttons
    }

    /// Global keyboard F-key bindings.
    #[must_use]
    pub fn keyboard_bindings(&self) -> &BTreeMap<KeyTrigger, Action> {
        &self.bindings.keyboard_bindings
    }

    /// The last of the selected device's keypad binding pages — its page
    /// count; one for any device that never had more.
    #[must_use]
    pub fn current_keypad_pages(&self) -> KeypadPage {
        self.current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map_or(KeypadPage::FIRST, |key| {
                self.config.device(key).keypad_pages
            })
    }

    /// The face the agent paints on the keypad's LCD.
    ///
    /// Unlike [`Self::button_bindings`], a long press with only its long arm set
    /// shows that arm.
    #[must_use]
    pub fn keypad_key_actions(&self) -> BTreeMap<ButtonId, Action> {
        let key = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key);
        button_bindings_for(
            &self.config,
            key,
            self.editing_app().map(AppContext::Profile),
            None,
        )
        .into_iter()
        .filter(|(button, _)| button.grid_slot().is_some())
        .filter_map(|(button, binding)| Some((button, binding.key_action()?)))
        .collect()
    }

    /// In any profile: what removing that page would drop.
    #[must_use]
    pub fn current_keypad_page_binds(&self, page: KeypadPage) -> bool {
        self.current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .is_some_and(|key| self.config.device(key).keypad_page_binds(page))
    }

    /// Shrinking drops the removed pages' grid bindings (see
    /// [`Config::set_keypad_pages`]); the binding projection is refreshed so the
    /// editor and the paging buttons' seeded actions follow at once.
    pub fn commit_keypad_pages(&mut self, last: KeypadPage) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .cloned()
        else {
            debug!("no persistent device key — keypad pages not stored");
            return StateEvents::default();
        };
        self.config
            .edit(|config| config.edit_device(&key, |device| device.set_keypad_pages(last)));
        self.refresh_binding_projections();
        self.persist_and_reload("keypad pages");
        events
    }

    pub(super) fn refresh_binding_projections(&mut self) {
        let key = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .cloned();
        let layout = self.current_gaming_layout();
        let software_backlight = self.software_backlight();
        self.bindings
            .refresh_device(&self.config, key.as_ref(), layout, software_backlight);
    }

    pub(super) fn restore_binding_projections(&mut self) {
        let key = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .cloned();
        let layout = self.current_gaming_layout();
        let software_backlight = self.software_backlight();
        self.bindings
            .restore(&self.config, key.as_ref(), layout, software_backlight);
    }

    /// Update a single binding in memory, on disk, and (via reload) in the
    /// agent for the currently selected device — in whichever profile
    /// [`AppState::editing_app`] has open.
    ///
    /// In the global profile a long-press button keeps its long action and a
    /// wheel-hold button keeps holding the wheel: the picked action replaces
    /// only the short or click action.
    ///
    /// Disk failures restore the persisted projection and surface a config
    /// error instead of crashing the UI thread.
    pub fn commit_binding(&mut self, button: ButtonId, action: Action) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        self.bindings.button_bindings.insert(button, action.clone());

        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .cloned()
        else {
            debug!(
                ?button,
                "no persistent device key — binding kept in memory only"
            );
            return events;
        };
        let app = self.editing_app().cloned();
        let gshift = self.binding_layer() == BindingLayer::GShift;
        self.config.edit(|config| {
            // A per-app entry is `Action`-valued, so an override always
            // replaces the whole button — which is exactly what picking one
            // action means, and why gesture mode is not offered in this scope.
            if let Some(app) = app {
                config.edit_device(&key, |device| {
                    device.set_per_app_binding(&app, button, Some(action));
                });
            } else if gshift {
                config.edit_device(&key, |device| {
                    device.set_gshift_binding(button, Some(action));
                });
            } else {
                let binding = match config.device(&key).bindings.get(&button) {
                    Some(Binding::LongPress(binding)) => {
                        Binding::LongPress(LongPressBinding::new(action, binding.long().clone()))
                    }
                    Some(Binding::WheelHold(_)) => {
                        Binding::WheelHold(WheelHoldBinding::horizontal_scroll(action))
                    }
                    Some(Binding::DragHold(binding)) => {
                        Binding::DragHold(DragHoldBinding::new(action, binding.drag()))
                    }
                    _ => Binding::Single(action),
                };
                config.edit_device(&key, |device| {
                    // A real binding supersedes the "leave it to the
                    // firmware" opt-out, so clearing it later returns to the
                    // software default instead of staying native.
                    device.native_buttons.remove(&button);
                    device.bindings.insert(button, binding);
                });
            }
        });
        // The agent owns the hook; have it rebuild its live map from config.
        self.persist_and_reload("binding");
        events
    }

    /// The default scope returns to the device's native/default behavior; an app
    /// scope inherits the device default again. Unlike `Action::None`, this does
    /// not suppress a keyboard control.
    pub fn clear_binding(&mut self, button: ButtonId) -> StateEvents {
        if self.editing_app().is_some() {
            return self.clear_app_binding(button);
        }
        let events = self.for_current_device(StateEvent::BindingsChanged);
        self.bindings.button_bindings.remove(&button);
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .cloned()
        else {
            return events;
        };
        let software_backlight = self.software_backlight();
        self.config.edit(|config| {
            if let Some(device) = config.devices.get_mut(&key) {
                device.bindings.remove(&button);
                // Picking the native function for a key that carries a
                // software default must outlive this clear: record the
                // opt-out so neither the agent nor this editor binds the
                // default again, and the capture session stops diverting it.
                if software_backlight && button == BACKLIGHT_CYCLE_CONTROL {
                    device.native_buttons.insert(button);
                }
            }
        });
        self.refresh_binding_projections();
        self.persist_and_reload("binding");
        events
    }

    /// A no-op in the global profile, which has nothing to inherit from.
    pub fn clear_app_binding(&mut self, button: ButtonId) -> StateEvents {
        self.clear_app_bindings([button])
    }

    /// Drop both halves of a thumb-wheel override together.
    pub fn clear_app_thumbwheel(&mut self) -> StateEvents {
        self.clear_app_bindings([ButtonId::ThumbwheelScrollDown, ButtonId::ThumbwheelScrollUp])
    }

    fn clear_app_bindings(&mut self, buttons: impl IntoIterator<Item = ButtonId>) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .cloned()
        else {
            return events;
        };
        let app = self.editing_app().cloned();
        if app.is_none() && self.binding_layer() == BindingLayer::Normal {
            return events;
        }
        self.config.edit(|config| {
            for button in buttons {
                match &app {
                    Some(app) => config
                        .edit_device(&key, |device| device.set_per_app_binding(app, button, None)),
                    None => {
                        config.edit_device(&key, |device| device.set_gshift_binding(button, None));
                    }
                }
            }
        });
        self.refresh_binding_projections();
        self.persist_and_reload("per-app binding");
        events
    }

    /// Restores live default inheritance without leaving the application's editor.
    pub fn reset_app_profile(&mut self, key: &ConfigKey, app: &AppProfileKey) -> StateEvents {
        self.clear_app_profile(key, app);
        StateEvent::BindingsChanged(key.clone()).into()
    }

    /// Both sections go in one save/reload: a failed save restores both and leaves
    /// both editor selections intact.
    pub fn remove_all_app_profiles(&mut self, key: &ConfigKey, app: &AppProfileKey) -> StateEvents {
        let changed = self.config.edit(|config| {
            let Some(device) = config.devices.get_mut(key.as_str()) else {
                return false;
            };
            let buttons = device.per_app_bindings.remove(app).is_some();
            let ring = device.action_ring.per_app.remove(app).is_some();
            buttons || ring
        });
        if changed && !self.persist_and_reload("all application profiles") {
            return StateEvent::BindingsChanged(key.clone()).into();
        }

        // Both saved sections are gone, so the scoped removals only close their
        // matching editors; neither writes or reloads an already absent profile.
        let events = self.remove_app_profile(key, app);
        let _ = self.remove_action_ring_profile(key, app);
        events
    }

    /// Takes the named profile, not whichever profile is selected when a
    /// confirmation completes.
    pub fn remove_app_profile(&mut self, key: &ConfigKey, app: &AppProfileKey) -> StateEvents {
        if self.clear_app_profile(key, app)
            && self.bindings.editing_scope.as_ref().is_some_and(|scope| {
                &scope.persistent_key == key && scope.layer == Layer::App(app.clone())
            })
        {
            self.bindings.editing_scope = None;
            self.refresh_binding_projections();
        }
        StateEvent::BindingsChanged(key.clone()).into()
    }

    fn clear_app_profile(&mut self, key: &ConfigKey, app: &AppProfileKey) -> bool {
        if !self.config.device(key).per_app_bindings.contains_key(app) {
            // An application selected but never edited is window-local only.
            return true;
        }
        self.config.edit(|config| {
            config.edit_device(key, |device| {
                device.per_app_bindings.remove(app);
            });
        });
        let saved = self.persist_and_reload("per-app profile");
        self.refresh_binding_projections();
        saved
    }

    /// Lets the panel tell an override apart from a binding inherited from the
    /// global profile. `None` in the global profile, where there is nothing to
    /// distinguish.
    #[must_use]
    pub fn editing_app_overrides(&self) -> Option<&BTreeMap<ButtonId, Action>> {
        let key = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)?;
        if self.binding_layer() == BindingLayer::GShift {
            return self.config.device(key).gshift_overrides();
        }
        self.editing_app()
            .and_then(|app| self.config.device(key).per_app_overrides(app))
    }

    /// Apply one paired thumb-wheel preset atomically. Both directional
    /// bindings are updated before the single config persistence/reload.
    pub fn commit_thumbwheel_preset(&mut self, preset: ThumbwheelPreset) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        let pair = preset.pair();
        let key = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .cloned();
        let app = self.editing_app().cloned();
        let changed = self.config.edit(|config| {
            apply_thumbwheel_pair(
                &mut self.bindings.button_bindings,
                config,
                key.as_ref(),
                app.as_ref(),
                pair,
            )
        });
        if !changed {
            debug!("no persistent device key — thumb-wheel pair kept in memory only");
            return events;
        }
        self.persist_and_reload("thumb-wheel binding");
        events
    }
    /// Keyboard bindings are device-agnostic, so the write happens with or without
    /// a selected device; only the event it reports is addressed to the selected
    /// device, as every binding change's is. The agent republishes its shared
    /// keyboard map on `reload_config`, so this lands live.
    pub fn commit_keyboard_binding(
        &mut self,
        trigger: KeyTrigger,
        action: Option<Action>,
    ) -> StateEvents {
        match action {
            Some(ref a) => {
                self.bindings
                    .keyboard_bindings
                    .insert(trigger.clone(), a.clone());
            }
            None => {
                self.bindings.keyboard_bindings.remove(&trigger);
            }
        }
        self.config
            .edit(|config| config.set_keyboard_binding(trigger, action));
        self.persist_and_reload("keyboard binding");
        self.for_current_device(StateEvent::BindingsChanged)
    }

    /// Turn gesture mode on or off for one button of the current device —
    /// independently of every other button. Persists, tells the agent to
    /// rebuild, and refreshes the projected maps the UI reads.
    pub fn commit_gesture_mode(&mut self, button: ButtonId, enabled: bool) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        if enabled && !button.supports_gesture_mode() {
            debug!(?button, "gesture mode is not supported for this control");
            return events;
        }
        if enabled
            && button == ButtonId::DpiToggle
            && !self
                .current_record()
                .and_then(|record| record.capabilities)
                .is_some_and(|caps| caps.dpi_gestures)
        {
            debug!("DPI gestures require measured raw-XY support");
            return events;
        }
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .cloned()
        else {
            return events;
        };
        // Gesture mode is a property of the device's global bindings — a
        // per-app entry holds one `Action` and has no per-direction shape to
        // promote into. The picker hides the entry point in a per-app profile;
        // this is the backstop, because writing it here would silently change
        // every app instead of the one on screen.
        if self.editing_app().is_some() {
            debug!(?button, "gesture mode is not editable in a per-app profile");
            return events;
        }
        if self.config.device(&key).is_gesture_mode(button) == enabled {
            return events;
        }
        self.config.edit(|config| {
            config.edit_device(&key, |device| device.set_gesture_mode(button, enabled));
        });
        // The mode change shuffles bindings between the single + gesture maps.
        self.refresh_binding_projections();
        self.persist_and_reload("gesture-mode change");
        events
    }

    /// Turn wheel-hold on or off for one button of the current device:
    /// holding it then turns the main wheel into a horizontal scroll, and a
    /// press without scrolling still runs its action. Persists, tells the
    /// agent to rebuild, and refreshes the projections the UI reads.
    pub fn commit_wheel_hold(&mut self, button: ButtonId, enabled: bool) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        if !button.supports_wheel_hold() {
            debug!(?button, "wheel-hold is not supported for this control");
            return events;
        }
        // Turning it off stays possible without the capability, so a binding
        // carried over from another device can always be removed.
        if enabled
            && !self
                .current_record()
                .and_then(|record| record.capabilities)
                .is_some_and(|caps| caps.virtual_thumbwheel)
        {
            debug!("wheel-hold requires measured raw-wheel support");
            return events;
        }
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .cloned()
        else {
            return events;
        };
        // Same backstop as `commit_gesture_mode`.
        if self.editing_app().is_some() {
            debug!(?button, "wheel-hold is not editable in a per-app profile");
            return events;
        }
        if self.config.device(&key).is_wheel_hold(button) == enabled {
            return events;
        }
        self.config.edit(|config| {
            config.edit_device(&key, |device| device.set_wheel_hold(button, enabled));
        });
        // Leaving gesture mode moves the button between the projected maps.
        self.refresh_binding_projections();
        self.persist_and_reload("wheel-hold change");
        events
    }

    /// Set the trackpad swipe one button of the current device plays when held
    /// and dragged, or turn it off with `None`. A press without dragging still
    /// runs its action. Persists, tells the agent to rebuild, and refreshes
    /// the projections the UI reads.
    pub fn commit_drag_hold(&mut self, button: ButtonId, drag: Option<HeldDrag>) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        if !button.supports_drag_hold() {
            debug!(?button, "drag-hold is not supported for this control");
            return events;
        }
        // Turning it off stays possible without the capability, so a binding
        // carried over from another device can always be removed. Unknown
        // capabilities count as unsupported.
        if drag.is_some()
            && !self
                .current_record()
                .and_then(|record| record.capabilities)
                .is_some_and(|caps| caps.drag_hold)
        {
            debug!("drag-hold requires measured raw-XY support");
            return events;
        }
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .cloned()
        else {
            return events;
        };
        // Same backstop as `commit_wheel_hold`: a per-app entry holds one
        // `Action`, so writing here would change every app.
        if self.editing_app().is_some() {
            debug!(?button, "drag-hold is not editable in a per-app profile");
            return events;
        }
        if self.config.device(&key).drag_hold(button) == drag {
            return events;
        }
        self.config
            .edit(|config| config.edit_device(&key, |device| device.set_drag_hold(button, drag)));
        // Leaving gesture mode moves the button between the projected maps.
        self.refresh_binding_projections();
        self.persist_and_reload("drag-hold change");
        events
    }

    /// Update one direction of `button`'s gesture binding in memory, on disk,
    /// and (via reload) in the maps the agent dispatches from.
    pub fn commit_gesture_binding(
        &mut self,
        button: ButtonId,
        direction: GestureDirection,
        action: Action,
    ) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .cloned()
        else {
            debug!(
                ?button,
                ?direction,
                "no persistent device key — gesture binding edit ignored"
            );
            return events;
        };
        let is_gesture_mode = self.config.device(&key).is_gesture_mode(button);
        if !button.supports_gesture_mode() {
            debug!(?button, "gestures are not supported for this control");
            return events;
        }
        // Same backstop as `commit_gesture_mode`: direction maps live only in the
        // global profile.
        if self.editing_app().is_some() {
            debug!(
                ?button,
                ?direction,
                "gestures are not editable in a per-app profile"
            );
            return events;
        }
        // A stray edit on a button not in gesture mode must NOT silently
        // promote it (the gesture editor shouldn't be reachable in that
        // state): no-op instead.
        if !is_gesture_mode {
            debug!(
                ?button,
                ?direction,
                "button is not in gesture mode — ignoring gesture binding edit"
            );
            return events;
        }
        self.bindings
            .gesture_bindings
            .entry(button)
            .or_default()
            .insert(direction, action.clone());
        self.config.edit(|config| {
            config.edit_device(&key, |device| {
                device.set_gesture_direction(button, direction, action);
            });
        });
        // The agent owns the gesture watcher; have it rebuild from config.
        self.persist_and_reload("gesture binding");
        events
    }
}
