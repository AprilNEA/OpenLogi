//! Tests for precision mode and the pointer-speed write order.

use openlogi_core::config::ConfigKey;
use openlogi_core::hid::{DeviceRoute, Dpi, PointerSpeed};
use openlogi_hid::DpiTarget;

use crate::dpi::DpiBeforeShift;

use super::{
    PointerSpeeds, PrecisionPress, ReloadChange, SavedSpeed, SpeedMouse, SpeedPlace, SpeedTarget,
    SpeedWrite,
};

fn route(slot: u8) -> DeviceRoute {
    DeviceRoute::Unifying {
        receiver_uid: "UNIFYING".into(),
        slot,
    }
}

fn speed(raw: u16) -> PointerSpeed {
    PointerSpeed::try_new(raw).expect("a speed in range")
}

fn mouse(key: &str, slot: u8, saved: Option<PointerSpeed>) -> SpeedMouse {
    SpeedMouse {
        key: ConfigKey::legacy_model(key),
        route: route(slot),
        saved: SavedSpeed::Scaled(saved),
    }
}

fn dpi_mouse(key: &str, slot: u8, saved: Option<Dpi>) -> SpeedMouse {
    SpeedMouse {
        key: ConfigKey::legacy_model(key),
        route: route(slot),
        saved: SavedSpeed::Dpi(saved),
    }
}

const fn dpi(target: DpiTarget) -> SpeedTarget {
    SpeedTarget::Dpi(target)
}

/// Saved at 1.5×.
fn one_mouse() -> PointerSpeeds {
    let speeds = PointerSpeeds::default();
    speeds.publish(None, [mouse("a", 1, Some(speed(0x0180)))]);
    speeds
}

fn every_key(change: ReloadChange) -> impl Fn(&ConfigKey) -> ReloadChange {
    move |_| change
}

fn written(writes: &[SpeedWrite]) -> Vec<SpeedTarget> {
    writes.iter().map(|write| write.target).collect()
}

#[test]
fn a_press_turns_precision_on_and_the_next_returns_to_the_saved_speed() {
    let speeds = one_mouse();

    let (on, write) = speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("a")),
            PrecisionPress::Assigned,
        )
        .expect("an online mouse");
    assert!(on);
    assert_eq!(write.target, SpeedTarget::Scaled(PointerSpeed::MIN));
    assert_eq!(write.route, route(1));

    let (on, write) = speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("a")),
            PrecisionPress::Assigned,
        )
        .expect("an online mouse");
    assert!(!on);
    assert_eq!(write.target, SpeedTarget::Scaled(speed(0x0180)));
}

#[test]
fn leaving_precision_with_no_saved_speed_returns_to_one_times() {
    let speeds = PointerSpeeds::default();
    speeds.publish(None, [mouse("a", 1, None)]);

    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );
    let (_, write) = speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("a")),
            PrecisionPress::Assigned,
        )
        .expect("an online mouse");

    assert_eq!(write.target, SpeedTarget::Scaled(PointerSpeed::DEFAULT));
}

#[test]
fn a_press_without_a_device_acts_on_the_selected_one() {
    let speeds = PointerSpeeds::default();
    speeds.publish(
        Some(&ConfigKey::legacy_model("b")),
        [mouse("a", 1, None), mouse("b", 2, None)],
    );

    let (_, write) = speeds
        .toggle_precision(None, PrecisionPress::Assigned)
        .expect("the selected mouse");

    assert_eq!(write.route, route(2));
    assert!(
        speeds.precision(&ConfigKey::legacy_model("b"))
            && !speeds.precision(&ConfigKey::legacy_model("a"))
    );
}

#[test]
fn a_press_for_a_mouse_without_pointer_scaling_does_nothing() {
    let speeds = one_mouse();

    assert!(
        speeds
            .toggle_precision(
                Some(&ConfigKey::legacy_model("keyboard")),
                PrecisionPress::Assigned
            )
            .is_none()
    );
    assert!(
        PointerSpeeds::default()
            .toggle_precision(None, PrecisionPress::Assigned)
            .is_none()
    );
}

#[test]
fn precision_survives_a_reconnect_on_a_new_route() {
    let speeds = one_mouse();
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );

    speeds.publish(None, []);
    assert!(speeds.precision(&ConfigKey::legacy_model("a")));
    let write = speeds
        .reapply(
            &ConfigKey::legacy_model("a"),
            &route(3),
            SavedSpeed::Scaled(Some(speed(0x0180))),
        )
        .expect("precision is on");
    assert_eq!(write.target, SpeedTarget::Scaled(PointerSpeed::MIN));
    assert_eq!(write.route, route(3));
}

#[test]
fn a_reconnect_without_precision_writes_only_a_saved_speed() {
    let speeds = one_mouse();

    let write = speeds
        .reapply(
            &ConfigKey::legacy_model("a"),
            &route(1),
            SavedSpeed::Scaled(Some(speed(0x0180))),
        )
        .expect("a saved speed");
    assert_eq!(write.target, SpeedTarget::Scaled(speed(0x0180)));
    assert!(
        speeds
            .reapply(
                &ConfigKey::legacy_model("a"),
                &route(1),
                SavedSpeed::Scaled(None)
            )
            .is_none()
    );
}

#[test]
fn a_write_from_the_app_ends_precision_and_becomes_the_speed_to_return_to() {
    let speeds = one_mouse();
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );

    let _ticket = speeds.app_write(&route(1), SavedSpeed::Scaled(Some(speed(0x0200))));

    assert!(!speeds.precision(&ConfigKey::legacy_model("a")));
    let (on, write) = speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("a")),
            PrecisionPress::Assigned,
        )
        .expect("an online mouse");
    assert!(on, "the next press turns precision on again");
    let (_, write_off) = speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("a")),
            PrecisionPress::Assigned,
        )
        .expect("an online mouse");
    assert_eq!(write.target, SpeedTarget::Scaled(PointerSpeed::MIN));
    assert_eq!(write_off.target, SpeedTarget::Scaled(speed(0x0200)));
}

#[test]
fn a_reload_that_changes_assignments_ends_precision() {
    let speeds = one_mouse();
    let assignments = ReloadChange {
        assignments: true,
        ..ReloadChange::default()
    };
    assert!(
        speeds
            .reload(every_key(assignments), [mouse("a", 1, Some(speed(0x0180)))])
            .is_empty()
    );

    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );
    let writes = speeds.reload(every_key(assignments), [mouse("a", 1, None)]);

    assert!(!speeds.precision(&ConfigKey::legacy_model("a")));
    assert_eq!(
        written(&writes),
        [SpeedTarget::Scaled(PointerSpeed::DEFAULT)]
    );
}

#[test]
fn a_reload_that_changes_the_speed_writes_it_and_ends_precision() {
    let speeds = one_mouse();
    let changed = every_key(ReloadChange {
        speed: true,
        ..ReloadChange::default()
    });

    let writes = speeds.reload(&changed, [mouse("a", 1, Some(speed(0x0080)))]);
    assert_eq!(written(&writes), [SpeedTarget::Scaled(speed(0x0080))]);
    assert!(speeds.reload(&changed, [mouse("a", 1, None)]).is_empty());

    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );
    let writes = speeds.reload(&changed, [mouse("a", 1, Some(speed(0x0080)))]);
    assert!(!speeds.precision(&ConfigKey::legacy_model("a")));
    assert_eq!(written(&writes), [SpeedTarget::Scaled(speed(0x0080))]);
}

#[test]
fn a_reload_ends_precision_on_an_offline_mouse() {
    let speeds = one_mouse();
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );
    speeds.publish(None, []);
    let assignments = ReloadChange {
        assignments: true,
        ..ReloadChange::default()
    };

    let writes = speeds.reload(every_key(assignments), []);

    assert!(writes.is_empty(), "an offline mouse gets no write");
    assert!(!speeds.precision(&ConfigKey::legacy_model("a")));
    let write = speeds
        .reapply(
            &ConfigKey::legacy_model("a"),
            &route(1),
            SavedSpeed::Scaled(Some(speed(0x0180))),
        )
        .expect("a saved speed");
    assert_eq!(write.target, SpeedTarget::Scaled(speed(0x0180)));
}

fn offline_mouse_whose_precision_a_reload_ended() -> PointerSpeeds {
    let speeds = PointerSpeeds::default();
    speeds.publish(None, [mouse("a", 1, None)]);
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );
    speeds.publish(None, []);
    let assignments = ReloadChange {
        assignments: true,
        ..ReloadChange::default()
    };
    assert!(speeds.reload(every_key(assignments), []).is_empty());
    speeds
}

/// The mouse left at the precision speed, so its reconnect writes 1× even with
/// no speed saved.
#[test]
fn an_offline_mouse_with_no_saved_speed_reconnects_at_one_times() {
    let speeds = offline_mouse_whose_precision_a_reload_ended();

    let write = speeds
        .reapply(
            &ConfigKey::legacy_model("a"),
            &route(2),
            SavedSpeed::Scaled(None),
        )
        .expect("the mouse may still move at the precision speed");
    assert_eq!(write.target, SpeedTarget::Scaled(PointerSpeed::DEFAULT));
    assert_eq!(write.route, route(2));
    speeds.restored(
        &write
            .precision
            .restore()
            .cloned()
            .expect("the write settles the restore"),
    );

    assert!(!speeds.restore_pending(&ConfigKey::legacy_model("a")));
    assert!(
        speeds
            .reapply(
                &ConfigKey::legacy_model("a"),
                &route(2),
                SavedSpeed::Scaled(None)
            )
            .is_none()
    );
}

#[test]
fn a_restore_stays_pending_until_its_write_lands() {
    let speeds = offline_mouse_whose_precision_a_reload_ended();

    let first = speeds
        .reapply(
            &ConfigKey::legacy_model("a"),
            &route(2),
            SavedSpeed::Scaled(None),
        )
        .expect("a restore");
    let second = speeds
        .reapply(
            &ConfigKey::legacy_model("a"),
            &route(2),
            SavedSpeed::Scaled(None),
        )
        .expect("still pending");
    assert_eq!(second.target, SpeedTarget::Scaled(PointerSpeed::DEFAULT));
    assert_eq!(first.precision, second.precision);
    assert!(speeds.restore_pending(&ConfigKey::legacy_model("a")));
}

#[test]
fn a_late_restore_write_keeps_a_newer_pending_restore() {
    let speeds = offline_mouse_whose_precision_a_reload_ended();
    let stale = speeds
        .reapply(
            &ConfigKey::legacy_model("a"),
            &route(2),
            SavedSpeed::Scaled(None),
        )
        .and_then(|write| write.precision.restore().cloned())
        .expect("a restore");

    speeds.publish(None, [mouse("a", 2, None)]);
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );
    speeds.publish(None, []);
    let assignments = ReloadChange {
        assignments: true,
        ..ReloadChange::default()
    };
    assert!(speeds.reload(every_key(assignments), []).is_empty());

    speeds.restored(&stale);
    assert!(speeds.restore_pending(&ConfigKey::legacy_model("a")));
}

#[test]
fn a_press_drops_the_pending_restore_and_an_app_write_takes_it_over() {
    let speeds = offline_mouse_whose_precision_a_reload_ended();
    speeds.publish(None, [mouse("a", 2, None)]);
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );
    assert!(!speeds.restore_pending(&ConfigKey::legacy_model("a")));

    let speeds = offline_mouse_whose_precision_a_reload_ended();
    speeds.publish(None, [mouse("a", 2, None)]);
    let app = speeds.app_write(&route(2), SavedSpeed::Scaled(Some(speed(0x0180))));
    assert!(
        speeds.restore_pending(&ConfigKey::legacy_model("a")),
        "until the app write lands"
    );

    speeds.restored(
        &app.precision
            .restore()
            .cloned()
            .expect("the app write ends the slow speed"),
    );
    assert!(!speeds.restore_pending(&ConfigKey::legacy_model("a")));
}

#[test]
fn a_press_that_ends_precision_owes_the_speed_until_its_write_lands() {
    let speeds = PointerSpeeds::default();
    speeds.publish(None, [mouse("a", 1, None)]);
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );
    let (on, off) = speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("a")),
            PrecisionPress::Assigned,
        )
        .expect("an online mouse");
    assert!(!on);
    let restore = off
        .precision
        .restore()
        .cloned()
        .expect("the press owes a restore");

    let write = speeds
        .reapply(
            &ConfigKey::legacy_model("a"),
            &route(1),
            SavedSpeed::Scaled(None),
        )
        .expect("still owed");
    assert_eq!(write.target, SpeedTarget::Scaled(PointerSpeed::DEFAULT));
    speeds.restored(&restore);
    assert!(
        speeds
            .reapply(
                &ConfigKey::legacy_model("a"),
                &route(1),
                SavedSpeed::Scaled(None)
            )
            .is_none()
    );
}

#[test]
fn an_online_reload_that_ends_precision_owes_the_speed_until_its_write_lands() {
    let speeds = PointerSpeeds::default();
    speeds.publish(None, [mouse("a", 1, None)]);
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );
    let assignments = ReloadChange {
        assignments: true,
        ..ReloadChange::default()
    };

    let mut writes = speeds.reload(every_key(assignments), [mouse("a", 1, None)]);
    let write = writes.pop().expect("a write to 1×");
    assert!(speeds.restore_pending(&ConfigKey::legacy_model("a")));
    speeds.restored(
        &write
            .precision
            .restore()
            .cloned()
            .expect("the reload owes a restore"),
    );
    assert!(!speeds.restore_pending(&ConfigKey::legacy_model("a")));
}

#[test]
fn a_reload_that_removes_the_speed_writes_one_times_while_a_restore_is_pending() {
    let speeds = offline_mouse_whose_precision_a_reload_ended();
    let changed = every_key(ReloadChange {
        speed: true,
        ..ReloadChange::default()
    });

    let writes = speeds.reload(&changed, [mouse("a", 2, None)]);

    assert_eq!(
        written(&writes),
        [SpeedTarget::Scaled(PointerSpeed::DEFAULT)]
    );
    assert!(writes[0].precision.restore().is_some());
}

#[test]
fn a_reload_keeps_precision_on_the_mice_it_did_not_change() {
    let speeds = PointerSpeeds::default();
    speeds.publish(None, [mouse("a", 1, None), mouse("b", 2, None)]);
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("b")),
        PrecisionPress::Assigned,
    );
    speeds.publish(None, [mouse("b", 2, None)]);
    let only_b = |key: &ConfigKey| ReloadChange {
        assignments: key.as_str() == "b",
        ..ReloadChange::default()
    };

    let writes = speeds.reload(only_b, [mouse("b", 2, None)]);

    assert!(speeds.precision(&ConfigKey::legacy_model("a")));
    assert!(!speeds.precision(&ConfigKey::legacy_model("b")));
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].route, route(2));
    assert_eq!(writes[0].target, SpeedTarget::Scaled(PointerSpeed::DEFAULT));
}

#[tokio::test]
async fn the_newest_press_supersedes_a_write_still_waiting() {
    let speeds = one_mouse();
    let (_, on) = speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("a")),
            PrecisionPress::Assigned,
        )
        .expect("an online mouse");
    let (_, off) = speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("a")),
            PrecisionPress::Assigned,
        )
        .expect("an online mouse");

    let older = on
        .ticket
        .write_or(
            std::future::ready(()),
            || async { "wrote" },
            || async { "skipped" },
        )
        .await;
    let newer = off
        .ticket
        .write_or(
            std::future::ready(()),
            || async { "wrote" },
            || async { "skipped" },
        )
        .await;

    assert_eq!((older, newer), ("skipped", "wrote"));
}

#[test]
fn a_dpi_mouse_moves_at_its_lowest_dpi_in_precision_mode_and_returns_to_its_saved_dpi() {
    let speeds = PointerSpeeds::default();
    speeds.publish(None, [dpi_mouse("m", 2, Some(Dpi::new(1600)))]);

    let (on, write) = speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("m")),
            PrecisionPress::Assigned,
        )
        .expect("an online DPI mouse");
    assert!(on);
    assert_eq!(write.target, dpi(DpiTarget::Lowest));

    let (on, write) = speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("m")),
            PrecisionPress::Assigned,
        )
        .expect("an online DPI mouse");
    assert!(!on);
    assert_eq!(write.target, dpi(DpiTarget::Value(Dpi::new(1600))));
    assert!(write.precision.restore().is_some());
}

#[test]
fn a_dpi_mouse_with_no_saved_dpi_returns_to_its_default_dpi() {
    let speeds = PointerSpeeds::default();
    speeds.publish(None, [dpi_mouse("m", 2, None)]);
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("m")),
        PrecisionPress::Assigned,
    );

    let (_, write) = speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("m")),
            PrecisionPress::Assigned,
        )
        .expect("an online DPI mouse");
    assert_eq!(write.target, dpi(DpiTarget::Default));
}

#[test]
fn the_dpi_button_toggles_precision_mode_only_on_a_scaled_mouse() {
    let speeds = PointerSpeeds::default();
    speeds.publish(None, [mouse("a", 1, None), dpi_mouse("m", 2, None)]);

    assert!(
        speeds
            .toggle_precision(
                Some(&ConfigKey::legacy_model("m")),
                PrecisionPress::DpiButton
            )
            .is_none()
    );
    assert!(!speeds.precision(&ConfigKey::legacy_model("m")));
    assert!(
        speeds
            .toggle_precision(
                Some(&ConfigKey::legacy_model("a")),
                PrecisionPress::DpiButton
            )
            .is_some()
    );
    assert!(speeds.precision(&ConfigKey::legacy_model("a")));
}

#[test]
fn a_dpi_mouse_reconnects_at_its_lowest_dpi_in_precision_mode_and_at_its_saved_dpi_otherwise() {
    let speeds = PointerSpeeds::default();
    speeds.publish(None, [dpi_mouse("m", 2, Some(Dpi::new(1600)))]);
    let saved = SavedSpeed::Dpi(Some(Dpi::new(1600)));
    let write = speeds
        .reapply(&ConfigKey::legacy_model("m"), &route(2), saved)
        .expect("a saved DPI");
    assert_eq!(write.target, dpi(DpiTarget::Value(Dpi::new(1600))));
    assert!(write.precision.restore().is_none());

    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("m")),
        PrecisionPress::Assigned,
    );
    let write = speeds
        .reapply(&ConfigKey::legacy_model("m"), &route(2), saved)
        .expect("precision on");
    assert_eq!(write.target, dpi(DpiTarget::Lowest));

    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("m")),
        PrecisionPress::Assigned,
    );
    let write = speeds
        .reapply(&ConfigKey::legacy_model("m"), &route(2), saved)
        .expect("a restore owed");
    assert_eq!(write.target, dpi(DpiTarget::Value(Dpi::new(1600))));
    let restore = write
        .precision
        .restore()
        .cloned()
        .expect("the restore rides on the write");
    speeds.restored(&restore);
    let write = speeds
        .reapply(&ConfigKey::legacy_model("m"), &route(2), saved)
        .expect("a saved DPI");
    assert_eq!(write.target, dpi(DpiTarget::Value(Dpi::new(1600))));
    assert!(write.precision.restore().is_none());
}

#[test]
fn a_dpi_mouse_with_no_saved_dpi_gets_no_reconnect_write_outside_precision_mode() {
    let speeds = PointerSpeeds::default();
    speeds.publish(None, [dpi_mouse("m", 2, None)]);

    assert!(
        speeds
            .reapply(
                &ConfigKey::legacy_model("m"),
                &route(2),
                SavedSpeed::Dpi(None)
            )
            .is_none()
    );
}

fn takes_its_turn(write: &SpeedWrite) -> bool {
    futures_lite::future::block_on(write.ticket.write_or(
        std::future::ready(()),
        || async { true },
        || async { false },
    ))
}

#[test]
fn a_press_supersedes_a_reconnect_write_still_waiting_for_the_mouse() {
    for mouse in [
        dpi_mouse("m", 2, Some(Dpi::new(1600))),
        self::mouse("m", 2, Some(speed(0x0180))),
    ] {
        let speeds = PointerSpeeds::default();
        let saved = mouse.saved;
        speeds.publish(None, [mouse]);
        let reconnect = speeds
            .reapply(&ConfigKey::legacy_model("m"), &route(2), saved)
            .expect("a saved value");

        let (on, press) = speeds
            .toggle_precision(
                Some(&ConfigKey::legacy_model("m")),
                PrecisionPress::Assigned,
            )
            .expect("an online mouse");

        assert!(on);
        assert!(!takes_its_turn(&reconnect), "{saved:?}: the press is newer");
        assert!(takes_its_turn(&press));
    }
}

#[test]
fn a_dpi_written_by_the_app_ends_precision_mode_only_on_a_dpi_mouse() {
    let speeds = PointerSpeeds::default();
    speeds.publish(None, [mouse("a", 1, None), dpi_mouse("m", 2, None)]);
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("m")),
        PrecisionPress::Assigned,
    );

    let _ticket = speeds.app_write(&route(1), SavedSpeed::Dpi(Some(Dpi::new(800))));
    assert!(
        speeds.precision(&ConfigKey::legacy_model("a")),
        "a DPI write is not a scaled mouse's speed"
    );
    let _ticket = speeds.app_write(&route(2), SavedSpeed::Dpi(Some(Dpi::new(800))));
    assert!(!speeds.precision(&ConfigKey::legacy_model("m")));

    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("m")),
        PrecisionPress::Assigned,
    );
    let (_, write) = speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("m")),
            PrecisionPress::Assigned,
        )
        .expect("an online DPI mouse");
    assert_eq!(write.target, dpi(DpiTarget::Value(Dpi::new(800))));
}

#[test]
fn a_preset_ends_precision_mode_and_carries_the_restore_it_owes() {
    let speeds = PointerSpeeds::default();
    speeds.publish(None, [dpi_mouse("m", 2, Some(Dpi::new(1600)))]);
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("m")),
        PrecisionPress::Assigned,
    );

    let write = speeds.preset_write(&route(2), Dpi::new(800));
    assert!(!speeds.precision(&ConfigKey::legacy_model("m")));
    assert_eq!(write.target, dpi(DpiTarget::Value(Dpi::new(800))));
    let restore = write
        .precision
        .restore()
        .cloned()
        .expect("the preset settles the restore");
    assert!(speeds.restore_pending(&ConfigKey::legacy_model("m")));
    speeds.restored(&restore);
    assert!(!speeds.restore_pending(&ConfigKey::legacy_model("m")));

    assert!(
        speeds
            .preset_write(&route(5), Dpi::new(800))
            .precision
            .restore()
            .is_none()
    );
}

#[test]
fn a_reload_with_a_new_dpi_writes_only_a_dpi_mouse_that_is_owed_a_restore() {
    let speeds = PointerSpeeds::default();
    speeds.publish(None, [dpi_mouse("m", 2, Some(Dpi::new(1600)))]);
    let new_dpi = every_key(ReloadChange {
        speed: true,
        assignments: false,
    });

    // The settings app already wrote the new DPI: the reload writes nothing.
    assert!(
        speeds
            .reload(&new_dpi, [dpi_mouse("m", 2, Some(Dpi::new(1600)))])
            .is_empty()
    );

    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("m")),
        PrecisionPress::Assigned,
    );
    let writes = speeds.reload(&new_dpi, [dpi_mouse("m", 2, Some(Dpi::new(1600)))]);
    assert!(!speeds.precision(&ConfigKey::legacy_model("m")));
    assert_eq!(written(&writes), [dpi(DpiTarget::Value(Dpi::new(1600)))]);
}

fn leds(writes: &[SpeedWrite]) -> Vec<Option<bool>> {
    writes.iter().map(|write| write.precision.led()).collect()
}

#[test]
fn a_press_lights_the_led_and_the_next_darkens_it() {
    let speeds = one_mouse();

    let (_, on) = speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("a")),
            PrecisionPress::Assigned,
        )
        .expect("an online mouse");
    let (_, off) = speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("a")),
            PrecisionPress::Assigned,
        )
        .expect("an online mouse");

    assert_eq!(leds(&[on, off]), [Some(true), Some(false)]);
}

#[test]
fn a_reconnect_shows_the_mode_on_the_led_and_leaves_it_otherwise() {
    let speeds = one_mouse();
    let saved = SavedSpeed::Scaled(Some(speed(0x0180)));
    let plain = speeds
        .reapply(&ConfigKey::legacy_model("a"), &route(1), saved)
        .expect("a saved speed");
    assert_eq!(
        plain.precision.led(),
        None,
        "a mouse that never used precision mode"
    );

    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );
    let on = speeds
        .reapply(&ConfigKey::legacy_model("a"), &route(1), saved)
        .expect("precision mode");
    assert_eq!(on.precision.led(), Some(true));

    // The restore write of this press has not landed yet.
    let _off = speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );
    let owed = speeds
        .reapply(&ConfigKey::legacy_model("a"), &route(1), saved)
        .expect("a restore is owed");
    assert_eq!(
        owed.precision.led(),
        Some(false),
        "the write that ends the precision speed"
    );
}

#[test]
fn app_writes_end_the_precision_speed_until_one_lands() {
    let speeds = one_mouse();
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );

    let first = speeds.app_write(&route(1), SavedSpeed::Scaled(Some(speed(0x0200))));
    let second = speeds.app_write(&route(1), SavedSpeed::Scaled(Some(speed(0x0220))));
    assert!(first.precision.restore().is_some());
    assert!(
        second.precision.restore().is_some(),
        "the first write has not landed: the mouse may still be slow"
    );
    assert!(speeds.restore_pending(&ConfigKey::legacy_model("a")));

    speeds.restored(&second.precision.restore().cloned().expect("a restore"));
    assert!(!speeds.restore_pending(&ConfigKey::legacy_model("a")));
    let third = speeds.app_write(&route(1), SavedSpeed::Scaled(Some(speed(0x0240))));
    assert!(third.precision.restore().is_none());
}

#[test]
fn a_late_restore_of_an_older_app_write_leaves_the_newer_one_owed() {
    let speeds = one_mouse();
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );
    let first = speeds.app_write(&route(1), SavedSpeed::Scaled(Some(speed(0x0200))));
    let _second = speeds.app_write(&route(1), SavedSpeed::Scaled(Some(speed(0x0220))));

    speeds.restored(&first.precision.restore().cloned().expect("a restore"));

    assert!(speeds.restore_pending(&ConfigKey::legacy_model("a")));
}

#[test]
fn a_preset_that_supersedes_an_app_write_darkens_the_led_in_its_place() {
    let speeds = PointerSpeeds::default();
    speeds.publish(None, [dpi_mouse("a", 1, Some(Dpi::new(1600)))]);
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );
    let app = speeds.app_write(&route(1), SavedSpeed::Dpi(Some(Dpi::new(1200))));
    assert!(app.precision.restore().is_some());

    let preset = speeds.preset_write(&route(1), Dpi::new(800));

    assert!(!takes_its_turn_app(&app), "the preset is newer");
    assert_eq!(preset.precision.led(), Some(false));
    assert!(
        preset.precision.restore().is_some(),
        "the preset settles the restore"
    );
}

#[test]
fn a_reconnect_after_an_app_write_that_never_landed_darkens_the_led() {
    let speeds = one_mouse();
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );
    let _app = speeds.app_write(&route(1), SavedSpeed::Scaled(Some(speed(0x0200))));

    let write = speeds
        .reapply(
            &ConfigKey::legacy_model("a"),
            &route(1),
            SavedSpeed::Scaled(Some(speed(0x0200))),
        )
        .expect("a restore is owed");

    assert_eq!(write.target, SpeedTarget::Scaled(speed(0x0200)));
    assert_eq!(write.precision.led(), Some(false));
    assert!(write.precision.restore().is_some());
}

fn takes_its_turn_app(write: &SpeedPlace) -> bool {
    futures_lite::future::block_on(write.ticket.write_or(
        std::future::ready(()),
        || async { true },
        || async { false },
    ))
}

#[test]
fn an_app_write_after_a_press_that_ended_the_mode_still_darkens_the_led() {
    let speeds = one_mouse();
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );
    // The restore write of this press has not landed yet.
    let _off = speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );

    let write = speeds.app_write(&route(1), SavedSpeed::Scaled(Some(speed(0x0200))));

    assert!(write.precision.restore().is_some());
}

#[test]
fn a_preset_darkens_the_led_only_when_it_ends_the_precision_speed() {
    let speeds = PointerSpeeds::default();
    speeds.publish(None, [dpi_mouse("a", 1, Some(Dpi::new(1600)))]);
    let plain = speeds.preset_write(&route(1), Dpi::new(800));
    assert_eq!(plain.precision.led(), None);

    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );
    let ending = speeds.preset_write(&route(1), Dpi::new(800));
    assert_eq!(ending.precision.led(), Some(false));
}

#[test]
fn a_reload_darkens_the_led_of_the_mice_whose_mode_it_ends() {
    let speeds = PointerSpeeds::default();
    speeds.publish(
        None,
        [
            mouse("a", 1, Some(speed(0x0180))),
            mouse("b", 2, Some(speed(0x0200))),
        ],
    );
    speeds.toggle_precision(
        Some(&ConfigKey::legacy_model("a")),
        PrecisionPress::Assigned,
    );

    let writes = speeds.reload(
        every_key(ReloadChange {
            speed: true,
            assignments: false,
        }),
        [
            mouse("a", 1, Some(speed(0x0180))),
            mouse("b", 2, Some(speed(0x0220))),
        ],
    );

    assert_eq!(leds(&writes), [Some(false), None]);
}

#[test]
fn a_dpi_shift_restore_takes_no_place_from_precision_mode() {
    let speeds = PointerSpeeds::default();
    speeds.publish(None, [dpi_mouse("a", 1, Some(Dpi::new(1600)))]);
    let restore = speeds
        .shift_restore(
            &ConfigKey::legacy_model("a"),
            &route(1),
            None,
            DpiBeforeShift::default(),
        )
        .expect("nothing owed");
    assert!(restore.precision.restore().is_some());
    assert_eq!(restore.precision.led(), None);
    let reconnect = speeds
        .reapply(
            &ConfigKey::legacy_model("a"),
            &route(1),
            SavedSpeed::Dpi(Some(Dpi::new(1600))),
        )
        .expect("the release still owes its restore");
    assert_eq!(reconnect.precision.led(), None);
    let app = speeds.app_write(&route(1), SavedSpeed::Dpi(Some(Dpi::new(1200))));
    assert_eq!(app.precision.led(), None);

    speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("a")),
            PrecisionPress::Assigned,
        )
        .expect("precision on");
    assert!(
        speeds
            .shift_restore(
                &ConfigKey::legacy_model("a"),
                &route(1),
                None,
                DpiBeforeShift::default()
            )
            .is_none()
    );

    let (on, off) = speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("a")),
            PrecisionPress::Assigned,
        )
        .expect("precision off");
    assert!(!on);
    assert!(
        speeds
            .shift_restore(
                &ConfigKey::legacy_model("a"),
                &route(1),
                None,
                DpiBeforeShift::default()
            )
            .is_none()
    );
    speeds.restored(
        off.precision
            .restore()
            .cloned()
            .as_ref()
            .expect("the end owes a restore"),
    );
    assert!(
        speeds
            .shift_restore(
                &ConfigKey::legacy_model("a"),
                &route(1),
                None,
                DpiBeforeShift::default()
            )
            .is_some()
    );
}

/// A shift that began in precision mode ended it with its own low write. A
/// quick release must still restore.
#[test]
fn a_dpi_shift_restore_takes_over_its_own_end_of_precision_mode() {
    let speeds = PointerSpeeds::default();
    speeds.publish(None, [dpi_mouse("a", 1, Some(Dpi::new(1600)))]);
    speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("a")),
            PrecisionPress::Assigned,
        )
        .expect("precision on");
    let shift = speeds.preset_write(&route(1), Dpi::new(400));
    let own = shift
        .precision
        .restore()
        .cloned()
        .expect("the shift ends precision mode");

    let restore = speeds
        .shift_restore(
            &ConfigKey::legacy_model("a"),
            &route(1),
            Some(&own),
            DpiBeforeShift::default(),
        )
        .expect("the release restores");
    shift.precision.applied(&speeds);
    assert!(
        speeds.restore_pending(&ConfigKey::legacy_model("a")),
        "the low write cannot settle the release"
    );
    assert_ne!(restore.precision.restore(), Some(&own));
    assert_eq!(restore.precision.led(), Some(false));

    speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("a")),
            PrecisionPress::Assigned,
        )
        .expect("precision on again");
    let (_, off) = speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("a")),
            PrecisionPress::Assigned,
        )
        .expect("precision off again");
    assert_ne!(off.precision.restore(), Some(&own));
    assert!(
        speeds
            .shift_restore(
                &ConfigKey::legacy_model("a"),
                &route(1),
                Some(&own),
                DpiBeforeShift::default()
            )
            .is_none()
    );
}

#[test]
fn host_mode_owes_the_reconnect_write() {
    let speeds = PointerSpeeds::default();
    speeds.publish(
        None,
        [
            dpi_mouse("saved", 1, Some(Dpi::new(1200))),
            dpi_mouse("unsaved", 2, None),
        ],
    );
    let write = speeds
        .host_mode_write(&ConfigKey::legacy_model("saved"))
        .expect("a saved DPI");
    assert_eq!(write.dpi(), Some(Dpi::new(1200)));
    assert_eq!(write.route, route(1));
    assert!(
        speeds
            .host_mode_write(&ConfigKey::legacy_model("unsaved"))
            .is_none()
    );
    assert!(
        speeds
            .host_mode_write(&ConfigKey::legacy_model("offline"))
            .is_none()
    );

    speeds
        .toggle_precision(
            Some(&ConfigKey::legacy_model("saved")),
            PrecisionPress::Assigned,
        )
        .expect("precision on");
    let write = speeds
        .host_mode_write(&ConfigKey::legacy_model("saved"))
        .expect("the precision DPI");
    assert_eq!(write.target, dpi(DpiTarget::Lowest));
    assert_eq!(write.dpi(), None);
}
