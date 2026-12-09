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
