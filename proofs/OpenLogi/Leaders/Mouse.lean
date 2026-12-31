module

public import OpenLogi.Leaders.Uncross

/-!
# Mouse label leaders: no crossing

For any number of controls anywhere on the mouse, `uncrossed_placeSide` shows that no two leaders on
one side cross, and `perm_placeSide` that every control gets one card.
-/

@[expose] public section

namespace OpenLogi.Leaders

/-- No two leaders on a side of the mouse cross, up to cards at any distance of at least `stub` from
the silhouette. -/
theorem uncrossed_placeSide {inset : ℚ} (hinset : stub ≤ inset) {grouped byHeight : List Point}
    (hgrouped : ∀ s ∈ grouped, 0 ≤ s.1) (hbyHeight : ∀ s ∈ byHeight, 0 ≤ s.1) {spacing : ℚ}
    (hspacing : 0 < spacing) (lo hi : ℚ) :
    Uncrossed inset (placeSide grouped byHeight spacing lo hi) := by
  simp only [placeSide]
  split_ifs with h
  · exact h.imp_of_mem fun ha hb hab ↦ not_routesCross_of_stub hinset
      (hgrouped _ (List.of_mem_zip ha).1) (hgrouped _ (List.of_mem_zip hb).1) hab
  · refine uncrossed_uncross hinset (fun a ha ↦ hbyHeight _ (List.of_mem_zip ha).1) ?_
    rw [List.map_snd_zip (by simp [length_spread])]
    exact pairwise_spread _ _ _ hspacing

/-- Every control gets one card. -/
theorem perm_placeSide {grouped byHeight : List Point} (h : grouped.Perm byHeight)
    (spacing lo hi : ℚ) :
    ((placeSide grouped byHeight spacing lo hi).map Prod.fst).Perm byHeight := by
  have hzip (order : List Point) :
      (order.zip (spread (order.map Prod.snd) spacing lo hi)).map Prod.fst = order :=
    List.map_fst_zip (by simp [length_spread])
  simp only [placeSide]
  split_ifs
  · rwa [hzip]
  · exact (perm_uncross _).1.trans (.of_eq (hzip byHeight))

end OpenLogi.Leaders
