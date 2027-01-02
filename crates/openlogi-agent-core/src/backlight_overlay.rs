//! Agent-owned state for the transient keyboard backlight indicator.

use std::time::Duration;

use openlogi_core::hid::BacklightLevel;
use openlogi_ipc::{BacklightDisplay, BacklightObservation, Generation};
use tokio::sync::watch;

pub(crate) const DISPLAY_LIFETIME: Duration = Duration::from_millis(1500);

#[derive(Clone)]
pub struct BacklightOverlayManager {
    published: watch::Sender<BacklightObservation>,
}

impl Default for BacklightOverlayManager {
    fn default() -> Self {
        let initial = BacklightObservation {
            generation: 0,
            current_level: BacklightLevel::OFF,
            levels: 0,
            display: BacklightDisplay::Hidden,
        };
        let (published, _) = watch::channel(initial);
        Self { published }
    }
}

impl BacklightOverlayManager {
    /// Show the latest brightness report, or hide the indicator when the
    /// firmware reports it invisible.
    pub fn show(&self, current_level: BacklightLevel, levels: u8, visible: bool) {
        let display = if visible {
            BacklightDisplay::Level
        } else {
            BacklightDisplay::Hidden
        };
        self.transition(BacklightObservation {
            generation: 0,
            current_level,
            levels,
            display,
        });
    }

    /// Show the predefined effect the firmware just switched to. The effect
    /// card carries no level bar, so the last reported level stays as-is.
    pub fn show_effect(&self, effect: u8) {
        let (current_level, levels) = {
            let state = self.published.borrow();
            (state.current_level, state.levels)
        };
        self.transition(BacklightObservation {
            generation: 0,
            current_level,
            levels,
            display: BacklightDisplay::Effect(effect),
        });
    }

    /// Shows an observation and schedules its expiry. Every display change
    /// goes through here, so each transition replaces the whole state under a
    /// fresh generation and only a visible one gets an expiry timer.
    fn transition(&self, mut next: BacklightObservation) {
        let hidden = matches!(next.display, BacklightDisplay::Hidden);
        let mut generation = 0;
        self.published.send_modify(|state| {
            generation = state.generation.wrapping_add(1);
            next.generation = generation;
            *state = next;
        });
        if hidden {
            return;
        }
        let published = self.published.clone();
        tokio::spawn(async move {
            tokio::time::sleep(DISPLAY_LIFETIME).await;
            let _ = Self::expire(&published, generation);
        });
    }

    /// Expire `generation`, returning whether the published display changed.
    /// A stale expiry — a newer report already replaced the display — and the
    /// expiry of an already-hidden display are both refused, so an old timer
    /// can never close a newer card or bump its generation.
    fn expire(published: &watch::Sender<BacklightObservation>, generation: Generation) -> bool {
        let mut expired = false;
        published.send_if_modified(|observation| {
            if observation.generation != generation
                || matches!(observation.display, BacklightDisplay::Hidden)
            {
                return false;
            }
            observation.generation = observation.generation.wrapping_add(1);
            observation.display = BacklightDisplay::Hidden;
            expired = true;
            true
        });
        expired
    }

    /// Observe the current indicator state.
    pub async fn observe(&self, since: Generation) -> BacklightObservation {
        crate::observable::observe_change(&self.published, since).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn an_effect_showing_expires_and_carries_the_last_level() {
        let manager = BacklightOverlayManager::default();
        manager.show(4.into(), 7, true);
        tokio::task::yield_now().await;
        tokio::time::advance(DISPLAY_LIFETIME).await;

        manager.show_effect(2);
        let shown = manager.observe(0).await;
        assert_eq!(shown.display, BacklightDisplay::Effect(2));
        assert_eq!(shown.current_level.into_inner(), 4);

        tokio::task::yield_now().await;
        tokio::time::advance(DISPLAY_LIFETIME).await;
        let hidden = manager.observe(shown.generation).await;
        assert_eq!(hidden.display, BacklightDisplay::Hidden);
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_press_after_expiry_has_a_new_generation() {
        let manager = BacklightOverlayManager::default();
        manager.show(3.into(), 8, true);
        let shown = manager.observe(0).await;
        assert_eq!(shown.display, BacklightDisplay::Level);

        tokio::task::yield_now().await;
        tokio::time::advance(DISPLAY_LIFETIME).await;
        let hidden = manager.observe(shown.generation).await;
        assert_eq!(hidden.display, BacklightDisplay::Hidden);

        manager.show(4.into(), 8, true);
        let next = manager.observe(hidden.generation).await;
        assert_eq!(next.display, BacklightDisplay::Level);
        assert_eq!(next.current_level.into_inner(), 4);
        assert!(next.generation > hidden.generation);
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_press_extends_the_display_lifetime() {
        let manager = BacklightOverlayManager::default();
        manager.show(3.into(), 8, true);
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(1)).await;

        manager.show(4.into(), 8, true);
        let latest = manager.observe(1).await;
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(500)).await;
        assert_eq!(manager.published.borrow().generation, latest.generation);
        assert_eq!(manager.published.borrow().display, BacklightDisplay::Level);

        tokio::time::advance(Duration::from_secs(1)).await;
        let hidden = manager.observe(latest.generation).await;
        assert_eq!(hidden.display, BacklightDisplay::Hidden);
    }

    #[tokio::test(start_paused = true)]
    async fn a_hidden_report_closes_the_indicator_without_scheduling_an_expiry() {
        let manager = BacklightOverlayManager::default();
        manager.show(4.into(), 7, true);
        tokio::task::yield_now().await;

        manager.show(0.into(), 7, false);
        let hidden = manager.observe(0).await;
        assert_eq!(hidden.display, BacklightDisplay::Hidden);

        // No expiry timer is armed for a hidden report: advancing time leaves
        // the generation untouched.
        tokio::time::advance(DISPLAY_LIFETIME * 2).await;
        assert_eq!(manager.published.borrow().generation, hidden.generation);
    }

    #[tokio::test]
    async fn stale_and_already_hidden_expiries_are_refused() {
        let manager = BacklightOverlayManager::default();

        // Expiring an already-hidden display changes nothing.
        let hidden = manager.published.borrow().generation;
        assert!(!BacklightOverlayManager::expire(&manager.published, hidden));

        manager.show(3.into(), 7, true);
        let older = manager.published.borrow().generation;
        manager.show_effect(2);
        let latest = manager.published.borrow().generation;

        // A timer from the superseded level report cannot close the card.
        assert!(!BacklightOverlayManager::expire(&manager.published, older));
        assert_eq!(
            manager.published.borrow().display,
            BacklightDisplay::Effect(2)
        );
        assert_eq!(manager.published.borrow().generation, latest);

        // The current generation expires exactly once.
        assert!(BacklightOverlayManager::expire(&manager.published, latest));
        assert!(!BacklightOverlayManager::expire(&manager.published, latest));
        assert_eq!(manager.published.borrow().display, BacklightDisplay::Hidden);
    }
}
