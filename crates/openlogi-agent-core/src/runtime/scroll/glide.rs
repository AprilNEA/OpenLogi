use openlogi_core::config::MomentumParams;
use openlogi_core::scroll::GlideCurve;

use super::{PageSpeed, WheelSpeed};

/// Notches per second. A gentle free spin glides off at the pace the page was
/// already scrolling (×1). Calibrated on the MX Master 4 recordings in
/// `free_spin_recordings.txt`, where gentle spins peak around 70–115 notches/s
/// and hard ones around 170–260.
const GENTLE_SPIN: f64 = 80.0;
const HARD_SPIN: f64 = 250.0;
const FLICK_MAX: f64 = 3.0;
/// Above 1, a mid-range spin gets clearly less than halfway to [`FLICK_MAX`].
const FLICK_GAMMA: f64 = 2.0;

pub(super) fn flick_response(wheel_speed: WheelSpeed) -> f64 {
    let hardness = ((wheel_speed.0 - GENTLE_SPIN) / (HARD_SPIN - GENTLE_SPIN)).clamp(0.0, 1.0);
    1.0 + (FLICK_MAX - 1.0) * hardness.powf(FLICK_GAMMA)
}

/// In pixels per second, for a `wheel_speed` in notches per second. A glide
/// launching off this pace eases up from it.
pub(super) fn pace(
    wheel_speed: WheelSpeed,
    sensitivity: f64,
    params: &MomentumParams,
) -> PageSpeed {
    if !wheel_speed.0.is_finite() || wheel_speed.0 <= 0.0 {
        return PageSpeed(0.0);
    }
    PageSpeed(wheel_speed.0 * params.pixels_per_notch() * sensitivity)
}

const MAX_CHAIN_BOOST: f64 = 3.0;

/// In pixels per second, for a `wheel_speed` in notches per second.
pub(super) fn launch_speed(
    wheel_speed: WheelSpeed,
    sensitivity: f64,
    params: &MomentumParams,
) -> PageSpeed {
    let pace = pace(wheel_speed, sensitivity, params);
    if pace.0 == 0.0 {
        return PageSpeed(0.0);
    }
    PageSpeed((pace.0 * flick_response(wheel_speed)).min(params.max_glide_speed()))
}

/// This multiplies on top of the max glide speed, which caps one spin, so
/// repeating always has room to speed the page up.
pub(super) fn chain_boost(params: &MomentumParams, chain: u32) -> f64 {
    params
        .repeat_boost()
        .powi(i32::try_from(chain).unwrap_or(i32::MAX))
        .min(MAX_CHAIN_BOOST)
}

pub(super) fn curve(speed: PageSpeed, params: &MomentumParams) -> GlideCurve {
    GlideCurve::new(
        speed.0.max(0.0),
        params.glide_shape(),
        params.glide_length(),
    )
}

#[cfg(test)]
mod tests {
    use openlogi_core::config::MomentumScrolling;

    use super::{FLICK_MAX, HARD_SPIN, chain_boost, curve, flick_response, launch_speed};
    use super::{PageSpeed, WheelSpeed};

    fn params() -> openlogi_core::config::MomentumParams {
        MomentumScrolling {
            enabled: true,
            ..MomentumScrolling::default()
        }
        .resolve()
        .expect("enabled")
    }

    #[test]
    fn a_gentle_spin_glides_as_it_scrolled_and_a_hard_one_three_times_faster() {
        assert!((flick_response(WheelSpeed(40.0)) - 1.0).abs() < f64::EPSILON);
        assert!((flick_response(WheelSpeed(80.0)) - 1.0).abs() < f64::EPSILON);
        assert!((flick_response(WheelSpeed(HARD_SPIN)) - FLICK_MAX).abs() < f64::EPSILON);
        assert!((flick_response(WheelSpeed(1000.0)) - FLICK_MAX).abs() < f64::EPSILON);
        // Eased in: halfway between gentle and hard is well short of ×2.
        let mid = flick_response(WheelSpeed(f64::midpoint(80.0, HARD_SPIN)));
        assert!(mid > 1.0 && mid < 2.0, "{mid}");
    }

    #[test]
    fn a_gentle_launch_keeps_the_pace_the_page_scrolled_at() {
        let p = params();
        // 60 notches/s at 28 px a notch, unscaled.
        assert!((launch_speed(WheelSpeed(60.0), 1.0, &p).0 - 60.0 * 28.0).abs() < 1e-9);
        assert!((launch_speed(WheelSpeed(60.0), 2.0, &p).0 - 2.0 * 60.0 * 28.0).abs() < 1e-9);
        assert!(launch_speed(WheelSpeed(f64::NAN), 1.0, &p).0.abs() < f64::EPSILON);
        assert!(launch_speed(WheelSpeed(-5.0), 1.0, &p).0.abs() < f64::EPSILON);
    }

    #[test]
    fn one_spin_never_launches_above_the_max_glide_speed() {
        let p = params();
        assert!(
            (launch_speed(WheelSpeed(1e6), 1.0, &p).0 - p.max_glide_speed()).abs() < f64::EPSILON
        );
        assert!((curve(PageSpeed(1000.0), &p).start_speed() - 1000.0).abs() < f64::EPSILON);
        assert!((curve(PageSpeed(1000.0), &p).distance() - 1000.0 * 0.4).abs() < 1e-9);
    }

    #[test]
    fn repeated_spins_compound_up_to_three_times() {
        let p = params();
        assert!((chain_boost(&p, 0) - 1.0).abs() < f64::EPSILON);
        assert!((chain_boost(&p, 1) - 1.35).abs() < 1e-9);
        assert!((chain_boost(&p, 2) - 1.35 * 1.35).abs() < 1e-9);
        assert!((chain_boost(&p, 10) - 3.0).abs() < f64::EPSILON);
    }
}
