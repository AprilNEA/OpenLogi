module

public import Mathlib.Algebra.Order.Field.Rat
public import Mathlib.Data.List.MinMax
public import Mathlib.Data.List.Sort
public import Mathlib.Order.Prod.Lex.Basic

/-!
# Callout leaders: model

The device pages draw a mouse or a keyboard with a card for each control, and a leader: a polyline
from the control to its card.

Rust sources, in `crates/openlogi-desktop/src/`:

* `ui/callouts.rs`: `spread_at_offsets` places the cards, `leader` draws one leader, `routes_cross`
  defines a crossing, and `uncross` deals the cards out again when leaders cross.
* `features/mouse/geometry.rs`: `labels_from_hotspots` places the cards on one side of the mouse.
* `features/keyboard/function_row/callout_layout.rs`: `callout_layout` places the cards of a
  keyboard.

The model uses rational numbers instead of `f32`.
-/

@[expose] public section

namespace OpenLogi.Leaders

/-- A point. For the cards of one edge of a model, `Spot`: the depth from the edge into the model,
and the position along the edge. -/
abbrev Point := ℚ × ℚ

/-! ### Leaders -/

/-- `STUB`. -/
def stub : ℚ := 10

/-- `Slant::turn`: the depth where the leader from `spot` reaches the position of its card. -/
def turn (card : ℚ) (spot : Point) : ℚ := max (spot.1 - |card - spot.2|) (min (-stub) spot.1)

/-- `Slant::slope`: how much deeper the leader lies per unit away from the card. -/
def slope (card : ℚ) (spot : Point) : ℚ :=
  if card = spot.2 then 1 else (spot.1 - turn card spot) / |card - spot.2|

/-- `Slant`, in the order of `Slant::total_cmp`. -/
def run (card : ℚ) (spot : Point) : ℚ ×ₗ ℚ := toLex (turn card spot, slope card spot)

/-- `leader`: from `spot` to a card at position `card`, `inset` outside the edge. -/
def route (inset card : ℚ) (spot : Point) : List Point :=
  if card = spot.2 then [spot, (-inset, card)]
  else [spot, (turn card spot, card), (-inset, card)]

/-- On which side of the line from `p` to `q` the point `r` lies: `cross` in `segments_cross`. -/
def orient (p q r : Point) : ℚ := (q.1 - p.1) * (r.2 - p.2) - (q.2 - p.2) * (r.1 - p.1)

/-- `segments_cross`. The Rust code counts a point within 0.001 of a line as on the line, so it
finds no crossing that this definition does not. -/
def SegmentsCross (a b c d : Point) : Prop :=
  orient a b c * orient a b d < 0 ∧ orient c d a * orient c d b < 0

/-- `routes_cross`. -/
def RoutesCross (r s : List Point) : Prop :=
  ∃ i ∈ r.zip r.tail, ∃ j ∈ s.zip s.tail, SegmentsCross i.1 i.2 j.1 j.2

instance (r s : List Point) : Decidable (RoutesCross r s) := by
  unfold RoutesCross SegmentsCross
  infer_instance

/-- Whether no two leaders cross, for controls with the positions of their cards. -/
def Uncrossed (inset : ℚ) (placed : List (Point × ℚ)) : Prop :=
  placed.Pairwise fun a b ↦ ¬ RoutesCross (route inset a.2 a.1) (route inset b.2 b.1)

instance (inset : ℚ) (placed : List (Point × ℚ)) : Decidable (Uncrossed inset placed) := by
  unfold Uncrossed
  infer_instance

/-! ### Card positions -/

/-- Neighbouring cards that share one start: an entry of `runs` in `spread_at_offsets`. -/
structure Group where
  /-- The sum of the starts that the cards would like. -/
  sum : ℚ
  /-- The number of cards. -/
  count : ℕ

/-- The start that suits the group best. -/
def Group.mean (g : Group) : ℚ := g.sum / g.count

/-- One step of the loop in `spread_at_offsets`: groups that would overlap merge. The list holds the
groups, last one first. -/
def pushGroup : List Group → Group → List Group
  | [], g => [g]
  | last :: groups, g =>
    if last.mean ≤ g.mean then g :: last :: groups
    else pushGroup groups ⟨last.sum + g.sum, last.count + g.count⟩

/-- `spread_at_offsets`: the positions of the cards, in order. -/
def spreadAt (ideal offsets : List ℚ) (lo hi : ℚ) : List ℚ :=
  let groups := (List.zipWith (fun target offset ↦ ⟨target - offset, 1⟩) ideal offsets).foldl
    pushGroup []
  let lastStart := hi - offsets.getLastD 0
  let first := if lo ≤ lastStart then lo else (lo + lastStart) / 2
  let last := if lo ≤ lastStart then lastStart else (lo + lastStart) / 2
  let starts := groups.reverse.flatMap fun g ↦
    List.replicate g.count (max first (min g.mean last))
  List.zipWith (· + ·) starts offsets

/-- `spread_in_order`. -/
def spread (ideal : List ℚ) (spacing lo hi : ℚ) : List ℚ :=
  spreadAt ideal ((List.range ideal.length).map fun i : ℕ ↦ spacing * i) lo hi

/-! ### Dealing out the cards -/

/-- The control that takes the card at position `card`, where `cards` are the ones before it,
nearest first. `none` when no control is left. Among equals, `min_by` takes the first control and
`max_by` the last one. -/
def pick (card : ℚ) (cards : List ℚ) (spots : List Point) : Option Point :=
  ((spots.filter fun s ↦ card < s.2).argmin (run card)).or <|
    ((spots.reverse.argmax Prod.snd).filter fun lowest ↦
      cards.head?.all fun next ↦ next ≤ lowest.2).or <|
        spots.reverse.argmax (run card)

/-- Deals the cards, last one first, out to the controls. -/
def deal : List ℚ → List Point → List (Point × ℚ)
  | [], _ => []
  | card :: cards, spots =>
    match pick card cards spots with
    | none => []
    | some spot => (spot, card) :: deal cards (spots.erase spot)

/-- `uncross`, for controls with the positions of their cards. The Rust code returns dealt pairs in
the order of the cards, this model in the reverse order. -/
def uncross (placed : List (Point × ℚ)) : List (Point × ℚ) :=
  if Uncrossed stub placed then placed
  else deal (placed.map Prod.snd).reverse (placed.map Prod.fst)

/-! ### Mouse -/

/-- `labels_from_hotspots` for one side. `grouped` and `byHeight` are the controls of the side in
the two orders that the Rust code tries; the results hold for any order. -/
def placeSide (grouped byHeight : List Point) (spacing lo hi : ℚ) :
    List (Point × ℚ) :=
  let place (order : List Point) := order.zip (spread (order.map Prod.snd) spacing lo hi)
  if Uncrossed stub (place grouped) then place grouped else uncross (place byHeight)

/-! ### Keyboard

Points count `x` from the left edge of the image and `y` from its upper edge down. The Rust code
moves them by `image_left` and `CALLOUT_BAND_H`. -/

/-- A lane of the cards above the board: `Lane`. -/
inductive Lane
  | lower
  | upper
  deriving DecidableEq

/-- `card_offsets`, from the offset of the first card on. -/
def cardOffsets (apart : ℚ) : ℚ → List Lane → List ℚ
  | _, [] => []
  | first, [_] => [first]
  | first, a :: b :: lanes =>
    first :: cardOffsets apart (first + if a = b then 2 * apart else apart) (b :: lanes)

/-- `shared_slope`: how far leaders move sideways per unit of height, for moves given as a sideways
distance and the height for it. -/
def sharedSlope (moves : List (ℚ × ℚ)) : ℚ :=
  moves.foldl (fun slope move ↦ max slope (|move.1| / move.2)) 1

/-- `passage`: where the leader to a key at `x` passes the rows above that key, whose keys are at
`upper`. -/
def passage (clearance x : ℚ) (upper : List ℚ) : ℚ :=
  match (upper.filter (· ≤ x)).max?, (upper.filter (x < ·)).min? with
  | none, none => x
  | some before, none => max x (before + clearance)
  | none, some after => min x (after - clearance)
  | some before, some after =>
    if after - clearance < before + clearance then (before + after) / 2
    else max (before + clearance) (min x (after - clearance))

/-- The leader from a card above the board, whose lower edge is at `bottom`, to `stop`. It starts to
move sideways at `runY`. The Rust code drops repeated corners. -/
def leaderAbove (runY slope bottom card : ℚ) (stop : Point) : List Point :=
  [(card, bottom), (card, runY), (stop.1, runY + |stop.1 - card| / slope), stop]

/-- The height by which the leader to `key` is above its first stop. -/
def arrival (upper : List Point) (key : Point) : ℚ :=
  match (upper.map Prod.snd).min? with
  | none => key.2
  | some top => min key.2 top

/-- The measurements of a keyboard layout. -/
structure Board where
  /-- `img_w`. -/
  width : ℚ
  /-- `img_h`. -/
  height : ℚ
  /-- The upper end of `fullest_row`. Leaders to keys from here on pass between the keys above. -/
  rowTop : ℚ
  /-- The lower end of `fullest_row`: the keys down to here have their cards above the board. -/
  lastAbove : ℚ
  /-- `KEY_CLEARANCE`. -/
  clearance : ℚ
  /-- `RUN_Y`, where the leaders above the board start their slant. -/
  runY : ℚ
  /-- The lower edge of the cards in a lane. -/
  bottom : Lane → ℚ
  /-- The least distance between neighbours in different lanes. -/
  apart : ℚ
  /-- The first position for a card above the board. -/
  lo : ℚ
  /-- The last position for a card above the board. -/
  hi : ℚ
  /-- `SIDE_GAP`, the distance from the board to the cards beside it. -/
  sideGap : ℚ
  /-- `SIDE_SLOPE`, how far a leader beside the board moves sideways per unit of height. -/
  sideSlope : ℚ
  /-- The height of a card, `KEY_CALLOUT_H`. -/
  cardHeight : ℚ
  /-- The distance between neighbours beside the board. -/
  pitch : ℚ

namespace Board

variable (b : Board)

/-- The keys with a card above the board, from left to right. Of two keys in one column the upper
one goes first. -/
def aboveKeys (keys : List Point) : List Point :=
  (keys.filter fun k ↦ k.2 ≤ b.lastAbove).insertionSort fun p q ↦ toLex p ≤ toLex q

/-- The keys with a card above the board, each with the position of its card. `lanes` has one entry
per key. The results hold for any choice of lanes. -/
def placedAbove (keys : List Point) (lanes : List Lane) : List (Point × ℚ) :=
  let sorted := b.aboveKeys keys
  sorted.zip (spreadAt (sorted.map Prod.fst) (cardOffsets b.apart 0 lanes) b.lo b.hi)

/-- `upper`: the keys that a leader to the fullest row passes. -/
def upperKeys (keys : List Point) : List Point :=
  (b.aboveKeys keys).filter fun k ↦ k.2 < b.rowTop

/-- `turn_y`: where a leader that has passed the `upper` keys turns to its own key. -/
def turnY (upper : List Point) : ℚ :=
  ((upper.map Prod.snd).max?.getD 0 + b.rowTop) / 2

/-- Whether the leader to `key` passes `upper` keys on its way. -/
def Passes (upper : List Point) (key : Point) : Prop :=
  b.rowTop ≤ key.2 ∧ upper ≠ []

instance (upper : List Point) (key : Point) : Decidable (b.Passes upper key) := by
  unfold Passes
  infer_instance

/-- Where the first part of the leader to `key` ends: at the key, or between the `upper` keys. -/
def stop (upper : List Point) (key : Point) : Point :=
  if b.Passes upper key then (passage b.clearance key.1 (upper.map Prod.fst), b.turnY upper)
  else key

/-- `leaders_above`, with the end at the card. -/
def leaderTo (upper : List Point) (slope lastSlope bottom card : ℚ) (key : Point) : List Point :=
  let stop := b.stop upper key
  leaderAbove b.runY slope bottom card stop ++
    if b.Passes upper key then
      [(key.1, b.turnY upper + |key.1 - stop.1| / lastSlope), key]
    else []

/-- `place_cards_above`: each key above with its leader. -/
def above (keys : List Point) (lanes : List Lane) : List (Point × List Point) :=
  let placed := b.placedAbove keys lanes
  let upper := b.upperKeys keys
  let slope := sharedSlope (placed.map fun (key, card) ↦
    ((b.stop upper key).1 - card, arrival upper key - b.runY))
  let lastSlope := sharedSlope (placed.map fun (key, _) ↦
    (key.1 - (b.stop upper key).1, key.2 - b.turnY upper))
  (placed.zip lanes).map fun (a, lane) ↦
    (a.1, b.leaderTo upper slope lastSlope (b.bottom lane) a.2 a.1)

/-- A column of cards beside the board: `Column`. -/
inductive Column
  | left
  | right

/-- A point on the board as a spot of the edge at `column`, with the heights scaled. -/
def toSpot (column : Column) (p : Point) : Point :=
  (match column with | .left => p.1 | .right => b.width - p.1, p.2 * b.sideSlope)

/-- `to_pane`, the way back. -/
def ofSpot (column : Column) (s : Point) : Point :=
  (match column with | .left => s.1 | .right => b.width - s.1, s.2 / b.sideSlope)

/-- The cards that `place_cards_beside` gives to `keys`: each spot with the position of its card. -/
def placedBeside (column : Column) (keys : List Point) : List (Point × ℚ) :=
  let sorted := keys.insertionSort fun p q ↦ p.2 ≤ q.2
  let lo := b.lastAbove + b.cardHeight / 2
  let hi := max (b.height - b.cardHeight / 2) (lo + ((sorted.length - 1 : ℕ) : ℚ) * b.pitch)
  let cards := spread (sorted.map Prod.snd) b.pitch lo hi
  (sorted.map (b.toSpot column)).zip (cards.map (· * b.sideSlope))

/-- `place_cards_beside`: each key of a column with its leader. -/
def beside (column : Column) (keys : List Point) : List (Point × List Point) :=
  (uncross (b.placedBeside column keys)).map fun a ↦
    (b.ofSpot column a.1, (route b.sideGap a.2 a.1).map (b.ofSpot column))

/-- The keys of a column: `Band::Beside` in `bands`. -/
def besideKeys (keys : List Point) : Column → List Point
  | .left => keys.filter fun k ↦ b.lastAbove < k.2 ∧ k.1 < b.width / 2
  | .right => keys.filter fun k ↦ b.lastAbove < k.2 ∧ b.width / 2 ≤ k.1

/-- `callout_layout`: every key with its leader. -/
def leaders (keys : List Point) (lanes : List Lane) : List (Point × List Point) :=
  b.above keys lanes ++ b.beside .left (b.besideKeys keys .left) ++
    b.beside .right (b.besideKeys keys .right)

end Board

end OpenLogi.Leaders
