//! Supervision of the warm Actions Ring overlay helper.
//!
//! The helper owns no device state and exits harmlessly when its binary is not
//! packaged. Keeping it warm removes process-start latency from panel presses.
//!
//! Exactly one overlay may exist, and it belongs to one agent run. Both halves
//! are enforced by the `succession` crate: this supervisor waits while the role
//! is filled by its own child, and evicts a tenant left behind by a previous
//! agent — which is what stops an orphaned overlay from wedging its
//! replacement out of the lock forever (#621, #644). The run token travels to
//! the child in the environment, so a helper started by a previous agent is
//! recognizable on sight rather than after a timeout.

use std::path::{Path, PathBuf};
use std::process::Command;

use openlogi_core::brand;
use openlogi_ipc::RUN_ENV;
use succession::eviction::{self, AnonymousOutcome, Policy};
use succession::supervision::{Event, Supervisor};
use succession::{Role, Run};
use tracing::{info, warn};

/// Keep Wayland available to the foreground observer, including on reconnect.
/// Only opt the helper into X11 when requested and an X display is advertised.
#[cfg(target_os = "linux")]
fn configure_overlay_display(
    command: &mut Command,
    request: Option<&std::ffi::OsStr>,
    display: Option<&std::ffi::OsStr>,
) {
    if request == Some(std::ffi::OsStr::new("1")) && display.is_some_and(|s| !s.is_empty()) {
        command
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET");
    }
}

/// Build the overlay helper command with its run token and display environment.
fn overlay_command(binary: &Path, run: Run) -> Command {
    let mut command = Command::new(binary);
    #[cfg(target_os = "linux")]
    configure_overlay_display(
        &mut command,
        std::env::var_os("OPENLOGI_OVERLAY_X11").as_deref(),
        std::env::var_os("DISPLAY").as_deref(),
    );
    command.env(RUN_ENV, run.get().to_string());
    command
}

/// Start the overlay supervisor on a dedicated thread.
pub fn spawn() {
    let Some(binary) = overlay_binary_path() else {
        warn!("Actions Ring overlay binary not found — overlay disabled");
        return;
    };
    let Ok(directory) = openlogi_core::paths::config_dir() else {
        warn!("could not resolve the config directory — overlay disabled");
        return;
    };
    let mine = Run::mint();
    let mut supervisor = Supervisor::new(Role::new(directory, "overlay"), mine);
    let result = std::thread::Builder::new()
        .name("openlogi-overlay-supervisor".into())
        .spawn(move || {
            let mut spawn = move || overlay_command(&binary, mine).spawn();
            // The anonymous verdict repeats every poll for as long as the
            // tenant lives, and answering it walks the process table. Answer
            // once per spell of anonymity and stay quiet until the role
            // changes hands.
            let mut pressed_anonymous = false;
            loop {
                if let Err(error) = supervisor.tick(&mut spawn, &mut |event| {
                    report(&event, &mut pressed_anonymous);
                }) {
                    // A role that cannot be probed is treated as free by the
                    // next tick; refusing to look again would wait forever.
                    warn!(%error, "could not read the Actions Ring overlay role");
                }
            }
        });
    if let Err(error) = result {
        warn!(%error, "could not start the Actions Ring overlay supervisor");
    }
}

/// Ask the overlay to leave, on the way out of a deliberate agent shutdown.
///
/// The helper is spawned detached and the menu-bar Quit is a `process::exit`
/// that runs no destructors, so without this the overlay outlives the agent
/// until its own give-up deadline — a minute of a stray GPUI process in
/// Activity Monitor after the user asked for everything to stop. Nothing here
/// is load-bearing: the overlay leaves either way, so the policy is tuned for a
/// Quit that still feels instant rather than for a guaranteed exit.
///
/// Only the tray platforms have a deliberate shutdown to hook. Elsewhere the
/// agent runs until something kills it, and the overlay's own deadline is all
/// there is.
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub fn evict_on_quit() {
    use std::time::Duration;

    use succession::Occupancy;

    let Ok(directory) = openlogi_core::paths::config_dir() else {
        return;
    };
    let Ok(Occupancy::HeldBy(record)) = Role::new(directory, "overlay").occupancy() else {
        return;
    };
    let outcome = eviction::evict(
        &record,
        &Policy {
            escalate_after: Some(Duration::from_millis(150)),
            deadline: Duration::from_millis(750),
            ..Policy::default()
        },
    );
    info!(?outcome, "asked the overlay to leave before exiting");
}

/// Log what the supervisor did, and evict a tenant this agent has superseded.
///
/// Eviction is the migration path: an overlay that predates the claim record
/// cannot recognize this agent as a different run, so it never yields on its
/// own. Which of the two evictions applies depends on what the tenant said
/// about itself, and neither takes a pid on faith — a record is checked
/// against the live process ([`succession::Tenant::compare`]), and a tenant
/// with no record at all is only ever recognized by the image we start the
/// overlay from.
fn report(event: &Event<'_>, pressed_anonymous: &mut bool) {
    if !matches!(event, Event::SupersededAnonymously) {
        *pressed_anonymous = false;
    }
    match *event {
        Event::Superseded(record) => {
            info!("{event}");
            match eviction::evict(record, &Policy::default()) {
                eviction::Outcome::Refused(sameness) => {
                    warn!(
                        ?sameness,
                        "left the overlay alone — its pid no longer matches"
                    );
                }
                outcome => info!(?outcome, "asked the superseded overlay to leave"),
            }
        }
        // A tenant holding the role with no readable claim record: an overlay
        // from an install that predates the record, or one whose publish
        // failed. Nothing identifies it, so `succession` falls back on the
        // image we start the overlay from and refuses unless exactly one
        // process matches — otherwise the role stays wedged for as long as
        // that process lives and the Actions Ring never comes up (#842).
        Event::SupersededAnonymously => {
            if std::mem::replace(pressed_anonymous, true) {
                tracing::debug!("{event}");
                return;
            }
            warn!("{event}");
            evict_unidentified_overlay();
        }
        Event::Occupied(_) => tracing::debug!("{event}"),
        _ => info!("{event}"),
    }
}

/// Ask an unidentified tenant to leave, trying every image our overlay could
/// be running from.
///
/// One path is not enough. A tenant started before an update runs the image
/// that install shipped, and macOS keeps reporting that path for the life of
/// the process even after the file is renamed or deleted — so the tenant most
/// in need of evicting is precisely the one whose image is not the one we
/// would launch today (#842).
fn evict_unidentified_overlay() {
    for image in overlay_images() {
        match eviction::evict_anonymous(&image, &Policy::default()) {
            // Not this image. The tenant may be running another of ours.
            AnonymousOutcome::NoCandidate => {}
            AnonymousOutcome::Ambiguous { running } => {
                warn!(
                    running,
                    image = %image.display(),
                    "several processes share this overlay image — left them alone rather \
                     than guess which one holds the role"
                );
                return;
            }
            outcome => {
                info!(
                    ?outcome,
                    image = %image.display(),
                    "asked the unidentified overlay to leave"
                );
                return;
            }
        }
    }
    warn!("no process is running any overlay image of ours — the role is held by something else");
}

/// Every path our overlay could be running from, in the order the launcher
/// prefers them.
///
/// Existence is deliberately not a filter: a process outlives the file it was
/// started from, and evicting one means recognizing the path it still reports.
/// [`overlay_binary_path`] applies the filter, because launching does need a
/// file that is there.
fn overlay_images() -> Vec<PathBuf> {
    let Ok(executable) = std::env::current_exe() else {
        return Vec::new();
    };
    let mut images = overlay_images_beside(&executable);
    images.extend(find_on_path(brand::Helper::Overlay.executable()));
    images
}

/// The layout-derived half of [`overlay_images`], taking the agent's own path
/// so the derivation can be tested against a bundle that is not this one.
fn overlay_images_beside(executable: &Path) -> Vec<PathBuf> {
    let sibling = executable.parent().map(|directory| {
        directory.join(format!(
            "{}{}",
            brand::Helper::Overlay.executable(),
            std::env::consts::EXE_SUFFIX
        ))
    });
    sibling
        .into_iter()
        .chain(bundled_overlay_images(executable))
        .collect()
}

/// Every helper bundle an agent at `executable` could have shipped with, on
/// the platform that bundles its helpers.
#[cfg(target_os = "macos")]
fn bundled_overlay_images(executable: &Path) -> Vec<PathBuf> {
    executable
        .ancestors()
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("app"))
        })
        .flat_map(|app| {
            brand::Helper::Overlay
                .executable_candidates()
                .into_iter()
                .map(move |relative| app.join(relative))
        })
        .collect()
}

#[cfg(not(target_os = "macos"))]
fn bundled_overlay_images(_executable: &Path) -> Vec<PathBuf> {
    Vec::new()
}

fn overlay_binary_path() -> Option<PathBuf> {
    overlay_images().into_iter().find(|image| image.is_file())
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|directory| directory.join(name))
            .find(|candidate| candidate.is_file())
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn overlay_command_passes_run_token() {
        let run = Run::mint();
        let command = overlay_command(Path::new("openlogi-overlay"), run);
        let run_env = command
            .get_envs()
            .find_map(|(k, v)| (k == RUN_ENV).then_some(v));
        assert_eq!(
            run_env,
            Some(Some(std::ffi::OsStr::new(&run.get().to_string())))
        );
    }

    /// The tenant that wedges the role is one started before an update, and
    /// after the helpers were renamed its image is a path that no longer
    /// exists. macOS keeps reporting that path for the life of the process, so
    /// dropping absent paths here would leave exactly that tenant
    /// unrecognizable (#842).
    #[test]
    #[cfg(target_os = "macos")]
    fn eviction_candidates_include_images_that_are_no_longer_installed() {
        let agent = Path::new(
            "/Applications/OpenLogi.app/Contents/Library/LoginItems/OpenLogi Agent.app/Contents/MacOS/openlogi-agent",
        );
        let legacy = Path::new(
            "/Applications/OpenLogi.app/Contents/Library/LoginItems/OpenLogiOverlay.app/Contents/MacOS/openlogi-overlay",
        );
        assert!(
            !legacy.exists(),
            "this test only means something while that path is absent"
        );

        let images = overlay_images_beside(agent);
        assert!(
            images.iter().any(|image| image == legacy),
            "the pre-rename image must stay a candidate: {images:?}"
        );
    }

    #[test]
    fn path_search_returns_none_for_an_impossible_name() {
        assert_eq!(
            find_on_path("openlogi-overlay-this-file-does-not-exist"),
            None
        );
    }

    #[test]
    fn nested_overlay_path_has_expected_layout() {
        let outer = Path::new("/Applications/OpenLogi.app");
        assert_eq!(
            outer.join(
                "Contents/Library/LoginItems/OpenLogi Overlay.app/Contents/MacOS/openlogi-overlay"
            ),
            Path::new(
                "/Applications/OpenLogi.app/Contents/Library/LoginItems/OpenLogi Overlay.app/Contents/MacOS/openlogi-overlay"
            )
        );
    }
}

#[cfg(test)]
#[cfg(target_os = "linux")]
mod linux_tests {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    use std::process::Command;

    use serde_json::{Value, json};

    use super::{RUN_ENV, Run, configure_overlay_display, overlay_command};

    const PROBE_STAGE_ENV: &str = "OPENLOGI_OVERLAY_ENV_PROBE_STAGE";
    const PROBE_PREFIX: &str = "OPENLOGI_OVERLAY_ENV_PROBE:";

    struct AgentEnvSpec<'a> {
        wayland_display: Option<&'a str>,
        wayland_socket: Option<&'a str>,
        display: Option<&'a str>,
        hyprland_signature: Option<&'a str>,
        overlay_x11: Option<&'a str>,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct OverlayEnvReport {
        agent_wayland_display: Option<String>,
        agent_wayland_socket: Option<String>,
        child_wayland_display: Option<String>,
        child_wayland_socket: Option<String>,
        child_display: Option<String>,
        child_hyprland_signature: Option<String>,
        child_run_token: Option<String>,
        expected_run_token: String,
    }

    fn set_or_remove_env(command: &mut Command, key: &str, value: Option<&str>) {
        if let Some(value) = value {
            command.env(key, value);
        } else {
            command.env_remove(key);
        }
    }

    fn parse_probe_json(stdout: &[u8]) -> Value {
        let text = String::from_utf8_lossy(stdout);
        let payload = text
            .lines()
            .find_map(|line| line.strip_prefix(PROBE_PREFIX))
            .unwrap_or_else(|| panic!("missing probe line in stdout:\n{text}"));
        serde_json::from_str(payload).expect("valid probe JSON")
    }

    fn field_opt_string(value: &Value, key: &str) -> Option<String> {
        value[key].as_str().map(str::to_owned)
    }

    fn run_overlay_env_scenario(
        test_name: &str,
        spec: &AgentEnvSpec<'_>,
        verify: impl FnOnce(OverlayEnvReport),
    ) {
        match std::env::var(PROBE_STAGE_ENV).ok().as_deref() {
            Some("overlay") => {
                let payload = json!({
                    "wayland_display": std::env::var("WAYLAND_DISPLAY").ok(),
                    "wayland_socket": std::env::var("WAYLAND_SOCKET").ok(),
                    "display": std::env::var("DISPLAY").ok(),
                    "hyprland_signature": std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok(),
                    "run_token": std::env::var(RUN_ENV).ok(),
                });
                println!("{PROBE_PREFIX}{payload}");
            }
            Some("agent") => {
                let exe = std::env::current_exe().expect("test executable");
                let run = Run::mint();
                let mut command = overlay_command(&exe, run);
                let output = command
                    .args(["--exact", test_name, "--nocapture"])
                    .env(PROBE_STAGE_ENV, "overlay")
                    .output()
                    .expect("spawn overlay child");
                assert!(
                    output.status.success(),
                    "overlay child failed:\nstdout:\n{}\nstderr:\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                let child = parse_probe_json(&output.stdout);
                let payload = json!({
                    "agent_wayland_display": std::env::var("WAYLAND_DISPLAY").ok(),
                    "agent_wayland_socket": std::env::var("WAYLAND_SOCKET").ok(),
                    "child_wayland_display": child["wayland_display"],
                    "child_wayland_socket": child["wayland_socket"],
                    "child_display": child["display"],
                    "child_hyprland_signature": child["hyprland_signature"],
                    "child_run_token": child["run_token"],
                    "expected_run_token": run.get().to_string(),
                });
                println!("{PROBE_PREFIX}{payload}");
            }
            None => {
                let mut agent = Command::new(std::env::current_exe().expect("test executable"));
                agent
                    .args(["--exact", test_name, "--nocapture"])
                    .env(PROBE_STAGE_ENV, "agent")
                    .env_remove(RUN_ENV);
                set_or_remove_env(&mut agent, "WAYLAND_DISPLAY", spec.wayland_display);
                set_or_remove_env(&mut agent, "WAYLAND_SOCKET", spec.wayland_socket);
                set_or_remove_env(&mut agent, "DISPLAY", spec.display);
                set_or_remove_env(
                    &mut agent,
                    "HYPRLAND_INSTANCE_SIGNATURE",
                    spec.hyprland_signature,
                );
                set_or_remove_env(&mut agent, "OPENLOGI_OVERLAY_X11", spec.overlay_x11);

                let output = agent.output().expect("spawn agent subprocess");
                assert!(
                    output.status.success(),
                    "agent subprocess failed:\nstdout:\n{}\nstderr:\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                let parsed = parse_probe_json(&output.stdout);
                verify(OverlayEnvReport {
                    agent_wayland_display: field_opt_string(&parsed, "agent_wayland_display"),
                    agent_wayland_socket: field_opt_string(&parsed, "agent_wayland_socket"),
                    child_wayland_display: field_opt_string(&parsed, "child_wayland_display"),
                    child_wayland_socket: field_opt_string(&parsed, "child_wayland_socket"),
                    child_display: field_opt_string(&parsed, "child_display"),
                    child_hyprland_signature: field_opt_string(&parsed, "child_hyprland_signature"),
                    child_run_token: field_opt_string(&parsed, "child_run_token"),
                    expected_run_token: field_opt_string(&parsed, "expected_run_token")
                        .expect("expected_run_token"),
                });
            }
            Some(other) => panic!("unexpected probe stage: {other}"),
        }
    }

    #[test]
    fn overlay_x11_requires_explicit_opt_in_and_a_display() {
        for (request, display, use_x11) in [
            (Some("1"), Some(":0"), true),
            (Some("1"), Some(":1"), true),
            (Some("1"), Some("localhost:10.0"), true),
            (None, Some(":1"), false),
            (Some(""), Some(":1"), false),
            (Some("0"), Some(":1"), false),
            (Some("false"), Some(":1"), false),
            (Some("no"), Some(":1"), false),
            (Some("off"), Some(":1"), false),
            (Some("true"), Some(":1"), false),
            (Some("TRUE"), Some(":1"), false),
            (Some("yes"), Some(":1"), false),
            (Some("on"), Some(":1"), false),
            (Some("2"), Some(":1"), false),
            (Some(" 1"), Some(":1"), false),
            (Some("1 "), Some(":1"), false),
            (Some("invalid"), Some(":1"), false),
            (Some("1"), None, false),
            (Some("1"), Some(""), false),
        ] {
            let mut command = Command::new("openlogi-overlay");
            configure_overlay_display(
                &mut command,
                request.map(OsStr::new),
                display.map(OsStr::new),
            );
            let added: Vec<_> = command
                .get_envs()
                .filter_map(|(k, v)| v.is_some().then_some(k))
                .collect();
            assert!(
                added.is_empty(),
                "request={request:?} display={display:?} should not add env vars: {added:?}"
            );
            let removed: Vec<_> = command
                .get_envs()
                .filter_map(|(k, v)| v.is_none().then_some(k))
                .collect();
            if use_x11 {
                assert_eq!(
                    removed,
                    ["WAYLAND_DISPLAY", "WAYLAND_SOCKET"],
                    "request={request:?} display={display:?}"
                );
            } else {
                assert!(
                    removed.is_empty(),
                    "request={request:?} display={display:?} unexpectedly removed {removed:?}"
                );
            }
        }
    }

    #[test]
    fn overlay_x11_rejects_non_utf8_opt_in_value() {
        let mut command = Command::new("openlogi-overlay");
        configure_overlay_display(
            &mut command,
            Some(OsStr::from_bytes(&[0xff])),
            Some(OsStr::new(":1")),
        );
        assert_eq!(command.get_envs().count(), 0);
    }

    #[test]
    fn overlay_x11_opt_in_clears_wayland_only_for_child_and_preserves_agent_wayland() {
        const TEST: &str = "overlay::linux_tests::overlay_x11_opt_in_clears_wayland_only_for_child_and_preserves_agent_wayland";
        let spec = AgentEnvSpec {
            wayland_display: Some("wayland-1"),
            wayland_socket: Some("7"),
            display: Some(":1"),
            hyprland_signature: Some("hypr-sig"),
            overlay_x11: Some("1"),
        };
        run_overlay_env_scenario(TEST, &spec, |report| {
            assert_eq!(report.agent_wayland_display.as_deref(), Some("wayland-1"));
            assert_eq!(report.agent_wayland_socket.as_deref(), Some("7"));
            assert_eq!(report.child_wayland_display, None);
            assert_eq!(report.child_wayland_socket, None);
            assert_eq!(report.child_display.as_deref(), Some(":1"));
            assert_eq!(report.child_hyprland_signature.as_deref(), Some("hypr-sig"));
            assert_eq!(
                report.child_run_token.as_deref(),
                Some(report.expected_run_token.as_str())
            );
        });
    }

    #[test]
    fn overlay_x11_opt_in_applies_without_hyprland() {
        const TEST: &str = "overlay::linux_tests::overlay_x11_opt_in_applies_without_hyprland";
        let spec = AgentEnvSpec {
            wayland_display: Some("wayland-1"),
            wayland_socket: Some("7"),
            display: Some(":0"),
            hyprland_signature: None,
            overlay_x11: Some("1"),
        };
        run_overlay_env_scenario(TEST, &spec, |report| {
            assert_eq!(report.agent_wayland_display.as_deref(), Some("wayland-1"));
            assert_eq!(report.agent_wayland_socket.as_deref(), Some("7"));
            assert_eq!(report.child_wayland_display, None);
            assert_eq!(report.child_wayland_socket, None);
            assert_eq!(report.child_display.as_deref(), Some(":0"));
            assert_eq!(report.child_hyprland_signature, None);
            assert_eq!(
                report.child_run_token.as_deref(),
                Some(report.expected_run_token.as_str())
            );
        });
    }

    #[test]
    fn hyprland_without_opt_in_keeps_native_wayland_for_overlay() {
        const TEST: &str =
            "overlay::linux_tests::hyprland_without_opt_in_keeps_native_wayland_for_overlay";
        let spec = AgentEnvSpec {
            wayland_display: Some("wayland-1"),
            wayland_socket: Some("7"),
            display: Some(":1"),
            hyprland_signature: Some("hypr-sig"),
            overlay_x11: None,
        };
        run_overlay_env_scenario(TEST, &spec, |report| {
            assert_eq!(report.agent_wayland_display.as_deref(), Some("wayland-1"));
            assert_eq!(report.agent_wayland_socket.as_deref(), Some("7"));
            assert_eq!(report.child_wayland_display.as_deref(), Some("wayland-1"));
            assert_eq!(report.child_wayland_socket.as_deref(), Some("7"));
            assert_eq!(report.child_display.as_deref(), Some(":1"));
            assert_eq!(report.child_hyprland_signature.as_deref(), Some("hypr-sig"));
        });
    }

    #[test]
    fn overlay_x11_non_one_values_keep_native_wayland() {
        const TEST: &str = "overlay::linux_tests::overlay_x11_non_one_values_keep_native_wayland";
        if std::env::var_os(PROBE_STAGE_ENV).is_some() {
            let dummy = AgentEnvSpec {
                wayland_display: None,
                wayland_socket: None,
                display: None,
                hyprland_signature: None,
                overlay_x11: None,
            };
            run_overlay_env_scenario(TEST, &dummy, |_| {});
            return;
        }
        for value in ["0", "false", "true", "yes", ""] {
            let spec = AgentEnvSpec {
                wayland_display: Some("wayland-1"),
                wayland_socket: Some("7"),
                display: Some(":1"),
                hyprland_signature: Some("hypr-sig"),
                overlay_x11: Some(value),
            };
            run_overlay_env_scenario(TEST, &spec, |report| {
                assert_eq!(
                    report.child_wayland_display.as_deref(),
                    Some("wayland-1"),
                    "OPENLOGI_OVERLAY_X11={value:?} must not clear WAYLAND_DISPLAY"
                );
                assert_eq!(
                    report.child_wayland_socket.as_deref(),
                    Some("7"),
                    "OPENLOGI_OVERLAY_X11={value:?} must not clear WAYLAND_SOCKET"
                );
                assert_eq!(report.agent_wayland_display.as_deref(), Some("wayland-1"));
                assert_eq!(report.agent_wayland_socket.as_deref(), Some("7"));
            });
        }
    }

    #[test]
    fn overlay_x11_without_x_display_keeps_native_wayland() {
        const TEST: &str =
            "overlay::linux_tests::overlay_x11_without_x_display_keeps_native_wayland";
        if std::env::var_os(PROBE_STAGE_ENV).is_some() {
            let dummy = AgentEnvSpec {
                wayland_display: None,
                wayland_socket: None,
                display: None,
                hyprland_signature: None,
                overlay_x11: None,
            };
            run_overlay_env_scenario(TEST, &dummy, |_| {});
            return;
        }
        for display in [None, Some("")] {
            let spec = AgentEnvSpec {
                wayland_display: Some("wayland-1"),
                wayland_socket: Some("7"),
                display,
                hyprland_signature: Some("hypr-sig"),
                overlay_x11: Some("1"),
            };
            run_overlay_env_scenario(TEST, &spec, |report| {
                assert_eq!(
                    report.child_wayland_display.as_deref(),
                    Some("wayland-1"),
                    "DISPLAY={display:?} must not clear WAYLAND_DISPLAY"
                );
                assert_eq!(
                    report.child_wayland_socket.as_deref(),
                    Some("7"),
                    "DISPLAY={display:?} must not clear WAYLAND_SOCKET"
                );
                assert_eq!(report.child_display.as_deref(), display);
                assert_eq!(report.agent_wayland_display.as_deref(), Some("wayland-1"));
                assert_eq!(report.agent_wayland_socket.as_deref(), Some("7"));
            });
        }
    }
}
