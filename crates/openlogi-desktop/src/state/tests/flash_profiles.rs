//! Which onboard profile of a flash mouse (the G700) the Buttons panel
//! edits, and what a profile copy takes along.

use openlogi_core::binding::FlashWrite;
use openlogi_core::hid::{
    DisabledProfile, FlashProfileSettings, FlashProfiles, OnboardMode, OnboardProfile,
    OnboardState, ProfileIndex,
};

use super::super::flash_edit::PendingCopy;
use super::*;
use crate::services::ipc::{Command, ReadFlashProfiles};

fn g700_inventory() -> DeviceInventory {
    g700_inventory_online(true)
}

fn g700_inventory_online(online: bool) -> DeviceInventory {
    DeviceInventory {
        receiver: ReceiverInfo {
            name: "USB Receiver".into(),
            vendor_id: 0x046d,
            product_id: 0xc531,
            unique_id: Some("C531-UID".into()),
        },
        paired: vec![PairedDevice {
            slot: 1,
            codename: Some("G700".into()),
            wpid: Some(0x1023),
            kind: DeviceKind::Mouse,
            online,
            battery: None,
            model_info: None,
            capabilities: Some(Capabilities {
                pointer: true,
                report_rate: true,
                flash_bindings: true,
                ..Capabilities::default()
            }),
            settings_revision: 0,
            hidpp10: true,
        }],
    }
}

fn g700_state(config: Config) -> (AppState, ConfigKey, ConfigKey) {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[g700_inventory()],
        ..Sources::in_memory(config, &resolver, commands)
    });
    let record = state.current_record().expect("the G700").clone();
    let config_key = record
        .persistent_config_key()
        .expect("the G700 stores settings")
        .to_owned();
    (state, record.device_key(), config_key)
}

fn profile(n: u8) -> ProfileIndex {
    ProfileIndex::new(n).expect("a profile number")
}

fn listing(pages: &[u8], disabled: &[u8], write: FlashWrite) -> FlashProfiles {
    FlashProfiles {
        onboard: OnboardState {
            mode: OnboardMode::Onboard,
            active_profile: Some(profile(1)),
            profiles: (1..=5)
                .map(|n| OnboardProfile {
                    index: profile(n),
                    name: None,
                    enabled: usize::from(n) <= pages.len(),
                })
                .collect(),
        },
        active: None,
        disabled: disabled
            .iter()
            .map(|&page| DisabledProfile { page, name: None })
            .collect(),
        can_create: true,
        write,
        pages: pages.to_vec(),
    }
}

/// `state` given a completed reading `profiles` of the mouse `key`, each
/// taken later than the one before.
fn settle(state: &mut AppState, key: &ConfigKey, profiles: &FlashProfiles) {
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    static BASE: LazyLock<swr_core::Instant> = LazyLock::new(swr_core::Instant::now);
    static TICKS: AtomicU64 = AtomicU64::new(0);
    let at = *BASE + std::time::Duration::from_millis(TICKS.fetch_add(1, Ordering::SeqCst) + 1);
    state.settle_flash_copy(key, profiles, at);
}

/// Ask the agent for `copy`, and have it queued.
fn ask_copy(state: &mut AppState, key: &ConfigKey, copy: PendingCopy) {
    let edits = state.pointer.flash_edits.entry(key.clone()).or_default();
    let attempt = edits.begin(Some(copy)).expect("no edit in flight");
    edits.answered(attempt, Ok(()));
}

fn g6(state: &AppState, key: &ConfigKey, page: u8) -> Option<Binding> {
    state
        .config
        .flash_profile_config(key, page)
        .devices
        .get(key)?
        .bindings
        .get(&ButtonId::G6)
        .cloned()
}

#[test]
fn the_buttons_panel_edits_the_profile_the_mouse_plays() {
    let (mut state, key, config_key) = g700_state(Config::default());
    assert!(state.follow_flash_profile(&key, 4));
    let _ = state.commit_binding(ButtonId::G6, Action::Copy);
    assert!(!state.follow_flash_profile(&key, 4), "already edited");

    // The mouse switched to the profile on page 2: its buttons are its own.
    assert!(state.follow_flash_profile(&key, 2));
    assert_ne!(
        state.button_bindings().get(&ButtonId::G6),
        Some(&Action::Copy),
        "page 2 has no binding of its own"
    );
    assert_eq!(g6(&state, &config_key, 2), None);
    let _ = state.commit_binding(ButtonId::G6, Action::Paste);
    assert_eq!(
        g6(&state, &config_key, 4),
        Some(Binding::Single(Action::Copy))
    );
    assert_eq!(
        g6(&state, &config_key, 2),
        Some(Binding::Single(Action::Paste))
    );

    // And back: page 4's binding is where it was left.
    assert!(state.follow_flash_profile(&key, 4));
    assert_eq!(
        state.button_bindings().get(&ButtonId::G6),
        Some(&Action::Copy)
    );
}

#[test]
fn a_landed_copy_takes_its_sources_bindings() {
    let (mut state, key, config_key) = g700_state(Config::default());
    state.follow_flash_profile(&key, 3);
    let _ = state.commit_binding(ButtonId::G6, Action::Copy);
    let before = listing(&[2, 3, 4], &[5], FlashWrite::Idle);
    let copy = PendingCopy::of(&before, profile(2)).expect("profile 2 is listed");
    ask_copy(&mut state, &key, copy);

    // A reading from before the copy was queued changes nothing.
    settle(&mut state, &key, &before);
    assert!(state.pointer.flash_edits[&key].busy());
    // Still writing: nothing yet.
    settle(
        &mut state,
        &key,
        &listing(&[2, 3, 4], &[5], FlashWrite::Writing),
    );
    assert_eq!(g6(&state, &config_key, 8), None);

    settle(
        &mut state,
        &key,
        &listing(&[2, 3, 4, 8], &[5], FlashWrite::Idle),
    );
    assert_eq!(
        g6(&state, &config_key, 8),
        Some(Binding::Single(Action::Copy))
    );
    assert!(!state.pointer.flash_edits[&key].busy());
}

#[test]
fn enabling_a_disabled_profile_is_no_copy_and_a_failed_copy_is_forgotten() {
    let (mut state, key, config_key) = g700_state(Config::default());
    state.follow_flash_profile(&key, 3);
    let _ = state.commit_binding(ButtonId::G6, Action::Copy);
    let before = listing(&[2, 3, 4], &[5, 9], FlashWrite::Idle);
    let copy = PendingCopy::of(&before, profile(2)).expect("listed");
    ask_copy(&mut state, &key, copy);

    // Page 9 was stored before: it was enabled, not copied to.
    settle(
        &mut state,
        &key,
        &listing(&[2, 3, 4, 9], &[5], FlashWrite::Idle),
    );
    assert_eq!(g6(&state, &config_key, 9), None);

    settle(
        &mut state,
        &key,
        &listing(&[2, 3, 4], &[5, 9], FlashWrite::Failed("gone".into())),
    );
    assert!(!state.pointer.flash_edits[&key].busy());
}

/// The agent left with the copy still queued: once the agent answers again,
/// its idle reading frees the profile controls.
#[test]
fn a_copy_lost_with_the_agent_frees_the_profile_controls() {
    let (mut state, key, _config_key) = g700_state(Config::default());
    let before = listing(&[2, 3, 4], &[5], FlashWrite::Idle);
    let copy = PendingCopy::of(&before, profile(2)).expect("listed");
    ask_copy(&mut state, &key, copy);

    let _ = state.agent_link_lost();
    settle(&mut state, &key, &before);

    assert!(!state.pointer.flash_edits[&key].busy());
}

#[test]
fn a_sleeping_g700_offers_no_profile_edit() {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = |online| {
        AppState::new(Sources {
            inventories: &[g700_inventory_online(online)],
            ..Sources::in_memory(Config::default(), &resolver, commands.clone())
        })
    };
    assert!(state(true).current_flash_profiles_reachable());
    let asleep = state(false);
    assert!(
        asleep.current_record().expect("listed").route.is_some(),
        "it keeps its receiver route"
    );
    assert!(!asleep.current_flash_profiles_reachable());
}

#[test]
fn a_g700_without_a_readable_profile_holds_no_dpi_preset() {
    let (state, _key, config_key) = g700_state(Config::default());
    assert_eq!(
        state.current_flash_dpi_slots(),
        Some(0),
        "unread profiles: no preset can be added, and none goes to config"
    );
    assert!(state.dpi_presets().is_empty());
    assert!(state.config.device(&config_key).dpi_presets.is_empty());
}

/// A DPI the G700 took is saved to its played profile's DPI mode by a flash
/// write the agent queues. Until a reading shows that write, the presets
/// shown are the modes it replaces, and a preset change built on them would
/// write them back over the save.
#[test]
fn flash_dpi_save_refreshes_presets_boundary() {
    let (mut state, key, _config_key) = g700_state(Config::default());
    let write = state.begin_device_write::<openlogi_core::hid::DpiInfo>(&key);
    let _ = state.apply_dpi_written(&key, write, Dpi::new(1000), Ok(()));
    assert!(
        state.current_flash_edit_busy(),
        "the presets wait for a reading"
    );
    assert!(
        state
            .pointer
            .flash_edits
            .get_mut(&key)
            .expect("the wait")
            .begin_modes()
            .is_none(),
        "no preset change is built on the old modes"
    );

    // One idle reading may have been in flight from before the save.
    let idle = listing(&[2, 3, 4], &[5], FlashWrite::Idle);
    settle(&mut state, &key, &idle);
    assert!(state.current_flash_edit_busy());
    settle(
        &mut state,
        &key,
        &listing(&[2, 3, 4], &[5], FlashWrite::Pending),
    );
    assert!(state.current_flash_edit_busy());
    settle(&mut state, &key, &idle);
    assert!(
        !state.current_flash_edit_busy(),
        "the reading after the write shows the saved mode"
    );
}

/// A DPI write the mouse refused saves nothing, so the presets stay free.
#[test]
fn a_refused_flash_dpi_write_leaves_the_presets_free() {
    let (mut state, key, _config_key) = g700_state(Config::default());
    let write = state.begin_device_write::<openlogi_core::hid::DpiInfo>(&key);
    let _ = state.apply_dpi_written(
        &key,
        write,
        Dpi::new(1000),
        Err(WriteError::DpiUnsupported {
            requested: Dpi::new(1000),
        }),
    );
    assert!(!state.current_flash_edit_busy());
}

/// The one read of the G700's profiles among what was sent, if any.
fn take_profiles_read(
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
) -> Option<ReadFlashProfiles> {
    let mut reads = std::iter::from_fn(|| receiver.try_recv().ok()).filter_map(|command| {
        if let Command::ReadFlashProfiles(read) = command {
            Some(read)
        } else {
            None
        }
    });
    let read = reads.next();
    assert!(reads.next().is_none(), "one read at a time");
    read
}

fn answer(
    cx: &mut gpui::TestAppContext,
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    profiles: FlashProfiles,
) {
    let read = take_profiles_read(receiver).expect("the profiles are read");
    read.reply.send(Ok(profiles)).expect("the read waits");
    cx.run_until_parked();
}

fn wait(cx: &mut gpui::TestAppContext, millis: u64) {
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(millis));
    cx.run_until_parked();
}

fn installed_g700(cx: &mut gpui::TestAppContext) -> tokio::sync::mpsc::UnboundedReceiver<Command> {
    let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[g700_inventory()],
        ..Sources::in_memory(Config::default(), &AssetResolver::new(), commands)
    });
    install(state, cx);
    receiver
}

/// The panel sees a flash write end without an event from the agent. A read
/// slower than the repeat is waited for: discarded each time, it would never
/// answer while the write runs.
#[gpui::test]
fn flash_profiles_are_read_again_until_the_write_ends(cx: &mut gpui::TestAppContext) {
    let mut receiver = installed_g700(cx);
    answer(
        cx,
        &mut receiver,
        listing(&[2, 3, 4], &[5], FlashWrite::Writing),
    );
    assert!(take_profiles_read(&mut receiver).is_none(), "not at once");

    wait(cx, 600);
    let slow = take_profiles_read(&mut receiver).expect("read again while writing");
    wait(cx, 1800);
    assert!(
        take_profiles_read(&mut receiver).is_none(),
        "the slow read is joined, not replaced"
    );
    slow.reply
        .send(Ok(listing(&[2, 3, 4], &[5], FlashWrite::Writing)))
        .expect("the slow read still counts");
    cx.run_until_parked();

    wait(cx, 600);
    answer(
        cx,
        &mut receiver,
        listing(&[2, 3, 4], &[5], FlashWrite::Idle),
    );
    wait(cx, 1800);
    assert!(
        take_profiles_read(&mut receiver).is_none(),
        "an idle mouse is left alone"
    );
}

/// Take what was sent into `held`, answer the read of the G700's profiles
/// among it with `profiles`, and return what that sends. The other reads stay
/// unanswered: one dropped would be sent again on its own.
fn sent_after(
    cx: &mut gpui::TestAppContext,
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    held: &mut Vec<Command>,
    profiles: FlashProfiles,
) -> Vec<Command> {
    held.extend(std::iter::from_fn(|| receiver.try_recv().ok()));
    let read = held
        .iter()
        .position(|sent| matches!(sent, Command::ReadFlashProfiles(_)))
        .expect("the profiles are read");
    let Command::ReadFlashProfiles(read) = held.swap_remove(read) else {
        unreachable!("just matched")
    };
    read.reply.send(Ok(profiles)).expect("the read waits");
    cx.run_until_parked();
    std::iter::from_fn(|| receiver.try_recv().ok()).collect()
}

/// Whether `sent` reads the DPI, the report rate and the buttons.
fn profile_reads(sent: &[Command]) -> [bool; 3] {
    [
        sent.iter().any(|sent| matches!(sent, Command::ReadDpi(_))),
        sent.iter()
            .any(|sent| matches!(sent, Command::ReadReportRate(_))),
        sent.iter()
            .any(|sent| matches!(sent, Command::ReadFlashBindings(_))),
    ]
}

/// The DPI, report rate and buttons are the played profile's, so a reading
/// that finds the mouse on another one reads them again.
#[gpui::test]
fn a_switched_flash_profile_is_read_whole(cx: &mut gpui::TestAppContext) {
    let mut receiver = installed_g700(cx);
    let mut held = Vec::new();
    let first = listing(&[2, 3, 4], &[5], FlashWrite::Writing);
    let sent = sent_after(cx, &mut receiver, &mut held, first.clone());
    assert_eq!(profile_reads(&sent), [false; 3], "the first reading");
    wait(cx, 600);

    let mut second = first;
    second.write = FlashWrite::Idle;
    second.onboard.active_profile = Some(profile(2));
    let sent = sent_after(cx, &mut receiver, &mut held, second);
    assert_eq!(profile_reads(&sent), [true; 3]);
}

/// Disabling the first profile while the mouse plays it moves the next one
/// into its slot: the same number, but another profile with its own DPI,
/// report rate and buttons. Disabling one before the played profile only
/// renumbers it.
#[gpui::test]
fn disable_first_active_profile_refresh_boundary(cx: &mut gpui::TestAppContext) {
    for (played, reread) in [(1, true), (2, false)] {
        let mut receiver = installed_g700(cx);
        let mut held = Vec::new();
        let mut before = listing(&[2, 3, 4], &[5], FlashWrite::Writing);
        before.onboard.active_profile = Some(profile(played));
        sent_after(cx, &mut receiver, &mut held, before);
        wait(cx, 600);

        let after = listing(&[3, 4], &[2, 5], FlashWrite::Idle);
        let sent = sent_after(cx, &mut receiver, &mut held, after);
        assert_eq!(
            profile_reads(&sent),
            [reread; 3],
            "playing profile {played}"
        );
    }
}

/// Removing the DPI mode the mouse runs at moves it to another one, so the
/// reading that shows the new modes reads the DPI again. A DPI they still
/// hold is left as shown.
#[gpui::test]
fn removing_the_shown_dpi_mode_reads_the_dpi_again(cx: &mut gpui::TestAppContext) {
    for (shown, reread) in [(400, true), (800, false)] {
        let mut receiver = installed_g700(cx);
        let mut held = Vec::new();
        let modes = |modes: &[u16], write| {
            let mut profiles = listing(&[2, 3, 4], &[5], write);
            profiles.active = Some(FlashProfileSettings {
                dpi_modes: modes.iter().map(|&dpi| Some(Dpi::new(dpi))).collect(),
                default_mode: Some(0),
                report_rate: None,
            });
            profiles
        };
        sent_after(
            cx,
            &mut receiver,
            &mut held,
            modes(&[400, 800], FlashWrite::Writing),
        );
        let read = held
            .iter()
            .position(|sent| matches!(sent, Command::ReadDpi(_)))
            .expect("the DPI is read");
        let Command::ReadDpi(read) = held.swap_remove(read) else {
            unreachable!("just matched")
        };
        read.reply
            .send(Ok(DpiInfo {
                current: Dpi::new(shown),
                capabilities: DpiCapabilities::new(vec![400, 800]).expect("a DPI list"),
            }))
            .expect("the read waits");
        cx.run_until_parked();
        cx.update(|cx| {
            AppState::update(cx, |state, _| {
                let key = state.current_record().expect("the G700").device_key();
                let edits = state.pointer.flash_edits.entry(key).or_default();
                let attempt = edits.begin_modes().expect("no edit in flight");
                edits.answered(attempt, Ok(()));
            });
        });

        wait(cx, 600);
        sent_after(
            cx,
            &mut receiver,
            &mut held,
            modes(&[400, 800], FlashWrite::Writing),
        );
        wait(cx, 600);
        let sent = sent_after(
            cx,
            &mut receiver,
            &mut held,
            modes(&[800], FlashWrite::Idle),
        );
        assert_eq!(
            profile_reads(&sent),
            [reread, false, false],
            "shown {shown} dpi"
        );
    }
}
