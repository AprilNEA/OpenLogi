module

public import OpenLogi.Leaders.Uncross

/-!
# Keyboard leaders: the cards above the board

`Board.pairwise_above` shows that no two leaders to cards above the board cross.

The leaders start in the order of their keys and move sideways at one slope, so none overtakes
another (`not_routesCross_leaderAbove`). A leader that passes the keys of another row does so twice:
down to a height where all leaders have the order of their keys again (`passage_mono`), and from
there to its key. On the way it keeps its distance from the keys that it passes
(`le_abs_passage_sub`).
-/

@[expose] public section

namespace OpenLogi.Leaders

/-! ### Two polylines on opposite sides of a line -/

/-- Two polylines do not cross when a line has one on each side. -/
theorem not_routesCross_of_separated {r s : List Point} (α β γ : ℚ) (hne : α ≠ 0 ∨ β ≠ 0)
    (hr : ∀ p ∈ r, α * p.1 + β * p.2 ≤ γ) (hs : ∀ p ∈ s, γ ≤ α * p.1 + β * p.2) :
    ¬ RoutesCross r s := by
  rintro ⟨i, hi, j, hj, h⟩
  obtain ⟨hi₁, hi₂⟩ := List.of_mem_zip hi
  obtain ⟨hj₁, hj₂⟩ := List.of_mem_zip hj
  exact not_cross_of_separated α β γ hne (hr _ hi₁) (hr _ (List.mem_of_mem_tail hi₂)) (hs _ hj₁)
    (hs _ (List.mem_of_mem_tail hj₂)) h

/-! ### Leaders above the board -/

/-- What the proof uses of the slanted part of a leader above the board: it covers `d` of height. -/
private theorem slant_cases {slope x card : ℚ} (hslope : 0 < slope) :
    card ≤ x ∧ slope * (|x - card| / slope) = x - card ∨
      x < card ∧ slope * (|x - card| / slope) = card - x := by
  rw [mul_div_cancel₀ _ hslope.ne']
  rcases le_or_gt card x with h | h
  · exact Or.inl ⟨h, abs_of_nonneg (sub_nonneg.2 h)⟩
  · exact Or.inr ⟨h, by rw [abs_sub_comm, abs_of_pos (sub_pos.2 h)]⟩

/-- Two leaders above the board do not cross when their cards have the order of their keys. -/
theorem not_routesCross_leaderAbove {runY slope bottom bottom' card card' : ℚ} {p q : Point}
    (hslope : 0 < slope) (hbottom : bottom ≤ runY) (hbottom' : bottom' ≤ runY)
    (hcard : card ≤ card') (hkey : p.1 ≤ q.1) (hp : runY + |p.1 - card| / slope ≤ p.2)
    (hq : runY + |q.1 - card'| / slope ≤ q.2) :
    ¬ RoutesCross (leaderAbove runY slope bottom card p)
      (leaderAbove runY slope bottom' card' q) := by
  have hd : 0 ≤ |p.1 - card| / slope := by positivity
  have hd' : 0 ≤ |q.1 - card'| / slope := by positivity
  have hc := slant_cases (x := p.1) (card := card) hslope
  have hc' := slant_cases (x := q.1) (card := card') hslope
  have hm := mul_le_mul_of_nonneg_left hp hslope.le
  have hm' := mul_le_mul_of_nonneg_left hq hslope.le
  rintro ⟨i, hi, j, hj, h⟩
  simp only [leaderAbove, List.tail_cons, List.zip_cons_cons, List.zip_nil_right, List.mem_cons,
    List.not_mem_nil, or_false] at hi hj
  generalize |p.1 - card| / slope = d at *
  generalize |q.1 - card'| / slope = d' at *
  have h10 : (1 : ℚ) ≠ 0 ∨ (0 : ℚ) ≠ 0 := Or.inl one_ne_zero
  have h01 : (0 : ℚ) ≠ 0 ∨ (1 : ℚ) ≠ 0 := Or.inr one_ne_zero
  rcases hi with rfl | rfl | rfl <;> rcases hj with rfl | rfl | rfl
  -- The ends at the cards.
  · refine not_cross_of_separated 1 0 card h10 ?_ ?_ ?_ ?_ h <;> linarith
  · refine not_cross_of_separated 0 1 runY h01 ?_ ?_ ?_ ?_ h <;> linarith
  · refine not_cross_of_separated 0 1 runY h01 ?_ ?_ ?_ ?_ h <;> linarith
  · refine not_cross_of_separated 0 1 runY h01 ?_ ?_ ?_ ?_ h.symm <;> linarith
  -- Slant and slant.
  · rcases hc with ⟨h₁, h₂⟩ | ⟨h₁, h₂⟩ <;> rcases hc' with ⟨h₃, h₄⟩ | ⟨h₃, h₄⟩
    · refine not_cross_of_separated 1 (-slope) (card - slope * runY) (Or.inl one_ne_zero)
        ?_ ?_ ?_ ?_ h <;> linarith
    · refine not_cross_of_separated 1 0 p.1 h10 ?_ ?_ ?_ ?_ h <;> linarith
    · refine not_cross_of_separated 1 0 card h10 ?_ ?_ ?_ ?_ h <;> linarith
    · refine not_cross_of_separated 1 slope (card + slope * runY) (Or.inl one_ne_zero)
        ?_ ?_ ?_ ?_ h <;> linarith
  -- Slant and the end at the other key.
  · rcases hc' with ⟨h₃, h₄⟩ | ⟨h₃, h₄⟩
    · rcases hc with ⟨h₁, h₂⟩ | ⟨h₁, h₂⟩
      · refine not_cross_of_separated 1 0 p.1 h10 ?_ ?_ ?_ ?_ h <;> linarith
      · refine not_cross_of_separated 1 0 card h10 ?_ ?_ ?_ ?_ h <;> linarith
    · rcases hc with ⟨h₁, h₂⟩ | ⟨h₁, h₂⟩
      · refine not_cross_of_separated 1 0 p.1 h10 ?_ ?_ ?_ ?_ h <;> linarith
      · refine not_cross_of_separated 1 slope (card' + slope * runY) (Or.inl one_ne_zero)
          ?_ ?_ ?_ ?_ h <;> linarith
  · refine not_cross_of_separated 0 1 runY h01 ?_ ?_ ?_ ?_ h.symm <;> linarith
  -- The end at the key and the other slant.
  · rcases hc' with ⟨h₃, h₄⟩ | ⟨h₃, h₄⟩
    · rcases hc with ⟨h₁, h₂⟩ | ⟨h₁, h₂⟩
      · refine not_cross_of_separated 1 (-slope) (card - slope * runY) (Or.inl one_ne_zero)
          ?_ ?_ ?_ ?_ h <;> linarith
      · refine not_cross_of_separated 1 0 card h10 ?_ ?_ ?_ ?_ h <;> linarith
    · refine not_cross_of_separated 1 0 p.1 h10 ?_ ?_ ?_ ?_ h <;> linarith
  · refine not_cross_of_separated 1 0 p.1 h10 ?_ ?_ ?_ ?_ h <;> linarith

private theorem le_foldl_max {ι : Type*} (f : ι → ℚ) (l : List ι) (start : ℚ) :
    start ≤ l.foldl (fun m a ↦ max m (f a)) start ∧
      ∀ a ∈ l, f a ≤ l.foldl (fun m a ↦ max m (f a)) start := by
  induction l generalizing start with
  | nil => simp
  | cons a l ih =>
    obtain ⟨h₁, h₂⟩ := ih (max start (f a))
    refine ⟨(le_max_left _ _).trans h₁, List.forall_mem_cons.2 ⟨(le_max_right _ _).trans h₁, h₂⟩⟩

private theorem one_le_sharedSlope (moves : List (ℚ × ℚ)) : 1 ≤ sharedSlope moves :=
  (le_foldl_max _ moves 1).1

/-- At the shared slope, every move fits the height it has. -/
private theorem slant_le {moves : List (ℚ × ℚ)} {move : ℚ × ℚ} (h : move ∈ moves)
    (hheight : 0 < move.2) : |move.1| / sharedSlope moves ≤ move.2 := by
  have h₁ := one_le_sharedSlope moves
  have h₂ := (le_foldl_max (fun m : ℚ × ℚ ↦ |m.1| / m.2) moves 1).2 move h
  change _ ≤ sharedSlope moves at h₂
  rw [div_le_iff₀ hheight] at h₂
  rw [div_le_iff₀ (by linarith)]
  linarith

/-- A leader above the board stays above its stop. -/
private theorem leaderAbove_le {runY slope bottom card : ℚ} {stop : Point} (hslope : 0 < slope)
    (hbottom : bottom ≤ runY) (h : runY + |stop.1 - card| / slope ≤ stop.2) :
    ∀ p ∈ leaderAbove runY slope bottom card stop, p.2 ≤ stop.2 := by
  have : 0 ≤ |stop.1 - card| / slope := by positivity
  intro p hp
  simp only [leaderAbove, List.mem_cons, List.not_mem_nil, or_false] at hp
  rcases hp with rfl | rfl | rfl | rfl <;> linarith

/-! ### Passing the keys of another row -/

private theorem mem_before {x a : ℚ} {upper : List ℚ}
    (h : (upper.filter (· ≤ x)).max? = some a) :
    a ∈ upper ∧ a ≤ x ∧ ∀ u ∈ upper, u ≤ x → u ≤ a := by
  obtain ⟨h₁, h₂⟩ := List.max?_eq_some_iff.1 h
  simp only [List.mem_filter, decide_eq_true_eq, and_imp] at h₁ h₂
  exact ⟨h₁.1, h₁.2, h₂⟩

private theorem mem_after {x a : ℚ} {upper : List ℚ}
    (h : (upper.filter (x < ·)).min? = some a) :
    a ∈ upper ∧ x < a ∧ ∀ u ∈ upper, x < u → a ≤ u := by
  obtain ⟨h₁, h₂⟩ := List.min?_eq_some_iff.1 h
  simp only [List.mem_filter, decide_eq_true_eq, and_imp] at h₁ h₂
  exact ⟨h₁.1, h₁.2, h₂⟩

/-- A leader passes the keys to its left on their right. -/
theorem le_passage {clearance x u : ℚ} {upper : List ℚ} (hclearance : 0 ≤ clearance)
    (hu : u ∈ upper) (h : u ≤ x) : u ≤ passage clearance x upper := by
  have hne : (upper.filter (· ≤ x)).max? ≠ none := by
    rw [ne_eq, List.max?_eq_none_iff]
    exact List.ne_nil_of_mem (List.mem_filter.2 ⟨hu, decide_eq_true h⟩)
  simp only [passage]
  split
  · exact h
  · rename_i a hbefore _
    linarith [(mem_before hbefore).2.2 u hu h, le_max_right x (a + clearance)]
  · exact absurd ‹_› hne
  · rename_i a a' hbefore hafter
    have h₁ := (mem_before hbefore).2.2 u hu h
    have h₂ := (mem_before hbefore).2.1.trans_lt (mem_after hafter).2.1
    split_ifs
    · linarith
    · linarith [le_max_left (a + clearance) (min x (a' - clearance))]

/-- A leader passes the keys to its right on their left. -/
theorem passage_le {clearance x u : ℚ} {upper : List ℚ} (hclearance : 0 ≤ clearance)
    (hu : u ∈ upper) (h : x < u) : passage clearance x upper ≤ u := by
  have hne : (upper.filter (x < ·)).min? ≠ none := by
    rw [ne_eq, List.min?_eq_none_iff]
    exact List.ne_nil_of_mem (List.mem_filter.2 ⟨hu, decide_eq_true h⟩)
  simp only [passage]
  split
  · exact h.le
  · exact absurd ‹_› hne
  · rename_i a _ hafter
    linarith [(mem_after hafter).2.2 u hu h, min_le_right x (a - clearance)]
  · rename_i a a' hbefore hafter
    have h₁ := (mem_after hafter).2.2 u hu h
    have h₂ := (mem_before hbefore).2.1.trans_lt (mem_after hafter).2.1
    split_ifs with hgap
    · linarith
    · exact max_le (by linarith) (by linarith [min_le_right x (a' - clearance)])

/-- A leader keeps `clearance` from every key that it passes, or half of the narrowest gap between
those keys where that is less. -/
theorem le_abs_passage_sub {clearance distance x : ℚ} {upper : List ℚ}
    (hdistance : distance ≤ clearance)
    (hgap : ∀ u ∈ upper, ∀ v ∈ upper, u < v → 2 * distance ≤ v - u) {u : ℚ} (hu : u ∈ upper) :
    distance ≤ |passage clearance x upper - u| := by
  rcases le_or_gt u x with h | h
  · refine le_trans ?_ (le_abs_self _)
    cases hbefore : (upper.filter (· ≤ x)).max? with
    | none =>
      rw [List.max?_eq_none_iff, List.filter_eq_nil_iff] at hbefore
      exact absurd (decide_eq_true h) (hbefore u hu)
    | some a =>
      obtain ⟨ha, hle, hmax⟩ := mem_before hbefore
      have := hmax u hu h
      cases hafter : (upper.filter (x < ·)).min? with
      | none =>
        simp only [passage, hbefore, hafter]
        linarith [le_max_right x (a + clearance)]
      | some a' =>
        obtain ⟨ha', hlt, -⟩ := mem_after hafter
        have := hgap a ha a' ha' (hle.trans_lt hlt)
        simp only [passage, hbefore, hafter]
        split_ifs
        · linarith
        · linarith [le_max_left (a + clearance) (min x (a' - clearance))]
  · refine le_trans ?_ (neg_le_abs _)
    cases hafter : (upper.filter (x < ·)).min? with
    | none =>
      rw [List.min?_eq_none_iff, List.filter_eq_nil_iff] at hafter
      exact absurd (decide_eq_true h) (hafter u hu)
    | some a' =>
      obtain ⟨ha', hlt, hmin⟩ := mem_after hafter
      have := hmin u hu h
      cases hbefore : (upper.filter (· ≤ x)).max? with
      | none =>
        simp only [passage, hbefore, hafter]
        linarith [min_le_right x (a' - clearance)]
      | some a =>
        obtain ⟨ha, hle, -⟩ := mem_before hbefore
        have := hgap a ha a' ha' (hle.trans_lt hlt)
        simp only [passage, hbefore, hafter]
        split_ifs with hnarrow
        · linarith
        · have : max (a + clearance) (min x (a' - clearance)) ≤ a' - clearance :=
            max_le (not_lt.1 hnarrow) (min_le_right _ _)
          linarith

/-- Leaders pass the keys of another row in the order of their own keys. -/
theorem passage_mono {clearance x x' : ℚ} {upper : List ℚ} (hclearance : 0 ≤ clearance)
    (h : x ≤ x') : passage clearance x upper ≤ passage clearance x' upper := by
  by_cases hbetween : ∃ u ∈ upper, x < u ∧ u ≤ x'
  · obtain ⟨u, hu, h₁, h₂⟩ := hbetween
    exact (passage_le hclearance hu h₁).trans (le_passage hclearance hu h₂)
  · push Not at hbetween
    have h₁ : upper.filter (· ≤ x) = upper.filter (· ≤ x') := List.filter_congr fun u hu ↦ by
      rw [decide_eq_decide]
      exact ⟨fun h' ↦ h'.trans h, fun h' ↦ not_lt.1 fun h'' ↦ (hbetween u hu h'').not_ge h'⟩
    have h₂ : upper.filter (x < ·) = upper.filter (x' < ·) := List.filter_congr fun u hu ↦ by
      rw [decide_eq_decide]
      exact ⟨hbetween u hu, h.trans_lt⟩
    simp only [passage, h₁, h₂]
    split
    · exact h
    · exact max_le_max h le_rfl
    · exact min_le_min h le_rfl
    · split_ifs
      · exact le_rfl
      · exact max_le_max le_rfl (min_le_min h le_rfl)

/-! ### Leaders in two parts -/

/-- A crossing with a leader is one with a part of it. -/
private theorem routesCross_append {r s t : List Point} {p : Point}
    (h : RoutesCross (r ++ p :: s) t) : RoutesCross (r ++ [p]) t ∨ RoutesCross (p :: s) t := by
  have hzip : ∀ i ∈ (r ++ p :: s).zip (r ++ p :: s).tail,
      i ∈ (r ++ [p]).zip (r ++ [p]).tail ∨ i ∈ (p :: s).zip (p :: s).tail := by
    clear h
    induction r with
    | nil => exact fun i hi ↦ Or.inr hi
    | cons a r ih =>
      cases r with
      | nil =>
        intro i hi
        rcases List.mem_cons.1 hi with rfl | hi
        · exact Or.inl (by simp)
        · exact Or.inr hi
      | cons c r =>
        intro i hi
        rcases List.mem_cons.1 hi with rfl | hi
        · exact Or.inl (by simp)
        · exact (ih i hi).imp (List.mem_cons_of_mem _) id
  obtain ⟨i, hi, j, hj, hij⟩ := h
  exact (hzip i hi).imp (fun h ↦ ⟨i, h, j, hj, hij⟩) fun h ↦ ⟨i, h, j, hj, hij⟩

private theorem RoutesCross.symm {r s : List Point} (h : RoutesCross r s) : RoutesCross s r :=
  let ⟨i, hi, j, hj, hij⟩ := h
  ⟨j, hj, i, hi, hij.symm⟩

private theorem RoutesCross.cons {r s : List Point} (p : Point) (h : RoutesCross r s) :
    RoutesCross (p :: r) s := by
  obtain ⟨i, hi, j, hj, hij⟩ := h
  refine ⟨i, ?_, j, hj, hij⟩
  cases r with
  | nil => simp at hi
  | cons a r => exact List.mem_cons_of_mem _ hi

theorem lt_of_mem_cardOffsets {apart : ℚ} (h : 0 < apart) {lanes : List Lane} {first : ℚ} :
    (∀ o ∈ cardOffsets apart first lanes, first ≤ o) ∧
      (cardOffsets apart first lanes).Pairwise (· < ·) := by
  induction lanes generalizing first with
  | nil => simp [cardOffsets]
  | cons a lanes ih =>
    cases lanes with
    | nil => simp [cardOffsets]
    | cons b lanes =>
      have hstep : first < first + if a = b then 2 * apart else apart := by
        split_ifs <;> linarith
      obtain ⟨h₁, h₂⟩ := ih (first := first + if a = b then 2 * apart else apart)
      simp only [cardOffsets]
      exact ⟨List.forall_mem_cons.2 ⟨le_rfl, fun o ho ↦ hstep.le.trans (h₁ o ho)⟩,
        List.pairwise_cons.2 ⟨fun o ho ↦ hstep.trans_le (h₁ o ho), h₂⟩⟩

theorem length_cardOffsets (apart first : ℚ) (lanes : List Lane) :
    (cardOffsets apart first lanes).length = lanes.length := by
  induction lanes generalizing first with
  | nil => rfl
  | cons a lanes ih =>
    cases lanes with
    | nil => rfl
    | cons b lanes => simp [cardOffsets, ih]

namespace Board

variable (b : Board)

/-! ### The leaders of a board -/

/-- What the layout needs of the measurements. -/
structure Valid : Prop where
  width_nonneg : 0 ≤ b.width
  runY_neg : b.runY < 0
  bottom_le : ∀ lane, b.bottom lane ≤ b.runY
  apart_pos : 0 < b.apart
  stub_le : stub ≤ b.sideGap
  sideSlope_pos : 0 < b.sideSlope
  clearance_nonneg : 0 ≤ b.clearance
  cardHeight_nonneg : 0 ≤ b.cardHeight
  pitch_pos : 0 < b.pitch

variable {b} {keys : List Point} {lanes : List Lane}

private theorem mem_aboveKeys {k : Point} :
    k ∈ b.aboveKeys keys ↔ k ∈ keys ∧ k.2 ≤ b.lastAbove := by
  simp [aboveKeys]

private theorem mem_placedAbove {a : Point × ℚ} (h : a ∈ b.placedAbove keys lanes) :
    a.1 ∈ b.aboveKeys keys :=
  (List.of_mem_zip h).1

private theorem mem_upperKeys {k : Point} :
    k ∈ b.upperKeys keys ↔ k ∈ b.aboveKeys keys ∧ k.2 < b.rowTop := by
  simp [upperKeys]

/-- The turn is below every upper key and above the row at `rowTop`. -/
private theorem turnY_bounds {upper : List Point} (hne : upper ≠ [])
    (hupper : ∀ u ∈ upper, u.2 < b.rowTop) :
    (∀ u ∈ upper, u.2 < b.turnY upper) ∧ b.turnY upper < b.rowTop := by
  cases h : (upper.map Prod.snd).max? with
  | none => simp [List.max?_eq_none_iff, hne] at h
  | some y =>
    obtain ⟨hy, hle⟩ := List.max?_eq_some_iff.1 h
    obtain ⟨v, hv, rfl⟩ := List.mem_map.1 hy
    have hlt := hupper v hv
    simp only [turnY, h, Option.getD_some]
    exact ⟨fun u hu ↦ by linarith [hle _ (List.mem_map_of_mem hu), hupper u hu], by linarith⟩

private theorem arrival_bounds {upper : List Point} {runY : ℚ} {k : Point} (hk : runY < k.2)
    (hupper : ∀ u ∈ upper, runY < u.2) :
    runY < arrival upper k ∧ arrival upper k ≤ k.2 ∧ ∀ u ∈ upper, arrival upper k ≤ u.2 := by
  simp only [arrival]
  split
  · rename_i h
    rw [List.min?_eq_none_iff, List.map_eq_nil_iff] at h
    exact ⟨hk, le_rfl, by simp [h]⟩
  · rename_i top h
    obtain ⟨htop, hle⟩ := List.min?_eq_some_iff.1 h
    obtain ⟨v, hv, rfl⟩ := List.mem_map.1 htop
    exact ⟨lt_min hk (hupper v hv), min_le_left _ _,
      fun u hu ↦ (min_le_right _ _).trans (hle _ (List.mem_map_of_mem hu))⟩

/-- The first stops have the order of their keys. -/
private theorem stop_mono (hb : b.Valid) {k k' : Point} (hk : k ∈ b.aboveKeys keys)
    (hk' : k' ∈ b.aboveKeys keys) (h : toLex k ≤ toLex k') :
    (b.stop (b.upperKeys keys) k).1 ≤ (b.stop (b.upperKeys keys) k').1 := by
  have hx : k.1 ≤ k'.1 := by
    rcases Prod.Lex.toLex_le_toLex.1 h with h | h
    exacts [h.le, h.1.le]
  have hmem {u : Point} (hu : u ∈ b.aboveKeys keys) (hrow : u.2 < b.rowTop) :
      u.1 ∈ (b.upperKeys keys).map Prod.fst :=
    List.mem_map_of_mem (mem_upperKeys.2 ⟨hu, hrow⟩)
  have hupper {u v : Point} (hu : ¬ b.Passes (b.upperKeys keys) u)
      (hv : b.Passes (b.upperKeys keys) v) : u.2 < b.rowTop :=
    not_le.1 fun h ↦ hu ⟨h, hv.2⟩
  simp only [stop]
  split_ifs with h₁ h₂ h₂
  · exact passage_mono hb.clearance_nonneg hx
  · refine passage_le hb.clearance_nonneg (hmem hk' (hupper h₂ h₁)) ?_
    rcases Prod.Lex.toLex_le_toLex.1 h with h | h
    · exact h
    · linarith [h₁.1, hupper h₂ h₁, h.2]
  · exact le_passage hb.clearance_nonneg (hmem hk (hupper h₁ h₂)) hx
  · exact hx

/-- What the proofs use of a leader above the board: `slope` and `lastSlope` leave its two parts the
height that they need. -/
private structure Fits (b : Board) (upper : List Point) (slope lastSlope bottom card : ℚ)
    (k : Point) : Prop where
  bottom_le : bottom ≤ b.runY
  first : b.runY + |(b.stop upper k).1 - card| / slope ≤ (b.stop upper k).2
  second : b.Passes upper k → b.turnY upper + |k.1 - (b.stop upper k).1| / lastSlope ≤ k.2

private theorem stop_snd {upper : List Point} {k : Point} (h : b.Passes upper k) :
    (b.stop upper k).2 = b.turnY upper := by
  simp [stop, h]

/-- The leader to `k` in its two parts. -/
private theorem routesCross_leaderTo {upper : List Point} {slope lastSlope bottom card : ℚ}
    {k : Point} {t : List Point}
    (h : RoutesCross (b.leaderTo upper slope lastSlope bottom card k) t) :
    RoutesCross (leaderAbove b.runY slope bottom card (b.stop upper k)) t ∨
      b.Passes upper k ∧ RoutesCross (leaderAbove (b.turnY upper) lastSlope (b.turnY upper)
        (b.stop upper k).1 k) t := by
  simp only [leaderTo] at h
  split_ifs at h with hpass
  · have hsplit : leaderAbove b.runY slope bottom card (b.stop upper k) =
        [(card, bottom), (card, b.runY), ((b.stop upper k).1,
          b.runY + |(b.stop upper k).1 - card| / slope)] ++ [b.stop upper k] := rfl
    rw [hsplit, List.append_assoc, List.singleton_append] at h
    rcases routesCross_append h with h | h
    · exact Or.inl h
    · refine Or.inr ⟨hpass, ?_⟩
      have : b.stop upper k = ((b.stop upper k).1, b.turnY upper) := by
        rw [← stop_snd hpass]
      rw [this] at h
      exact h.cons _
  · rw [List.append_nil] at h
    exact Or.inl h

/-- Two leaders above the board do not cross when their cards and their keys have one order. -/
private theorem not_routesCross_leaderTo {upper : List Point} {slope lastSlope bottom bottom' : ℚ}
    {card card' : ℚ} {k k' : Point} (hslope : 0 < slope) (hlast : 0 < lastSlope)
    (hturn : ∀ u, u.2 < b.rowTop → upper ≠ [] → u = k ∨ u = k' → u.2 ≤ b.turnY upper)
    (hk : Fits b upper slope lastSlope bottom card k)
    (hk' : Fits b upper slope lastSlope bottom' card' k') (hcard : card ≤ card')
    (hstop : (b.stop upper k).1 ≤ (b.stop upper k').1) (hkey : k.1 ≤ k'.1) :
    ¬ RoutesCross (b.leaderTo upper slope lastSlope bottom card k)
      (b.leaderTo upper slope lastSlope bottom' card' k') := by
  -- Every first part ends at the turn, every second part starts there.
  have hfirst {u : Point} {c bot : ℚ} (hu : Fits b upper slope lastSlope bot c u)
      (h : u = k ∨ u = k') (hne : upper ≠ []) :
      ∀ p ∈ leaderAbove b.runY slope bot c (b.stop upper u), p.2 ≤ b.turnY upper := by
    refine fun p hp ↦ (leaderAbove_le hslope hu.bottom_le hu.first p hp).trans ?_
    by_cases hpass : b.Passes upper u
    · exact (stop_snd hpass).le
    · rw [stop, ite_eq_right hpass]
      exact hturn u (not_le.1 fun h ↦ hpass ⟨h, hne⟩) hne h
  have hsecond {u : Point} {c bot : ℚ} (hu : Fits b upper slope lastSlope bot c u)
      (hpass : b.Passes upper u) : ∀ p ∈ leaderAbove (b.turnY upper) lastSlope (b.turnY upper)
        (b.stop upper u).1 u, b.turnY upper ≤ p.2 := by
    have h₁ := hu.second hpass
    have h₂ : 0 ≤ |u.1 - (b.stop upper u).1| / lastSlope := by positivity
    intro p hp
    simp only [leaderAbove, List.mem_cons, List.not_mem_nil, or_false] at hp
    rcases hp with rfl | rfl | rfl | rfl <;> linarith
  have hline {r s : List Point} (hr : ∀ p ∈ r, p.2 ≤ b.turnY upper)
      (hs : ∀ p ∈ s, b.turnY upper ≤ p.2) : ¬ RoutesCross r s :=
    not_routesCross_of_separated 0 1 (b.turnY upper) (Or.inr one_ne_zero)
      (fun p hp ↦ by linarith [hr p hp]) fun p hp ↦ by linarith [hs p hp]
  intro h
  rcases routesCross_leaderTo h with h | ⟨hpass, h⟩ <;>
    rcases routesCross_leaderTo h.symm with h' | ⟨hpass', h'⟩
  · exact not_routesCross_leaderAbove hslope hk.bottom_le hk'.bottom_le hcard hstop hk.first
      hk'.first h'.symm
  · exact hline (hfirst hk (Or.inl rfl) hpass'.2) (hsecond hk' hpass') h'.symm
  · exact hline (hfirst hk' (Or.inr rfl) hpass.2) (hsecond hk hpass) h'
  · exact not_routesCross_leaderAbove hlast le_rfl le_rfl hstop hkey (hk.second hpass)
      (hk'.second hpass') h'.symm

/-- Every leader above the board has the height that it needs. -/
private theorem fits (hb : b.Valid) (hkeys : ∀ k ∈ keys, 0 ≤ k.2) {a : Point × ℚ}
    (ha : a ∈ b.placedAbove keys lanes) (lane : Lane) :
    Fits b (b.upperKeys keys)
      (sharedSlope ((b.placedAbove keys lanes).map fun (key, card) ↦
        ((b.stop (b.upperKeys keys) key).1 - card, arrival (b.upperKeys keys) key - b.runY)))
      (sharedSlope ((b.placedAbove keys lanes).map fun (key, _) ↦
        (key.1 - (b.stop (b.upperKeys keys) key).1, key.2 - b.turnY (b.upperKeys keys))))
      (b.bottom lane) a.2 a.1 := by
  have hrun (k) (hk : k ∈ b.aboveKeys keys) : b.runY < k.2 :=
    hb.runY_neg.trans_le (hkeys k (mem_aboveKeys.1 hk).1)
  have hupper (u) (hu : u ∈ b.upperKeys keys) := mem_upperKeys.1 hu
  obtain ⟨h₁, h₂, h₃⟩ := arrival_bounds (hrun _ (mem_placedAbove ha))
    fun u hu ↦ hrun u (hupper u hu).1
  refine ⟨hb.bottom_le lane, ?_, fun hpass ↦ ?_⟩
  · have hslant := slant_le (List.mem_map_of_mem (f := fun (key, card) ↦
      ((b.stop (b.upperKeys keys) key).1 - card, arrival (b.upperKeys keys) key - b.runY)) ha)
      (sub_pos.2 h₁)
    simp only at hslant
    refine le_trans (b := arrival (b.upperKeys keys) a.1) (by linarith) ?_
    by_cases hpass : b.Passes (b.upperKeys keys) a.1
    · obtain ⟨u, hu⟩ := List.exists_mem_of_ne_nil _ hpass.2
      rw [stop_snd hpass]
      exact (h₃ u hu).trans ((turnY_bounds hpass.2 fun u hu ↦ (hupper u hu).2).1 u hu).le
    · rwa [stop, ite_eq_right hpass]
  · have hturn := (turnY_bounds hpass.2 fun u hu ↦ (hupper u hu).2).2
    have hslant := slant_le (List.mem_map_of_mem (f := fun (key, _) ↦
      (key.1 - (b.stop (b.upperKeys keys) key).1, key.2 - b.turnY (b.upperKeys keys))) ha)
      (sub_pos.2 (hturn.trans_le hpass.1))
    simp only at hslant
    linarith

/-- The leaders above the board do not cross. -/
theorem pairwise_above (hb : b.Valid) (hkeys : ∀ k ∈ keys, 0 ≤ k.2) :
    (b.above keys lanes).Pairwise fun a a' ↦ ¬ RoutesCross a.2 a'.2 := by
  have hplaced : (b.placedAbove keys lanes).Pairwise fun a a' ↦
      toLex a.1 ≤ toLex a'.1 ∧ a.2 < a'.2 := by
    have h₁ := List.pairwise_iff_getElem.1 (List.pairwise_insertionSort
      (fun p q : Point ↦ toLex p ≤ toLex q) (keys.filter fun k ↦ k.2 ≤ b.lastAbove))
    have h₂ := fun ideal ↦ List.pairwise_iff_getElem.1 (pairwise_spreadAt ideal b.lo b.hi
      (lt_of_mem_cardOffsets hb.apart_pos (lanes := lanes) (first := 0)).2)
    rw [List.pairwise_iff_getElem]
    intro i j hi hj hij
    simp only [placedAbove, List.length_zip, lt_min_iff] at hi hj
    simp only [placedAbove, List.getElem_zip]
    exact ⟨h₁ i j hi.1 hj.1 hij, h₂ _ i j hi.2 hj.2 hij⟩
  rw [List.pairwise_iff_getElem] at hplaced
  simp only [above, List.pairwise_map]
  rw [List.pairwise_iff_getElem]
  intro i j hi hj hij
  simp only [List.length_zip, lt_min_iff] at hi hj
  simp only [List.getElem_zip]
  obtain ⟨h₁, h₂⟩ := hplaced i j hi.1 hj.1 hij
  have hi' := List.getElem_mem hi.1
  have hj' := List.getElem_mem hj.1
  refine not_routesCross_leaderTo (zero_lt_one.trans_le (one_le_sharedSlope _))
    (zero_lt_one.trans_le (one_le_sharedSlope _)) (fun u hu hne huk ↦ ?_) (fits hb hkeys hi' _)
    (fits hb hkeys hj' _) h₂.le (stop_mono hb (mem_placedAbove hi') (mem_placedAbove hj') h₁) ?_
  · refine ((turnY_bounds hne fun u hu ↦ (mem_upperKeys.1 hu).2).1 u (mem_upperKeys.2 ⟨?_, hu⟩)).le
    rcases huk with rfl | rfl
    exacts [mem_placedAbove hi', mem_placedAbove hj']
  · rcases Prod.Lex.toLex_le_toLex.1 h₁ with h | h
    exacts [h.le, h.1.le]

/-- The leaders above the board end at the last row of keys with cards there. -/
theorem above_le (hb : b.Valid) (hkeys : ∀ k ∈ keys, 0 ≤ k.2) {a : Point × List Point}
    (ha : a ∈ b.above keys lanes) : ∀ p ∈ a.2, p.2 ≤ b.lastAbove := by
  simp only [above, List.mem_map] at ha
  obtain ⟨⟨c, lane⟩, hc, rfl⟩ := ha
  have hc := (List.of_mem_zip hc).1
  have hfits := fits hb hkeys hc lane
  have hle := (mem_aboveKeys.1 (mem_placedAbove hc)).2
  have hstop : (b.stop (b.upperKeys keys) c.1).2 ≤ c.1.2 := by
    by_cases hpass : b.Passes (b.upperKeys keys) c.1
    · rw [stop_snd hpass]
      exact ((turnY_bounds hpass.2 fun u hu ↦ (mem_upperKeys.1 hu).2).2.trans_le hpass.1).le
    · rw [stop, ite_eq_right hpass]
  intro p hp
  simp only [leaderTo, List.mem_append] at hp
  rcases hp with hp | hp
  · exact (leaderAbove_le (zero_lt_one.trans_le (one_le_sharedSlope _)) hfits.bottom_le
      hfits.first p hp).trans (hstop.trans hle)
  · split_ifs at hp with hpass
    · simp only [List.mem_cons, List.not_mem_nil, or_false] at hp
      rcases hp with rfl | rfl
      · exact (hfits.second hpass).trans hle
      · exact hle
    · simp at hp

end Board

end OpenLogi.Leaders
