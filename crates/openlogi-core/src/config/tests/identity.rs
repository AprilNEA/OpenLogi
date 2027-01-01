use super::*;
use crate::device::UnitId;

#[test]
fn device_identity_roundtrips_and_is_iterable() {
    use crate::device::{Capabilities, DeviceKind};

    let mut cfg = Config::default();
    let mouse = DeviceIdentity {
        display_name: "MX Master 3S".to_string(),
        model_info: None,
        codename: None,
        kind: DeviceKind::Mouse,
        capabilities: Capabilities {
            buttons: true,
            pointer: true,
            hires_wheel: true,
            dpi_gestures: true,
            ..Capabilities::default()
        },
        light_capabilities: None,
        driver_id: None,
        registry_model_id: None,
    };
    cfg.edit_device(&ConfigKey::legacy_model("2b034"), |device| {
        device.set_identity(mouse.clone());
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b034"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::BrowserBack));
    });

    let parsed = write_and_read(&cfg);
    assert_eq!(
        parsed
            .device(&ConfigKey::legacy_model("2b034"))
            .identity
            .as_ref(),
        Some(&mouse)
    );
    assert_eq!(
        parsed
            .device(&ConfigKey::legacy_model("absent"))
            .identity
            .as_ref(),
        None
    );
    assert_eq!(
        parsed
            .device(&ConfigKey::legacy_model("2b034"))
            .bindings
            .get(&ButtonId::Back),
        Some(&Binding::Single(Action::BrowserBack)),
        "identity must coexist with bindings on the same device block"
    );
    assert_eq!(
        parsed
            .known_identities()
            .map(|(key, identity)| (key.as_str(), identity))
            .collect::<Vec<_>>(),
        vec![("2b034", &mouse)]
    );
}

#[test]
fn custom_device_name_roundtrips_without_changing_model_identity() {
    use crate::device::{Capabilities, DeviceKind};

    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("receiver:test:slot:1"), |device| {
        device.set_identity(DeviceIdentity {
            display_name: "MX Master 4".into(),
            model_info: None,
            codename: None,
            kind: DeviceKind::Mouse,
            capabilities: Capabilities::default(),
            light_capabilities: None,
            driver_id: None,
            registry_model_id: None,
        });
    });
    config.edit_device(&ConfigKey::legacy_model("receiver:test:slot:1"), |device| {
        device.custom_name = Some("Office".into());
    });

    let parsed = write_and_read(&config);

    assert_eq!(
        parsed
            .device(&ConfigKey::legacy_model("receiver:test:slot:1"))
            .custom_name
            .as_deref(),
        Some("Office")
    );
    assert_eq!(
        parsed
            .device(&ConfigKey::legacy_model("receiver:test:slot:1"))
            .identity
            .as_ref()
            .map(|identity| identity.display_name.as_str()),
        Some("MX Master 4")
    );
}

#[test]
fn persisted_identity_strips_per_unit_identifiers() {
    use crate::device::{Capabilities, DeviceKind, DeviceModelInfo, DeviceTransports};

    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("receiver:test:slot:1"), |device| {
        device.set_identity(DeviceIdentity {
            display_name: "Mouse".into(),
            model_info: Some(DeviceModelInfo {
                entity_count: 1,
                serial_number: Some("private-serial".into()),
                unit_id: [1, 2, 3, 4].into(),
                transports: DeviceTransports::default(),
                model_ids: [0xb034, 0, 0],
                extended_model_id: 2,
            }),
            codename: None,
            kind: DeviceKind::Mouse,
            capabilities: Capabilities::default(),
            light_capabilities: None,
            driver_id: None,
            registry_model_id: None,
        });
    });
    let model = config
        .device(&ConfigKey::legacy_model("receiver:test:slot:1"))
        .identity
        .as_ref()
        .and_then(|identity| identity.model_info.as_ref())
        .expect("model info");
    assert_eq!(model.serial_number, None);
    assert_eq!(model.unit_id, UnitId::UNKNOWN);
}
