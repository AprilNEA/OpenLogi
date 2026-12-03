//! Which onboard profile of a flash mouse (the G700) the Buttons panel
//! edits, and what a profile copy takes along.

use openlogi_core::binding::FlashWrite;
use openlogi_core::hid::{
    DisabledProfile, FlashProfiles, OnboardMode, OnboardProfile, OnboardState, ProfileIndex,
};

use super::super::flash_edit::PendingCopy;
use super::*;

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

fn g700_state(config: Config) -> (AppState, DeviceKey, String) {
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
fn settle(state: &mut AppState, key: &DeviceKey, profiles: &FlashProfiles) {
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    static BASE: LazyLock<swr_core::Instant> = LazyLock::new(swr_core::Instant::now);
    static TICKS: AtomicU64 = AtomicU64::new(0);
    let at = *BASE + std::time::Duration::from_millis(TICKS.fetch_add(1, Ordering::SeqCst) + 1);
    state.settle_flash_copy(key, profiles, at);
}

/// Ask the agent for `copy`, and have it queued.
fn ask_copy(state: &mut AppState, key: &DeviceKey, copy: PendingCopy) {
    let edits = state.pointer.flash_edits.entry(key.clone()).or_default();
    let attempt = edits.begin(Some(copy)).expect("no edit in flight");
    edits.answered(attempt, Ok(()));
}

fn g6(state: &AppState, key: &str, page: u8) -> Option<Binding> {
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
    let (mut state, key, config_key) = g700_state(Config::ephemeral());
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
    let (mut state, key, config_key) = g700_state(Config::ephemeral());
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
    let (mut state, key, config_key) = g700_state(Config::ephemeral());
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
    let (mut state, key, _config_key) = g700_state(Config::ephemeral());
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
            ..Sources::in_memory(Config::ephemeral(), &resolver, commands.clone())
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
    let (state, _key, config_key) = g700_state(Config::ephemeral());
    assert_eq!(
        state.current_flash_dpi_slots(),
        Some(0),
        "unread profiles: no preset can be added, and none goes to config"
    );
    assert!(state.dpi_presets().is_empty());
    assert!(state.config.dpi_presets(&config_key).is_empty());
}

/// A DPI the G700 took is saved to its played profile's DPI mode by a flash
/// write the agent queues. Until a reading shows that write, the presets
/// shown are the modes it replaces, and a preset change built on them would
/// write them back over the save.
#[test]
fn flash_dpi_save_refreshes_presets_boundary() {
    let (mut state, key, _config_key) = g700_state(Config::ephemeral());
    let _ = state.apply_dpi_written(&key, 0, Dpi::new(1000), Ok(()));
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
    let (mut state, key, _config_key) = g700_state(Config::ephemeral());
    let _ = state.apply_dpi_written(
        &key,
        0,
        Dpi::new(1000),
        Err(WriteError::DpiUnsupported {
            requested: Dpi::new(1000),
        }),
    );
    assert!(!state.current_flash_edit_busy());
}
