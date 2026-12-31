//! Where the Keys tab puts each key's callout card and how its leader runs.
//!
//! Every card sits where its key is. The keyboard's fullest row, and every row
//! above it, get their cards above the board; a key further down — navigation
//! keys, a G-series keyboard's G-keys — gets its card beside the board. The
//! cards beside the board start below the last row that has cards above it, so
//! a leader from above never meets one from the side.
//!
//! Cards above the board alternate between two lanes so each can be about two
//! key pitches wide; a leader from the upper lane drops through the gap between
//! two lower cards. Where keys of two rows sit almost on top of each other — a
//! G-series keyboard's M keys over F1–F4 — the lanes follow the rows instead,
//! if the cards fit that way, so each row's cards read as a group.
//!
//! Cards that would overlap are pushed apart as little as possible without
//! changing their order (see [`spread_at_offsets`]). The leaders above the board
//! then share one slope and pass between the keys of a row above their own (see
//! [`passage`]), and [`uncross`] pairs the cards beside it with their keys.
//! `proofs/OpenLogi/Leaders/Keyboard.lean` proves that no two leaders of a
//! keyboard cross; change the Lean model with this file.

use super::{CALLOUT_BAND_H, KEY_CALLOUT_H, KEY_CALLOUT_TOP_LOWER, KEY_CALLOUT_TOP_UPPER};
use crate::ui::callouts::{Callout, Spot, leader, spread_at_offsets, spread_in_order, uncross};

/// A card holds one icon.
const KEY_CALLOUT_MAX_W: f32 = 48.;
/// Cards get no narrower than this to sit straight above close keys.
const KEY_CALLOUT_MIN_W: f32 = 44.;
/// Down to this, room for the icon, to fit every card of a crowded band.
const KEY_CALLOUT_TIGHT_W: f32 = 26.;
/// On each side of a leader that drops between two lower cards.
const LEADER_CLEARANCE: f32 = 7.;
/// From a leader to the marker of a key it passes on the way to a lower row.
/// Wide enough for a marker that sits off the middle of its key: the K650's
/// media markers are about 5 px to the right of it.
const KEY_CLEARANCE: f32 = 14.;
/// Where the leaders above the board start their slant toward their keys.
const RUN_Y: f32 = KEY_CALLOUT_TOP_LOWER + KEY_CALLOUT_H + 6.;
const SIDE_CARD_W: f32 = KEY_CALLOUT_MAX_W;
const SIDE_GAP: f32 = 24.;
const SIDE_BAND_W: f32 = SIDE_GAP + SIDE_CARD_W;
const SIDE_CARD_GAP: f32 = 8.;
/// How far the slant of a leader beside the board moves sideways per unit of
/// height. At 45° it would run over the key diagonally across from its own.
const SIDE_SLOPE: f32 = 0.5;
/// Markers of two rows lie at least this fraction of the image height apart.
const ROW_BAND: f32 = 0.06;

/// In pane coordinates. The height is [`KEY_CALLOUT_H`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CardRect {
    pub(super) left: f32,
    pub(super) top: f32,
    pub(super) width: f32,
}

/// Indexed by key.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct CalloutLayout {
    pub(super) cards: Vec<CardRect>,
    /// Corners in pane coordinates.
    pub(super) leaders: Vec<Vec<(f32, f32)>>,
    pub(super) image_left: f32,
    /// The render plus any band of cards beside it.
    pub(super) pane_w: f32,
    /// Cards beside a short board reach past its lower edge.
    pub(super) pane_h: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Band {
    Above,
    Beside(Column),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Column {
    Left,
    Right,
}

/// `markers` are fractions of the `img_w` × `img_h` render.
pub(super) fn callout_layout(markers: &[(f32, f32)], img_w: f32, img_h: f32) -> CalloutLayout {
    let bands = bands(markers);
    let image_left = if bands.contains(&Band::Beside(Column::Left)) {
        SIDE_BAND_W
    } else {
        0.
    };
    let pane_w = img_w + side_bands_width(markers);
    let keys: Vec<(f32, f32)> = markers
        .iter()
        .map(|&(x, y)| (image_left + x * img_w, CALLOUT_BAND_H + y * img_h))
        .collect();
    let mut layout = CalloutLayout {
        cards: vec![
            CardRect {
                left: 0.,
                top: 0.,
                width: 0.,
            };
            markers.len()
        ],
        leaders: vec![Vec::new(); markers.len()],
        image_left,
        pane_w,
        pane_h: CALLOUT_BAND_H + img_h,
    };
    let in_band =
        |band: Band| -> Vec<usize> { (0..markers.len()).filter(|&i| bands[i] == band).collect() };
    let (row_top, row_end) = fullest_row(markers);
    let to_pane_y = |y: f32| CALLOUT_BAND_H + y * img_h;
    let above = in_band(Band::Above);
    place_cards_above(&mut layout, above, &keys, to_pane_y(row_top), img_h);
    let top = to_pane_y(row_end);
    for column in [Column::Right, Column::Left] {
        let beside = in_band(Band::Beside(column));
        place_cards_beside(&mut layout, beside, &keys, column, (img_w, img_h), top);
    }
    layout
}

pub(super) fn side_bands_width(markers: &[(f32, f32)]) -> f32 {
    let bands = bands(markers);
    [Column::Left, Column::Right]
        .into_iter()
        .filter(|&column| bands.contains(&Band::Beside(column)))
        .map(|_| SIDE_BAND_W)
        .sum()
}

fn bands(markers: &[(f32, f32)]) -> Vec<Band> {
    let (_, row_end) = fullest_row(markers);
    markers
        .iter()
        .map(|&(x, y)| {
            if y <= row_end {
                Band::Above
            } else if x < 0.5 {
                Band::Beside(Column::Left)
            } else {
                Band::Beside(Column::Right)
            }
        })
        .collect()
}

/// The highest and the lowest marker of the row that holds the most keys.
fn fullest_row(markers: &[(f32, f32)]) -> (f32, f32) {
    let mut ys: Vec<f32> = markers.iter().map(|&(_, y)| y).collect();
    ys.sort_by(f32::total_cmp);
    ys.chunk_by(|a, b| b - a < ROW_BAND)
        .max_by_key(|row| row.len())
        .and_then(|row| Some((*row.first()?, *row.last()?)))
        .unwrap_or_default()
}

/// Neighbours in different lanes stay far enough apart for an upper leader to
/// pass the lower card; neighbours in one lane, a whole card plus that room.
/// The last row with cards here starts at `row_top`.
fn place_cards_above(
    layout: &mut CalloutLayout,
    mut above: Vec<usize>,
    keys: &[(f32, f32)],
    row_top: f32,
    img_h: f32,
) {
    // Of two keys in one column the upper one goes first, so the leader of the
    // lower one passes it on the right.
    above.sort_by(|&a, &b| {
        let ((ax, ay), (bx, by)) = (keys[a], keys[b]);
        ax.total_cmp(&bx).then(ay.total_cmp(&by))
    });
    let xs: Vec<f32> = above.iter().map(|&i| keys[i].0).collect();
    let width = band_card_width(&xs, layout.pane_w);
    let apart = width / 2. + LEADER_CLEARANCE;
    let ordered: Vec<(f32, f32)> = above.iter().map(|&i| keys[i]).collect();
    let mut lanes = band_lanes(&ordered, apart, ROW_BAND * img_h);
    let mut offsets = card_offsets(&lanes, apart);
    if offsets
        .last()
        .is_some_and(|last| last + width > layout.pane_w)
    {
        lanes = [Lane::Lower, Lane::Upper]
            .into_iter()
            .cycle()
            .take(above.len())
            .collect();
        offsets = card_offsets(&lanes, apart);
    }
    let centres = spread_at_offsets(&xs, &offsets, width / 2., layout.pane_w - width / 2.);
    let leaders = leaders_above(&ordered, &centres, row_top);
    for (((&i, centre), lane), mut leader) in above.iter().zip(centres).zip(lanes).zip(leaders) {
        let top = match lane {
            Lane::Lower => KEY_CALLOUT_TOP_LOWER,
            Lane::Upper => KEY_CALLOUT_TOP_UPPER,
        };
        layout.cards[i] = CardRect {
            left: centre - width / 2.,
            top,
            width,
        };
        leader.insert(0, (centre, top + KEY_CALLOUT_H));
        layout.leaders[i] = leader;
    }
}

/// The leaders to `keys` from [`RUN_Y`] on, where each starts below the middle
/// of its card. Where rows lie above the one that starts at `row_top`, the
/// leaders to that row first pass between the keys of those rows and turn to
/// their own keys below them.
fn leaders_above(keys: &[(f32, f32)], centres: &[f32], row_top: f32) -> Vec<Vec<(f32, f32)>> {
    let upper: Vec<(f32, f32)> = keys.iter().copied().filter(|&(_, y)| y < row_top).collect();
    let upper_xs: Vec<f32> = upper.iter().map(|&(x, _)| x).collect();
    let (upper_top, upper_end) = upper
        .iter()
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(top, end), &(_, y)| {
            (top.min(y), end.max(y))
        });
    let turn_y = f32::midpoint(upper_end, row_top);
    let passages: Vec<f32> = keys
        .iter()
        .map(|&(x, y)| {
            if y < row_top {
                x
            } else {
                passage(x, &upper_xs)
            }
        })
        .collect();
    let slope = shared_slope(
        keys.iter()
            .zip(&passages)
            .zip(centres)
            .map(|((&(_, y), passage), centre)| (passage - centre, y.min(upper_top) - RUN_Y)),
    );
    let last_slope = shared_slope(
        keys.iter()
            .zip(&passages)
            .map(|(&(x, y), passage)| (x - passage, y - turn_y)),
    );
    keys.iter()
        .zip(passages)
        .zip(centres)
        .map(|((&(x, y), passage), &centre)| {
            let mut corners = vec![
                (centre, RUN_Y),
                (passage, RUN_Y + (passage - centre).abs() / slope),
            ];
            if y >= row_top && !upper.is_empty() {
                corners.push((passage, turn_y));
                corners.push((x, turn_y + (x - passage).abs() / last_slope));
            }
            corners.push((x, y));
            corners.dedup();
            corners
        })
        .collect()
}

/// How far leaders move sideways per unit of height: 45°, or more where one of
/// `moves`, each a sideways distance and the height it has for that, needs it.
/// One slope for all of them keeps the leaders in the order of their keys.
fn shared_slope(moves: impl Iterator<Item = (f32, f32)>) -> f32 {
    moves
        .map(|(sideways, height)| sideways.abs() / height)
        .fold(1., f32::max)
}

/// Where the leader to a key at `x` passes the rows above that key, whose keys
/// are at `upper`, in order: straight above its own key, or as near to that as
/// [`KEY_CLEARANCE`] from the keys on both sides allows. A gap too narrow for
/// that is passed in the middle.
fn passage(x: f32, upper: &[f32]) -> f32 {
    let (before, after) = upper.split_at(upper.partition_point(|&key| key <= x));
    let lo = before
        .last()
        .map_or(f32::NEG_INFINITY, |key| key + KEY_CLEARANCE);
    let hi = after
        .first()
        .map_or(f32::INFINITY, |key| key - KEY_CLEARANCE);
    if lo > hi {
        f32::midpoint(lo, hi)
    } else {
        x.clamp(lo, hi)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lane {
    /// Nearer the board; leaders from the upper lane pass between its cards.
    Lower,
    Upper,
}

/// How far each card has to stay from the first one.
fn card_offsets(lanes: &[Lane], apart: f32) -> Vec<f32> {
    let steps = lanes.windows(2).scan(0., |offset, pair| {
        *offset += if pair[0] == pair[1] {
            2. * apart
        } else {
            apart
        };
        Some(*offset)
    });
    lanes.first().map(|_| 0.).into_iter().chain(steps).collect()
}

/// A key of one row that another row's key nearly touches — closer than two
/// cards in different lanes may sit — takes the lane of its row, so neither
/// row's cards interleave with the other's. `keys` are in x order; keys of one
/// row lie less than `row_gap` apart vertically.
fn band_lanes(keys: &[(f32, f32)], apart: f32, row_gap: f32) -> Vec<Lane> {
    let row_lane = |&(x, y): &(f32, f32)| {
        let (mut above, mut below) = (false, false);
        for &(other_x, other_y) in keys {
            if (other_x - x).abs() < apart && (other_y - y).abs() >= row_gap {
                above |= other_y < y;
                below |= other_y > y;
            }
        }
        match (above, below) {
            (false, true) => Some(Lane::Upper),
            (true, _) => Some(Lane::Lower),
            (false, false) => None,
        }
    };
    let fixed: Vec<Option<Lane>> = keys.iter().map(row_lane).collect();
    let mut lanes: Vec<Lane> = Vec::with_capacity(keys.len());
    for (i, lane) in fixed.iter().enumerate() {
        let neighbour = match i.checked_sub(1) {
            Some(left) => Some(lanes[left]),
            None => fixed.get(1).copied().flatten(),
        };
        lanes.push(lane.unwrap_or(match neighbour {
            Some(Lane::Lower) => Lane::Upper,
            Some(Lane::Upper) | None => Lane::Lower,
        }));
    }
    lanes
}

/// The cards start below `top`, where the cards above the board have their last
/// row of keys.
fn place_cards_beside(
    layout: &mut CalloutLayout,
    mut beside: Vec<usize>,
    keys: &[(f32, f32)],
    column: Column,
    (img_w, img_h): (f32, f32),
    top: f32,
) {
    let (board_edge, outward) = match column {
        Column::Left => (layout.image_left, -1.),
        Column::Right => (layout.image_left + img_w, 1.),
    };
    // Scaling the heights turns the 45° of `leader` into `SIDE_SLOPE`.
    let to_pane = |corner: Spot| {
        (
            board_edge - outward * corner.depth,
            corner.along / SIDE_SLOPE,
        )
    };
    beside.sort_by(|&a, &b| keys[a].1.total_cmp(&keys[b].1));
    let ys: Vec<f32> = beside.iter().map(|&i| keys[i].1).collect();
    let pitch = KEY_CALLOUT_H + SIDE_CARD_GAP;
    let lo = top + KEY_CALLOUT_H / 2.;
    let hi = (CALLOUT_BAND_H + img_h - KEY_CALLOUT_H / 2.).max(lo + gaps(beside.len()) * pitch);
    let placed = beside
        .iter()
        .zip(spread_in_order(&ys, pitch, lo, hi))
        .map(|(&index, card)| Callout {
            index,
            spot: Spot {
                depth: (board_edge - keys[index].0) * outward,
                along: keys[index].1 * SIDE_SLOPE,
            },
            card: card * SIDE_SLOPE,
        })
        .collect();
    for callout in uncross(placed) {
        let (edge, centre) = to_pane(Spot {
            depth: -SIDE_GAP,
            along: callout.card,
        });
        layout.cards[callout.index] = CardRect {
            left: match column {
                Column::Left => edge - SIDE_CARD_W,
                Column::Right => edge,
            },
            top: centre - KEY_CALLOUT_H / 2.,
            width: SIDE_CARD_W,
        };
        layout.leaders[callout.index] = leader(callout.spot, callout.card, SIDE_GAP)
            .into_iter()
            .map(to_pane)
            .collect();
        layout.pane_h = layout.pane_h.max(centre + KEY_CALLOUT_H / 2.);
    }
}

fn band_card_width(xs: &[f32], pane_w: f32) -> f32 {
    let pitch = xs
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .fold(f32::INFINITY, f32::min);
    let gaps = gaps(xs.len());
    // `gaps` neighbours `width / 2 + clearance` apart plus one full card.
    let fits = (pane_w - gaps * LEADER_CLEARANCE) / (gaps / 2. + 1.);
    (2. * pitch - 2. * LEADER_CLEARANCE)
        .clamp(KEY_CALLOUT_MIN_W, KEY_CALLOUT_MAX_W)
        .min(fits)
        .max(KEY_CALLOUT_TIGHT_W)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "a row holds at most a few dozen keys — well under f32 mantissa"
)]
fn gaps(cards: usize) -> f32 {
    cards.saturating_sub(1) as f32
}
