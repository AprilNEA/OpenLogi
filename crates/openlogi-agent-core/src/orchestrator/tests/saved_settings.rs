//! Device settings the agent changes and saves itself: the device, the saved
//! file and the reloaded orchestrator agree, a file another writer changed
//! is not overwritten, and an offline device's settings are only saved.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use openlogi_core::config::{
    ConfigError, DisableKey, SMARTSHIFT_AUTO_DISENGAGE_DEFAULT, SmartShift, WheelMode,
};
use openlogi_core::hid::{
    DisableKeysMask, SmartShiftAutoDisengage, SmartShiftMode, SmartShiftStatus, TunableTorque,
};
use openlogi_hid::{HidppOperation, WriteError};
use openlogi_ipc::ConfigReloadError;
use tokio::sync::Mutex;

use super::*;
use crate::orchestrator::{ConfigReload, DeviceSettings, RoutedDevice, SettingError, ToggleSave};
use crate::receiver_access::ExclusiveAccessReason;
use crate::test_support::{
    UNIT, WHEEL_TORQUE, publish_dpi_mouse, publish_smartshift_wheel, reporting_unit,
};
use openlogi_core::config::DeviceEditError;

const KEY: &str = "unit:12345678";

/// A reload that loads the file into the orchestrator, as the agent's does,
/// and counts itself.
#[derive(Clone)]
struct Reload {
    orchestrator: Arc<Mutex<Orchestrator>>,
    path: PathBuf,
    count: Arc<AtomicUsize>,
    /// How many of those reloads left the presses in flight be.
    narrow: Arc<AtomicUsize>,
    /// Holds a device reload, which a toggle's save makes while it still
    /// holds the device's save lock.
    gate: Arc<Gate>,
}

/// A point a test stops a save at, to make a choice meet it there.
#[derive(Default)]
struct Gate {
    closed: std::sync::atomic::AtomicBool,
    entered: tokio::sync::Notify,
    open: tokio::sync::Notify,
}

impl ConfigReload for Reload {
    async fn reload_config_file(&self) -> Result<(), ConfigReloadError> {
        let config = Config::load_from_path(&self.path).map_err(|error| ConfigReloadError {
            message: error.to_string(),
        })?;
        self.orchestrator.lock().await.reload_config(config);
        self.count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn reload_device_config_file(&self) -> Result<(), ConfigReloadError> {
        if self.gate.closed.load(Ordering::SeqCst) {
            self.gate.entered.notify_one();
            self.gate.open.notified().await;
        }
        self.narrow.fetch_add(1, Ordering::SeqCst);
        self.reload_config_file().await
    }
}

struct Agent {
    orchestrator: Arc<Mutex<Orchestrator>>,
    settings: DeviceSettings<Reload>,
    reloads: Arc<AtomicUsize>,
    narrow: Arc<AtomicUsize>,
    gate: Arc<Gate>,
    route: DeviceRoute,
    /// The mouse, as a menu lists it.
    device: RoutedDevice,
}

impl Agent {
    /// An agent that knows one mouse with a physical identity, saving to
    /// `path`. Another mouse's settings are in the file already, and an
    /// offline mouse is known by the route it was last seen on.
    fn new(path: &Path, online: bool) -> Self {
        let mouse = AgentDevice {
            unit_id: UNIT,
            ..dev(KEY, 1, online)
        };
        let route = mouse.route.clone().unwrap();
        let mut config = Config::default();
        config.set_dpi("unit:87654321", Dpi::new(2600));
        config
            .devices
            .entry(KEY.to_string())
            .or_default()
            .links
            .insert(stable_id(&mouse).route_key(), LinkConfig::default());
        config.save_to_path(path).unwrap();
        let mut orchestrator = orchestrator(Config::load_from_path(path).unwrap());
        orchestrator.devices = vec![mouse];
        orchestrator.rebuild();
        let shared = orchestrator.shared();
        let orchestrator = Arc::new(Mutex::new(orchestrator));
        let reloads = Arc::new(AtomicUsize::new(0));
        let narrow = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Gate::default());
        let reload = Reload {
            gate: Arc::clone(&gate),
            orchestrator: Arc::clone(&orchestrator),
            path: path.to_path_buf(),
            count: Arc::clone(&reloads),
            narrow: Arc::clone(&narrow),
        };
        let settings =
            DeviceSettings::new(Arc::clone(&orchestrator), shared, reload).saving_to(path.into());
        Self {
            orchestrator,
            settings,
            reloads,
            narrow,
            gate,
            device: RoutedDevice {
                route: route.clone(),
                unit: UNIT,
            },
            route,
        }
    }

    async fn shared(&self) -> crate::orchestrator::SharedHandles {
        self.orchestrator.lock().await.shared()
    }

    async fn device_dpi(&self) -> Dpi {
        self.shared()
            .await
            .device(&self.route)
            .run(HidppOperation::ReadDpiCapabilities, |channel| async move {
                openlogi_hid::get_dpi_info_on(&channel).await
            })
            .await
            .unwrap()
            .current
    }
}

#[tokio::test]
async fn an_online_dpi_is_written_saved_and_reloaded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let agent = Agent::new(&path, true);
    publish_dpi_mouse(
        &agent.shared().await.channel_registry,
        agent.route.clone(),
        || true,
    )
    .await;

    agent
        .settings
        .set_dpi(&agent.device, Dpi::new(1600))
        .await
        .unwrap();

    assert_eq!(agent.device_dpi().await, Dpi::new(1600));
    let saved = Config::load_from_path(&path).unwrap();
    assert_eq!(saved.dpi(KEY), Some(Dpi::new(1600)));
    assert_eq!(saved.dpi("unit:87654321"), Some(Dpi::new(2600)));
    assert_eq!(agent.reloads.load(Ordering::SeqCst), 1);
    assert_eq!(
        agent.orchestrator.lock().await.config.dpi(KEY),
        Some(Dpi::new(1600))
    );
}

/// A DPI the mouse refuses is not saved, so the agent does not re-send it
/// at every reconnect.
#[tokio::test]
async fn a_refused_dpi_is_not_saved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let agent = Agent::new(&path, true);
    publish_dpi_mouse(
        &agent.shared().await.channel_registry,
        agent.route.clone(),
        || false,
    )
    .await;
    let before = std::fs::read_to_string(&path).unwrap();

    let error = agent
        .settings
        .set_dpi(&agent.device, Dpi::new(1600))
        .await
        .unwrap_err();

    assert!(matches!(error, SettingError::Write(_)), "{error:?}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    assert_eq!(agent.reloads.load(Ordering::SeqCst), 0);
}

/// Another writer saves while the mouse takes the DPI: the save is refused
/// and keeps the other writer's file, and nothing is reloaded.
#[tokio::test]
async fn a_file_changed_after_it_was_read_is_not_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let agent = Agent::new(&path, true);
    let external = "schema_version = 11\nselected_device = \"external\"\n";
    let writer = path.clone();
    publish_dpi_mouse(
        &agent.shared().await.channel_registry,
        agent.route.clone(),
        move || {
            std::fs::write(&writer, external).unwrap();
            true
        },
    )
    .await;

    let error = agent
        .settings
        .set_dpi(&agent.device, Dpi::new(1600))
        .await
        .unwrap_err();

    assert!(
        matches!(error, SettingError::NotSaved(ConfigError::Conflict { .. })),
        "{error:?}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), external);
    assert_eq!(agent.reloads.load(Ordering::SeqCst), 0);
    assert_eq!(agent.device_dpi().await, Dpi::new(1600));
}

/// Await `what`, ending the test with its name rather than hanging when it
/// does not finish: a stuck lock, reload or device turn would otherwise stall
/// the whole suite.
async fn within<T>(what: &str, future: impl std::future::Future<Output = T>) -> T {
    // A dynamic message, which `expect` would format on every success.
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .unwrap_or_else(|_| panic!("{what} did not finish within 10 s"))
}

/// A wheel as a mouse reports it.
fn wheel(mode: SmartShiftMode, threshold: u8, torque: Option<u8>) -> SmartShiftStatus {
    SmartShiftStatus {
        mode,
        auto_disengage: SmartShiftAutoDisengage::try_from(threshold).unwrap(),
        tunable_torque: torque.map(|torque| TunableTorque::try_new(torque).unwrap()),
    }
}

/// The mouse a toggle is dispatched to, as the agent knows it.
fn toggle_target(agent: &Agent) -> crate::ToggleTarget {
    crate::ToggleTarget {
        key: KEY.to_string(),
        route: agent.route.clone(),
        unit: UNIT,
    }
}

/// The wheel saved for the mouse.
fn saved_wheel(path: &Path) -> SmartShift {
    Config::load_from_path(path)
        .unwrap()
        .smartshift(KEY)
        .unwrap()
}

type Requests = tokio::sync::mpsc::UnboundedReceiver<crate::runtime::ActionRequest>;
type Toggled = (crate::ToggleTarget, SmartShiftStatus, u64);

/// Press the ToggleSmartShift action as the capture runtimes dispatch it.
async fn press_toggle(
    agent: &Agent,
    tx: &tokio::sync::mpsc::UnboundedSender<crate::runtime::ActionRequest>,
) {
    let shared = agent.shared().await;
    crate::runtime::dispatch_for_test(
        shared.device_access(),
        Arc::clone(&shared.dpi_cycle),
        tx.clone(),
        &openlogi_core::binding::Action::ToggleSmartShift,
        Some(KEY),
    );
}

/// Take the request a settled toggle sends the agent, as `Armed` does.
async fn next_toggled(requests: &mut Requests) -> Toggled {
    match requests.recv().await {
        Some(crate::runtime::ActionRequest::SmartShiftToggled {
            target,
            status,
            stamp,
        }) => (target, status, stamp),
        other => panic!("the toggle sent no SmartShiftToggled request: {other:?}"),
    }
}

/// Press the action and take its request.
async fn toggled_by_action(
    agent: &Agent,
    requests: &mut Requests,
    tx: &tokio::sync::mpsc::UnboundedSender<crate::runtime::ActionRequest>,
) -> Toggled {
    press_toggle(agent, tx).await;
    next_toggled(requests).await
}

/// The whole chain, in both directions: the action toggles the wheel, the
/// request it sends saves the mode it set, and the reload that follows puts
/// the orchestrator's view where a reconnect reapply reads it (#2738). The
/// saved threshold and torque are the wheel's, since none was saved, and the
/// save reads nothing from the wheel.
#[tokio::test]
async fn a_toggle_action_saves_the_mode_it_set() {
    within("the toggle action and its save", async {
        for (wheel_mode, toggled) in [(1, SmartShiftMode::Ratchet), (2, SmartShiftMode::Free)] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
            let agent = Agent::new(&path, true);
            let device = publish_smartshift_wheel(
                &agent.shared().await.channel_registry,
                agent.route.clone(),
                wheel_mode,
            )
            .await;
            let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();

            let (target, status, stamp) = toggled_by_action(&agent, &mut requests, &tx).await;
            assert_eq!(status.mode, toggled);
            assert_eq!((target.key.as_str(), target.unit), (KEY, UNIT));
            let saved = agent
                .settings
                .save_toggled_smartshift(&target, status, stamp)
                .await
                .unwrap();

            assert_eq!(saved, ToggleSave::Saved);
            let wheel = saved_wheel(&path);
            assert_eq!(wheel.mode, WheelMode::from(toggled));
            assert_eq!(u8::from(wheel.auto_disengage), 20);
            assert_eq!(
                wheel.tunable_torque.map(TunableTorque::into_inner),
                Some(WHEEL_TORQUE)
            );
            assert_eq!(*device.lock().unwrap(), toggled_wire(toggled));
            assert_eq!(
                agent
                    .orchestrator
                    .lock()
                    .await
                    .config
                    .smartshift(KEY)
                    .map(|w| w.mode),
                Some(WheelMode::from(toggled))
            );
            assert_eq!(agent.reloads.load(Ordering::SeqCst), 1);
            assert_eq!(agent.narrow.load(Ordering::SeqCst), 1);
        }
    })
    .await;
}

/// The wheel's own encoding of a mode in the scripted device.
fn toggled_wire(mode: SmartShiftMode) -> u8 {
    match mode {
        SmartShiftMode::Free => 1,
        SmartShiftMode::Ratchet => 2,
    }
}

/// Rapid presses settle in the order they were made, and saving each as the
/// loop does leaves the last one.
#[tokio::test]
async fn rapid_toggles_save_in_order_and_the_last_stays() {
    within("five rapid toggles and their saves", async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
        let agent = Agent::new(&path, true);
        let device = publish_smartshift_wheel(
            &agent.shared().await.channel_registry,
            agent.route.clone(),
            1,
        )
        .await;
        let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
        for _ in 0..5 {
            press_toggle(&agent, &tx).await;
        }

        let mut modes = Vec::new();
        for _ in 0..5 {
            let (target, status, stamp) = next_toggled(&mut requests).await;
            modes.push(status.mode);
            agent
                .settings
                .save_toggled_smartshift(&target, status, stamp)
                .await
                .unwrap();
        }

        assert_eq!(
            modes,
            [
                SmartShiftMode::Ratchet,
                SmartShiftMode::Free,
                SmartShiftMode::Ratchet,
                SmartShiftMode::Free,
                SmartShiftMode::Ratchet,
            ]
        );
        assert_eq!(*device.lock().unwrap(), 2);
        assert_eq!(saved_wheel(&path).mode, WheelMode::Ratchet);
    })
    .await;
}

/// A toggle's save waits behind the loop, so a mode chosen meanwhile — from
/// the menu, the settings app or the CLI — is saved first. The toggle that
/// settled before it must not put its older mode over the choice, or the next
/// reconnect restores the older mode. A toggle after the choice is newer and
/// saves.
#[tokio::test]
async fn delayed_toggle_after_manual_save() {
    within("a delayed toggle and a manual choice", async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
        let agent = Agent::new(&path, true);
        let device = publish_smartshift_wheel(
            &agent.shared().await.channel_registry,
            agent.route.clone(),
            1,
        )
        .await;
        let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
        // The wheel was free; the toggle makes it ratchet, and its request
        // waits in the loop's queue.
        let (target, status, stamp) = toggled_by_action(&agent, &mut requests, &tx).await;
        assert_eq!(status.mode, SmartShiftMode::Ratchet);

        // Meanwhile the user picks free spin again.
        agent
            .settings
            .set_smartshift(
                &agent.device,
                wheel(SmartShiftMode::Free, 20, Some(WHEEL_TORQUE)),
            )
            .await
            .unwrap();
        let reloads = agent.reloads.load(Ordering::SeqCst);
        let late = agent
            .settings
            .save_toggled_smartshift(&target, status, stamp)
            .await
            .unwrap();

        assert_eq!(late, ToggleSave::Superseded);
        assert_eq!(saved_wheel(&path).mode, WheelMode::Free);
        assert_eq!(*device.lock().unwrap(), 1, "the choice is on the wheel");
        assert_eq!(agent.reloads.load(Ordering::SeqCst), reloads, "no reload");
        assert_eq!(agent.narrow.load(Ordering::SeqCst), 0);

        // A press after the choice is the newer change.
        let (target, status, stamp) = toggled_by_action(&agent, &mut requests, &tx).await;
        let next = agent
            .settings
            .save_toggled_smartshift(&target, status, stamp)
            .await
            .unwrap();
        assert_eq!(next, ToggleSave::Saved);
        assert_eq!(saved_wheel(&path).mode, WheelMode::Ratchet);
    })
    .await;
}

/// A choice made while a toggle's save is under way waits for the save, and
/// then wins: the wheel and the file end on the choice. The save is stopped
/// after it wrote the file, holding the device's save lock; a choice that did
/// not wait for it would write the wheel and read the file under it.
#[tokio::test]
async fn a_choice_waits_for_the_save_of_a_toggle_under_way() {
    within("a toggle's save and a choice made during it", async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
        let agent = Agent::new(&path, true);
        let device = publish_smartshift_wheel(
            &agent.shared().await.channel_registry,
            agent.route.clone(),
            1,
        )
        .await;
        let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let (target, status, stamp) = toggled_by_action(&agent, &mut requests, &tx).await;
        assert_eq!(status.mode, SmartShiftMode::Ratchet);

        agent.gate.closed.store(true, Ordering::SeqCst);
        let mut toggle = Box::pin(
            agent
                .settings
                .save_toggled_smartshift(&target, status, stamp),
        );
        tokio::select! {
            saved = &mut toggle => panic!("the save finished at the gate: {saved:?}"),
            () = agent.gate.entered.notified() => {}
        }
        let mut choice = Box::pin(agent.settings.set_smartshift(
            &agent.device,
            wheel(SmartShiftMode::Free, 20, Some(WHEEL_TORQUE)),
        ));
        let early = tokio::time::timeout(Duration::from_millis(200), &mut choice).await;
        assert!(early.is_err(), "the choice did not wait for the save");
        assert_eq!(*device.lock().unwrap(), 2, "the choice reached the wheel");

        agent.gate.closed.store(false, Ordering::SeqCst);
        agent.gate.open.notify_one();
        assert_eq!(toggle.await.unwrap(), ToggleSave::Saved);
        choice.await.unwrap();
        assert_eq!(saved_wheel(&path).mode, WheelMode::Free);
        assert_eq!(*device.lock().unwrap(), 1);
    })
    .await;
}

/// The settings app saves the file before it writes the wheel. A toggle
/// written before that save must not put its mode over it, even when it is
/// saved before the app's write reaches the agent.
#[tokio::test]
async fn a_toggle_does_not_overwrite_a_settings_app_save() {
    within("a toggle and a settings app save of the wheel", async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
        let agent = Agent::new(&path, true);
        publish_smartshift_wheel(
            &agent.shared().await.channel_registry,
            agent.route.clone(),
            1,
        )
        .await;
        let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let (target, status, stamp) = toggled_by_action(&agent, &mut requests, &tx).await;

        // The app saves free spin, and asks the agent to reload it.
        let mut saved = Config::load_from_path(&path).unwrap();
        saved.set_smartshift(
            KEY,
            SmartShift {
                mode: WheelMode::Free,
                auto_disengage: SmartShiftAutoDisengage::try_from(20).unwrap(),
                tunable_torque: None,
            },
        );
        saved.save_to_path(&path).unwrap();
        let (config, file) = openlogi_core::config::ConfigFile::load_from_path(&path).unwrap();
        let saved_config = openlogi_ipc::SavedConfig {
            revision: file.revision(),
            chosen: Vec::new(),
        };
        agent
            .orchestrator
            .lock()
            .await
            .reload_saved_config(config, file.revision(), &saved_config);

        // Its write has not reached the agent when the toggle is saved.
        let late = agent
            .settings
            .save_toggled_smartshift(&target, status, stamp)
            .await
            .unwrap();
        assert_eq!(late, ToggleSave::Superseded);
        assert_eq!(saved_wheel(&path).mode, WheelMode::Free);
    })
    .await;
}

/// The settings app saves `mode` for the mouse and the agent reloads it as
/// the app's save when `confirmed`, as another revision's file when not.
async fn app_saves_wheel(agent: &Agent, path: &Path, mode: WheelMode, confirmed: bool) {
    let mut saved = Config::load_from_path(path).unwrap();
    saved.set_smartshift(
        KEY,
        SmartShift {
            mode,
            auto_disengage: SmartShiftAutoDisengage::try_from(20).unwrap(),
            tunable_torque: None,
        },
    );
    saved.save_to_path(path).unwrap();
    let (config, file) = openlogi_core::config::ConfigFile::load_from_path(path).unwrap();
    let revision = if confirmed {
        file.revision()
    } else {
        openlogi_core::config::ConfigRevision::default()
    };
    let saved_config = openlogi_ipc::SavedConfig {
        revision,
        chosen: Vec::new(),
    };
    agent
        .orchestrator
        .lock()
        .await
        .reload_saved_config(config, file.revision(), &saved_config);
}

/// The wheel the settings app saves equals the one the agent holds, while a
/// toggle that set the wheel the other way is still to be saved. The app's
/// choice is no less a choice for equalling the stored wheel: the toggle must
/// not save over it. A reload of a file that is not the app's save is never one.
#[tokio::test]
async fn an_unchanged_wheel_in_a_settings_app_save_still_beats_a_pending_toggle() {
    within(
        "a toggle pending while the app saves the stored wheel",
        async {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
            let agent = Agent::new(&path, true);
            publish_smartshift_wheel(
                &agent.shared().await.channel_registry,
                agent.route.clone(),
                1,
            )
            .await;
            let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
            // The agent holds free spin.
            app_saves_wheel(&agent, &path, WheelMode::Free, true).await;

            let (target, status, stamp) = toggled_by_action(&agent, &mut requests, &tx).await;
            assert_eq!(status.mode, SmartShiftMode::Ratchet);
            app_saves_wheel(&agent, &path, WheelMode::Free, true).await;
            let late = agent
                .settings
                .save_toggled_smartshift(&target, status, stamp)
                .await
                .unwrap();
            assert_eq!(late, ToggleSave::Superseded);
            assert_eq!(saved_wheel(&path).mode, WheelMode::Free);

            // A file that is not the app's save is no choice, whatever wheel it
            // carries: the toggle after it is saved.
            let (target, status, stamp) = toggled_by_action(&agent, &mut requests, &tx).await;
            app_saves_wheel(&agent, &path, WheelMode::Ratchet, false).await;
            let next = agent
                .settings
                .save_toggled_smartshift(&target, status, stamp)
                .await
                .unwrap();
            assert_eq!(next, ToggleSave::Saved);
        },
    )
    .await;
}

/// The choice stamps are published in the order they are taken, however the
/// tasks that take them interleave.
#[test]
fn choice_stamps_are_published_in_order() {
    let order = crate::SmartShiftOrder::default();
    let route = DeviceRoute::Bolt {
        receiver_uid: "AA00".to_string(),
        slot: 1,
    };
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let (order, route) = (order.clone(), route.clone());
            std::thread::spawn(move || {
                for _ in 0..2_000 {
                    order.chosen(&route);
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    let toggle = order.toggled(&route);
    assert!(
        !order.chosen_since(&route, toggle),
        "a choice made before the toggle reads as after it"
    );
    order.chosen(&route);
    assert!(order.chosen_since(&route, toggle));
}

/// The IPC write of the CLI waits for the save of a toggle under way, as a
/// choice of the settings does, and is stamped after it.
#[tokio::test]
async fn an_ipc_write_waits_for_the_save_of_a_toggle_under_way() {
    within("a toggle's save and an IPC write made during it", async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
        let agent = Agent::new(&path, true);
        let device = publish_smartshift_wheel(
            &agent.shared().await.channel_registry,
            agent.route.clone(),
            1,
        )
        .await;
        let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let (target, status, stamp) = toggled_by_action(&agent, &mut requests, &tx).await;

        agent.gate.closed.store(true, Ordering::SeqCst);
        let mut toggle = Box::pin(
            agent
                .settings
                .save_toggled_smartshift(&target, status, stamp),
        );
        tokio::select! {
            saved = &mut toggle => panic!("the save finished at the gate: {saved:?}"),
            () = agent.gate.entered.notified() => {}
        }
        let shared = agent.shared().await;
        let mut write = Box::pin(shared.set_smartshift(
            &agent.route,
            wheel(SmartShiftMode::Free, 20, Some(WHEEL_TORQUE)),
        ));
        let early = tokio::time::timeout(Duration::from_millis(200), &mut write).await;
        assert!(early.is_err(), "the IPC write did not wait for the save");
        assert_eq!(
            *device.lock().unwrap(),
            2,
            "the write reached the wheel early"
        );

        agent.gate.closed.store(false, Ordering::SeqCst);
        agent.gate.open.notify_one();
        assert_eq!(toggle.await.unwrap(), ToggleSave::Saved);
        write.await.unwrap();
        assert_eq!(*device.lock().unwrap(), 1);
    })
    .await;
}

/// The threshold and torque the user saved stay: a toggle changes the mode.
/// The wheel reports another threshold and torque than the saved ones, so a
/// save that took them from the status would show.
#[tokio::test]
async fn a_toggle_keeps_the_saved_threshold_and_torque() {
    within("the save of a toggle over a saved wheel", async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
        let agent = Agent::new(&path, true);
        let mut config = Config::load_from_path(&path).unwrap();
        let kept = SmartShift::from(wheel(SmartShiftMode::Free, 40, Some(70)));
        config.set_smartshift(KEY, kept);
        config.save_to_path(&path).unwrap();
        agent
            .orchestrator
            .lock()
            .await
            .reload_config(Config::load_from_path(&path).unwrap());
        let reported = wheel(SmartShiftMode::Ratchet, 20, Some(WHEEL_TORQUE));

        agent
            .settings
            .save_toggled_smartshift(&toggle_target(&agent), reported, 0)
            .await
            .unwrap();

        assert_eq!(
            saved_wheel(&path),
            SmartShift {
                mode: WheelMode::Ratchet,
                ..kept
            }
        );
    })
    .await;
}

/// With nothing saved, the first toggle saves the wheel as the toggle read
/// it, torque included, so the save takes none from the mouse itself.
#[tokio::test]
async fn first_toggle_saves_reported_torque() {
    within("the first save of a toggle", async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
        let agent = Agent::new(&path, true);
        let reported = wheel(SmartShiftMode::Ratchet, 20, Some(35));

        agent
            .settings
            .save_toggled_smartshift(&toggle_target(&agent), reported, 0)
            .await
            .unwrap();

        let saved = saved_wheel(&path);
        assert_eq!(saved.mode, WheelMode::Ratchet);
        assert_eq!(u8::from(saved.auto_disengage), 20);
        assert_eq!(saved.tunable_torque, reported.tunable_torque);
    })
    .await;
}

/// A mouse can report a threshold below the floor a config holds — an MX
/// Master 3 reports `4` (#2079). Its first toggle is saved with the default
/// threshold instead of being refused, and the file loads again.
#[tokio::test]
async fn first_toggle_below_config_floor() {
    within("the first save of a toggle below the config floor", async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
        let agent = Agent::new(&path, true);
        let reported = wheel(SmartShiftMode::Ratchet, 4, Some(35));

        let saved = agent
            .settings
            .save_toggled_smartshift(&toggle_target(&agent), reported, 0)
            .await
            .unwrap();

        assert_eq!(saved, ToggleSave::Saved);
        let wheel = saved_wheel(&path);
        assert_eq!(wheel.mode, WheelMode::Ratchet);
        assert_eq!(
            wheel.auto_disengage,
            SmartShiftAutoDisengage::Threshold(SMARTSHIFT_AUTO_DISENGAGE_DEFAULT)
        );
        assert_eq!(wheel.tunable_torque, reported.tunable_torque);
        assert_eq!(agent.reloads.load(Ordering::SeqCst), 1);
    })
    .await;
}

/// What a toggle wrote is saved for the device it was dispatched to. Another
/// device that took its place on the route before the save — by unit ID, or
/// by the config key the agent resolves — takes nothing.
#[tokio::test]
async fn a_toggle_is_not_saved_for_the_device_that_replaced_it() {
    within("the save of a toggle for a replaced device", async {
        for replace in [
            (|device: &mut AgentDevice| device.unit_id = [9, 9, 9, 9]) as fn(&mut AgentDevice),
            |device| device.config_key = "unit:99999999".to_string(),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
            let agent = Agent::new(&path, true);
            publish_smartshift_wheel(
                &agent.shared().await.channel_registry,
                agent.route.clone(),
                1,
            )
            .await;
            let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
            let (target, status, stamp) = toggled_by_action(&agent, &mut requests, &tx).await;
            replace(&mut agent.orchestrator.lock().await.devices[0]);
            let before = std::fs::read(&path).unwrap();

            let result = agent
                .settings
                .save_toggled_smartshift(&target, status, stamp)
                .await;

            assert!(matches!(result, Err(SettingError::UnknownDevice(_))));
            assert_eq!(std::fs::read(&path).unwrap(), before);
            assert_eq!(agent.reloads.load(Ordering::SeqCst), 0);
        }
    })
    .await;
}

/// A SmartShift override for the device's link replaces the device-wide wheel
/// at every reconnect, so no mode is saved under it. In the order production
/// runs them — the toggle takes effect first, then the save is refused — the
/// wheel stays toggled and the file and the reload are untouched.
#[tokio::test]
async fn a_link_override_takes_no_saved_wheel_mode_after_a_toggle() {
    within(
        "the refused save of a toggle under a link override",
        async {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
            let agent = Agent::new(&path, true);
            let device = publish_smartshift_wheel(
                &agent.shared().await.channel_registry,
                agent.route.clone(),
                1,
            )
            .await;
            let mut config = Config::load_from_path(&path).unwrap();
            let link = stable_id(&agent.orchestrator.lock().await.devices[0]).route_key();
            config
                .devices
                .get_mut(KEY)
                .unwrap()
                .links
                .get_mut(&link)
                .unwrap()
                .overrides
                .smartshift = Some(SmartShift::from(wheel(SmartShiftMode::Free, 20, None)));
            config.save_to_path(&path).unwrap();
            let before = std::fs::read(&path).unwrap();
            let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();

            let (target, status, stamp) = toggled_by_action(&agent, &mut requests, &tx).await;
            let result = agent
                .settings
                .save_toggled_smartshift(&target, status, stamp)
                .await;

            assert_eq!(*device.lock().unwrap(), 2);
            assert!(matches!(
                result,
                Err(SettingError::Refused(DeviceEditError::LinkOverride))
            ));
            assert_eq!(std::fs::read(&path).unwrap(), before);
            assert_eq!(agent.reloads.load(Ordering::SeqCst), 0);
        },
    )
    .await;
}

/// No channel serves the offline mouse, so any write to it would fail the
/// change: its DPI and wheel are saved under its identity and reloaded, for
/// the reapply to write when it reconnects.
#[tokio::test]
async fn an_offline_device_is_only_saved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let agent = Agent::new(&path, false);
    let wheel = SmartShiftStatus {
        mode: SmartShiftMode::Free,
        auto_disengage: SmartShiftAutoDisengage::try_from(20).unwrap(),
        tunable_torque: None,
    };

    agent
        .settings
        .set_dpi(&agent.device, Dpi::new(1600))
        .await
        .unwrap();
    agent
        .settings
        .set_smartshift(&agent.device, wheel)
        .await
        .unwrap();
    agent
        .settings
        .set_enabled(&agent.device, false)
        .await
        .unwrap();

    let saved = Config::load_from_path(&path).unwrap();
    assert_eq!(saved.dpi(KEY), Some(Dpi::new(1600)));
    let saved_wheel: SmartShift = saved.smartshift(KEY).unwrap();
    assert_eq!(saved_wheel.mode, WheelMode::Free);
    assert_eq!(u8::from(saved_wheel.auto_disengage), 20);
    assert!(!saved.device_enabled(KEY));
    assert_eq!(saved.devices.len(), 2, "{:?}", saved.devices.keys());
    assert_eq!(agent.reloads.load(Ordering::SeqCst), 3);
    let orchestrator = agent.orchestrator.lock().await;
    assert_eq!(orchestrator.config.dpi(KEY), Some(Dpi::new(1600)));
    assert!(!orchestrator.config.device_enabled(KEY));
}

/// An offline keyboard's Fn lock and disabled keys are saved for the
/// reapply to write when it reconnects; a disabled key this version does not
/// know is not saved.
#[tokio::test]
async fn an_offline_keyboards_fn_lock_and_disabled_keys_are_only_saved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let agent = Agent::new(&path, false);
    let unknown = DisableKeysMask::from_bits_retain(0x80);

    agent
        .settings
        .set_fn_lock(&agent.device, true)
        .await
        .unwrap();
    agent
        .settings
        .set_disabled_keys(&agent.device, DisableKeysMask::CAPS_LOCK | unknown)
        .await
        .unwrap();

    let saved = Config::load_from_path(&path).unwrap();
    assert_eq!(saved.fn_lock(KEY), Some(true));
    assert_eq!(
        saved.disabled_keys(KEY),
        Some(&BTreeSet::from([DisableKey::CapsLock]))
    );
    assert_eq!(agent.reloads.load(Ordering::SeqCst), 2);
}

/// A change asked for one device reaches no other on its route, such as a
/// device paired into the same receiver slot. One that answers there when
/// the change is written, before inventory has seen it, takes no write; one
/// the agent already knows there has nothing saved for it either. The
/// device itself still takes the change.
#[tokio::test]
async fn a_replaced_receiver_slot_refuses_an_old_menu_action() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
        let agent = Agent::new(&path, true);
        let unit = publish_dpi_mouse(
            &agent.shared().await.channel_registry,
            agent.route.clone(),
            || true,
        )
        .await;
        let before = std::fs::read_to_string(&path).unwrap();
        let other = [0x87, 0x65, 0x43, 0x21];

        *unit.lock().unwrap() = other;
        let error = agent
            .settings
            .set_dpi(&agent.device, Dpi::new(1600))
            .await
            .unwrap_err();
        assert!(
            matches!(error, SettingError::Write(WriteError::DeviceNotFound)),
            "{error:?}"
        );
        assert_eq!(agent.device_dpi().await, Dpi::new(800));

        let replaced = RoutedDevice {
            route: agent.route.clone(),
            unit: other,
        };
        let error = agent
            .settings
            .set_enabled(&replaced, false)
            .await
            .unwrap_err();
        assert!(matches!(error, SettingError::UnknownDevice(_)), "{error:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        assert_eq!(agent.reloads.load(Ordering::SeqCst), 0);

        *unit.lock().unwrap() = UNIT;
        agent
            .settings
            .set_dpi(&agent.device, Dpi::new(1600))
            .await
            .unwrap();
        assert_eq!(agent.device_dpi().await, Dpi::new(1600));
    })
    .await
    .expect("every change finishes");
}

/// A key toggled from a keyboard's disabled keys as it read them reaches a
/// keyboard that also reports a disabled key this version does not know: the
/// keyboard keeps that key, and the known one changes.
#[tokio::test]
async fn a_disabled_key_change_keeps_a_key_this_version_does_not_know() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let agent = Agent::new(&path, true);
    let shared = agent.shared().await;
    let keyboard = super::disabled_keys::Keyboard::publish_on(&shared, agent.route.clone()).await;

    // Caps Lock and an unknown key read as disabled (`0x81`); Caps Lock is
    // turned back on.
    let read = DisableKeysMask::from_bits_retain(0x81);
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        agent
            .settings
            .set_disabled_keys(&agent.device, read & !DisableKeysMask::CAPS_LOCK),
    )
    .await
    .expect("the write finishes")
    .unwrap();

    keyboard.assert_writes(&[0x80]);
    let saved = Config::load_from_path(&path).unwrap();
    assert!(
        saved
            .disabled_keys(KEY)
            .is_none_or(|keys| !keys.contains(&DisableKey::CapsLock)),
        "{:?}",
        saved.disabled_keys(KEY)
    );
}

/// A keyboard at `route` in `registry` with `0x40a2` Fn inversion, which
/// keeps the state written and starts with Fn lock off. Counts its writes.
async fn publish_fn_lock_keyboard(
    registry: &openlogi_hid::ChannelRegistry,
    route: DeviceRoute,
) -> Arc<AtomicUsize> {
    const FN_INVERSION: u8 = 5;
    let writes = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&writes);
    // Inversion on: the bare F-keys run their special functions.
    let inversion = std::sync::Mutex::new(1u8);
    openlogi_device::test_support::publish_scripted_channel(
        registry,
        "fn-lock-keyboard",
        route,
        reporting_unit(Arc::new(std::sync::Mutex::new(UNIT)), move |request| {
            let mut response = vec![0; 20];
            response[..4].copy_from_slice(request.get(..4)?);
            response[0] = 0x11;
            let mut inversion = inversion.lock().unwrap();
            match (request[2], request[3] >> 4) {
                (0, 1) => response[4] = 4,
                (0, 0) => {
                    response[4] = if request[4..6] == [0x40, 0xa2] {
                        FN_INVERSION
                    } else {
                        0
                    }
                }
                (FN_INVERSION, 0) => response[4..6].copy_from_slice(&[*inversion, 1]),
                (FN_INVERSION, 1) => {
                    counted.fetch_add(1, Ordering::SeqCst);
                    *inversion = request[4];
                    response[4..6].copy_from_slice(&[*inversion, 1]);
                }
                _ => return None,
            }
            Some(response)
        }),
    )
    .await;
    writes
}

/// A Fn-lock change a newer write superseded before its turn writes and
/// saves nothing, even when the keyboard already has the state it asked for:
/// the newer write decides the state, and the file must not say otherwise.
#[tokio::test]
async fn a_superseded_fn_lock_is_not_saved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let agent = Agent::new(&path, true);
    let shared = agent.shared().await;
    let writes = publish_fn_lock_keyboard(&shared.channel_registry, agent.route.clone()).await;
    let before = std::fs::read_to_string(&path).unwrap();
    let lease = shared
        .receiver_access
        .acquire_exclusive(ExclusiveAccessReason::Pairing)
        .await;

    let (older, newer) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        // The keyboard starts with Fn lock off, which the older change asks.
        let settings = agent.settings.clone();
        let device = agent.device.clone();
        let older = tokio::spawn(async move { settings.set_fn_lock(&device, false).await });
        while shared.fn_lock_order.requested(&agent.route) == 0 {
            assert!(
                !older.is_finished(),
                "the older change ended before its write: {:?}",
                older.await
            );
            tokio::task::yield_now().await;
        }
        let mut newer = std::pin::pin!(shared.set_fn_lock(&agent.route, true));
        assert!(futures_lite::future::poll_once(&mut newer).await.is_none());
        drop(lease);
        (older.await.unwrap(), newer.await)
    })
    .await
    .expect("both Fn-lock writes finish");

    let error = older.unwrap_err();
    assert!(
        matches!(
            error,
            SettingError::Write(WriteError::WriteSuperseded {
                operation: HidppOperation::WriteFnLock,
            })
        ),
        "{error:?}"
    );
    assert!(newer.unwrap().fn_lock);
    assert_eq!(writes.load(Ordering::SeqCst), 1, "only the newer write");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    assert_eq!(agent.reloads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_unknown_route_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let agent = Agent::new(&path, true);
    let before = std::fs::read_to_string(&path).unwrap();
    let elsewhere = DeviceRoute::Bolt {
        receiver_uid: "AA00".to_string(),
        slot: 2,
    };

    let error = agent
        .settings
        .set_enabled(
            &RoutedDevice {
                route: elsewhere,
                unit: UNIT,
            },
            false,
        )
        .await
        .unwrap_err();

    assert!(matches!(error, SettingError::UnknownDevice(_)), "{error:?}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
}
