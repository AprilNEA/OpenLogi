//! The foreground observer's two lifecycles as plain state, apart from the
//! thread and the locks that drive them: who holds the one selected source,
//! and what the observer worker has published.

use std::mem;

use crate::ForegroundApp;

#[cfg(test)]
mod tests;

/// `S` is the source and `W` the worker that observes with it. The source sits
/// here while idle and travels with the worker while it observes, so it is
/// never in two places, and only the named transitions move it.
pub(super) struct ObserverLifecycle<S, W> {
    stage: Stage<S, W>,
}

enum Stage<S, W> {
    Idle {
        source: S,
    },
    Observing {
        worker: W,
    },
    /// The last observer left, and its worker is being joined outside the
    /// controller's lock. The source comes back with it; until then callers
    /// wait.
    Stopping,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Start<E> {
    /// A worker already observes or is stopping, so nothing launched.
    Busy,
    Started,
    /// The launch failed and gave the source back, which stays idle.
    Failed(E),
}

impl<S, W> ObserverLifecycle<S, W> {
    pub(super) const fn new(source: S) -> Self {
        Self {
            stage: Stage::Idle { source },
        }
    }

    pub(super) const fn is_stopping(&self) -> bool {
        matches!(self.stage, Stage::Stopping)
    }

    pub(super) const fn idle_source(&mut self) -> Option<&mut S> {
        match &mut self.stage {
            Stage::Idle { source } => Some(source),
            Stage::Observing { .. } | Stage::Stopping => None,
        }
    }

    pub(super) const fn worker(&self) -> Option<&W> {
        match &self.stage {
            Stage::Observing { worker } => Some(worker),
            Stage::Idle { .. } | Stage::Stopping => None,
        }
    }

    /// `launch` runs mid-transition under the caller's lock and must not
    /// unwind: an unwind would lose the source and leave the lifecycle
    /// [`Stopping`](Stage::Stopping) for good.
    pub(super) fn start<E>(&mut self, launch: impl FnOnce(S) -> Result<W, (S, E)>) -> Start<E> {
        self.step(|stage| match stage {
            Stage::Idle { source } => match launch(source) {
                Ok(worker) => (Stage::Observing { worker }, Start::Started),
                Err((source, error)) => (Stage::Idle { source }, Start::Failed(error)),
            },
            busy @ (Stage::Observing { .. } | Stage::Stopping) => (busy, Start::Busy),
        })
    }

    /// The worker is stopped and joined outside the lock.
    pub(super) fn stop(&mut self) -> Option<W> {
        self.step(|stage| match stage {
            Stage::Observing { worker } => (Stage::Stopping, Some(worker)),
            other @ (Stage::Idle { .. } | Stage::Stopping) => (other, None),
        })
    }

    /// `source` is the one the joined worker gave back, or the one that replaced it
    /// when the worker panicked and lost it.
    ///
    /// Ignored in any other stage. Nothing else leaves `Stopping`, so only
    /// the caller holding the worker [`Self::stop`] took ends a stop.
    pub(super) fn stopped(&mut self, source: S) {
        self.step(|stage| match stage {
            Stage::Stopping => (Stage::Idle { source }, ()),
            other @ (Stage::Idle { .. } | Stage::Observing { .. }) => (other, ()),
        });
    }

    /// `Stopping` stands in while `transition` runs; see [`Self::start`].
    fn step<T>(&mut self, transition: impl FnOnce(Stage<S, W>) -> (Stage<S, W>, T)) -> T {
        let (stage, output) = transition(mem::replace(&mut self.stage, Stage::Stopping));
        self.stage = stage;
        output
    }
}

pub(super) struct Feed {
    session: Session,
}

enum Session {
    Inactive,
    /// `latest` is `None` until the worker's first change.
    Active {
        latest: Option<Published>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Published {
    /// Orders the active session's changes from 1, so a subscriber drops a
    /// change older than one it already received. Versions restart with
    /// each session: one ends only after its last subscriber left, and none
    /// joins until it has, so no subscriber sees two sessions.
    pub(super) version: u64,
    pub(super) app: Option<ForegroundApp>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ActiveSnapshot {
    Idle,
    /// `None` until the worker's first change.
    Active(Option<ForegroundApp>),
}

impl Feed {
    pub(super) const fn new() -> Self {
        Self {
            session: Session::Inactive,
        }
    }

    pub(super) fn begin(&mut self) {
        self.session = Session::Active { latest: None };
    }

    pub(super) fn finish(&mut self) {
        self.session = Session::Inactive;
    }

    /// `None` when no session is active or `app` repeats the latest change.
    pub(super) fn publish(&mut self, app: Option<ForegroundApp>) -> Option<&Published> {
        let Session::Active { latest } = &mut self.session else {
            return None;
        };
        let version = match latest {
            Some(published) if published.app == app => return None,
            Some(published) => published.version + 1,
            None => 1,
        };
        Some(latest.insert(Published { version, app }))
    }

    pub(super) const fn latest(&self) -> Option<&Published> {
        match &self.session {
            Session::Active { latest } => latest.as_ref(),
            Session::Inactive => None,
        }
    }

    pub(super) fn snapshot(&self) -> ActiveSnapshot {
        match &self.session {
            Session::Inactive => ActiveSnapshot::Idle,
            Session::Active { latest } => {
                ActiveSnapshot::Active(latest.as_ref().and_then(|published| published.app.clone()))
            }
        }
    }
}
