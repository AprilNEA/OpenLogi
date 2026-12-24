//! A mouse's virtual gamepad: the option a haptic mouse offers, the card the
//! controller gets, and the settings its page writes into the mouse's entry.

use openlogi_core::binding::{ButtonId, GamepadButton, VIRTUAL_GAMEPAD_SUPPORTED};

use super::*;

fn haptic_mouse() -> DeviceInventory {
    let mut inventory = direct_inventory([0xa3, 0x93, 0xca, 0xe0]);
    if let Some(capabilities) = inventory.paired[0].capabilities.as_mut() {
        capabilities.haptic_feedback = true;
    }
    inventory
}

fn virtual_gamepad_index(state: &AppState) -> Option<usize> {
    state
        .devices
        .records
        .iter()
        .position(|record| record.virtual_gamepad_of() == Some(KNOWN_MOUSE_KEY))
}

#[test]
fn only_a_mouse_with_a_haptic_motor_offers_a_virtual_gamepad() {
    assert_eq!(
        state_with_a_known_mouse().current_virtual_gamepad_option(),
        None
    );

    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[haptic_mouse()],
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });
    assert_eq!(state.current_virtual_gamepad_option(), Some(false));
}

/// Switching the option on lists a controller beside the mouse; its page
/// writes the mouse's button map, and switching off takes the card away.
#[test]
fn a_virtual_gamepad_is_listed_while_its_mouse_switches_it_on() {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let inventories = [haptic_mouse()];
    let mut state = AppState::new(Sources {
        inventories: &inventories,
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });

    let _ = state.commit_virtual_gamepad(true);
    assert_eq!(state.current_virtual_gamepad_option(), Some(true));
    let _ = state.refresh_inventories(&inventories, &[], &resolver, &[]);
    let listed = virtual_gamepad_index(&state);
    if !VIRTUAL_GAMEPAD_SUPPORTED {
        assert_eq!(listed, None, "this platform creates no controller");
        return;
    }
    let pad = listed.expect("the controller is listed");
    let record = &state.devices.records[pad];
    assert_eq!(record.kind, DeviceKind::Gamepad);
    assert!(record.is_online(), "the pad lives as long as the agent");
    let mouse_record = state
        .devices
        .records
        .iter()
        .find(|record| record.config_key == KNOWN_MOUSE_KEY)
        .expect("the mouse is listed");
    assert_ne!(
        record.device_key(),
        mouse_record.device_key(),
        "per-device state never mistakes the pad for its mouse"
    );

    let _ = state.select_device(pad);
    let _ = state.commit_gamepad_button(ButtonId::Back, Some(GamepadButton::A));
    let _ = state.commit_gamepad_rumble(false);
    let settings = state.config.gamepad_settings(KNOWN_MOUSE_KEY);
    assert_eq!(
        settings.buttons.get(&ButtonId::Back),
        Some(&GamepadButton::A)
    );
    assert!(!settings.rumble);
    let current = state.current_gamepad().expect("the pad is selected");
    assert_eq!(
        current.mouse.map(|mouse| mouse.config_key.as_str()),
        Some(KNOWN_MOUSE_KEY)
    );

    let mouse = state
        .devices
        .records
        .iter()
        .position(|record| record.config_key == KNOWN_MOUSE_KEY)
        .expect("the mouse is listed");
    let _ = state.select_device(mouse);
    let _ = state.commit_virtual_gamepad(false);
    let _ = state.refresh_inventories(&inventories, &[], &resolver, &[]);
    assert_eq!(virtual_gamepad_index(&state), None);
}

fn status_with_pads(virtual_gamepads: Vec<String>) -> openlogi_ipc::AgentStatus {
    openlogi_ipc::AgentStatus {
        accessibility_granted: true,
        hook_installed: true,
        launch_at_login: false,
        inventory: openlogi_ipc::InventoryHealth::Ready,
        protocol_version: openlogi_ipc::PROTOCOL_VERSION,
        agent_version: "gamepad-test".to_owned(),
        input_monitoring_granted: true,
        hid_open_failures: false,
        secure_input: openlogi_ipc::SecureInput::Off,
        virtual_keyboard: openlogi_ipc::VirtualKeyboardStatus::Unsupported,
        virtual_gamepads,
    }
}

/// A controller the agent could not create (no `/dev/uinput` access, or a
/// macOS build without the entitlement) stays listed, so its settings stay
/// reachable, but shows offline instead of claiming a device exists.
#[test]
fn a_virtual_gamepad_the_agent_did_not_create_shows_offline() {
    if !VIRTUAL_GAMEPAD_SUPPORTED {
        return;
    }
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let inventories = [haptic_mouse()];
    let mut state = AppState::new(Sources {
        inventories: &inventories,
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });
    let _ = state.commit_virtual_gamepad(true);

    let _ = state.set_agent_link(crate::state::AgentLink::Ready(status_with_pads(Vec::new())));
    let _ = state.refresh_inventories(&inventories, &[], &resolver, &[]);
    let pad = virtual_gamepad_index(&state).expect("the controller stays listed");
    assert!(!state.devices.records[pad].is_online());

    let _ = state.set_agent_link(crate::state::AgentLink::Ready(status_with_pads(vec![
        KNOWN_MOUSE_KEY.to_owned(),
    ])));
    let _ = state.refresh_inventories(&inventories, &[], &resolver, &[]);
    let pad = virtual_gamepad_index(&state).expect("the controller is listed");
    assert!(state.devices.records[pad].is_online());
}
