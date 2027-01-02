//! Per-device scroll inversion, wheel resolution, smooth wheel and wheel
//! zoom.

use tracing::debug;

use openlogi_core::config::{LinkSetting, MomentumScrolling, WheelZoom};

use crate::state::devices::DeviceRecord;

use super::events::StateEvents;
use super::{AppState, StateEvent};

impl AppState {
    /// Whether the active device's scroll wheel is inverted (issue #126).
    /// `false` when no device is selected or the device hasn't opted in.
    #[must_use]
    pub fn current_invert_scroll(&self) -> bool {
        self.current_record().is_some_and(|record| {
            record
                .persistent_config_key()
                .and_then(|key| self.config.devices.get(key))
                .is_some_and(|device| device.effective_invert_scroll(&record.route_key))
        })
    }
    /// Whether the active device reports native HID++ wheel inversion support.
    #[must_use]
    pub fn current_scroll_inversion_supported(&self) -> bool {
        self.current_record()
            .and_then(|record| record.capabilities)
            .is_some_and(|capabilities| capabilities.scroll_inversion)
    }
    /// Natively, or through the capture layer for a device whose firmware has no
    /// invert bit (#694, #776). Requires a device with resolved capabilities either
    /// way, so an unprobed device still reads as unavailable rather than silently
    /// offering a control that would do nothing.
    #[must_use]
    pub fn current_scroll_inversion_available(&self) -> bool {
        self.current_scroll_inversion_supported()
            || (openlogi_hook::SOFTWARE_SCROLL_INVERSION
                && self
                    .current_record()
                    .and_then(|record| record.capabilities)
                    .is_some())
    }
    /// Whether inverting the active device's wheel goes through the capture
    /// layer rather than the firmware — the case the GUI labels as a software
    /// fallback.
    #[must_use]
    pub fn current_scroll_inversion_is_software(&self) -> bool {
        self.current_scroll_inversion_available() && !self.current_scroll_inversion_supported()
    }
    /// Set the active device's scroll-wheel inversion, persist it, and reload
    /// the agent so it applies it — as a native HID++ write where the firmware
    /// supports it, otherwise through the capture layer. No-op when no device
    /// is selected or neither route is available.
    pub fn commit_invert_scroll(&mut self, invert: bool) -> StateEvents {
        let events = self.for_current_device(StateEvent::DeviceConfigChanged);
        if !self.current_scroll_inversion_available() {
            debug!("active device cannot invert its scroll wheel");
            return events;
        }
        let Some((key, route_key)) = self.current_record().and_then(|record| {
            Some((
                record.persistent_config_key()?.clone(),
                record.route_key.clone(),
            ))
        }) else {
            debug!("no persistent device key — invert-scroll change ignored");
            return events;
        };
        self.config.edit(|config| {
            config.edit_device(&key, |device| {
                device.set_link_setting(&route_key, LinkSetting::InvertScroll(invert));
            });
        });
        self.persist_and_reload("invert scroll");
        events
    }
    /// `None` when OpenLogi leaves the device default untouched.
    #[must_use]
    pub fn current_scroll_resolution(&self) -> Option<openlogi_core::config::ScrollResolution> {
        self.current_record().and_then(|record| {
            record
                .persistent_config_key()
                .and_then(|key| self.config.devices.get(key))
                .and_then(|device| device.effective_scroll_resolution(&record.route_key))
        })
    }
    /// Whether the active device exposes HID++ `0x2121 HiResWheel`.
    #[must_use]
    pub fn current_hires_wheel_supported(&self) -> bool {
        self.current_record()
            .and_then(|record| record.capabilities)
            .is_some_and(|capabilities| capabilities.hires_wheel)
    }
    /// A device may expose `0x2121` on one transport and not another, so an absent
    /// capability here is not the same claim as "this device cannot do it" — and
    /// telling a user their mouse lacks a feature it demonstrably has on its
    /// receiver is the confusing half of #660.
    #[must_use]
    pub fn hires_wheel_supported_on_another_link(&self) -> bool {
        let Some(record) = self.current_record() else {
            return false;
        };
        self.config
            .devices
            .get(&record.config_key)
            .is_some_and(|device| {
                device.links.iter().any(|(route, link)| {
                    route != &record.route_key
                        && link.capabilities.is_some_and(|caps| caps.hires_wheel)
                })
            })
    }
    /// `None` removes OpenLogi's override.
    pub fn commit_scroll_resolution(
        &mut self,
        resolution: Option<openlogi_core::config::ScrollResolution>,
    ) -> StateEvents {
        let events = self.for_current_device(StateEvent::DeviceConfigChanged);
        let Some((key, route_key, supported)) = self.current_record().and_then(|record| {
            let key = record.persistent_config_key()?.clone();
            Some((
                key,
                record.route_key.clone(),
                record
                    .capabilities
                    .is_some_and(|capabilities| capabilities.hires_wheel),
            ))
        }) else {
            debug!("no persistent device key — wheel-resolution change ignored");
            return events;
        };
        if !supported {
            debug!("active device does not support HiResWheel");
            return events;
        }
        self.config.edit(|config| {
            config.edit_device(&key, |device| {
                device.set_link_setting(&route_key, LinkSetting::ScrollResolution(resolution));
            });
        });
        self.persist_and_reload("wheel resolution");
        events
    }
    /// Whether the active device's main wheel is smoothed by OpenLogi through
    /// its diverted HID++ reports. `false` when no device is selected or it
    /// hasn't opted in.
    #[must_use]
    pub fn current_smooth_wheel(&self) -> bool {
        self.current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .is_some_and(|key| self.config.device(key).smooth_wheel)
    }

    /// The active device's effective momentum-scrolling settings: its own,
    /// else Settings → General's, which also answer when no persistent device
    /// is selected.
    #[must_use]
    pub fn current_momentum_scrolling(&self) -> MomentumScrolling {
        self.current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map_or(self.config.app_settings.momentum_scrolling, |key| {
                self.device_momentum_scrolling(key)
            })
    }

    /// Whether the active device has its own momentum-scrolling settings.
    #[must_use]
    pub fn current_has_momentum_override(&self) -> bool {
        self.current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .is_some_and(|key| self.has_device_momentum_scrolling(key))
    }

    /// Persist the active device's own momentum-scrolling settings; settings
    /// equal to Settings → General's clear its override. Without a persistent
    /// device selected nothing is saved.
    pub fn commit_current_momentum_scrolling(
        &mut self,
        momentum: MomentumScrolling,
    ) -> StateEvents {
        let Some(key) = self
            .current_record()
            .filter(|record| record.is_persistent())
            .map(DeviceRecord::device_key)
        else {
            debug!("no persistent device key — momentum scrolling change ignored");
            return self.for_current_device(StateEvent::DeviceConfigChanged);
        };
        self.commit_device_momentum_scrolling(&key, momentum)
    }
    /// Off when no persistent device is selected.
    #[must_use]
    pub fn current_wheel_zoom(&self) -> WheelZoom {
        self.current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map_or_else(WheelZoom::default, |key| self.config.wheel_zoom(key))
    }

    /// Committing the current value saves and reloads nothing.
    pub fn commit_wheel_zoom(&mut self, zoom: WheelZoom) -> StateEvents {
        let events = self.for_current_device(StateEvent::DeviceConfigChanged);
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .cloned()
        else {
            debug!("no persistent device key — wheel-zoom change ignored");
            return events;
        };
        if !self.config.edit(|config| config.set_wheel_zoom(&key, zoom)) {
            return events;
        }
        self.persist_and_reload("wheel zoom");
        events
    }

    /// Turning it off stays possible without `0x2121 HiResWheel` on the current
    /// link, so a setting made on another link can always be removed.
    pub fn commit_smooth_wheel(&mut self, enabled: bool) -> StateEvents {
        let events = self.for_current_device(StateEvent::DeviceConfigChanged);
        if enabled && !self.current_hires_wheel_supported() {
            debug!("smooth wheel requires HiResWheel on this link");
            return events;
        }
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .cloned()
        else {
            debug!("no persistent device key — smooth-wheel change ignored");
            return events;
        };
        if self.config.device(&key).smooth_wheel == enabled {
            return events;
        }
        self.config
            .edit(|config| config.edit_device(&key, |device| device.smooth_wheel = enabled));
        self.persist_and_reload("smooth wheel");
        events
    }

    /// Both switch together: the glide only works on a smoothed wheel. The glide
    /// switch is this device's own: its override is cleared when the result matches
    /// Settings → General, and other mice keep theirs.
    pub fn commit_glide_with_smooth_wheel(&mut self, enabled: bool) -> StateEvents {
        let events = self.for_current_device(StateEvent::DeviceConfigChanged);
        if enabled && !self.current_hires_wheel_supported() {
            debug!("smooth wheel requires HiResWheel on this link");
            return events;
        }
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .cloned()
        else {
            debug!("no persistent device key — glide and smooth-wheel change ignored");
            return events;
        };
        let momentum = MomentumScrolling {
            enabled,
            ..self.config.momentum_scrolling(&key)
        };
        if self.config.device(&key).smooth_wheel == enabled
            && self.config.momentum_scrolling(&key).enabled == enabled
        {
            return events;
        }
        self.config.edit(|config| {
            config.edit_device(&key, |device| device.smooth_wheel = enabled);
            config.set_device_momentum_scrolling(&key, momentum);
        });
        self.persist_and_reload("glide and smooth wheel");
        events
    }
}

#[cfg(test)]
mod tests {
    use openlogi_core::config::{Config, ConfigKey, DeviceConfig, LinkConfig, LinkOverrides};
    use openlogi_core::device::{Capabilities, DeviceKind, UnitId};

    use crate::services::assets::AssetResolver;
    use crate::state::Sources;
    use crate::state::devices::{DeviceRecord, Link, Presence};

    use super::AppState;

    impl AppState {
        /// Lets a test pin `config_key` / `route_key` independently of any real HID++
        /// probe.
        fn set_current_record_for_test(&mut self, config_key: &ConfigKey, route_key: &str) {
            let record = DeviceRecord {
                config_key: config_key.clone(),
                canonical_key: None,
                persistent: true,
                route_key: route_key.to_string(),
                model_key: config_key.to_string(),
                model_name: "test device".to_string(),
                display_name: "test device".to_string(),
                asset: None,
                model_info: None,
                codename: None,
                wpid: None,
                serial_number: None,
                unit_id: UnitId::UNKNOWN,
                driver_id: None,
                registry_model_id: None,
                route: None,
                receiver_brand: None,
                camera: None,
                kind: DeviceKind::Mouse,
                capabilities: None,
                hidpp10: false,
                light_capabilities: None,
                slot: 1,
                presence: Presence::Listed(Link::Online),
                battery: None,
                settings_revision: 0,
                stale_pairings: Vec::new(),
            };
            // #974 moved the record list and its selection into one store, so
            // the fixture installs both together.
            self.devices.replace(vec![record], 0);
        }
    }

    fn test_state(config: Config) -> AppState {
        let resolver = AssetResolver::new();
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        AppState::new(Sources::in_memory(config, &resolver, commands))
    }

    /// The selected device is on the **first** listed link.
    fn state_with_links(links: &[(&str, bool)]) -> AppState {
        let mut device = DeviceConfig::default();
        for (route, hires_wheel) in links {
            device.links.insert(
                (*route).to_string(),
                LinkConfig {
                    capabilities: Some(Capabilities {
                        hires_wheel: *hires_wheel,
                        ..Capabilities::default()
                    }),
                    overrides: LinkOverrides::default(),
                },
            );
        }
        let mut config = Config::default();
        config
            .devices
            .insert(ConfigKey::legacy_model("unit:6be9d300"), device);
        let mut state = test_state(config);
        state.set_current_record_for_test(&ConfigKey::legacy_model("unit:6be9d300"), links[0].0);
        state
    }

    #[test]
    fn a_capability_present_on_another_link_is_distinguishable() {
        // A G502 has no hi-res wheel over USB and does over its receiver.
        // "This device does not support wheel resolution control" is wrong for
        // that device; it does, just not on this cable.
        let state = state_with_links(&[
            ("direct:046d:c08d", false),
            ("receiver:82839805:slot:1", true),
        ]);
        assert!(!state.current_hires_wheel_supported());
        assert!(state.hires_wheel_supported_on_another_link());
    }

    #[test]
    fn a_device_that_never_had_it_is_not_excused() {
        let state = state_with_links(&[("direct:046d:b012", false)]);
        assert!(!state.hires_wheel_supported_on_another_link());
    }

    #[test]
    fn an_incomplete_receiver_probe_keeps_its_owner_and_overrides() {
        use crate::state::tests::{direct_inventory, state_with_inventory};

        let unit = [0x6b, 0xe9, 0xd3, 0].into();
        let route = "receiver:82839805:slot:1";
        let key = ConfigKey::legacy_model("unit:6be9d300");
        let mut config = Config::default();
        config.edit_device(&ConfigKey::legacy_model(route), |device| {
            device.dpi = Some(800.into());
        });
        config.edit_device(&key, |device| device.dpi = Some(1600.into()));
        let mut inventory = direct_inventory(unit);
        inventory.receiver.product_id = 0xc548;
        inventory.receiver.unique_id = Some("82839805".into());
        inventory.paired[0].slot = 1;
        let (mut state, _receiver) = state_with_inventory(config, &[inventory.clone()]);
        let resolver = AssetResolver::new();
        let mut incomplete = inventory.clone();
        incomplete.paired[0].model_info = None;
        incomplete.paired[0].capabilities = None;
        for snapshot in [incomplete.clone(), inventory.clone()] {
            let _ = state.refresh_inventories(&[snapshot], &[], &resolver, &[]);
            assert_eq!(state.devices().len(), 1);
            assert_eq!(state.devices()[0].config_key, key);
            assert_eq!(
                state.config.device(&key).effective_dpi(route),
                Some(800.into())
            );
            assert!(state.config.device(&key).links.contains_key(route));
            assert!(!state.config.devices.contains_key(route));
        }

        let mut replacement = inventory;
        replacement.paired[0].model_info.as_mut().unwrap().unit_id = [0, 0, 0, 2].into();
        let _ = state.refresh_inventories(&[replacement], &[], &resolver, &[]);
        assert!(!state.config.device(&key).links.contains_key(route));
        assert!(
            state.config.devices["unit:00000002"]
                .links
                .contains_key(route)
        );

        incomplete.paired[0].hidpp10 = true;
        let _ = state.refresh_inventories(&[incomplete], &[], &resolver, &[]);
        assert!(
            !state.config.devices["unit:00000002"]
                .links
                .contains_key(route)
        );
        assert!(state.config.devices[route].links.contains_key(route));
    }

    #[test]
    fn a_completed_probe_without_device_information_replaces_the_slot_owner() {
        use crate::state::tests::{direct_inventory, state_with_inventory};

        let key = ConfigKey::legacy_model("unit:6be9d300");
        let route = "receiver:82839805:slot:1";
        let mut config = Config::default();
        config.edit_device(&key, |device| device.dpi = Some(1600.into()));
        let mut inventory = direct_inventory([0x6b, 0xe9, 0xd3, 0].into());
        inventory.receiver.product_id = 0xc548;
        inventory.receiver.unique_id = Some("82839805".into());
        inventory.paired[0].slot = 1;
        let (mut state, _receiver) = state_with_inventory(config, &[inventory.clone()]);
        let resolver = AssetResolver::new();
        inventory.paired[0].model_info = None;
        inventory.paired[0].codename = Some("Replacement mouse".into());
        assert!(inventory.paired[0].capabilities.is_some());
        for _ in 0..3 {
            let _ = state.refresh_inventories(&[inventory.clone()], &[], &resolver, &[]);
            assert_eq!(state.devices().len(), 2);
            let replacement = state
                .devices()
                .iter()
                .find(|record| record.is_online())
                .unwrap();
            assert_eq!(replacement.config_key.as_str(), route);
            assert_eq!(replacement.display_name, "Replacement mouse");
            assert_eq!(
                state
                    .config
                    .device(&replacement.config_key)
                    .effective_dpi(route),
                None
            );
            assert_eq!(state.config.device(&key).dpi, Some(1600.into()));
            assert!(!state.config.device(&key).links.contains_key(route));
            assert!(state.config.devices[route].links.contains_key(route));
        }
    }
}
