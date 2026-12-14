//! The virtual gamepad as a uinput device.
//!
//! Laid out as the `xpad` driver lays out a wired Xbox 360 controller, and
//! carrying that controller's USB vendor and product IDs: the face,
//! shoulder, center and stick buttons as keys (with a Guide button nothing
//! presses), the triggers as `ABS_Z` and `ABS_RZ`, the D-pad as the
//! `ABS_HAT0` hat, and two sticks that rest centered. Browsers and SDL pick
//! their gamepad mapping by those IDs, so with them a page reads the
//! buttons in the W3C standard order; the macOS pad borrows a DualShock 4's
//! IDs for the same reason. udev tags the device as a joystick the seat's
//! user may open, and its name stays OpenLogi's, which is how the input hook
//! knows to leave it alone.
//!
//! The device advertises `FF_RUMBLE`. A game uploads a rumble effect and
//! plays it; the kernel hands both to this process as uinput requests,
//! which the reader thread answers and turns into [`Rumble`]s. The thread
//! shares the device with the reports through a mutex, reading only when
//! `poll` says a request is waiting, so a report never waits on a read.

use std::collections::HashMap;
use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use evdev::uinput::VirtualDevice;
use evdev::{
    AbsInfo, AbsoluteAxisCode, AttributeSet, BusType, EventSummary, EventType, FFEffectCode,
    FFEffectKind, InputEvent, InputId, KeyCode, UInputCode, UinputAbsSetup,
};
use openlogi_core::binding::GamepadButton;

use super::{Buttons, Rumble, RumbleSink, SendError, Sink};
use crate::uinput::{self, Device};

/// The wired Xbox 360 controller's USB identity: Microsoft's vendor ID, the
/// controller's product ID, and the device version `xpad` reports for it.
const XBOX_360: (u16, u16, u16) = (0x045e, 0x028e, 0x0110);

/// Rumble effects a game may have uploaded at once.
const MAX_EFFECTS: u16 = 16;

/// The extent of a stick axis, as `xpad` reports it.
const STICK: (i32, i32) = (-32_768, 32_767);

/// The extent of a trigger axis, as `xpad` reports it.
const TRIGGER: (i32, i32) = (0, 255);

/// The key each button reports, or `None` for the triggers and the D-pad,
/// which report axes. `xpad` reports X and Y as `BTN_X` and `BTN_Y`, the
/// codes evdev names `BTN_NORTH` and `BTN_WEST`; every Linux gamepad mapping
/// reads them that way.
const fn key(button: GamepadButton) -> Option<KeyCode> {
    Some(match button {
        GamepadButton::A => KeyCode::BTN_SOUTH,
        GamepadButton::B => KeyCode::BTN_EAST,
        GamepadButton::X => KeyCode::BTN_NORTH,
        GamepadButton::Y => KeyCode::BTN_WEST,
        GamepadButton::LeftBumper => KeyCode::BTN_TL,
        GamepadButton::RightBumper => KeyCode::BTN_TR,
        GamepadButton::Select => KeyCode::BTN_SELECT,
        GamepadButton::Start => KeyCode::BTN_START,
        GamepadButton::LeftStick => KeyCode::BTN_THUMBL,
        GamepadButton::RightStick => KeyCode::BTN_THUMBR,
        GamepadButton::LeftTrigger
        | GamepadButton::RightTrigger
        | GamepadButton::DpadUp
        | GamepadButton::DpadDown
        | GamepadButton::DpadLeft
        | GamepadButton::DpadRight => return None,
    })
}

/// The events that report `buttons` as the whole pad state. The kernel
/// drops the ones that repeat a value it already has.
fn events(buttons: Buttons) -> Vec<InputEvent> {
    let pressed = |button| i32::from(buttons.contains(button));
    let trigger = |button| {
        if buttons.contains(button) {
            TRIGGER.1
        } else {
            TRIGGER.0
        }
    };
    let mut events: Vec<InputEvent> = GamepadButton::ALL
        .iter()
        .copied()
        .filter_map(|button| {
            key(button).map(|key| InputEvent::new(EventType::KEY.0, key.0, pressed(button)))
        })
        .collect();
    events.extend([
        InputEvent::new(
            EventType::ABSOLUTE.0,
            AbsoluteAxisCode::ABS_Z.0,
            trigger(GamepadButton::LeftTrigger),
        ),
        InputEvent::new(
            EventType::ABSOLUTE.0,
            AbsoluteAxisCode::ABS_RZ.0,
            trigger(GamepadButton::RightTrigger),
        ),
        InputEvent::new(
            EventType::ABSOLUTE.0,
            AbsoluteAxisCode::ABS_HAT0X.0,
            pressed(GamepadButton::DpadRight) - pressed(GamepadButton::DpadLeft),
        ),
        InputEvent::new(
            EventType::ABSOLUTE.0,
            AbsoluteAxisCode::ABS_HAT0Y.0,
            pressed(GamepadButton::DpadDown) - pressed(GamepadButton::DpadUp),
        ),
    ]);
    events
}

/// The rumble effects a game has uploaded, by effect ID, and which of them
/// play.
///
/// A game may play several effects at once, so the pad's rumble is what all
/// the playing ones add up to: the strongest magnitude of each motor, for as
/// long as the last of them lasts. Starting or stopping one effect, and one
/// running out ([`Self::next_end`]), reports that sum again, so one effect
/// never silences or outlasts another.
#[derive(Debug, Default)]
struct Effects(HashMap<u16, Slot>);

/// One uploaded rumble effect and whether it plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Slot {
    effect: Effect,
    play: Play,
}

/// An uploaded effect's rumble.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Effect {
    strong: u16,
    weak: u16,
    /// How long one play lasts, in milliseconds; 0 plays until stopped.
    length_ms: u16,
}

/// Whether an uploaded effect plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Play {
    Stopped,
    Until(Instant),
    UntilStopped,
}

impl Play {
    fn is_on(self, now: Instant) -> bool {
        match self {
            Self::Stopped => false,
            Self::UntilStopped => true,
            Self::Until(end) => end > now,
        }
    }
}

impl Effects {
    /// Store an uploaded effect, stopped. `false` for anything but a rumble,
    /// which the device does not advertise.
    fn upload(&mut self, id: u16, kind: FFEffectKind, length_ms: u16) -> bool {
        let FFEffectKind::Rumble {
            strong_magnitude,
            weak_magnitude,
        } = kind
        else {
            return false;
        };
        let effect = Effect {
            strong: strong_magnitude,
            weak: weak_magnitude,
            length_ms,
        };
        // A game may update an effect while it plays; it keeps playing.
        let play = self.0.get(&id).map_or(Play::Stopped, |slot| slot.play);
        self.0.insert(id, Slot { effect, play });
        true
    }

    /// Forget effect `id`. Returns the rumble left when it was playing.
    fn erase(&mut self, id: u16, now: Instant) -> Option<Rumble> {
        let slot = self.0.remove(&id)?;
        slot.play.is_on(now).then(|| self.sum(now))
    }

    /// Play effect `id` `count` times from `now`, a count of 0 stopping it,
    /// and return the rumble every playing effect now adds up to. `None` for
    /// an effect never uploaded, and for the `FF_GAIN` and `FF_AUTOCENTER`
    /// settings, which share the event type.
    fn play(&mut self, id: u16, count: i32, now: Instant) -> Option<Rumble> {
        let slot = self.0.get_mut(&id)?;
        slot.play = match u32::try_from(count) {
            Ok(0) | Err(_) => Play::Stopped,
            Ok(_) if slot.effect.length_ms == 0 => Play::UntilStopped,
            Ok(count) => {
                Play::Until(now + Duration::from_millis(u64::from(slot.effect.length_ms)) * count)
            }
        };
        Some(self.sum(now))
    }

    /// When the next playing effect runs out, changing the sum.
    fn next_end(&self, now: Instant) -> Option<Instant> {
        self.0
            .values()
            .filter_map(|slot| match slot.play {
                Play::Until(end) if end > now => Some(end),
                _ => None,
            })
            .min()
    }

    /// What the effects playing at `now` add up to.
    fn sum(&self, now: Instant) -> Rumble {
        let mut rumble = Rumble::OFF;
        let mut until = Some(now);
        for slot in self.0.values().filter(|slot| slot.play.is_on(now)) {
            rumble.strong = rumble.strong.max(slot.effect.strong);
            rumble.weak = rumble.weak.max(slot.effect.weak);
            until = match (until, slot.play) {
                (Some(until), Play::Until(end)) => Some(until.max(end)),
                _ => None,
            };
        }
        if !rumble.is_off() {
            rumble.duration = until.map(|until| until - now);
        }
        rumble
    }
}

/// The created device and the thread that answers its force feedback.
pub(super) struct Pad {
    device: Arc<Mutex<VirtualDevice>>,
    /// Write end of the pipe that stops the reader.
    stop: OwnedFd,
    reader: Option<JoinHandle<()>>,
}

impl Pad {
    /// Create the device and start its reader, which hands every rumble
    /// change to `on_rumble`.
    pub(super) fn create(on_rumble: RumbleSink) -> io::Result<Self> {
        let device = build()?;
        let readable = device.as_fd().try_clone_to_owned()?;
        set_nonblocking(readable.as_raw_fd())?;
        let device = Arc::new(Mutex::new(device));
        let (wake, stop) = pipe()?;
        let reader = std::thread::Builder::new()
            .name("openlogi-gamepad-ff".into())
            .spawn({
                let device = Arc::clone(&device);
                move || read_force_feedback(&device, &readable, &wake, &on_rumble)
            })?;
        Ok(Self {
            device,
            stop,
            reader: Some(reader),
        })
    }
}

impl Sink for Pad {
    fn send(&mut self, buttons: Buttons) -> Result<(), SendError> {
        lock(&self.device)
            .emit(&events(buttons))
            .map_err(|error| SendError(error.to_string()))
    }
}

impl Drop for Pad {
    fn drop(&mut self) {
        signal(&self.stop);
        if let Some(reader) = self.reader.take()
            && reader.join().is_err()
        {
            tracing::warn!("virtual gamepad force-feedback reader panicked");
        }
    }
}

fn lock(device: &Mutex<VirtualDevice>) -> MutexGuard<'_, VirtualDevice> {
    device.lock().unwrap_or_else(PoisonError::into_inner)
}

fn build() -> io::Result<VirtualDevice> {
    let mut keys: AttributeSet<KeyCode> =
        GamepadButton::ALL.iter().copied().filter_map(key).collect();
    // `xpad` has it, and a mapping counts buttons in key-code order, so the
    // stick buttons after it land where an Xbox 360 mapping looks.
    keys.insert(KeyCode::BTN_MODE);
    let stick = |code| UinputAbsSetup::new(code, AbsInfo::new(0, STICK.0, STICK.1, 16, 128, 0));
    let trigger = |code| UinputAbsSetup::new(code, AbsInfo::new(0, TRIGGER.0, TRIGGER.1, 0, 0, 0));
    let hat = |code| UinputAbsSetup::new(code, AbsInfo::new(0, -1, 1, 0, 0, 0));
    let mut ff = AttributeSet::<FFEffectCode>::new();
    ff.insert(FFEffectCode::FF_RUMBLE);
    let mut builder = uinput::builder(Device::Gamepad)?
        .input_id(InputId::new(
            BusType::BUS_USB,
            XBOX_360.0,
            XBOX_360.1,
            XBOX_360.2,
        ))
        .with_keys(&keys)?
        .with_ff(&ff)?
        .with_ff_effects_max(u32::from(MAX_EFFECTS));
    for axis in [
        stick(AbsoluteAxisCode::ABS_X),
        stick(AbsoluteAxisCode::ABS_Y),
        stick(AbsoluteAxisCode::ABS_RX),
        stick(AbsoluteAxisCode::ABS_RY),
        trigger(AbsoluteAxisCode::ABS_Z),
        trigger(AbsoluteAxisCode::ABS_RZ),
        hat(AbsoluteAxisCode::ABS_HAT0X),
        hat(AbsoluteAxisCode::ABS_HAT0Y),
    ] {
        builder = builder.with_absolute_axis(&axis)?;
    }
    builder.build()
}

/// Answer the force-feedback requests the kernel queues on `device` until
/// `stop` is signalled, reporting each rumble change to `on_rumble`.
fn read_force_feedback(
    device: &Mutex<VirtualDevice>,
    readable: &OwnedFd,
    stop: &OwnedFd,
    on_rumble: &RumbleSink,
) {
    let mut effects = Effects::default();
    loop {
        let next_end = effects.next_end(Instant::now());
        match wait(readable.as_raw_fd(), stop.as_raw_fd(), next_end) {
            Ok(Wake::Readable) => {}
            Ok(Wake::Expired) => {
                // An effect ran out: what is left plays on its own.
                on_rumble(effects.sum(Instant::now()));
                continue;
            }
            Ok(Wake::Stop) => return,
            Err(error) => {
                tracing::warn!(%error, "virtual gamepad stopped reading force feedback");
                return;
            }
        }
        let mut device = lock(device);
        let events: Vec<InputEvent> = match device.fetch_events() {
            Ok(events) => events.collect(),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
            Err(error) => {
                tracing::warn!(%error, "virtual gamepad stopped reading force feedback");
                return;
            }
        };
        for event in events {
            if let Some(rumble) = answer(&mut device, &mut effects, event) {
                on_rumble(rumble);
            }
        }
    }
}

/// Answer one event from the kernel. Returns the rumble a play or stop
/// asks for.
fn answer(device: &mut VirtualDevice, effects: &mut Effects, event: InputEvent) -> Option<Rumble> {
    match event.destructure() {
        EventSummary::UInput(event, UInputCode::UI_FF_UPLOAD, _) => {
            // Dropping the upload hands its result back to the game.
            let mut upload = device
                .process_ff_upload(event)
                .inspect_err(|error| tracing::debug!(%error, "force-feedback upload failed"))
                .ok()?;
            let effect = upload.effect();
            let stored = u16::try_from(upload.effect_id())
                .is_ok_and(|id| effects.upload(id, effect.kind, effect.replay.length));
            if !stored {
                upload.set_retval(-libc::EINVAL);
            }
            None
        }
        EventSummary::UInput(event, UInputCode::UI_FF_ERASE, _) => {
            let erase = device
                .process_ff_erase(event)
                .inspect_err(|error| tracing::debug!(%error, "force-feedback erase failed"))
                .ok()?;
            let id = u16::try_from(erase.effect_id()).ok()?;
            effects.erase(id, Instant::now())
        }
        EventSummary::ForceFeedback(_, FFEffectCode(id), count) => {
            effects.play(id, count, Instant::now())
        }
        _ => None,
    }
}

/// What woke the reader.
enum Wake {
    Readable,
    /// The deadline passed first.
    Expired,
    Stop,
}

/// Block until `fd` has a request to read, `stop` is signalled, or
/// `deadline` passes.
fn wait(fd: RawFd, stop: RawFd, deadline: Option<Instant>) -> io::Result<Wake> {
    let mut fds = [
        libc::pollfd {
            fd: stop,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    loop {
        let timeout = match deadline {
            None => -1,
            // Rounded up, so the wake comes at the deadline, not before.
            Some(deadline) => match deadline.checked_duration_since(Instant::now()) {
                None => return Ok(Wake::Expired),
                Some(left) => i32::try_from(left.as_micros().div_ceil(1000)).unwrap_or(i32::MAX),
            },
        };
        // SAFETY: `fds` is a live two-element pollfd array for the whole
        // call; poll writes only each element's `revents`.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
        if ready == 0 {
            return Ok(Wake::Expired);
        }
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if fds[0].revents != 0 {
            return Ok(Wake::Stop);
        }
        if fds[1].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err(io::Error::other("the uinput descriptor closed"));
        }
        if fds[1].revents != 0 {
            return Ok(Wake::Readable);
        }
    }
}

/// Make reads of `fd` return `WouldBlock` instead of waiting. The flag
/// belongs to the open file, so the device's own descriptor shares it.
fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: `fd` is an open descriptor; F_GETFL reads its status flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: as above; F_SETFL sets the status flags read just before plus
    // O_NONBLOCK.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A close-on-exec pipe: its read end, then its write end.
fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: `fds` is a two-element array that pipe2 fills on success.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: pipe2 succeeded, so both are new descriptors this owns.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// Wake the reader's `poll` through the pipe's write end.
fn signal(fd: &OwnedFd) {
    loop {
        // SAFETY: `fd` is the pipe's open write end; this writes one byte
        // from a live buffer.
        let written = unsafe { libc::write(fd.as_raw_fd(), [0_u8].as_ptr().cast(), 1) };
        if written >= 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use evdev::{AbsoluteAxisCode, EventType, FFEffectKind, KeyCode};
    use openlogi_core::binding::GamepadButton;

    use super::{Buttons, Effects, Rumble, events, key};

    fn value(events: &[evdev::InputEvent], kind: EventType, code: u16) -> Option<i32> {
        events
            .iter()
            .find(|event| event.event_type() == kind && event.code() == code)
            .map(evdev::InputEvent::value)
    }

    #[test]
    fn every_button_reports_a_key_or_an_axis() {
        let keys = GamepadButton::ALL.iter().copied().filter_map(key).count();
        // Ten keys, plus two triggers and a two-axis hat for the other six.
        assert_eq!(keys, 10);
        assert_eq!(events(Buttons::default()).len(), keys + 4);
    }

    #[test]
    fn the_dpad_and_triggers_report_xpad_axes() {
        let mut buttons = Buttons::default();
        buttons.set(GamepadButton::DpadUp, true);
        buttons.set(GamepadButton::DpadRight, true);
        buttons.set(GamepadButton::RightTrigger, true);
        buttons.set(GamepadButton::A, true);
        let events = events(buttons);
        let abs = EventType::ABSOLUTE;
        assert_eq!(value(&events, abs, AbsoluteAxisCode::ABS_HAT0X.0), Some(1));
        assert_eq!(value(&events, abs, AbsoluteAxisCode::ABS_HAT0Y.0), Some(-1));
        assert_eq!(value(&events, abs, AbsoluteAxisCode::ABS_RZ.0), Some(255));
        assert_eq!(value(&events, abs, AbsoluteAxisCode::ABS_Z.0), Some(0));
        assert_eq!(
            value(&events, EventType::KEY, KeyCode::BTN_SOUTH.0),
            Some(1)
        );
        assert_eq!(value(&events, EventType::KEY, KeyCode::BTN_EAST.0), Some(0));
    }

    fn rumble(strong: u16, weak: u16) -> FFEffectKind {
        FFEffectKind::Rumble {
            strong_magnitude: strong,
            weak_magnitude: weak,
        }
    }

    #[test]
    fn a_played_effect_rumbles_for_its_length_times_its_count() {
        let now = Instant::now();
        let mut effects = Effects::default();
        assert!(effects.upload(3, rumble(0xffff, 0x4000), 250));
        assert_eq!(
            effects.play(3, 2, now),
            Some(Rumble {
                strong: 0xffff,
                weak: 0x4000,
                duration: Some(Duration::from_millis(500)),
            })
        );
        assert_eq!(effects.play(3, 0, now), Some(Rumble::OFF));
    }

    #[test]
    fn an_effect_without_a_length_rumbles_until_stopped() {
        let mut effects = Effects::default();
        assert!(effects.upload(0, rumble(0, 0x8000), 0));
        assert_eq!(
            effects
                .play(0, 1, Instant::now())
                .and_then(|rumble| rumble.duration),
            None
        );
    }

    #[test]
    fn stopping_one_effect_keeps_the_other_rumbling() {
        let now = Instant::now();
        let mut effects = Effects::default();
        assert!(effects.upload(0, rumble(0xffff, 0), 0));
        assert!(effects.upload(1, rumble(0, 0x8000), 0));
        effects.play(0, 1, now);
        assert_eq!(
            effects.play(1, 1, now),
            Some(Rumble {
                strong: 0xffff,
                weak: 0x8000,
                duration: None,
            })
        );

        assert_eq!(
            effects.play(0, 0, now),
            Some(Rumble {
                strong: 0,
                weak: 0x8000,
                duration: None,
            })
        );
        assert_eq!(effects.erase(1, now), Some(Rumble::OFF));
    }

    #[test]
    fn effects_together_last_as_long_as_the_longest() {
        let now = Instant::now();
        let mut effects = Effects::default();
        assert!(effects.upload(0, rumble(0x1000, 0), 100));
        assert!(effects.upload(1, rumble(0x2000, 0), 300));
        effects.play(1, 1, now);
        let later = now + Duration::from_millis(50);
        assert_eq!(
            effects.play(0, 1, later).and_then(|rumble| rumble.duration),
            Some(Duration::from_millis(250))
        );
        // Once the longer one has ended, a new play counts only the new one.
        let after = now + Duration::from_millis(400);
        assert_eq!(
            effects.play(0, 1, after).and_then(|rumble| rumble.duration),
            Some(Duration::from_millis(100))
        );
    }

    #[test]
    fn an_effect_that_runs_out_leaves_the_others() {
        let now = Instant::now();
        let mut effects = Effects::default();
        assert!(effects.upload(0, rumble(0xffff, 0), 100));
        assert!(effects.upload(1, rumble(0, 0x8000), 0));
        effects.play(0, 1, now);
        effects.play(1, 1, now);
        let end = now + Duration::from_millis(100);
        assert_eq!(effects.next_end(now), Some(end));

        assert_eq!(
            effects.sum(end),
            Rumble {
                strong: 0,
                weak: 0x8000,
                duration: None,
            }
        );
        assert_eq!(effects.next_end(end), None);
    }

    #[test]
    fn stopping_an_absent_or_stopped_effect_changes_nothing() {
        let now = Instant::now();
        let mut effects = Effects::default();
        assert_eq!(effects.play(7, 0, now), None, "never uploaded");
        assert!(effects.upload(0, rumble(0xffff, 0), 0));
        assert_eq!(effects.play(0, 0, now), Some(Rumble::OFF));
        assert!(effects.upload(1, rumble(0, 0x8000), 0));
        effects.play(1, 1, now);
        assert_eq!(
            effects.play(0, 0, now).map(|rumble| rumble.weak),
            Some(0x8000),
            "stopping a stopped effect leaves the playing one"
        );
    }

    #[test]
    fn updating_a_playing_effect_keeps_it_playing() {
        let now = Instant::now();
        let mut effects = Effects::default();
        assert!(effects.upload(0, rumble(0x1000, 0), 0));
        effects.play(0, 1, now);
        assert!(effects.upload(0, rumble(0x9000, 0), 0));
        assert_eq!(effects.sum(now).strong, 0x9000);
    }

    #[test]
    fn unknown_and_erased_effects_play_nothing() {
        let now = Instant::now();
        let mut effects = Effects::default();
        assert!(!effects.upload(1, FFEffectKind::Damper, 100));
        assert_eq!(effects.play(1, 1, now), None);
        assert!(effects.upload(2, rumble(1, 1), 100));
        assert_eq!(effects.erase(2, now), None, "it was not playing");
        assert_eq!(effects.play(2, 1, now), None);
    }
}
