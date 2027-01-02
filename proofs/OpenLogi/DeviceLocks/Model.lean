module

public import Mathlib.Data.Set.Basic
public import Mathlib.Logic.Relation

/-!
# Device access locks: model

The locks that a device read or write waits for, and the order in which it waits.

Rust sources, in `crates/openlogi-agent-core/src/` unless a path says otherwise:

* `receiver_access.rs`: `ReceiverAccess`, the shared and exclusive device leases.
* `hardware/write_order.rs`: `WriteOrder`, one queue per setting and device. A queue has numbered
  slots and a mutex, the setting turn.
* `hardware.rs`: `TransportTurns`, and the read and write paths that take the locks.
* `hardware/disable_keys.rs`: the Disable Keys path.
* `hardware/light.rs`: standalone lights use request slots and the shared write worker.
* `orchestrator/shared_handles.rs`: `WriteOrders`, the settings that have a queue.
* `crates/openlogi-hid/src/lighting.rs`: `LightingJob`, one mutex per device.

What the model assumes about the Rust code:

* The theorem concerns lock waits: `Runs` means that no modelled lock blocks the request, not that
  native device I/O has returned. Eventual request completion additionally requires native I/O
  termination and fair scheduling. Gesture-owned writes deliberately retain their lease until
  accepted native writes finish, even after a response deadline or channel withdrawal.
* An exclusive request asks capture and host-switch sessions on covered devices to stop. A stalled
  native writer may keep its shared lease; the proof does not promise exclusive-lease acquisition.
* The holder of an exclusive lease takes none of these locks.
* A future that waits for a lock is polled or dropped, never kept idle.

The model lets any waiting request take a free mutex. Tokio hands the mutex to the request that has
waited longest, so every execution of the Rust code is one of the model. Standalone light reapplies
also take their setting mutex after their slot; no other request can reach that mutex before the
slot ends, so that mutex never blocks and the model omits it.
-/

@[expose] public section

namespace OpenLogi.DeviceLocks

/-- The settings where the newest write wins: `run_in_turn` and `within_turn`. Their writes take the
setting turn after the lease. Nobody waits for the slots of these queues. -/
inductive NewestWins
  | fnLock
  | reportRate
  | wheel
  | forceSensing
  | sidetone
  /-- The order that `PointerSpeeds` owns: pointer speed and DPI. -/
  | pointerSpeed

/-- The microphone settings: `run_unless_superseded`. The newest write wins here too, but a write
takes the setting turn before the lease, and no `replay` writes them. -/
inductive Microphone
  | gain
  | mute
  | headphoneVolume
  | pattern
  | blend

/-- The settings where every request runs, in request order: `run_in_order`, `leased_after_turn`,
and `ReservedTurn::wait`. A request waits for its slot before it takes a lease. -/
inductive InOrder
  | backlight
  | hostName
  | hostSwitch
  | followerCookies
  | disabledKeys
  | standaloneLight

variable (Device Transport : Type*)

/-- The locks with one holder at a time, each a `tokio::sync::Mutex`. -/
inductive Mutex
  /-- `LIGHTING_LOCKS`. -/
  | lighting (d : Device)
  /-- The setting turn of `WriteOrders::disabled_keys`. -/
  | disabledKeys (d : Device)
  /-- The setting turn of a setting where the newest write wins. -/
  | setting (s : NewestWins) (d : Device)
  /-- The setting turn of a microphone setting. -/
  | microphone (s : Microphone) (d : Device)
  /-- A `TransportTurn`. The devices of one receiver share it. -/
  | transport (t : Transport)

/-- One step of a request that can wait, or that lets a mutex go. -/
inductive Op
  /-- Wait until every earlier request for the setting on the device is gone.
  `OpenLogi.WriteOrder.Finished.isTurn_iff` proves that the Rust code waits for exactly that. -/
  | awaitSlot (s : InOrder) (d : Device)
  /-- Take a mutex. -/
  | lock (m : Mutex Device Transport)
  /-- Let a mutex go before the request ends. -/
  | unlock (m : Mutex Device Transport)
  /-- `acquire_for_io`: take a shared lease. -/
  | share (d : Device)
  /-- `acquire_exclusive`: take the exclusive lease that the request announced. -/
  | own (ds : Set Device)

variable {Device Transport} in
/-- The mutexes that a request holds after the step, given the ones it held before. -/
def Op.mutexesAfter (held : Set (Mutex Device Transport)) :
    Op Device Transport → Set (Mutex Device Transport)
  | .lock m => insert m held
  | .unlock m => held \ {m}
  | _ => held

variable {Device Transport} in
/-- The shared leases that a request holds after the step, given the ones it held before. -/
def Op.leasesAfter (held : Set Device) : Op Device Transport → Set Device
  | .share d => insert d held
  | _ => held

/-- What the agent asks of its devices. -/
inductive Request
  /-- Reads and writes under one lease, one after the other. `none` stands for one that takes only
  the transport turn, `some s` for one that takes its turn in the queue of `s` first:

  * `DeviceOp::run` and `DeviceOp::spawn_write` are `[none]`;
  * `run_in_turn` and the `spawn_replay` writes are `[some s]`;
  * the reconnect reapply is a sublist of `[some wheel, none, some reportRate, none]`. -/
  | leased (d : Device) (writes : List (Option NewestWins))
  /-- `run_unless_superseded`. -/
  | microphone (s : Microphone) (d : Device)
  /-- `run_in_order`, `spawn_timed_write_in_order`, and `read_disable_keys`. -/
  | inOrder (s : InOrder) (d : Device)
  /-- `run_disable_keys`. -/
  | disableKeys (d : Device)
  /-- `DeviceOp::lighting` and `DeviceOp::release_rgb_control`. -/
  | lighting (d : Device)
  /-- `hardware/light.rs`: explicit commands and settings reapplies. -/
  | standaloneLight (d : Device)
  /-- Pairing and unpairing take every device; a host transition and a Flow transfer take the
  devices that they move. -/
  | exclusive (ds : Set Device)
  /-- A capture or host-switch session, or a restore. `try_acquire_for_session` never waits: the
  session starts with its leases or not at all. -/
  | session (ds : Set Device)

variable {Device Transport}

namespace Request

/-- The slot that the request holds from its arrival to its end. -/
def slot : Request Device → Option (InOrder × Device)
  | inOrder s d => some (s, d)
  | disableKeys d => some (.disabledKeys, d)
  | standaloneLight d => some (.standaloneLight, d)
  | _ => none

/-- The devices that the request has announced as exclusive, from its arrival to its end. -/
def claims : Request Device → Set Device
  | exclusive ds => ds
  | _ => ∅

/-- The shared leases that the request holds when it starts. -/
def initialLeases : Request Device → Set Device
  | session ds => ds
  | _ => ∅

/-- The steps of one write under a lease. -/
def writeSteps (transport : Device → Transport) (d : Device) :
    Option NewestWins → List (Op Device Transport)
  | none => [.lock (.transport (transport d)), .unlock (.transport (transport d))]
  | some s =>
    [.lock (.setting s d), .lock (.transport (transport d)),
      .unlock (.transport (transport d)), .unlock (.setting s d)]

/-- The steps of a request, in order. The request lets go of everything when it ends. -/
def steps (transport : Device → Transport) : Request Device → List (Op Device Transport)
  | leased d writes => .share d :: writes.flatMap (writeSteps transport d)
  | microphone s d => [.lock (.microphone s d), .share d, .lock (.transport (transport d))]
  | inOrder s d => [.awaitSlot s d, .share d, .lock (.transport (transport d))]
  | disableKeys d =>
    [.awaitSlot .disabledKeys d, .lock (.disabledKeys d), .share d,
      .lock (.transport (transport d))]
  | lighting d => [.lock (.lighting d), .share d]
  | standaloneLight d => [.awaitSlot .standaloneLight d]
  | exclusive ds => [.own ds]
  | session _ => []

end Request

variable (Device Transport)

/-- A request that has arrived and has not ended. -/
structure Active where
  /-- What was asked. -/
  request : Request Device
  /-- The mutexes that the request holds. -/
  mutexes : Set (Mutex Device Transport)
  /-- The devices whose shared lease the request holds. -/
  leases : Set Device
  /-- The steps that the request has not taken. -/
  todo : List (Op Device Transport)

/-- The requests of the agent, numbered by arrival. -/
structure State where
  /-- The number of the next request. -/
  next : ℕ
  /-- The active requests. -/
  active : ℕ → Option (Active Device Transport)

variable {Device Transport}

namespace Active

/-- A request before its first step. -/
def start (transport : Device → Transport) (r : Request Device) : Active Device Transport where
  request := r
  mutexes := ∅
  leases := r.initialLeases
  todo := r.steps transport

/-- The request after it took `op`, with `rest` left to do. -/
def take (a : Active Device Transport) (op : Op Device Transport)
    (rest : List (Op Device Transport)) : Active Device Transport where
  request := a.request
  mutexes := op.mutexesAfter a.mutexes
  leases := op.leasesAfter a.leases
  todo := rest

end Active

/-- `Blocks i op j b`: request `j`, in state `b`, keeps request `i` from taking `op`. A request can
block itself: no lock here is reentrant. -/
def Blocks (i : ℕ) (op : Op Device Transport) (j : ℕ) (b : Active Device Transport) : Prop :=
  match op with
  | .awaitSlot s d => j < i ∧ b.request.slot = some (s, d)
  | .lock m => m ∈ b.mutexes
  | .unlock _ => False
  -- `AccessState::share`: a queued exclusive request already keeps new shared leases out.
  | .share d => d ∈ b.request.claims
  -- `AccessState::is_granted`.
  | .own ds => (j < i ∧ (ds ∩ b.request.claims).Nonempty) ∨ (ds ∩ b.leases).Nonempty

namespace State

/-- No request has arrived. -/
def empty : State Device Transport where
  next := 0
  active _ := none

/-- Replaces the state of one request. -/
def set (s : State Device Transport) (i : ℕ) (a : Option (Active Device Transport)) :
    State Device Transport :=
  { s with active := Function.update s.active i a }

/-- Whether `try_acquire_for_session` lets a session start. Every other request can always
arrive. -/
def Admits (s : State Device Transport) : Request Device → Prop
  | .session ds => ∀ j b, s.active j = some b → Disjoint ds b.request.claims
  | _ => True

/-- Request `i` waits for request `j`. -/
def WaitsFor (s : State Device Transport) (i j : ℕ) : Prop :=
  ∃ a op rest b, s.active i = some a ∧ a.todo = op :: rest ∧ s.active j = some b ∧ Blocks i op j b

/-- Request `i` is active and waits for nobody: it takes its next step or does its device I/O. -/
def Runs (s : State Device Transport) (i : ℕ) : Prop :=
  (s.active i).isSome ∧ ∀ j, ¬ s.WaitsFor i j

end State

/-- What can happen next. -/
inductive Step (transport : Device → Transport) :
    State Device Transport → State Device Transport → Prop
  /-- A request arrives, which reserves its slot and announces its claim. -/
  | arrive {s} (r : Request Device) (h : s.Admits r) :
    Step transport s { s.set s.next (some (.start transport r)) with next := s.next + 1 }
  /-- A request that waits for nobody takes its next step. -/
  | advance {s i a op rest} (ha : s.active i = some a) (htodo : a.todo = op :: rest)
    (hfree : ∀ j, ¬ s.WaitsFor i j) :
    Step transport s (s.set i (some (a.take op rest)))
  /-- A request ends, at any point: it is done, it failed, its deadline passed, or its caller
  dropped it. -/
  | leave {s i} : Step transport s (s.set i none)
  /-- `replay`: a settings write stands aside for an exclusive request and starts over. -/
  | restart {s i a d writes} (ha : s.active i = some a) (hr : a.request = .leased d writes) :
    Step transport s (s.set i (some (.start transport a.request)))

/-- The states that the agent can reach. -/
def Reachable (transport : Device → Transport) (s : State Device Transport) : Prop :=
  Relation.ReflTransGen (Step transport) .empty s

end OpenLogi.DeviceLocks
