//! First-launch selection: the gallery's active device is persisted so the
//! agent, which falls back on its own enumeration order, remaps the same one.

use super::*;

#[test]
fn the_first_launch_persists_the_selected_device() {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[direct_inventory([0xa3, 0x93, 0xca, 0xe0])],
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });

    assert_eq!(state.config.selected_device(), Some(KNOWN_MOUSE_KEY));
}

#[test]
fn a_saved_selection_is_not_overwritten() {
    let resolver = AssetResolver::new();
    let mut config = Config::ephemeral();
    config.set_selected_device(Some("unit:01020304".into()));
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[direct_inventory([0xa3, 0x93, 0xca, 0xe0])],
        ..Sources::in_memory(config, &resolver, commands)
    });

    assert_eq!(state.config.selected_device(), Some("unit:01020304"));
}
