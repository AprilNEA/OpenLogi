//! Each preview slot gliding around the ring to where it is headed, rather
//! than jumping there, while a drag previews a drop and after it lands.
//!
//! Each glide is a damped spring: it leaves gently, lets most of the way go
//! by quickly, then eases in with a barely visible settle. Retargeting a
//! glide keeps its velocity, so sweeping across drop targets bends a slot's
//! path instead of stopping it dead.
//!
//! Sans-I/O: every method takes the time it should act at, and the panel's
//! render feeds it the clock and asks for another frame while a slot moves.

use std::time::{Duration, Instant};

use openlogi_core::binding::ActionRingSlot;

use super::HALF_TURN;

/// How fast the spring's swing dies away, per second: `ζω` of a spring with
/// a 0.38 s response at a damping ratio of about 0.82.
const DECAY: f32 = 13.5;

/// The spring's damped angular frequency, in radians per second. With
/// [`DECAY`] it overshoots by about 1 %, a third of a pixel per eighth.
const FREQUENCY: f32 = 9.5;

/// When a glide counts as landed. By then what is left of the swing is
/// under half a pixel, so snapping onto the target is invisible.
const SETTLE: Duration = Duration::from_millis(560);

const SLOTS: usize = ActionRingSlot::ALL.len();

/// Where one slot's drawing is headed, and how it set off.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Glide {
    Resting(ActionRingSlot),
    Gliding {
        /// Eighths of a turn from `to` that the glide set off from.
        offset: f32,
        /// Eighths of a turn per second it set off with.
        velocity: f32,
        to: ActionRingSlot,
        started: Instant,
    },
}

impl Glide {
    const fn to(self) -> ActionRingSlot {
        match self {
            Self::Resting(slot) | Self::Gliding { to: slot, .. } => slot,
        }
    }

    /// How far from its target the drawing is at `now`, and how fast it is
    /// moving, both in eighths of a turn.
    fn swing(self, now: Instant) -> (f32, f32) {
        match self {
            Self::Gliding {
                offset,
                velocity,
                started,
                ..
            } => {
                let elapsed = now.saturating_duration_since(started);
                if elapsed >= SETTLE {
                    return (0.0, 0.0);
                }
                spring(offset, velocity, elapsed.as_secs_f32())
            }
            Self::Resting(_) => (0.0, 0.0),
        }
    }

    /// Eighths of a turn clockwise from `Top`.
    fn position(self, now: Instant) -> f32 {
        (self.to().eighths() + self.swing(now).0).rem_euclid(2.0 * HALF_TURN)
    }

    /// Head for `to` from wherever the drawing is at `now`, keeping its
    /// velocity, along the shorter way round. A half-turn always goes
    /// clockwise, so the two slots of a swap across the ring travel opposite
    /// each other rather than collide.
    fn retarget(self, to: ActionRingSlot, now: Instant) -> Self {
        let (_, velocity) = self.swing(now);
        let offset =
            (self.position(now) - to.eighths() + HALF_TURN).rem_euclid(2.0 * HALF_TURN) - HALF_TURN;
        Self::Gliding {
            offset,
            velocity,
            to,
            started: now,
        }
    }

    fn is_moving(self, now: Instant) -> bool {
        matches!(self, Self::Gliding { started, .. } if now.saturating_duration_since(started) < SETTLE)
    }
}

/// An underdamped spring released `offset` from rest with `velocity`, `t`
/// seconds later: its offset and velocity then.
fn spring(offset: f32, velocity: f32, t: f32) -> (f32, f32) {
    let decay = (-DECAY * t).exp();
    let (sin, cos) = (FREQUENCY * t).sin_cos();
    let lead = (velocity + DECAY * offset) / FREQUENCY;
    (
        decay * (offset * cos + lead * sin),
        decay
            * ((FREQUENCY * lead - DECAY * offset) * cos
                - (DECAY * lead + FREQUENCY * offset) * sin),
    )
}

/// The glide of every slot's drawing, indexed by the slot whose entry it
/// draws in the saved layout.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct RingMotion {
    glides: [Glide; SLOTS],
}

impl RingMotion {
    /// Every slot drawn in its own place.
    pub(super) fn resting() -> Self {
        Self {
            glides: ActionRingSlot::ALL.map(Glide::Resting),
        }
    }

    /// Head each slot's drawing for `target(slot)`, setting off from wherever
    /// it is drawn at `now` and as fast as it is moving. One already headed
    /// there keeps its glide, so a render that changes nothing restarts
    /// nothing.
    pub(super) fn aim(&mut self, target: impl Fn(ActionRingSlot) -> ActionRingSlot, now: Instant) {
        for (slot, glide) in ActionRingSlot::ALL.into_iter().zip(&mut self.glides) {
            let to = target(slot);
            if glide.to() != to {
                *glide = glide.retarget(to, now);
            }
        }
    }

    /// Draw each slot at `target(slot)` at once, for when motion is reduced.
    pub(super) fn place(&mut self, target: impl Fn(ActionRingSlot) -> ActionRingSlot) {
        self.glides = ActionRingSlot::ALL.map(|slot| Glide::Resting(target(slot)));
    }

    /// The saved layout just moved each slot's entry to `destination(slot)`:
    /// hand each glide to the slot that now holds the entry it draws, so a
    /// drop mid-glide carries on instead of jumping.
    pub(super) fn rearranged(&mut self, destination: impl Fn(ActionRingSlot) -> ActionRingSlot) {
        let before = self.glides;
        for (slot, glide) in ActionRingSlot::ALL.into_iter().zip(before) {
            self.glides[destination(slot).index()] = glide;
        }
    }

    /// Where `slot`'s drawing is at `now`, in eighths of a turn clockwise
    /// from `Top`.
    pub(super) fn position(&self, slot: ActionRingSlot, now: Instant) -> f32 {
        self.glides[slot.index()].position(now)
    }

    /// Whether any slot is still on its way, so another frame is due.
    pub(super) fn is_moving(&self, now: Instant) -> bool {
        self.glides.iter().any(|glide| glide.is_moving(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use ActionRingSlot::{Bottom, BottomLeft, Left, Right, Top, TopLeft, TopRight};

    fn swap_top_and_bottom(slot: ActionRingSlot) -> ActionRingSlot {
        match slot {
            Top => Bottom,
            Bottom => Top,
            other => other,
        }
    }

    #[test]
    fn a_resting_ring_draws_every_slot_in_place_and_asks_for_no_frames() {
        let now = Instant::now();
        let motion = RingMotion::resting();

        for slot in ActionRingSlot::ALL {
            assert_eq!(motion.position(slot, now), slot.eighths());
        }
        assert!(!motion.is_moving(now));
    }

    #[test]
    fn a_glide_eases_out_and_settles_on_its_target() {
        let start = Instant::now();
        let mut motion = RingMotion::resting();
        motion.aim(swap_top_and_bottom, start);

        let early = motion.position(Top, start + SETTLE / 4);
        assert!(
            early > 1.0 && early < Bottom.eighths(),
            "a quarter of the way in, an ease-out is well past a quarter: {early}"
        );
        assert!(motion.is_moving(start + SETTLE / 2));
        assert!(!motion.is_moving(start + SETTLE));
        assert!((motion.position(Top, start + SETTLE) - Bottom.eighths()).abs() < 1e-4);
        assert!((motion.position(Bottom, start + SETTLE) % 8.0).abs() < 1e-4);
        assert_eq!(motion.position(Right, start + SETTLE / 2), Right.eighths());
    }

    #[test]
    fn a_swap_across_the_ring_travels_round_it_not_through_the_hub() {
        let start = Instant::now();
        let mut motion = RingMotion::resting();
        motion.aim(swap_top_and_bottom, start);

        let top = motion.position(Top, start + SETTLE / 4);
        let bottom = motion.position(Bottom, start + SETTLE / 4);
        assert!(
            ((bottom - top).rem_euclid(8.0) - 4.0).abs() < 1e-4,
            "the two stay opposite each other: {top} and {bottom}"
        );
    }

    #[test]
    fn a_glide_takes_the_shorter_way_round() {
        let start = Instant::now();
        let mut motion = RingMotion::resting();
        motion.aim(|slot| if slot == Top { TopLeft } else { slot }, start);

        let halfway = motion.position(Top, start + SETTLE / 8);
        assert!(
            halfway > TopLeft.eighths(),
            "Top heads counter-clockwise across 0 to TopLeft: {halfway}"
        );
    }

    #[test]
    fn retargeting_mid_glide_sets_off_from_where_the_slot_is_drawn() {
        let start = Instant::now();
        let mut motion = RingMotion::resting();
        motion.aim(|slot| if slot == Top { Right } else { slot }, start);
        let turn = start + SETTLE / 4;
        let drawn = motion.position(Top, turn);

        motion.aim(|slot| if slot == Top { Left } else { slot }, turn);

        assert!((motion.position(Top, turn) - drawn).abs() < 1e-4);
        assert!(motion.is_moving(turn + SETTLE / 2));
        assert!((motion.position(Top, turn + SETTLE) - Left.eighths()).abs() < 1e-4);
    }

    #[test]
    fn retargeting_mid_glide_keeps_the_slot_moving_instead_of_stopping_it() {
        let start = Instant::now();
        let mut motion = RingMotion::resting();
        motion.aim(swap_top_and_bottom, start);
        let step = Duration::from_millis(4);
        let turn = start + SETTLE / 8;
        let before =
            motion.position(Top, turn) - motion.position(Top, turn.checked_sub(step).unwrap());

        motion.aim(|slot| if slot == Top { BottomLeft } else { slot }, turn);
        let after = motion.position(Top, turn + step) - motion.position(Top, turn);

        assert!(
            before > 0.0 && after > before / 2.0,
            "the slot sweeps on at speed: {before} then {after}"
        );
    }

    #[test]
    fn a_glide_lands_with_a_barely_visible_overshoot() {
        let start = Instant::now();
        let mut motion = RingMotion::resting();
        motion.aim(swap_top_and_bottom, start);

        let furthest = (0..SETTLE.as_millis())
            .map(|ms| {
                let at = start + Duration::from_millis(u64::try_from(ms).expect("a few hundred"));
                motion.position(Top, at)
            })
            .fold(0.0_f32, f32::max);

        let overshoot = furthest - Bottom.eighths();
        assert!(
            overshoot > 0.0 && overshoot < 0.1,
            "a half-turn overshoots Bottom by a hair: {overshoot}"
        );
    }

    #[test]
    fn aiming_at_the_current_targets_keeps_each_glide_going() {
        let start = Instant::now();
        let mut motion = RingMotion::resting();
        motion.aim(swap_top_and_bottom, start);
        let before = motion.clone();

        motion.aim(swap_top_and_bottom, start + SETTLE / 2);

        assert_eq!(motion, before);
    }

    #[test]
    fn a_rearranged_ring_keeps_drawing_each_entry_where_it_was() {
        let start = Instant::now();
        let mut motion = RingMotion::resting();
        motion.aim(swap_top_and_bottom, start);
        let mid = start + SETTLE / 4;
        let top_drawn = motion.position(Top, mid);

        motion.rearranged(swap_top_and_bottom);
        motion.aim(|slot| slot, mid);

        assert!(
            (motion.position(Bottom, mid) - top_drawn).abs() < 1e-4,
            "Top's entry, now saved in Bottom, is drawn where it was"
        );
        assert!((motion.position(Bottom, start + SETTLE) - Bottom.eighths()).abs() < 1e-4);
        assert_eq!(motion.position(TopRight, mid), TopRight.eighths());
    }

    #[test]
    fn placing_skips_the_glide() {
        let now = Instant::now();
        let mut motion = RingMotion::resting();

        motion.place(swap_top_and_bottom);

        assert_eq!(motion.position(Top, now), Bottom.eighths());
        assert!(!motion.is_moving(now));
    }
}
