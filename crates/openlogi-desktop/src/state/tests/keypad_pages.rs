//! Keypad binding pages: the page count is a per-device config fact the
//! Keys view grows and shrinks, and shrinking takes the removed page's grid
//! bindings with it.

use super::*;
use crate::services::ipc::Command;
use openlogi_core::binding::{Cid, GridKey, GridSlot, KeypadPage};
use openlogi_core::config::DeviceIdentity;
use openlogi_core::device_order::PhysicalDeviceKey;

pub(crate) fn keypad_state() -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    numpad_state(
        ReceiverInfo {
            name: "MX Creative Keypad".to_string(),
            vendor_id: 0x046d,
            product_id: 0xc354,
            unique_id: None,
        },
        openlogi_core::hid::DIRECT_DEVICE_INDEX,
    )
}

/// A state whose one device is a number pad reached through `receiver` at
/// `slot` — the MX Creative Keypad's own direct node, or any other.
fn numpad_state(
    receiver: ReceiverInfo,
    slot: u8,
) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let inventory = DeviceInventory {
        receiver,
        paired: vec![PairedDevice {
            slot,
            codename: Some("MX Creative Keypad".to_string()),
            wpid: None,
            kind: DeviceKind::Numpad,
            online: true,
            battery: None,
            model_info: Some(DeviceModelInfo {
                entity_count: 4,
                serial_number: Some("KEYPAD-0001".to_string()),
                unit_id: [0x4f, 0x4c, 0x44, 0x03],
                transports: DeviceTransports::default(),
                model_ids: [0xc354, 0, 0],
                extended_model_id: 0,
            }),
            capabilities: Some(Capabilities::presumed_from_kind(DeviceKind::Numpad)),
            settings_revision: 0,
            hidpp10: false,
        }],
    };
    let resolver = AssetResolver::new();
    let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[inventory],
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });
    (state, receiver)
}

fn page(number: u8) -> KeypadPage {
    KeypadPage::new(number).unwrap()
}

fn slot(number: u8, key: GridKey) -> ButtonId {
    ButtonId::Grid(GridSlot {
        page: page(number),
        key,
    })
}

#[test]
fn package_import_activates_and_removes_the_temporary_copy() {
    use openlogi_core::config::KeypadProfileMetadata;

    let (mut state, _commands) = keypad_state();
    let key = state.current_record().unwrap().device_key();
    let button = slot(1, GridKey::TopLeft);
    let _ = state.commit_binding(button, Action::Copy);
    let package = state
        .keypad_export_snapshot(&key)
        .unwrap()
        .export_active(
            &key,
            None,
            KeypadProfileMetadata {
                name: "Community".to_string(),
                author: Some("Tester".to_string()),
                description: None,
            },
        )
        .unwrap();
    let _ = state.commit_binding(button, Action::Undo);

    let (_, imported) = state.import_and_activate_keypad_profile(&key, &package);
    imported.unwrap();
    assert_eq!(state.keypad_key_actions()[&button], Action::Copy);
    assert!(state.keypad_profile_library().unwrap().is_empty());
}

#[test]
fn import_review_shows_exact_actions_and_live_pages_that_would_be_pruned() {
    use openlogi_core::config::KeypadProfileMetadata;

    let (mut state, _commands) = keypad_state();
    let key = state.current_record().unwrap().device_key();
    let button = slot(1, GridKey::TopLeft);
    let _ = state.commit_binding(button, Action::RunShellCommand("echo review".to_string()));
    let package = state
        .keypad_export_snapshot(&key)
        .unwrap()
        .export_active(
            &key,
            None,
            KeypadProfileMetadata {
                name: "Community".to_string(),
                author: None,
                description: None,
            },
        )
        .unwrap();

    let review = state.keypad_import_review(&key, &package).unwrap();
    assert!(review.pruned_pages.is_empty());
    assert!(
        review
            .bindings
            .iter()
            .any(|(_, line)| line.contains("RunShellCommand") && line.contains("echo review")),
        "the confirmation must include the exact payload: {:?}",
        review.bindings
    );

    let _ = state.commit_keypad_pages(page(2));
    let removed = slot(2, GridKey::TopRight);
    let _ = state.commit_binding(removed, Action::Copy);
    let review = state.keypad_import_review(&key, &package).unwrap();
    assert_eq!(review.pruned_pages, [page(2)]);
}

#[test]
fn active_profile_follows_an_image_only_executable_override() {
    use openlogi_core::config::KeyImageSource;

    let (mut state, _commands) = keypad_state();
    let button = slot(1, GridKey::Middle);
    let _ = state.commit_binding(button, Action::Copy);
    let _ = state.set_foreground(ForegroundApps {
        current: None,
        recent: vec![app(r"c:\apps\editor.exe", "Editor")],
    });
    let _ = state.set_editing_app(Some("exe:editor.exe".into()));
    let image = KeyImageSource::Custom("images/editor.png".into());
    let _ = state.commit_keypad_key_image(button, Some(image));
    let _ = state.set_editing_app(None);
    assert_eq!(state.active_profile_name(), Some("Editor"));

    let _ = state.set_editing_app(Some("exe:editor.exe".into()));
    let _ = state.commit_keypad_key_image(button, None);
    assert_eq!(state.active_profile_name(), None);
}

#[test]
fn keypad_image_commits_follow_the_exact_open_profile() {
    use openlogi_core::config::KeyImageSource;

    let (mut state, _commands) = keypad_state();
    let key = state
        .current_record()
        .and_then(DeviceRecord::persistent_config_key)
        .unwrap()
        .to_string();
    let button = slot(1, GridKey::Middle);
    let default = KeyImageSource::Custom("images/default.png".into());
    state.config.edit(|config| {
        config.set_key_image_source(&key, None, button, Some(default.clone()));
    });

    let _ = state.set_editing_app(Some("app:zoom".into()));
    assert_eq!(state.keypad_key_image_source(button), default);
    assert_eq!(state.stored_keypad_key_image_source(button), None);

    let _ = state.commit_keypad_key_image(button, Some(KeyImageSource::ActionIcon));
    assert_eq!(
        state.keypad_key_image_source(button),
        KeyImageSource::ActionIcon
    );
    assert_eq!(
        state.stored_keypad_key_image_source(button),
        Some(KeyImageSource::ActionIcon)
    );

    let _ = state.commit_keypad_key_image(button, None);
    assert_eq!(state.keypad_key_image_source(button), default);
    assert_eq!(state.stored_keypad_key_image_source(button), None);

    let zoom = KeyImageSource::Custom("images/zoom.png".into());
    let _ = state.commit_keypad_key_image(button, Some(zoom.clone()));
    assert_eq!(state.keypad_key_image_source(button), zoom);
    assert_eq!(state.editing_app_override_count(), 1);
    assert_eq!(
        state
            .app_profiles()
            .find(|(app, _)| *app == "app:zoom")
            .map(|(_, count)| count),
        Some(1),
        "an image-only app profile counts as one override"
    );
    let _ = state.set_editing_app(None);
    assert_eq!(state.keypad_key_image_source(button), default);
}

/// The keypad's grid and paging keys are its identity, not every number
/// pad's: one paired to a receiver reports the same kind but is not it.
#[test]
fn only_the_known_keypad_is_a_keypad() {
    let (keypad, _commands) = keypad_state();
    assert_eq!(keypad.current_record().unwrap().kind, DeviceKind::Numpad);
    assert_eq!(
        keypad.current_keypad().map(|keypad| keypad.name),
        Some("MX Creative Keypad")
    );

    let (numpad, _commands) = numpad_state(
        ReceiverInfo {
            name: "Bolt Receiver".to_string(),
            vendor_id: 0x046d,
            product_id: 0xc548,
            unique_id: Some("BOLT-0001".to_string()),
        },
        1,
    );
    assert_eq!(numpad.current_record().unwrap().kind, DeviceKind::Numpad);
    assert_eq!(numpad.current_keypad(), None);
}

/// A state whose one device is an unplugged number pad, saved under its
/// serial with the route it was last reached on.
fn offline_numpad_state(route_key: &str) -> AppState {
    let mut config = Config::ephemeral();
    config.set_device_identity(
        "serial:keypad-0001",
        DeviceIdentity {
            display_name: "MX Creative Keypad".to_string(),
            kind: DeviceKind::Numpad,
            capabilities: Capabilities::presumed_from_kind(DeviceKind::Numpad),
            light_capabilities: None,
            model_info: None,
            codename: None,
            driver_id: None,
            registry_model_id: None,
        },
    );
    let canonical = PhysicalDeviceKey::parse("serial:keypad-0001").unwrap();
    assert!(config.adopt_route(&canonical, route_key, None));
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    AppState::new(Sources::in_memory(config, &AssetResolver::new(), commands))
}

/// Unplugged, the keypad has no live route, but its saved entry still says
/// it was reached as that keypad: it keeps its keys and app profiles rather
/// than falling back to a keyboard's F-row.
#[test]
fn an_unplugged_keypad_is_still_the_keypad() {
    let state = offline_numpad_state("direct:046d:c354");
    let record = state.current_record().unwrap();
    assert!(!record.is_online());
    assert_eq!(record.route, None);
    assert_eq!(
        state.current_keypad().map(|keypad| keypad.name),
        Some("MX Creative Keypad")
    );

    let other = offline_numpad_state("direct:046d:c548");
    assert_eq!(other.current_keypad(), None);
}

#[test]
fn adding_pages_persists_and_seeds_the_paging_buttons() {
    let (mut state, mut receiver) = keypad_state();
    assert_eq!(state.current_keypad_pages(), page(1));
    let right = ButtonId::Control(Cid::RIGHT_PAGING);
    assert!(!state.button_bindings().contains_key(&right));

    let events = state.commit_keypad_pages(page(3));

    let key = state.current_record().unwrap().device_key();
    assert_eq!(events, [StateEvent::BindingsChanged(key)]);
    assert_eq!(state.current_keypad_pages(), page(3));
    // More than one page: the paging buttons now page, visibly.
    assert_eq!(
        state.button_bindings().get(&right),
        Some(&Action::NextKeypadPage)
    );
    assert!(
        std::iter::from_fn(|| receiver.try_recv().ok())
            .any(|command| matches!(command, Command::ReloadConfig(_))),
        "the agent reloads the new page count"
    );
}

#[test]
fn removing_a_page_drops_its_bindings_and_keeps_the_rest() {
    let (mut state, _receiver) = keypad_state();
    let _ = state.commit_keypad_pages(page(2));
    let _ = state.commit_binding(slot(1, GridKey::Middle), Action::Copy);
    let _ = state.commit_binding(slot(2, GridKey::Middle), Action::Paste);

    let _ = state.commit_keypad_pages(page(1));

    assert_eq!(state.current_keypad_pages(), page(1));
    assert_eq!(
        state.button_bindings().get(&slot(1, GridKey::Middle)),
        Some(&Action::Copy)
    );
    assert!(
        !state
            .button_bindings()
            .contains_key(&slot(2, GridKey::Middle))
    );
    // Back to one page: nothing to page through, the buttons go native.
    assert!(
        !state
            .button_bindings()
            .contains_key(&ButtonId::Control(Cid::LEFT_PAGING))
    );
}

#[test]
fn an_app_profile_binds_keypad_keys_over_default() {
    let (mut state, _receiver) = keypad_state();
    assert!(state.current_device_is_persistent());
    let _ = state.commit_keypad_pages(page(2));
    let _ = state.commit_binding(slot(2, GridKey::Middle), Action::Copy);

    let _ = state.set_editing_app(Some("com.adobe.Photoshop".into()));
    assert_eq!(
        state.button_bindings().get(&slot(2, GridKey::Middle)),
        Some(&Action::Copy),
        "an app profile inherits Default's keys"
    );
    let _ = state.commit_binding(slot(2, GridKey::Middle), Action::Paste);
    assert_eq!(
        state.button_bindings().get(&slot(2, GridKey::Middle)),
        Some(&Action::Paste)
    );
    assert_eq!(state.app_profiles().count(), 1);

    let _ = state.set_editing_app(None);
    assert_eq!(
        state.button_bindings().get(&slot(2, GridKey::Middle)),
        Some(&Action::Copy),
        "Default keeps its own key"
    );
}

#[test]
fn a_page_bound_only_in_an_app_profile_still_counts_as_bound() {
    let (mut state, _receiver) = keypad_state();
    let _ = state.commit_keypad_pages(page(2));
    assert!(!state.current_keypad_page_binds(page(2)));

    let _ = state.set_editing_app(Some("com.adobe.Photoshop".into()));
    let _ = state.commit_binding(slot(2, GridKey::TopLeft), Action::Cut);
    let _ = state.set_editing_app(None);

    // Default binds nothing there, yet removing page 2 would drop the app's key.
    assert!(state.current_keypad_page_binds(page(2)));
}
