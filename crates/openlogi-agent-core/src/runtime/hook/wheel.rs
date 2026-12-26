//! Main-wheel rotation bindings: [`ButtonId::WheelScrollUp`] and
//! [`ButtonId::WheelScrollDown`].
//!
//! A direction bound to anything but its native scroll fires its action once
//! per notch instead of scrolling. The turns arrive one of two ways, and both
//! follow the rules here: as scroll events in the OS hook, which swallows
//! them, or, while the device's smooth wheel has diverted the wheel over
//! `0x2121`, as HID++ reports the hook never sees (`watchers::gesture`). A
//! high-resolution wheel reports a notch as several small events, so each
//! direction accumulates distance until a whole notch is there.

use std::time::{Duration, Instant};

use openlogi_core::binding::{Action, Binding, ButtonId, default_binding};
use openlogi_core::scroll::ScrollDelta;

/// Idle gap after which a partly turned notch is forgotten, so slow stray
/// nudges of a free-spinning wheel never add up to a notch.
const NOTCH_DECAY: Duration = Duration::from_millis(300);

/// The most actions one scroll event may fire. A coalesced event from a
/// free-spinning wheel can carry many notches; a bound action is a discrete
/// thing the user asked for per notch, not a distance to cover.
const MAX_NOTCHES_PER_EVENT: u32 = 4;

/// How far short of a whole notch still counts as one. Fractions such as a
/// fifteenth have no exact `f64`, so a notch's worth of them can add up to
/// just under 1. Far below the smallest step a wheel reports (1/120).
const NOTCH_ROUNDING: f64 = 1e-6;

/// The vertical turn of a wheel event, or `None` for anything else: pixel
/// scrolling, a horizontal tick, or a diagonal event, none of which is a
/// notch of the main wheel.
pub(crate) fn vertical_turn(delta: ScrollDelta) -> Option<(ButtonId, f64)> {
    let ScrollDelta::WheelTicks { x, y } = delta else {
        return None;
    };
    if x != 0.0 || y == 0.0 || !y.is_finite() {
        return None;
    }
    let button = if y > 0.0 {
        ButtonId::WheelScrollUp
    } else {
        ButtonId::WheelScrollDown
    };
    Some((button, y.abs()))
}

/// The action a turn in `button`'s direction fires, or `None` when the wheel
/// scrolls natively in that direction: it is unbound, bound to its own
/// default scroll, or bound to something a turn cannot run.
///
/// A turn has no release, so an action that lasts as long as its press is
/// refused rather than started and never ended. A gesture or long-press shape
/// has no meaning for a notch either; only a single action dispatches.
pub(crate) fn turn_action(binding: Option<&Binding>, button: ButtonId) -> Option<&Action> {
    let Some(Binding::Single(action)) = binding else {
        return None;
    };
    (*action != default_binding(button) && !action.is_held()).then_some(action)
}

/// Distance turned in each direction that has not yet made a whole notch.
#[derive(Default)]
pub(crate) struct WheelNotches {
    pending: Option<Pending>,
}

struct Pending {
    button: ButtonId,
    ticks: f64,
    at: Instant,
}

impl WheelNotches {
    /// Add `ticks` turned in `button`'s direction at `now`, and return how
    /// many whole notches that completes.
    ///
    /// Reversing the wheel, or pausing longer than [`NOTCH_DECAY`], starts
    /// the count again from this event.
    pub(crate) fn advance(&mut self, button: ButtonId, ticks: f64, now: Instant) -> u32 {
        let carried = self
            .pending
            .take()
            .filter(|pending| {
                pending.button == button && now.saturating_duration_since(pending.at) <= NOTCH_DECAY
            })
            .map_or(0.0, |pending| pending.ticks);
        let total = carried + ticks;
        let whole = (total + NOTCH_ROUNDING).floor();
        // What is left over is under one notch whatever the cap dropped: a
        // burst must not leave a backlog that keeps firing after it.
        let rest = total - whole;
        if rest > NOTCH_ROUNDING {
            self.pending = Some(Pending {
                button,
                ticks: rest,
                at: now,
            });
        }
        if whole >= f64::from(MAX_NOTCHES_PER_EVENT) {
            MAX_NOTCHES_PER_EVENT
        } else {
            // `whole` is a non-negative integer below the cap.
            (0..MAX_NOTCHES_PER_EVENT)
                .find(|&count| f64::from(count) >= whole)
                .unwrap_or(MAX_NOTCHES_PER_EVENT)
        }
    }

    /// Forget a partly turned notch, as after capture was interrupted.
    pub(crate) fn clear(&mut self) {
        self.pending = None;
    }
}

#[cfg(test)]
mod tests {
    use openlogi_core::binding::{GestureDirection, LongPressBinding};

    use super::*;

    const UP: ButtonId = ButtonId::WheelScrollUp;
    const DOWN: ButtonId = ButtonId::WheelScrollDown;

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    #[test]
    fn only_a_purely_vertical_wheel_tick_is_a_turn() {
        assert_eq!(
            vertical_turn(ScrollDelta::wheel_ticks(0.0, 1.0)),
            Some((UP, 1.0))
        );
        assert_eq!(
            vertical_turn(ScrollDelta::wheel_ticks(0.0, -0.25)),
            Some((DOWN, 0.25))
        );
        assert_eq!(vertical_turn(ScrollDelta::wheel_ticks(0.0, 0.0)), None);
        assert_eq!(vertical_turn(ScrollDelta::wheel_ticks(1.0, 0.0)), None);
        assert_eq!(vertical_turn(ScrollDelta::wheel_ticks(1.0, 1.0)), None);
        assert_eq!(vertical_turn(ScrollDelta::pixels(0.0, 12.0)), None);
        assert_eq!(vertical_turn(ScrollDelta::wheel_ticks(0.0, f64::NAN)), None);
    }

    #[test]
    fn a_direction_dispatches_only_a_one_shot_action_that_is_not_its_own_scroll() {
        let key_macro = Action::Macro("tap A".parse().expect("valid macro"));
        let bound = Binding::Single(key_macro.clone());
        assert_eq!(turn_action(Some(&bound), UP), Some(&key_macro));
        assert_eq!(turn_action(Some(&bound), DOWN), Some(&key_macro));

        assert_eq!(turn_action(None, UP), None, "unbound scrolls natively");
        let native = Binding::Single(Action::ScrollUp);
        assert_eq!(turn_action(Some(&native), UP), None);
        assert_eq!(
            turn_action(Some(&native), DOWN),
            Some(&Action::ScrollUp),
            "the other direction's scroll is a real rebinding"
        );
        let suppressed = Binding::Single(Action::None);
        assert_eq!(turn_action(Some(&suppressed), UP), Some(&Action::None));

        let held = Binding::Single(Action::HoldModifier("Ctrl".parse().expect("valid")));
        assert_eq!(turn_action(Some(&held), UP), None, "a turn has no release");
        let gesture = Binding::Gesture([(GestureDirection::Click, key_macro.clone())].into());
        assert_eq!(turn_action(Some(&gesture), UP), None);
        let long = Binding::LongPress(LongPressBinding::new(key_macro.clone(), key_macro));
        assert_eq!(turn_action(Some(&long), UP), None);
    }

    #[test]
    fn a_whole_notch_fires_once_and_part_notches_add_up() {
        let start = Instant::now();
        let mut notches = WheelNotches::default();
        assert_eq!(notches.advance(UP, 1.0, start), 1);
        assert_eq!(notches.advance(UP, 1.0, start + ms(20)), 1);
        // A high-resolution wheel: four quarter-notch events make one notch.
        for step in 0..3 {
            assert_eq!(notches.advance(UP, 0.25, start + ms(30 + step)), 0);
        }
        assert_eq!(notches.advance(UP, 0.25, start + ms(40)), 1);
        assert_eq!(notches.advance(UP, 0.25, start + ms(50)), 0);
    }

    #[test]
    fn every_fraction_of_a_notch_adds_up_to_exactly_one() {
        let start = Instant::now();
        for parts in 1..=120u32 {
            let mut notches = WheelNotches::default();
            for turn in 0..3 {
                let fired: u32 = (0..parts)
                    .map(|_| notches.advance(UP, 1.0 / f64::from(parts), start))
                    .sum();
                assert_eq!(fired, 1, "notch {turn} in {parts} parts");
            }
        }
    }

    #[test]
    fn reversing_or_pausing_forgets_a_part_notch() {
        let start = Instant::now();
        let mut notches = WheelNotches::default();
        assert_eq!(notches.advance(UP, 0.75, start), 0);
        assert_eq!(notches.advance(DOWN, 0.75, start + ms(10)), 0);
        assert_eq!(notches.advance(DOWN, 0.25, start + ms(20)), 1);

        assert_eq!(notches.advance(UP, 0.75, start + ms(30)), 0);
        assert_eq!(notches.advance(UP, 0.75, start + ms(30) + NOTCH_DECAY), 1);
        assert_eq!(
            notches.advance(UP, 0.75, start + ms(32) + NOTCH_DECAY * 2),
            0,
            "the half notch left over went stale"
        );

        notches.clear();
        assert_eq!(
            notches.advance(UP, 0.75, start + ms(33) + NOTCH_DECAY * 2),
            0
        );
    }

    #[test]
    fn a_burst_is_capped_and_leaves_no_backlog() {
        let start = Instant::now();
        let mut notches = WheelNotches::default();
        assert_eq!(notches.advance(UP, 3.0, start), 3);
        assert_eq!(
            notches.advance(UP, 37.5, start + ms(5)),
            MAX_NOTCHES_PER_EVENT
        );
        assert_eq!(
            notches.advance(UP, 0.25, start + ms(10)),
            0,
            "the notches over the cap were dropped, not queued"
        );
        assert_eq!(notches.advance(UP, 0.25, start + ms(15)), 1);
    }
}
