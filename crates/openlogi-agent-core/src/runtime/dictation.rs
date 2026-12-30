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

    /// The window `exe`'s dictation started in, if one is remembered.
    fn window_of(&self, exe: &str) -> Option<PointerTarget> {
        match self {
            Self::Idle => None,
            Self::Watching(windows) => windows.get(exe).map(|started| started.window),
        }
    }

    /// Forget the window `exe`'s dictation started in.
    fn forget(&mut self, exe: &str) {
        if let Self::Watching(windows) = self {
            windows.remove(exe);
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

/// What a press of the toggle button came to.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// Not a toggle press, or no listed application is recording or in
    /// front: the press runs as bound.
    RunAsBound,
    /// A listed application's shortcut was sent in the bound one's place.
    Handled,
    /// As [`Self::Handled`], and the start window remembered needs a watcher.
    HandledWatching,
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

    /// Start or end a listed application's dictation, if `action` on
    /// `control` is a toggle press. `false` leaves the press to run as bound.
    pub(super) fn press(&mut self, control: &PressControl, action: &Action) -> bool {
        match self.press_on(&mut Native, control, action, Instant::now()) {
            Verdict::RunAsBound => false,
            Verdict::Handled => true,
            Verdict::HandledWatching => {
                self.watch();
                true
            }
        }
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

    /// The one decision for a press, as of `now`: a listed application that
    /// is recording has its dictation ended; else the listed application in
    /// the foreground gets its own shortcut, whatever profile the pointer
    /// picked the bound one from, and its window is remembered; else the
    /// press runs as bound.
    fn press_on(
        &mut self,
        desktop: &mut impl Desktop,
        control: &PressControl,
        action: &Action,
        now: Instant,
    ) -> Verdict {
        let Some(toggle) = self.toggle_for(control, action) else {
            return Verdict::RunAsBound;
        };
        if let Some(recording) = desktop.recording()
            && let Some(app) = toggle
                .apps
                .iter()
                .find(|app| recording.contains(&app.exe.to_lowercase()))
        {
            self.stop(desktop, app);
            return Verdict::Handled;
        }
        let Some((app, window)) = toggle.apps.iter().find_map(|app| {
            desktop
                .foreground_window_of(&app.exe.to_lowercase())
                .map(|window| (app, window))
        }) else {
            return Verdict::RunAsBound;
        };
        let exe = app.exe.to_lowercase();
        info!(%exe, "a listed application is in front → starting its dictation");
        desktop.send(app);
        if !app.focus {
            return Verdict::Handled;
        }
        let started = Started {
            window,
            seen: false,
            at: now,
        };
        if self.start_windows().remember(exe, started) {
            Verdict::HandledWatching
        } else {
            Verdict::Handled
        }
    }

    /// End `app`'s running dictation, in the window it started in when it
    /// listens only there. That window stays remembered while none can be
    /// activated, so the next press tries it again.
    fn stop(&mut self, desktop: &mut impl Desktop, app: &DictationApp) {
        let exe = app.exe.to_lowercase();
        if app.focus {
            let started_in = self.start_windows().window_of(&exe);
            let focused = started_in.is_some_and(|window| desktop.focus(window))
                || desktop
                    .top_window_of(&exe)
                    .is_some_and(|window| desktop.focus(window));
            if !focused {
                warn!(%exe, "dictation is running but its window cannot be activated — press ignored");
                return;
            }
            self.start_windows().forget(&exe);
        }
        info!(%exe, "dictation is running → ending it");
        desktop.send(app);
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
        /// Claude's foreground window.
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

    /// Claude (`Ctrl+D`) listens in its own window; Handy (`Ctrl+Space`)
    /// from any.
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

    fn claude_in_front() -> Fake {
        Fake {
            foreground: Some(FIRST),
            recording: Some(Vec::new()),
            ..Fake::default()
        }
    }

    fn press(toggles: &mut DictationToggles, desktop: &mut Fake, chord: &str) -> Verdict {
        toggles.press_on(desktop, &haptic(), &shortcut(chord), Instant::now())
    }

    #[test]
    fn nothing_listed_recording_or_in_front_runs_the_press_as_bound() {
        for recording in [None, Some(vec![]), Some(vec!["ms-teams.exe".to_owned()])] {
            for pressed in ["Ctrl+D", "Ctrl+Space"] {
                let mut desktop = Fake {
                    recording: recording.clone(),
                    ..Fake::default()
                };
                let mut toggles = toggles();
                assert_eq!(
                    press(&mut toggles, &mut desktop, pressed),
                    Verdict::RunAsBound
                );
                assert!(desktop.sent.is_empty());
                assert!(matches!(*toggles.start_windows(), StartWindows::Idle));
            }
        }
    }

    #[test]
    fn the_application_in_front_starts_with_its_own_shortcut() {
        // The pointer rests over another window, so the press is bound to
        // Handy's Ctrl+Space; Claude is in front and gets its Ctrl+D.
        let mut toggles = toggles();
        let mut desktop = claude_in_front();
        assert_eq!(
            press(&mut toggles, &mut desktop, "Ctrl+Space"),
            Verdict::HandledWatching
        );
        assert_eq!(desktop.sent, ["Claude.exe"]);
        assert_eq!(toggles.start_windows().window_of("claude.exe"), Some(FIRST));
    }

    #[test]
    fn a_running_dictation_is_ended_before_one_is_started_in_front() {
        let mut toggles = toggles();
        let mut desktop = Fake {
            foreground: Some(FIRST),
            ..recording("handy.exe")
        };
        assert_eq!(
            press(&mut toggles, &mut desktop, "Ctrl+D"),
            Verdict::Handled
        );
        assert_eq!(desktop.sent, ["handy.exe"]);
        assert!(desktop.focused.is_empty());
        assert!(matches!(*toggles.start_windows(), StartWindows::Idle));
    }

    #[test]
    fn a_global_dictation_ends_from_any_window_without_changing_focus() {
        for pressed in ["Ctrl+D", "Ctrl+Space"] {
            let mut desktop = recording("handy.exe");
            assert_eq!(
                press(&mut toggles(), &mut desktop, pressed),
                Verdict::Handled
            );
            assert_eq!(desktop.sent, ["handy.exe"]);
            assert!(desktop.focused.is_empty());
        }
    }

    #[test]
    fn a_window_dictation_ends_in_the_window_it_started_in() {
        let mut toggles = toggles();
        let mut desktop = claude_in_front();
        press(&mut toggles, &mut desktop, "Ctrl+D");
        let mut desktop = Fake {
            top: Some(SECOND),
            ..recording("claude.exe")
        };
        assert_eq!(
            press(&mut toggles, &mut desktop, "Ctrl+Space"),
            Verdict::Handled
        );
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
            assert_eq!(
                press(&mut toggles, &mut desktop, "Ctrl+Space"),
                Verdict::Handled
            );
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
        assert_eq!(
            press(&mut toggles(), &mut desktop, "Ctrl+Space"),
            Verdict::Handled
        );
        assert!(desktop.sent.is_empty());
    }

    #[test]
    fn dictation_failed_focus_retry_boundary() {
        let mut toggles = toggles();
        press(&mut toggles, &mut claude_in_front(), "Ctrl+D");
        let mut desktop = Fake {
            top: Some(SECOND),
            refuses_focus: vec![FIRST, SECOND],
            ..recording("claude.exe")
        };
        press(&mut toggles, &mut desktop, "Ctrl+Space");
        assert!(desktop.sent.is_empty());

        desktop.refuses_focus.clear();
        desktop.focused.clear();
        press(&mut toggles, &mut desktop, "Ctrl+Space");
        assert_eq!(desktop.focused, [FIRST], "the retry still targets it");
        assert_eq!(desktop.sent, ["Claude.exe"]);
        assert_eq!(
            toggles.start_windows().window_of("claude.exe"),
            None,
            "an ended dictation forgets its window"
        );
    }

    #[test]
    fn other_buttons_and_actions_are_left_alone() {
        for (control, action) in [
            (PressControl::Button(ButtonId::Back), shortcut("Ctrl+D")),
            (PressControl::Key(1), shortcut("Ctrl+D")),
            (haptic(), shortcut("Ctrl+Home")),
            (haptic(), Action::Copy),
        ] {
            for mut desktop in [recording("handy.exe"), claude_in_front()] {
                assert_eq!(
                    toggles().press_on(&mut desktop, &control, &action, Instant::now()),
                    Verdict::RunAsBound
                );
                assert!(desktop.sent.is_empty());
            }
        }
        let switched_off = toggles();
        if let Some(toggle) = switched_off.config.write().unwrap().as_mut() {
            toggle.enabled = false;
        }
        for mut off in [DictationToggles::new(Arc::default()), switched_off] {
            for mut desktop in [recording("handy.exe"), claude_in_front()] {
                assert_eq!(
                    press(&mut off, &mut desktop, "Ctrl+Space"),
                    Verdict::RunAsBound
                );
            }
        }
    }

    #[test]
    fn a_recording_ended_elsewhere_forgets_its_start_window() {
        // Started by the button in window FIRST, stopped by keyboard, then
        // started by keyboard in window SECOND: the button must not end it
        // in FIRST.
        let mut toggles = toggles();
        let start = Instant::now();
        let mut desktop = claude_in_front();
        assert_eq!(
            toggles.press_on(&mut desktop, &haptic(), &shortcut("Ctrl+D"), start),
            Verdict::HandledWatching
        );
        let claude = ["claude.exe".to_owned()];
        assert!(toggles.start_windows().look(Some(&claude[..]), start));
        assert!(!toggles.start_windows().look(Some(&[][..]), start));
        let mut desktop = Fake {
            top: Some(SECOND),
            ..recording("claude.exe")
        };
        assert_eq!(
            press(&mut toggles, &mut desktop, "Ctrl+D"),
            Verdict::Handled
        );
        assert_eq!(desktop.focused, [SECOND]);
    }

    #[test]
    fn a_start_window_waits_a_while_for_its_recording() {
        let mut toggles = toggles();
        let start = Instant::now();
        let mut desktop = claude_in_front();
        toggles.press_on(&mut desktop, &haptic(), &shortcut("Ctrl+D"), start);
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
        let mut desktop = claude_in_front();
        assert_eq!(
            toggles.press_on(&mut desktop, &haptic(), &shortcut("Ctrl+D"), start),
            Verdict::HandledWatching
        );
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
        assert_eq!(windows.window_of("claude.exe"), None);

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
        assert_eq!(windows.window_of("claude.exe"), Some(FIRST));
        windows.forget("claude.exe");
        assert_eq!(windows.window_of("handy.exe"), Some(SECOND));
        windows.forget("handy.exe");
        assert!(
            !windows.remember("claude.exe".into(), started_at(FIRST, now)),
            "an emptied map keeps its watcher until it looks"
        );
        assert_eq!(windows.window_of("claude.exe"), Some(FIRST));
        windows.forget("claude.exe");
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
