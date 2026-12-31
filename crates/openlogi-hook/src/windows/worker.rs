use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "windows")]
use std::sync::{Mutex, PoisonError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WorkerPhase {
    Starting,
    Running,
    StopRequested,
    Stopped,
    Failed,
}

impl WorkerPhase {
    pub(super) const fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WorkerEvent {
    Started,
    StopRequested,
    MessageLoopQuit,
    MessageLoopFailed,
}

pub(super) const fn worker_transition(phase: WorkerPhase, event: WorkerEvent) -> WorkerPhase {
    match (phase, event) {
        (WorkerPhase::Starting, WorkerEvent::Started) => WorkerPhase::Running,
        (WorkerPhase::Running, WorkerEvent::StopRequested) => WorkerPhase::StopRequested,
        (WorkerPhase::Running | WorkerPhase::StopRequested, WorkerEvent::MessageLoopQuit) => {
            WorkerPhase::Stopped
        }
        (WorkerPhase::Running | WorkerPhase::StopRequested, WorkerEvent::MessageLoopFailed) => {
            WorkerPhase::Failed
        }
        _ => phase,
    }
}

/// Coalesces a burst of native notifications until their queued snapshot has
/// been delivered by the owning message pump.
pub(super) struct NotificationLatch {
    pending: AtomicBool,
}

impl NotificationLatch {
    pub(super) const fn new() -> Self {
        Self {
            pending: AtomicBool::new(false),
        }
    }

    pub(super) fn claim(&self) -> bool {
        !self.pending.swap(true, Ordering::AcqRel)
    }

    pub(super) fn delivered(&self) {
        self.pending.store(false, Ordering::Release);
    }
}

#[cfg(target_os = "windows")]
pub(super) struct WorkerStatus {
    phase: Mutex<WorkerPhase>,
}

#[cfg(target_os = "windows")]
impl WorkerStatus {
    pub(super) const fn new() -> Self {
        Self {
            phase: Mutex::new(WorkerPhase::Starting),
        }
    }

    pub(super) fn phase(&self) -> WorkerPhase {
        *self.phase.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn transition(&self, event: WorkerEvent) -> WorkerPhase {
        let mut phase = self.phase.lock().unwrap_or_else(PoisonError::into_inner);
        let previous = *phase;
        *phase = worker_transition(previous, event);
        previous
    }
}

#[cfg(target_os = "windows")]
pub(crate) struct MessageThread {
    thread_id: u32,
    join: Option<std::thread::JoinHandle<()>>,
    worker: std::sync::Arc<WorkerStatus>,
}

#[cfg(target_os = "windows")]
impl MessageThread {
    pub(super) fn new(
        thread_id: u32,
        join: std::thread::JoinHandle<()>,
        worker: std::sync::Arc<WorkerStatus>,
    ) -> Self {
        Self {
            thread_id,
            join: Some(join),
            worker,
        }
    }

    pub(super) fn is_running(&self) -> bool {
        self.worker.phase().is_running()
    }

    #[expect(
        unsafe_code,
        reason = "posts a pointer-free quit message to an initialized Win32 queue"
    )]
    pub(super) fn stop(&mut self) {
        use windows_sys::Win32::Foundation::GetLastError;
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};

        if self.worker.transition(WorkerEvent::StopRequested) == WorkerPhase::Running {
            // SAFETY: startup returned this thread id only after creating its queue.
            if unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) } == 0 {
                // SAFETY: GetLastError immediately follows the failed post.
                let code = unsafe { GetLastError() };
                tracing::warn!(code, "could not post WM_QUIT to Windows message thread");
            }
        }
        if let Some(join) = self.join.take()
            && let Err(error) = join.join()
        {
            tracing::warn!(?error, "Windows message thread panicked while stopping");
        }
    }
}

#[cfg(target_os = "windows")]
#[expect(
    unsafe_code,
    reason = "creates the calling thread's Win32 message queue"
)]
pub(super) fn create_message_queue() -> u32 {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW, WM_USER};

    let mut message = MSG::default();
    // SAFETY: a live MSG and null HWND inspect the current thread's queue;
    // PeekMessageW creates it before another thread can post a stop request.
    unsafe {
        PeekMessageW(
            &raw mut message,
            std::ptr::null_mut(),
            WM_USER,
            WM_USER,
            PM_NOREMOVE,
        )
    };
    // SAFETY: GetCurrentThreadId has no preconditions.
    unsafe { GetCurrentThreadId() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_stop_has_an_explicit_terminal_path() {
        let running = worker_transition(WorkerPhase::Starting, WorkerEvent::Started);
        assert_eq!(running, WorkerPhase::Running);
        assert!(running.is_running());

        let stopping = worker_transition(running, WorkerEvent::StopRequested);
        assert_eq!(stopping, WorkerPhase::StopRequested);
        assert!(!stopping.is_running());

        let stopped = worker_transition(stopping, WorkerEvent::MessageLoopQuit);
        assert_eq!(stopped, WorkerPhase::Stopped);
        assert!(!stopped.is_running());
    }

    #[test]
    fn message_loop_error_is_terminal_before_and_during_stop() {
        for phase in [WorkerPhase::Running, WorkerPhase::StopRequested] {
            let failed = worker_transition(phase, WorkerEvent::MessageLoopFailed);
            assert_eq!(failed, WorkerPhase::Failed);
            assert!(!failed.is_running());
            assert_eq!(
                worker_transition(failed, WorkerEvent::StopRequested),
                WorkerPhase::Failed,
                "teardown must not revive a failed worker"
            );
        }
    }

    #[test]
    fn notification_bursts_queue_one_delivery_until_observed() {
        let latch = NotificationLatch::new();

        assert!(latch.claim());
        assert!(!latch.claim());
        assert!(!latch.claim());
        latch.delivered();
        assert!(latch.claim());
    }
}
