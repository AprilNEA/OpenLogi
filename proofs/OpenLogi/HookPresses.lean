module

public import Mathlib.Logic.Function.Basic
public import Mathlib.Tactic

/-!
# Mouse-hook press ownership

Rust sources: `runtime/hook.rs`, `runtime/button.rs`, and `runtime/button/worker.rs` in
`crates/openlogi-agent-core/src/`. `HeldShortcuts` in `runtime.rs` owns the simulated output.

`active_has_same_hook_press` proves the safety direction: after completed callbacks and queue
settlement, every active hook-owned mouse press has the same token in `HeldAsGesture` or
`Suppressed`. There is no converse. Invalidation can cancel the runtime while the hook keeps a
suppressed phase to consume its eventual release.

`all_released` needs no lost releases. The ownership theorem allows lost releases, arbitrary
bindings on every down, any number of keys/devices, queue overflow, and partial queue processing.
`Key` stands for the complete `(callback thread, device, button)` identity, never just a button.

Correspondence and abstraction boundaries:

* A step is one completed callback or one worker command. Callback publication is not atomic
  with worker processing in Rust. The theorem concerns the settled state after callbacks finish.
* Accepted phases append `Down`; replacing either accepted phase with a native/diverted/refused
  press appends token-checked `CancelStalePress`. A release appends `Up`. If there is no token,
  the no-op `Up` or `Cancel` below may be omitted by Rust.
* `forget` covers source invalidation and stale gesture admission. `interrupt` drops gesture
  phases and cancels every runtime press in the callback thread, retaining suppressed phases.
  `cancel` covers runtime-only cancellation, including pointer-target and global-hook changes.
* `invalidate` is generation settlement: configuration invalidation or a full queue cancels
  every active press, and old-generation inputs cannot start one. The model erases those inert
  inputs rather than retaining their generation tags. Dropping a cancellation on a full queue
  takes this step too. An unavailable worker has no live presses after its terminal cleanup.
* Bindings, motion, and token-checked triggers do not change lifecycle ownership. A binding
  change alone is `idle`; a binding change that invalidates the runtime is `invalidate`.
* Tokens denote press identities without counter wraparound. FIFO delivery, generation
  synchronization before settlement, and terminal handlers returning are Rust-side obligations.
* `outputHeld` models output owned by active tokens. Rust removes `HeldShortcuts::by_press` on
  every `Ended`, dropping its RAII output. The OS must accept release injection; Lean does not
  verify OS APIs, hardware, other producers (HID++ or keyboard bindings), or the Rust compiler.
-/

@[expose] public section

namespace OpenLogi.HookPresses

/-- Only these first two phases own a hook press token. -/
inductive Phase
  /-- `PressPhase::HeldAsGesture`. -/
  | held (token : ℕ)
  /-- `PressPhase::Suppressed`. -/
  | suppressed (token : ℕ)
  /-- Either disposition of `PressPhase::Diverted`. -/
  | diverted
  /-- Native, unbound, or rejected by the runtime. -/
  | passthrough
  deriving DecidableEq

/-- The press capability carried by the phase, if any. -/
def Phase.token : Phase → Option ℕ
  | .held n | .suppressed n => some n
  | .diverted | .passthrough => none

variable {Key : Type*} [DecidableEq Key]

/-- The runtime owns at most one press for each complete source/control key. -/
abbrev Runtime (Key : Type*) := Key → Option ℕ

/-- The callback records at most one phase for each complete source/control key. -/
abbrev Hooks (Key : Type*) := Key → Option Phase

/-- The hook's recorded runtime token. -/
def remembered (hooks : Hooks Key) (key : Key) : Option ℕ := (hooks key).bind Phase.token

/-- Lifecycle-relevant worker commands. Triggers and timer firings preserve this state. -/
inductive Command (Key : Type*)
  /-- `ButtonInput::Down`. -/
  | down (key : Key) (token : ℕ)
  /-- `ButtonInput::Up`. -/
  | up (key : Key)
  /-- `CancelStalePress`; a late cancellation cannot remove a successor. -/
  | cancel (key : Key) (token : Option ℕ)
  /-- Source/thread/pointer cancellation never creates a press. -/
  | cancelWhere (scope : Key → Bool)

/-- The ownership effect of `process_input` and `process_command`. -/
def Command.apply (command : Command Key) (runtime : Runtime Key) : Runtime Key := fun key =>
  match command with
  | .down source token => if key = source then some token else runtime key
  | .up source => if key = source then none else runtime key
  | .cancel source token => if key = source ∧ runtime key = token then none else runtime key
  | .cancelWhere scope => if scope key then none else runtime key

/-- A callback snapshot, the worker state, and commands still in FIFO order. -/
structure State (Key : Type*) where
  /-- `ButtonPresses::phases`. -/
  hooks : Hooks Key
  /-- `ButtonState::active`, before the remaining queue. -/
  runtime : Runtime Key
  /-- Lifecycle commands that remain to be processed. -/
  queue : List (Command Key)
  /-- The physical state, used only for the no-lost-release corollary. -/
  physical : Key → Bool

/-- Process every remaining command, including its terminal handlers. -/
def State.settled (s : State Key) : Runtime Key := s.queue.foldl (fun r c => c.apply r) s.runtime

/-- Empty hook and runtime at capture start. -/
def initial : State Key := ⟨fun _ => none, fun _ => none, [], fun _ => false⟩

/-- `handle_button` after admission. The phase records whether the runtime accepted the down. -/
def State.press (s : State Key) (key : Key) (phase : Phase) : State Key :=
  { s with
    hooks := fun k => if k = key then some phase else s.hooks k
    queue := s.queue ++ [match phase.token with
      | some token => .down key token
      | none => .cancel key (remembered s.hooks key)]
    physical := fun k => if k = key then true else s.physical k }

/-- `end_press`, using the press-time phase rather than the current binding. -/
def State.release (s : State Key) (key : Key) : State Key :=
  { s with
    hooks := fun k => if k = key then none else s.hooks k
    queue := s.queue ++ [.up key]
    physical := fun k => if k = key then false else s.physical k }

/-- Attribution loss or stale-gesture eviction returns and cancels the displaced token. -/
def State.forget (s : State Key) (key : Key) : State Key :=
  { s with
    hooks := fun k => if k = key then none else s.hooks k
    queue := s.queue ++ [.cancel key (remembered s.hooks key)] }

/-- `ButtonPresses::interrupt` plus `cancel_hook_thread_buttons`. -/
def State.interrupt (s : State Key) (scope : Key → Bool) : State Key :=
  { s with
    hooks := fun key => if scope key then
      match s.hooks key with
      | some (.held _) => none
      | phase => phase
      else s.hooks key
    queue := s.queue ++ [.cancelWhere scope] }

/-- Generation synchronization discards all earlier-generation presses and inputs. -/
def State.invalidate (s : State Key) : State Key :=
  { s with runtime := fun _ => none, queue := [] }

/-- One FIFO worker command. -/
def State.work (s : State Key) : State Key :=
  match s.queue with
  | [] => s
  | command :: rest => { s with runtime := command.apply s.runtime, queue := rest }

/-- Every event that can change ownership, with no bound on keys or trace length. -/
inductive Step (allowLost : Bool) : State Key → State Key → Prop
  /-- Bindings are resolved afresh on every mouse down. -/
  | press (s : State Key) (key : Key) (phase : Phase) : Step allowLost s (s.press key phase)
  /-- A release was delivered. -/
  | release (s : State Key) (key : Key) : Step allowLost s (s.release key)
  /-- Attribution loss and stale gesture admission. -/
  | forget (s : State Key) (key : Key) : Step allowLost s (s.forget key)
  /-- A callback thread stopped or capture was interrupted. -/
  | interrupt (s : State Key) (scope : Key → Bool) : Step allowLost s (s.interrupt scope)
  /-- Runtime-only cancellation can leave every hook phase recorded. -/
  | cancel (s : State Key) (scope : Key → Bool) :
      Step allowLost s { s with queue := s.queue ++ [.cancelWhere scope] }
  /-- Configuration invalidation, queue overflow, or worker teardown. -/
  | invalidate (s : State Key) : Step allowLost s s.invalidate
  /-- The worker can run between any two completed callbacks. -/
  | work (s : State Key) : Step allowLost s s.work
  /-- Motion, config publication, and other ownership-preserving operations. -/
  | idle (s : State Key) : Step allowLost s s
  /-- The physical release happened, but the callback did not receive it. -/
  | lost (s : State Key) (key : Key) (allowed : allowLost = true) :
      Step allowLost s { s with physical := fun k => if k = key then false else s.physical k }

/-- Any finite execution; `false` excludes dropped physical releases. -/
inductive Reachable (allowLost : Bool) : State Key → Prop
  /-- Capture starts empty. -/
  | initial : Reachable allowLost initial
  /-- Another callback or worker operation completes. -/
  | step {s t : State Key} : Reachable allowLost s → Step allowLost s t → Reachable allowLost t

private def Safe (s : State Key) : Prop :=
  ∀ key token, s.settled key = some token → remembered s.hooks key = some token

private theorem cancel_recorded (runtime : Runtime Key) (hooks : Hooks Key) (key : Key)
    (h : ∀ n, runtime key = some n → remembered hooks key = some n) :
    (Command.cancel key (remembered hooks key)).apply runtime key = none := by
  simp only [Command.apply, true_and]
  split_ifs with heq
  · rfl
  · cases hr : runtime key with
    | none => rfl
    | some n => exact False.elim (heq (hr.trans (h n hr).symm))

private theorem Safe.step {s t : State Key} {allowLost : Bool} (h : Safe s)
    (step : Step allowLost s t) : Safe t := by
  cases step with
  | press key phase =>
    intro k n hn
    simp only [State.settled, State.press, List.foldl_append, List.foldl_cons,
      List.foldl_nil] at hn
    change (match phase.token with
      | some token => Command.down key token
      | none => Command.cancel key (remembered s.hooks key)).apply s.settled k = some n at hn
    by_cases hk : k = key
    · subst k
      cases hp : phase.token with
      | none =>
        have hc := cancel_recorded s.settled s.hooks key (h key)
        simp only [hp] at hn
        rw [hc] at hn
        contradiction
      | some token =>
        simp [hp, Command.apply] at hn
        simp [remembered, State.press, hp, hn]
    · simpa [remembered, State.press, hk] using
        h k n (by cases hp : phase.token <;> simpa [hp, Command.apply, hk] using hn)
  | release key =>
    intro k n hn
    by_cases hk : k = key
    · simp [State.settled, State.release, List.foldl_append, Command.apply, hk] at hn
    · simpa [remembered, State.release, hk] using
        h k n (by
          simpa [State.settled, State.release, List.foldl_append, Command.apply, hk] using hn)
  | forget key =>
    intro k n hn
    by_cases hk : k = key
    · subst k
      have hc := cancel_recorded s.settled s.hooks key (h key)
      have : (Command.cancel key (remembered s.hooks key)).apply s.settled key = some n := by
        simpa [State.settled, State.forget, List.foldl_append] using hn
      rw [hc] at this
      contradiction
    · simpa [remembered, State.forget, hk] using
        h k n (by
          simpa [State.settled, State.forget, List.foldl_append, Command.apply, hk] using hn)
  | interrupt scope =>
    intro k n hn
    by_cases hk : scope k = true
    · simp [State.settled, State.interrupt, List.foldl_append, Command.apply, hk] at hn
    · simpa [remembered, State.interrupt, hk] using
        h k n (by
          simpa [State.settled, State.interrupt, List.foldl_append, Command.apply, hk] using hn)
  | cancel scope =>
    intro k n hn
    by_cases hk : scope k = true
    · simp [State.settled, List.foldl_append, Command.apply, hk] at hn
    · exact h k n (by simpa [State.settled, List.foldl_append, Command.apply, hk] using hn)
  | invalidate => simp [Safe, State.settled, State.invalidate]
  | work =>
    cases hq : s.queue with
    | nil => simpa [State.work, hq] using h
    | cons command rest => simpa [Safe, State.work, State.settled, hq] using h
  | idle => exact h
  | lost => exact h

private theorem Reachable.safe {s : State Key} {allowLost : Bool} (h : Reachable allowLost s) :
    Safe s := by
  induction h with
  | initial => simp [Safe, State.settled, HookPresses.initial]
  | step _ step ih => exact ih.step step

/-- After FIFO settlement, an active press has the same token in an owning hook phase.
Lost releases, rebinding, overflow, cancellations, and any number of devices are allowed. -/
theorem active_has_same_hook_press {s : State Key} {allowLost : Bool}
    (h : Reachable allowLost s) (drained : s.queue = []) (key : Key) (token : ℕ)
    (active : s.runtime key = some token) :
    s.hooks key = some (.held token) ∨ s.hooks key = some (.suppressed token) := by
  have hs := h.safe key token (by simpa [State.settled, drained] using active)
  cases hh : s.hooks key with
  | none => simp [remembered, hh] at hs
  | some phase =>
    cases phase <;> simp_all [remembered, Phase.token]

private def Physical (s : State Key) : Prop :=
  ∀ key token, remembered s.hooks key = some token → s.physical key = true

private theorem Physical.step {s t : State Key} (h : Physical s) (step : Step false s t) :
    Physical t := by
  cases step with
  | press key phase =>
    intro k n hn
    by_cases hk : k = key
    · simp [State.press, hk]
    · simpa [State.press, hk] using h k n (by simpa [remembered, State.press, hk] using hn)
  | release key =>
    intro k n hn
    by_cases hk : k = key
    · simp [remembered, State.release, hk] at hn
    · simpa [State.release, hk] using h k n (by simpa [remembered, State.release, hk] using hn)
  | forget key =>
    intro k n hn
    by_cases hk : k = key
    · simp [remembered, State.forget, hk] at hn
    · exact h k n (by simpa [remembered, State.forget, hk] using hn)
  | interrupt scope =>
    intro k n hn
    by_cases hk : scope k = true
    · cases hh : s.hooks k with
      | none => simp [remembered, State.interrupt, hk, hh] at hn
      | some phase =>
        cases phase <;> simp_all [remembered, State.interrupt, Phase.token, Physical]
    · exact h k n (by simpa [remembered, State.interrupt, hk] using hn)
  | cancel => exact h
  | invalidate => exact h
  | work => cases hq : s.queue <;> simpa [Physical, State.work, hq] using h
  | idle => exact h
  | lost _ allowed => cases allowed

private theorem Reachable.physical {s : State Key} (h : Reachable false s) : Physical s := by
  induction h with
  | initial => simp [Physical, remembered, HookPresses.initial]
  | step _ step ih => exact ih.step step

/-- Without lost releases, all physical buttons up implies no hook-owned runtime press remains. -/
theorem all_released {s : State Key} (h : Reachable false s) (drained : s.queue = [])
    (up : ∀ key, s.physical key = false) : ∀ key, s.runtime key = none := by
  intro key
  cases hr : s.runtime key with
  | none => rfl
  | some n =>
    have hs := h.safe key n (by simpa [State.settled, drained] using hr)
    have hp := h.physical key n hs
    rw [up key] at hp
    contradiction

/-- The union of held outputs of active tokens. `owns` can name any keys or mouse buttons. -/
def outputHeld {Output : Type*} (s : State Key) (owns : Key → ℕ → Output → Prop)
    (output : Output) : Prop := ∃ key token, s.runtime key = some token ∧ owns key token output

/-- Removing the last input owner leaves no simulated output owned by these mouse presses. -/
theorem no_output_after_release {Output : Type*} {s : State Key} (h : Reachable false s)
    (drained : s.queue = []) (up : ∀ key, s.physical key = false)
    (owns : Key → ℕ → Output → Prop) (output : Output) : ¬ outputHeld s owns output := by
  rintro ⟨key, token, active, _⟩
  rw [all_released h drained up key] at active
  contradiction

/-- A stale token cannot cancel the replacement press on the same key. -/
theorem stale_cancel_keeps_successor (runtime : Runtime Key) (key : Key) (old next : ℕ)
    (active : runtime key = some next) (different : next ≠ old) :
    (Command.cancel key (some old)).apply runtime key = some next := by
  simp [Command.apply, active, different]

/-- The converse of ownership safety is false after generation invalidation. -/
theorem suppressed_can_outlive_runtime :
    ∃ s : State Unit, Reachable false s ∧ s.queue = [] ∧
      s.hooks () = some (.suppressed 7) ∧ s.runtime () = none := by
  refine ⟨((initial : State Unit).press () (.suppressed 7)).invalidate, ?_, rfl, rfl, rfl⟩
  exact .step (.step .initial (.press _ _ _)) (.invalidate _)

/-- A dropped physical release can leave output owned even after the queue drains. -/
theorem lost_release_can_leave_active :
    ∃ s : State Unit, Reachable true s ∧ s.queue = [] ∧
      (∀ key, s.physical key = false) ∧ s.runtime () = some 7 := by
  let s := ((initial : State Unit).press () (.suppressed 7)).work
  refine ⟨{ s with physical := fun _ => false }, ?_, rfl, fun _ => rfl, rfl⟩
  have h : Reachable true s := .step (.step .initial (.press _ _ _)) (.work _)
  simpa using h.step (.lost s () rfl)

end OpenLogi.HookPresses
