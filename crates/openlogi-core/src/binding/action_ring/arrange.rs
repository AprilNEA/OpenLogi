//! Rearranging a ring layout the way the editor's drag-and-drop does.

use super::{ActionRingLayout, ActionRingSlot};

/// Where a slot dragged in the ring editor is dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionRingDrop {
    /// On another slot: the two trade entries.
    Onto(ActionRingSlot),
    /// Into the gap clockwise after this slot: the dragged entry settles
    /// beside the gap and the slots it passes shift one step to make room.
    After(ActionRingSlot),
}

/// Half the ring. An insert walks at most this far, because the arc it
/// shifts is the shorter of the two between the source and the gap.
const HALF_TURN: usize = ActionRingSlot::ALL.len() / 2;

impl ActionRingDrop {
    /// The slot that the entry dragged from `from` ends up in. An insert
    /// shifts the shorter arc between `from` and the gap. The other seven
    /// slots split into two arcs of different lengths, so the choice is
    /// never a tie. A gap beside `from` lands back on `from`.
    #[must_use]
    pub fn landing(self, from: ActionRingSlot) -> ActionRingSlot {
        match self {
            Self::Onto(target) => target,
            Self::After(slot) if from.clockwise_steps_to(slot) < HALF_TURN => slot,
            Self::After(slot) => slot.clockwise(1),
        }
    }

    /// The slot that `slot`'s entry ends up in when the entry dragged from
    /// `from` is dropped here, whether or not either slot holds anything. A
    /// swap trades `from` with its target; an insert carries `from`'s entry
    /// to its landing and shifts every slot it passes one step back toward
    /// `from`. Over all eight slots this is a permutation of the ring.
    #[must_use]
    pub fn destination(self, from: ActionRingSlot, slot: ActionRingSlot) -> ActionRingSlot {
        let landing = self.landing(from);
        if slot == from {
            return landing;
        }
        match self {
            Self::Onto(target) if slot == target => from,
            Self::Onto(_) => slot,
            Self::After(_) => {
                let span = from.clockwise_steps_to(landing);
                let passed = from.clockwise_steps_to(slot);
                if span <= HALF_TURN && passed <= span {
                    slot.clockwise(ActionRingSlot::ALL.len() - 1)
                } else if span > HALF_TURN && passed >= span {
                    slot.clockwise(1)
                } else {
                    slot
                }
            }
        }
    }
}

impl ActionRingLayout {
    /// This layout after `from`'s entry, icon and label included, is dropped
    /// at `target`, each entry carried to its
    /// [`destination`](ActionRingDrop::destination). Returns `None` when
    /// `from` is empty or the drop changes nothing, so a caller saves only
    /// real changes.
    #[must_use]
    pub fn moved(&self, from: ActionRingSlot, target: ActionRingDrop) -> Option<Self> {
        if !self.slots.contains_key(&from) {
            return None;
        }
        let moved = Self {
            slots: self
                .slots
                .iter()
                .map(|(slot, entry)| (target.destination(from, *slot), entry.clone()))
                .collect(),
        };
        (moved != *self).then_some(moved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binding::{Action, ActionRingIcon};

    use ActionRingSlot::{Bottom, BottomLeft, BottomRight, Left, Right, Top, TopLeft, TopRight};

    /// Each slot's action, clockwise from `Top`.
    fn actions(layout: &ActionRingLayout) -> [Option<Action>; 8] {
        ActionRingSlot::ALL.map(|slot| layout.slots.get(&slot).map(|entry| entry.action().clone()))
    }

    #[test]
    fn dropping_onto_a_slot_swaps_the_two_with_their_icons_and_labels() {
        let mut layout = ActionRingLayout::default();
        layout.set_icon(Top, Some(ActionRingIcon::Keyboard));
        layout.set_label(Top, Some("Snip".to_owned()));

        let moved = layout
            .moved(Top, ActionRingDrop::Onto(Bottom))
            .expect("a swap changes the layout");

        assert_eq!(moved.slots[&Bottom].action(), &Action::Cut);
        assert_eq!(
            moved.slots[&Bottom].custom_icon(),
            Some(ActionRingIcon::Keyboard)
        );
        assert_eq!(moved.slots[&Bottom].custom_label(), Some("Snip"));
        assert_eq!(moved.slots[&Top].action(), &Action::PlayPause);
        assert_eq!(moved.slots[&Top].custom_icon(), None);
        assert_eq!(moved.slots[&Top].custom_label(), None);
        for slot in [TopRight, Right, BottomRight, BottomLeft, Left, TopLeft] {
            assert_eq!(moved.slots[&slot], layout.slots[&slot], "{slot:?} stays");
        }
    }

    #[test]
    fn dropping_onto_an_empty_slot_moves_the_entry_there() {
        let mut layout = ActionRingLayout::default();
        layout.set_action(Bottom, None);

        let moved = layout
            .moved(Top, ActionRingDrop::Onto(Bottom))
            .expect("a move changes the layout");

        assert_eq!(moved.slots[&Bottom].action(), &Action::Cut);
        assert!(!moved.slots.contains_key(&Top));
    }

    #[test]
    fn inserting_clockwise_shifts_the_slots_between_back_one_step() {
        let layout = ActionRingLayout::default();

        let moved = layout
            .moved(Top, ActionRingDrop::After(Right))
            .expect("an insert changes the layout");

        assert_eq!(
            actions(&moved),
            [
                Some(Action::Copy),
                Some(Action::Paste),
                Some(Action::Cut),
                Some(Action::BrowserForward),
                Some(Action::PlayPause),
                Some(Action::BrowserBack),
                Some(Action::Undo),
                Some(Action::Redo),
            ]
        );
    }

    #[test]
    fn inserting_takes_the_shorter_way_round() {
        let layout = ActionRingLayout::default();

        let moved = layout
            .moved(Top, ActionRingDrop::After(Bottom))
            .expect("an insert changes the layout");

        assert_eq!(
            actions(&moved),
            [
                Some(Action::Redo),
                Some(Action::Copy),
                Some(Action::Paste),
                Some(Action::BrowserForward),
                Some(Action::PlayPause),
                Some(Action::Cut),
                Some(Action::BrowserBack),
                Some(Action::Undo),
            ]
        );
    }

    #[test]
    fn empty_slots_shift_along_with_the_rest() {
        let mut layout = ActionRingLayout::default();
        layout.set_action(TopRight, None);

        let moved = layout
            .moved(Top, ActionRingDrop::After(Right))
            .expect("an insert changes the layout");

        assert!(
            !moved.slots.contains_key(&Top),
            "the hole shifted back to Top"
        );
        assert_eq!(moved.slots[&TopRight].action(), &Action::Paste);
        assert_eq!(moved.slots[&Right].action(), &Action::Cut);
    }

    #[test]
    fn drops_that_change_nothing_return_none() {
        let mut layout = ActionRingLayout::default();
        assert_eq!(layout.moved(Top, ActionRingDrop::Onto(Top)), None);
        assert_eq!(layout.moved(Top, ActionRingDrop::After(Top)), None);
        assert_eq!(layout.moved(Top, ActionRingDrop::After(TopLeft)), None);

        layout.set_action(Top, None);
        assert_eq!(
            layout.moved(Top, ActionRingDrop::After(Right)),
            None,
            "an empty slot is not an action to drag"
        );
        assert_eq!(layout.moved(Top, ActionRingDrop::Onto(Bottom)), None);
    }

    /// Every insert, from every slot into every gap: the dragged entry lands
    /// beside the gap, the other seven keep their clockwise order around the
    /// ring, and no more than three of them shift.
    #[test]
    fn every_insert_keeps_the_ring_order_and_shifts_the_shorter_arc() {
        let layout = ActionRingLayout::default();
        for from in ActionRingSlot::ALL {
            for gap in ActionRingSlot::ALL {
                let target = ActionRingDrop::After(gap);
                let landing = target.landing(from);
                let Some(moved) = layout.moved(from, target) else {
                    assert_eq!(landing, from, "only a gap beside {from:?} is a no-op");
                    assert!(gap == from || gap.clockwise(1) == from);
                    continue;
                };
                assert!(landing == gap || landing == gap.clockwise(1));
                assert_eq!(moved.slots[&landing], layout.slots[&from]);

                let others_before: Vec<_> = (0..8)
                    .map(|step| gap.clockwise(1).clockwise(step))
                    .filter(|slot| *slot != from)
                    .map(|slot| layout.slots[&slot].clone())
                    .collect();
                let others_after: Vec<_> = (1..8)
                    .map(|step| moved.slots[&landing.clockwise(step)].clone())
                    .collect();
                assert_eq!(
                    others_after, others_before,
                    "{from:?} into the gap after {gap:?} keeps the others in ring order"
                );

                let changed = ActionRingSlot::ALL
                    .into_iter()
                    .filter(|slot| moved.slots.get(slot) != layout.slots.get(slot))
                    .count();
                assert!(
                    changed <= 4,
                    "{from:?} → after {gap:?} shifted {changed} slots"
                );
            }
        }
    }

    #[test]
    fn a_swap_lands_on_its_target() {
        for from in ActionRingSlot::ALL {
            for target in ActionRingSlot::ALL {
                assert_eq!(ActionRingDrop::Onto(target).landing(from), target);
            }
        }
    }

    /// Every drop, from every slot onto every target, moves each entry to a
    /// different slot than any other entry, and sends the dragged one to its
    /// landing.
    #[test]
    fn every_drop_permutes_the_ring() {
        for from in ActionRingSlot::ALL {
            for over in ActionRingSlot::ALL {
                for target in [ActionRingDrop::Onto(over), ActionRingDrop::After(over)] {
                    let mut destinations =
                        ActionRingSlot::ALL.map(|slot| target.destination(from, slot));
                    assert_eq!(destinations[from.index()], target.landing(from));
                    destinations.sort_unstable();
                    assert_eq!(
                        destinations,
                        ActionRingSlot::ALL,
                        "{from:?} dropped {target:?} sends two entries to one slot"
                    );
                }
            }
        }
    }
}
