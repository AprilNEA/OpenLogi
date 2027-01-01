module

public import Mathlib.Algebra.BigOperators.Group.Finset.Basic
public import Mathlib.Algebra.Order.BigOperators.Group.Finset
public import Mathlib.Data.Fintype.BigOperators
public import Mathlib.Data.Fintype.Prod
public import Mathlib.Data.Fintype.Pi
public import Mathlib.Order.OrderIsoNat
public import Mathlib.Order.Prod.Lex.Basic

/-!
# Flow presence: which computer holds a device

The inventory of a computer notices late that a device left, and can miss it. The computers
therefore tell each other which devices they hold. `Presence` joins both.

Rust sources, in `crates/openlogi-agent-core/src/flow/`:

* `devices.rs`: `Holder`, `is_here`, `is_reported`, `assign_holders`.
* `devices/presence.rs`: `inventory_changed`, `local_arrived`, `peer_reported`, `peer_holds`,
  `connection_started`.
* `runtime/actor.rs`: `devices_changed`, which publishes a `PeerState`. `runtime/link.rs` sends it.

Results, for any number of computers and devices, and for states that arrive in any order:

* `reports_stop`: the computers do not answer each other's states forever;
* `isHere_iff`: once the states have arrived and the inventories are right, a computer takes a
  device to be here exactly when the device is here, unless it still has an unconfirmed hold;
* `unconfirmed_hold_can_stay`: that exception can happen. The device then counts as `claimed`, which
  the sender allows for, until it connects again or the computers do.

What the model assumes about the Rust code:

* A state that is sent on a connection arrives, unless the connection ends. The next connection
  starts with the current state.
* Every computer names the same devices in its configuration.

`Place`, where a device was last known to be, is not in the model. In-flight sightings carry
nonzero transfer IDs in Rust; neither those IDs nor cancellation of a sighting changes a holder.
-/

@[expose] public section

namespace OpenLogi.FlowPresence

variable {Host Device : Type*} [DecidableEq Host] [Fintype Device]

/-- `Holder`. -/
inductive Holder (Host : Type*)
  | unclaimed
  | peer (key : Host) (confirmed : Bool)
  | letGo
  deriving DecidableEq

/-- Whether the holder is a peer. -/
def Holder.isPeer : Holder Host → Bool
  | peer .. => true
  | _ => false

/-- All computers, and what is on its way between them. A set of devices is a function to `Bool`. -/
structure State (Host Device : Type*) where
  /-- The computer that each device is connected to. -/
  location : Device → Option Host
  /-- `LocalDevice::online`: what each computer last saw. -/
  online : Host → Device → Bool
  /-- `LocalDevice::holder`. -/
  holder : Host → Device → Holder Host
  /-- `Presence::reports`: `last h p` is the newest state of `p` that `h` has. -/
  last : Host → Host → Option (Device → Bool)
  /-- `unsent p h`: `p` published a state that it has not sent to `h`. -/
  unsent : Host → Host → Bool
  /-- `states p h`: the states on their way from `p` to `h`, oldest first. -/
  states : Host → Host → List (Device → Bool)
  /-- `claims p h`: the requests and results on their way from `p` to `h`, each with the devices
  that it says are at `p`. -/
  claims : Host → Host → List (Device → Bool)

/-- `f` with another value for one pair of computers. -/
def setAt {α : Type*} (f : Host → Host → α) (p h : Host) (a : α) : Host → Host → α :=
  fun p' h' ↦ if p' = p ∧ h' = h then a else f p' h'

namespace State

/-- `LocalDevice::is_here`. -/
def isHere (s : State Host Device) (h : Host) (d : Device) : Bool :=
  s.online h d && !(s.holder h d).isPeer

/-- `LocalDevice::is_reported`, which `LocalDevices::held` collects. -/
def held (s : State Host Device) (h : Host) (d : Device) : Bool :=
  s.online h d && decide (s.holder h d = .unclaimed)

/-- `assign_holders`, and the state that the actor publishes when a device came or left. -/
def assign (s : State Host Device) (h : Host) (holders : Device → Holder Host) :
    State Host Device :=
  let s' := { s with holder := Function.update s.holder h holders }
  { s' with
    unsent := fun p q ↦ s.unsent p q || decide (p = h ∧ ∃ d, s'.isHere h d ≠ s.isHere h d) }

/-- How a state of `peer` changes the holder of a device, by whether the state before listed the
device and whether this one does: `peer_reported`. -/
def reported (peer : Host) (last : Option Bool) (listed : Bool) (holder : Holder Host) :
    Holder Host :=
  if listed then
    if holder = .peer peer false ∨ last = some false then .peer peer true else holder
  else if holder = .peer peer true then .letGo else holder

/-- The link sends the newest published state. -/
def send (s : State Host Device) (p h : Host) : State Host Device :=
  { s with
    unsent := setAt s.unsent p h false
    states := setAt s.states p h (s.states p h ++ [s.held p]) }

/-- `peer_reported`: `h` reads the state `listed` of `p`. The `newer` states still count when they
arrive, the older ones do not. -/
def receive (s : State Host Device) (p h : Host) (listed : Device → Bool)
    (newer : List (Device → Bool)) : State Host Device :=
  { s.assign h fun d ↦ reported p ((s.last h p).map (· d)) (listed d) (s.holder h d) with
    last := setAt s.last h p (some listed)
    states := setAt s.states p h newer }

/-- `peer_holds`: `h` reads a request or a result of `p`. -/
def hear (s : State Host Device) (p h : Host) (named : Device → Bool)
    (rest : List (Device → Bool)) : State Host Device :=
  { s.assign h fun d ↦
      if named d then .peer p ((s.last h p).any (· d)) else s.holder h d with
    claims := setAt s.claims p h rest }

/-- `inventory_changed`: `h` reads its inventory. `new` are the devices that were not listed before.
-/
def readInventory (s : State Host Device) (h : Host) (online new : Device → Bool) :
    State Host Device :=
  { s with
    online := Function.update s.online h online
    holder := Function.update s.holder h fun d ↦
      if new d ∨ online d ∧ ¬ s.online h d then .unclaimed else s.holder h d
    unsent := Function.update s.unsent h fun _ ↦ true }

/-- `local_arrived`: a radio link shows that the devices `arrived` are here. -/
def arrive (s : State Host Device) (h : Host) (arrived : Device → Bool) : State Host Device :=
  { s with
    online := Function.update s.online h fun d ↦ arrived d || s.online h d
    holder := Function.update s.holder h fun d ↦ if arrived d then .unclaimed else s.holder h d
    unsent := Function.update s.unsent h fun _ ↦ true }

/-- `connection_started`: a new connection from `p` to `h`. Everything on the old one is lost, and
`p` sends its state again. -/
def connect (s : State Host Device) (p h : Host) : State Host Device :=
  { s with
    holder := Function.update s.holder h fun d ↦
      if s.holder h d = .peer p false then .peer p true else s.holder h d
    last := setAt s.last h p none
    unsent := setAt s.unsent p h true
    states := setAt s.states p h []
    claims := setAt s.claims p h [] }

end State

/-- The exchange of states, which goes on without anything else happening. -/
inductive Report : State Host Device → State Host Device → Prop
  | send (s : State Host Device) {p h : Host} (hne : p ≠ h) (hs : s.unsent p h) :
      Report s (s.send p h)
  | receive (s : State Host Device) {p h : Host} (hne : p ≠ h)
      {older newer : List (Device → Bool)} {listed : Device → Bool}
      (hs : s.states p h = older ++ listed :: newer) : Report s (s.receive p h listed newer)

/-- What can happen. The inventory can be late, so the model lets it say anything. -/
inductive Step : State Host Device → State Host Device → Prop
  | report {s t : State Host Device} (h : Report s t) : Step s t
  /-- Devices connect to a computer or disconnect, because a computer or the user switched them. -/
  | move (s : State Host Device) (location : Device → Option Host) :
      Step s { s with location := location }
  | inventory (s : State Host Device) (h : Host) (online new : Device → Bool)
      (hnew : ∀ d, new d → s.online h d = false) : Step s (s.readInventory h online new)
  | arrive (s : State Host Device) (h : Host) (arrived : Device → Bool) :
      Step s (s.arrive h arrived)
  /-- `p` asks `h` to take devices that it reached, or tells `h` that devices arrived. -/
  | claim (s : State Host Device) (p h : Host) (named : Device → Bool)
      (hnamed : ∀ d, named d → s.location d = some p ∨ s.isHere p d) :
      Step s { s with claims := setAt s.claims p h (s.claims p h ++ [named]) }
  | hear (s : State Host Device) {p h : Host} (hne : p ≠ h) {before after : List (Device → Bool)}
      {named : Device → Bool} (hs : s.claims p h = before ++ named :: after) :
      Step s (s.hear p h named (before ++ after))
  | connect (s : State Host Device) {p h : Host} (hne : p ≠ h) : Step s (s.connect p h)

/-- The states that the computers can get into. -/
inductive Reachable : State Host Device → Prop
  | start (location : Device → Option Host) (online : Host → Device → Bool) :
      Reachable ⟨location, online, fun _ _ ↦ .unclaimed, fun _ _ ↦ none, fun _ _ ↦ true,
        fun _ _ ↦ [], fun _ _ ↦ []⟩
  | step {s t : State Host Device} : Reachable s → Step s t → Reachable t

/-- No state is on its way, and every inventory is right. -/
structure Settled (s : State Host Device) : Prop where
  online_iff : ∀ h d, s.online h d = true ↔ s.location d = some h
  unsent : ∀ p h, p ≠ h → s.unsent p h = false
  states : ∀ p h, p ≠ h → s.states p h = []

/-! ### What always holds -/

private structure Ok (s : State Host Device) : Prop where
  /-- No computer takes itself for a peer. -/
  ne : ∀ {h d p c}, s.holder h d = .peer p c → p ≠ h
  /-- The last state of a peer with a confirmed hold lists the device. -/
  confirmed : ∀ {h d p}, s.holder h d = .peer p true → ∀ m ∈ s.last h p, m d = true
  /-- The newest state that was sent is right, unless a newer one is about to be sent. -/
  current : ∀ {p h}, p ≠ h → s.unsent p h = false →
    (s.states p h).getLast?.or (s.last h p) = some (s.held p)

/-- The holder of a device changes only in a way that peers hear of. -/
private def Told (old new : Holder Host) : Prop :=
  new.isPeer = true ∨ (new = .unclaimed ↔ old = .unclaimed)

private theorem told_reported (peer : Host) (last : Option Bool) (listed : Bool)
    (holder : Holder Host) : Told holder (State.reported peer last listed holder) := by
  unfold State.reported Told
  split_ifs with h₁ h₂ h₃ <;> simp_all [Holder.isPeer]

private theorem isHere_ne {online : Bool} {old new : Holder Host} (h : Told old new)
    (hne : (online && decide (new = .unclaimed)) ≠ (online && decide (old = .unclaimed))) :
    (online && !new.isPeer) ≠ (online && !old.isPeer) := by
  rcases old with _ | _ | _ <;> rcases new with _ | _ | _ <;> cases online <;>
    simp_all [Told, Holder.isPeer]

/-- A computer whose holders change either publishes a state or holds what it held. -/
private theorem assign_held {s : State Host Device} {h : Host} {holders : Device → Holder Host}
    (ht : ∀ d, Told (s.holder h d) (holders d)) {p q : Host}
    (hu : (s.assign h holders).unsent p q = false) :
    s.unsent p q = false ∧ (s.assign h holders).held p = s.held p := by
  simp only [State.assign, Bool.or_eq_false_iff, decide_eq_false_iff_not] at hu
  refine ⟨hu.1, funext fun d ↦ ?_⟩
  by_cases hp : p = h
  · subst hp
    by_contra hne
    refine hu.2 ⟨rfl, d, ?_⟩
    simp only [State.isHere, State.held, State.assign, Function.update_self] at hne ⊢
    exact isHere_ne (ht d) hne
  · simp [State.held, State.assign, Function.update_of_ne hp]

private theorem Ok.report {s t : State Host Device} (h : Ok s) (hr : Report s t) : Ok t := by
  cases hr with
  | @send p q hne hs =>
    refine ⟨h.ne, h.confirmed, fun {p' q'} hne' hu ↦ ?_⟩
    change (setAt s.states p q (s.states p q ++ [s.held p]) p' q').getLast?.or (s.last q' p') =
      some (s.held p')
    by_cases hpq : p' = p ∧ q' = q
    · obtain ⟨rfl, rfl⟩ := hpq
      simp [setAt]
    · simp only [State.send, setAt, hpq, ite_false] at hu ⊢
      exact h.current hne' hu
  | @receive p q hne older newer listed hs =>
    refine ⟨fun {q' d p' c} hh ↦ ?_, fun {q' d p'} hh ↦ ?_, fun {p' q'} hne' hu ↦ ?_⟩
    · by_cases hq : q' = q
      · subst hq
        simp only [State.receive, State.assign, Function.update_self, State.reported] at hh
        split_ifs at hh
        · cases hh
          exact hne
        all_goals exact h.ne hh
      · simp only [State.receive, State.assign, Function.update_of_ne hq] at hh
        exact h.ne hh
    · by_cases hq : q' = q
      · subst hq
        simp only [State.receive, State.assign, Function.update_self, State.reported] at hh
        by_cases hp : p' = p
        · subst hp
          simp only [State.receive, setAt, and_self, ite_true, Option.mem_some_iff, forall_eq']
          split_ifs at hh with h₁ h₂ h₃ <;> first | exact h₁ | exact absurd hh h₃
        · simp only [State.receive, setAt, hp, and_false, ite_false]
          split_ifs at hh with h₁ h₂ h₃
          · cases hh
            exact absurd rfl hp
          all_goals exact h.confirmed hh
      · simp only [State.receive, State.assign, Function.update_of_ne hq] at hh
        simpa [State.receive, setAt, hq] using h.confirmed hh
    · obtain ⟨hu', hheld⟩ := assign_held (fun d ↦ told_reported p _ (listed d) (s.holder q d)) hu
      have := h.current hne' hu'
      change _ = some (State.held (s.assign q _) p')
      rw [hheld, ← this]
      by_cases hpq : p' = p ∧ q' = q
      · obtain ⟨rfl, rfl⟩ := hpq
        simp [State.receive, setAt, hs, List.getLast?_append, List.getLast?_cons]
      · have hqp : ¬ (q' = q ∧ p' = p) := fun hc ↦ hpq hc.symm
        simp [State.receive, setAt, hpq, hqp, State.assign]

private theorem Ok.step {s t : State Host Device} (h : Ok s) (hstep : Step s t) : Ok t := by
  cases hstep with
  | report hr => exact h.report hr
  | move location => exact ⟨h.ne, h.confirmed, h.current⟩
  | inventory q online new hnew =>
    have hold {q' d p c} (hh : (s.readInventory q online new).holder q' d = .peer p c) :
        s.holder q' d = .peer p c := by
      by_cases hq : q' = q
      · subst hq
        simp only [State.readInventory, Function.update_self] at hh
        split_ifs at hh
        exact hh
      · simpa [State.readInventory, Function.update_of_ne hq] using hh
    refine ⟨fun hh ↦ h.ne (hold hh), fun hh ↦ h.confirmed (hold hh), fun {p' q'} hne hu ↦ ?_⟩
    by_cases hp : p' = q
    · subst hp
      simp [State.readInventory] at hu
    · simp only [State.readInventory, Function.update_of_ne hp] at hu
      have hheld : (s.readInventory q online new).held p' = s.held p' := by
        funext d
        simp [State.held, State.readInventory, Function.update_of_ne hp]
      rw [hheld]
      exact h.current hne hu
  | arrive q arrived =>
    have hold {q' d p c} (hh : (s.arrive q arrived).holder q' d = .peer p c) :
        s.holder q' d = .peer p c := by
      by_cases hq : q' = q
      · subst hq
        simp only [State.arrive, Function.update_self] at hh
        split_ifs at hh
        exact hh
      · simpa [State.arrive, Function.update_of_ne hq] using hh
    refine ⟨fun hh ↦ h.ne (hold hh), fun hh ↦ h.confirmed (hold hh), fun {p' q'} hne hu ↦ ?_⟩
    by_cases hp : p' = q
    · subst hp
      simp [State.arrive] at hu
    · simp only [State.arrive, Function.update_of_ne hp] at hu
      have hheld : (s.arrive q arrived).held p' = s.held p' := by
        funext d
        simp [State.held, State.arrive, Function.update_of_ne hp]
      rw [hheld]
      exact h.current hne hu
  | claim p q named hnamed => exact ⟨h.ne, h.confirmed, h.current⟩
  | @hear p q hne before after named hs =>
    refine ⟨fun {q' d p' c} hh ↦ ?_, fun {q' d p'} hh ↦ ?_, fun {p' q'} hne' hu ↦ ?_⟩
    · by_cases hq : q' = q
      · subst hq
        simp only [State.hear, State.assign, Function.update_self] at hh
        split_ifs at hh
        · cases hh
          exact hne
        · exact h.ne hh
      · simp only [State.hear, State.assign, Function.update_of_ne hq] at hh
        exact h.ne hh
    · by_cases hq : q' = q
      · subst hq
        simp only [State.hear, State.assign, Function.update_self] at hh
        split_ifs at hh
        · simp only [Holder.peer.injEq] at hh
          obtain ⟨rfl, hany⟩ := hh
          intro m hm
          change s.last q' p = some m at hm
          simpa [hm] using hany
        · exact h.confirmed hh
      · simp only [State.hear, State.assign, Function.update_of_ne hq] at hh
        exact h.confirmed hh
    · obtain ⟨hu', hheld⟩ := assign_held (fun d ↦ by
        split_ifs
        · exact Or.inl rfl
        · exact Or.inr Iff.rfl) hu
      change _ = some (State.held (s.assign q _) p')
      rw [hheld]
      exact h.current hne' hu'
  | @connect p q hne =>
    have hold {q' d p' c} (hh : (s.connect p q).holder q' d = .peer p' c) :
        s.holder q' d = .peer p' c ∨ q' = q ∧ p' = p := by
      by_cases hq : q' = q
      · subst hq
        simp only [State.connect, Function.update_self] at hh
        split_ifs at hh
        · cases hh
          exact Or.inr ⟨rfl, rfl⟩
        · exact Or.inl hh
      · exact Or.inl (by simpa [State.connect, Function.update_of_ne hq] using hh)
    refine ⟨fun {q' d p' c} hh ↦ ?_, fun {q' d p'} hh ↦ ?_, fun {p' q'} hne' hu ↦ ?_⟩
    · rcases hold hh with hh | ⟨rfl, rfl⟩
      · exact h.ne hh
      · exact hne
    · by_cases hqp : q' = q ∧ p' = p
      · simp [State.connect, setAt, hqp]
      · simpa [State.connect, setAt, hqp] using h.confirmed ((hold hh).resolve_right hqp)
    · by_cases hpq : p' = p ∧ q' = q
      · simp [State.connect, setAt, hpq] at hu
      · have hqp : ¬ (q' = q ∧ p' = p) := fun hc ↦ hpq hc.symm
        have hheld : (s.connect p q).held p' = s.held p' := by
          funext d
          by_cases hp : p' = q
          · subst hp
            simp only [State.held, State.connect, Function.update_self]
            split_ifs with hf <;> simp [hf]
          · simp [State.held, State.connect, Function.update_of_ne hp]
        rw [hheld]
        simp only [State.connect, setAt, hpq, hqp, ite_false] at hu ⊢
        exact h.current hne' hu

private theorem Reachable.ok {s : State Host Device} (h : Reachable s) : Ok s := by
  induction h with
  | start location online => constructor <;> simp
  | step _ hstep ih => exact ih.step hstep

/-! ### Once everything has arrived -/

/-- Once the states have arrived and the inventories are right, a computer takes a device to be here
exactly when the device is here, unless the computer still has an unconfirmed hold. -/
theorem isHere_iff {s : State Host Device} (h : Reachable s) (hs : Settled s) {q : Host}
    {d : Device} (hhold : ∀ p, s.holder q d ≠ .peer p false) :
    s.isHere q d = true ↔ s.location d = some q := by
  rw [State.isHere, Bool.and_eq_true, hs.online_iff]
  refine ⟨And.left, fun hloc ↦ ⟨hloc, ?_⟩⟩
  rcases hh : s.holder q d with _ | ⟨p, _ | _⟩ | _
  · rfl
  · exact absurd hh (hhold p)
  · have hne := h.ok.ne hh
    have hlast := h.ok.current hne (hs.unsent p q hne)
    rw [hs.states p q hne] at hlast
    have hlists := h.ok.confirmed hh _ hlast
    rw [State.held, Bool.and_eq_true, hs.online_iff, hloc] at hlists
    exact absurd (Option.some.inj hlists.1).symm hne
  · rfl

/-- An unconfirmed hold can stay after everything has arrived. Here the device goes to the other
computer and comes straight back. The inventory of the first computer misses that, and the state in
which the other one lists the device is overtaken by the next. -/
theorem unconfirmed_hold_can_stay : ∃ s : State Bool Unit, Reachable s ∧ Settled s ∧
    (∀ p h, s.claims p h = []) ∧ s.location () = some false ∧ s.isHere false () = false := by
  -- `false` is the first computer, `true` the other one. Both hear where the device is.
  have r := Reachable.start (Device := Unit) (fun _ ↦ some false) fun h _ ↦ !h
  have r := r.step (.report (.send _ (p := false) (h := true) (by decide) rfl))
  have r := r.step (.report (.receive _ (p := false) (h := true) (by decide)
    (older := []) (newer := []) rfl))
  have r := r.step (.report (.send _ (p := true) (h := false) (by decide) rfl))
  have r := r.step (.report (.receive _ (p := true) (h := false) (by decide)
    (older := []) (newer := []) rfl))
  -- The first one hands the device over. The device arrives, and the other one says so twice: in
  -- the result and in its state.
  have r := r.step (.claim _ false true (fun _ ↦ true) (by decide))
  have r := r.step (.hear _ (p := false) (h := true) (by decide) (before := []) (after := []) rfl)
  have r := r.step (.move _ fun _ ↦ some true)
  have r := r.step (.inventory _ true (fun _ ↦ true) (fun _ ↦ false) (by decide))
  have r := r.step (.claim _ true false (fun _ ↦ true) (by decide))
  have r := r.step (.report (.send _ (p := true) (h := false) (by decide) rfl))
  -- The device comes back, and the state that says so arrives first.
  have r := r.step (.move _ fun _ ↦ some false)
  have r := r.step (.inventory _ true (fun _ ↦ false) (fun _ ↦ false) (by decide))
  have r := r.step (.report (.send _ (p := true) (h := false) (by decide) rfl))
  have r := r.step (.report (.receive _ (p := true) (h := false) (by decide)
    (older := [fun _ ↦ true]) (newer := []) rfl))
  -- The result arrives last.
  have r := r.step (.hear _ (p := true) (h := false) (by decide) (before := []) (after := []) rfl)
  have r := r.step (.report (.send _ (p := false) (h := true) (by decide) rfl))
  have r := r.step (.report (.receive _ (p := false) (h := true) (by decide)
    (older := []) (newer := []) rfl))
  refine ⟨_, r, ⟨?_, ?_, ?_⟩, ?_, rfl, ?_⟩ <;> decide

/-! ### The exchange stops -/

/-- How often the reports about one device change, from the last one that arrived on. -/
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

namespace State

/-- What `h` has heard and will hear from `p` about `d`: how often that changes. -/
private def news (s : State Host Device) (d : Device) (p h : Host) : ℕ :=
  changes ((s.last h p).map (· d)) ((s.states p h).map (· d) ++ [s.held p d])

variable [Fintype Host]

/-- The news about `d` that is still to come. A computer that gives up its claim makes news for
every other one, once. -/
private def newsLeft (s : State Host Device) (d : Device) : ℕ :=
  (∑ h, if s.holder h d = .unclaimed then Fintype.card Host + 1 else 0) +
    ∑ link : Host × Host, s.news d link.1 link.2

/-- The states that are still to be sent and read. -/
private def traffic (s : State Host Device) : ℕ :=
  ∑ link : Host × Host, ((if s.unsent link.1 link.2 then 2 else 0) +
    (s.states link.1 link.2).length)

/-- What gets smaller with every report. -/
private def measure (s : State Host Device) : ℕ ×ₗ ℕ := toLex (∑ d, s.newsLeft d, s.traffic)

end State

variable [Fintype Host]

private theorem measure_send (s : State Host Device) {p h : Host} (hs : s.unsent p h = true) :
    (s.send p h).measure < s.measure := by
  have hnews : ∀ d, (s.send p h).newsLeft d = s.newsLeft d := by
    intro d
    refine congrArg _ (Finset.sum_congr rfl fun link _ ↦ ?_)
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
/-- A computer gives up its claim once, and only for a report that is news. -/
private theorem newsLeft_receive {p : Host} {last : Option Bool} {listed online : Bool}
    {old : Holder Host} {hosts rest before after : ℕ}
    (hconfirmed : old = .peer p true → last ≠ some false)
    (hsum : after + (if last ≠ some listed then 1 else 0) ≤ before +
      if (online && decide (State.reported p last listed old = .unclaimed)) ≠
        (online && decide (old = .unclaimed)) then hosts else 0) :
    (if State.reported p last listed old = .unclaimed then hosts + 1 else 0) + rest + after ≤
        (if old = .unclaimed then hosts + 1 else 0) + rest + before ∧
      ((online && !(State.reported p last listed old).isPeer) ≠ (online && !old.isPeer) →
        (if State.reported p last listed old = .unclaimed then hosts + 1 else 0) + rest + after <
          (if old = .unclaimed then hosts + 1 else 0) + rest + before) := by
  by_cases hsame : State.reported p last listed old = old
  · rw [hsame] at hsum ⊢
    simp only [ne_eq, not_true_eq_false, ite_false, false_implies, and_true] at hsum ⊢
    omega
  have hcases : listed = true ∧ (old = .peer p false ∨ last = some false) ∧
        State.reported p last listed old = .peer p true ∨
      listed = false ∧ old = .peer p true ∧ State.reported p last listed old = .letGo := by
    unfold State.reported at hsame ⊢
    split_ifs at hsame ⊢ <;> simp_all
  rcases hcases with ⟨rfl, hold, hnew⟩ | ⟨rfl, rfl, hnew⟩ <;> rw [hnew] at hsum ⊢
  · rcases hold with rfl | rfl
    · simp only [Holder.isPeer, reduceCtorEq, decide_false, ne_eq, not_true_eq_false, ite_false,
        false_implies, and_true] at hsum ⊢
      omega
    · rcases old with _ | _ | _ <;> cases online <;> simp [Holder.isPeer] at hsum ⊢ <;> omega
  · simp only [hconfirmed rfl, reduceCtorEq, decide_false, ne_eq, not_true_eq_false,
      not_false_eq_true, ite_true, ite_false] at hsum ⊢
    omega

private theorem measure_receive {s : State Host Device} (hok : Ok s) {p h : Host} (hne : p ≠ h)
    {older newer : List (Device → Bool)} {listed : Device → Bool}
    (hs : s.states p h = older ++ listed :: newer) :
    (s.receive p h listed newer).measure < s.measure := by
  set t := s.receive p h listed newer with ht
  have hholder : ∀ d, t.holder h d =
      State.reported p ((s.last h p).map (· d)) (listed d) (s.holder h d) := by
    simp [ht, State.receive, State.assign]
  have hother : ∀ {h'}, h' ≠ h → t.holder h' = s.holder h' := fun hh ↦ by
    simp [ht, State.receive, State.assign, Function.update_of_ne hh]
  have hheld : ∀ {h'}, h' ≠ h → t.held h' = s.held h' := fun {h'} hh ↦ by
    funext d
    simp only [State.held, hother hh]
    rfl
  -- What the news on each link becomes, with the claims that the computer gives up.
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
      (t.isHere h d ≠ s.isHere h d → t.newsLeft d < s.newsLeft d) := by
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
        (∑ h', if u.holder h' d = .unclaimed then Fintype.card Host + 1 else 0) =
          (if u.holder h d = .unclaimed then Fintype.card Host + 1 else 0) +
            ∑ h' ∈ Finset.univ.erase h,
              if u.holder h' d = .unclaimed then Fintype.card Host + 1 else 0 := fun u ↦
      (Finset.add_sum_erase _ _ (Finset.mem_univ h)).symm
    have hrest : (∑ h' ∈ Finset.univ.erase h,
        if t.holder h' d = .unclaimed then Fintype.card Host + 1 else 0) =
        ∑ h' ∈ Finset.univ.erase h,
          if s.holder h' d = .unclaimed then Fintype.card Host + 1 else 0 :=
      Finset.sum_congr rfl fun h' hh ↦ by rw [hother (Finset.ne_of_mem_erase hh)]
    rw [State.newsLeft, State.newsLeft, hclaims t, hclaims s, hrest]
    have honline : t.online h d = s.online h d := rfl
    have hconfirmed : s.holder h d = .peer p true → (s.last h p).map (· d) ≠ some false := by
      intro hh hlast
      obtain ⟨m, hm, hd⟩ := Option.map_eq_some_iff.1 hlast
      exact absurd (hok.confirmed hh m hm) (by simp [hd])
    simp only [State.held, State.isHere, honline, hholder] at hsum ⊢
    exact newsLeft_receive hconfirmed hsum
  by_cases hhere : ∃ d, t.isHere h d ≠ s.isHere h d
  · obtain ⟨d, hd⟩ := hhere
    exact Prod.Lex.toLex_lt_toLex.2 (Or.inl (Finset.sum_lt_sum (fun d _ ↦ (hdevice d).1)
      ⟨d, Finset.mem_univ _, (hdevice d).2 hd⟩))
  · refine Prod.Lex.toLex_lt_toLex'.2 ⟨Finset.sum_le_sum fun d _ ↦ (hdevice d).1, fun _ ↦ ?_⟩
    have hunsent : t.unsent = s.unsent := by
      funext p' q'
      change (s.unsent p' q' || decide (p' = h ∧ ∃ d, t.isHere h d ≠ s.isHere h d)) = _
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
/-- The computers do not answer each other's states forever: every run of reports ends. -/
theorem reports_stop [Finite Host] {run : ℕ → State Host Device} (h : Reachable (run 0)) :
    ¬ ∀ n, Report (run n) (run (n + 1)) := by
  have := Fintype.ofFinite Host
  intro hrun
  have hreach : ∀ n, Reachable (run n) := fun n ↦ by
    induction n with
    | zero => exact h
    | succ n ih => exact ih.step (.report (hrun n))
  refine not_strictAnti_of_wellFoundedLT (fun n ↦ (run n).measure)
    (strictAnti_nat_of_succ_lt fun n ↦ ?_)
  have hok := (hreach n).ok
  have hstep := hrun n
  generalize run n = s, run (n + 1) = t at hok hstep
  cases hstep with
  | send _ hs => exact measure_send s hs
  | receive hne hs => exact measure_receive hok hne hs

end OpenLogi.FlowPresence
