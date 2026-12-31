module

public import Mathlib.Data.Finset.Card
public import Mathlib.Data.Finset.Lattice.Fold
public import Mathlib.Data.List.Pairwise

/-!
# Setting writes: order

Rust source: `WriteOrder` in `crates/openlogi-agent-core/src/hardware/write_order.rs`, one queue for
each setting and device. `OpenLogi.DeviceLocks` proves that the waits here end; this file proves
what the queues are for.

* `Finished.isTurn_iff`: a request that waits for its slot gets the turn exactly when every earlier
  request is gone, in whatever order they went. `OpenLogi.DeviceLocks` assumes this of `awaitSlot`.
* `NewestWins.written_in_order`: where the newest write wins, an older choice never lands after a
  newer one.
* `NewestWins.device_has_newest`: once no write is left, the device has the newest choice, unless
  the write of that choice failed or was cancelled.

What the model assumes about the Rust code: a write that ended, also by its deadline, changes the
device no more. Disable Keys does not need this, because its worker keeps the turn until the system
is done with the report (`hardware/disable_keys.rs`).
-/

@[expose] public section

namespace OpenLogi.WriteOrder

/-! ### Slots in request order -/

/-- `Finished`. Tickets count from 1. -/
structure Finished where
  /-- Every ticket up to this one is done. -/
  through : ℕ
  /-- The later tickets that are done. -/
  early : Finset ℕ

/-- The loop in `Queue::finish`: takes the tickets that follow `through` out of `early`. -/
def advance (through : ℕ) (early : Finset ℕ) : Finished :=
  if h : through + 1 ∈ early then advance (through + 1) (early.erase (through + 1))
  else ⟨through, early⟩
termination_by early.card
decreasing_by exact Finset.card_erase_lt_of_mem h

/-- `Queue::finish`. -/
def Finished.finish (f : Finished) (n : ℕ) : Finished :=
  if n = f.through + 1 then advance n f.early else ⟨f.through, insert n f.early⟩

/-- `Queue::is_turn_of`. -/
def Finished.IsTurn (f : Finished) (n : ℕ) : Prop := n ≤ f.through + 1

/-- `finish` for the tickets in `order`, last one first. -/
def finished : List ℕ → Finished
  | [] => ⟨0, ∅⟩
  | n :: order => (finished order).finish n

/-- What `Finished` says about the tickets that are done. -/
private structure Finished.Tracks (f : Finished) (done : ℕ → Prop) : Prop where
  mem_iff : ∀ m, done m ↔ 1 ≤ m ∧ m ≤ f.through ∨ m ∈ f.early
  next : f.through + 1 ∉ f.early
  above : ∀ m ∈ f.early, f.through < m

private theorem advance_tracks {through : ℕ} {early : Finset ℕ} {done : ℕ → Prop}
    (h : ∀ m, done m ↔ 1 ≤ m ∧ m ≤ through ∨ m ∈ early) (habove : ∀ m ∈ early, through < m) :
    (advance through early).Tracks done := by
  induction hn : early.card using Nat.strong_induction_on generalizing through early with
  | _ n ih =>
    rw [advance]
    split_ifs with hmem
    · refine ih _ (hn ▸ Finset.card_erase_lt_of_mem hmem) (fun m ↦ ?_) (fun m hm ↦ ?_) rfl
      · rw [h, Finset.mem_erase]
        by_cases hm : m = through + 1
        · subst hm
          simp [hmem]
        · simp only [hm, ne_eq, not_false_eq_true, true_and]
          have : m ≤ through + 1 ↔ m ≤ through := by omega
          rw [this]
      · obtain ⟨hne, hm⟩ := Finset.mem_erase.1 hm
        have := habove m hm
        omega
    · exact ⟨h, hmem, habove⟩

private theorem finished_tracks {order : List ℕ} (hpos : ∀ n ∈ order, 1 ≤ n)
    (hnodup : order.Nodup) : (finished order).Tracks (· ∈ order) := by
  induction order with
  | nil => exact ⟨by simp [finished]; omega, by simp [finished], by simp [finished]⟩
  | cons n order ih =>
    obtain ⟨hn, hpos⟩ := List.forall_mem_cons.1 hpos
    obtain ⟨hnew, hnodup⟩ := List.nodup_cons.1 hnodup
    have h := ih hpos hnodup
    simp only [finished, Finished.finish]
    split_ifs with hnext
    · refine advance_tracks (fun m ↦ ?_) fun m hm ↦ ?_
      · rw [List.mem_cons, h.mem_iff]
        constructor
        · rintro (rfl | h | h)
          exacts [Or.inl ⟨hn, le_rfl⟩, Or.inl ⟨h.1, by omega⟩, Or.inr h]
        · rintro (⟨h₁, h₂⟩ | h)
          · by_cases hm : m = n
            exacts [Or.inl hm, Or.inr (Or.inl ⟨h₁, by omega⟩)]
          · exact Or.inr (Or.inr h)
      · have h₁ := h.above m hm
        have h₂ : m ≠ n := fun h' ↦ h.next (by rwa [← hnext, ← h'])
        omega
    · have hlt : (finished order).through < n := by
        by_contra hle
        exact hnew ((h.mem_iff n).2 (Or.inl ⟨hn, not_lt.1 hle⟩))
      refine ⟨fun m ↦ ?_, ?_, fun m hm ↦ ?_⟩
      · rw [List.mem_cons, h.mem_iff, Finset.mem_insert]
        tauto
      · rw [Finset.mem_insert]
        exact not_or.2 ⟨fun h' ↦ hnext h'.symm, h.next⟩
      · rcases Finset.mem_insert.1 hm with rfl | hm
        exacts [hlt, h.above m hm]

/-- A ticket has the turn exactly when every earlier ticket is done. -/
theorem Finished.isTurn_iff {order : List ℕ} (hpos : ∀ n ∈ order, 1 ≤ n) (hnodup : order.Nodup)
    {n : ℕ} : (finished order).IsTurn n ↔ ∀ m, 1 ≤ m → m < n → m ∈ order := by
  have h := finished_tracks hpos hnodup
  refine ⟨fun hturn m hm hlt ↦ (h.mem_iff m).2 (Or.inl ⟨hm, ?_⟩), fun hall ↦ ?_⟩
  · simp only [IsTurn] at hturn
    omega
  · by_contra hturn
    simp only [IsTurn, not_le] at hturn
    rcases (h.mem_iff _).1 (hall _ (Nat.le_add_left 1 _) hturn) with h' | h'
    · omega
    · exact h.next h'

/-! ### The newest write wins -/

namespace NewestWins

variable {Value : Type*}

/-- One setting of one device. The number of a request is its place in `requests`, from 1. -/
structure State (Value : Type*) where
  /-- The requested values, newest first. -/
  requests : List Value
  /-- The requests that wait for the turn. -/
  waiting : Finset ℕ
  /-- The request that has the turn and writes. -/
  writing : Option ℕ
  /-- The requests whose value reached the device, last one first. -/
  written : List ℕ
  /-- The requests whose write failed, timed out, or was cancelled. -/
  failed : Finset ℕ

namespace State

/-- `State::latest`: the number of the newest request. -/
def latest (s : State Value) : ℕ := s.requests.length

/-- The value of request `n`. -/
def value (s : State Value) (n : ℕ) : Option Value := s.requests.reverse[n - 1]?

/-- What the device has, or `none` before the first write. -/
def device (s : State Value) : Option Value := s.written.head?.bind s.value

end State

/-- What can happen. -/
inductive Step : State Value → State Value → Prop
  /-- `request`: a new choice. -/
  | request (s : State Value) (v : Value) :
      Step s { s with
        requests := v :: s.requests
        waiting := insert (s.latest + 1) s.waiting }
  /-- `write_or`: the newest request gets the turn and starts its write. -/
  | start (s : State Value) (hn : s.latest ∈ s.waiting) (hturn : s.writing = none) :
      Step s { s with waiting := s.waiting.erase s.latest, writing := some s.latest }
  /-- `write_or`: an older request gets the turn and runs `superseded` instead. -/
  | superseded (s : State Value) {n : ℕ} (hn : n ∈ s.waiting) (hold : n ≠ s.latest)
      (hturn : s.writing = none) : Step s { s with waiting := s.waiting.erase n }
  /-- The value of a write reaches the device. -/
  | land (s : State Value) {n : ℕ} (hn : s.writing = some n) (hnew : n ∉ s.written) :
      Step s { s with written := n :: s.written }
  /-- A write ends after its value reached the device. -/
  | done (s : State Value) {n : ℕ} (hn : s.writing = some n) (hdone : n ∈ s.written) :
      Step s { s with writing := none }
  /-- A write fails or misses its deadline, whether or not its value reached the device. -/
  | fail (s : State Value) {n : ℕ} (hn : s.writing = some n) :
      Step s { s with writing := none, failed := insert n s.failed }
  /-- A waiting request is cancelled. -/
  | cancel (s : State Value) {n : ℕ} (hn : n ∈ s.waiting) :
      Step s { s with waiting := s.waiting.erase n, failed := insert n s.failed }

/-- The states that a setting can get into. -/
inductive Reachable : State Value → Prop
  | start : Reachable ⟨[], ∅, none, [], ∅⟩
  | step {s t : State Value} : Reachable s → Step s t → Reachable t

private structure Ok (s : State Value) : Prop where
  waiting_le : ∀ n ∈ s.waiting, 1 ≤ n ∧ n ≤ s.latest
  writing_le : ∀ n ∈ s.writing, 1 ≤ n ∧ n ≤ s.latest
  written_le : ∀ n ∈ s.written, 1 ≤ n ∧ n ≤ s.latest
  sorted : s.written.Pairwise (· > ·)
  writing_new : ∀ n ∈ s.writing, ∀ m ∈ s.written, m ≤ n
  newest : 1 ≤ s.latest → s.latest ∈ s.waiting ∨ s.writing = some s.latest ∨
    s.latest ∈ s.written ∨ s.latest ∈ s.failed

private theorem Reachable.ok {s : State Value} (h : Reachable s) : Ok s := by
  induction h with
  | start => constructor <;> simp [State.latest]
  | @step s t _ hstep h =>
    cases hstep with
    | request v =>
      have hlatest : s.latest ≤ s.latest + 1 := Nat.le_succ _
      refine ⟨fun n hn ↦ ?_, fun n hn ↦ ?_, fun n hn ↦ ?_, h.sorted, h.writing_new, fun _ ↦ ?_⟩
      · rcases Finset.mem_insert.1 hn with rfl | hn
        · exact ⟨Nat.le_add_left 1 _, le_rfl⟩
        · exact ⟨(h.waiting_le n hn).1, (h.waiting_le n hn).2.trans hlatest⟩
      · exact ⟨(h.writing_le n hn).1, (h.writing_le n hn).2.trans hlatest⟩
      · exact ⟨(h.written_le n hn).1, (h.written_le n hn).2.trans hlatest⟩
      · exact Or.inl (Finset.mem_insert_self _ _)
    | start hn hturn =>
      refine ⟨fun n hn' ↦ h.waiting_le n (Finset.mem_of_mem_erase hn'), ?_, h.written_le, h.sorted,
        ?_, fun _ ↦ Or.inr (Or.inl rfl)⟩
      · rintro n ⟨⟩
        exact h.waiting_le _ hn
      · rintro n ⟨⟩ m hm
        exact (h.written_le m hm).2
    | superseded hn hold hturn =>
      refine ⟨fun n hn' ↦ h.waiting_le n (Finset.mem_of_mem_erase hn'), h.writing_le, h.written_le,
        h.sorted, h.writing_new, fun hpos ↦ (h.newest hpos).imp_left fun hw ↦ ?_⟩
      exact Finset.mem_erase.2 ⟨Ne.symm hold, hw⟩
    | @land n hn hnew =>
      refine ⟨h.waiting_le, h.writing_le, List.forall_mem_cons.2 ⟨h.writing_le n hn, h.written_le⟩,
        List.pairwise_cons.2 ⟨fun m hm ↦ ?_, h.sorted⟩, fun k hk ↦ ?_, fun hpos ↦ ?_⟩
      · exact lt_of_le_of_ne (h.writing_new n hn m hm) fun h' ↦ hnew (h' ▸ hm)
      · obtain rfl : n = k := Option.some.inj (hn.symm.trans hk)
        exact List.forall_mem_cons.2 ⟨le_rfl, h.writing_new n hn⟩
      · rcases h.newest hpos with h' | h' | h' | h'
        exacts [Or.inl h', Or.inr (Or.inl h'), Or.inr (Or.inr (Or.inl (List.mem_cons_of_mem _ h'))),
          Or.inr (Or.inr (Or.inr h'))]
    | @done n hn hdone =>
      refine ⟨h.waiting_le, by simp, h.written_le, h.sorted, by simp, fun hpos ↦ ?_⟩
      rcases h.newest hpos with h' | h' | h' | h'
      · exact Or.inl h'
      · obtain rfl : n = s.latest := Option.some.inj (hn.symm.trans h')
        exact Or.inr (Or.inr (Or.inl hdone))
      · exact Or.inr (Or.inr (Or.inl h'))
      · exact Or.inr (Or.inr (Or.inr h'))
    | @fail n hn =>
      refine ⟨h.waiting_le, by simp, h.written_le, h.sorted, by simp, fun hpos ↦ ?_⟩
      rcases h.newest hpos with h' | h' | h' | h'
      · exact Or.inl h'
      · obtain rfl : n = s.latest := Option.some.inj (hn.symm.trans h')
        exact Or.inr (Or.inr (Or.inr (Finset.mem_insert_self _ _)))
      · exact Or.inr (Or.inr (Or.inl h'))
      · exact Or.inr (Or.inr (Or.inr (Finset.mem_insert_of_mem h')))
    | @cancel n hn =>
      refine ⟨fun n hn' ↦ h.waiting_le n (Finset.mem_of_mem_erase hn'), h.writing_le, h.written_le,
        h.sorted, h.writing_new, fun hpos ↦ ?_⟩
      rcases h.newest hpos with h' | h' | h' | h'
      · by_cases hne : s.latest = n
        · exact Or.inr (Or.inr (Or.inr (hne ▸ Finset.mem_insert_self _ _)))
        · exact Or.inl (Finset.mem_erase.2 ⟨hne, h'⟩)
      · exact Or.inr (Or.inl h')
      · exact Or.inr (Or.inr (Or.inl h'))
      · exact Or.inr (Or.inr (Or.inr (Finset.mem_insert_of_mem h')))

/-- An older choice never lands after a newer one. -/
theorem written_in_order {s : State Value} (h : Reachable s) : s.written.Pairwise (· > ·) :=
  h.ok.sorted

/-- Once no write is left, the device has the newest choice, unless the write of that choice failed
or was cancelled. -/
theorem device_has_newest {s : State Value} (h : Reachable s) (hwaiting : s.waiting = ∅)
    (hwriting : s.writing = none) (hfailed : s.latest ∉ s.failed) :
    s.device = s.requests.head? := by
  have hok := h.ok
  rcases hreq : s.requests with _ | ⟨v, requests⟩
  · rcases hw : s.written with _ | ⟨n, written⟩
    · simp [State.device, hw]
    · have := hok.written_le n (by simp [hw])
      simp only [State.latest, hreq, List.length_nil] at this
      omega
  · have hlatest : s.latest = requests.length + 1 := by simp [State.latest, hreq]
    have hmem : s.latest ∈ s.written := by
      rcases hok.newest (by omega) with h' | h' | h' | h'
      · simp [hwaiting] at h'
      · simp [hwriting] at h'
      · exact h'
      · exact absurd h' hfailed
    rcases hw : s.written with _ | ⟨n, written⟩
    · simp [hw] at hmem
    · have hn : n = s.latest := by
        have hle := (hok.written_le n (by simp [hw])).2
        rw [hw] at hmem
        rcases List.mem_cons.1 hmem with h' | h'
        · exact h'.symm
        · have := (List.pairwise_cons.1 (hw ▸ hok.sorted)).1 _ h'
          omega
      simp [State.device, hw, hn, State.value, hreq, hlatest]

end NewestWins

end OpenLogi.WriteOrder
