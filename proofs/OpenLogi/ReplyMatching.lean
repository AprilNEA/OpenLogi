module

public import Mathlib.Data.List.Count
public import Mathlib.Data.List.MinMax
public import Mathlib.Logic.Function.Basic
public import Mathlib.Order.Basic

/-!
# HID++ reply matching

Nothing in a HID++ reply says which request it answers beyond the header, the key, that both share.
`PendingQueue` in `crates/openlogi-hidpp/src/channel/pending.rs` therefore lets one request for each
key wait at a time, and keeps a key reserved while a reply to an abandoned request can still come.

The model's `Key` corresponds to `CorrelationKey { device, feature, function }` in
`channel/message.rs`; `keyOf` corresponds to `HidppMessage::header`. The fields preserve the three
raw header bytes, including the software ID in the function byte. Naming these fields changes
neither key equality nor the queue transitions modeled here.

Results, for any number of requests, timeouts, and replies in any order:

* `reply_is_own`: a request that adopts no older reply gets the reply that it provoked itself;
* `reply_is_to_same_request`: a request that does (`AbandonedReply::AdoptIdentical`) gets the reply
  to a request with the same bytes;
* `waiting_is_answered`: a reply whose requester still waits goes to that requester.

What the model assumes about the Rust code and the device:

* The device answers a request at most once.
* No reply comes `STALE_REPLY_GRACE` or more after its requester stopped waiting. A later reply
  can answer another request, as the comment on `STALE_REPLY_GRACE` says.
* A response predicate accepts only replies with the key of its request. A predicate that rejects
  such a reply is the step `ignore`.
* The queue holds a key once, as `PendingQueue::hold` asserts. The model is a function from keys
  for that reason, where the Rust code has a list.
-/

@[expose] public section

namespace OpenLogi.ReplyMatching

/-- A request that went to the device and has no reply yet. -/
structure Sent (Request : Type*) where
  /-- The ID of the request, `pending_id`. -/
  id : ℕ
  /-- The bytes. -/
  request : Request
  /-- When the requester stopped waiting: it gave up, or got another reply. -/
  settled : Option ℕ

/-- `KeyState`, for a key that the queue holds. -/
inductive KeyState
  /-- `InFlight`: the ID of the request, its `extra_replies`, and whether it asked to adopt. -/
  | inFlight (id extra : ℕ) (adopts : Bool)
  /-- `Stale`: the number of replies still owed, `outstanding`, and `expires`. -/
  | stale (owed expires : ℕ)

/-- `HeldKey`. -/
structure Held (Request : Type*) where
  /-- The bytes of the request that took the key. -/
  request : Request
  /-- What the queue knows about the key. -/
  state : KeyState

variable {Key Request : Type*} [DecidableEq Key]

/-- The queue, the device, and the time. -/
structure State (Key Request : Type*) where
  /-- The time. -/
  now : ℕ
  /-- The next request ID. -/
  next : ℕ
  /-- `PendingQueue::keys`. -/
  held : Key → Option (Held Request)
  /-- What the device can still answer. -/
  sent : List (Sent Request)

variable (keyOf : Request → Key) (grace : ℕ)

/-- `KeyState::expired`. -/
def KeyState.expired (now : ℕ) : KeyState → Bool
  | inFlight .. => false
  | stale _ expires => expires ≤ now

/-- What `try_register` does first: it drops the expired keys. -/
def State.prune (s : State Key Request) : Key → Option (Held Request) :=
  fun k ↦ (s.held k).filter fun h ↦ !h.state.expired s.now

/-- `try_register`: how the key of a request changes, or `none` when the request has to wait. -/
def register [DecidableEq Request] (id : ℕ) (request : Request) (adopts : Bool) :
    Option (Held Request) → Option (Held Request)
  | none => some ⟨request, .inFlight id 0 adopts⟩
  | some ⟨_, .inFlight ..⟩ => none
  | some ⟨old, .stale owed _⟩ =>
    if adopts ∧ old = request then some ⟨request, .inFlight id owed adopts⟩ else none

/-- Who gets a reply: `Resolution`. -/
inductive Resolution
  | answered (id : ℕ)
  | discarded
  | unmatched
  deriving DecidableEq

/-- `Stale::owing`: the key of `request` when `owed` replies remain. -/
def owing (now : ℕ) (request : Request) (owed : ℕ) : Option (Held Request) :=
  if owed = 0 then none else some ⟨request, .stale owed (now + grace)⟩

/-- `resolve`: what becomes of the key of a reply, and who gets the reply. -/
def resolve (now : ℕ) : Option (Held Request) → Option (Held Request) × Resolution
  | none => (none, .unmatched)
  | some ⟨request, .inFlight id extra _⟩ => (owing grace now request extra, .answered id)
  | some ⟨request, .stale owed expires⟩ =>
    (if owed - 1 = 0 then none else some ⟨request, .stale (owed - 1) expires⟩, .discarded)

/-- The requester of `id` stops waiting. -/
def settle (now id : ℕ) (sent : List (Sent Request)) : List (Sent Request) :=
  sent.map fun s ↦ if s.id = id ∧ s.settled = none then { s with settled := some now } else s

/-- Whether the reply can still come. -/
def Sent.Live (now : ℕ) (s : Sent Request) : Prop := ∀ t ∈ s.settled, now < t + grace

instance (now : ℕ) (s : Sent Request) : Decidable (s.Live grace now) := by
  unfold Sent.Live
  infer_instance

/-- What the device can still answer after it answered `id`. -/
def answered (id : ℕ) (sent : List (Sent Request)) : List (Sent Request) :=
  sent.filter fun s ↦ s.id ≠ id

/-- What can happen. -/
inductive Step [DecidableEq Request] : State Key Request → State Key Request → Prop
  /-- Time passes. -/
  | wait (s : State Key Request) (d : ℕ) : Step s { s with now := s.now + d }
  /-- A request takes its key and goes to the device. -/
  | register (s : State Key Request) (request : Request) (adopts : Bool) {h : Held Request}
      (hreg : register s.next request adopts (s.prune (keyOf request)) = some h) :
      Step s { s with
        next := s.next + 1
        held := Function.update s.prune (keyOf request) (some h)
        sent := ⟨s.next, request, none⟩ :: s.sent }
  /-- `abandon`: the requester gives up, or its write failed. -/
  | abandon (s : State Key Request) (k : Key) {request : Request} {id extra : ℕ} {adopts : Bool}
      (hk : s.held k = some ⟨request, .inFlight id extra adopts⟩) :
      Step s { s with
        held := Function.update s.held k (owing grace s.now request (1 + extra))
        sent := settle s.now id s.sent }
  /-- `resolve`: a reply comes. When it answers a request, that request waits no more. -/
  | reply (s : State Key Request) {a : Sent Request} (ha : a ∈ s.sent)
      (hlive : a.Live grace s.now) :
      Step s { s with
        held := Function.update s.held (keyOf a.request)
          (resolve grace s.now (s.held (keyOf a.request))).1
        sent := match (resolve grace s.now (s.held (keyOf a.request))).2 with
          | .answered id => settle s.now id (answered a.id s.sent)
          | _ => answered a.id s.sent }
  /-- A reply comes that the predicate of its key rejects. -/
  | ignore (s : State Key Request) (a : Sent Request) :
      Step s { s with sent := answered a.id s.sent }

/-- The states that a channel can get into. -/
inductive Reachable [DecidableEq Request] : State Key Request → Prop
  | start : Reachable ⟨0, 0, fun _ ↦ none, []⟩
  | step {s t : State Key Request} : Reachable s → Step keyOf grace s t → Reachable t

/-! ### What holds of every key -/

/-- What the queue knows about a key is right: every reply with that key that can still come is
accounted for. -/
private def KeyOk (now : ℕ) (k : Key) (sent : List (Sent Request)) : Option (Held Request) → Prop
  | none => ∀ a ∈ sent, keyOf a.request = k → ¬ a.Live grace now
  | some ⟨request, .inFlight id extra adopts⟩ =>
    (∀ a ∈ sent, keyOf a.request = k → a.Live grace now →
      a.request = request ∧ (a.settled = none → a.id = id) ∧ (extra = 0 → a.id = id)) ∧
    sent.countP (fun a ↦ keyOf a.request = k ∧ a.Live grace now) ≤ extra + 1 ∧
    (adopts = false → extra = 0)
  | some ⟨request, .stale owed expires⟩ =>
    (∀ a ∈ sent, keyOf a.request = k → a.Live grace now →
      a.request = request ∧ ∃ t, a.settled = some t ∧ t + grace ≤ expires) ∧
    sent.countP (fun a ↦ keyOf a.request = k ∧ a.Live grace now) ≤ owed

variable {keyOf grace}

private theorem Live.mono {now now' : ℕ} (h : now ≤ now') {a : Sent Request}
    (ha : a.Live grace now') : a.Live grace now :=
  fun t ht ↦ h.trans_lt (ha t ht)

/-- Fewer replies that can still come leave the queue right. -/
private theorem KeyOk.mono {now now' : ℕ} {k : Key} {sent sent' : List (Sent Request)}
    {h : Option (Held Request)} (hok : KeyOk keyOf grace now k sent h) (hnow : now ≤ now')
    (hsub : sent'.Sublist sent) : KeyOk keyOf grace now' k sent' h := by
  have hcount : sent'.countP (fun a ↦ keyOf a.request = k ∧ a.Live grace now') ≤
      sent.countP (fun a ↦ keyOf a.request = k ∧ a.Live grace now) := by
    refine (hsub.countP_le).trans (List.countP_mono_left fun a _ ha ↦ ?_)
    simp only [decide_eq_true_eq] at ha ⊢
    exact ⟨ha.1, Live.mono hnow ha.2⟩
  rcases h with _ | ⟨request, ⟨id, extra, adopts⟩ | ⟨owed, expires⟩⟩
  · exact fun a ha hk hl ↦ hok a (hsub.subset ha) hk (Live.mono hnow hl)
  · exact ⟨fun a ha hk hl ↦ hok.1 a (hsub.subset ha) hk (Live.mono hnow hl),
      hcount.trans hok.2.1, hok.2.2⟩
  · exact ⟨fun a ha hk hl ↦ hok.1 a (hsub.subset ha) hk (Live.mono hnow hl), hcount.trans hok.2⟩

/-- An expired key is as good as free. -/
private theorem KeyOk.prune {s : State Key Request} {k : Key}
    (hok : KeyOk keyOf grace s.now k s.sent (s.held k)) :
    KeyOk keyOf grace s.now k s.sent (s.prune k) := by
  simp only [State.prune]
  rcases hs : s.held k with _ | ⟨request, ⟨id, extra, adopts⟩ | ⟨owed, expires⟩⟩ <;> rw [hs] at hok
  · exact hok
  · exact hok
  · by_cases he : expires ≤ s.now
    · simp only [Option.filter, KeyState.expired, he, decide_true, Bool.not_true]
      intro a ha hk hl
      obtain ⟨-, t, ht, hle⟩ := hok.1 a ha hk hl
      exact absurd (hl t (Option.mem_def.2 ht)) (by omega)
    · simpa [Option.filter, KeyState.expired, he] using hok

private theorem mem_settle {now id : ℕ} {sent : List (Sent Request)} {a : Sent Request}
    (h : a ∈ settle now id sent) :
    (a ∈ sent ∧ ¬ (a.id = id ∧ a.settled = none)) ∨
      ∃ b ∈ sent, b.id = id ∧ b.settled = none ∧ a = { b with settled := some now } := by
  obtain ⟨b, hb, rfl⟩ := List.mem_map.1 h
  split_ifs with hc
  · exact Or.inr ⟨b, hb, hc.1, hc.2, rfl⟩
  · exact Or.inl ⟨hb, hc⟩

private theorem countP_settle_le {now id : ℕ} {k : Key} (sent : List (Sent Request)) :
    (settle now id sent).countP (fun a ↦ keyOf a.request = k ∧ a.Live grace now) ≤
      sent.countP (fun a ↦ keyOf a.request = k ∧ a.Live grace now) := by
  rw [settle, List.countP_map]
  refine List.countP_mono_left fun a _ ha ↦ ?_
  simp only [Function.comp, decide_eq_true_eq] at ha ⊢
  split_ifs at ha with hc
  · exact ⟨ha.1, fun t ht ↦ by simp [hc.2] at ht⟩
  · exact ha

/-- Settling a request leaves the other keys right. -/
private theorem KeyOk.settle {now id : ℕ} {k : Key} {sent : List (Sent Request)}
    {h : Option (Held Request)} (hok : KeyOk keyOf grace now k sent h)
    (hid : ∀ request i extra adopts, h = some ⟨request, .inFlight i extra adopts⟩ →
      ∀ a ∈ sent, keyOf a.request = k → a.settled = none → a.id ≠ id)
    (hstale : ∀ request owed expires, h = some ⟨request, .stale owed expires⟩ →
      ∀ a ∈ sent, keyOf a.request = k → a.settled = none → a.id ≠ id) :
    KeyOk keyOf grace now k (settle now id sent) h := by
  have hcount := countP_settle_le (keyOf := keyOf) (grace := grace) (now := now) (id := id) (k := k)
    sent
  have hlive {b : Sent Request} (hb : b.settled = none) : b.Live grace now := by
    intro t ht
    simp [hb] at ht
  rcases h with _ | ⟨request, ⟨i, extra, adopts⟩ | ⟨owed, expires⟩⟩
  · intro a ha hk hl
    rcases mem_settle ha with ⟨ha, -⟩ | ⟨b, hb, -, hs, rfl⟩
    · exact hok a ha hk hl
    · exact hok b hb hk (hlive hs)
  · refine ⟨fun a ha hk hl ↦ ?_, hcount.trans hok.2.1, hok.2.2⟩
    rcases mem_settle ha with ⟨ha, -⟩ | ⟨b, hb, hbi, hs, rfl⟩
    · exact hok.1 a ha hk hl
    · exact absurd hbi (hid _ _ _ _ rfl b hb hk hs)
  · refine ⟨fun a ha hk hl ↦ ?_, hcount.trans hok.2⟩
    rcases mem_settle ha with ⟨ha, -⟩ | ⟨b, hb, hbi, hs, rfl⟩
    · exact hok.1 a ha hk hl
    · exact absurd hbi (hstale _ _ _ rfl b hb hk hs)

/-- What holds in every reachable state. -/
private structure Ok (keyOf : Request → Key) (grace : ℕ) (s : State Key Request) : Prop where
  keys : ∀ k, KeyOk keyOf grace s.now k s.sent (s.held k)
  sent_lt : ∀ a ∈ s.sent, a.id < s.next
  held_lt : ∀ k request id extra adopts,
    s.held k = some ⟨request, .inFlight id extra adopts⟩ → id < s.next
  held_key : ∀ k h, s.held k = some h → keyOf h.request = k
  id_key : ∀ {k k' request request' id extra extra' adopts adopts'},
    s.held k = some ⟨request, .inFlight id extra adopts⟩ →
    s.held k' = some ⟨request', .inFlight id extra' adopts'⟩ → k = k'
  past : ∀ a ∈ s.sent, ∀ t ∈ a.settled, t ≤ s.now

private theorem Ok.waiting {s : State Key Request} (h : Ok keyOf grace s) {a : Sent Request}
    (ha : a ∈ s.sent) (hs : a.settled = none) :
    ∃ extra adopts, s.held (keyOf a.request) = some ⟨a.request, .inFlight a.id extra adopts⟩ := by
  have hlive : a.Live grace s.now := fun t ht ↦ by simp [hs] at ht
  have hk := h.keys (keyOf a.request)
  rcases hh : s.held (keyOf a.request) with _ | ⟨request, ⟨id, extra, adopts⟩ | ⟨owed, expires⟩⟩ <;>
    rw [hh] at hk
  · exact absurd hlive (hk a ha rfl)
  · obtain ⟨h₁, h₂, -⟩ := hk.1 a ha rfl hlive
    exact ⟨extra, adopts, by rw [h₁, h₂ hs]⟩
  · obtain ⟨-, t, ht, -⟩ := hk.1 a ha rfl hlive
    simp [hs] at ht

/-- A key that stays held after a reply is stale, and still belongs to the same request. -/
private theorem resolve_eq_some {now : ℕ} {h : Option (Held Request)} {h' : Held Request}
    (hr : (resolve grace now h).1 = some h') :
    (∃ owed expires, h'.state = .stale owed expires) ∧
      ∃ h₀, h = some h₀ ∧ h₀.request = h'.request := by
  rcases h with _ | ⟨q, ⟨j, x, y⟩ | ⟨x, y⟩⟩ <;> simp only [resolve, owing] at hr
  · simp at hr
  all_goals
    split_ifs at hr
    obtain rfl := Option.some.inj hr
    exact ⟨⟨_, _, rfl⟩, _, rfl, rfl⟩

private theorem mem_answered {id : ℕ} {sent : List (Sent Request)} {a : Sent Request} :
    a ∈ answered id sent ↔ a ∈ sent ∧ a.id ≠ id := by
  simp [answered]

/-- A reply that comes is one less that can still come. -/
private theorem countP_answered {now : ℕ} {sent : List (Sent Request)} {a : Sent Request}
    (ha : a ∈ sent) (hl : a.Live grace now) :
    (answered a.id sent).countP (fun b ↦ keyOf b.request = keyOf a.request ∧ b.Live grace now) + 1 ≤
      sent.countP (fun b ↦ keyOf b.request = keyOf a.request ∧ b.Live grace now) := by
  rw [List.countP_eq_countP_filter_add sent _ fun b ↦ decide (b.id ≠ a.id)]
  refine Nat.add_le_add_left (List.countP_pos_iff.2 ⟨a, ?_, by simp [hl]⟩) _
  simp [ha]

/-- What a reply that comes leaves of its key. -/
private theorem KeyOk.resolve {now : ℕ} {sent : List (Sent Request)} {a : Sent Request}
    {h : Option (Held Request)} (ha : a ∈ sent) (hl : a.Live grace now)
    (hpast : ∀ b ∈ sent, ∀ t ∈ b.settled, t ≤ now)
    (hok : KeyOk keyOf grace now (keyOf a.request) sent h) :
    KeyOk keyOf grace now (keyOf a.request)
      (match (resolve grace now h).2 with
        | .answered id => ReplyMatching.settle now id (answered a.id sent)
        | _ => answered a.id sent) (resolve grace now h).1 := by
  have hcount := countP_answered (keyOf := keyOf) ha hl
  have hnone {l : List (Sent Request)}
      (h₀ : l.countP (fun b ↦ keyOf b.request = keyOf a.request ∧ b.Live grace now) = 0) :
      ∀ b ∈ l, keyOf b.request = keyOf a.request → ¬ b.Live grace now := fun b hb hk hlb ↦ by
    simpa [hk, hlb] using List.countP_eq_zero.1 h₀ b hb
  rcases h with _ | ⟨request, ⟨id, extra, adopts⟩ | ⟨owed, expires⟩⟩
  · exact absurd hl (hok a ha rfl)
  · obtain ⟨h₁, h₂, -⟩ := hok
    have hle := (countP_settle_le (keyOf := keyOf) (grace := grace) (now := now) (id := id)
      (k := keyOf a.request) (answered a.id sent)).trans (Nat.le_of_add_le_add_right
        (hcount.trans h₂))
    simp only [ReplyMatching.resolve, owing]
    split_ifs with h₀
    · exact hnone (by omega)
    · refine ⟨fun b hb hk hlb ↦ ?_, hle⟩
      rcases mem_settle hb with ⟨hb, hne⟩ | ⟨c, hc, -, hs, rfl⟩
      · have hb' := (mem_answered.1 hb).1
        obtain ⟨h₃, h₄, -⟩ := h₁ b hb' hk hlb
        obtain ⟨t, ht⟩ := Option.ne_none_iff_exists'.1 fun hs ↦ hne ⟨h₄ hs, hs⟩
        exact ⟨h₃, t, ht, Nat.add_le_add_right (hpast b hb' t ht) _⟩
      · have hlc : c.Live grace now := fun t ht ↦ by simp [hs] at ht
        exact ⟨(h₁ c (mem_answered.1 hc).1 hk hlc).1, now, rfl, le_rfl⟩
  · obtain ⟨h₁, h₂⟩ := hok
    simp only [ReplyMatching.resolve]
    split_ifs with h₀
    · exact hnone (by omega)
    · exact ⟨fun b hb hk hlb ↦ h₁ b (mem_answered.1 hb).1 hk hlb, by omega⟩

/-- A request that still waits for its reply holds its key, so settling another one leaves this
key right. -/
private theorem Ok.settle_other {s : State Key Request} (h : Ok keyOf grace s) {k k' : Key}
    {request : Request} {id extra : ℕ} {adopts : Bool}
    (hk : s.held k = some ⟨request, .inFlight id extra adopts⟩) (hne : k' ≠ k)
    {sent : List (Sent Request)} (hsub : sent.Sublist s.sent) :
    KeyOk keyOf grace s.now k' (settle s.now id sent) (s.held k') := by
  have hid : ∀ a ∈ sent, keyOf a.request = k' → a.settled = none → a.id ≠ id := by
    rintro a ha hka hs rfl
    obtain ⟨e, o, hh⟩ := h.waiting (hsub.subset ha) hs
    exact hne (h.id_key (hka ▸ hh) hk)
  exact ((h.keys k').mono le_rfl hsub).settle (fun _ _ _ _ _ ↦ hid) fun _ _ _ _ ↦ hid

omit [DecidableEq Key] in
private theorem prune_eq_some {s : State Key Request} {k : Key} {h : Held Request}
    (hk : s.prune k = some h) : s.held k = some h :=
  (Option.filter_eq_some_iff.1 hk).1

private theorem KeyOk.cons {now : ℕ} {k : Key} {sent : List (Sent Request)} {a : Sent Request}
    {h : Option (Held Request)} (hok : KeyOk keyOf grace now k sent h) (hne : keyOf a.request ≠ k) :
    KeyOk keyOf grace now k (a :: sent) h := by
  have hcount : (a :: sent).countP (fun a ↦ keyOf a.request = k ∧ a.Live grace now) =
      sent.countP (fun a ↦ keyOf a.request = k ∧ a.Live grace now) := by
    rw [List.countP_cons_of_neg]
    simp [hne]
  rcases h with _ | ⟨request, ⟨id, extra, adopts⟩ | ⟨owed, expires⟩⟩
  · exact List.forall_mem_cons.2 ⟨fun hk ↦ absurd hk hne, hok⟩
  · exact ⟨List.forall_mem_cons.2 ⟨fun hk ↦ absurd hk hne, hok.1⟩, hcount ▸ hok.2.1, hok.2.2⟩
  · exact ⟨List.forall_mem_cons.2 ⟨fun hk ↦ absurd hk hne, hok.1⟩, hcount ▸ hok.2⟩

/-- A request that takes its key accounts for every reply with that key. -/
private theorem KeyOk.register [DecidableEq Request] {now id : ℕ} {request : Request}
    {adopts : Bool} {sent : List (Sent Request)} {h : Option (Held Request)} {h' : Held Request}
    (hok : KeyOk keyOf grace now (keyOf request) sent h)
    (hreg : ReplyMatching.register id request adopts h = some h') :
    (∃ extra, h' = ⟨request, .inFlight id extra adopts⟩) ∧
      KeyOk keyOf grace now (keyOf request) (⟨id, request, none⟩ :: sent) (some h') := by
  have hcount := List.countP_cons (l := sent) (a := (⟨id, request, none⟩ : Sent Request))
    (p := fun a ↦ decide (keyOf a.request = keyOf request ∧ a.Live grace now))
  have hzero {n : ℕ} (hn : sent.countP
      (fun a ↦ keyOf a.request = keyOf request ∧ a.Live grace now) ≤ n) :
      n = 0 → ∀ a ∈ sent, keyOf a.request = keyOf request → ¬ a.Live grace now :=
    fun h₀ a ha hk hl ↦ List.countP_eq_zero.1 (Nat.le_zero.1 (h₀ ▸ hn)) a ha
      (decide_eq_true ⟨hk, hl⟩)
  rcases h with _ | ⟨old, ⟨i, extra, o⟩ | ⟨owed, expires⟩⟩ <;>
    simp only [ReplyMatching.register] at hreg
  · obtain rfl := Option.some.inj hreg
    have h₀ : sent.countP (fun a ↦ keyOf a.request = keyOf request ∧ a.Live grace now) = 0 :=
      List.countP_eq_zero.2 fun a ha ↦ by simpa using hok a ha
    refine ⟨⟨0, rfl⟩, List.forall_mem_cons.2 ⟨by simp, fun a ha hk hl ↦ absurd hl (hok a ha hk)⟩,
      ?_, fun _ ↦ rfl⟩
    rw [hcount, h₀]
    split_ifs <;> omega
  · simp at hreg
  · split_ifs at hreg with hc
    obtain rfl := Option.some.inj hreg
    obtain ⟨hc, rfl⟩ := hc
    refine ⟨⟨owed, rfl⟩, List.forall_mem_cons.2 ⟨by simp, fun a ha hk hl ↦ ?_⟩, ?_, by simp [hc]⟩
    · obtain ⟨h₁, t, ht, -⟩ := hok.1 a ha hk hl
      exact ⟨h₁, by simp [ht], fun h₀ ↦ absurd hl (hzero hok.2 h₀ a ha hk)⟩
    · rw [hcount]
      have := hok.2
      split_ifs <;> omega

private theorem Reachable.ok [DecidableEq Request] {s : State Key Request}
    (h : Reachable keyOf grace s) : Ok keyOf grace s := by
  induction h with
  | start => constructor <;> simp [KeyOk]
  | @step s t _ hstep h =>
    cases hstep with
    | wait d =>
      exact ⟨fun k ↦ (h.keys k).mono (Nat.le_add_right _ _) (.refl _), h.sent_lt, h.held_lt,
        h.held_key, h.id_key, fun a ha t ht ↦ (h.past a ha t ht).trans (Nat.le_add_right _ _)⟩
    | @register request adopts h' hreg =>
      obtain ⟨⟨extra, rfl⟩, hnew⟩ := (h.keys (keyOf request)).prune.register hreg
      have hheld {k i e o r} (hk : Function.update s.prune (keyOf request)
          (some ⟨request, .inFlight s.next extra adopts⟩) k = some ⟨r, .inFlight i e o⟩) :
          k = keyOf request ∧ i = s.next ∨ i < s.next ∧ s.held k = some ⟨r, .inFlight i e o⟩ := by
        by_cases hkk : k = keyOf request
        · subst hkk
          simp only [Function.update_self, Option.some.injEq, Held.mk.injEq,
            KeyState.inFlight.injEq] at hk
          exact Or.inl ⟨rfl, hk.2.1.symm⟩
        · rw [Function.update_of_ne hkk] at hk
          exact Or.inr ⟨h.held_lt _ _ _ _ _ (prune_eq_some hk), prune_eq_some hk⟩
      refine ⟨fun k ↦ ?_, List.forall_mem_cons.2 ⟨Nat.lt_succ_self _, fun a ha ↦
        (h.sent_lt a ha).trans (Nat.lt_succ_self _)⟩, fun k r i e o hk ↦ ?_, fun k r hk ↦ ?_,
        fun hk hk' ↦ ?_, List.forall_mem_cons.2 ⟨by simp, h.past⟩⟩
      · by_cases hk : k = keyOf request
        · subst hk
          simpa using hnew
        · simp only [Function.update_of_ne hk]
          exact (h.keys k).prune.cons (Ne.symm hk)
      · rcases hheld hk with ⟨-, rfl⟩ | ⟨hlt, -⟩ <;> simp only <;> omega
      · by_cases hkk : k = keyOf request
        · subst hkk
          simp only [Function.update_self, Option.some.injEq] at hk
          rw [← hk]
        · simp only [Function.update_of_ne hkk] at hk
          exact h.held_key k r (prune_eq_some hk)
      · rcases hheld hk with ⟨rfl, hi⟩ | ⟨hlt, h₁⟩ <;> rcases hheld hk' with ⟨rfl, hi'⟩ | ⟨hlt', h₂⟩
        · rfl
        · omega
        · omega
        · exact h.id_key h₁ h₂
    | @abandon k request id extra adopts hk =>
      have howing : owing grace s.now request (1 + extra) =
          some ⟨request, .stale (1 + extra) (s.now + grace)⟩ := ite_eq_right (by omega)
      have hheld {k' r i e o} (hk' : Function.update s.held k
          (owing grace s.now request (1 + extra)) k' = some ⟨r, .inFlight i e o⟩) :
          s.held k' = some ⟨r, .inFlight i e o⟩ := by
        by_cases hkk : k' = k
        · subst hkk
          simp [howing] at hk'
        · rwa [Function.update_of_ne hkk] at hk'
      refine ⟨fun k' ↦ ?_, fun a ha ↦ ?_, fun k' r i e o hk' ↦ h.held_lt _ _ _ _ _ (hheld hk'),
        fun k' r hk' ↦ ?_, fun h₁ h₂ ↦ h.id_key (hheld h₁) (hheld h₂), fun a ha t ht ↦ ?_⟩
      · by_cases hkk : k' = k
        · subst hkk
          have hok := h.keys k'
          rw [hk] at hok
          simp only [Function.update_self, howing]
          refine ⟨fun a ha hka hl ↦ ?_, (countP_settle_le s.sent).trans (hok.2.1.trans (by omega))⟩
          rcases mem_settle ha with ⟨ha, hne⟩ | ⟨b, hb, -, hs, rfl⟩
          · obtain ⟨h₁, h₂, -⟩ := hok.1 a ha hka hl
            obtain ⟨t, ht⟩ := Option.ne_none_iff_exists'.1 fun hs ↦ hne ⟨h₂ hs, hs⟩
            exact ⟨h₁, t, ht, Nat.add_le_add_right (h.past a ha t ht) _⟩
          · exact ⟨(hok.1 b hb hka fun t ht ↦ by simp [hs] at ht).1, s.now, rfl, le_rfl⟩
        · simp only [Function.update_of_ne hkk]
          exact h.settle_other hk hkk (.refl _)
      · rcases mem_settle ha with ⟨ha, -⟩ | ⟨b, hb, -, -, rfl⟩
        exacts [h.sent_lt a ha, h.sent_lt b hb]
      · by_cases hkk : k' = k
        · subst hkk
          simp only [Function.update_self, howing, Option.some.injEq] at hk'
          rw [← hk']
          exact h.held_key _ ⟨request, .inFlight id extra adopts⟩ hk
        · simp only [Function.update_of_ne hkk] at hk'
          exact h.held_key _ _ hk'
      · rcases mem_settle ha with ⟨ha, -⟩ | ⟨b, hb, -, -, rfl⟩
        · exact h.past a ha t ht
        · exact (Option.some.inj ht).ge
    | @reply a ha hlive =>
      have hsub : (answered a.id s.sent).Sublist s.sent := List.filter_sublist
      have hheld {k r i e o} (hk : Function.update s.held (keyOf a.request)
          (resolve grace s.now (s.held (keyOf a.request))).1 k = some ⟨r, .inFlight i e o⟩) :
          s.held k = some ⟨r, .inFlight i e o⟩ := by
        by_cases hkk : k = keyOf a.request
        · subst hkk
          rw [Function.update_self] at hk
          obtain ⟨⟨_, _, h₀⟩, -⟩ := resolve_eq_some hk
          simp at h₀
        · rwa [Function.update_of_ne hkk] at hk
      have hmem {b : Sent Request} (hb : b ∈ match (resolve grace s.now
          (s.held (keyOf a.request))).2 with
          | .answered id => settle s.now id (answered a.id s.sent)
          | _ => answered a.id s.sent) :
          b ∈ s.sent ∨ ∃ c ∈ s.sent, b = { c with settled := some s.now } := by
        split at hb
        · rcases mem_settle hb with ⟨hb, -⟩ | ⟨c, hc, -, -, rfl⟩
          exacts [Or.inl (hsub.subset hb), Or.inr ⟨c, hsub.subset hc, rfl⟩]
        · exact Or.inl (hsub.subset hb)
      refine ⟨fun k ↦ ?_, fun b hb ↦ ?_, fun k r i e o hk ↦ h.held_lt _ _ _ _ _ (hheld hk),
        fun k r hk ↦ ?_, fun h₁ h₂ ↦ h.id_key (hheld h₁) (hheld h₂), fun b hb t ht ↦ ?_⟩
      · by_cases hk : k = keyOf a.request
        · subst hk
          simp only [Function.update_self]
          exact (h.keys (keyOf a.request)).resolve ha hlive h.past
        · simp only [Function.update_of_ne hk]
          rcases hh : s.held (keyOf a.request) with _ | ⟨q, ⟨j, x, y⟩ | ⟨x, y⟩⟩
          · exact (h.keys k).mono le_rfl hsub
          · exact h.settle_other hh hk hsub
          · exact (h.keys k).mono le_rfl hsub
      · rcases hmem hb with hb | ⟨c, hc, rfl⟩
        exacts [h.sent_lt b hb, h.sent_lt c hc]
      · by_cases hkk : k = keyOf a.request
        · subst hkk
          simp only [Function.update_self] at hk
          obtain ⟨-, h₀, hh, hq⟩ := resolve_eq_some hk
          exact hq ▸ h.held_key _ _ hh
        · simp only [Function.update_of_ne hkk] at hk
          exact h.held_key _ _ hk
      · rcases hmem hb with hb | ⟨c, hc, rfl⟩
        · exact h.past b hb t ht
        · exact (Option.some.inj ht).ge
    | ignore a =>
      have hsub : (answered a.id s.sent).Sublist s.sent := List.filter_sublist
      exact ⟨fun k ↦ (h.keys k).mono le_rfl hsub, fun b hb ↦ h.sent_lt b (hsub.subset hb),
        h.held_lt, h.held_key, h.id_key, fun b hb ↦ h.past b (hsub.subset hb)⟩

/-! ### Who gets a reply -/

variable [DecidableEq Request] {s : State Key Request}

/-- The reply to `a` never goes to a request with other bytes. -/
theorem reply_is_to_same_request (h : Reachable keyOf grace s) {a : Sent Request} (ha : a ∈ s.sent)
    (hlive : a.Live grace s.now) {request : Request} {id extra : ℕ} {adopts : Bool}
    (hk : s.held (keyOf a.request) = some ⟨request, .inFlight id extra adopts⟩) :
    a.request = request := by
  have := h.ok.keys (keyOf a.request)
  rw [hk] at this
  exact (this.1 a ha rfl hlive).1

/-- A request that adopts no older reply gets no reply but its own. -/
theorem reply_is_own (h : Reachable keyOf grace s) {a : Sent Request} (ha : a ∈ s.sent)
    (hlive : a.Live grace s.now) {request : Request} {id extra : ℕ}
    (hk : s.held (keyOf a.request) = some ⟨request, .inFlight id extra false⟩) : a.id = id := by
  have := h.ok.keys (keyOf a.request)
  rw [hk] at this
  exact (this.1 a ha rfl hlive).2.2 (this.2.2 rfl)

/-- A reply whose requester still waits goes to that requester. -/
theorem waiting_is_answered (h : Reachable keyOf grace s) {a : Sent Request} (ha : a ∈ s.sent)
    (hs : a.settled = none) :
    (resolve grace s.now (s.held (keyOf a.request))).2 = .answered a.id := by
  obtain ⟨extra, adopts, hk⟩ := h.ok.waiting ha hs
  rw [hk, resolve]

end OpenLogi.ReplyMatching
