//! Read the live keypad keys' sources and hand the values to the
//! orchestrator, which draws them. Only the keys of the page in view are read,
//! each when its own interval has passed, when its page comes into view, and
//! when its action has ended ([`read_after`]). Reads run concurrently off the
//! async threads, because a source may be a command, and each value is drawn
//! as soon as it is read: a slow command delays no other key, and an active
//! key's time runs out on schedule whatever is being read. Once a second the
//! watcher also takes in what nothing tells it of: changed settings and
//! devices, and the key pictures' file versions ([`PictureWatch`]), so a key
//! whose picture was replaced on disk is redrawn.

use std::sync::Arc;
use std::time::{Duration, Instant};

use openlogi_agent_core::live_keys::{LiveAction, LiveRead, LiveReader, LiveSources, LiveValue};
use openlogi_agent_core::orchestrator::Orchestrator;
use openlogi_agent_core::runtime::ActionEnd;
use openlogi_core::config::PictureWatch;
use tokio::sync::Mutex;
use tokio::time::{Interval, MissedTickBehavior};

/// How often the watcher looks for changes nothing tells it of.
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
        let reader = sources.clone();
        tokio::spawn(watch(orchestrator, move |read: &_| reader.read(read)));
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

/// Read `action`'s key again once what it did can be seen, which `end` says.
pub(crate) fn read_after(
    orchestrator: &Arc<Mutex<Orchestrator>>,
    action: LiveAction,
    end: ActionEnd,
) {
    let orchestrator = Arc::clone(orchestrator);
    tokio::spawn(async move {
        end.seen().await;
        orchestrator
            .lock()
            .await
            .read_live_key_again(&action.key, now());
    });
}

/// Keep the live keys current until the process exits.
async fn watch<R>(orchestrator: Arc<Mutex<Orchestrator>>, read: R)
where
    R: Fn(&LiveRead) -> LiveValue + Send + Sync + 'static,
{
    let mut reader = LiveReader::new(read);
    let mut tick = live_tick();
    let mut pictures = PictureWatch::default();
    let changed = orchestrator.lock().await.live_keys_changed();
    let mut next_change = None;
    loop {
        tokio::select! {
            _ = tick.tick() => {
                let mut orchestrator = orchestrator.lock().await;
                let paths = orchestrator.key_picture_paths();
                orchestrator.set_picture_revisions(&pictures.poll(&paths));
            }
            () = changed.notified() => {}
            () = sleep_until(next_change) => {}
            Some(done) = reader.next() => {
                orchestrator.lock().await.set_live_value(done, now());
            }
        }
        next_change = start_due_reads(&orchestrator, &mut reader).await;
    }
}

/// End an activation whose time is up, start the reads that are due, and
/// answer when either is next needed.
async fn start_due_reads<R>(
    orchestrator: &Mutex<Orchestrator>,
    reader: &mut LiveReader<R>,
) -> Option<Instant>
where
    R: Fn(&LiveRead) -> LiveValue + Send + Sync + 'static,
{
    let mut orchestrator = orchestrator.lock().await;
    let now = now();
    orchestrator.expire_live_keys(now);
    let reads = orchestrator.live_key_reads(now);
    // A key removed, given another source, or on a page turned away since its
    // read was started: a command still waiting for its turn must not run.
    reader.keep_only(&orchestrator.live_reads_in_view());
    reader.start(reads);
    orchestrator.next_live_change()
}

/// Tokio's clock, which the watcher also sleeps by.
fn now() -> Instant {
    tokio::time::Instant::now().into_std()
}

/// Sleep until `instant`, or for good without one.
async fn sleep_until(instant: Option<Instant>) {
    match instant {
        Some(instant) => tokio::time::sleep_until(instant.into()).await,
        None => std::future::pending().await,
    }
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
    #[cfg(unix)]
    use std::path::PathBuf;

    use openlogi_agent_core::runtime::PageTurn;
    use openlogi_agent_core::watchers::inventory::{InventoryRefreshKind, InventorySnapshot};
    use openlogi_core::binding::{Action, ButtonId, GridKey, GridSlot, KeypadPage};
    use openlogi_core::config::ConfigKey;
    use openlogi_core::device::{
        Capabilities, DeviceInventory, DeviceKind, DeviceModelInfo, DeviceTransports, PairedDevice,
        ReceiverInfo,
    };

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
        use openlogi_agent_core::live_keys::{ConfiguredKey, LiveKeys};
        use openlogi_agent_core::observable::ObservableState;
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
            ConfigKey::legacy_model("pad"),
            ButtonId::Grid(GridSlot {
                page: KeypadPage::FIRST,
                key: GridKey::Middle,
            }),
        );
        let configured = ConfiguredKey {
            id,
            key,
            in_view: true,
        };
        let (id, source, ticket) = LiveKeys::default()
            .due(&[configured], Instant::now())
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

    /// The reads a watcher made, each as the page of its key and the
    /// milliseconds since the start.
    type Reads = Arc<std::sync::Mutex<Vec<(u8, u128)>>>;

    /// An agent with an online two-page keypad that has a live key read every
    /// second on each page, its running watcher, and what that reads.
    fn watched_keypad() -> (Arc<Mutex<Orchestrator>>, Reads) {
        use openlogi_agent_core::observable::ObservableState;
        use openlogi_core::config::{Config, LiveKey, LiveSource};

        let mut config = Config::default();
        config.edit_device(&keypad(), |device| {
            device.set_keypad_pages(page(2));
            for number in [1, 2] {
                let mut key = LiveKey::new(LiveSource::Command("state".into()));
                key.refresh_secs = 1;
                device.live_keys.insert(middle(number), key);
            }
        });
        let mut orchestrator =
            Orchestrator::new(config, Arc::new(ObservableState::new("test".into())));
        orchestrator.refresh_inventory(keypad_online(), InventoryRefreshKind::Observed);
        let orchestrator = Arc::new(Mutex::new(orchestrator));
        let reads = Reads::default();
        let start = tokio::time::Instant::now();
        let log = Arc::clone(&reads);
        tokio::spawn(watch(Arc::clone(&orchestrator), move |read: &LiveRead| {
            let page = read.id.1.grid_slot().expect("a grid key").page.number();
            log.lock()
                .unwrap()
                .push((page, start.elapsed().as_millis()));
            LiveValue::unavailable()
        }));
        (orchestrator, reads)
    }

    fn keypad() -> ConfigKey {
        ConfigKey::legacy_model("unit:01020304")
    }

    /// One MX Creative Keypad, on its cable.
    fn keypad_online() -> InventorySnapshot {
        InventorySnapshot {
            inventories: vec![DeviceInventory {
                receiver: ReceiverInfo {
                    name: "MX Creative Keypad".into(),
                    vendor_id: 0x046d,
                    product_id: 0xc354,
                    unique_id: None,
                },
                paired: vec![PairedDevice {
                    slot: openlogi_device::DIRECT_DEVICE_INDEX,
                    codename: None,
                    wpid: None,
                    kind: DeviceKind::Numpad,
                    online: true,
                    battery: None,
                    model_info: Some(DeviceModelInfo {
                        entity_count: 1,
                        serial_number: None,
                        unit_id: [1, 2, 3, 4].into(),
                        transports: DeviceTransports::default(),
                        model_ids: [0xc354, 0, 0],
                        extended_model_id: 0,
                    }),
                    capabilities: Some(Capabilities::presumed_from_kind(DeviceKind::Numpad)),
                    settings_revision: 0,
                    hidpp10: false,
                }],
            }],
            standalone: Vec::new(),
            hid_open_failures: false,
        }
    }

    fn page(number: u8) -> KeypadPage {
        KeypadPage::new(number).expect("a page number")
    }

    fn middle(number: u8) -> ButtonId {
        ButtonId::Grid(GridSlot {
            page: page(number),
            key: GridKey::Middle,
        })
    }

    /// Let the watcher run until `ms` after its start. The clock is paused, so
    /// this takes no time.
    async fn run_until(start: tokio::time::Instant, ms: u64) {
        tokio::time::sleep_until(start + Duration::from_millis(ms)).await;
    }

    /// Once the key's action has ended, the key is read at once, and then
    /// every second again from there — not at the watcher's next look.
    #[tokio::test(start_paused = true)]
    async fn an_ended_action_is_shown_at_once_and_the_interval_kept() {
        let start = tokio::time::Instant::now();
        let (orchestrator, reads) = watched_keypad();
        let (running, ended) = tokio::sync::oneshot::channel();
        let action = LiveAction {
            key: (keypad(), middle(1)),
            action: Action::None,
        };
        read_after(&orchestrator, action, ActionEnd::Script(ended));
        run_until(start, 2_400).await;
        drop(running);
        run_until(start, 4_500).await;
        assert_eq!(
            *reads.lock().unwrap(),
            [(1, 1_000), (1, 2_000), (1, 2_400), (1, 3_400), (1, 4_400)]
        );
    }

    /// Only the page in view is read, and a key whose page is turned to is
    /// read at once.
    #[tokio::test(start_paused = true)]
    async fn a_page_is_read_when_it_is_turned_to_and_not_out_of_view() {
        let start = tokio::time::Instant::now();
        let (orchestrator, reads) = watched_keypad();
        run_until(start, 2_400).await;
        tokio::time::timeout(TICK, orchestrator.lock())
            .await
            .expect("the watcher never let go of the orchestrator")
            .turn_keypad_page(Some(&keypad()), PageTurn::Next);
        run_until(start, 4_500).await;
        assert_eq!(
            *reads.lock().unwrap(),
            [(1, 1_000), (1, 2_000), (2, 2_400), (2, 3_400), (2, 4_400)]
        );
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
