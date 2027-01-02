module

public import OpenLogi.Leaders.Model
public import Mathlib.Algebra.Order.Field.Basic
public import Mathlib.Tactic.FieldSimp
public import Mathlib.Tactic.Linarith
public import Mathlib.Tactic.LinearCombination
public import Mathlib.Tactic.Positivity
public import Mathlib.Tactic.Ring

/-!
# Callout leaders: dealing out the cards of one edge

For any number of controls anywhere on the model, `uncrossed_uncross` shows that no two leaders of
one edge cross once `uncross` has dealt out the cards, and `perm_uncross` that every control gets
one card.

`deal` gives the last card to a control whose leader has every other leader on one side of a
straight line. Two segments on opposite sides of a line do not cross (`not_cross_of_separated`), so
each case of the proof names its line: the position of the card, the position of the last control,
or the slanted run of the leader, extended.
-/

@[expose] public section

namespace OpenLogi.Leaders

/-! ### Card positions -/

private theorem pushGroup_pairwise {groups : List Group} (g : Group)
    (h : groups.Pairwise fun a b ↦ b.mean ≤ a.mean) :
    (pushGroup groups g).Pairwise fun a b ↦ b.mean ≤ a.mean := by
  induction groups generalizing g with
  | nil => simp [pushGroup]
  | cons last groups ih =>
    obtain ⟨hlast, hrest⟩ := List.pairwise_cons.1 h
    simp only [pushGroup]
    split_ifs with hle
    · refine List.pairwise_cons.2 ⟨List.forall_mem_cons.2 ⟨hle, fun b hb ↦ ?_⟩, h⟩
      exact (hlast b hb).trans hle
    · exact ih _ hrest

private theorem pushGroup_count (groups : List Group) (g : Group) :
    ((pushGroup groups g).map Group.count).sum = (groups.map Group.count).sum + g.count := by
  induction groups generalizing g with
  | nil => simp [pushGroup]
  | cons last groups ih =>
    simp only [pushGroup]
    split_ifs
    · simp only [List.map_cons, List.sum_cons]
      omega
    · rw [ih]
      simp only [List.map_cons, List.sum_cons]
      omega

private theorem foldl_pushGroup {gs groups : List Group} (h1 : ∀ g ∈ gs, g.count = 1)
    (h : groups.Pairwise fun a b ↦ b.mean ≤ a.mean) :
    (gs.foldl pushGroup groups).Pairwise (fun a b ↦ b.mean ≤ a.mean) ∧
      ((gs.foldl pushGroup groups).map Group.count).sum =
        (groups.map Group.count).sum + gs.length := by
  induction gs generalizing groups with
  | nil => exact ⟨h, by simp⟩
  | cons g gs ih =>
    obtain ⟨hg, hgs⟩ := List.forall_mem_cons.1 h1
    obtain ⟨h₁, h₂⟩ := ih hgs (pushGroup_pairwise g h)
    refine ⟨h₁, ?_⟩
    rw [List.foldl_cons, h₂, pushGroup_count, hg, List.length_cons]
    omega

/-- The groups flatten to one start per card, and the starts do not fall. -/
private theorem starts_spec (groups : List Group) (first last : ℚ)
    (h : groups.Pairwise fun a b ↦ b.mean ≤ a.mean) :
    let starts := groups.reverse.flatMap fun g ↦
      List.replicate g.count (max first (min g.mean last))
    starts.Pairwise (· ≤ ·) ∧ starts.length = (groups.map Group.count).sum := by
  constructor
  · rw [List.pairwise_flatMap]
    refine ⟨fun g _ ↦ List.pairwise_replicate.2 (Or.inr le_rfl), ?_⟩
    rw [List.pairwise_reverse]
    refine h.imp fun hab x hx y hy ↦ ?_
    rw [List.eq_of_mem_replicate hx, List.eq_of_mem_replicate hy]
    exact max_le_max le_rfl (min_le_min hab le_rfl)
  · simp [List.length_flatMap, List.map_reverse, List.sum_reverse]

private theorem spreadAt_groups (ideal offsets : List ℚ) :
    let groups := (List.zipWith (fun target offset ↦ (⟨target - offset, 1⟩ : Group)) ideal
      offsets).foldl pushGroup []
    groups.Pairwise (fun a b ↦ b.mean ≤ a.mean) ∧
      (groups.map Group.count).sum = min ideal.length offsets.length := by
  have := foldl_pushGroup (groups := []) (gs := List.zipWith
    (fun target offset ↦ (⟨target - offset, 1⟩ : Group)) ideal offsets)
    (fun g hg ↦ by
      obtain ⟨i, _, rfl⟩ := List.mem_iff_getElem.1 hg
      simp) List.Pairwise.nil
  simpa using this

theorem length_spreadAt (ideal offsets : List ℚ) (lo hi : ℚ) :
    (spreadAt ideal offsets lo hi).length = min ideal.length offsets.length := by
  have h := spreadAt_groups ideal offsets
  simp only [spreadAt, List.length_zipWith, (starts_spec _ _ _ h.1).2, h.2]
  omega

/-- Neighbouring cards keep at least the distance between their offsets. -/
theorem spreadAt_gap (ideal offsets : List ℚ) (lo hi : ℚ) {i j : ℕ} (hij : i < j)
    (hj : j < (spreadAt ideal offsets lo hi).length) :
    offsets[j]'(by rw [length_spreadAt] at hj; omega) -
        offsets[i]'(by rw [length_spreadAt] at hj; omega) ≤
      (spreadAt ideal offsets lo hi)[j] - (spreadAt ideal offsets lo hi)[i] := by
  have h := spreadAt_groups ideal offsets
  have hstarts := fun first last ↦ List.pairwise_iff_getElem.1 (starts_spec _ first last h.1).1
  simp only [spreadAt, List.length_zipWith, lt_min_iff] at hj
  simp only [spreadAt, List.getElem_zipWith]
  linarith [hstarts _ _ i j (hij.trans hj.1) hj.1 hij]

theorem pairwise_spreadAt (ideal : List ℚ) {offsets : List ℚ} (lo hi : ℚ)
    (h : offsets.Pairwise (· < ·)) : (spreadAt ideal offsets lo hi).Pairwise (· < ·) := by
  rw [List.pairwise_iff_getElem] at h ⊢
  intro i j hi' hj' hij
  have := spreadAt_gap ideal offsets lo hi hij hj'
  rw [length_spreadAt] at hi' hj'
  linarith [h i j (by omega) (by omega) hij]

/-- Cards that fit between `lo` and `hi` stay there. -/
theorem spreadAt_mem (ideal : List ℚ) {offsets : List ℚ} {lo hi : ℚ}
    (h : ∀ o ∈ offsets, 0 ≤ o ∧ o ≤ offsets.getLastD 0) (hfit : lo + offsets.getLastD 0 ≤ hi)
    {c : ℚ} (hc : c ∈ spreadAt ideal offsets lo hi) : lo ≤ c ∧ c ≤ hi := by
  have hlast : lo ≤ hi - offsets.getLastD 0 := by linarith
  simp only [spreadAt, ite_eq_left hlast] at hc
  obtain ⟨start, hstart, offset, hoffset, rfl⟩ :
      ∃ start ∈ _, ∃ offset ∈ offsets, start + offset = c := by
    obtain ⟨i, hi', rfl⟩ := List.mem_iff_getElem.1 hc
    exact ⟨_, List.getElem_mem _, _, List.getElem_mem _, List.getElem_zipWith.symm⟩
  obtain ⟨g, -, hg⟩ := List.mem_flatMap.1 hstart
  obtain rfl := List.eq_of_mem_replicate hg
  obtain ⟨h₀, h₁⟩ := h offset hoffset
  constructor
  · linarith [le_max_left lo (min g.mean (hi - offsets.getLastD 0))]
  · linarith [max_le hlast (min_le_right g.mean (hi - offsets.getLastD 0))]

/-- Every card of a side sits past the one before it. -/
theorem pairwise_spread (ideal : List ℚ) {spacing : ℚ} (lo hi : ℚ) (h : 0 < spacing) :
    (spread ideal spacing lo hi).Pairwise (· < ·) := by
  refine pairwise_spreadAt _ _ _ (List.pairwise_map.2 (List.pairwise_lt_range.imp fun hij ↦ ?_))
  exact mul_lt_mul_of_pos_left (by exact_mod_cast hij) h

theorem length_spread (ideal : List ℚ) (spacing lo hi : ℚ) :
    (spread ideal spacing lo hi).length = ideal.length := by
  simp [spread, length_spreadAt]

/-- Cards of a side that fit between `lo` and `hi` stay there. -/
theorem spread_mem (ideal : List ℚ) {spacing lo hi : ℚ} (h : 0 ≤ spacing)
    (hfit : lo + ((ideal.length - 1 : ℕ) : ℚ) * spacing ≤ hi) {c : ℚ}
    (hc : c ∈ spread ideal spacing lo hi) : lo ≤ c ∧ c ≤ hi := by
  have hlast : ((List.range ideal.length).map fun i : ℕ ↦ spacing * i).getLastD 0 =
      ((ideal.length - 1 : ℕ) : ℚ) * spacing := by
    cases ideal with
    | nil => simp
    | cons a ideal => simp [List.range_succ, mul_comm]
  refine spreadAt_mem _ (fun o ho ↦ ?_) (by rwa [hlast]) hc
  obtain ⟨i, hi', rfl⟩ := List.mem_map.1 ho
  rw [hlast, mul_comm]
  refine ⟨by positivity, mul_le_mul_of_nonneg_right ?_ h⟩
  exact_mod_cast Nat.le_sub_one_of_lt (List.mem_range.1 hi')

/-! ### Segments on opposite sides of a line -/

/-- Two segments do not cross when a line has one on each side, even if they touch it. -/
theorem not_cross_of_separated {a b c d : Point} (α β γ : ℚ) (hne : α ≠ 0 ∨ β ≠ 0)
    (ha : α * a.1 + β * a.2 ≤ γ) (hb : α * b.1 + β * b.2 ≤ γ)
    (hc : γ ≤ α * c.1 + β * c.2) (hd : γ ≤ α * d.1 + β * d.2) : ¬ SegmentsCross a b c d := by
  rintro ⟨h₁, h₂⟩
  have hsum : (α * c.1 + β * c.2 - γ) * orient a b d + (γ - (α * a.1 + β * a.2)) * -orient c d b +
      (γ - (α * b.1 + β * b.2)) * orient c d a = (α * d.1 + β * d.2 - γ) * orient a b c := by
    simp only [orient]
    ring
  -- With the endpoints on the line itself, everything is on one line.
  have hflat (h : α * a.1 + β * a.2 = γ) (h' : α * b.1 + β * b.2 = γ)
      (h'' : α * c.1 + β * c.2 = γ) : orient a b c = 0 := by
    rcases hne with hα | hβ
    · refine (mul_eq_zero.1 ?_).resolve_left hα
      simp only [orient]
      linear_combination (c.2 - a.2) * (h' - h) - (b.2 - a.2) * (h'' - h)
    · refine (mul_eq_zero.1 ?_).resolve_left hβ
      simp only [orient]
      linear_combination (b.1 - a.1) * (h'' - h) - (c.1 - a.1) * (h' - h)
  have hdiff : orient a b d - orient a b c = orient c d a - orient c d b := by
    simp only [orient]
    ring
  rcases mul_neg_iff.1 h₁ with ⟨hC, hD⟩ | ⟨hC, hD⟩ <;>
    rcases mul_neg_iff.1 h₂ with ⟨hA, hB⟩ | ⟨hA, hB⟩
  · linarith
  · have t₁ := mul_nonneg (sub_nonneg.2 hc) (neg_nonneg.2 hD.le)
    have t₂ := mul_nonneg (sub_nonneg.2 ha) hB.le
    have t₃ := mul_nonneg (sub_nonneg.2 hb) (neg_nonneg.2 hA.le)
    have t₄ := mul_nonneg (sub_nonneg.2 hd) hC.le
    have e₁ : (α * c.1 + β * c.2 - γ) * -orient a b d = 0 := by linarith
    have e₂ : (γ - (α * a.1 + β * a.2)) * orient c d b = 0 := by linarith
    have e₃ : (γ - (α * b.1 + β * b.2)) * -orient c d a = 0 := by linarith
    have := hflat (by linarith [(mul_eq_zero.1 e₂).resolve_right hB.ne'])
      (by linarith [(mul_eq_zero.1 e₃).resolve_right (neg_pos.2 hA).ne'])
      (by linarith [(mul_eq_zero.1 e₁).resolve_right (neg_pos.2 hD).ne'])
    linarith
  · have t₁ := mul_nonneg (sub_nonneg.2 hc) hD.le
    have t₂ := mul_nonneg (sub_nonneg.2 ha) (neg_nonneg.2 hB.le)
    have t₃ := mul_nonneg (sub_nonneg.2 hb) hA.le
    have t₄ := mul_nonneg (sub_nonneg.2 hd) (neg_nonneg.2 hC.le)
    have e₁ : (α * c.1 + β * c.2 - γ) * orient a b d = 0 := by linarith
    have e₂ : (γ - (α * a.1 + β * a.2)) * -orient c d b = 0 := by linarith
    have e₃ : (γ - (α * b.1 + β * b.2)) * orient c d a = 0 := by linarith
    have := hflat (by linarith [(mul_eq_zero.1 e₂).resolve_right (neg_pos.2 hB).ne'])
      (by linarith [(mul_eq_zero.1 e₃).resolve_right hA.ne'])
      (by linarith [(mul_eq_zero.1 e₁).resolve_right hD.ne'])
    linarith
  · linarith

theorem SegmentsCross.symm {a b c d : Point} (h : SegmentsCross a b c d) :
    SegmentsCross c d a b :=
  ⟨h.2, h.1⟩

/-! ### The shape of a leader -/

/-- What the proofs use of the slanted run from `spot` to a card at height `card`. -/
private structure RunFacts (card : ℚ) (spot : Point) : Prop where
  stub_le : -stub ≤ turn card spot
  slope_nonneg : 0 ≤ slope card spot
  slope_le_one : slope card spot ≤ 1
  spot_eq : spot.1 = turn card spot + slope card spot * |card - spot.2|
  steep : turn card spot = -stub ∨ slope card spot = 1

private theorem runFacts (card : ℚ) {spot : Point} (h : -stub ≤ spot.1) : RunFacts card spot := by
  have hturn : turn card spot = max (spot.1 - |card - spot.2|) (-stub) := by
    rw [turn, min_eq_left h]
  by_cases hlevel : card = spot.2
  · have hslope : slope card spot = 1 := ite_eq_left hlevel
    have : turn card spot = spot.1 := by
      rw [hturn, hlevel]
      simp [h]
    refine ⟨by linarith, by linarith, by linarith, ?_, Or.inr hslope⟩
    rw [this, hslope, hlevel]
    simp
  · have hrise : 0 < |card - spot.2| := abs_pos.2 (sub_ne_zero.2 hlevel)
    have hslope : slope card spot = (spot.1 - turn card spot) / |card - spot.2| :=
      ite_eq_right hlevel
    have hle : turn card spot ≤ spot.1 := by
      rw [hturn]
      exact max_le (by linarith) h
    refine ⟨hturn ▸ le_max_right _ _, ?_, ?_, ?_, ?_⟩
    · rw [hslope]
      exact div_nonneg (by linarith) hrise.le
    · rw [hslope, div_le_one hrise, hturn]
      linarith [le_max_left (spot.1 - |card - spot.2|) (-stub)]
    · rw [hslope]
      field_simp
      ring
    · rcases max_choice (spot.1 - |card - spot.2|) (-stub) with hmax | hmax
      · right
        rw [hslope, hturn, hmax, sub_sub_cancel, div_self hrise.ne']
      · exact Or.inl (hturn.trans hmax)

/-- A leader is the slanted run, unless the card is level with the control, and the straight end. -/
private theorem mem_route {inset card : ℚ} {spot : Point} {i : Point × Point}
    (hspot : -stub ≤ spot.1) :
    i ∈ (route inset card spot).zip (route inset card spot).tail ↔
      card ≠ spot.2 ∧ i = (spot, (turn card spot, card)) ∨
        i = ((turn card spot, card), (-inset, card)) := by
  simp only [route]
  split_ifs with h
  · have hturn : turn card spot = spot.1 := by simp [turn, h, hspot]
    have : (turn card spot, card) = spot := by rw [hturn, h]
    rw [this]
    simp [h]
  · simp [h]

/-- Two leaders do not cross when none of their parts do. -/
private theorem not_routesCross {inset L L' : ℚ} {p q : Point} (hp : -stub ≤ p.1)
    (hq : -stub ≤ q.1)
    (h₁ : ¬ SegmentsCross p (turn L p, L) q (turn L' q, L'))
    (h₂ : ¬ SegmentsCross p (turn L p, L) (turn L' q, L') (-inset, L'))
    (h₃ : ¬ SegmentsCross (turn L p, L) (-inset, L) q (turn L' q, L'))
    (h₄ : ¬ SegmentsCross (turn L p, L) (-inset, L) (turn L' q, L') (-inset, L')) :
    ¬ RoutesCross (route inset L p) (route inset L' q) := by
  rintro ⟨i, hi, j, hj, h⟩
  rcases (mem_route hp).1 hi with ⟨-, rfl⟩ | rfl <;>
    rcases (mem_route hq).1 hj with ⟨-, rfl⟩ | rfl
  exacts [h₁ h, h₂ h, h₃ h, h₄ h]

/-- A height with one leader below it and the other above it. -/
private theorem not_routesCross_of_height {inset L L' : ℚ} {p q : Point} (hp : -stub ≤ p.1)
    (hq : -stub ≤ q.1) (y : ℚ) (hyp : y ≤ p.2) (hyL : y ≤ L) (hqy : q.2 ≤ y) (hLy : L' ≤ y) :
    ¬ RoutesCross (route inset L p) (route inset L' q) := by
  refine not_routesCross hp hq ?_ ?_ ?_ ?_ <;>
    exact fun h ↦ not_cross_of_separated 0 1 y (Or.inr one_ne_zero) (by simpa) (by simpa)
      (by simpa) (by simpa) h.symm

/-- Every control is below the lowest card: the leader that passes nearest the cards is clear of the
others. -/
private theorem not_routesCross_below {inset L L' : ℚ} {p q : Point} (hinset : stub ≤ inset)
    (hp : -stub ≤ p.1) (hq : -stub ≤ q.1) (hL : L' < L) (hpL : L < p.2) (hqL : L < q.2)
    (hrun : run L p ≤ run L q) : ¬ RoutesCross (route inset L p) (route inset L' q) := by
  have hP := runFacts L hp
  have hQ := runFacts L hq
  have hQ' := runFacts L' hq
  have hpeq := hP.spot_eq
  have hqeq := hQ.spot_eq
  rw [abs_sub_comm, abs_of_pos (sub_pos.2 hpL)] at hpeq
  rw [abs_sub_comm, abs_of_pos (sub_pos.2 hqL)] at hqeq
  -- `q` lies inward of the line along the run of `p`.
  have hqline : turn L p + slope L p * (q.2 - L) ≤ q.1 := by
    rw [hqeq]
    rcases Prod.Lex.toLex_le_toLex.1 hrun with h | ⟨h, h'⟩
    · have : slope L q = 1 := hQ.steep.resolve_left (by simp only at h; linarith [hP.stub_le])
      simp only at h
      rw [this]
      nlinarith [hP.slope_le_one]
    · simp only at h h'
      rw [h]
      nlinarith
  -- So does the point where the leader of `q` turns.
  have hturn : turn L p - slope L p * (L - L') ≤ turn L' q := by
    rcases hP.steep with h | h
    · nlinarith [hP.slope_nonneg, hQ'.stub_le]
    · have : q.1 - |L' - q.2| ≤ turn L' q := le_max_left _ _
      rw [abs_sub_comm, abs_of_pos (by linarith)] at this
      rw [h] at hqline ⊢
      linarith
  have hanchor : -inset ≤ turn L p := by linarith [hP.stub_le]
  refine not_routesCross hp hq ?_ ?_ ?_ ?_
  · refine not_cross_of_separated 1 (-slope L p) (turn L p - slope L p * L)
      (Or.inl one_ne_zero) ?_ ?_ ?_ ?_ <;> linarith
  · exact fun h ↦ not_cross_of_separated 0 1 L (Or.inr one_ne_zero) (by linarith)
      (by linarith) (by linarith) (by linarith) h.symm
  · refine not_cross_of_separated 1 (-slope L p) (turn L p - slope L p * L)
      (Or.inl one_ne_zero) ?_ ?_ ?_ ?_ <;> linarith
  · exact fun h ↦ not_cross_of_separated 0 1 L (Or.inr one_ne_zero) (by linarith)
      (by linarith) (by linarith) (by linarith) h.symm

/-- No control is below the lowest card: the leader that lies furthest inward is clear of the
others. -/
private theorem not_routesCross_above {inset L L' : ℚ} {p q : Point} (hinset : stub ≤ inset)
    (hp : -stub ≤ p.1) (hq : -stub ≤ q.1) (hL : L' < L) (hpL : p.2 ≤ L) (hqL : q.2 ≤ L)
    (hrun : run L q ≤ run L p) : ¬ RoutesCross (route inset L p) (route inset L' q) := by
  have hP := runFacts L hp
  have hQ := runFacts L hq
  have hQ' := runFacts L' hq
  have hpeq := hP.spot_eq
  have hqeq := hQ.spot_eq
  rw [abs_of_nonneg (sub_nonneg.2 hpL)] at hpeq
  rw [abs_of_nonneg (sub_nonneg.2 hqL)] at hqeq
  -- `q` lies outward of the line along the run of `p`.
  have hqline : q.1 ≤ turn L p + slope L p * (L - q.2) := by
    rw [hqeq]
    rcases Prod.Lex.toLex_le_toLex.1 hrun with h | ⟨h, h'⟩
    · have : slope L p = 1 := hP.steep.resolve_left (by simp only at h; linarith [hQ.stub_le])
      simp only at h
      rw [this]
      nlinarith [hQ.slope_le_one]
    · simp only at h h'
      rw [h]
      nlinarith
  -- So does the point where the leader of `q` turns.
  have hturn : turn L' q ≤ turn L p + slope L p * (L - L') := by
    have h₀ := hP.slope_nonneg
    have h₁ := hP.slope_le_one
    refine max_le ?_ ((min_le_left _ _).trans ?_)
    · rcases le_total q.2 L' with h | h
      · rw [abs_of_nonneg (sub_nonneg.2 h)]
        nlinarith
      · rw [abs_sub_comm, abs_of_nonneg (sub_nonneg.2 h)]
        nlinarith
    · nlinarith [hP.stub_le]
  have hanchor : -inset ≤ turn L' q := by linarith [hQ'.stub_le]
  refine not_routesCross hp hq ?_ ?_ ?_ ?_
  · refine fun h ↦ not_cross_of_separated 1 (slope L p) (turn L p + slope L p * L)
      (Or.inl one_ne_zero) ?_ ?_ ?_ ?_ h.symm <;> linarith
  · refine fun h ↦ not_cross_of_separated 1 (slope L p) (turn L p + slope L p * L)
      (Or.inl one_ne_zero) ?_ ?_ ?_ ?_ h.symm <;> linarith
  · exact fun h ↦ not_cross_of_separated 0 1 L (Or.inr one_ne_zero) (by linarith)
      (by linarith) (by linarith) (by linarith) h.symm
  · exact fun h ↦ not_cross_of_separated 0 1 L (Or.inr one_ne_zero) (by linarith)
      (by linarith) (by linarith) (by linarith) h.symm

/-! ### Dealing out the cards -/

private theorem pick_mem {card : ℚ} {cards : List ℚ} {spots : List Point} {p : Point}
    (h : pick card cards spots = some p) : p ∈ spots := by
  simp only [pick, Option.or_eq_some_iff, Option.filter_eq_some_iff] at h
  rcases h with h | ⟨-, ⟨h, -⟩ | ⟨-, h⟩⟩
  · exact List.mem_of_mem_filter (List.argmin_mem h)
  · exact List.mem_reverse.1 (List.argmax_mem h)
  · exact List.mem_reverse.1 (List.argmax_mem h)

private theorem pick_isSome {card : ℚ} {cards : List ℚ} {spots : List Point} (h : spots ≠ []) :
    ∃ p, pick card cards spots = some p := by
  rw [← Option.isSome_iff_exists, pick, Option.isSome_or, Option.isSome_or]
  have : (spots.reverse.argmax (run card)).isSome := by
    rw [Option.isSome_iff_ne_none, ne_eq, List.argmax_eq_none, List.reverse_eq_nil_iff]
    exact h
  simp [this]

/-- The leader to the lowest card crosses no leader to a card above it. -/
private theorem not_routesCross_pick {inset card : ℚ} {cards : List ℚ} {spots : List Point}
    {p q : Point} {card' : ℚ} (hinset : stub ≤ inset) (hspots : ∀ s ∈ spots, -stub ≤ s.1)
    (hcards : (card :: cards).Pairwise (· > ·)) (h : pick card cards spots = some p)
    (hq : q ∈ spots) (hcard' : card' ∈ cards) :
    ¬ RoutesCross (route inset card p) (route inset card' q) := by
  obtain ⟨hlt, hrest⟩ := List.pairwise_cons.1 hcards
  have hL : card' < card := hlt card' hcard'
  have hp := hspots p (pick_mem h)
  have hqx := hspots q hq
  simp only [pick, Option.or_eq_some_iff, Option.filter_eq_some_iff] at h
  rcases h with h | ⟨hnone, h⟩
  · have hpL : card < p.2 := of_decide_eq_true (List.mem_filter.1 (List.argmin_mem h)).2
    rcases le_or_gt q.2 card with hqL | hqL
    · exact not_routesCross_of_height hp hqx card hpL.le le_rfl hqL hL.le
    · exact not_routesCross_below hinset hp hqx hL hpL hqL
        (List.le_of_mem_argmin (List.mem_filter.2 ⟨hq, decide_eq_true hqL⟩) h)
  · have habove (s : Point) (hs : s ∈ spots) : s.2 ≤ card := by
      rw [List.argmin_eq_none, List.filter_eq_nil_iff] at hnone
      simpa using hnone s hs
    rcases h with ⟨h, hnext⟩ | ⟨-, h⟩
    · have hpL := habove p (List.mem_reverse.1 (List.argmax_mem h))
      have hnext' : card' ≤ p.2 := by
        cases cards with
        | nil => simp at hcard'
        | cons next cards =>
          have hle : next ≤ p.2 := by simpa using hnext
          rcases List.mem_cons.1 hcard' with rfl | hmem
          · exact hle
          · exact ((List.pairwise_cons.1 hrest).1 card' hmem).le.trans hle
      exact not_routesCross_of_height hp hqx p.2 le_rfl hpL
        (List.le_of_mem_argmax (List.mem_reverse.2 hq) h) hnext'
    · have hpL := habove p (List.mem_reverse.1 (List.argmax_mem h))
      exact not_routesCross_above hinset hp hqx hL hpL (habove q hq)
        (List.le_of_mem_argmax (List.mem_reverse.2 hq) h)

private theorem mem_deal {cards : List ℚ} {spots : List Point} {a : Point × ℚ}
    (h : a ∈ deal cards spots) : a.1 ∈ spots ∧ a.2 ∈ cards := by
  induction cards generalizing spots with
  | nil => simp [deal] at h
  | cons card cards ih =>
    simp only [deal] at h
    split at h
    · simp at h
    · rename_i p hpick
      rcases List.mem_cons.1 h with rfl | h
      · exact ⟨pick_mem hpick, List.mem_cons_self⟩
      · obtain ⟨h₁, h₂⟩ := ih h
        exact ⟨List.mem_of_mem_erase h₁, List.mem_cons_of_mem _ h₂⟩

/-- The dealt leaders do not cross, for cards that rise strictly. -/
theorem uncrossed_deal {inset : ℚ} (hinset : stub ≤ inset) {cards : List ℚ} {spots : List Point}
    (hspots : ∀ s ∈ spots, -stub ≤ s.1) (hcards : cards.Pairwise (· > ·)) :
    Uncrossed inset (deal cards spots) := by
  induction cards generalizing spots with
  | nil => simp [deal, Uncrossed]
  | cons card cards ih =>
    simp only [deal]
    split
    · exact List.Pairwise.nil
    · rename_i p hpick
      refine List.pairwise_cons.2 ⟨fun b hb ↦ ?_, ?_⟩
      · obtain ⟨h₁, h₂⟩ := mem_deal hb
        exact not_routesCross_pick hinset hspots hcards hpick (List.mem_of_mem_erase h₁) h₂
      · exact ih (fun s hs ↦ hspots s (List.mem_of_mem_erase hs)) (List.pairwise_cons.1 hcards).2

/-- Every control gets one card. -/
theorem perm_deal {cards : List ℚ} {spots : List Point} (h : cards.length = spots.length) :
    ((deal cards spots).map Prod.fst).Perm spots ∧ (deal cards spots).map Prod.snd = cards := by
  induction cards generalizing spots with
  | nil =>
    obtain rfl := List.length_eq_zero_iff.1 h.symm
    simp [deal]
  | cons card cards ih =>
    obtain ⟨p, hpick⟩ := pick_isSome (card := card) (cards := cards) (spots := spots)
      (by rintro rfl; simp at h)
    have hp := pick_mem hpick
    have hlen : cards.length = (spots.erase p).length := by
      rw [List.length_erase_of_mem hp, ← h]
      rfl
    obtain ⟨h₁, h₂⟩ := ih hlen
    simp only [deal, hpick, List.map_cons, h₂, and_true]
    exact (h₁.cons p).trans (List.perm_cons_erase hp).symm

/-! ### A whole side -/

/-- A run that crosses the straight end of another leader does so over the model or less than `stub`
outside. -/
private theorem segmentsCross_stub {inset t L T L' : ℚ} {p : Point} (hinset : stub ≤ inset)
    (hp : 0 ≤ p.1) (ht : -stub ≤ t) (h : SegmentsCross p (t, L) (T, L') (-inset, L')) :
    SegmentsCross p (t, L) (T, L') (-stub, L') := by
  have hstub : (0 : ℚ) < stub := by norm_num [stub]
  obtain ⟨h₁, h₂⟩ := h
  simp only [orient] at h₁ h₂
  -- The straight end lies strictly between the heights where the run starts and ends.
  have hbetween : (p.2 - L') * (L - L') < 0 := by
    by_contra hsep
    nlinarith [mul_nonneg (sq_nonneg (-inset - T)) (not_lt.1 hsep)]
  have hk : L - p.2 ≠ 0 := fun h ↦ by
    rw [show p.2 = L by linarith] at hbetween
    nlinarith [mul_self_nonneg (L - L')]
  -- The run passes the height `L'` at `x`.
  obtain ⟨x, hx⟩ : ∃ x, (L - p.2) * x = (L - p.2) * p.1 + (t - p.1) * (L' - p.2) :=
    ⟨p.1 + (t - p.1) * (L' - p.2) / (L - p.2), by field_simp⟩
  have hk2 : 0 < (L - p.2) ^ 2 := by positivity
  have hxstub : 0 < x + stub := by
    have : (L - p.2) ^ 2 * (x + stub) =
        (L - p.2) * (L - L') * (p.1 + stub) + (L - p.2) * (L' - p.2) * (t + stub) := by
      linear_combination (L - p.2) * hx
    have h₃ : 0 < (L - p.2) * (L - L') := by nlinarith [sq_nonneg (L - L')]
    have h₄ : 0 ≤ (L - p.2) * (L' - p.2) := by nlinarith [sq_nonneg (L' - p.2)]
    have h₅ := mul_pos h₃ (by linarith : 0 < p.1 + stub)
    have h₆ := mul_nonneg h₄ (by linarith : 0 ≤ t + stub)
    exact pos_of_mul_pos_right (by linarith : 0 < (L - p.2) ^ 2 * (x + stub)) hk2.le
  have hside (y : ℚ) : (t - p.1) * (L' - p.2) - (L - p.2) * (y - p.1) = (L - p.2) * (x - y) := by
    linear_combination -hx
  rw [hside, hside] at h₁
  have hT : x < T := by
    by_contra hle
    have : 0 ≤ (L - p.2) ^ 2 * ((x - T) * (x - -inset)) :=
      mul_nonneg hk2.le (mul_nonneg (by linarith) (by linarith))
    linarith
  constructor
  · simp only [orient]
    rw [hside, hside]
    have : 0 < (L - p.2) ^ 2 * ((T - x) * (x + stub)) :=
      mul_pos hk2 (mul_pos (by linarith) hxstub)
    linarith
  · simp only [orient]
    have : 0 < (T + stub) ^ 2 * -((p.2 - L') * (L - L')) :=
      mul_pos (pow_pos (by linarith) 2) (by linarith)
    linarith

/-- Leaders that do not cross up to `stub` outside the silhouette do not cross further out: there,
every leader runs straight at the height of its own card. -/
theorem not_routesCross_of_stub {inset L L' : ℚ} {p q : Point} (hinset : stub ≤ inset)
    (hp : 0 ≤ p.1) (hq : 0 ≤ q.1) (h : ¬ RoutesCross (route stub L p) (route stub L' q)) :
    ¬ RoutesCross (route inset L p) (route inset L' q) := by
  have hstub : (0 : ℚ) < stub := by norm_num [stub]
  have hp' : -stub ≤ p.1 := by linarith
  have hq' : -stub ≤ q.1 := by linarith
  rintro ⟨i, hi, j, hj, hij⟩
  refine h ?_
  rcases (mem_route hp').1 hi with ⟨hL, rfl⟩ | rfl <;>
    rcases (mem_route hq').1 hj with ⟨hL', rfl⟩ | rfl
  · exact ⟨_, (mem_route hp').2 (Or.inl ⟨hL, rfl⟩), _, (mem_route hq').2 (Or.inl ⟨hL', rfl⟩), hij⟩
  · exact ⟨_, (mem_route hp').2 (Or.inl ⟨hL, rfl⟩), _, (mem_route hq').2 (Or.inr rfl),
      segmentsCross_stub hinset hp (runFacts L hp').stub_le hij⟩
  · exact ⟨_, (mem_route hp').2 (Or.inr rfl), _, (mem_route hq').2 (Or.inl ⟨hL', rfl⟩),
      (segmentsCross_stub hinset hq (runFacts L' hq').stub_le hij.symm).symm⟩
  · have := hij.1
    simp only [orient] at this
    nlinarith [mul_self_nonneg ((-inset - turn L p) * (L' - L))]

/-- No two leaders of an edge cross, wherever the controls are on the model and however many there
are, up to cards at any distance of at least `stub` from the edge. -/
theorem uncrossed_uncross {inset : ℚ} (hinset : stub ≤ inset) {placed : List (Point × ℚ)}
    (hspots : ∀ a ∈ placed, 0 ≤ a.1.1) (hcards : (placed.map Prod.snd).Pairwise (· < ·)) :
    Uncrossed inset (uncross placed) := by
  simp only [uncross]
  split_ifs with h
  · exact h.imp_of_mem fun ha hb hab ↦
      not_routesCross_of_stub hinset (hspots _ ha) (hspots _ hb) hab
  · refine uncrossed_deal hinset (fun s hs ↦ ?_) (List.pairwise_reverse.2 hcards)
    obtain ⟨a, ha, rfl⟩ := List.mem_map.1 hs
    have : (0 : ℚ) ≤ stub := by norm_num [stub]
    linarith [hspots a ha]

/-- Every control gets one card. -/
theorem perm_uncross (placed : List (Point × ℚ)) :
    ((uncross placed).map Prod.fst).Perm (placed.map Prod.fst) ∧
      ((uncross placed).map Prod.snd).Perm (placed.map Prod.snd) := by
  simp only [uncross]
  split_ifs
  · exact ⟨.refl _, .refl _⟩
  · obtain ⟨h₁, h₂⟩ := perm_deal (cards := (placed.map Prod.snd).reverse)
      (spots := placed.map Prod.fst) (by simp)
    refine ⟨h₁, ?_⟩
    rw [h₂]
    exact List.reverse_perm _

end OpenLogi.Leaders
