module

public import Mathlib.Data.List.Basic
public import Mathlib.Tactic

/-!
# Desktop light writes

Rust owner: `crates/openlogi-desktop/src/state/light.rs`, especially `LightWrite::begin`,
`LightWrite::answer`, `LightWriteRequest::settle`, `finish_light_write`, `commit_light`,
`commit_manual_light_power`, and `set_camera_active`.

Batches are oldest first. A successful batch accepts its entire settings snapshot, including
fields without a hardware command. A failed batch contributes only its successful commands.
Answers can arrive in any order; reconciliation follows issue order between batches, as Rust
does. This is a configuration contract, not a claim about the physical order of device writes.

The model assumes unique live request IDs (no `u64` wraparound), exactly one eventual answer
per command, and no further edits during the final drain. Infinite new edits can keep a merged
write open forever even when every command eventually answers. A successful IPC verdict means
the command took effect; failed commands have no confirmed effect. Persistence is assumed to
succeed. Offline saves discard the pending write and accept the choice directly.
Capabilities, routes, persistent versus volatile storage, error text, and IPC are abstracted.
`edit` takes the nonempty command count and the optional runtime-override change computed by
the two Rust commit methods. The command language covers all four `LightCommand` variants.
No-command saves are outside the model when a request is already in flight. Current Litra
drivers advertise power, so their online edits always issue at least that command.

`epoch` is proof-only: an override remembers which camera interval created it. Rust clears both
the live override and the rollback snapshot on a camera edge instead of storing this number.
Only macOS supplies override changes; other platforms use `none`.
-/

@[expose] public section

namespace OpenLogi.LightWrite

/-- The five persisted light fields. Color is opaque because no command changes it. -/
structure Settings where
  /-- The persisted manual power fallback. -/
  enabled : Bool := true
  /-- The camera-following policy, which has no hardware command. -/
  autoCamera : Bool := false
  /-- Normalized brightness. -/
  brightness : Nat := 100
  /-- Optional color temperature in kelvin. -/
  temperature : Option Nat := none
  /-- An optional RGB choice, represented opaquely. -/
  color : Option Nat := none
  deriving DecidableEq, Repr, Inhabited

/-- The semantic commands accepted by `LightSettings::apply`. -/
inductive Command where
  | power (on : Bool)
  | brightness (percent : Nat)
  | temperature (kelvin : Nat)
  | native (value : Nat)
  deriving DecidableEq, Repr

/-- Apply a confirmed command, preserving fields the command does not name. -/
def Settings.apply (s : Settings) : Command → Settings
  | .power on => { s with enabled := on }
  | .brightness percent => { s with brightness := min percent 100 }
  | .temperature kelvin => { s with temperature := some kelvin }
  | .native _ => s

/-- One request and the answers already received for it. -/
structure Batch where
  /-- The complete optimistic choice at issue time. -/
  settings : Settings
  /-- Commands still awaiting an IPC verdict. -/
  remaining : Nat
  /-- Confirmed commands, in answer order within the batch. -/
  applied : List Command := []
  /-- Whether any command was rejected. -/
  failed : Bool := false
  deriving Repr

/-- Reconcile one batch, independently of the status shown for the whole merged write. -/
def Batch.accept (base : Settings) (b : Batch) : Settings :=
  if b.failed then b.applied.foldl Settings.apply base else b.settings

/-- Reconcile batches in issue order, not answer order. -/
def reconcile (base : Settings) (batches : List Batch) : Settings :=
  batches.foldl Batch.accept base

/-- The answer debt, including superseded batches. -/
def owed (batches : List Batch) : Nat :=
  (batches.map Batch.remaining).sum

/-- Record an answer for the batch at its stable position in the merged write. -/
def record : List Batch → Nat → Command → Bool → List Batch
  | [], _, _, _ => []
  | b :: bs, 0, c, success =>
    (if b.remaining = 0 then b else
      { b with remaining := b.remaining - 1
               applied := if success then b.applied ++ [c] else b.applied
               failed := b.failed || !success }) :: bs
  | b :: bs, i + 1, c, success => b :: record bs i c success

/-- An override's value and the camera interval in which the user chose it. -/
structure Override where
  /-- The user's runtime power choice. -/
  value : Bool
  /-- The camera interval that owns the choice. -/
  epoch : Nat
  deriving Repr

/-- One device's light state. Empty `batches` means it is not writing. -/
structure State where
  /-- The last accepted persistent or session-only settings. -/
  saved : Settings := {}
  /-- Optimistic settings shown by the controls. -/
  visible : Settings := {}
  /-- Accepted settings before the first still-pending batch. -/
  base : Settings := {}
  /-- Superseded batches followed by the latest batch. -/
  batches : List Batch := []
  /-- The most recent camera observation. -/
  camera : Bool := false
  /-- The number of real camera edges, used only in the proof. -/
  epoch : Nat := 0
  /-- The current runtime power override. -/
  manual : Option Override := none
  /-- A captured override; the outer `none` means no restoration was requested. -/
  rollback : Option (Option Override) := none
  /-- The settled error status, abstracting the error text. -/
  failed : Bool := false
  deriving Repr, Inhabited

/-- Any successful power command prevents restoration of the old runtime override. -/
def hasPower (batches : List Batch) : Bool :=
  batches.any fun b => b.applied.any fun c => match c with
    | .power _ => true
    | _ => false

/-- Settle in the very transition that consumes the last answer. -/
def State.finish (s : State) : State :=
  if s.batches.isEmpty || owed s.batches != 0 then s else
    let failed := s.batches.any Batch.failed
    let accepted := reconcile s.base s.batches
    { s with saved := accepted, visible := accepted, batches := [], rollback := none
             failed := failed
             manual := if failed && !hasPower s.batches then s.rollback.getD s.manual
                       else s.manual }

/-- Begin a nonempty request; `change = some none` clears a runtime override. -/
def State.edit (s : State) (settings : Settings) (count : Nat)
    (change : Option (Option Bool)) : State :=
  { s with visible := settings
           base := if s.batches.isEmpty then s.saved else s.base
           batches := s.batches ++ [⟨settings, count, [], false⟩]
           rollback := s.rollback.orElse fun _ => change.map fun _ => s.manual
           manual := match change with
             | none => s.manual
             | some value => value.map fun v => ⟨v, s.epoch⟩
           failed := false }

/-- An answer may finish the write or merely reduce its debt; stale answers do neither. -/
def State.answer (s : State) (index : Nat) (c : Command) (success : Bool) : State :=
  { s with batches := record s.batches index c success } |>.finish

/-- Camera observations without an edge preserve overrides, including rollback. -/
def State.cameraChanged (s : State) (active : Bool) : State :=
  if active = s.camera then s else
    { s with camera := active, epoch := s.epoch + 1, manual := none
             rollback := s.rollback.map fun _ => none }

/-- Offline choices replace the merged write; its late answers are stale. -/
def State.saveDirect (s : State) (settings : Settings) : State :=
  { s with saved := settings, visible := settings, batches := [], rollback := none }

/-! ## Settings: the last full acceptance and the later confirmed commands -/

/-- No hardware command changes the camera-following policy. -/
theorem apply_keeps_policy (s : Settings) (c : Command) :
    (s.apply c).autoCamera = s.autoCamera := by cases c <;> rfl

/-- A successful batch resets every field, whatever earlier batches did. -/
theorem accepted_snapshot (base : Settings) (before after : List Batch) (b : Batch)
    (h : b.failed = false) :
    reconcile base (before ++ b :: after) = reconcile b.settings after := by
  simp [reconcile, List.foldl_append, Batch.accept, h]

/-- In particular, success of the newest batch preserves its whole snapshot, not only commands. -/
theorem newest_success (base : Settings) (before : List Batch) (b : Batch)
    (h : b.failed = false) :
    reconcile base (before ++ [b]) = b.settings := by
  simpa [reconcile] using accepted_snapshot base before [] b h

/-- Rejected batches contribute exactly their confirmed commands to the accepted settings. -/
theorem rejected_suffix (base : Settings) (after : List Batch)
    (h : ∀ b ∈ after, b.failed = true) :
    reconcile base after = (after.flatMap Batch.applied).foldl Settings.apply base := by
  induction after generalizing base with
  | nil => rfl
  | cons b bs ih =>
    simp only [reconcile, List.foldl_cons]
    rw [show b.accept base = b.applied.foldl Settings.apply base by
      simp [Batch.accept, h b (by simp)]]
    rw [← reconcile, ih _ (fun b hb => h b (by simp [hb]))]
    simp [List.foldl_append]

/-- Settlement publishes the reconciliation to both saved and displayed settings. -/
theorem finish_publishes (s : State) (nonempty : s.batches ≠ [])
    (answered : owed s.batches = 0) :
    s.finish.saved = reconcile s.base s.batches ∧ s.finish.visible = s.finish.saved := by
  simp [State.finish, nonempty, answered]

/-- The final saved value is the last accepted snapshot followed by only confirmed later changes. -/
theorem saved_after_acceptance (s : State) (before after : List Batch) (b : Batch)
    (batches : s.batches = before ++ b :: after) (answered : owed s.batches = 0)
    (accepted : b.failed = false) (last : ∀ later ∈ after, later.failed = true) :
    s.finish.saved = (after.flatMap Batch.applied).foldl Settings.apply b.settings := by
  have nonempty : s.batches ≠ [] := by simp [batches]
  rw [(finish_publishes s nonempty answered).1, batches,
    accepted_snapshot s.base before after b accepted, rejected_suffix b.settings after last]

/-! ## Liveness: answer debt is a ranking function -/

/-- Each genuine answer consumes exactly one debt, regardless of success or delivery order. -/
theorem answer_decreases (bs : List Batch) (i : Nat) (b : Batch) (c : Command) (ok : Bool)
    (found : bs[i]? = some b) (positive : 0 < b.remaining) :
    owed (record bs i c ok) + 1 = owed bs := by
  induction bs generalizing i with
  | nil => simp at found
  | cons head tail ih =>
    cases i with
    | zero =>
      simp only [List.getElem?_cons_zero, Option.some.injEq] at found
      subst b
      simp [record, Nat.ne_of_gt positive, owed]
      omega
    | succ i =>
      simp only [List.getElem?_cons_succ] at found
      have := ih i found
      simp only [record, owed, List.map_cons, List.sum_cons] at *
      omega

/-- A zero-debt nonempty request settles immediately. -/
theorem zero_debt_settles (s : State) (h : owed s.batches = 0) :
    s.finish.batches = [] := by
  by_cases empty : s.batches = []
  · simp [State.finish, empty]
  · simp [State.finish, h, empty]

/-- No begin events occur in this drain; each answer lowers the debt by one. -/
inductive Drains : List Batch → Nat → List Batch → Prop
  | done (bs : List Batch) : Drains bs 0 bs
  | answer (bs : List Batch) (i : Nat) (b : Batch) (c : Command) (ok : Bool)
      (found : bs[i]? = some b) (positive : 0 < b.remaining)
      {n : Nat} {last : List Batch} :
      Drains (record bs i c ok) n last → Drains bs (n + 1) last

/-- Finitely many outstanding answers cannot leave the GUI writing after all are delivered. -/
theorem drain_settles (s : State) (last : List Batch)
    (h : Drains s.batches (owed s.batches) last) :
    ({ s with batches := last } : State).finish.batches = [] := by
  have debt : ∀ bs n last, Drains bs n last → owed last + n = owed bs := by
    intro bs n last hd
    induction hd with
    | done => simp
    | answer bs i b c ok found positive _ ih =>
      have := answer_decreases bs i b c ok found positive
      omega
  apply zero_debt_settles
  have := debt _ _ _ h
  change owed last = 0
  omega

/-! ## Overrides: no value from an earlier camera interval can return -/

/-- Every stored override, including a rollback, belongs to the current camera interval. -/
def Fresh (s : State) : Prop :=
  (∀ m ∈ s.manual, m.epoch = s.epoch) ∧
  (∀ previous ∈ s.rollback, ∀ m ∈ previous, m.epoch = s.epoch)

private theorem finish_fresh (s : State) (h : Fresh s) : Fresh s.finish := by
  unfold State.finish
  split
  · exact h
  · dsimp only
    constructor
    · dsimp only
      split
      · cases hr : s.rollback with
        | none => simpa [hr] using h.1
        | some previous => simpa [hr] using h.2 previous hr
      · exact h.1
    · simp

private theorem edit_fresh (s : State) (h : Fresh s) (settings : Settings) (count : Nat)
    (change : Option (Option Bool)) : Fresh (s.edit settings count change) := by
  rcases h with ⟨hm, hr⟩
  cases change with
  | none => simpa [Fresh, State.edit] using And.intro hm hr
  | some value =>
    constructor
    · cases value <;> simp [State.edit]
    · cases previous : s.rollback with
      | none => simpa [State.edit, previous] using hm
      | some old => simpa [State.edit, previous] using hr old previous

/-- Events interleave arbitrarily; each new batch advertises a positive command count. -/
inductive Step : State → State → Prop
  | edit (s : State) (settings : Settings) (count : Nat) (positive : 0 < count)
      (change : Option (Option Bool)) : Step s (s.edit settings count change)
  | answer (s : State) (index : Nat) (c : Command) (success : Bool) :
      Step s (s.answer index c success)
  | camera (s : State) (active : Bool) : Step s (s.cameraChanged active)
  | direct (s : State) (settings : Settings) : Step s (s.saveDirect settings)

/-- States reached from accepted settings with no pending write or manual override. -/
inductive Reachable : State → Prop
  | start (settings : Settings) :
      Reachable { saved := settings, visible := settings, base := settings }
  | step {s t : State} : Reachable s → Step s t → Reachable t

private theorem fresh_step {s t : State} (h : Fresh s) (step : Step s t) : Fresh t := by
  cases step with
  | edit settings count _ change => exact edit_fresh s h settings count change
  | answer index c success => exact finish_fresh _ h
  | camera active =>
    unfold State.cameraChanged
    split
    · exact h
    · simp [Fresh]
  | direct settings => exact ⟨h.1, by simp [State.saveDirect]⟩

/-- For any number of edits, answers, and camera edges, an expired override is never restored. -/
theorem overrides_expire {s : State} (h : Reachable s) : Fresh s := by
  induction h with
  | start => simp [Fresh]
  | step _ step ih => exact fresh_step ih step

/-- A reachable write cannot wait with no answers left to receive. -/
theorem writing_owes {s : State} (h : Reachable s) :
    s.batches ≠ [] → 0 < owed s.batches := by
  have finish_owes (t : State) : t.finish.batches ≠ [] → 0 < owed t.finish.batches := by
    by_cases debt : owed t.batches = 0
    · simp [zero_debt_settles t debt]
    · simp [State.finish, debt]
      omega
  induction h with
  | start => simp
  | step _ step ih =>
    cases step with
    | edit settings count positive change =>
      simp only [State.edit, owed, List.map_append, List.map_singleton, List.sum_append,
        List.sum_singleton]
      omega
    | answer index c success => exact finish_owes _
    | camera active =>
      unfold State.cameraChanged
      split <;> exact ih
    | direct settings => simp [State.saveDirect]

/-- A real camera edge immediately invalidates both the live value and every rollback value. -/
theorem camera_clears (s : State) (active : Bool) (edge : active ≠ s.camera) :
    (s.cameraChanged active).manual = none ∧
      ∀ old ∈ (s.cameraChanged active).rollback, old = none := by
  simp [State.cameraChanged, edge]

/-! ## Agent claims: a failed overlapping write cannot resurrect a replaced physical change

Rust owner: `crates/openlogi-agent-core/src/orchestrator/lights.rs`: `light_changed`,
`light_writing`, `light_written`, and `light_write_failed`.

This projects one device and one control. Other devices and controls are independent. Every
online write obtains a claim, even when it takes nothing. A physical observation retires all
claims for that control. A success whose claim is still live clears both the visible change
and overlapping claims; a retired success does not clear a newer physical observation.

The logical clock and `retired` are proof-only. Rust removes retired entries immediately;
the model retains their tickets until their callbacks, to track even a retired success's place
in issue order. Reloads can additionally remove saved values from visible changes and claims;
that deletion cannot violate the age bound proved here. Cancellation is outside this model.
-/

namespace Agent

/-- A physical observation, with a proof-only timestamp. -/
structure Change where
  /-- The chosen control value. -/
  value : Nat
  /-- The event that observed the physical change. -/
  observed : Nat
  deriving DecidableEq, Repr

/-- A write's handle, retained as ghost state after Rust retires its claim. -/
structure Ticket where
  /-- The event that began the write, also its unique identity. -/
  started : Nat
  /-- What the write took from `changed_on_light`. -/
  taken : Option Change
  deriving DecidableEq, Repr

/-- The claim ledger for one device/control pair. -/
structure Claims where
  /-- Event counter, unbounded unlike Rust's request identity. -/
  clock : Nat := 0
  /-- Claims begun at or before this event have been retired. -/
  retired : Nat := 0
  /-- The newest issue time among writes that reported success. -/
  successful : Nat := 0
  /-- The physical value currently offered to the GUI. -/
  changed : Option Change := none
  /-- All callbacks still owed, including retired claims. -/
  tickets : List Ticket := []
  deriving Repr, Inhabited

/-- Begin a write even when no physical change is currently offered. -/
def Claims.begin (s : Claims) : Claims :=
  { s with clock := s.clock + 1, changed := none
           tickets := ⟨s.clock + 1, s.changed⟩ :: s.tickets }

/-- A newer physical choice retires all older claims for this control. -/
def Claims.observe (s : Claims) (value : Nat) : Claims :=
  { s with clock := s.clock + 1, retired := s.clock
           changed := some ⟨value, s.clock + 1⟩ }

/-- A still-live successful write supersedes every old offer, wherever a sibling put it. -/
def Claims.succeed (s : Claims) (t : Ticket) : Claims :=
  { s with clock := s.clock + 1, successful := max s.successful t.started
           retired := if s.retired < t.started then s.clock else s.retired
           changed := if s.retired < t.started then none else s.changed
           tickets := s.tickets.filter (· != t) }

/-- Failure restores only a still-live claim, preferring an offer already visible. -/
def Claims.fail (s : Claims) (t : Ticket) : Claims :=
  { s with clock := s.clock + 1
           changed := if s.retired < t.started then s.changed.orElse (fun _ => t.taken)
                      else s.changed
           tickets := s.tickets.filter (· != t) }

private structure Safe (s : Claims) : Prop where
  retired_le : s.retired ≤ s.clock
  success_le : s.successful ≤ s.clock
  issued_le : ∀ t ∈ s.tickets, t.started ≤ s.clock
  visible : ∀ c ∈ s.changed, max s.retired s.successful < c.observed
  held : ∀ t ∈ s.tickets, s.retired < t.started →
    ∀ c ∈ t.taken, max s.retired s.successful < c.observed

private theorem Safe.begin {s : Claims} (h : Safe s) : Safe s.begin where
  retired_le := h.retired_le.trans (Nat.le_succ _)
  success_le := h.success_le.trans (Nat.le_succ _)
  issued_le := by simpa [Claims.begin] using fun t ht =>
    (h.issued_le t ht).trans (Nat.le_succ _)
  visible := by simp [Claims.begin]
  held := by simpa [Claims.begin] using And.intro (fun _ => h.visible) h.held

private theorem Safe.observe {s : Claims} (h : Safe s) (value : Nat) :
    Safe (s.observe value) where
  retired_le := Nat.le_succ _
  success_le := h.success_le.trans (Nat.le_succ _)
  issued_le := fun t ht => (h.issued_le t ht).trans (Nat.le_succ _)
  visible := by simp [Claims.observe]; have := h.success_le; omega
  held := by
    intro t ht active
    have := h.issued_le t ht
    simp only [Claims.observe] at active
    omega

private theorem Safe.succeed {s : Claims} (h : Safe s) (t : Ticket)
    (issued : t ∈ s.tickets) : Safe (s.succeed t) := by
  have time := h.issued_le t issued
  have kept : ∀ u ∈ s.tickets.filter (· != t), u ∈ s.tickets := by
    intro u hu
    exact (List.mem_filter.mp hu).1
  by_cases active : s.retired < t.started
  · exact {
      retired_le := by simp [Claims.succeed, active]
      success_le := by dsimp [Claims.succeed]; have := h.success_le; omega
      issued_le := fun u hu => (h.issued_le u (kept u hu)).trans (Nat.le_succ _)
      visible := by simp [Claims.succeed, active]
      held := by
        intro u hu live
        have := h.issued_le u (kept u hu)
        simp only [Claims.succeed, ite_eq_left active] at live
        omega }
  · have bound : t.started ≤ s.retired := by omega
    have same : max s.retired (max s.successful t.started) = max s.retired s.successful := by
      omega
    exact {
      retired_le := by simpa [Claims.succeed, active] using
        h.retired_le.trans (Nat.le_succ _)
      success_le := by dsimp [Claims.succeed]; have := h.success_le; omega
      issued_le := fun u hu => (h.issued_le u (kept u hu)).trans (Nat.le_succ _)
      visible := by simpa [Claims.succeed, active, same] using h.visible
      held := by
        simpa [Claims.succeed, active, same] using fun u hu => h.held u (kept u hu) }

private theorem Safe.fail {s : Claims} (h : Safe s) (t : Ticket)
    (issued : t ∈ s.tickets) : Safe (s.fail t) where
  retired_le := h.retired_le.trans (Nat.le_succ _)
  success_le := h.success_le.trans (Nat.le_succ _)
  issued_le := by
    intro u hu
    exact (h.issued_le u (List.mem_filter.mp hu).1).trans (Nat.le_succ _)
  visible := by
    dsimp [Claims.fail]
    split
    · rename_i active
      cases current : s.changed with
      | none => simpa [current] using h.held t issued active
      | some c => simpa [current] using h.visible
    · exact h.visible
  held := by
    intro u hu
    exact h.held u (List.mem_filter.mp hu).1

/-- Every callback belongs to an issued ticket and consumes that ticket exactly once. -/
inductive ClaimStep : Claims → Claims → Prop
  | begin (s : Claims) : ClaimStep s s.begin
  | observe (s : Claims) (value : Nat) : ClaimStep s (s.observe value)
  | succeed (s : Claims) (t : Ticket) (issued : t ∈ s.tickets) : ClaimStep s (s.succeed t)
  | fail (s : Claims) (t : Ticket) (issued : t ∈ s.tickets) : ClaimStep s (s.fail t)

/-- Any number of physical choices, overlapping writes, and out-of-order callbacks. -/
inductive ClaimsReachable : Claims → Prop
  | start : ClaimsReachable {}
  | step {s t : Claims} : ClaimsReachable s → ClaimStep s t → ClaimsReachable t

private theorem ClaimsReachable.safe {s : Claims} (h : ClaimsReachable s) : Safe s := by
  induction h with
  | start => constructor <;> simp
  | step _ step ih =>
    cases step with
    | begin => exact ih.begin
    | observe value => exact ih.observe value
    | succeed t issued => exact ih.succeed t issued
    | fail t issued => exact ih.fail t issued

/-- Even before all writes settle, no offered value predates the newest successful write's start. -/
theorem no_resurrected_change {s : Claims} (h : ClaimsReachable s) :
    ∀ c ∈ s.changed, s.successful < c.observed := by
  intro c hc
  have := h.safe.visible c hc
  omega

end Agent

end OpenLogi.LightWrite
