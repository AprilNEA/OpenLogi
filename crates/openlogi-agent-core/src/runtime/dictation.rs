//! One button that starts an application's dictation and ends it from any
//! window.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use openlogi_core::binding::Action;
use openlogi_core::config::{DictationApp, DictationToggle};
use openlogi_hook::PointerTarget;
use tracing::{info, warn};

use super::button::PressControl;

/// The configured toggle, published by the orchestrator and read per press.
pub type SharedDictationToggle = Arc<RwLock<Option<DictationToggle>>>;

/// How often the microphone is read while a start window is remembered.
const WATCH_INTERVAL: Duration = Duration::from_millis(500);
/// How long a remembered start window waits for its application to start
/// recording before it is dropped.
const START_GRACE: Duration = Duration::from_secs(10);

/// The window a toggle press started an application's dictation in.
#[derive(Clone, Copy, Debug)]
struct Started {
    window: PointerTarget,
    /// Whether the application was seen recording since.
    seen: bool,
    at: Instant,
}

/// The remembered start windows, by lower-case executable name. While any
/// is remembered one watcher thread keeps them current; every transition
/// goes through the methods below.
#[derive(Debug, Default)]
enum StartWindows {
    /// Nothing remembered and no watcher running.
    #[default]
    Idle,
    /// A watcher runs. Its map may be empty until its next look, when it
    /// ends.
    Watching(HashMap<String, Started>),
}

impl StartWindows {
    /// Remember `started` for `exe`. Answers whether a watcher must be
    /// started for it; one already running takes it over.
    fn remember(&mut self, exe: String, started: Started) -> bool {
        match self {
            Self::Idle => {
                *self = Self::Watching(HashMap::from([(exe, started)]));
                true
            }
            Self::Watching(windows) => {
                windows.insert(exe, started);
                false
            }
        }
    }

    /// Take the window `exe`'s dictation started in, if one is remembered.
    fn take(&mut self, exe: &str) -> Option<PointerTarget> {
        match self {
            Self::Idle => None,
            Self::Watching(windows) => windows.remove(exe).map(|started| started.window),
        }
    }

    /// The watcher's look at the microphone: `recording` is `None` when it
    /// could not be read. Drops each window whose recording ended, or never
    /// began within [`START_GRACE`]: a recording ended by keyboard or by the
    /// application itself is not this toggle's to end in that window any
    /// more, and a later one may run in another window. Answers whether the
    /// watcher keeps running; once nothing is left it ends.
    fn look(&mut self, recording: Option<&[String]>, now: Instant) -> bool {
        let Self::Watching(windows) = self else {
            return false;
        };
        if let Some(recording) = recording {
            windows.retain(|exe, started| {
                if recording.contains(exe) {
                    started.seen = true;
                    return true;
                }
                !started.seen && now.saturating_duration_since(started.at) < START_GRACE
            });
        }
        if windows.is_empty() {
            *self = Self::Idle;
            return false;
        }
        true
    }

    /// The watcher could not be started: nothing remembered can be kept
    /// current, so nothing stays remembered.
    fn watcher_failed(&mut self) {
        *self = Self::Idle;
    }
}

fn lock(started: &Mutex<StartWindows>) -> MutexGuard<'_, StartWindows> {
    started.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the microphone and the windows look like to a toggle press.
trait Desktop {
    /// Lower-case executable names of the recording applications.
    fn recording(&mut self) -> Option<Vec<String>>;
    fn foreground_window_of(&mut self, exe: &str) -> Option<PointerTarget>;
    fn top_window_of(&mut self, exe: &str) -> Option<PointerTarget>;
    fn focus(&mut self, window: PointerTarget) -> bool;
    fn send(&mut self, app: &DictationApp);
}

/// The time the watcher keeps between its looks at the microphone.
trait Clock {
    fn sleep(&mut self, interval: Duration);
    fn now(&self) -> Instant;
}

struct Native;

impl Desktop for Native {
    fn recording(&mut self) -> Option<Vec<String>> {
        openlogi_hook::recording_applications()
    }

    fn foreground_window_of(&mut self, exe: &str) -> Option<PointerTarget> {
        openlogi_hook::foreground_window_of(exe)
    }

    fn top_window_of(&mut self, exe: &str) -> Option<PointerTarget> {
        openlogi_hook::top_window_of(exe)
    }

    fn focus(&mut self, window: PointerTarget) -> bool {
        openlogi_hook::pointer_target_is_focused(window) || openlogi_hook::focus_window(window)
    }

    fn send(&mut self, app: &DictationApp) {
        openlogi_inject::execute(&Action::CustomShortcut(app.shortcut.clone()));
    }
}

impl Clock for Native {
    fn sleep(&mut self, interval: Duration) {
        thread::sleep(interval);
    }

    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Keep the remembered start windows current until none is left.
fn keep_current(started: &Mutex<StartWindows>, desktop: &mut (impl Desktop + Clock)) {
    loop {
        desktop.sleep(WATCH_INTERVAL);
        let recording = desktop.recording();
        if !lock(started).look(recording.as_deref(), desktop.now()) {
            return;
        }
    }
}

/// Decides what a press of the toggle button does. The microphone says
/// whether dictation runs, so ending it by keyboard, or the application
/// ending it alone, leaves nothing stale here. Only the window dictation
/// started in is remembered.
pub(super) struct DictationToggles {
    config: SharedDictationToggle,
    started: Arc<Mutex<StartWindows>>,
}

impl DictationToggles {
    pub(super) fn new(config: SharedDictationToggle) -> Self {
        Self {
            config,
            started: Arc::default(),
        }
    }

    fn start_windows(&self) -> MutexGuard<'_, StartWindows> {
        lock(&self.started)
    }

    /// Start the thread that keeps the remembered windows current; it ends
    /// once none is left.
    fn watch(&self) {
        self.watch_with(|watcher| {
            thread::Builder::new()
                .name("openlogi-dictation".into())
                .spawn(watcher)
                .map(drop)
        });
    }

    /// Run the watcher on what `spawn` starts it on.
    fn watch_with(&self, spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> io::Result<()>) {
        let started = Arc::clone(&self.started);
        if let Err(error) = spawn(Box::new(move || keep_current(&started, &mut Native))) {
            warn!(%error, "could not watch the dictation windows — start windows are not remembered");
            self.start_windows().watcher_failed();
        }
    }

    /// End the dictation that is running, if `action` on `control` is a
    /// toggle press and one runs. `false` leaves the press to run as bound.
    pub(super) fn stop(&mut self, control: &PressControl, action: &Action) -> bool {
        self.stop_on(&mut Native, control, action)
    }

    /// Remember the window a toggle press started dictation in.
    pub(super) fn started(&mut self, control: &PressControl, action: &Action) {
        if self.started_on(&mut Native, control, action, Instant::now()) {
            self.watch();
        }
    }

    fn toggle_for(&self, control: &PressControl, action: &Action) -> Option<DictationToggle> {
        let (PressControl::Button(button), Action::CustomShortcut(combo)) = (control, action)
        else {
            return None;
        };
        self.config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|toggle| {
                toggle.enabled
                    && toggle.button == *button
                    && toggle.apps.iter().any(|app| app.shortcut == *combo)
            })
            .cloned()
    }

    fn stop_on(
        &mut self,
        desktop: &mut impl Desktop,
        control: &PressControl,
        action: &Action,
    ) -> bool {
        let Some(toggle) = self.toggle_for(control, action) else {
            return false;
        };
        let Some(recording) = desktop.recording() else {
            return false;
        };
        let Some(app) = toggle
            .apps
            .iter()
            .find(|app| recording.contains(&app.exe.to_lowercase()))
        else {
            return false;
        };
        let exe = app.exe.to_lowercase();
        if app.focus {
            let started_in = self.start_windows().take(&exe);
            let focused = started_in.is_some_and(|window| desktop.focus(window))
                || desktop
                    .top_window_of(&exe)
                    .is_some_and(|window| desktop.focus(window));
            if !focused {
                warn!(%exe, "dictation is running but its window cannot be activated — press ignored");
                return true;
            }
        }
        info!(%exe, "dictation is running → ending it");
        desktop.send(app);
        true
    }

    /// Remember, as of `now`, the foreground window of each application
    /// whose dictation the press may have started. Answers whether a watcher
    /// must be started for them.
    fn started_on(
        &mut self,
        desktop: &mut impl Desktop,
        control: &PressControl,
        action: &Action,
        now: Instant,
    ) -> bool {
        let Some(toggle) = self.toggle_for(control, action) else {
            return false;
        };
        let mut needs_watcher = false;
        for app in toggle.apps.iter().filter(|app| app.focus) {
            let exe = app.exe.to_lowercase();
            if let Some(window) = desktop.foreground_window_of(&exe) {
                let started = Started {
                    window,
                    seen: false,
                    at: now,
                };
                needs_watcher |= self.start_windows().remember(exe, started);
            }
        }
        needs_watcher
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use openlogi_core::binding::ButtonId;

    use super::*;

    const FIRST: PointerTarget = PointerTarget::Window {
        process_id: 41,
        window_id: 7,
    };
    const SECOND: PointerTarget = PointerTarget::Window {
        process_id: 41,
        window_id: 9,
    };

    #[derive(Default)]
    struct Fake {
        recording: Option<Vec<String>>,
        foreground: Option<PointerTarget>,
        top: Option<PointerTarget>,
        refuses_focus: Vec<PointerTarget>,
        focused: Vec<PointerTarget>,
        sent: Vec<String>,
        /// The watcher's clock; each sleep moves it on and reads the next
        /// microphone state from `script`.
        clock: Option<Instant>,
        script: VecDeque<Option<Vec<String>>>,
        sleeps: usize,
    }

    impl Desktop for Fake {
        fn recording(&mut self) -> Option<Vec<String>> {
            self.recording.clone()
        }

        fn foreground_window_of(&mut self, exe: &str) -> Option<PointerTarget> {
            self.foreground.filter(|_| exe == "claude.exe")
        }

        fn top_window_of(&mut self, exe: &str) -> Option<PointerTarget> {
            self.top.filter(|_| exe == "claude.exe")
        }

        fn focus(&mut self, window: PointerTarget) -> bool {
            self.focused.push(window);
            !self.refuses_focus.contains(&window)
        }

        fn send(&mut self, app: &DictationApp) {
            self.sent.push(app.exe.clone());
        }
    }

    impl Clock for Fake {
        fn sleep(&mut self, interval: Duration) {
            self.sleeps += 1;
            self.clock = self.clock.map(|now| now + interval);
            self.recording = self
                .script
                .pop_front()
                .expect("the watcher ends before its script does");
        }

        fn now(&self) -> Instant {
            self.clock.expect("the test sets the clock")
        }
    }

    fn shortcut(chord: &str) -> Action {
        Action::CustomShortcut(chord.parse().expect("valid shortcut"))
    }

    fn haptic() -> PressControl {
        PressControl::Button(ButtonId::HapticPanel)
    }

    fn app(exe: &str, chord: &str, focus: bool) -> DictationApp {
        DictationApp {
            exe: exe.to_owned(),
            shortcut: chord.parse().expect("valid shortcut"),
            focus,
        }
    }

    fn toggles() -> DictationToggles {
        DictationToggles::new(Arc::new(RwLock::new(Some(DictationToggle {
            enabled: true,
            button: ButtonId::HapticPanel,
            apps: vec![
                app("Claude.exe", "Ctrl+D", true),
                app("handy.exe", "Ctrl+Space", false),
            ],
            previous: Vec::new(),
        }))))
    }

    fn recording(exe: &str) -> Fake {
        Fake {
            recording: Some(vec![exe.to_owned()]),
            ..Fake::default()
        }
    }

    #[test]
    fn nothing_listed_recording_runs_the_press_as_bound() {
        for recording in [None, Some(vec![]), Some(vec!["ms-teams.exe".to_owned()])] {
            let mut desktop = Fake {
                recording,
                ..Fake::default()
            };
            assert!(!toggles().stop_on(&mut desktop, &haptic(), &shortcut("Ctrl+D")));
            assert!(desktop.sent.is_empty());
        }
    }

    #[test]
    fn a_global_dictation_ends_from_any_window_without_changing_focus() {
        for pressed in ["Ctrl+D", "Ctrl+Space"] {
            let mut desktop = recording("handy.exe");
            assert!(toggles().stop_on(&mut desktop, &haptic(), &shortcut(pressed)));
            assert_eq!(desktop.sent, ["handy.exe"]);
            assert!(desktop.focused.is_empty());
        }
    }

    #[test]
    fn a_window_dictation_ends_in_the_window_it_started_in() {
        let mut toggles = toggles();
        let mut desktop = Fake {
            foreground: Some(FIRST),
            ..Fake::default()
        };
        toggles.started_on(&mut desktop, &haptic(), &shortcut("Ctrl+D"), Instant::now());
        let mut desktop = Fake {
            top: Some(SECOND),
            ..recording("claude.exe")
        };
        assert!(toggles.stop_on(&mut desktop, &haptic(), &shortcut("Ctrl+Space")));
        assert_eq!(desktop.focused, [FIRST]);
        assert_eq!(desktop.sent, ["Claude.exe"]);
    }

    #[test]
    fn a_closed_or_unknown_start_window_falls_back_to_the_topmost_one() {
        let remembered = toggles();
        remembered.start_windows().remember(
            "claude.exe".into(),
            Started {
                window: FIRST,
                seen: true,
                at: Instant::now(),
            },
        );
        for mut toggles in [remembered, toggles()] {
            let mut desktop = Fake {
                top: Some(SECOND),
                refuses_focus: vec![FIRST],
                ..recording("claude.exe")
            };
            assert!(toggles.stop_on(&mut desktop, &haptic(), &shortcut("Ctrl+Space")));
            assert_eq!(desktop.focused.last(), Some(&SECOND));
            assert_eq!(desktop.sent, ["Claude.exe"]);
        }
    }

    #[test]
    fn an_unreachable_window_neither_gets_the_shortcut_nor_starts_another_dictation() {
        let mut desktop = Fake {
            top: Some(SECOND),
            refuses_focus: vec![SECOND],
            ..recording("claude.exe")
        };
        assert!(toggles().stop_on(&mut desktop, &haptic(), &shortcut("Ctrl+Space")));
        assert!(desktop.sent.is_empty());
    }

    #[test]
    fn other_buttons_and_actions_are_left_alone() {
        for (control, action) in [
            (PressControl::Button(ButtonId::Back), shortcut("Ctrl+D")),
            (PressControl::Key(1), shortcut("Ctrl+D")),
            (haptic(), shortcut("Ctrl+Home")),
            (haptic(), Action::Copy),
        ] {
            let mut desktop = recording("handy.exe");
            assert!(!toggles().stop_on(&mut desktop, &control, &action));
        }
        let switched_off = toggles();
        if let Some(toggle) = switched_off.config.write().unwrap().as_mut() {
            toggle.enabled = false;
        }
        for mut off in [DictationToggles::new(Arc::default()), switched_off] {
            let mut desktop = recording("handy.exe");
            assert!(!off.stop_on(&mut desktop, &haptic(), &shortcut("Ctrl+Space")));
        }
    }

    #[test]
    fn a_recording_ended_elsewhere_forgets_its_start_window() {
        // Started by the button in window FIRST, stopped by keyboard, then
        // started by keyboard in window SECOND: the button must not end it
        // in FIRST.
        let mut toggles = toggles();
        let start = Instant::now();
        let mut desktop = Fake {
            foreground: Some(FIRST),
            ..Fake::default()
        };
        assert!(toggles.started_on(&mut desktop, &haptic(), &shortcut("Ctrl+D"), start));
        let claude = ["claude.exe".to_owned()];
        assert!(toggles.start_windows().look(Some(&claude[..]), start));
        assert!(!toggles.start_windows().look(Some(&[][..]), start));
        let mut desktop = Fake {
            top: Some(SECOND),
            ..recording("claude.exe")
        };
        assert!(toggles.stop_on(&mut desktop, &haptic(), &shortcut("Ctrl+D")));
        assert_eq!(desktop.focused, [SECOND]);
    }

    #[test]
    fn a_start_window_waits_a_while_for_its_recording() {
        let mut toggles = toggles();
        let start = Instant::now();
        let mut desktop = Fake {
            foreground: Some(FIRST),
            ..Fake::default()
        };
        toggles.started_on(&mut desktop, &haptic(), &shortcut("Ctrl+D"), start);
        assert!(
            toggles
                .start_windows()
                .look(Some(&[][..]), start + START_GRACE / 2)
        );
        assert!(
            !toggles
                .start_windows()
                .look(Some(&[][..]), start + START_GRACE)
        );
        assert!(matches!(*toggles.start_windows(), StartWindows::Idle));
    }

    /// The toggles with Claude's start window remembered at `start`, and a
    /// watcher clock at `start` that reads `script` after each sleep.
    fn watching(start: Instant, script: Vec<Option<Vec<String>>>) -> (DictationToggles, Fake) {
        let mut toggles = toggles();
        let mut desktop = Fake {
            foreground: Some(FIRST),
            ..Fake::default()
        };
        assert!(toggles.started_on(&mut desktop, &haptic(), &shortcut("Ctrl+D"), start));
        let watcher = Fake {
            clock: Some(start),
            script: script.into(),
            ..Fake::default()
        };
        (toggles, watcher)
    }

    #[test]
    fn the_watcher_polls_until_the_recording_it_saw_ends() {
        let claude = || Some(vec!["claude.exe".to_owned()]);
        let start = Instant::now();
        let (toggles, mut watcher) = watching(
            start,
            vec![Some(Vec::new()), claude(), None, claude(), Some(Vec::new())],
        );
        keep_current(&toggles.started, &mut watcher);
        assert_eq!(watcher.sleeps, 5, "one look per interval, until it ends");
        assert!(watcher.script.is_empty());
        assert!(matches!(*toggles.start_windows(), StartWindows::Idle));
    }

    #[test]
    fn the_watcher_drops_a_start_window_whose_recording_never_began() {
        let start = Instant::now();
        let looks = usize::try_from(START_GRACE.as_millis() / WATCH_INTERVAL.as_millis())
            .expect("a small count");
        let (toggles, mut watcher) = watching(
            start,
            std::iter::repeat_n(Some(Vec::new()), looks).collect(),
        );
        keep_current(&toggles.started, &mut watcher);
        assert_eq!(
            watcher.sleeps, looks,
            "kept through the grace, dropped at its end"
        );
        assert!(matches!(*toggles.start_windows(), StartWindows::Idle));
    }

    #[test]
    fn a_watcher_that_cannot_start_forgets_the_start_window() {
        let (toggles, _) = watching(Instant::now(), Vec::new());
        toggles.watch_with(|_| Err(io::Error::other("no threads left")));
        assert!(matches!(*toggles.start_windows(), StartWindows::Idle));
    }

    fn started_at(window: PointerTarget, at: Instant) -> Started {
        Started {
            window,
            seen: false,
            at,
        }
    }

    #[test]
    fn dictation_watcher_state_boundary() {
        let now = Instant::now();
        let mut windows = StartWindows::Idle;
        assert!(
            !windows.look(Some(&[][..]), now),
            "no watcher runs for nothing"
        );
        assert_eq!(windows.take("claude.exe"), None);

        assert!(
            windows.remember("claude.exe".into(), started_at(FIRST, now)),
            "the first window starts a watcher"
        );
        assert!(
            !windows.remember("handy.exe".into(), started_at(SECOND, now)),
            "a running watcher takes a later window over"
        );
        assert!(
            windows.look(None, now + START_GRACE),
            "an unread microphone drops nothing"
        );
        assert_eq!(windows.take("claude.exe"), Some(FIRST));
        assert_eq!(windows.take("handy.exe"), Some(SECOND));
        assert!(
            !windows.remember("claude.exe".into(), started_at(FIRST, now)),
            "an emptied map keeps its watcher until it looks"
        );
        assert_eq!(windows.take("claude.exe"), Some(FIRST));
        assert!(
            !windows.look(None, now),
            "the watcher ends once nothing is left"
        );
        assert!(matches!(windows, StartWindows::Idle));

        assert!(windows.remember("claude.exe".into(), started_at(FIRST, now)));
        windows.watcher_failed();
        assert!(
            matches!(windows, StartWindows::Idle),
            "a failed watcher start forgets the window"
        );
        assert!(
            windows.remember("claude.exe".into(), started_at(FIRST, now)),
            "the next press tries to start a watcher again"
        );
    }
}
