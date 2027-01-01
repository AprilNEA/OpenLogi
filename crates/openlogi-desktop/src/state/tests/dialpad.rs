//! The MX Creative Console's per-device settings the Keys view shows: which
//! device is the dialpad, and the keypad's LCD brightness, key faces and
//! live keys.

use super::*;
use crate::services::ipc::Command;
use openlogi_core::config::DeviceIdentity;
use openlogi_core::device_order::PhysicalDeviceKey;

/// A state whose one device is the MX Creative Dialpad, reached directly
/// over Bluetooth.
pub(crate) fn dialpad_state() -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    dialpad_state_on(
        ReceiverInfo {
            name: "MX Creative Dialpad".to_string(),
            vendor_id: 0x046d,
            product_id: 0xbc00,
            unique_id: None,
        },
        openlogi_core::hid::DIRECT_DEVICE_INDEX,
        None,
        Some([0xbc00, 0, 0]),
    )
}

/// [`dialpad_state`], for a dialpad in `slot` of `receiver` that reports
/// `wpid`, and `model_ids` when its probe read them.
fn dialpad_state_on(
    receiver: ReceiverInfo,
    slot: u8,
    wpid: Option<u16>,
    model_ids: Option<[u16; 3]>,
) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let inventory = DeviceInventory {
        receiver,
        paired: vec![PairedDevice {
            slot,
            codename: Some("MX Creative Dialpad".to_string()),
            wpid,
            kind: DeviceKind::Dialpad,
            online: true,
            battery: None,
            model_info: model_ids.map(|model_ids| DeviceModelInfo {
                entity_count: 3,
                serial_number: Some("DIALPAD-0001".to_string()),
                unit_id: [0x4f, 0x4c, 0x44, 0x04].into(),
                transports: DeviceTransports::default(),
                model_ids,
                extended_model_id: 0,
            }),
            capabilities: Some(Capabilities::presumed_from_kind(DeviceKind::Dialpad)),
            settings_revision: 0,
            hidpp10: false,
        }],
    };
    let resolver = AssetResolver::new();
    let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[inventory],
        ..Sources::in_memory(Config::default(), &resolver, commands)
    });
    (state, receiver)
}

fn reloads(receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> usize {
    std::iter::from_fn(|| receiver.try_recv().ok())
        .filter(|command| matches!(command, Command::ReloadConfig(_)))
        .count()
}

#[test]
fn the_dialpad_is_the_dialpad_and_the_keypad_is_not() {
    let (dialpad, _commands) = dialpad_state();
    assert_eq!(dialpad.current_record().unwrap().kind, DeviceKind::Dialpad);
    assert_eq!(
        dialpad.current_dialpad().map(|dialpad| dialpad.name),
        Some("MX Creative Dialpad")
    );
    assert_eq!(dialpad.current_keypad(), None);

    let (keypad, _commands) = super::keypad_pages::keypad_state();
    assert_eq!(keypad.current_dialpad(), None);
}

/// A dialpad paired to a Bolt receiver: its route names a slot, not a
/// product, so its wireless PID or the model IDs it reported name it, as they
/// name its kind in the inventory. Awake, a slot whose probe read no model
/// IDs still has its wireless PID; asleep, it has only its model IDs.
#[test]
fn a_dialpad_on_a_bolt_receiver_is_the_dialpad() {
    for (wpid, model_ids) in [
        (Some(0xbc00), Some([0xbc00, 0, 0])),
        (Some(0xbc00), None),
        (None, Some([0xbc00, 0, 0])),
    ] {
        let (state, _commands) = dialpad_state_on(
            ReceiverInfo {
                name: "Logi Bolt Receiver".to_string(),
                vendor_id: 0x046d,
                product_id: 0xc548,
                unique_id: Some("AABBCC".into()),
            },
            3,
            wpid,
            model_ids,
        );
        assert_eq!(
            state.current_record().unwrap().route,
            Some(openlogi_core::hid::DeviceRoute::Bolt {
                receiver_uid: "AABBCC".into(),
                slot: 3,
            })
        );
        assert_eq!(
            state.current_dialpad().map(|dialpad| dialpad.name),
            Some("MX Creative Dialpad"),
            "wireless PID {wpid:04x?}, model IDs {model_ids:04x?}"
        );
    }
}

/// A sleeping dialpad has no live route; the route its saved entry records
/// still names it, so its dial, roller, and keys stay bindable.
#[test]
fn an_offline_dialpad_is_still_the_dialpad() {
    let offline = |route_key: &str| {
        let mut config = Config::default();
        let canonical = PhysicalDeviceKey::parse("serial:dialpad-0001").unwrap();
        config.edit_device(&canonical.clone().into(), |device| {
            device.set_identity(DeviceIdentity {
                display_name: "MX Creative Dialpad".to_string(),
                kind: DeviceKind::Dialpad,
                capabilities: Capabilities::presumed_from_kind(DeviceKind::Dialpad),
                light_capabilities: None,
                model_info: None,
                codename: None,
                driver_id: None,
                registry_model_id: None,
            });
        });
        assert!(config.adopt_route(&canonical, route_key, None));
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        AppState::new(Sources::in_memory(config, &AssetResolver::new(), commands))
    };

    let state = offline("direct:046d:bc00");
    assert_eq!(state.current_record().unwrap().route, None);
    assert_eq!(
        state.current_dialpad().map(|dialpad| dialpad.name),
        Some("MX Creative Dialpad")
    );
    assert_eq!(offline("direct:046d:c548").current_dialpad(), None);
}

/// Turning a key live, or back, changes what it runs: the cached bindings the
/// Action tab reads follow at once, not only after a reselection.
#[test]
fn live_toggle_refreshes_key_action_panel() {
    use openlogi_core::binding::{Action, GridKey, GridSlot, KeypadPage};
    use openlogi_core::config::{LiveKey, LiveSource};

    let (mut state, _receiver) = super::keypad_pages::keypad_state();
    let slot = GridSlot {
        page: KeypadPage::FIRST,
        key: GridKey::Middle,
    };
    let button = ButtonId::Grid(slot);
    let _ = state.commit_binding(button, Action::Copy);
    assert_eq!(state.button_bindings().get(&button), Some(&Action::Copy));

    let _ = state.commit_live_key(slot, Some(LiveKey::new(LiveSource::Clock)));
    let shown = state.button_bindings().get(&button).cloned();
    assert!(
        shown == Some(Action::ActivateLiveKey(button)),
        "the panel shows the live key's activation, got {shown:?}"
    );

    let _ = state.commit_live_key(slot, None);
    assert_eq!(
        state.button_bindings().get(&button),
        Some(&Action::Copy),
        "a plain key shows its own binding again"
    );
}

/// A key face is saved per grid key and page; restyling it the same way
/// writes nothing, and resetting it to the default removes the entry.
#[test]
fn a_key_face_saves_per_key_and_page_and_resets_away() {
    use openlogi_core::binding::{GridKey, GridSlot, KeypadPage};
    use openlogi_core::config::KeyFaceStyle;

    let (mut state, mut receiver) = super::keypad_pages::keypad_state();
    let record = state.current_record().unwrap().clone();
    let slot = GridSlot {
        page: KeypadPage::FIRST,
        key: GridKey::TopLeft,
    };
    assert!(state.current_key_face(slot).is_default());
    let _ = reloads(&mut receiver);

    let style = KeyFaceStyle {
        label: Some("Export\nPNG".into()),
        background: Some(openlogi_core::color::Rgb::new(0x20, 0x40, 0x80)),
        ..KeyFaceStyle::default()
    };
    let events = state.commit_key_face(slot, style.clone());

    assert_eq!(
        events,
        [StateEvent::DeviceConfigChanged(record.device_key())]
    );
    assert_eq!(state.current_key_face(slot), style);
    assert!(
        state
            .current_key_face(GridSlot {
                key: GridKey::Middle,
                ..slot
            })
            .is_default(),
        "another key keeps its own face"
    );
    assert_eq!(reloads(&mut receiver), 1, "the agent repaints the key");

    let _ = state.commit_key_face(slot, style);
    assert_eq!(
        reloads(&mut receiver),
        0,
        "an unchanged face writes nothing"
    );

    let _ = state.commit_key_face(slot, KeyFaceStyle::default());
    assert!(state.current_key_face(slot).is_default());
    assert_eq!(
        state
            .config
            .device(&record.config_key)
            .key_face_in_profile(ButtonId::Grid(slot), None),
        None,
        "a default face leaves no entry behind"
    );
    assert_eq!(reloads(&mut receiver), 1);
}

/// With an app profile open, the Keys tab edits that profile's faces: the
/// face saves under the app, the device-wide face stays, and a key the app
/// rebinds shows its new action's icon until the app gives it a face.
#[test]
fn a_key_face_edited_in_an_app_profile_stays_in_that_profile() {
    use openlogi_core::binding::{Action, GridKey, GridSlot, KeypadPage};
    use openlogi_core::config::KeyFaceStyle;

    let (mut state, mut receiver) = super::keypad_pages::keypad_state();
    let key = state
        .current_record()
        .and_then(DeviceRecord::persistent_config_key)
        .unwrap()
        .to_owned();
    let slot = GridSlot {
        page: KeypadPage::FIRST,
        key: GridKey::BottomRight,
    };
    let labelled = |label: &str| KeyFaceStyle {
        label: Some(label.into()),
        ..KeyFaceStyle::default()
    };
    let _ = state.commit_key_face(slot, labelled("Next tab"));
    let app = "com.anthropic.claudefordesktop";
    let _ = state.set_editing_app(Some(app.into()));
    assert_eq!(
        state.current_key_face(slot),
        labelled("Next tab"),
        "inherited"
    );
    let _ = reloads(&mut receiver);

    let _ = state.commit_key_face(slot, labelled("Best\nPractices"));
    assert_eq!(state.current_key_face(slot), labelled("Best\nPractices"));
    assert_eq!(reloads(&mut receiver), 1, "the agent repaints the key");
    assert_eq!(
        state
            .config
            .device(&key)
            .key_face_in_profile(ButtonId::Grid(slot), None),
        Some(&labelled("Next tab")),
        "the device-wide face is untouched"
    );
    assert!(
        state.app_profiles().any(|(saved, _)| saved.as_str() == app),
        "a profile that only styles keys is listed"
    );

    let _ = state.commit_key_face(slot, KeyFaceStyle::default());
    assert_eq!(state.current_key_face(slot), labelled("Next tab"));
    state.config.edit(|config| {
        config.edit_device(&key, |device| {
            device.set_per_app_binding(&app.into(), ButtonId::Grid(slot), Some(Action::Undo));
        });
    });
    assert!(
        state.current_key_face(slot).is_default(),
        "a rebound key shows its new action, not the old label"
    );

    let _ = state.set_editing_app(None);
    assert_eq!(state.current_key_face(slot), labelled("Next tab"));
}

/// A live key is saved per grid key: making it live has the agent reload,
/// the same live key again writes nothing, and `None` makes it a plain key
/// again without leaving an entry behind.
#[test]
fn a_live_key_saves_once_and_turns_back_into_a_plain_key() {
    use openlogi_core::binding::{GridKey, GridSlot, KeypadPage};
    use openlogi_core::config::{LiveKey, LiveSource};

    let (mut state, mut receiver) = super::keypad_pages::keypad_state();
    let record = state.current_record().unwrap().clone();
    let slot = GridSlot {
        page: KeypadPage::FIRST,
        key: GridKey::Middle,
    };
    assert_eq!(state.current_live_key(slot), None);
    let _ = reloads(&mut receiver);

    let clock = LiveKey::new(LiveSource::Clock);
    let events = state.commit_live_key(slot, Some(clock.clone()));
    assert_eq!(events, [StateEvent::BindingsChanged(record.device_key())]);
    assert_eq!(state.current_live_key(slot), Some(clock.clone()));
    assert_eq!(reloads(&mut receiver), 1, "the agent starts the live key");

    let _ = state.commit_live_key(slot, Some(clock));
    assert_eq!(reloads(&mut receiver), 0, "an unchanged key writes nothing");

    let _ = state.commit_live_key(slot, None);
    assert_eq!(state.current_live_key(slot), None);
    assert!(
        state.config.devices[&record.config_key]
            .live_keys
            .is_empty(),
        "a plain key leaves no entry behind"
    );
    assert_eq!(reloads(&mut receiver), 1);
}

/// An exact app profile that only holds a face runs the app instead of a less
/// specific profile with bindings. Adding or removing that face switches the
/// profile, and the cached bindings follow at once.
#[test]
fn face_profile_changes_refresh_binding_projections() {
    use openlogi_core::binding::{Action, Binding, GridKey, GridSlot, KeypadPage};
    use openlogi_core::config::KeyFaceStyle;

    let (mut state, _receiver) = super::keypad_pages::keypad_state();
    let key = state
        .current_record()
        .and_then(DeviceRecord::persistent_config_key)
        .unwrap()
        .to_owned();
    let slot = GridSlot {
        page: KeypadPage::FIRST,
        key: GridKey::Middle,
    };
    let button = ButtonId::Grid(slot);
    state.config.edit(|config| {
        config.edit_device(&key, |device| {
            device.bindings.insert(button, Binding::Single(Action::Cut));
            device.set_per_app_binding(&"exe:editor.exe".into(), button, Some(Action::Copy));
        });
    });
    let _ = state.set_editing_app(Some(r"c:\tools\editor.exe".into()));
    assert_eq!(state.button_bindings()[&button], Action::Copy);

    let face = KeyFaceStyle {
        label: Some("Cut".into()),
        ..KeyFaceStyle::default()
    };
    let _ = state.commit_key_face(slot, face);
    assert_eq!(state.button_bindings()[&button], Action::Cut);

    let _ = state.commit_key_face(slot, KeyFaceStyle::default());
    assert_eq!(state.button_bindings()[&button], Action::Copy);
}
