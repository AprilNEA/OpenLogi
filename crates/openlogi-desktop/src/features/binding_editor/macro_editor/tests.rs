use std::time::Duration;

use gpui::Modifiers;
use openlogi_core::binding::{KeyEdge, KeyMacro, MacroErrorKind, MacroParseError};

use super::{Draft, Recorder, error_span};

fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

#[test]
fn recorded_taps_become_macro_text_that_parses() {
    let mut recorder = Recorder::new(Modifiers::default());
    recorder.key("4", KeyEdge::Down, ms(1000));
    recorder.key("4", KeyEdge::Up, ms(1045));
    recorder.key("right", KeyEdge::Down, ms(1150));
    recorder.key("right", KeyEdge::Up, ms(1190));

    let text = recorder.text();
    let key_macro: KeyMacro = text.parse().expect("recorded text is a macro");
    assert_eq!(key_macro.timeline().edges().len(), 4, "{text}");
    assert_eq!(key_macro.timeline().duration(), ms(190), "{text}");
    assert_eq!(recorder.skipped(), 0);
}

/// Stopping while a key is down keeps the time it was really held; until
/// then the key shows as a `down` line.
#[test]
fn a_key_held_when_recording_stops_keeps_its_hold() {
    let mut recorder = Recorder::new(Modifiers::default());
    recorder.key("a", KeyEdge::Down, ms(500));
    assert_eq!(recorder.text(), "down A\n");
    assert_eq!(recorder.finished_text(ms(2500)), "tap A hold=2000\n");
}

#[test]
fn modifier_changes_are_recorded_as_held_keys() {
    let mut recorder = Recorder::new(Modifiers::default());
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    recorder.modifiers(shift, ms(0));
    recorder.key("a", KeyEdge::Down, ms(50));
    recorder.key("a", KeyEdge::Up, ms(90));
    recorder.modifiers(Modifiers::default(), ms(140));

    let text = recorder.text();
    assert!(text.contains("down Shift"), "{text}");
    assert!(text.contains("up Shift"), "{text}");
    let key_macro: KeyMacro = text.parse().expect("recorded text is a macro");
    assert_eq!(key_macro.timeline().edges().len(), 4);
}

#[test]
fn a_modifier_held_before_recording_is_not_recorded() {
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    let mut recorder = Recorder::new(ctrl);
    recorder.modifiers(ctrl, ms(10));
    assert!(recorder.text().is_empty());
}

#[test]
fn a_key_the_syntax_cannot_name_is_counted_once() {
    let mut recorder = Recorder::new(Modifiers::default());
    recorder.key("}", KeyEdge::Down, ms(0));
    recorder.key("}", KeyEdge::Up, ms(40));
    assert_eq!(recorder.skipped(), 1);
    assert!(recorder.text().is_empty());
}

#[test]
fn empty_text_is_neither_valid_nor_an_error() {
    assert_eq!(Draft::of(""), Draft::Empty);
    assert_eq!(Draft::of("# just a title\n"), Draft::Empty);
    assert!(matches!(Draft::of("tap 4\nwait 100"), Draft::Valid(_)));
    assert!(matches!(Draft::of("tap"), Draft::Invalid(_)));
}

#[test]
fn an_error_underlines_its_own_text() {
    let error = MacroParseError {
        line: 3,
        column: 5,
        len: 4,
        kind: MacroErrorKind::UnknownKey("oops".into()),
    };
    let (start, end) = error_span(&error);
    assert_eq!((start.line, start.character), (2, 4));
    assert_eq!((end.line, end.character), (2, 8));
}

fn keystroke(key: &str, modifiers: Modifiers) -> gpui::Keystroke {
    gpui::Keystroke {
        modifiers,
        key: key.into(),
        key_char: None,
    }
}

/// Shift with a digit or symbol key reaches the recorder as the character
/// it types, without Shift. Recording that as Shift held around the
/// character's own key would press a different key than the user did, so
/// the press and its release are refused and counted.
#[test]
fn macro_recording_rejects_shifted_symbols() {
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    let mut recorder = Recorder::new(Modifiers::default());
    recorder.modifiers(shift, ms(0));
    // Shift+7 on a German layout: `/`, and no Shift on the keystroke.
    recorder.press(&keystroke("/", Modifiers::default()), ms(40));
    recorder.release("/", ms(80));
    recorder.modifiers(Modifiers::default(), ms(120));

    assert_eq!(recorder.skipped(), 1);
    let text = recorder.text();
    assert!(!text.contains('/'), "{text}");
    // Only Shift itself was recorded: one press and one release.
    let shift_only: KeyMacro = text.parse().expect("recorded text is a macro");
    assert_eq!(shift_only.timeline().edges().len(), 2, "{text}");

    // The same key without Shift held is an ordinary press, and so is a
    // letter or a named key with Shift, which GPUI reports with Shift kept.
    let mut recorder = Recorder::new(Modifiers::default());
    recorder.press(&keystroke("/", Modifiers::default()), ms(0));
    recorder.release("/", ms(40));
    recorder.modifiers(shift, ms(100));
    recorder.press(&keystroke("a", shift), ms(140));
    recorder.release("a", ms(180));
    recorder.press(&keystroke("tab", shift), ms(240));
    recorder.release("tab", ms(280));
    recorder.modifiers(Modifiers::default(), ms(320));
    assert_eq!(recorder.skipped(), 0);
    let text = recorder.text();
    let key_macro: KeyMacro = text.parse().expect("recorded text is a macro");
    assert_eq!(key_macro.timeline().edges().len(), 8, "{text}");
}
