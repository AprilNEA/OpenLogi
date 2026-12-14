//! The mice's virtual gamepads as the agent keeps them: one per mouse whose
//! gamepad the config switches on, each rumbling its own mouse.
//!
//! A mouse's haptic motor plays short waveforms, not a continuous vibration,
//! so rumble becomes a pulse train: one waveform every [`PULSE_PERIOD`] for
//! as long as the game asks, the heavier waveform while the heavy motor
//! dominates. Each pad's rumble task plays its own pulses and waits for each
//! before the next, so a mouse has at most one pulse in flight, nothing ever
//! queues behind it, and a stop that arrives meanwhile is seen before another
//! pulse starts. A mouse that does not take a pulse gets none for
//! [`FAILED_PAUSE`]. Rumble does not arm the firmware haptic engine as an
//! Actions Ring session does: a mouse whose haptics the user turned off stays
//! silent.

use std::collections::HashMap;
use std::time::Duration;

use openlogi_agent_core::orchestrator::{GamepadPlan, SharedHandles};
use openlogi_hid::{DeviceRoute, HapticWaveform, HidppOperation};
use openlogi_inject::{Rumble, VirtualGamepad};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tracing::debug;

/// The time between two waveforms of a rumble.
const PULSE_PERIOD: Duration = Duration::from_millis(120);

/// How long one pulse may take to reach the mouse, waiting for the receiver
/// included. Past it the pulse is no longer part of the rumble it belonged
/// to, so it is dropped wherever it is, as the Actions Ring's buzz budget
/// drops a buzz: [`DeviceOp::run`](openlogi_agent_core::hardware::DeviceOp::run)'s
/// own write timeout is sized for settings, not feedback.
const PLAY_TIMEOUT: Duration = Duration::from_millis(500);

/// How long a mouse that did not take a pulse goes without one, so a
/// sleeping or haptics-less mouse is not asked again every period.
const FAILED_PAUSE: Duration = Duration::from_secs(1);

/// How often [`Gamepads::lost`] checks the pads, and how soon it first
/// retries one it could not create. A pad goes away only when it rejects a
/// report, which the input worker that pressed finds out and nobody else
/// hears of; the virtual keyboard is checked as often.
const CHECK_PERIOD: Duration = Duration::from_secs(2);

/// The longest wait between two attempts to create a pad: a platform that
/// keeps refusing is not asked, and does not log, more often than this.
const RETRY_MAX: Duration = Duration::from_secs(300);

/// The virtual gamepads the config wants, by the mouse each stands for.
pub(crate) struct Gamepads {
    shared: SharedHandles,
    pads: HashMap<String, Pad>,
    /// When a pad the config wants could not be created, the next attempt.
    /// `None` while every wanted pad exists.
    retry: Option<Retry>,
}

/// The next attempt to create a missing pad.
#[derive(Clone, Copy, Debug)]
struct Retry {
    /// How long it waits after the last one.
    wait: Duration,
    /// When it is due. A deadline rather than a delay: the run loop polls a
    /// fresh [`Gamepads::lost`] on every turn, and a delay would restart on
    /// each.
    at: Instant,
}

/// One mouse's pad and the task that plays its rumble.
struct Pad {
    /// The device. Its force-feedback reader holds a clone of `rumble`, so
    /// the rumble task ends once both are dropped.
    device: VirtualGamepad,
    rumble: RumbleHandle,
}

impl Gamepads {
    /// No pads yet; rumble plays on the mice `shared` reaches.
    pub(crate) fn new(shared: SharedHandles) -> Self {
        Self {
            shared,
            pads: HashMap::new(),
            retry: None,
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
                let rumble = spawn_rumble(self.shared.clone());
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
        let missing = plans
            .iter()
            .any(|plan| !self.pads.contains_key(&plan.device_key));
        self.retry = missing.then(|| {
            let wait = backoff(self.retry.map(|retry| retry.wait));
            Retry {
                wait,
                at: Instant::now() + wait,
            }
        });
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

    /// Resolve once a pad has gone away, or when it is time to retry one
    /// that could not be created; never while there is nothing to lose or
    /// retry. The run loop polls a fresh future on every turn, so each one
    /// checks at once and then once per [`CHECK_PERIOD`]. [`Self::sync`] then
    /// creates the missing pads again.
    pub(crate) async fn lost(&self) {
        if let Some(retry) = self.retry {
            return tokio::time::sleep_until(retry.at).await;
        }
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

/// How long to wait before the next attempt to create a pad, after waiting
/// `previous` before this one: from [`CHECK_PERIOD`], doubling up to
/// [`RETRY_MAX`].
fn backoff(previous: Option<Duration>) -> Duration {
    previous.map_or(CHECK_PERIOD, |previous| (previous * 2).min(RETRY_MAX))
}

fn spawn_rumble(shared: SharedHandles) -> RumbleHandle {
    let (tx, mut rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut target = None;
        let mut schedule = RumbleSchedule::default();
        loop {
            let next = schedule.next_pulse();
            tokio::select! {
                biased;
                command = rx.recv() => {
                    let Some(mut command) = command else { return };
                    // Everything that arrived while a pulse played counts
                    // before the next one, a stop above all.
                    loop {
                        match command {
                            Command::Target(route) => target = route,
                            Command::Rumble(rumble) => schedule.apply(rumble, Instant::now()),
                        }
                        let Ok(queued) = rx.try_recv() else { break };
                        command = queued;
                    }
                }
                () = tokio::time::sleep_until(next.unwrap_or_else(Instant::now)), if next.is_some() => {}
            }
            let Some(waveform) = schedule.due(Instant::now()) else {
                continue;
            };
            if let Some(route) = &target
                && !play(&shared, route, waveform).await
            {
                schedule.pause_until(Instant::now() + FAILED_PAUSE);
            }
        }
    });
    RumbleHandle(tx)
}

/// Play one pulse on the mouse at `route`. `false` when it did not get there
/// within [`PLAY_TIMEOUT`].
async fn play(shared: &SharedHandles, route: &DeviceRoute, waveform: HapticWaveform) -> bool {
    let play = shared
        .device(route)
        .run(HidppOperation::PlayHaptic, |c| async move {
            openlogi_hid::play_haptic_on(&c, waveform).await
        });
    match tokio::time::timeout(PLAY_TIMEOUT, play).await {
        Ok(Ok(())) => true,
        Ok(Err(error)) => {
            debug!(%error, "gamepad rumble pulse failed");
            false
        }
        Err(_elapsed) => {
            debug!("gamepad rumble pulse timed out");
            false
        }
    }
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
    /// Start `rumble` at `now`, replacing the one playing. A rumble that
    /// only changes one still playing keeps its pulse spacing, so a game that
    /// updates its strength every frame gets no extra pulses.
    fn apply(&mut self, rumble: Rumble, now: Instant) {
        let next = self
            .pulse
            .as_ref()
            .filter(|pulse| pulse.until.is_none_or(|until| until > now))
            .map_or(now, |pulse| pulse.next);
        self.pulse = (!rumble.is_off()).then(|| Pulse {
            waveform: waveform(rumble),
            next,
            until: rumble.duration.map(|duration| now + duration),
        });
    }

    /// Play nothing more of the current rumble before `at`.
    fn pause_until(&mut self, at: Instant) {
        if let Some(pulse) = &mut self.pulse {
            pulse.next = pulse.next.max(at);
        }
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

    use super::{CHECK_PERIOD, Gamepads, PULSE_PERIOD, RETRY_MAX, Retry, RumbleSchedule, backoff};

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

    #[test]
    fn a_changing_rumble_keeps_its_pulse_spacing() {
        let start = Instant::now();
        let mut schedule = RumbleSchedule::default();
        schedule.apply(rumble(0xffff, 0, None), start);
        assert!(schedule.due(start).is_some());

        let soon = start + PULSE_PERIOD / 4;
        schedule.apply(rumble(0x8000, 0, None), soon);
        schedule.apply(rumble(0x1000, 0x4000, None), soon);
        assert_eq!(schedule.due(soon), None);
        assert_eq!(schedule.next_pulse(), Some(start + PULSE_PERIOD));
        assert_eq!(
            schedule.due(start + PULSE_PERIOD),
            Some(HapticWaveform::SubtleCollision)
        );
    }

    #[test]
    fn a_rumble_after_one_that_ended_pulses_at_once() {
        let start = Instant::now();
        let mut schedule = RumbleSchedule::default();
        schedule.apply(rumble(0xffff, 0, Some(PULSE_PERIOD / 4)), start);
        assert!(schedule.due(start).is_some());

        let later = start + PULSE_PERIOD / 2;
        schedule.apply(rumble(0xffff, 0, None), later);
        assert!(schedule.due(later).is_some());
    }

    #[test]
    fn a_pause_holds_the_rumble_back_and_survives_a_change() {
        let start = Instant::now();
        let mut schedule = RumbleSchedule::default();
        schedule.apply(rumble(0xffff, 0, None), start);
        assert!(schedule.due(start).is_some());
        let resume = start + PULSE_PERIOD * 8;
        schedule.pause_until(resume);

        schedule.apply(rumble(0x8000, 0, None), start + PULSE_PERIOD);
        assert_eq!(schedule.due(start + PULSE_PERIOD * 2), None);
        assert!(schedule.due(resume).is_some());
    }

    #[test]
    fn creating_a_pad_is_retried_ever_less_often() {
        assert_eq!(backoff(None), CHECK_PERIOD);
        assert_eq!(backoff(Some(CHECK_PERIOD)), CHECK_PERIOD * 2);
        assert_eq!(backoff(Some(RETRY_MAX)), RETRY_MAX);
        assert_eq!(backoff(Some(RETRY_MAX / 2 + CHECK_PERIOD)), RETRY_MAX);
    }

    /// The run loop drops [`Gamepads::lost`] whenever another event wins its
    /// `select!` and polls a fresh one next turn. A retry that waited a delay
    /// from each poll would never come on a busy agent; it must come at the
    /// deadline the first wait set.
    #[tokio::test(start_paused = true)]
    async fn a_retry_keeps_its_deadline_across_fresh_waits() {
        let shared = openlogi_agent_core::orchestrator::Orchestrator::new(
            openlogi_core::config::Config::default(),
            std::sync::Arc::new(openlogi_agent_core::observable::ObservableState::new(
                "test".to_owned(),
            )),
        )
        .shared();
        let mut gamepads = Gamepads::new(shared);
        gamepads.retry = Some(Retry {
            wait: CHECK_PERIOD,
            at: Instant::now() + CHECK_PERIOD,
        });

        let interrupted = tokio::time::timeout(CHECK_PERIOD / 2, gamepads.lost()).await;
        assert!(interrupted.is_err(), "not due yet");

        let resumed = Instant::now();
        tokio::time::timeout(CHECK_PERIOD, gamepads.lost())
            .await
            .expect("the retry did not come at its deadline");
        assert_eq!(resumed.elapsed(), CHECK_PERIOD / 2);
    }
}
