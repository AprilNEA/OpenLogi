//! Agent-owned state for the gesture hint.
//!
//! While a gesture button is held, the overlay shows around the pointer what
//! each of its gestures does, and what a plain release does. The hint waits
//! for the user's delay ([`AppSettings::gesture_hint_delay`]), so a quick
//! click or swipe never flashes it, and ends with the hold: on release, on
//! the first swipe that runs, or when a newer hold replaces it.
//!
//! As with the action indicator, the agent owns when the hint shows, so an
//! overlay that starts or reconnects shows only a hold that is still current.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use openlogi_core::binding::{Action, GestureDirection};
use openlogi_core::config::AppSettings;
use openlogi_ipc::{Generation, GestureHint, GestureHintObservation, OBSERVE_HOLD};
use tokio::sync::watch;

use crate::action_feedback::describe;

/// The longest a hint shows for one hold. Its end normally comes with the
/// hold's; this bounds a hint whose release was lost, as a gesture hold that
/// old is presumed stale.
const LONGEST_HOLD: Duration = Duration::from_secs(10);

/// One gesture button's hold, as the hint knows it: the end of a hold ends
/// only its own hint, never a newer hold's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GestureHoldId(u64);

impl GestureHoldId {
    /// A hold no earlier one shares.
    #[must_use]
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// Whether `gestures` has any swipe worth a hint: one direction that runs
/// something. A button whose only action is its click has nothing to show.
#[must_use]
pub fn has_swipes(gestures: &BTreeMap<GestureDirection, Action>) -> bool {
    gestures
        .iter()
        .any(|(direction, action)| *direction != GestureDirection::Click && *action != Action::None)
}

/// The hint for a button with `gestures`: each gesture that runs something,
/// as the overlay presents it, or `None` when no swipe does
/// ([`has_swipes`]).
#[must_use]
pub fn hint(gestures: &BTreeMap<GestureDirection, Action>) -> Option<GestureHint> {
    has_swipes(gestures).then(|| GestureHint {
        gestures: gestures
            .iter()
            .filter(|(_, action)| **action != Action::None)
            .map(|(direction, action)| (*direction, describe(action)))
            .collect(),
    })
}

/// The gesture hint's cell.
#[derive(Clone)]
pub struct GestureHintIndicator {
    published: watch::Sender<GestureHintObservation>,
    /// The hold whose hint is waiting or showing. Checked and changed with
    /// the published hint under this lock, so a hold that ends while its
    /// delay runs never shows.
    holding: Arc<Mutex<Option<GestureHoldId>>>,
}

impl Default for GestureHintIndicator {
    fn default() -> Self {
        // Generation 1, not 0: 0 is the client sentinel for "I have seen
        // nothing", so a first `observe(0)` answers at once.
        let (published, _) = watch::channel(GestureHintObservation {
            generation: 1,
            shown: None,
            language: None,
        });
        Self {
            published,
            holding: Arc::default(),
        }
    }
}

impl GestureHintIndicator {
    /// A gesture button with `gestures` began `hold`: show its hint once the
    /// user's delay has passed, unless the hold ended by then. Nothing shows
    /// when the user turned [`AppSettings::gesture_hint`] off or the button
    /// has no swipe ([`hint`]). Answers whether a hint is on its way.
    ///
    /// A newer hold replaces an older one's hint at once. Call it inside a
    /// Tokio runtime: a task waits out the delay.
    #[must_use = "says whether a hint will show"]
    pub fn begin(
        &self,
        hold: GestureHoldId,
        gestures: &BTreeMap<GestureDirection, Action>,
        settings: &AppSettings,
    ) -> bool {
        if !settings.gesture_hint {
            return false;
        }
        let Some(shown) = hint(gestures) else {
            return false;
        };
        {
            let mut holding = self.lock();
            *holding = Some(hold);
            self.hide();
        }
        let indicator = self.clone();
        let delay = settings.gesture_hint_delay.duration();
        let language = settings.language.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            {
                let holding = indicator.lock();
                if *holding != Some(hold) {
                    return;
                }
                indicator.published.send_modify(|observation| {
                    observation.generation = observation.generation.wrapping_add(1);
                    observation.shown = Some(shown);
                    observation.language = language;
                });
            }
            tokio::time::sleep(LONGEST_HOLD).await;
            indicator.end(hold);
        });
        true
    }

    /// `hold` ended: on release, or as a swipe ran. Hides its hint, or keeps
    /// one still waiting from showing; a newer hold's hint stays.
    pub fn end(&self, hold: GestureHoldId) {
        let mut holding = self.lock();
        if *holding == Some(hold) {
            *holding = None;
            self.hide();
        }
    }

    /// Long-poll the hint. Answers as soon as it differs from generation
    /// `since`, or with the unchanged hint after [`OBSERVE_HOLD`].
    pub async fn observe(&self, since: Generation) -> GestureHintObservation {
        let mut receiver = self.published.subscribe();
        let changed = receiver.wait_for(|observation| observation.generation != since);
        match tokio::time::timeout(OBSERVE_HOLD, changed).await {
            Ok(Ok(observation)) => observation.clone(),
            Ok(Err(_)) | Err(_) => self.published.borrow().clone(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<GestureHoldId>> {
        // The critical sections cannot panic, so a poisoned lock still holds
        // a consistent hold.
        self.holding.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Take a shown hint off screen. The caller holds the hold lock.
    fn hide(&self) {
        self.published.send_if_modified(|observation| {
            if observation.shown.is_none() {
                return false;
            }
            observation.generation = observation.generation.wrapping_add(1);
            observation.shown = None;
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use openlogi_core::binding::{CustomShortcut, KeyCombo, ShortcutLabel};
    use openlogi_core::config::GestureHintDelay;

    use super::*;

    fn named(chord: &str, name: &str) -> Action {
        let combo: KeyCombo = chord.parse().expect("valid chord");
        Action::CustomShortcut(
            CustomShortcut::new(combo)
                .with_label(Some(ShortcutLabel::try_new(name).expect("valid name"))),
        )
    }

    fn gestures() -> BTreeMap<GestureDirection, Action> {
        BTreeMap::from([
            (GestureDirection::Click, Action::MissionControl),
            (GestureDirection::Up, named("Alt+Shift+F", "Voice input")),
            (GestureDirection::Down, Action::None),
            (GestureDirection::Left, Action::Copy),
            (
                GestureDirection::Right,
                Action::CustomShortcut(CustomShortcut::new(
                    "Ctrl+Shift+Space".parse().expect("valid chord"),
                )),
            ),
        ])
    }

    fn shown(indicator: &GestureHintIndicator) -> Option<GestureHint> {
        indicator.published.borrow().shown.clone()
    }

    #[test]
    fn the_hint_names_each_gesture_that_runs_something() {
        let hint = hint(&gestures()).expect("a button with swipes has a hint");
        let up = &hint.gestures[&GestureDirection::Up];
        assert_eq!(up.label, "Voice input");
        assert!(up.literal, "a shortcut's name shows verbatim");
        let right = &hint.gestures[&GestureDirection::Right];
        assert!(!right.literal, "an unnamed shortcut shows its keys");
        assert_eq!(
            hint.gestures[&GestureDirection::Click].label,
            Action::MissionControl.label()
        );
        assert!(
            !hint.gestures.contains_key(&GestureDirection::Down),
            "a direction that does nothing is left out"
        );
    }

    #[test]
    fn a_button_without_swipes_has_no_hint() {
        let click_only = BTreeMap::from([
            (GestureDirection::Click, Action::Copy),
            (GestureDirection::Up, Action::None),
        ]);
        assert!(!has_swipes(&click_only));
        assert_eq!(hint(&click_only), None);
        assert_eq!(hint(&BTreeMap::new()), None);
    }

    #[tokio::test(start_paused = true)]
    async fn the_hint_shows_after_the_delay_and_ends_with_its_hold() {
        let indicator = GestureHintIndicator::default();
        let settings = AppSettings {
            language: Some("uk".into()),
            ..AppSettings::default()
        };
        let hold = GestureHoldId::next();
        assert!(indicator.begin(hold, &gestures(), &settings));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(199)).await;
        assert_eq!(shown(&indicator), None, "a quick click shows nothing");

        tokio::time::advance(Duration::from_millis(1)).await;
        let observed = indicator.observe(1).await;
        assert_eq!(observed.shown, hint(&gestures()), "shown after 200 ms");
        assert_eq!(observed.language.as_deref(), Some("uk"));

        indicator.end(hold);
        let ended = indicator.observe(observed.generation).await;
        assert_eq!(ended.shown, None, "the release hides it");
    }

    #[tokio::test(start_paused = true)]
    async fn a_hold_that_ends_within_the_delay_never_shows() {
        let indicator = GestureHintIndicator::default();
        let hold = GestureHoldId::next();
        assert!(indicator.begin(hold, &gestures(), &AppSettings::default()));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(100)).await;
        indicator.end(hold);
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(shown(&indicator), None);
        assert_eq!(
            indicator.published.borrow().generation,
            1,
            "nothing was published"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_older_holds_end_leaves_a_newer_hint_showing() {
        let indicator = GestureHintIndicator::default();
        let settings = AppSettings {
            gesture_hint_delay: GestureHintDelay::try_new(0).expect("valid"),
            ..AppSettings::default()
        };
        let first = GestureHoldId::next();
        let second = GestureHoldId::next();
        assert!(indicator.begin(first, &gestures(), &settings));
        assert!(indicator.begin(second, &gestures(), &settings));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(1)).await;
        indicator.end(first);
        assert!(shown(&indicator).is_some(), "the newer hold still shows");
        indicator.end(second);
        assert_eq!(shown(&indicator), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_release_ends_the_hint_on_its_own() {
        let indicator = GestureHintIndicator::default();
        let settings = AppSettings {
            gesture_hint_delay: GestureHintDelay::try_new(0).expect("valid"),
            ..AppSettings::default()
        };
        assert!(indicator.begin(GestureHoldId::next(), &gestures(), &settings));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(shown(&indicator).is_some());
        tokio::time::advance(LONGEST_HOLD).await;
        tokio::task::yield_now().await;
        assert_eq!(shown(&indicator), None);
    }

    #[test]
    fn nothing_waits_when_the_hint_is_off_or_there_is_nothing_to_show() {
        let indicator = GestureHintIndicator::default();
        let off = AppSettings {
            gesture_hint: false,
            ..AppSettings::default()
        };
        assert!(!indicator.begin(GestureHoldId::next(), &gestures(), &off));
        let click_only = BTreeMap::from([(GestureDirection::Click, Action::Copy)]);
        assert!(!indicator.begin(GestureHoldId::next(), &click_only, &AppSettings::default()));
    }
}
