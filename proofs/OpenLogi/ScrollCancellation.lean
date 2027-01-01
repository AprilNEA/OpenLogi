module

public import Mathlib.Logic.Function.Basic
public import Mathlib.Data.List.Basic
public import Mathlib.Order.Nat

/-!
# Scroll cancellation: only earlier input

Rust source: `crates/openlogi-agent-core/src/runtime/scroll/worker.rs`:
`try_enqueue`, `cancel_hidpp_session`, `Cancellations::{cancel, accepts}`, and `run_worker`.

* `discarded_only_after_cancel`: rejecting accepted HID++ input at the worker's gate requires
  a later cancellation of that exact session.
* `overflow_rejects_earlier_input`: an overflow cancellation rejects every earlier pending input
  of its session, even after further submissions, cancellations, and worker steps.
* `queued_before_overflow_stays_rejected`: every input pending at an overflow cancellation stays
  rejected in every continuation, if it belongs to that session.
* `later_input_survives`: an input submitted after all cancellations of its session passes the gate.

Correspondence and assumptions:

* `Session` is the complete `HidppSessionId` (device key and epoch), for any number of devices.
  Main-wheel and thumbwheel input share that identity. Epochs are not compared for ordering.
* `next` is the shared atomic `next_sequence`. Submission reserves and publishes a sequence in
  one step. The capture manager serializes HID++ submission and cancellation for each session
  (`watchers/gesture.rs` and `watchers/gesture/dispatch.rs`). Operations on different sessions
  may interleave arbitrarily. The `u64` counter must not wrap.
* `reserve` covers failed enqueue attempts and hook input, which also consume sequence numbers.
  Hook generation changes do not change HID++ watermarks.
* `overflow` snapshots `next` and publishes the unbounded control message. `take` first receives
  an input, then drains all published controls before calling `accepts`, as `run_worker` does.
  `marks` uses zero for an absent map entry; every sequence is nonnegative.
* Queue capacity and the non-input commands are abstracted away. `overflow` is allowed even when
  there is room, so the theorems cover every capacity and saturated queue. `orderedCancel` models
  the ordinary FIFO cancellation, which never rejects pending input at the gate. Wake messages
  and timeout steps do not affect the gate.
* `now`, `submitted`, `cancelled`, `inputs`, and `history` are proof-only records. They distinguish
  the temporal claim from a comparison of two numbers with no connection to submission order.
* These are safety results about the queue gate while the runtime runs, not liveness or a proof
  of the animation engine or OS injection. Shutdown, disconnection, preference changes that cancel
  active animations, and dispatch already past the control drain when cancellation is published
  are excluded. Cancellation takes effect at control publication, not at the call's entry.
  Overflow processing also calls `engine.cancel_session` before dispatch; rejecting pending input
  therefore cannot restart the cancelled motion.
-/

@[expose] public section

namespace OpenLogi.ScrollCancellation

variable {Session : Type*} [DecidableEq Session]

/-- An accepted `ScrollInput`, with its submission time recorded for the proof. -/
structure Input (Session : Type*) where
  /-- The complete session identity. -/
  session : Session
  /-- The value returned by `next_sequence.fetch_add(1, ...)`. -/
  sequence : ℕ
  /-- The submission step, not an animation timestamp. -/
  submitted : ℕ

/-- A `CancelOverflowSession` control, with its publication time recorded for the proof. -/
structure Cancellation (Session : Type*) where
  /-- The complete session identity. -/
  session : Session
  /-- Exclusive watermark: `next_sequence.load(...)`. -/
  before : ℕ
  /-- The cancellation step. -/
  cancelled : ℕ

/-- `Cancellations::cancel`: only the exact session's watermark changes, by maximum. -/
def mark (marks : Session → ℕ) (c : Cancellation Session) : Session → ℕ :=
  Function.update marks c.session (max (marks c.session) c.before)

/-- Drain the lossless control channel in delivery order. -/
def drain (marks : Session → ℕ) (controls : List (Cancellation Session)) : Session → ℕ :=
  controls.foldl mark marks

/-- The worker and proof records. The pending list contains accepted HID++ inputs only. -/
structure State (Session : Type*) where
  /-- Next sequence reservation, shared by all producers. -/
  next : ℕ
  /-- Number of model steps. -/
  now : ℕ
  /-- Accepted inputs not yet taken by the worker. -/
  pending : List (Input Session)
  /-- Controls that the worker has not drained. -/
  controls : List (Cancellation Session)
  /-- `Cancellations::sessions`. -/
  marks : Session → ℕ
  /-- All accepted inputs, newest first. -/
  inputs : List (Input Session)
  /-- All published overflow cancellations, newest first. -/
  history : List (Cancellation Session)

/-- `accepts` after the worker drains controls, immediately before dispatch. -/
def State.Accepts (s : State Session) (i : Input Session) : Prop :=
  drain s.marks s.controls i.session ≤ i.sequence

/-- Publish an overflow cancellation with the current exclusive watermark. -/
def State.overflow (s : State Session) (session : Session) : State Session :=
  { s with
    now := s.now + 1
    controls := s.controls ++ [⟨session, s.next, s.now⟩]
    history := ⟨session, s.next, s.now⟩ :: s.history }

/-- Producer and worker steps. Input eligibility and queue acceptance precede `submit`. -/
inductive Step : State Session → State Session → Prop
  /-- A successful `try_enqueue`. -/
  | submit (s : State Session) (session : Session) :
      Step s { s with
        next := s.next + 1
        now := s.now + 1
        pending := s.pending ++ [⟨session, s.next, s.now⟩]
        inputs := ⟨session, s.next, s.now⟩ :: s.inputs }
  /-- Another producer, or an unsuccessful enqueue, consumes a sequence. -/
  | reserve (s : State Session) :
      Step s { s with next := s.next + 1, now := s.now + 1 }
  /-- A full command queue sends the cancellation through the control channel. -/
  | overflow (s : State Session) (session : Session) :
      Step s (s.overflow session)
  /-- An ordinary FIFO cancellation, a hook cancellation, a wake, or a timeout. -/
  | orderedCancel (s : State Session) : Step s { s with now := s.now + 1 }
  /-- Receive an input, drain controls, then dispatch or discard according to `State.Accepts`. -/
  | take (s : State Session) (i : Input Session) (rest : List (Input Session))
      (hp : s.pending = i :: rest) :
      Step s { s with
        now := s.now + 1
        pending := rest
        marks := drain s.marks s.controls
        controls := [] }

/-- States that the runtime can reach, for any number and order of steps. -/
inductive Reachable : State Session → Prop
  | start : Reachable ⟨0, 0, [], [], fun _ ↦ 0, [], []⟩
  | step {s t : State Session} : Reachable s → Step s t → Reachable t

/-- Any finite continuation, without a bound on devices, inputs, or cancellations. -/
inductive Continues : State Session → State Session → Prop
  | refl (s : State Session) : Continues s s
  | step {s t u : State Session} : Continues s t → Step t u → Continues s u

private theorem mark_lt (marks : Session → ℕ) (c : Cancellation Session) (k : Session) (n : ℕ) :
    n < mark marks c k ↔ n < marks k ∨ c.session = k ∧ n < c.before := by
  by_cases hk : k = c.session
  · subst hk
    simp [mark, lt_max_iff]
  · simp [mark, Function.update_of_ne hk, Ne.symm hk]

/-- Invariants relating actual watermarks to the temporal proof records. -/
private structure Ok (s : State Session) : Prop where
  inputs_lt : ∀ i ∈ s.inputs, i.sequence < s.next ∧ i.submitted < s.now
  history_le : ∀ c ∈ s.history, c.before ≤ s.next ∧ c.cancelled < s.now
  pending_mem : ∀ i ∈ s.pending, i ∈ s.inputs
  order : ∀ i ∈ s.inputs, ∀ c ∈ s.history,
    i.sequence < c.before ↔ i.submitted < c.cancelled
  watermarks : ∀ k n, n < drain s.marks s.controls k ↔
    ∃ c ∈ s.history, c.session = k ∧ n < c.before

private theorem Ok.step {s t : State Session} (h : Ok s) (hs : Step s t) : Ok t := by
  cases hs with
  | submit session =>
    refine ⟨?_, ?_, ?_, ?_, h.watermarks⟩
    · simp only [List.mem_cons, forall_eq_or_imp]
      exact ⟨by simp, fun i hi ↦ by have := h.inputs_lt i hi; omega⟩
    · intro c hc
      have := h.history_le c hc
      dsimp
      omega
    · intro i hi
      rcases List.mem_append.1 hi with hi | hi
      · exact List.mem_cons_of_mem _ (h.pending_mem i hi)
      · exact List.mem_cons.2 (Or.inl (List.mem_singleton.1 hi))
    · intro i hi c hc
      rcases List.mem_cons.1 hi with rfl | hi
      · have := h.history_le c hc
        dsimp
        omega
      · exact h.order i hi c hc
  | reserve =>
    refine ⟨?_, ?_, h.pending_mem, h.order, h.watermarks⟩
    · intro i hi
      have := h.inputs_lt i hi
      dsimp
      omega
    · intro c hc
      have := h.history_le c hc
      dsimp
      omega
  | overflow session =>
    unfold State.overflow
    refine ⟨?_, ?_, h.pending_mem, ?_, ?_⟩
    · intro i hi
      have := h.inputs_lt i hi
      dsimp
      omega
    · simp only [List.mem_cons, forall_eq_or_imp]
      exact ⟨by simp, fun c hc ↦ by have := h.history_le c hc; omega⟩
    · intro i hi c hc
      rcases List.mem_cons.1 hc with rfl | hc
      · have := h.inputs_lt i hi
        dsimp
        omega
      · exact h.order i hi c hc
    · intro k n
      simp only [drain, List.foldl_append, List.foldl_cons, List.foldl_nil, mark_lt]
      rw [show s.controls.foldl mark s.marks = drain s.marks s.controls from rfl,
        h.watermarks]
      simp only [List.mem_cons, exists_eq_or_imp]
      exact or_comm
  | orderedCancel =>
    refine ⟨?_, ?_, h.pending_mem, h.order, h.watermarks⟩
    · intro i hi
      have := h.inputs_lt i hi
      dsimp
      omega
    · intro c hc
      have := h.history_le c hc
      dsimp
      omega
  | take i rest hp =>
    refine ⟨?_, ?_, ?_, h.order, h.watermarks⟩
    · intro j hj
      have := h.inputs_lt j hj
      dsimp
      omega
    · intro c hc
      have := h.history_le c hc
      dsimp
      omega
    · intro j hj
      exact h.pending_mem j (hp ▸ List.mem_cons_of_mem i hj)

private theorem Reachable.ok {s : State Session} (h : Reachable s) : Ok s := by
  induction h with
  | start => constructor <;> simp [drain]
  | step _ hs ih => exact ih.step hs

private theorem Continues.preserves {s t : State Session} (hs : Reachable s)
    (hst : Continues s t) : Reachable t ∧
      (∀ i ∈ s.inputs, i ∈ t.inputs) ∧ (∀ c ∈ s.history, c ∈ t.history) := by
  induction hst with
  | refl => exact ⟨hs, fun _ hi ↦ hi, fun _ hc ↦ hc⟩
  | step _ hstep ih =>
    refine ⟨.step ih.1 hstep, ?_, ?_⟩
    · intro i hi
      have hi := ih.2.1 i hi
      cases hstep <;> simp_all [State.overflow]
    · intro c hc
      have hc := ih.2.2 c hc
      cases hstep <;> simp_all [State.overflow]

/-- A rejected accepted input has a cancellation of its exact session after submission. -/
theorem discarded_only_after_cancel {s : State Session} (h : Reachable s) {i : Input Session}
    (hi : i ∈ s.inputs) (hd : ¬s.Accepts i) :
    ∃ c ∈ s.history, c.session = i.session ∧ i.submitted < c.cancelled := by
  obtain ⟨c, hc, hk, hlt⟩ := (h.ok.watermarks i.session i.sequence).1 (Nat.lt_of_not_ge hd)
  exact ⟨c, hc, hk, (h.ok.order i hi c hc).1 hlt⟩

/-- An overflow cancellation rejects earlier accepted input, in every later reachable state. -/
theorem overflow_rejects_earlier_input {s : State Session} (h : Reachable s) {i : Input Session}
    (hi : i ∈ s.inputs) {c : Cancellation Session} (hc : c ∈ s.history)
    (hk : c.session = i.session) (hearlier : i.submitted < c.cancelled) : ¬s.Accepts i := by
  have hlt := (h.ok.order i hi c hc).2 hearlier
  exact Nat.not_le_of_lt ((h.ok.watermarks i.session i.sequence).2 ⟨c, hc, hk, hlt⟩)

/-- Input queued before overflow cannot pass the gate in any continuation of the cancellation. -/
theorem queued_before_overflow_stays_rejected {s t : State Session} (h : Reachable s)
    {i : Input Session} (hi : i ∈ s.pending) {session : Session} (hk : session = i.session)
    (hfuture : Continues (s.overflow session) t) : ¬t.Accepts i := by
  have hstart : Reachable (s.overflow session) := .step h (.overflow s session)
  obtain ⟨ht, hinputs, hhistory⟩ := hfuture.preserves hstart
  have hi' := h.ok.pending_mem i hi
  exact overflow_rejects_earlier_input ht (hinputs i hi')
    (hhistory ⟨session, s.next, s.now⟩ (by simp [State.overflow])) hk (h.ok.inputs_lt i hi').2

/-- No watermark from an earlier cancellation can reject newly accepted input of that session. -/
theorem later_input_survives {s : State Session} (h : Reachable s) {i : Input Session}
    (hi : i ∈ s.inputs)
    (hlater : ∀ c ∈ s.history, c.session = i.session → c.cancelled ≤ i.submitted) :
    s.Accepts i := by
  by_contra hd
  obtain ⟨c, hc, hk, hlt⟩ := discarded_only_after_cancel h hi hd
  exact Nat.not_lt_of_ge (hlater c hc hk) hlt

end OpenLogi.ScrollCancellation
