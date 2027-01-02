//! Shell commands run for their output, owned so that they end with the
//! agent.
//!
//! Each command leads a process group of its own (`super::shell_tree`), so
//! nothing ends it when the agent exits, and its time limit is kept by a
//! thread that is gone by then. [`ShellCommands`] is what an exit stops first.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// How long [`ShellCommands::stop`] waits for the killed commands to be
/// reaped. Each is killed within one poll of its runner; the bound only keeps
/// a process the kernel cannot end from holding up the exit.
const STOP_TIMEOUT: Duration = Duration::from_secs(1);

/// Runs shell commands and answers their output. Clones share one owner:
/// [`Self::stop`] on any of them ends the commands of all.
#[derive(Clone, Debug, Default)]
pub struct ShellCommands {
    shared: Arc<Shared>,
}

#[derive(Debug, Default)]
struct Shared {
    state: Mutex<State>,
    ended: Condvar,
}

#[derive(Debug, Default)]
struct State {
    stopped: bool,
    running: usize,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One command counted as running until its processes are killed and its
/// shell is reaped.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
struct Running<'a>(&'a Shared);

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.state().running -= 1;
        self.0.ended.notify_all();
    }
}

impl ShellCommands {
    /// End every running command with all it started, and run no new one
    /// until [`Self::resume`]. Blocking, for a second at most.
    pub fn stop(&self) {
        let mut state = self.shared.state();
        state.stopped = true;
        let (state, _) = self
            .shared
            .ended
            .wait_timeout_while(state, STOP_TIMEOUT, |state| state.running > 0)
            .unwrap_or_else(PoisonError::into_inner);
        if state.running > 0 {
            tracing::warn!(running = state.running, "shell commands did not end");
        }
    }

    /// Run commands again, for an agent that stays after all.
    pub fn resume(&self) {
        self.shared.state().stopped = false;
    }

    /// Run `cmd` through the platform shell — the same process
    /// [`Action::RunShellCommand`] starts — and answer its standard output, at
    /// most `max_bytes` of it decoded lossily. `None` when it could not start,
    /// when it or its output ran past `timeout`, or when the commands were
    /// stopped; the shell is then killed.
    ///
    /// Blocking: call it off the async threads. Every process the command
    /// starts ends with it (its process group or job object): a pipeline stage
    /// or a background child cannot outlive the answer or keep its reader
    /// waiting.
    ///
    /// [`Action::RunShellCommand`]: openlogi_core::binding::Action::RunShellCommand
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[must_use]
    pub fn output(&self, cmd: &str, timeout: Duration, max_bytes: usize) -> Option<String> {
        use std::io::Read as _;
        use std::process::Stdio;
        use std::time::Instant;

        let deadline = Instant::now() + timeout;
        let running = self.begin()?;
        let mut command = super::platform::shell_command(cmd);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let (mut child, tree) = super::shell_tree::ProcessTree::spawn(&mut command)
            .inspect_err(|error| tracing::warn!(%error, "shell command not started"))
            .ok()?;
        let Some(stdout) = child.stdout.take() else {
            drop(tree);
            let _ = child.kill();
            let _ = child.wait();
            return None;
        };
        // Read on its own thread, so a command that writes more than the pipe
        // holds is not stalled by a wait that never drains it.
        let (sender, output) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let read = stdout
                .take(u64::try_from(max_bytes).unwrap_or(u64::MAX))
                .read_to_end(&mut bytes);
            let _ = sender.send(read.map(|_| bytes));
        });
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline && !self.shared.state().stopped => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => {
                    drop(tree);
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
        // What the shell left running ends now, so its output pipe closes.
        drop(tree);
        drop(running);
        let bytes = output
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .ok()?
            .ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Count a command as running before it is spawned, so a stop either
    /// refuses it or waits for it.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn begin(&self) -> Option<Running<'_>> {
        let mut state = self.shared.state();
        if state.stopped {
            return None;
        }
        state.running += 1;
        Some(Running(&self.shared))
    }

    /// No platform shell: nothing runs.
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    #[must_use]
    pub fn output(&self, _cmd: &str, _timeout: Duration, _max_bytes: usize) -> Option<String> {
        None
    }
}

#[cfg(test)]
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
mod tests {
    use std::time::Instant;

    use super::*;

    const LIMIT: Duration = Duration::from_secs(20);

    /// A stop ends a running command well before its own time limit and
    /// refuses new ones; an agent that stays runs them again.
    #[test]
    fn stopped_commands_end_and_none_starts_until_resumed() {
        #[cfg(windows)]
        let slow = "ping -n 30 127.0.0.1 >nul";
        #[cfg(not(windows))]
        let slow = "sleep 30";
        let commands = ShellCommands::default();
        let runner = {
            let commands = commands.clone();
            std::thread::spawn(move || commands.output(slow, LIMIT, 64))
        };
        let begun = Instant::now();
        while commands.shared.state().running == 0 {
            assert!(begun.elapsed() < LIMIT, "the command never started");
            std::thread::yield_now();
        }

        let stopping = Instant::now();
        commands.stop();
        assert_eq!(commands.shared.state().running, 0);
        assert_eq!(runner.join().expect("the runner ends"), None);
        assert!(stopping.elapsed() < LIMIT / 2);
        assert_eq!(commands.output("echo refused", LIMIT, 64), None);

        commands.resume();
        let out = commands.output("echo back", LIMIT, 64).expect("it runs");
        assert_eq!(out.trim(), "back");
    }
}
