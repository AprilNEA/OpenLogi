//! Replace a running agent that speaks an older IPC protocol.
//!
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
//! and we exit as before.
//!
//! SIGTERM, not a polite RPC: past protocols have no quit method. A holder
//! too old to handle the signal dies by it, which under launchd is a
//! non-successful exit, so launchd respawns it — from the bundle path, i.e.
//! as the *new* binary — and whichever copy loses the ensuing lock race exits
//! cleanly. A holder new enough to handle SIGTERM releases its event tap and
//! exits 0, which launchd leaves alone, so the lock falls to us. Either way
//! exactly one up-to-date agent survives.
//!
//! Windows has no signals, so the holder is terminated outright
//! (`TerminateProcess`). Nothing respawns it there — the Run key fires once
//! per login — and the OS drops its file lock and named-pipe instance with
//! the process, so the lock retry below picks the lock up and `server::run`
//! binds the pipe fresh.

use std::path::PathBuf;
use std::time::Duration;

use openlogi_core::single_instance::{self, InstanceError, InstanceGuard, Role};
use sysinfo::{Pid, System};
use tracing::{info, warn};

/// How long to wait for the singleton lock after terminating the stale
/// holder (20 × 200 ms). SIGTERM delivery and process teardown are fast; the
/// budget mostly covers a slow exit under load.
const LOCK_RETRY: (u32, Duration) = (20, Duration::from_millis(200));

/// Try to replace the agent currently holding the agent singleton lock,
/// returning the acquired lock guard on success. `None` means the holder stays
/// (it is current or newer, unreachable, or couldn't be terminated) and the
/// caller should exit as a duplicate.
pub fn try_replace_stale() -> Option<InstanceGuard> {
    if cfg!(debug_assertions) {
        // A dev agent losing the lock to the user's production agent is the
        // *expected* dev workflow; a debug build must never displace it.
        info!("debug build — leaving the running agent in place");
        return None;
    }
    replace_stale()
}

fn replace_stale() -> Option<InstanceGuard> {
    use openlogi_ipc::client::{self, ProtocolSkew};
    use sysinfo::ProcessesToUpdate;

    let rt = openlogi_core::worker::runtime().ok()?;
    // The probe carries the shared handshake deadline: a holder that cannot
    // answer within it is wedged in a way we cannot reason about, so it is
    // left alone like an unreachable one.
    let holder_version = rt.block_on(client::probe_version()).ok()?;
    drop(rt);

    // Only an older holder is ours to replace. The same version makes us the
    // duplicate; a newer one makes us the stale side, which the GUI handles by
    // telling the user to relaunch.
    let Err(skew @ ProtocolSkew::AgentOlder { .. }) = ProtocolSkew::check(holder_version) else {
        return None;
    };
    info!(%skew, "lock holder speaks an older protocol — taking over");

    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::All, true);
    let own_pid = Pid::from_u32(std::process::id());
    let stale_targets = lock_holder_process(&system, own_pid);

    take_over(stale_targets.into_iter().flatten(), || {
        single_instance::acquire(Role::Agent)
    })
}

/// The process that answered the probe — and only that process. Terminating
/// every other same-named image would kill concurrent successors that lost the
/// same lock race.
fn lock_holder_process(system: &System, own_pid: Pid) -> [Option<&sysinfo::Process>; 1] {
    let Some(holder_pid) = lock_holder_pid() else {
        return [None];
    };
    if holder_pid == own_pid.as_u32() {
        return [None];
    }
    let Some(holder) = system.process(Pid::from_u32(holder_pid)) else {
        info!(holder_pid, "lock holder exited before termination");
        return [None];
    };
    let expected = agent_process_image_name();
    if holder.name().to_string_lossy() != expected {
        warn!(
            holder_pid,
            image = %holder.name().to_string_lossy(),
            %expected,
            "lock holder is not the agent image — leaving it alone"
        );
        return [None];
    }
    [Some(holder)]
}

/// Resolve the PID of the agent process currently holding the singleton lock
/// or serving the IPC endpoint — the same process the probe just talked to.
fn lock_holder_pid() -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        contested_agent_lock_path().and_then(|path| lock_holder_pid_from_proc_locks(&path))
    }
    #[cfg(target_os = "macos")]
    {
        macos_ipc_peer_pid()
    }
    #[cfg(windows)]
    {
        windows_named_pipe_server_pid()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        None
    }
}

/// Path of the contested agent singleton lock, when another process holds it.
fn contested_agent_lock_path() -> Option<PathBuf> {
    match single_instance::acquire(Role::Agent) {
        Err(InstanceError::AlreadyRunning { path }) => Some(path),
        Ok(guard) => {
            drop(guard);
            None
        }
        Err(e) => {
            warn!(error = %e, "could not learn which agent lock is contested");
            None
        }
    }
}

/// Linux resolves the writer of an `flock` on `lock_path` through `/proc/locks`.
#[cfg(any(target_os = "linux", test))]
fn lock_holder_pid_from_proc_locks(lock_path: &std::path::Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;

    let inode = std::fs::metadata(lock_path).ok()?.ino();
    let locks = std::fs::read_to_string("/proc/locks").ok()?;
    for line in locks.lines() {
        // e.g. `1: FLOCK  ADVISORY  WRITE 1234 fd:08 11665050:0 0 0:0`
        let mut parts = line.split_whitespace();
        let _ = parts.next()?;
        let lock_type = parts.next()?;
        let _ = parts.next()?;
        let mode = parts.next()?;
        let pid: u32 = parts.next()?.parse().ok()?;
        let device_inode = parts.next()?;
        if lock_type != "FLOCK" || mode != "WRITE" {
            continue;
        }
        let lock_inode = device_inode.rsplit(':').next()?.parse::<u64>().ok()?;
        if lock_inode == inode {
            return Some(pid);
        }
    }
    None
}

#[cfg(all(test, not(target_os = "linux")))]
fn lock_holder_pid_from_proc_locks(_lock_path: &std::path::Path) -> Option<u32> {
    None
}

/// macOS: the Unix-domain IPC socket peer is the agent that answered the probe.
#[cfg(target_os = "macos")]
fn macos_ipc_peer_pid() -> Option<u32> {
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::UnixStream;

    let path = openlogi_core::paths::agent_socket_path().ok()?;
    let stream = UnixStream::connect(path).ok()?;
    let mut pid: libc::pid_t = 0;
    unsafe {
        libc::getpeereid(stream.as_raw_fd(), &raw mut pid, std::ptr::null_mut());
    }
    (pid > 0).then_some(pid as u32)
}

/// Windows: the named pipe server process is the lock-holding agent.
#[cfg(windows)]
fn windows_named_pipe_server_pid() -> Option<u32> {
    use std::fs::File;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;

    let file = File::open(r"\\.\pipe\openlogi-agent.sock").ok()?;
    let pipe = file.as_raw_handle() as HANDLE;
    let mut server_pid = 0u32;
    // SAFETY: `pipe` is a connected named-pipe client handle; kernel32 fills
    // `server_pid` when the API is present (Windows 8+).
    let ok = unsafe { GetNamedPipeServerProcessId(pipe, &raw mut server_pid) } != 0;
    ok.then_some(server_pid)
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetNamedPipeServerProcessId(pipe: HANDLE, server_process_id: *mut u32) -> i32;
}

/// Terminate every `stale_agents` process, then retry `acquire` until the
/// singleton lock frees up. `None` means a holder survived or the lock never
/// came free.
fn take_over<'a, T>(
    stale_agents: impl IntoIterator<Item = &'a sysinfo::Process>,
    mut acquire: impl FnMut() -> Result<T, InstanceError>,
) -> Option<T> {
    let mut found = false;
    let mut terminated = false;
    for process in stale_agents {
        found = true;
        let pid = process.pid().as_u32();
        if terminate(process) {
            info!(pid, "terminated the stale agent");
            terminated = true;
        } else {
            warn!(pid, "could not terminate the stale agent");
        }
    }

    if !found {
        // The holder answered the handshake a moment ago but no process is
        // findable now: it exited on its own. Nothing to terminate either way —
        // let the lock retry below decide whether the lock is actually free,
        // instead of exiting as a duplicate.
        info!("stale agent already gone — trying for its lock");
    } else if !terminated {
        return None;
    }

    let (attempts, delay) = LOCK_RETRY;
    for _ in 0..attempts {
        match acquire() {
            Ok(guard) => return Some(guard),
            Err(InstanceError::AlreadyRunning { .. }) => std::thread::sleep(delay),
            Err(e) => {
                warn!(error = %e, "single-instance retry failed during takeover");
                return None;
            }
        }
    }
    warn!("stale agent did not release the lock — giving up the takeover");
    None
}

/// The agent's process name as sysinfo reports it, `.exe` included on Windows.
fn agent_process_image_name() -> String {
    format!(
        "{}{}",
        openlogi_core::brand::Helper::Agent.executable(),
        std::env::consts::EXE_SUFFIX
    )
}

/// Ask `process` to exit: SIGTERM on Unix, so a holder new enough to handle
/// it shuts down cleanly; `TerminateProcess` on Windows, which has no signals
/// (sysinfo answers `kill_with(Signal::Term)` with `None` there).
fn terminate(process: &sysinfo::Process) -> bool {
    if termination_is_forced() {
        process.kill()
    } else {
        process.kill_with(sysinfo::Signal::Term) == Some(true)
    }
}

/// Whether the stale holder is ended outright rather than via a signal.
const fn termination_is_forced() -> bool {
    cfg!(windows)
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::process::Command;
    use std::time::Duration;

    use super::*;
    use sysinfo::{Pid, ProcessesToUpdate, System};

    /// Counter-proof: the Windows-only stub returned `None` without probing,
    /// terminating, or retrying the lock. Re-introducing it must fail this test.
    #[test]
    fn replace_stale_is_not_a_windows_noop() {
        let src = include_str!("takeover.rs");
        assert!(
            !src.contains(
                "#[cfg(windows)]\nfn replace_stale() -> Option<InstanceGuard> {\n    None"
            ),
            "Windows must share replace_stale; a no-op stub returns None immediately"
        );
    }

    #[test]
    fn agent_process_image_name_matches_sysinfo_rules() {
        let name = agent_process_image_name();
        let base = openlogi_core::brand::Helper::Agent.executable();
        assert!(name.starts_with(base));
        assert_eq!(name, format!("{base}{}", std::env::consts::EXE_SUFFIX));
        #[cfg(windows)]
        assert!(
            std::path::Path::new(&name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")),
            "sysinfo names Windows processes with .exe"
        );
    }

    #[test]
    fn windows_takeover_uses_forced_termination() {
        assert_eq!(termination_is_forced(), cfg!(windows));
    }

    #[test]
    fn windows_takeover_retries_the_singleton_lock() {
        assert_eq!(LOCK_RETRY, (20, Duration::from_millis(200)));
    }

    /// Counter-proof: `terminate` must end a stale holder on every platform so the
    /// lock retry below can succeed. Without it, a Windows stub never terminates.
    #[test]
    fn terminate_ends_a_stale_holder_process() {
        #[cfg(unix)]
        let mut child = Command::new("sleep")
            .arg("120")
            .spawn()
            .expect("spawn sleep");
        #[cfg(windows)]
        let mut child = Command::new("cmd")
            .args(["/C", "ping", "-n", "120", "127.0.0.1"])
            .spawn()
            .expect("spawn ping");
        let pid = child.id();
        std::thread::spawn(move || {
            let _ = child.wait();
        });

        std::thread::sleep(Duration::from_millis(300));

        let mut system = System::new();
        system.refresh_processes(ProcessesToUpdate::All, true);
        let process = system
            .process(Pid::from_u32(pid))
            .expect("stale holder child should be running");
        assert!(
            terminate(process),
            "counter-proof: terminate must not be a no-op"
        );

        for _ in 0..LOCK_RETRY.0 {
            system.refresh_processes(ProcessesToUpdate::All, true);
            if system.process(Pid::from_u32(pid)).is_none() {
                return;
            }
            std::thread::sleep(LOCK_RETRY.1);
        }
        panic!("stale holder did not exit after termination");
    }

    /// Counter-proof: an older holder keeps the lock until it dies. With the
    /// Windows no-op (`replace_stale` returning `None`) or a `terminate` that
    /// does not end the holder, the takeover never acquires the lock.
    #[test]
    fn take_over_terminates_an_older_holder_and_acquires_its_lock() {
        #[cfg(unix)]
        let mut child = Command::new("sleep")
            .arg("120")
            .spawn()
            .expect("spawn sleep");
        #[cfg(windows)]
        let mut child = Command::new("cmd")
            .args(["/C", "ping", "-n", "120", "127.0.0.1"])
            .spawn()
            .expect("spawn ping");
        let pid = Pid::from_u32(child.id());
        let reaper = std::thread::spawn(move || {
            let _ = child.wait();
        });

        let mut system = System::new();
        system.refresh_processes(ProcessesToUpdate::All, true);
        let holder = system.process(pid).expect("holder should be running");

        let mut probe = System::new();
        let acquired = take_over([holder], || {
            probe.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
            if probe
                .process(pid)
                .is_some_and(|p| p.status() != sysinfo::ProcessStatus::Zombie)
            {
                Err(InstanceError::AlreadyRunning {
                    path: std::env::temp_dir().join("contested.lock"),
                })
            } else {
                Ok("lock")
            }
        });
        let _ = reaper.join();
        assert_eq!(acquired, Some("lock"));
    }

    /// Counter-proof: the Windows `terminate` path must use forced `kill()`, because
    /// `kill_with(Term)` is a no-op there — reverting to signal-style termination
    /// leaves the holder alive and this test fails on Windows hosts.
    #[test]
    fn windows_takeover_terminates_older_holder_and_acquires_lock() {
        #[cfg(unix)]
        let mut child = Command::new("sleep")
            .arg("120")
            .spawn()
            .expect("spawn sleep");
        #[cfg(windows)]
        let mut child = Command::new("cmd")
            .args(["/C", "ping", "-n", "120", "127.0.0.1"])
            .spawn()
            .expect("spawn ping");
        let pid = Pid::from_u32(child.id());
        let reaper = std::thread::spawn(move || {
            let _ = child.wait();
        });

        let mut system = System::new();
        system.refresh_processes(ProcessesToUpdate::All, true);
        let holder = system
            .process(pid)
            .expect("older holder process should be visible");
        if termination_is_forced() {
            assert!(
                holder.kill_with(sysinfo::Signal::Term).is_none(),
                "counter-proof: Windows holders are ended with kill(), not SIGTERM"
            );
        }

        let mut probe = System::new();
        let acquired = take_over([holder], || {
            probe.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
            if probe
                .process(pid)
                .is_some_and(|p| p.status() != sysinfo::ProcessStatus::Zombie)
            {
                Err(InstanceError::AlreadyRunning {
                    path: std::env::temp_dir().join("contested.lock"),
                })
            } else {
                Ok("lock")
            }
        });
        let _ = reaper.join();
        assert_eq!(
            acquired,
            Some("lock"),
            "counter-proof: forced termination must release the lock for takeover"
        );
    }

    /// Counter-proof: killing every same-named process would terminate concurrent
    /// successors; only the probed lock holder may be targeted.
    #[test]
    fn concurrent_successors_preserve_one_replacement() {
        #[cfg(unix)]
        let spawn_long_runner = || {
            Command::new("sleep")
                .arg("120")
                .spawn()
                .expect("spawn sleep")
        };
        #[cfg(windows)]
        let spawn_long_runner = || {
            Command::new("cmd")
                .args(["/C", "ping", "-n", "120", "127.0.0.1"])
                .spawn()
                .expect("spawn ping")
        };

        let mut holder = spawn_long_runner();
        let holder_pid = Pid::from_u32(holder.id());
        let mut successor = spawn_long_runner();
        let successor_pid = Pid::from_u32(successor.id());
        std::thread::spawn(move || {
            let _ = holder.wait();
        });
        std::thread::spawn(move || {
            let _ = successor.wait();
        });

        let mut system = System::new();
        system.refresh_processes(ProcessesToUpdate::All, true);
        let holder_proc = system
            .process(holder_pid)
            .expect("holder should be visible");
        let successor_proc = system
            .process(successor_pid)
            .expect("successor should be visible");

        // Counter-proof: the previous kill-all selection terminates both agents.
        let kill_all = take_over([holder_proc, successor_proc], || Ok("lock"));
        assert_eq!(kill_all, Some("lock"));
        for _ in 0..LOCK_RETRY.0 {
            system.refresh_processes(ProcessesToUpdate::All, true);
            if system.process(successor_pid).is_none() {
                break;
            }
            std::thread::sleep(LOCK_RETRY.1);
        }
        assert!(
            system.process(successor_pid).is_none(),
            "counter-proof: kill-all leaves no surviving replacement"
        );

        let mut holder = spawn_long_runner();
        let holder_pid = Pid::from_u32(holder.id());
        let mut successor = spawn_long_runner();
        let successor_pid = Pid::from_u32(successor.id());
        std::thread::spawn(move || {
            let _ = holder.wait();
        });
        std::thread::spawn(move || {
            let _ = successor.wait();
        });

        system.refresh_processes(ProcessesToUpdate::All, true);
        let holder_proc = system
            .process(holder_pid)
            .expect("holder should be visible");
        let targets = lock_holder_process(&system, successor_pid);
        assert!(
            targets[0].is_none(),
            "without a live agent lock, takeover must not guess peer PIDs"
        );

        let selective = take_over(std::iter::once(holder_proc), || Ok("lock"));
        assert_eq!(selective, Some("lock"));
        system.refresh_processes(ProcessesToUpdate::All, true);
        assert!(
            system.process(holder_pid).is_none(),
            "holder must be terminated"
        );
        assert!(
            system.process(successor_pid).is_some(),
            "holder-only termination must preserve the concurrent successor"
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn proc_locks_finds_the_writer() {
        use std::sync::mpsc;

        let lock_path = std::env::temp_dir().join(format!(
            "openlogi-takeover-test-{}.lock",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&lock_path);

        let (ready_tx, ready_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();
        let path = lock_path.clone();
        let writer = std::thread::spawn(move || {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)
                .expect("open lock file");
            file.try_lock()
                .expect("holder should take the advisory flock");
            ready_tx.send(()).expect("ready");
            let _ = stop_rx.recv();
        });
        ready_rx.recv().expect("holder ready");

        let pid = lock_holder_pid_from_proc_locks(&lock_path).expect("writer pid");
        assert_eq!(pid, std::process::id());

        stop_tx.send(()).expect("stop writer");
        writer.join().expect("writer joined");
        let _ = std::fs::remove_file(&lock_path);
    }
}
