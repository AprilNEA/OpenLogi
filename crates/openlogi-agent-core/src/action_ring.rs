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
    Action, ActionRingItem, ActionRingItemKind, ActionRingLayout, ActionRingPath, ActionRingSize,
};
use openlogi_hid::DeviceRoute;
use openlogi_ipc::{
    ActionRingCommandError, ActionRingInvocation, ActionRingNode, Generation, OBSERVE_HOLD,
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
    /// Configured UI locale, or `None` to follow the overlay host's system locale.
    pub language: Option<String>,
    /// How large the overlay draws the ring.
    pub size: ActionRingSize,
}

/// A validated slot activation returned to the action dispatcher.
pub struct ActionRingActivation {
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
    invocation: ActionRingInvocation,
    device_key: String,
    haptic_route: Option<DeviceRoute>,
    /// Every runnable item, by its path. A folder's path is absent: it opens
    /// in the overlay and runs nothing.
    actions: BTreeMap<ActionRingPath, Action>,
    /// Every item the overlay may highlight, folders included.
    hoverable: std::collections::BTreeSet<ActionRingPath>,
    hovered: Option<ActionRingPath>,
    /// The trigger that opened this ring has not been released yet.
    trigger_held: bool,
    opened_at: Instant,
}

impl Session {
    /// Close this session on `path`, or `None` when it runs nothing.
    fn activate(mut self, path: &[u16]) -> Option<ActionRingActivation> {
        let action = self.actions.remove(path)?;
        Some(ActionRingActivation {
            device_key: self.device_key,
            action,
            haptic_route: self.haptic_route,
        })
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
            Some(session) if session.invocation.session_id == session_id => Ok(session),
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
        let session_id = self.next_session.fetch_add(1, Ordering::Relaxed);
        let mut actions = BTreeMap::new();
        let mut hoverable = std::collections::BTreeSet::new();
        let items = snapshot(
            &spec.layout.items,
            &mut Vec::new(),
            &mut actions,
            &mut hoverable,
        );
        let invocation = ActionRingInvocation {
            session_id,
            items,
            language: spec.language,
            size: spec.size,
        };
        let mut state = self.state();
        state.active = Some(Session {
            invocation: invocation.clone(),
            device_key: spec.device_key,
            haptic_route: spec.haptic_route,
            actions,
            hoverable,
            hovered: None,
            trigger_held: true,
            opened_at: Instant::now(),
        });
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
            state
                .active
                .take()
                .map(|session| session.invocation.session_id)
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
        let invocation = state
            .active
            .as_ref()
            .map(|session| session.invocation.clone());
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
        path: ActionRingPath,
    ) -> Result<Option<ActionRingHover>, ActionRingCommandError> {
        let mut state = self.state();
        self.expire_and_publish(&mut state);
        let session = state.active_session(session_id)?;
        if !session.hoverable.contains(&path) {
            return Err(ActionRingCommandError::SlotEmpty);
        }
        if session.hovered.as_ref() == Some(&path) {
            return Ok(None);
        }
        session.hovered = Some(path);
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

    /// Consume a session and return the snapshotted action at `path`.
    pub fn activate(
        &self,
        session_id: u64,
        path: &[u16],
    ) -> Result<ActionRingActivation, ActionRingCommandError> {
        let mut state = self.state();
        self.expire_and_publish(&mut state);
        if !state.active_session(session_id)?.actions.contains_key(path) {
            return Err(ActionRingCommandError::SlotEmpty);
        }
        let Some(session) = state.active.take() else {
            return Err(ActionRingCommandError::SessionNotFound);
        };
        self.publish(&state);
        session
            .activate(path)
            .ok_or(ActionRingCommandError::SlotEmpty)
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
        let Some(session) = state.active.as_mut().filter(|session| session.trigger_held) else {
            return ActionRingRelease::Kept;
        };
        session.trigger_held = false;
        if session.opened_at.elapsed() < HOLD_TO_CHOOSE {
            return ActionRingRelease::Kept;
        }
        let Some(session) = state.active.take() else {
            return ActionRingRelease::Kept;
        };
        self.publish(&state);
        let session_id = session.invocation.session_id;
        let hovered = session.hovered.clone();
        match hovered.and_then(|path| session.activate(&path)) {
            Some(activation) => ActionRingRelease::Activated {
                session_id,
                activation,
            },
            None => ActionRingRelease::Cancelled { session_id },
        }
    }

    /// Cancel `session_id` if it is still active.
    pub fn cancel(&self, session_id: u64) {
        let mut state = self.state();
        if state
            .active
            .as_ref()
            .is_some_and(|session| session.invocation.session_id == session_id)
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

/// The overlay's view of `items`, recording each runnable item's action and
/// every item's path on the way. `path` is the folder being walked.
fn snapshot(
    items: &[ActionRingItem],
    path: &mut Vec<u16>,
    actions: &mut BTreeMap<ActionRingPath, Action>,
    hoverable: &mut std::collections::BTreeSet<ActionRingPath>,
) -> Vec<ActionRingNode> {
    let mut nodes = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let Ok(index) = u16::try_from(index) else {
            break;
        };
        path.push(index);
        hoverable.insert(path.clone());
        let (mut presentation, children) = match item.kind() {
            ActionRingItemKind::Action(action) => {
                actions.insert(path.clone(), action.action().clone());
                (crate::action_feedback::describe(action.action()), None)
            }
            ActionRingItemKind::Folder(inner) => {
                let children = snapshot(inner, path, actions, hoverable);
                let presentation = openlogi_ipc::ActionRingPresentation {
                    label: String::new(),
                    literal: true,
                    icon: item.icon(),
                    template: None,
                };
                (presentation, Some(children))
            }
        };
        // An item's own name and icon win; otherwise it shows its action as
        // every indicator does, a named shortcut verbatim.
        if let Some(label) = item.custom_label() {
            label.clone_into(&mut presentation.label);
            presentation.literal = true;
            presentation.template = None;
        }
        if let Some(icon) = item.custom_icon() {
            presentation.icon = icon;
        }
        nodes.push(ActionRingNode {
            presentation,
            image: item.custom_image().map(str::to_owned),
            children,
        });
        path.pop();
    }
    nodes
}

#[cfg(test)]
mod tests {
    use super::*;
    use openlogi_core::binding::{ActionRingConfig, ActionRingIcon, RingAction};
    use openlogi_ipc::ActionRingPresentation;

    fn spec() -> ActionRingSessionSpec {
        ActionRingSessionSpec {
            device_key: "mouse-a".to_string(),
            haptic_route: None,
            layout: ActionRingConfig::default().default,
            language: None,
            size: ActionRingSize::default(),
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
        spec.layout.set_icon(&[0], Some(ActionRingIcon::Keyboard));
        spec.language = Some("fr".to_string());
        spec.size = ActionRingSize::Large;
        let invocation = manager.begin(spec);
        assert_eq!(
            invocation.items[0].presentation,
            ActionRingPresentation {
                label: "Cut".to_string(),
                literal: false,
                icon: ActionRingIcon::Keyboard,
                template: Action::Cut.label_template(),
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
        assert!(!reopened.items.is_empty());

        // A stale Cancel for the dismissed session must not kill the new one.
        manager.cancel(opened.session_id);
        assert_eq!(manager.dismiss_active(), Some(reopened.session_id));
    }

    #[test]
    fn custom_slot_labels_override_the_action_label() {
        let manager = ActionRingManager::default();
        let mut spec = spec();
        spec.layout
            .set_label(&[0], Some("Copy Invoice".to_string()));
        let invocation = manager.begin(spec);
        assert_eq!(invocation.items[0].presentation.label, "Copy Invoice");
        // Custom labels are literal so the overlay renders them verbatim even
        // when they collide with a localization key.
        assert!(invocation.items[0].presentation.literal);
    }

    /// A shortcut's own name is the user's text, so the overlay shows it
    /// verbatim even when it reads like a catalog label ("Copy").
    #[test]
    fn a_named_shortcut_without_a_slot_label_shows_its_name_verbatim() {
        use openlogi_core::binding::{CustomShortcut, RingAction, ShortcutLabel};

        let manager = ActionRingManager::default();
        let mut spec = spec();
        let named = CustomShortcut::new("Ctrl+Shift+C".parse().expect("valid chord"))
            .with_label(Some(ShortcutLabel::try_new("Copy").expect("valid name")));
        spec.layout.set_action(
            &[0],
            RingAction::new(Action::CustomShortcut(named)).expect("a ring action"),
        );
        let invocation = manager.begin(spec);
        let top = &invocation.items[0].presentation;
        assert_eq!(top.label, "Copy");
        assert!(top.literal);
    }

    #[test]
    fn activation_consumes_the_session() {
        let manager = ActionRingManager::default();
        let invocation = manager.begin(spec());
        let activation = manager
            .activate(invocation.session_id, &[0])
            .expect("a live session must activate its top slot");
        assert_eq!(activation.device_key, "mouse-a");
        assert_eq!(activation.action, Action::Cut);
        assert!(matches!(
            manager.activate(invocation.session_id, &[0]),
            Err(ActionRingCommandError::SessionNotFound)
        ));
    }

    fn folder_spec() -> ActionRingSessionSpec {
        let mut spec = spec();
        let folder = spec
            .layout
            .push(&[], ActionRingItem::folder("Tabs".into()))
            .expect("room for a folder");
        spec.layout.push(
            &folder,
            ActionRingItem::new(RingAction::new(Action::NewTab).expect("a ring action")),
        );
        spec.layout
            .set_image(&folder, Some("/icons/tabs.png".into()));
        spec
    }

    #[test]
    fn a_folder_reaches_the_overlay_with_its_items_and_picture() {
        let manager = ActionRingManager::default();
        let invocation = manager.begin(folder_spec());
        let folder = invocation
            .node(&[8])
            .expect("the folder after the eight defaults");
        assert!(folder.is_folder());
        assert_eq!(folder.presentation.label, "Tabs");
        assert_eq!(folder.image.as_deref(), Some("/icons/tabs.png"));
        assert_eq!(
            invocation
                .node(&[8, 0])
                .map(|node| node.presentation.label.as_str()),
            Some("New Tab")
        );
        assert_eq!(invocation.widest_level(), 9);
    }

    #[test]
    fn an_item_inside_a_folder_runs_and_the_folder_itself_does_not() {
        let manager = ActionRingManager::default();
        let invocation = manager.begin(folder_spec());
        assert_eq!(
            manager
                .hover(invocation.session_id, vec![8])
                .map(|hover| hover.is_some()),
            Ok(true),
            "a folder lights up as it is aimed at"
        );
        assert!(matches!(
            manager.activate(invocation.session_id, &[8]),
            Err(ActionRingCommandError::SlotEmpty)
        ));
        let activation = manager
            .activate(invocation.session_id, &[8, 0])
            .expect("the item inside the folder runs");
        assert_eq!(activation.action, Action::NewTab);
    }

    #[tokio::test(start_paused = true)]
    async fn releasing_a_held_trigger_over_a_folder_cancels() {
        let manager = ActionRingManager::default();
        let invocation = manager.begin(folder_spec());
        manager
            .hover(invocation.session_id, vec![8])
            .expect("the folder takes a hover");
        tokio::time::advance(HOLD_TO_CHOOSE).await;
        assert!(matches!(
            manager.release(),
            ActionRingRelease::Cancelled { .. }
        ));
    }

    #[test]
    fn repeated_hover_is_deduplicated() {
        let manager = ActionRingManager::default();
        let invocation = manager.begin(spec());
        assert!(
            manager
                .hover(invocation.session_id, vec![0])
                .is_ok_and(|hover| hover.is_some())
        );
        assert_eq!(manager.hover(invocation.session_id, vec![0]), Ok(None));
    }

    /// A click on the trigger, even one that ends with the pointer over a
    /// slot, leaves the ring open; a later release does not reach it either.
    #[tokio::test(start_paused = true)]
    async fn a_click_on_the_trigger_leaves_the_ring_open() {
        let manager = ActionRingManager::default();
        let invocation = manager.begin(spec());
        manager
            .hover(invocation.session_id, vec![2])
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
            .hover(invocation.session_id, vec![0])
            .expect("the open session must take a hover");
        manager
            .hover(invocation.session_id, vec![2])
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
        assert_eq!(activation.action, Action::Paste, "the last slot hovered");
        assert_eq!(ring.borrow_and_update().invocation, None);
    }

    /// Back over the centre after passing a slot, a held release cancels.
    #[tokio::test(start_paused = true)]
    async fn releasing_a_held_trigger_over_no_slot_cancels() {
        let manager = ActionRingManager::default();
        let invocation = manager.begin(spec());
        manager
            .hover(invocation.session_id, vec![0])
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
                    .activate(session, &[0])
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
            manager.activate(first.session_id, &[0]),
            Err(ActionRingCommandError::SessionNotFound)
        ));
        manager
            .activate(second.session_id, &[0])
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
            manager.hover(invocation.session_id, vec![0]),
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
            manager.activate(invocation.session_id, &[0]),
            Err(ActionRingCommandError::SessionNotFound)
        ));
        assert!(ring.has_changed().unwrap(), "expiration must notify");
        assert_eq!(ring.borrow_and_update().invocation, None);
    }
}
