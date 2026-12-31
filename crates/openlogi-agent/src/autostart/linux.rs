//! Linux systemd user-unit ownership and autostart reconciliation.
//!
//! When a packaged unit already launches this exact binary — installed by a
//! distribution package, `install.sh`, or an administrator — it is simply
//! enabled. Generating a second copy would duplicate its directives one tier
//! higher, shadowing later changes to it and outliving its removal, since no
//! package script can clean a home directory.
//!
//! Otherwise a systemd **user** unit at
//! `$XDG_DATA_HOME/systemd/user/openlogi-agent.service` (default
//! `~/.local/share/systemd/user/openlogi-agent.service`) is written/removed,
//! then `systemctl --user daemon-reload` and `enable`/`disable` are called.
//! That is the tier systemd reserves for units installed *on* a user's behalf;
//! `$XDG_CONFIG_HOME/systemd/user` outranks it and belongs to the user, so a
//! unit they author by hand always wins over this generated one.
//! `Restart=on-failure` mirrors the macOS `KeepAlive=SuccessfulExit:false`
//! semantics. A clean `exit(0)` leaves the unit enabled but stopped until the
//! next session login.
//!
//! Neither user-writable tier is exclusively this app's, so nothing is written
//! over or deleted unless it round-trips through the renderer and is therefore
//! provably one of ours — including the file earlier versions wrote into
//! `$XDG_CONFIG_HOME/systemd/user`, which is cleaned up on reconcile. A unit
//! anything else installed under the same name is left alone, and the setting
//! is honoured through enablement alone.
//!
//! Enablement is tracked separately, because `systemctl --user enable` records
//! only that a unit is enabled, never who asked. Without that record,
//! reconciling a disabled setting would withdraw the enablement made by the
//! documented `systemctl --user enable --now` install step. A marker beside the
//! config notes an enablement this app made; `disable` runs only against one.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use tracing::{debug, info, warn};

pub(super) fn reconcile(enabled: bool) {
    if let Err(e) = apply(enabled) {
        warn!(error = %e, enabled, "agent systemd unit reconcile failed");
    }
    if let Err(e) = reconcile_xdg_autostart(enabled) {
        warn!(
            error = %e,
            enabled,
            "agent XDG autostart entry reconcile failed",
        );
    }
}

const UNIT_NAME: &str = "openlogi-agent.service";

const AUTOSTART_ENTRY_NAME: &str = "openlogi-agent.desktop";

/// For when systemd cannot be asked for the real load path. Mirrors the
/// user-mode load path in `systemd.unit(5)` rather than a fixed set of absolute
/// paths: `$XDG_CONFIG_DIRS`, `$XDG_RUNTIME_DIR`, and `$XDG_DATA_DIRS` all
/// contribute directories that differ per session, and a unit in the runtime
/// tier outranks the one this app generates. The two tiers this app writes to
/// are omitted here and filtered again by [`user_unit_dirs`].
fn fallback_unit_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    push_xdg_dirs(&mut dirs, "XDG_CONFIG_DIRS", "/etc/xdg");
    dirs.push(PathBuf::from("/etc/systemd/user"));
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        dirs.push(Path::new(&runtime).join("systemd").join("user"));
    }
    dirs.push(PathBuf::from("/run/systemd/user"));
    push_xdg_dirs(&mut dirs, "XDG_DATA_DIRS", "/usr/local/share:/usr/share");
    dirs.push(PathBuf::from("/usr/local/lib/systemd/user"));
    dirs.push(PathBuf::from("/usr/lib/systemd/user"));
    dirs
}

fn push_xdg_dirs(dirs: &mut Vec<PathBuf>, var: &str, default: &str) {
    let value = std::env::var(var).unwrap_or_default();
    let list = if value.trim().is_empty() {
        default
    } else {
        &value
    };
    dirs.extend(
        list.split(':')
            .map(str::trim)
            .filter(|base| base.starts_with('/'))
            .map(|base| Path::new(base).join("systemd").join("user")),
    );
}

/// Highest precedence first. Asked of systemd rather than assumed: the real
/// path is environment dependent — `$XDG_CONFIG_DIRS`, `/run`, custom
/// `$XDG_DATA_DIRS`, and the Flatpak export directories all appear in it — so
/// enumerating it by hand would answer for a machine nobody is running. What
/// remains after the filter is every directory a unit could arrive in from
/// somewhere other than here.
fn user_unit_dirs() -> Vec<PathBuf> {
    let ours: Vec<PathBuf> = [generated_unit_path(), legacy_unit_path()]
        .into_iter()
        .filter_map(|path| {
            path.ok()
                .and_then(|path| path.parent().map(Path::to_path_buf))
        })
        .collect();
    let dirs = systemd_unit_paths().unwrap_or_else(fallback_unit_dirs);
    exclude_dirs(dirs, &ours)
}

/// `None` when it is not installed, or there is no session bus to query.
fn systemd_unit_paths() -> Option<Vec<PathBuf>> {
    let output = std::process::Command::new("systemd-analyze")
        .args(["--user", "unit-paths"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let listing = String::from_utf8(output.stdout).ok()?;
    let dirs = parse_unit_paths(&listing);
    (!dirs.is_empty()).then_some(dirs)
}

fn parse_unit_paths(listing: &str) -> Vec<PathBuf> {
    listing
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect()
}

fn exclude_dirs(dirs: Vec<PathBuf>, exclude: &[PathBuf]) -> Vec<PathBuf> {
    dirs.into_iter()
        .filter(|dir| !exclude.contains(dir))
        .collect()
}

fn apply(enabled: bool) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    migrate_legacy_unit();

    let path = generated_unit_path()?;
    let current = std::fs::read_to_string(&path).ok();

    if current
        .as_deref()
        .is_some_and(|have| !is_generated_unit(have))
    {
        warn!(
            path = %path.display(),
            "leaving a systemd user unit this app did not write in place",
        );
        if enabled {
            enable_unit();
        } else {
            disable_unit_if_ours();
        }
        return Ok(());
    }

    if enabled && let Some(packaged) = packaged_unit_for(&exe) {
        remove_generated_unit()?;
        info!(path = %packaged.display(), "enabling the packaged systemd user unit");
        enable_unit();
        return Ok(());
    }

    let desired = enabled.then(|| render_unit(&exe.to_string_lossy()));
    match (desired.as_deref(), current.as_deref()) {
        (Some(want), Some(have)) if want == have => {
            debug!(path = %path.display(), "systemd user unit already current");
            // Re-enable unconditionally: the unit file is current but the user
            // may have manually disabled the service since the last reconcile.
            enable_unit();
        }
        (Some(want), _) => {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, want)?;
            info!(path = %path.display(), "systemd user unit written");
            run_systemctl(&["daemon-reload"]);
            enable_unit();
        }
        (None, Some(_)) => {
            disable_unit_if_ours();
            remove_generated_unit()?;
        }
        (None, None) => {
            debug!("systemd user unit already absent");
            disable_unit_if_ours();
        }
    }
    Ok(())
}

fn enablement_marker_path() -> io::Result<PathBuf> {
    let data_dir = openlogi_core::paths::data_dir().map_err(io::Error::other)?;
    Ok(data_dir.join("autostart.enabled"))
}

/// The claim is recorded *before* enabling. An enablement this app cannot
/// record is one a later reconcile could never withdraw, leaving autostart
/// running while the setting reads off — so if the marker cannot be written,
/// autostart is left alone rather than turned on untrackably. If `systemctl`
/// then fails, the claim is dropped again: recording an enablement that never
/// happened would let a later reconcile disable something this app never turned
/// on.
///
/// Claiming an enablement the user made by hand is deliberate: reaching the
/// toggle at all is an explicit request for this app to manage autostart, and
/// the setting has to mean what it says when it is switched back off.
fn enable_unit() {
    let Ok(marker) = enablement_marker_path() else {
        return;
    };
    enable_unit_with(&marker, || run_systemctl(&["enable", UNIT_NAME]));
}

/// A claim that already existed is left alone when `enable` fails: the failure
/// may be transient (no session bus yet at login), and dropping a claim made by
/// an earlier reconcile would leave an enablement this app owns with nothing
/// able to withdraw it. Only a claim *this* call created is rolled back.
fn enable_unit_with(marker: &Path, enable: impl FnOnce() -> bool) {
    let claimed_now = match record_enablement_at(marker) {
        Ok(claimed_now) => claimed_now,
        Err(e) => {
            warn!(
                error = %e,
                "could not record the autostart enablement; leaving autostart unchanged",
            );
            return;
        }
    };
    if !enable() && claimed_now {
        clear_marker_at(marker);
    }
}

fn clear_marker_at(marker: &Path) {
    match std::fs::remove_file(marker) {
        Ok(()) => debug!(path = %marker.display(), "cleared the autostart marker"),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            warn!(error = %e, path = %marker.display(), "could not clear the autostart marker");
        }
    }
}

/// `true` only when this call created the claim. Created exclusively, so the
/// answer is decided by the filesystem and not by a check made a moment
/// earlier: of any number of callers racing for a missing marker, exactly one
/// is told it made the claim. The rollback in [`enable_unit_with`] trusts that
/// answer, and a second "yes" there would let one caller's failure withdraw a
/// claim another caller still holds.
fn record_enablement_at(path: &Path) -> io::Result<bool> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

/// A missing marker means the enablement came from somewhere else — the install
/// instructions, another tool, the user — and is not ours to remove. Losing the
/// marker therefore fails safe: autostart keeps working, and the user can still
/// turn it off the way they turned it on.
fn disable_unit_if_ours() {
    let Ok(marker) = enablement_marker_path() else {
        return;
    };
    if !marker.exists() {
        debug!("autostart enablement was not made by OpenLogi; leaving it alone");
        return;
    }
    if !run_systemctl(&["disable", UNIT_NAME]) {
        // Keep the marker so the next reconcile retries rather than stranding
        // an enablement this app is still responsible for.
        return;
    }
    clear_marker_at(&marker);
}

/// The *data* tier, not `$XDG_CONFIG_HOME`; see the module doc.
fn generated_unit_path() -> io::Result<PathBuf> {
    let data_home = openlogi_core::paths::xdg_data_home().map_err(io::Error::other)?;
    Ok(data_home.join("systemd").join("user").join(UNIT_NAME))
}

/// Where earlier versions wrote. Only for cleaning up after them.
fn legacy_unit_path() -> io::Result<PathBuf> {
    let config_home = openlogi_core::paths::xdg_config_home().map_err(io::Error::other)?;
    Ok(config_home.join("systemd").join("user").join(UNIT_NAME))
}

/// That path outranks every other tier, so leaving it behind would shadow both
/// the generated unit and any packaged one indefinitely — including a stale
/// `ExecStart` pointing at a binary that no longer exists.
///
/// Provenance is exact rather than heuristic. One template has ever shipped,
/// parameterised solely by `ExecStart`, so splicing a file's own `ExecStart`
/// line back into that template reproduces the file byte for byte if and only
/// if we rendered it. Anything carrying another directive is the user's: it is
/// left in place and keeps winning, which is the right outcome for a unit they
/// chose to author.
fn migrate_legacy_unit() {
    let Ok(path) = legacy_unit_path() else {
        return;
    };
    let Ok(contents) = std::fs::read_to_string(&path) else {
        return;
    };
    if !is_generated_unit(&contents) {
        warn!(
            path = %path.display(),
            "leaving a hand-edited systemd user unit in place; it takes precedence over OpenLogi's own",
        );
        return;
    }
    match std::fs::remove_file(&path) {
        Ok(()) => {
            info!(path = %path.display(), "removed the generated systemd user unit from the user's config tier");
            // The enable symlink still points at the file just deleted; the
            // reload plus the enable that follows re-point it at the new unit.
            run_systemctl(&["daemon-reload"]);
        }
        Err(e) => {
            warn!(error = %e, path = %path.display(), "could not remove the legacy systemd user unit");
        }
    }
}

fn is_generated_unit(contents: &str) -> bool {
    exec_start_value(contents).is_some_and(|value| render_unit_with_exec(value) == contents)
}

/// The value is still escaped. `None` also for more than one `ExecStart=` line,
/// which [`render_unit`] cannot produce.
fn exec_start_value(contents: &str) -> Option<&str> {
    let mut values = contents
        .lines()
        .filter_map(|line| line.strip_prefix("ExecStart="));
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

/// A unit that launches some *other* binary is not a match: the generated unit
/// is what makes autostart work for a build the packaged unit cannot describe,
/// so in that case the normal write path must still run.
fn packaged_unit_for(exe: &Path) -> Option<PathBuf> {
    packaged_unit_in(&user_unit_dirs(), exe)
}

/// `dirs` is highest precedence first, and only the *effective* unit is
/// considered — the first one that exists. A lower entry is never matched past
/// a higher one that names a different executable, because systemd would
/// resolve the name to that higher unit: enabling on the strength of a shadowed
/// entry would start a binary this app never verified.
fn packaged_unit_in(dirs: &[PathBuf], exe: &Path) -> Option<PathBuf> {
    let effective = dirs
        .iter()
        .map(|dir| dir.join(UNIT_NAME))
        // A /dev/null mask exists but is not a regular file. It must block
        // lower entries just like an empty unit file does.
        .find(|path| path.exists())?;
    let contents = std::fs::read_to_string(&effective).ok()?;
    let packaged = exec_start_value(&contents).map(unescape_systemd_exec)?;
    same_executable(Path::new(&packaged), exe).then_some(effective)
}

/// Units using systemd's `ExecStart` prefix characters (`-`, `@`, `+`, `!`) are
/// not unwrapped: they are nothing this app writes, and failing to match one
/// simply falls back to generating a unit, which is the safe direction.
fn unescape_systemd_exec(value: &str) -> String {
    let program = match value.strip_prefix('"') {
        Some(rest) => rest.split_once('"').map_or_else(
            || rest.to_string(),
            |(inner, _)| inner.replace("\\\"", "\""),
        ),
        None => value
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_string(),
    };
    program.replace("%%", "%").replace("$$", "$")
}

/// Resolved through symlinks when both exist, so a merged-`/usr` layout or an
/// `install.sh --prefix` that points one at the other still compares equal.
fn same_executable(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

fn remove_generated_unit() -> io::Result<()> {
    let path = generated_unit_path()?;
    let Ok(contents) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    if !is_generated_unit(&contents) {
        warn!(
            path = %path.display(),
            "leaving a systemd user unit this app did not write in place",
        );
        return Ok(());
    }
    std::fs::remove_file(&path)?;
    info!(path = %path.display(), "removed the generated systemd user unit");
    run_systemctl(&["daemon-reload"]);
    Ok(())
}

/// `Restart=on-failure` mirrors the macOS `KeepAlive=SuccessfulExit:false`
/// semantics: the agent is respawned after a crash but a clean `exit(0)` (e.g.
/// the tray's Quit) stays stopped until the next login.
fn render_unit(exe: &str) -> String {
    render_unit_with_exec(&escape_systemd_exec(exe))
}

/// `exec_start` is **already escaped**, so [`is_generated_unit`] can splice a
/// file's own `ExecStart` line back in verbatim: running
/// [`escape_systemd_exec`] over an already-escaped value would double `%%` into
/// `%%%%`, and a unit this app wrote would fail to match itself.
fn render_unit_with_exec(exec_start: &str) -> String {
    format!(
        "[Unit]\n\
        Description=OpenLogi background agent (Logitech HID++ device control)\n\
        After=graphical-session.target\n\
        \n\
        [Service]\n\
        Type=simple\n\
        ExecStart={exec_start}\n\
        Restart=on-failure\n\
        RestartSec=5\n\
        \n\
        [Install]\n\
        WantedBy=graphical-session.target\n"
    )
}

/// `%` starts a specifier and must be doubled.
fn escape_systemd_exec(s: &str) -> String {
    let doubled = s.replace('%', "%%").replace('$', "$$");
    if doubled.contains(' ') {
        format!("\"{}\"", doubled.replace('"', "\\\""))
    } else {
        doubled
    }
}

/// Failures are not propagated: the unit file write is the authoritative
/// record; enable/disable is best-effort (e.g. the session D-Bus may be
/// unavailable in some environments).
fn run_systemctl(args: &[&str]) -> bool {
    let label = SystemctlArgsDisplay(args);
    let mut cmd = std::process::Command::new("systemctl");
    cmd.arg("--user").args(args);
    match cmd.output() {
        Ok(out) if out.status.success() => {
            debug!("systemctl --user {label} succeeded");
            true
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            warn!(
                "systemctl --user {label} exited {}: {}",
                out.status,
                stderr.trim()
            );
            false
        }
        Err(e) => {
            warn!("systemctl --user {label} failed to spawn: {e}");
            false
        }
    }
}

struct SystemctlArgsDisplay<'a, 'b>(&'a [&'b str]);

impl fmt::Display for SystemctlArgsDisplay<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut separator = "";
        for arg in self.0 {
            write!(f, "{separator}{arg}")?;
            separator = " ";
        }
        Ok(())
    }
}

/// Desktop environments that do not activate systemd's
/// `graphical-session.target` (such as Cinnamon, XFCE, MATE, LXQt, and i3)
/// never pull in `WantedBy=graphical-session.target` units on login, so this
/// entry starts the user unit there.
fn xdg_autostart_path() -> io::Result<PathBuf> {
    let config_home = openlogi_core::paths::xdg_config_home().map_err(io::Error::other)?;
    Ok(config_home.join("autostart").join(AUTOSTART_ENTRY_NAME))
}

/// Delegating to `systemctl --user start` keeps the agent supervised by systemd
/// (`Restart=on-failure`, journal logging, clean `exit(0)` stop) and makes the
/// entry a no-op when `graphical-session.target` already started it.
fn render_xdg_autostart() -> String {
    format!(
        "[Desktop Entry]\n\
        Type=Application\n\
        Name=OpenLogi Agent\n\
        Comment=Start OpenLogi background agent via systemd user service\n\
        Exec=systemctl --user start {UNIT_NAME}\n\
        X-GNOME-Autostart-enabled=true\n\
        NoDisplay=true\n"
    )
}

fn is_generated_xdg_autostart(contents: &str) -> bool {
    contents == render_xdg_autostart()
}

/// A torn copy at the final path from an old direct write or a crash after
/// rename. A prefix that ends at a complete line boundary but drops trailing
/// directives is a hand edit, not an interrupted publish.
fn is_interrupted_generated_xdg_autostart(contents: &str) -> bool {
    let want = render_xdg_autostart();
    !contents.is_empty()
        && contents.len() < want.len()
        && want.starts_with(contents)
        && !contents.ends_with('\n')
}

fn may_replace_xdg_autostart(contents: &str) -> bool {
    is_generated_xdg_autostart(contents) || is_interrupted_generated_xdg_autostart(contents)
}

fn reconcile_xdg_autostart(enabled: bool) -> io::Result<()> {
    let path = xdg_autostart_path()?;
    reconcile_xdg_autostart_at(&path, enabled)
}

/// The process id and a per-process counter keep concurrent publishers from
/// sharing a staged file. The `.tmp` suffix keeps it out of the `*.desktop` set
/// autostart scans.
fn staged_xdg_autostart_path(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut staged = path.as_os_str().to_owned();
    staged.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    PathBuf::from(staged)
}

/// Staged and renamed, so a reader never sees a partial entry and a failed
/// publish leaves the final path absent or unchanged.
fn publish_xdg_autostart_at(path: &Path, contents: &str) -> io::Result<()> {
    let staged = staged_xdg_autostart_path(path);
    let write_result = (|| -> io::Result<()> {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()
    })();
    if let Err(error) = write_result {
        let _ = std::fs::remove_file(&staged);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&staged, path) {
        let _ = std::fs::remove_file(&staged);
        return Err(error);
    }
    Ok(())
}

fn reconcile_xdg_autostart_at(path: &Path, enabled: bool) -> io::Result<()> {
    let current = match std::fs::read_to_string(path) {
        Ok(contents) => Some(contents),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };

    if current
        .as_deref()
        .is_some_and(|have| !may_replace_xdg_autostart(have))
    {
        warn!(
            path = %path.display(),
            "leaving an XDG autostart entry this app did not write in place",
        );
        return Ok(());
    }

    let desired = enabled.then(render_xdg_autostart);
    match (desired.as_deref(), current.as_deref()) {
        (Some(want), Some(have)) if want == have => {
            debug!(path = %path.display(), "XDG autostart entry already current");
        }
        (Some(want), _) => {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            publish_xdg_autostart_at(path, want)?;
            info!(path = %path.display(), "XDG autostart entry written");
        }
        (None, Some(_)) => {
            std::fs::remove_file(path)?;
            info!(
                path = %path.display(),
                "removed the generated XDG autostart entry",
            );
        }
        (None, None) => {
            debug!("XDG autostart entry already absent");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
