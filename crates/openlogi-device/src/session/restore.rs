//! Firmware ownership that outlives the session which took it.
//!
//! A session that diverts controls owes the firmware a restore. When that
//! restore cannot complete — inventory replaced the transport, or a write
//! failed — the debt leaves the session as a [`PendingRestore`] token, which
//! the caller retains and retries on whatever channel inventory publishes
//! next.

use std::fmt;
use std::future::Future;
use std::sync::{Arc, Weak};

use hidpp::channel::HidppChannel;
use thiserror::Error;

use crate::{ChannelRegistry, DeviceRoute, SharedChannel};

/// What one kind of session writes to hand its controls back to the firmware.
pub trait RestorePlan {
    /// Whether every recorded control was written back through `current`.
    ///
    /// How a write is bounded and whether it is repeated is the plan's own
    /// policy: the host-switch plan times each write and tries it twice, the
    /// capture plan makes one untimed attempt. Each plan also stops early once
    /// `registry` withdraws `current`.
    fn restore_on(
        &self,
        current: &SharedChannel,
        registry: &ChannelRegistry,
    ) -> impl Future<Output = bool> + Send;
}

#[derive(Clone, Copy)]
enum RetiredChannelPolicy {
    /// Inventory declared the transport obsolete; wait for another current
    /// publication instead of writing underneath its replacement. Only
    /// holds while the retired channel has not yet been seen out of its
    /// route: see [`PendingRestore::retry`].
    ReplacementOnly,
    /// The session stopped normally but a restore write failed, so retrying
    /// the still-current original transport is safe.
    CurrentAllowed,
}

/// Opaque firmware ownership that survives the transport which armed it.
///
/// Every retry resolves the exact-route winner from the current inventory
/// publication. A running attempt retains its channel until its accepted write
/// finishes; idle tokens hold the retired channel weakly. The token is consumed
/// by every retry, and a failed retry returns it through
/// [`RestoreOutcome::RestorePending`], so callers cannot accidentally treat a
/// borrowed `false` as completion.
pub struct PendingRestore<P> {
    route: DeviceRoute,
    retired_channel: Weak<HidppChannel>,
    retired_policy: RetiredChannelPolicy,
    plan: P,
}

impl<P: fmt::Debug> fmt::Debug for PendingRestore<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingRestore")
            .field("route", &self.route)
            .field("plan", &self.plan)
            .finish_non_exhaustive()
    }
}

impl<P> PendingRestore<P> {
    pub(crate) fn owing(retired: &SharedChannel, plan: P) -> Self {
        Self {
            route: retired.route().clone(),
            retired_channel: Arc::downgrade(retired.channel()),
            retired_policy: RetiredChannelPolicy::ReplacementOnly,
            plan,
        }
    }

    pub(crate) fn without_channel(route: DeviceRoute, plan: P) -> Self {
        Self {
            route,
            retired_channel: Weak::new(),
            retired_policy: RetiredChannelPolicy::ReplacementOnly,
            plan,
        }
    }

    pub(crate) fn allow_current_channel(mut self) -> Self {
        self.retired_policy = RetiredChannelPolicy::CurrentAllowed;
        self
    }

    /// The reserved route.
    #[must_use]
    pub fn route(&self) -> &DeviceRoute {
        &self.route
    }

    /// What the next retry writes.
    pub(crate) fn plan(&self) -> &P {
        &self.plan
    }
}

impl<P: RestorePlan> PendingRestore<P> {
    /// Retry through the exact-route channel currently published by inventory.
    ///
    /// Success is accepted only if the same publication remains current after
    /// every awaited restore write. A concurrent replacement returns this
    /// token as pending, with every control still owed, so the new winner is
    /// restored on the next attempt.
    ///
    /// The retired channel is refused only while it has never left its
    /// route, as after a dead-channel report inventory has yet to act on.
    /// Once a retry finds the route empty or won by another channel,
    /// inventory has withdrawn it, and publishing that same connection again
    /// is a new publication. Inventory does exactly that with a cached
    /// channel whose node it unpublished for one pass; refusing it then would
    /// owe the restore, and block the successor, forever (#2674).
    /// The task owning this future must drive it to completion: dropping it
    /// can abandon a native write the host accepted. What a withdrawal of the
    /// publication ends is the plan's own policy.
    pub async fn retry(mut self, registry: &ChannelRegistry) -> RestoreOutcome<P> {
        let Some(current) = registry.lookup(&self.route) else {
            self.retired_policy = RetiredChannelPolicy::CurrentAllowed;
            return RestoreOutcome::RestorePending(self);
        };
        if self
            .retired_channel
            .upgrade()
            .is_some_and(|retired| Arc::ptr_eq(current.channel(), &retired))
        {
            if matches!(self.retired_policy, RetiredChannelPolicy::ReplacementOnly) {
                return RestoreOutcome::RestorePending(self);
            }
        } else {
            self.retired_policy = RetiredChannelPolicy::CurrentAllowed;
        }
        let restored = Box::pin(self.plan.restore_on(&current, registry)).await;
        if restored && registry.is_current(&current) {
            RestoreOutcome::Restored
        } else {
            RestoreOutcome::RestorePending(self)
        }
    }

    /// Retry through a route elected for the same physical device.
    ///
    /// The route sticks, so a later retry keeps following the device when the
    /// first elected transport is not published yet.
    /// Tokens return from a retry only after its accepted write has finished.
    /// The caller must keep both routes unavailable until completion.
    pub async fn retry_via(
        mut self,
        route: DeviceRoute,
        registry: &ChannelRegistry,
    ) -> RestoreOutcome<P> {
        self.route = route;
        self.retired_policy = RetiredChannelPolicy::CurrentAllowed;
        self.retry(registry).await
    }
}

/// How a session, or one later retry, left its firmware restoration.
#[must_use = "a pending restore must be retained until firmware ownership is released"]
pub enum RestoreOutcome<P> {
    /// Every control was restored on a publication that remained current.
    Restored,
    /// Restoration is incomplete. The caller must retain this token and retry
    /// it before arming a successor for the same physical device.
    RestorePending(PendingRestore<P>),
}

/// A setup failure plus any firmware ownership its rollback could not release.
#[derive(Debug, Error)]
#[error("{error}")]
pub struct SessionFailure<E, P> {
    #[source]
    error: E,
    /// Boxed: only a failed rollback carries one, and unboxed it would make
    /// every session `Result` as large as the token.
    pending_restore: Option<Box<PendingRestore<P>>>,
}

impl<E, P> SessionFailure<E, P> {
    pub(crate) fn clean(error: E) -> Self {
        Self {
            error,
            pending_restore: None,
        }
    }

    pub(crate) fn with_pending(error: E, pending: PendingRestore<P>) -> Self {
        Self {
            error,
            pending_restore: Some(Box::new(pending)),
        }
    }

    /// Split the setup error from firmware ownership the caller must retain.
    #[must_use]
    pub fn into_parts(self) -> (E, Option<PendingRestore<P>>) {
        (self.error, self.pending_restore.map(|pending| *pending))
    }
}

impl<E, P> From<E> for SessionFailure<E, P> {
    fn from(error: E) -> Self {
        Self::clean(error)
    }
}

pub(crate) async fn rollback_start<E, P: RestorePlan>(
    error: E,
    pending: Option<PendingRestore<P>>,
    registry: &ChannelRegistry,
) -> SessionFailure<E, P> {
    let Some(pending) = pending else {
        return SessionFailure::clean(error);
    };
    match pending.allow_current_channel().retry(registry).await {
        RestoreOutcome::Restored => SessionFailure::clean(error),
        RestoreOutcome::RestorePending(pending) => SessionFailure::with_pending(error, pending),
    }
}
