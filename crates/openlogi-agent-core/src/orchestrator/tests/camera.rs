//! Camera-triggered light automation and the manual override.

use super::*;

#[test]
fn camera_automation_overrides_only_effective_power() {
    let key = "raw:046d:c900:ff43:0202:serial:glow";
    let mut config = Config::default();
    config.set_light(
        key,
        LightSettings {
            enabled: true,
            auto_camera: true,
            brightness_percent: 65,
            temperature_kelvin: Some(4600),
            color: None,
        },
    );
    let mut orch = orchestrator(config);

    orch.set_camera_active(false);
    assert_eq!(
        orch.effective_light_settings(key).map(|light| (
            light.enabled,
            light.brightness_percent,
            light.temperature_kelvin
        )),
        Some((false, 65, Some(4600)))
    );

    orch.set_camera_active(true);
    assert_eq!(
        orch.effective_light_settings(key).map(|light| (
            light.enabled,
            light.brightness_percent,
            light.temperature_kelvin
        )),
        Some((true, 65, Some(4600)))
    );
}

#[test]
fn manual_camera_light_override_is_transient() {
    let key = "raw:046d:c900:ff43:0202:serial:glow";
    let route = DeviceRoute::Bolt {
        receiver_uid: "AA00".to_string(),
        slot: 1,
    };
    let mut config = Config::default();
    config.set_light(
        key,
        LightSettings {
            enabled: true,
            auto_camera: true,
            brightness_percent: 65,
            temperature_kelvin: Some(4600),
            color: None,
        },
    );
    let mut orch = orchestrator(config);
    orch.set_camera_active(true);
    let mut device = dev(key, 1, true);
    device.light_capabilities = Some(LightCapabilities {
        power: true,
        ..LightCapabilities::default()
    });
    orch.devices.push(AgentDevice {
        config_key: key.to_string(),
        route: Some(route.clone()),
        ..device
    });

    assert!(orch.set_manual_light_power(&route, false));
    assert_eq!(
        orch.effective_light_settings(key)
            .map(|light| light.enabled),
        Some(false)
    );

    orch.devices.clear();
    orch.set_camera_active(false);
    orch.set_camera_active(true);
    assert_eq!(
        orch.effective_light_settings(key)
            .map(|light| light.enabled),
        Some(true)
    );
}

#[test]
fn config_reload_keeps_manual_override_for_parameter_edits() {
    let key = "raw:046d:c900:ff43:0202:serial:glow";
    let mut config = Config::default();
    config.set_light(
        key,
        LightSettings {
            enabled: false,
            auto_camera: true,
            brightness_percent: 65,
            temperature_kelvin: Some(4600),
            color: None,
        },
    );
    let mut orch = orchestrator(config.clone());
    orch.set_camera_active(false);
    assert!(
        orch.camera_automation
            .set_manual_power(key.to_string(), true)
    );

    let mut updated = config;
    updated.set_light(
        key,
        LightSettings {
            enabled: false,
            auto_camera: true,
            brightness_percent: 80,
            temperature_kelvin: Some(6500),
            color: None,
        },
    );
    orch.reload_config(updated);

    assert_eq!(
        orch.effective_light_settings(key).map(|light| (
            light.enabled,
            light.brightness_percent,
            light.temperature_kelvin
        )),
        Some((true, 80, Some(6500)))
    );
    assert_eq!(orch.camera_automation.override_for(key), Some(true));
}

#[test]
fn camera_policy_is_inert_when_the_host_cannot_observe_camera_use() {
    let key = "raw:046d:c900:ff43:0202:serial:glow";
    let route = DeviceRoute::Bolt {
        receiver_uid: "AA00".to_string(),
        slot: 1,
    };
    let mut config = Config::default();
    config.set_light(
        key,
        LightSettings {
            enabled: true,
            auto_camera: true,
            brightness_percent: 65,
            temperature_kelvin: Some(4600),
            color: None,
        },
    );
    let mut orch = orchestrator(config).with_camera_automation(false);

    assert_eq!(
        orch.effective_light_settings(key)
            .map(|light| light.enabled),
        Some(true),
        "a camera-linked light keeps its saved power without a provider"
    );
    assert!(!orch.camera_automation.is_available());
    assert!(!orch.set_manual_light_power(&route, false));

    orch.set_camera_active(true);
    assert_eq!(
        orch.camera_automation.active(),
        None,
        "no camera transition is applied without a provider"
    );
}

#[test]
fn config_reload_clears_override_when_camera_mode_changes() {
    let key = "raw:046d:c900:ff43:0202:serial:glow";
    let mut config = Config::default();
    config.set_light(
        key,
        LightSettings {
            enabled: true,
            auto_camera: true,
            brightness_percent: 65,
            temperature_kelvin: Some(4600),
            color: None,
        },
    );
    let mut orch = orchestrator(config.clone());
    assert!(
        orch.camera_automation
            .set_manual_power(key.to_string(), false)
    );

    let mut updated = config;
    updated.set_light(
        key,
        LightSettings {
            enabled: true,
            auto_camera: false,
            brightness_percent: 65,
            temperature_kelvin: Some(4600),
            color: None,
        },
    );
    orch.reload_config(updated);

    assert_eq!(orch.camera_automation.override_for(key), None);
    assert_eq!(
        orch.effective_light_settings(key)
            .map(|light| light.enabled),
        Some(true)
    );
}

#[test]
fn unavailable_camera_button_power_survives_reload_and_reconnect() {
    use openlogi_core::device::LightState;
    use openlogi_hid::{LightChange, LightControls};

    let key = "raw:046d:c900:ff43:0202:serial:glow";
    let route = DeviceRoute::Bolt {
        receiver_uid: "AA00".to_string(),
        slot: 1,
    };
    let capabilities = LightCapabilities {
        power: true,
        ..LightCapabilities::default()
    };
    let saved = LightSettings {
        enabled: true,
        auto_camera: true,
        brightness_percent: 65,
        temperature_kelvin: Some(4600),
        color: None,
    };
    let mut config = Config::default();
    config.set_light(key, saved);
    let mut orch = orchestrator(config.clone()).with_camera_automation(false);
    let mut device = dev(key, 1, true);
    device.light_capabilities = Some(capabilities);
    orch.devices.push(device);

    // The user turns the light off on the light itself. With no camera
    // provider this is an ordinary manual change, not a camera override.
    orch.light_changed(
        &route,
        LightChange {
            state: LightState {
                capabilities,
                on: false,
                brightness: None,
                temperature_kelvin: None,
                brightness_limit: None,
            },
            on_light: LightControls {
                power: true,
                ..LightControls::default()
            },
        },
    );

    assert_eq!(
        orch.lights_changed_on_light
            .get(key)
            .and_then(|changed| changed.enabled),
        Some(false),
        "button power is recorded as a change on the light"
    );
    assert_eq!(
        orch.camera_automation.override_for(key),
        None,
        "an unavailable camera policy holds no override"
    );
    assert_eq!(
        orch.effective_light_settings(key)
            .map(|light| light.enabled),
        Some(false),
        "the reconnect write keeps the button choice"
    );

    let mut updated = config;
    updated.set_light(
        key,
        LightSettings {
            brightness_percent: 80,
            ..saved
        },
    );
    let writes = orch.replace_config(updated);
    assert!(
        writes.iter().all(|write| !write.light.enabled),
        "a brightness-only reload must not write the saved on value: {writes:?}"
    );
}
