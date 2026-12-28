//! OpenLogi's desktop app: process bootstrap.
//!
//! Only the order the process has to start in lives here — logging, the
//! single-instance guard, config, the UI locale, then the IPC client to the
//! agent that owns every device. Everything past the GPUI `run` call belongs
//! to [`runtime`], which owns the event loop and the state outliving any one
//! event, and to [`windows`], which owns the windows themselves.

// Without this Windows runs the exe as a console app and pops a terminal
// window behind the UI. Debug builds keep the console so logs stay visible.
#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

// Keep existing GPUI paths while resolving all types through the Kit facade.
extern crate gpui_kit as gpui;

/// Translate into a [`gpui::SharedString`]; declared here for crate-wide scope.
macro_rules! tr {
    ($($args:tt)*) => {
        // Catalog entries stay static; interpolated results are owned.
        match ::rust_i18n::t!($($args)*) {
            ::std::borrow::Cow::Borrowed(s) => ::gpui::SharedString::new_static(s),
            ::std::borrow::Cow::Owned(s) => ::gpui::SharedString::from(s),
        }
    };
}

mod app;
mod app_assets;
mod features;
mod platform;
mod runtime;
mod services;
mod state;
mod ui;
mod windows;

// Loads the Crowdin-managed `crates/openlogi-ui/locales/*.toml` files at compile
// time and generates the `t!`/`tr!` lookup backend for this crate. `fallback =
// "en"` matches the codes gpui-component ships, so the framework's own widgets
// localize alongside ours.
rust_i18n::i18n!("../openlogi-ui/locales", fallback = "en");

use anyhow::Result;
use openlogi_core::brand::DeeplinkCommand;
use openlogi_core::config::{Config, ConfigFile};
use tracing::{info, warn};

use crate::platform::app_icon::AppIconExt as _;
use crate::services::assets::sync::{AssetCommand, AssetControl};
use crate::services::{i18n, ipc};
use crate::state::ConfigPersistence;
use crate::ui::theme;

fn main() -> Result<()> {
    // Settings → Permissions re-runs this executable through pkexec, as root,
    // to install the udev rules. That process must do nothing else: no log
    // files in root's home, no instance lock, no window.
    #[cfg(target_os = "linux")]
    if openlogi_permissions::udev::is_install_request(std::env::args_os()) {
        return Ok(openlogi_permissions::udev::install_rules()?);
    }

    init_tracing();

    #[cfg(debug_assertions)]
    if std::env::var_os("OPENLOGI_COMPONENT_GALLERY").is_some_and(|value| value == "1") {
        ui::gallery::run();
        return Ok(());
    }

    // GPUI never calls `on_open_urls` on Linux: links arrive as arguments.
    #[cfg(target_os = "linux")]
    let launch_links = platform::url_handoff::links_in(std::env::args().skip(1));

    let _guard =
        match openlogi_core::single_instance::acquire(openlogi_core::single_instance::Role::Gui) {
            Ok(g) => g,
            Err(openlogi_core::single_instance::InstanceError::AlreadyRunning { path }) => {
                info!(
                    path = %path.display(),
                    "another OpenLogi instance is already running — exiting"
                );
                #[cfg(target_os = "linux")]
                if !launch_links.is_empty()
                    && let Err(error) = platform::url_handoff::forward(&launch_links)
                {
                    warn!(%error, "could not hand openlogi:// links to the running instance");
                }
                return Ok(());
            }
            Err(e) => return Err(anyhow::Error::from(e).context("single-instance check")),
        };

    // Opened before anything slow, so a link launched now waits the least.
    let (deeplink_tx, deeplinks) = tokio::sync::mpsc::unbounded_channel::<DeeplinkCommand>();
    #[cfg(target_os = "linux")]
    platform::url_handoff::listen(&launch_links, deeplink_tx.clone());

    let (initial_config, config_persistence) = match ConfigFile::load_or_default() {
        Ok((config, file)) => (config, ConfigPersistence::UserFile(file)),
        Err(error) => {
            warn!(error = %error, "could not load config.toml; disabling config writes");
            (
                Config::ephemeral(),
                ConfigPersistence::ReadOnly(error.to_string()),
            )
        }
    };

    // Resolve the UI locale before any menu or window is built so the first
    // frame already renders in the right language.
    i18n::apply(&initial_config.app_settings);

    // The always-on agent owns the hook, the HID++ capture, and all device I/O.
    // The GUI is a client: it observes inventory + status and forwards device
    // commands over IPC. Started here so the first state is already on its way.
    let ipc::Handle {
        updates,
        commands: ipc_commands,
    } = ipc::spawn();

    // Manual asset actions (Settings → Assets): Refresh / Clear cache. The
    // sender is published as a global so the Settings window can drive the
    // sync that lives on the event loop.
    let (asset_ctrl_tx, asset_commands) = tokio::sync::mpsc::unbounded_channel::<AssetCommand>();

    // `with_assets` registers the embedded app logo
    // ([`app_assets`]) plus the lucide SVGs that back
    // `gpui_kit::component::IconName`; without it `img()` / `Icon` would fail to load.
    let app = gpui_kit::application().with_assets(app_assets::AppAssets);

    // URL scheme: `open openlogi://open-settings` from the agent's tray or
    // external apps. Works for both cold start (macOS launches the app then
    // delivers the URL) and warm reactivation (delivered to the running app).
    app.on_open_urls(move |urls| {
        for url in &urls {
            if let Some(cmd) = DeeplinkCommand::parse_url(url) {
                let _ = deeplink_tx.send(cmd);
            } else {
                warn!(url, "unknown openlogi:// command — ignoring");
            }
        }
    });

    // Reopen the window when the app is relaunched with none open (dock click).
    app.on_reopen(windows::main_window::open);

    app.run(move |cx| {
        gpui_kit::init(cx);
        theme::register_builtin_themes(cx);
        theme::sync_scrollbar_mode(cx);
        app::menu::install(cx);

        // Seed the Add Device window's initial state. Its buttons only send
        // intents; the session itself is the agent's, and every observation
        // republishes it into this global.
        cx.set_global(windows::add_device::PairingUi::Idle);

        // The Settings → Assets buttons drive the asset sync (which lives on
        // the event loop) through this global.
        cx.set_global(AssetControl(asset_ctrl_tx));

        // Publish the shared updater and, if the user opted in, run one
        // check on launch. Done before `initial_config` is handed to the
        // event loop below.
        platform::updater::install(cx, &initial_config.app_settings);
        platform::installation::install(cx);

        // Wear the icon the user picked. An update replaces the bundle and
        // takes the icon with it, so this is a repair as much as a restore.
        initial_config.app_settings.app_icon.restore();

        // On-demand GUI: quit when the last window closes. The agent stays
        // resident and keeps remapping (and hosts the menu-bar item from which
        // the GUI is reopened), so nothing needs the GUI process to linger.
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        runtime::spawn(
            runtime::Startup {
                config: initial_config,
                persistence: config_persistence,
                ipc_commands,
                updates,
                asset_commands,
                deeplinks,
            },
            cx,
        );
    });

    Ok(())
}

fn init_tracing() {
    openlogi_core::logging::init_stderr();
}
