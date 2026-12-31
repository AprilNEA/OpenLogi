//! USB microphones: their device records, the controls the panel reads, and
//! the writes it sends.

use openlogi_core::microphone::{
    GainStage, Microphone, MicrophoneChange, MicrophoneControls, MicrophoneError, MilliDecibels,
};

use super::*;
use crate::services::ipc::Command;
use crate::state::WriteId;

pub(crate) fn yeti(muted: bool) -> Microphone {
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
    state_over(Config::default())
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
    assert_eq!(record.config_key.as_str(), "microphone:yeti-1");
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
    ready.inventory = vec![direct_inventory([1, 2, 3, 4].into())];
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

/// The window opens before the agent and the camera scan report anything, so
/// the saved device is not listed yet, and another device can come first.
#[test]
fn the_saved_microphone_is_selected_once_it_is_listed() {
    let mouse_first = AgentSnapshot {
        inventory: vec![direct_inventory([1, 2, 3, 4].into())],
        ..snapshot(Vec::new())
    };
    let other_microphone_first =
        with_inventory(InventoryHealth::Scanning, vec![yeti_called("yeti-1")]);
    for earlier in [mouse_first, other_microphone_first] {
        let (mut state, _rx) = state_with_saved("microphone:yeti-2");
        apply(&mut state, &earlier);
        assert!(state.current_record().is_some(), "a fallback is shown");

        let mut later = earlier.clone();
        later.microphones.push(yeti_called("yeti-2"));
        apply(&mut state, &later);

        assert_eq!(current_key(&state), "microphone:yeti-2");
    }
}

/// A mouse behind a receiver has no card until the receiver answers. This one
/// was saved under a key that its first full read replaces.
#[test]
fn the_saved_mouse_is_selected_once_it_is_listed_after_a_microphone() {
    let slot_key = ConfigKey::legacy_model("receiver:82839805:slot:1");
    let mut config = Config::default();
    config.edit_device(&slot_key, |device| device.dpi = Some(Dpi::new(3200)));
    config.set_selected_device(Some(slot_key));
    let (mut state, _rx) = state_over(config);
    let mut reported = with_inventory(InventoryHealth::Scanning, vec![yeti(false)]);
    apply(&mut state, &reported);
    assert_eq!(current_key(&state), "microphone:yeti-1");

    reported.status.inventory = InventoryHealth::Ready;
    reported.inventory = vec![super::device_list::receiver_inventory()];
    apply(&mut state, &reported);

    assert_eq!(current_key(&state), "unit:6be9d300");
    assert_eq!(
        state.dpi(),
        Dpi::new(3200),
        "the panels follow the selection"
    );
}

#[test]
fn a_device_picked_before_the_saved_one_is_listed_stays_selected() {
    for (picked, already_shown) in [("yeti-1", true), ("yeti-3", false)] {
        let (mut state, mut rx) = state_with_saved("microphone:yeti-2");
        let mut microphones = vec![yeti_called("yeti-1"), yeti_called("yeti-3")];
        apply(&mut state, &snapshot(microphones.clone()));
        let key = format!("microphone:{picked}");
        assert_eq!(current_key(&state) == key, already_shown);

        for _ in 0..2 {
            let index = index_of(&state, &key);
            let _ = state.select_device(index);
        }
        microphones.push(yeti_called("yeti-2"));
        apply(&mut state, &snapshot(microphones));

        assert_eq!(current_key(&state), key);
        assert_eq!(
            state.config.selected_device().map(ConfigKey::as_str),
            Some(key.as_str()),
            "the next launch opens on the choice"
        );
        assert!(matches!(rx.try_recv(), Ok(Command::ReloadConfig(_))));
        assert!(rx.try_recv().is_err(), "the choice is saved once");
    }
}

#[test]
fn a_reconnected_microphone_does_not_take_the_selection_back() {
    let (mut state, _rx) = state_with_saved("microphone:yeti-2");
    let both = snapshot(vec![yeti_called("yeti-1"), yeti_called("yeti-2")]);
    apply(&mut state, &both);
    assert_eq!(current_key(&state), "microphone:yeti-2");

    apply(&mut state, &snapshot(vec![yeti_called("yeti-1")]));
    apply(&mut state, &both);

    assert_eq!(current_key(&state), "microphone:yeti-1");
}

#[test]
fn a_saved_device_that_is_never_listed_leaves_the_selection_alone() {
    let (mut state, _rx) = state_with_saved("microphone:yeti-9");
    let mut reported = snapshot(vec![yeti(false)]);
    apply(&mut state, &reported);

    reported.inventory = vec![direct_inventory([1, 2, 3, 4].into())];
    apply(&mut state, &reported);

    assert_eq!(index_of(&state, "unit:01020304"), 0, "listed first");
    assert_eq!(current_key(&state), "microphone:yeti-1");
    assert_eq!(
        state.config.selected_device().map(ConfigKey::as_str),
        Some("microphone:yeti-9")
    );
}

#[test]
fn restoring_the_saved_microphone_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let saved = "# my notes\nschema_version = 6\nselected_device = \"microphone:yeti-2\"\n";
    std::fs::write(&path, saved).unwrap();
    let (config, file) = openlogi_core::config::ConfigFile::load_from_path(&path).unwrap();
    let (commands, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        persistence: ConfigPersistence::UserFile(file),
        ..Sources::in_memory(config, &AssetResolver::new(), commands)
    });
    assert!(matches!(rx.try_recv(), Ok(Command::LoadConfig(_))));
    let before = std::fs::read_to_string(&path).unwrap();
    let mut reported = snapshot(vec![yeti_called("yeti-1"), yeti_called("yeti-2")]);
    reported.config_revision = openlogi_core::config::ConfigRevision::of(&before);

    apply(&mut state, &reported);

    assert_eq!(current_key(&state), "microphone:yeti-2");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    assert!(rx.try_recv().is_err());
}

/// An app that starts with nothing listed, over a config that names `key` as
/// the last selected device.
fn state_with_saved(key: &str) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let mut config = Config::default();
    config.set_selected_device(Some(ConfigKey::legacy_model(key)));
    state_over(config)
}

fn yeti_called(id: &str) -> Microphone {
    Microphone {
        id: id.into(),
        ..yeti(false)
    }
}

fn apply(state: &mut AppState, snapshot: &AgentSnapshot) {
    let _ = state.apply_agent_snapshot(snapshot, &AssetResolver::new(), &[]);
}

fn current_key(state: &AppState) -> &str {
    let record = state.current_record().expect("a selected device");
    record.config_key.as_str()
}

fn index_of(state: &AppState, key: &str) -> usize {
    let mut records = state.devices().iter();
    records
        .position(|record| record.config_key.as_str() == key)
        .expect("a listed device")
}

/// A Yeti X is a microphone too, but HID finds it and the audio stack does
/// not, so a microphone list without it says nothing about it.
#[test]
fn a_hidpp_microphone_outlives_a_microphone_list_without_it() {
    let (mut state, _rx) = microphone_state();
    let mut ready = snapshot(vec![yeti(false)]);
    let mut yeti_x = direct_inventory([0x0a, 0xaf, 0x00, 0x01].into());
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
        state.apply_microphone_written(BLUE_YETI_ID, first, Some(Ok(yeti_with_gain(3_000))));
    assert!(early.is_empty());
    assert_eq!(state.microphones(), &[yeti(false)]);

    let _ = state.apply_microphone_written(BLUE_YETI_ID, second, Some(Ok(yeti_with_gain(6_000))));
    let late = state.apply_microphone_written(
        BLUE_YETI_ID,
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

    let _ = state.apply_microphone_written(BLUE_YETI_ID, mute, Some(Ok(yeti(true))));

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

    let _ = state.apply_microphone_written(BLUE_YETI_ID, mute, Some(Ok(latest.clone())));
    let _ = state.apply_microphone_written(BLUE_YETI_ID, gain, Some(Ok(yeti_with_gain(3_000))));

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

        let _ = state.apply_microphone_written(BLUE_YETI_ID, mute, Some(Ok(yeti(true))));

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
        let late = state.apply_microphone_written(BLUE_YETI_ID, old, Some(reply));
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
        BLUE_YETI_ID,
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
        let ignored = state.apply_microphone_written(id, number, Some(reply));
        assert!(ignored.is_empty());
        assert_eq!(state.microphone_failure(id), None);
        assert_eq!(shown(&state), yeti(true));
    }
    let accepted = state.apply_microphone_written(BLUE_YETI_ID, mute, Some(Ok(yeti(true))));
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
        BLUE_YETI_ID,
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

    let changes = state.apply_microphone_written(BLUE_YETI_ID, write, Some(Ok(yeti(true))));

    assert!(changes.contains(&StateEvent::HostMicrophonesChanged));
    assert_eq!(state.microphones(), &[yeti(true)]);
}

#[test]
fn a_refusal_shows_until_the_next_change() {
    let (mut state, mut rx) = microphone_state();
    let _ = state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);
    let write = change(&mut state, &mut rx, MicrophoneChange::Muted(true));

    let refused = state.apply_microphone_written(
        BLUE_YETI_ID,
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
    let _ = state.apply_microphone_written(BLUE_YETI_ID, first, Some(Ok(yeti_with_gain(6_000))));
    assert_eq!(
        shown(&state),
        yeti_with_gain(3_100),
        "still the newer choice"
    );

    let settled =
        state.apply_microphone_written(BLUE_YETI_ID, second, Some(Ok(yeti_with_gain(3_000))));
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

        let changes = state.apply_microphone_written(BLUE_YETI_ID, write, answer);

        assert!(changes.contains(&StateEvent::HostMicrophonesChanged));
        assert_eq!(shown(&state), yeti(false));
    }
}

#[test]
fn an_unreachable_agent_is_no_refusal() {
    let (mut state, mut rx) = microphone_state();
    let _ = state.apply_agent_snapshot(&snapshot(vec![yeti(false)]), &AssetResolver::new(), &[]);
    let write = change(&mut state, &mut rx, MicrophoneChange::Muted(true));

    let _ = state.apply_microphone_written(BLUE_YETI_ID, write, None);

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
