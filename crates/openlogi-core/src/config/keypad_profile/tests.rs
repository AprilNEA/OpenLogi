use std::collections::BTreeMap;

use openlogi_device_registry::keypad::KEYPADS;

use super::*;
use crate::binding::{GridKey, GridSlot};
use crate::config::DeviceConfig;
use crate::device_order::PhysicalDeviceKey;

fn grid(page: u8, key: GridKey) -> ButtonId {
    ButtonId::Grid(GridSlot {
        page: KeypadPage::new(page).expect("valid test page"),
        key,
    })
}

fn profile(name: &str, app: Option<&str>, pages: u8) -> StoredKeypadProfile {
    StoredKeypadProfile {
        metadata: KeypadProfileMetadata {
            name: name.to_string(),
            author: None,
            description: None,
        },
        model: "mx-creative-keypad".to_string(),
        geometry_version: 2,
        app: app.map(str::to_string),
        pages: KeypadPage::new(pages).expect("valid test page"),
        bindings: BTreeMap::from([(grid(1, GridKey::TopLeft), Action::Copy)]),
        images: BTreeMap::from([(
            grid(1, GridKey::TopLeft),
            KeyImageSource::Custom("images/keypad/test.png".into()),
        )]),
    }
}

fn keypad() -> &'static KeypadDescriptor {
    KEYPADS.first().expect("MX Creative Keypad descriptor")
}

#[test]
fn stored_profiles_round_trip_and_allow_duplicate_display_names() {
    let device = DeviceConfig {
        keypad_profiles: BTreeMap::from([
            ("first".to_string(), profile("Same name", None, 1)),
            (
                "second".to_string(),
                profile("Same name", Some("app:editor"), 2),
            ),
        ]),
        ..DeviceConfig::default()
    };
    let encoded = toml::to_string(&device).expect("serialize profiles");
    let decoded: DeviceConfig = toml::from_str(&encoded).expect("deserialize profiles");
    assert_eq!(decoded, device);
}

#[test]
fn serde_rejects_duplicate_button_aliases_and_invalid_profile_shapes() {
    let duplicate = r#"
        model = "mx-creative-keypad"
        geometry_version = 2
        pages = 2
        [metadata]
        name = "Duplicate"
        [bindings]
        "page2:gridTopLeft" = "Copy"
        "page02:gridTopLeft" = "Paste"
    "#;
    let error =
        toml::from_str::<StoredKeypadProfile>(duplicate).expect_err("alias collision must fail");
    assert!(error.to_string().contains("same control"), "{error}");

    let mut non_keypad = profile("Bad button", None, 1);
    non_keypad.bindings.insert(ButtonId::Back, Action::Copy);
    assert!(non_keypad.validation_error().is_some());

    let mut beyond_pages = profile("Bad page", None, 1);
    beyond_pages
        .bindings
        .insert(grid(2, GridKey::TopLeft), Action::Copy);
    assert!(beyond_pages.validation_error().is_some());

    let mut unsafe_image = profile("Bad path", None, 1);
    unsafe_image.images.insert(
        grid(1, GridKey::TopLeft),
        KeyImageSource::Custom("../outside.png".into()),
    );
    assert!(unsafe_image.validation_error().is_some());
}

#[test]
fn activation_is_explicit_and_preserves_non_keypad_and_inactive_profiles() {
    let app = "com.example.Editor";
    let mut target = profile("Target", Some(app), 1);
    target
        .bindings
        .insert(grid(1, GridKey::TopMiddle), Action::Paste);
    let mut inactive = profile("Inactive", Some("app:other"), 2);
    inactive
        .bindings
        .insert(grid(2, GridKey::BottomRight), Action::Undo);
    let mut device = DeviceConfig {
        keypad_pages: KeypadPage::new(2).expect("second page"),
        keypad_profiles: BTreeMap::from([
            ("target".to_string(), target.clone()),
            ("inactive".to_string(), inactive.clone()),
        ]),
        ..DeviceConfig::default()
    };
    device
        .bindings
        .insert(ButtonId::Back, Binding::Single(Action::MouseBack));
    device
        .bindings
        .insert(grid(2, GridKey::TopLeft), Binding::Single(Action::Redo));
    device.per_app_bindings.insert(
        app.to_string(),
        BTreeMap::from([
            (ButtonId::Back, Action::Redo),
            (grid(1, GridKey::TopLeft), Action::Undo),
        ]),
    );
    device.key_images.insert(
        ButtonId::Back,
        KeyImageSource::Custom("images/mouse/back.png".into()),
    );
    let mut config = Config {
        devices: BTreeMap::from([("keypad".to_string(), device)]),
        ..Config::default()
    };

    config
        .activate_keypad_profile("keypad", keypad(), "target")
        .expect("activate app profile");
    let device = &config.devices["keypad"];
    assert_eq!(device.keypad_pages, KeypadPage::FIRST);
    assert_eq!(
        device.per_app_bindings[app].get(&ButtonId::Back),
        Some(&Action::Redo)
    );
    assert_eq!(
        device.per_app_bindings[app].get(&grid(1, GridKey::TopLeft)),
        Some(&Action::Copy)
    );
    assert_eq!(
        device.bindings.get(&ButtonId::Back),
        Some(&Binding::Single(Action::MouseBack))
    );
    assert!(!device.bindings.contains_key(&grid(2, GridKey::TopLeft)));
    assert_eq!(
        device.key_images.get(&ButtonId::Back),
        Some(&KeyImageSource::Custom("images/mouse/back.png".into()))
    );
    assert_eq!(device.keypad_profiles["inactive"], inactive);

    target.app = None;
    config
        .devices
        .get_mut("keypad")
        .expect("device")
        .keypad_profiles
        .insert("target".to_string(), target);
    config
        .activate_keypad_profile("keypad", keypad(), "target")
        .expect("activate default profile");
    let device = &config.devices["keypad"];
    assert_eq!(
        device.bindings.get(&grid(1, GridKey::TopLeft)),
        Some(&Binding::Single(Action::Copy))
    );
    assert_eq!(
        device.bindings.get(&ButtonId::Back),
        Some(&Binding::Single(Action::MouseBack))
    );
}

#[test]
fn activation_pruning_restores_alias_fallback_and_preserves_inactive_profiles() {
    let exact = "com.example.editor";
    let alias = "app:editor";
    let kept = grid(1, GridKey::TopLeft);
    let removed = grid(2, GridKey::TopLeft);
    let target = profile("Target", Some("com.example.target"), 1);
    let mut config = Config {
        apps: toml::from_str(
            r#"
            [editor]
            macos = "com.example.editor"
            linux = "com.example.editor"
            windows = "com.example.editor"
            "#,
        )
        .expect("valid aliases"),
        devices: BTreeMap::from([(
            "keypad".to_string(),
            DeviceConfig {
                keypad_pages: KeypadPage::new(2).expect("second page"),
                keypad_profiles: BTreeMap::from([("target".to_string(), target.clone())]),
                ..DeviceConfig::default()
            },
        )]),
        ..Config::default()
    };
    config.set_binding("keypad", kept, Binding::Single(Action::BrowserBack));
    config.set_key_image_source(
        "keypad",
        None,
        kept,
        Some(KeyImageSource::Custom("images/default.png".into())),
    );
    config.set_per_app_binding("keypad", exact, removed, Some(Action::Redo));
    config.set_per_app_binding("keypad", alias, kept, Some(Action::Undo));
    config.set_key_image_source(
        "keypad",
        Some(exact),
        removed,
        Some(KeyImageSource::Custom("images/exact.png".into())),
    );
    config.set_key_image_source(
        "keypad",
        Some(alias),
        kept,
        Some(KeyImageSource::Custom("images/alias.png".into())),
    );

    config
        .activate_keypad_profile("keypad", keypad(), "target")
        .expect("activate target profile");

    let device = &config.devices["keypad"];
    assert!(!device.per_app_bindings.contains_key(exact));
    assert!(!device.per_app_key_images.contains_key(exact));
    assert_eq!(device.keypad_profiles["target"], target);
    assert_eq!(config.app_profile_for("keypad", exact), Some(alias));
    assert_eq!(
        config.effective_bindings("keypad", Some(exact)).get(&kept),
        Some(&Binding::Single(Action::Undo))
    );
    assert_eq!(
        config.effective_key_image_source("keypad", Some(exact), kept),
        KeyImageSource::Custom("images/alias.png".into())
    );
}

#[test]
fn route_adoption_carries_the_inactive_library() {
    let route = "receiver:82839805:slot:1";
    let mut config = Config {
        devices: BTreeMap::from([(
            route.to_string(),
            DeviceConfig {
                keypad_profiles: BTreeMap::from([(
                    "library".to_string(),
                    profile("Library", None, 2),
                )]),
                ..DeviceConfig::default()
            },
        )]),
        ..Config::default()
    };
    let canonical = PhysicalDeviceKey::parse("unit:6be9d300").expect("valid key");
    assert!(config.adopt_route(&canonical, route, None));
    assert!(
        config.devices[canonical.as_str()]
            .keypad_profiles
            .contains_key("library")
    );
    assert!(!config.devices.contains_key(route));
}

#[cfg(feature = "fs")]
#[test]
fn config_save_load_preserves_library_and_rejects_undefined_inactive_aliases() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("config.toml");
    let mut config = Config::default();
    config.devices.insert(
        "keypad".to_string(),
        DeviceConfig {
            keypad_profiles: BTreeMap::from([("library".to_string(), profile("Library", None, 2))]),
            ..DeviceConfig::default()
        },
    );
    config.save_to_path(&path).expect("save library");
    let loaded = Config::load_from_path(&path).expect("load library");
    assert_eq!(
        loaded.devices["keypad"].keypad_profiles,
        config.devices["keypad"].keypad_profiles
    );

    config
        .devices
        .get_mut("keypad")
        .expect("device")
        .keypad_profiles
        .insert(
            "bad-alias".to_string(),
            profile("Bad alias", Some("app:missing"), 1),
        );
    config
        .save_to_path(&path)
        .expect("save invalid alias fixture");
    assert!(matches!(
        Config::load_from_path(&path),
        Err(crate::config::ConfigError::UndefinedAppAlias { key, .. }) if key == "app:missing"
    ));
}
