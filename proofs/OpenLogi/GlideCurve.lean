module

public import Mathlib.Analysis.SpecialFunctions.Pow.Deriv
public import Mathlib.MeasureTheory.Integral.IntervalIntegral.FundThmCalculus

/-!
# Momentum glide curve

Rust sources:

* `GlideCurve` in `crates/openlogi-core/src/scroll.rs`: the curve.
* `Velocity::sample` in `crates/openlogi-agent-core/src/runtime/scroll/velocity.rs`: how the scroll
  worker turns the curve into one distance per frame.

The model uses real numbers instead of `f64`, so it says nothing about rounding.

Results:

* `GlideCurve.hasDerivAt_position`: the speed is the derivative of the position;
* `GlideCurve.integral_speed`: the glide covers `startSpeed * length` for every shape;
* `GlideCurve.emitted_eq_distance`: the distance summed over frames does not depend on the frame
  times.
-/

@[expose] public section

namespace OpenLogi

/-- One momentum glide. The hypotheses hold for every curve the agent builds: `glide::curve` clamps
the speed at zero, each `GlideShape` has a positive exponent, and the length is a nonzero
duration. -/
structure GlideCurve where
  /-- Units per second. -/
  startSpeed : ℝ
  /-- The shape `p`. -/
  exponent : ℝ
  /-- `τ`, in seconds. -/
  length : ℝ
  startSpeed_nonneg : 0 ≤ startSpeed
  exponent_pos : 0 < exponent
  length_pos : 0 < length

namespace GlideCurve

variable (c : GlideCurve)

/-- How long the glide lasts. -/
def duration : ℝ := c.length * (c.exponent + 1)

/-- The whole distance the glide covers. -/
def distance : ℝ := c.startSpeed * c.length

/-- The share of the duration that is left `t` seconds after the start. -/
noncomputable def remaining (t : ℝ) : ℝ :=
  if c.duration ≤ t then 0 else max 0 (min 1 (1 - t / c.duration))

/-- The speed `t` seconds after the start. -/
noncomputable def speed (t : ℝ) : ℝ := c.startSpeed * c.remaining t ^ c.exponent

/-- The distance covered `t` seconds after the start. -/
noncomputable def position (t : ℝ) : ℝ := c.distance * (1 - c.remaining t ^ (c.exponent + 1))

theorem duration_pos : 0 < c.duration :=
  mul_pos c.length_pos (by linarith [c.exponent_pos])

theorem distance_nonneg : 0 ≤ c.distance :=
  mul_nonneg c.startSpeed_nonneg c.length_pos.le

/-- After the start, both clamps reduce to one. -/
theorem remaining_eq {t : ℝ} (ht : 0 ≤ t) : c.remaining t = max 0 (1 - t / c.duration) := by
  have hT := c.duration_pos
  unfold remaining
  split_ifs with h
  · have : 1 ≤ t / c.duration := (one_le_div hT).2 h
    rw [max_eq_left (by linarith)]
  · rw [min_eq_right (by linarith [div_nonneg ht hT.le])]

theorem remaining_nonneg (t : ℝ) : 0 ≤ c.remaining t := by
  unfold remaining
  split_ifs
  · exact le_rfl
  · exact le_max_left _ _

theorem remaining_zero : c.remaining 0 = 1 := by
  simp [c.remaining_eq le_rfl]

theorem remaining_of_duration_le {t : ℝ} (h : c.duration ≤ t) : c.remaining t = 0 := by
  simp [remaining, h]

/-- The glide starts at its start speed. -/
theorem speed_zero : c.speed 0 = c.startSpeed := by
  simp [speed, remaining_zero]

/-- The glide has stopped once its duration is over. -/
theorem speed_of_duration_le {t : ℝ} (h : c.duration ≤ t) : c.speed t = 0 := by
  simp [speed, c.remaining_of_duration_le h, Real.zero_rpow c.exponent_pos.ne']

/-- The glide starts where the page is. -/
theorem position_zero : c.position 0 = 0 := by
  simp [position, remaining_zero]

/-- The glide has covered its whole distance once its duration is over. -/
theorem position_of_duration_le {t : ℝ} (h : c.duration ≤ t) : c.position t = c.distance := by
  have : c.exponent + 1 ≠ 0 := by linarith [c.exponent_pos]
  simp [position, c.remaining_of_duration_le h, Real.zero_rpow this]

/-- The glide never overshoots. -/
theorem position_le_distance (t : ℝ) : c.position t ≤ c.distance :=
  mul_le_of_le_one_right c.distance_nonneg
    (by linarith [Real.rpow_nonneg (c.remaining_nonneg t) (c.exponent + 1)])

/-- Clamping the base at zero keeps a power above one differentiable, also where the clamp takes
over. -/
private theorem hasDerivAt_max_rpow {p : ℝ} (hp : 0 < p) (u : ℝ) :
    HasDerivAt (fun u : ℝ ↦ max 0 u ^ (p + 1)) ((p + 1) * max 0 u ^ p) u := by
  have hp1 : p + 1 ≠ 0 := by linarith
  rcases lt_trichotomy u 0 with hu | rfl | hu
  · have h : (fun u : ℝ ↦ max 0 u ^ (p + 1)) =ᶠ[nhds u] fun _ ↦ 0 := by
      filter_upwards [Iio_mem_nhds hu] with v hv
      rw [max_eq_left (Set.mem_Iio.1 hv).le, Real.zero_rpow hp1]
    rw [max_eq_left hu.le, Real.zero_rpow hp.ne', mul_zero]
    exact (hasDerivAt_const u (0 : ℝ)).congr_of_eventuallyEq h
  · have hpow : HasDerivAt (fun u : ℝ ↦ u ^ (p + 1)) 0 0 := by
      have := Real.hasDerivAt_rpow_const (x := 0) (p := p + 1) (Or.inr (by linarith))
      simpa [Real.zero_rpow hp.ne'] using this
    have right : HasDerivWithinAt (fun u : ℝ ↦ max 0 u ^ (p + 1)) 0 (Set.Ici 0) 0 :=
      hpow.hasDerivWithinAt.congr (fun v hv ↦ by rw [max_eq_right (Set.mem_Ici.1 hv)]) (by simp)
    have left : HasDerivWithinAt (fun u : ℝ ↦ max 0 u ^ (p + 1)) 0 (Set.Iic 0) 0 :=
      (hasDerivWithinAt_const (0 : ℝ) (Set.Iic 0) (0 : ℝ)).congr
        (fun v hv ↦ by rw [max_eq_left (Set.mem_Iic.1 hv), Real.zero_rpow hp1])
        (by simp [Real.zero_rpow hp1])
    have both := left.union right
    rw [Set.Iic_union_Ici, hasDerivWithinAt_univ] at both
    simpa [Real.zero_rpow hp.ne'] using both
  · have h : (fun u : ℝ ↦ max 0 u ^ (p + 1)) =ᶠ[nhds u] fun u ↦ u ^ (p + 1) := by
      filter_upwards [Ioi_mem_nhds hu] with v hv
      rw [max_eq_right (Set.mem_Ioi.1 hv).le]
    have := Real.hasDerivAt_rpow_const (x := u) (p := p + 1) (Or.inl hu.ne')
    rw [add_sub_cancel_right] at this
    rw [max_eq_right hu.le]
    exact this.congr_of_eventuallyEq h

/-- The speed is the derivative of the position at every moment after the start, the moment the
glide stops included. -/
theorem hasDerivAt_position {t : ℝ} (ht : 0 < t) : HasDerivAt c.position (c.speed t) t := by
  have hT := c.duration_pos
  have inner : HasDerivAt (fun s : ℝ ↦ 1 - s / c.duration) (-(1 / c.duration)) t := by
    simpa using ((hasDerivAt_id t).div_const c.duration).const_sub 1
  have outer := (((hasDerivAt_max_rpow c.exponent_pos _).comp t inner).const_sub 1).const_mul
    c.distance
  have h : c.position =ᶠ[nhds t]
      fun s ↦ c.distance * (1 - max 0 (1 - s / c.duration) ^ (c.exponent + 1)) := by
    filter_upwards [Ioi_mem_nhds ht] with s hs
    rw [position, c.remaining_eq (Set.mem_Ioi.1 hs).le]
  refine (outer.congr_of_eventuallyEq h).congr_deriv ?_
  have hp1 : c.exponent + 1 ≠ 0 := by linarith [c.exponent_pos]
  have hlen := c.length_pos.ne'
  rw [speed, c.remaining_eq ht.le, distance, duration]
  field_simp

theorem continuousOn_position : ContinuousOn c.position (Set.Ici 0) := by
  have h : ContinuousOn
      (fun s ↦ c.distance * (1 - max 0 (1 - s / c.duration) ^ (c.exponent + 1))) (Set.Ici 0) := by
    refine Continuous.continuousOn ?_
    have : 0 ≤ c.exponent + 1 := by linarith [c.exponent_pos]
    fun_prop (disch := assumption)
  exact h.congr fun s hs ↦ by rw [position, c.remaining_eq (Set.mem_Ici.1 hs)]

theorem continuousOn_speed : ContinuousOn c.speed (Set.Ici 0) := by
  have h : ContinuousOn
      (fun s ↦ c.startSpeed * max 0 (1 - s / c.duration) ^ c.exponent) (Set.Ici 0) := by
    refine Continuous.continuousOn ?_
    have := c.exponent_pos.le
    fun_prop (disch := assumption)
  exact h.congr fun s hs ↦ by rw [speed, c.remaining_eq (Set.mem_Ici.1 hs)]

/-- The speed adds up to `startSpeed * length` over the glide, whatever its shape. -/
theorem integral_speed : ∫ t in (0)..c.duration, c.speed t = c.startSpeed * c.length := by
  have hT := c.duration_pos.le
  have hsub : Set.uIcc 0 c.duration ⊆ Set.Ici 0 := by
    rw [Set.uIcc_of_le hT]
    exact Set.Icc_subset_Ici_self
  rw [intervalIntegral.integral_eq_sub_of_hasDerivAt_of_le hT
    (c.continuousOn_position.mono Set.Icc_subset_Ici_self)
    (fun t ht ↦ c.hasDerivAt_position ht.1)
    (c.continuousOn_speed.mono hsub).intervalIntegrable,
    c.position_of_duration_le le_rfl, c.position_zero, sub_zero, distance]

/-- `Velocity::sample` over the elapsed times of successive frames, summed: each frame emits how far
the position is past the furthest one sampled before it. -/
noncomputable def emitted (sampled : ℝ) : List ℝ → ℝ
  | [] => 0
  | t :: frames =>
    max (c.position t - sampled) 0 + emitted (max sampled (c.position t)) frames

/-- The frames emit the whole distance between them, however many there are and whenever they come,
provided that one comes at or after the end of the glide. -/
theorem emitted_eq_distance {frames : List ℝ} (h : ∃ t ∈ frames, c.duration ≤ t) :
    c.emitted 0 frames = c.startSpeed * c.length := by
  suffices ∀ (frames : List ℝ) (sampled : ℝ), sampled ≤ c.distance →
      ((∃ t ∈ frames, c.duration ≤ t) ∨ sampled = c.distance) →
      c.emitted sampled frames = c.distance - sampled by
    simpa [distance] using this frames 0 c.distance_nonneg (Or.inl h)
  intro frames
  induction frames with
  | nil => rintro s - (⟨t, ht, -⟩ | rfl) <;> simp_all [emitted]
  | cons t frames ih =>
    intro s hs hend
    have hpos := c.position_le_distance t
    have key : max (c.position t - s) 0 = max s (c.position t) - s := by
      rw [max_comm s, ← max_sub_sub_right, sub_self]
    rw [emitted, ih _ (max_le hs hpos), key]
    · ring
    · rcases hend with ⟨r, hr, hdur⟩ | rfl
      · rcases List.mem_cons.1 hr with rfl | hr
        · right
          rw [c.position_of_duration_le hdur, max_eq_right hs]
        · exact Or.inl ⟨r, hr, hdur⟩
      · exact Or.inr (max_eq_left hpos)

end GlideCurve

end OpenLogi
