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

What the model assumes about the Rust code: tickets are allocated in request arrival order, before
concurrent dispatch can reorder handlers. The agent server first polls each handler in transport
order; setting handlers reserve their tickets before their first wait. A write that ended, also by
its deadline, changes the device no more. Disable Keys does not need the latter assumption, because
its worker keeps the turn until the system is done with the report (`hardware/disable_keys.rs`).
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

/-! ### Confirmed Disable Keys policy

Rust sources: `hardware/write_order.rs`, `hardware/disable_keys.rs`,
`orchestrator/reload.rs`, `orchestrator/reapply.rs`, and `orchestrator/inventory.rs`.

The model follows one managed route after its initial policy is installed. `choice n` is the
value carried by intent `n`; values need not be distinct. The saved policy detects config changes;
every replay takes its ticket and value from `committed`. A result may remain buffered across any
number of requests, failures, saves, and reconnects. Confirming it checks `next`, not `latest`.

`repair` abstracts the union of volatile followups, recovery budgets, and their dispatched workers.
It survives `finish_recovery`, which may run before the last worker finishes. Discharging this
obligation requires a successful attempt for the still-committed ticket. `exhaust` also permits
the real scheduler to give up without one, and records this in the ghost flag `exhausted`.
The quiet-state theorem excludes that case; online alone does not imply successful I/O.
Failed attempts may have changed the device.

Native admission, mutation, and completion are separate steps. The worker holds the setting turn
until native completion, including on cancellation. Dropping a result happens only after that
completion; receiving a successful result is a separate step. The model omits read-only I/O and
superseded queued attempts: they change none of this state. `startRetry` accepts a previously
captured ticket only while it is current, as the worker checks after acquiring its guards.

Assumptions outside the model: counters do not overflow; all writes use this queue; no external
writer changes the mask except a modeled reset; device readback is truthful; resets are eventually
observed and arm reapply; one route denotes one physical keyboard for the managed lifecycle.
Two identical direct keyboards share a Rust route and queue, so the last assumption excludes
their simultaneous independent use. Retirement, agent restart, and failed initial application
start a new managed lifecycle rather than preserving an unsaved choice across lifecycles.
-/

namespace ConfirmedPolicy

variable {Value : Type*}

/-- `Recovery` in the Rust queue. -/
inductive Recovery where
  /-- No recovery scheduler is armed. -/
  | quiet
  /-- An abandoned request notified inventory. -/
  | requested
  /-- Inventory owns the bounded recovery ladder. -/
  | scheduled
  deriving DecidableEq

/-- One managed route; `completed` records buffered successful native results. -/
structure State (Value : Type*) where
  /-- Last allocated intent number, including failed requests. -/
  next : ℕ
  /-- Last accepted manual choice or changed config policy. -/
  committed : ℕ
  /-- The last observed saved policy's identity. -/
  policy : ℕ
  /-- Pending owners, including buffered results. -/
  pending : Finset ℕ
  /-- Successful results not yet accepted or dropped. -/
  completed : Finset ℕ
  /-- Native worker retaining the setting turn. -/
  active : Option ℕ
  /-- The physical mask, restricted to the managed bits. -/
  device : Value
  /-- Recovery scheduling phase, distinct from outstanding physical work. -/
  recovery : Recovery
  /-- Outstanding reapply work, including the last dispatched attempt. -/
  repair : Bool
  /-- Whether the keyboard is online. -/
  online : Bool
  /-- Ghost history: a reapply obligation was abandoned without a useful successful attempt. -/
  exhausted : Bool

/-- `State::latest`: the greatest committed or pending intent. -/
def State.Current (s : State Value) (n : ℕ) : Prop :=
  s.committed ≤ n ∧ (n = s.committed ∨ n ∈ s.pending) ∧ ∀ p ∈ s.pending, p ≤ n

/-- Work that can still account for a mask different from the committed choice. -/
def State.Debt (s : State Value) : Prop :=
  s.repair = true ∨ s.recovery = .requested ∨ ∃ n ∈ s.pending, s.committed < n

/-- Events that affect policy or the physical mask. -/
inductive Step (choice : ℕ → Value) : State Value → State Value → Prop
  /-- `begin` allocates an intent before dispatch. -/
  | begin (s) : Step choice s
      { s with next := s.next + 1, pending := insert (s.next + 1) s.pending }
  /-- Manual admission after the reservation, setting turn, and receiver lease. -/
  | startManual (s) (n) (hp : n ∈ s.pending) (hc : s.Current n)
      (hnew : n ∉ s.completed) (ha : s.active = none) :
      Step choice s { s with active := some n }
  /-- A captured `policy()` ticket starts only if it is still current. -/
  | startRetry (s) (n) (hticket : n = s.committed) (hc : s.Current n)
      (ha : s.active = none) : Step choice s { s with active := some n }
  /-- Native mutation may precede a timeout or a lost reply. -/
  | land (s) (n) (ha : s.active = some n) :
      Step choice s { s with device := choice n }
  /-- Native success buffers the result without confirming the choice. -/
  | nativeSuccess (s) (n) (ha : s.active = some n) (hp : n ∈ s.pending)
      (hr : s.device = choice n ∨ s.repair = true) :
      Step choice s { s with active := none, completed := insert n s.completed }
  /-- Failure, cancellation, or a lost reply drains native I/O but accepts nothing. -/
  | nativeFailure (s) : Step choice s { s with active := none }
  /-- `confirm`, followed by its `Drop`, accepts only the last allocated request. -/
  | confirm (s) (n) (hb : n ∈ s.completed) (hn : n = s.next) :
      Step choice s { s with
        committed := n
        pending := s.pending.erase n
        completed := s.completed.erase n
        recovery := .quiet }
  /-- `PendingWrite::drop`; a native worker still owns its pending value. -/
  | abandon (s) (n) (hp : n ∈ s.pending) (ha : s.active ≠ some n) :
      Step choice s { s with
        pending := s.pending.erase n
        completed := s.completed.erase n
        recovery := if s.committed < n then .requested else s.recovery }
  /-- `sync_policy` acknowledges a save without allocating a new intent. -/
  | acknowledge (s) : Step choice s { s with policy := s.committed }
  /-- Unchanged saved config and failed saves/reloads change no queue state. -/
  | unchanged (s) : Step choice s s
  /-- A different config value becomes a new accepted policy and queues reapply. -/
  | reload (s) (hc : choice (s.next + 1) ≠ choice s.committed)
      (hp : choice (s.next + 1) ≠ choice s.policy) :
      Step choice s { s with
        next := s.next + 1
        committed := s.next + 1
        policy := s.next + 1
        recovery := .quiet
        repair := true }
  /-- A reconnect or wake resets the physical mask and owes volatile reapply. -/
  | reset (s) (v) (online) :
      Step choice s { s with device := v, online := online, repair := true }
  /-- `schedule_recovery` does not consume recovery while any result owner remains. -/
  | schedule (s) (hp : s.pending = ∅) (hr : s.recovery = .requested) :
      Step choice s { s with recovery := .scheduled, repair := true }
  /-- `finish_recovery` does not revoke dispatched tickets or finish their I/O. -/
  | finishRecovery (s) (hr : s.recovery = .scheduled) :
      Step choice s { s with recovery := .quiet }
  /-- The useful retry succeeds before the ladder drains. Other attempts may fail. -/
  | repaired (s) (n) (ha : s.active = some n) (hc : n = s.committed)
      (hr : s.device = choice n) :
      Step choice s { s with active := none, repair := false }
  /-- The bounded ladder can end with failed attempts and leave the mask wrong. -/
  | exhaust (s) : Step choice s { s with repair := false, exhausted := true }

/-- A later success does not erase the theorem's history of exhausted obligations. -/
theorem Step.exhausted_mono {choice : ℕ → Value} {s t : State Value}
    (h : Step choice s t) (he : s.exhausted = true) : t.exhausted = true := by
  cases h <;> first | exact he | rfl

/-- The installed baseline is intent zero. -/
def initial (choice : ℕ → Value) : State Value :=
  ⟨0, 0, 0, ∅, ∅, none, choice 0, .quiet, false, true, false⟩

/-- All finite executions, without a bound on requests or result delay. -/
inductive Reachable (choice : ℕ → Value) : State Value → Prop
  | initial : Reachable choice (initial choice)
  | step {s t} : Reachable choice s → Step choice s t → Reachable choice t

private structure Ok (choice : ℕ → Value) (s : State Value) : Prop where
  committed_le : s.committed ≤ s.next
  policy_le : s.policy ≤ s.committed
  pending_le : ∀ n ∈ s.pending, n ≤ s.next
  committed_not_pending : s.committed ∉ s.pending
  completed_pending : ∀ n ∈ s.completed, n ∈ s.pending
  active_le : ∀ n ∈ s.active, n ≤ s.next
  completed_before_active : ∀ n ∈ s.completed, ∀ a ∈ s.active, n < a
  buffered : ∀ n ∈ s.completed, n = s.next → s.device = choice n ∨ s.repair = true
  physical : s.device = choice s.committed ∨ s.Debt
  active : ∀ n ∈ s.active, n = s.committed ∨ s.Debt

private theorem debt_begin {s : State Value} (h : s.committed ≤ s.next) :
    ({ s with next := s.next + 1, pending := insert (s.next + 1) s.pending }).Debt :=
  Or.inr (Or.inr ⟨_, Finset.mem_insert_self _ _, by dsimp; omega⟩)

private theorem debt_abandon {s : State Value} {n : ℕ} (h : s.Debt) :
    ({ s with
      pending := s.pending.erase n
      completed := s.completed.erase n
      recovery := if s.committed < n then .requested else s.recovery }).Debt := by
  rcases h with h | h | ⟨p, hp, hlt⟩
  · exact Or.inl h
  · exact Or.inr (Or.inl (by split <;> simp_all))
  · by_cases hn : p = n
    · subst p
      exact Or.inr (Or.inl (by change (if _ then _ else _) = _; simp [hlt]))
    · exact Or.inr (Or.inr ⟨p, Finset.mem_erase.mpr ⟨hn, hp⟩, hlt⟩)

private theorem Reachable.ok {choice : ℕ → Value} {s : State Value}
    (h : Reachable choice s) : s.exhausted = false → Ok choice s := by
  induction h with
  | initial => intro _; constructor <;> simp [ConfirmedPolicy.initial]
  | @step s t _ step ih =>
    intro hgood
    have hprev : s.exhausted = false := by
      cases he : s.exhausted
      · rfl
      · have := step.exhausted_mono he
        simp_all
    have h := ih hprev
    cases step with
    | begin =>
      refine ⟨h.committed_le.trans (Nat.le_succ _), h.policy_le,
        ?_, ?_, ?_, ?_, h.completed_before_active,
        ?_, Or.inr (debt_begin h.committed_le), fun _ _ ↦ Or.inr (debt_begin h.committed_le)⟩
      · intro n hn
        rcases Finset.mem_insert.mp hn with rfl | hn
        · exact le_rfl
        · exact (h.pending_le n hn).trans (Nat.le_succ _)
      · simp only [Finset.mem_insert, not_or]
        exact ⟨by have := h.committed_le; dsimp; omega, h.committed_not_pending⟩
      · exact fun n hn ↦ Finset.mem_insert_of_mem (h.completed_pending n hn)
      · exact fun n hn ↦ (h.active_le n hn).trans (Nat.le_succ _)
      · intro n hn heq
        have := h.pending_le n (h.completed_pending n hn)
        dsimp at heq
        omega
    | startManual n hp hc hnew ha =>
      refine ⟨h.committed_le, h.policy_le, h.pending_le, h.committed_not_pending,
        h.completed_pending, ?_, ?_, h.buffered, h.physical, ?_⟩
      · simpa using h.pending_le n hp
      · intro p hb a ha'
        have heqa : a = n := Option.some.inj ha'.symm
        subst a
        have := hc.2.2 p (h.completed_pending p hb)
        have : p ≠ n := fun heq ↦ hnew (heq ▸ hb)
        omega
      · intro a ha'
        have heqa : a = n := Option.some.inj ha'.symm
        subst a
        by_cases heq : n = s.committed
        · exact Or.inl heq
        · exact Or.inr (Or.inr (Or.inr ⟨n, hp, by have := hc.1; dsimp; omega⟩))
    | startRetry n ht hc ha =>
      subst n
      refine ⟨h.committed_le, h.policy_le, h.pending_le, h.committed_not_pending,
        h.completed_pending, ?_, ?_, h.buffered, h.physical, by simp⟩
      · simpa using h.committed_le
      · intro p hb a ha'
        obtain rfl : a = s.committed := Option.some.inj ha'.symm
        have := hc.2.2 p (h.completed_pending p hb)
        have : p ≠ s.committed := fun heq ↦
          h.committed_not_pending (heq ▸ h.completed_pending p hb)
        omega
    | land n ha =>
      refine ⟨h.committed_le, h.policy_le, h.pending_le, h.committed_not_pending,
        h.completed_pending, h.active_le, h.completed_before_active, ?_, ?_, h.active⟩
      · intro p hp heq
        have := h.completed_before_active p hp n ha
        have := h.active_le n ha
        dsimp at heq
        omega
      · rcases h.active n ha with heq | hd
        · exact Or.inl (congrArg choice heq)
        · exact Or.inr hd
    | nativeSuccess n ha hp hr =>
      refine ⟨h.committed_le, h.policy_le, h.pending_le, h.committed_not_pending,
        ?_, by simp, by simp, ?_, h.physical, by simp⟩
      · intro p hb
        rcases Finset.mem_insert.mp hb with rfl | hb
        exacts [hp, h.completed_pending p hb]
      · intro p hb heq
        rcases Finset.mem_insert.mp hb with rfl | hb
        exacts [hr, h.buffered p hb heq]
    | nativeFailure =>
      exact ⟨h.committed_le, h.policy_le, h.pending_le, h.committed_not_pending,
        h.completed_pending, by simp, by simp, h.buffered, h.physical, by simp⟩
    | confirm n hb hn =>
      have ha : s.active = none := by
        cases heq : s.active with
        | none => rfl
        | some a =>
          have := h.completed_before_active n hb a heq
          have := h.active_le a heq
          omega
      have hr := h.buffered n hb hn
      refine ⟨by dsimp; omega, by have := h.policy_le.trans h.committed_le; dsimp; omega,
        ?_, by simp, ?_, by simp [ha],
        by simp [ha], ?_, ?_, by simp [ha]⟩
      · exact fun p hp ↦ h.pending_le p (Finset.mem_of_mem_erase hp)
      · intro p hp
        obtain ⟨hne, hp⟩ := Finset.mem_erase.mp hp
        exact Finset.mem_erase.mpr ⟨hne, h.completed_pending p hp⟩
      · intro p hp heq
        obtain ⟨hne, _⟩ := Finset.mem_erase.mp hp
        exact False.elim (hne (heq.trans hn.symm))
      · exact hr.imp_right Or.inl
    | abandon n hp ha =>
      refine ⟨h.committed_le, h.policy_le, ?_, ?_, ?_, h.active_le,
        ?_, ?_, ?_, ?_⟩
      · exact fun p hp ↦ h.pending_le p (Finset.mem_of_mem_erase hp)
      · exact fun hp ↦ h.committed_not_pending (Finset.mem_of_mem_erase hp)
      · intro p hp
        obtain ⟨hne, hp⟩ := Finset.mem_erase.mp hp
        exact Finset.mem_erase.mpr ⟨hne, h.completed_pending p hp⟩
      · exact fun p hp ↦ h.completed_before_active p (Finset.mem_of_mem_erase hp)
      · exact fun p hp ↦ h.buffered p (Finset.mem_of_mem_erase hp)
      · exact h.physical.imp_right debt_abandon
      · exact fun p hp ↦ (h.active p hp).imp_right debt_abandon
    | acknowledge => exact { h with policy_le := le_rfl }
    | unchanged => exact h
    | reload hc hp =>
      refine ⟨le_rfl, le_rfl, ?_, ?_, h.completed_pending, ?_,
        h.completed_before_active, ?_, Or.inr (Or.inl rfl), fun _ _ ↦ Or.inr (Or.inl rfl)⟩
      · exact fun p hp ↦ (h.pending_le p hp).trans (Nat.le_succ _)
      · intro hp
        have := h.pending_le _ hp
        dsimp at this
        omega
      · exact fun n hn ↦ (h.active_le n hn).trans (Nat.le_succ _)
      · exact fun _ _ _ ↦ Or.inr rfl
    | reset v online =>
      exact { h with
        buffered := fun _ _ _ ↦ Or.inr rfl
        physical := Or.inr (Or.inl rfl)
        active := fun _ _ ↦ Or.inr (Or.inl rfl) }
    | schedule hp hr =>
      exact { h with
        buffered := fun _ _ _ ↦ Or.inr rfl
        physical := Or.inr (Or.inl rfl)
        active := fun _ _ ↦ Or.inr (Or.inl rfl) }
    | finishRecovery hr =>
      exact { h with
        physical := by simpa [State.Debt, hr] using h.physical
        active := by simpa [State.Debt, hr] using h.active }
    | repaired n ha hc hr =>
      subst n
      refine ⟨h.committed_le, h.policy_le, h.pending_le, h.committed_not_pending,
        h.completed_pending, by simp, by simp, ?_, Or.inl hr, by simp⟩
      intro p hp heq
      have := h.completed_before_active p hp s.committed ha
      have := h.committed_le
      dsimp at heq
      omega
    | exhaust => simp at hgood

/-- Once requests, recovery, and reapply have drained, the physical mask is committed. -/
theorem device_has_committed {choice : ℕ → Value} {s : State Value}
    (h : Reachable choice s) (hp : s.pending = ∅) (hr : s.recovery = .quiet)
    (hw : s.repair = false) (he : s.exhausted = false) :
    s.device = choice s.committed := by
  rcases (h.ok he).physical with h | h | h | ⟨n, hn, _⟩
  · exact h
  · simp_all
  · simp_all
  · simp_all

/-- A pending newer choice prevents admission of a retry of the accepted choice. -/
theorem pending_choice_blocks_retry {s : State Value} {n : ℕ}
    (hp : n ∈ s.pending) (hn : s.committed < n) : ¬s.Current s.committed := by
  intro hc
  have := hc.2.2 n hp
  omega

/-- A successful result still eligible for acceptance cannot overlap native writes.
Together with `pending_choice_blocks_retry`, this rules out an older retry landing after acceptance.
-/
theorem confirm_requires_drained_native {choice : ℕ → Value} {s : State Value}
    (h : Reachable choice s) (he : s.exhausted = false) {n : ℕ}
    (hb : n ∈ s.completed) (hn : n = s.next) : s.active = none := by
  cases ha : s.active with
  | none => rfl
  | some a =>
    have := (h.ok he).completed_before_active n hb a ha
    have := (h.ok he).active_le a ha
    omega

/-- Intent allocation never moves backwards, even when a request fails or a result is delayed. -/
theorem Step.next_mono {choice : ℕ → Value} {s t : State Value}
    (h : Step choice s t) : s.next ≤ t.next := by
  cases h <;> first | exact le_rfl | exact Nat.le_succ _

/-- A queued ticket older than the accepted intent cannot enter the transport. -/
theorem stale_retry_has_no_turn {s : State Value} {n : ℕ}
    (hn : n < s.committed) : ¬s.Current n := by
  intro hc
  have := hc.1
  omega

/-- A successful current retry restores the accepted value without allocating intent. -/
theorem successful_replay_restores {choice : ℕ → Value} {s : State Value}
    (h : Reachable choice s) (hc : s.Current s.committed) (ha : s.active = none) :
    ∃ t, Reachable choice t ∧ t.device = choice s.committed ∧ t.committed = s.committed ∧
      t.next = s.next ∧ t.pending = s.pending ∧ t.active = none ∧ t.repair = false := by
  exact ⟨_, Reachable.step
    (Reachable.step (Reachable.step h (Step.startRetry s s.committed rfl hc ha))
      (Step.land _ s.committed rfl))
    (Step.repaired _ s.committed rfl rfl rfl), rfl, rfl, rfl, rfl, rfl, rfl⟩

/-- Exhausting failed retries invalidates the unconditional quiet-state claim, even online. -/
theorem failed_ladder_can_leave_wrong_mask : ∃ s : State Bool,
    Reachable (fun _ ↦ false) s ∧ s.pending = ∅ ∧ s.active = none ∧
      s.recovery = .quiet ∧ s.repair = false ∧ s.online = true ∧
      s.device ≠ false ∧ s.exhausted = true := by
  let s := initial (fun _ ↦ false)
  exact ⟨_, Reachable.step (Reachable.step Reachable.initial (Step.reset s true true))
    (Step.exhaust _), by simp [s, initial]⟩

end ConfirmedPolicy

end OpenLogi.WriteOrder
