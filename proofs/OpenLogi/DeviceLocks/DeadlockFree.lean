module

public import OpenLogi.DeviceLocks.Model
public import Mathlib.Order.Prod.Lex.Basic
public import Mathlib.Order.WellFounded

/-!
# Device access locks: no deadlock

For any number of devices, transports, and requests, in every state that the agent can reach:

* `no_wait_cycle`: no request waits, directly or through others, for itself;
* `deadlock_free`: behind every request that waits there is one not blocked by a modelled lock.

Neither statement implies native I/O termination. A lock-runnable request can still be waiting
inside a native write, retaining its lease and delaying an exclusive request on the same device.

The proof ranks the locks. A request takes locks only in rising rank: slot, then the turns that come
before the lease, lease, setting turn, transport turn. Where two requests wait at the same rank, the
later one waits for the earlier one, or a shared lease waits for an exclusive request.
-/

@[expose] public section

namespace OpenLogi.DeviceLocks

variable {Device Transport : Type*}

/-- The rank of the lock that a step takes. A step that never waits ranks above every lock. -/
def Op.rank : Op Device Transport → ℕ
  | .awaitSlot _ _ => 0
  | .lock (.lighting _) | .lock (.disabledKeys _) | .lock (.microphone _ _) => 1
  | .share _ | .own _ => 2
  | .lock (.setting _ _) => 3
  | .lock (.transport _) => 4
  | .unlock _ => 5

/-- The remaining steps take locks only above the ones that the request holds at that point. -/
def Ascending (mutexes : Set (Mutex Device Transport)) (leases : Set Device) :
    List (Op Device Transport) → Prop
  | [] => True
  | op :: rest =>
    (∀ m ∈ mutexes, (Op.lock m).rank < op.rank) ∧ (leases.Nonempty → 2 < op.rank) ∧
      Ascending (op.mutexesAfter mutexes) (op.leasesAfter leases) rest

/-- What holds for every active request at all times. -/
structure Active.Valid (a : Active Device Transport) : Prop where
  /-- The request respects the ranks. -/
  ascending : Ascending a.mutexes a.leases a.todo
  /-- An exclusive request waits only for its exclusive lease. -/
  claims : a.request.claims.Nonempty → ∀ op ∈ a.todo, ∃ ds, op = .own ds

private theorem lock_rank_lt (m : Mutex Device Transport) : (Op.lock m).rank < 5 := by
  cases m <;> simp [Op.rank]

private theorem ascending_writes (transport : Device → Transport) (d : Device)
    (leases : Set Device) (writes : List (Option NewestWins)) :
    Ascending (∅ : Set (Mutex Device Transport)) leases
      (writes.flatMap (Request.writeSteps transport d)) := by
  induction writes with
  | nil => simp [Ascending]
  | cons w writes ih =>
    have hset (m : Mutex Device Transport) : (insert m ∅ \ {m} : Set _) = ∅ := by simp
    cases w with
    | none =>
      simp only [List.flatMap_cons, Request.writeSteps, List.cons_append, List.nil_append,
        Ascending, Op.mutexesAfter, Op.leasesAfter, hset]
      simp [Op.rank, ih]
    | some s =>
      have hset' : (insert (.transport (transport d)) (insert (.setting s d) ∅) \
          {.transport (transport d)} : Set (Mutex Device Transport)) = insert (.setting s d) ∅ := by
        ext m
        simp only [Set.mem_sdiff, Set.mem_insert_iff, Set.mem_empty_iff_false, or_false,
          Set.mem_singleton_iff]
        constructor
        · rintro ⟨rfl | rfl, h⟩ <;> simp_all
        · rintro rfl
          simp
      simp only [List.flatMap_cons, Request.writeSteps, List.cons_append, List.nil_append,
        Ascending, Op.mutexesAfter, Op.leasesAfter, hset', hset]
      simp [Op.rank, ih]

theorem Active.valid_start (transport : Device → Transport) (r : Request Device) :
    (Active.start transport r).Valid := by
  constructor
  · cases r with
    | leased d writes =>
      exact ⟨by simp [Active.start], by simp [Active.start, Request.initialLeases],
        ascending_writes transport d _ writes⟩
    | _ =>
      simp [Active.start, Request.steps, Request.initialLeases, Ascending, Op.rank,
        Op.mutexesAfter, Op.leasesAfter]
  · cases r <;> simp [Active.start, Request.steps, Request.claims]

theorem Active.Valid.take {a : Active Device Transport} {op rest} (h : a.Valid)
    (htodo : a.todo = op :: rest) : (a.take op rest).Valid := by
  have hasc := h.ascending
  rw [htodo, Ascending] at hasc
  exact ⟨hasc.2.2, fun hc o ho ↦ h.claims hc o (htodo ▸ List.mem_cons_of_mem _ ho)⟩

/-- Every request in a reachable state is valid. -/
theorem Reachable.valid {transport : Device → Transport} {s : State Device Transport}
    (h : Reachable transport s) {i : ℕ} {a : Active Device Transport} (ha : s.active i = some a) :
    a.Valid := by
  induction h generalizing i a with
  | refl => simp [State.empty] at ha
  | tail _ hstep ih =>
    cases hstep with
    | arrive r _ =>
      simp only [State.set, Function.update_apply] at ha
      split_ifs at ha with h
      · exact Option.some.inj ha ▸ Active.valid_start transport r
      · exact ih ha
    | advance hb htodo _ =>
      simp only [State.set, Function.update_apply] at ha
      split_ifs at ha with h
      · exact Option.some.inj ha ▸ (ih hb).take htodo
      · exact ih ha
    | leave =>
      simp only [State.set, Function.update_apply] at ha
      split_ifs at ha with h
      exact ih ha
    | restart hb _ =>
      simp only [State.set, Function.update_apply] at ha
      split_ifs at ha with h
      · exact Option.some.inj ha ▸ Active.valid_start transport _
      · exact ih ha

/-- Whether the step waits for a shared lease. -/
def Op.shareFlag : Op Device Transport → ℕ
  | .share _ => 1
  | _ => 0

/-- How far request `i` is from running: it falls along every wait. -/
def State.depth (s : State Device Transport) (i : ℕ) : ℕ ×ₗ ℕ ×ₗ ℕ :=
  match s.active i with
  | some { todo := op :: _, .. } => toLex (5 - op.rank, toLex (op.shareFlag, i))
  | _ => toLex (0, toLex (0, 0))

private theorem depth_lt_of_rank_lt {s : State Device Transport} {i j : ℕ}
    {a b : Active Device Transport} {op rest} (ha : s.active i = some a)
    (htodo : a.todo = op :: rest) (hb : s.active j = some b) (hop : op.rank < 5)
    (h : ∀ op' rest', b.todo = op' :: rest' → op.rank < op'.rank) : s.depth j < s.depth i := by
  obtain ⟨_, _, _, _⟩ := a
  obtain ⟨_, _, _, todo⟩ := b
  subst htodo
  simp only [State.depth, ha, hb]
  cases todo with
  | nil =>
    refine Prod.Lex.toLex_lt_toLex.2 (Or.inl ?_)
    simp only
    omega
  | cons op' rest' =>
    have := h op' rest' rfl
    refine Prod.Lex.toLex_lt_toLex.2 (Or.inl ?_)
    simp only
    omega

private theorem depth_lt_of_order {s : State Device Transport} {i j : ℕ}
    {a b : Active Device Transport} {op rest} (ha : s.active i = some a)
    (htodo : a.todo = op :: rest) (hb : s.active j = some b) (hop : op.rank < 5)
    (h : ∀ op' rest', b.todo = op' :: rest' → op.rank < op'.rank ∨ op.rank = op'.rank ∧
      (op'.shareFlag < op.shareFlag ∨ op'.shareFlag = op.shareFlag ∧ j < i)) :
    s.depth j < s.depth i := by
  by_cases hlt : ∀ op' rest', b.todo = op' :: rest' → op.rank < op'.rank
  · exact depth_lt_of_rank_lt ha htodo hb hop hlt
  · push Not at hlt
    obtain ⟨op', rest', htodo', hle⟩ := hlt
    obtain h | ⟨hrank, hsame⟩ := h op' rest' htodo'
    · omega
    obtain ⟨_, _, _, _⟩ := a
    obtain ⟨_, _, _, _⟩ := b
    subst htodo htodo'
    simp only [State.depth, ha, hb, hrank]
    exact Prod.Lex.toLex_lt_toLex.2 (Or.inr ⟨rfl, Prod.Lex.toLex_lt_toLex.2 hsame⟩)

/-- Every wait leads to a request that is closer to running. -/
theorem State.WaitsFor.depth_lt {transport : Device → Transport} {s : State Device Transport}
    (hs : Reachable transport s) {i j : ℕ} (h : s.WaitsFor i j) : s.depth j < s.depth i := by
  obtain ⟨a, op, rest, b, ha, htodo, hb, hblocks⟩ := h
  have hvalid := hs.valid hb
  -- The next step of `j`, if `j` holds a lock of rank `r`, ranks above `r`.
  have holds {op' rest'} (h' : b.todo = op' :: rest') :
      (∀ m ∈ b.mutexes, (Op.lock m).rank < op'.rank) ∧ (b.leases.Nonempty → 2 < op'.rank) := by
    have := hvalid.ascending
    rw [h', Ascending] at this
    exact ⟨this.1, this.2.1⟩
  have claimed (hc : b.request.claims.Nonempty) {op' rest'} (h' : b.todo = op' :: rest') :
      ∃ ds, op' = .own ds :=
    hvalid.claims hc op' (h' ▸ List.mem_cons_self)
  cases op with
  | awaitSlot q d =>
    refine depth_lt_of_order ha htodo hb (by simp [Op.rank]) fun op' _ _ ↦ ?_
    rcases Nat.eq_zero_or_pos op'.rank with h0 | hpos
    · refine Or.inr ⟨h0.symm, Or.inr ⟨?_, hblocks.1⟩⟩
      cases op' <;> simp_all [Op.rank, Op.shareFlag]
    · exact Or.inl hpos
  | lock m =>
    exact depth_lt_of_rank_lt ha htodo hb (lock_rank_lt m) fun _ _ h' ↦ (holds h').1 m hblocks
  | unlock m => exact hblocks.elim
  | share d =>
    refine depth_lt_of_order ha htodo hb (by simp [Op.rank]) fun op' _ h' ↦ ?_
    obtain ⟨ds, rfl⟩ := claimed ⟨d, hblocks⟩ h'
    simp [Op.rank, Op.shareFlag]
  | own ds =>
    refine depth_lt_of_order ha htodo hb (by simp [Op.rank]) fun op' _ h' ↦ ?_
    rcases hblocks with ⟨hlt, hc⟩ | hl
    · obtain ⟨ds, rfl⟩ := claimed (hc.mono Set.inter_subset_right) h'
      simp [Op.rank, Op.shareFlag, hlt]
    · exact Or.inl ((holds h').2 (hl.mono Set.inter_subset_right))

/-- No request waits, directly or through others, for itself. -/
theorem no_wait_cycle {transport : Device → Transport} {s : State Device Transport}
    (hs : Reachable transport s) (i : ℕ) : ¬ Relation.TransGen s.WaitsFor i i := by
  suffices ∀ j, Relation.TransGen s.WaitsFor i j → s.depth j < s.depth i from
    fun h ↦ (this i h).false
  intro j h
  induction h with
  | single h => exact h.depth_lt hs
  | tail _ h ih => exact (h.depth_lt hs).trans ih

/-- Behind every active request there is one not blocked by any modelled lock. -/
theorem deadlock_free {transport : Device → Transport} {s : State Device Transport}
    (hs : Reachable transport s) {i : ℕ} (hi : (s.active i).isSome) :
    ∃ j, Relation.ReflTransGen s.WaitsFor i j ∧ s.Runs j := by
  induction h : s.depth i using WellFoundedLT.induction generalizing i with
  | ind _ ih =>
    subst h
    by_cases hw : ∃ j, s.WaitsFor i j
    · obtain ⟨j, hj⟩ := hw
      have hsome : (s.active j).isSome := by
        obtain ⟨_, _, _, _, _, _, hb, _⟩ := hj
        simp [hb]
      obtain ⟨k, hjk, hk⟩ := ih _ (hj.depth_lt hs) hsome rfl
      exact ⟨k, .head hj hjk, hk⟩
    · exact ⟨i, .refl, hi, fun j hj ↦ hw ⟨j, hj⟩⟩

end OpenLogi.DeviceLocks
