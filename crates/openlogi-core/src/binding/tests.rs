//! Binding catalog / serde roundtrip tests.

use std::assert_matches;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::*;

// ── Roundtrip wrapper: defined here so it precedes any `let` statements ──

/// Minimal TOML-serializable wrapper used by `roundtrip`.
/// Defined at module scope to satisfy `clippy::items_after_statements`.
#[derive(Serialize, Deserialize)]
struct RoundtripWrapper {
    binding: BTreeMap<ButtonId, Action>,
}

// ── Catalog tests ─────────────────────────────────────────────────────────

#[test]
fn catalog_has_at_least_29_entries() {
    let catalog = Action::catalog();
    assert!(
        catalog.len() >= 29,
        "catalog has {} entries, need ≥ 29",
        catalog.len()
    );
}

#[test]
fn catalog_excludes_custom_shortcut() {
    let catalog = Action::catalog();
    for action in &catalog {
        assert!(
            !matches!(
                action,
                Action::CustomShortcut(_)
                    | Action::HoldShortcut(_)
                    | Action::TapKeyHoldingModifiers(_)
            ),
            "catalog must not contain recorded shortcut actions"
        );
    }
}

/// One-shot sources (Actions Ring slots, swipes) pick from the catalog and
/// cannot deliver a release.
#[test]
fn catalog_excludes_actions_that_last_as_long_as_their_press() {
    assert!(Action::catalog().iter().all(|action| !action.is_held()));
    assert!(Action::DpiShift.is_held() && Action::GShift.is_held());
}

#[test]
fn hold_shortcut_has_distinct_lifecycle_semantics() {
    let combo: KeyCombo = "Alt+Space".parse().expect("valid shortcut failed");
    let held = Action::HoldShortcut(combo.clone());

    assert_eq!(held.label(), "Hold Alt+Space");
    assert_eq!(held.category(), Category::Editing);
    assert_eq!(held.held_chord(), Some((&combo, HeldKeys::WholeChord)));
    assert_matches!(held.effect(), Effect::HeldKey(actual) if actual == &combo);
    assert_eq!(Action::CustomShortcut(combo).held_chord(), None);
}

/// The switcher case the other two shortcut actions cannot express: the
/// modifiers are held for the press while the ordinary key is tapped once.
#[test]
fn tap_key_holding_modifiers_holds_only_the_modifiers() {
    let combo: KeyCombo = "Cmd+Tab".parse().expect("valid shortcut failed");
    let action = Action::TapKeyHoldingModifiers(combo.clone());

    assert_eq!(action.label(), "Hold Cmd, tap Tab");
    assert_eq!(action.category(), Category::Editing);
    assert_eq!(action.held_chord(), Some((&combo, HeldKeys::ModifiersOnly)));

    // Same chord, same one-shot fallback, different held set. The two actions
    // are distinguishable only through `held_chord`.
    assert_matches!(action.effect(), Effect::HeldKey(actual) if actual == &combo);
    assert_eq!(
        Action::HoldShortcut(combo)
            .held_chord()
            .map(|(_, keys)| keys),
        Some(HeldKeys::WholeChord)
    );
}

/// A chord with no modifier has nothing to hold, so its label drops the
/// "Hold" half rather than rendering an empty one.
#[test]
fn tap_key_holding_modifiers_labels_a_bare_key_without_a_hold() {
    let action = Action::TapKeyHoldingModifiers("F5".parse().expect("valid shortcut failed"));
    assert_eq!(action.label(), "Tap F5");
}

#[test]
fn tap_key_holding_modifiers_roundtrips_toml() {
    let action = Action::TapKeyHoldingModifiers("Cmd+Tab".parse().expect("valid shortcut failed"));
    assert_eq!(roundtrip(&action), action);
}

#[test]
fn hold_shortcut_roundtrips_toml() {
    let action = Action::HoldShortcut("Alt+Space".parse().expect("valid shortcut failed"));
    assert_eq!(roundtrip(&action), action);
}

#[test]
fn power_user_action_labels_and_category() {
    assert_eq!(Action::TypeText("hi".into()).label(), "Type \"hi\"");
    assert_eq!(
        Action::RunAppleScript("osascript".into()).label(),
        "Run AppleScript"
    );
    assert_eq!(
        Action::RunShellCommand("echo hi".into()).label(),
        "Run Command"
    );
    // All three are power-user escape hatches: classed as Editing so a
    // hand-authored binding has a home group, but never in the default
    // catalog (asserted below).
    assert_eq!(Action::TypeText("x".into()).category(), Category::Editing);
    assert_eq!(
        Action::RunAppleScript("x".into()).category(),
        Category::Editing
    );
    assert_eq!(
        Action::RunShellCommand("x".into()).category(),
        Category::Editing
    );
}

#[test]
fn power_user_actions_excluded_from_catalog() {
    let cat = Action::catalog();
    assert!(cat.iter().all(|a| !matches!(
        a,
        Action::TypeText(_) | Action::RunAppleScript(_) | Action::RunShellCommand(_)
    )));
}

#[test]
fn power_user_actions_roundtrip_toml() {
    for action in [
        Action::TypeText("hello".into()),
        Action::RunAppleScript("beep".into()),
        Action::RunShellCommand("date".into()),
    ] {
        let toml = toml::to_string(&action).expect("serialize");
        let back: Action = toml::from_str(&toml).expect("deserialize");
        assert_eq!(action, back);
    }
}

#[test]
fn workflow_label_category_and_catalog_exclusion() {
    let wf = Action::Workflow(vec![
        WorkflowStep::TypeText("bite me".into()),
        WorkflowStep::Delay { millis: 5000 },
        WorkflowStep::PressKey("Enter".parse().expect("valid shortcut failed")),
    ]);
    assert_eq!(wf.label(), "Workflow (3 steps)");
    assert_eq!(wf.category(), Category::Editing);
    // Excluded from the default catalog like the other power-user actions.
    assert!(
        Action::catalog()
            .iter()
            .all(|a| !matches!(a, Action::Workflow(_)))
    );
}

#[test]
fn workflow_roundtrips_toml() {
    let wf = Action::Workflow(vec![
        WorkflowStep::TypeText("bite me".into()),
        WorkflowStep::Delay { millis: 5000 },
        WorkflowStep::PressKey("Shift+Enter".parse().expect("valid shortcut failed")),
        WorkflowStep::RunShellCommand("echo done".into()),
    ]);
    let toml = toml::to_string(&wf).expect("serialize");
    let back: Action = toml::from_str(&toml).expect("deserialize");
    assert_eq!(wf, back);
}

#[test]
fn actions_ring_is_available_to_normal_and_gesture_pickers() {
    assert_eq!(Action::ShowActionsRing.label(), "Actions Ring");
    assert_eq!(Action::ShowActionsRing.category(), Category::System);
    assert!(Action::catalog().contains(&Action::ShowActionsRing));
    assert_eq!(
        RingAction::new(Action::ShowActionsRing),
        Err(RingActionError::RecursiveTrigger)
    );
}

// ── Binding (merged model) serde routing ──────────────────────────────────

/// On-disk shape: a `ButtonId` → [`Binding`] map, as `DeviceConfig.bindings`
/// serializes it.
#[derive(Debug, Serialize, Deserialize)]
struct BindingWrapper {
    bindings: BTreeMap<ButtonId, Binding>,
}

fn binding_roundtrip(bindings: BTreeMap<ButtonId, Binding>) -> BTreeMap<ButtonId, Binding> {
    let toml = toml::to_string_pretty(&BindingWrapper { bindings }).expect("serialize");
    toml::from_str::<BindingWrapper>(&toml)
        .expect("deserialize")
        .bindings
}

#[test]
fn binding_single_roundtrips_including_payload_variants() {
    let mut bindings = BTreeMap::new();
    bindings.insert(ButtonId::Back, Binding::Single(Action::BrowserBack));
    bindings.insert(
        ButtonId::DpiToggle,
        Binding::Single(Action::SetDpiPreset(2)),
    );
    bindings.insert(
        ButtonId::Forward,
        Binding::Single(Action::CustomShortcut(
            "Cmd+P".parse().expect("valid shortcut failed"),
        )),
    );
    let back = binding_roundtrip(bindings);
    assert_eq!(back[&ButtonId::Back], Binding::Single(Action::BrowserBack));
    assert_eq!(
        back[&ButtonId::DpiToggle],
        Binding::Single(Action::SetDpiPreset(2))
    );
    assert_matches!(
        back[&ButtonId::Forward],
        Binding::Single(Action::CustomShortcut(_))
    );
}

#[test]
fn binding_gesture_roundtrips() {
    let mut map = BTreeMap::new();
    map.insert(GestureDirection::Up, Action::Copy);
    map.insert(GestureDirection::Click, Action::Paste);
    let mut bindings = BTreeMap::new();
    bindings.insert(ButtonId::GestureButton, Binding::Gesture(map.clone()));
    let back = binding_roundtrip(bindings);
    assert_eq!(back[&ButtonId::GestureButton], Binding::Gesture(map));
}

#[test]
fn binding_long_press_roundtrips_without_overlapping_other_table_shapes() {
    let binding = Binding::LongPress(LongPressBinding::new(Action::Copy, Action::MissionControl));
    let back = binding_roundtrip(BTreeMap::from([(ButtonId::Back, binding.clone())]));
    assert_eq!(back[&ButtonId::Back], binding);

    let toml = toml::to_string_pretty(&BindingWrapper { bindings: back }).expect("serialize");
    assert!(toml.contains("short = \"Copy\""));
    assert!(toml.contains("long = \"MissionControl\""));
    assert!(!toml.contains("LongPress"));
}

#[test]
fn binding_long_press_requires_exact_short_and_long_fields() {
    let missing_long = "[bindings.Back]\nshort = \"Copy\"";
    toml::from_str::<BindingWrapper>(missing_long).expect_err("a long press needs both halves");

    let unknown = "[bindings.Back]\nshort = \"Copy\"\nlong = \"Paste\"\nthreshold_ms = 900";
    toml::from_str::<BindingWrapper>(unknown).expect_err("a long press rejects unknown fields");
}

#[test]
fn binding_wheel_hold_roundtrips_without_overlapping_other_table_shapes() {
    let binding = Binding::WheelHold(WheelHoldBinding::horizontal_scroll(Action::BrowserBack));
    let back = binding_roundtrip(BTreeMap::from([(ButtonId::Back, binding.clone())]));
    assert_eq!(back[&ButtonId::Back], binding);

    let toml = toml::to_string_pretty(&BindingWrapper { bindings: back }).expect("serialize");
    assert!(toml.contains("click = \"BrowserBack\""));
    assert!(toml.contains("wheel = \"HorizontalScroll\""));
    assert!(!toml.contains("WheelHold"));
}

#[test]
fn binding_wheel_hold_requires_exact_click_and_wheel_fields() {
    // Lowercase `click` is not the `Click` gesture direction: without `wheel`
    // the table is no binding at all rather than a one-armed gesture map.
    let missing_wheel = "[bindings.Back]\nclick = \"Copy\"";
    toml::from_str::<BindingWrapper>(missing_wheel).expect_err("a wheel hold needs its wheel");

    let unknown_wheel = "[bindings.Back]\nclick = \"Copy\"\nwheel = \"Zoom\"";
    toml::from_str::<BindingWrapper>(unknown_wheel)
        .expect_err("a wheel hold rejects a wheel behavior it does not know");

    let unknown =
        "[bindings.Back]\nclick = \"Copy\"\nwheel = \"HorizontalScroll\"\nlong = \"Paste\"";
    toml::from_str::<BindingWrapper>(unknown).expect_err("a wheel hold rejects unknown fields");
}

#[test]
fn wheel_hold_clicks_with_its_click_action_and_has_no_directions() {
    let mut binding = Binding::WheelHold(WheelHoldBinding::horizontal_scroll(Action::Copy));
    assert!(binding.is_wheel_hold());
    assert!(!binding.is_gesture());
    assert_eq!(binding.click_action(), Action::Copy);
    assert_eq!(binding.direction_action(GestureDirection::Click), None);
    assert!(!Binding::Single(Action::Copy).is_wheel_hold());

    binding.upgrade_to_gesture();
    assert_eq!(
        binding,
        Binding::Gesture(BTreeMap::from([(GestureDirection::Click, Action::Copy)]))
    );
}

/// The untagged-routing safety guard. A TOML table keyed by ANY
/// [`GestureDirection`] name must deserialize as [`Binding::Gesture`], never
/// [`Binding::Single`]. If a future [`Action`] payload variant is ever named
/// `Up`/`Down`/`Left`/`Right`/`Click`, the table would parse as `Single`
/// first and this test fails — catching the silent mis-route at CI time.
#[test]
fn binding_direction_keyed_table_routes_to_gesture() {
    for dir in GestureDirection::ALL {
        // `GestureDirection`'s serde key equals its `Display`/variant name.
        let toml = format!("bindings.GestureButton.{dir} = \"None\"");
        let parsed = toml::from_str::<BindingWrapper>(&toml).expect("deserialize");
        assert!(
            matches!(
                parsed.bindings[&ButtonId::GestureButton],
                Binding::Gesture(_)
            ),
            "a {dir}-keyed table must route to Gesture, not Single"
        );
    }
}

/// The collision case: a payload [`Action`] also serializes as a single-key
/// table, but untagged must keep it [`Binding::Single`] (it parses as a valid
/// externally-tagged `Action` before the `Gesture` arm is tried).
#[test]
fn binding_payload_action_stays_single() {
    let toml = "bindings.DpiToggle.SetDpiPreset = 2";
    let parsed = toml::from_str::<BindingWrapper>(toml).expect("deserialize");
    assert_eq!(
        parsed.bindings[&ButtonId::DpiToggle],
        Binding::Single(Action::SetDpiPreset(2))
    );
}

#[test]
fn binding_capture_region_roundtrips_as_single_string() {
    let toml = "bindings.Back = \"CaptureRegion\"";
    let parsed = toml::from_str::<BindingWrapper>(toml).expect("deserialize");
    assert_eq!(
        parsed.bindings[&ButtonId::Back],
        Binding::Single(Action::CaptureRegion)
    );

    let back = binding_roundtrip(parsed.bindings);
    assert_eq!(
        back[&ButtonId::Back],
        Binding::Single(Action::CaptureRegion)
    );
    assert_eq!(Action::CaptureRegion.label(), "Capture Region");
    assert_eq!(Action::CaptureRegion.category(), Category::System);
    assert!(Action::catalog().contains(&Action::CaptureRegion));
}

// ── TOML roundtrip ────────────────────────────────────────────────────────

/// Serialize then deserialize `action` through TOML, using a wrapper
/// struct because TOML requires a top-level table.
fn roundtrip(action: &Action) -> Action {
    let mut map: BTreeMap<ButtonId, Action> = BTreeMap::new();
    map.insert(ButtonId::Back, action.clone());
    let w = RoundtripWrapper { binding: map };
    let s = toml::to_string(&w).expect("serialize");
    let back: RoundtripWrapper = toml::from_str(&s).expect("deserialize");
    back.binding
        .into_values()
        .next()
        .expect("binding present after roundtrip")
}

#[test]
fn all_catalog_variants_roundtrip_toml() {
    for action in Action::catalog() {
        let back = roundtrip(&action);
        assert_eq!(action, back, "TOML roundtrip failed for {action:?}");
    }
}

/// The variant name `action` is stored under in `config.toml`.
fn persisted_name(action: Action) -> String {
    match toml::Value::try_from(action).expect("serialize action") {
        toml::Value::String(name) => name,
        toml::Value::Table(table) if table.len() == 1 => table
            .into_iter()
            .next()
            .map(|(key, _)| key)
            .expect("one variant key"),
        value => panic!("unexpected action shape: {value:?}"),
    }
}

#[test]
fn persisted_action_variant_names_are_stable() {
    let mut actions = Action::catalog();
    actions.extend([
        Action::SetDpiPreset(0),
        Action::DpiShift,
        Action::CustomShortcut(
            "F1".parse()
                .unwrap_or_else(|error| panic!("valid shortcut failed: {error}")),
        ),
        Action::TypeText(String::new()),
        Action::RunAppleScript(String::new()),
        Action::RunShellCommand(String::new()),
        Action::Workflow(Vec::new()),
        Action::OpenApplication(
            ApplicationTarget::new("/Applications/OpenLogi.app", "OpenLogi")
                .unwrap_or_else(|error| panic!("valid target failed: {error}")),
        ),
        Action::HoldShortcut(
            "F2".parse()
                .unwrap_or_else(|error| panic!("valid shortcut failed: {error}")),
        ),
        Action::TapKeyHoldingModifiers(
            "Cmd+Tab"
                .parse()
                .unwrap_or_else(|error| panic!("valid shortcut failed: {error}")),
        ),
        Action::HoldModifier("Ctrl".parse().expect("valid modifier")),
        Action::AdvancedClick(AdvancedClick::default()),
    ]);
    let mut actual: Vec<String> = actions.into_iter().map(persisted_name).collect();
    actual.sort();
    let mut expected = [
        "AdvancedClick",
        "AppExpose",
        "BrowserBack",
        "BrowserForward",
        "CaptureRegion",
        "CloseTab",
        "Copy",
        "CustomShortcut",
        "Cut",
        "CycleDpiPresets",
        "DpiShift",
        "EasySwitchChannel1",
        "EasySwitchChannel2",
        "EasySwitchChannel3",
        "Find",
        "HorizontalScrollLeft",
        "HorizontalScrollRight",
        "HoldModifier",
        "HoldShortcut",
        "LaunchpadShow",
        "LeftClick",
        "LockScreen",
        "MiddleClick",
        "MissionControl",
        "MouseBack",
        "MouseForward",
        "MuteVolume",
        "NewTab",
        "NextDesktop",
        "NextDpiPreset",
        "NextKeypadPage",
        "NextTab",
        "NextTrack",
        "None",
        "OpenApplication",
        "Paste",
        "PlayPause",
        "PrevTab",
        "PrevTrack",
        "PreviousDesktop",
        "PreviousDpiPreset",
        "PreviousKeypadPage",
        "Redo",
        "ReloadPage",
        "ReopenTab",
        "RightClick",
        "RunAppleScript",
        "RunShellCommand",
        "Save",
        "Screenshot",
        "ScrollDown",
        "ScrollUp",
        "SelectAll",
        "SetDpiPreset",
        "ShowActionsRing",
        "ShowDesktop",
        "Sleep",
        "TapKeyHoldingModifiers",
        "TogglePrecisionMode",
        "ToggleSmartShift",
        "TypeText",
        "Undo",
        "VolumeDown",
        "VolumeUp",
        "Workflow",
    ];
    expected.sort_unstable();
    assert_eq!(actual, expected);
}

#[test]
fn hold_modifier_round_trips_and_labels_and_categorises() {
    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Wrapper {
        binding: Action,
    }

    let wrapper = Wrapper {
        binding: Action::HoldModifier("Ctrl+Shift".parse().expect("valid modifier set")),
    };
    let encoded = toml::to_string(&wrapper).expect("action serializes");
    assert!(
        encoded.contains("HoldModifier = \"Ctrl+Shift\""),
        "unexpected encoding: {encoded}"
    );
    assert_eq!(toml::from_str::<Wrapper>(&encoded), Ok(wrapper));

    let action = Action::HoldModifier("Ctrl".parse().expect("valid modifier"));
    assert_eq!(action.label(), "Hold Ctrl");
    assert_eq!(action.category(), Category::Editing);
    assert!(action.translation_key().is_none());
    assert_eq!(action.effect(), Effect::AgentSide);
    assert_eq!(
        action.held_modifier(),
        Some("Ctrl".parse().expect("valid modifier"))
    );
    assert!(action.held_chord().is_none());
    assert!(action.is_held());

    let chord = Action::HoldShortcut("Ctrl+A".parse().expect("valid shortcut"));
    assert!(chord.held_modifier().is_none());
    assert!(chord.is_held());
    assert!(!Action::Copy.is_held());
}

#[test]
fn custom_shortcut_roundtrips_toml() {
    let action = Action::CustomShortcut("Cmd+Shift+P".parse().expect("valid shortcut failed"));
    assert_eq!(roundtrip(&action), action);
}

// ── Advanced click ────────────────────────────────────────────────────────

fn shift_double_click() -> AdvancedClick {
    AdvancedClick {
        button: ClickButton::Left,
        count: ClickCount::Double,
        modifiers: Some("Shift".parse().expect("valid modifiers")),
    }
}

#[test]
fn advanced_click_is_a_named_table_in_toml() {
    let toml = r#"bindings.Back = { AdvancedClick = { button = "Right", count = "Triple", modifiers = "Cmd+Shift" } }"#;
    let parsed = toml::from_str::<BindingWrapper>(toml).expect("deserialize");
    let click = AdvancedClick {
        button: ClickButton::Right,
        count: ClickCount::Triple,
        modifiers: Some("Cmd+Shift".parse().expect("valid modifiers")),
    };
    assert_eq!(
        parsed.bindings[&ButtonId::Back],
        Binding::Single(Action::AdvancedClick(click))
    );
    assert_eq!(
        roundtrip(&Action::AdvancedClick(click)),
        Action::AdvancedClick(click)
    );
}

#[test]
fn advanced_click_modifiers_may_be_left_out() {
    let toml = r#"bindings.Back = { AdvancedClick = { button = "Middle", count = "Double" } }"#;
    let parsed = toml::from_str::<BindingWrapper>(toml).expect("deserialize");
    assert_eq!(
        parsed.bindings[&ButtonId::Back],
        Binding::Single(Action::AdvancedClick(AdvancedClick {
            button: ClickButton::Middle,
            count: ClickCount::Double,
            modifiers: None,
        }))
    );
}

#[test]
fn a_plain_single_advanced_click_is_the_plain_click_action() {
    for (button, plain) in [
        (ClickButton::Left, Action::LeftClick),
        (ClickButton::Right, Action::RightClick),
        (ClickButton::Middle, Action::MiddleClick),
    ] {
        let click = AdvancedClick {
            button,
            ..AdvancedClick::default()
        };
        assert_eq!(Action::from(click), plain);
    }
    let double = AdvancedClick {
        count: ClickCount::Double,
        ..AdvancedClick::default()
    };
    assert_eq!(Action::from(double), Action::AdvancedClick(double));
    let shift_click = AdvancedClick {
        count: ClickCount::Single,
        ..shift_double_click()
    };
    assert_eq!(
        Action::from(shift_click),
        Action::AdvancedClick(shift_click)
    );
}

#[test]
fn toggling_a_click_modifier_flips_only_that_modifier() {
    let shift_ctrl = AdvancedClick::default()
        .with_modifier_toggled(Modifiers::SHIFT)
        .with_modifier_toggled(Modifiers::CONTROL);
    assert_eq!(
        shift_ctrl.held_modifiers(),
        Modifiers::SHIFT | Modifiers::CONTROL
    );
    let ctrl = shift_ctrl.with_modifier_toggled(Modifiers::SHIFT);
    assert_eq!(ctrl.held_modifiers(), Modifiers::CONTROL);
    let none = ctrl.with_modifier_toggled(Modifiers::CONTROL);
    assert_eq!(none.modifiers, None);
}

#[test]
fn advanced_click_is_a_mouse_action_outside_the_catalog() {
    let action = Action::AdvancedClick(shift_double_click());
    assert_eq!(action.label(), "Shift+Double Click");
    assert_eq!(action.translation_key(), None);
    assert_eq!(action.category(), Category::Mouse);
    assert_eq!(ActionRingIcon::for_action(&action), ActionRingIcon::Pointer);
    assert_matches!(action.effect(), Effect::AdvancedClick(click) if click == shift_double_click());
    assert!(
        !Action::catalog()
            .iter()
            .any(|action| matches!(action, Action::AdvancedClick(_)))
    );
}

#[test]
fn advanced_click_labels_name_button_and_count() {
    let label = |button, count| {
        AdvancedClick {
            button,
            count,
            modifiers: None,
        }
        .rendered_label()
    };
    assert_eq!(label(ClickButton::Left, ClickCount::Single), "Left Click");
    assert_eq!(label(ClickButton::Left, ClickCount::Triple), "Triple Click");
    assert_eq!(
        label(ClickButton::Right, ClickCount::Double),
        "Right Double Click"
    );
    assert_eq!(
        label(ClickButton::Middle, ClickCount::Triple),
        "Middle Triple Click"
    );
    // A single click shares the plain click action's name and catalog key.
    let single = AdvancedClick::default();
    assert_eq!(single.click_label(), Action::LeftClick.label());
    assert_eq!(
        Some(single.click_translation_key()),
        Action::LeftClick.translation_key()
    );
}

#[test]
fn key_combo_rendered_label_is_canonical() {
    let combo: KeyCombo = "Cmd+Shift+P".parse().expect("valid shortcut failed");
    assert_eq!(combo.rendered_label(), "Cmd+Shift+P");
}

#[test]
fn key_combo_rendered_label_falls_back_to_modifiers_plus_key() {
    let combo: KeyCombo = "Cmd+Shift+P".parse().expect("valid shortcut failed");
    assert_eq!(combo.rendered_label(), "Cmd+Shift+P");
}

// ── Category tests ────────────────────────────────────────────────────────

#[test]
fn category_editing_variants() {
    assert_eq!(Action::Copy.category(), Category::Editing);
    assert_eq!(Action::Undo.category(), Category::Editing);
    assert_eq!(Action::SelectAll.category(), Category::Editing);
    assert_eq!(Action::Find.category(), Category::Editing);
    assert_eq!(Action::Save.category(), Category::Editing);
    assert_eq!(Action::Cut.category(), Category::Editing);
    assert_eq!(Action::Redo.category(), Category::Editing);
    assert_eq!(Action::Paste.category(), Category::Editing);
}

#[test]
fn category_browser_variants() {
    assert_eq!(Action::BrowserBack.category(), Category::Browser);
    assert_eq!(Action::BrowserForward.category(), Category::Browser);
    assert_eq!(Action::NewTab.category(), Category::Browser);
    assert_eq!(Action::CloseTab.category(), Category::Browser);
    assert_eq!(Action::ReopenTab.category(), Category::Browser);
    assert_eq!(Action::NextTab.category(), Category::Browser);
    assert_eq!(Action::PrevTab.category(), Category::Browser);
    assert_eq!(Action::ReloadPage.category(), Category::Browser);
}

#[test]
fn category_media_variants() {
    assert_eq!(Action::PlayPause.category(), Category::Media);
    assert_eq!(Action::NextTrack.category(), Category::Media);
    assert_eq!(Action::PrevTrack.category(), Category::Media);
    assert_eq!(Action::VolumeUp.category(), Category::Media);
    assert_eq!(Action::VolumeDown.category(), Category::Media);
    assert_eq!(Action::MuteVolume.category(), Category::Media);
}

#[test]
fn category_mouse_variants() {
    assert_eq!(Action::LeftClick.category(), Category::Mouse);
    assert_eq!(Action::RightClick.category(), Category::Mouse);
    assert_eq!(Action::MiddleClick.category(), Category::Mouse);
}

#[test]
fn category_dpi_variants() {
    assert_eq!(Action::CycleDpiPresets.category(), Category::Dpi);
    assert_eq!(Action::ToggleSmartShift.category(), Category::Dpi);
}

#[test]
fn category_scroll_variants() {
    assert_eq!(Action::ScrollUp.category(), Category::Scroll);
    assert_eq!(Action::ScrollDown.category(), Category::Scroll);
    assert_eq!(Action::HorizontalScrollLeft.category(), Category::Scroll);
    assert_eq!(Action::HorizontalScrollRight.category(), Category::Scroll);
}

#[test]
fn category_navigation_variants() {
    assert_eq!(Action::MissionControl.category(), Category::Navigation);
    assert_eq!(Action::AppExpose.category(), Category::Navigation);
    assert_eq!(Action::PreviousDesktop.category(), Category::Navigation);
    assert_eq!(Action::NextDesktop.category(), Category::Navigation);
    assert_eq!(Action::ShowDesktop.category(), Category::Navigation);
    assert_eq!(Action::LaunchpadShow.category(), Category::Navigation);
}

#[test]
fn category_system_variants() {
    assert_eq!(Action::LockScreen.category(), Category::System);
    assert_eq!(Action::Screenshot.category(), Category::System);
}

// ── Category label smoke test ─────────────────────────────────────────────

#[test]
fn category_labels_are_nonempty() {
    let categories = [
        Category::Editing,
        Category::Browser,
        Category::Media,
        Category::Mouse,
        Category::Dpi,
        Category::Scroll,
        Category::Navigation,
        Category::System,
    ];
    for cat in categories {
        assert!(!cat.label().is_empty(), "label empty for {cat:?}");
    }
}

// ── Default binding ───────────────────────────────────────────────────────

#[test]
fn dpi_toggle_default_is_cycle_dpi_presets() {
    assert_eq!(
        default_binding(ButtonId::DpiToggle),
        Action::CycleDpiPresets
    );
}

#[test]
fn haptic_panel_defaults_to_opening_the_actions_ring() {
    assert_eq!(
        default_binding(ButtonId::HapticPanel),
        Action::ShowActionsRing
    );
    assert!(ButtonId::ALL.contains(&ButtonId::HapticPanel));
}

#[test]
fn gesture_mode_includes_middle_click_but_excludes_primary_clicks_and_wheel_motion() {
    let supported: Vec<_> = ButtonId::ALL
        .into_iter()
        .filter(|button| button.supports_gesture_mode())
        .collect();

    assert_eq!(
        supported,
        vec![
            ButtonId::MiddleClick,
            ButtonId::Back,
            ButtonId::Forward,
            ButtonId::DpiToggle,
            ButtonId::GestureButton,
            ButtonId::HapticPanel,
        ]
    );
}

#[test]
fn wheel_tilt_defaults_to_the_scroll_its_firmware_already_does() {
    // The seed has to match the native behavior on both sides: the capture
    // plan diverts a control only when its binding leaves the default, so any
    // other seed would divert an untouched tilt and kill horizontal scroll.
    assert_eq!(
        default_binding(ButtonId::WheelTiltLeft),
        Action::HorizontalScrollLeft
    );
    assert_eq!(
        default_binding(ButtonId::WheelTiltRight),
        Action::HorizontalScrollRight
    );
    for tilt in [ButtonId::WheelTiltLeft, ButtonId::WheelTiltRight] {
        assert!(ButtonId::ALL.contains(&tilt));
        // A tilt reaches the host over HID++ diversion only: the OS hook sees
        // a horizontal scroll, not a button, and it swipes nothing.
        assert!(!tilt.is_os_hook_button());
        assert!(!tilt.is_hidpp_gesture_source());
    }
}

#[test]
fn thumbwheel_defaults_match_normalised_native_direction() {
    // HID++ capture normalises the per-model firmware polarity to physical
    // forward/up. The defaults must then reproduce native horizontal scroll,
    // including when sensitivity alone causes the wheel to be diverted.
    assert_eq!(
        default_binding(ButtonId::ThumbwheelScrollUp),
        Action::HorizontalScrollLeft
    );
    assert_eq!(
        default_binding(ButtonId::ThumbwheelScrollDown),
        Action::HorizontalScrollRight
    );
}

// ── Effect classification ─────────────────────────────────────────────────
//
// `Action::effect()` is the platform-neutral IR `openlogi-inject`'s three
// backends dispatch on instead of matching `Action` directly. These tests
// don't re-derive the match (that would be tautological) — they assert the
// one property every caller actually depends on: every pickable action
// lowers to *some* real effect, and only `Action::None` is `Effect::None`.

#[test]
fn catalog_actions_lower_to_a_non_none_effect_except_none() {
    for action in Action::catalog() {
        let is_none_effect = matches!(action.effect(), Effect::None);
        assert_eq!(
            is_none_effect,
            action == Action::None,
            "{action:?} effect classification disagrees with being Action::None"
        );
    }
}

#[test]
fn power_user_and_device_side_actions_lower_to_the_expected_bucket() {
    let combo: KeyCombo = "Cmd+P"
        .parse()
        .unwrap_or_else(|error| panic!("valid shortcut failed: {error}"));
    let custom_shortcut = Action::CustomShortcut(combo);
    assert_matches!(custom_shortcut.effect(), Effect::Key(_));

    let hold_shortcut = Action::HoldShortcut(
        "Ctrl+Space"
            .parse()
            .unwrap_or_else(|error| panic!("valid shortcut failed: {error}")),
    );
    assert_matches!(hold_shortcut.effect(), Effect::HeldKey(_));

    let tap_key_holding_modifiers = Action::TapKeyHoldingModifiers(
        "Cmd+Tab"
            .parse()
            .unwrap_or_else(|error| panic!("valid shortcut failed: {error}")),
    );
    assert_matches!(tap_key_holding_modifiers.effect(), Effect::HeldKey(_));

    let type_text = Action::TypeText("hi".into());
    assert_matches!(type_text.effect(), Effect::Text("hi"));

    let run_apple_script = Action::RunAppleScript("beep".into());
    assert_matches!(
        run_apple_script.effect(),
        Effect::Script(Script::AppleScript("beep"))
    );

    let run_shell_command = Action::RunShellCommand("date".into());
    assert_matches!(
        run_shell_command.effect(),
        Effect::Script(Script::ShellCommand("date"))
    );

    let workflow = Action::Workflow(vec![]);
    assert_matches!(workflow.effect(), Effect::Script(Script::Workflow(&[])));

    // DPI/SmartShift/the Actions Ring/OpenApplication are all handled above
    // or beside the injector, never inside a backend's own dispatch.
    for action in [
        Action::CycleDpiPresets,
        Action::SetDpiPreset(2),
        Action::ToggleSmartShift,
        Action::ShowActionsRing,
    ] {
        assert_matches!(action.effect(), Effect::AgentSide);
    }
    let target = ApplicationTarget::new("/Applications/Safari.app", "")
        .unwrap_or_else(|error| panic!("valid target failed: {error}"));
    assert_matches!(Action::OpenApplication(target).effect(), Effect::AgentSide);
}

#[test]
fn scroll_actions_lower_to_unit_direction() {
    assert_eq!(Action::ScrollUp.effect(), Effect::Scroll { dx: 0, dy: 1 });
    assert_eq!(
        Action::ScrollDown.effect(),
        Effect::Scroll { dx: 0, dy: -1 }
    );
    assert_eq!(
        Action::HorizontalScrollLeft.effect(),
        Effect::Scroll { dx: -1, dy: 0 }
    );
    assert_eq!(
        Action::HorizontalScrollRight.effect(),
        Effect::Scroll { dx: 1, dy: 0 }
    );
}

// ── ButtonId persistence ─────────────────────────────────────────────────

#[test]
fn button_ids_persist_as_their_config_names() {
    let mut bindings = BTreeMap::new();
    bindings.insert(ButtonId::MiddleClick, Binding::Single(Action::Copy));
    bindings.insert(
        ButtonId::control(0x010a),
        Binding::Single(Action::Screenshot),
    );
    bindings.insert(ButtonId::control(0x01f3), Binding::Single(Action::Paste));
    let toml = toml::to_string_pretty(&BindingWrapper {
        bindings: bindings.clone(),
    })
    .expect("serialize");

    assert!(toml.contains("MiddleClick = \"Copy\""), "{toml}");
    assert!(toml.contains("KeyScreenCapture = \"Screenshot\""), "{toml}");
    assert!(toml.contains("\"control:0x01f3\" = \"Paste\""), "{toml}");
    assert_eq!(binding_roundtrip(bindings.clone()), bindings);
}

/// Grid keys persist by position name, and that table must be the same mapping
/// the device layer reads the wire index through — both directions are locked.
#[test]
fn grid_keys_persist_by_position_name() {
    let mut bindings = BTreeMap::new();
    bindings.insert(
        ButtonId::grid(GridKey::Middle),
        Binding::Single(Action::Screenshot),
    );
    bindings.insert(
        ButtonId::grid(GridKey::BottomRight),
        Binding::Single(Action::Copy),
    );
    bindings.insert(
        ButtonId::Grid(GridSlot {
            page: KeypadPage::new(3).unwrap(),
            key: GridKey::Middle,
        }),
        Binding::Single(Action::Paste),
    );

    let toml = toml::to_string_pretty(&BindingWrapper {
        bindings: bindings.clone(),
    })
    .expect("serialize");
    assert!(toml.contains("gridMiddle = \"Screenshot\""), "{toml}");
    assert!(toml.contains("gridBottomRight = \"Copy\""), "{toml}");
    assert!(toml.contains("\"page3:gridMiddle\" = \"Paste\""), "{toml}");
    assert_eq!(binding_roundtrip(bindings.clone()), bindings);
}

/// Every slot has exactly one spelling: page 1 is the bare position name, so
/// `page1:` is refused rather than aliased, and a page outside `2..=15`, a
/// signed or empty number, or an unknown position names no button.
#[test]
fn grid_slot_names_have_one_spelling_each() {
    for page in KeypadPage::MAX.through() {
        for key in GridKey::ALL {
            let button = ButtonId::Grid(GridSlot { page, key });
            assert_eq!(
                button.config_name().parse::<ButtonId>(),
                Ok(button),
                "{button:?}"
            );
        }
    }
    for refused in [
        "page1:gridMiddle",
        "page0:gridMiddle",
        "page16:gridMiddle",
        "page+2:gridMiddle",
        "page:gridMiddle",
        "page2:gridCentre",
        "page2gridMiddle",
    ] {
        assert!(refused.parse::<ButtonId>().is_err(), "{refused}");
    }
}

#[test]
fn keypad_pages_wrap_within_the_last_page() {
    let page = |n| KeypadPage::new(n).unwrap();
    assert_eq!(page(1).next_within(page(3)), page(2));
    assert_eq!(page(3).next_within(page(3)), page(1));
    assert_eq!(page(1).previous_within(page(3)), page(3));
    assert_eq!(page(2).previous_within(page(3)), page(1));
    // One page: both directions stay put.
    assert_eq!(page(1).next_within(page(1)), page(1));
    assert_eq!(page(1).previous_within(page(1)), page(1));
    // A page past a shrunken count re-enters the range at its nearest end.
    assert_eq!(page(5).next_within(page(3)), page(1));
    assert_eq!(page(5).previous_within(page(3)), page(3));
    assert_eq!(page(4).through().count(), 4);
}

#[test]
fn keypad_page_numbers_are_bounded_on_input() {
    #[derive(Debug, Deserialize)]
    struct Pages {
        pages: KeypadPage,
    }
    assert!(KeypadPage::new(0).is_none());
    assert!(KeypadPage::new(16).is_none());
    assert_eq!(KeypadPage::MAX.number(), 15);
    assert_eq!(
        toml::from_str::<Pages>("pages = 4").unwrap().pages,
        KeypadPage::new(4).unwrap()
    );
    toml::from_str::<Pages>("pages = 0").unwrap_err();
    toml::from_str::<Pages>("pages = 16").unwrap_err();
}

/// The row-major pinning the grid-key probe's mapping run verified: the
/// declaration order is the wire order, indexes are exactly `1..=9`, and the
/// name table is injective so config bindings can be keyed by it.
#[test]
fn grid_key_index_mapping_is_row_major_and_total() {
    let mut names = std::collections::HashSet::new();
    for (position, key) in GridKey::ALL.iter().enumerate() {
        let index = u8::try_from(position).expect("nine keys") + 1;
        assert_eq!(key.index(), index, "{key:?} wire index");
        assert_eq!(GridKey::from_index(index), Some(*key));
        assert!(names.insert(key.config_name()), "duplicate name");
        assert_eq!(GridKey::from_config_name(key.config_name()), Some(*key));
    }
    assert_eq!(GridKey::from_index(0), None);
    assert_eq!(GridKey::from_index(10), None);
}

/// The GUI's keycap grid draws from `position`, so it must agree with the
/// wire numbering: row-major, three by three, every cell used once.
#[test]
fn grid_key_positions_are_the_row_major_grid_the_device_reports() {
    let mut cells = std::collections::HashSet::new();
    for key in GridKey::ALL {
        let position = key.position();
        assert_eq!(
            position.row * 3 + position.col,
            u16::from(key.index()) - 1,
            "{key:?} position"
        );
        cells.insert(position);
    }
    assert_eq!(cells.len(), 9, "the nine keys fill distinct cells");
    let grid = openlogi_device_registry::keypad::MX_CREATIVE_KEYPAD_GRID;
    assert!(cells.iter().all(|cell| grid.contains(*cell)));
}

#[test]
fn the_original_key_names_still_load_as_controls() {
    // Files written by 0.7–0.8.9 name keyboard keys with these variants; the
    // catalog keeps every name so those files load unchanged.
    let parsed: BindingWrapper = toml::from_str(
        r#"
        [bindings]
        KeySearch = "MissionControl"
        KeyDictation = "Copy"
        KeyEmoji = "Copy"
        KeyScreenCapture = "Sleep"
        KeyMicMute = "Copy"
        KeyPlayPause = "Copy"
        KeyMute = "Copy"
        KeyVolumeDown = "Copy"
        KeyVolumeUp = "Copy"
        "#,
    )
    .expect("legacy key names parse");
    let keys: Vec<u16> = parsed
        .bindings
        .keys()
        .map(|button| button.cid().expect("a keyboard key").raw())
        .collect();
    assert_eq!(
        keys,
        [
            0x00d4, 0x00e5, 0x00e7, 0x00e8, 0x00e9, 0x0103, 0x0108, 0x010a, 0x011c
        ]
    );
    assert_eq!(
        parsed.bindings[&ButtonId::control(0x010a)],
        Binding::Single(Action::Sleep)
    );
}

#[test]
fn unknown_button_names_are_rejected_not_ignored() {
    toml::from_str::<BindingWrapper>("[bindings]\nKeyBogus = \"Copy\"\n")
        .expect_err("an unknown button name must fail the whole map");
    toml::from_str::<BindingWrapper>("[bindings]\n\"control:010a\" = \"Copy\"\n")
        .expect_err("the numeric form requires the 0x prefix");
    "Control(266)"
        .parse::<ButtonId>()
        .expect_err("the Rust debug shape is not a config name");
}

#[test]
fn mouse_buttons_sort_ahead_of_every_keyboard_control() {
    assert!(ButtonId::WheelTiltRight < ButtonId::control(0x0001));
    assert!(ButtonId::control(0x00e5) < ButtonId::control(0x0141));
    assert_eq!(ButtonId::control(0x010a).to_string(), "Screen Capture Key");
    assert_eq!(ButtonId::control(0x01f3).to_string(), "Control 0x01f3");
    // Every unit variant has a persisted name and round-trips through it.
    for button in ButtonId::ALL {
        assert_eq!(button.config_name().parse::<ButtonId>(), Ok(button));
    }
    assert_eq!(default_binding(ButtonId::control(0x01f3)), Action::None);
}

#[test]
fn a_key_shows_its_press_action_or_nothing_when_unbound() {
    let long_press = |short, long| Binding::LongPress(LongPressBinding::new(short, long));
    let cases = [
        (Binding::Single(Action::None), None),
        (Binding::Single(Action::Copy), Some(Action::Copy)),
        (long_press(Action::Copy, Action::Paste), Some(Action::Copy)),
        (long_press(Action::None, Action::Paste), Some(Action::Paste)),
        // A long press does something whatever its arms hold.
        (long_press(Action::None, Action::None), Some(Action::None)),
    ];
    for (binding, shown) in cases {
        assert_eq!(binding.key_action(), shown, "{binding:?}");
    }
}
