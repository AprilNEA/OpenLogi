//! Agent-owned state for the transient keyboard backlight indicator.

use std::time::Duration;

use openlogi_core::hid::BacklightLevel;
use openlogi_ipc::{BacklightObservation, Generation};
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
            visible: false,
            effect: None,
        };
        let (published, _) = watch::channel(initial);
        Self { published }
    }
}

impl BacklightOverlayManager {
    /// Show the latest event and hide it after the transient display lifetime.
    pub fn show(&self, current_level: BacklightLevel, levels: u8, visible: bool) {
        self.publish(&BacklightObservation {
            generation: 0,
            current_level,
            levels,
            visible,
            effect: None,
        });
    }

    /// Show the predefined effect the firmware just switched to. The effect
    /// card carries no level bar, so the last reported level stays as-is.
    pub fn show_effect(&self, effect: u8) {
        let published = &self.published;
        let (current_level, levels) = {
            let state = published.borrow();
            (state.current_level, state.levels)
        };
        self.publish(&BacklightObservation {
            generation: 0,
            current_level,
            levels,
            visible: true,
            effect: Some(effect),
        });
    }

    fn publish(&self, observation: &BacklightObservation) {
        let mut generation = 0;
        self.published.send_modify(|state| {
            generation = state.generation.wrapping_add(1);
            *state = BacklightObservation {
                generation,
                ..*observation
            };
        });
        let published = self.published.clone();
        tokio::spawn(async move {
            tokio::time::sleep(DISPLAY_LIFETIME).await;
            published.send_if_modified(|observation| {
                if observation.generation != generation {
                    return false;
                }
                observation.generation = observation.generation.wrapping_add(1);
                observation.visible = false;
                observation.effect = None;
                true
            });
        });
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
        assert!(shown.visible);
        assert_eq!(shown.effect, Some(2));
        assert_eq!(shown.current_level.into_inner(), 4);

        tokio::task::yield_now().await;
        tokio::time::advance(DISPLAY_LIFETIME).await;
        let hidden = manager.observe(shown.generation).await;
        assert!(!hidden.visible);
        assert_eq!(hidden.effect, None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_press_after_expiry_has_a_new_generation() {
        let manager = BacklightOverlayManager::default();
        manager.show(3.into(), 8, true);
        let shown = manager.observe(0).await;
        assert!(shown.visible);

        tokio::task::yield_now().await;
        tokio::time::advance(DISPLAY_LIFETIME).await;
        let hidden = manager.observe(shown.generation).await;
        assert!(!hidden.visible);

        manager.show(4.into(), 8, true);
        let next = manager.observe(hidden.generation).await;
        assert!(next.visible);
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
        assert!(manager.published.borrow().visible);

        tokio::time::advance(Duration::from_secs(1)).await;
        let hidden = manager.observe(latest.generation).await;
        assert!(!hidden.visible);
    }
}
