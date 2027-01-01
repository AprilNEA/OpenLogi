//! The gesture and keyboard managers deliberately keep separate state machines:
//! what keys a slot, what a session targets, and what retiring a session cancels
//! all differ. What they wait on, and in which order, does not.

use std::time::Duration;

use openlogi_hid::{DeviceIoGate, DeviceRoute, PendingCaptureRestore};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use tracing::warn;

use super::capture_session::CaptureRecovery;
use super::retry::wait_for_deadline;
use super::shutdown::ManagerCompletion;
use crate::receiver_access::ReceiverRequestState;

pub(super) struct PendingRestore {
    pub(super) token: PendingCaptureRestore,
    pub(super) retry_at: Instant,
}

pub(super) trait OwedRestore {
    /// `None` while a task runs the restore.
    fn waiting_mut(&mut self) -> Option<&mut PendingRestore>;
}

impl OwedRestore for PendingRestore {
    fn waiting_mut(&mut self) -> Option<&mut PendingRestore> {
        Some(self)
    }
}

pub(super) fn expedite_pending_restores<'a, Restore: OwedRestore + 'a>(
    recoveries: impl Iterator<Item = &'a mut CaptureRecovery<Restore>>,
) {
    let now = Instant::now();
    for recovery in recoveries {
        if let Some(pending) = recovery
            .pending_restore
            .as_mut()
            .and_then(OwedRestore::waiting_mut)
        {
            pending.retry_at = now;
        }
    }
}

/// How long a stopping watcher retries the restores it owes.
pub(super) const OWED_RESTORE_GRACE: Duration = Duration::from_secs(5);

/// Bounds how long a stopping watcher waits for devices that do not answer.
///
/// An agent that is being replaced serves no device until its watchers have
/// stopped, and a sleeping device answers only once someone uses it. Owing it
/// the restore any longer would keep every other device dead too. Giving up
/// costs little: a session that finds a control diverted when it arms still
/// hands it back natively, so the next agent takes over what is left.
///
/// Only time in which the host allows device I/O counts.
#[derive(Default)]
pub(super) struct RestoreGrace {
    ends_at: Option<Instant>,
}

impl RestoreGrace {
    pub(super) fn track(&mut self, device_io: &DeviceIoGate, now: Instant) {
        if device_io.allows_io() {
            self.ends_at.get_or_insert(now + OWED_RESTORE_GRACE);
        } else {
            self.ends_at = None;
        }
    }

    pub(super) fn is_over(&self, now: Instant) -> bool {
        self.ends_at.is_some_and(|at| at <= now)
    }

    /// When to look again; `None` once over, when only the end of a running
    /// restore still matters.
    pub(super) fn deadline(&self, now: Instant) -> Option<Instant> {
        self.ends_at.filter(|at| *at > now)
    }
}

/// Give up every owed restore that no task is running. A running one may have a
/// write the host accepted, so its owner still waits for it.
pub(super) fn abandon_waiting_restores<'a, Restore: OwedRestore + 'a>(
    recoveries: impl Iterator<Item = &'a mut CaptureRecovery<Restore>>,
) {
    for recovery in recoveries {
        let Some(pending) = recovery
            .pending_restore
            .as_mut()
            .and_then(OwedRestore::waiting_mut)
        else {
            continue;
        };
        warn_unrestored(pending.token.route());
        recovery.pending_restore = None;
    }
}

/// The device may be asleep, or may never have been asked because something else
/// held its receiver.
pub(super) fn warn_unrestored(route: &DeviceRoute) {
    warn!(%route, "restore not confirmed before stopping — the device's controls may still be diverted");
}

pub(super) fn has_pending_restores<'a, Restore: 'a>(
    mut recoveries: impl Iterator<Item = &'a CaptureRecovery<Restore>>,
) -> bool {
    recoveries.any(|recovery| recovery.pending_restore.is_some())
}

pub(super) trait CaptureManager {
    type Published: Clone;
    type Event;
    type Channels;

    /// Only called while host device I/O is allowed.
    async fn reconcile(
        &mut self,
        requests: &ReceiverRequestState,
        published: &Self::Published,
        channels: &Self::Channels,
    );

    /// Returns whether the report calls for a reconcile.
    fn handle_session_event(
        &mut self,
        event: Self::Event,
        device_io_allowed: bool,
        receiver_requests: &watch::Receiver<ReceiverRequestState>,
        published: &watch::Receiver<Self::Published>,
    ) -> bool;

    fn deadline(
        &self,
        requests: &ReceiverRequestState,
        device_io_allowed: bool,
        published: &Self::Published,
    ) -> Option<Instant>;

    fn has_pending_restores(&self) -> bool;

    fn expedite_pending_restores(&mut self);

    /// Must wait for each session's ordered completion, then retain and retry
    /// owed restores until firmware ownership is released or [`RestoreGrace`]
    /// ends.
    async fn drain_for_shutdown(
        &mut self,
        events: &mut mpsc::UnboundedReceiver<Self::Event>,
        receiver_requests: &watch::Receiver<ReceiverRequestState>,
        published: &watch::Receiver<Self::Published>,
        channels: &Self::Channels,
    );
}

pub(super) struct ManagerInputs<M: CaptureManager> {
    pub(super) channels: M::Channels,
    pub(super) published: watch::Receiver<M::Published>,
    /// These suspend capture on every device that pairing or a host transition
    /// takes.
    pub(super) receiver_requests: watch::Receiver<ReceiverRequestState>,
    /// A change can unblock an owed restore.
    pub(super) registry_changes: watch::Receiver<()>,
    pub(super) device_io: DeviceIoGate,
    pub(super) events: mpsc::UnboundedReceiver<M::Event>,
    pub(super) shutdown: oneshot::Receiver<()>,
}

/// A registry change matters only while a restore is owed. Returns whether the
/// registry is still open.
async fn wait_for_registry_change(
    changes: &mut watch::Receiver<()>,
    has_pending_restore: bool,
) -> bool {
    if !has_pending_restore {
        return std::future::pending().await;
    }
    changes.changed().await.is_ok()
}

pub(super) async fn run<M: CaptureManager>(
    mut manager: M,
    inputs: ManagerInputs<M>,
) -> ManagerCompletion {
    let ManagerInputs {
        channels,
        mut published,
        mut receiver_requests,
        mut registry_changes,
        mut device_io,
        mut events,
        mut shutdown,
    } = inputs;
    let mut reconcile = true;

    loop {
        if reconcile {
            reconcile = false;
            if device_io.allows_io() {
                let requests = receiver_requests.borrow_and_update().clone();
                let wanted = published.borrow_and_update().clone();
                manager.reconcile(&requests, &wanted, &channels).await;
            }
        }

        let deadline = manager.deadline(
            &receiver_requests.borrow(),
            device_io.allows_io(),
            &published.borrow(),
        );
        if deadline.is_some_and(|deadline| deadline <= Instant::now()) {
            reconcile = true;
            continue;
        }
        let has_pending_restores = manager.has_pending_restores();

        tokio::select! {
            biased;

            _ = &mut shutdown => {
                manager
                    .drain_for_shutdown(&mut events, &receiver_requests, &published, &channels)
                    .await;
                return ManagerCompletion::Graceful;
            }
            Some(event) = events.recv() => {
                reconcile |= manager.handle_session_event(
                    event,
                    device_io.allows_io(),
                    &receiver_requests,
                    &published,
                );
            }
            result = published.changed() => match result {
                Ok(()) => reconcile = true,
                Err(_) => return ManagerCompletion::Unexpected,
            },
            result = receiver_requests.changed() => match result {
                Ok(()) => reconcile = true,
                Err(_) => return ManagerCompletion::Unexpected,
            },
            allowed = device_io.changed() => match allowed {
                Some(true) => reconcile = true,
                Some(false) => {}
                None => return ManagerCompletion::Unexpected,
            },
            open = wait_for_registry_change(&mut registry_changes, has_pending_restores) => {
                if !open {
                    return ManagerCompletion::Unexpected;
                }
                if device_io.allows_io() {
                    manager.expedite_pending_restores();
                    reconcile = true;
                }
            }
            () = wait_for_deadline(deadline) => {
                reconcile = true;
            }
        }
    }
}
