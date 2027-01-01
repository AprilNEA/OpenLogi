module

public import Mathlib.Data.List.Pairwise
public import Mathlib.Order.Nat
public import Mathlib.Tactic.Set

/-!
# Flow clipboard sync: receiving

When the pointer crosses to this computer, the text copied on the other one is put on this
clipboard. Meanwhile the user can copy something here, and that copy must stay.

Rust sources:

* `crates/openlogi-agent-core/src/flow/runtime/clipboard/ledger.rs`:
  `Ledger::announced`, `Ledger::unchanged_since`, `Ledger::received`.
* `crates/openlogi-agent-core/src/flow/runtime/clipboard.rs`:
  `ClipboardSync::announced`, `Waiting`, and `Shared::fetch`, the one worker.
* `crates/openlogi-clipboard/src/windows.rs`: `replace_text`, including its locked counter sample.

Results, for any number of announces, peers, and copies:

* `write_keeps_copies`: a text is written only when the user copied nothing since its announce came;
* `newest_is_not_refused`: the clipboard refuses the newest text for no other reason;
* `change_after_write_refuses_waiting`: a counter advance after the write is outside its receipt,
  so a text already waiting cannot overwrite that change;
* `written_in_order`: an older text never lands after a newer one.

What the model assumes about the Rust code and the system:

* The clipboard has a counter that every copy raises. The Rust counter has 32 bits and wraps; the
  one here does not.
* Anything else that raises the counter counts as a copy here, because the Rust code cannot tell the
  difference: the newest text is then refused although the user copied nothing. This includes
  close-time format synthesis. Whether a normal first read of delayed-rendered contents also raises
  the counter remains unconfirmed: Wine's clipboard tests expect the counter to stay.
* An announce reads the counter and gets its place in the order in one step. The Rust code reads the
  counter just before it takes the ledger lock.
* `replace_text` compares the counter, writes, and samples the receipt counter under one clipboard
  lock. A later advance, including one caused by releasing the clipboard, is a separate `copy` step
  even when the worker has not recorded the receipt yet. A notification arriving after that advance
  records the new counter and does not need the receipt to include it.
* A write that reports an error changes nothing, also when it missed `ACCESS_TIMEOUT`.

An announce that `Ledger::announced` ignores, because it is older than one from the same peer,
changes nothing here either.

This model covers receiving only. A close-time advance can also make the sending ledger announce
the same received text again, since its shared-copy counter still names the locked sample.
-/

@[expose] public section

namespace OpenLogi.ClipboardSync

/-- `Ticket`: an announce that came. -/
structure Ticket where
  /-- Its place in the order that all announces came in. -/
  order : ℕ
  /-- The counter of the clipboard at that moment. -/
  change : ℕ
  /-- How often the user had copied something here. The Rust code cannot know this. -/
  copies : ℕ

/-- What the worker does: `Shared::fetch`. -/
inductive Worker
  | idle
  /-- It fetches the text of the announce. -/
  | fetching (t : Ticket)
  /-- It is about to write the text over the contents that the counter `before` stands for. -/
  | writing (t : Ticket) (before : ℕ)
  /-- It wrote the text, and the ledger does not know yet. -/
  | written (before after : ℕ)

/-- The clipboard, the ledger, and the worker. -/
structure State where
  /-- The counter of the clipboard. -/
  change : ℕ
  /-- How often the user copied something here. -/
  copies : ℕ
  /-- `Ledger::newest`. -/
  newest : ℕ
  /-- `Ledger::received`: the counter before and after the last text was written. -/
  received : Option (ℕ × ℕ)
  /-- `Waiting::fetch`. -/
  waiting : Option Ticket
  /-- The worker. -/
  worker : Worker
  /-- The announces whose text was written, last one first. -/
  texts : List ℕ

/-- `unchanged_since`, without the check for a newer announce. -/
def resolve (received : Option (ℕ × ℕ)) (t : Ticket) : ℕ :=
  match received with
  | some (before, after) => if before ≤ t.change ∧ t.change ≤ after then after else t.change
  | none => t.change

/-- `unchanged_since`: the counter that the clipboard still has unless something was copied here. -/
def State.unchangedSince (s : State) (t : Ticket) : Option ℕ :=
  if t.order = s.newest then some (resolve s.received t) else none

/-- What can happen. -/
inductive Step : State → State → Prop
  /-- The user copies something here, or something else raises the counter. -/
  | copy (s : State) (d : ℕ) (hd : 0 < d) :
      Step s { s with change := s.change + d, copies := s.copies + 1 }
  /-- `announced`: a peer announces a text, or that it has none that it can send. -/
  | announce (s : State) (text : Bool) :
      Step s { s with
        newest := s.newest + 1
        waiting := if text then some ⟨s.newest + 1, s.change, s.copies⟩ else none }
  /-- The worker takes the waiting announce. -/
  | take (s : State) {t : Ticket} (hw : s.waiting = some t) (hidle : s.worker = .idle) :
      Step s { s with
        waiting := none
        worker := if (s.unchangedSince t).isSome then .fetching t else .idle }
  /-- The text does not come, or cannot be written. -/
  | fail (s : State) {t : Ticket} (hf : s.worker = .fetching t) : Step s { s with worker := .idle }
  /-- The text came. The worker asks what the counter has to be. -/
  | check (s : State) {t : Ticket} (hf : s.worker = .fetching t) :
      Step s { s with worker := match s.unchangedSince t with
        | some before => .writing t before
        | none => .idle }
  /-- Another program has the clipboard, so the worker tries again. -/
  | busy (s : State) {t : Ticket} {before : ℕ} (hw : s.worker = .writing t before) :
      Step s { s with worker := .fetching t }
  /-- `replace_text` finds the counter that it expects and writes. The counter stays when the
  clipboard has this text already. -/
  | write (s : State) {t : Ticket} {before : ℕ} (d : ℕ) (hw : s.worker = .writing t before)
      (hsame : s.change = before) :
      Step s { s with
        change := s.change + d
        worker := .written before (s.change + d)
        texts := t.order :: s.texts }
  /-- `replace_text` finds another counter and leaves the clipboard alone. -/
  | refuse (s : State) {t : Ticket} {before : ℕ} (hw : s.worker = .writing t before)
      (hother : s.change ≠ before) : Step s { s with worker := .idle }
  /-- `received`: the ledger learns of the text. -/
  | record (s : State) {before after : ℕ} (hw : s.worker = .written before after) :
      Step s { s with received := some (before, after), worker := .idle }

/-- The states that clipboard sync can get into. -/
inductive Reachable : State → Prop
  | start (change : ℕ) : Reachable ⟨change, 0, 0, none, none, .idle, []⟩
  | step {s t : State} : Reachable s → Step s t → Reachable t

/-! ### What the counter says about copies -/

/-- What the ledger will know once the worker is done with it. -/
private def State.recorded (s : State) : Option (ℕ × ℕ) :=
  match s.worker with
  | .written before after => some (before, after)
  | _ => s.received

/-- The announce that the worker is busy with. -/
private def State.job (s : State) : Option Ticket :=
  match s.worker with
  | .fetching t => some t
  | .writing t _ => some t
  | _ => none

/-- With the clipboard at `change` after `copies` copies, the counter tells whether the user copied
something since `t` came. -/
private structure Fresh (change copies : ℕ) (received : Option (ℕ × ℕ)) (t : Ticket) : Prop where
  copies_le : t.copies ≤ copies
  same : t.copies = copies → resolve received t = change
  copied : t.copies < copies → resolve received t < change

private theorem le_resolve (received : Option (ℕ × ℕ)) (t : Ticket) :
    t.change ≤ resolve received t := by
  unfold resolve
  split
  · split_ifs with h
    · exact h.2
    · exact le_rfl
  · exact le_rfl

private theorem Fresh.resolve_le {change copies : ℕ} {received : Option (ℕ × ℕ)} {t : Ticket}
    (h : Fresh change copies received t) : resolve received t ≤ change :=
  h.copies_le.eq_or_lt.elim (fun he ↦ (h.same he).le) fun hlt ↦ (h.copied hlt).le

/-- A copy by the user. -/
private theorem Fresh.copy {change copies : ℕ} {received : Option (ℕ × ℕ)} {t : Ticket}
    (h : Fresh change copies received t) {d : ℕ} (hd : 0 < d) :
    Fresh (change + d) (copies + 1) received t where
  copies_le := h.copies_le.trans (Nat.le_succ _)
  same he := by have := h.copies_le; omega
  copied _ := by have := h.resolve_le; omega

/-- An announce that just came. -/
private theorem Fresh.new {change : ℕ} {received : Option (ℕ × ℕ)}
    (h : ∀ r ∈ received, r.2 ≤ change) (order copies : ℕ) :
    Fresh change copies received ⟨order, change, copies⟩ where
  copies_le := le_rfl
  same _ := by
    unfold resolve
    split
    · split_ifs with hin
      · exact le_antisymm (h _ rfl) hin.2
      · rfl
    · rfl
  copied hlt := absurd hlt (lt_irrefl _)

/-- The write of an older text, for an announce that came once the worker was ready to write. -/
private theorem Fresh.write {change copies : ℕ} {received : Option (ℕ × ℕ)} {t : Ticket}
    (h : Fresh change copies received t) (hle : change ≤ t.change) (d : ℕ) :
    Fresh (change + d) copies (some (change, change + d)) t := by
  have hchange : t.change = change := le_antisymm ((le_resolve _ _).trans h.resolve_le) hle
  refine ⟨h.copies_le, fun _ ↦ by simp [resolve, hchange], fun hlt ↦ ?_⟩
  exact absurd (hle.trans (le_resolve received t)) (not_le.2 (h.copied hlt))

private structure Ok (s : State) : Prop where
  recorded_le : ∀ r ∈ s.recorded, r.2 ≤ s.change
  waiting_order : ∀ t ∈ s.waiting, t.order = s.newest
  waiting_fresh : ∀ t ∈ s.waiting, Fresh s.change s.copies s.recorded t
  job_le : ∀ t ∈ s.job, t.order ≤ s.newest
  job_lt : ∀ t ∈ s.job, ∀ t' ∈ s.waiting, t.order < t'.order
  job_fresh : ∀ t ∈ s.job, t.order = s.newest → Fresh s.change s.copies s.received t
  writing_le : ∀ t b, s.worker = .writing t b → b ≤ s.change
  writing_copies : ∀ t b, s.worker = .writing t b → s.change = b → t.copies = s.copies
  writing_newest : ∀ t b, s.worker = .writing t b → t.order = s.newest → resolve s.received t = b
  writing_waiting : ∀ t b, s.worker = .writing t b → ∀ t' ∈ s.waiting, b ≤ t'.change
  texts_le : ∀ o ∈ s.texts, o ≤ s.newest
  texts_waiting : ∀ o ∈ s.texts, ∀ t ∈ s.waiting, o < t.order
  texts_job : ∀ o ∈ s.texts, ∀ t ∈ s.job, o < t.order
  sorted : s.texts.Pairwise (· > ·)

/-- The worker stops without a write. -/
private theorem Ok.idle {s : State} (h : Ok s) (hw : s.recorded = s.received) :
    Ok { s with worker := .idle } where
  recorded_le := hw ▸ h.recorded_le
  waiting_order := h.waiting_order
  waiting_fresh := hw ▸ h.waiting_fresh
  job_le := by simp [State.job]
  job_lt := by simp [State.job]
  job_fresh := by simp [State.job]
  writing_le := by simp
  writing_copies := by simp
  writing_newest := by simp
  writing_waiting := by simp
  texts_le := h.texts_le
  texts_waiting := h.texts_waiting
  texts_job := by simp [State.job]
  sorted := h.sorted

private theorem Ok.step {s s' : State} (h : Ok s) (hstep : Step s s') : Ok s' := by
  cases hstep with
  | copy d hd =>
    exact {
      recorded_le := fun r hr ↦ (h.recorded_le r hr).trans (Nat.le_add_right _ _)
      waiting_order := h.waiting_order
      waiting_fresh := fun t ht ↦ (h.waiting_fresh t ht).copy hd
      job_le := h.job_le
      job_lt := h.job_lt
      job_fresh := fun t ht hn ↦ (h.job_fresh t ht hn).copy hd
      writing_le := fun t b hw ↦ (h.writing_le t b hw).trans (Nat.le_add_right _ _)
      writing_copies := fun t b hw hb ↦ by
        have := h.writing_le t b hw
        simp only at hb
        omega
      writing_newest := h.writing_newest
      writing_waiting := h.writing_waiting
      texts_le := h.texts_le
      texts_waiting := h.texts_waiting
      texts_job := h.texts_job
      sorted := h.sorted }
  | announce text =>
    have hold : ∀ t ∈ s.job, t.order ≠ s.newest + 1 := fun t ht ↦ by
      have := h.job_le t ht
      omega
    set ticket : Ticket := ⟨s.newest + 1, s.change, s.copies⟩
    have hwaiting : ∀ t ∈ (if text then some ticket else none), t = ticket := by
      cases text <;> simp
    exact {
      recorded_le := h.recorded_le
      waiting_order := fun t ht ↦ by rw [hwaiting t ht]
      waiting_fresh := fun t ht ↦ by
        rw [hwaiting t ht]
        exact .new h.recorded_le _ _
      job_le := fun t ht ↦ (h.job_le t ht).trans (Nat.le_succ _)
      job_lt := fun t ht t' ht' ↦ by
        rw [hwaiting t' ht']
        exact Nat.lt_succ_of_le (h.job_le t ht)
      job_fresh := fun t ht hn ↦ absurd hn (hold t ht)
      writing_le := h.writing_le
      writing_copies := h.writing_copies
      writing_newest := fun t b hw hn ↦ absurd hn (hold t (by
        simp only at hw
        simp [State.job, hw]))
      writing_waiting := fun t b hw t' ht' ↦ by
        rw [hwaiting t' ht']
        exact h.writing_le t b hw
      texts_le := fun o ho ↦ (h.texts_le o ho).trans (Nat.le_succ _)
      texts_waiting := fun o ho t ht ↦ by
        rw [hwaiting t ht]
        exact Nat.lt_succ_of_le (h.texts_le o ho)
      texts_job := h.texts_job
      sorted := h.sorted }
  | @take t hw hidle =>
    have hsome : (s.unchangedSince t).isSome := by
      simp [State.unchangedSince, h.waiting_order t hw]
    have hrec : s.recorded = s.received := by simp [State.recorded, hidle]
    rw [ite_eq_left hsome]
    exact {
      recorded_le := fun r hr ↦ h.recorded_le r (hrec.trans hr)
      waiting_order := by simp
      waiting_fresh := by simp
      job_le := by simpa [State.job] using (h.waiting_order t hw).le
      job_lt := by simp
      job_fresh := by simpa [State.job] using fun _ ↦ hrec ▸ h.waiting_fresh t hw
      writing_le := by simp
      writing_copies := by simp
      writing_newest := by simp
      writing_waiting := by simp
      texts_le := h.texts_le
      texts_waiting := by simp
      texts_job := by simpa [State.job] using fun o ho ↦ h.texts_waiting o ho t hw
      sorted := h.sorted }
  | fail hf => exact h.idle (by simp [State.recorded, hf])
  | @check t hf =>
    have hjob : t ∈ s.job := by simp [State.job, hf]
    have hrec : s.recorded = s.received := by simp [State.recorded, hf]
    by_cases hn : t.order = s.newest
    · have hfresh := h.job_fresh t hjob hn
      have hnone : s.waiting = none := Option.eq_none_iff_forall_ne_some.2 fun t' ht' ↦ by
        have := h.job_lt t hjob t' ht'
        have := h.waiting_order t' ht'
        omega
      simp only [State.unchangedSince, ite_eq_left hn]
      exact {
        recorded_le := fun r hr ↦ h.recorded_le r (hrec.trans hr)
        waiting_order := h.waiting_order
        waiting_fresh := by simp [hnone]
        job_le := by simpa [State.job] using h.job_le t hjob
        job_lt := by simp [hnone]
        job_fresh := by simpa [State.job] using fun _ ↦ hfresh
        writing_le := by
          rintro _ _ ⟨⟩
          exact hfresh.resolve_le
        writing_copies := by
          rintro _ _ ⟨⟩ hb
          exact hfresh.copies_le.eq_of_not_lt fun hlt ↦ (hfresh.copied hlt).ne' hb
        writing_newest := by
          rintro _ _ ⟨⟩ _
          rfl
        writing_waiting := by simp [hnone]
        texts_le := h.texts_le
        texts_waiting := h.texts_waiting
        texts_job := by simpa [State.job] using fun o ho ↦ h.texts_job o ho t hjob
        sorted := h.sorted }
    · simp only [State.unchangedSince, ite_eq_right hn]
      exact h.idle hrec
  | @busy t before hw =>
    have hjob : ∀ t', State.job { s with worker := .fetching t } = some t' → s.job = some t' := by
      simp [State.job, hw]
    have hrec : s.recorded = s.received := by simp [State.recorded, hw]
    exact {
      recorded_le := fun r hr ↦ h.recorded_le r (hrec.trans hr)
      waiting_order := h.waiting_order
      waiting_fresh := fun t ht ↦ hrec ▸ h.waiting_fresh t ht
      job_le := fun t' ht' ↦ h.job_le t' (hjob t' ht')
      job_lt := fun t' ht' ↦ h.job_lt t' (hjob t' ht')
      job_fresh := fun t' ht' ↦ h.job_fresh t' (hjob t' ht')
      writing_le := by simp
      writing_copies := by simp
      writing_newest := by simp
      writing_waiting := by simp
      texts_le := h.texts_le
      texts_waiting := h.texts_waiting
      texts_job := fun o ho t' ht' ↦ h.texts_job o ho t' (hjob t' ht')
      sorted := h.sorted }
  | @write t before d hw hsame =>
    have hjob : t ∈ s.job := by simp [State.job, hw]
    subst hsame
    exact {
      recorded_le := by simp [State.recorded]
      waiting_order := h.waiting_order
      waiting_fresh := fun t' ht' ↦
        (h.waiting_fresh t' ht').write (h.writing_waiting t _ hw t' ht') d
      job_le := by simp [State.job]
      job_lt := by simp [State.job]
      job_fresh := by simp [State.job]
      writing_le := by simp
      writing_copies := by simp
      writing_newest := by simp
      writing_waiting := by simp
      texts_le := List.forall_mem_cons.2 ⟨h.job_le t hjob, h.texts_le⟩
      texts_waiting := List.forall_mem_cons.2 ⟨h.job_lt t hjob, h.texts_waiting⟩
      texts_job := by simp [State.job]
      sorted := List.pairwise_cons.2 ⟨fun o ho ↦ h.texts_job o ho t hjob, h.sorted⟩ }
  | refuse hw _ => exact h.idle (by simp [State.recorded, hw])
  | @record before after hw =>
    have hrec : s.recorded = some (before, after) := by simp [State.recorded, hw]
    exact {
      recorded_le := fun r hr ↦ h.recorded_le r (hrec.trans hr)
      waiting_order := h.waiting_order
      waiting_fresh := fun t ht ↦ hrec ▸ h.waiting_fresh t ht
      job_le := by simp [State.job]
      job_lt := by simp [State.job]
      job_fresh := by simp [State.job]
      writing_le := by simp
      writing_copies := by simp
      writing_newest := by simp
      writing_waiting := by simp
      texts_le := h.texts_le
      texts_waiting := h.texts_waiting
      texts_job := by simp [State.job]
      sorted := h.sorted }

private theorem Reachable.ok {s : State} (h : Reachable s) : Ok s := by
  induction h with
  | start change => constructor <;> simp [State.job, State.recorded]
  | step _ hstep ih => exact ih.step hstep

/-! ### Results -/

/-- A text that is about to be written over the contents: the user copied nothing since its announce
came. -/
theorem write_keeps_copies {s : State} (h : Reachable s) {t : Ticket} {before : ℕ}
    (hw : s.worker = .writing t before) (hsame : s.change = before) : t.copies = s.copies :=
  h.ok.writing_copies t before hw hsame

/-- The clipboard refuses the newest text only when the user copied something since its announce
came. -/
theorem newest_is_not_refused {s : State} (h : Reachable s) {t : Ticket} {before : ℕ}
    (hw : s.worker = .writing t before) (hnewest : t.order = s.newest)
    (hcopies : t.copies = s.copies) : s.change = before :=
  ((h.ok.job_fresh t (by simp [State.job, hw]) hnewest).same hcopies).symm.trans
    (h.ok.writing_newest t before hw hnewest)

/-- An older text never lands after a newer one, whichever peers they come from. -/
theorem written_in_order {s : State} (h : Reachable s) : s.texts.Pairwise (· > ·) :=
  h.ok.sorted

/-- A user copy or a close-time counter advance after the locked sample refuses a waiting text,
even before the worker records the receipt. -/
theorem change_after_write_refuses_waiting {s : State} (h : Reachable s)
    {before after : ℕ} (hw : s.worker = .written before after)
    {t : Ticket} (ht : s.waiting = some t) {d : ℕ} (hd : 0 < d) :
    resolve (some (before, after)) t < s.change + d := by
  have hfresh := h.ok.waiting_fresh t ht
  have hrecorded : s.recorded = some (before, after) := by simp [State.recorded, hw]
  have hle : resolve (some (before, after)) t ≤ s.change := by
    simpa only [hrecorded] using hfresh.resolve_le
  omega

end OpenLogi.ClipboardSync
