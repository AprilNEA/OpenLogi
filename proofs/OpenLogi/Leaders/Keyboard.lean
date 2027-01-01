module

public import OpenLogi.Leaders.Above

/-!
# Keyboard leaders: no crossing

For any number of keys anywhere on the keyboard, `Board.uncrossed_leaders` shows that no two leaders
cross, and `Board.perm_leaders` that every key gets one leader. `Board.placedAbove_mem` shows that
the cards above the board stay on screen when their lanes fit.

`pairwise_above` covers the leaders above the board and `uncrossed_uncross` those of one column
beside it. A straight line separates each two of these three groups: the last row of keys with cards
above the board, and the middle of the board.
-/

@[expose] public section

namespace OpenLogi.Leaders

namespace Board

variable {b : Board} {keys : List Point} {lanes : List Lane}

/-! ### The columns beside the board -/

private theorem ofSpot_toSpot (hb : b.Valid) (column : Column) (p : Point) :
    b.ofSpot column (b.toSpot column p) = p := by
  have := hb.sideSlope_pos.ne'
  cases column <;> ext <;> simp [ofSpot, toSpot, this]

/-- Mirroring and scaling a pair of polylines does not change whether they cross. -/
private theorem routesCross_ofSpot (hb : b.Valid) (column : Column) {r s : List Point} :
    RoutesCross (r.map (b.ofSpot column)) (s.map (b.ofSpot column)) ↔ RoutesCross r s := by
  have hslope := hb.sideSlope_pos
  obtain ⟨c, hc, horient⟩ : ∃ c : ℚ, c ≠ 0 ∧ ∀ p q t : Point,
      orient (b.ofSpot column p) (b.ofSpot column q) (b.ofSpot column t) = c * orient p q t := by
    cases column
    · refine ⟨1 / b.sideSlope, by positivity, fun p q t ↦ ?_⟩
      simp only [orient, ofSpot]
      ring
    · refine ⟨-(1 / b.sideSlope), neg_ne_zero.2 (by positivity), fun p q t ↦ ?_⟩
      simp only [orient, ofSpot]
      ring
  have hsign (x y : ℚ) : c * x * (c * y) < 0 ↔ x * y < 0 := by
    have hc2 : 0 < c ^ 2 := by positivity
    rw [show c * x * (c * y) = c ^ 2 * (x * y) by ring]
    exact ⟨fun h ↦ lt_of_not_ge fun h' ↦ h.not_ge (mul_nonneg hc2.le h'),
      mul_neg_of_pos_of_neg hc2⟩
  have hzip (l : List Point) : (l.map (b.ofSpot column)).zip (l.map (b.ofSpot column)).tail =
      (l.zip l.tail).map (Prod.map (b.ofSpot column) (b.ofSpot column)) := by
    rw [← List.map_tail, List.zip_map]
  simp only [RoutesCross, hzip, List.mem_map, exists_exists_and_eq_and, SegmentsCross, Prod.map,
    horient, hsign]

private theorem map_snd_placedBeside (b : Board) (column : Column) (keys : List Point) :
    ∃ ys : List ℚ, ys.length = keys.length ∧ (b.placedBeside column keys).map Prod.snd =
      (spread ys b.pitch (b.lastAbove + b.cardHeight / 2)
        (max (b.height - b.cardHeight / 2)
          (b.lastAbove + b.cardHeight / 2 + ((ys.length - 1 : ℕ) : ℚ) * b.pitch))).map
        (· * b.sideSlope) := by
  refine ⟨(keys.insertionSort fun p q ↦ p.2 ≤ q.2).map Prod.snd, by simp, ?_⟩
  simp only [placedBeside]
  rw [List.map_snd_zip (by simp [length_spread])]
  simp

private theorem map_fst_placedBeside (b : Board) (column : Column) (keys : List Point) :
    ((b.placedBeside column keys).map Prod.fst).Perm (keys.map (b.toSpot column)) := by
  simp only [placedBeside]
  rw [List.map_fst_zip (by simp [length_spread])]
  exact (List.perm_insertionSort _ _).map _

private theorem mem_uncross_placedBeside (hb : b.Valid) {column : Column} {a : Point × ℚ}
    (h : a ∈ uncross (b.placedBeside column keys)) :
    (∃ k ∈ keys, b.toSpot column k = a.1) ∧ b.lastAbove * b.sideSlope ≤ a.2 := by
  obtain ⟨h₁, h₂⟩ := perm_uncross (b.placedBeside column keys)
  constructor
  · exact List.mem_map.1 ((map_fst_placedBeside b column keys).mem_iff.1
      (h₁.mem_iff.1 (List.mem_map_of_mem h)))
  · have h₂ := h₂.mem_iff.1 (List.mem_map_of_mem h)
    obtain ⟨ys, -, hys⟩ := map_snd_placedBeside b column keys
    rw [hys] at h₂
    obtain ⟨c, hc, hc'⟩ := List.mem_map.1 h₂
    have := (spread_mem _ hb.pitch_pos.le (le_max_right _ _) hc).1
    rw [← hc']
    exact mul_le_mul_of_nonneg_right (by linarith [hb.cardHeight_nonneg]) hb.sideSlope_pos.le

/-- The leaders of one column do not cross. -/
private theorem pairwise_beside (hb : b.Valid) (column : Column)
    (h : ∀ k ∈ keys, 0 ≤ (b.toSpot column k).1) :
    (b.beside column keys).Pairwise fun a a' ↦ ¬ RoutesCross a.2 a'.2 := by
  simp only [beside, List.pairwise_map, routesCross_ofSpot hb]
  refine uncrossed_uncross hb.stub_le (fun a ha ↦ ?_) ?_
  · obtain ⟨k, hk, hk'⟩ := List.mem_map.1
      ((map_fst_placedBeside b column keys).mem_iff.1 (List.mem_map_of_mem ha))
    exact hk' ▸ h k hk
  · obtain ⟨ys, -, hys⟩ := map_snd_placedBeside b column keys
    rw [hys, List.pairwise_map]
    exact (pairwise_spread _ _ _ hb.pitch_pos).imp fun h ↦
      mul_lt_mul_of_pos_right h hb.sideSlope_pos

/-- A leader beside the board stays past the last row of keys with cards above, and no deeper than
its key. -/
private theorem beside_bounds (hb : b.Valid) {column : Column}
    (h : ∀ k ∈ keys, 0 ≤ (b.toSpot column k).1 ∧ (b.toSpot column k).1 ≤ b.width / 2 ∧
      b.lastAbove ≤ k.2) {a : Point × List Point} (ha : a ∈ b.beside column keys) :
    ∀ p ∈ a.2, b.lastAbove ≤ p.2 ∧ (b.toSpot column p).1 ≤ b.width / 2 := by
  have hstub : (0 : ℚ) < stub := by norm_num [stub]
  have hgap := hb.stub_le
  have hslope := hb.sideSlope_pos
  obtain ⟨c, hc, rfl⟩ := List.mem_map.1 ha
  obtain ⟨⟨k, hk, hkc⟩, hcard⟩ := mem_uncross_placedBeside hb hc
  obtain ⟨hx, hw, hy⟩ := h k hk
  rw [hkc] at hx hw
  have hkey : b.lastAbove * b.sideSlope ≤ c.1.2 := by
    rw [← hkc]
    exact mul_le_mul_of_nonneg_right hy hslope.le
  have hturn : turn c.2 c.1 ≤ c.1.1 :=
    max_le (by linarith [abs_nonneg (c.2 - c.1.2)]) (min_le_right _ _)
  intro p hp
  obtain ⟨q, hq, rfl⟩ := List.mem_map.1 hp
  have hq' : b.lastAbove * b.sideSlope ≤ q.2 ∧ q.1 ≤ b.width / 2 := by
    simp only [route] at hq
    split_ifs at hq <;> simp only [List.mem_cons, List.not_mem_nil, or_false] at hq
    · rcases hq with rfl | rfl
      · exact ⟨hkey, hw⟩
      · exact ⟨hcard, by simp only; linarith⟩
    · rcases hq with rfl | rfl | rfl
      · exact ⟨hkey, hw⟩
      · exact ⟨hcard, hturn.trans hw⟩
      · exact ⟨hcard, by simp only; linarith⟩
  refine ⟨(le_div_iff₀ hslope).2 hq'.1, ?_⟩
  cases column
  · exact hq'.2
  · simpa [toSpot, ofSpot] using hq'.2

/-! ### The whole keyboard -/

/-- No two leaders of a keyboard cross, wherever the keys are and however many there are. -/
theorem uncrossed_leaders (hb : b.Valid) (lanes : List Lane)
    (hkeys : ∀ k ∈ keys, 0 ≤ k.1 ∧ k.1 ≤ b.width ∧ 0 ≤ k.2) :
    (b.leaders keys lanes).Pairwise fun a a' ↦ ¬ RoutesCross a.2 a'.2 := by
  have hside (column) (k) (hk : k ∈ b.besideKeys keys column) : 0 ≤ (b.toSpot column k).1 ∧
      (b.toSpot column k).1 ≤ b.width / 2 ∧ b.lastAbove ≤ k.2 := by
    cases column <;> simp only [besideKeys, List.mem_filter, decide_eq_true_eq] at hk <;>
      simp only [toSpot] <;> have := hkeys k hk.1
    · exact ⟨this.1, hk.2.2.le, hk.2.1.le⟩
    · exact ⟨by linarith, by linarith, hk.2.1.le⟩
  have habove (column) (a) (ha : a ∈ b.above keys lanes) (a')
      (ha' : a' ∈ b.beside column (b.besideKeys keys column)) : ¬ RoutesCross a.2 a'.2 := by
    refine not_routesCross_of_separated 0 1 b.lastAbove (Or.inr one_ne_zero) (fun p hp ↦ ?_)
      fun p hp ↦ ?_
    · linarith [above_le hb (fun k hk ↦ (hkeys k hk).2.2) ha p hp]
    · linarith [(beside_bounds hb (hside column) ha' p hp).1]
  simp only [leaders, List.pairwise_append]
  refine ⟨⟨pairwise_above hb fun k hk ↦ (hkeys k hk).2.2,
    pairwise_beside hb _ fun k hk ↦ (hside _ k hk).1, habove .left⟩,
    pairwise_beside hb _ fun k hk ↦ (hside _ k hk).1, fun a ha a' ha' ↦ ?_⟩
  rcases List.mem_append.1 ha with ha | ha
  · exact habove .right a ha a' ha'
  · refine not_routesCross_of_separated 1 0 (b.width / 2) (Or.inl one_ne_zero) (fun p hp ↦ ?_)
      fun p hp ↦ ?_
    · linarith [show p.1 ≤ b.width / 2 from (beside_bounds hb (hside .left) ha p hp).2]
    · linarith [show b.width - p.1 ≤ b.width / 2 from
        (beside_bounds hb (hside .right) ha' p hp).2]

private theorem perm_beside (hb : b.Valid) (column : Column) (keys : List Point) :
    ((b.beside column keys).map Prod.fst).Perm keys := by
  have := ((perm_uncross _).1.trans (map_fst_placedBeside b column keys)).map (b.ofSpot column)
  simpa [beside, List.map_map, Function.comp_def, ofSpot_toSpot hb] using this

/-- Every key gets one leader, when every key above the board has a lane. -/
theorem perm_leaders (hb : b.Valid) (keys : List Point)
    (hlanes : lanes.length = (keys.filter fun k ↦ k.2 ≤ b.lastAbove).length) :
    ((b.leaders keys lanes).map Prod.fst).Perm keys := by
  have habove : ((b.above keys lanes).map Prod.fst).Perm
      (keys.filter fun k ↦ k.2 ≤ b.lastAbove) := by
    have hsorted : (b.aboveKeys keys).Perm (keys.filter fun k ↦ k.2 ≤ b.lastAbove) :=
      List.perm_insertionSort _ _
    have hlen : (b.placedAbove keys lanes).length = lanes.length := by
      simp [placedAbove, length_spreadAt, length_cardOffsets, hlanes, hsorted.length_eq]
    have : (b.above keys lanes).map Prod.fst = (b.placedAbove keys lanes).map Prod.fst := by
      conv_rhs => rw [← List.map_fst_zip (l₁ := b.placedAbove keys lanes) (l₂ := lanes) hlen.le]
      simp only [above, List.map_map]
      rfl
    rw [this, placedAbove, List.map_fst_zip (by
      simp [length_spreadAt, length_cardOffsets, hlanes, hsorted.length_eq])]
    exact hsorted
  have hnot (x y : ℚ) : (!decide (x ≤ y)) = decide (y < x) := by
    rw [← decide_not]; simp only [not_le]
  have hnot' (x y : ℚ) : (!decide (x < y)) = decide (y ≤ x) := by
    rw [← decide_not]; simp only [not_lt]
  have hsides : (b.besideKeys keys .left ++ b.besideKeys keys .right).Perm
      (keys.filter fun k ↦ b.lastAbove < k.2) := by
    have := List.filter_append_perm (fun k : Point ↦ k.1 < b.width / 2)
      (keys.filter fun k ↦ b.lastAbove < k.2)
    simpa only [besideKeys, List.filter_filter, hnot', Bool.and_comm, Bool.decide_and]
      using this
  simp only [leaders, List.map_append]
  rw [List.append_assoc]
  refine (habove.append (((perm_beside hb _ _).append (perm_beside hb _ _)).trans hsides)).trans ?_
  simpa only [hnot] using List.filter_append_perm (fun k : Point ↦ k.2 ≤ b.lastAbove) keys

/-- The cards above the board stay between `lo` and `hi` when their lanes fit. -/
theorem placedAbove_mem (hb : b.Valid)
    (hfit : b.lo + (cardOffsets b.apart 0 lanes).getLastD 0 ≤ b.hi) {a : Point × ℚ}
    (ha : a ∈ b.placedAbove keys lanes) : b.lo ≤ a.2 ∧ a.2 ≤ b.hi := by
  obtain ⟨h₁, h₂⟩ := lt_of_mem_cardOffsets hb.apart_pos (lanes := lanes) (first := 0)
  refine spreadAt_mem _ (fun o ho ↦ ⟨h₁ o ho, ?_⟩) hfit (List.of_mem_zip ha).2
  rw [List.getLastD_eq_getLast?, List.getLast?_eq_getLast_of_ne_nil (List.ne_nil_of_mem ho)]
  exact (h₂.imp le_of_lt).rel_getLast ho

end Board

end OpenLogi.Leaders
