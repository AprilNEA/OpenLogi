//! Reset only the settings owned by one device.

use serde::{Deserialize, Serialize};

use super::{Config, DeviceConfig, LinkOverrides};

/// A configured hardware setting whose reset needs a device-side result.
/// Variants are append-only because they also cross the agent IPC boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceResetField {
    /// Adjustable sensor DPI.
    Dpi,
    /// SmartShift mode, sensitivity and torque.
    SmartShift,
    /// Native main wheel resolution or smooth-wheel diversion.
    ScrollWheel,
    /// Devices that use pointer scaling instead of sensor DPI.
    PointerSpeed,
    /// Keyboard function-row mode.
    FnLock,
    /// Device lighting.
    Lighting,
    /// USB report rate.
    ReportRate,
    /// Haptic Sense Panel press force.
    ForceSensing,
    /// Firmware lock-key disabling.
    DisabledKeys,
    /// Onboard profile mode.
    OnboardMemory,
    /// Native main wheel inversion, when the device supports it.
    ScrollInversion,
}

impl Config {
    /// Clear the selected device's preferences and list the hardware settings
    /// that also need attention. Keep its identity, name and known connections.
    #[must_use]
    pub fn reset_device_settings(&mut self, key: &str) -> Vec<DeviceResetField> {
        let Some(device) = self.devices.get_mut(key) else {
            return Vec::new();
        };
        let fields = device.device_reset_fields();
        let mut links = std::mem::take(&mut device.links);
        for link in links.values_mut() {
            link.overrides = LinkOverrides::default();
        }
        *device = DeviceConfig {
            custom_name: device.custom_name.take(),
            identity: device.identity.take(),
            host_switch_targets: std::mem::take(&mut device.host_switch_targets),
            links,
            ..DeviceConfig::default()
        };
        fields
    }
}

impl DeviceConfig {
    fn device_reset_fields(&self) -> Vec<DeviceResetField> {
        use DeviceResetField as Field;

        let mut fields = Vec::new();
        let links = || self.links.values().map(|link| &link.overrides);
        if self.dpi.is_some() || links().any(|link| link.dpi.is_some()) {
            fields.push(Field::Dpi);
        }
        if self.smartshift.is_some() || links().any(|link| link.smartshift.is_some()) {
            fields.push(Field::SmartShift);
        }
        if self.scroll_resolution.is_some()
            || self.smooth_wheel
            || links().any(|link| link.scroll_resolution.is_some())
        {
            fields.push(Field::ScrollWheel);
        }
        if self.invert_scroll || links().any(|link| link.invert_scroll.is_some()) {
            fields.push(Field::ScrollInversion);
        }
        if self.pointer_speed.is_some() {
            fields.push(Field::PointerSpeed);
        }
        if self.fn_lock.is_some() {
            fields.push(Field::FnLock);
        }
        fields.extend(
            [
                (
                    self.lighting.is_some() || links().any(|link| link.lighting.is_some()),
                    Field::Lighting,
                ),
                (self.report_rate.is_some(), Field::ReportRate),
                (self.force_sensing.is_some(), Field::ForceSensing),
                (self.disabled_keys.is_some(), Field::DisabledKeys),
                (self.onboard_memory.is_some(), Field::OnboardMemory),
            ]
            .into_iter()
            .filter_map(|(configured, field)| configured.then_some(field)),
        );
        fields
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binding::{Action, Binding, ButtonId, GestureDirection};
    use crate::config::{
        DeviceIdentity, LinkConfig, SMARTSHIFT_AUTO_DISENGAGE_DEFAULT, ScrollResolution,
        SmartShift, WheelMode,
    };
    use crate::device::{Capabilities, DeviceKind};
    use crate::hid::{Dpi, SmartShiftAutoDisengage};

    #[test]
    fn reset_keeps_identity_and_routes_but_clears_device_and_link_preferences() {
        let mut config = Config::default();
        let key = "unit:12345678";
        let other = "unit:abcdef01";
        let route = "receiver:receiver-a:slot:1";
        let identity = DeviceIdentity {
            display_name: "Test mouse".into(),
            kind: DeviceKind::Mouse,
            capabilities: Capabilities::presumed_from_kind(DeviceKind::Mouse),
            model_info: None,
            codename: None,
            light_capabilities: None,
            driver_id: None,
            registry_model_id: None,
        };
        config.set_binding(key, ButtonId::Back, Binding::Single(Action::RightClick));
        config.set_gesture_mode(key, ButtonId::Forward, true);
        config.set_gesture_direction(
            key,
            ButtonId::Forward,
            GestureDirection::Up,
            Action::RightClick,
        );
        config.set_gesture_mode(key, ButtonId::Forward, false);
        config.set_action_ring_enabled(key, false);
        config.set_dpi(key, Dpi::new(1200));
        config.set_dpi(other, Dpi::new(1600));
        config.selected_device = Some(key.into());
        let target = config.devices.get_mut(key).unwrap();
        target.enabled = false;
        target.dpi_presets = vec![Dpi::new(900)];
        target.smooth_wheel = true;
        target.smartshift = Some(SmartShift {
            mode: WheelMode::Free,
            auto_disengage: SmartShiftAutoDisengage::Threshold(SMARTSHIFT_AUTO_DISENGAGE_DEFAULT),
            tunable_torque: None,
        });
        target.custom_name = Some("Desk mouse".into());
        target.identity = Some(identity.clone());
        target.host_switch_targets = vec![other.into()];
        target.per_app_bindings.insert(
            "org.example.Editor".into(),
            [(ButtonId::Back, Action::RightClick)].into(),
        );
        target.links.insert(
            route.into(),
            LinkConfig {
                capabilities: Some(identity.capabilities),
                overrides: LinkOverrides {
                    dpi: Some(Dpi::new(1500)),
                    invert_scroll: Some(true),
                    scroll_resolution: Some(ScrollResolution::High),
                    ..LinkOverrides::default()
                },
            },
        );
        let other_before = config.devices[other].clone();

        assert_eq!(
            config.reset_device_settings(key),
            [
                DeviceResetField::Dpi,
                DeviceResetField::SmartShift,
                DeviceResetField::ScrollWheel,
                DeviceResetField::ScrollInversion,
            ]
        );

        let reset = &config.devices[key];
        assert_eq!(reset.custom_name.as_deref(), Some("Desk mouse"));
        assert_eq!(reset.identity.as_ref(), Some(&identity));
        assert_eq!(reset.host_switch_targets, [other]);
        assert_eq!(reset.links[route].capabilities, Some(identity.capabilities));
        assert!(reset.links[route].overrides.is_empty());
        assert!(reset.enabled);
        assert!(reset.bindings.is_empty());
        assert!(reset.disabled_gestures.is_empty());
        assert!(reset.action_ring.is_default());
        assert!(reset.per_app_bindings.is_empty());
        assert!(reset.dpi_presets.is_empty());
        assert_eq!(reset.dpi, None);
        assert_eq!(reset.smartshift, None);
        assert!(!reset.smooth_wheel);
        assert_eq!(config.selected_device.as_deref(), Some(key));
        assert_eq!(config.devices[other], other_before);
        assert!(config.reset_device_settings(key).is_empty());
    }

    #[test]
    fn a_reset_does_not_create_an_unknown_device() {
        let mut config = Config::default();
        assert!(config.reset_device_settings("unit:12345678").is_empty());
        assert!(config.devices.is_empty());
    }
}
