//! Inactive time: a release writes the standalone headset through the agent,
//! nothing is saved, and the slider shows the headset's own reading.

use super::fn_lock::drain;
use super::pointer_speed::install;
use super::*;
use crate::services::ipc::{Command, ReadInactiveTime, SetInactiveTime};
use crate::state::InactiveTimeLoad;
use openlogi_core::device::HeadsetCapabilities;

/// A G PRO X3 LIGHTSPEED behind its Centurion dongle: an inactive-time
/// control, or none.
fn pro_x3(inactive_time: bool) -> StandaloneDevice {
    StandaloneDevice {
        address: RawDeviceAddress {
            vendor_id: 0x046d,
            product_id: 0x0b45,
            usage_page: 0xffa0,
            usage_id: 0x0001,
            identity: "serial:pro-x3".into(),
        },
        display_name: "G PRO X3 LIGHTSPEED Gaming Headset".into(),
        manufacturer: Some("Logitech".into()),
        serial_number: Some("pro-x3".into()),
        unit_id: [0; 4],
        kind: DeviceKind::Headset,
        online: true,
        capabilities: None,
        light_capabilities: None,
        headset_capabilities: Some(HeadsetCapabilities {
            inactive_time,
            ..HeadsetCapabilities::default()
        }),
        battery: None,
        mic_mute_status: None,
        hardware_version: None,
        driver_id: "logitech-gaming-headset".into(),
        registry_model_id: Some("0b45".into()),
    }
}

fn headset_state(inactive_time: bool) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let resolver = AssetResolver::new();
    let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        standalone: &[pro_x3(inactive_time)],
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });
    (state, receiver)
}

/// Answer the inactive-time read the state has queued, returning the route it
/// was asked on. Every other read is left unanswered.
fn answer_read(
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    minutes: u8,
) -> DeviceRoute {
    let mut answered = None;
    for command in drain(receiver) {
        if let Command::ReadInactiveTime(ReadInactiveTime { route, reply }) = command {
            assert!(answered.is_none(), "one inactive-time read at a time");
            let _ = reply.send(Ok(minutes));
            answered = Some(route);
        }
    }
    answered.expect("the state asked the headset for its inactive time")
}

fn current_load(cx: &gpui::TestAppContext) -> InactiveTimeLoad {
    cx.read(|cx| {
        AppState::try_read(cx)
            .expect("state installed")
            .current_inactive_time_load()
    })
}

#[test]
fn a_release_writes_the_headset_and_saves_nothing() {
    let (mut state, mut receiver) = headset_state(true);
    drain(&mut receiver);
    let record = state.current_record().expect("the headset is selected");
    let key = record.device_key();
    let route = record.route.clone().expect("a direct route");

    let events = state.commit_inactive_time(30);

    assert_eq!(events, [StateEvent::InactiveTimeChanged(key.clone())]);
    let commands = drain(&mut receiver);
    let [
        Command::SetInactiveTime(SetInactiveTime {
            route: written_route,
            minutes: written,
            key: written_key,
        }),
    ] = commands.as_slice()
    else {
        panic!(
            "expected one inactive-time write and no config reload: the headset keeps the minutes"
        );
    };
    assert_eq!(*written_route, route);
    assert_eq!(*written, 30);
    assert_eq!(*written_key, key);
}

#[test]
fn a_release_is_inert_on_a_device_without_inactive_time() {
    let (mut state, mut receiver) = headset_state(false);
    drain(&mut receiver);
    assert!(!state.current_inactive_time_supported());

    let _ = state.commit_inactive_time(30);

    assert!(drain(&mut receiver).is_empty());
}

/// A wireless headset that is switched off keeps its dongle's route: the
/// slider hides and a release writes nothing.
#[test]
fn an_offline_headset_is_not_written() {
    let mut headset = pro_x3(true);
    headset.online = false;
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        standalone: &[headset],
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });
    drain(&mut receiver);
    let record = state.current_record().expect("the headset is selected");
    assert!(!record.is_online() && record.route.is_some());
    assert!(state.current_inactive_time_supported());
    assert_eq!(state.current_inactive_time_route(), None);

    let _ = state.commit_inactive_time(30);

    assert!(drain(&mut receiver).is_empty());
}

#[gpui::test]
fn the_reading_lands_and_a_refusal_reads_the_headset_again(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = headset_state(true);
    let key = state.current_record().expect("headset").device_key();
    install(state, cx);
    let route = answer_read(&mut receiver, 30);
    cx.run_until_parked();
    assert_eq!(current_load(cx), Load::Ready(Arc::new(30u8)));

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_inactive_time_written(&key, Ok(20))
        })
    });
    assert_eq!(events, [StateEvent::InactiveTimeChanged(key.clone())]);
    assert_eq!(current_load(cx), Load::Ready(Arc::new(20u8)));

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_inactive_time_written(&key, Err(WriteError::AgentUnavailable))
        })
    });
    assert_eq!(events, [StateEvent::InactiveTimeChanged(key)]);
    cx.run_until_parked();
    assert_eq!(
        answer_read(&mut receiver, 20),
        route,
        "the refusal sends the read back to the headset"
    );
    cx.run_until_parked();
    assert_eq!(current_load(cx), Load::Ready(Arc::new(20u8)));
}
