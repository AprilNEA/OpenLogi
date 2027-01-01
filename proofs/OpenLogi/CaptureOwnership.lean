module

public import Mathlib.Data.Set.Insert
public import Mathlib.Logic.Relation

/-!
# Gesture-manager firmware ownership by route

Rust sources: `watchers/gesture.rs` and `watchers/capture_session.rs` in `openlogi-agent-core`,
and `session/restore.rs` in `openlogi-device`.

This proof covers only the gesture manager. It does not guarantee exclusion between keyboard and
gesture managers.

Slots use arbitrary physical keys, not routes. A session reserves its original route until ordered
completion, and reserves a handoff destination before sending the stop command. Idle pending
restores may share routes. Before launching a restore task, the manager reserves both the old and
elected routes and checks them against every session and running restore. Other transitions remain
enabled while that independent task waits on native I/O. Its epoch-checked completion releases the
reservations or returns a debt on one of those routes.

Assumptions at the Rust boundary:

* Session completion follows the last native write; no task panic or abortion loses a write.
* A native write that completes changes firmware no more. Gesture-owned `0x1b04` writes use
  write-through, also when a session re-arms after a wake (`rearm_after_wake` in
  `session/capture.rs`). Neither a response deadline nor a withdrawn channel completes an accepted
  native write still in progress.
* Only the manager moves these tokens. A running retry owns its future and lease to completion;
  neither withdrawal nor another route election cancels it or changes its reserved routes.
* This model covers the gesture manager's sessions and restores. Other managers must write disjoint
  controls throughout their lifetimes, not just within one plan publication. The current
  orchestrator's exclusion of keyboard `wanted` alone does not establish that premise.

Cooldowns, dispatch maps and receiver leases can only delay these steps. A stale completion does
nothing. Controls are arbitrary: every clear by an entry must use a route reserved by that entry.
Noninterference means that an otherwise-admissible action on disjoint routes remains enabled. It
does not assert scheduler fairness, availability of an external lease, or native I/O termination.
-/

@[expose] public section

namespace OpenLogi.CaptureOwnership

variable {Key Route Control : Type*}

/-- A tracked session (including teardown), idle debt, or independent restore task. -/
inductive Entry (Route : Type*)
  | session (origin : Route) (handoff : Option Route)
  | pending (route : Route)
  | restoring (origin : Route) (elected : Option Route)

/-- Every route on which this entry may still write. -/
def Entry.reserves : Entry Route → Set Route
  | .session r none => {r}
  | .session r (some next) => {r, next}
  | .pending r => {r}
  | .restoring r none => {r}
  | .restoring r (some next) => {r, next}

/-- A pending restore is not a session that can deliver captured input. -/
def Entry.isSession : Entry Route → Prop
  | .session _ _ => True
  | _ => False

/-- Idle debts cannot write until the manager launches an independent task. -/
def Entry.isWriting : Entry Route → Prop
  | .pending _ => False
  | _ => True

/-- Physical keys index slots. An absent slot includes a cooldown with no firmware ownership. -/
abbrev State (Key Route : Type*) := Key → Option (Entry Route)

/-- No session overlaps another entry, including idle debt and running restores. -/
def Safe (s : State Key Route) : Prop :=
  ∀ i a j b, s i = some a → s j = some b → i ≠ j →
    a.isSession ∨ b.isSession → Disjoint a.reserves b.reserves

/-- Nobody else reserves this route. Used before spawning or sending a handoff command. -/
def Free (s : State Key Route) (i : Key) (r : Route) : Prop :=
  ∀ j b, s j = some b → i ≠ j → r ∉ b.reserves

/-- Running retries exclude all writers; idle debts may overlap their reservations. -/
def FreeOfWriters (s : State Key Route) (i : Key) (r : Route) : Prop :=
  ∀ j b, s j = some b → i ≠ j → b.isWriting → r ∉ b.reserves

variable [DecidableEq Key]

private theorem safe_update {s : State Key Route} (hs : Safe s) {i : Key}
    {a : Entry Route}
    (h : ∀ j b, s j = some b → i ≠ j → a.isSession ∨ b.isSession →
      Disjoint a.reserves b.reserves) : Safe (Function.update s i (some a)) := by
  intro j b k c hb hc hjk hsession
  by_cases hj : j = i
  · subst j
    simp only [Function.update_self, Option.some.injEq] at hb
    subst b
    rw [Function.update_of_ne (Ne.symm hjk)] at hc
    exact h k c hc hjk hsession
  · rw [Function.update_of_ne hj] at hb
    by_cases hk : k = i
    · subst k
      simp only [Function.update_self, Option.some.injEq] at hc
      subst c
      exact (h j b hb (Ne.symm hj) hsession.symm).symm
    · rw [Function.update_of_ne hk] at hc
      exact hs j b k c hb hc hjk hsession

private theorem safe_shrink {s : State Key Route} (hs : Safe s) {i : Key}
    {a b : Entry Route} (ha : s i = some a) (hr : b.reserves ⊆ a.reserves)
    (hk : b.isSession → a.isSession) : Safe (Function.update s i (some b)) := by
  apply safe_update hs
  intro j c hc hij hsession
  exact (hs i a j c ha hc hij (hsession.imp_left hk)).mono_left hr

/-- The manager's nonblocking transitions; native I/O happens between launch and completion. -/
inductive Step : State Key Route → State Key Route → Prop
  /-- New sessions inspect every slot, even if the physical key has just changed. -/
  | start {s i r} (empty : s i = none) (free : Free s i r) :
      Step s (Function.update s i (some (.session r none)))
  /-- Reserve the destination before notifying the session. A busy destination uses shutdown. -/
  | handoff {s i r next} (current : s i = some (.session r none)) (free : Free s i next) :
      Step s (Function.update s i (some (.session r (some next))))
  /-- Completion retains a debt only on an already-reserved route. -/
  | complete {s i a r} (current : s i = some a) (session : a.isSession)
      (reserved : r ∈ a.reserves) :
      Step s (Function.update s i (some (.pending r)))
  /-- A successful restore or a clean ordered completion releases the slot. -/
  | release {s i a} (current : s i = some a) :
      Step s (Function.update s i none)
  /-- Reserve the original and elected routes before starting a restore task. -/
  | retry {s i old next} (current : s i = some (.pending old))
      (free : ∀ r ∈ (Entry.restoring old next).reserves, FreeOfWriters s i r) :
      Step s (Function.update s i (some (.restoring old next)))
  /-- Only task completion can return idle debt, on an already-reserved route. -/
  | restored {s i old next r} (current : s i = some (.restoring old next))
      (reserved : r ∈ (Entry.restoring old next).reserves) :
      Step s (Function.update s i (some (.pending r)))

/-- Every ownership transition preserves separation. -/
theorem Step.safe {s t : State Key Route} (step : Step s t) (hs : Safe s) : Safe t := by
  cases step with
  | start _ free =>
    apply safe_update hs
    intro j b hb hij _
    simpa [Entry.reserves] using Set.disjoint_singleton_left.mpr (free j b hb hij)
  | handoff current free =>
    apply safe_update hs
    intro j b hb hij _
    have old := hs _ _ j b current hb hij (Or.inl trivial)
    simpa [Entry.reserves] using
      Set.disjoint_insert_left.mpr ⟨Set.disjoint_singleton_left.mp old,
        Set.disjoint_singleton_left.mpr (free j b hb hij)⟩
  | complete current _ reserved =>
    apply safe_shrink hs current
    · simpa [Entry.reserves] using Set.singleton_subset_iff.mpr reserved
    · simp [Entry.isSession]
  | @release i _ _ =>
    intro j b k c hb hc hjk hsession
    by_cases hj : j = i
    · subst j; simp at hb
    · rw [Function.update_of_ne hj] at hb
      by_cases hk : k = i
      · subst k; simp at hc
      · rw [Function.update_of_ne hk] at hc
        exact hs j b k c hb hc hjk hsession
  | retry _ free =>
    apply safe_update hs
    intro j b hb hij hsession
    have hbSession : b.isSession := by simpa [Entry.isSession] using hsession
    have writing : b.isWriting := by cases b <;> simp_all [Entry.isSession, Entry.isWriting]
    exact Set.disjoint_left.mpr fun r hr hbr ↦ free r hr j b hb hij writing hbr
  | restored current reserved =>
    apply safe_shrink hs current
    · simpa [Entry.reserves] using Set.singleton_subset_iff.mpr reserved
    · simp [Entry.isSession]

/-- Replacing another slot cannot block a free route outside the new reservations. -/
theorem Free.frame {s : State Key Route} {i blocked : Key} {r : Route} {a : Entry Route}
    (free : Free s i r) (disjoint : r ∉ a.reserves) :
    Free (Function.update s blocked (some a)) i r := by
  intro j b hb hij
  by_cases hj : j = blocked
  · subst j
    simp only [Function.update_self, Option.some.injEq] at hb
    exact hb ▸ disjoint
  · rw [Function.update_of_ne hj] at hb
    exact free j b hb hij

/-- A restore can stall forever without disabling admission on a disjoint route. -/
theorem restore_does_not_block_unrelated_start {s : State Key Route}
    {i blocked : Key} {r old : Route} {next : Option Route}
    (different : i ≠ blocked) (empty : s i = none) (free : Free s i r)
    (disjoint : r ∉ (Entry.restoring old next).reserves) :
    let framed := Function.update s blocked (some (.restoring old next))
    Step framed (Function.update framed i (some (.session r none))) := by
  apply Step.start
  · simpa [Function.update_of_ne different] using empty
  · exact free.frame disjoint

/-- A stalled restore also leaves an unrelated session's handoff enabled. -/
theorem restore_does_not_block_unrelated_handoff {s : State Key Route}
    {i blocked : Key} {r destination old : Route} {next : Option Route}
    (different : i ≠ blocked) (current : s i = some (.session r none))
    (free : Free s i destination)
    (disjoint : destination ∉ (Entry.restoring old next).reserves) :
    let framed := Function.update s blocked (some (.restoring old next))
    Step framed (Function.update framed i (some (.session r (some destination)))) := by
  apply Step.handoff
  · simpa [Function.update_of_ne different] using current
  · exact free.frame disjoint

/-- Ordered completion of another slot never waits for a stalled restore. -/
theorem restore_does_not_block_unrelated_release {s : State Key Route}
    {i blocked : Key} {a : Entry Route} {old : Route} {next : Option Route}
    (different : i ≠ blocked) (current : s i = some a) :
    let framed := Function.update s blocked (some (.restoring old next))
    Step framed (Function.update framed i none) := by
  apply Step.release
  simpa [Function.update_of_ne different] using current

/-- Reachability starts with no firmware owner. -/
def Reachable (s : State Key Route) : Prop := Relation.ReflTransGen Step (fun _ ↦ none) s

/-- Separation holds for arbitrarily many keys, routes, rekeys and failed attempts. -/
theorem Reachable.safe {s : State Key Route} (h : Reachable s) : Safe s := by
  induction h with
  | refl => intro i a j b ha; simp at ha
  | tail _ step ih => exact step.safe ih

/-- A clear records its issuer and control. Only the issuer's reserved routes carry its writes. -/
def CanClear (s : State Key Route) (issuer : Key) (r : Route) (_c : Control) : Prop :=
  ∃ entry, s issuer = some entry ∧ r ∈ entry.reserves

/-- No other session or pending restore can clear any control on a live session's route. -/
theorem no_other_clear {s : State Key Route} (h : Reachable s) {owner other : Key}
    {r : Route} {next : Option Route} (active : s owner = some (.session r next))
    (different : owner ≠ other) (c : Control) : ¬ CanClear s other r c := by
  rintro ⟨entry, present, writes⟩
  have separated := h.safe owner _ other entry active present different (Or.inl trivial)
  have reserved : r ∈ (Entry.session r next).reserves := by
    cases next <;> simp [Entry.reserves]
  exact Set.disjoint_left.mp separated reserved writes

end OpenLogi.CaptureOwnership
