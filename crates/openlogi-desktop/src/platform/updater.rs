//! Opt-in update checks: one shared [`Updater`], run by Sparkle where the
//! bundle embeds it and by the built-in engine everywhere else.
//!
//! [`install`] builds the entity at GPUI startup and publishes it as a
//! [`SharedUpdater`] global. Settings → Updates, the app menu and the consent
//! prompt all drive that one entity and read the same [`UpdateStatus`] from
//! it, whichever backend runs it:
//!
//! - **Sparkle** ([`gpui_updater_sparkle`]) when the running bundle embeds
//!   `Sparkle.framework` — the macOS release bundle `xtask macos package`
//!   builds. It reads its per-architecture appcast and EdDSA key from
//!   `Info.plist`, installs on quit, and can replace an `/Applications` copy
//!   the user cannot write to.
//! - **The built-in engine** otherwise — Windows, Linux, an unbundled
//!   `cargo run`, a bundle without Sparkle, or one whose Sparkle fails to
//!   load — on the minisign-verified static `latest.json` manifest. It also
//!   installs on quit. On Windows msiexec does that once this process has
//!   exited, and the MSI then starts the agent it had to stop
//!   (`packaging/windows/OpenLogi.wxs`). A portable Windows copy downloads
//!   nothing and offers the release's ZIP instead; see [`download_update`].
//!
//! Neither backend polls. With [`AppSettings::check_for_updates`] on, exactly
//! one check runs per launch and it opens no window; the result shows in
//! Settings → Updates. With [`AppSettings::auto_install_updates`] also on, a
//! found update downloads in the background and installs when the app quits,
//! or at once through "Restart to Update". Sparkle's own schedule stays off:
//! the bundle ships `SUEnableAutomaticChecks = NO`, and [`install`] switches
//! it back off should the user defaults ever say otherwise.
//!
//! A check the user asks for ("Check for Updates" in Settings → Updates or the
//! app menu) works regardless of the settings. Under Sparkle it opens
//! Sparkle's update window, which carries the release notes and the install
//! button.
//!
//! Both backends follow one [`UpdateChannel`], which [`install`] decides once
//! per launch with [`UpdateChannel::followed`]: the engine reads that
//! channel's manifest, and Sparkle also offers the appcast items tagged with
//! it. A channel picked in Settings → Updates applies after a restart.
//!
//! [`AppSettings::auto_install_updates`] is owned by the config; Sparkle's
//! `automaticallyDownloadsUpdates` mirrors it. Sparkle's update window has a
//! checkbox for the same preference, so a change made there is adopted back
//! into the config instead of being overwritten at the next launch.

use gpui::{App, AppContext as _, Context, Entity, Global, Subscription};
use gpui_updater::{
    EngineConfig, Release, StaticManifestSource, UpdateStatus, Updater, Verification, Version,
};
use gpui_updater_sparkle::{SparkleDriver, SparkleOptions, StagedUpdatePolicy};
use openlogi_core::config::AppSettings;
use openlogi_core::update_feed::UpdateChannel;

use crate::platform::installation::Installation;
use crate::state::AppState;

/// An empty host is what an unsigned CI build gets.
const UPDATE_BASE_URL: &str = match option_env!("OPENLOGI_UPDATE_BASE_URL") {
    Some(url) if !url.is_empty() => url,
    _ => "https://updates.openlogi.org",
};

struct ChannelInUse(UpdateChannel);

impl Global for ChannelInUse {}

pub(crate) fn channel_in_use(cx: &App) -> UpdateChannel {
    cx.try_global::<ChannelInUse>().map_or_else(
        || followed_channel(AppState::try_read(cx).map(AppState::app_settings)),
        |in_use| in_use.0,
    )
}

pub(crate) fn followed_channel(settings: Option<&AppSettings>) -> UpdateChannel {
    UpdateChannel::followed(
        settings.and_then(|settings| settings.update_channel),
        env!("CARGO_PKG_VERSION"),
    )
}

/// Every channel's manifest, and the release bundle's Sparkle feed
/// (`SUFeedURL`), live on this host: the app and `xtask macos package` both
/// read it from `OPENLOGI_UPDATE_BASE_URL`.
pub(crate) fn manifest_host() -> Result<String, url::ParseError> {
    manifest_host_from_url(UPDATE_BASE_URL)
}

fn manifest_host_from_url(manifest_url: &str) -> Result<String, url::ParseError> {
    let url = url::Url::parse(manifest_url)?;
    url.host_str()
        .map(str::to_owned)
        .ok_or(url::ParseError::EmptyHost)
}

/// Embedded by the release workflow. Absent in local/dev builds, which then
/// fail closed: `check` returns an error rather than installing an unverified
/// artifact.
const MINISIGN_PUBLIC_KEY: Option<&str> = option_env!("OPENLOGI_UPDATE_MINISIGN_PUBLIC_KEY");

/// App-global handle to the shared updater entity.
#[derive(Clone)]
pub struct SharedUpdater(pub Entity<Updater>);

impl Global for SharedUpdater {}

/// Dropping the [`Subscription`]s would stop both the engine's background
/// download of a found update and the adoption of Sparkle's auto-install
/// checkbox, so they live in a global rather than a local.
struct UpdaterObserver(
    #[expect(dead_code, reason = "held to keep the observers alive")] [Subscription; 2],
);

impl Global for UpdaterObserver {}

/// For a view opened without [`install`], whose shared entity prefers Sparkle.
pub fn new_entity(cx: &mut App) -> Entity<Updater> {
    let channel = channel_in_use(cx);
    cx.new(|cx| engine_updater(channel, cx))
}

fn engine_updater(channel: UpdateChannel, cx: &mut Context<Updater>) -> Updater {
    let source = StaticManifestSource::new(channel.manifest_url(UPDATE_BASE_URL))
        .os(std::env::consts::OS)
        .arch(release_arch())
        .format(release_format());
    #[expect(
        clippy::expect_used,
        reason = "CARGO_PKG_VERSION is cargo-provided and always valid semver"
    )]
    let version = Version::parse(env!("CARGO_PKG_VERSION")).expect("valid embedded version");
    let mut config = EngineConfig::new(version).verification(Verification::Strict);
    if let Some(key) = minisign_public_key() {
        config = config.minisign_public_key(key);
    }
    Updater::new(source, config, cx)
}

fn minisign_public_key() -> Option<&'static str> {
    MINISIGN_PUBLIC_KEY
        .map(str::trim)
        .filter(|key| !key.is_empty())
}

/// Architecture label shared by the release feed and diagnostics.
pub(crate) fn release_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        arch => arch,
    }
}

fn release_format() -> &'static str {
    match std::env::consts::OS {
        "macos" => "dmg",
        // Matches the `format` field `xtask release latest-json` emits for the
        // per-arch MSIs, which gpui-updater applies via its staged msiexec flow.
        "windows" => "msi",
        _ => "tar.gz",
    }
}

/// Sparkle always offers the appcast's untagged items, the stable releases.
fn load_sparkle(channel: UpdateChannel) -> Option<SparkleDriver> {
    // Settings → Updates offers "Restart to Update" itself, so Sparkle prompts
    // for nothing once an update is staged; it still installs on quit.
    let mut options = SparkleOptions::new().staged_updates(StagedUpdatePolicy::HostRelaunches);
    if channel != UpdateChannel::Stable {
        options = options.channel(channel.as_str());
    }
    SparkleDriver::load(options).unwrap_or_else(|error| {
        tracing::warn!(%error, "Sparkle is embedded but cannot run; updating through the built-in engine");
        None
    })
}

/// Call once from the GPUI `run` closure, on the main thread (Sparkle requires
/// it).
pub fn install(cx: &mut App, settings: &AppSettings) {
    let channel = followed_channel(Some(settings));
    tracing::info!(channel = channel.as_str(), "update channel");
    cx.set_global(ChannelInUse(channel));
    let updater = cx.new(|cx| match load_sparkle(channel) {
        Some(sparkle) => Updater::with_driver(sparkle, cx),
        None => engine_updater(channel, cx),
    });
    with_sparkle(&updater, cx, |sparkle| {
        if sparkle.automatically_checks_for_updates() == Some(true) {
            sparkle.set_automatically_checks_for_updates(false);
        }
        mirror_auto_install(sparkle, settings.auto_install_updates);
    });

    let observer = follow_updates(&updater, cx);
    cx.set_global(observer);

    if settings.check_for_updates {
        start_background_check(&updater, settings.auto_install_updates, cx);
    }
    cx.set_global(SharedUpdater(updater));
}

/// Reads the setting live, so toggling it at runtime — or a later manual check —
/// is honoured.
fn follow_updates(updater: &Entity<Updater>, cx: &mut App) -> UpdaterObserver {
    let on_status = cx.observe(updater, |updater, cx| {
        let Some(auto_install) =
            AppState::try_read(cx).map(|state| state.app_settings().auto_install_updates)
        else {
            return;
        };
        if updater.read(cx).is_driver_backed() {
            adopt_sparkle_auto_install(&updater, auto_install, cx);
        } else if auto_install {
            download_found_update(&updater, cx);
        }
    });
    // A check can finish before the probe does.
    let waiting = updater.downgrade();
    let on_installation = cx.observe_global::<Installation>(move |cx| {
        let auto_install =
            AppState::try_read(cx).is_some_and(|state| state.app_settings().auto_install_updates);
        if let Some(updater) = waiting.upgrade()
            && auto_install
            && !updater.read(cx).is_driver_backed()
        {
            download_found_update(&updater, cx);
        }
    });
    UpdaterObserver([on_status, on_installation])
}

/// Installs on quit, never mid-session. Sparkle does this on its own.
fn download_found_update(updater: &Entity<Updater>, cx: &mut App) {
    if matches!(updater.read(cx).status(), UpdateStatus::Available(_)) {
        download_update(updater, cx);
    }
}

/// The shared updater entity, if [`install`] has run.
pub fn shared(cx: &App) -> Option<Entity<Updater>> {
    cx.try_global::<SharedUpdater>().map(|g| g.0.clone())
}

/// Does nothing on a portable Windows copy. Its update is the MSI, which
/// installs a second copy and leaves this one old (#2298), so Settings →
/// Updates offers [`portable_zip_url`] there.
pub(crate) fn download_update(updater: &Entity<Updater>, cx: &mut App) {
    if cx.global::<Installation>().installs_updates() {
        updater.update(cx, Updater::download_and_install_on_quit);
    }
}

/// The engine is offered the MSI. The release workflow publishes the portable
/// ZIP beside it, under the same name.
pub(crate) fn portable_zip_url(release: &Release) -> Option<String> {
    let stem = release.asset.url.strip_suffix(".msi")?;
    Some(format!("{stem}.zip"))
}

pub(crate) fn check_in_background(cx: &mut App) {
    let Some(updater) = shared(cx) else {
        return;
    };
    let auto_install =
        AppState::try_read(cx).is_some_and(|state| state.app_settings().auto_install_updates);
    start_background_check(&updater, auto_install, cx);
}

fn start_background_check(updater: &Entity<Updater>, auto_install: bool, cx: &mut App) {
    let checked_by_sparkle = with_sparkle(updater, cx, |sparkle| {
        if auto_install {
            // With automatic downloads mirrored on, a found update downloads and stages
            // without any window.
            sparkle.check_in_background();
        } else {
            sparkle.check_for_update_information();
        }
    });
    if checked_by_sparkle.is_none() {
        // The engine's check is silent; the observer installed by `install`
        // downloads what it finds when the user opted in.
        updater.update(cx, Updater::check);
    }
}

/// Sparkle is written first: were it still holding the old value when an
/// updater notification arrives, the observer would adopt that value back. The
/// value the config retains is mirrored once more after the commit, so a
/// refused save takes Sparkle back with it.
pub(crate) fn set_auto_install_updates(enabled: bool, cx: &mut App) {
    let updater = shared(cx);
    if let Some(updater) = &updater {
        with_sparkle(updater, cx, |sparkle| {
            mirror_auto_install(sparkle, enabled);
        });
    }
    AppState::apply(cx, |state| state.commit_auto_install_updates(enabled));
    if let Some(updater) = &updater {
        mirror_retained_auto_install(updater, cx);
    }
}

/// `None` when the engine runs `updater`.
fn with_sparkle<R>(
    updater: &Entity<Updater>,
    cx: &mut App,
    f: impl FnOnce(&SparkleDriver) -> R,
) -> Option<R> {
    updater.update(cx, |updater, _| {
        updater.driver_mut::<SparkleDriver>().as_deref().map(f)
    })
}

/// Sparkle persists every write in the user defaults.
fn mirror_auto_install(sparkle: &SparkleDriver, enabled: bool) {
    if sparkle.automatically_downloads_updates() != Some(enabled) {
        sparkle.set_automatically_downloads_updates(enabled);
    }
}

/// A save the config refuses — `config.toml` changed on disk, or it cannot be
/// written — restores the previous value, and Sparkle must not keep downloading
/// on its own while the config says it does not.
fn mirror_retained_auto_install(updater: &Entity<Updater>, cx: &mut App) {
    let Some(retained) =
        AppState::try_read(cx).map(|state| state.app_settings().auto_install_updates)
    else {
        return;
    };
    with_sparkle(updater, cx, |sparkle| {
        mirror_auto_install(sparkle, retained);
    });
}

/// OpenLogi writes Sparkle's value only alongside the config ([`install`],
/// [`set_auto_install_updates`]), so a difference can only have come from the
/// checkbox in Sparkle's update window.
fn adopt_sparkle_auto_install(updater: &Entity<Updater>, configured: bool, cx: &mut App) {
    let chosen =
        with_sparkle(updater, cx, SparkleDriver::automatically_downloads_updates).flatten();
    if let Some(chosen) = chosen
        && chosen != configured
    {
        AppState::apply(cx, |state| state.commit_auto_install_updates(chosen));
        mirror_retained_auto_install(updater, cx);
    }
}

/// An updater whose check finds `version`, published at `url`.
#[cfg(test)]
pub(crate) fn offering(version: &str, url: &str, cx: &mut App) -> Entity<Updater> {
    struct Offer(Release);
    impl gpui_updater::UpdateSource for Offer {
        fn fetch_latest(&self) -> gpui_updater::Result<Release> {
            Ok(self.0.clone())
        }
    }
    let name = url.rsplit('/').next().unwrap();
    let asset = gpui_updater::Asset::new(name, url, 0);
    let source = Offer(Release::new(Version::parse(version).unwrap(), asset));
    let config = EngineConfig::new(Version::new(0, 0, 1)).verification(Verification::Off);
    cx.new(|cx| Updater::new(source, config, cx))
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;
    use openlogi_core::config::Config;

    use super::*;
    use crate::platform::installation::InstallationSource;
    use crate::services::assets::AssetResolver;
    use crate::state::{ConfigPersistence, Sources};

    #[test]
    fn manifest_host_excludes_credentials_paths_and_queries() {
        for (manifest_url, host) in [
            (
                "https://updates.openlogi.org/channels/stable/latest.json",
                "updates.openlogi.org",
            ),
            (
                "https://mirror.example.org/channels/stable/latest.json",
                "mirror.example.org",
            ),
            (
                "https://user:secret@mirror.example.org:8443/latest.json?token=private#fragment",
                "mirror.example.org",
            ),
            (
                "https://mirror.example.org?token=private#fragment",
                "mirror.example.org",
            ),
            ("https://[2001:db8::1]:8443/latest.json", "[2001:db8::1]"),
        ] {
            assert_eq!(manifest_host_from_url(manifest_url).unwrap(), host);
        }
    }

    #[test]
    fn manifest_host_rejects_invalid_or_hostless_urls() {
        assert_eq!(
            manifest_host_from_url("not a URL").unwrap_err(),
            url::ParseError::RelativeUrlWithoutBase
        );
        for manifest_url in [
            "https://",
            "file:///latest.json",
            "mailto:updates@example.org",
        ] {
            assert_eq!(
                manifest_host_from_url(manifest_url).unwrap_err(),
                url::ParseError::EmptyHost
            );
        }
    }

    /// A test binary is no `.app` bundle, so it exercises the path every
    /// non-release build takes.
    #[gpui::test]
    fn without_an_embedded_sparkle_the_engine_runs_and_settings_still_commit(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            let (commands, _) = tokio::sync::mpsc::unbounded_channel();
            let state = cx.new(|_| {
                AppState::new(Sources::in_memory(
                    Config::default(),
                    &AssetResolver::new(),
                    commands,
                ))
            });
            AppState::set_global(state, cx);
            let settings = AppState::try_read(cx).unwrap().app_settings().clone();
            assert!(!settings.check_for_updates, "no check may run in this test");
            install(cx, &settings);

            let updater = shared(cx).unwrap();
            assert!(!updater.read(cx).is_driver_backed());
            assert!(with_sparkle(&updater, cx, |_| ()).is_none());

            for enabled in [true, false] {
                set_auto_install_updates(enabled, cx);
                assert_eq!(
                    AppState::try_read(cx)
                        .unwrap()
                        .app_settings()
                        .auto_install_updates,
                    enabled
                );
            }
        });
    }

    #[gpui::test]
    fn a_picked_channel_commits_and_applies_at_the_next_launch(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (commands, _) = tokio::sync::mpsc::unbounded_channel();
            let state = cx.new(|_| {
                AppState::new(Sources::in_memory(
                    Config::default(),
                    &AssetResolver::new(),
                    commands,
                ))
            });
            AppState::set_global(state, cx);
            let settings = AppState::try_read(cx).unwrap().app_settings().clone();
            assert!(!settings.check_for_updates, "no check may run in this test");
            assert_eq!(settings.update_channel, None);
            let launched = followed_channel(None);
            assert_eq!(channel_in_use(cx), launched);
            install(cx, &settings);

            let picked = match launched {
                UpdateChannel::Stable => UpdateChannel::Beta,
                UpdateChannel::Beta => UpdateChannel::Stable,
            };
            AppState::apply(cx, |state| state.commit_update_channel(picked));
            let committed = AppState::try_read(cx).unwrap().app_settings().clone();
            assert_eq!(committed.update_channel, Some(picked));
            assert_eq!(followed_channel(Some(&committed)), picked);
            assert_eq!(channel_in_use(cx), launched);
            assert_eq!(
                crate::services::diagnostics::collect(cx).app.update_channel,
                Some(launched),
                "the report names the channel the updater uses, not the pending pick"
            );
        });
    }

    const MSI: &str = "https://127.0.0.1:9/releases/v9.0.0/OpenLogi-v9.0.0-windows-x86_64.msi";

    /// Opted in to automatic updates, with version 9.0.0 found.
    fn found_update(installation: Installation, cx: &mut TestAppContext) -> Entity<Updater> {
        let updater = cx.update(|cx| {
            let (commands, _) = tokio::sync::mpsc::unbounded_channel();
            let state = cx.new(|_| {
                AppState::new(Sources::in_memory(
                    Config::default(),
                    &AssetResolver::new(),
                    commands,
                ))
            });
            AppState::set_global(state, cx);
            AppState::apply(cx, |state| state.commit_auto_install_updates(true));
            cx.set_global(installation);
            let updater = offering("9.0.0", MSI, cx);
            let observer = follow_updates(&updater, cx);
            cx.set_global(observer);
            updater.update(cx, Updater::check);
            updater
        });
        cx.run_until_parked();
        updater
    }

    /// Its update is an MSI that installs a second copy (#2298).
    #[gpui::test]
    fn a_portable_copy_never_downloads_the_msi(cx: &mut TestAppContext) {
        let portable = Installation::Detected(InstallationSource::WindowsPortable);
        let updater = found_update(portable, cx);
        cx.update(|cx| {
            download_update(&updater, cx);
            assert!(matches!(
                updater.read(cx).status(),
                UpdateStatus::Available(_)
            ));
        });
    }

    #[gpui::test]
    fn an_update_found_before_the_probe_waits_for_it(cx: &mut TestAppContext) {
        let updater = found_update(Installation::Detecting, cx);
        cx.update(|cx| {
            assert!(matches!(
                updater.read(cx).status(),
                UpdateStatus::Available(_)
            ));
            cx.set_global(Installation::Detected(InstallationSource::WindowsMsi));
        });
        cx.update(|cx| {
            assert!(matches!(
                updater.read(cx).status(),
                UpdateStatus::Downloading { .. }
            ));
        });
    }

    #[test]
    fn the_portable_zip_is_published_beside_the_msi() {
        let release =
            |url: &str| Release::new(Version::new(9, 0, 0), gpui_updater::Asset::new("", url, 0));
        assert_eq!(
            portable_zip_url(&release(MSI)).as_deref(),
            Some("https://127.0.0.1:9/releases/v9.0.0/OpenLogi-v9.0.0-windows-x86_64.zip")
        );
        assert_eq!(
            portable_zip_url(&release("https://127.0.0.1:9/a.dmg")),
            None
        );
    }

    /// The retained value is what `set_auto_install_updates` mirrors into Sparkle
    /// afterwards.
    #[gpui::test]
    fn a_refused_save_keeps_the_configured_auto_install(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (commands, _) = tokio::sync::mpsc::unbounded_channel();
            let resolver = AssetResolver::new();
            let state = cx.new(|_| {
                AppState::new(Sources {
                    persistence: ConfigPersistence::ReadOnly("read-only".into()),
                    ..Sources::in_memory(Config::default(), &resolver, commands)
                })
            });
            AppState::set_global(state, cx);
            let settings = AppState::try_read(cx).unwrap().app_settings().clone();
            assert!(!settings.check_for_updates, "no check may run in this test");
            install(cx, &settings);

            let configured = settings.auto_install_updates;
            set_auto_install_updates(!configured, cx);
            assert_eq!(
                AppState::try_read(cx)
                    .unwrap()
                    .app_settings()
                    .auto_install_updates,
                configured
            );
        });
    }
}
