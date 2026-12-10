//! Device settings the agent changes and saves itself: the device, the saved
//! file and the reloaded orchestrator agree, a file another writer changed
//! is not overwritten, and an offline device's settings are only saved.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use openlogi_core::config::{ConfigError, DisableKey, SmartShift, WheelMode};
use openlogi_core::hid::{
    DisableKeysMask, SmartShiftAutoDisengage, SmartShiftMode, SmartShiftStatus,
};
use openlogi_hid::{HidppOperation, WriteError};
use openlogi_ipc::ConfigReloadError;
use tokio::sync::Mutex;

use super::*;
use crate::orchestrator::{ConfigReload, DeviceSettings, RoutedDevice, SettingError};
use crate::receiver_access::ExclusiveAccessReason;
use crate::test_support::{UNIT, publish_dpi_mouse, publish_smartshift_wheel, reporting_unit};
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
        self.narrow.fetch_add(1, Ordering::SeqCst);
        self.reload_config_file().await
    }
}

struct Agent {
    orchestrator: Arc<Mutex<Orchestrator>>,
    settings: DeviceSettings<Reload>,
    reloads: Arc<AtomicUsize>,
    narrow: Arc<AtomicUsize>,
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
        let reload = Reload {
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

/// Press the ToggleSmartShift action as the capture runtimes dispatch it and
/// take the request the agent receives, as `Armed` does.
async fn toggled_by_action(
    agent: &Agent,
    requests: &mut tokio::sync::mpsc::UnboundedReceiver<crate::runtime::ActionRequest>,
    tx: &tokio::sync::mpsc::UnboundedSender<crate::runtime::ActionRequest>,
) -> (crate::ToggleTarget, SmartShiftStatus) {
    let shared = agent.shared().await;
    crate::runtime::dispatch_for_test(
        shared.device_access(),
        Arc::clone(&shared.dpi_cycle),
        tx.clone(),
        &openlogi_core::binding::Action::ToggleSmartShift,
        Some(KEY),
    );
    match tokio::time::timeout(std::time::Duration::from_secs(10), requests.recv()).await {
        Ok(Some(crate::runtime::ActionRequest::SmartShiftToggled { target, status })) => {
            (target, status)
        }
        other => panic!("the toggle sent no SmartShiftToggled request: {other:?}"),
    }
}

/// The whole chain, in both directions: the action toggles the wheel, the
/// request it sends saves the mode it set, and the reload that follows puts
/// the orchestrator's view where a reconnect reapply reads it (#2738). The
/// saved threshold is the wheel's, since none was saved, and the save reads
/// nothing from the wheel.
#[tokio::test]
async fn a_toggle_action_saves_the_mode_it_set() {
    for (wheel_mode, toggled) in [(1, SmartShiftMode::Ratchet), (2, SmartShiftMode::Free)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
        let agent = Agent::new(&path, true);
        let wheel = publish_smartshift_wheel(
            &agent.shared().await.channel_registry,
            agent.route.clone(),
            wheel_mode,
        )
        .await;
        let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();

        let (target, status) = toggled_by_action(&agent, &mut requests, &tx).await;
        assert_eq!(status.mode, toggled);
        assert_eq!((target.key.as_str(), target.unit), (KEY, UNIT));
        agent
            .settings
            .save_toggled_smartshift(&target, status)
            .await
            .unwrap();

        let saved: SmartShift = Config::load_from_path(&path)
            .unwrap()
            .smartshift(KEY)
            .unwrap();
        assert_eq!(saved.mode, WheelMode::from(toggled));
        assert_eq!(u8::from(saved.auto_disengage), 20);
        assert_eq!(*wheel.lock().unwrap(), toggled_wire(toggled));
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
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let agent = Agent::new(&path, true);
    let wheel = publish_smartshift_wheel(
        &agent.shared().await.channel_registry,
        agent.route.clone(),
        1,
    )
    .await;
    let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let shared = agent.shared().await;
    for _ in 0..5 {
        crate::runtime::dispatch_for_test(
            shared.device_access(),
            Arc::clone(&shared.dpi_cycle),
            tx.clone(),
            &openlogi_core::binding::Action::ToggleSmartShift,
            Some(KEY),
        );
    }

    let mut modes = Vec::new();
    for _ in 0..5 {
        let Ok(Some(crate::runtime::ActionRequest::SmartShiftToggled { target, status })) =
            tokio::time::timeout(std::time::Duration::from_secs(10), requests.recv()).await
        else {
            panic!("a toggle sent no request");
        };
        modes.push(status.mode);
        agent
            .settings
            .save_toggled_smartshift(&target, status)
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
    assert_eq!(*wheel.lock().unwrap(), 2);
    let saved: SmartShift = Config::load_from_path(&path)
        .unwrap()
        .smartshift(KEY)
        .unwrap();
    assert_eq!(saved.mode, WheelMode::Ratchet);
}

/// The threshold and torque the user saved stay: a toggle changes the mode.
#[tokio::test]
async fn a_toggle_keeps_the_saved_threshold_and_torque() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let agent = Agent::new(&path, true);
    let mut config = Config::load_from_path(&path).unwrap();
    let kept = SmartShift {
        mode: WheelMode::Free,
        auto_disengage: SmartShiftAutoDisengage::try_from(40).unwrap(),
        tunable_torque: None,
    };
    config.set_smartshift(KEY, kept);
    config.save_to_path(&path).unwrap();
    agent
        .orchestrator
        .lock()
        .await
        .reload_config(Config::load_from_path(&path).unwrap());
    let target = crate::ToggleTarget {
        key: KEY.to_string(),
        route: agent.route.clone(),
        unit: UNIT,
    };
    let status = SmartShiftStatus {
        mode: SmartShiftMode::Ratchet,
        auto_disengage: SmartShiftAutoDisengage::try_from(20).unwrap(),
        tunable_torque: None,
    };

    agent
        .settings
        .save_toggled_smartshift(&target, status)
        .await
        .unwrap();

    let saved: SmartShift = Config::load_from_path(&path)
        .unwrap()
        .smartshift(KEY)
        .unwrap();
    assert_eq!(
        saved,
        SmartShift {
            mode: WheelMode::Ratchet,
            ..kept
        }
    );
}

/// What a toggle wrote is saved for the device it was dispatched to. Another
/// device that took its place on the route before the save — by unit ID, or
/// by the config key the agent resolves — takes nothing.
#[tokio::test]
async fn a_toggle_is_not_saved_for_the_device_that_replaced_it() {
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
        let (target, status) = toggled_by_action(&agent, &mut requests, &tx).await;
        replace(&mut agent.orchestrator.lock().await.devices[0]);
        let before = std::fs::read(&path).unwrap();

        let result = agent
            .settings
            .save_toggled_smartshift(&target, status)
            .await;

        assert!(matches!(result, Err(SettingError::UnknownDevice(_))));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(agent.reloads.load(Ordering::SeqCst), 0);
    }
}

/// A SmartShift override for the device's link replaces the device-wide wheel
/// at every reconnect, so no mode is saved under it. In the order production
/// runs them — the toggle takes effect first, then the save is refused — the
/// wheel stays toggled and the file and the reload are untouched.
#[tokio::test]
async fn a_link_override_takes_no_saved_wheel_mode_after_a_toggle() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let agent = Agent::new(&path, true);
    let wheel = publish_smartshift_wheel(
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
        .smartshift = Some(SmartShift {
        mode: WheelMode::Free,
        auto_disengage: SmartShiftAutoDisengage::try_from(20).unwrap(),
        tunable_torque: None,
    });
    config.save_to_path(&path).unwrap();
    let before = std::fs::read(&path).unwrap();
    let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();

    let (target, status) = toggled_by_action(&agent, &mut requests, &tx).await;
    let result = agent
        .settings
        .save_toggled_smartshift(&target, status)
        .await;

    assert_eq!(*wheel.lock().unwrap(), 2);
    assert!(matches!(
        result,
        Err(SettingError::Refused(DeviceEditError::LinkOverride))
    ));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(agent.reloads.load(Ordering::SeqCst), 0);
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
