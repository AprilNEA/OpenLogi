use std::cmp::Ordering;

/// How far past the model's edge the slant of a leader may reach. Kept small
/// enough to end before the cards; a slant that would reach further steepens
/// instead.
pub(crate) const STUB: f32 = 10.;

/// A place on a model, measured from the edge that its card sits beyond.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Spot {
    /// From the edge into the model; negative outside it.
    pub(crate) depth: f32,
    pub(crate) along: f32,
}

/// A control and the card it leads to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Callout {
    /// The caller's index of the control.
    pub(crate) index: usize,
    pub(crate) spot: Spot,
    /// The middle of the card along the edge.
    pub(crate) card: f32,
}

/// The leader from `spot` to a card that starts `inset` outside the edge: a
/// slant to the card's position, at 45° where there is room, then straight out.
pub(crate) fn leader(spot: Spot, card: f32, inset: f32) -> Vec<Spot> {
    let end = Spot {
        depth: -inset,
        along: card,
    };
    if card - spot.along == 0. {
        return vec![spot, end];
    }
    let turn = Spot {
        depth: Slant::new(spot, card).turn,
        along: card,
    };
    vec![spot, turn, end]
}

/// The slanted part of a leader.
#[derive(Clone, Copy, Debug)]
struct Slant {
    /// The depth where the leader reaches its card's position.
    turn: f32,
    /// How much deeper the leader lies per unit away from the card.
    slope: f32,
}

impl Slant {
    fn new(spot: Spot, card: f32) -> Self {
        let run = (card - spot.along).abs();
        let turn = (spot.depth - run).max((-STUB).min(spot.depth));
        let slope = if run == 0. {
            1.
        } else {
            (spot.depth - turn) / run
        };
        Self { turn, slope }
    }

    /// Of two slants to one card from the same side of it, the lesser one lies
    /// nowhere deeper than the other.
    fn total_cmp(self, other: Self) -> Ordering {
        self.turn
            .total_cmp(&other.turn)
            .then(self.slope.total_cmp(&other.slope))
    }
}

/// Past [`STUB`] every leader runs straight out at its own card's position, so
/// a crossing shows before that.
pub(crate) fn leaders_cross(callouts: &[Callout]) -> bool {
    let routes: Vec<Vec<(f32, f32)>> = callouts
        .iter()
        .map(|callout| {
            leader(callout.spot, callout.card, STUB)
                .into_iter()
                .map(|corner| (corner.depth, corner.along))
                .collect()
        })
        .collect();
    routes
        .iter()
        .enumerate()
        .any(|(i, a)| routes[i + 1..].iter().any(|b| routes_cross(a, b)))
}

/// Keeps `callouts`, in the order of their cards, while no two leaders cross.
/// Otherwise the same cards go to other controls, so that no leaders cross.
/// `proofs/OpenLogi/Leaders` proves that this works for any controls on the
/// model; change the Lean model with this function.
///
/// The last card goes first, to a control whose leader leaves every other
/// control on one side:
///
/// - While controls sit past the card, their leaders all have to pass its
///   position. The one that passes nearest the cards takes it.
/// - A last control that is level with or past the next card takes it: every
///   other leader stays before that control.
/// - Otherwise the control whose leader lies deepest takes it.
pub(crate) fn uncross(callouts: Vec<Callout>) -> Vec<Callout> {
    if !leaders_cross(&callouts) {
        return callouts;
    }
    let mut left = callouts.clone();
    let mut dealt = Vec::with_capacity(callouts.len());
    for (position, &Callout { card, .. }) in callouts.iter().enumerate().rev() {
        let by_slant = |a: &usize, b: &usize| {
            Slant::new(left[*a].spot, card).total_cmp(Slant::new(left[*b].spot, card))
        };
        let next = position.checked_sub(1).map(|next| callouts[next].card);
        let pick = (0..left.len())
            .filter(|&i| left[i].spot.along > card)
            .min_by(by_slant)
            .or_else(|| {
                (0..left.len())
                    .max_by(|&a, &b| left[a].spot.along.total_cmp(&left[b].spot.along))
                    .filter(|&last| next.is_none_or(|next| left[last].spot.along >= next))
            })
            .or_else(|| (0..left.len()).max_by(by_slant));
        if let Some(pick) = pick {
            let control = left.remove(pick);
            dealt.push(Callout { card, ..control });
        }
    }
    dealt.reverse();
    dealt
}

/// Segments that only touch at an end do not count, so two leaders meeting the
/// same card edge are fine.
pub(crate) fn routes_cross(a: &[(f32, f32)], b: &[(f32, f32)]) -> bool {
    a.windows(2)
        .any(|s| b.windows(2).any(|t| segments_cross(s[0], s[1], t[0], t[1])))
}

fn segments_cross(a: (f32, f32), b: (f32, f32), c: (f32, f32), d: (f32, f32)) -> bool {
    fn side(p: (f32, f32), q: (f32, f32), r: (f32, f32)) -> i8 {
        let cross = (q.0 - p.0) * (r.1 - p.1) - (q.1 - p.1) * (r.0 - p.0);
        if cross > 1e-3 {
            1
        } else if cross < -1e-3 {
            -1
        } else {
            0
        }
    }
    side(a, b, c) * side(a, b, d) < 0 && side(c, d, a) * side(c, d, b) < 0
}

/// The least-squares closest positions to `ideal`, which must already read in
/// the order the cards should, so a card never jumps past its neighbour and the
/// leaders keep their order. Cards that cannot all fit overflow both ends
/// evenly.
#[expect(
    clippy::cast_precision_loss,
    reason = "a row holds at most a few dozen callouts — well under f32 mantissa"
)]
pub(crate) fn spread_in_order(ideal: &[f32], spacing: f32, lo: f32, hi: f32) -> Vec<f32> {
    let offsets: Vec<f32> = (0..ideal.len())
        .map(|index| spacing * index as f32)
        .collect();
    spread_at_offsets(ideal, &offsets, lo, hi)
}

/// `offsets` gives each card's least distance from the first one,
/// non-decreasing, so card `i + 1` stays at least `offsets[i + 1] - offsets[i]`
/// past card `i`.
#[expect(
    clippy::cast_precision_loss,
    reason = "a row holds at most a few dozen callouts — well under f32 mantissa"
)]
pub(crate) fn spread_at_offsets(ideal: &[f32], offsets: &[f32], lo: f32, hi: f32) -> Vec<f32> {
    let Some(&last_offset) = offsets.last() else {
        return Vec::new();
    };
    // Shifting each target back by its offset turns "at least that far
    // apart" into "non-decreasing", which pooling adjacent violators solves
    // in one pass: a run that would cross is replaced by its mean.
    let mut runs: Vec<(f32, usize)> = Vec::with_capacity(ideal.len());
    for (target, offset) in ideal.iter().zip(offsets) {
        runs.push((target - offset, 1));
        while let [.., (sum_a, len_a), (sum_b, len_b)] = runs[..] {
            if sum_a / len_a as f32 <= sum_b / len_b as f32 {
                break;
            }
            runs.truncate(runs.len() - 2);
            runs.push((sum_a + sum_b, len_a + len_b));
        }
    }
    let last_start = hi - last_offset;
    let (first, last) = if last_start >= lo {
        (lo, last_start)
    } else {
        let centred = f32::midpoint(lo, last_start);
        (centred, centred)
    };
    runs.into_iter()
        .flat_map(|(sum, len)| std::iter::repeat_n((sum / len as f32).clamp(first, last), len))
        .zip(offsets)
        .map(|(start, offset)| start + offset)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spread_keeps_ideal_positions_that_already_fit() {
        assert_eq!(
            spread_in_order(&[10., 50., 120.], 30., 0., 200.),
            [10., 50., 120.]
        );
    }

    #[test]
    fn spread_pushes_a_crowded_run_apart_around_its_mean() {
        let ys = spread_in_order(&[100., 105., 110.], 20., 0., 300.);
        assert_eq!(ys, [85., 105., 125.]);
    }

    #[test]
    fn spread_never_reorders_and_stays_in_bounds() {
        let ys = spread_in_order(&[5., 0., 300.], 40., 20., 280.);
        assert_eq!(ys, [20., 60., 280.]);
    }

    #[test]
    fn spread_centres_a_row_too_long_for_its_bounds() {
        let ys = spread_in_order(&[0., 0., 0.], 100., 0., 100.);
        assert_eq!(ys, [-50., 50., 150.]);
    }

    #[test]
    fn crossing_and_touching_polylines_are_told_apart() {
        let down = [(0., 0.), (10., 10.)];
        let up = [(0., 10.), (10., 0.)];
        let beside = [(10., 10.), (20., 10.)];
        assert!(routes_cross(&down, &up));
        assert!(!routes_cross(&down, &beside));
    }
}
