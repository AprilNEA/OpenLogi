module

public import Mathlib.Data.Finset.Disjoint
public import Mathlib.Tactic

/-!
# Linked host switching: local waits and expiry

Rust source: `crates/openlogi-agent-core/src/watchers/host_switch.rs`.

This model follows one accepted request, with any finite number of groups. `paths` includes the
keyboard and every target. A slot holds paths while its session drains or its firmware restore is
owed; a restore may stay owed forever. No bound on the number of retries is assumed.

Correspondence with Rust:
* `overlaps`, `blocked`: `HostSwitchLink::overlaps` and `begin_transition`'s slot scan.
* `wanted`: `manage`'s filter for session retention and successors, in both transition phases.
* `restoreAllowed`: the route-scoped retry filter in `reconcile_recoveries` and `deadline`.
* `waiting`: `TransitionPhase::Waiting`; `acquiring`: `Running` before exclusive access is granted.
* `advance`: `reconcile_transition`, `begin_transition`, and `run_transition`'s exclusive-access
  timeout and final validity check, before `switch_linked_hosts` issues device I/O.
* `abandoned`: expiry, invalidation, shutdown, or replacement by another request. This is terminal
  for the tracked request. Restoration only changes slots, never recreates a request.

`expires` is the original deadline: Rust adds `SWITCH_REQUEST_TIMEOUT` (five seconds) once, at
`request`, or when a session returns `Switch`. Receiving the request, retrying a restore, and
waiting for exclusive access do not renew it. Time uses arbitrary natural-number clock units;
the theorems hold for every finite timeout, not only five seconds.

Assumptions: clock time eventually reaches the deadline; the manager and spawned transition task
get scheduled and their timer/completion events are consumed in finitely many steps; each device
read/write and held-key drain has a deadline. These are fairness and bounded-I/O assumptions, not
an assumption that a missing device returns or a restore succeeds. A request already issuing host
switch writes is outside the queue model: cancelling that write could split a linked group.

The model does not verify Rust compilation, physical device identities, HID++ firmware, or the
exclusive-access implementation. Exclusive access is granted only after the relevant leases are
released, as required by `ReceiverAccess`.
-/

@[expose] public section

namespace OpenLogi.HostSwitch

variable {Route : Type*} [DecidableEq Route]

/-- The paths held by a session or unfinished restore. Restart/departure timers hold no paths. -/
structure Slot (Route : Type*) where
  /-- Keyboard and target routes used by this slot. -/
  paths : Finset Route
  /-- True for running/draining sessions and ready/in-flight restores. -/
  holds : Bool

/-- A shared route, including a shared target even when keyboards differ. -/
def overlaps (a b : Finset Route) : Bool := !Disjoint a b

/-- `begin_transition` waits only for holders of the requested paths. -/
def blocked (paths : Finset Route) (slots : List (Slot Route)) : Bool :=
  slots.any fun slot ↦ slot.holds && overlaps paths slot.paths

/-- `manage` retains and rearms disjoint groups, also while exclusive access is pending. -/
def wanted (moving : Finset Route) (group : Finset Route) : Bool :=
  !overlaps moving group

/-- A retry is suppressed only by exclusive requests that cover one of its paths. -/
def restoreAllowed (paths requested : Finset Route) : Bool :=
  !overlaps paths requested

/-- What can happen to one request before host-switch writes start. -/
inductive Phase
  | waiting
  | acquiring
  | started
  | abandoned
  deriving DecidableEq, Repr

/-- Inputs that may change between manager/task scheduling rounds. -/
structure Inputs (Route : Type*) where
  /-- Monotone-clock observation in this round. -/
  now : ℕ
  /-- The exact original link remains published. -/
  published : Bool
  /-- Shutdown has been requested. -/
  terminal : Bool
  /-- Host device I/O remains enabled. -/
  ioAllowed : Bool
  /-- ReceiverAccess has granted this request's exclusive lease. -/
  granted : Bool
  /-- All groups, including arbitrarily many unrelated unfinished restores. -/
  slots : List (Slot Route)

/-- One scheduling round, with the original paths and deadline fixed. -/
def advance (paths : Finset Route) (expires : ℕ) (i : Inputs Route) : Phase → Phase
  | .waiting =>
      if i.terminal || !i.published || decide (expires ≤ i.now) then .abandoned
      else if blocked paths i.slots then .waiting else .acquiring
  | .acquiring =>
      if expires ≤ i.now then .abandoned
      else if i.granted then
        if i.published && i.ioAllowed then .started else .abandoned
      else .acquiring
  | .started => .started
  | .abandoned => .abandoned

/-- Invalidation, shutdown, and expiry abandon a queued request before testing any slots. -/
theorem invalidated {paths : Finset Route} {expires : ℕ} {i : Inputs Route}
    (h : i.terminal = true ∨ i.published = false ∨ expires ≤ i.now) :
    advance paths expires i .waiting = .abandoned := by
  rcases h with h | h | h <;> simp [advance, h]

/-- Disjoint holders cannot block, no matter how many there are or whether they ever finish. -/
theorem disjoint_holders_do_not_block {paths : Finset Route} {slots : List (Slot Route)}
    (h : ∀ slot ∈ slots, Disjoint paths slot.paths) : blocked paths slots = false := by
  simp only [blocked, List.any_eq_false]
  intro slot hs
  simp [overlaps, h slot hs]

/-- Adding an unrelated session or permanent restore changes no admission decision. -/
theorem unrelated_holder_irrelevant (paths : Finset Route) (slots : List (Slot Route))
    (slot : Slot Route) (h : Disjoint paths slot.paths) :
    blocked paths (slot :: slots) = blocked paths slots := by
  simp [blocked, overlaps, h]

/-- An unrelated group remains wanted while a switch waits or acquires exclusive access. -/
theorem unrelated_session_stays {moving group : Finset Route} (h : Disjoint moving group) :
    wanted moving group = true := by
  simp [wanted, overlaps, h]

/-- An unrelated exclusive request cannot suppress a restore retry. -/
theorem unrelated_exclusive_does_not_suppress_restore {paths requested : Finset Route}
    (h : Disjoint paths requested) : restoreAllowed paths requested = true := by
  simp [restoreAllowed, overlaps, h]

/-- Every actual blocker holds at least one of this request's own paths. -/
theorem blocker_has_shared_path {paths : Finset Route} {slots : List (Slot Route)}
    (h : blocked paths slots = true) :
    ∃ slot ∈ slots, slot.holds = true ∧ ∃ route ∈ paths, route ∈ slot.paths := by
  obtain ⟨slot, hs, hh⟩ := List.any_eq_true.mp h
  obtain ⟨hholds, hoverlap⟩ := Bool.and_eq_true_iff.mp hh
  refine ⟨slot, hs, hholds, ?_⟩
  simpa [overlaps, Finset.disjoint_left] using hoverlap

/-- A still-valid request with no relevant holders proceeds regardless of unrelated slots. -/
theorem ready_proceeds {paths : Finset Route} {expires : ℕ} {i : Inputs Route}
    (hlive : i.published = true) (hstop : i.terminal = false) (htime : i.now < expires)
    (hfree : blocked paths i.slots = false) : advance paths expires i .waiting = .acquiring := by
  simp [advance, hlive, hstop, Nat.not_le.mpr htime, hfree]

/-- Admission cannot skip a draining session or pending restore on a shared route. -/
theorem admission_is_safe {paths : Finset Route} {expires : ℕ} {i : Inputs Route}
    (h : advance paths expires i .waiting = .acquiring) :
    blocked paths i.slots = false ∧ i.now < expires := by
  simp only [advance] at h
  split_ifs at h with hbad hblocked
  have ht : ¬expires ≤ i.now := by
    intro ht
    simp [ht] at hbad
  exact ⟨Bool.eq_false_iff.mpr hblocked, Nat.lt_of_not_ge ht⟩

/-- The two outcomes for one accepted request. Replacement counts as abandonment of that request. -/
def Resolved (phase : Phase) : Prop := phase = .started ∨ phase = .abandoned

/-- At the deadline even an eternally blocked request resolves in the next scheduling round. -/
theorem deadline_resolves (paths : Finset Route) {expires : ℕ} {i : Inputs Route}
    (h : expires ≤ i.now) (phase : Phase) : Resolved (advance paths expires i phase) := by
  cases phase <;> simp [advance, Resolved, h]

/-- Abandonment is permanent: neither a late restore nor an inventory change revives the request. -/
theorem abandoned_stays_abandoned (paths : Finset Route) (expires : ℕ) (i : Inputs Route) :
    advance paths expires i .abandoned = .abandoned := rfl

/-- Any fair, time-progressing execution starts or abandons the request after finitely many rounds.
No progress condition on any of the slots, including overlapping restores, is required. -/
theorem eventually_resolved (paths : Finset Route) (expires : ℕ)
    (input : ℕ → Inputs Route) (phase : ℕ → Phase)
    (step : ∀ n, phase (n + 1) = advance paths expires (input n) (phase n))
    (time_progress : ∀ deadline, ∃ n, deadline ≤ (input n).now) :
    ∃ n, Resolved (phase n) := by
  obtain ⟨n, hn⟩ := time_progress expires
  exact ⟨n + 1, step n ▸ deadline_resolves paths hn (phase n)⟩

/-- With no transition left, the transition filter permits the group to rearm. Firmware ownership
and other exclusive requests still need to clear before the real session can arm. -/
def permitsSession (moving : Option (Finset Route)) (group : Finset Route) : Bool :=
  moving.all fun paths ↦ wanted paths group

/-- Abandoning the transition removes its suppression of successor sessions. -/
theorem abandonment_permits_rearm (group : Finset Route) : permitsSession none group = true := rfl

end OpenLogi.HostSwitch
