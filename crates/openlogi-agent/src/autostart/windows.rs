//! Windows: keep `HKCU\…\Run\OpenLogiAgent` pointed at the running agent
//! executable so the next login relaunches it, or remove the value when
//! disabled.
//!
//! Unlike the macOS service there is no crash-respawn — a Run-key entry only
//! fires once at login. A future SCM/Task Scheduler backend could add restart
//! semantics; the login-launch path is enough for the headless agent today.

use tracing::{debug, warn};

use openlogi_core::paths::Profile;

/// HKCU autostart subkey for the agent.
const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// The Run-key value name, one per profile: a side-by-side dev install must
/// never repoint or delete the shipped agent's login entry, just as it never
/// shares its socket, lock, or config.
const fn run_value(profile: Profile) -> &'static str {
    match profile {
        Profile::Production => "OpenLogiAgent",
        Profile::Dev => "OpenLogiAgent-dev",
    }
}

pub(super) fn reconcile(enabled: bool) {
    if let Err(e) = apply(enabled) {
        warn!(error = %e, enabled, "agent autostart reconcile failed");
    }
}

fn apply(enabled: bool) -> std::io::Result<()> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;

    let value = run_value(Profile::current());
    let (run, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_SUBKEY)?;
    if enabled {
        let exe = std::env::current_exe()?;
        // Windows parses Run-key values as command lines, so a bare path with
        // spaces (e.g. under "C:\Program Files\") is split at the first space and
        // the launch silently fails. Quote it. Built via OsString so a non-UTF-8
        // path survives exactly (no lossy `display()`).
        let mut quoted = std::ffi::OsString::from("\"");
        quoted.push(exe.as_os_str());
        quoted.push("\"");
        run.set_value(value, &quoted)?;
        debug!(value, "agent autostart registry value set");
    } else {
        match run.delete_value(value) {
            Ok(()) => debug!(value, "agent autostart registry value removed"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                debug!("agent autostart registry value already absent");
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_keeps_its_existing_value_name() {
        assert_eq!(run_value(Profile::Production), "OpenLogiAgent");
    }

    #[test]
    fn dev_profile_never_shares_the_production_value() {
        assert_ne!(run_value(Profile::Dev), run_value(Profile::Production));
    }
}
