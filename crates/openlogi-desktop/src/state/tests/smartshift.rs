use openlogi_core::config::{SMARTSHIFT_AUTO_DISENGAGE_DEFAULT, SmartShift};
use openlogi_core::device::UnitId;

use super::fn_lock::drain;
use super::*;
use crate::services::ipc::{Command, ReadSmartShift, SetSmartShift};
use crate::state::SmartShiftLoad;

#[test]
fn smartshift_write_feedback_requires_the_written_value() {
    let expected = SmartShiftStatus {
        mode: SmartShiftMode::Ratchet,
        auto_disengage: SmartShiftAutoDisengage::Threshold(SmartShiftThreshold::from_rounded(12.0)),
        tunable_torque: None,
    };
    assert_eq!(smartshift_write_outcome(expected, None), None);
    assert_eq!(
        smartshift_write_outcome(expected, Some(&Load::Ready(Arc::new(expected)))),
        Some(ConfirmationOutcome::Confirmed)
    );
    assert_eq!(
        smartshift_write_outcome(
            expected,
            Some(&Load::Ready(Arc::new(SmartShiftStatus {
                auto_disengage: SmartShiftAutoDisengage::Threshold(
                    SmartShiftThreshold::from_rounded(13.0),
                ),
                ..expected
            }))),
        ),
        Some(ConfirmationOutcome::Failed)
    );
    assert_eq!(
        smartshift_write_outcome(
            expected,
            Some(&Load::<Arc<SmartShiftStatus>>::Failed(
                WriteError::AgentUnavailable
            ))
        ),
        Some(ConfirmationOutcome::Failed)
    );
}

#[gpui::test]
fn stale_smartshift_reads_do_not_resolve_newer_writes(cx: &mut gpui::TestAppContext) {
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[direct_inventory([0xa3, 0x93, 0xca, 0xe0].into())],
        ..Sources::in_memory(Config::default(), &resolver, commands)
    });
    install(state, cx);
    answer_smartshift_read(&mut receiver, status(SmartShiftMode::Ratchet));
    cx.run_until_parked();

    cx.update(|cx| AppState::update_smartshift(cx, status(SmartShiftMode::Free)));
    cx.run_until_parked();
    let commands = drain(&mut receiver);
    assert!(
        !commands
            .iter()
            .any(|command| matches!(command, Command::ReadSmartShift(_))),
        "confirmation must wait for the write receipt"
    );
    let first_write = commands
        .into_iter()
        .find_map(|command| match command {
            Command::SetSmartShift(write) => Some(write),
            _ => None,
        })
        .unwrap();
    cx.update(|cx| {
        AppState::smartshift_written(
            cx,
            first_write.key.clone(),
            first_write.route.clone(),
            first_write.write,
            Ok(()),
        );
    });
    cx.run_until_parked();
    let [first] = <[ReadSmartShift; 1]>::try_from(smartshift_reads(&mut receiver))
        .unwrap_or_else(|_| panic!("one first confirmation"));
    cx.update(|cx| AppState::update_smartshift(cx, status(SmartShiftMode::Ratchet)));
    cx.run_until_parked();
    let commands = drain(&mut receiver);
    assert!(
        !commands
            .iter()
            .any(|command| matches!(command, Command::ReadSmartShift(_))),
        "replacement confirmation must wait for its receipt"
    );
    let second_write = commands
        .into_iter()
        .find_map(|command| match command {
            Command::SetSmartShift(write) => Some(write),
            _ => None,
        })
        .unwrap();
    cx.update(|cx| {
        AppState::smartshift_written(
            cx,
            first_write.key,
            first_write.route,
            first_write.write,
            Ok(()),
        );
    });
    cx.run_until_parked();
    assert!(
        smartshift_reads(&mut receiver).is_empty(),
        "an old receipt cannot confirm a newer pick"
    );
    cx.update(|cx| {
        AppState::smartshift_written(
            cx,
            second_write.key,
            second_write.route,
            second_write.write,
            Ok(()),
        );
    });
    cx.run_until_parked();
    let [second] = <[ReadSmartShift; 1]>::try_from(smartshift_reads(&mut receiver))
        .unwrap_or_else(|_| panic!("one replacement confirmation"));
    let _ = first.reply.send(Ok(status(SmartShiftMode::Free)));
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| AppState::try_read(cx)
            .unwrap()
            .current_smartshift_write_status()),
        Some(crate::state::SmartShiftWriteStatus::Applying)
    );
    let _ = second.reply.send(Ok(status(SmartShiftMode::Ratchet)));
    cx.run_until_parked();
    assert_eq!(
        cx.read(|cx| AppState::try_read(cx)
            .unwrap()
            .current_smartshift_write_status()),
        Some(crate::state::SmartShiftWriteStatus::Confirmed)
    );
}

/// An MX Master 3 reports a threshold of `4`, below the configuration floor
/// (#2079).
#[test]
fn a_write_saves_only_a_threshold_the_config_loader_accepts() {
    let threshold =
        |raw: f32| SmartShiftAutoDisengage::Threshold(SmartShiftThreshold::from_rounded(raw));
    let cases = [
        (
            threshold(4.0),
            SmartShiftAutoDisengage::Threshold(SMARTSHIFT_AUTO_DISENGAGE_DEFAULT),
        ),
        (threshold(8.0), threshold(8.0)),
        (
            SmartShiftAutoDisengage::Permanent,
            SmartShiftAutoDisengage::Permanent,
        ),
    ];
    for (reported, saved) in cases {
        let resolver = AssetResolver::new();
        let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut state = AppState::new(Sources {
            inventories: &[direct_inventory([0xa3, 0x93, 0xca, 0xe0].into())],
            ..Sources::in_memory(Config::default(), &resolver, commands)
        });
        drain(&mut receiver);
        let free_spin = SmartShiftStatus {
            mode: SmartShiftMode::Free,
            auto_disengage: reported,
            tunable_torque: None,
        };
        let expected = SmartShiftStatus {
            auto_disengage: saved,
            ..free_spin
        };

        let _ = state.commit_smartshift(free_spin);

        let persisted = state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .smartshift
            .expect("the write is saved for the known mouse");
        assert!(
            SmartShift::accepts_auto_disengage(persisted.auto_disengage),
            "{reported:?} saved a threshold the config loader rejects"
        );
        assert_eq!(persisted, SmartShift::from(expected));
        let written: Vec<SmartShiftStatus> = drain(&mut receiver)
            .into_iter()
            .filter_map(|command| match command {
                Command::SetSmartShift(SetSmartShift { status, .. }) => Some(status),
                _ => None,
            })
            .collect();
        assert_eq!(written, [expected], "the device gets what is saved");
    }
}

fn status(mode: SmartShiftMode) -> SmartShiftStatus {
    SmartShiftStatus {
        mode,
        auto_disengage: SmartShiftAutoDisengage::Threshold(SmartShiftThreshold::from_rounded(12.0)),
        tunable_torque: None,
    }
}

fn smartshift_reads(
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
) -> Vec<ReadSmartShift> {
    drain(receiver)
        .into_iter()
        .filter_map(|command| match command {
            Command::ReadSmartShift(read) => Some(read),
            _ => None,
        })
        .collect()
}

fn answer_smartshift_read(
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    status: SmartShiftStatus,
) -> DeviceRoute {
    let mut reads = smartshift_reads(receiver);
    assert!(reads.len() <= 1, "one SmartShift read at a time");
    let ReadSmartShift { route, reply } = reads
        .pop()
        .expect("the state asked the mouse for its SmartShift mode");
    let _ = reply.send(Ok(status));
    route
}

fn smartshift_load(cx: &gpui::TestAppContext, key: &ConfigKey) -> SmartShiftLoad {
    cx.read(|cx| {
        AppState::try_read(cx)
            .expect("state installed")
            .smartshift_load_for(key)
    })
}

/// The mouse's mode-shift button switches the wheel itself, and the mouse
/// reports it with a `0x2121` ratchet switch, which the agent counts in
/// `settings_revision`.
#[gpui::test]
fn a_mode_change_the_mouse_reports_re_reads_smartshift(cx: &mut gpui::TestAppContext) {
    let unit_id = UnitId::new([0xa3, 0x93, 0xca, 0xe0]);
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[direct_inventory(unit_id)],
        ..Sources::in_memory(Config::default(), &resolver, commands)
    });
    let key = state.current_record().expect("mouse").device_key();
    install(state, cx);
    let ratchet = status(SmartShiftMode::Ratchet);
    let route = answer_smartshift_read(&mut receiver, ratchet);
    cx.run_until_parked();
    assert_eq!(smartshift_load(cx, &key), Load::Ready(Arc::new(ratchet)));

    cx.update(|cx| {
        AppState::update(cx, |state, _| {
            let mut switched = direct_inventory(unit_id);
            switched.paired[0].settings_revision = 1;
            let _ = state.refresh_inventories(&[switched], &[], &resolver, &[]);
        });
    });
    cx.run_until_parked();

    let freespin = status(SmartShiftMode::Free);
    assert_eq!(answer_smartshift_read(&mut receiver, freespin), route);
    cx.run_until_parked();
    assert_eq!(smartshift_load(cx, &key), Load::Ready(Arc::new(freespin)));
}

/// The mouse can change its mode while a SmartShift read is still out. That
/// read may carry the old mode, so the change starts a new read instead of
/// waiting for it.
#[gpui::test]
fn a_mode_change_during_a_read_starts_a_new_read(cx: &mut gpui::TestAppContext) {
    let unit_id = UnitId::new([0xa3, 0x93, 0xca, 0xe0]);
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[direct_inventory(unit_id)],
        ..Sources::in_memory(Config::default(), &resolver, commands)
    });
    let key = state.current_record().expect("mouse").device_key();
    install(state, cx);
    let [first_read] = <[ReadSmartShift; 1]>::try_from(smartshift_reads(&mut receiver))
        .unwrap_or_else(|_| panic!("the state asked the mouse once"));

    cx.update(|cx| {
        AppState::update(cx, |state, _| {
            let mut switched = direct_inventory(unit_id);
            switched.paired[0].settings_revision = 1;
            let _ = state.refresh_inventories(&[switched], &[], &resolver, &[]);
        });
    });
    cx.run_until_parked();

    let freespin = status(SmartShiftMode::Free);
    assert_eq!(
        answer_smartshift_read(&mut receiver, freespin),
        first_read.route
    );
    cx.run_until_parked();
    let _ = first_read.reply.send(Ok(status(SmartShiftMode::Ratchet)));
    cx.run_until_parked();
    assert_eq!(smartshift_load(cx, &key), Load::Ready(Arc::new(freespin)));
}
