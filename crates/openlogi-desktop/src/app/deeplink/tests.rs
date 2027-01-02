//! An `openlogi://` link opens the page it names, on a cold launch as well as
//! in a running app, and never a device the link does not name.

use gpui::{App, AppContext as _, TestAppContext};
use openlogi_core::binding::{Action, ButtonId};
use openlogi_core::brand::DeeplinkCommand;
use openlogi_core::config::{Config, ConfigFile, ConfigKey};
use openlogi_core::hid::Dpi;
use openlogi_fixture::{CANONICAL_DEVICE_PROFILE_JSON, DeviceProfile};
use openlogi_ipc::{AgentSnapshot, InventoryHealth};

use super::Deeplinks;
use crate::app::{AppView, DetailTab, Route};
use crate::services::{assets::AssetResolver, i18n::LOCALE_LOCK};
use crate::state::tests::device_list::snapshot_candidate;
use crate::state::{AppState, ConfigPersistence, Sources};
use crate::windows::{WindowRegistry, main_window};

/// The canonical profile's Bolt mouse in slot 1, and its RGB keyboard, whose
/// only per-application profile editor is its Actions Ring.
const MOUSE: &str = "unit:4f4c4401";
const KEYBOARD: &str = "unit:4f4c4402";
/// The Yeti X that [`with_yeti_x`] connects. It has no profile editor.
const YETI_X: &str = "unit:4f4c4407";

fn link(url: &str) -> DeeplinkCommand {
    DeeplinkCommand::parse_url(url).expect("a valid openlogi:// URL")
}

fn device_link(key: &str) -> DeeplinkCommand {
    link(&format!("openlogi://open-device/{key}"))
}

fn profile() -> DeviceProfile {
    serde_json::from_str(CANONICAL_DEVICE_PROFILE_JSON).expect("canonical profile parses")
}

/// `snapshot` with the synthetic Yeti X connected too. Its profile gives it
/// the canonical mouse's unit ID, so it gets one of its own here.
fn with_yeti_x(mut snapshot: AgentSnapshot) -> AgentSnapshot {
    let profile = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../openlogi-fixture/fixtures/devices/openlogi-yeti-x-synthetic-001/profile.json");
    let profile = std::fs::read_to_string(profile).expect("the Yeti X profile is readable");
    let mut profile: DeviceProfile =
        serde_json::from_str(&profile).expect("the Yeti X profile parses");
    let yeti_x = &mut profile.inventories[0].paired[0];
    yeti_x.model_info.as_mut().unwrap().unit_id = [0x4f, 0x4c, 0x44, 0x07].into();
    snapshot.inventory.append(&mut profile.inventories);
    snapshot
}

fn scanning(profile: &DeviceProfile) -> AgentSnapshot {
    let mut snapshot = snapshot_candidate(profile);
    snapshot.status.inventory = InventoryHealth::Scanning;
    snapshot.inventory.clear();
    snapshot.standalone.clear();
    snapshot
}

/// The main window is open once the test parks.
fn launch(config: Config, persistence: ConfigPersistence, cx: &mut App) {
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let resolver = AssetResolver::empty();
    let state = cx.new(|_| {
        AppState::new(Sources {
            persistence,
            ..Sources::in_memory(config, &resolver, commands)
        })
    });
    AppState::set_global(state, cx);
    main_window::open(cx);
}

fn deliver(snapshot: &AgentSnapshot, links: &mut Deeplinks, cx: &mut App) {
    AppState::update(cx, |state, _| {
        let _ = state.apply_agent_snapshot(snapshot, &AssetResolver::empty(), &[]);
    });
    links.retry(cx);
}

fn page(cx: &mut App) -> (Route, DetailTab) {
    update_view(cx, |view| (view.route.clone(), view.active_tab))
}

fn update_view<R>(cx: &mut App, update: impl FnOnce(&mut AppView) -> R) -> R {
    let main = cx
        .default_global::<WindowRegistry>()
        .main
        .handle()
        .expect("the main window is open");
    main.update(cx, |root, _, cx| {
        let view = root
            .view()
            .clone()
            .downcast::<AppView>()
            .expect("the app view");
        view.update(cx, |view, _| update(view))
    })
    .expect("the main window is live")
}

fn device_page(key: &str) -> Route {
    Route::Device {
        record_key: key.to_owned(),
    }
}

fn selected(cx: &App) -> String {
    let state = AppState::try_read(cx).expect("state is installed");
    let record = state.current_record().expect("a device is selected");
    record.config_key.clone().to_string()
}

#[gpui::test]
fn a_device_link_opens_that_device_cold_and_warm_and_never_its_replacement(
    cx: &mut TestAppContext,
) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    let profile = profile();
    let dir = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
        let (mut config, mut file) = ConfigFile::load_from_path(&path).unwrap();
        // Saved under the mouse's pairing slot, before the GUI moved the
        // settings to the mouse's own identity.
        let slot = "receiver:ol-bolt-uid-0001:slot:1";
        config
            .devices
            .entry(ConfigKey::legacy_model(slot))
            .or_default()
            .dpi = Some(Dpi::new(1600));
        file.save(&config).unwrap();
        launch(config, ConfigPersistence::UserFile(file), cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let mut links = Deeplinks::default();

        // Cold: macOS delivers the URL before the agent's first complete
        // inventory, so the link waits for it.
        links.dispatch(device_link(MOUSE), cx);
        assert_eq!(page(cx).0, Route::Home);
        deliver(&scanning(&profile), &mut links, cx);
        assert_eq!(
            page(cx).0,
            Route::Home,
            "a scanning agent lists nothing yet"
        );
        deliver(&snapshot_candidate(&profile), &mut links, cx);
        assert_eq!(page(cx), (device_page(MOUSE), DetailTab::Buttons));
        assert_eq!(selected(cx), MOUSE);

        links.dispatch(device_link(KEYBOARD), cx);
        let keyboard_page = page(cx);
        assert_eq!(keyboard_page.0, device_page(KEYBOARD));
        assert_eq!(selected(cx), KEYBOARD);
        assert_eq!(cx.windows().len(), 1, "the link reuses the main window");

        // A device the complete inventory lacks is given up, so it cannot
        // pull the window away when it shows up later.
        links.dispatch(device_link("unit:0badf00d"), cx);
        let mut later = snapshot_candidate(&profile);
        let direct = &mut later.inventory[1].paired[0];
        direct.model_info.as_mut().unwrap().unit_id = [0x0b, 0xad, 0xf0, 0x0d].into();
        deliver(&later, &mut links, cx);
        assert_eq!(page(cx), keyboard_page);

        // Another mouse paired into the first mouse's slot does not answer to
        // the first mouse's link.
        let mut replaced = snapshot_candidate(&profile);
        let paired = &mut replaced.inventory[0].paired[0];
        paired.model_info.as_mut().unwrap().unit_id = [7; 4].into();
        deliver(&replaced, &mut links, cx);
        links.dispatch(device_link(MOUSE), cx);
        assert_eq!(page(cx).0, device_page(MOUSE));
        let state = AppState::try_read(cx).unwrap();
        let record = state.current_record().unwrap();
        assert_eq!(record.config_key, ConfigKey::legacy_model(MOUSE));
        assert!(
            !record.is_online() && record.route.is_none(),
            "the mouse's offline page, which reaches no device, not the replacement's"
        );
    });
}

#[gpui::test]
fn an_app_profile_link_opens_the_profile_the_selected_device_runs_the_app_under(
    cx: &mut TestAppContext,
) {
    const PHOTOSHOP: &str = r"c:\program files\adobe\photoshop.exe";
    let _locale = LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let mut config = Config::default();
        // The mouse's buttons have a profile for every install of the app; its
        // Actions Ring has none for it yet.
        config.edit_device(&ConfigKey::legacy_model(MOUSE), |device| {
            device.set_per_app_binding(
                &"exe:photoshop.exe".into(),
                ButtonId::Back,
                Some(Action::Undo),
            );
        });
        config.set_selected_device(Some(ConfigKey::legacy_model(MOUSE)));
        launch(config, ConfigPersistence::MemoryOnly, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let mut links = Deeplinks::default();
        let profile_link = DeeplinkCommand::OpenAppProfile(PHOTOSHOP.into());

        // Cold: which device is selected is unknown until the inventory.
        links.dispatch(profile_link.clone(), cx);
        assert_eq!(page(cx).0, Route::Home);
        // Give the keyboard a Keys tab without relying on downloaded artwork.
        let mut snapshot = with_yeti_x(snapshot_candidate(&profile()));
        let keyboard = &mut snapshot.inventory[0].paired[2];
        keyboard.capabilities.as_mut().unwrap().buttons = true;
        deliver(&snapshot, &mut links, cx);
        assert_eq!(page(cx), (device_page(MOUSE), DetailTab::Buttons));
        let state = AppState::try_read(cx).unwrap();
        assert_eq!(state.editing_app(), Some(&"exe:photoshop.exe".into()));
        assert_eq!(state.button_bindings()[&ButtonId::Back], Action::Undo);
        assert_eq!(state.editing_action_ring_app(), Some(&PHOTOSHOP.into()));

        // A keyboard's keys bind for every app, so its page moves to the tab
        // that has app profiles.
        links.dispatch(device_link(KEYBOARD), cx);
        assert_eq!(page(cx), (device_page(KEYBOARD), DetailTab::Keys));
        links.dispatch(profile_link.clone(), cx);
        assert_eq!(page(cx), (device_page(KEYBOARD), DetailTab::ActionsRing));
        let state = AppState::try_read(cx).unwrap();
        assert_eq!(state.editing_action_ring_app(), Some(&PHOTOSHOP.into()));

        links.dispatch(device_link(YETI_X), cx);
        update_view(cx, |view| view.active_tab = DetailTab::Audio);
        assert_eq!(selected(cx), YETI_X);
        links.dispatch(profile_link, cx);
        assert_eq!(page(cx), (device_page(YETI_X), DetailTab::Audio));
        let state = AppState::try_read(cx).unwrap();
        assert_eq!(state.editing_app(), None);
        assert_eq!(state.editing_action_ring_app(), None);
        assert!(
            state.current_device_is_persistent(),
            "it could carry a profile, so only the missing editor stops the link"
        );
    });
}

#[gpui::test]
fn window_links_open_their_window_and_replace_a_waiting_device_link(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    let mut links = Deeplinks::default();
    cx.update(|cx| launch(Config::default(), ConfigPersistence::MemoryOnly, cx));
    cx.run_until_parked();

    cx.update(|cx| {
        links.dispatch(device_link(MOUSE), cx);
        links.dispatch(link("openlogi://add-device"), cx);
        // The window is still opening, so a second link must not open another.
        links.dispatch(link("openlogi://add-device"), cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let add_device = cx.default_global::<WindowRegistry>().add_device.handle();
        assert!(add_device.is_some());
        assert_eq!(cx.active_window(), add_device.map(Into::into));
        assert_eq!(cx.windows().len(), 2);
        deliver(&snapshot_candidate(&profile()), &mut links, cx);
        assert_eq!(
            page(cx).0,
            Route::Home,
            "the window the user opened since replaced the waiting link"
        );

        links.dispatch(link("openlogi://open-flow"), cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let flow = cx.default_global::<WindowRegistry>().flow.handle();
        assert!(flow.is_some());
        assert_eq!(cx.active_window(), flow.map(Into::into));
        assert_eq!(cx.windows().len(), 3);
    });
}

/// A cold launch can deliver a link and the device list before GPUI has opened
/// the main window the launch asked for.
#[gpui::test]
fn a_link_followed_while_the_main_window_opens_shows_its_page(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        launch(Config::default(), ConfigPersistence::MemoryOnly, cx);
        let mut links = Deeplinks::default();
        deliver(&snapshot_candidate(&profile()), &mut links, cx);
        links.dispatch(device_link(KEYBOARD), cx);
        assert!(cx.windows().is_empty(), "the main window is still opening");
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(page(cx).0, device_page(KEYBOARD));
        assert_eq!(
            cx.windows().len(),
            1,
            "the link waits for the launch's window"
        );
    });
}

/// A profile link is about the selected device, so a device link before it
/// counts even while the main window is still opening.
#[gpui::test]
fn a_profile_link_follows_the_device_link_before_it_while_the_main_window_opens(
    cx: &mut TestAppContext,
) {
    const PHOTOSHOP: &str = r"c:\program files\adobe\photoshop.exe";
    let _locale = LOCALE_LOCK.lock().unwrap();
    for (devices, expected_page, expected_app) in [
        // The keyboard has no profile editor, so the link leaves its page up.
        (
            &[KEYBOARD][..],
            (device_page(KEYBOARD), DetailTab::Lighting),
            None,
        ),
        (
            &[KEYBOARD, MOUSE][..],
            (device_page(MOUSE), DetailTab::Buttons),
            Some("exe:photoshop.exe"),
        ),
    ] {
        let cx = cx.new_app();
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            let mut config = Config::default();
            config.edit_device(&ConfigKey::legacy_model(MOUSE), |device| {
                device.set_per_app_binding(
                    &"exe:photoshop.exe".into(),
                    ButtonId::Back,
                    Some(Action::Undo),
                );
            });
            config.set_selected_device(Some(ConfigKey::legacy_model(MOUSE)));
            launch(config, ConfigPersistence::MemoryOnly, cx);
            let mut links = Deeplinks::default();
            deliver(&snapshot_candidate(&profile()), &mut links, cx);
            for device in devices {
                links.dispatch(device_link(device), cx);
            }
            links.dispatch(DeeplinkCommand::OpenAppProfile(PHOTOSHOP.into()), cx);
            assert!(cx.windows().is_empty(), "the main window is still opening");
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(page(cx), expected_page);
            assert_eq!(
                AppState::try_read(cx)
                    .unwrap()
                    .editing_app()
                    .map(openlogi_core::app::AppProfileKey::as_str),
                expected_app
            );
        });
    }
}

#[gpui::test]
fn camera_links_open_the_camera_on_its_preview_or_its_device_information(cx: &mut TestAppContext) {
    const KEY: &str = "camera:046d:0893:serial:ab12";
    let _locale = LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    cx.update(|cx| launch(Config::default(), ConfigPersistence::MemoryOnly, cx));
    cx.run_until_parked();
    cx.update(|cx| {
        let mut links = Deeplinks::default();
        let camera = openlogi_camera::Camera {
            name: "StreamCam".into(),
            unique_id: "0x14100000046d0893".parse().unwrap(),
            serial_number: Some("AB12".into()),
            vendor_id: 0x046d,
            product_id: 0x0893,
            max_resolution: None,
            max_fps: None,
        };
        assert_eq!(camera.config_key(), KEY);

        links.dispatch(link(&format!("openlogi://preview-camera/{KEY}")), cx);
        assert_eq!(page(cx).0, Route::Home);
        AppState::update(cx, |state, _| {
            let _ = state.apply_agent_snapshot(
                &snapshot_candidate(&profile()),
                &AssetResolver::empty(),
                &[camera],
            );
        });
        links.retry(cx);
        assert_eq!(page(cx), (device_page(KEY), DetailTab::Camera));

        // Its settings open on the tab that leaves the camera off.
        links.dispatch(DeeplinkCommand::OpenCamera(KEY.into()), cx);
        assert_eq!(page(cx), (device_page(KEY), DetailTab::Device));
        assert_eq!(selected(cx), KEY);
    });
}
