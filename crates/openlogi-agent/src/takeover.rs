//! The binary watcher (see [`crate::binary_watch`]) keeps a *future*
//! stale agent from outliving an update — but the watcher only exists in
//! binaries that ship it, so the first protocol bump still strands every
//! user whose pre-watcher agent is running: it never exits, launchd only
//! acts on exit, it holds the singleton lock so every freshly-spawned new
//! agent loses and quits, and the new GUI refuses the old protocol — parking
//! the user on the connecting screen until the next login.
//!
//! The escape hatch runs in the *new* agent: when it loses the singleton
//! lock, it connects to the IPC socket as a client and asks the lock holder
//! for its protocol version. If the holder is provably older, the holder is
//! a leftover from before the update — terminate it and take the lock. The
//! `protocol_version` handshake is wire-stable across versions (method 0,
//! plain `u32`), so this works against any past agent. A holder that is the
//! same version or newer means *we* are the duplicate (or the stale one),
//! and we exit.
//!
//! SIGTERM, not a polite RPC: past protocols have no quit method. A holder
//! too old to handle the signal dies by it, which under launchd is a
//! non-successful exit, so launchd respawns it — from the bundle path, i.e.
//! as the *new* binary — and whichever copy loses the ensuing lock race exits
//! cleanly. A holder new enough to handle SIGTERM releases its event tap and
//! exits 0, which launchd leaves alone, so the lock falls to us. Either way
//! exactly one up-to-date agent survives.

#[cfg(unix)]
use std::time::Duration;

use openlogi_core::single_instance::InstanceGuard;
#[cfg(unix)]
use openlogi_core::single_instance::{self, InstanceError, Role};
use tracing::info;
#[cfg(unix)]
use tracing::warn;

/// Allow the old agent's bounded firmware, Flow, watcher and input teardown to
/// finish before abandoning a takeover.
#[cfg(unix)]
const LOCK_RETRY: (u32, Duration) = (100, Duration::from_millis(200));

/// `None` means the holder stays (it is current or newer, unreachable, or
/// couldn't be terminated) and the caller should exit as a duplicate.
pub fn try_replace_stale() -> Option<InstanceGuard> {
    if cfg!(debug_assertions) {
        // A dev agent losing the lock to the user's production agent is the
        // *expected* dev workflow; a debug build must never displace it.
        info!("debug build — leaving the running agent in place");
        return None;
    }
    replace_stale()
}

#[cfg(unix)]
fn replace_stale() -> Option<InstanceGuard> {
    use openlogi_ipc::client::{self, ProtocolSkew};

    let rt = openlogi_core::worker::runtime().ok()?;
    // The probe carries the shared handshake deadline: a holder that cannot
    // answer within it is wedged in a way we cannot reason about, so it is
    // left alone like an unreachable one.
    let holder = rt.block_on(client::probe_process()).ok()?;

    // Only an older holder is ours to replace. The same version makes us the
    // duplicate; a newer one makes us the stale side, which the GUI handles by
    // telling the user to relaunch.
    let Err(skew @ ProtocolSkew::AgentOlder { .. }) = ProtocolSkew::check(holder.version) else {
        return None;
    };
    info!(%skew, "lock holder speaks an older protocol — taking over");

    if !terminate_holder(holder.pid) {
        return None;
    }
    rt.block_on(wait_for_lock(|| single_instance::acquire(Role::Agent)))
}

#[cfg(unix)]
fn terminate_holder(pid: u32) -> bool {
    use sysinfo::{Pid, ProcessesToUpdate, Signal, System};

    let mut system = System::new();
    let process_id = Pid::from_u32(pid);
    system.refresh_processes(ProcessesToUpdate::Some(&[process_id]), true);
    let Some(process) = system.process(process_id) else {
        info!(pid, "stale agent already gone — trying for its lock");
        return true;
    };
    // Never signal same-name contenders: only this PID answered the old protocol.
    if process.kill_with(Signal::Term) == Some(true) {
        info!(pid, "sent SIGTERM to the stale agent");
        true
    } else {
        warn!(pid, "could not signal the stale agent");
        false
    }
}

#[cfg(unix)]
async fn wait_for_lock<T>(mut acquire: impl FnMut() -> Result<T, InstanceError>) -> Option<T> {
    let (attempts, delay) = LOCK_RETRY;
    for attempt in 0..=attempts {
        match acquire() {
            Ok(guard) => return Some(guard),
            Err(InstanceError::AlreadyRunning { .. }) if attempt < attempts => {
                tokio::time::sleep(delay).await;
            }
            Err(InstanceError::AlreadyRunning { .. }) => break,
            Err(e) => {
                warn!(error = %e, "single-instance retry failed during takeover");
                return None;
            }
        }
    }
    warn!("stale agent did not release the lock — giving up the takeover");
    None
}

/// No Windows release has ever shipped (or auto-started) the agent, so there
/// is no pre-watcher population to migrate; from the first shipped build
/// onward, `binary_watch` exits on update and the GUI's spawn retry starts
/// the new binary.
#[cfg(windows)]
fn replace_stale() -> Option<InstanceGuard> {
    None
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    #[test]
    fn signalling_the_old_peer_leaves_a_contender_alive() {
        let mut holder = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let mut contender = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let first = terminate_holder(holder.id());
        let status = holder.wait().unwrap();
        let second = terminate_holder(holder.id());
        let survivor = contender.try_wait().unwrap();
        contender.kill().unwrap();
        contender.wait().unwrap();
        assert!(first && second);
        assert!(!status.success(), "the old peer was terminated");
        assert!(survivor.is_none(), "a contender is never a signal target");
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_holder_can_finish_before_a_contender_takes_the_lock() {
        let began = tokio::time::Instant::now();
        let acquired = wait_for_lock(|| {
            if began.elapsed() < Duration::from_secs(15) {
                Err(InstanceError::AlreadyRunning {
                    path: std::path::PathBuf::default(),
                })
            } else {
                Ok(())
            }
        })
        .await;
        assert_eq!(acquired, Some(()));
        let expired = wait_for_lock::<()>(|| {
            Err(InstanceError::AlreadyRunning {
                path: std::path::PathBuf::default(),
            })
        })
        .await;
        assert_eq!(expired, None, "a stuck holder remains bounded");
    }
}
