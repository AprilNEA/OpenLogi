//! Agent-owned Actions Ring invocation and selection state.
//!
//! The overlay receives an opaque session and a read-only presentation
//! snapshot. Executable actions remain in the agent, and IPC commands can
//! select only a slot from that authoritative snapshot.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use openlogi_core::action_ring::DISPLAY_LIFETIME;
use openlogi_core::binding::{
    Action, ActionRingIcon, ActionRingLayout, ActionRingSize, ActionRingSlot, RingLink, RingTarget,
};
use openlogi_hid::DeviceRoute;
use openlogi_ipc::{
    ActionRingCommandError, ActionRingInvocation, ActionRingPresentation, Generation, OBSERVE_HOLD,
    RingObservation,
};
use tokio::sync::watch;
use tokio::time::Instant;

/// Slack between the window closing and the session expiring.
///
/// The two clocks do not start together: a session is stamped in `begin`,
/// while the overlay's timer starts only once the long poll has delivered the
/// invocation and the window is up. Giving them equal durations expired the
/// session *before* the ring the user could still click disappeared, and a
/// click landing in that tail returned `SessionNotFound` — the window closed
/// and the action silently did not run. This covers that gap plus the click's
/// round-trip back.
const SESSION_GRACE: Duration = Duration::from_secs(3);

/// How long a session lives after [`ActionRingManager::begin`] opens it.
///
/// No session outlives this: hover, activation, and cancel all find an older
/// one expired. Work that must not outlast a session, but may never hear it
/// close (the overlay can exit without cancelling), ends this long after the
/// session opened.
pub const SESSION_LIFETIME: Duration = DISPLAY_LIFETIME.saturating_add(SESSION_GRACE);

/// How long the trigger must stay down after the ring opens for its release
/// to choose.
///
/// A shorter press is a click: the ring stays open for the pointer to pick a
/// slot, so a hand still moving the mouse as it clicks cannot run an action
/// it only passed over.
pub const HOLD_TO_CHOOSE: Duration = Duration::from_millis(250);

/// Immutable input used to open one ring session.
pub struct ActionRingSessionSpec {
    /// Config key of the device whose control opened the ring.
    pub device_key: String,
    /// HID++ route used for feedback when both config and capabilities allow it.
    pub haptic_route: Option<DeviceRoute>,
    /// Exact layout the agent will execute for this session.
    pub layout: ActionRingLayout,
    /// Named layouts snapshotted with the root.
    pub rings: BTreeMap<String, ActionRingLayout>,
    /// Configured UI locale, or `None` to follow the overlay host's system locale.
    pub language: Option<String>,
    /// How large the overlay draws the ring.
    pub size: ActionRingSize,
}

/// A validated slot activation returned to the action dispatcher.
pub enum ActionRingActivation {
    /// Dispatch an ordinary action.
    Run(RingLeaf),
    /// Transfer haptic ownership to the child session.
    Opened {
        /// New session id.
        session_id: u64,
        /// Route inherited from the parent.
        haptic_route: Option<DeviceRoute>,
    },
}

/// Action and device route for a selected leaf.
pub struct RingLeaf {
    /// Config key of the device whose control opened the ring.
    pub device_key: String,
    /// Action snapshotted when the ring opened.
    pub action: Action,
    /// Route of the triggering device when activation feedback is available.
    pub haptic_route: Option<DeviceRoute>,
}

/// A validated hover transition that may play feedback.
#[derive(Debug, PartialEq, Eq)]
pub struct ActionRingHover {
    /// Route of the triggering device when hover feedback is available.
    pub haptic_route: Option<DeviceRoute>,
}

/// What releasing the trigger that opened the ring did to it.
pub enum ActionRingRelease {
    /// Nothing closed: the press was a click, which leaves the ring open for
    /// the pointer, or no ring was waiting on a held trigger.
    Kept,
    /// Held with no slot highlighted, so the ring closed without an action.
    Cancelled {
        /// The session that closed.
        session_id: u64,
    },
    /// Held over a slot, so the ring closed and that slot's action runs.
    Activated {
        /// The session that closed.
        session_id: u64,
        /// The action to run.
        activation: ActionRingActivation,
    },
}

struct Session {
    id: u64,
    slots: BTreeMap<ActionRingSlot, ActionRingPresentation>,
    language: Option<String>,
    size: ActionRingSize,
    device_key: String,
    haptic_route: Option<DeviceRoute>,
    actions: BTreeMap<ActionRingSlot, RingTarget>,
    phase: RingPhase,
    hovered: Option<ActionRingSlot>,
    opened_at: Instant,
}

enum RingPhase {
    RootHeld(BTreeMap<String, ActionRingLayout>),
    RootClick(BTreeMap<String, ActionRingLayout>),
    ChildClick { parent: u64 },
}

#[derive(Clone, Copy)]
enum RingEvent<'a> {
    Release,
    OpenChild { name: &'a str, parent: u64 },
}

enum RingChange {
    Released,
    Opened(ActionRingLayout),
}

impl RingPhase {
    fn transition(&mut self, event: RingEvent<'_>) -> Option<RingChange> {
        match event {
            RingEvent::Release => {
                let Self::RootHeld(rings) = self else {
                    return None;
                };
                *self = Self::RootClick(std::mem::take(rings));
                Some(RingChange::Released)
            }
            RingEvent::OpenChild { name, parent } => {
                let (Self::RootHeld(rings) | Self::RootClick(rings)) = self else {
                    return None;
                };
                let layout = rings.remove(name)?;
                *self = Self::ChildClick { parent };
                Some(RingChange::Opened(layout))
            }
        }
    }
}

impl Session {
    fn set_layout(&mut self, layout: ActionRingLayout) {
        let mut actions = BTreeMap::new();
        let mut slots = BTreeMap::new();
        for (slot, entry) in layout.slots {
            let (action, custom_icon, custom_label) = entry.into_parts();
            let (label, icon, literal) = match &action {
                RingTarget::Action(leaf) => (
                    leaf.action().label(),
                    ActionRingIcon::for_action(leaf.action()),
                    custom_label.is_some(),
                ),
                RingTarget::Ring(RingLink::OpenRing(name)) => {
                    (name.clone(), ActionRingIcon::Layers, true)
                }
            };
            slots.insert(
                slot,
                ActionRingPresentation {
                    label: custom_label.unwrap_or(label),
                    literal,
                    icon: custom_icon.unwrap_or(icon),
                    opens_ring: matches!(action, RingTarget::Ring(_)),
                },
            );
            actions.insert(slot, action);
        }
        self.slots = slots;
        self.actions = actions;
    }

    fn invocation(&self) -> ActionRingInvocation {
        ActionRingInvocation {
            session_id: self.id,
            slots: self.slots.clone(),
            language: self.language.clone(),
            size: self.size,
            parent: match self.phase {
                RingPhase::RootHeld(_) | RingPhase::RootClick(_) => None,
                RingPhase::ChildClick { parent } => Some(parent),
            },
        }
    }
}

#[derive(Default)]
struct State {
    active: Option<Session>,
}

impl State {
    fn expire(&mut self) {
        if self
            .active
            .as_ref()
            .is_some_and(|session| session.opened_at.elapsed() > SESSION_LIFETIME)
        {
            self.active = None;
        }
    }

    fn showing(&self) -> bool {
        matches!(&self.active, Some(session) if !session.actions.is_empty())
    }

    fn active_session(&mut self, session_id: u64) -> Result<&mut Session, ActionRingCommandError> {
        match self.active.as_mut() {
            Some(session) if session.id == session_id => Ok(session),
            _ => Err(ActionRingCommandError::SessionNotFound),
        }
    }
}

/// Shared ring state used by input dispatch and IPC handlers.
pub struct ActionRingManager {
    next_session: AtomicU64,
    state: Mutex<State>,
    /// What the overlay observes. Derived from [`Self::state`] after every
    /// change, so "no ring" is simply the absence of one — there is no closed
    /// message to invent, and an overlay that restarts mid-ring reads the live
    /// one instead of having missed its invocation.
    published: watch::Sender<RingObservation>,
}

impl Default for ActionRingManager {
    fn default() -> Self {
        // Generation 1: 0 is the observer's "seen nothing" sentinel.
        let (published, _) = watch::channel(RingObservation {
            generation: 1,
            invocation: None,
        });
        Self {
            next_session: AtomicU64::new(1),
            state: Mutex::new(State::default()),
            published,
        }
    }
}

impl ActionRingManager {
    /// Open or replace the current session and wake the overlay long-poll.
    pub fn begin(&self, spec: ActionRingSessionSpec) -> ActionRingInvocation {
        let mut state = self.state();
        let mut session = Session {
            id: self.next_session.fetch_add(1, Ordering::Relaxed),
            slots: BTreeMap::new(),
            actions: BTreeMap::new(),
            language: spec.language,
            size: spec.size,
            device_key: spec.device_key,
            haptic_route: spec.haptic_route,
            phase: RingPhase::RootHeld(spec.rings),
            hovered: None,
            opened_at: Instant::now(),
        };
        session.set_layout(spec.layout);
        let invocation = session.invocation();
        state.active = Some(session);
        self.publish(&state);
        invocation
    }

    /// Dismiss the showing session, if any, and return its session id —
    /// which is what lets a second press of the ring trigger toggle the ring
    /// closed, and tells the caller which session that press ended.
    ///
    /// Dismissing simply removes the session. The old wire format could only
    /// carry invocations, so a dismissal had to be encoded as an *empty*
    /// invocation for the overlay to acknowledge; observing state needs no such
    /// placeholder, and a trigger press racing the close now finds no session
    /// and opens a fresh ring.
    pub fn dismiss_active(&self) -> Option<u64> {
        let mut state = self.state();
        self.expire_and_publish(&mut state);
        let dismissed = if state.showing() {
            state.active.take().map(|session| session.id)
        } else {
            None
        };
        self.publish(&state);
        dismissed
    }

    /// Whether a ring is showing that a trigger press would dismiss — the
    /// same test [`Self::dismiss_active`] makes, without dismissing.
    pub fn is_showing(&self) -> bool {
        let mut state = self.state();
        self.expire_and_publish(&mut state);
        state.showing()
    }

    /// Subscribe to the latest ring state. Every close path republishes the state.
    /// Rapid updates may replace intermediate states before a subscriber reads them.
    pub fn subscribe(&self) -> watch::Receiver<RingObservation> {
        self.published.subscribe()
    }

    /// Serve one [`Agent::observe_action_ring`](openlogi_ipc::Agent::observe_action_ring).
    pub async fn observe(&self, since: Generation) -> RingObservation {
        let mut rx = self.published.subscribe();
        let changed = rx.wait_for(|observed| observed.generation != since);
        match tokio::time::timeout(OBSERVE_HOLD, changed).await {
            Ok(Ok(observed)) => observed.clone(),
            // Hold elapsed, or the manager is gone: answer with what we have.
            Ok(Err(_)) | Err(_) => self.published.borrow().clone(),
        }
    }

    /// Republish what the overlay should be showing. Called after every change
    /// to [`Self::state`], and a republish that says the same thing wakes
    /// nobody.
    fn publish(&self, state: &State) {
        let invocation = state.active.as_ref().map(Session::invocation);
        self.published.send_if_modified(|observed| {
            if observed.invocation == invocation {
                return false;
            }
            observed.invocation = invocation;
            observed.generation += 1;
            true
        });
    }

    /// Record a changed highlighted slot. Repeated hover reports are ignored so
    /// one stationary pointer cannot flood the HID++ haptic queue.
    pub fn hover(
        &self,
        session_id: u64,
        slot: ActionRingSlot,
    ) -> Result<Option<ActionRingHover>, ActionRingCommandError> {
        let mut state = self.state();
        self.expire_and_publish(&mut state);
        let session = state.active_session(session_id)?;
        if !session.actions.contains_key(&slot) {
            return Err(ActionRingCommandError::SlotEmpty);
        }
        if session.hovered == Some(slot) {
            return Ok(None);
        }
        session.hovered = Some(slot);
        Ok(Some(ActionRingHover {
            haptic_route: session.haptic_route.clone(),
        }))
    }

    /// Record that the pointer left every slot, so releasing the held trigger
    /// now cancels rather than choosing the slot it last passed over.
    pub fn unhover(&self, session_id: u64) -> Result<(), ActionRingCommandError> {
        let mut state = self.state();
        self.expire_and_publish(&mut state);
        state.active_session(session_id)?.hovered = None;
        Ok(())
    }

    /// Consume a session and return the snapshotted action for `slot`.
    pub fn activate(
        &self,
        session_id: u64,
        slot: ActionRingSlot,
    ) -> Result<ActionRingActivation, ActionRingCommandError> {
        let mut state = self.state();
        self.expire_and_publish(&mut state);
        let result = self.choose(&mut state, session_id, slot)?;
        self.publish(&state);
        Ok(result)
    }

    fn choose(
        &self,
        state: &mut State,
        session_id: u64,
        slot: ActionRingSlot,
    ) -> Result<ActionRingActivation, ActionRingCommandError> {
        let session = state.active_session(session_id)?;
        let target = session
            .actions
            .get(&slot)
            .ok_or(ActionRingCommandError::SlotEmpty)?;
        let child = match target {
            RingTarget::Action(action) => {
                let leaf = RingLeaf {
                    device_key: session.device_key.clone(),
                    haptic_route: session.haptic_route.clone(),
                    action: action.action().clone(),
                };
                state.active = None;
                return Ok(ActionRingActivation::Run(leaf));
            }
            RingTarget::Ring(RingLink::OpenRing(name)) => {
                let Some(RingChange::Opened(layout)) =
                    session.phase.transition(RingEvent::OpenChild {
                        name,
                        parent: session_id,
                    })
                else {
                    return Err(ActionRingCommandError::SlotEmpty);
                };
                layout
            }
        };
        session.set_layout(child);
        session.id = self.next_session.fetch_add(1, Ordering::Relaxed);
        session.opened_at = Instant::now();
        session.hovered = None;
        Ok(ActionRingActivation::Opened {
            session_id: session.id,
            haptic_route: session.haptic_route.clone(),
        })
    }

    /// The trigger that opened the showing ring was released.
    ///
    /// Released within [`HOLD_TO_CHOOSE`] it was a click, and the ring stays
    /// open. Held longer, the release chooses: the highlighted slot runs, and
    /// with none highlighted the ring closes. Only the first release after a
    /// ring opens counts.
    pub fn release(&self) -> ActionRingRelease {
        let mut state = self.state();
        self.expire_and_publish(&mut state);
        let Some(session) = state.active.as_mut() else {
            return ActionRingRelease::Kept;
        };
        if session.phase.transition(RingEvent::Release).is_none() {
            return ActionRingRelease::Kept;
        }
        if session.opened_at.elapsed() < HOLD_TO_CHOOSE {
            return ActionRingRelease::Kept;
        }
        let session_id = session.id;
        let hovered = session.hovered;
        let outcome = if let Some(slot) = hovered
            && let Ok(activation) = self.choose(&mut state, session_id, slot)
        {
            ActionRingRelease::Activated {
                session_id,
                activation,
            }
        } else {
            state.active = None;
            ActionRingRelease::Cancelled { session_id }
        };
        self.publish(&state);
        outcome
    }

    /// Cancel `session_id` if it is still active.
    pub fn cancel(&self, session_id: u64) {
        let mut state = self.state();
        if state
            .active
            .as_ref()
            .is_some_and(|session| session.id == session_id)
        {
            state.active = None;
        }
        self.publish(&state);
    }

    fn expire_and_publish(&self, state: &mut State) {
        state.expire();
        // Publish expiration before an interaction can return an error.
        self.publish(state);
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openlogi_core::binding::ActionRingConfig;

    fn spec() -> ActionRingSessionSpec {
        ActionRingSessionSpec {
            device_key: "mouse-a".to_string(),
            haptic_route: None,
            layout: ActionRingConfig::default().default,
            rings: BTreeMap::new(),
            language: None,
            size: ActionRingSize::default(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn child_replaces_parent_and_accepts_only_its_own_selection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
        std::fs::write(&path, include_str!("../../../docs/config.example.toml")).unwrap();
        let ring = openlogi_core::config::Config::load_from_path(&path)
            .unwrap()
            .action_ring("receiver:aabbccdd:slot:1");
        let manager = ActionRingManager::default();
        for cancel in [false, true] {
            let mut rings = ring.rings.clone();
            let link = ring.default.slots[&ActionRingSlot::Left].clone();
            for layout in rings.values_mut() {
                layout.slots.insert(ActionRingSlot::Left, link.clone());
            }
            let root = manager.begin(ActionRingSessionSpec {
                layout: ring.default.clone(),
                rings,
                ..spec()
            });
            let selection = if cancel {
                manager
                    .hover(root.session_id, ActionRingSlot::Left)
                    .unwrap();
                tokio::time::advance(HOLD_TO_CHOOSE).await;
                let ActionRingRelease::Activated { activation, .. } = manager.release() else {
                    panic!("expected child")
                };
                activation
            } else {
                manager
                    .activate(root.session_id, ActionRingSlot::Left)
                    .unwrap()
            };
            let ActionRingActivation::Opened { session_id, .. } = selection else {
                panic!("expected child")
            };
            let child = manager.observe(0).await.invocation.unwrap();
            assert_eq!(
                (child.parent, child.session_id),
                (Some(root.session_id), session_id)
            );
            assert!(matches!(
                manager.activate(session_id, ActionRingSlot::Left),
                Err(ActionRingCommandError::SlotEmpty)
            ));
            manager.hover(session_id, ActionRingSlot::Top).unwrap();
            tokio::time::advance(HOLD_TO_CHOOSE).await;
            assert!(matches!(manager.release(), ActionRingRelease::Kept));
            assert!(manager.is_showing());
            manager.cancel(root.session_id);
            assert!(matches!(
                manager.activate(root.session_id, ActionRingSlot::Top),
                Err(ActionRingCommandError::SessionNotFound)
            ));
            if cancel {
                manager.cancel(session_id);
            } else {
                let ActionRingActivation::Run(leaf) =
                    manager.activate(session_id, ActionRingSlot::Top).unwrap()
                else {
                    panic!("expected leaf")
                };
                assert_eq!(leaf.action, Action::Undo);
            }
            assert!(!manager.is_showing());
        }
    }

    #[tokio::test]
    async fn an_overlay_that_has_seen_nothing_gets_the_showing_ring() {
        let manager = ActionRingManager::default();
        let expected = manager.begin(spec());
        // Generation 0 is "seen nothing", so this answers at once — which is
        // also how an overlay restarted mid-ring picks up the live one.
        let observed = manager.observe(0).await;
        assert_eq!(observed.invocation, Some(expected));
    }

    #[test]
    fn invocation_contains_presentation_but_not_execution_payloads() {
        let manager = ActionRingManager::default();
        let mut spec = spec();
        spec.layout
            .set_icon(ActionRingSlot::Top, Some(ActionRingIcon::Keyboard));
        spec.language = Some("fr".to_string());
        spec.size = ActionRingSize::Large;
        let invocation = manager.begin(spec);
        assert_eq!(
            invocation.slots[&ActionRingSlot::Top],
            ActionRingPresentation {
                label: "Cut".to_string(),
                literal: false,
                icon: ActionRingIcon::Keyboard,
                opens_ring: false,
            }
        );
        assert_eq!(invocation.language.as_deref(), Some("fr"));
        assert_eq!(invocation.size, ActionRingSize::Large);
    }

    #[tokio::test]
    async fn second_trigger_press_dismisses_and_third_reopens() {
        let manager = ActionRingManager::default();

        // Nothing showing yet: the first press must open, not dismiss.
        assert_eq!(manager.dismiss_active(), None);
        let opened = manager.begin(spec());
        let showing = manager.observe(0).await;
        assert_eq!(showing.invocation, Some(opened.clone()));

        // Second press: dismissed, and the overlay observes "no ring" rather
        // than a placeholder invocation it has to acknowledge.
        assert_eq!(manager.dismiss_active(), Some(opened.session_id));
        let dismissed = manager.observe(showing.generation).await;
        assert_eq!(dismissed.invocation, None);

        // Nothing is showing, so a third press opens again.
        assert_eq!(manager.dismiss_active(), None);
        let reopened = manager.begin(spec());
        assert!(!reopened.slots.is_empty());

        // A stale Cancel for the dismissed session must not kill the new one.
        manager.cancel(opened.session_id);
        assert_eq!(manager.dismiss_active(), Some(reopened.session_id));
    }

    #[test]
    fn custom_slot_labels_override_the_action_label() {
        let manager = ActionRingManager::default();
        let mut spec = spec();
        spec.layout
            .set_label(ActionRingSlot::Top, Some("Copy Invoice".to_string()));
        let invocation = manager.begin(spec);
        assert_eq!(invocation.slots[&ActionRingSlot::Top].label, "Copy Invoice");
        // Custom labels are literal so the overlay renders them verbatim even
        // when they collide with a localization key.
        assert!(invocation.slots[&ActionRingSlot::Top].literal);
    }

    #[test]
    fn activation_consumes_the_session() {
        let manager = ActionRingManager::default();
        let invocation = manager.begin(spec());
        let activation = manager
            .activate(invocation.session_id, ActionRingSlot::Top)
            .expect("a live session must activate its top slot");
        let ActionRingActivation::Run(activation) = activation else {
            panic!("expected a leaf")
        };
        assert_eq!(activation.device_key, "mouse-a");
        assert_eq!(activation.action, Action::Cut);
        assert!(matches!(
            manager.activate(invocation.session_id, ActionRingSlot::Top),
            Err(ActionRingCommandError::SessionNotFound)
        ));
    }

    #[test]
    fn repeated_hover_is_deduplicated() {
        let manager = ActionRingManager::default();
        let invocation = manager.begin(spec());
        assert!(
            manager
                .hover(invocation.session_id, ActionRingSlot::Top)
                .is_ok_and(|hover| hover.is_some())
        );
        assert_eq!(
            manager.hover(invocation.session_id, ActionRingSlot::Top),
            Ok(None)
        );
    }

    /// A click on the trigger, even one that ends with the pointer over a
    /// slot, leaves the ring open; a later release does not reach it either.
    #[tokio::test(start_paused = true)]
    async fn a_click_on_the_trigger_leaves_the_ring_open() {
        let manager = ActionRingManager::default();
        let invocation = manager.begin(spec());
        manager
            .hover(invocation.session_id, ActionRingSlot::Right)
            .expect("the open session must take a hover");
        tokio::time::advance(HOLD_TO_CHOOSE.saturating_sub(Duration::from_millis(1))).await;

        assert!(matches!(manager.release(), ActionRingRelease::Kept));
        tokio::time::advance(HOLD_TO_CHOOSE).await;
        assert!(
            matches!(manager.release(), ActionRingRelease::Kept),
            "only the release of the press that opened the ring chooses"
        );
        assert!(manager.is_showing());
    }

    #[tokio::test(start_paused = true)]
    async fn releasing_a_held_trigger_runs_the_highlighted_slot() {
        let manager = ActionRingManager::default();
        let mut ring = manager.subscribe();
        let invocation = manager.begin(spec());
        ring.borrow_and_update();
        manager
            .hover(invocation.session_id, ActionRingSlot::Top)
            .expect("the open session must take a hover");
        manager
            .hover(invocation.session_id, ActionRingSlot::Right)
            .expect("the open session must take a hover");
        tokio::time::advance(HOLD_TO_CHOOSE).await;

        let ActionRingRelease::Activated {
            session_id,
            activation,
        } = manager.release()
        else {
            panic!("a held release over a slot must run it");
        };
        assert_eq!(session_id, invocation.session_id);
        let ActionRingActivation::Run(activation) = activation else {
            panic!("expected a leaf")
        };
        assert_eq!(activation.action, Action::Paste, "the last slot hovered");
        assert_eq!(ring.borrow_and_update().invocation, None);
    }

    /// Back over the centre after passing a slot, a held release cancels.
    #[tokio::test(start_paused = true)]
    async fn releasing_a_held_trigger_over_no_slot_cancels() {
        let manager = ActionRingManager::default();
        let invocation = manager.begin(spec());
        manager
            .hover(invocation.session_id, ActionRingSlot::Top)
            .expect("the open session must take a hover");
        manager
            .unhover(invocation.session_id)
            .expect("the open session must take an unhover");
        tokio::time::advance(HOLD_TO_CHOOSE).await;

        assert!(matches!(
            manager.release(),
            ActionRingRelease::Cancelled { session_id } if session_id == invocation.session_id
        ));
        assert!(!manager.is_showing());
    }

    #[tokio::test]
    async fn cancellation_stops_the_ring_being_shown() {
        let manager = ActionRingManager::default();
        let invocation = manager.begin(spec());
        manager.cancel(invocation.session_id);
        assert_eq!(manager.observe(0).await.invocation, None);
    }

    #[test]
    fn is_showing_tracks_the_session_without_dismissing_it() {
        let manager = ActionRingManager::default();
        assert!(!manager.is_showing());
        let invocation = manager.begin(spec());
        assert!(manager.is_showing());
        assert!(manager.is_showing(), "asking must not dismiss the ring");
        manager.cancel(invocation.session_id);
        assert!(!manager.is_showing());
    }

    #[test]
    fn a_subscriber_hears_every_way_a_ring_closes() {
        let manager = ActionRingManager::default();
        let mut ring = manager.subscribe();
        let closes: [fn(&ActionRingManager, u64); 3] = [
            |manager, session| assert_eq!(manager.dismiss_active(), Some(session)),
            |manager, session| {
                manager
                    .activate(session, ActionRingSlot::Top)
                    .expect("the open session must be activatable");
            },
            |manager, session| manager.cancel(session),
        ];
        for close in closes {
            let invocation = manager.begin(spec());
            assert!(ring.has_changed().unwrap(), "opening must notify");
            ring.borrow_and_update();
            close(&manager, invocation.session_id);
            assert!(ring.has_changed().unwrap(), "closing must notify");
            assert_eq!(ring.borrow_and_update().invocation, None);
        }
    }

    #[test]
    fn replacement_invalidates_the_previous_session() {
        let manager = ActionRingManager::default();
        let first = manager.begin(spec());
        let second = manager.begin(spec());
        assert!(matches!(
            manager.activate(first.session_id, ActionRingSlot::Top),
            Err(ActionRingCommandError::SessionNotFound)
        ));
        manager
            .activate(second.session_id, ActionRingSlot::Top)
            .expect("the replacement session must still be activatable");
    }

    /// The two clocks start at different moments — the session when `begin`
    /// stamps it, the window once the long poll has delivered and the overlay
    /// is up — so equal durations expire the session while the ring is still
    /// on screen, and the click that lands there is silently dropped.
    #[test]
    fn a_session_outlives_the_window_it_serves() {
        assert!(
            SESSION_LIFETIME > DISPLAY_LIFETIME,
            "a click on a still-visible ring must still find its session"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn expired_hover_publishes_the_closed_session() {
        let manager = ActionRingManager::default();
        let mut ring = manager.subscribe();
        let invocation = manager.begin(spec());
        ring.borrow_and_update();
        tokio::time::advance(SESSION_LIFETIME + Duration::from_secs(1)).await;

        assert_eq!(
            manager.hover(invocation.session_id, ActionRingSlot::Top),
            Err(ActionRingCommandError::SessionNotFound)
        );
        assert!(ring.has_changed().unwrap(), "expiration must notify");
        assert_eq!(ring.borrow_and_update().invocation, None);
    }

    #[tokio::test(start_paused = true)]
    async fn expired_activation_publishes_the_closed_session() {
        let manager = ActionRingManager::default();
        let mut ring = manager.subscribe();
        let invocation = manager.begin(spec());
        ring.borrow_and_update();
        tokio::time::advance(SESSION_LIFETIME + Duration::from_secs(1)).await;

        assert!(matches!(
            manager.activate(invocation.session_id, ActionRingSlot::Top),
            Err(ActionRingCommandError::SessionNotFound)
        ));
        assert!(ring.has_changed().unwrap(), "expiration must notify");
        assert_eq!(ring.borrow_and_update().invocation, None);
    }
}
