module

public import Mathlib.Tactic

/-!
# Flow follow-up: obligations survive crossing transfers

Rust sources: `flow/follow_up.rs`, `flow/runtime/{actor,sender}.rs`, and
`flow/devices/presence.rs` in `crates/openlogi-agent-core/src/`.

This two-computer, one-mouse, one-keyboard policy model separates mouse preparation,
acceptance and arrival, and keyboard dispatch, acceptance, write and arrival. A keyboard
transfer can cross any of those mouse stages. A request alone never moves either device.
Completed transfers and their replies are erased after their last policy effect.

Abstraction assumptions:

* The configuration and peer connection stay fixed. Both hosts configure the same devices.
* Every follow-up decision uses a coherent, confirmed mouse location. Delayed messages
  overwriting `Place/Sighting` are outside this model.
* Arrival evidence names the current physical connection. At rest, inventories and mouse
  sightings are current; accepted mouse requests either arrive or reach their deadline.
  This model does not prove presence reconciliation or network delivery.
* A mouse crossing names the mouse. The keyboard has at most one uncompleted switch write;
  old results do not change a newer plan. Radio arrivals occur within the receiver's late
  arrival watch. Sleep and manual switches here occur outside a keyboard transfer.
* The scheduler polls a stable state before that state counts as quiescent.

`reunion` proves the requested alternative at rest. `keyboard_moves_bounded` bounds physical
keyboard moves after the last mouse event by two, including a wrong-way transfer already in
flight, even with infinite external sleep/wake events. `automatic_steps_stop` also bounds
automatic protocol work when external events stop. Without finite sleep/wake events the Rust
once-per-connection policy does not give a finite bound on failed attempts.

`plans` records retained plans, including empty ones; `members` records enrolled followers.
Inactive empty plans can be forgotten by Rust: no transition uses them to send a device.
The model leaves them until the next mouse arrival or explicit crossing.
-/

@[expose] public section

namespace OpenLogi.FlowFollowUp

/-- The stages of the user's mouse crossing. -/
inductive MouseStage
  | idle | prepared | accepted
  deriving DecidableEq

/-- A keyboard transfer, with its destination. -/
inductive Flight
  | idle | offered (target : Bool) | accepted (target : Bool) | written (target : Bool)
  deriving DecidableEq

/-- The two hosts' retained policy state and the devices' confirmed locations. -/
structure State where
  /-- The mouse's last confirmed host. -/
  mouse : Bool
  /-- The keyboard's last confirmed host. -/
  keyboard : Bool
  /-- Whether the keyboard is connected and available. -/
  awake : Bool
  /-- The user explicitly chose the keyboard's current host. -/
  manual : Bool
  /-- Pending and completed attempts both consume this connection's attempt. -/
  tried : Bool
  /-- Retained plans on the first and second host. -/
  plans : Bool × Bool
  /-- The keyboard is enrolled on the first and second host. -/
  members : Bool × Bool
  /-- The mouse can prepare a return while the keyboard follows. -/
  crossing : MouseStage
  /-- Keyboard messages and writes advance independently of the mouse. -/
  flight : Flight
  deriving DecidableEq

/-- Select a host's bit. -/
def onHost (bits : Bool × Bool) (host : Bool) : Bool := if host then bits.2 else bits.1

/-- Change one host's bit. -/
def put (bits : Bool × Bool) (host value : Bool) : Bool × Bool :=
  if host then (bits.1, value) else (value, bits.2)

/-- A keyboard whose accepted request is already coming here. -/
def Flight.coming (f : Flight) (host : Bool) : Bool :=
  match f with
  | .accepted target | .written target => target == host
  | _ => false

/-- `observe` and `take_due`, after current mouse evidence has been reconciled. -/
def State.due (s : State) : Bool :=
  s.awake && !s.manual && !s.tried && (s.keyboard != s.mouse) &&
    onHost s.plans s.keyboard && onHost s.members s.keyboard && (s.crossing != .accepted)

/-- A scheduler or transport event. Rejected events leave the state unchanged. -/
inductive Event
  | prepareMouse | acceptMouse | arriveMouse | failMouse
  | dispatch | follow | acceptKeyboard | writeKeyboard | arriveKeyboard | failKeyboard | withdraw
  | sleep | wake | manualSwitch
  deriving DecidableEq

/-- The policy effects of actor events, independent of their transport delays. -/
def advance (s : State) (e : Event) : State :=
  match e with
  | .prepareMouse =>
    if s.crossing == .idle && (s.flight == .idle || s.keyboard != s.mouse) then
      { s with
        crossing := .prepared
        plans := put s.plans s.mouse true
        members := put s.members s.mouse
          ((s.keyboard == s.mouse) || s.flight.coming s.mouse)
        manual := s.manual && (s.keyboard != s.mouse)
        tried := s.tried && (s.keyboard != s.mouse) }
    else s
  | .acceptMouse =>
    if s.crossing == .prepared then
      { s with crossing := .accepted, plans := put s.plans (!s.mouse) true }
    else s
  | .arriveMouse =>
    if s.crossing == .accepted then
      { s with
        mouse := !s.mouse
        crossing := .idle
        plans := put s.plans (!s.mouse) false
        members := put s.members (!s.mouse) false }
    else s
  | .failMouse => { s with crossing := .idle }
  | .dispatch =>
    if s.crossing == .accepted && s.keyboard == s.mouse && s.awake &&
        s.flight == .idle && !s.tried then
      { s with flight := .offered (!s.keyboard), tried := true }
    else s
  | .follow =>
    if s.due && s.flight == .idle then
      { s with flight := .offered (!s.keyboard), tried := true }
    else s
  | .acceptKeyboard =>
    match s.flight with
    | .offered target =>
      { s with
        flight := .accepted target
        members := put s.members target (onHost s.plans target || onHost s.members target) }
    | _ => s
  | .writeKeyboard =>
    match s.flight with
    | .accepted target => { s with flight := .written target }
    | _ => s
  | .arriveKeyboard =>
    match s.flight with
    | .written target =>
      { s with keyboard := target, flight := .idle, awake := true, tried := false, manual := false }
    | _ => s
  | .failKeyboard =>
    match s.flight with
    | .idle => s
    | _ => { s with flight := .idle, tried := true }
  | .withdraw =>
    if !{ s with tried := false }.due then
      match s.flight with
      | .offered _ | .accepted _ => { s with flight := .idle, tried := false }
      | _ => s
    else s
  | .sleep => if s.flight == .idle then { s with awake := false } else s
  | .wake => if s.flight == .idle then { s with awake := true, tried := false } else s
  | .manualSwitch =>
    if s.flight == .idle then { s with keyboard := !s.keyboard, manual := true, tried := false }
    else s

/-- Hosts away from the mouse need a plan, as does its source during a crossing. -/
private def needs (s : State) (host : Bool) : Prop := host ≠ s.mouse ∨ s.crossing ≠ .idle

/-- Enrollment covers the current keyboard and accepted arrivals, not just devices in inventory. -/
private def Covered (s : State) : Prop :=
  (s.crossing ≠ .idle → onHost s.plans s.mouse = true) ∧
  (s.crossing = .accepted → onHost s.plans (!s.mouse) = true) ∧
  (s.manual = false → needs s s.keyboard →
    onHost s.plans s.keyboard = true ∧ onHost s.members s.keyboard = true) ∧
  (∀ target, s.flight = .offered target → needs s target → onHost s.plans target = true) ∧
  (∀ target, s.flight.coming target = true → needs s target →
    onHost s.plans target = true ∧ onHost s.members target = true) ∧
  (s.flight ≠ .idle → s.tried = true) ∧
  (∀ target, s.flight = .offered target ∨ s.flight = .accepted target ∨
    s.flight = .written target → target = !s.keyboard)

set_option maxHeartbeats 0 in
-- Checking every host, flight stage and event exceeds the default tactic budget.
private theorem covered_advance (s : State) (e : Event) (h : Covered s) :
    Covered (advance s e) := by
  rcases s with ⟨mouse, keyboard, awake, manual, tried, ⟨pl, pr⟩, ⟨ml, mr⟩, crossing, flight⟩
  cases mouse <;> cases keyboard <;> cases crossing <;> cases flight <;>
    (try (rename_i target; cases target)) <;> cases e <;>
    simp_all [Covered, needs, advance, State.due, Flight.coming, onHost, put] <;>
    split_ifs at * <;> simp_all

/-- States reached from co-located devices, with no plans yet. -/
inductive Reachable : State → Prop
  | start (host awake : Bool) : Reachable
      ⟨host, host, awake, false, false, (false, false), (false, false), .idle, .idle⟩
  | step {s : State} (h : Reachable s) (e : Event) : Reachable (advance s e)

private theorem Reachable.covered {s : State} (h : Reachable s) : Covered s := by
  induction h with
  | start host awake => simp [Covered, needs, Flight.coming]
  | step _ e ih => exact covered_advance _ e ih

/-- A stable scheduler poll has no unstarted follow-up left. -/
structure Quiescent (s : State) : Prop where
  /-- Mouse requests have either arrived or reached their deadline. -/
  mouse_idle : s.crossing = .idle
  /-- No keyboard transfer remains. -/
  keyboard_idle : s.flight = .idle
  /-- The actor has polled this stable state. -/
  polled : advance s .follow = s

/-- A separated awake keyboard at rest was put there by the user or was already tried on
its current connection. -/
theorem reunion {s : State} (h : Reachable s) (hq : Quiescent s)
    (ha : s.awake = true) (hsplit : s.keyboard ≠ s.mouse) :
    s.manual = true ∨ s.tried = true := by
  have hc := h.covered
  rcases s with ⟨mouse, keyboard, awake, manual, tried, ⟨pl, pr⟩, ⟨ml, mr⟩, crossing, flight⟩
  rcases hq with ⟨hm, hf, hp⟩
  subst hm hf
  cases mouse <;> cases keyboard <;> cases manual <;> cases tried <;>
    simp_all [Covered, needs, advance, State.due, Flight.coming, onHost]

/-- Automatic events after the last mouse event and the last external reconnection. -/
def Event.automatic : Event → Bool
  | .follow | .acceptKeyboard | .writeKeyboard | .arriveKeyboard | .failKeyboard | .withdraw => true
  | _ => false

/-- Remaining stages, including the one corrective return of an already written wrong-way
transfer. A failed attempt consumes its connection's only try. -/
def State.rank (s : State) : ℕ :=
  (if s.due then 8 else 0) +
    match s.flight with
    | .idle => 0
    | .offered target => if target == s.mouse then 3 else 11
    | .accepted target => if target == s.mouse then 2 else 10
    | .written target => if target == s.mouse then 1 else 9

set_option maxHeartbeats 0 in
-- Checking the rank over every automatic event exceeds the default tactic budget.
private theorem rank_drops (s : State) (e : Event) (h : Covered s)
    (hm : s.crossing = .idle) (ha : e.automatic = true) (hne : advance s e ≠ s) :
    (advance s e).rank < s.rank := by
  rcases s with ⟨mouse, keyboard, awake, manual, tried, ⟨pl, pr⟩, ⟨ml, mr⟩, crossing, flight⟩
  subst hm
  cases mouse <;> cases keyboard <;> cases flight <;>
    (try (rename_i target; cases target)) <;> cases e <;>
    simp_all [Covered, needs, advance, State.due, Flight.coming, Event.automatic,
      State.rank, onHost, put] <;> split_ifs at * <;> simp_all

/-- Once mouse events and external reconnections stop, automatic follow-up cannot run forever.
Stuttering scheduler polls are not transfers and are excluded. -/
theorem automatic_steps_stop {run : ℕ → State} (hr : Reachable (run 0))
    (hm : ∀ n, (run n).crossing = .idle) :
    ¬ ∀ n, ∃ e, e.automatic = true ∧ run (n + 1) = advance (run n) e ∧ run (n + 1) ≠ run n := by
  intro hrun
  have reach : ∀ n, Reachable (run n) := by
    intro n
    induction n with
    | zero => exact hr
    | succ n ih =>
      obtain ⟨e, _, he, _⟩ := hrun n
      rw [he]
      exact ih.step e
  refine not_strictAnti_of_wellFoundedLT (fun n ↦ (run n).rank)
    (strictAnti_nat_of_succ_lt fun n ↦ ?_)
  obtain ⟨e, ha, he, hne⟩ := hrun n
  rw [he] at hne ⊢
  exact rank_drops _ e (reach n).covered (hm n) ha hne

/-- Finite external reconnections are necessary: a failed follow-up, sleep and wake return
to the same ready state, so the cycle can repeat without another user crossing. -/
theorem external_wakes_can_repeat_failures : ∃ s : State, Reachable s ∧
    advance (advance (advance (advance s .follow) .failKeyboard) .sleep) .wake = s ∧
    advance s .follow ≠ s := by
  refine ⟨_, (((Reachable.start false true).step .prepareMouse).step .acceptMouse).step
    .arriveMouse, ?_, ?_⟩ <;> decide

/-- External device sleep and wake need not stop for physical keyboard moves to stop. -/
def Event.autonomous (e : Event) : Bool :=
  e.automatic || e == .sleep || e == .wake

/-- An already dispatched wrong-way transfer can move away once, then return once. -/
def State.movesLeft (s : State) : ℕ :=
  (if s.keyboard == s.mouse then 0 else 1) +
    match s.flight with
    | .idle => 0
    | .offered target | .accepted target | .written target => if target == s.mouse then 0 else 2

/-- Count actual confirmed moves, not failed requests or writes. -/
def movement (s : State) (e : Event) : ℕ :=
  match e, s.flight with
  | .arriveKeyboard, .written _ => 1
  | _, _ => 0

set_option maxHeartbeats 0 in
-- Checking move accounting over every event exceeds the default tactic budget.
private theorem movesLeft_step (s : State) (e : Event) (h : Covered s)
    (hm : s.crossing = .idle) (ha : e.autonomous = true) :
    movement s e + (advance s e).movesLeft ≤ s.movesLeft := by
  rcases s with ⟨mouse, keyboard, awake, manual, tried, ⟨pl, pr⟩, ⟨ml, mr⟩, crossing, flight⟩
  subst hm
  cases mouse <;> cases keyboard <;> cases flight <;>
    (try (rename_i target; cases target)) <;> cases e <;>
    simp_all [Covered, needs, advance, State.due, Flight.coming, Event.automatic,
      Event.autonomous, State.movesLeft, movement, onHost, put] <;>
    split_ifs at * <;> simp_all

private theorem movesLeft_le_two (s : State) (h : Covered s) : s.movesLeft ≤ 2 := by
  rcases s with ⟨mouse, keyboard, awake, manual, tried, plans, members, crossing, flight⟩
  cases mouse <;> cases keyboard <;> cases flight <;>
    (try (rename_i target; cases target)) <;> simp_all [Covered, State.movesLeft]

/-- After the final mouse event, at most two keyboard moves remain, even with infinitely many
external sleep/wake events and failed attempts. The bound includes a previously dispatched
wrong-way transfer and its corrective return. -/
theorem keyboard_moves_bounded {run : ℕ → State} (hr : Reachable (run 0)) (events : ℕ → Event)
    (hm : ∀ n, (run n).crossing = .idle) (ha : ∀ n, (events n).autonomous = true)
    (hs : ∀ n, run (n + 1) = advance (run n) (events n)) (n : ℕ) :
    ∑ i ∈ Finset.range n, movement (run i) (events i) ≤ 2 := by
  have reach : ∀ i, Reachable (run i) := by
    intro i
    induction i with
    | zero => exact hr
    | succ i ih => rw [hs i]; exact ih.step _
  have bound : ∀ i, (∑ j ∈ Finset.range i, movement (run j) (events j)) +
      (run i).movesLeft ≤ (run 0).movesLeft := by
    intro i
    induction i with
    | zero => simp
    | succ i ih =>
      have step := movesLeft_step (run i) (events i) (reach i).covered (hm i) (ha i)
      rw [← hs i] at step
      rw [Finset.sum_range_succ]
      omega
  have initial := movesLeft_le_two (run 0) hr.covered
  have total := bound n
  omega

end OpenLogi.FlowFollowUp
