//! State and activation of the OpenLogi GNOME Shell extension for the current
//! user.
//!
//! The extension (`gnome-shell-extension/` in this crate) is what lets the
//! `gnome-shell` frontmost backend see the focused window on GNOME Wayland.
//! Installing it is packaging's job; *enabling* it is a per-user GNOME setting,
//! so it cannot happen at package-install time. This module is the one owner of
//! that decision: [`gnome_extension_state`] says where the extension stands and
//! [`enable_gnome_extension`] adds it to the user's `enabled-extensions`.
//!
//! Enabling edits the `org.gnome.shell` settings rather than calling the
//! shell's `EnableExtension`: the shell answers `false` for an extension it has
//! not scanned yet, which is exactly a freshly installed one on Wayland. The UUID
//! is added to `enabled-extensions` and removed from `disabled-extensions`,
//! which takes precedence over it. Both lists are written back with the user's
//! other entries intact, and never rewritten when their current value cannot be
//! parsed.
//!
//! Reading the state asks the shell itself (`GetExtensionInfo` and
//! `UserExtensionsEnabled` on `org.gnome.Shell.Extensions`) instead of
//! re-deriving it from settings. The facts are gathered once into [`Facts`] and
//! [`decide`] is the single pure rule over them.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use thiserror::Error;
use zbus::blocking::Connection;
use zbus::blocking::connection::Builder;
use zbus::proxy;
use zbus::zvariant::OwnedValue;

/// The extension's UUID: its install directory name and its entry in
/// `enabled-extensions`.
pub const GNOME_EXTENSION_UUID: &str = "openlogi-frontmost@openlogi.dev";

const SCHEMA: &str = "org.gnome.shell";
const ENABLED_KEY: &str = "enabled-extensions";
/// Takes precedence over [`ENABLED_KEY`]: a UUID in both stays off.
const DISABLED_KEY: &str = "disabled-extensions";

/// Cap on every D-Bus call to the shell, so a stalled shell cannot hang the CLI.
const METHOD_TIMEOUT: Duration = Duration::from_secs(5);

/// The shell's extension manager. Only the two reads this module needs.
#[proxy(
    interface = "org.gnome.Shell.Extensions",
    default_service = "org.gnome.Shell.Extensions",
    default_path = "/org/gnome/Shell/Extensions",
    gen_blocking = true,
    gen_async = false
)]
trait ShellExtensions {
    /// The shell's record of one extension; empty when it has not scanned it.
    fn get_extension_info(&self, uuid: &str) -> zbus::Result<HashMap<String, OwnedValue>>;

    /// `false` when the user switched all user extensions off.
    #[zbus(property)]
    fn user_extensions_enabled(&self) -> zbus::Result<bool>;
}

/// How long [`enable_gnome_extension`] waits for a shell that already knows the
/// extension to load it before reporting that a re-login is needed.
const LOAD_WAIT: Duration = Duration::from_secs(2);
const LOAD_POLL: Duration = Duration::from_millis(100);

/// Where the extension stands for the current user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GnomeExtensionState {
    /// Not a GNOME Shell session; the extension does not apply.
    NotGnome,
    /// GNOME, but the extension's files are not in any extensions directory.
    NotInstalled,
    /// Installed, but not listed in `enabled-extensions` (or also listed in
    /// `disabled-extensions`, which wins).
    Disabled,
    /// GNOME is set to load no user extensions, so enabling this one changes
    /// nothing until that switch is turned back on.
    UserExtensionsDisabled,
    /// Enabled in the user's settings, but the running shell has not loaded it.
    /// On Wayland a newly installed extension loads at the next login.
    EnabledNotLoaded,
    /// The shell tried to load it and refused: a log out and in does not help.
    Broken(BrokenReason),
    /// Loaded and answering on the session bus.
    Active,
}

/// Why the shell refuses to load an installed extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrokenReason {
    /// The extension threw while loading (`ERROR` in the shell).
    Error,
    /// The extension does not list this shell's version (`OUT_OF_DATE`).
    OutOfDate,
}

/// Why the extension's state could not be read or changed.
#[derive(Debug, Error)]
pub enum GnomeExtensionError {
    /// This is not a GNOME Shell session.
    #[error("not a GNOME Shell session")]
    NotGnome,
    /// The extension is not installed in any GNOME Shell extensions directory.
    #[error("the OpenLogi GNOME Shell extension ({GNOME_EXTENSION_UUID}) is not installed")]
    NotInstalled,
    /// `gsettings` could not be started.
    #[error("could not run gsettings: {0}")]
    Gsettings(io::Error),
    /// `gsettings` ran and refused the request.
    #[error("gsettings failed: {0}")]
    GsettingsFailed(String),
    /// an extensions list holds a value this module does not know how to
    /// rewrite safely, so it is left untouched.
    #[error("unrecognised extensions list value, left unchanged: {0}")]
    UnsupportedValue(String),
}

/// What the shell reports for the extension's `state` field. Only the values
/// that change what the user should do are named; the rest are "not loaded".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShellState {
    Active,
    Error,
    OutOfDate,
    Other,
}

impl ShellState {
    /// GNOME's `ExtensionState` numbers, delivered as a double.
    fn from_wire(state: f64) -> Self {
        if (state - 1.0).abs() < f64::EPSILON {
            Self::Active
        } else if (state - 3.0).abs() < f64::EPSILON {
            Self::Error
        } else if (state - 4.0).abs() < f64::EPSILON {
            Self::OutOfDate
        } else {
            Self::Other
        }
    }
}

/// Whether this session is GNOME and carries the extension's files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Install {
    NotGnome,
    NotInstalled,
    Installed,
}

/// The shell's `UserExtensionsEnabled`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UserExtensions {
    On,
    Off,
    /// The shell could not be asked.
    Unknown,
}

/// Where the user's settings put the extension. `disabled-extensions` wins over
/// `enabled-extensions`, so being in both is [`Self::Disabled`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Listing {
    Unlisted,
    Enabled,
    Disabled,
}

impl Listing {
    fn of(enabled: &[String], disabled: &[String]) -> Self {
        let has = |list: &[String]| list.iter().any(|uuid| uuid == GNOME_EXTENSION_UUID);
        if has(disabled) {
            Self::Disabled
        } else if has(enabled) {
            Self::Enabled
        } else {
            Self::Unlisted
        }
    }
}

/// Everything [`decide`] needs, read before any decision is made.
#[derive(Debug)]
struct Facts {
    /// The extension answers on its own D-Bus service.
    reachable: bool,
    install: Install,
    user_extensions: UserExtensions,
    /// The shell's record of the extension; `None` when it has not scanned it.
    shell_state: Option<ShellState>,
    listing: Listing,
}

/// The one rule from facts to state. Reachability first: a loaded extension is
/// active wherever its files live.
fn decide(facts: &Facts) -> GnomeExtensionState {
    if facts.reachable {
        return GnomeExtensionState::Active;
    }
    match facts.install {
        Install::NotGnome => return GnomeExtensionState::NotGnome,
        Install::NotInstalled => return GnomeExtensionState::NotInstalled,
        Install::Installed => {}
    }
    if facts.user_extensions == UserExtensions::Off {
        return GnomeExtensionState::UserExtensionsDisabled;
    }
    match (facts.shell_state, facts.listing) {
        (Some(ShellState::Error), _) => GnomeExtensionState::Broken(BrokenReason::Error),
        (Some(ShellState::OutOfDate), _) => GnomeExtensionState::Broken(BrokenReason::OutOfDate),
        (_, Listing::Enabled) => GnomeExtensionState::EnabledNotLoaded,
        (_, Listing::Unlisted | Listing::Disabled) => GnomeExtensionState::Disabled,
    }
}

/// Read where the extension stands on this session.
///
/// # Errors
///
/// [`GnomeExtensionError::Gsettings`] or
/// [`GnomeExtensionError::GsettingsFailed`] when the user's settings cannot be
/// read on a GNOME session where the extension is installed but not loaded.
pub fn gnome_extension_state() -> Result<GnomeExtensionState, GnomeExtensionError> {
    let reachable = crate::linux::gnome_extension_reachable();
    let install = if !openlogi_core::desktop::is_gnome() {
        Install::NotGnome
    } else if installed() {
        Install::Installed
    } else {
        Install::NotInstalled
    };
    if reachable || install != Install::Installed {
        // `decide` needs none of the remaining facts for these outcomes.
        return Ok(decide(&Facts {
            reachable,
            install,
            user_extensions: UserExtensions::Unknown,
            shell_state: None,
            listing: Listing::Unlisted,
        }));
    }
    let shell = ShellQuery::open();
    Ok(decide(&Facts {
        reachable,
        install,
        user_extensions: shell
            .as_ref()
            .map_or(UserExtensions::Unknown, ShellQuery::user_extensions),
        shell_state: shell.as_ref().and_then(ShellQuery::extension_state),
        listing: Listing::of(&read_list(ENABLED_KEY)?, &read_list(DISABLED_KEY)?),
    }))
}

/// A session-bus connection to the shell's extension manager. Every read is
/// best effort: a shell that cannot be asked leaves the fact unknown rather than
/// failing the whole report.
struct ShellQuery {
    proxy: ShellExtensionsProxy<'static>,
}

impl ShellQuery {
    fn open() -> Option<Self> {
        let conn: Connection = Builder::session()
            .ok()?
            .method_timeout(METHOD_TIMEOUT)
            .build()
            .ok()?;
        Some(Self {
            proxy: ShellExtensionsProxy::new(&conn).ok()?,
        })
    }

    fn user_extensions(&self) -> UserExtensions {
        match self.proxy.user_extensions_enabled() {
            Ok(true) => UserExtensions::On,
            Ok(false) => UserExtensions::Off,
            Err(_) => UserExtensions::Unknown,
        }
    }

    fn extension_state(&self) -> Option<ShellState> {
        let info = self.proxy.get_extension_info(GNOME_EXTENSION_UUID).ok()?;
        let state: f64 = info.get("state")?.downcast_ref().ok()?;
        Some(ShellState::from_wire(state))
    }
}

/// Enable the extension for the current user and report the resulting state:
/// [`GnomeExtensionState::Active`] when the running shell loaded it, or
/// [`GnomeExtensionState::EnabledNotLoaded`] when it will load at the next
/// login. States that enabling cannot improve ([`GnomeExtensionState::Broken`],
/// [`GnomeExtensionState::UserExtensionsDisabled`]) and already-enabled states
/// are returned unchanged, so the caller can say what to do instead.
///
/// # Errors
///
/// [`GnomeExtensionError::NotGnome`] and [`GnomeExtensionError::NotInstalled`]
/// when there is nothing to enable; the `gsettings` variants when a setting
/// cannot be read or written; [`GnomeExtensionError::UnsupportedValue`] when an
/// existing list cannot be rewritten safely.
pub fn enable_gnome_extension() -> Result<GnomeExtensionState, GnomeExtensionError> {
    match gnome_extension_state()? {
        GnomeExtensionState::NotGnome => return Err(GnomeExtensionError::NotGnome),
        GnomeExtensionState::NotInstalled => return Err(GnomeExtensionError::NotInstalled),
        state @ (GnomeExtensionState::EnabledNotLoaded
        | GnomeExtensionState::Active
        | GnomeExtensionState::Broken(_)
        | GnomeExtensionState::UserExtensionsDisabled) => return Ok(state),
        GnomeExtensionState::Disabled => {}
    }

    let plan = plan_enable(&read_list(ENABLED_KEY)?, &read_list(DISABLED_KEY)?);
    // `disabled-extensions` first: the shell then sees one transition, when the
    // UUID reaches `enabled-extensions`.
    if let Some(disabled) = plan.disabled {
        write_list(DISABLED_KEY, &disabled)?;
    }
    if let Some(enabled) = plan.enabled {
        write_list(ENABLED_KEY, &enabled)?;
    }

    // A shell that already scanned the extension loads it as soon as the
    // setting changes; give it a moment before asking for a re-login.
    let deadline = Instant::now() + LOAD_WAIT;
    while Instant::now() < deadline {
        if crate::linux::gnome_extension_reachable() {
            return Ok(GnomeExtensionState::Active);
        }
        thread::sleep(LOAD_POLL);
    }
    Ok(GnomeExtensionState::EnabledNotLoaded)
}

/// The new value of each list, or `None` for a list that needs no write.
#[derive(Debug, PartialEq, Eq)]
struct EnablePlan {
    enabled: Option<Vec<String>>,
    disabled: Option<Vec<String>>,
}

fn plan_enable(enabled: &[String], disabled: &[String]) -> EnablePlan {
    let ours = |uuid: &String| uuid == GNOME_EXTENSION_UUID;
    EnablePlan {
        enabled: (!enabled.iter().any(ours)).then(|| {
            let mut list = enabled.to_vec();
            list.push(GNOME_EXTENSION_UUID.to_owned());
            list
        }),
        disabled: disabled.iter().any(ours).then(|| {
            disabled
                .iter()
                .filter(|uuid| !ours(uuid))
                .cloned()
                .collect()
        }),
    }
}

fn installed() -> bool {
    extension_dirs().iter().any(|dir| {
        dir.join("gnome-shell/extensions")
            .join(GNOME_EXTENSION_UUID)
            .join("metadata.json")
            .is_file()
    })
}

/// The XDG data directories GNOME Shell scans for extensions, user first.
fn extension_dirs() -> Vec<PathBuf> {
    let non_empty = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    let mut dirs = Vec::new();
    if let Some(home) = non_empty("XDG_DATA_HOME") {
        dirs.push(PathBuf::from(home));
    } else if let Some(home) = non_empty("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share"));
    }
    match non_empty("XDG_DATA_DIRS") {
        Some(value) => dirs.extend(std::env::split_paths(&value)),
        None => dirs.extend(["/usr/local/share", "/usr/share"].map(PathBuf::from)),
    }
    dirs
}

fn read_list(key: &str) -> Result<Vec<String>, GnomeExtensionError> {
    let output = Command::new("gsettings")
        .args(["get", SCHEMA, key])
        .output()
        .map_err(GnomeExtensionError::Gsettings)?;
    if !output.status.success() {
        return Err(GnomeExtensionError::GsettingsFailed(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_string_array(&text)
        .ok_or_else(|| GnomeExtensionError::UnsupportedValue(text.trim().to_owned()))
}

fn write_list(key: &str, uuids: &[String]) -> Result<(), GnomeExtensionError> {
    let output = Command::new("gsettings")
        .args(["set", SCHEMA, key, &render_string_array(uuids)])
        .output()
        .map_err(GnomeExtensionError::Gsettings)?;
    if output.status.success() {
        Ok(())
    } else {
        Err(GnomeExtensionError::GsettingsFailed(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ))
    }
}

/// Characters an extension UUID may contain. Anything else in the existing
/// list is a value this module will not round-trip.
fn is_uuid_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '@' | '+' | '-')
}

/// Parse `gsettings get` output for an `as` value: `['a', 'b']` or `@as []`.
/// Returns `None` for anything else, so the caller never rewrites a list it
/// does not fully understand.
fn parse_string_array(text: &str) -> Option<Vec<String>> {
    let text = text.trim();
    let text = text.strip_prefix("@as").map_or(text, str::trim_start);
    let inner = text.strip_prefix('[')?.strip_suffix(']')?.trim();
    if inner.is_empty() {
        return Some(Vec::new());
    }
    inner
        .split(',')
        .map(|item| {
            let item = item.trim().strip_prefix('\'')?.strip_suffix('\'')?;
            (!item.is_empty() && item.chars().all(is_uuid_char)).then(|| item.to_owned())
        })
        .collect()
}

/// Render the GVariant text `gsettings set` takes for an `as` value.
fn render_string_array(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|item| format!("'{item}'")).collect();
    format!("[{}]", quoted.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_populated_list() {
        assert_eq!(
            parse_string_array("['ubuntu-dock@ubuntu.com', 'tiling-assistant@ubuntu.com']\n"),
            Some(vec![
                "ubuntu-dock@ubuntu.com".to_owned(),
                "tiling-assistant@ubuntu.com".to_owned()
            ])
        );
    }

    #[test]
    fn parses_the_typed_empty_list() {
        assert_eq!(parse_string_array("@as []\n"), Some(Vec::new()));
        assert_eq!(parse_string_array("[]"), Some(Vec::new()));
    }

    #[test]
    fn refuses_shapes_it_cannot_round_trip() {
        for text in [
            "",
            "'not-a-list'",
            "['a', ]",
            "[\"double@quoted\"]",
            "['it\\'s']",
            "['has space']",
            "[1, 2]",
        ] {
            assert_eq!(parse_string_array(text), None, "{text:?}");
        }
    }

    #[test]
    fn render_round_trips_and_keeps_existing_entries_first() {
        let mut list = parse_string_array("['a@b.c']").expect("valid list");
        list.push(GNOME_EXTENSION_UUID.to_owned());
        let rendered = render_string_array(&list);
        assert_eq!(rendered, "['a@b.c', 'openlogi-frontmost@openlogi.dev']");
        assert_eq!(parse_string_array(&rendered), Some(list));
        assert_eq!(render_string_array(&[]), "[]");
    }

    fn facts() -> Facts {
        Facts {
            reachable: false,
            install: Install::Installed,
            user_extensions: UserExtensions::On,
            shell_state: None,
            listing: Listing::Unlisted,
        }
    }

    #[test]
    fn decide_walks_the_states_in_priority_order() {
        let cases = [
            (
                Facts {
                    reachable: true,
                    install: Install::NotGnome,
                    ..facts()
                },
                GnomeExtensionState::Active,
            ),
            (
                Facts {
                    install: Install::NotGnome,
                    ..facts()
                },
                GnomeExtensionState::NotGnome,
            ),
            (
                Facts {
                    install: Install::NotInstalled,
                    ..facts()
                },
                GnomeExtensionState::NotInstalled,
            ),
            (facts(), GnomeExtensionState::Disabled),
            (
                Facts {
                    listing: Listing::Enabled,
                    ..facts()
                },
                GnomeExtensionState::EnabledNotLoaded,
            ),
            // `disabled-extensions` wins over `enabled-extensions`.
            (
                Facts {
                    listing: Listing::Disabled,
                    ..facts()
                },
                GnomeExtensionState::Disabled,
            ),
            // Nothing in `enabled-extensions` loads while user extensions are off.
            (
                Facts {
                    listing: Listing::Enabled,
                    user_extensions: UserExtensions::Off,
                    ..facts()
                },
                GnomeExtensionState::UserExtensionsDisabled,
            ),
            // A shell that cannot be asked does not block the settings answer.
            (
                Facts {
                    listing: Listing::Enabled,
                    user_extensions: UserExtensions::Unknown,
                    ..facts()
                },
                GnomeExtensionState::EnabledNotLoaded,
            ),
            // The shell's refusal beats "log out and back in".
            (
                Facts {
                    listing: Listing::Enabled,
                    shell_state: Some(ShellState::Error),
                    ..facts()
                },
                GnomeExtensionState::Broken(BrokenReason::Error),
            ),
            (
                Facts {
                    listing: Listing::Enabled,
                    shell_state: Some(ShellState::OutOfDate),
                    ..facts()
                },
                GnomeExtensionState::Broken(BrokenReason::OutOfDate),
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(decide(&input), expected, "{input:?}");
        }
    }

    #[test]
    fn listing_lets_disabled_win_over_enabled() {
        let ours = [GNOME_EXTENSION_UUID.to_owned()];
        assert_eq!(Listing::of(&ours, &ours), Listing::Disabled);
        assert_eq!(Listing::of(&ours, &[]), Listing::Enabled);
        assert_eq!(Listing::of(&[], &ours), Listing::Disabled);
        assert_eq!(Listing::of(&[], &[]), Listing::Unlisted);
    }

    #[test]
    fn shell_state_maps_only_the_values_that_change_the_advice() {
        assert_eq!(ShellState::from_wire(1.0), ShellState::Active);
        assert_eq!(ShellState::from_wire(3.0), ShellState::Error);
        assert_eq!(ShellState::from_wire(4.0), ShellState::OutOfDate);
        assert_eq!(ShellState::from_wire(2.0), ShellState::Other);
        assert_eq!(ShellState::from_wire(6.0), ShellState::Other);
    }

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn enable_adds_to_enabled_and_keeps_the_rest() {
        let plan = plan_enable(&list(&["a@b.c"]), &list(&[]));
        assert_eq!(
            plan,
            EnablePlan {
                enabled: Some(list(&["a@b.c", GNOME_EXTENSION_UUID])),
                disabled: None,
            }
        );
    }

    #[test]
    fn enable_removes_our_uuid_from_disabled_and_nothing_else() {
        let plan = plan_enable(
            &list(&[GNOME_EXTENSION_UUID, "a@b.c"]),
            &list(&["x@y.z", GNOME_EXTENSION_UUID]),
        );
        assert_eq!(
            plan,
            EnablePlan {
                enabled: None,
                disabled: Some(list(&["x@y.z"]))
            }
        );
    }

    #[test]
    fn enable_is_a_no_op_when_both_lists_are_already_right() {
        let plan = plan_enable(&list(&[GNOME_EXTENSION_UUID]), &list(&["x@y.z"]));
        assert_eq!(
            plan,
            EnablePlan {
                enabled: None,
                disabled: None
            }
        );
    }
}
