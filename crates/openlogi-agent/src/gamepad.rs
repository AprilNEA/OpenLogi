//! The mice's virtual gamepads as the agent keeps them: one per mouse whose
//! gamepad the config switches on, each rumbling its own mouse.
//!
//! A mouse's haptic motor plays short waveforms, not a continuous vibration,
//! so rumble becomes a pulse train: one waveform every [`PULSE_PERIOD`] for
//! as long as the game asks, the heavier waveform while the heavy motor
//! dominates. The pulses go through the Actions Ring's haptic player, which
//! keeps one play in flight and drops superseded ones, so a long rumble never
//! queues HID++ traffic behind it. Rumble does not arm the firmware haptic
//! engine as a ring session does: a mouse whose haptics the user turned off
//! stays silent.

use std::collections::HashMap;
use std::time::Duration;

use openlogi_agent_core::orchestrator::GamepadPlan;
use openlogi_hid::{DeviceRoute, HapticWaveform};
use openlogi_inject::{Rumble, VirtualGamepad};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tracing::debug;

use crate::server::RingHapticPlayer;

/// The time between two waveforms of a rumble.
const PULSE_PERIOD: Duration = Duration::from_millis(120);

/// How often [`Gamepads::lost`] checks the pads. A pad goes away only when
/// it rejects a report, which the input worker that pressed finds out and
/// nobody else hears of; the virtual keyboard is checked as often.
const CHECK_PERIOD: Duration = Duration::from_secs(2);

/// The virtual gamepads the config wants, by the mouse each stands for.
pub(crate) struct Gamepads {
    haptics: RingHapticPlayer,
    pads: HashMap<String, Pad>,
}

/// One mouse's pad and the task that plays its rumble.
struct Pad {
    /// The device. Its force-feedback reader holds a clone of `rumble`, so
    /// the rumble task ends once both are dropped.
    device: VirtualGamepad,
    rumble: RumbleHandle,
}

impl Gamepads {
    /// No pads yet; rumble plays through `haptics`.
    pub(crate) fn new(haptics: RingHapticPlayer) -> Self {
        Self {
            haptics,
            pads: HashMap::new(),
        }
    }

    /// Keep exactly the pads `plans` lists, creating one that is missing or
    /// was lost, and point each one's rumble at its mouse. Must be called
    /// from a tokio runtime.
    pub(crate) fn sync(&mut self, plans: &[GamepadPlan]) {
        self.pads
            .retain(|key, _| plans.iter().any(|plan| plan.device_key == *key));
        for plan in plans {
            let present = self
                .pads
                .get(&plan.device_key)
                .is_some_and(|pad| pad.device.is_active());
            if !present {
                // A lost pad's handle owns nothing; drop it before installing.
                self.pads.remove(&plan.device_key);
                let rumble = spawn_rumble(self.haptics.clone());
                let reader = rumble.clone();
                let Some(device) = VirtualGamepad::install(
                    &plan.device_key,
                    Box::new(move |change| reader.rumble(change)),
                ) else {
                    continue;
                };
                self.pads
                    .insert(plan.device_key.clone(), Pad { device, rumble });
            }
            if let Some(pad) = self.pads.get(&plan.device_key) {
                pad.rumble.send(Command::Target(plan.rumble.clone()));
            }
        }
    }

    /// The config keys of the mice whose pad is present, in order: what the
    /// agent status reports, so the GUI never shows a controller the agent
    /// could not create.
    pub(crate) fn present(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .pads
            .iter()
            .filter(|(_, pad)| pad.device.is_active())
            .map(|(key, _)| key.clone())
            .collect();
        keys.sort_unstable();
        keys
    }

    /// Resolve once a pad has gone away; never while there is none to lose.
    /// The run loop polls a fresh future on every turn, so each one checks at
    /// once and then once per [`CHECK_PERIOD`]. [`Self::sync`] then creates
    /// the lost pad again.
    pub(crate) async fn lost(&self) {
        if self.pads.is_empty() {
            return std::future::pending().await;
        }
        while self.pads.values().all(|pad| pad.device.is_active()) {
            tokio::time::sleep(CHECK_PERIOD).await;
        }
    }
}

/// What a pad's rumble task hears.
#[derive(Debug)]
enum Command {
    /// Where the rumble plays from now on, or nowhere.
    Target(Option<DeviceRoute>),
    /// A game changed the rumble.
    Rumble(Rumble),
}

/// A rumble task's input. Cloned into the pad's force-feedback reader; the
/// task ends with the last clone.
#[derive(Clone)]
struct RumbleHandle(mpsc::UnboundedSender<Command>);

impl RumbleHandle {
    fn rumble(&self, rumble: Rumble) {
        self.send(Command::Rumble(rumble));
    }

    fn send(&self, command: Command) {
        if self.0.send(command).is_err() {
            debug!("gamepad rumble task is gone");
        }
    }
}

fn spawn_rumble(haptics: RingHapticPlayer) -> RumbleHandle {
    let (tx, mut rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut target = None;
        let mut schedule = RumbleSchedule::default();
        loop {
            let next = schedule.next_pulse();
            tokio::select! {
                command = rx.recv() => match command {
                    Some(Command::Target(route)) => target = route,
                    Some(Command::Rumble(rumble)) => schedule.apply(rumble, Instant::now()),
                    None => return,
                },
                () = tokio::time::sleep_until(next.unwrap_or_else(Instant::now)), if next.is_some() => {}
            }
            if let Some(waveform) = schedule.due(Instant::now()) {
                haptics.play(target.clone(), waveform, "gamepad rumble");
            }
        }
    });
    RumbleHandle(tx)
}

/// When the next waveform of the current rumble plays, and which.
#[derive(Debug, Default, PartialEq, Eq)]
struct RumbleSchedule {
    /// `None` while not rumbling.
    pulse: Option<Pulse>,
}

#[derive(Debug, PartialEq, Eq)]
struct Pulse {
    waveform: HapticWaveform,
    next: Instant,
    /// When the rumble ends, or `None` until a new one replaces it.
    until: Option<Instant>,
}

impl RumbleSchedule {
    /// Start `rumble` at `now`, replacing the one playing.
    fn apply(&mut self, rumble: Rumble, now: Instant) {
        self.pulse = (!rumble.is_off()).then(|| Pulse {
            waveform: waveform(rumble),
            next: now,
            until: rumble.duration.map(|duration| now + duration),
        });
    }

    fn next_pulse(&self) -> Option<Instant> {
        self.pulse.as_ref().map(|pulse| pulse.next)
    }

    /// The waveform to play at `now`, if one is due, scheduling the next.
    fn due(&mut self, now: Instant) -> Option<HapticWaveform> {
        let pulse = self.pulse.as_mut()?;
        if pulse.until.is_some_and(|until| now >= until) {
            self.pulse = None;
            return None;
        }
        if now < pulse.next {
            return None;
        }
        pulse.next = now + PULSE_PERIOD;
        Some(pulse.waveform)
    }
}

/// The waveform that stands for `rumble`: the heavier pulse while the heavy
/// motor is at least as strong as the light one, the lighter pulse otherwise.
fn waveform(rumble: Rumble) -> HapticWaveform {
    if rumble.strong >= rumble.weak {
        HapticWaveform::DampStateChange
    } else {
        HapticWaveform::SubtleCollision
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use openlogi_hid::HapticWaveform;
    use openlogi_inject::Rumble;
    use tokio::time::Instant;

    use super::{PULSE_PERIOD, RumbleSchedule};

    fn rumble(strong: u16, weak: u16, duration: Option<Duration>) -> Rumble {
        Rumble {
            strong,
            weak,
            duration,
        }
    }

    #[test]
    fn a_rumble_pulses_at_once_then_every_period() {
        let start = Instant::now();
        let mut schedule = RumbleSchedule::default();
        schedule.apply(rumble(0xffff, 0, None), start);

        assert_eq!(schedule.due(start), Some(HapticWaveform::DampStateChange));
        assert_eq!(schedule.due(start + PULSE_PERIOD / 2), None);
        assert_eq!(schedule.next_pulse(), Some(start + PULSE_PERIOD));
        assert_eq!(
            schedule.due(start + PULSE_PERIOD),
            Some(HapticWaveform::DampStateChange)
        );
    }

    #[test]
    fn a_rumble_ends_after_its_duration() {
        let start = Instant::now();
        let mut schedule = RumbleSchedule::default();
        schedule.apply(rumble(0xffff, 0, Some(PULSE_PERIOD * 2)), start);

        assert!(schedule.due(start).is_some());
        assert!(schedule.due(start + PULSE_PERIOD).is_some());
        assert_eq!(schedule.due(start + PULSE_PERIOD * 2), None);
        assert_eq!(schedule.next_pulse(), None);
    }

    #[test]
    fn stopping_ends_the_rumble_at_once() {
        let start = Instant::now();
        let mut schedule = RumbleSchedule::default();
        schedule.apply(rumble(0xffff, 0xffff, None), start);
        schedule.apply(Rumble::OFF, start);

        assert_eq!(schedule, RumbleSchedule::default());
        assert_eq!(schedule.due(start), None);
    }

    #[test]
    fn the_light_motor_alone_plays_the_lighter_waveform() {
        let start = Instant::now();
        let mut schedule = RumbleSchedule::default();
        schedule.apply(rumble(0x1000, 0x8000, None), start);

        assert_eq!(schedule.due(start), Some(HapticWaveform::SubtleCollision));
    }
}
