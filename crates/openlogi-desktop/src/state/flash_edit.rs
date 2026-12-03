//! Where the profile edits the settings app asks of one flash mouse (the
//! G700) stand: one at a time, from the click to the agent's answer and, for
//! a copy, until the copy's page shows on the mouse, and for a change to the
//! DPI modes, until a reading shows the mouse holds it. One state and one
//! transition per event, so an answer or a reading that arrives late cannot
//! undo a later edit.

use openlogi_core::binding::FlashWrite;
use openlogi_core::hid::{FlashProfiles, ProfileIndex};
use swr_core::Instant;

/// A copy of a flash profile asked of the mouse, until its new page shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingCopy {
    /// The page of the profile copied.
    from: u8,
    /// The pages listed and stored unlisted when the copy was asked: the
    /// copy lands on none of them, but on an erased page.
    known: Vec<u8>,
}

impl PendingCopy {
    /// The copy asked of `profile` on the mouse whose profiles read `profiles`.
    pub(crate) fn of(profiles: &FlashProfiles, profile: ProfileIndex) -> Option<Self> {
        Some(Self {
            from: profiles.page_of(profile)?,
            known: profiles
                .pages
                .iter()
                .copied()
                .chain(profiles.disabled.iter().map(|disabled| disabled.page))
                .collect(),
        })
    }

    /// The page the copy landed on, as `profiles` lists it: a page listed
    /// now that was neither listed nor stored before.
    fn landed(&self, profiles: &FlashProfiles) -> Option<u8> {
        let mut new = profiles
            .pages
            .iter()
            .filter(|page| !self.known.contains(page));
        match (new.next(), new.next()) {
            (Some(&page), None) => Some(page),
            _ => None,
        }
    }
}

/// The identity of one edit sent to the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Attempt(u64);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum State {
    /// No edit in flight.
    #[default]
    Idle,
    /// An edit was sent and its answer has not come.
    Submitting { attempt: Attempt, then: AfterAnswer },
    /// The agent queued a copy; it waits for the copy's page to show.
    AwaitingCopy { copy: PendingCopy, end: CopyEnd },
    /// The agent queued a change to the played profile's DPI modes; it waits
    /// for a reading that shows them, as the next change is built on that
    /// reading and replaces them whole.
    AwaitingModes(ModesEnd),
    /// The agent refused the last edit, and why.
    Refused(String),
}

/// Which idle reading of the mouse ends the wait for a copy that does not
/// show: one taken after the copy's write is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopyEnd {
    /// No reading has shown the write yet: an idle one may be from before
    /// the agent queued it.
    Unseen,
    /// A reading showed the write queued or running: the next idle one
    /// comes after it.
    Seen,
    /// The agent that queued the write left, dropping it or ending it
    /// first: an idle reading taken after `after`, the last reading seen
    /// before it left, decides. One from before, which a reconnect may
    /// hand back while the fresh one is read, does not.
    AgentLeft { after: Option<Instant> },
}

/// What an accepted edit waits for once the agent answers it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum AfterAnswer {
    /// Nothing: the next reading shows it, and no edit is built on it.
    Nothing,
    /// The copy's page.
    Copy(PendingCopy),
    /// A reading of the DPI modes it wrote.
    Modes,
}

/// Which idle reading ends the wait for DPI modes the agent queued.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ModesEnd {
    /// No idle reading has come since the agent answered: one may have been
    /// in flight from before, and show the modes the change replaces.
    #[default]
    Unseen,
    /// One idle reading came, without the write showing. The next one began
    /// after it, so after the answer: it shows the write queued or done.
    IdleOnce,
    /// A reading showed the write queued or running: the next idle one
    /// comes after it.
    Seen,
}

/// A copy that landed: the page it copied and the page it landed on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LandedCopy {
    pub(crate) from: u8,
    pub(crate) to: u8,
}

/// The profile edits of one flash mouse.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FlashEdits {
    last: u64,
    state: State,
    /// When the latest completed reading of the mouse's profiles was taken.
    last_read: Option<Instant>,
}

impl FlashEdits {
    /// Start an edit — a copy carries what it copies — and return its
    /// identity, or `None` while another edit is in flight: the settings app
    /// offers none then.
    pub(crate) fn begin(&mut self, copy: Option<PendingCopy>) -> Option<Attempt> {
        self.start(copy.map_or(AfterAnswer::Nothing, AfterAnswer::Copy))
    }

    /// Start a change to the played profile's DPI modes, like [`Self::begin`].
    pub(crate) fn begin_modes(&mut self) -> Option<Attempt> {
        self.start(AfterAnswer::Modes)
    }

    fn start(&mut self, then: AfterAnswer) -> Option<Attempt> {
        if self.busy() {
            return None;
        }
        self.last += 1;
        let attempt = Attempt(self.last);
        self.state = State::Submitting { attempt, then };
        Some(attempt)
    }

    /// The mouse took a DPI the agent saves to its played profile's DPI
    /// mode, a write the agent queues. Until a reading shows it, the modes
    /// read before are stale, so no change built on them is offered. An edit
    /// already in flight is left to end as it does.
    pub(crate) fn dpi_saved(&mut self) {
        if !self.busy() {
            self.state = State::AwaitingModes(ModesEnd::Unseen);
        }
    }

    /// The agent answered `attempt`, or it could not be sent (`Err`). An
    /// answer to any other attempt is stale and changes nothing.
    pub(crate) fn answered(&mut self, attempt: Attempt, result: Result<(), String>) {
        let State::Submitting {
            attempt: current,
            then,
        } = &self.state
        else {
            return;
        };
        if *current != attempt {
            return;
        }
        self.state = match (result, then.clone()) {
            (Err(error), _) => State::Refused(error),
            (Ok(()), AfterAnswer::Copy(copy)) => State::AwaitingCopy {
                copy,
                end: CopyEnd::Unseen,
            },
            (Ok(()), AfterAnswer::Modes) => State::AwaitingModes(ModesEnd::Unseen),
            (Ok(()), AfterAnswer::Nothing) => State::Idle,
        };
    }

    /// The agent the copy was asked of left. It drops a queued write and
    /// ends a running one before it goes, so the first idle reading taken
    /// after this, from whichever agent answers next, says whether the copy
    /// landed.
    ///
    /// DPI modes it queued are waited for afresh: the reading a reconnect
    /// hands back first may be one from before.
    pub(crate) fn agent_left(&mut self) {
        match &mut self.state {
            State::AwaitingCopy { end, .. } if *end == CopyEnd::Unseen => {
                *end = CopyEnd::AgentLeft {
                    after: self.last_read,
                };
            }
            State::AwaitingModes(end) => *end = ModesEnd::Unseen,
            _ => {}
        }
    }

    /// A completed reading of the mouse's profiles, taken at `read_at`.
    /// Returns the copy it shows landed, whose page takes its source's
    /// OpenLogi bindings. A copy whose write failed, or ended without a page
    /// to show for it, is given up.
    pub(crate) fn reading(
        &mut self,
        profiles: &FlashProfiles,
        read_at: Instant,
    ) -> Option<LandedCopy> {
        let fresh = |after: Option<Instant>| after.is_none_or(|after| read_at > after);
        self.last_read = self.last_read.max(Some(read_at));
        if let State::AwaitingModes(end) = &mut self.state {
            *end = match (&profiles.write, *end) {
                (FlashWrite::Pending | FlashWrite::Writing, _) => ModesEnd::Seen,
                (FlashWrite::Idle, ModesEnd::Unseen) => ModesEnd::IdleOnce,
                (FlashWrite::Idle, ModesEnd::IdleOnce | ModesEnd::Seen)
                | (FlashWrite::Failed(_), _) => {
                    self.state = State::Idle;
                    return None;
                }
            };
            return None;
        }
        let State::AwaitingCopy { copy, end } = &mut self.state else {
            return None;
        };
        if let CopyEnd::AgentLeft { after } = *end
            && !fresh(after)
        {
            return None;
        }
        match &profiles.write {
            FlashWrite::Pending | FlashWrite::Writing => {
                *end = CopyEnd::Seen;
                None
            }
            FlashWrite::Failed(_) => {
                self.state = State::Idle;
                None
            }
            FlashWrite::Idle => {
                let landed = copy.landed(profiles).map(|to| LandedCopy {
                    from: copy.from,
                    to,
                });
                if landed.is_some() || *end != CopyEnd::Unseen {
                    self.state = State::Idle;
                }
                landed
            }
        }
    }

    /// Whether an edit is in flight: sent and unanswered, a copy that has
    /// not shown yet, or DPI modes no reading shows yet.
    #[must_use]
    pub(crate) fn busy(&self) -> bool {
        matches!(
            self.state,
            State::Submitting { .. } | State::AwaitingCopy { .. } | State::AwaitingModes(_)
        )
    }

    /// Whether it waits for a reading of DPI modes the agent queued, which
    /// only another reading ends.
    #[must_use]
    pub(crate) fn awaits_modes(&self) -> bool {
        matches!(self.state, State::AwaitingModes(_))
    }

    /// Why the agent refused the last edit.
    #[must_use]
    pub(crate) fn refusal(&self) -> Option<&str> {
        match &self.state {
            State::Refused(error) => Some(error),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
