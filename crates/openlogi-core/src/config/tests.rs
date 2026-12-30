//! Config tests: the shared fixtures, and one module per area.

use std::{assert_matches, fs};

use super::*;
use crate::binding::{G502_LIGHTSPEED, default_binding, default_gesture_binding};
use crate::hid::{Dpi, ReportRate, SmartShiftAutoDisengage, SmartShiftThreshold, TunableTorque};

mod app_settings;
mod device_settings;
mod files;
mod flow;
mod gestures;
mod identity;
mod keyboard;
mod lighting;
mod links;
mod migrations;
mod per_app;
mod schema;
mod wheel_hold;

fn write_and_read(config: &Config) -> Config {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    config.save_to_path(&path).expect("save");
    Config::load_from_path(&path).expect("load")
}

#[test]
fn persisted_content_comparison_ignores_ephemeral_but_not_real_edits() {
    let config = Config::default();
    assert!(config.same_persisted_content(&Config::ephemeral()));

    let mut changed = config.clone();
    changed.selected_device = Some("serial:test".to_string());
    assert!(!config.same_persisted_content(&changed));
}
