//! The presets a device's DPI cycle steps through: configured, else stock.

use super::*;
use crate::binding::{G903_LIGHTSPEED, STANDARD_BUTTONS};

fn dpis(values: &[u16]) -> Vec<Dpi> {
    values.iter().copied().map(Dpi::new).collect()
}

#[test]
fn an_unconfigured_gaming_mouse_takes_its_stock_presets() {
    let cfg = Config::default();
    assert_eq!(
        cfg.effective_dpi_presets("04087", Some(&G903_LIGHTSPEED)),
        dpis(G903_LIGHTSPEED.stock_dpi_presets)
    );
}

#[test]
fn configured_presets_win_over_stock_ones() {
    let mut cfg = Config::default();
    cfg.set_dpi_presets("04087", dpis(&[1000, 2000]));
    assert_eq!(
        cfg.effective_dpi_presets("04087", Some(&G903_LIGHTSPEED)),
        dpis(&[1000, 2000])
    );
}

#[test]
fn a_mouse_without_stock_presets_has_none() {
    let cfg = Config::default();
    assert!(cfg.effective_dpi_presets("2b042", None).is_empty());
    assert!(
        cfg.effective_dpi_presets("04086", Some(&STANDARD_BUTTONS))
            .is_empty()
    );
}
