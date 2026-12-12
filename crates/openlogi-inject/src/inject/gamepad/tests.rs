use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use openlogi_core::binding::GamepadButton;

use super::{Buttons, SendError, Sink, VirtualGamepad, lock_pads, press_gamepad_hold};

/// Serialises the tests that install pads into the process registry.
static SLOT_TEST_LOCK: Mutex<()> = Mutex::new(());

fn serialise() -> MutexGuard<'static, ()> {
    SLOT_TEST_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// A sink that records every state it is sent, and rejects every send once
/// `fail` is set, as a device that went away does.
#[derive(Clone, Default)]
struct Recorder {
    sent: Arc<Mutex<Vec<Buttons>>>,
    fail: Arc<Mutex<bool>>,
}

impl Recorder {
    fn sent(&self) -> Vec<Buttons> {
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn fail_from_now(&self) {
        *self.fail.lock().unwrap_or_else(PoisonError::into_inner) = true;
    }
}

impl Sink for Recorder {
    fn send(&mut self, buttons: Buttons) -> Result<(), SendError> {
        if *self.fail.lock().unwrap_or_else(PoisonError::into_inner) {
            return Err(SendError("gone".into()));
        }
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(buttons);
        Ok(())
    }
}

const MOUSE: &str = "mx4";

fn install(recorder: &Recorder) -> VirtualGamepad {
    install_for(MOUSE, recorder)
}

fn install_for(key: &str, recorder: &Recorder) -> VirtualGamepad {
    let mut pads = lock_pads();
    assert!(pads.by_key(key).is_none(), "a test left a pad installed");
    VirtualGamepad::occupy(&mut pads, key, Box::new(recorder.clone()))
}

fn state(buttons: &[GamepadButton]) -> Buttons {
    let mut state = Buttons::default();
    for &button in buttons {
        state.set(button, true);
    }
    state
}

#[test]
fn a_held_button_goes_down_then_up_when_its_guard_drops() {
    let _serial = serialise();
    let recorder = Recorder::default();
    let pad = install(&recorder);

    let held = press_gamepad_hold(Some(MOUSE), GamepadButton::A).expect("the pad is installed");
    drop(held);

    assert_eq!(
        recorder.sent(),
        [state(&[GamepadButton::A]), Buttons::default()]
    );
    drop(pad);
}

#[test]
fn overlapping_holds_of_one_button_share_its_down_edge() {
    let _serial = serialise();
    let recorder = Recorder::default();
    let pad = install(&recorder);

    let first = press_gamepad_hold(Some(MOUSE), GamepadButton::LeftBumper).expect("installed");
    let second = press_gamepad_hold(Some(MOUSE), GamepadButton::LeftBumper).expect("installed");
    drop(first);
    assert_eq!(recorder.sent(), [state(&[GamepadButton::LeftBumper])]);
    drop(second);

    assert_eq!(
        recorder.sent(),
        [state(&[GamepadButton::LeftBumper]), Buttons::default()]
    );
    drop(pad);
}

#[test]
fn reports_carry_every_button_still_down() {
    let _serial = serialise();
    let recorder = Recorder::default();
    let pad = install(&recorder);

    let a = press_gamepad_hold(Some(MOUSE), GamepadButton::A).expect("installed");
    let up = press_gamepad_hold(Some(MOUSE), GamepadButton::DpadUp).expect("installed");
    drop(a);
    drop(up);

    assert_eq!(
        recorder.sent(),
        [
            state(&[GamepadButton::A]),
            state(&[GamepadButton::A, GamepadButton::DpadUp]),
            state(&[GamepadButton::DpadUp]),
            Buttons::default(),
        ]
    );
    drop(pad);
}

#[test]
fn nothing_is_pressed_without_a_pad() {
    let _serial = serialise();
    assert!(press_gamepad_hold(Some(MOUSE), GamepadButton::Start).is_none());
}

#[test]
fn removing_the_pad_releases_what_it_holds_and_orphans_the_guards() {
    let _serial = serialise();
    let recorder = Recorder::default();
    let pad = install(&recorder);
    let held = press_gamepad_hold(Some(MOUSE), GamepadButton::B).expect("installed");

    drop(pad);
    assert_eq!(
        recorder.sent(),
        [state(&[GamepadButton::B]), Buttons::default()]
    );

    // The next installation owns nothing the old guard pressed.
    let next = Recorder::default();
    let pad = install(&next);
    drop(held);
    assert!(next.sent().is_empty());
    drop(pad);
}

#[test]
fn a_rejected_report_removes_the_pad() {
    let _serial = serialise();
    let recorder = Recorder::default();
    let pad = install(&recorder);
    recorder.fail_from_now();

    assert!(press_gamepad_hold(Some(MOUSE), GamepadButton::Y).is_none());
    assert!(!pad.is_active());
    assert!(lock_pads().by_key(MOUSE).is_none());
    drop(pad);
}

#[test]
fn each_mouse_presses_its_own_pad() {
    let _serial = serialise();
    let first = Recorder::default();
    let second = Recorder::default();
    let first_pad = install(&first);
    let second_pad = install_for("g502", &second);

    let held = press_gamepad_hold(Some("g502"), GamepadButton::X).expect("installed");
    assert!(first.sent().is_empty());
    assert_eq!(second.sent(), [state(&[GamepadButton::X])]);
    assert!(press_gamepad_hold(Some("absent"), GamepadButton::X).is_none());

    assert!(
        press_gamepad_hold(None, GamepadButton::X).is_none(),
        "a press that names no mouse is ambiguous between two pads"
    );

    drop(held);
    drop(first_pad);
    drop(second_pad);
}

#[test]
fn a_press_that_names_no_mouse_presses_the_only_pad() {
    let _serial = serialise();
    let recorder = Recorder::default();
    let pad = install(&recorder);

    drop(press_gamepad_hold(None, GamepadButton::Start).expect("one pad"));

    assert_eq!(
        recorder.sent(),
        [state(&[GamepadButton::Start]), Buttons::default()]
    );
    drop(pad);
}
