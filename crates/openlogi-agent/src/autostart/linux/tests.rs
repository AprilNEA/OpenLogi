//! Tests for Linux systemd unit ownership and autostart reconciliation.

use std::io;
use std::path::{Path, PathBuf};

use super::*;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;

/// The shipped unit's name, as packaging installs it and users enable it.
const UNIT_NAME: &str = "openlogi-agent.service";

/// The shipped XDG autostart entry's name, as earlier versions wrote it.
const AUTOSTART_ENTRY_NAME: &str = "openlogi-agent.desktop";

fn production() -> UnitSpec {
    UnitSpec::new(Profile::Production)
}

fn dev() -> UnitSpec {
    UnitSpec::new(Profile::Dev)
}

#[test]
fn rendered_unit_targets_agent_and_restarts_on_failure() {
    let body = production().render("/usr/bin/openlogi-agent");
    assert!(body.contains("ExecStart=/usr/bin/openlogi-agent"));
    assert!(body.contains("Restart=on-failure"));
    assert!(body.contains("WantedBy=graphical-session.target"));
    assert!(!body.contains("--minimized"));
}

#[test]
fn rendered_unit_is_valid_ini_with_all_three_sections() {
    let body = production().render("/usr/bin/openlogi-agent");
    assert!(body.contains("[Unit]"));
    assert!(body.contains("[Service]"));
    assert!(body.contains("[Install]"));
}

#[test]
fn escape_systemd_exec_doubles_percent() {
    assert_eq!(
        escape_systemd_exec("/home/user%20/bin/openlogi-agent"),
        "/home/user%%20/bin/openlogi-agent"
    );
}

#[test]
fn escape_systemd_exec_quotes_path_with_spaces() {
    let result = escape_systemd_exec("/home/my user/bin/openlogi-agent");
    assert_eq!(result, "\"/home/my user/bin/openlogi-agent\"");
}

#[test]
fn escape_systemd_exec_quotes_and_doubles_percent_with_spaces() {
    let result = escape_systemd_exec("/home/my%20 user/openlogi-agent");
    assert_eq!(result, "\"/home/my%%20 user/openlogi-agent\"");
}

#[test]
fn escape_systemd_exec_doubles_dollar() {
    assert_eq!(
        escape_systemd_exec("/opt/release$1/bin/openlogi-agent"),
        "/opt/release$$1/bin/openlogi-agent"
    );
}

#[test]
fn escape_systemd_exec_plain_path_unchanged() {
    let path = "/usr/local/bin/openlogi-agent";
    assert_eq!(escape_systemd_exec(path), path);
}

#[test]
fn systemctl_arguments_render_as_a_command_suffix() {
    assert_eq!(
        SystemctlArgsDisplay(&["enable", UNIT_NAME]).to_string(),
        "enable openlogi-agent.service"
    );
}

#[test]
fn unit_path_uses_home_fallback() {
    // When XDG_CONFIG_HOME is unset (or relative), falls back to $HOME/.config.
    // We can't mutate global env safely in a parallel test suite, so we test
    // the logic indirectly: the path must end in this profile's unit name.
    let path = generated_unit_path().expect("generated_unit_path resolves with a valid HOME");
    assert!(path.ends_with(UnitSpec::current().name()));
    assert!(path.to_string_lossy().contains("systemd/user"));
}

/// The generated unit must sit in the data tier, which systemd ranks below
/// the user's own config directory. Writing to the config tier is the bug
/// this addresses: it outranks everything and cannot be overridden.
#[test]
fn generated_unit_lives_below_the_user_config_tier() {
    let generated = generated_unit_path().expect("generated path resolves");
    let legacy = legacy_unit_path().expect("legacy path resolves");
    let config_home = openlogi_core::paths::xdg_config_home().expect("config home resolves");

    assert!(
        !generated.starts_with(&config_home),
        "{}",
        generated.display()
    );
    assert!(legacy.starts_with(&config_home), "{}", legacy.display());
    assert_ne!(generated, legacy);
}

#[test]
fn a_rendered_unit_is_recognised_as_ours_for_any_executable() {
    for exe in [
        "/usr/bin/openlogi-agent",
        "/usr/local/bin/openlogi-agent",
        "/home/dev/OpenLogi/target/debug/openlogi-agent",
    ] {
        assert!(
            production().is_generated(&production().render(exe)),
            "{exe} should round-trip"
        );
    }
}

/// The escaped forms are the reason [`UnitSpec::render_with_exec`] exists: a
/// naive check that re-escapes the parsed value turns `%%` into `%%%%` and
/// fails to recognise a unit this app wrote.
#[test]
fn a_rendered_unit_is_recognised_as_ours_when_the_path_needs_escaping() {
    for exe in [
        "/opt/100%/bin/openlogi-agent",
        "/opt/release$1/bin/openlogi-agent",
        "/home/a b/openlogi-agent",
    ] {
        assert!(
            production().is_generated(&production().render(exe)),
            "{exe} should round-trip"
        );
    }
}

#[test]
fn a_hand_edited_unit_is_not_ours() {
    let base = production().render("/usr/bin/openlogi-agent");

    let with_extra = base.replace(
        "Restart=on-failure",
        "Environment=RUST_LOG=debug\nRestart=on-failure",
    );
    assert!(
        !production().is_generated(&with_extra),
        "an added directive is theirs"
    );

    let changed = base.replace("RestartSec=5", "RestartSec=1");
    assert!(
        !production().is_generated(&changed),
        "a changed value is theirs"
    );

    let removed = base.replace("After=graphical-session.target\n", "");
    assert!(
        !production().is_generated(&removed),
        "a dropped directive is theirs"
    );

    assert!(
        !production().is_generated(""),
        "an empty file has no ExecStart"
    );
    assert!(
        !production().is_generated("[Service]\nExecStart=/bin/true\n"),
        "an unrelated unit is theirs"
    );
}

/// Two `ExecStart` lines is not a shape the renderer can emit, so such a
/// file is the user's however much of it looks familiar.
#[test]
fn a_unit_with_two_exec_starts_is_not_ours() {
    let doubled = production().render("/usr/bin/openlogi-agent").replace(
        "Restart=on-failure",
        "ExecStart=/bin/true\nRestart=on-failure",
    );
    assert_eq!(exec_start_value(&doubled), None);
    assert!(!production().is_generated(&doubled));
}

#[test]
fn exec_start_value_is_returned_still_escaped() {
    let unit = production().render("/opt/100%/bin/openlogi-agent");
    assert_eq!(
        exec_start_value(&unit),
        Some("/opt/100%%/bin/openlogi-agent")
    );
}

#[test]
fn unescaping_inverts_the_escaping() {
    for exe in [
        "/usr/bin/openlogi-agent",
        "/opt/100%/bin/openlogi-agent",
        "/opt/release$1/bin/openlogi-agent",
        "/home/a b/openlogi-agent",
        "/home/quote\"odd/openlogi-agent",
    ] {
        assert_eq!(unescape_systemd_exec(&escape_systemd_exec(exe)), exe);
    }
}

/// A packaged unit may carry arguments; only the program is compared.
#[test]
fn unescaping_drops_arguments() {
    assert_eq!(
        unescape_systemd_exec("/usr/bin/openlogi-agent --verbose"),
        "/usr/bin/openlogi-agent"
    );
    assert_eq!(
        unescape_systemd_exec("\"/home/a b/openlogi-agent\" --verbose"),
        "/home/a b/openlogi-agent"
    );
}

#[test]
fn same_executable_compares_missing_paths_literally() {
    assert!(same_executable(
        Path::new("/nonexistent/openlogi-agent"),
        Path::new("/nonexistent/openlogi-agent")
    ));
    assert!(!same_executable(
        Path::new("/nonexistent/a"),
        Path::new("/nonexistent/b")
    ));
}

/// `/usr/bin` is a symlink into `/usr` on merged-`/usr` systems, so the
/// comparison has to resolve both sides rather than match strings.
#[test]
fn same_executable_resolves_symlinks() {
    let dir = std::env::temp_dir().join(format!("openlogi-unit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let target = dir.join("openlogi-agent");
    std::fs::write(&target, b"#!/bin/sh\n").expect("write target");
    let link = dir.join("linked-agent");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");

    assert!(same_executable(&link, &target));
    std::fs::remove_dir_all(&dir).ok();
}

/// The packaged-unit probe must not match a unit describing some other
/// binary — that is exactly when a generated unit is still needed.
#[test]
fn packaged_probe_ignores_a_unit_for_another_binary() {
    let unit = production().render("/usr/bin/some-other-agent");
    let parsed = exec_start_value(&unit).map(unescape_systemd_exec);
    assert_eq!(parsed.as_deref(), Some("/usr/bin/some-other-agent"));
    assert!(!same_executable(
        Path::new("/usr/bin/some-other-agent"),
        Path::new("/usr/bin/openlogi-agent")
    ));
}

/// A unit this app did not render is never overwritten or deleted, at either
/// user-writable tier. The same round-trip check gates the config-tier
/// migration, the data-tier delete, and the decision to leave a file alone.
#[test]
fn a_unit_this_app_did_not_render_is_not_ours() {
    let ours = production().render("/usr/bin/openlogi-agent");
    assert!(
        production().is_generated(&ours),
        "our own rendering is not the user's"
    );

    let theirs = ours.replace(
        "Restart=on-failure",
        "Environment=RUST_LOG=debug\nRestart=on-failure",
    );
    assert!(
        !production().is_generated(&theirs),
        "an edited unit belongs to whoever wrote it"
    );
}

/// Earlier versions wrote this exact template; a byte that changes here turns
/// every unit they left behind into "not ours", stranding it in place.
#[test]
fn the_production_template_is_unchanged() {
    assert_eq!(
        production().render("/usr/bin/openlogi-agent"),
        "[Unit]\n\
         Description=OpenLogi background agent (Logitech HID++ device control)\n\
         After=graphical-session.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart=/usr/bin/openlogi-agent\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         \n\
         [Install]\n\
         WantedBy=graphical-session.target\n"
    );
}

/// A dev unit started at login has nothing but its environment to tell the
/// agent which profile it belongs to; without it the dev binary would run
/// against the shipped agent's config, socket, and unit.
#[test]
fn a_dev_unit_has_its_own_name_and_pins_the_dev_profile() {
    let unit = dev();
    assert_eq!(unit.name(), "openlogi-agent-dev.service");
    let body = unit.render("/home/dev/OpenLogi/target/debug/openlogi-agent");
    assert!(
        body.contains("\nEnvironment=OPENLOGI_PROFILE=dev\n"),
        "{body}"
    );
    assert!(
        !production()
            .render("/usr/bin/openlogi-agent")
            .contains("Environment=")
    );
}

/// Each profile claims only what it rendered itself, for any executable path,
/// escaped or not.
#[test]
fn each_profile_recognises_only_its_own_rendering() {
    for exe in [
        "/home/dev/OpenLogi/target/debug/openlogi-agent",
        "/opt/100%/bin/openlogi-agent",
        "/home/a b/openlogi-agent",
    ] {
        assert!(dev().is_generated(&dev().render(exe)), "{exe}");
        assert!(!dev().is_generated(&production().render(exe)), "{exe}");
        assert!(!production().is_generated(&dev().render(exe)), "{exe}");
    }
}

/// A packaged unit launching the very binary a dev agent runs from still
/// carries the shipped name; the dev lookup must not adopt and enable it.
#[test]
fn a_dev_agent_never_adopts_the_packaged_unit() {
    let dir = TempDir::new("dev-packaged");
    let system = dir.path("system");
    std::fs::create_dir_all(&system).expect("system dir");
    let ours = std::env::current_exe().expect("current exe");
    std::fs::write(
        system.join(UNIT_NAME),
        production().render(&ours.to_string_lossy()),
    )
    .expect("packaged unit");

    let dirs = [system.clone()];
    assert_eq!(
        packaged_unit_in(&dirs, UNIT_NAME, &ours),
        Some(system.join(UNIT_NAME))
    );
    assert_eq!(packaged_unit_in(&dirs, dev().name(), &ours), None);
}

/// The marker is what distinguishes an enablement this app made from one the
/// documented `systemctl --user enable --now` step made. It lives beside the
/// config, not among the units, so it cannot collide with a unit file.
#[test]
fn the_enablement_marker_sits_outside_the_unit_directories() {
    let marker = enablement_marker_path().expect("marker path resolves");
    let generated = generated_unit_path().expect("generated path resolves");
    let legacy = legacy_unit_path().expect("legacy path resolves");

    assert_ne!(marker, generated);
    assert_ne!(marker, legacy);
    assert_ne!(
        marker.parent(),
        generated.parent(),
        "the marker must not share a directory with the generated unit"
    );
    assert!(!marker.to_string_lossy().contains("systemd/user"));
}

/// Scratch directory for tests that need real files. Removed on drop so a
/// failing assertion cannot leave state behind for the next run.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "openlogi-launch-agent-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
struct RestoreDirMode<'a>(&'a Path, u32);

#[cfg(unix)]
impl Drop for RestoreDirMode<'_> {
    fn drop(&mut self) {
        if let Ok(meta) = std::fs::metadata(self.0) {
            let mut perms = meta.permissions();
            perms.set_mode(self.1);
            let _ = std::fs::set_permissions(self.0, perms);
        }
    }
}

/// A claim held from an earlier reconcile must survive a transient enable
/// failure — no session bus yet at login, say. Dropping it would leave an
/// enablement this app owns with nothing able to withdraw it, so `Launch at
/// login: off` would never turn autostart back off.
#[test]
fn a_held_claim_survives_a_failed_re_enable() {
    let dir = TempDir::new("held-claim");
    let marker = dir.path("autostart.enabled");
    std::fs::write(&marker, b"").expect("pre-existing claim");

    enable_unit_with(&marker, || false);

    assert!(
        marker.exists(),
        "a claim from an earlier reconcile must not be dropped by a failed enable"
    );
}

/// A claim created by this call is rolled back when the enable fails, so no
/// marker outlives an enablement that never happened.
#[test]
fn a_claim_made_now_is_rolled_back_when_enable_fails() {
    let dir = TempDir::new("fresh-claim");
    let marker = dir.path("autostart.enabled");

    enable_unit_with(&marker, || false);

    assert!(
        !marker.exists(),
        "a claim this call created must not outlive a failed enable"
    );
}

#[test]
fn a_claim_is_kept_when_enable_succeeds() {
    let dir = TempDir::new("ok-claim");
    let marker = dir.path("autostart.enabled");

    enable_unit_with(&marker, || true);
    assert!(marker.exists(), "a successful enable is recorded");

    // A second reconcile finds the claim already held and keeps it.
    enable_unit_with(&marker, || true);
    assert!(marker.exists());
}

#[test]
fn recording_reports_whether_the_claim_is_new() {
    let dir = TempDir::new("record");
    let marker = dir.path("nested/autostart.enabled");

    assert!(
        record_enablement_at(&marker).expect("first claim"),
        "the first call creates the claim"
    );
    assert!(
        !record_enablement_at(&marker).expect("second claim"),
        "a claim already held is not created again"
    );
}

/// Callers racing for a missing marker must not all be told they created it:
/// the rollback trusts that answer, and two "yes"es let one caller's failed
/// enable withdraw the claim the other still holds.
#[test]
fn exactly_one_racer_creates_the_claim() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    const RACERS: usize = 8;
    let dir = TempDir::new("racing-claim");
    let marker = dir.path("autostart.enabled");
    let start = Arc::new(Barrier::new(RACERS));

    let racers: Vec<_> = (0..RACERS)
        .map(|_| {
            let start = Arc::clone(&start);
            let marker = marker.clone();
            thread::spawn(move || {
                start.wait();
                record_enablement_at(&marker).expect("claim")
            })
        })
        .collect();
    let created = racers
        .into_iter()
        .map(|racer| racer.join().expect("racer panicked"))
        .filter(|&created| created)
        .count();

    assert_eq!(
        created, 1,
        "the claim must be created by exactly one caller"
    );
    assert!(marker.exists());
}

/// systemd resolves a unit name to the highest-precedence file that exists, so
/// a lower entry must never be matched past a higher one naming a different
/// executable — enabling on the strength of a shadowed entry would start a
/// binary this app never verified.
#[test]
fn only_the_effective_system_unit_is_considered() {
    let dir = TempDir::new("precedence");
    let high = dir.path("high");
    let low = dir.path("low");
    std::fs::create_dir_all(&high).expect("high dir");
    std::fs::create_dir_all(&low).expect("low dir");

    let ours = std::env::current_exe().expect("current exe");
    std::fs::write(
        low.join(UNIT_NAME),
        production().render(&ours.to_string_lossy()),
    )
    .expect("low unit");

    let dirs = [high.clone(), low.clone()];

    // Only the lower entry exists: it is the effective unit, and it matches.
    assert_eq!(
        packaged_unit_in(&dirs, UNIT_NAME, &ours).as_deref(),
        Some(low.join(UNIT_NAME).as_path()),
        "the sole existing unit is the effective one"
    );

    // A higher-precedence unit for a different binary now shadows it.
    std::fs::write(
        high.join(UNIT_NAME),
        production().render("/usr/bin/some-other-agent"),
    )
    .expect("high unit");
    assert_eq!(
        packaged_unit_in(&dirs, UNIT_NAME, &ours),
        None,
        "a shadowed match must not be reported"
    );

    // The effective unit naming this binary is reported, shadowing or not.
    std::fs::write(
        high.join(UNIT_NAME),
        production().render(&ours.to_string_lossy()),
    )
    .expect("high unit rewritten");
    assert_eq!(
        packaged_unit_in(&dirs, UNIT_NAME, &ours).as_deref(),
        Some(high.join(UNIT_NAME).as_path()),
        "the highest-precedence unit is the one reported"
    );

    // A /dev/null symlink is a mask, even though its target is not a regular file.
    std::fs::remove_file(high.join(UNIT_NAME)).expect("remove high unit");
    std::os::unix::fs::symlink("/dev/null", high.join(UNIT_NAME)).expect("mask high unit");
    assert_eq!(
        packaged_unit_in(&dirs, UNIT_NAME, &ours),
        None,
        "a mask must stop lookup before the lower matching unit"
    );

    // Empty unit files are the other form of systemd mask.
    std::fs::remove_file(high.join(UNIT_NAME)).expect("remove mask symlink");
    std::fs::write(high.join(UNIT_NAME), b"").expect("empty mask");
    assert_eq!(packaged_unit_in(&dirs, UNIT_NAME, &ours), None);

    // A symlink to an actual unit remains a usable higher-precedence entry.
    std::fs::remove_file(high.join(UNIT_NAME)).expect("remove empty mask");
    std::os::unix::fs::symlink(low.join(UNIT_NAME), high.join(UNIT_NAME)).expect("link unit");
    assert_eq!(
        packaged_unit_in(&dirs, UNIT_NAME, &ours),
        Some(high.join(UNIT_NAME))
    );
}

/// The load path is environment dependent, so it is read from systemd rather
/// than assumed. Parsing keeps precedence order and ignores blank padding.
#[test]
fn the_reported_load_path_is_parsed_in_order() {
    let listing = "\
/home/u/.config/systemd/user.control
/home/u/.config/systemd/user

/etc/systemd/user
   /usr/lib/systemd/user\x20\x20\x20
";
    assert_eq!(
        parse_unit_paths(listing),
        vec![
            PathBuf::from("/home/u/.config/systemd/user.control"),
            PathBuf::from("/home/u/.config/systemd/user"),
            PathBuf::from("/etc/systemd/user"),
            PathBuf::from("/usr/lib/systemd/user"),
        ]
    );
    assert!(parse_unit_paths("").is_empty());
}

/// The two tiers this app writes to are removed, so the probe only ever sees
/// directories a unit could arrive in from somewhere else. Order survives.
#[test]
fn our_own_tiers_are_excluded_from_the_load_path() {
    let dirs = vec![
        PathBuf::from("/home/u/.config/systemd/user"),
        PathBuf::from("/etc/systemd/user"),
        PathBuf::from("/home/u/.local/share/systemd/user"),
        PathBuf::from("/home/u/.local/share/flatpak/exports/share/systemd/user"),
        PathBuf::from("/usr/lib/systemd/user"),
    ];
    let ours = [
        PathBuf::from("/home/u/.config/systemd/user"),
        PathBuf::from("/home/u/.local/share/systemd/user"),
    ];

    assert_eq!(
        exclude_dirs(dirs, &ours),
        vec![
            PathBuf::from("/etc/systemd/user"),
            PathBuf::from("/home/u/.local/share/flatpak/exports/share/systemd/user"),
            PathBuf::from("/usr/lib/systemd/user"),
        ],
        "a tier this app writes to is never treated as somebody else's"
    );
}

/// The resolved path must keep the tiers the old static list omitted — the
/// runtime directory, the session's exports — and must not contain ours.
#[test]
fn the_resolved_load_path_excludes_our_tiers() {
    let dirs = user_unit_dirs();
    assert!(!dirs.is_empty(), "the fallback alone is non-empty");

    let generated = generated_unit_path().expect("generated path");
    let legacy = legacy_unit_path().expect("legacy path");
    for ours in [generated.parent(), legacy.parent()].into_iter().flatten() {
        assert!(
            !dirs.iter().any(|dir| dir == ours),
            "{} must not be probed as a packaged tier",
            ours.display()
        );
    }
}

/// The fallback stands in when systemd cannot be asked, so it has to mirror the
/// documented load path — including the tiers a fixed list of absolute paths
/// misses. The runtime tier matters most: a unit there outranks the one this
/// app generates.
#[test]
fn the_fallback_covers_the_xdg_derived_tiers() {
    let dirs = fallback_unit_dirs();
    let has = |needle: &str| dirs.iter().any(|dir| dir == Path::new(needle));

    assert!(has("/etc/systemd/user"), "{dirs:?}");
    assert!(has("/run/systemd/user"), "{dirs:?}");
    assert!(has("/usr/lib/systemd/user"), "{dirs:?}");
    assert!(has("/usr/local/lib/systemd/user"), "{dirs:?}");

    // $XDG_DATA_DIRS defaults, appended with systemd/user.
    assert!(
        has("/usr/share/systemd/user") || std::env::var_os("XDG_DATA_DIRS").is_some(),
        "the data-dirs default must be expanded: {dirs:?}"
    );

    // The runtime tier is present whenever the session exports one.
    if std::env::var_os("XDG_RUNTIME_DIR").is_some() {
        assert!(
            dirs.iter()
                .any(|dir| dir.ends_with("systemd/user") && dir.starts_with("/run")),
            "the runtime tier outranks the generated unit and must be probed: {dirs:?}"
        );
    }
}

/// Colon-separated XDG base lists expand to one unit directory each, in order,
/// and relative entries are ignored the way systemd ignores them.
#[test]
fn xdg_base_lists_expand_in_order() {
    let mut dirs = Vec::new();
    push_xdg_dirs(&mut dirs, "OPENLOGI_TEST_UNSET_VAR", "/one:/two");
    assert_eq!(
        dirs,
        vec![
            PathBuf::from("/one/systemd/user"),
            PathBuf::from("/two/systemd/user"),
        ],
        "an unset variable falls back to the default list"
    );

    let mut dirs = Vec::new();
    push_xdg_dirs(&mut dirs, "PATH", "/unused");
    assert!(
        dirs.iter()
            .all(|dir| dir.is_absolute() && dir.ends_with("systemd/user")),
        "every expanded entry is an absolute unit directory: {dirs:?}"
    );
}

#[test]
fn rendered_xdg_autostart_starts_systemd_unit_and_is_hidden() {
    let body = production().render_xdg_autostart();
    assert!(body.contains("[Desktop Entry]"));
    assert!(body.contains("Type=Application"));
    assert!(body.contains("Exec=systemctl --user start openlogi-agent.service"));
    assert!(body.contains("X-GNOME-Autostart-enabled=true"));
    assert!(body.contains("NoDisplay=true"));
    assert!(production().is_generated_xdg_autostart(&body));
}

/// Entries earlier versions wrote must keep reading as ours, or reconcile
/// would strand them as hand-edited.
#[test]
fn production_xdg_autostart_is_the_entry_earlier_versions_wrote() {
    assert_eq!(production().autostart_entry_name(), AUTOSTART_ENTRY_NAME);
    assert_eq!(
        production().render_xdg_autostart(),
        "[Desktop Entry]\n\
        Type=Application\n\
        Name=OpenLogi Agent\n\
        Comment=Start OpenLogi background agent via systemd user service\n\
        Exec=systemctl --user start openlogi-agent.service\n\
        X-GNOME-Autostart-enabled=true\n\
        NoDisplay=true\n"
    );
}

/// A dev entry starts the dev unit under its own file name; starting the
/// shipped unit would autostart the installed agent on behalf of a dev build.
#[test]
fn dev_xdg_autostart_starts_the_dev_unit_under_its_own_name() {
    let entry = dev().render_xdg_autostart();
    assert!(entry.contains("Exec=systemctl --user start openlogi-agent-dev.service\n"));
    assert_ne!(dev().autostart_entry_name(), AUTOSTART_ENTRY_NAME);
    assert!(dev().is_generated_xdg_autostart(&entry));
    assert!(!production().is_generated_xdg_autostart(&entry));
    assert!(!dev().is_generated_xdg_autostart(&production().render_xdg_autostart()));
}

/// Counter-proof: with one template shared by both profiles, the dev reconcile
/// recognises the shipped entry as its own and deletes it.
#[test]
fn a_dev_reconcile_leaves_the_shipped_xdg_entry_alone() {
    let dir = TempDir::new("xdg-dev-vs-shipped");
    let entry = dir.path(AUTOSTART_ENTRY_NAME);
    let shipped = production().render_xdg_autostart();
    std::fs::write(&entry, &shipped).expect("write shipped entry");

    reconcile_xdg_autostart_at(&dev(), &entry, false).expect("dev disable");
    assert_eq!(
        std::fs::read_to_string(&entry).expect("shipped entry kept"),
        shipped
    );
    reconcile_xdg_autostart_at(&dev(), &entry, true).expect("dev enable");
    assert_eq!(
        std::fs::read_to_string(&entry).expect("shipped entry kept"),
        shipped
    );
}

#[test]
fn xdg_autostart_path_lives_under_xdg_config_autostart() {
    let path = xdg_autostart_path().expect("autostart path resolves");
    let config_home = openlogi_core::paths::xdg_config_home().expect("config home resolves");
    assert!(path.starts_with(&config_home), "{}", path.display());
    assert!(path.ends_with(UnitSpec::current().autostart_entry_name()));
    assert!(path.to_string_lossy().contains("autostart"));
}

#[test]
fn xdg_autostart_reconcile_writes_and_removes_generated_entry() {
    let dir = TempDir::new("xdg-autostart");
    let entry = dir.path("autostart/openlogi-agent.desktop");

    reconcile_xdg_autostart_at(&production(), &entry, true).expect("enable writes entry");
    assert_eq!(
        std::fs::read_to_string(&entry).expect("entry exists"),
        production().render_xdg_autostart()
    );
    assert!(
        staged_files(entry.parent().unwrap()).is_empty(),
        "a successful publish must not leave a staged file behind"
    );

    // Re-running while enabled is idempotent.
    reconcile_xdg_autostart_at(&production(), &entry, true).expect("re-enable is idempotent");
    assert!(entry.exists());

    reconcile_xdg_autostart_at(&production(), &entry, false)
        .expect("disable removes generated entry");
    assert!(!entry.exists());

    // Disabling again when already absent is a no-op.
    reconcile_xdg_autostart_at(&production(), &entry, false).expect("disable when absent");
    assert!(!entry.exists());
}

/// Staged `*.tmp` files left in `dir`.
fn staged_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "tmp"))
        .collect()
}

#[test]
fn xdg_autostart_staging_paths_are_unique_per_call() {
    let entry = Path::new("/tmp/autostart/openlogi-agent.desktop");
    let first = staged_xdg_autostart_path(entry);
    let second = staged_xdg_autostart_path(entry);
    assert_ne!(first, second);
    assert_eq!(first.parent(), entry.parent());
    assert!(first.extension().is_some_and(|ext| ext == "tmp"));
}

#[test]
fn xdg_autostart_repairs_interrupted_write() {
    let dir = TempDir::new("xdg-interrupted");
    let entry = dir.path("autostart/openlogi-agent.desktop");
    std::fs::create_dir_all(entry.parent().unwrap()).expect("autostart dir");
    let torn = "[Desktop Entry]\nType=Application\nName=OpenLogi Ag";
    assert!(production().is_interrupted_generated_xdg_autostart(torn));
    std::fs::write(&entry, torn).expect("write torn entry");

    reconcile_xdg_autostart_at(&production(), &entry, true).expect("enable repairs torn entry");
    assert_eq!(
        std::fs::read_to_string(&entry).expect("entry repaired"),
        production().render_xdg_autostart()
    );
}

#[test]
fn xdg_autostart_preserves_removed_trailing_directive() {
    let dir = TempDir::new("xdg-trailing-edit");
    let entry = dir.path("autostart/openlogi-agent.desktop");
    std::fs::create_dir_all(entry.parent().unwrap()).expect("autostart dir");
    let generated = production().render_xdg_autostart();
    let edited = generated
        .strip_suffix("NoDisplay=true\n")
        .expect("trim final line");
    assert!(!production().is_generated_xdg_autostart(edited));
    std::fs::write(&entry, edited).expect("write edited entry");

    reconcile_xdg_autostart_at(&production(), &entry, true)
        .expect("enable leaves hand-edited entry");
    assert_eq!(
        std::fs::read_to_string(&entry).expect("entry preserved"),
        edited,
        "reconcile while enabled must not overwrite a hand-edited entry"
    );

    reconcile_xdg_autostart_at(&production(), &entry, false)
        .expect("disable leaves hand-edited entry");
    assert_eq!(
        std::fs::read_to_string(&entry).expect("entry still present"),
        edited,
        "reconcile while disabled must not remove a hand-edited entry"
    );
}

#[test]
fn xdg_autostart_failed_publication() {
    let dir = TempDir::new("xdg-failed-publication");

    // A parent that cannot be a directory must not leave a torn file behind.
    let blocked_parent = dir.path("blocked-parent");
    std::fs::write(&blocked_parent, b"not a directory").expect("write blocker");
    let absent_target = dir.path("blocked-parent/openlogi-agent.desktop");
    assert!(!absent_target.exists());
    assert!(reconcile_xdg_autostart_at(&production(), &absent_target, true).is_err());
    assert!(!absent_target.exists());
    assert!(
        staged_files(&dir.0).is_empty(),
        "a failed publish must not leave a staged file behind"
    );

    // A present generated entry must survive a failed disable attempt.
    let keep_dir = dir.path("keep");
    std::fs::create_dir_all(&keep_dir).expect("keep dir");
    let existing = keep_dir.join(AUTOSTART_ENTRY_NAME);
    let generated = production().render_xdg_autostart();
    std::fs::write(&existing, &generated).expect("write generated entry");
    let before = std::fs::read_to_string(&existing).expect("read generated entry");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        let original = std::fs::metadata(&keep_dir)
            .expect("keep dir metadata")
            .permissions()
            .mode();
        {
            let mut perms = std::fs::metadata(&keep_dir)
                .expect("keep dir metadata")
                .permissions();
            perms.set_mode(0o555);
            std::fs::set_permissions(&keep_dir, perms).expect("seal keep dir");
            let _restore = RestoreDirMode(&keep_dir, original);
            assert!(reconcile_xdg_autostart_at(&production(), &existing, false).is_err());
            assert_eq!(
                std::fs::read_to_string(&existing).expect("entry preserved"),
                before,
                "a failed publish must not change the final file"
            );
            assert_eq!(std::fs::read_to_string(&existing).unwrap(), generated);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (&existing, &before, generated);
    }
}

#[cfg(unix)]
#[test]
fn xdg_autostart_unreadable_entry_preserved() {
    let dir = TempDir::new("xdg-unreadable");
    let entry = dir.path(AUTOSTART_ENTRY_NAME);
    let custom = "[Desktop Entry]\nType=Application\nExec=/usr/local/bin/openlogi-agent\n";
    std::fs::write(&entry, custom).expect("write custom entry");

    let mut perms = std::fs::metadata(&entry)
        .expect("entry metadata")
        .permissions();
    perms.set_mode(0o000);
    std::fs::set_permissions(&entry, perms).expect("make entry unreadable");

    let error =
        reconcile_xdg_autostart_at(&production(), &entry, true).expect_err("unreadable entry");
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);

    let mut restore = std::fs::metadata(&entry)
        .expect("entry metadata")
        .permissions();
    restore.set_mode(0o600);
    std::fs::set_permissions(&entry, restore).expect("restore entry permissions");
    assert_eq!(
        std::fs::read_to_string(&entry).expect("custom entry preserved"),
        custom
    );
}

/// Snapshot `systemctl --user is-enabled` for the agent unit, if a session bus
/// is available. `None` when the query itself cannot be run.
fn host_openlogi_unit_enabled() -> Option<String> {
    let output = std::process::Command::new("systemctl")
        .args(["--user", "is-enabled", UnitSpec::current().name()])
        .output()
        .ok()?;
    match output.status.code() {
        Some(0 | 1 | 3) => {
            let text = String::from_utf8_lossy(&output.stdout);
            Some(text.trim().to_owned())
        }
        _ => None,
    }
}

/// A `systemctl` that appends each invocation to `log` and exits successfully.
fn install_fake_systemctl(bin_dir: &Path, log: &Path) -> io::Result<()> {
    let script = bin_dir.join("systemctl");
    let log = log.display();
    let body = format!(
        "#!/bin/sh\n\
        printf '%s\\n' \"systemctl $*\" >> '{log}'\n\
        exit 0\n"
    );
    std::fs::write(&script, body)?;
    #[cfg(unix)]
    {
        let mut perms = std::fs::metadata(&script)?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms)?;
    }
    Ok(())
}

/// Run `test_name` in a child with isolated XDG directories and a stub
/// `systemctl` ahead of the host `PATH`. Returns the config home directory
/// (still on disk) and the stub log path.
struct IsolatedLinuxReconcileRun {
    config: tempfile::TempDir,
    _data: tempfile::TempDir,
    _stub_bin: tempfile::TempDir,
    systemctl_log: PathBuf,
}

impl IsolatedLinuxReconcileRun {
    fn entry_path(&self) -> PathBuf {
        self.config
            .path()
            .join("autostart")
            .join(UnitSpec::current().autostart_entry_name())
    }

    fn systemctl_calls(&self) -> String {
        std::fs::read_to_string(&self.systemctl_log).expect("stub systemctl log")
    }
}

fn run_isolated_linux_reconcile_subprocess(test_name: &str) -> IsolatedLinuxReconcileRun {
    let config = tempfile::tempdir().expect("isolated config home");
    let data = tempfile::tempdir().expect("isolated data home");
    let stub_bin = tempfile::tempdir().expect("stub systemctl bin");
    let log = config.path().join("systemctl-stub.log");
    install_fake_systemctl(stub_bin.path(), &log).expect("stub systemctl");

    let path = match std::env::var_os("PATH") {
        Some(host) => {
            let mut combined = stub_bin.path().as_os_str().to_owned();
            combined.push(":");
            combined.push(host);
            combined
        }
        None => stub_bin.path().as_os_str().to_owned(),
    };

    let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
        .args(["--exact", test_name, "--nocapture"])
        .env("OPENLOGI_LINUX_RECONCILE_XDG_CHILD", "1")
        .env("PATH", path)
        .env("XDG_CONFIG_HOME", config.path())
        .env("XDG_DATA_HOME", data.path())
        .output()
        .expect("isolated reconcile subprocess");
    assert!(
        output.status.success(),
        "reconcile subprocess failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    IsolatedLinuxReconcileRun {
        config,
        _data: data,
        _stub_bin: stub_bin,
        systemctl_log: log,
    }
}

/// Production path: `linux::reconcile` must install the XDG autostart entry.
/// Counter-proof: removing the `reconcile_xdg_autostart` call in
/// [`super::reconcile`] leaves this test failing while the direct
/// `reconcile_xdg_autostart_at` tests still pass.
#[test]
fn linux_reconcile_manages_xdg_autostart() {
    const TEST: &str = "autostart::linux::tests::linux_reconcile_manages_xdg_autostart";
    if std::env::var_os("OPENLOGI_LINUX_RECONCILE_XDG_CHILD").is_none() {
        let run = run_isolated_linux_reconcile_subprocess(TEST);
        assert_eq!(
            std::fs::read_to_string(run.entry_path()).expect("XDG autostart entry exists"),
            UnitSpec::current().render_xdg_autostart()
        );
        let calls = run.systemctl_calls();
        assert!(
            calls.contains("daemon-reload"),
            "reconcile must reload systemd in the isolated home, not the host"
        );
        assert!(
            calls.contains("enable"),
            "reconcile must enable the unit via the stub, not host systemctl"
        );
        return;
    }

    reconcile(true);
}

/// The production-path reconcile test must not reach the host session's
/// `systemctl --user` — only the stub records calls.
#[test]
fn linux_reconcile_does_not_touch_host_systemd() {
    const TEST: &str = "autostart::linux::tests::linux_reconcile_does_not_touch_host_systemd";
    if std::env::var_os("OPENLOGI_LINUX_RECONCILE_XDG_CHILD").is_none() {
        let before = host_openlogi_unit_enabled();
        let run = run_isolated_linux_reconcile_subprocess(TEST);
        let after = host_openlogi_unit_enabled();
        assert_eq!(
            before, after,
            "reconcile must not change the host unit state"
        );
        let calls = run.systemctl_calls();
        assert!(
            !calls.is_empty(),
            "reconcile must talk only to the stub systemctl"
        );
        return;
    }

    reconcile(true);
}

#[test]
fn xdg_autostart_reconcile_leaves_hand_edited_entry_untouched() {
    let dir = TempDir::new("xdg-autostart-custom");
    let entry = dir.path("openlogi-agent.desktop");
    let custom = "[Desktop Entry]\nType=Application\nExec=/usr/local/bin/openlogi-agent\n";
    std::fs::write(&entry, custom).expect("write custom entry");

    reconcile_xdg_autostart_at(&production(), &entry, true).expect("enable leaves custom entry");
    assert_eq!(
        std::fs::read_to_string(&entry).expect("custom entry preserved"),
        custom
    );

    reconcile_xdg_autostart_at(&production(), &entry, false).expect("disable leaves custom entry");
    assert_eq!(
        std::fs::read_to_string(&entry).expect("custom entry still preserved"),
        custom
    );
}
