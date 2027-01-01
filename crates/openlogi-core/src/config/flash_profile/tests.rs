use super::*;

const KEY: &str = "receiver:C531:slot:1";

fn key() -> ConfigKey {
    ConfigKey::legacy_model(KEY)
}

fn single(action: Action) -> Binding {
    Binding::Single(action)
}

/// A config whose entry edits page 2 (G6 = Copy) and parks page 3 (G6 = Paste).
fn two_profiles() -> Config {
    let mut config = Config::default();
    config.select_flash_profile(&key(), 3);
    config.edit_device(&key(), |device| {
        device.bindings.insert(ButtonId::G6, single(Action::Paste));
    });
    config.select_flash_profile(&key(), 2);
    config.edit_device(&key(), |device| {
        device.bindings.insert(ButtonId::G6, single(Action::Copy));
    });
    config
}

fn g6(config: &Config, page: u8) -> Option<Binding> {
    config
        .flash_profile_config(&key(), page)
        .devices
        .get(KEY)?
        .bindings
        .get(&ButtonId::G6)
        .cloned()
}

#[test]
fn each_page_reads_its_own_bindings() {
    let config = two_profiles();
    assert_eq!(g6(&config, 2), Some(single(Action::Copy)));
    assert_eq!(g6(&config, 3), Some(single(Action::Paste)));
    assert_eq!(g6(&config, 4), None, "a profile never configured has none");
    assert_eq!(config.flash_profile_pages(&key()), BTreeSet::from([2, 3]));
}

#[test]
fn selecting_a_profile_moves_no_binding_between_profiles() {
    let mut config = two_profiles();
    assert!(config.select_flash_profile(&key(), 3));
    let device = &config.devices[KEY];
    assert_eq!(device.flash_page, Some(3));
    assert_eq!(
        device.bindings.get(&ButtonId::G6),
        Some(&single(Action::Paste))
    );
    assert_eq!(g6(&config, 2), Some(single(Action::Copy)));
    assert!(!config.select_flash_profile(&key(), 3), "already selected");
    // Selecting an unconfigured profile parks the edited one and edits none.
    assert!(config.select_flash_profile(&key(), 8));
    assert!(config.devices[KEY].bindings.is_empty());
    assert_eq!(config.flash_profile_pages(&key()), BTreeSet::from([2, 3]));
}

#[test]
fn maps_held_for_no_page_become_the_first_selected_profiles() {
    let mut config = Config::default();
    config.edit_device(&key(), |device| {
        device.bindings.insert(ButtonId::G7, single(Action::Copy));
    });
    assert!(
        config.flash_profile_pages(&key()).is_empty(),
        "untagged maps apply nowhere"
    );
    assert_eq!(
        config.flash_profile_config(&key(), 2).devices[KEY]
            .bindings
            .get(&ButtonId::G7),
        None
    );
    config.select_flash_profile(&key(), 2);
    assert_eq!(config.flash_profile_pages(&key()), BTreeSet::from([2]));
}

#[test]
fn a_copy_takes_the_source_profiles_bindings() {
    let mut config = two_profiles();
    // From the edited profile.
    assert!(config.copy_flash_profile(&key(), 2, 8));
    assert_eq!(g6(&config, 8), Some(single(Action::Copy)));
    // From a parked one, over what the target held.
    assert!(config.copy_flash_profile(&key(), 3, 8));
    assert_eq!(g6(&config, 8), Some(single(Action::Paste)));
    assert!(!config.copy_flash_profile(&key(), 3, 8), "nothing new");
    assert_eq!(
        g6(&config, 2),
        Some(single(Action::Copy)),
        "the source is untouched"
    );
    assert_eq!(g6(&config, 3), Some(single(Action::Paste)));
}

#[test]
fn per_profile_bindings_round_trip_through_toml() {
    let mut config = two_profiles();
    config.edit_device(&key(), |device| {
        device.set_per_app_binding(
            &"org.mozilla.firefox".into(),
            ButtonId::G6,
            Some(Action::Undo),
        );
    });
    let text = toml::to_string(&config.devices[KEY]).expect("serialize");
    let back: DeviceConfig = toml::from_str(&text).expect("parse");
    assert_eq!(back, config.devices[KEY]);
}

/// A file can name one page twice — held and parked, or parked twice. Each
/// page keeps one owner on load: the held maps, else the first parked entry.
#[test]
fn a_page_named_twice_keeps_one_owner_on_load() {
    let parked = |page, action| FlashProfileBindings {
        page,
        bindings: BTreeMap::from([(ButtonId::G6, single(action))]),
        per_app_bindings: BTreeMap::new(),
    };
    let written = DeviceConfig {
        flash_page: Some(2),
        bindings: BTreeMap::from([(ButtonId::G6, single(Action::Copy))]),
        flash_profiles: vec![
            parked(3, Action::Paste),
            parked(2, Action::Undo),
            parked(3, Action::Cut),
        ],
        ..DeviceConfig::default()
    };
    let text = toml::to_string(&written).expect("serialize");
    let device: DeviceConfig = toml::from_str(&text).expect("parse");
    let mut config = Config::default();
    config.devices.insert(key(), device);

    assert_eq!(config.devices[KEY].flash_profiles.len(), 1);
    assert_eq!(
        g6(&config, 2),
        Some(single(Action::Copy)),
        "the held maps own page 2"
    );
    assert_eq!(
        g6(&config, 3),
        Some(single(Action::Paste)),
        "the first entry owns page 3"
    );
    // Selecting page 3 and back loses nothing and duplicates nothing.
    assert!(config.select_flash_profile(&key(), 3));
    assert!(config.select_flash_profile(&key(), 2));
    assert_eq!(g6(&config, 2), Some(single(Action::Copy)));
    assert_eq!(g6(&config, 3), Some(single(Action::Paste)));
    assert_eq!(config.devices[KEY].flash_profiles.len(), 1);
}
