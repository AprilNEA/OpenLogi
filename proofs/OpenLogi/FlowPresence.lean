module

public import Mathlib.Algebra.BigOperators.Group.Finset.Basic
public import Mathlib.Algebra.Order.BigOperators.Group.Finset
public import Mathlib.Data.Fintype.BigOperators
public import Mathlib.Data.Fintype.Prod
public import Mathlib.Data.Fintype.Pi
public import Mathlib.Order.OrderIsoNat
public import Mathlib.Order.Prod.Lex.Basic

/-!
# Flow presence: causal holds and finite report exchanges

Rust sources, in `crates/openlogi-agent-core/src/flow/`:

* `devices.rs`: `Holder`, `Hold`, `is_here`, `is_reported`, `assign_holders`.
* `devices/presence.rs`: `peer_reported`, `peer_holds`, `connection_started`.
* `handoff.rs`: the revision saved separately for each device's first arrival.
* `runtime/sender.rs`: the revision attached to a request.
* `runtime/actor.rs`: publishing on presence/report changes and when a sender task finishes.

The two models separate the obligations:

* `Causal.Network` interleaves source publications, requests, arrivals, task completion, and the
  executable local presence operations. Its invariant is proved from reachability, without an
  online-witness assumption. Every issued stamp is older than the current source revision or
  belongs to an unfinished sender task. `Causal.Network.isHere_iff` proves recovery once inventories
  are correct, sender tasks finish and the newest publications arrive. Both peers supply revisions.
  `old_state_keeps_hold` proves that an older or equal state cannot release a hold.
* `Report` erases the revisions and permits a negative state to release any hold of its sender.
  This overapproximates both the revision rule and the legacy confirmation rule. `reports_stop`
  proves termination even with that freedom, for arbitrary initial holders and queued states.
  There are finitely many computers and configured devices. A state delivered out of order
  discards all older revisions, and each state either arrives or the connection ends.

No clocks are compared. `Place`, where a device was last known to be, is outside these models.
The Rust position-evidence admission guard is also outside these models: Rust retains
per-device request/arrival boundaries after local reconnection, rejects older claims,
and drops whole states at or before a recorded boundary. These theorems do not prove
a refinement from that guard and `Place` to the holder model.
The causal theorem does not cover old peers: `legacy_hold_can_stay` retains their counterexample.
-/

@[expose] public section

namespace OpenLogi.FlowPresence

variable {Host Device : Type*} [DecidableEq Host] [Fintype Device]

/-- `Holder`, with the causal evidence erased for the report-exchange abstraction. -/
inductive Holder (Host : Type*)
  | unclaimed
  | peer (key : Host)
  | letGo
  deriving DecidableEq

/-- Whether the holder is a peer. -/
def Holder.isPeer : Holder Host → Bool
  | peer .. => true
  | _ => false

/-- One device in one published state; `held` can be false even while the inventory lists it. -/
structure Snapshot where
  /-- The source inventory's observation. -/
  online : Bool
  /-- What the source tells its peers. -/
  held : Bool

/-- A cached peer state can release evidence only when strictly newer and negative. `none` is
the legacy unconfirmed case. -/
def reconcile (revision : Option ℕ) (latest : ℕ) (listed : Bool) : Bool :=
  revision.any fun since ↦ decide (since < latest) && !listed

/-- A state sent before a request, including the request's own publication, cannot end its hold. -/
theorem old_state_keeps_hold {since latest : ℕ} (h : latest ≤ since) (listed : Bool) :
    reconcile (some since) latest listed = false := by
  simp [reconcile, Nat.not_lt_of_ge h]

/-- The state that overtook the arrival is sufficient even when the result arrives last. -/
theorem overtaken_hold_is_released : reconcile (some 2) 3 false = true := rfl

/-- Without the optional revision, repeated negative reports still cannot release a legacy hold. -/
theorem legacy_hold_can_stay (latest : ℕ) : reconcile none latest false = false := rfl

namespace Causal

/-- The three Rust `Hold` cases, before the report proof erases their evidence. -/
inductive Hold
  | unconfirmed
  | revision (since : ℕ)
  | previousConnection
  deriving DecidableEq

/-- The executable holder used to compare individual transitions with Rust. -/
inductive Holder (Host : Type*)
  | unclaimed
  | peer (key : Host) (since : Hold)
  | letGo
  deriving DecidableEq

/-- Whether a negative state may release this hold. -/
def Hold.releasedBy : Hold → ℕ → Bool
  | .unconfirmed, _ => false
  | .revision since, latest => reconcile (some since) latest false
  | .previousConnection, _ => true

/-- One device's local view, including cached reports from each peer. -/
structure Presence (Host : Type*) where
  /-- The local inventory bit. -/
  online : Bool
  /-- The current holder. -/
  holder : Holder Host
  /-- Cached source revision and reported bit. -/
  last : Host → Option (ℕ × Bool)

namespace Presence

/-- Rust `is_here`. -/
def isHere (s : Presence Host) : Bool :=
  s.online && match s.holder with | .peer .. => false | _ => true

/-- Rust `is_reported`. -/
def held (s : Presence Host) : Bool := s.online && decide (s.holder = .unclaimed)

/-- Rust `peer_reported`, including stale-state rejection and the first-state rule. -/
def report (s : Presence Host) (p : Host) (revision : ℕ) (listed : Bool) : Presence Host :=
  if (s.last p).any (fun last ↦ decide (revision ≤ last.1)) then s else
  { s with
    holder := if listed then
      match s.holder with
      | .peer key since =>
        if key = p then .peer p (.revision (match since with
          | .revision old => max old revision | _ => revision))
        else if (s.last p).any (! ·.2) then .peer p (.revision revision) else s.holder
      | _ => if (s.last p).any (! ·.2) then .peer p (.revision revision) else s.holder
    else match s.holder with
      | .peer key since => if key = p ∧ since.releasedBy revision then .letGo else s.holder
      | _ => s.holder
    last := Function.update s.last p (some (revision, listed)) }

/-- Rust `peer_holds`: reconcile a request or arrival against the cached state immediately. -/
def claim (s : Presence Host) (p : Host) (revision : Option ℕ) : Presence Host :=
  let since := revision.map Hold.revision |>.getD .unconfirmed
  { s with holder := match s.last p with
    | some (latest, true) => .peer p (.revision (max (revision.getD 0) latest))
    | some (latest, false) => if since.releasedBy latest then .letGo else .peer p since
    | none => .peer p since }

/-- Rust `inventory_changed` for a device present in the new inventory. -/
def inventory (s : Presence Host) (online fresh : Bool) : Presence Host :=
  { s with online, holder := if fresh || (online && !s.online) then .unclaimed else s.holder }

/-- Rust `local_arrived`, based on a verified radio link. -/
def arrive (s : Presence Host) : Presence Host :=
  { s with online := true, holder := .unclaimed }

/-- Rust `connection_started`: clear the cached state and allow the next negative state. -/
def connect (s : Presence Host) (p : Host) : Presence Host :=
  { s with
    holder := match s.holder with
      | .peer key _ => if key = p then .peer p .previousConnection else s.holder
      | _ => s.holder
    last := Function.update s.last p none }

end Presence

/-- The reported failure sequence with a revision-bearing result. The local inventory never
sees a departure; the positive state is overtaken and the result arrives after the negative one. -/
theorem returned_device_is_here :
    let start : Presence Unit := ⟨true, .unclaimed, fun _ ↦ none⟩
    let connected := start.report () 1 false
    let overtaken := connected.report () 3 false
    let result := overtaken.claim () (some 2)
    result.isHere = true ∧ result.held = false := by decide

end Causal

namespace Causal

/-- A source's publications and issued evidence. `issued` retains stamps for delayed results and
replays; `active` is the request whose bounded sender task has not finished. -/
structure Source where
  /-- The latest source revision. -/
  revision : ℕ
  /-- Publications at revisions up to `revision`; later entries are not observable. -/
  history : ℕ → Snapshot
  /-- Revision fields that requests or arrivals may carry. -/
  issued : List ℕ
  /-- A request awaiting the sender's final publication. -/
  active : Option ℕ

namespace Source

/-- Publish a fresh revision, even if its payload did not change. -/
def publish (s : Source) (snapshot : Snapshot) : Source :=
  { s with
    revision := s.revision + 1
    history := Function.update s.history (s.revision + 1) snapshot }

/-- Sample after the HID reads. The source inventory need not still list the device. -/
def request (s : Source) : Source :=
  { s with issued := s.revision :: s.issued, active := some s.revision }

/-- Each first arrival saves its stamp before the actor publishes the observed devices. -/
def arrival (s : Source) (snapshot : Snapshot) : Source :=
  { s with issued := s.revision :: s.issued }.publish snapshot

/-- `Actor::sent` publishes after the request's snapshot, including timeout and cancel paths. -/
def finish (s : Source) (snapshot : Snapshot) : Source :=
  { s.publish snapshot with active := none }

/-- Source events. Payload validity follows from Rust `is_reported`; it says nothing about
inventory freshness. A HID check and the request snapshot are separate events: a publication may
intervene, so `request` deliberately has no online precondition. -/
inductive Step : Source → Source → Prop
  | publish (s : Source) (m : Snapshot) (valid : m.held = true → m.online = true) :
      Step s (s.publish m)
  | request (s : Source) (idle : s.active = none) : Step s s.request
  | arrival (s : Source) (m : Snapshot) (valid : m.held = true → m.online = true) :
      Step s (s.arrival m)
  | finish (s : Source) (m : Snapshot) (valid : m.held = true → m.online = true) :
      Step s (s.finish m)

private structure Ok (s : Source) : Prop where
  reports : ∀ r, r ≤ s.revision → (s.history r).held = true → (s.history r).online = true
  issued : ∀ r ∈ s.issued, r ≤ s.revision ∧ (r = s.revision → s.active = some r)

private structure Advances (s t : Source) : Prop where
  revision : s.revision ≤ t.revision
  history : ∀ r, r ≤ s.revision → t.history r = s.history r
  issued : ∀ r ∈ s.issued, r ∈ t.issued

private theorem Ok.step {s t : Source} (h : Ok s) (step : Step s t) :
    Ok t ∧ Advances s t := by
  have published (m : Snapshot) (valid : m.held = true → m.online = true) :
      Ok (s.publish m) ∧ Advances s (s.publish m) := by
    refine ⟨⟨fun r hr ↦ ?_, fun r mem ↦ ?_⟩, ⟨by simp [publish], ?_, ?_⟩⟩
    · by_cases eq : r = s.revision + 1
      · simpa [publish, eq] using valid
      · simpa [publish, Function.update_of_ne eq] using h.reports r (by
          change r ≤ s.revision + 1 at hr
          omega)
    · have := (h.issued r mem).1
      exact ⟨by change r ≤ s.revision + 1; omega, by
        change r = s.revision + 1 → _
        omega⟩
    · intro r hr
      simp [publish, Function.update_of_ne (show r ≠ s.revision + 1 by omega)]
    · exact fun _ mem ↦ mem
  cases step with
  | publish m valid => exact published m valid
  | request idle =>
    refine ⟨⟨h.reports, ?_⟩, ⟨le_rfl, fun _ _ ↦ rfl, ?_⟩⟩
    · intro r mem
      simp only [request, List.mem_cons] at mem
      rcases mem with rfl | mem
      · exact ⟨le_rfl, fun _ ↦ rfl⟩
      · exact ⟨(h.issued r mem).1, fun eq ↦ by simp [request, eq]⟩
    · exact fun _ mem ↦ List.mem_cons_of_mem _ mem
  | arrival m valid =>
    obtain ⟨hp, ha⟩ := published m valid
    refine ⟨⟨hp.reports, ?_⟩, ⟨ha.revision, ha.history, ?_⟩⟩
    · intro r mem
      simp only [arrival, publish, List.mem_cons] at mem
      have : r ≤ s.revision := mem.elim (fun eq ↦ eq.le) (fun mem ↦ (h.issued r mem).1)
      exact ⟨by change r ≤ s.revision + 1; omega, by
        change r = s.revision + 1 → _
        omega⟩
    · exact fun _ mem ↦ List.mem_cons_of_mem _ mem
  | finish m valid =>
    obtain ⟨hp, ha⟩ := published m valid
    refine ⟨⟨hp.reports, ?_⟩, ⟨ha.revision, ha.history, ha.issued⟩⟩
    intro r mem
    have := (h.issued r mem).1
    exact ⟨by change r ≤ s.revision + 1; omega, by
      change r = s.revision + 1 → _
      omega⟩

/-- A successful HID read may precede an empty publication and a request sampling that same
revision. No online publication at or after the stamp exists until the task finishes. -/
theorem request_can_sample_absence :
    let start : Source := ⟨0, fun _ ↦ ⟨true, true⟩, [], none⟩
    let departed := start.publish ⟨false, false⟩
    let requested := departed.request
    Step start departed ∧ Step departed requested ∧ requested.issued = [1] ∧
      ∀ r, 1 ≤ r → r ≤ requested.revision → (requested.history r).online = false := by
  refine ⟨Step.publish _ _ (by simp), Step.request _ rfl, rfl, ?_⟩
  intro r lo hi
  have eq : r = 1 := by change r ≤ 1 at hi; omega
  subst r
  rfl

end Source

/-- One receiver and all source histories relevant to it. Reports may arrive in any order;
issued stamps may be received or replayed at any time. Source and receiver events can interleave.
The model permits additional source publications and arbitrary stale inventories. -/
structure Network (Host : Type*) where
  /-- The receiver's Rust presence state. -/
  view : Presence Host
  /-- Publications and unfinished sender tasks at every source. -/
  source : Host → Source

namespace Network

/-- Replace the source that took one event. -/
def atSource (s : Network Host) (p : Host) (source : Source) : Network Host :=
  { s with source := Function.update s.source p source }

/-- Events affecting this receiver's view. Successful HID checks may precede arbitrary source
publications before the request event. Modern peers always send a revision. -/
inductive Step (here : Host) : Network Host → Network Host → Prop
  | source (s : Network Host) (p : Host) {t : Source} (event : Source.Step (s.source p) t) :
      Step here s (s.atSource p t)
  | report (s : Network Host) {p : Host} (ne : p ≠ here) (r : ℕ)
      (sent : r ≤ (s.source p).revision) :
      Step here s { s with view := s.view.report p r ((s.source p).history r).held }
  | claim (s : Network Host) {p : Host} (ne : p ≠ here) (r : ℕ)
      (issued : r ∈ (s.source p).issued) :
      Step here s { s with view := s.view.claim p (some r) }
  | inventory (s : Network Host) (online fresh : Bool) :
      Step here s { s with view := s.view.inventory online fresh }
  | arrive (s : Network Host) : Step here s { s with view := s.view.arrive }
  | connect (s : Network Host) (p : Host) :
      Step here s { s with view := s.view.connect p }

/-- Reachability starts without peer claims or cached reports. -/
inductive Reachable (here : Host) : Network Host → Prop
  | start (online : Bool) (snapshots : Host → Snapshot)
      (valid : ∀ p, (snapshots p).held = true → (snapshots p).online = true) :
      Reachable here ⟨⟨online, .unclaimed, fun _ ↦ none⟩,
        fun p ↦ ⟨0, fun _ ↦ snapshots p, [], none⟩⟩
  | step {s t : Network Host} : Reachable here s → Step here s t → Reachable here t

private def Evidence (s : Source) (r : ℕ) : Prop :=
  r ≤ s.revision ∧ (r ∈ s.issued ∨ (s.history r).held = true)

private def HoldOk (s : Network Host) (p : Host) : Hold → Prop
  | .unconfirmed => False
  | .previousConnection => s.view.last p = none
  | .revision r => Evidence (s.source p) r ∧
      ∀ latest, s.view.last p = some (latest, false) → latest ≤ r

private structure Ok (here : Host) (s : Network Host) : Prop where
  source : ∀ p, Source.Ok (s.source p)
  last : ∀ p r listed, s.view.last p = some (r, listed) →
    r ≤ (s.source p).revision ∧ listed = ((s.source p).history r).held
  holder : ∀ p since, s.view.holder = .peer p since → p ≠ here ∧ HoldOk s p since

private theorem Evidence.advance {s t : Source} (ha : Source.Advances s t) {r : ℕ}
    (h : Evidence s r) : Evidence t r := by
  refine ⟨h.1.trans ha.revision, h.2.imp (ha.issued r) ?_⟩
  rw [ha.history r h.1]
  exact id

private theorem Ok.atSource {here : Host} {s : Network Host} (h : Ok here s) (p : Host)
    {t : Source} (event : Source.Step (s.source p) t) : Ok here (s.atSource p t) := by
  obtain ⟨ht, ha⟩ := (h.source p).step event
  refine ⟨?_, ?_, ?_⟩
  · intro q
    by_cases eq : q = p
    · simpa [Network.atSource, eq] using ht
    · simpa [Network.atSource, Function.update_of_ne eq] using h.source q
  · intro q r listed last
    obtain ⟨hr, hl⟩ := h.last q r listed last
    by_cases eq : q = p
    · subst q
      simpa [Network.atSource, ha.history r hr] using And.intro (hr.trans ha.revision) hl
    · simpa [Network.atSource, Function.update_of_ne eq] using And.intro hr hl
  · intro q since holder
    obtain ⟨hne, hh⟩ := h.holder q since holder
    refine ⟨hne, ?_⟩
    cases since with
    | unconfirmed => exact hh
    | previousConnection => exact hh
    | revision r =>
      refine ⟨?_, hh.2⟩
      by_cases eq : q = p
      · subst q
        simpa [Network.atSource] using hh.1.advance ha
      · simpa [Network.atSource, Function.update_of_ne eq] using hh.1

private theorem Ok.report {here : Host} {s : Network Host} (h : Ok here s)
    {p : Host} (ne : p ≠ here) (r : ℕ) (sent : r ≤ (s.source p).revision) :
    Ok here { s with view := s.view.report p r ((s.source p).history r).held } := by
  by_cases stale : (s.view.last p).any (fun last ↦ decide (r ≤ last.1)) = true
  · simpa [Presence.report, stale] using h
  have accept : (s.view.last p).any (fun last ↦ decide (r ≤ last.1)) = false :=
    Bool.eq_false_iff.mpr stale
  let listed := ((s.source p).history r).held
  refine ⟨h.source, ?_, ?_⟩
  · intro q rev bit last
    by_cases eq : q = p
    · subst q
      simp only [Presence.report, accept, Bool.false_eq_true, ↓reduceIte,
        Function.update_self] at last
      cases last
      exact ⟨sent, rfl⟩
    · exact h.last q rev bit (by
        simpa [Presence.report, accept, Function.update_of_ne eq] using last)
  · intro q since holder
    change (s.view.report p r listed).holder = .peer q since at holder
    simp only [Presence.report, accept, Bool.false_eq_true, ↓reduceIte] at holder
    cases bit : listed with
    | false =>
      simp only [bit, Bool.false_eq_true, ↓reduceIte] at holder
      cases old : s.view.holder with
      | unclaimed => simp [old] at holder
      | letGo => simp [old] at holder
      | peer key boundary =>
        simp only [old] at holder
        split_ifs at holder with released
        · cases holder
          obtain ⟨hn, hh⟩ := h.holder q since old
          refine ⟨hn, ?_⟩
          by_cases eq : q = p
          · subst q
            cases since with
            | unconfirmed => exact hh
            | previousConnection => simp [Hold.releasedBy] at released
            | revision stamp =>
              refine ⟨hh.1, ?_⟩
              intro latest last
              simp only [Presence.report, accept, Bool.false_eq_true, ↓reduceIte,
                Function.update_self, Option.some.injEq, Prod.mk.injEq] at last
              have : ¬ stamp < r := by
                simpa [Hold.releasedBy, reconcile] using released
              omega
          · cases since with
            | unconfirmed => exact hh
            | previousConnection =>
              simpa [HoldOk, Presence.report, accept, Function.update_of_ne eq] using hh
            | revision stamp =>
              exact ⟨hh.1, fun latest last ↦ hh.2 latest (by
                simpa [Presence.report, accept, Function.update_of_ne eq] using last)⟩
    | true =>
      have ev : Evidence (s.source p) r := ⟨sent, Or.inr bit⟩
      have fresh (stamp : ℕ) (ev : Evidence (s.source p) stamp) :
          p ≠ here ∧ HoldOk { s with view := s.view.report p r listed } p (.revision stamp) := by
        refine ⟨ne, ev, ?_⟩
        intro latest last
        simp [Presence.report, accept, bit, Function.update_self] at last
      simp only [bit, ↓reduceIte] at holder
      cases old : s.view.holder with
      | unclaimed =>
        simp only [old] at holder
        split_ifs at holder
        · cases holder; exact fresh r ev
      | letGo =>
        simp only [old] at holder
        split_ifs at holder
        · cases holder; exact fresh r ev
      | peer key boundary =>
        simp only [old] at holder
        split_ifs at holder with eq edge
        · subst key
          cases holder
          cases boundary with
          | unconfirmed => exact fresh r ev
          | previousConnection => exact fresh r ev
          | revision stamp =>
            have hh := (h.holder p (.revision stamp) old).2.1
            exact fresh (max stamp r) (by
              rcases le_total stamp r with le | le
              · simpa [max_eq_right le] using ev
              · simpa [max_eq_left le] using hh)
        · cases holder; exact fresh r ev
        · cases holder
          obtain ⟨hn, hh⟩ := h.holder q since old
          refine ⟨hn, ?_⟩
          cases since with
          | unconfirmed => exact hh
          | previousConnection =>
            simpa [HoldOk, Presence.report, accept, Function.update_of_ne eq] using hh
          | revision stamp =>
            exact ⟨hh.1, fun latest last ↦ hh.2 latest (by
              simpa [Presence.report, accept, Function.update_of_ne eq] using last)⟩

omit [DecidableEq Host] in
private theorem Ok.claim {here : Host} {s : Network Host} (h : Ok here s)
    {p : Host} (ne : p ≠ here) (r : ℕ) (issued : r ∈ (s.source p).issued) :
    Ok here { s with view := s.view.claim p (some r) } := by
  have ev : Evidence (s.source p) r := ⟨((h.source p).issued r issued).1, Or.inl issued⟩
  refine ⟨h.source, h.last, ?_⟩
  intro q since holder
  simp only [Presence.claim, Option.map_some, Option.getD_some] at holder
  cases cached : s.view.last p with
  | none =>
    simp only [cached] at holder
    obtain ⟨hp, hb⟩ := Holder.peer.inj holder
    subst q; subst since
    exact ⟨ne, ev, fun latest last ↦ by simp [Presence.claim, cached] at last⟩
  | some pair =>
    obtain ⟨latest, bit⟩ := pair
    cases bit with
    | false =>
      simp only [cached] at holder
      split_ifs at holder with released
      obtain ⟨hp, hb⟩ := Holder.peer.inj holder
      subst q; subst since
      refine ⟨ne, ev, ?_⟩
      intro rev last
      have bound : latest ≤ r := by simpa [Hold.releasedBy, reconcile] using released
      have eq : latest = rev := by simpa [Presence.claim, cached] using last
      omega
    | true =>
      simp only [cached] at holder
      obtain ⟨hp, hb⟩ := Holder.peer.inj holder
      subst q; subst since
      have hl := h.last p latest true cached
      refine ⟨ne, ?_, ?_⟩
      · rcases le_total r latest with le | le
        · simpa [max_eq_right le] using
            (show Evidence (s.source p) latest from ⟨hl.1, Or.inr hl.2.symm⟩)
        · simpa [max_eq_left le] using ev
      · intro rev last
        simp [Presence.claim, cached] at last

private theorem Ok.step {here : Host} {s t : Network Host} (h : Ok here s)
    (event : Step here s t) : Ok here t := by
  cases event with
  | source p event => exact h.atSource p event
  | report ne r sent => exact h.report ne r sent
  | claim ne r issued => exact h.claim ne r issued
  | inventory online fresh =>
    refine ⟨h.source, h.last, ?_⟩
    intro p since holder
    simp only [Presence.inventory] at holder
    split_ifs at holder
    exact h.holder p since holder
  | arrive =>
    refine ⟨h.source, h.last, ?_⟩
    intro p since holder
    cases holder
  | connect p =>
    refine ⟨h.source, ?_, ?_⟩
    · intro q r listed last
      by_cases eq : q = p
      · simp [Presence.connect, eq] at last
      · exact h.last q r listed (by
          simpa [Presence.connect, Function.update_of_ne eq] using last)
    · intro q since holder
      simp only [Presence.connect] at holder
      cases old : s.view.holder with
      | unclaimed => simp [old] at holder
      | letGo => simp [old] at holder
      | peer key boundary =>
        simp only [old] at holder
        split_ifs at holder with eq
        · subst key
          obtain ⟨hp, hb⟩ := Holder.peer.inj holder
          subst q; subst since
          exact ⟨(h.holder p boundary old).1, by simp [HoldOk, Presence.connect]⟩
        · obtain ⟨hp, hb⟩ := Holder.peer.inj holder
          subst q; subst since
          obtain ⟨hn, hh⟩ := h.holder key boundary old
          refine ⟨hn, ?_⟩
          cases boundary with
          | unconfirmed => exact hh
          | previousConnection =>
            simpa [HoldOk, Presence.connect, Function.update_of_ne eq] using hh
          | revision stamp =>
            exact ⟨hh.1, fun latest last ↦ hh.2 latest (by
              simpa [Presence.connect, Function.update_of_ne eq] using last)⟩

private theorem Reachable.ok {here : Host} {s : Network Host} (h : Reachable here s) :
    Ok here s := by
  induction h with
  | start online snapshots valid =>
    refine ⟨?_, ?_, ?_⟩
    · intro p
      exact ⟨fun _ _ ↦ valid p, by simp⟩
    · simp
    · simp
  | step _ event ih => exact ih.step event

/-- Physical and message quiescence. Inventories reflect the actual host, sender tasks have
finished, and each source's newest publication has reached this receiver. These are environmental
progress conditions, not assumptions about the holder or its revision evidence. -/
structure Settled (here : Host) (actual : Option Host) (s : Network Host) : Prop where
  /-- The local inventory has caught up. -/
  inventory : s.view.online = true ↔ actual = some here
  /-- Each source's current publication uses its settled inventory. -/
  sources : ∀ p, p ≠ here →
    (((s.source p).history (s.source p).revision).online = true ↔ actual = some p)
  /-- Every request has reached its mandatory final publication. -/
  finished : ∀ p, (s.source p).active = none
  /-- The latest source state is cached, regardless of earlier delivery order. -/
  delivered : ∀ p, p ≠ here → s.view.last p =
    some ((s.source p).revision, ((s.source p).history (s.source p).revision).held)

/-- Every reachable modern-peer state identifies the actual host after inventories, tasks and
publications settle. There is no unconfirmed-hold exception and no assumed online witness. -/
theorem isHere_iff {here : Host} {actual : Option Host} {s : Network Host}
    (reachable : Reachable here s) (settled : Settled here actual s) :
    s.view.isHere = true ↔ actual = some here := by
  have h := reachable.ok
  constructor
  · intro hh
    by_cases online : s.view.online = true
    · exact settled.inventory.mp online
    · simp [Presence.isHere, Bool.eq_false_iff.mpr online] at hh
  · intro actual_here
    have online := settled.inventory.mpr actual_here
    cases holder : s.view.holder with
    | unclaimed => simp [Presence.isHere, holder, online]
    | letGo => simp [Presence.isHere, holder, online]
    | peer p since =>
      obtain ⟨ne, hh⟩ := h.holder p since holder
      have absent : ((s.source p).history (s.source p).revision).online ≠ true := by
        intro hp
        have eq := (settled.sources p ne).mp hp
        simp only [actual_here, Option.some.injEq] at eq
        exact ne eq.symm
      have negative : ((s.source p).history (s.source p).revision).held = false :=
        Bool.eq_false_iff.mpr fun held ↦ absent ((h.source p).reports _ le_rfl held)
      have cached := settled.delivered p ne
      rw [negative] at cached
      cases since with
      | unconfirmed => exact hh.elim
      | previousConnection => simp [HoldOk, cached] at hh
      | revision stamp =>
        obtain ⟨evidence, normalized⟩ := hh
        have eq : stamp = (s.source p).revision :=
          Nat.le_antisymm evidence.1 (normalized _ cached)
        rcases evidence.2 with issued | positive
        · have active := ((h.source p).issued stamp issued).2 eq
          rw [settled.finished p] at active
          contradiction
        · rw [eq, negative] at positive
          contradiction

end Network

end Causal

/-- All devices and queued states, with revision numbers erased but their ordering retained. -/
structure State (Host Device : Type*) where
  /-- `LocalDevice::online`. -/
  online : Host → Device → Bool
  /-- `LocalDevice::holder`, with its causal boundary erased. -/
  holder : Host → Device → Holder Host
  /-- The newest accepted report, never an older out-of-order state. -/
  last : Host → Host → Option (Device → Bool)
  /-- Published state not yet sent to this destination. -/
  unsent : Host → Host → Bool
  /-- Reports in revision order, oldest first. -/
  states : Host → Host → List (Device → Bool)

/-- Replace one directed link. -/
def setAt {α : Type*} (f : Host → Host → α) (p h : Host) (a : α) : Host → Host → α :=
  fun p' h' ↦ if p' = p ∧ h' = h then a else f p' h'

namespace State

/-- `LocalDevice::is_here`. -/
def isHere (s : State Host Device) (h : Host) (d : Device) : Bool :=
  s.online h d && !(s.holder h d).isPeer

/-- `LocalDevice::is_reported`. -/
def held (s : State Host Device) (h : Host) (d : Device) : Bool :=
  s.online h d && decide (s.holder h d = .unclaimed)

/-- Both presence and advertised ownership changes trigger publication. In particular,
`unclaimed → letGo` changes `held` without changing `isHere`. -/
def assign (s : State Host Device) (h : Host) (holders : Device → Holder Host) :
    State Host Device :=
  let s' := { s with holder := Function.update s.holder h holders }
  { s' with
    unsent := fun p q ↦ s.unsent p q || decide (p = h ∧ ∃ d,
      s'.isHere h d ≠ s.isHere h d ∨ s'.held h d ≠ s.held h d) }

/-- Positive edges start holds; a negative state may release its sender's hold. The `release`
permission is arbitrary, so this abstraction includes both modern and legacy peers. -/
def reported (peer : Host) (last : Option Bool) (listed release : Bool) (holder : Holder Host) :
    Holder Host :=
  if listed then
    if last = some false then .peer peer else holder
  else if holder = .peer peer ∧ release then .letGo else holder

/-- Send the newest publication, coalescing earlier unsent publications. -/
def send (s : State Host Device) (p h : Host) : State Host Device :=
  { s with
    unsent := setAt s.unsent p h false
    states := setAt s.states p h (s.states p h ++ [s.held p]) }

/-- Accept one report and discard older revisions. -/
def receive (s : State Host Device) (p h : Host) (listed release : Device → Bool)
    (newer : List (Device → Bool)) : State Host Device :=
  { s.assign h fun d ↦ reported p ((s.last h p).map (· d)) (listed d) (release d)
      (s.holder h d) with
    last := setAt s.last h p (some listed)
    states := setAt s.states p h newer }

end State

/-- Reports only: inventories, physical devices and incoming claims do not change during a run. -/
inductive Report : State Host Device → State Host Device → Prop
  | send (s : State Host Device) {p h : Host} (hne : p ≠ h) (hs : s.unsent p h) :
      Report s (s.send p h)
  | receive (s : State Host Device) {p h : Host} (hne : p ≠ h)
      {older newer : List (Device → Bool)} {listed : Device → Bool} (release : Device → Bool)
      (hs : s.states p h = older ++ listed :: newer) :
      Report s (s.receive p h listed release newer)

private def changes : Option Bool → List Bool → ℕ
  | _, [] => 0
  | last, listed :: reports => (if last = some listed then 0 else 1) + changes (some listed) reports

private theorem changes_drop (last : Option Bool) (older : List Bool) (listed : Bool)
    (newer : List Bool) :
    changes (some listed) newer + (if last = some listed then 0 else 1) ≤
      changes last (older ++ listed :: newer) := by
  induction older generalizing last with
  | nil => simp [changes, Nat.add_comm]
  | cons a older ih =>
    have := ih (some a)
    simp only [List.cons_append, changes]
    by_cases h₁ : last = some a
    · subst h₁
      simpa using this
    · split_ifs at this ⊢ <;> omega

private theorem changes_last (last : Option Bool) (reports : List Bool) (a b : Bool) :
    changes last (reports ++ [a]) ≤ changes last (reports ++ [b]) + 1 := by
  induction reports generalizing last with
  | nil =>
    simp only [List.nil_append, changes]
    split_ifs <;> omega
  | cons c reports ih =>
    have := ih (some c)
    simp only [List.cons_append, changes]
    omega

private theorem changes_twice (last : Option Bool) (reports : List Bool) (a : Bool) :
    changes last (reports ++ [a] ++ [a]) = changes last (reports ++ [a]) := by
  induction reports generalizing last with
  | nil => simp [changes]
  | cons c reports ih => simpa [changes] using ih (some c)

private def weight (hosts : ℕ) : Holder Host → ℕ
  | .unclaimed => 2 * hosts + 2
  | .peer _ => 1
  | .letGo => 0

namespace State

private def news (s : State Host Device) (d : Device) (p h : Host) : ℕ :=
  changes ((s.last h p).map (· d)) ((s.states p h).map (· d) ++ [s.held p d])

variable [Fintype Host]

/-- A peer hold has one token for a release with no change in the reported bit. Two tokens per
bit change pay for starting a new hold, and an unclaimed device pays for its one broadcast. -/
private def newsLeft (s : State Host Device) (d : Device) : ℕ :=
  (∑ h, weight (Fintype.card Host) (s.holder h d)) +
    2 * ∑ link : Host × Host, s.news d link.1 link.2

private def traffic (s : State Host Device) : ℕ :=
  ∑ link : Host × Host, ((if s.unsent link.1 link.2 then 2 else 0) +
    (s.states link.1 link.2).length)

private def measure (s : State Host Device) : ℕ ×ₗ ℕ := toLex (∑ d, s.newsLeft d, s.traffic)

end State

variable [Fintype Host]

private theorem measure_send (s : State Host Device) {p h : Host} (hs : s.unsent p h = true) :
    (s.send p h).measure < s.measure := by
  have hnews : ∀ d, (s.send p h).newsLeft d = s.newsLeft d := by
    intro d
    change _ + 2 * (∑ link : Host × Host, (s.send p h).news d link.1 link.2) =
      _ + 2 * (∑ link : Host × Host, s.news d link.1 link.2)
    congr 2
    refine Finset.sum_congr rfl fun link _ ↦ ?_
    obtain ⟨p', h'⟩ := link
    change changes _ ((setAt s.states p h (s.states p h ++ [s.held p]) p' h').map (· d) ++
      [s.held p' d]) = changes _ _
    by_cases hlink : p' = p ∧ h' = h
    · obtain ⟨rfl, rfl⟩ := hlink
      simp only [setAt, and_self, ite_true, List.map_append, List.map_cons, List.map_nil]
      exact changes_twice _ _ _
    · simp only [setAt, hlink, ite_false]
      rfl
  refine Prod.Lex.toLex_lt_toLex.2 (Or.inr ⟨Finset.sum_congr rfl fun d _ ↦ hnews d, ?_⟩)
  refine Finset.sum_lt_sum (fun ⟨p', h'⟩ _ ↦ ?_) ⟨(p, h), Finset.mem_univ _, ?_⟩
  · by_cases hlink : p' = p ∧ h' = h
    · obtain ⟨rfl, rfl⟩ := hlink
      simp [State.send, setAt, hs]
      omega
    · simp [State.send, setAt, hlink]
  · simp [State.send, setAt, hs]
    omega

omit [Fintype Host] in
private theorem newsLeft_receive {p : Host} {last : Option Bool} {listed online release : Bool}
    {old : Holder Host} {hosts rest before after : ℕ}
    (hsum : after + (if last ≠ some listed then 1 else 0) ≤ before +
      if (online && decide (State.reported p last listed release old = .unclaimed)) ≠
        (online && decide (old = .unclaimed)) then hosts else 0) :
    weight hosts (State.reported p last listed release old) + rest + 2 * after ≤
        weight hosts old + rest + 2 * before ∧
      (((online && !(State.reported p last listed release old).isPeer) ≠
          (online && !old.isPeer) ∨
        (online && decide (State.reported p last listed release old = .unclaimed)) ≠
          (online && decide (old = .unclaimed))) →
        weight hosts (State.reported p last listed release old) + rest + 2 * after <
          weight hosts old + rest + 2 * before) := by
  cases old with
  | unclaimed =>
    cases online <;> cases listed <;> cases release <;>
      simp only [State.reported, Bool.false_eq_true, ite_true, ite_false,
        reduceCtorEq, false_and] at hsum ⊢ <;>
      split_ifs at hsum ⊢ <;> simp_all [weight, Holder.isPeer] <;> omega
  | peer key =>
    by_cases hk : key = p
    · subst hk
      cases online <;> cases listed <;> cases release <;>
        simp only [State.reported, Bool.false_eq_true, ite_true, ite_false,
          and_true, and_false] at hsum ⊢ <;>
        split_ifs at hsum ⊢ <;> simp_all [weight, Holder.isPeer] <;> omega
    · cases online <;> cases listed <;> cases release <;>
        simp only [State.reported, Bool.false_eq_true, ite_true, ite_false,
          Holder.peer.injEq, hk, false_and] at hsum ⊢ <;>
        split_ifs at hsum ⊢ <;> simp_all [weight, Holder.isPeer] <;> omega
  | letGo =>
    cases online <;> cases listed <;> cases release <;>
      simp only [State.reported, Bool.false_eq_true, ite_true, ite_false,
        reduceCtorEq, false_and] at hsum ⊢ <;>
      split_ifs at hsum ⊢ <;> simp_all [weight, Holder.isPeer] <;> omega

private theorem measure_receive {s : State Host Device} {p h : Host} (hne : p ≠ h)
    {older newer : List (Device → Bool)} {listed release : Device → Bool}
    (hs : s.states p h = older ++ listed :: newer) :
    (s.receive p h listed release newer).measure < s.measure := by
  set t := s.receive p h listed release newer with ht
  have hholder : ∀ d, t.holder h d =
      State.reported p ((s.last h p).map (· d)) (listed d) (release d) (s.holder h d) := by
    simp [ht, State.receive, State.assign]
  have hother : ∀ {h'}, h' ≠ h → t.holder h' = s.holder h' := fun hh ↦ by
    simp [ht, State.receive, State.assign, Function.update_of_ne hh]
  have hheld : ∀ {h'}, h' ≠ h → t.held h' = s.held h' := fun {h'} hh ↦ by
    funext d
    simp only [State.held, hother hh]
    rfl
  have hlink : ∀ d p' h', t.news d p' h' + (if p' = p ∧ h' = h ∧
      (s.last h p).map (· d) ≠ some (listed d) then 1 else 0) ≤ s.news d p' h' +
        if p' = h ∧ t.held h d ≠ s.held h d then 1 else 0 := by
    intro d p' h'
    by_cases hl : p' = p ∧ h' = h
    · obtain ⟨rfl, rfl⟩ := hl
      have hdrop := changes_drop ((s.last h' p').map (· d)) (older.map (· d)) (listed d)
        (newer.map (· d) ++ [s.held p' d])
      simp only [State.news, hheld hne, hs, hne, false_and, ite_false, true_and, Nat.add_zero]
      simp only [ht, State.receive, setAt, and_self, ite_true, Option.map_some, List.map_append,
        List.map_cons, List.append_assoc, List.cons_append, ite_not] at hdrop ⊢
      exact hdrop
    · have hl' : ¬ (h' = h ∧ p' = p) := fun hc ↦ hl hc.symm
      have hlast : t.last h' p' = s.last h' p' := by simp [ht, State.receive, setAt, hl']
      have hstates : t.states p' h' = s.states p' h' := by simp [ht, State.receive, setAt, hl]
      rw [ite_eq_right fun hc ↦ hl ⟨hc.1, hc.2.1⟩, State.news, State.news, hlast, hstates,
        Nat.add_zero]
      by_cases hp : p' = h
      · subst hp
        by_cases hsame : t.held p' d = s.held p' d
        · simp [hsame]
        · simpa [hsame] using changes_last _ _ _ _
      · simp [hheld hp]
  have hdevice : ∀ d, t.newsLeft d ≤ s.newsLeft d ∧
      (t.isHere h d ≠ s.isHere h d ∨ t.held h d ≠ s.held h d →
        t.newsLeft d < s.newsLeft d) := by
    intro d
    have hsum := Finset.sum_le_sum fun (link : Host × Host) (_ : link ∈ Finset.univ) ↦
      hlink d link.1 link.2
    have hdrop : (∑ link : Host × Host, if link.1 = p ∧ link.2 = h ∧
        (s.last h p).map (· d) ≠ some (listed d) then 1 else 0) =
        if (s.last h p).map (· d) ≠ some (listed d) then 1 else 0 := by
      rw [Fintype.sum_eq_single (p, h) fun link hl ↦
        ite_eq_right fun hc ↦ hl (Prod.ext hc.1 hc.2.1)]
      simp
    have hgive : (∑ link : Host × Host, if link.1 = h ∧ t.held h d ≠ s.held h d then 1 else 0) =
        if t.held h d ≠ s.held h d then Fintype.card Host else 0 := by
      rw [Fintype.sum_prod_type, Fintype.sum_eq_single h fun p' hp ↦ by simp [hp]]
      simp
    rw [Finset.sum_add_distrib, Finset.sum_add_distrib, hdrop, hgive] at hsum
    have hclaims : ∀ u : State Host Device,
        (∑ h', weight (Fintype.card Host) (u.holder h' d)) =
          weight (Fintype.card Host) (u.holder h d) +
            ∑ h' ∈ Finset.univ.erase h, weight (Fintype.card Host) (u.holder h' d) := fun u ↦
      (Finset.add_sum_erase _ _ (Finset.mem_univ h)).symm
    have hrest : (∑ h' ∈ Finset.univ.erase h, weight (Fintype.card Host) (t.holder h' d)) =
        ∑ h' ∈ Finset.univ.erase h, weight (Fintype.card Host) (s.holder h' d) :=
      Finset.sum_congr rfl fun h' hh ↦ by rw [hother (Finset.ne_of_mem_erase hh)]
    rw [State.newsLeft, State.newsLeft, hclaims t, hclaims s, hrest]
    have honline : t.online h d = s.online h d := rfl
    simp only [State.held, State.isHere, honline, hholder] at hsum ⊢
    exact newsLeft_receive hsum
  by_cases hhere : ∃ d, t.isHere h d ≠ s.isHere h d ∨ t.held h d ≠ s.held h d
  · obtain ⟨d, hd⟩ := hhere
    exact Prod.Lex.toLex_lt_toLex.2 (Or.inl (Finset.sum_lt_sum (fun d _ ↦ (hdevice d).1)
      ⟨d, Finset.mem_univ _, (hdevice d).2 hd⟩))
  · refine Prod.Lex.toLex_lt_toLex'.2 ⟨Finset.sum_le_sum fun d _ ↦ (hdevice d).1, fun _ ↦ ?_⟩
    have hunsent : t.unsent = s.unsent := by
      funext p' q'
      change (s.unsent p' q' || decide (p' = h ∧ ∃ d,
        t.isHere h d ≠ s.isHere h d ∨ t.held h d ≠ s.held h d)) = _
      simp [hhere]
    refine Finset.sum_lt_sum (fun ⟨p', h'⟩ _ ↦ ?_) ⟨(p, h), Finset.mem_univ _, ?_⟩
    · rw [hunsent]
      by_cases hl : p' = p ∧ h' = h
      · obtain ⟨rfl, rfl⟩ := hl
        simp [ht, State.receive, setAt, hs]
        omega
      · simp [ht, State.receive, State.assign, setAt, hl]
    · rw [hunsent]
      simp [ht, State.receive, setAt, hs]
      omega

omit [Fintype Host] in
/-- Reports stop for arbitrary initial holders and queues, even if every negative report can
release an unconfirmed hold. No inventory freshness or revision-support assumption is needed. -/
theorem reports_stop [Finite Host] {run : ℕ → State Host Device} :
    ¬ ∀ n, Report (run n) (run (n + 1)) := by
  have := Fintype.ofFinite Host
  intro hrun
  refine not_strictAnti_of_wellFoundedLT (fun n ↦ (run n).measure)
    (strictAnti_nat_of_succ_lt fun n ↦ ?_)
  have hstep := hrun n
  generalize run n = s, run (n + 1) = t at hstep
  cases hstep with
  | send _ hs => exact measure_send s hs
  | receive hne _ hs => exact measure_receive hne hs

end OpenLogi.FlowPresence
