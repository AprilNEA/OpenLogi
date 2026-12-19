//! Physical-device attribution for macOS button events whose HID sender is zero.

use std::collections::HashMap;

use super::hid_watch::{ButtonValues, HidWatch};
use crate::EventDevice;

/// How the backing HID event identified the device behind a button event.
pub(super) enum ButtonSender {
    /// No HID event backs the `CGEvent`: software posted it, so it has no
    /// physical device to attribute and must not touch any held press.
    Posted,
    /// The HID sender resolved to this device.
    Device { sender_id: u64, device: EventDevice },
    /// A HID sender whose registry lookup is still out: a device back from a
    /// power cycle under a new id. Its events are unattributed until the
    /// answer lands.
    Pending,
    /// A HID event with sender id zero, which macOS 27 reports for some
    /// physical button transitions.
    Unidentified,
}

impl ButtonSender {
    /// Classify `event_sender_id`'s result: `None` is a posted event, zero is
    /// a sender-less HID event, anything else names a device via `lookup`, or
    /// is [`Self::Pending`] while `lookup` has no answer yet.
    pub(super) fn from_sender_id(
        sender_id: Option<u64>,
        lookup: impl FnOnce(u64) -> Option<EventDevice>,
    ) -> Self {
        match sender_id {
            None => Self::Posted,
            Some(0) => Self::Unidentified,
            Some(sender_id) => {
                lookup(sender_id).map_or(Self::Pending, |device| Self::Device { sender_id, device })
            }
        }
    }
}

/// What a mouse's HID element reports for the queried button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ButtonState {
    Pressed,
    Released,
    /// The device has the button but its state could not be read.
    Unknown,
}

#[derive(Clone, Debug)]
struct ButtonCandidate {
    device: EventDevice,
    state: ButtonState,
}

/// Releases still owed by identified presses that read released and by
/// passed-through presses no device record can place. Arrivals are charged
/// against that set and cannot outnumber it: a full charge settles both to
/// empty, which is the only way either is cleared.
#[derive(Debug, Default)]
struct PendingReleases {
    identified: HashMap<u64, EventDevice>,
    unplaced: usize,
    arrived: usize,
}

impl PendingReleases {
    fn pending(&self) -> usize {
        (self.unplaced + self.identified.len()).saturating_sub(self.arrived)
    }

    fn settle(&mut self) {
        if self.pending() == 0 {
            self.identified.clear();
            self.unplaced = 0;
            self.arrived = 0;
        }
    }

    fn note_arrived(&mut self) {
        self.arrived += 1;
        self.settle();
    }

    /// `device` pressed again, so its queued release already arrived and may
    /// be one of the charges.
    fn forget_device(&mut self, device: &EventDevice) {
        let before = self.identified.len();
        self.identified.retain(|_, held| held != device);
        let dropped = before - self.identified.len();
        self.arrived = self.arrived.saturating_sub(dropped);
        self.settle();
    }
}

/// Every unreleased press of one button. [`HoldTracker::transition`] is the
/// only writer.
#[derive(Debug, Default)]
struct ButtonHolds {
    /// Identified devices holding the button, keyed by HID sender id.
    identified: HashMap<u64, EventDevice>,
    /// Identified presses whose mouse read released, or unreadable when a
    /// sender-less release may have been theirs, plus passed-through presses
    /// no record can place. Their releases contest the holder's until the
    /// charges in [`PendingReleases`] catch the set.
    pending: PendingReleases,
    /// The holder a contested release cancelled, which may have been its
    /// own: its identified release, or its unplug, proves it was another
    /// pending one's.
    contested_holder: Option<EventDevice>,
    /// Release-pending sender ids as of the last attribution. One still
    /// pending a whole hold later lost its release, so the next attribution
    /// drops it.
    released_at_attribution: Vec<u64>,
    /// The sender-less press attributed by the `IOHIDManager` fallback.
    senderless: Option<EventDevice>,
    /// Sender-less presses refused attribution, each as the mice that may
    /// have made it: those otherwise unaccounted for that read pressed (or
    /// unreadable) when it arrived and still do.
    refused: Vec<Vec<EventDevice>>,
}

/// A sender-less transition's attribution, and the attributed presses it
/// dropped without their release, whose holds the runtime must now cancel.
type Resolved = (Option<EventDevice>, Vec<EventDevice>);

impl ButtonHolds {
    fn is_empty(&self) -> bool {
        self.identified.is_empty()
            && self.pending.identified.is_empty()
            && self.senderless.is_none()
            && self.refused.is_empty()
    }

    /// Forget holders the poll no longer sees pressed: their release was
    /// lost, e.g. the mouse was unplugged mid-press, or is still queued.
    /// They only ever veto attribution, so dropping one early is harmless;
    /// identified ones still plugged in move into [`PendingReleases`].
    /// Returns how many refused presses ended with a suspect still plugged
    /// in, whose release may be the queued one.
    fn prune(&mut self, candidates: &[ButtonCandidate]) -> usize {
        let may_hold = |device: &EventDevice| {
            matches!(
                polled_state(candidates, device),
                Some(ButtonState::Pressed | ButtonState::Unknown)
            )
        };
        let plugged_in = |device: &EventDevice| polled_state(candidates, device).is_some();
        for (sender_id, held) in self.identified.extract_if(|_, held| !may_hold(held)) {
            if plugged_in(&held) {
                self.pending.identified.insert(sender_id, held);
            }
        }
        // An unplugged mouse's release will never arrive. Leave arrived
        // charges alone: one may belong to a mouse that is still plugged in,
        // and spending it here makes the survivor look already released. The
        // release event that observes the disconnect is contested from the
        // pre-prune pending set instead.
        self.pending.identified.retain(|_, held| plugged_in(held));
        if self
            .contested_holder
            .take_if(|held| !plugged_in(held))
            .is_some()
        {
            self.pending.note_arrived();
        } else {
            self.pending.settle();
        }
        let mut queued = 0;
        self.refused.retain_mut(|suspects| {
            let any_plugged_in = suspects.iter().any(plugged_in);
            suspects.retain(|suspect| may_hold(suspect));
            queued += usize::from(suspects.is_empty() && any_plugged_in);
            !suspects.is_empty()
        });
        queued
    }

    /// Drop `device`'s released press as it presses anew: its release
    /// arrived before this press, sender-less, so may be among the charged.
    fn pressed_anew(&mut self, device: &EventDevice) {
        self.pending.forget_device(device);
    }

    /// Count the unreadable identified presses a sender-less release may
    /// have ended among the pending releases.
    fn pend_unreadable(&mut self, may_end: impl Fn(&EventDevice) -> bool) {
        let unreadable = self.identified.extract_if(|_, held| may_end(held));
        self.pending.identified.extend(unreadable);
    }

    /// Clear `device` from every refused press: a device holds one press at
    /// most, and that one is accounted for elsewhere or just ended.
    fn disown(&mut self, device: &EventDevice) {
        for suspects in &mut self.refused {
            suspects.retain(|suspect| suspect != device);
        }
        self.refused.retain(|suspects| !suspects.is_empty());
    }

    /// Whether `device` certainly holds the button under a recorded press,
    /// so its pressed state proves nothing about a new one. A refused press
    /// with several suspects pins none of them: all but one may be pressing
    /// anew.
    fn accounts_for(&self, device: &EventDevice) -> bool {
        self.senderless.as_ref() == Some(device)
            || self.identified.values().any(|held| held == device)
            || self
                .refused
                .iter()
                .any(|suspects| matches!(suspects.as_slice(), [suspect] if suspect == device))
    }

    fn senderless_press(&mut self, candidates: Option<&[ButtonCandidate]>) -> Resolved {
        let Some(candidates) = candidates else {
            return (None, Vec::new());
        };
        let queued = self.prune(candidates);
        let mut invalidated = Vec::new();
        // The holder cannot press the button again, so while it may still
        // hold, this press is some other, possibly unseen, device's.
        let holder_may_hold = match &self.senderless {
            Some(held) => match polled_state(candidates, held) {
                Some(ButtonState::Pressed | ButtonState::Unknown) => true,
                // The holder's release was lost, e.g. it was unplugged, or is
                // still queued; either way it can no longer be recognized.
                Some(ButtonState::Released) | None => {
                    invalidated.extend(self.senderless.take());
                    false
                }
            },
            None => false,
        };
        let unaccounted: Vec<_> = candidates
            .iter()
            .filter(|candidate| !self.accounts_for(&candidate.device))
            .cloned()
            .collect();
        let source = if holder_may_hold {
            None
        } else {
            unique_pressed_logitech(&unaccounted)
        };
        if source.is_some() {
            self.senderless.clone_from(&source);
            self.pending.unplaced = queued;
            for sender_id in std::mem::take(&mut self.released_at_attribution) {
                self.pending.identified.remove(&sender_id);
            }
            self.released_at_attribution = self.pending.identified.keys().copied().collect();
            if let Some(device) = &source {
                self.pressed_anew(device);
            }
            self.pending.settle();
        } else {
            self.pending.unplaced += queued;
            let suspects: Vec<_> = unaccounted
                .into_iter()
                .filter(|candidate| candidate.state != ButtonState::Released)
                .map(|candidate| candidate.device)
                .collect();
            if let [suspect] = suspects.as_slice()
                && polled_state(candidates, suspect) == Some(ButtonState::Pressed)
            {
                self.pressed_anew(suspect);
            }
            if !suspects.is_empty() {
                self.refused.push(suspects);
            } else if holder_may_hold {
                self.pending.unplaced += 1;
            }
        }
        (source, invalidated)
    }

    /// A sender-less release ends the attributed press only once its holder
    /// reads released and no other recorded press may have just ended; any
    /// other release ends a refused press, whose record the poll prunes once
    /// its suspects read released, or a pending one. The poll is skipped
    /// only with nothing recorded: without it a stale record would pin its
    /// mouse for good.
    fn senderless_release(
        &mut self,
        poll: impl FnOnce() -> Option<Vec<ButtonCandidate>>,
    ) -> Resolved {
        if self.is_empty() {
            return (None, Vec::new());
        }
        let Some(candidates) = poll() else {
            return (None, self.senderless.take().into_iter().collect());
        };
        // Whether this may end another recorded press, whose raw press the
        // runtime passed through: suppressing its release would leave that
        // press stuck down.
        let may_end =
            |device: &EventDevice| polled_state(&candidates, device) != Some(ButtonState::Pressed);
        let refused_may_end = self.refused.iter().flatten().any(may_end);
        // Whether this may end a refused press that stays recorded, so cannot
        // be charged to the pending releases; the refused presses the prune
        // ends join them instead.
        let refused_may_make = self.refused.iter().any(|suspects| {
            let state = |suspect| polled_state(&candidates, suspect);
            suspects.iter().any(|suspect| {
                matches!(
                    state(suspect),
                    Some(ButtonState::Released | ButtonState::Unknown)
                )
            }) && suspects.iter().any(|suspect| {
                matches!(
                    state(suspect),
                    Some(ButtonState::Pressed | ButtonState::Unknown)
                )
            })
        });
        let identified_may_end = self.identified.values().any(may_end);
        // A release still queued before this poll can be the one arriving now.
        // Prune may drop an unplugged mouse and settle the rest, which would
        // hide that pending release and let this event take the holder's identity.
        let pending_before = self.pending.pending() > 0;
        self.pending.unplaced += self.prune(&candidates);
        // This may be the sender-less release of an identified press that
        // reads released or unreadable, which would never reach its hold.
        let mut invalidated: Vec<_> = self
            .pending
            .identified
            .values()
            .chain(self.identified.values().filter(|held| may_end(held)))
            .cloned()
            .collect();
        let contested =
            refused_may_end || identified_may_end || pending_before || self.pending.pending() > 0;
        let holder = self
            .senderless
            .take()
            .map(|held| (polled_state(&candidates, &held), held));
        if !matches!(holder, Some((Some(ButtonState::Released), _)) if !contested) {
            self.pend_unreadable(may_end);
        }
        match holder {
            // Not the holder's, so a pending or refused press's. An
            // unplugged holder's release, like an unplugged suspect's, is
            // not expected.
            None | Some((Some(ButtonState::Pressed) | None, _)) if !refused_may_make => {
                self.pending.note_arrived();
            }
            Some((Some(ButtonState::Released), _)) if !contested => {}
            Some((Some(_), ref held)) if !refused_may_make => {
                self.contested_holder = Some(held.clone());
            }
            _ => {}
        }
        let Some((state, held)) = holder else {
            return (None, invalidated);
        };
        match state {
            Some(ButtonState::Released) if !contested => (Some(held), invalidated),
            Some(ButtonState::Pressed) => {
                self.senderless = Some(held);
                (None, invalidated)
            }
            // Unreadable, unplugged or contested: whose release this is is
            // unknowable, so the attributed hold is cancelled and the
            // release passed through rather than guessed at.
            Some(ButtonState::Released | ButtonState::Unknown) | None => {
                invalidated.push(held);
                (None, invalidated)
            }
        }
    }
}

/// Every button's unreleased presses, keyed by CoreGraphics button number.
#[derive(Debug, Default)]
struct HoldTracker {
    holds: HashMap<i64, ButtonHolds>,
    /// The devices of presses dropped without their release; read and
    /// cleared by [`SenderlessButtonResolver::take_invalidated_sources`].
    invalidated_sources: Vec<EventDevice>,
}

/// Resolves and caches device identity across a sender-less down/up pair.
///
/// Owns the tap thread's [`HidWatch`], which scroll attribution reads too.
pub(super) struct SenderlessButtonResolver {
    hid: Option<HidWatch>,
    tracker: HoldTracker,
}

impl SenderlessButtonResolver {
    pub(super) fn new() -> Self {
        Self {
            hid: HidWatch::start(),
            tracker: HoldTracker::default(),
        }
    }

    #[cfg(test)]
    pub(super) fn unavailable() -> Self {
        Self {
            hid: None,
            tracker: HoldTracker::default(),
        }
    }

    /// The watcher of the mice IOKit reports, when it could be started.
    pub(super) fn hid(&self) -> Option<&HidWatch> {
        self.hid.as_ref()
    }

    /// The devices whose press the most recent [`Self::resolve`] call
    /// dropped without a recognizable release: a sender-less holder that
    /// became unreadable, whose release was lost (e.g. it was unplugged), or
    /// whose release may be another press's; and identified presses already
    /// reading released when a sender-less release arrived, which may be
    /// theirs. The runtime uses this to cancel the holds those devices began
    /// directly. Clears on read so a later, unrelated call doesn't see a
    /// stale value.
    pub(super) fn take_invalidated_sources(&mut self) -> Vec<EventDevice> {
        std::mem::take(&mut self.tracker.invalidated_sources)
    }

    /// Drop every cached attribution. The OS tap being disabled and
    /// re-enabled (`TapDisabledByTimeout`/`TapDisabledByUserInput`) can drop
    /// button-up events without this resolver ever seeing them, so a cached
    /// source would otherwise outlive the physical hold it was attributed to
    /// and later mis-attribute an unrelated button's release.
    pub(super) fn cancel_all(&mut self) {
        self.tracker.holds.clear();
    }

    pub(super) fn resolve(
        &mut self,
        button_number: i64,
        pressed: bool,
        sender: ButtonSender,
    ) -> Option<EventDevice> {
        let Self { hid, tracker } = self;
        tracker.transition(button_number, pressed, sender, || {
            let usage = u32::try_from(button_number + 1).ok()?;
            let devices = hid.as_ref()?.poll_button(usage)?;
            Some(
                devices
                    .into_iter()
                    .filter_map(candidate_for_button)
                    .collect(),
            )
        })
    }
}

impl HoldTracker {
    /// [`SenderlessButtonResolver::resolve`] with the `IOHIDManager` read
    /// injected as `poll` (`None` when no manager is available), so it can be
    /// exercised without hardware — see the tests module.
    fn transition(
        &mut self,
        button_number: i64,
        pressed: bool,
        sender: ButtonSender,
        poll: impl FnOnce() -> Option<Vec<ButtonCandidate>>,
    ) -> Option<EventDevice> {
        let holds = self.holds.entry(button_number).or_default();
        let (device, invalidated) = match sender {
            ButtonSender::Posted | ButtonSender::Pending => (None, Vec::new()),
            ButtonSender::Device { sender_id, device } => {
                if pressed {
                    // The press a refused one's poll saw this device making
                    // is this one, delivered late, not the refused press.
                    holds.disown(&device);
                    holds.pressed_anew(&device);
                    holds.identified.insert(sender_id, device.clone());
                } else if holds.identified.remove(&sender_id).is_none()
                    && holds.pending.identified.remove(&sender_id).is_none()
                {
                    // No identified press to end, so this ends a sender-less one.
                    if holds.senderless.as_ref() == Some(&device) {
                        holds.senderless = None;
                    }
                    if holds
                        .contested_holder
                        .take_if(|held| *held == device)
                        .is_some()
                    {
                        holds.pending.note_arrived();
                    }
                    holds.disown(&device);
                }
                (Some(device), Vec::new())
            }
            ButtonSender::Unidentified if pressed => holds.senderless_press(poll().as_deref()),
            ButtonSender::Unidentified => holds.senderless_release(poll),
        };
        self.invalidated_sources.extend(invalidated);
        if self
            .holds
            .get(&button_number)
            .is_some_and(ButtonHolds::is_empty)
        {
            self.holds.remove(&button_number);
        }
        device
    }
}

/// `device`'s polled state, or `None` when no polled mouse matches it. Any
/// matching mouse pressed counts as pressed, and any unreadable one as
/// unknown, so look-alike mice never make a hold look released.
fn polled_state(candidates: &[ButtonCandidate], device: &EventDevice) -> Option<ButtonState> {
    candidates
        .iter()
        .filter(|candidate| candidate.device == *device)
        .map(|candidate| candidate.state)
        .reduce(|state, other| match (state, other) {
            (ButtonState::Unknown, _) | (_, ButtonState::Unknown) => ButtonState::Unknown,
            (ButtonState::Pressed, _) | (_, ButtonState::Pressed) => ButtonState::Pressed,
            (ButtonState::Released, ButtonState::Released) => ButtonState::Released,
        })
}

/// The device's state for button `usage`, or `None` when it has no such
/// button. The watcher only lists devices exposing a mouse usage, so every
/// device here is a potential source; any read that fails reports
/// [`ButtonState::Unknown`] instead of dropping the device.
fn candidate_for_button((device, values): ButtonValues) -> Option<ButtonCandidate> {
    Some(ButtonCandidate {
        device,
        state: button_state(values)?,
    })
}

/// Fold a device's values for one button into its state: pressed if any
/// element reads pressed, unknown if any could not be read or the elements
/// could not be listed, `None` if it has no such button.
fn button_state(values: Option<Vec<Option<isize>>>) -> Option<ButtonState> {
    let Some(values) = values else {
        return Some(ButtonState::Unknown);
    };
    let mut state = None;
    for value in values {
        match value {
            Some(0) => state = state.or(Some(ButtonState::Released)),
            Some(_) => return Some(ButtonState::Pressed),
            None => state = Some(ButtonState::Unknown),
        }
    }
    state
}

/// The one Logitech device holding the button, provided every other
/// potential source is confirmed released.
fn unique_pressed_logitech(candidates: &[ButtonCandidate]) -> Option<EventDevice> {
    if candidates
        .iter()
        .any(|candidate| candidate.state == ButtonState::Unknown)
    {
        return None;
    }
    let mut pressed = candidates
        .iter()
        .filter(|candidate| candidate.state == ButtonState::Pressed);
    let source = pressed.next()?;
    if pressed.next().is_some() || !source.device.is_logitech() {
        return None;
    }
    Some(source.device.clone())
}

#[cfg(test)]
mod tests;
