use openlogi_core::hid::PointerSpeed;
use openlogi_hid::DpiTarget;

use super::super::devices::{assignments_changed, saved_speed};
use super::*;
use crate::pointer_speed::{PrecisionPress, SavedSpeed, SpeedTarget};

fn speed(raw: u16) -> PointerSpeed {
    PointerSpeed::try_new(raw).expect("a speed in range")
}

fn scaled_mouse() -> AgentDevice {
    let mut device = dev("a", 1, true);
    device.capabilities = Some(Capabilities {
        pointer_scaling: true,
        ..Capabilities::default()
    });
    device
}

fn dpi_mouse() -> AgentDevice {
    let mut device = dev("a", 1, true);
    device.capabilities = Some(Capabilities {
        pointer: true,
        ..Capabilities::default()
    });
    device
}

fn orchestrator_in_precision(config: Config) -> Orchestrator {
    orchestrator_with_precision_on(config, scaled_mouse())
}

fn orchestrator_with_precision_on(config: Config, mouse: AgentDevice) -> Orchestrator {
    let mut orch = orchestrator(config);
    orch.devices = vec![mouse];
    orch.publish_device_runtime();
    let (on, _) = orch
        .shared
        .pointer_speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("a")),
            PrecisionPress::Assigned,
        )
        .expect("an online mouse whose speed OpenLogi sets");
    assert!(on);
    orch
}

#[test]
fn saved_speed_follows_the_speed_feature_and_the_saved_value() {
    let mut config = Config::default();
    let mut device = scaled_mouse();
    assert_eq!(
        saved_speed(&config, &device),
        Some(SavedSpeed::Scaled(None))
    );
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.pointer_speed = Some(speed(0x0180));
    });
    assert_eq!(
        saved_speed(&config, &device),
        Some(SavedSpeed::Scaled(Some(speed(0x0180))))
    );

    // Sensor DPI sets the speed of a DPI mouse, even with `0x2205`.
    device.capabilities = Some(Capabilities {
        pointer: true,
        pointer_scaling: true,
        ..Capabilities::default()
    });
    assert_eq!(saved_speed(&config, &device), Some(SavedSpeed::Dpi(None)));
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.dpi = Some(Dpi::new(1600));
    });
    assert_eq!(
        saved_speed(&config, &device),
        Some(SavedSpeed::Dpi(Some(Dpi::new(1600))))
    );

    device.capabilities = Some(Capabilities::default());
    assert_eq!(saved_speed(&config, &device), None);
    device.capabilities = None;
    assert_eq!(saved_speed(&config, &device), None);
}

#[test]
fn assignments_change_with_bindings_but_not_with_other_settings() {
    let mut previous = Config::default();
    previous.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::PreviousDesktop));
    });

    let mut same = previous.clone();
    same.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.dpi_presets = vec![Dpi::new(800), Dpi::new(1600)];
    });
    assert!(!assignments_changed(
        &previous,
        &same,
        &ConfigKey::legacy_model("a")
    ));
    assert!(!assignments_changed(
        &previous,
        &previous,
        &ConfigKey::legacy_model("absent")
    ));
    let mut created = Config::default();
    created.edit_device(&ConfigKey::legacy_model("b"), |device| {
        device.dpi_presets = vec![Dpi::new(800)];
    });
    assert!(!assignments_changed(
        &Config::default(),
        &created,
        &ConfigKey::legacy_model("b")
    ));

    let mut rebound = previous.clone();
    rebound.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::TogglePrecisionMode));
    });
    assert!(assignments_changed(
        &previous,
        &rebound,
        &ConfigKey::legacy_model("a")
    ));

    let mut per_app = previous.clone();
    per_app.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.set_per_app_binding(&"browser".into(), ButtonId::Back, Some(Action::BrowserBack));
    });
    assert!(assignments_changed(
        &previous,
        &per_app,
        &ConfigKey::legacy_model("a")
    ));

    assert!(assignments_changed(
        &Config::default(),
        &previous,
        &ConfigKey::legacy_model("a")
    ));
}

#[test]
fn a_reload_that_rebinds_a_button_ends_precision_mode() {
    let orch_config = Config::default();
    let mut orch = orchestrator_in_precision(orch_config.clone());

    let mut rebound = orch_config;
    rebound.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::PreviousDesktop));
    });
    orch.replace_config(rebound);

    assert!(
        !orch
            .shared
            .pointer_speeds
            .precision(&ConfigKey::legacy_model("a"))
    );
}

#[test]
fn an_unrelated_reload_keeps_precision_mode() {
    let config = Config::default();
    let mut orch = orchestrator_in_precision(config.clone());

    let mut presets = config;
    presets.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.dpi_presets = vec![Dpi::new(800), Dpi::new(1600)];
    });
    orch.replace_config(presets);

    assert!(
        orch.shared
            .pointer_speeds
            .precision(&ConfigKey::legacy_model("a"))
    );
}

#[test]
fn a_reload_ends_precision_mode_on_a_mouse_that_is_offline() {
    let config = Config::default();
    let mut orch = orchestrator_in_precision(config.clone());
    orch.devices[0].online = false;
    orch.publish_device_runtime();

    let mut rebound = config;
    rebound.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::PreviousDesktop));
    });
    orch.replace_config(rebound);

    assert!(
        !orch
            .shared
            .pointer_speeds
            .precision(&ConfigKey::legacy_model("a"))
    );
    let route = orch.devices[0].route.clone().expect("a route");
    let write = orch
        .shared
        .pointer_speeds
        .reapply(
            &ConfigKey::legacy_model("a"),
            &route,
            SavedSpeed::Scaled(None),
        )
        .expect("a write owed to the reconnect");
    assert_eq!(write.target, SpeedTarget::Scaled(PointerSpeed::DEFAULT));
}

#[test]
fn a_reload_with_a_new_speed_ends_precision_mode() {
    let config = Config::default();
    let mut orch = orchestrator_in_precision(config.clone());

    let mut faster = config;
    faster.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.pointer_speed = Some(speed(0x0200));
    });
    orch.replace_config(faster);

    assert!(
        !orch
            .shared
            .pointer_speeds
            .precision(&ConfigKey::legacy_model("a"))
    );
}

/// The reconnect writes the lowest DPI again, not the saved one.
#[tokio::test]
async fn a_dpi_mouse_that_reconnects_in_precision_mode_is_known_to_be_at_its_lowest_dpi() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.dpi = Some(Dpi::new(1600));
    });
    let mouse = dpi_mouse();
    let orch = orchestrator_with_precision_on(config, dpi_mouse());
    orch.rebuild();
    crate::test_support::publish_dpi_mouse(
        &orch.shared.channel_registry,
        mouse.route.clone().unwrap(),
        || true,
    )
    .await;

    orch.reapply_volatile_settings(&mouse, &[dpi_mouse()]);

    let route = mouse.route.clone().unwrap();
    let sensor = || orch.shared.sensor_dpis.get(&route);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while sensor() != Some(Dpi::new(800)) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the lowest DPI lands");
}

#[test]
fn a_mouse_not_yet_probed_has_no_precision_mode() {
    let mut orch = orchestrator(Config::default());
    orch.devices = vec![dev("a", 1, true)];
    orch.publish_device_runtime();

    assert!(
        orch.shared
            .pointer_speeds
            .toggle_precision(
                Some(&ConfigKey::legacy_model("a")),
                PrecisionPress::Assigned
            )
            .is_none()
    );
}

#[test]
fn a_reload_with_a_new_dpi_ends_precision_mode_on_a_dpi_mouse() {
    let config = Config::default();
    let mut orch = orchestrator_with_precision_on(config.clone(), dpi_mouse());

    let mut faster = config;
    faster.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.dpi = Some(Dpi::new(1600));
    });
    orch.replace_config(faster);

    assert!(
        !orch
            .shared
            .pointer_speeds
            .precision(&ConfigKey::legacy_model("a"))
    );
}

#[test]
fn an_offline_dpi_mouse_whose_mode_a_reload_ends_reconnects_at_its_default_dpi() {
    let config = Config::default();
    let mut orch = orchestrator_with_precision_on(config.clone(), dpi_mouse());
    orch.devices[0].online = false;
    orch.publish_device_runtime();

    let mut rebound = config;
    rebound.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::PreviousDesktop));
    });
    orch.replace_config(rebound);

    assert!(
        !orch
            .shared
            .pointer_speeds
            .precision(&ConfigKey::legacy_model("a"))
    );
    let route = orch.devices[0].route.clone().expect("a route");
    let write = orch
        .shared
        .pointer_speeds
        .reapply(&ConfigKey::legacy_model("a"), &route, SavedSpeed::Dpi(None))
        .expect("a write owed to the reconnect");
    assert_eq!(write.target, SpeedTarget::Dpi(DpiTarget::Default));
}
