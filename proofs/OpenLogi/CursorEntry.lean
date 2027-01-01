module

public import Mathlib.Algebra.Order.Field.Rat
public import Mathlib.Data.List.Dedup
public import Mathlib.Data.List.Sort
public import Mathlib.Order.Prod.Lex.Basic
public import Mathlib.Tactic.Linarith

/-!
# Flow cursor entry point

Rust sources, in `crates/`:

* `openlogi-hook/src/edge.rs`: `ExposedEdges`, the display edges that lead off the computer.
* `openlogi-agent-core/src/flow/edge/detector.rs`: `contains_with_tolerance`, when a cursor touches
  an edge.
* `openlogi-agent-core/src/flow/edge.rs`: `EntrySpot`, which validates the entry side and a finite
  fraction in `0..=1` before placement.
* `openlogi-agent-core/src/flow/pointer.rs`: `entry_position`, where an arriving cursor lands.

The model uses rational numbers instead of `f64`, and one definition for both axes where the Rust
code matches on the four sides.

Results, for displays that do not overlap and are more than 3 units wide and high:

* `entryPosition_on_display`: the entry point lies on a display;
* `entryPosition_touches_no_edge`: the entry point touches no exposed edge, so an arrival cannot
  start a crossing, provided that every exposed edge on the entry side is longer than 2 units;
* `sliver_touches_edge`: the proviso is needed. Two displays that are 2 units out of line expose a
  sliver, and a cursor that enters through the sliver touches the edge around the corner.
-/

@[expose] public section

namespace OpenLogi.CursorEntry

/-- A coordinate axis of the desktop. -/
inductive Axis
  /-- Increases rightward. -/
  | x
  /-- Increases downward. -/
  | y
  deriving DecidableEq

/-- The axis along an edge, for the axis across the edge. -/
def Axis.other : Axis → Axis
  | x => y
  | y => x

/-- A side of a display: `FlowEdge`. -/
structure Side where
  /-- The axis across the edge. -/
  axis : Axis
  /-- Whether the side is the one with the larger coordinate. -/
  far : Bool
  deriving DecidableEq

namespace Side

/-- The minimum-x side. -/
def left : Side := ⟨.x, false⟩
/-- The maximum-x side. -/
def right : Side := ⟨.x, true⟩
/-- The minimum-y side. -/
def top : Side := ⟨.y, false⟩
/-- The maximum-y side. -/
def bottom : Side := ⟨.y, true⟩

/-- `SIDES`. -/
def all : List Side := [left, right, top, bottom]

/-- The order of `FlowEdge`. -/
def index : Side → ℕ
  | ⟨.x, false⟩ => 0
  | ⟨.x, true⟩ => 1
  | ⟨.y, false⟩ => 2
  | ⟨.y, true⟩ => 3

end Side

/-- A point of the desktop: `DesktopPoint`. -/
abbrev Point := Axis → ℚ

/-- A display: `DisplayRect`. It covers the points from `lo` up to but not including `hi`. -/
structure Display where
  /-- The left and top coordinates. -/
  lo : Point
  /-- The right and bottom coordinates. -/
  hi : Point

namespace Display

instance : DecidableEq Display := fun D E ↦
  decidable_of_iff (D.lo .x = E.lo .x ∧ D.lo .y = E.lo .y ∧ D.hi .x = E.hi .x ∧ D.hi .y = E.hi .y)
    ⟨fun ⟨h₁, h₂, h₃, h₄⟩ ↦ by
      obtain ⟨_, _⟩ := D
      obtain ⟨_, _⟩ := E
      congr <;> funext a <;> cases a <;> assumption, by rintro rfl; simp⟩

/-- The coordinate of a side: the first component of `side_span`. -/
def edge (D : Display) (s : Side) : ℚ := if s.far then D.hi s.axis else D.lo s.axis

/-- Whether `O` continues the desktop past a side of `D`: `blocks_side`. -/
def BlockedBy (D O : Display) (s : Side) : Prop :=
  if s.far then O.lo s.axis ≤ D.hi s.axis ∧ D.hi s.axis < O.hi s.axis
  else O.lo s.axis < D.lo s.axis ∧ D.lo s.axis ≤ O.hi s.axis

instance (D O : Display) (s : Side) : Decidable (D.BlockedBy O s) := by
  unfold BlockedBy
  infer_instance

/-- Whether two displays share no point. -/
def Apart (D E : Display) : Prop := ∃ a, D.hi a ≤ E.lo a ∨ E.hi a ≤ D.lo a

end Display

/-- One exposed portion of a display edge: `EdgeSegment`. -/
structure Segment where
  /-- The side that the segment belongs to. -/
  side : Side
  /-- The position across the edge. -/
  coordinate : ℚ
  /-- The first position along the edge. -/
  start : ℚ
  /-- The position where the segment ends, excluded. -/
  stop : ℚ
  deriving DecidableEq

/-- The length of a segment. -/
def Segment.length (S : Segment) : ℚ := S.stop - S.start

/-- The loop of `exposed_intervals`: what the intervals `covered`, sorted by their start, leave of
the interval from `cursor` to `stop`. -/
def exposedFrom (stop : ℚ) : ℚ → List (ℚ × ℚ) → List (ℚ × ℚ)
  | cursor, [] => if cursor < stop then [(cursor, stop)] else []
  | cursor, (a, b) :: covered =>
    if b ≤ cursor then exposedFrom stop cursor covered
    else
      (if cursor < a then [(cursor, a)] else []) ++
        if stop ≤ b then [] else exposedFrom stop b covered

/-- `exposed_intervals`. -/
def exposedIntervals (start stop : ℚ) (covered : List (ℚ × ℚ)) : List (ℚ × ℚ) :=
  exposedFrom stop start <|
    ((covered.map fun c ↦ (max c.1 start, min c.2 stop)).filter fun c ↦ c.1 < c.2).insertionSort
      fun c c' ↦ c.1 ≤ c'.1

/-- The exposed segments of one side of `D`: the inner loop of `ExposedEdges::from_displays`. -/
def displaySegments (displays : List Display) (D : Display) (s : Side) : List Segment :=
  let along := s.axis.other
  let covered := (displays.filter fun O ↦ O ≠ D ∧ D.BlockedBy O s).map fun O ↦
    (O.lo along, O.hi along)
  (exposedIntervals (D.lo along) (D.hi along) covered).map fun i ↦ ⟨s, D.edge s, i.1, i.2⟩

/-- One step of the loop in `merge_collinear`. The list holds the merged segments, last one
first. -/
def mergeStep : List Segment → Segment → List Segment
  | [], S => [S]
  | last :: merged, S =>
    if last.side = S.side ∧ last.coordinate = S.coordinate ∧ S.start ≤ last.stop then
      { last with stop := max last.stop S.stop } :: merged
    else S :: last :: merged

/-- The order in which `merge_collinear` visits the segments. -/
def Segment.MergesBefore (S T : Segment) : Prop :=
  toLex (S.side.index, toLex (S.coordinate, S.start)) ≤
    toLex (T.side.index, toLex (T.coordinate, T.start))

instance : DecidableRel Segment.MergesBefore := fun _ _ ↦ by
  unfold Segment.MergesBefore
  infer_instance

/-- `merge_collinear`. -/
def mergeCollinear (segments : List Segment) : List Segment :=
  ((segments.insertionSort Segment.MergesBefore).foldl mergeStep []).reverse

/-- The order of the segments in `ExposedEdges`. -/
def Segment.ListedBefore (S T : Segment) : Prop :=
  toLex (S.side.index, toLex (S.start, toLex (S.coordinate, S.stop))) ≤
    toLex (T.side.index, toLex (T.start, toLex (T.coordinate, T.stop)))

instance : DecidableRel Segment.ListedBefore := fun _ _ ↦ by
  unfold Segment.ListedBefore
  infer_instance

/-- `ExposedEdges::from_displays`. -/
def exposedEdges (displays : List Display) : List Segment :=
  let unique := displays.dedup
  let segments := unique.flatMap fun D ↦ Side.all.flatMap (displaySegments unique D)
  (mergeCollinear segments).insertionSort Segment.ListedBefore

/-- Whether a cursor touches a segment: `contains_with_tolerance`, with the default
`edge_tolerance` of 1. -/
def Segment.Touches (S : Segment) (p : Point) : Prop :=
  |p S.side.axis - S.coordinate| ≤ 1 ∧ S.start ≤ p S.side.axis.other ∧ p S.side.axis.other < S.stop

/-- The loop of `entry_position`: the segment that is `remaining` into the exposed length, and how
far into that segment. A distance past the end lands at the end of the last segment. -/
def locate : ℚ → List Segment → Option (Segment × ℚ)
  | _, [] => none
  | remaining, S :: rest =>
    if remaining ≤ S.length then some (S, remaining)
    else (locate (remaining - S.length) rest).or (some (S, S.length))

/-- `ENTRY_INSET`. -/
def inset : ℚ := 2

/-- The entry point on a segment, `offset` into it. -/
def entryPoint (S : Segment) (offset : ℚ) : Point := fun a ↦
  if a = S.side.axis then
    if S.side.far then S.coordinate - inset else S.coordinate + inset
  else if 2 * inset < S.length then
    max (S.start + inset) (min (S.start + offset) (S.stop - inset))
  else (S.start + S.stop) / 2

/-- `entry_position`: where a cursor lands that enters through `side`, at the fraction `t` of the
exposed length. `none` when the side has no exposed edge. -/
def entryPosition (displays : List Display) (side : Side) (t : ℚ) : Option Point :=
  let segments := (exposedEdges displays).filter fun S ↦ S.side = side
  let total := (segments.map Segment.length).sum
  (locate (max 0 (min t 1) * total) segments).map fun (S, offset) ↦ entryPoint S offset

/-! ### What the edge computation guarantees -/

/-- Whether the desktop ends at `coordinate` on `side`, at the position `pos` along the edge: some
display has its side there, and no other display continues past it. -/
def Exposed (displays : List Display) (side : Side) (coordinate pos : ℚ) : Prop :=
  ∃ D ∈ displays, D.edge side = coordinate ∧
    D.lo side.axis.other ≤ pos ∧ pos < D.hi side.axis.other ∧
    ∀ O ∈ displays, O ≠ D → D.BlockedBy O side →
      ¬ (O.lo side.axis.other ≤ pos ∧ pos < O.hi side.axis.other)

/-- A segment is not empty, and the desktop ends along all of it. -/
def Segment.Sound (displays : List Display) (S : Segment) : Prop :=
  S.start < S.stop ∧ ∀ pos, S.start ≤ pos → pos < S.stop →
    Exposed displays S.side S.coordinate pos

private theorem mem_exposedFrom {stop cursor : ℚ} {covered : List (ℚ × ℚ)} {i : ℚ × ℚ}
    (hsorted : covered.Pairwise fun c c' ↦ c.1 ≤ c'.1) (hstop : ∀ c ∈ covered, c.1 ≤ stop)
    (hi : i ∈ exposedFrom stop cursor covered) :
    cursor ≤ i.1 ∧ i.1 < i.2 ∧ i.2 ≤ stop ∧
      ∀ c ∈ covered, ∀ pos, i.1 ≤ pos → pos < i.2 → ¬ (c.1 ≤ pos ∧ pos < c.2) := by
  induction covered generalizing cursor with
  | nil =>
    simp only [exposedFrom] at hi
    split_ifs at hi with h
    · obtain rfl := List.mem_singleton.1 hi
      exact ⟨le_rfl, h, le_rfl, by simp⟩
    · simp at hi
  | cons c covered ih =>
    obtain ⟨a, b⟩ := c
    obtain ⟨hhead, htail⟩ := List.pairwise_cons.1 hsorted
    have hstop' : ∀ c ∈ covered, c.1 ≤ stop := fun c hc ↦ hstop c (List.mem_cons_of_mem _ hc)
    have ha : a ≤ stop := hstop (a, b) List.mem_cons_self
    simp only [exposedFrom] at hi
    split_ifs at hi with h₁ h₂ h₃ h₃
    · obtain ⟨h, h', h'', hfree⟩ := ih htail hstop' hi
      refine ⟨h, h', h'', List.forall_mem_cons.2 ⟨fun pos hp _ hc ↦ ?_, hfree⟩⟩
      linarith [hc.2]
    · simp only [List.append_nil, List.mem_singleton] at hi
      obtain rfl := hi
      refine ⟨le_rfl, h₂, ha,
        List.forall_mem_cons.2 ⟨fun pos _ hp hc ↦ ?_, fun c hc pos _ hp hc' ↦ ?_⟩⟩
      · exact absurd hp (not_lt.2 hc.1)
      · exact absurd hp (not_lt.2 ((hhead c hc).trans hc'.1))
    · rcases List.mem_append.1 hi with hi | hi
      · obtain rfl := List.mem_singleton.1 hi
        refine ⟨le_rfl, h₂, ha,
          List.forall_mem_cons.2 ⟨fun pos _ hp hc ↦ ?_, fun c hc pos _ hp hc' ↦ ?_⟩⟩
        · exact absurd hp (not_lt.2 hc.1)
        · exact absurd hp (not_lt.2 ((hhead c hc).trans hc'.1))
      · obtain ⟨h, h', h'', hfree⟩ := ih htail hstop' hi
        refine ⟨by linarith, h', h'', List.forall_mem_cons.2 ⟨fun pos hp _ hc ↦ ?_, hfree⟩⟩
        linarith [hc.2]
    · simp at hi
    · obtain ⟨h, h', h'', hfree⟩ := ih htail hstop' (by simpa using hi)
      refine ⟨by linarith, h', h'', List.forall_mem_cons.2 ⟨fun pos hp _ hc ↦ ?_, hfree⟩⟩
      linarith [hc.2]

private theorem mem_exposedIntervals {start stop : ℚ} {covered : List (ℚ × ℚ)} {i : ℚ × ℚ}
    (hi : i ∈ exposedIntervals start stop covered) :
    start ≤ i.1 ∧ i.1 < i.2 ∧ i.2 ≤ stop ∧
      ∀ c ∈ covered, ∀ pos, i.1 ≤ pos → pos < i.2 → ¬ (c.1 ≤ pos ∧ pos < c.2) := by
  obtain ⟨h, h', h'', hfree⟩ := mem_exposedFrom (List.pairwise_insertionSort _ _)
    (fun c hc ↦ by
      obtain ⟨hmem, hlt⟩ := List.mem_filter.1 ((List.mem_insertionSort _).1 hc)
      obtain ⟨c, -, rfl⟩ := List.mem_map.1 hmem
      exact (of_decide_eq_true hlt).le.trans (min_le_right _ _)) hi
  refine ⟨h, h', h'', fun c hc pos hp hp' hin ↦ ?_⟩
  have hbounds : max c.1 start ≤ pos ∧ pos < min c.2 stop :=
    ⟨max_le hin.1 (h.trans hp), lt_min hin.2 (hp'.trans_le h'')⟩
  refine hfree (max c.1 start, min c.2 stop) ?_ pos hp hp' hbounds
  refine (List.mem_insertionSort _).2 (List.mem_filter.2 ⟨List.mem_map.2 ⟨c, hc, rfl⟩, ?_⟩)
  exact decide_eq_true (hbounds.1.trans_lt hbounds.2)

private theorem sound_displaySegments {displays : List Display} {D : Display}
    (hD : D ∈ displays) {s : Side} {S : Segment} (hS : S ∈ displaySegments displays D s) :
    S.Sound displays := by
  obtain ⟨i, hi, rfl⟩ := List.mem_map.1 hS
  obtain ⟨h, h', h'', hfree⟩ := mem_exposedIntervals hi
  refine ⟨h', fun pos hp hp' ↦ ⟨D, hD, rfl, h.trans hp, hp'.trans_le h'', fun O hO hne hblock ↦ ?_⟩⟩
  exact hfree _ (List.mem_map.2 ⟨O, List.mem_filter.2 ⟨hO, by simp [hne, hblock]⟩, rfl⟩) pos hp hp'

private theorem sound_mergeStep {displays : List Display} {merged : List Segment} {S : Segment}
    (hmerged : ∀ T ∈ merged, T.Sound displays) (hS : S.Sound displays) :
    ∀ T ∈ mergeStep merged S, T.Sound displays := by
  cases merged with
  | nil => simpa [mergeStep] using hS
  | cons last merged =>
    obtain ⟨hlast, hrest⟩ := List.forall_mem_cons.1 hmerged
    simp only [mergeStep]
    split_ifs with h
    · refine List.forall_mem_cons.2
        ⟨⟨hlast.1.trans_le (le_max_left _ _), fun pos hp hp' ↦ ?_⟩, hrest⟩
      by_cases hin : pos < last.stop
      · exact hlast.2 pos hp hin
      · simp only [h.1, h.2.1]
        refine hS.2 pos (h.2.2.trans (not_lt.1 hin)) ?_
        exact (lt_max_iff.1 hp').resolve_left hin
    · exact List.forall_mem_cons.2 ⟨hS, hmerged⟩

private theorem sound_mergeCollinear {displays : List Display} {segments : List Segment}
    (h : ∀ S ∈ segments, S.Sound displays) :
    ∀ S ∈ mergeCollinear segments, S.Sound displays := by
  suffices ∀ (segments merged : List Segment), (∀ S ∈ segments, S.Sound displays) →
      (∀ S ∈ merged, S.Sound displays) → ∀ S ∈ segments.foldl mergeStep merged, S.Sound displays by
    intro S hS
    exact this _ [] (fun S hS ↦ h S ((List.mem_insertionSort _).1 hS)) (by simp) S
      (List.mem_reverse.1 hS)
  intro segments
  induction segments with
  | nil => exact fun _ _ h ↦ h
  | cons S segments ih =>
    intro merged hsegments hmerged
    obtain ⟨hS, hrest⟩ := List.forall_mem_cons.1 hsegments
    exact ih _ hrest (sound_mergeStep hmerged hS)

/-- The desktop ends along all of every computed segment. -/
theorem sound_exposedEdges {displays : List Display} {S : Segment}
    (hS : S ∈ exposedEdges displays) : S.Sound displays := by
  have hsound : S.Sound displays.dedup := by
    refine sound_mergeCollinear (fun T hT ↦ ?_) S ((List.mem_insertionSort _).1 hS)
    obtain ⟨D, hD, hT⟩ := List.mem_flatMap.1 hT
    obtain ⟨s, -, hT⟩ := List.mem_flatMap.1 hT
    exact sound_displaySegments hD hT
  refine ⟨hsound.1, fun pos hp hp' ↦ ?_⟩
  obtain ⟨D, hD, h⟩ := hsound.2 pos hp hp'
  simp only [List.mem_dedup] at hD h
  exact ⟨D, hD, h⟩

/-! ### Where the cursor lands -/

private theorem locate_mem {segments : List Segment} {remaining : ℚ} {r : Segment × ℚ}
    (h : locate remaining segments = some r) : r.1 ∈ segments := by
  induction segments generalizing remaining with
  | nil => simp [locate] at h
  | cons S rest ih =>
    simp only [locate] at h
    split_ifs at h
    · obtain rfl := Option.some.inj h
      exact List.mem_cons_self
    · rcases Option.or_eq_some_iff.1 h with h | ⟨-, h⟩
      · exact List.mem_cons_of_mem _ (ih h)
      · obtain rfl := Option.some.inj h
        exact List.mem_cons_self

private theorem entryPosition_eq {displays : List Display} {side : Side} {t : ℚ} {p : Point}
    (h : entryPosition displays side t = some p) :
    ∃ S ∈ exposedEdges displays, S.side = side ∧ ∃ offset, p = entryPoint S offset := by
  obtain ⟨⟨S, offset⟩, hloc, rfl⟩ := Option.map_eq_some_iff.1 h
  obtain ⟨hS, hside⟩ := List.mem_filter.1 (locate_mem hloc)
  exact ⟨S, hS, of_decide_eq_true hside, offset, rfl⟩

private theorem other_ne (a : Axis) : a.other ≠ a := by cases a <;> simp [Axis.other]

private theorem other_other (a : Axis) : a.other.other = a := by cases a <;> rfl

private theorem eq_or_eq_other (a b : Axis) : b = a ∨ b = a.other := by
  cases a <;> cases b <;> simp [Axis.other]

private theorem entryPoint_across (S : Segment) (offset : ℚ) :
    entryPoint S offset S.side.axis =
      if S.side.far then S.coordinate - 2 else S.coordinate + 2 := by
  simp [entryPoint, inset]

/-- The entry point stays clear of both ends of its segment. -/
private theorem entryPoint_along {S : Segment} (offset : ℚ) (hS : S.start < S.stop) :
    S.start ≤ entryPoint S offset S.side.axis.other ∧
      entryPoint S offset S.side.axis.other < S.stop ∧
      (2 < S.length → S.start + 1 < entryPoint S offset S.side.axis.other ∧
        entryPoint S offset S.side.axis.other + 1 < S.stop) := by
  have heq : entryPoint S offset S.side.axis.other =
      if 4 < S.stop - S.start then
        max (S.start + 2) (min (S.start + offset) (S.stop - 2))
      else (S.start + S.stop) / 2 := by
    norm_num [entryPoint, other_ne, inset, Segment.length]
  rw [heq, Segment.length]
  split_ifs with h
  · have h₁ := le_max_left (S.start + 2) (min (S.start + offset) (S.stop - 2))
    have h₂ : max (S.start + 2) (min (S.start + offset) (S.stop - 2)) ≤ S.stop - 2 :=
      max_le (by linarith) (min_le_right _ _)
    exact ⟨by linarith, by linarith, fun _ ↦ ⟨by linarith, by linarith⟩⟩
  · exact ⟨by linarith, by linarith, fun _ ↦ ⟨by linarith, by linarith⟩⟩

/-- The displays do not overlap, and none is smaller than the reach of an entry point: the inset
plus the edge tolerance. -/
structure Tiled (displays : List Display) : Prop where
  /-- Displays that differ share no point. A mirrored display is the same display. -/
  apart : ∀ D ∈ displays, ∀ E ∈ displays, D ≠ E → D.Apart E
  /-- Every display is more than 3 units wide and high. -/
  size : ∀ D ∈ displays, ∀ a, 3 < D.hi a - D.lo a

/-- The entry point lies on a display. -/
theorem entryPosition_on_display {displays : List Display} (h : Tiled displays) {side : Side}
    {t : ℚ} {p : Point} (hp : entryPosition displays side t = some p) :
    ∃ D ∈ displays, ∀ a, D.lo a ≤ p a ∧ p a < D.hi a := by
  obtain ⟨S, hS, rfl, offset, rfl⟩ := entryPosition_eq hp
  have hsound := sound_exposedEdges hS
  obtain ⟨hlo, hhi, -⟩ := entryPoint_along offset hsound.1
  obtain ⟨D, hD, hedge, hD₁, hD₂, -⟩ := hsound.2 _ hlo hhi
  refine ⟨D, hD, fun a ↦ ?_⟩
  rcases eq_or_eq_other S.side.axis a with rfl | rfl
  · have := h.size D hD S.side.axis
    rw [entryPoint_across]
    simp only [Display.edge] at hedge
    split_ifs at hedge ⊢ <;> constructor <;> linarith
  · exact ⟨hD₁, hD₂⟩

/-- Between a position and a later one there is a last stretch where no display ends. -/
private theorem exists_after_ends (displays : List Display) (a : Axis) {start stop : ℚ}
    (h : start < stop) :
    ∃ pos, start ≤ pos ∧ pos < stop ∧ ∀ D ∈ displays, D.hi a < stop → D.hi a ≤ pos := by
  induction displays with
  | nil => exact ⟨start, le_rfl, h, by simp⟩
  | cons D displays ih =>
    obtain ⟨pos, h₁, h₂, h₃⟩ := ih
    by_cases hD : D.hi a < stop
    · refine ⟨max pos (D.hi a), h₁.trans (le_max_left _ _), max_lt h₂ hD,
        List.forall_mem_cons.2 ⟨fun _ ↦ le_max_right _ _, fun E hE hlt ↦ ?_⟩⟩
      exact (h₃ E hE hlt).trans (le_max_left _ _)
    · exact ⟨pos, h₁, h₂, List.forall_mem_cons.2 ⟨fun hlt ↦ absurd hlt hD, h₃⟩⟩

/-- The entry point touches no exposed edge of any display. -/
theorem entryPosition_touches_no_edge {displays : List Display} (h : Tiled displays) {side : Side}
    (hlong : ∀ S ∈ exposedEdges displays, S.side = side → 2 < S.length) {t : ℚ} {p : Point}
    (hp : entryPosition displays side t = some p) :
    ∀ S ∈ exposedEdges displays, ¬ S.Touches p := by
  obtain ⟨T, hT, rfl, offset, rfl⟩ := entryPosition_eq hp
  rintro S hS ⟨hnear, hstart, hstop⟩
  have hTsound := sound_exposedEdges hT
  have hSsound := sound_exposedEdges hS
  obtain ⟨hlo, hhi, hclear⟩ := entryPoint_along offset hTsound.1
  obtain ⟨hlo', hhi'⟩ := hclear (hlong T hT rfl)
  have hacross := entryPoint_across T offset
  obtain ⟨D', hD', hedge', hD'₁, hD'₂, hfree⟩ := hSsound.2 _ hstart hstop
  rw [abs_le] at hnear
  rcases eq_or_eq_other T.side.axis S.side.axis with haxis | haxis
  · -- An edge across the same axis: its display would overlap the one the cursor is on.
    obtain ⟨D, hD, hedge, hD₁, hD₂, -⟩ := hTsound.2 _ hlo hhi
    have hsize := h.size D hD T.side.axis
    have hsize' := h.size D' hD' T.side.axis
    simp only [Display.edge] at hedge hedge'
    rw [haxis] at hedge' hD'₁ hD'₂ hnear
    rw [hacross] at hnear
    have hDD' : D = D' := by
      by_contra hne
      obtain ⟨a, ha⟩ := h.apart D hD D' hD' hne
      rcases eq_or_eq_other T.side.axis a with rfl | rfl
      · split_ifs at hedge hedge' hnear <;> rcases ha with ha | ha <;> linarith [hnear.1, hnear.2]
      · rcases ha with ha | ha <;> linarith
    subst hDD'
    split_ifs at hedge hedge' hnear <;> linarith [hnear.1, hnear.2]
  · -- An edge around the corner: the edge that the cursor came through runs past the corner, so a
    -- display lies beyond the other edge, which is then not exposed there.
    have hother : S.side.axis.other = T.side.axis := by rw [haxis, other_other]
    have covers {pos : ℚ} (h₁ : T.start ≤ pos) (h₂ : pos < T.stop) :
        ∃ G ∈ displays, G.lo T.side.axis.other ≤ pos ∧ pos < G.hi T.side.axis.other ∧
          G.lo T.side.axis ≤ entryPoint T offset T.side.axis ∧
          entryPoint T offset T.side.axis < G.hi T.side.axis := by
      obtain ⟨G, hG, hedge, hG₁, hG₂, -⟩ := hTsound.2 _ h₁ h₂
      have hsize := h.size G hG T.side.axis
      refine ⟨G, hG, hG₁, hG₂, ?_⟩
      rw [hacross]
      simp only [Display.edge] at hedge
      split_ifs at hedge ⊢ <;> constructor <;> linarith
    rw [haxis] at hnear
    rw [hother] at hfree
    simp only [Display.edge, haxis] at hedge'
    by_cases hfar : S.side.far
    · rw [ite_eq_left hfar] at hedge'
      obtain ⟨G, hG, hG₁, hG₂, hG₃⟩ := covers (pos := S.coordinate) (by linarith [hnear.1, hnear.2])
        (by linarith [hnear.1, hnear.2])
      refine hfree G hG ?_ ?_ hG₃
      · rintro rfl
        linarith
      · rw [Display.BlockedBy, ite_eq_left hfar, haxis, hedge']
        exact ⟨hG₁, hG₂⟩
    · rw [ite_eq_right hfar] at hedge'
      obtain ⟨pos, hpos₁, hpos₂, hends⟩ := exists_after_ends displays T.side.axis.other
        (start := T.start) (stop := S.coordinate) (by linarith [hnear.1, hnear.2])
      obtain ⟨G, hG, hG₁, hG₂, hG₃⟩ := covers hpos₁ (by linarith [hnear.1, hnear.2])
      refine hfree G hG ?_ ?_ hG₃
      · rintro rfl
        linarith
      · rw [Display.BlockedBy, ite_eq_right hfar, haxis, hedge']
        exact ⟨by linarith, not_lt.1 fun hlt ↦ absurd (hends G hG hlt) (not_le.2 hG₂)⟩

/-- A display at `(x, y)` with the given size. -/
def rect (x y width height : ℚ) : Display where
  lo
    | .x => x
    | .y => y
  hi
    | .x => x + width
    | .y => y + height

/-- Two displays side by side, the left one 2 units lower. The top 2 units of the right display's
left edge are exposed. -/
def misaligned : List Display := [rect 0 0 1920 1080, rect (-1920) 2 1920 1080]

/-- The exposed edges of `misaligned`. The first one is the sliver. -/
private theorem exposedEdges_misaligned :
    exposedEdges misaligned =
      [⟨.left, 0, 0, 2⟩, ⟨.left, -1920, 2, 1082⟩, ⟨.right, 1920, 0, 1080⟩, ⟨.right, 0, 1080, 1082⟩,
        ⟨.top, 2, -1920, 0⟩, ⟨.top, 0, 0, 1920⟩, ⟨.bottom, 1082, -1920, 0⟩,
        ⟨.bottom, 1080, 0, 1920⟩] := by
  have hne : rect 0 0 1920 1080 ≠ rect (-1920) 2 1920 1080 := by decide +kernel
  have hdedup : misaligned.dedup = [rect 0 0 1920 1080, rect (-1920) 2 1920 1080] := by
    decide +kernel
  have hlox (x y w h : ℚ) : (rect x y w h).lo .x = x := rfl
  have hloy (x y w h : ℚ) : (rect x y w h).lo .y = y := rfl
  have hhix (x y w h : ℚ) : (rect x y w h).hi .x = x + w := rfl
  have hhiy (x y w h : ℚ) : (rect x y w h).hi .y = y + h := rfl
  simp only [exposedEdges, hdedup]
  norm_num [hne, hne.symm, hlox, hloy, hhix, hhiy, displaySegments, Side.all, Side.left, Side.right,
    Side.top, Side.bottom, Display.BlockedBy, Display.edge, Axis.other, exposedIntervals,
    exposedFrom, mergeCollinear, mergeStep, List.insertionSort_cons, List.orderedInsert_cons,
    Segment.MergesBefore, Segment.ListedBefore, Prod.Lex.toLex_le_toLex, Side.index]

/-- A cursor that enters through the sliver lands 1 unit below the top edge, and touches it. -/
theorem sliver_touches_edge :
    ∃ p, entryPosition misaligned .left 0 = some p ∧
      ∃ S ∈ exposedEdges misaligned, S.Touches p := by
  rw [exposedEdges_misaligned]
  refine ⟨entryPoint ⟨.left, 0, 0, 2⟩ 0, ?_, ⟨.top, 0, 0, 1920⟩, by simp, ?_⟩
  · norm_num [entryPosition, exposedEdges_misaligned, Side.left, Side.right, Side.top, Side.bottom,
      locate, Segment.length]
  · norm_num [Segment.Touches, entryPoint, Side.left, Side.top, Axis.other, inset, Segment.length]

end OpenLogi.CursorEntry
