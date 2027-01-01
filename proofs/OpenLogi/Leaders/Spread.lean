module

public import OpenLogi.Leaders.Uncross
public import Mathlib.Algebra.BigOperators.Group.List.Basic
public import Mathlib.Algebra.Order.BigOperators.Group.List

/-!
# Card positions: as close as possible

`spread_at_offsets` in `crates/openlogi-desktop/src/ui/callouts.rs` moves cards that would overlap
apart. `spreadAt_optimal` shows what the comment of `spread_in_order` claims: of all positions with
the same least distances and the same bounds, these have the smallest sum of squared distances from
the places that the cards would like. Every other choice has a larger sum. `spreadAt_allowed` shows
that the positions themselves keep the distances and the bounds when the cards fit.

The algorithm merges neighbours that would overlap into groups. In a group, the cards on the left
want to be further right on average than the whole group (`Block`), so pulling the group apart does
not help.
-/

@[expose] public section

namespace OpenLogi.Leaders

/-- The sum of the squared distances between two lists. -/
def cost (xs ys : List ℚ) : ℚ := (List.zipWith (fun x y ↦ (x - y) ^ 2) xs ys).sum

/-- The positions keep the least distances and the bounds. A card with its offset taken away is its
start: the starts must not fall. -/
structure Allowed (offsets : List ℚ) (lo hi : ℚ) (positions : List ℚ) : Prop where
  length_eq : positions.length = offsets.length
  /-- Every card keeps the distance between the offsets from the cards before it. -/
  apart : (List.zipWith (· - ·) positions offsets).Pairwise (· ≤ ·)
  /-- The first card is at `lo` or after it. -/
  lower : ∀ s ∈ List.zipWith (· - ·) positions offsets, lo ≤ s
  /-- The last card is at `hi` or before it. -/
  upper : ∀ s ∈ List.zipWith (· - ·) positions offsets, s ≤ hi - offsets.getLastD 0

/-! ### One group -/

/-- `xs` are the starts that the cards of the group `g` would like. No first part of them wants to
be further left on average than the whole group. -/
private structure Block (g : Group) (xs : List ℚ) : Prop where
  count_eq : g.count = xs.length
  sum_eq : g.sum = xs.sum
  pos : 0 < g.count
  first : ∀ ys zs, xs = ys ++ zs → g.mean * ys.length ≤ ys.sum

private theorem Group.mean_mul {g : Group} (h : 0 < g.count) : g.mean * g.count = g.sum :=
  div_mul_cancel₀ _ (by exact_mod_cast h.ne')

private theorem Block.sum_mean {g : Group} {xs : List ℚ} (h : Block g xs) :
    xs.sum = g.mean * xs.length := by
  rw [← h.sum_eq, ← h.count_eq, Group.mean_mul h.pos]

private theorem Block.single (x : ℚ) : Block ⟨x, 1⟩ [x] where
  count_eq := rfl
  sum_eq := by simp
  pos := one_pos
  first ys zs h := by
    rcases ys with _ | ⟨y, ys⟩
    · simp
    · obtain ⟨rfl, h'⟩ := List.cons_eq_cons.1 h
      obtain ⟨rfl, -⟩ := List.append_eq_nil_iff.1 h'.symm
      simp [Group.mean]

/-- Two groups that would overlap make one group. -/
private theorem Block.merge {g g' : Group} {xs xs' : List ℚ} (h : Block g xs) (h' : Block g' xs')
    (hlt : g'.mean < g.mean) : Block ⟨g.sum + g'.sum, g.count + g'.count⟩ (xs ++ xs') := by
  set merged : Group := ⟨g.sum + g'.sum, g.count + g'.count⟩ with hmerged
  have hpos : 0 < merged.count := Nat.add_pos_left h.pos _
  have hn : (0 : ℚ) < g.count := by exact_mod_cast h.pos
  have hn' : (0 : ℚ) < g'.count := by exact_mod_cast h'.pos
  have hsum : merged.mean * (g.count + g'.count) = g.mean * g.count + g'.mean * g'.count := by
    rw [Group.mean_mul h.pos, Group.mean_mul h'.pos]
    exact_mod_cast Group.mean_mul hpos
  have hle : merged.mean ≤ g.mean := by nlinarith
  have hmean : g'.mean ≤ merged.mean := by nlinarith
  refine ⟨by simp [hmerged, h.count_eq, h'.count_eq], by simp [hmerged, h.sum_eq, h'.sum_eq], hpos,
    fun ys zs heq ↦ ?_⟩
  rcases List.append_eq_append_iff.1 heq with ⟨as, rfl, rfl⟩ | ⟨as, rfl, rfl⟩
  · have has := h'.first as zs rfl
    have hlen : (as.length : ℚ) ≤ g'.count := by
      rw [h'.count_eq, List.length_append]
      exact_mod_cast Nat.le_add_right _ _
    rw [List.sum_append, List.length_append, Nat.cast_add, h.sum_mean, ← h.count_eq]
    nlinarith [mul_nonneg (sub_nonneg.2 hmean) (sub_nonneg.2 hlen)]
  · have hys := h.first ys as rfl
    have : (0 : ℚ) ≤ ys.length := Nat.cast_nonneg _
    nlinarith

/-- Summation by parts: where no first part of `ds` has a negative sum, rising weights up to `u`
give no more than the weight `u` everywhere. -/
private theorem sum_mul_le {ds ws : List ℚ} {u : ℚ} (hlen : ws.length = ds.length)
    (hds : ∀ ys zs, ds = ys ++ zs → 0 ≤ ys.sum) (hws : ws.Pairwise (· ≤ ·))
    (hu : ∀ w ∈ ws, w ≤ u) : (List.zipWith (· * ·) ds ws).sum ≤ ds.sum * u := by
  induction ds using List.reverseRecOn generalizing ws u with
  | nil => simp
  | append_singleton ds d ih =>
    rcases List.eq_nil_or_concat ws with rfl | ⟨ws, w, rfl⟩
    · simp at hlen
    rw [List.concat_eq_append] at hlen hws hu ⊢
    have hlen' : ws.length = ds.length := by simpa using hlen
    obtain ⟨hws', -, hw⟩ := List.pairwise_append.1 hws
    have := ih hlen' (fun ys zs h ↦ hds ys (zs ++ [d]) (by rw [h, List.append_assoc])) hws'
      fun v hv ↦ hw v hv w (List.mem_singleton_self w)
    have htotal := hds (ds ++ [d]) [] (List.append_nil _).symm
    rw [List.zipWith_append hlen'.symm]
    simp only [List.zipWith_cons_cons, List.zipWith_nil_left, List.sum_append, List.sum_singleton]
      at htotal ⊢
    nlinarith [hu w (by simp)]

/-- How the cost of `ws` compares with the cost of one start `c` for all cards. -/
private theorem cost_replicate (m c : ℚ) {xs ws : List ℚ} (hlen : ws.length = xs.length) :
    cost xs ws = cost xs (List.replicate xs.length c) + cost (List.replicate xs.length c) ws -
      2 * (List.zipWith (· * ·) (xs.map (· - m)) ws).sum + 2 * c * (xs.sum - m * xs.length) -
      2 * ((m - c) * (ws.sum - c * ws.length)) := by
  induction xs generalizing ws with
  | nil =>
    obtain rfl := List.length_eq_zero_iff.1 hlen
    simp [cost]
  | cons x xs ih =>
    rcases ws with _ | ⟨w, ws⟩
    · simp at hlen
    have := ih (ws := ws) (by simpa using hlen)
    simp only [cost, List.length_cons, List.replicate_succ, List.zipWith_cons_cons, List.sum_cons,
      List.map_cons, Nat.cast_add, Nat.cast_one] at this ⊢
    linear_combination this

/-- The best single start within the bounds beats every other choice for the group. -/
private theorem Block.cost_le {g : Group} {xs ws : List ℚ} {first last : ℚ} (h : Block g xs)
    (hbounds : first ≤ last) (hlen : ws.length = xs.length) (hws : ws.Pairwise (· ≤ ·))
    (hlo : ∀ w ∈ ws, first ≤ w) (hhi : ∀ w ∈ ws, w ≤ last) :
    let starts := List.replicate g.count (max first (min g.mean last))
    cost xs starts + cost starts ws ≤ cost xs ws := by
  intro starts
  have hsub : ∀ ys : List ℚ, (ys.map (· - g.mean)).sum = ys.sum - g.mean * ys.length := by
    intro ys
    induction ys with
    | nil => simp
    | cons y ys ih =>
      simp only [List.map_cons, List.sum_cons, List.length_cons, Nat.cast_add, Nat.cast_one, ih]
      ring
  have hzero : xs.sum - g.mean * xs.length = 0 := sub_eq_zero.2 h.sum_mean
  have hparts := sum_mul_le (ds := xs.map (· - g.mean)) (ws := ws) (u := last) (by simpa using hlen)
    (fun ys zs hys ↦ by
      obtain ⟨as, bs, rfl, rfl, rfl⟩ := List.map_eq_append_iff.1 hys
      rw [hsub]
      exact sub_nonneg.2 (h.first as bs rfl)) hws hhi
  rw [hsub, hzero, zero_mul] at hparts
  have hsumlo : first * ws.length ≤ ws.sum := by
    simpa [mul_comm] using List.length_nsmul_le_sum ws first hlo
  have hsumhi : ws.sum ≤ last * ws.length := by
    simpa [mul_comm] using List.sum_le_length_nsmul ws last hhi
  have hclamp : (g.mean - max first (min g.mean last)) *
      (ws.sum - max first (min g.mean last) * ws.length) ≤ 0 := by
    rcases le_total g.mean last with hm | hm
    · rcases le_total first g.mean with hf | hf
      · simp [hm, hf]
      · rw [min_eq_left hm, max_eq_left hf]
        nlinarith
    · rw [min_eq_right hm, max_eq_right hbounds]
      nlinarith
  have := cost_replicate g.mean (max first (min g.mean last)) hlen
  rw [hzero, mul_zero, ← h.count_eq] at this
  linarith

/-! ### All groups -/

/-- The groups, last one first, cover the starts `xs` that the cards would like. -/
private inductive Blocks : List Group → List ℚ → Prop
  | nil : Blocks [] []
  | cons {g : Group} {groups : List Group} {xs ys : List ℚ} :
      Block g xs → Blocks groups ys → Blocks (g :: groups) (ys ++ xs)

private theorem Blocks.push {groups : List Group} {ys : List ℚ} (h : Blocks groups ys) {g : Group}
    {xs : List ℚ} (hg : Block g xs) : Blocks (pushGroup groups g) (ys ++ xs) := by
  induction h generalizing g xs with
  | nil => exact .cons hg .nil
  | cons hlast hgroups ih =>
    rw [pushGroup]
    split_ifs with hle
    · exact .cons hg (.cons hlast hgroups)
    · rw [List.append_assoc]
      exact ih (hlast.merge hg (not_le.1 hle))

private theorem Blocks.foldl {groups : List Group} {ys : List ℚ} (h : Blocks groups ys)
    (xs : List ℚ) :
    Blocks ((xs.map fun x ↦ (⟨x, 1⟩ : Group)).foldl pushGroup groups) (ys ++ xs) := by
  induction xs generalizing groups ys with
  | nil => simpa using h
  | cons x xs ih =>
    rw [List.map_cons, List.foldl_cons, List.append_cons]
    exact ih (h.push (.single x))

private theorem cost_append {xs xs' ys ys' : List ℚ} (h : xs.length = ys.length) :
    cost (xs ++ xs') (ys ++ ys') = cost xs ys + cost xs' ys' := by
  rw [cost, List.zipWith_append h, List.sum_append, cost, cost]

private theorem Blocks.cost_le {groups : List Group} {xs : List ℚ} (h : Blocks groups xs)
    {ws : List ℚ} {first last : ℚ} (hbounds : first ≤ last) (hlen : ws.length = xs.length)
    (hws : ws.Pairwise (· ≤ ·)) (hlo : ∀ w ∈ ws, first ≤ w) (hhi : ∀ w ∈ ws, w ≤ last) :
    let starts := groups.reverse.flatMap fun g ↦
      List.replicate g.count (max first (min g.mean last))
    starts.length = xs.length ∧ cost xs starts + cost starts ws ≤ cost xs ws := by
  induction h generalizing ws with
  | nil => simp [cost]
  | @cons g groups xs ys hg _ ih =>
    obtain ⟨vs, us, rfl, hvs⟩ : ∃ vs us, ws = vs ++ us ∧ vs.length = ys.length :=
      ⟨ws.take ys.length, ws.drop ys.length, (List.take_append_drop _ _).symm, by
        simp [hlen]⟩
    have hus : us.length = xs.length := by simpa [hvs] using hlen
    obtain ⟨hpv, hpu, -⟩ := List.pairwise_append.1 hws
    obtain ⟨hlen', hle⟩ := ih hvs hpv (fun w hw ↦ hlo w (by simp [hw]))
      fun w hw ↦ hhi w (by simp [hw])
    have hle' := hg.cost_le hbounds hus hpu (fun w hw ↦ hlo w (by simp [hw]))
      fun w hw ↦ hhi w (by simp [hw])
    simp only [List.reverse_cons, List.flatMap_append, List.flatMap_cons, List.flatMap_nil,
      List.append_nil] at hle' ⊢
    refine ⟨by simp only [List.length_append, hlen', List.length_replicate, hg.count_eq], ?_⟩
    rw [cost_append hlen'.symm, cost_append (hlen'.trans hvs.symm), cost_append hvs.symm]
    linarith

/-! ### Positions -/

private theorem cost_sub {xs ys offsets : List ℚ} (hx : xs.length = offsets.length)
    (hy : ys.length = offsets.length) :
    cost (List.zipWith (· - ·) xs offsets) (List.zipWith (· - ·) ys offsets) = cost xs ys := by
  induction offsets generalizing xs ys with
  | nil =>
    obtain rfl := List.length_eq_zero_iff.1 hx
    simp [cost]
  | cons o offsets ih =>
    rcases xs with _ | ⟨x, xs⟩
    · simp at hx
    rcases ys with _ | ⟨y, ys⟩
    · simp at hy
    have := ih (xs := xs) (ys := ys) (by simpa using hx) (by simpa using hy)
    simp only [cost, List.zipWith_cons_cons, List.sum_cons] at this ⊢
    rw [this, sub_sub_sub_cancel_right]

private theorem zipWith_add_sub {xs offsets : List ℚ} (h : xs.length = offsets.length) :
    List.zipWith (· - ·) (List.zipWith (· + ·) xs offsets) offsets = xs := by
  induction offsets generalizing xs with
  | nil =>
    obtain rfl := List.length_eq_zero_iff.1 h
    rfl
  | cons o offsets ih =>
    rcases xs with _ | ⟨x, xs⟩
    · simp at h
    simp [ih (xs := xs) (by simpa using h)]

/-- What `spreadAt` does when the cards fit: every card gets a start within the bounds, and the
starts are the best ones for the starts that the cards would like. -/
private theorem spreadAt_starts {ideal offsets : List ℚ} (hlen : ideal.length = offsets.length)
    {lo hi : ℚ} (hfit : lo ≤ hi - offsets.getLastD 0) :
    ∃ starts : List ℚ, spreadAt ideal offsets lo hi = List.zipWith (· + ·) starts offsets ∧
      starts.length = offsets.length ∧
      (∀ s ∈ starts, lo ≤ s ∧ s ≤ hi - offsets.getLastD 0) ∧
      ∀ ws : List ℚ, ws.length = offsets.length → ws.Pairwise (· ≤ ·) → (∀ w ∈ ws, lo ≤ w) →
        (∀ w ∈ ws, w ≤ hi - offsets.getLastD 0) →
        cost (List.zipWith (· - ·) ideal offsets) starts + cost starts ws ≤
          cost (List.zipWith (· - ·) ideal offsets) ws := by
  have hblocks := Blocks.nil.foldl (List.zipWith (· - ·) ideal offsets)
  rw [List.map_zipWith, List.nil_append] at hblocks
  have hlength : (List.zipWith (· - ·) ideal offsets).length = offsets.length := by simp [hlen]
  refine ⟨_, by simp only [spreadAt, ite_eq_left hfit], ?_, fun s hs ↦ ?_, fun ws h hp hlo hhi ↦
    (hblocks.cost_le hfit (h.trans hlength.symm) hp hlo hhi).2⟩
  · exact (hblocks.cost_le (ws := List.replicate _ lo) hfit List.length_replicate
      (List.pairwise_replicate.2 (Or.inr le_rfl)) (fun w hw ↦ (List.eq_of_mem_replicate hw).ge)
      fun w hw ↦ (List.eq_of_mem_replicate hw).trans_le hfit).1.trans hlength
  · obtain ⟨g, -, hg⟩ := List.mem_flatMap.1 hs
    rw [List.eq_of_mem_replicate hg]
    exact ⟨le_max_left _ _, max_le hfit (min_le_right _ _)⟩

/-- When the cards fit, `spreadAt` keeps the least distances and the bounds. -/
theorem spreadAt_allowed {ideal offsets : List ℚ} (hlen : ideal.length = offsets.length)
    {lo hi : ℚ} (hfit : lo ≤ hi - offsets.getLastD 0) :
    Allowed offsets lo hi (spreadAt ideal offsets lo hi) := by
  obtain ⟨starts, heq, hlength, hbounds, -⟩ := spreadAt_starts hlen hfit
  refine ⟨by rw [length_spreadAt, hlen, min_self],
    List.pairwise_iff_getElem.2 fun i j _ hj hij ↦ ?_, ?_, ?_⟩
  · simp only [List.length_zipWith, lt_min_iff] at hj
    simp only [List.getElem_zipWith]
    linarith [spreadAt_gap ideal offsets lo hi hij hj.1]
  · rw [heq, zipWith_add_sub hlength]
    exact fun s hs ↦ (hbounds s hs).1
  · rw [heq, zipWith_add_sub hlength]
    exact fun s hs ↦ (hbounds s hs).2

/-- No allowed positions are closer to the places that the cards would like. Every other choice is
worse, by at least the sum of its squared distances from this one. -/
theorem spreadAt_optimal {ideal offsets : List ℚ} (hlen : ideal.length = offsets.length)
    {lo hi : ℚ} {positions : List ℚ} (h : Allowed offsets lo hi positions) :
    cost ideal (spreadAt ideal offsets lo hi) + cost (spreadAt ideal offsets lo hi) positions ≤
      cost ideal positions := by
  have hstarts : (List.zipWith (· - ·) positions offsets).length = offsets.length := by
    simp [h.length_eq]
  rcases hcases : List.zipWith (· - ·) positions offsets with _ | ⟨s, _⟩
  · obtain rfl : offsets = [] := by simpa [hcases, eq_comm] using hstarts
    obtain rfl := List.length_eq_zero_iff.1 hlen
    simp [cost, spreadAt]
  have hs : s ∈ List.zipWith (· - ·) positions offsets := by simp [hcases]
  obtain ⟨starts, heq, hlength, -, hbest⟩ :=
    spreadAt_starts hlen ((h.lower s hs).trans (h.upper s hs))
  have := hbest _ hstarts h.apart h.lower h.upper
  have hspread : (spreadAt ideal offsets lo hi).length = offsets.length := by
    rw [length_spreadAt, hlen, min_self]
  rwa [← zipWith_add_sub hlength, ← heq, cost_sub hlen hspread, cost_sub hspread h.length_eq,
    cost_sub hlen h.length_eq] at this

end OpenLogi.Leaders
