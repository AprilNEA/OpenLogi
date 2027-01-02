//! `resolve_dpi`'s precedence — a live read beats the persisted config value,
//! which beats the hardcoded default — plus the `AppState`-level wiring that
//! feeds it the configured value, and the DPI write: the editor saves a value
//! only after the mouse took it. Only a device with adjustable DPI is read.

use super::fn_lock::{drain, keyboard_inventory};
use super::install as install_reads;
use super::*;
use crate::services::ipc::{Command, ReadDpi, SetDpi};
use crate::state::{DEFAULT_DPI, DpiLoad};

fn ready(dpi: Dpi) -> DpiLoad {
    Load::Ready(std::sync::Arc::new(DpiInfo {
        current: dpi,
        capabilities: DpiCapabilities::new(vec![dpi.into_inner()]).expect("valid DPI list"),
    }))
}

#[test]
fn a_ready_live_read_wins_over_a_different_configured_value() {
    assert_eq!(
        resolve_dpi(Some(&ready(Dpi::new(1200))), Some(Dpi::new(400))),
        Dpi::new(1200),
        "the sensor's real value must win — firmware can clamp or reject a \
         requested DPI, so the live read is the only source of truth once \
         it lands"
    );
}

#[test]
fn the_configured_value_is_used_while_the_live_read_is_pending() {
    for pending in [Load::Unknown, Load::Loading] {
        assert_eq!(
            resolve_dpi(Some(&pending), Some(Dpi::new(400))),
            Dpi::new(400)
        );
    }
    assert_eq!(resolve_dpi(None, Some(Dpi::new(400))), Dpi::new(400));
}

#[test]
fn the_configured_value_is_used_when_the_live_read_failed() {
    let failed = Load::Failed(WriteError::AgentUnavailable);
    assert_eq!(
        resolve_dpi(Some(&failed), Some(Dpi::new(400))),
        Dpi::new(400)
    );
}

#[test]
fn the_hardcoded_default_is_used_with_neither_a_live_read_nor_a_configured_value() {
    assert_eq!(resolve_dpi(None, None), DEFAULT_DPI);
    assert_eq!(resolve_dpi(Some(&Load::Unknown), None), DEFAULT_DPI);
}

#[test]
fn the_persisted_config_value_is_shown_before_the_live_read_resolves() {
    let mut state = state_with_a_known_mouse();
    state.config.edit(|config| {
        config.edit_device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY), |device| {
            device.dpi = Some(Dpi::new(400));
        });
    });

    assert_eq!(
        state.dpi_for_current(),
        Dpi::new(400),
        "the value the user configured must be shown while the agent's live \
         DPI read is still pending, not an unrelated hardcoded default"
    );
}

#[test]
fn the_hardcoded_default_is_shown_with_neither_a_live_read_nor_a_configured_value() {
    let state = state_with_a_known_mouse();

    assert_eq!(state.dpi_for_current(), DEFAULT_DPI);
}

const SAVED: Dpi = Dpi::new(800);

fn mouse_with_a_saved_dpi() -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY), |device| {
        device.dpi = Some(SAVED);
    });
    let (state, mut receiver) =
        state_with_inventory(config, &[direct_inventory([0xa3, 0x93, 0xca, 0xe0].into())]);
    drain(&mut receiver);
    (state, receiver)
}

/// No config reload is sent: the config is not touched yet. Reads of other
/// settings may still be in flight and are dropped.
fn commit(
    state: &mut AppState,
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    dpi: Dpi,
) -> crate::state::WriteId {
    let record = state.current_record().expect("the mouse is selected");
    let key = record.device_key();
    let route = record.route.clone().expect("a direct route");

    let events = state.commit_dpi(dpi);

    assert_eq!(events, [StateEvent::DpiChanged(key.clone())]);
    let commands: Vec<Command> = drain(receiver)
        .into_iter()
        .filter(|command| matches!(command, Command::SetDpi(_) | Command::ReloadConfig(_)))
        .collect();
    let [
        Command::SetDpi(SetDpi {
            route: written_route,
            dpi: written,
            key: written_key,
            write,
        }),
    ] = commands.as_slice()
    else {
        panic!("expected one DPI write and no config reload");
    };
    assert_eq!(*written_route, route);
    assert_eq!(*written, dpi);
    assert_eq!(*written_key, key);
    *write
}

fn mouse_key(state: &AppState) -> ConfigKey {
    state
        .current_record()
        .expect("the mouse is selected")
        .device_key()
}

#[test]
fn a_commit_writes_the_mouse_and_saves_nothing_before_it_answers() {
    let (mut state, mut receiver) = mouse_with_a_saved_dpi();

    commit(&mut state, &mut receiver, Dpi::new(1600));

    assert_eq!(state.dpi(), Dpi::new(1600), "the editor shows the request");
    assert_eq!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .dpi,
        Some(SAVED)
    );
}

#[test]
fn a_dpi_the_mouse_took_is_saved_and_the_agent_reloads() {
    let (mut state, mut receiver) = mouse_with_a_saved_dpi();
    let key = mouse_key(&state);
    let route = state.current_record().unwrap().route_key.clone();
    state.config.edit(|config| {
        config.edit_device(&key, |device| {
            device.links.get_mut(&route).unwrap().overrides.dpi = Some(Dpi::new(400));
        });
    });
    let write = commit(&mut state, &mut receiver, Dpi::new(1600));

    let events = state.apply_dpi_written(&key, write, Dpi::new(1600), Ok(()));

    assert_eq!(events, [StateEvent::DpiChanged(key.clone())]);
    assert_eq!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .dpi,
        Some(Dpi::new(1600))
    );
    assert_eq!(
        state.config.device(&key).effective_dpi(&route),
        Some(Dpi::new(1600))
    );
    assert_eq!(state.dpi(), Dpi::new(1600));
    assert!(matches!(
        drain(&mut receiver).as_slice(),
        [Command::ReloadConfig(_)]
    ));
}

/// The audit case: the mouse acknowledged the write but reads back another DPI.
#[test]
fn a_dpi_the_mouse_did_not_apply_is_not_saved() {
    let (mut state, mut receiver) = mouse_with_a_saved_dpi();
    let key = mouse_key(&state);
    let requested = Dpi::new(1600);
    let actual = Dpi::new(1200);
    let write = commit(&mut state, &mut receiver, requested);

    let _ = state.apply_dpi_written(
        &key,
        write,
        requested,
        Err(WriteError::DpiNotApplied { requested, actual }),
    );

    assert_ne!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .dpi,
        Some(requested)
    );
    assert_eq!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .dpi,
        Some(SAVED)
    );
    assert_eq!(
        state.dpi(),
        actual,
        "the editor shows what the mouse runs at"
    );
    assert!(drain(&mut receiver).is_empty(), "no config reload");
}

#[test]
fn a_dpi_the_mouse_refused_is_not_saved() {
    let (mut state, mut receiver) = mouse_with_a_saved_dpi();
    let key = mouse_key(&state);
    let requested = Dpi::new(1650);
    let write = commit(&mut state, &mut receiver, requested);

    let _ = state.apply_dpi_written(
        &key,
        write,
        requested,
        Err(WriteError::DpiUnsupported { requested }),
    );

    assert_eq!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .dpi,
        Some(SAVED)
    );
    assert_eq!(
        state.dpi(),
        SAVED,
        "nothing was written, so the mouse keeps its DPI"
    );
    assert!(drain(&mut receiver).is_empty());
}

#[test]
fn a_write_that_did_not_reach_the_mouse_is_not_saved() {
    let (mut state, mut receiver) = mouse_with_a_saved_dpi();
    let key = mouse_key(&state);
    let write = commit(&mut state, &mut receiver, Dpi::new(1600));

    let _ = state.apply_dpi_written(
        &key,
        write,
        Dpi::new(1600),
        Err(WriteError::DeviceUnreachable { index: 0xff }),
    );

    assert_eq!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .dpi,
        Some(SAVED)
    );
    assert_eq!(state.dpi(), SAVED);
}

#[test]
fn an_older_answer_leaves_the_newer_request_on_screen() {
    let (mut state, mut receiver) = mouse_with_a_saved_dpi();
    let key = mouse_key(&state);
    let first = commit(&mut state, &mut receiver, Dpi::new(1600));
    let second = commit(&mut state, &mut receiver, Dpi::new(2400));
    assert_ne!(first, second);

    let _ = state.apply_dpi_written(&key, first, Dpi::new(1600), Ok(()));

    assert_eq!(state.dpi(), Dpi::new(2400));
    assert_eq!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .dpi,
        Some(Dpi::new(1600))
    );

    let _ = state.apply_dpi_written(
        &key,
        second,
        Dpi::new(2400),
        Err(WriteError::DpiUnsupported {
            requested: Dpi::new(2400),
        }),
    );

    assert_eq!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .dpi,
        Some(Dpi::new(1600)),
        "the mouse took the first write and refused the second"
    );
    assert_eq!(state.dpi(), Dpi::new(1600));
}

#[test]
fn a_late_older_answer_cannot_replace_a_newer_saved_dpi() {
    let (mut state, mut receiver) = mouse_with_a_saved_dpi();
    let key = mouse_key(&state);
    let first = commit(&mut state, &mut receiver, Dpi::new(1600));
    let second = commit(&mut state, &mut receiver, Dpi::new(2400));
    let _ = state.apply_dpi_written(&key, second, Dpi::new(2400), Ok(()));
    let _ = state.apply_dpi_written(&key, first, Dpi::new(1600), Ok(()));
    assert_eq!(
        state
            .config
            .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
            .dpi,
        Some(Dpi::new(2400))
    );
    assert_eq!(state.dpi(), Dpi::new(2400));
}

fn answer_dpi_read(
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    current: Dpi,
    supported: &[u16],
) -> DeviceRoute {
    let mut answered = None;
    for command in drain(receiver) {
        if let Command::ReadDpi(ReadDpi { route, reply }) = command {
            assert!(answered.is_none(), "one DPI read at a time");
            let _ = reply.send(Ok(DpiInfo {
                current,
                capabilities: DpiCapabilities::new(supported.to_vec()).expect("valid DPI list"),
            }));
            answered = Some(route);
        }
    }
    answered.expect("the state asked the mouse for its DPI")
}

fn install(
    state: AppState,
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    cx: &mut gpui::TestAppContext,
) -> DeviceRoute {
    install_reads(state, cx);
    let route = answer_dpi_read(receiver, SAVED, &[800, 1200, 1600]);
    cx.run_until_parked();
    route
}

fn commit_and_answer(
    cx: &mut gpui::TestAppContext,
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    dpi: Dpi,
    result: Result<(), WriteError>,
) -> Option<Dpi> {
    let write = cx.update(|cx| AppState::update(cx, |state, _| commit(state, receiver, dpi)));
    cx.update(|cx| {
        AppState::update(cx, |state, _| {
            let key = mouse_key(state);
            let _ = state.apply_dpi_written(&key, write, dpi, result);
        });
    });
    cx.run_until_parked();
    reading(cx)
}

fn reading(cx: &gpui::TestAppContext) -> Option<Dpi> {
    cx.read(|cx| {
        let state = AppState::try_read(cx).expect("state installed");
        match state.dpi_load_for(&mouse_key(state)) {
            Load::Ready(info) => Some(info.current),
            _ => None,
        }
    })
}

fn shown_and_saved(cx: &gpui::TestAppContext) -> (Dpi, Dpi, Option<Dpi>) {
    cx.read(|cx| {
        let state = AppState::try_read(cx).expect("state installed");
        (
            state.dpi(),
            state.dpi_for_current(),
            state
                .config
                .device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY))
                .dpi,
        )
    })
}

#[gpui::test]
fn a_dpi_the_mouse_took_becomes_its_reading(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = mouse_with_a_saved_dpi();
    install(state, &mut receiver, cx);

    let reading = commit_and_answer(cx, &mut receiver, Dpi::new(1600), Ok(()));

    assert_eq!(reading, Some(Dpi::new(1600)));
    assert_eq!(
        shown_and_saved(cx),
        (Dpi::new(1600), Dpi::new(1600), Some(Dpi::new(1600))),
        "a later device switch seeds the editor with the new DPI"
    );
}

#[gpui::test]
fn a_dpi_the_mouse_did_not_apply_leaves_its_actual_dpi_everywhere(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = mouse_with_a_saved_dpi();
    install(state, &mut receiver, cx);
    let requested = Dpi::new(1600);
    let actual = Dpi::new(1200);

    let reading = commit_and_answer(
        cx,
        &mut receiver,
        requested,
        Err(WriteError::DpiNotApplied { requested, actual }),
    );

    assert_eq!(reading, Some(actual));
    assert_eq!(shown_and_saved(cx), (actual, actual, Some(SAVED)));
}

#[gpui::test]
fn a_write_that_did_not_reach_the_mouse_reads_it_again(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = mouse_with_a_saved_dpi();
    let route = install(state, &mut receiver, cx);

    let reading = commit_and_answer(
        cx,
        &mut receiver,
        Dpi::new(1600),
        Err(WriteError::DeviceUnreachable { index: 0xff }),
    );

    assert_eq!(reading, Some(SAVED), "the last reading stands meanwhile");
    assert_eq!(shown_and_saved(cx), (SAVED, SAVED, Some(SAVED)));
    // The write may have landed after all.
    assert_eq!(
        answer_dpi_read(&mut receiver, Dpi::new(1600), &[800, 1200, 1600]),
        route
    );
    cx.run_until_parked();
    assert_eq!(
        shown_and_saved(cx),
        (Dpi::new(1600), Dpi::new(1600), Some(SAVED))
    );
}

fn selected(
    inventory: DeviceInventory,
) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[inventory],
        ..Sources::in_memory(Config::default(), &resolver, commands)
    });
    drain(&mut receiver);
    assert!(
        state
            .current_record()
            .is_some_and(|record| record.route.is_some()),
        "the device is selected and has a route to read it on"
    );
    (state, receiver)
}

fn dpi_read_on_install(
    state: AppState,
    mut receiver: tokio::sync::mpsc::UnboundedReceiver<Command>,
    cx: &mut gpui::TestAppContext,
) -> (bool, DpiLoad) {
    let key = state.current_record().expect("selected").device_key();
    install_reads(state, cx);
    let asked = drain(&mut receiver)
        .iter()
        .any(|command| matches!(command, Command::ReadDpi(_)));
    let load = cx.read(|cx| {
        AppState::try_read(cx)
            .expect("state installed")
            .dpi_load_for(&key)
    });
    (asked, load)
}

/// #2318: a keyboard has no DPI. Asking an offline one for it failed after
/// its retries, and the diagnostics report printed "DPI: read failed".
#[gpui::test]
fn a_keyboard_is_not_asked_for_its_dpi(cx: &mut gpui::TestAppContext) {
    let mut unprobed_offline = keyboard_inventory(false);
    unprobed_offline.paired[0].capabilities = None;
    unprobed_offline.paired[0].online = false;
    for inventory in [keyboard_inventory(false), unprobed_offline] {
        let (state, receiver) = selected(inventory);
        assert!(!state.current_dpi_supported());

        assert_eq!(
            dpi_read_on_install(state, receiver, cx),
            (false, DpiLoad::Unknown)
        );
    }
}

#[gpui::test]
fn an_unprobed_mouse_is_asked_for_its_dpi(cx: &mut gpui::TestAppContext) {
    let mut inventory = direct_inventory([0xa3, 0x93, 0xca, 0xe0].into());
    inventory.paired[0].capabilities = None;
    let (state, receiver) = selected(inventory);
    assert!(state.current_dpi_supported());

    assert_eq!(
        dpi_read_on_install(state, receiver, cx),
        (true, DpiLoad::Loading)
    );
}

/// A probed mouse without `0x2201` / `0x2202` can still have a Pointer tab for
/// its wheel. Its card says it has no adjustable DPI instead of reading
/// forever.
#[gpui::test]
fn a_probed_mouse_without_adjustable_dpi_is_not_read(cx: &mut gpui::TestAppContext) {
    assert!(state_with_a_known_mouse().current_dpi_supported());
    let mut inventory = direct_inventory([0xa3, 0x93, 0xca, 0xe0].into());
    inventory.paired[0].capabilities = Some(Capabilities::from_feature_ids(&[0x1b04, 0x2121]));
    let (state, receiver) = selected(inventory);
    assert!(!state.current_dpi_supported());

    assert_eq!(
        dpi_read_on_install(state, receiver, cx),
        (false, DpiLoad::Unknown)
    );
}

#[gpui::test]
fn device_changes_fence_pending_dpi_and_rate_reads_and_receipts(cx: &mut gpui::TestAppContext) {
    use openlogi_core::hid::{ReportRate, ReportRateInfo};
    let mut inventory = direct_inventory([0xa3, 0x93, 0xca, 0xe0].into());
    inventory.paired[0]
        .capabilities
        .as_mut()
        .unwrap()
        .report_rate = true;
    let (state, mut receiver) = state_with_inventory(Config::default(), &[inventory.clone()]);
    let key = mouse_key(&state);
    let route = state.current_record().unwrap().route.clone().unwrap();
    install_reads(state, cx);
    let take = |receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>| {
        let (mut dpi, mut rate) = (None, None);
        for command in drain(receiver) {
            match command {
                Command::ReadDpi(read) => dpi = Some(read),
                Command::ReadReportRate(read) => rate = Some(read),
                _ => {}
            }
        }
        (dpi.expect("DPI read"), rate.expect("report-rate read"))
    };
    let dpi = |current| DpiInfo {
        current: Dpi::new(current),
        capabilities: DpiCapabilities::new(vec![800, 1600, 3200]).unwrap(),
    };
    let rate = |current| ReportRateInfo {
        current: ReportRate::new(current),
        supported: [125, 500, 1000].map(ReportRate::new).to_vec(),
    };
    let (old_dpi, old_rate) = take(&mut receiver);
    inventory.paired[0].settings_revision = 1;
    cx.update(|cx| {
        AppState::apply(cx, |state| {
            state.refresh_inventories(&[inventory.clone()], &[], &AssetResolver::new(), &[])
        });
    });
    cx.run_until_parked();
    let (fresh_dpi, fresh_rate) = take(&mut receiver);
    fresh_dpi.reply.send(Ok(dpi(3200))).unwrap();
    fresh_rate.reply.send(Ok(rate(1000))).unwrap();
    let _ = old_dpi.reply.send(Ok(dpi(800)));
    let _ = old_rate.reply.send(Ok(rate(125)));
    cx.run_until_parked();
    cx.read(|cx| {
        let state = AppState::try_read(cx).unwrap();
        assert_eq!(state.dpi(), Dpi::new(3200));
        assert_eq!(
            state.current_report_rate_load(),
            Load::Ready(Arc::new(rate(1000)))
        );
    });

    cx.update(|cx| {
        AppState::apply(cx, |state| state.commit_dpi(Dpi::new(1600)));
        AppState::apply(cx, |state| {
            state.write_report_rate(ReportRate::new(500), rate(500).supported)
        });
    });
    let (mut dpi_write, mut rate_write) = (None, None);
    for command in drain(&mut receiver) {
        match command {
            Command::SetDpi(write) => dpi_write = Some(write.write),
            Command::SetReportRate(write) => rate_write = Some(write.write),
            _ => {}
        }
    }
    inventory.paired[0].settings_revision = 2;
    cx.update(|cx| {
        AppState::apply(cx, |state| {
            state.refresh_inventories(&[inventory.clone()], &[], &AssetResolver::new(), &[])
        });
    });
    cx.run_until_parked();
    let (fresh_dpi, fresh_rate) = take(&mut receiver);
    fresh_dpi.reply.send(Ok(dpi(800))).unwrap();
    fresh_rate.reply.send(Ok(rate(125))).unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        AppState::apply(cx, |state| {
            state.apply_dpi_written(&key, dpi_write.unwrap(), Dpi::new(1600), Ok(()))
        });
        AppState::apply(cx, |state| {
            state.apply_report_rate_written(&key, &route, rate_write.unwrap(), Ok(rate(500)))
        });
    });
    cx.run_until_parked();
    let (fresh_dpi, fresh_rate) = take(&mut receiver);
    fresh_dpi.reply.send(Ok(dpi(800))).unwrap();
    fresh_rate.reply.send(Ok(rate(125))).unwrap();
    cx.run_until_parked();
    cx.read(|cx| {
        let state = AppState::try_read(cx).unwrap();
        assert_eq!(state.dpi(), Dpi::new(800));
        assert_eq!(
            state.current_report_rate_load(),
            Load::Ready(Arc::new(rate(125)))
        );
    });
}

#[gpui::test]
fn a_mouse_reconnecting_on_the_same_route_reloads_its_dpi(cx: &mut gpui::TestAppContext) {
    let mut inventory = direct_inventory([0xa3, 0x93, 0xca, 0xe0].into());
    let (state, mut receiver) = state_with_inventory(Config::default(), &[inventory.clone()]);
    install_reads(state, cx);
    answer_dpi_read(&mut receiver, Dpi::new(3200), &[800, 1600, 3200]);
    cx.run_until_parked();
    for online in [false, true] {
        inventory.paired[0].online = online;
        cx.update(|cx| {
            AppState::apply(cx, |state| {
                state.refresh_inventories(&[inventory.clone()], &[], &AssetResolver::new(), &[])
            });
        });
        cx.run_until_parked();
    }
    answer_dpi_read(&mut receiver, Dpi::new(1600), &[800, 1600, 3200]);
    cx.run_until_parked();
    cx.read(|cx| {
        let state = AppState::try_read(cx).unwrap();
        assert_eq!(state.dpi(), Dpi::new(1600));
    });
}
