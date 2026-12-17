//! The 10-band EQ: config-authoritative like keyboard lighting, so a commit
//! always saves, and sends when the headset is reachable right now. An
//! offline headset gets the saved curve from the agent's reconnect reapply.

use super::fn_lock::drain;
use super::*;
use crate::services::ipc::{Command, SetEq};
use openlogi_core::device::HeadsetCapabilities;
use openlogi_core::hid::{EqBands, EqGainSteps};

/// A G PRO X3 LIGHTSPEED behind its Centurion dongle: an EQ control, or
/// none.
fn pro_x3(eq: bool) -> StandaloneDevice {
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
            eq,
            ..HeadsetCapabilities::default()
        }),
        battery: None,
        mic_mute_status: None,
        hardware_version: None,
        driver_id: "logitech-gaming-headset".into(),
        registry_model_id: Some("0b45".into()),
    }
}

fn headset_state(eq: bool) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let resolver = AssetResolver::new();
    let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        standalone: &[pro_x3(eq)],
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });
    (state, receiver)
}

/// The one [`SetEq`] among `commands`, or panics if there is not exactly
/// one. `commit_eq` always persists first (see [`AppState::persist_and_reload`],
/// private to this crate), so every commit also carries a `ReloadConfig`
/// — this pulls out just the write to assert on.
fn only_eq_write(commands: &[Command]) -> &SetEq {
    let writes: Vec<_> = commands
        .iter()
        .filter_map(|command| match command {
            Command::SetEq(write) => Some(write),
            _ => None,
        })
        .collect();
    let [write] = writes.as_slice() else {
        panic!("expected exactly one EQ push, found {}", writes.len());
    };
    write
}

#[test]
fn a_commit_saves_and_sends_the_whole_curve() {
    let (mut state, mut receiver) = headset_state(true);
    drain(&mut receiver);
    let record = state.current_record().expect("the headset is selected");
    let key = record.device_key();
    let route = record.route.clone().expect("a direct route");
    assert_eq!(state.eq(), EqBands::default(), "nothing saved yet");

    let curve = EqBands::default().with_band(5, EqGainSteps::MAX);
    let events = state.commit_eq(curve);

    assert_eq!(events, [StateEvent::EqChanged(key)]);
    assert_eq!(state.eq(), curve, "the new curve reads back at once");
    let commands = drain(&mut receiver);
    let written = only_eq_write(&commands);
    assert_eq!(written.route, route);
    assert_eq!(written.eq, curve);
}

/// A headset asleep behind its dongle keeps the dongle's route, but a push
/// would only fail as offline: the curve is saved, and the agent's
/// reconnect reapply is what lands it.
#[test]
fn an_offline_headset_saves_the_curve_without_a_push() {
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
    assert!(state.current_eq_supported());

    let curve = EqBands::default().with_band(9, EqGainSteps::MAX);
    let _ = state.commit_eq(curve);

    assert_eq!(state.eq(), curve, "the curve is saved for the reapply");
    let commands = drain(&mut receiver);
    assert!(
        !commands
            .iter()
            .any(|command| matches!(command, Command::SetEq(_))),
        "an offline headset is not pushed"
    );
}

/// A dongle with no serial number gets a transient key, so nothing is
/// saved. The curve this session pushed still reads back, so the sliders
/// stay where they were released and a second band's edit keeps the first.
#[test]
fn a_serial_less_dongle_keeps_its_curve_for_the_session() {
    let mut headset = pro_x3(true);
    headset.address.identity = "id:node-7".into();
    headset.serial_number = None;
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        standalone: &[headset],
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });
    drain(&mut receiver);
    let record = state.current_record().expect("the headset is selected");
    assert!(
        record.persistent_config_key().is_none(),
        "a serial-less dongle is transient"
    );

    let first = state.eq().with_band(1, EqGainSteps::MAX);
    let _ = state.commit_eq(first);
    assert_eq!(state.eq(), first, "the released band stays put");
    let both = state.eq().with_band(2, EqGainSteps::MIN);
    let _ = state.commit_eq(both);

    assert_eq!(state.eq(), both);
    let commands = drain(&mut receiver);
    let pushed: Vec<_> = commands
        .iter()
        .filter_map(|command| match command {
            Command::SetEq(write) => Some(write.eq),
            _ => None,
        })
        .collect();
    assert_eq!(
        pushed,
        [first, both],
        "the second push keeps the first band"
    );
}

/// A serial-less headset has no saved curve for the agent to replay, so a
/// curve chosen while it was offline would otherwise never reach it — and the
/// sliders would show an edit the headset never got. Coming back online sends
/// the session's curve; staying online, or reconnecting with nothing chosen,
/// sends nothing.
#[test]
fn a_serial_less_headset_gets_its_session_curve_when_it_comes_back() {
    let mut asleep = pro_x3(true);
    asleep.address.identity = "id:node-9".into();
    asleep.serial_number = None;
    asleep.online = false;
    let mut awake = asleep.clone();
    awake.online = true;
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        standalone: &[asleep.clone()],
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });
    drain(&mut receiver);
    let route = state
        .current_record()
        .and_then(|record| record.route.clone())
        .expect("the dongle keeps its route");

    let curve = EqBands::default().with_band(3, EqGainSteps::MAX);
    let _ = state.commit_eq(curve);
    assert!(
        !drain(&mut receiver)
            .iter()
            .any(|command| matches!(command, Command::SetEq(_))),
        "an offline headset is not pushed"
    );

    let _ = state.refresh_inventories(&[], &[awake.clone()], &resolver, &[]);
    let commands = drain(&mut receiver);
    let written = only_eq_write(&commands);
    assert_eq!(written.route, route);
    assert_eq!(
        written.eq, curve,
        "the curve chosen offline lands on reconnect"
    );

    let _ = state.refresh_inventories(&[], &[awake], &resolver, &[]);
    assert!(
        !drain(&mut receiver)
            .iter()
            .any(|command| matches!(command, Command::SetEq(_))),
        "a headset that stayed online is not pushed again"
    );
}

/// Saved EQ presets are global config, not device state: they persist (and
/// read back) with no device selected at all, unlike `commit_eq`.
#[test]
fn saved_presets_are_global_not_per_device() {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources::in_memory(Config::ephemeral(), &resolver, commands));
    assert!(state.custom_eq_presets().is_empty());

    let curve = EqBands::default().with_band(3, EqGainSteps::MIN);
    let events = state.save_eq_preset("My Curve".to_string(), curve);

    assert_eq!(events, [StateEvent::SettingsChanged]);
    assert_eq!(state.custom_eq_presets().get("My Curve"), Some(&curve));
}

#[test]
fn saving_the_same_name_replaces_the_preset() {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources::in_memory(Config::ephemeral(), &resolver, commands));

    let _ = state.save_eq_preset("Curve".to_string(), EqBands::default());
    let replacement = EqBands::default().with_band(0, EqGainSteps::MAX);
    let _ = state.save_eq_preset("Curve".to_string(), replacement);

    assert_eq!(
        state.custom_eq_presets().len(),
        1,
        "replaced, not duplicated"
    );
    assert_eq!(state.custom_eq_presets().get("Curve"), Some(&replacement));
}

#[test]
fn deleting_an_unknown_preset_is_a_no_op() {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources::in_memory(Config::ephemeral(), &resolver, commands));

    let events = state.delete_eq_preset("nothing saved yet");
    assert_eq!(events, [StateEvent::SettingsChanged]);

    let _ = state.save_eq_preset("Curve".to_string(), EqBands::default());
    let events = state.delete_eq_preset("Curve");
    assert_eq!(events, [StateEvent::SettingsChanged]);
    assert!(state.custom_eq_presets().get("Curve").is_none());
}
