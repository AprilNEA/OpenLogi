use super::*;

#[test]
fn gui_state_saves_and_clears_supported_wheel_resolution() {
    let mut config = Config::default();
    assert!(set_scroll_resolution_if_supported(
        &mut config,
        &ConfigKey::legacy_model("mouse"),
        true,
        Some(ScrollResolution::Low),
    ));
    assert_eq!(
        config
            .device(&ConfigKey::legacy_model("mouse"))
            .scroll_resolution,
        Some(ScrollResolution::Low)
    );

    assert!(set_scroll_resolution_if_supported(
        &mut config,
        &ConfigKey::legacy_model("mouse"),
        true,
        None,
    ));
    assert_eq!(
        config
            .device(&ConfigKey::legacy_model("mouse"))
            .scroll_resolution,
        None
    );
}

#[test]
fn gui_state_ignores_unsupported_wheel_resolution() {
    let mut config = Config::default();
    assert!(!set_scroll_resolution_if_supported(
        &mut config,
        &ConfigKey::legacy_model("mouse"),
        false,
        Some(ScrollResolution::High),
    ));
    assert_eq!(
        config
            .device(&ConfigKey::legacy_model("mouse"))
            .scroll_resolution,
        None
    );
}
