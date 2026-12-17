use openlogi_core::binding::{
    Action, ActionRingIcon, ButtonId, GestureDirection, GridKey, KNOWN_CONTROLS, KeyCombo,
};

use crate::features::mouse::thumbwheel::ThumbwheelPreset;
use crate::ui::action::localized_action_label;

/// Typed dynamic keys are the part catalog parity cannot inspect: a typo in
/// one of these methods compiles and renders the key at runtime. Resolve every
/// typed key against the English catalog, which also proves this binary loaded
/// the shared catalog at the expected relative path.
#[test]
fn typed_translation_keys_resolve() {
    let _locale = super::LOCALE_LOCK.lock();
    rust_i18n::set_locale("en");
    let covered = |key: &str| rust_i18n::t!(key) != key;
    assert!(covered("app.settings"), "desktop catalog is not wired up");

    for b in ButtonId::ALL
        .into_iter()
        .chain(KNOWN_CONTROLS.iter().map(|control| ButtonId::Control(control.id)))
        // A control with no catalog row resolves to the one generic key.
        .chain([ButtonId::control(0xffff)])
    {
        assert!(
            covered(b.translation_key()),
            "no catalog key for ButtonId::{b:?}"
        );
    }
    // Grid keys bind from config.toml before any GUI list exists; their
    // labels must still resolve the day a picker offers them.
    for key in GridKey::ALL {
        assert!(
            covered(key.translation_key()),
            "no catalog key for GridKey::{key:?}"
        );
    }
    for d in GestureDirection::ALL {
        assert!(
            covered(d.translation_key()),
            "no catalog key for GestureDirection::{d:?}"
        );
    }
    for a in Action::catalog() {
        let key = a
            .translation_key()
            .expect("every catalog action is payload-free");
        assert!(covered(key), "no catalog key for Action::{a:?}");
        assert!(
            covered(a.category().translation_key()),
            "no catalog key for {:?}",
            a.category()
        );
    }
    for icon in ActionRingIcon::ALL {
        assert!(
            covered(icon.translation_key()),
            "no catalog key for {icon:?}"
        );
    }
    for preset in ThumbwheelPreset::ALL {
        assert!(
            covered(preset.translation_key()),
            "no catalog key for {preset:?}"
        );
    }
}

/// Recorded chord actions carry a payload, so the typed-key sweep above cannot
/// reach their keys. Render the real labels in a translated locale instead: a
/// mistyped key or placeholder name would leave the key or a raw `%{…}` behind.
#[test]
fn chord_action_labels_resolve() {
    let _locale = super::LOCALE_LOCK.lock();
    let chord = |text: &str| -> KeyCombo { text.parse().expect("test shortcut must be valid") };
    let label = |action: Action| localized_action_label(&action).to_string();

    rust_i18n::set_locale("zh-CN");
    let hold = label(Action::HoldShortcut(chord("Cmd+Tab")));
    let switcher = label(Action::TapKeyHoldingModifiers(chord("Cmd+Tab")));
    let bare_key = label(Action::TapKeyHoldingModifiers(chord("F5")));
    let modifier = label(Action::HoldModifier(
        "Ctrl+Shift"
            .parse()
            .expect("test modifier set must be valid"),
    ));
    rust_i18n::set_locale("en");

    assert_eq!(hold, "按住 Cmd+Tab");
    assert_eq!(switcher, "按住 Cmd，点按 Tab");
    assert_eq!(bare_key, "点按 F5");
    assert_eq!(modifier, "按住 Ctrl+Shift");
}

/// Czech must resolve in the actual desktop backend, including the pairing
/// entry point and the authentication instructions.
#[test]
fn czech_pairing_translations_resolve() {
    assert_eq!(
        rust_i18n::t!("pairing.add_device", locale = "cs"),
        "Přidat zařízení"
    );
    assert_eq!(
        rust_i18n::t!(
            "pairing.keyboard_pairing_passkey_instructions",
            locale = "cs"
        ),
        "Na nové klávesnici napište tento kód a stiskněte Enter."
    );
    assert_eq!(
        rust_i18n::t!("pairing.paired_receiver_slot", locale = "cs", slot = 2),
        "Spárováno na pozici 2."
    );
}

/// The EQ presets feature uses literal keys (no typed dynamic key, unlike
/// `ButtonId`/`GridKey` above), so catalog parity alone would not catch a
/// Rust-side typo diverging from every locale at once. Resolve each one
/// against English and confirm the one interpolated key substitutes its
/// placeholder.
#[test]
fn eq_preset_translations_resolve() {
    let _locale = super::LOCALE_LOCK.lock();
    rust_i18n::set_locale("en");
    for key in [
        "eq.presets_heading",
        "eq.preset_flat",
        "eq.preset_v_shape",
        "eq.preset_bass_boost",
        "eq.preset_vocal_podcast",
        "eq.preset_fps_gaming",
        "eq.preset_acoustic_classical",
        "eq.preset_treble_clarity",
        "eq.save_preset",
        "eq.save_preset_placeholder",
        "eq.save_preset_title",
        "eq.save_preset_description",
        "eq.delete_preset_body",
        "eq.delete_preset_confirm",
    ] {
        assert_ne!(rust_i18n::t!(key), key, "no catalog entry for {key}");
    }
    assert_eq!(
        rust_i18n::t!("eq.delete_preset_title", name = "My Curve"),
        "Delete \u{201c}My Curve\u{201d}?"
    );
}
