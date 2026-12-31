module

public import Mathlib.Algebra.Order.Field.Rat
public import Mathlib.Data.List.MinMax
public import Mathlib.Order.Prod.Lex.Basic

/-!
# Mouse label leaders: model

Where the label cards on one side of the mouse go, and the polyline from each control to its card.

Rust sources, in `crates/openlogi-desktop/src/`:

* `ui/callouts.rs`: `spread_in_order` places the cards, `routes_cross` defines a crossing.
* `features/mouse/leader_lines.rs`: `route` draws one leader, `Run` compares two.
* `features/mouse/geometry.rs`: `labels_from_hotspots` places a side, `uncrossed` deals its cards
  out again when leaders cross.

The model uses rational numbers instead of `f32`. It counts `x` from the silhouette's edge on the
cards' side into the model, as `Side::mirror` does, so it covers both sides. `y` increases
downward.
-/

@[expose] public section

namespace OpenLogi.LabelLeaders

/-- A point: `x` inward from the silhouette's edge, `y` downward. -/
abbrev Point := ℚ × ℚ

/-! ### Leaders -/

/-- `leader_lines::STUB`. -/
def stub : ℚ := 10

/-- `Run::turn`: where the leader from `spot` reaches the height of its card. -/
def turn (card : ℚ) (spot : Point) : ℚ := max (spot.1 - |card - spot.2|) (min (-stub) spot.1)

/-- `Run::slope`: how far inward the leader lies per unit of height away from the card. -/
def slope (card : ℚ) (spot : Point) : ℚ :=
  if card = spot.2 then 1 else (spot.1 - turn card spot) / |card - spot.2|

/-- `Run`, in the order of `Run::total_cmp`. -/
def run (card : ℚ) (spot : Point) : ℚ ×ₗ ℚ := toLex (turn card spot, slope card spot)

/-- `route`: the leader from `spot` to a card at height `card`, `inset` outside the silhouette. -/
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

/-- Whether no two leaders cross, for controls with the heights of their cards. -/
def Uncrossed (inset : ℚ) (placed : List (Point × ℚ)) : Prop :=
  placed.Pairwise fun a b ↦ ¬ RoutesCross (route inset a.2 a.1) (route inset b.2 b.1)

/-! ### Card heights -/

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

/-- `spread_in_order`: the heights of the cards, top to bottom. -/
def spread (ideal : List ℚ) (spacing lo hi : ℚ) : List ℚ :=
  let offsets := (List.range ideal.length).map fun i : ℕ ↦ spacing * i
  let groups := (List.zipWith (fun target offset ↦ ⟨target - offset, 1⟩) ideal offsets).foldl
    pushGroup []
  let lastStart := hi - spacing * ((ideal.length : ℚ) - 1)
  let first := if lo ≤ lastStart then lo else (lo + lastStart) / 2
  let last := if lo ≤ lastStart then lastStart else (lo + lastStart) / 2
  let starts := groups.reverse.flatMap fun g ↦
    List.replicate g.count (max first (min g.mean last))
  List.zipWith (· + ·) starts offsets

/-! ### Dealing out the cards -/

/-- The control that takes the card at height `card`, where `cards` are the ones above it, nearest
first. `none` when no control is left. Among equals, `min_by` takes the first control and `max_by`
the last one. -/
def pick (card : ℚ) (cards : List ℚ) (spots : List Point) : Option Point :=
  ((spots.filter fun s ↦ card < s.2).argmin (run card)).or <|
    ((spots.reverse.argmax Prod.snd).filter fun lowest ↦
      cards.head?.all fun next ↦ next ≤ lowest.2).or <|
        spots.reverse.argmax (run card)

/-- `uncrossed`: deals the cards, lowest first, out to the controls. -/
def deal : List ℚ → List Point → List (Point × ℚ)
  | [], _ => []
  | card :: cards, spots =>
    match pick card cards spots with
    | none => []
    | some spot => (spot, card) :: deal cards (spots.erase spot)

open Classical in
/-- `labels_from_hotspots` for one side. `grouped` and `byHeight` are the controls of the side in
the two orders that the Rust code tries; the results hold for any order. -/
noncomputable def placeSide (grouped byHeight : List Point) (spacing lo hi : ℚ) :
    List (Point × ℚ) :=
  let place (order : List Point) := order.zip (spread (order.map Prod.snd) spacing lo hi)
  if Uncrossed stub (place grouped) then place grouped
  else deal (spread (byHeight.map Prod.snd) spacing lo hi).reverse byHeight

end OpenLogi.LabelLeaders
