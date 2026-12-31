module

public import OpenLogi.Leaders.Uncross

/-!
# Keyboard leaders: no crossing

For any number of keys anywhere on the keyboard, `Board.uncrossed_leaders` shows that no two leaders
cross, and `Board.perm_leaders` that every key gets one leader. `Board.placedAbove_mem` shows that
the cards above the board stay on screen when their lanes fit.

The leaders above the board start in the order of their keys and move sideways at one slope, so none
overtakes another (`not_routesCross_leaderAbove`). `uncrossed_uncross` covers the leaders of one
column beside the board. A straight line separates each two of these three groups: the last row of
keys with cards above the board, and the middle of the board.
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
    (hcard : card < card') (hkey : p.1 ≤ q.1) (hp : runY + |p.1 - card| / slope ≤ p.2)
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

private theorem one_le_sharedSlope (runY : ℚ) (placed : List (Point × ℚ)) :
    1 ≤ sharedSlope runY placed :=
  (le_foldl_max _ placed 1).1

/-- At the shared slope, a leader reaches the column of its key before the key. -/
private theorem slant_le {runY : ℚ} {placed : List (Point × ℚ)} {a : Point × ℚ} (ha : a ∈ placed)
    (hkey : runY < a.1.2) : runY + |a.1.1 - a.2| / sharedSlope runY placed ≤ a.1.2 := by
  have h₁ := one_le_sharedSlope runY placed
  have h₂ := (le_foldl_max (fun a : Point × ℚ ↦ |a.1.1 - a.2| / (a.1.2 - runY)) placed 1).2 a ha
  change _ ≤ sharedSlope runY placed at h₂
  rw [div_le_iff₀ (by linarith)] at h₂
  have : |a.1.1 - a.2| / sharedSlope runY placed ≤ a.1.2 - runY := by
    rw [div_le_iff₀ (by linarith)]
    linarith
  linarith

private theorem lt_of_mem_cardOffsets {apart : ℚ} (h : 0 < apart) {lanes : List Lane} {first : ℚ} :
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

private theorem length_cardOffsets (apart first : ℚ) (lanes : List Lane) :
    (cardOffsets apart first lanes).length = lanes.length := by
  induction lanes generalizing first with
  | nil => rfl
  | cons a lanes ih =>
    cases lanes with
    | nil => rfl
    | cons b lanes => simp [cardOffsets, ih]

namespace Board

variable (b : Board)

/-! ### The three groups of keys -/

/-- What the layout needs of the measurements. -/
structure Valid : Prop where
  width_nonneg : 0 ≤ b.width
  runY_neg : b.runY < 0
  bottom_le : ∀ lane, b.bottom lane ≤ b.runY
  apart_pos : 0 < b.apart
  stub_le : stub ≤ b.sideGap
  sideSlope_pos : 0 < b.sideSlope
  cardHeight_nonneg : 0 ≤ b.cardHeight
  pitch_pos : 0 < b.pitch

variable {b} {keys : List Point} {lanes : List Lane}

private theorem mem_placedAbove {a : Point × ℚ} (h : a ∈ b.placedAbove keys lanes) :
    a.1 ∈ keys ∧ a.1.2 ≤ b.lastAbove := by
  have := (List.mem_insertionSort _).1 (List.of_mem_zip h).1
  simpa using this

/-- The leaders above the board do not cross. -/
private theorem pairwise_above (hb : b.Valid) (hkeys : ∀ k ∈ keys, 0 ≤ k.2) :
    (b.above keys lanes).Pairwise fun a a' ↦ ¬ RoutesCross a.2 a'.2 := by
  have hslant (a) (ha : a ∈ b.placedAbove keys lanes) := slant_le (runY := b.runY) ha
    (hb.runY_neg.trans_le (hkeys _ (mem_placedAbove ha).1))
  have hslope := one_le_sharedSlope b.runY (b.placedAbove keys lanes)
  have hplaced : (b.placedAbove keys lanes).Pairwise fun a a' ↦ a.1.1 ≤ a'.1.1 ∧ a.2 < a'.2 := by
    have h₁ := List.pairwise_iff_getElem.1 (List.pairwise_insertionSort
      (fun p q : Point ↦ p.1 ≤ q.1) (keys.filter fun k ↦ k.2 ≤ b.lastAbove))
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
  exact not_routesCross_leaderAbove (by linarith) (hb.bottom_le _) (hb.bottom_le _) h₂ h₁
    (hslant _ (List.getElem_mem _)) (hslant _ (List.getElem_mem _))

/-- The leaders above the board end at the last row of keys with cards there. -/
private theorem above_le (hb : b.Valid) (hkeys : ∀ k ∈ keys, 0 ≤ k.2) {a : Point × List Point}
    (ha : a ∈ b.above keys lanes) : ∀ p ∈ a.2, p.2 ≤ b.lastAbove := by
  simp only [above, List.mem_map] at ha
  obtain ⟨⟨c, lane⟩, hc, rfl⟩ := ha
  have hc := (List.of_mem_zip hc).1
  obtain ⟨hkey, hle⟩ := mem_placedAbove hc
  have hrun := hb.runY_neg.trans_le (hkeys _ hkey)
  have := slant_le hc hrun
  have := hb.bottom_le lane
  intro p hp
  simp only [leaderAbove, List.mem_cons, List.not_mem_nil, or_false] at hp
  rcases hp with rfl | rfl | rfl | rfl <;> linarith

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
    have hlen : (b.placedAbove keys lanes).length = lanes.length := by
      simp [placedAbove, length_spreadAt, length_cardOffsets, hlanes]
    have : (b.above keys lanes).map Prod.fst = (b.placedAbove keys lanes).map Prod.fst := by
      simp only [above, List.map_map]
      rw [← List.map_fst_zip (l₁ := b.placedAbove keys lanes) (l₂ := lanes) hlen.le,
        List.map_map]
      rw [List.map_fst_zip hlen.le]
      rfl
    rw [this, placedAbove, List.map_fst_zip (by
      simp [length_spreadAt, length_cardOffsets, hlanes])]
    exact List.perm_insertionSort _ _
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
