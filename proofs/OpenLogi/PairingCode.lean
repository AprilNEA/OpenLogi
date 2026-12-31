module

public import Mathlib.Algebra.BigOperators.Ring.Finset
public import Mathlib.Algebra.Order.BigOperators.Group.Finset
public import Mathlib.Algebra.Order.Field.Rat
public import Mathlib.Data.Fintype.BigOperators
public import Mathlib.Data.Int.CardIntervalMod
public import Mathlib.Tactic.Linarith
public import Mathlib.Tactic.NormNum
public import Mathlib.Tactic.Positivity

/-!
# Flow pairing code

To pair two computers, the user compares a 6-digit code on both screens. An attacker between them
pairs with each one, so there are two sessions, and wins when both screens show the same code.

Rust sources, in `crates/openlogi-flow/src/`:

* `sas.rs`: `derive_sas`, the code, and `NonceCommitment`.
* `pairing.rs`: `PairingSession`, the order of the messages. `docs/FLOW-PROTOCOL.md` describes them.

In each session, the honest computer and the attacker pick a nonce. The attacker has to fix its
nonce before it learns the honest one: an initiator commits to its nonce before the responder sends
one, and reveals it only after that. `Attack` is every strategy that this order leaves.

Results:

* `attack_bound`: no attack wins with more than the share of nonces that a single code can have;
* `spread_mod` and `share_le`: that share is at most 1.00001 in a million, when the 32 bits that the
  code comes from spread evenly over the nonces;
* `attack_without_commitment`: an attacker that sees the honest nonces first always wins, so the
  commitment is needed.

What the model assumes about the cryptography, and does not prove:

* A commitment shows nothing about its nonce, and opens only to a nonce that its sender knew when it
  sent the commitment. It covers both keys, so one from another session does not open.
* The hash output spreads evenly over the nonces, whatever the keys and the `Hello` messages are.
* An honest nonce is random, and used once.
-/

@[expose] public section

namespace OpenLogi.PairingCode

open Finset

variable {Nonce Choice Code : Type*} [Fintype Nonce] [DecidableEq Code]

/-- The two sessions of the attacker, one with each honest computer. -/
inductive Session
  | one
  | two

/-- The other session. -/
def Session.other : Session → Session
  | one => two
  | two => one

/-- What the attacker does. A `Choice` is all that it puts into a code: its key, its `Hello`, and
its nonce. One of the honest nonces comes first. The attacker has fixed its choice for that session
before it learns any honest nonce, and its choice for the other session before it learns the second
one. Fixing both first is the case where `second` ignores its argument. An attacker that rolls dice
is a mix of these strategies and does no better than the best one. -/
structure Attack (Nonce Choice : Type*) where
  /-- The session whose honest nonce comes first. -/
  start : Session
  /-- The choice in that session. -/
  first : Choice
  /-- The choice in the other session, once the first honest nonce is known. -/
  second : Nonce → Choice

/-- The code of a session: `derive_sas` with the key, the `Hello`, and the role of the honest
computer filled in. -/
abbrev Codes (Nonce Choice Code : Type*) := Session → Choice → Nonce → Code

/-- Whether both screens show one code, for the honest nonces in the order that they come. -/
def Attack.Wins (attack : Attack Nonce Choice) (code : Codes Nonce Choice Code)
    (nonces : Nonce × Nonce) : Prop :=
  code attack.start attack.first nonces.1 =
    code attack.start.other (attack.second nonces.1) nonces.2

instance (attack : Attack Nonce Choice) (code : Codes Nonce Choice Code) :
    DecidablePred (attack.Wins code) := fun _ ↦ by
  unfold Attack.Wins
  infer_instance

/-- No code has more than the share `ε` of the honest nonces, whatever the attacker chose. -/
def Spread (code : Codes Nonce Choice Code) (ε : ℚ) : Prop :=
  ∀ s choice c, ((univ.filter fun n ↦ code s choice n = c).card : ℚ) ≤ ε * Fintype.card Nonce

/-- No attack wins for more than the share `ε` of the pairs of honest nonces. -/
theorem attack_bound {code : Codes Nonce Choice Code} {ε : ℚ} (h : Spread code ε)
    (attack : Attack Nonce Choice) :
    ((univ.filter (attack.Wins code)).card : ℚ) ≤ ε * Fintype.card (Nonce × Nonce) := by
  have hcard : (univ.filter (attack.Wins code)).card =
      ∑ n : Nonce, (univ.filter fun m ↦ attack.Wins code (n, m)).card := by
    simp only [card_filter, ← univ_product_univ, sum_product]
  rw [hcard, Nat.cast_sum]
  calc
    ∑ n : Nonce, ((univ.filter fun m ↦ attack.Wins code (n, m)).card : ℚ)
      ≤ ∑ _n : Nonce, ε * Fintype.card Nonce := by
        refine sum_le_sum fun n _ ↦ ?_
        refine le_trans (le_of_eq ?_) (h attack.start.other (attack.second n)
          (code attack.start attack.first n))
        simp only [Attack.Wins, eq_comm]
    _ = ε * Fintype.card (Nonce × Nonce) := by
        rw [sum_const, card_univ, Fintype.card_prod, nsmul_eq_mul]
        push_cast
        ring

/-! ### Six digits of 32 bits -/

/-- At most `words / codes + 1` of the first `words` numbers leave the same rest. -/
theorem card_mod_le (words codes c : ℕ) :
    ((range words).filter fun w ↦ w % codes = c).card ≤ words / codes + 1 := by
  have hsub : (range words).filter (fun w ↦ w % codes = c) ⊆
      (range (words / codes + 1)).image fun k ↦ c + codes * k := by
    intro w hw
    obtain ⟨hw, hc⟩ := mem_filter.1 hw
    refine mem_image.2 ⟨w / codes, mem_range.2 (Nat.lt_succ_of_le ?_), hc ▸ Nat.mod_add_div w codes⟩
    exact Nat.div_le_div_right (mem_range.1 hw).le
  exact (card_le_card hsub).trans (card_image_le.trans (card_range _).le)

/-- The codes are the rests of numbers below `words`. When every such number has the same share of
the nonces, no code has more than `(words / codes + 1) / words` of them. -/
theorem spread_mod {words codes : ℕ} (hwords : 0 < words)
    {bits : Session → Choice → Nonce → Fin words}
    (heven : ∀ s choice w, (univ.filter fun n ↦ bits s choice n = w).card * words =
      Fintype.card Nonce) :
    Spread (fun s choice n ↦ (bits s choice n : ℕ) % codes) ((words / codes + 1 : ℕ) / words) := by
  intro s choice c
  have hfiber := card_eq_sum_card_fiberwise (f := bits s choice)
    (s := univ.filter fun n ↦ (bits s choice n : ℕ) % codes = c)
    (t := univ.filter fun w : Fin words ↦ (w : ℕ) % codes = c)
    fun n hn ↦ by simpa using hn
  have hcount : (univ.filter fun n ↦ (bits s choice n : ℕ) % codes = c).card * words =
      (univ.filter fun w : Fin words ↦ (w : ℕ) % codes = c).card * Fintype.card Nonce := by
    rw [hfiber, sum_mul, ← Nat.nsmul_eq_mul, ← sum_const]
    refine sum_congr rfl fun w hw ↦ ?_
    rw [← heven s choice w]
    congr 2
    ext n
    simp only [mem_filter, mem_univ, true_and, and_iff_right_iff_imp]
    rintro rfl
    simpa using hw
  have hle : (univ.filter fun w : Fin words ↦ (w : ℕ) % codes = c).card ≤ words / codes + 1 := by
    refine le_trans (le_of_eq ?_) (card_mod_le words codes c)
    rw [← card_map Fin.valEmbedding]
    congr 1
    ext w
    simp only [mem_map, mem_filter, mem_univ, true_and, Fin.valEmbedding_apply, mem_range]
    exact ⟨fun ⟨v, hv, h⟩ ↦ h ▸ ⟨v.isLt, hv⟩, fun ⟨hw, h⟩ ↦ ⟨⟨w, hw⟩, h, rfl⟩⟩
  have hpos : (0 : ℚ) < words := by exact_mod_cast hwords
  rw [div_mul_eq_mul_div, le_div_iff₀ hpos]
  exact_mod_cast hcount.trans_le (Nat.mul_le_mul_right _ hle)

/-- For six digits of 32 bits, that is 1.00001 in a million. -/
theorem share_le : ((2 ^ 32 / 1000000 + 1 : ℕ) / (2 ^ 32 : ℕ) : ℚ) ≤ 1.00001 / 1000000 := by
  norm_num

/-! ### Without the commitment -/

omit [Fintype Nonce] [DecidableEq Code] in
/-- If the attacker learns both honest nonces before it chooses, and can reach every code, it always
wins. -/
theorem attack_without_commitment {code : Codes Nonce Choice Code}
    (hreach : ∀ s n c, ∃ choice, code s choice n = c) (first : Choice) :
    ∃ second : Nonce → Nonce → Choice, ∀ n m, code .one first n = code .two (second n m) m := by
  choose choice hchoice using hreach
  exact ⟨fun n m ↦ choice .two m (code .one first n), fun n m ↦ (hchoice _ _ _).symm⟩

end OpenLogi.PairingCode
