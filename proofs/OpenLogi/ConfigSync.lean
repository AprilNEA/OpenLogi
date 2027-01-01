module

public import Mathlib.Data.Nat.Basic
public import Lean.Elab.Tactic.Omega

/-!
# Configuration at a quiescent cut

Rust sources:

* `openlogi-core/src/config/file.rs`: `ConfigFile::save` checks the source under the sidecar lock
  and atomically replaces the file. A successful save creates a reload obligation.
* `openlogi-agent/src/server.rs`: `reload_from` holds the lock `reloads` from before the read until
  after application, publication and synchronous effects. RPC tasks and Flow pairing share this
  path. The file lock does NOT exclude a save while the agent holds this lock.
* `openlogi-agent-core/src/observable.rs`: `set_config_revision` advances the observation generation
  on EVERY successful reload, including one whose content equals the previous revision.
* `openlogi-desktop/src/state/config.rs`: `saved_elsewhere` skips only the current file revision;
  otherwise it reads disk. `refresh_feature` reads again before adopting.
* `openlogi-desktop/src/state/reconciliation.rs`: an adoption owes a saved reload of its own.
* `openlogi-desktop/src/services/ipc.rs`: owed reloads survive disconnection and coalesce without
  losing the last obligation. Snapshots can be buffered; a caught-up observer has delivered the
  latest publication. Receipts can request another read, but cannot change the file themselves.

`quiescent_consistent` covers every reachable quiescent state, with no bound on writers, saves,
reloads, coalescing, or delayed reports. It is a conditional safety theorem, not a claim that an
unfair scheduler, an unreachable agent, or a failing disk must eventually become quiescent.

Abstraction and assumptions:

* `Value` identifies complete file text, including formatting. Revision equality identifies equal
  text on this execution; digest collisions are outside the model. Agent values stand for parsing
  that text, not for hardware writes completing successfully or OS services accepting a setting.
* Startup may have different baselines, provided the GUI owes its initial `LoadConfig` and has not
  received its initial snapshot. An established common baseline can start without a reload.
* All successful writes use the same stable path and atomic replacement. Writers cooperate with
  the sidecar lock and every committed write owes a reload until a subsequent read covers it.
  The debt includes the interval between commit and sending the reload command, and a Flow watch
  update not consumed yet. Failed saves are stuttering steps because the GUI restores its baseline.
* Reads and reloads eventually succeed before the cut under consideration. Read-only startup,
  invalid TOML, abandoned RPCs, crashes, changing symlink targets, revision/generation wraparound,
  and edits by an editor that bypasses the file lock and reload protocol are excluded.
* The GUI is one serialized state owner. A file read and its later adoption are separate steps;
  writers may run between them. The first disk check and the second read in `refresh_feature` may
  select the same snapshot when nothing intervenes; `reread` permits a newer snapshot as in Rust.
* A report at the current generation names the published revision. Older reports may name ANY
  value, an overapproximation of delayed IPC messages. `seen` is the greatest generation already
  processed by the GUI, not an extra field required in `ConfigState`.
* A quiescent cut has no owed/in-flight reload or GUI read, and the latest publication has reached
  the GUI. Accepted receipts and errors that do not mutate these values are stuttering steps;
  mismatch receipts and explicit recovery are overapproximated by `retry`.
-/

@[expose] public section

namespace OpenLogi.ConfigSync

variable {Value : Type*}

/-- One reload owns the lock through publication. -/
inductive Reload (Value : Type*)
  | idle
  | reading (value : Value)
  | applied (value : Value)
  deriving DecidableEq

/-- The GUI callback may read twice before it installs a file and queues its reload. -/
inductive Gui (Value : Type*)
  | idle
  | looking
  | adopting (value : Value)
  deriving DecidableEq

/-- The file, the two readers, and the work that prevents a quiescent cut. -/
structure State (Value : Type*) where
  /-- Latest committed complete file text. -/
  disk : Value
  /-- Text from which the orchestrator's current config was parsed. -/
  agent : Value
  /-- `AgentSnapshot::config_revision`. -/
  published : Value
  /-- The GUI's persisted `ConfigFile` baseline, not a pending hardware edit. -/
  file : Value
  /-- Reload obligations not yet read; their callers and identities are unrestricted. -/
  pending : ℕ
  /-- The owner of the reload lock. -/
  reload : Reload Value
  /-- A serialized GUI read/adoption in progress. -/
  gui : Gui Value
  /-- Latest config publication generation. Other snapshot changes may also advance it. -/
  generation : ℕ
  /-- Greatest report generation processed by the GUI. -/
  seen : ℕ
  deriving DecidableEq

/-- Start with a common file. The first observation is still owed. -/
def initial (value : Value) : State Value :=
  ⟨value, value, value, value, 0, .idle, .idle, 1, 0⟩

/-- Transitions of the fixed protocol. `notify = false` retains the old notification deduplication
solely for the counterexample below. -/
inductive Step [DecidableEq Value] (notify : Bool) : State Value → State Value → Prop
  /-- Any cooperating external writer commits and owes a reload. -/
  | external (s : State Value) (value : Value) :
      Step notify s { s with disk := value, pending := s.pending + 1 }
  /-- A successful GUI save checks its baseline, replaces the file, and owes a reload. -/
  | save (s : State Value) (value : Value) (hw : s.disk = s.file) (hg : s.gui = .idle) :
      Step notify s { s with disk := value, file := value, pending := s.pending + 1 }
  /-- Coalescing can remove an obligation only while another unread one remains. -/
  | coalesce (s : State Value) (n : ℕ) (hp : s.pending = n + 2) :
      Step notify s { s with pending := n + 1 }
  /-- Take the lock BEFORE reading, not after. -/
  | read (s : State Value) (n : ℕ) (hp : s.pending = n + 1) (hr : s.reload = .idle) :
      Step notify s { s with pending := n, reload := .reading s.disk }
  /-- Other writers may replace disk while this lock remains held. -/
  | apply (s : State Value) (value : Value) (hr : s.reload = .reading value) :
      Step notify s { s with agent := value, reload := .applied value }
  /-- Publish before releasing the lock. A fresh read must be observable even at the same text. -/
  | publish (s : State Value) (value : Value) (hr : s.reload = .applied value) :
      Step notify s { s with
        published := value
        reload := .idle
        generation := if notify || decide (value ≠ s.published) then s.generation + 1
          else s.generation }
  /-- A non-config snapshot change also wakes the observer. -/
  | news (s : State Value) : Step notify s { s with generation := s.generation + 1 }
  /-- Delayed reports are allowed; only a report of the current generation must be current. -/
  | report (s : State Value) (g : ℕ) (value : Value) (hg : g ≤ s.generation)
      (hv : g = s.generation → value = s.published) (hi : s.gui = .idle) :
      Step notify s { s with
        seen := max s.seen g
        gui := if value = s.file then .idle else .looking }
  /-- `saved_elsewhere`: the differing report finds the GUI's file still on disk. -/
  | unchanged (s : State Value) (hg : s.gui = .looking) (hd : s.disk = s.file) :
      Step notify s { s with gui := .idle }
  /-- `saved_elsewhere` finds an external edit. -/
  | changed (s : State Value) (hg : s.gui = .looking) :
      Step notify s { s with gui := .adopting s.disk }
  /-- `refresh_feature` can read again after a writer replaced the first read. -/
  | reread (s : State Value) (value : Value) (hg : s.gui = .adopting value) :
      Step notify s { s with gui := .adopting s.disk }
  /-- Installing a baseline owes its own reload, even if the adopted snapshot is now stale. -/
  | adopt (s : State Value) (value : Value) (hg : s.gui = .adopting value) :
      Step notify s { s with file := value, gui := .idle, pending := s.pending + 1 }
  /-- A mismatch receipt or explicit recovery starts another disk read. -/
  | retry (s : State Value) (hg : s.gui = .idle) :
      Step notify s { s with gui := .looking }

/-- Finite executions of arbitrary length. -/
inductive Reachable [DecidableEq Value] (notify : Bool) : State Value → Prop
  | start (value : Value) : Reachable notify (initial value)
  /-- `AppState::new` queues `LoadConfig` even when startup reads selected different files. -/
  | recover (disk agent published file : Value) :
      Reachable notify ⟨disk, agent, published, file, 1, .idle, .idle, 1, 0⟩
  | step {s t : State Value} : Reachable notify s → Step notify s t → Reachable notify t

/-- No save notification, reload, GUI read, or latest report remains outstanding. -/
structure Quiescent (s : State Value) : Prop where
  /-- Includes saved-but-not-sent reload commands and coalesced Flow notifications. -/
  pending : s.pending = 0
  /-- No lock owner remains. -/
  reload : s.reload = .idle
  /-- No callback is about to install a previously read file. -/
  gui : s.gui = .idle
  /-- The latest publication has reached the GUI state owner, not just the IPC worker. -/
  observed : s.seen = s.generation

private def ReloadSafe (s : State Value) : Prop :=
  match s.reload with
  | .idle => s.pending = 0 → s.agent = s.disk ∧ s.published = s.disk
  | .reading value => s.pending = 0 → value = s.disk
  | .applied value => s.agent = value ∧ (s.pending = 0 → value = s.disk)

private structure Safe (s : State Value) : Prop where
  reload : ReloadSafe s
  seen : s.seen ≤ s.generation
  gui : s.pending = 0 → s.reload = .idle → s.gui = .idle →
    s.seen = s.generation → s.file = s.disk

private theorem Safe.step [DecidableEq Value] {s t : State Value}
    (h : Safe s) (hs : Step true s t) : Safe t := by
  have hreload := h.reload
  cases hs with
  | external value =>
    refine ⟨?_, h.seen, by simp⟩
    cases hr : s.reload <;> simp_all [ReloadSafe]
  | save value hw hg =>
    refine ⟨?_, h.seen, by simp⟩
    cases hr : s.reload <;> simp_all [ReloadSafe]
  | coalesce n hp =>
    refine ⟨?_, h.seen, by simp⟩
    cases hr : s.reload <;> simp_all [ReloadSafe]
  | read n hp hr =>
    exact ⟨by simp [ReloadSafe], h.seen, by simp⟩
  | apply value hr =>
    have hr' : s.pending = 0 → value = s.disk := by simpa [ReloadSafe, hr] using h.reload
    exact ⟨⟨rfl, hr'⟩, h.seen, by simp⟩
  | publish value hr =>
    have hr' : s.agent = value ∧ (s.pending = 0 → value = s.disk) := by
      simpa [ReloadSafe, hr] using h.reload
    refine ⟨?_, ?_, ?_⟩
    · simpa [ReloadSafe] using fun hp ↦ ⟨hr'.1.trans (hr'.2 hp), hr'.2 hp⟩
    · have := h.seen
      dsimp
      omega
    · have := h.seen
      dsimp
      omega
  | news =>
    refine ⟨h.reload, ?_, ?_⟩ <;> have := h.seen <;> dsimp <;> omega
  | report g value hg hv hi =>
    refine ⟨h.reload, max_le h.seen hg, ?_⟩
    intro hp hr hgui hseen
    have heq : value = s.file := by
      by_contra hn
      simp [hn] at hgui
    by_cases hold : s.seen = s.generation
    · exact h.gui hp hr hi hold
    · have hcurrent : g = s.generation := by
        have := h.seen
        change max s.seen g = s.generation at hseen
        omega
      change s.reload = .idle at hr
      have hpub : s.published = s.disk := (by
        simpa [ReloadSafe, hr] using h.reload :
        s.pending = 0 → s.agent = s.disk ∧ s.published = s.disk) hp |>.2
      exact heq.symm.trans ((hv hcurrent).trans hpub)
  | unchanged hg hd => exact ⟨h.reload, h.seen, fun _ _ _ _ ↦ hd.symm⟩
  | changed hg => exact ⟨h.reload, h.seen, by simp⟩
  | reread value hg => exact ⟨h.reload, h.seen, by simp⟩
  | adopt value hg =>
    refine ⟨?_, h.seen, by simp⟩
    cases hr : s.reload <;> simp_all [ReloadSafe]
  | retry hg => exact ⟨h.reload, h.seen, by simp⟩

private theorem Reachable.safe [DecidableEq Value] {s : State Value}
    (h : Reachable true s) : Safe s := by
  induction h with
  | start value => exact ⟨by simp [ReloadSafe, initial], by simp [initial], by simp [initial]⟩
  | recover disk agent published file => exact ⟨by simp [ReloadSafe], by simp, by simp⟩
  | step _ hs ih => exact ih.step hs

/-- At every quiescent cut, the agent config, its published revision and the GUI baseline all
identify the latest disk text, for any number of cooperating writers and any interleaving. -/
theorem quiescent_consistent [DecidableEq Value] {s : State Value}
    (h : Reachable true s) (hq : Quiescent s) :
    s.agent = s.disk ∧ s.published = s.disk ∧ s.file = s.disk := by
  have hs := h.safe
  have hr : s.agent = s.disk ∧ s.published = s.disk := by
    have := hs.reload
    simpa [ReloadSafe, hq.reload, hq.pending] using this
  exact ⟨hr.1, hr.2, hs.gui hq.pending hq.reload hq.gui hq.observed⟩

/-- With notification deduplication, three external saves can leave a caught-up GUI at the wrong
file even though every reload read the latest disk. No local GUI save is needed. -/
theorem deduplication_can_strand_gui : ∃ s : State ℕ, Reachable false s ∧ Quiescent s ∧
    s.agent = s.disk ∧ s.published = s.disk ∧ s.file ≠ s.disk := by
  have r := Reachable.start (notify := false) (0 : ℕ)
  have r := r.step (.external _ 1)
  have r := r.step (.read _ 0 rfl rfl)
  have r := r.step (.apply _ 1 rfl)
  have r := r.step (.publish _ 1 rfl)
  have r := r.step (.external _ 0)
  -- The GUI handles the report of 1 while disk has returned to its own file, 0.
  have r := r.step (.report _ 2 1 (by decide) (by decide) rfl)
  have r := r.step (.unchanged _ rfl rfl)
  have r := r.step (.external _ 1)
  have r := r.step (.coalesce _ 0 rfl)
  have r := r.step (.read _ 0 rfl rfl)
  have r := r.step (.apply _ 1 rfl)
  -- The fresh read of 1 emits no new generation, so the GUI never looks again.
  have r := r.step (.publish _ 1 rfl)
  exact ⟨_, r, ⟨rfl, rfl, rfl, rfl⟩, rfl, rfl, by decide⟩

/-- The old reload protocol also permits reading outside the lock. `reads` holds those snapshots;
completion still applies and publishes under a lock, but cannot undo the earlier read. -/
inductive UnlockedReachable [DecidableEq Value] : State Value → List Value → Prop
  | start (value : Value) : UnlockedReachable (initial value) []
  | step {s t : State Value} {reads : List Value} :
      UnlockedReachable s reads → Step true s t → UnlockedReachable t reads
  | read {s : State Value} {reads : List Value} (h : UnlockedReachable s reads)
      (n : ℕ) (hp : s.pending = n + 1) :
      UnlockedReachable { s with pending := n } (s.disk :: reads)
  | finish {s : State Value} {reads : List Value} {value : Value}
      (h : UnlockedReachable s (value :: reads)) (hr : s.reload = .idle) :
      UnlockedReachable { s with
        agent := value, published := value, generation := s.generation + 1 } reads

/-- Locking application and publication alone is insufficient: the earlier read can finish last.
Even after both RPCs and all reports finish, the agent and its revision can lag behind disk. -/
theorem read_before_lock_can_strand_agent : ∃ s : State ℕ,
    UnlockedReachable s [] ∧ Quiescent s ∧ s.file = s.disk ∧
    s.agent ≠ s.disk ∧ s.published ≠ s.disk := by
  have r := UnlockedReachable.start (2 : ℕ)
  have r := r.step (.external _ 1)
  have r := r.read 0 rfl
  have r := r.step (.external _ 2)
  have r := r.read 0 rfl
  have r := r.finish rfl
  have r := r.finish rfl
  have r := r.step (.report _ 3 1 (by decide) (by decide) rfl)
  have r := r.step (.unchanged _ rfl rfl)
  exact ⟨_, r, ⟨rfl, rfl, rfl, rfl⟩, rfl, by decide, by decide⟩

end OpenLogi.ConfigSync
