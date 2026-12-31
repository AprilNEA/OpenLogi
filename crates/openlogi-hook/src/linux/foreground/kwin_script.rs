//! Frontmost backend for KWin (KDE Plasma), fed by a companion KWin script.
//!
//! KWin is not wlroots-based, so it implements no `wlr-foreign-toplevel`, and
//! its own `org.kde.KWin` D-Bus interface has no way to read the active window
//! without user interaction: `getWindowInfo` needs a window UUID that nothing
//! hands out, and `queryWindowInfo` asks the user to click a window. Verified
//! against KWin 6 on a live Plasma Wayland session — the whole reason this
//! backend exists rather than a direct D-Bus read.
//!
//! What KWin *does* offer is scripting: a script sees
//! `workspace.activeWindow.resourceClass` and can `callDBus` out. So the flow
//! runs the opposite way from the GNOME backend — there the shell serves and
//! OpenLogi subscribes; here **OpenLogi serves and the script pushes** on every
//! activation, because a KWin script can call D-Bus but cannot export a service.
//!
//! # Why this backend loads the script itself
//!
//! Pushing has two consequences a polled backend does not have, and both are
//! solved by making the load part of startup rather than a user step:
//!
//! - **A pushed value cannot be asked for again.** The script reports the
//!   active window once at load and then only on change, so a script already
//!   running when OpenLogi starts has *already* sent its only unprompted
//!   update, into a bus name nobody owned yet. Focus would then stay unknown
//!   until the user next switched windows — possibly not for hours.
//! - **A push-fed backend cannot tell "no companion" from "nothing focused
//!   yet".** Both are an empty cache, so simply serving the name and hoping
//!   would make this candidate succeed on *every* session with a session bus
//!   — GNOME included — permanently suppressing the X11/XWayland fallback that
//!   is the only frontmost source those sessions have.
//!
//! So [`candidate`] claims the bus name first, then drives KWin's scripting
//! interface to (re)load the script, and reports failure unless every step
//! works. A session without the script installed, or without KWin at all,
//! fails at a definite step and falls through to the next candidate exactly as
//! before. Reloading an already-loaded script is deliberate: it is what makes
//! the load-time push land *after* the name exists.
//!
//! `resourceClass` is the same string X11 reports as `WM_CLASS`, so per-app
//! profile keys stay consistent across X11, XWayland and Plasma Wayland.

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use tracing::debug;
use zbus::blocking::connection::Builder;
use zbus::{interface, proxy};

use super::{FrontmostSource, PublishAppId, RECONNECT_DELAY, StopToken};

/// Distinct from the GNOME extension's `org.openlogi.Frontmost`, which is a
/// *served* interface pointing the other way — sharing a name would let the two
/// backends fight over ownership on a session that somehow had both.
const DBUS_NAME: &str = "org.openlogi.KWinFrontmost";
const DBUS_PATH: &str = "/org/openlogi/KWinFrontmost";

/// Also the name KWin's scripting interface keys a loaded script by. Must match
/// `KPlugin.Id` in the script's `metadata.json`.
const SCRIPT_PLUGIN_ID: &str = "openlogi-frontmost";

/// Inside an XDG data directory. KWin resolves its script packages the same
/// way, so searching the same directories finds exactly what a System Settings
/// install would have registered.
const SCRIPT_SUBPATH: &str = "kwin/scripts/openlogi-frontmost/contents/code/main.js";

/// Without a cap on every call into KWin, a stalled compositor would block its
/// caller forever — the probe runs inside the [`FRONTMOST`](super::FRONTMOST)
/// initializer, so a stall there blocks every thread that touches it.
const METHOD_TIMEOUT: Duration = Duration::from_secs(5);

/// [`Focus::Silent`] is deliberately distinct from [`Focus::Empty`]: a push
/// carrying the empty string is KWin saying "nothing is focused", which is a
/// working pipeline, while silence may equally mean the script never ran.
/// Collapsing the two would make [`candidate`] unable to tell a live companion
/// from a dead one.
#[derive(Default, PartialEq, Eq)]
enum Focus {
    #[default]
    Silent,
    /// KWin activated no window — desktop focus, or the last window closing.
    Empty,
    /// The focused window's `resourceClass`.
    Window(String),
}

impl Focus {
    fn app_id(&self) -> Option<String> {
        match self {
            Self::Window(class) => Some(class.clone()),
            Self::Silent | Self::Empty => None,
        }
    }
}

/// The script pushes on its own schedule, not on a poll the observer worker
/// drives, so a push has to reach `publish` directly from the receiver rather
/// than through a loop in [`KWinScriptSource::observe`].
///
/// Focus and callback share one lock, and every publish happens while holding
/// it: otherwise a snapshot read before a push could be published after it and
/// win the hub's version check with the stale value.
struct Shared {
    state: Mutex<SharedState>,
}

#[derive(Default)]
struct SharedState {
    focus: Focus,
    publish: Option<PublishAppId>,
}

impl Shared {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(SharedState::default()),
        })
    }

    fn lock(&self) -> MutexGuard<'_, SharedState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn app_id(&self) -> Option<String> {
        self.lock().focus.app_id()
    }

    fn set_focus(&self, focus: Focus) {
        let mut state = self.lock();
        state.focus = focus;
        if let Some(publish) = &state.publish {
            publish(state.focus.app_id());
        }
    }

    fn set_publish(&self, publish: Option<PublishAppId>) {
        self.register_observer(publish, || {});
    }

    /// `interleave` runs after the callback is installed and after a snapshot
    /// is read, before that snapshot is announced. A push in the gap publishes
    /// the new class itself. This function must not announce the snapshot it
    /// read: the hub numbers publishes in call order, so a stale snapshot
    /// announced afterwards would replace the newer class.
    fn register_observer(&self, publish: Option<PublishAppId>, interleave: impl FnOnce()) {
        {
            let mut state = self.lock();
            state.publish.clone_from(&publish);
        }
        let Some(publish) = publish else {
            return;
        };
        let mut interleave = Some(interleave);
        loop {
            let snapshot = self.app_id();
            if let Some(gap) = interleave.take() {
                gap();
            }
            let current = self.app_id();
            if current != snapshot {
                continue;
            }
            publish(current.clone());
            if self.app_id() == current {
                return;
            }
        }
    }
}

type Cached = Arc<Shared>;

/// The push is sent as the script loads, so this is normally over in
/// milliseconds; the cap exists because `loadScript` reports success for a file
/// KWin never actually runs, making an arrived push the only real proof that
/// the companion works.
const FIRST_PUSH_TIMEOUT: Duration = Duration::from_secs(2);

const RELOAD_TIMEOUT: Duration = Duration::from_secs(1);

const FIRST_PUSH_POLL: Duration = Duration::from_millis(25);

/// Note the lowercase `kwin` in the interface name — `org.kde.KWin.Scripting`
/// does not exist. Only the blocking proxy is generated (`gen_async = false`),
/// matching the synchronous startup path this runs on.
#[proxy(
    interface = "org.kde.kwin.Scripting",
    default_service = "org.kde.KWin",
    default_path = "/Scripting",
    gen_async = false
)]
///
/// Every method carries an explicit `name`: KWin spells these members in
/// camelCase, while zbus would otherwise derive PascalCase ones that simply do
/// not exist on the interface.
trait KWinScripting {
    #[zbus(name = "isScriptLoaded")]
    fn is_script_loaded(&self, plugin_id: &str) -> zbus::Result<bool>;
    #[zbus(name = "unloadScript")]
    fn unload_script(&self, plugin_id: &str) -> zbus::Result<bool>;
    /// Only a refusal (`-1`) matters in the returned id — the script is addressed
    /// by plugin id everywhere else.
    #[zbus(name = "loadScript")]
    fn load_script(&self, file_path: &str, plugin_id: &str) -> zbus::Result<i32>;
    /// Starts every loaded-but-not-yet-running script. A no-op for scripts that
    /// are already running, which is why the reload above is what actually
    /// re-triggers our script's load-time push.
    #[zbus(name = "start")]
    fn start(&self) -> zbus::Result<()>;
}

struct Receiver {
    cached: Cached,
}

#[interface(name = "org.openlogi.KWinFrontmost")]
impl Receiver {
    fn set_focused_window_class(&self, class: &str) {
        let value = if class.is_empty() {
            Focus::Empty
        } else {
            Focus::Window(class.to_owned())
        };
        self.cached.set_focus(value);
    }
}

pub(super) struct KWinScriptSource {
    cached: Cached,
    // Owning the connection is what keeps the bus name claimed and the object
    // served; nothing reads it again.
    _connection: zbus::blocking::Connection,
    // Dropping the sender is what stops the watchdog thread.
    _watchdog: mpsc::Sender<()>,
}

/// A failed call (KWin exited or restarted) counts as lost too.
fn companion_alive(connection: &zbus::blocking::Connection) -> bool {
    KWinScriptingProxy::new(connection)
        .and_then(|scripting| scripting.is_script_loaded(SCRIPT_PLUGIN_ID))
        .unwrap_or(false)
}

#[derive(Clone, Copy)]
enum CompanionLiveness {
    Running,
    Lost,
}

/// A companion that is still loaded and has already pushed is left alone.
/// Silence, or a companion KWin is no longer running, forgets the last window
/// before reloading: no further push will arrive for it, and keeping it would
/// pin that app's bindings. `None` means this poll changed nothing.
fn recover_companion(
    cached: &Cached,
    liveness: CompanionLiveness,
    reload: impl FnOnce(&Cached) -> Result<(), ReloadError>,
) -> Option<Result<(), ReloadError>> {
    let silent = cached.lock().focus == Focus::Silent;
    if !silent && matches!(liveness, CompanionLiveness::Running) {
        return None;
    }
    debug!(silent, "kwin-script: companion script lost");
    cached.set_focus(Focus::Silent);
    Some(reload(cached))
}

/// Keep the companion alive for as long as the source exists, whether or not an
/// observer is running: a stopped script or a KWin restart sends nothing, and
/// neither does a reloaded script whose load-time push never arrived, so only
/// polling notices.
fn spawn_watchdog(
    connection: zbus::blocking::Connection,
    path: PathBuf,
    cached: Cached,
) -> mpsc::Sender<()> {
    let (sender, receiver) = mpsc::channel::<()>();
    thread::spawn(move || {
        while let Err(RecvTimeoutError::Timeout) = receiver.recv_timeout(RECONNECT_DELAY) {
            let liveness = if companion_alive(&connection) {
                CompanionLiveness::Running
            } else {
                CompanionLiveness::Lost
            };
            if let Some(result) = recover_companion(&cached, liveness, |cached| {
                reload_script(&connection, &path, cached)
            }) {
                match result {
                    Ok(()) => debug!("kwin-script: companion script reloaded"),
                    Err(error) => {
                        debug!(%error, "kwin-script: companion script still unavailable");
                    }
                }
            }
        }
    });
    sender
}

impl FrontmostSource for KWinScriptSource {
    fn frontmost_app_id(&mut self) -> Option<String> {
        self.cached.app_id()
    }

    /// The script pushes on its own schedule via [`Receiver`], which runs on zbus's
    /// executor thread rather than this one, and the watchdog keeps the companion
    /// alive, so there is nothing to poll here.
    fn observe(
        self: Box<Self>,
        stop: StopToken,
        publish: PublishAppId,
    ) -> Box<dyn FrontmostSource> {
        self.cached.set_publish(Some(publish));
        stop.wait();
        self.cached.set_publish(None);
        self
    }

    fn name(&self) -> &'static str {
        "kwin-script"
    }
}

/// Most specific first, so a per-user install shadows a system-wide one,
/// matching KWin.
fn data_dirs() -> Vec<PathBuf> {
    let home = env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));

    let shared = env::var_os("XDG_DATA_DIRS")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| OsString::from("/usr/local/share:/usr/share"));

    home.into_iter()
        .chain(env::split_paths(&shared))
        .filter(|dir| !dir.as_os_str().is_empty())
        .collect()
}

/// `exists` is injected so the search order can be tested without touching the
/// filesystem.
fn find_script(dirs: &[PathBuf], exists: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    dirs.iter()
        .map(|dir| dir.join(SCRIPT_SUBPATH))
        .find(|path| exists(path))
}

#[derive(Debug, thiserror::Error)]
enum ReloadError {
    #[error("KWin scripting call failed: {0}")]
    Bus(#[from] zbus::Error),
    /// `loadScript` answers with a slot index, or `-1` when it refuses — which it
    /// does when that plugin id is already loaded. Reaching this means the unload
    /// above did not take effect within [`RELOAD_TIMEOUT`], so the script KWin is
    /// running is not the one we just asked for and its load-time push is never
    /// coming.
    #[error("KWin refused to load the script (already loaded?)")]
    Refused,
    /// `loadScript` reports success for a path KWin never actually runs — it
    /// does not validate the file — so a missing push is the only evidence that
    /// the companion is not working.
    #[error("the script never reported a focused window")]
    Silent,
}

fn wait_for_script_load(
    mut load: impl FnMut() -> zbus::Result<i32>,
    pace: &impl Pace,
) -> Result<(), ReloadError> {
    let deadline = pace.now() + RELOAD_TIMEOUT;
    while load()? < 0 {
        if pace.now() >= deadline {
            return Err(ReloadError::Refused);
        }
        pace.wait(FIRST_PUSH_POLL);
    }
    Ok(())
}

fn reload_script(
    connection: &zbus::blocking::Connection,
    path: &Path,
    cached: &Cached,
) -> Result<(), ReloadError> {
    reload_script_with(
        &KWinScriptingProxy::new(connection)?,
        path,
        cached,
        &LivePace,
    )
}

/// Unloading first is what forces the load-time push: `start` alone does
/// nothing for a script KWin already started, so a script enabled through
/// System Settings would otherwise stay silent until the next window
/// activation.
fn reload_script_with(
    scripting: &KWinScriptingProxy<'_>,
    path: &Path,
    cached: &Cached,
    pace: &impl Pace,
) -> Result<(), ReloadError> {
    // The first call doubles as the "is this KWin at all?" probe: on a session
    // without it, this fails and the whole candidate declines.
    if scripting.is_script_loaded(SCRIPT_PLUGIN_ID)? {
        scripting.unload_script(SCRIPT_PLUGIN_ID)?;
    }
    // KWin defers the unloaded script's deletion, so `loadScript` keeps
    // refusing the plugin id until that lands; retry rather than decline.
    let path = path.to_string_lossy();
    wait_for_script_load(|| scripting.load_script(&path, SCRIPT_PLUGIN_ID), pace)?;
    scripting.start()?;
    await_first_push(cached, pace)
}

/// Clock and wait used while a companion is loading. Production sleeps; tests
/// advance a fake clock so a deadline can be reached without waiting it out.
trait Pace {
    fn now(&self) -> Instant;
    fn wait(&self, duration: Duration);
}

struct LivePace;

impl Pace for LivePace {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn wait(&self, duration: Duration) {
        thread::sleep(duration);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum FirstPush {
    Heard,
    Waiting,
    TimedOut,
}

struct FirstPushWait {
    deadline: Instant,
}

impl FirstPushWait {
    fn start(now: Instant) -> Self {
        Self {
            deadline: now + FIRST_PUSH_TIMEOUT,
        }
    }

    fn poll(&self, now: Instant, heard: bool) -> FirstPush {
        if heard {
            FirstPush::Heard
        } else if now >= self.deadline {
            FirstPush::TimedOut
        } else {
            FirstPush::Waiting
        }
    }
}

/// This is what keeps a broken or absent companion from capturing the backend
/// slot: without proof that pushes arrive, the candidate must decline so that
/// selection falls through to X11/XWayland.
fn await_first_push(cached: &Cached, pace: &impl Pace) -> Result<(), ReloadError> {
    let wait = FirstPushWait::start(pace.now());
    loop {
        let heard = cached.lock().focus != Focus::Silent;
        match wait.poll(pace.now(), heard) {
            FirstPush::Heard => return Ok(()),
            FirstPush::TimedOut => return Err(ReloadError::Silent),
            FirstPush::Waiting => pace.wait(FIRST_PUSH_POLL),
        }
    }
}

pub(super) fn candidate() -> Option<Box<dyn FrontmostSource>> {
    let path = find_script(&data_dirs(), Path::exists).or_else(|| {
        debug!("kwin-script: no companion script installed under any XDG data directory");
        None
    })?;

    let cached: Cached = Shared::new();
    let receiver = Receiver {
        cached: Arc::clone(&cached),
    };
    // Claim the name *before* loading the script, so the script's load-time
    // push has somewhere to land.
    let connection = Builder::session()
        .and_then(|builder| builder.name(DBUS_NAME))
        .and_then(|builder| builder.serve_at(DBUS_PATH, receiver))
        .map(|builder| builder.method_timeout(METHOD_TIMEOUT))
        .and_then(Builder::build)
        .map_err(|error| debug!(%error, "kwin-script: could not serve the push endpoint"))
        .ok()?;

    // Dropping `connection` on the error path releases the bus name again, so a
    // failure here leaves nothing behind for the next candidate to trip over.
    reload_script(&connection, &path, &cached)
        .map_err(|error| debug!(%error, "kwin-script: companion script unusable"))
        .ok()?;

    debug!(
        "kwin-script: loaded {} from {}",
        SCRIPT_PLUGIN_ID,
        path.display()
    );
    let watchdog = spawn_watchdog(connection.clone(), path, Arc::clone(&cached));
    Some(Box::new(KWinScriptSource {
        cached,
        _connection: connection,
        _watchdog: watchdog,
    }))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    struct ManualPace {
        now: Mutex<Instant>,
    }

    impl ManualPace {
        fn new(now: Instant) -> Self {
            Self {
                now: Mutex::new(now),
            }
        }
    }

    impl Pace for ManualPace {
        fn now(&self) -> Instant {
            *self.now.lock().unwrap_or_else(PoisonError::into_inner)
        }

        fn wait(&self, duration: Duration) {
            let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
            *now += duration;
        }
    }

    fn manual_pace() -> ManualPace {
        ManualPace::new(Instant::now())
    }

    fn receiver() -> (Receiver, Cached) {
        let cached: Cached = Shared::new();
        (
            Receiver {
                cached: Arc::clone(&cached),
            },
            cached,
        )
    }

    /// Read through the same mapping the backend uses, so the tests exercise
    /// `Focus::app_id` rather than the cache representation directly.
    fn frontmost(cached: &Cached) -> Option<String> {
        cached.app_id()
    }

    #[test]
    fn reports_nothing_until_the_script_pushes() {
        let (_receiver, cached) = receiver();
        assert_eq!(frontmost(&cached), None);
    }

    #[test]
    fn records_the_pushed_window_class() {
        let (receiver, cached) = receiver();
        receiver.set_focused_window_class("org.kde.konsole");
        assert_eq!(frontmost(&cached), Some("org.kde.konsole".to_owned()));
    }

    #[test]
    fn a_push_while_observed_reaches_the_publish_callback() {
        let (receiver, cached) = receiver();
        let seen: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let publish: PublishAppId = Arc::new(move |app| sink.lock().unwrap().push(app));
        cached.lock().publish = Some(publish);

        receiver.set_focused_window_class("org.kde.konsole");
        receiver.set_focused_window_class("");

        assert_eq!(
            *seen.lock().unwrap(),
            vec![Some("org.kde.konsole".to_owned()), None]
        );
    }

    #[test]
    fn registering_publishes_the_snapshot_and_loss_clears_it() {
        let (receiver, cached) = receiver();
        receiver.set_focused_window_class("org.kde.konsole");
        let seen: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        cached.set_publish(Some(Arc::new(move |app| sink.lock().unwrap().push(app))));

        cached.set_focus(Focus::Silent);

        assert_eq!(
            *seen.lock().unwrap(),
            vec![Some("org.kde.konsole".to_owned()), None]
        );
        assert_eq!(frontmost(&cached), None);
    }

    /// The hub versions each publish in call order. The interleave is the gap
    /// after the callback is installed and after Konsole is read, before that
    /// snapshot is announced. The push publishes KCalc while the callback is
    /// already live. Announcing the pre-gap snapshot afterwards would give
    /// Konsole the higher version and leave it as the frontmost app. Running
    /// the gap before the callback is installed would not publish KCalc at all.
    #[test]
    fn observer_start_vs_focus_push() {
        let (_receiver, cached) = receiver();
        cached.set_focus(Focus::Window("org.kde.konsole".to_owned()));
        let seen: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let published_during_gap = Arc::new(AtomicBool::new(false));
        let gap_flag = Arc::clone(&published_during_gap);
        let during = Arc::clone(&cached);
        let gap_seen = Arc::clone(&seen);
        cached.register_observer(
            Some(Arc::new(move |app| sink.lock().unwrap().push(app))),
            || {
                Receiver {
                    cached: Arc::clone(&during),
                }
                .set_focused_window_class("org.kde.kcalc");
                gap_flag.store(
                    gap_seen
                        .lock()
                        .unwrap()
                        .last()
                        .is_some_and(|app| app.as_deref() == Some("org.kde.kcalc")),
                    Ordering::Relaxed,
                );
            },
        );

        assert!(
            published_during_gap.load(Ordering::Relaxed),
            "the focus push in the gap must publish through the installed callback"
        );
        assert_eq!(
            seen.lock().unwrap().last().cloned(),
            Some(Some("org.kde.kcalc".to_owned()))
        );
        assert_eq!(frontmost(&cached), Some("org.kde.kcalc".to_owned()));
    }

    /// Skipping `set_focus(Focus::Silent)` in [`recover_companion`] leaves
    /// `org.kde.konsole` as the frontmost app after the lost poll.
    #[test]
    fn watchdog_forgets_the_window_and_reloads_a_lost_companion() {
        let (receiver, cached) = receiver();
        receiver.set_focused_window_class("org.kde.konsole");
        let reloads = Cell::new(0);
        let outcome = recover_companion(&cached, CompanionLiveness::Lost, |_| {
            reloads.set(reloads.get() + 1);
            Ok(())
        });

        assert!(outcome.is_some_and(|result| result.is_ok()));
        assert_eq!(reloads.get(), 1);
        assert_eq!(frontmost(&cached), None);

        receiver.set_focused_window_class("org.kde.kcalc");
        let outcome = recover_companion(&cached, CompanionLiveness::Running, |_| {
            panic!("a live companion that has already pushed must not be reloaded")
        });
        assert!(outcome.is_none());
        assert_eq!(frontmost(&cached), Some("org.kde.kcalc".to_owned()));
    }

    /// An app whose name happens to be blank would otherwise become a per-app
    /// profile key of `""`.
    #[test]
    fn treats_an_empty_class_as_no_frontmost_window() {
        let (receiver, cached) = receiver();
        receiver.set_focused_window_class("org.kde.konsole");
        receiver.set_focused_window_class("");
        assert_eq!(frontmost(&cached), None);
    }

    #[test]
    fn an_empty_push_still_counts_as_having_been_heard() {
        let (receiver, cached) = receiver();
        let pace = manual_pace();
        await_first_push(&cached, &pace).expect_err("silence must not count as heard");
        receiver.set_focused_window_class("");
        await_first_push(&cached, &pace).expect("an empty push is still a push");
    }

    /// LibreOffice's XWayland backend replaces a provisional class on the
    /// still-focused window (#2078). The KWin script must publish that rewrite
    /// without a new activation.
    #[test]
    fn focused_window_class_changes_without_activation() {
        let (receiver, cached) = receiver();
        receiver.set_focused_window_class("soffice.bin");
        receiver.set_focused_window_class("libreoffice-calc");
        assert_eq!(frontmost(&cached), Some("libreoffice-calc".to_owned()));
    }

    /// Reactivating the same window must not stack class watchers in the
    /// companion script: A → B → A should still deliver a single push when A's
    /// class changes while focused.
    #[test]
    fn class_watch_reactivation() {
        let (receiver, cached) = receiver();
        let seen: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        cached.lock().publish = Some(Arc::new(move |app| sink.lock().unwrap().push(app)));

        receiver.set_focused_window_class("app.a");
        receiver.set_focused_window_class("app.b");
        receiver.set_focused_window_class("app.a");
        seen.lock().unwrap().clear();
        receiver.set_focused_window_class("app.a.renamed");

        assert_eq!(
            seen.lock().unwrap().as_slice(),
            &[Some("app.a.renamed".to_owned())]
        );
        assert_eq!(frontmost(&cached), Some("app.a.renamed".to_owned()));
    }

    #[test]
    fn later_activations_replace_earlier_ones() {
        let (receiver, cached) = receiver();
        receiver.set_focused_window_class("org.kde.konsole");
        receiver.set_focused_window_class("org.kde.kcalc");
        assert_eq!(frontmost(&cached), Some("org.kde.kcalc".to_owned()));
        receiver.set_focused_window_class("org.kde.konsole");
        assert_eq!(frontmost(&cached), Some("org.kde.konsole".to_owned()));
    }

    #[test]
    fn a_script_that_never_pushes_is_rejected() {
        let (_receiver, cached) = receiver();
        let error = await_first_push(&cached, &manual_pace()).expect_err("silence must not pass");
        assert!(matches!(error, ReloadError::Silent));
    }

    /// The deadline is the first instant silence counts as failure. One
    /// nanosecond earlier the wait is still open, and a push that has arrived
    /// ends it.
    #[test]
    fn first_push_deadline() {
        let start = Instant::now();
        let wait = FirstPushWait::start(start);
        let just_before = wait
            .deadline
            .checked_sub(Duration::from_nanos(1))
            .expect("the first-push deadline is at least 1ns");
        assert_eq!(wait.poll(just_before, false), FirstPush::Waiting);
        assert_eq!(wait.poll(wait.deadline, false), FirstPush::TimedOut);
        assert_eq!(wait.poll(just_before, true), FirstPush::Heard);
    }

    /// Not finding the script is the signal that this is not a KWin session
    /// with the companion installed, which is what preserves the X11/XWayland
    /// fallback for every other Wayland desktop.
    #[test]
    fn finds_no_script_when_it_is_installed_nowhere() {
        let dirs = vec![PathBuf::from("/one"), PathBuf::from("/two")];
        assert_eq!(find_script(&dirs, |_| false), None);
    }

    #[test]
    fn finds_the_script_inside_a_data_directory() {
        let dirs = vec![PathBuf::from("/usr/share")];
        assert_eq!(
            find_script(&dirs, |path| path.starts_with("/usr/share")),
            Some(PathBuf::from("/usr/share").join(SCRIPT_SUBPATH))
        );
    }

    #[test]
    fn prefers_the_earliest_data_directory() {
        let dirs = vec![
            PathBuf::from("/home/user/.local/share"),
            PathBuf::from("/usr/share"),
        ];
        assert_eq!(
            find_script(&dirs, |_| true),
            Some(PathBuf::from("/home/user/.local/share").join(SCRIPT_SUBPATH))
        );
    }

    #[test]
    fn reload_retry_deadline() {
        let start = Instant::now();
        let pace = ManualPace::new(start);
        let loads = Cell::new(0_i32);
        wait_for_script_load(
            || {
                let slot = loads.get();
                loads.set(slot + 1);
                Ok(if slot == 0 { -1 } else { 0 })
            },
            &pace,
        )
        .expect("one refusal then success");
        assert_eq!(loads.get(), 2);
        assert!(
            pace.now() - start < RELOAD_TIMEOUT,
            "a successful retry must finish before the reload deadline"
        );

        let pace = ManualPace::new(start);
        let error = wait_for_script_load(|| Ok(-1), &pace).expect_err("must expire");
        assert!(matches!(error, ReloadError::Refused));
        assert_eq!(
            pace.now() - start,
            RELOAD_TIMEOUT,
            "the fake clock must reach the reload deadline"
        );
    }
}
