//! USB microphones: their device records, the controls the panel reads, and
//! the writes it sends.

use openlogi_core::microphone::{
    GainStage, Microphone, MicrophoneChange, MicrophoneControls, MicrophoneError, MilliDecibels,
};

use super::*;
use crate::services::ipc::Command;
use crate::state::WriteId;

fn yeti(muted: bool) -> Microphone {
    Microphone {
        id: "yeti-1".into(),
        vendor_id: 0x046d,
        product_id: 0x0ab7,
        name: "Yeti".into(),
        registry_model_id: Some("0ab7".into()),
        controls: MicrophoneControls {
            gain: Some(GainStage {
                level: MilliDecibels::new(12_000),
                min: MilliDecibels::new(-12_000),
                max: MilliDecibels::new(21_000),
            }),
            muted: Some(muted),
            ..MicrophoneControls::default()
        },
    }
}

fn snapshot(microphones: Vec<Microphone>) -> AgentSnapshot {
    AgentSnapshot {
        status: AgentStatus {
            accessibility_granted: true,
            hook_installed: true,
            launch_at_login: false,
            inventory: InventoryHealth::Ready,
            protocol_version: PROTOCOL_VERSION,
            agent_version: "microphone-test".to_string(),
            input_monitoring_granted: true,
            hid_open_failures: false,
            secure_input: openlogi_ipc::SecureInput::Off,
            virtual_keyboard: openlogi_ipc::VirtualKeyboardStatus::Unsupported,
        },
        inventory: Vec::new(),
        standalone: Vec::new(),
        camera_active: false,
        pairing: None,
        foreground: ForegroundApps::default(),
        lights: Vec::new(),
        flow: openlogi_ipc::FlowStatus::default(),
        config_revision: openlogi_core::config::ConfigRevision::default(),
        microphones,
    }
}

fn with_inventory(inventory: InventoryHealth, microphones: Vec<Microphone>) -> AgentSnapshot {
    let mut snapshot = snapshot(microphones);
    snapshot.status.inventory = inventory;
    snapshot
}

fn microphone_state() -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    state_over(Config::ephemeral())
}

fn state_over(config: Config) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources::in_memory(config, &AssetResolver::new(), tx));
    (state, rx)
}

/// The id of [`blue_yeti_state`]'s microphone.
pub(crate) const BLUE_YETI_ID: &str = "yeti-1";

/// A Blue Yeti with every control macOS publishes for it, selected in an app
/// over `config`. Each level has a range of its own.
pub(crate) fn blue_yeti_state(
    config: Config,
) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let gain_stage = |level, min, max| {
        let [level, min, max] = [level, min, max].map(MilliDecibels::new);
        Some(GainStage { level, min, max })
    };
    let mut microphone = yeti(false);
    microphone.controls = MicrophoneControls {
        gain: gain_stage(12_000, -12_000, 21_000),
        muted: Some(false),
        headphone_volume: gain_stage(-20_000, -63_000, 0),
        headphones_muted: Some(false),
        monitoring: Some(false),
        monitoring_level: gain_stage(-20_000, -80_000, 0),
    };
    let (mut state, commands) = state_over(config);
    let _ = state.apply_agent_snapshot(&snapshot(vec![microphone]), &AssetResolver::new(), &[]);
    let _ = state.select_device(0);
    (state, commands)
}

fn microphone_record(state: &AppState) -> Option<&DeviceRecord> {
    state
        .devices
        .records
        .iter()
        .find(|record| record.kind == DeviceKind::Microphone)
}

#[test]
fn a_reported_microphone_gets_a_record_and_its_controls() {
    let (mut state, _rx) = microphone_state();

    let changes =
        state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);

    assert!(changes.events.contains(&StateEvent::HostMicrophonesChanged));
    let record = microphone_record(&state)
        .expect("microphone record")
        .clone();
    assert_eq!(record.config_key, "microphone:yeti-1");
    assert_eq!(record.display_name, "Yeti");
    assert!(
        record.route.is_none(),
        "a microphone never takes a HID++ route"
    );
    assert_eq!(state.microphone_for(&record), Some(yeti(false)));
}

#[test]
fn an_unchanged_microphone_announces_nothing() {
    let (mut state, _rx) = microphone_state();
    let _ = state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);

    let same = state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);
    let muted = state.apply_agent_snapshot(&snapshot(vec![yeti(true)]), &AssetResolver::new(), &[]);

    assert!(!same.events.contains(&StateEvent::HostMicrophonesChanged));
    assert!(muted.events.contains(&StateEvent::HostMicrophonesChanged));
}

#[test]
fn an_unplugged_microphone_loses_its_controls() {
    let (mut state, _rx) = microphone_state();
    let _ = state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);
    let record = microphone_record(&state)
        .expect("microphone record")
        .clone();

    let _ = state.apply_agent_snapshot(&snapshot(Vec::new()), &AssetResolver::new(), &[]);

    assert_eq!(state.microphone_for(&record), None);
}

/// The microphone watcher drops failed reads itself, so a list without the
/// microphone means it is gone, and no later snapshot has to follow.
#[test]
fn an_unplugged_microphone_loses_its_card() {
    for inventory in [InventoryHealth::Ready, InventoryHealth::Unavailable] {
        let (mut state, _rx) = microphone_state();
        let _ =
            state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);

        let changes = state.apply_agent_snapshot(
            &with_inventory(inventory, Vec::new()),
            &AssetResolver::new(),
            &[],
        );

        assert_eq!(microphone_record(&state), None, "{inventory:?}");
        assert!(changes.events.contains(&StateEvent::InventoryChanged));
    }
}

/// The audio stack finds microphones without HID, so a HID enumeration that
/// has not finished, or cannot, must not hide one that works.
#[test]
fn a_microphone_is_listed_while_the_hid_inventory_is_not_ready() {
    for inventory in [InventoryHealth::Scanning, InventoryHealth::Unavailable] {
        let (mut state, _rx) = microphone_state();

        let changes = state.apply_agent_snapshot(
            &with_inventory(inventory, vec![yeti(false)]),
            &AssetResolver::new(),
            &[],
        );

        let record = microphone_record(&state)
            .unwrap_or_else(|| panic!("no microphone card while {inventory:?}"))
            .clone();
        assert_eq!(state.microphone_for(&record), Some(yeti(false)));
        assert!(changes.events.contains(&StateEvent::InventoryChanged));
    }
}

/// The empty device list of an unfinished enumeration says nothing about the
/// HID devices, however many microphone changes arrive with it.
#[test]
fn a_microphone_listed_without_an_inventory_keeps_the_other_devices() {
    let (mut state, _rx) = microphone_state();
    let mut ready = snapshot(Vec::new());
    ready.inventory = vec![direct_inventory([1, 2, 3, 4])];
    let _ = state.apply_agent_snapshot(&ready, &AssetResolver::new(), &[]);
    let mouse = state.current_record().expect("mouse record").clone();

    for muted in [false, true, false, true] {
        let _ = state.apply_agent_snapshot(
            &with_inventory(InventoryHealth::Unavailable, vec![yeti(muted)]),
            &AssetResolver::new(),
            &[],
        );
    }

    assert!(microphone_record(&state).is_some());
    assert_eq!(
        state.current_record(),
        Some(&mouse),
        "the mouse stays selected, and as it was last read"
    );
}

/// A Yeti X is a microphone too, but HID finds it and the audio stack does
/// not, so a microphone list without it says nothing about it.
#[test]
fn a_hidpp_microphone_outlives_a_microphone_list_without_it() {
    let (mut state, _rx) = microphone_state();
    let mut ready = snapshot(vec![yeti(false)]);
    let mut yeti_x = direct_inventory([0x0a, 0xaf, 0x00, 0x01]);
    yeti_x.paired[0].kind = DeviceKind::Microphone;
    ready.inventory = vec![yeti_x];
    let _ = state.apply_agent_snapshot(&ready, &AssetResolver::new(), &[]);

    let _ = state.apply_agent_snapshot(
        &with_inventory(InventoryHealth::Unavailable, Vec::new()),
        &AssetResolver::new(),
        &[],
    );

    let left: Vec<_> = state
        .devices
        .records
        .iter()
        .map(|record| (record.kind, record.route.is_some()))
        .collect();
    assert_eq!(left, [(DeviceKind::Microphone, true)]);
}

/// Ask for `change` and return the number of the write it sent.
fn change(
    state: &mut AppState,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    change: MicrophoneChange,
) -> WriteId {
    let _ = state.change_microphone("yeti-1", change);
    let mut write = None;
    while let Ok(command) = rx.try_recv() {
        if let Command::SetMicrophone(request) = command {
            assert!(write.is_none(), "one change sends one write");
            write = Some(request.write);
        }
    }
    write.expect("the change was sent")
}

fn yeti_with_gain(millidecibels: i32) -> Microphone {
    let mut microphone = yeti(false);
    if let Some(gain) = &mut microphone.controls.gain {
        gain.level = MilliDecibels::new(millidecibels);
    }
    microphone
}

/// Two quick choices: the answers cross, and the older one must not put the
/// slider back or report a refusal the newer write did not get.
#[test]
fn an_older_answer_does_not_replace_a_newer_choice() {
    let (mut state, mut rx) = microphone_state();
    let _ = state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);
    let gain = |level| MicrophoneChange::Gain(MilliDecibels::new(level));
    let first = change(&mut state, &mut rx, gain(3_000));
    let second = change(&mut state, &mut rx, gain(6_000));

    let early =
        state.apply_microphone_written("yeti-1".into(), first, Some(Ok(yeti_with_gain(3_000))));
    assert!(early.is_empty());
    assert_eq!(state.microphones(), &[yeti(false)]);

    let _ =
        state.apply_microphone_written("yeti-1".into(), second, Some(Ok(yeti_with_gain(6_000))));
    let late = state.apply_microphone_written(
        "yeti-1".into(),
        first,
        Some(Err(MicrophoneError::Rejected(-1))),
    );
    assert!(late.is_empty(), "also once the newer write is settled");
    assert_eq!(state.microphones(), &[yeti_with_gain(6_000)]);
    assert_eq!(state.microphone_failure("yeti-1"), None);
}

/// Each control is numbered on its own, so a gain write still under way does
/// not swallow the answer to a mute.
#[test]
fn writes_of_different_controls_do_not_supersede_each_other() {
    let (mut state, mut rx) = microphone_state();
    let _ = state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);
    let mute = change(&mut state, &mut rx, MicrophoneChange::Muted(true));
    let _gain = change(
        &mut state,
        &mut rx,
        MicrophoneChange::Gain(MilliDecibels::new(3_000)),
    );

    let _ = state.apply_microphone_written("yeti-1".into(), mute, Some(Ok(yeti(true))));

    assert_eq!(state.microphones(), &[yeti(true)]);
}

/// An answer describes the whole microphone as it was at that write, so a
/// late one must not take back what a newer write of another control settled.
#[test]
fn a_late_answer_keeps_a_newer_write_of_another_control() {
    let (mut state, mut rx) = microphone_state();
    let _ = state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);
    let gain = change(
        &mut state,
        &mut rx,
        MicrophoneChange::Gain(MilliDecibels::new(3_000)),
    );
    let mute = change(&mut state, &mut rx, MicrophoneChange::Muted(true));
    let mut latest = yeti_with_gain(3_000);
    latest.controls.muted = Some(true);

    let _ = state.apply_microphone_written("yeti-1".into(), mute, Some(Ok(latest.clone())));
    let _ = state.apply_microphone_written("yeti-1".into(), gain, Some(Ok(yeti_with_gain(3_000))));

    assert_eq!(state.microphones(), &[latest]);
}

/// The agent publishes a write before it answers it, so a snapshot that comes
/// before the answer can carry a later change made on the microphone itself.
/// No other snapshot has to follow, and the panel would call an open
/// microphone muted for good.
#[test]
fn a_late_answer_keeps_a_newer_reading_of_the_same_control() {
    let histories = [
        (
            "the write, then the mute button",
            vec![vec![yeti(true)], vec![yeti(false)]],
        ),
        ("both in one snapshot", vec![vec![yeti(false)]]),
        (
            "unplugged and connected again",
            vec![Vec::new(), vec![yeti(false)]],
        ),
    ];
    for (history, snapshots) in histories {
        let (mut state, mut rx) = microphone_state();
        let _ =
            state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);
        let mute = change(&mut state, &mut rx, MicrophoneChange::Muted(true));
        for microphones in snapshots {
            let _ = state.apply_agent_snapshot(&snapshot(microphones), &AssetResolver::new(), &[]);
        }

        let _ = state.apply_microphone_written("yeti-1".into(), mute, Some(Ok(yeti(true))));

        assert_eq!(shown(&state), yeti(false), "{history}");
    }
}

#[test]
fn reconnect_drops_the_old_choice_and_ignores_its_reply() {
    for reply in [Ok(yeti(true)), Err(MicrophoneError::Rejected(-1))] {
        let (mut state, mut rx) = microphone_state();
        let resolver = AssetResolver::new();
        let connected = snapshot(vec![yeti(false)]);
        let _ = state.apply_agent_snapshot(&connected, &resolver, &[]);
        let old = change(&mut state, &mut rx, MicrophoneChange::Muted(true));

        let _ = state.apply_agent_snapshot(&snapshot(Vec::new()), &resolver, &[]);
        let _ = state.apply_agent_snapshot(&connected, &resolver, &[]);

        assert_eq!(shown(&state), yeti(false), "before the old reply");
        let late = state.apply_microphone_written(BLUE_YETI_ID.into(), old, Some(reply));
        assert!(late.is_empty());
        assert_eq!(shown(&state), yeti(false));
        assert_eq!(state.microphone_failure(BLUE_YETI_ID), None);
    }
}

#[test]
fn unplugging_one_microphone_clears_only_its_failure_and_writes() {
    let (mut state, mut rx) = microphone_state();
    let resolver = AssetResolver::new();
    let mut other = yeti(false);
    other.id = "other".into();
    let both = snapshot(vec![yeti(false), other.clone()]);
    let _ = state.apply_agent_snapshot(&both, &resolver, &[]);
    let mute = change(&mut state, &mut rx, MicrophoneChange::Muted(true));
    let _ = state.change_microphone("other", MicrophoneChange::Muted(true));
    let _ = state.apply_microphone_written(
        BLUE_YETI_ID.into(),
        mute,
        Some(Err(MicrophoneError::Rejected(-1))),
    );

    let _ = state.apply_agent_snapshot(&snapshot(vec![other.clone()]), &resolver, &[]);
    assert_eq!(state.microphone_failure(BLUE_YETI_ID), None);
    other.controls.muted = Some(true);
    assert_eq!(shown(&state), other);
    let _ = state.apply_agent_snapshot(&both, &resolver, &[]);
    assert_eq!(state.microphone_failure(BLUE_YETI_ID), None);
}

#[test]
fn an_unmatched_reply_cannot_settle_a_pending_write() {
    let (mut state, mut rx) = microphone_state();
    let _ = state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);
    let mute = change(&mut state, &mut rx, MicrophoneChange::Muted(true));

    let mut other = yeti(false);
    other.id = "other".into();
    let refused = Err(MicrophoneError::Rejected(-1));
    for (id, number, reply) in [
        ("other", mute, refused.clone()),
        (BLUE_YETI_ID, WriteId::next(), refused),
        (BLUE_YETI_ID, mute, Ok(other)),
    ] {
        let ignored = state.apply_microphone_written(id.into(), number, Some(reply));
        assert!(ignored.is_empty());
        assert_eq!(state.microphone_failure(id), None);
        assert_eq!(shown(&state), yeti(true));
    }
    let accepted = state.apply_microphone_written(BLUE_YETI_ID.into(), mute, Some(Ok(yeti(true))));
    assert!(accepted.contains(&StateEvent::HostMicrophonesChanged));
    assert_eq!(state.microphones(), &[yeti(true)]);
}

/// A snapshot carries no refusals, so one that comes first does not make the
/// answer to a refused write old news.
#[test]
fn a_refusal_after_a_newer_reading_still_shows() {
    let (mut state, mut rx) = microphone_state();
    let _ = state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);
    let mute = change(&mut state, &mut rx, MicrophoneChange::Muted(true));
    let _ = state.apply_agent_snapshot(
        &snapshot(vec![yeti_with_gain(3_000)]),
        &AssetResolver::new(),
        &[],
    );

    let _ = state.apply_microphone_written(
        "yeti-1".into(),
        mute,
        Some(Err(MicrophoneError::Rejected(-1))),
    );

    assert_eq!(shown(&state), yeti_with_gain(3_000));
    assert_eq!(
        state.microphone_failure("yeti-1"),
        Some(MicrophoneError::Rejected(-1))
    );
}

#[test]
fn a_disconnected_microphone_cannot_start_a_write() {
    let (mut state, mut rx) = microphone_state();

    let events = state.change_microphone(BLUE_YETI_ID, MicrophoneChange::Muted(true));

    assert!(events.is_empty());
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_change_goes_to_the_agent() {
    let (mut state, mut rx) = microphone_state();
    let _ = state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);

    let _ = state.change_microphone("yeti-1", MicrophoneChange::Muted(true));

    match rx.try_recv() {
        Ok(Command::SetMicrophone(request)) => {
            assert_eq!(request.id, "yeti-1");
            assert_eq!(request.change, MicrophoneChange::Muted(true));
        }
        _ => panic!("expected a SetMicrophone command"),
    }
}

#[test]
fn the_read_back_replaces_the_listed_microphone() {
    let (mut state, mut rx) = microphone_state();
    let _ = state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);
    let write = change(&mut state, &mut rx, MicrophoneChange::Muted(true));

    let changes = state.apply_microphone_written("yeti-1".into(), write, Some(Ok(yeti(true))));

    assert!(changes.contains(&StateEvent::HostMicrophonesChanged));
    assert_eq!(state.microphones(), &[yeti(true)]);
}

#[test]
fn a_refusal_shows_until_the_next_change() {
    let (mut state, mut rx) = microphone_state();
    let _ = state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);
    let write = change(&mut state, &mut rx, MicrophoneChange::Muted(true));

    let refused = state.apply_microphone_written(
        "yeti-1".into(),
        write,
        Some(Err(MicrophoneError::Rejected(-1))),
    );
    assert!(refused.contains(&StateEvent::HostMicrophonesChanged));
    assert_eq!(
        state.microphone_failure("yeti-1"),
        Some(MicrophoneError::Rejected(-1))
    );
    assert_eq!(state.microphone_failure("other"), None);

    let retried = state.change_microphone("yeti-1", MicrophoneChange::Muted(false));
    assert!(retried.contains(&StateEvent::HostMicrophonesChanged));
    assert_eq!(state.microphone_failure("yeti-1"), None);
}

/// The microphone as the panel shows it.
fn shown(state: &AppState) -> Microphone {
    let record = microphone_record(state).expect("microphone record");
    state.microphone_for(record).expect("connected microphone")
}

/// A released slider must not jump back to the old level and then forward
/// again, so the choice is shown while its write is under way.
#[test]
fn a_choice_is_shown_until_the_microphone_answers() {
    let (mut state, mut rx) = microphone_state();
    let _ = state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);
    let gain = |level| MicrophoneChange::Gain(MilliDecibels::new(level));

    let first = change(&mut state, &mut rx, gain(6_000));
    assert_eq!(shown(&state), yeti_with_gain(6_000));
    // A poll that read the microphone before the write says nothing new.
    let _ = state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);
    assert_eq!(shown(&state), yeti_with_gain(6_000));

    let second = change(&mut state, &mut rx, gain(3_100));
    let _ = state.apply_microphone_written("yeti-1".into(), first, Some(Ok(yeti_with_gain(6_000))));
    assert_eq!(
        shown(&state),
        yeti_with_gain(3_100),
        "still the newer choice"
    );

    let settled =
        state.apply_microphone_written("yeti-1".into(), second, Some(Ok(yeti_with_gain(3_000))));
    assert!(settled.contains(&StateEvent::HostMicrophonesChanged));
    assert_eq!(
        shown(&state),
        yeti_with_gain(3_000),
        "as the microphone rounded it"
    );
}

/// A refusal and an agent that never answered both leave the microphone as it
/// was, so the control goes back to its reading.
#[test]
fn a_choice_that_did_not_land_is_taken_back() {
    for answer in [Some(Err(MicrophoneError::Rejected(-1))), None] {
        let (mut state, mut rx) = microphone_state();
        let _ =
            state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);
        let write = change(&mut state, &mut rx, MicrophoneChange::Muted(true));
        assert_eq!(shown(&state), yeti(true));

        let changes = state.apply_microphone_written("yeti-1".into(), write, answer);

        assert!(changes.contains(&StateEvent::HostMicrophonesChanged));
        assert_eq!(shown(&state), yeti(false));
    }
}

#[test]
fn an_unreachable_agent_is_no_refusal() {
    let (mut state, mut rx) = microphone_state();
    let _ = state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);
    let write = change(&mut state, &mut rx, MicrophoneChange::Muted(true));

    let _ = state.apply_microphone_written("yeti-1".into(), write, None);

    assert_eq!(state.microphones(), &[yeti(false)]);
    assert_eq!(state.microphone_failure("yeti-1"), None);
}

/// With the client thread gone, nothing was asked of the microphone. A switch
/// that says "muted" would then hide a microphone that still listens.
#[test]
fn a_choice_that_was_never_sent_is_not_shown() {
    let (mut state, commands) = microphone_state();
    let _ = state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);
    drop(commands);

    let _ = state.change_microphone("yeti-1", MicrophoneChange::Muted(true));

    assert_eq!(shown(&state).controls.muted, Some(false));
}
