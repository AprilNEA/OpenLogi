//! Read the live keypad keys' sources and hand the values to the
//! orchestrator, which draws them. One look a second; each key is read only
//! as often as its own interval says. Reads run concurrently off the async
//! threads, because a source may be a command, and each value is drawn as
//! soon as it is read: a slow command delays no other key, and an active
//! key's time runs out on schedule whatever is being read. The same tick
//! reads the key pictures' file versions — off the orchestrator's lock — so
//! a key whose picture was replaced on disk is redrawn.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use openlogi_agent_core::live_keys::{LiveReader, LiveSources};
use openlogi_agent_core::orchestrator::Orchestrator;
use openlogi_core::config::PictureRevisions;
use tokio::sync::{Mutex, mpsc};
use tokio::time::{Interval, MissedTickBehavior};
use tracing::debug;

/// How often the watcher looks for due keys and ended activations.
const TICK: Duration = Duration::from_secs(1);

/// The running watcher's source commands. Dropping it ends them, which covers
/// an agent that leaves before it armed; the armed exit calls
/// [`Self::stop_commands`], as `process::exit` runs no destructors.
pub(crate) struct LiveKeyWatcher {
    sources: LiveSources,
}

impl LiveKeyWatcher {
    pub(crate) fn spawn(orchestrator: Arc<Mutex<Orchestrator>>) -> Self {
        let sources = LiveSources::default();
        tokio::spawn(watch(orchestrator, sources.clone()));
        Self { sources }
    }

    /// End the running source commands before this image does: each leads its
    /// own process group and would outlive it, with nobody left to keep its
    /// time limit.
    pub(crate) fn stop_commands(&self) {
        self.sources.stop();
    }

    /// Undo [`Self::stop_commands`] when a replacement did not happen.
    #[cfg(all(unix, not(target_os = "macos")))]
    pub(crate) fn resume_commands(&self) {
        self.sources.resume();
    }
}

impl Drop for LiveKeyWatcher {
    fn drop(&mut self) {
        self.stop_commands();
    }
}

/// Keep the live keys current until the process exits.
async fn watch(orchestrator: Arc<Mutex<Orchestrator>>, sources: LiveSources) {
    let mut reader = LiveReader::new(move |read: &_| sources.read(read));
    let mut tick = live_tick();
    let (pictures_tx, mut pictures_rx) = mpsc::unbounded_channel();
    // At most one picture-version read at a time: one stuck on an
    // unavailable share holds back only the next one, never the watcher.
    let mut reading_pictures = false;
    loop {
        tokio::select! {
            _ = tick.tick() => {
                let (reads, in_flight, pictures) = {
                    let mut orchestrator = orchestrator.lock().await;
                    let now = Instant::now();
                    orchestrator.expire_live_keys(now);
                    let pictures = (!reading_pictures).then(|| orchestrator.key_picture_paths());
                    let reads = orchestrator.live_key_reads(now);
                    (reads, orchestrator.live_reads_in_flight(), pictures)
                };
                // A key removed or given another source since its read was
                // started: that read's command must not still run.
                reader.keep_only(&in_flight);
                reader.start(reads);
                if let Some(paths) = pictures {
                    reading_pictures = true;
                    read_picture_revisions(paths, pictures_tx.clone());
                }
            }
            Some(done) = reader.next() => {
                orchestrator.lock().await.set_live_value(done);
            }
            Some(revisions) = pictures_rx.recv() => {
                reading_pictures = false;
                if let Some(revisions) = revisions {
                    orchestrator.lock().await.set_picture_revisions(revisions);
                }
            }
        }
    }
}

/// Read the versions of the key pictures at `paths` off the async threads,
/// without holding the orchestrator, and hand them back over `done`; `None`
/// when the read panicked, which leaves the versions as they were.
fn read_picture_revisions(
    paths: BTreeSet<PathBuf>,
    done: mpsc::UnboundedSender<Option<PictureRevisions>>,
) {
    tokio::spawn(async move {
        let revisions = tokio::task::spawn_blocking(move || PictureRevisions::read(paths))
            .await
            .ok();
        if done.send(revisions).is_err() {
            debug!("live-key watcher gone — picture versions dropped");
        }
    });
}

/// The watcher's schedule: every [`TICK`], the first one a full period after
/// the agent starts — the orchestrator publishes its first key faces itself,
/// so nothing is due at once — and a late tick delays the next rather than
/// bursting to catch up.
fn live_tick() -> Interval {
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + TICK, TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    tick
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Set for the agent [`agent_exit_ends_live_commands`] starts: the file
    /// its live command writes its pid to.
    #[cfg(unix)]
    const EXITING_AGENT: &str = "OPENLOGI_TEST_EXITING_AGENT";

    /// A command still running when the agent leaves ends with it. The exit
    /// ends the process, so the test starts itself again as the agent that
    /// leaves.
    #[cfg(unix)]
    #[test]
    fn agent_exit_ends_live_commands() {
        use std::process::{Command, Stdio};

        if let Some(pid_file) = std::env::var_os(EXITING_AGENT) {
            leave_while_a_command_runs(&PathBuf::from(pid_file));
        }
        let dir = tempfile::tempdir().expect("a directory for the pid");
        let pid_file = dir.path().join("pid");
        let left = Command::new(std::env::current_exe().expect("this test binary"))
            .args(["--exact", "live_keys::tests::agent_exit_ends_live_commands"])
            .env(EXITING_AGENT, &pid_file)
            .stdout(Stdio::null())
            .status()
            .expect("the agent starts");
        assert!(left.success(), "{left}");

        let pid = std::fs::read_to_string(&pid_file).expect("the command ran");
        let alive = || {
            Command::new("kill")
                .args(["-0", pid.trim()])
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        };
        let survived = alive();
        if survived {
            let _ = Command::new("kill").args(["-9", pid.trim()]).status();
        }
        assert!(!survived, "the command outlived the agent");
    }

    /// Be an agent whose live key's command runs, and leave the way a quit
    /// does.
    #[cfg(unix)]
    fn leave_while_a_command_runs(pid_file: &std::path::Path) -> ! {
        use openlogi_agent_core::live_keys::{LiveKeys, LiveRead};
        use openlogi_agent_core::observable::ObservableState;
        use openlogi_core::binding::{ButtonId, GridKey, GridSlot, KeypadPage};
        use openlogi_core::config::{Config, LiveKey, LiveSource};

        use crate::startup::InputServices;
        use crate::virtual_keyboard::VirtualKeyboard;

        let runtime = tokio::runtime::Runtime::new().expect("a runtime");
        let _entered = runtime.enter();
        let orchestrator = Orchestrator::new(
            Config::default(),
            Arc::new(ObservableState::new("test".into())),
        );
        let mut inputs = InputServices::start(&orchestrator.shared()).expect("the input workers");
        let watcher = LiveKeyWatcher::spawn(Arc::new(Mutex::new(orchestrator)));

        let key = LiveKey::new(LiveSource::Command(format!(
            "echo $$ > '{}'; sleep 30; true",
            pid_file.display()
        )));
        let id = (
            "pad".to_owned(),
            ButtonId::Grid(GridSlot {
                page: KeypadPage::FIRST,
                key: GridKey::Middle,
            }),
        );
        let (id, source, ticket) = LiveKeys::default()
            .due([(id, &key)], Instant::now())
            .pop()
            .expect("a new key is due");
        let sources = watcher.sources.clone();
        std::thread::spawn(move || {
            sources.read(&LiveRead {
                id,
                ticket,
                source,
                battery: None,
            })
        });
        let begun = Instant::now();
        while std::fs::read_to_string(pid_file).map_or(true, |pid| !pid.ends_with('\n')) {
            assert!(begun.elapsed() < Duration::from_secs(4), "no command ran");
            std::thread::sleep(Duration::from_millis(10));
        }
        crate::shutdown::release_hook_and_exit(
            None,
            &mut inputs,
            &watcher,
            VirtualKeyboard::default(),
            "test",
            None,
        )
    }

    /// With the clock paused, Tokio jumps straight to the next deadline: the
    /// first tick must land a full period after the watcher starts, not at
    /// once. Each wait is bounded, so a schedule that stops ticking fails
    /// here instead of hanging the test run.
    #[tokio::test(start_paused = true)]
    async fn live_watcher_waits_one_period() {
        let start = tokio::time::Instant::now();
        let mut tick = live_tick();
        tokio::time::timeout(TICK * 2, tick.tick())
            .await
            .expect("the first live tick never came");
        assert_eq!(start.elapsed(), TICK, "the first tick comes one period in");
        tokio::time::timeout(TICK * 2, tick.tick())
            .await
            .expect("the second live tick never came");
        assert_eq!(start.elapsed(), TICK * 2);
    }
}
