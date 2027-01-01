//! Control Center can leave an item without a host even after the user allows
//! it. Only a new status item gets a fresh decision. Keep the menu and target.

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, sel};
use tracing::{info, warn};

use super::{MenuTarget, TRAY, TrayState, activity_macos, draw_icon, status_item};

#[derive(Default, PartialEq, Eq)]
pub(super) enum HostCheck {
    #[default]
    Idle,
    Settling,
    Confirming,
    Offered,
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    None,
    Wait,
    Ask,
}

impl HostCheck {
    fn start(&mut self) -> Action {
        if *self != Self::Idle {
            return Action::None;
        }
        *self = Self::Settling;
        Action::Wait
    }

    fn sample(&mut self, missing: bool) -> Action {
        let (next, action) = match *self {
            Self::Idle | Self::Offered => return Action::None,
            Self::Settling | Self::Confirming if !missing => (Self::Idle, Action::None),
            Self::Settling => (Self::Confirming, Action::Wait),
            Self::Confirming => (Self::Offered, Action::Ask),
        };
        *self = next;
        action
    }
}

impl MenuTarget {
    pub(super) fn watch_host(&self) {
        if self.ivars().host_check.borrow_mut().start() == Action::Wait {
            self.check_after_layout();
        }
    }

    pub(super) fn check_status_item(&self) {
        let check = &self.ivars().host_check;
        let missing =
            TRAY.with_borrow(|tray| tray.as_ref().is_some_and(|state| self.missing_host(state)));
        let action = check.borrow_mut().sample(missing);
        match action {
            Action::None => return,
            Action::Wait => return self.check_after_layout(),
            Action::Ask => {}
        }

        // The alert runs a nested event loop. Drop the tray borrow before
        // presenting it and recheck the installation after the user responds.
        warn!("menu-bar item requested visibility but has no host window");
        let mtm = self.mtm();
        if !status_item::confirm_retry(mtm, sel!(openMenuBarSettings:), self) {
            return;
        }
        TRAY.with_borrow_mut(|tray| {
            if let Some(state) = tray.as_mut().filter(|state| self.missing_host(state)) {
                status_item::remove_status_item(&state.item);
                state.item = status_item::create_status_item(&state.menu);
                draw_icon(state, mtm);
                info!("recreated the menu-bar item at the user's request");
            }
        });
    }

    fn missing_host(&self, state: &TrayState) -> bool {
        std::ptr::eq(Retained::as_ptr(&state.target), self)
            && status_item::missing_host(&state.item, self.mtm())
            && activity_macos::session_is_on_console()
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, HostCheck};

    #[test]
    fn a_host_that_arrives_during_layout_needs_no_recovery() {
        let mut check = HostCheck::default();
        assert_eq!(check.start(), Action::Wait);
        assert_eq!(check.sample(true), Action::Wait);
        assert_eq!(check.sample(false), Action::None);
        assert_eq!(check.start(), Action::Wait);
        assert_eq!(check.sample(false), Action::None);
    }

    #[test]
    fn persistent_host_loss_gets_one_offer_even_if_the_retry_fails() {
        let mut check = HostCheck::default();
        assert_eq!(check.start(), Action::Wait);
        assert_eq!(check.start(), Action::None);
        assert_eq!(check.sample(true), Action::Wait);
        assert_eq!(check.sample(true), Action::Ask);
        assert_eq!(check.start(), Action::None);
        assert_eq!(check.sample(true), Action::None);
    }
}
