use std::collections::BTreeMap;

use super::*;
use crate::binding::{
    Action, ActionRingSlot, Binding, ButtonId, GestureDirection, KeyMacro, LongPressBinding,
    RingAction,
};
use crate::config::{KeyTrigger, MacroLibraryError, MacroUse, MacroUseControl};

const DEVICE: &str = "unit:6be9d300";
const APP: &str = r"c:\tools\editor.exe";

fn key_macro(text: &str) -> KeyMacro {
    text.parse().expect("valid macro")
}

fn saved(name: &str) -> Action {
    Action::SavedMacro(name.to_string())
}

fn trigger() -> KeyTrigger {
    "f5".parse().expect("valid trigger")
}

/// A config whose library holds `Greet`, bound in every kind of place a
/// config stores an action.
fn bound_everywhere() -> Config {
    let mut config = Config::default();
    config
        .save_macro(None, "Greet", key_macro("tap H\ntap I"))
        .expect("saved");
    config.set_binding(DEVICE, ButtonId::Back, Binding::Single(saved("Greet")));
    config.set_binding(
        DEVICE,
        ButtonId::Forward,
        Binding::LongPress(LongPressBinding::new(Action::Copy, saved("Greet"))),
    );
    config.set_binding(
        DEVICE,
        ButtonId::GestureButton,
        Binding::Gesture(BTreeMap::from([
            (GestureDirection::Click, Action::Paste),
            (GestureDirection::Up, saved("Greet")),
        ])),
    );
    config.set_per_app_binding(DEVICE, APP, ButtonId::MiddleClick, Some(saved("Greet")));
    config.set_gshift_binding(DEVICE, ButtonId::Back, Some(saved("Greet")));
    config.set_keyboard_binding(trigger(), Some(saved("Greet")));
    let device = config.devices.get_mut(DEVICE).expect("device entry");
    device.action_ring.default.set_action(
        ActionRingSlot::Top,
        Some(RingAction::new(saved("Greet")).expect("a saved macro is a ring action")),
    );
    config
}

fn on_device(control: MacroUseControl) -> MacroUse {
    MacroUse {
        device: Some(DEVICE.to_string()),
        app: None,
        control,
    }
}

#[test]
fn the_library_and_its_bindings_round_trip() {
    let config = bound_everywhere();
    let loaded = write_and_read(&config);
    assert_eq!(loaded.saved_macros(), config.saved_macros());
    assert_eq!(
        loaded.saved_macros()["Greet"].source(),
        "tap H\ntap I",
        "a saved macro is stored as its text"
    );
    assert_eq!(loaded.macro_uses("Greet"), config.macro_uses("Greet"));
}

#[test]
fn every_place_a_saved_macro_is_bound_is_listed_once() {
    let config = bound_everywhere();
    let uses = config.macro_uses("Greet");
    for expected in [
        on_device(MacroUseControl::Button(ButtonId::Back)),
        on_device(MacroUseControl::Button(ButtonId::Forward)),
        on_device(MacroUseControl::Button(ButtonId::GestureButton)),
        on_device(MacroUseControl::GShift(ButtonId::Back)),
        on_device(MacroUseControl::RingSlot(ActionRingSlot::Top)),
        MacroUse {
            device: Some(DEVICE.to_string()),
            app: Some(APP.to_string()),
            control: MacroUseControl::Button(ButtonId::MiddleClick),
        },
        MacroUse {
            device: None,
            app: None,
            control: MacroUseControl::Key(trigger()),
        },
    ] {
        assert!(uses.contains(&expected), "missing {expected:?} in {uses:?}");
    }
    assert_eq!(uses.len(), 7);
    assert!(config.macro_uses("Other").is_empty());
}

#[test]
fn editing_a_saved_macro_changes_only_its_text() {
    let mut config = bound_everywhere();
    let before = config.macro_uses("Greet");
    config
        .save_macro(Some("Greet"), "Greet", key_macro("tap Y\ntap O"))
        .expect("saved");
    assert_eq!(config.saved_macros()["Greet"].source(), "tap Y\ntap O");
    assert_eq!(config.macro_uses("Greet"), before);
}

#[test]
fn renaming_a_saved_macro_follows_it_in_every_binding() {
    let mut config = bound_everywhere();
    let before = config.macro_uses("Greet");
    config
        .save_macro(Some("Greet"), "  Hello  ", key_macro("tap H\ntap I"))
        .expect("renamed");
    assert!(!config.saved_macros().contains_key("Greet"));
    assert!(config.saved_macros().contains_key("Hello"), "name trimmed");
    assert!(config.macro_uses("Greet").is_empty());
    assert_eq!(config.macro_uses("Hello"), before);
    // The other arms of the shaped bindings are untouched.
    let bindings = config.stored_bindings(DEVICE);
    assert_eq!(
        bindings.get(&ButtonId::Forward),
        Some(&Binding::LongPress(LongPressBinding::new(
            Action::Copy,
            saved("Hello")
        )))
    );
    // The renamed config still loads.
    let loaded = write_and_read(&config);
    assert_eq!(loaded.macro_uses("Hello"), before);
}

#[test]
fn deleting_a_saved_macro_unbinds_everything_that_played_it() {
    let mut config = bound_everywhere();
    assert!(config.remove_macro("Greet"));
    assert!(config.saved_macros().is_empty());
    assert!(config.macro_uses("Greet").is_empty());

    let bindings = config.stored_bindings(DEVICE);
    assert_eq!(
        bindings.get(&ButtonId::Back),
        None,
        "a button that was the macro goes back to its default"
    );
    assert_eq!(
        bindings.get(&ButtonId::Forward),
        Some(&Binding::LongPress(LongPressBinding::new(
            Action::Copy,
            Action::None
        ))),
        "one arm of a shaped binding is cleared; the other stays"
    );
    assert_eq!(
        bindings.get(&ButtonId::GestureButton),
        Some(&Binding::Gesture(BTreeMap::from([
            (GestureDirection::Click, Action::Paste),
            (GestureDirection::Up, Action::None),
        ])))
    );
    let device = &config.devices[DEVICE];
    assert!(device.per_app_bindings.is_empty());
    assert!(device.gshift_bindings.is_empty());
    assert!(
        !device
            .action_ring
            .default
            .slots
            .contains_key(&ActionRingSlot::Top)
    );
    assert!(config.keyboard_bindings().is_empty());

    assert!(!config.remove_macro("Greet"), "already gone");
    write_and_read(&config);
}

#[test]
fn unusable_names_are_refused_and_change_nothing() {
    let mut config = bound_everywhere();
    config
        .save_macro(None, "Other", key_macro("tap O"))
        .expect("saved");
    let before = config.saved_macros().clone();

    assert_eq!(
        config.save_macro(None, "   ", key_macro("tap A")),
        Err(MacroLibraryError::EmptyName)
    );
    assert_eq!(
        config.save_macro(None, &"x".repeat(61), key_macro("tap A")),
        Err(MacroLibraryError::NameTooLong)
    );
    assert_eq!(
        config.save_macro(None, "Greet", key_macro("tap A")),
        Err(MacroLibraryError::NameTaken("Greet".into()))
    );
    assert_eq!(
        config.save_macro(Some("Greet"), "Other", key_macro("tap A")),
        Err(MacroLibraryError::NameTaken("Other".into()))
    );
    assert_eq!(
        config.save_macro(Some("Gone"), "Fresh", key_macro("tap A")),
        Err(MacroLibraryError::Missing("Gone".into()))
    );
    assert_eq!(config.saved_macros(), &before);
    assert_eq!(config.macro_uses("Greet").len(), 7);
}

#[test]
fn a_binding_to_a_macro_the_library_lacks_still_loads() {
    // A hand edit can remove a macro and leave its binding; the binding then
    // plays nothing rather than failing the whole file.
    let mut config = Config::default();
    config.set_binding(DEVICE, ButtonId::Back, Binding::Single(saved("Gone")));
    let loaded = write_and_read(&config);
    assert_eq!(
        loaded.stored_bindings(DEVICE).get(&ButtonId::Back),
        Some(&Binding::Single(saved("Gone")))
    );
}

#[test]
fn an_added_macro_never_replaces_one_already_saved() {
    let mut config = bound_everywhere();
    assert_eq!(
        config.add_macro("Fresh", key_macro("tap F")),
        Ok("Fresh".to_string())
    );
    assert_eq!(
        config.add_macro(" Greet ", key_macro("tap G")),
        Ok("Greet (2)".to_string())
    );
    assert_eq!(
        config.add_macro("Greet", key_macro("tap X")),
        Ok("Greet (3)".to_string())
    );
    assert_eq!(config.saved_macros()["Greet"].source(), "tap H\ntap I");
    assert_eq!(config.saved_macros()["Greet (2)"].source(), "tap G");
    assert_eq!(
        config.add_macro("", key_macro("tap A")),
        Err(MacroLibraryError::EmptyName)
    );
    // A name with no room left for the suffix is refused, not truncated.
    config
        .save_macro(None, &"n".repeat(60), key_macro("tap N"))
        .expect("saved");
    assert_eq!(
        config.add_macro(&"n".repeat(60), key_macro("tap N")),
        Err(MacroLibraryError::NameTooLong)
    );
}

/// The library is an optional addition: a config that uses none of it is
/// written without it, under the same schema version an older build reads,
/// and a file of that version loads whether or not it holds macros.
#[test]
fn optional_macros_preserve_schema_compatibility() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");

    let mut plain = Config::default();
    plain.set_binding(DEVICE, ButtonId::Back, Binding::Single(Action::Copy));
    plain.save_to_path(&path).expect("save");
    let written = std::fs::read_to_string(&path).expect("read");
    assert!(written.contains("schema_version = 11"), "{written}");
    assert!(!written.contains("macros"), "{written}");
    assert!(!written.contains("Macro"), "{written}");

    // A version 11 file from a build without the library loads with none.
    std::fs::write(&path, "schema_version = 11\n").expect("write");
    let loaded = Config::load_from_path(&path).expect("a v11 file without macros loads");
    assert!(loaded.saved_macros().is_empty());

    // The same version carries the library when there is one.
    std::fs::write(
        &path,
        "schema_version = 11\n\n[macros]\nGreet = \"tap H\"\n",
    )
    .expect("write");
    let loaded = Config::load_from_path(&path).expect("a v11 file with macros loads");
    assert_eq!(loaded.saved_macros()["Greet"].source(), "tap H");
    assert_eq!(write_and_read(&loaded).schema_version, 11);
}
