//! User-saved EQ curves: global, not per-device (the 10-band shape is the
//! same regardless of which Centurion headset applies it).
use super::*;
use crate::hid::{EqBands, EqGainSteps};

#[test]
fn a_saved_preset_roundtrips_by_name() {
    let mut cfg = Config::default();
    assert_eq!(cfg.custom_eq_presets().len(), 0);

    let curve = EqBands::default().with_band(0, EqGainSteps::MAX);
    cfg.save_eq_preset("My Gaming Curve".to_string(), curve);

    let restored = write_and_read(&cfg);
    assert_eq!(
        restored.custom_eq_presets().get("My Gaming Curve"),
        Some(&curve)
    );
}

#[test]
fn saving_the_same_name_replaces_the_curve() {
    let mut cfg = Config::default();
    cfg.save_eq_preset("Curve".to_string(), EqBands::default());
    let replacement = EqBands::default().with_band(9, EqGainSteps::MIN);
    cfg.save_eq_preset("Curve".to_string(), replacement);

    assert_eq!(cfg.custom_eq_presets().len(), 1, "replaced, not duplicated");
    assert_eq!(cfg.custom_eq_presets().get("Curve"), Some(&replacement));
}

#[test]
fn deleting_an_unknown_preset_is_a_no_op() {
    let mut cfg = Config::default();
    assert!(!cfg.delete_eq_preset("nothing saved yet"));

    cfg.save_eq_preset("Curve".to_string(), EqBands::default());
    assert!(cfg.delete_eq_preset("Curve"));
    assert_eq!(cfg.custom_eq_presets().get("Curve"), None);
    assert!(!cfg.delete_eq_preset("Curve"), "already gone");
}
