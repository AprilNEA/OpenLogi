use super::*;

#[test]
fn gui_state_saves_and_clears_supported_wheel_resolution() {
    let mut inventory = direct_inventory([1, 2, 3, 4].into());
    inventory.paired[0]
        .capabilities
        .as_mut()
        .unwrap()
        .hires_wheel = true;
    let (mut state, _receiver) = state_with_inventory(Config::default(), &[inventory]);
    let _ = state.commit_scroll_resolution(Some(ScrollResolution::Low));
    assert_eq!(
        state.current_scroll_resolution(),
        Some(ScrollResolution::Low)
    );

    let _ = state.commit_scroll_resolution(None);
    assert_eq!(state.current_scroll_resolution(), None);
}

#[test]
fn gui_state_ignores_unsupported_wheel_resolution() {
    let mut inventory = direct_inventory([1, 2, 3, 4].into());
    inventory.paired[0]
        .capabilities
        .as_mut()
        .unwrap()
        .hires_wheel = false;
    let (mut state, _receiver) = state_with_inventory(Config::default(), &[inventory]);
    let _ = state.commit_scroll_resolution(Some(ScrollResolution::High));
    assert_eq!(state.current_scroll_resolution(), None);
}

#[test]
fn gui_edits_replace_existing_connection_overrides() {
    use openlogi_core::config::{LinkConfig, LinkOverrides, SmartShift};

    let mut inventory = direct_inventory([1, 2, 3, 4].into());
    let capabilities = inventory.paired[0].capabilities.as_mut().unwrap();
    capabilities.hires_wheel = true;
    capabilities.scroll_inversion = true;
    let (mut state, _receiver) = state_with_inventory(Config::default(), &[inventory]);
    let record = state.current_record().unwrap();
    let key = record.config_key.clone();
    let route = record.route_key.clone();
    let smartshift = SmartShiftStatus {
        mode: SmartShiftMode::Free,
        auto_disengage: SmartShiftAutoDisengage::Permanent,
        tunable_torque: None,
    };
    state.config.edit(|config| {
        config.edit_device(&key, |device| {
            device.links.insert(
                route.clone(),
                LinkConfig {
                    overrides: LinkOverrides {
                        invert_scroll: Some(true),
                        scroll_resolution: Some(ScrollResolution::Low),
                        lighting: Some(Lighting {
                            enabled: false,
                            ..Lighting::default()
                        }),
                        smartshift: Some(SmartShift::from(SmartShiftStatus {
                            mode: SmartShiftMode::Ratchet,
                            ..smartshift
                        })),
                        ..LinkOverrides::default()
                    },
                    ..LinkConfig::default()
                },
            );
        });
    });
    assert!(state.current_invert_scroll());
    let _ = state.commit_invert_scroll(false);
    assert!(!state.current_invert_scroll());
    let _ = state.commit_scroll_resolution(Some(ScrollResolution::High));
    assert_eq!(
        state.current_scroll_resolution(),
        Some(ScrollResolution::High)
    );
    let _ = state.commit_lighting(Lighting::default());
    assert_eq!(state.lighting(), Lighting::default());
    let _ = state.commit_smartshift(smartshift);
    assert_eq!(
        state.config.device(&key).effective_smartshift(&route),
        Some(SmartShift::from(smartshift))
    );
    assert!(state.config.device(&key).links[&route].overrides.is_empty());
}
