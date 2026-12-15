//! Agent-owned state for the transient action indicator.
//!
//! When a mouse button or gesture runs an action, the overlay shows beside
//! the pointer what ran, for as long as the user set
//! ([`AppSettings::action_feedback_duration`]). As with the lock-key
//! indicator, the agent owns how long it shows, so an overlay that starts or
//! reconnects shows only an action that is still current.

use openlogi_core::binding::{Action, ActionRingIcon};
use openlogi_core::config::AppSettings;
use openlogi_ipc::{ActionFeedbackObservation, ActionRingPresentation, Generation, OBSERVE_HOLD};
use tokio::sync::watch;

/// How the indicator presents `action`, or `None` for an action not worth
/// announcing: a plain click, scroll or held action already shows itself on
/// screen, and doing nothing shows nothing.
#[must_use]
pub fn presentation(action: &Action) -> Option<ActionRingPresentation> {
    let silent = matches!(
        action,
        Action::None
            | Action::LeftClick
            | Action::RightClick
            | Action::MiddleClick
            | Action::MouseBack
            | Action::MouseForward
            | Action::ScrollUp
            | Action::ScrollDown
            | Action::HorizontalScrollLeft
            | Action::HorizontalScrollRight
            | Action::ShowActionsRing
            | Action::ShowNamedActionsRing(_)
    ) || action.is_held();
    (!silent).then(|| describe(action))
}

/// How the overlay presents `action` wherever it names one: a custom
/// shortcut's name verbatim, else the action's label, which the overlay
/// translates, a chord matching no catalog key and staying as is.
#[must_use]
pub fn describe(action: &Action) -> ActionRingPresentation {
    let literal = matches!(action, Action::CustomShortcut(shortcut) if shortcut.label().is_some());
    ActionRingPresentation {
        label: action.label(),
        literal,
        icon: ActionRingIcon::for_action(action),
        template: action.label_template(),
    }
}

/// The action indicator's cell.
#[derive(Clone)]
pub struct ActionFeedbackIndicator {
    published: watch::Sender<ActionFeedbackObservation>,
}

impl Default for ActionFeedbackIndicator {
    fn default() -> Self {
        // Generation 1, not 0: 0 is the client sentinel for "I have seen
        // nothing", so a first `observe(0)` answers at once.
        let (published, _) = watch::channel(ActionFeedbackObservation {
            generation: 1,
            shown: None,
            language: None,
        });
        Self { published }
    }
}

impl ActionFeedbackIndicator {
    /// Show the action a button or gesture just ran, unless the user turned
    /// [`AppSettings::action_feedback`] off or the action is not worth
    /// announcing ([`presentation`]). Answers whether it is shown.
    ///
    /// Call it inside a Tokio runtime: a task ends the indicator when its
    /// time is up.
    #[must_use = "says whether the action shows"]
    pub fn announce(&self, action: &Action, settings: &AppSettings) -> bool {
        if !settings.action_feedback {
            return false;
        }
        let Some(shown) = presentation(action) else {
            return false;
        };
        let mut generation = 0;
        self.published.send_modify(|observation| {
            observation.generation = observation.generation.wrapping_add(1);
            observation.shown = Some(shown);
            observation.language.clone_from(&settings.language);
            generation = observation.generation;
        });
        let published = self.published.clone();
        let lifetime = settings.action_feedback_duration.duration();
        tokio::spawn(async move {
            tokio::time::sleep(lifetime).await;
            // Compared under the cell's lock: a newer action moved the
            // generation, and its own task ends it.
            published.send_if_modified(|observation| {
                if observation.generation != generation {
                    return false;
                }
                observation.generation = observation.generation.wrapping_add(1);
                observation.shown = None;
                true
            });
        });
        true
    }

    /// Long-poll the indicator. Answers as soon as it differs from generation
    /// `since`, or with the unchanged indicator after [`OBSERVE_HOLD`].
    pub async fn observe(&self, since: Generation) -> ActionFeedbackObservation {
        let mut receiver = self.published.subscribe();
        let changed = receiver.wait_for(|observation| observation.generation != since);
        match tokio::time::timeout(OBSERVE_HOLD, changed).await {
            Ok(Ok(observation)) => observation.clone(),
            Ok(Err(_)) | Err(_) => self.published.borrow().clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use openlogi_core::binding::{CustomShortcut, KeyCombo, ShortcutLabel};
    use openlogi_core::config::ActionFeedbackDuration;

    use super::*;

    fn shortcut(chord: &str, name: Option<&str>) -> Action {
        let combo: KeyCombo = chord.parse().expect("valid chord");
        Action::CustomShortcut(
            CustomShortcut::new(combo)
                .with_label(name.map(|name| ShortcutLabel::try_new(name).expect("valid name"))),
        )
    }

    #[test]
    fn a_named_shortcut_shows_its_name_verbatim_and_an_unnamed_one_its_chord() {
        let named = presentation(&shortcut("Alt+Shift+F", Some("Copy"))).expect("shown");
        assert_eq!(named.label, "Copy");
        assert!(
            named.literal,
            "a name that matches a catalog key stays verbatim"
        );

        let unnamed = presentation(&shortcut("Alt+Shift+F", None)).expect("shown");
        assert_eq!(unnamed.label, shortcut("Alt+Shift+F", None).label());
        assert!(!unnamed.literal);

        let copy = presentation(&Action::Copy).expect("shown");
        assert_eq!(copy.label, Action::Copy.label());
        assert!(
            !copy.literal,
            "a catalog action is translated by the overlay"
        );
    }

    #[test]
    fn clicks_scrolls_and_doing_nothing_show_nothing() {
        for action in [
            Action::None,
            Action::LeftClick,
            Action::MouseBack,
            Action::ScrollDown,
            Action::DpiShift,
        ] {
            assert_eq!(presentation(&action), None, "{action:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_indicator_shows_for_the_chosen_time_and_only_when_on() {
        let indicator = ActionFeedbackIndicator::default();
        let off = AppSettings {
            action_feedback: false,
            ..AppSettings::default()
        };
        assert!(!indicator.announce(&Action::Copy, &off));
        assert_eq!(indicator.published.borrow().generation, 1, "nothing shown");

        let on = AppSettings {
            action_feedback_duration: ActionFeedbackDuration::try_new(300).expect("valid"),
            language: Some("uk".into()),
            ..AppSettings::default()
        };
        assert!(on.action_feedback, "the indicator is on by default");
        assert!(indicator.announce(&Action::Copy, &on));
        let shown = indicator.observe(1).await;
        assert_eq!(
            shown.shown.as_ref().map(|shown| shown.label.as_str()),
            Some("Copy")
        );
        assert_eq!(shown.language.as_deref(), Some("uk"));

        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(299)).await;
        assert!(
            indicator.published.borrow().shown.is_some(),
            "still showing"
        );
        tokio::time::advance(Duration::from_millis(1)).await;
        let ended = indicator.observe(shown.generation).await;
        assert_eq!(ended.shown, None, "ended after 300 ms");
    }

    #[tokio::test(start_paused = true)]
    async fn a_newer_action_replaces_the_shown_one_and_keeps_its_own_time() {
        let indicator = ActionFeedbackIndicator::default();
        let settings = AppSettings::default();
        assert!(indicator.announce(&Action::Copy, &settings));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(400)).await;

        assert!(indicator.announce(&Action::Paste, &settings));
        let replaced = indicator.observe(2).await;
        tokio::task::yield_now().await;
        // The first action's time is up, but the second still shows.
        tokio::time::advance(Duration::from_millis(200)).await;
        assert_eq!(
            indicator
                .published
                .borrow()
                .shown
                .as_ref()
                .map(|shown| shown.label.clone()),
            Some(Action::Paste.label())
        );
        tokio::time::advance(Duration::from_millis(300)).await;
        let ended = indicator.observe(replaced.generation).await;
        assert_eq!(ended.shown, None);
    }
}
