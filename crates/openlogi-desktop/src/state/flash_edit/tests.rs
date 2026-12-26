use openlogi_core::binding::FlashWrite;
use openlogi_core::hid::{
    DisabledProfile, FlashProfiles, OnboardMode, OnboardProfile, OnboardState, ProfileIndex,
};

use std::cell::Cell;
use std::time::Duration;

use swr_core::Instant;

use super::{FlashEdits, LandedCopy, PendingCopy};

thread_local! {
    static CLOCK: (Instant, Cell<u64>) = (Instant::now(), Cell::new(0));
}

/// A moment later than every one asked for before on this thread.
fn later() -> Instant {
    CLOCK.with(|(base, ticks)| {
        ticks.set(ticks.get() + 1);
        *base + Duration::from_millis(ticks.get())
    })
}

/// `edits` given a completed reading `profiles`, taken now.
fn read(edits: &mut FlashEdits, profiles: &FlashProfiles) -> Option<LandedCopy> {
    edits.reading(profiles, later())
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

fn copy_of_profile_2() -> PendingCopy {
    PendingCopy::of(&listing(&[2, 3, 4], &[5], FlashWrite::Idle), profile(2)).expect("listed")
}

#[test]
fn a_copy_lands_once_its_page_shows_after_the_write() {
    let mut edits = FlashEdits::default();
    let attempt = edits.begin(Some(copy_of_profile_2())).expect("idle");
    assert!(edits.busy());
    edits.answered(attempt, Ok(()));
    assert!(edits.busy(), "the copy waits for its page");

    // A reading from before the copy was queued changes nothing.
    assert_eq!(
        read(&mut edits, &listing(&[2, 3, 4], &[5], FlashWrite::Idle)),
        None
    );
    assert!(edits.busy());
    assert_eq!(
        read(&mut edits, &listing(&[2, 3, 4], &[5], FlashWrite::Writing)),
        None
    );
    assert_eq!(
        read(&mut edits, &listing(&[2, 3, 4, 8], &[5], FlashWrite::Idle)),
        Some(LandedCopy { from: 3, to: 8 })
    );
    assert!(!edits.busy());
}

#[test]
fn a_second_edit_waits_for_the_first() {
    let mut edits = FlashEdits::default();
    let first = edits.begin(Some(copy_of_profile_2())).expect("idle");
    assert_eq!(
        edits.begin(Some(copy_of_profile_2())),
        None,
        "a double click"
    );
    assert_eq!(edits.begin(None), None);
    edits.answered(first, Ok(()));
    assert_eq!(edits.begin(None), None, "the copy has not shown yet");
}

#[test]
fn a_stale_answer_changes_nothing() {
    let mut edits = FlashEdits::default();
    let first = edits.begin(None).expect("idle");
    edits.answered(first, Ok(()));
    let second = edits.begin(Some(copy_of_profile_2())).expect("idle again");
    edits.answered(first, Err("late".into()));
    assert!(edits.busy(), "the late answer of the first is ignored");
    assert_eq!(edits.refusal(), None);
    edits.answered(second, Err("refused".into()));
    assert_eq!(edits.refusal(), Some("refused"));
    assert!(!edits.busy());
}

#[test]
fn a_failed_or_landless_copy_is_given_up() {
    let mut edits = FlashEdits::default();
    let attempt = edits.begin(Some(copy_of_profile_2())).expect("idle");
    edits.answered(attempt, Ok(()));
    read(
        &mut edits,
        &listing(&[2, 3, 4], &[5], FlashWrite::Failed("gone".into())),
    );
    assert!(!edits.busy());

    let attempt = edits.begin(Some(copy_of_profile_2())).expect("idle");
    edits.answered(attempt, Ok(()));
    read(&mut edits, &listing(&[2, 3, 4], &[5], FlashWrite::Pending));
    // Page 5 was stored before: enabled, not copied to.
    assert_eq!(
        read(&mut edits, &listing(&[2, 3, 4, 5], &[], FlashWrite::Idle)),
        None
    );
    assert!(!edits.busy(), "the write ended without a copy to show");
}

/// The agent queued the copy and left before its debounce ran out, so no
/// reading ever showed the write. The next agent's idle reading without a
/// new page ends the wait; one that shows the page still lands it.
#[test]
fn copy_interrupted_before_debounce_boundary() {
    let mut edits = FlashEdits::default();
    let attempt = edits.begin(Some(copy_of_profile_2())).expect("idle");
    edits.answered(attempt, Ok(()));
    edits.agent_left();
    assert!(edits.busy(), "the next agent's reading decides");
    assert_eq!(
        read(&mut edits, &listing(&[2, 3, 4], &[5], FlashWrite::Idle)),
        None
    );
    assert!(!edits.busy(), "the copy was dropped with the agent");
    assert!(edits.begin(None).is_some(), "the card is free again");

    let mut edits = FlashEdits::default();
    let attempt = edits.begin(Some(copy_of_profile_2())).expect("idle");
    edits.answered(attempt, Ok(()));
    edits.agent_left();
    assert_eq!(
        read(&mut edits, &listing(&[2, 3, 4, 8], &[5], FlashWrite::Idle)),
        Some(LandedCopy { from: 3, to: 8 }),
        "a write the agent finished before leaving still lands"
    );
}

/// The agent left after finishing the copy. On reconnect the cached listing
/// from before it left comes back first, and a reading of it again while the
/// fresh one is under way: neither ends the wait, and the fresh reading
/// lands the copy.
#[test]
fn reconnect_copy_ignores_cached_idle_boundary() {
    let mut edits = FlashEdits::default();
    let cached = listing(&[2, 3, 4], &[5], FlashWrite::Idle);
    let cached_at = later();
    edits.reading(&cached, cached_at);
    let attempt = edits.begin(Some(copy_of_profile_2())).expect("idle");
    edits.answered(attempt, Ok(()));
    edits.agent_left();

    assert_eq!(edits.reading(&cached, cached_at), None);
    assert!(
        edits.busy(),
        "the cached listing predates the agent's leaving"
    );
    assert_eq!(
        read(&mut edits, &listing(&[2, 3, 4, 8], &[5], FlashWrite::Idle)),
        Some(LandedCopy { from: 3, to: 8 }),
        "the fresh reading lands it"
    );
    assert!(!edits.busy());
}

#[test]
fn a_send_that_fails_is_a_refusal_and_frees_the_card() {
    let mut edits = FlashEdits::default();
    let attempt = edits.begin(None).expect("idle");
    edits.answered(attempt, Err("the agent is not running".into()));
    assert_eq!(edits.refusal(), Some("the agent is not running"));
    assert!(edits.begin(None).is_some());
    assert_eq!(edits.refusal(), None, "a new edit clears the refusal");
}

#[test]
fn only_a_listed_profile_can_be_copied_from() {
    let profiles = listing(&[2, 3, 4], &[], FlashWrite::Idle);
    assert!(PendingCopy::of(&profiles, profile(3)).is_some());
    assert!(
        PendingCopy::of(&profiles, profile(5)).is_none(),
        "an empty slot"
    );
}

#[test]
fn a_change_of_dpi_modes_waits_for_a_reading_that_shows_it() {
    let mut edits = FlashEdits::default();
    let attempt = edits.begin_modes().expect("idle");
    edits.answered(attempt, Ok(()));
    assert!(edits.busy(), "the answer alone shows nothing");
    assert!(edits.awaits_modes());

    let idle = listing(&[2, 3, 4], &[5], FlashWrite::Idle);
    read(&mut edits, &idle);
    assert!(edits.busy(), "the first idle reading may predate the write");
    read(&mut edits, &idle);
    assert!(!edits.busy(), "the second began after the answer");
}

#[test]
fn a_seen_modes_write_ends_on_the_idle_reading_after_it() {
    let mut edits = FlashEdits::default();
    edits.dpi_saved();
    read(&mut edits, &listing(&[2, 3, 4], &[5], FlashWrite::Writing));
    assert!(edits.busy());
    read(&mut edits, &listing(&[2, 3, 4], &[5], FlashWrite::Idle));
    assert!(!edits.busy());
}

#[test]
fn a_failed_modes_write_frees_the_presets() {
    let mut edits = FlashEdits::default();
    edits.dpi_saved();
    read(
        &mut edits,
        &listing(&[2, 3, 4], &[5], FlashWrite::Failed("gone".into())),
    );
    assert!(!edits.busy());
}

#[test]
fn a_refused_modes_change_waits_for_nothing() {
    let mut edits = FlashEdits::default();
    let attempt = edits.begin_modes().expect("idle");
    edits.answered(attempt, Err("refused".into()));
    assert!(!edits.busy());
    assert_eq!(edits.refusal(), Some("refused"));
}

#[test]
fn a_modes_wait_restarts_when_the_agent_leaves() {
    let mut edits = FlashEdits::default();
    edits.dpi_saved();
    let idle = listing(&[2, 3, 4], &[5], FlashWrite::Idle);
    read(&mut edits, &idle);
    edits.agent_left();
    read(&mut edits, &idle);
    assert!(
        edits.busy(),
        "a reconnect may hand back a reading from before"
    );
    read(&mut edits, &idle);
    assert!(!edits.busy());
}

#[test]
fn a_dpi_save_leaves_an_edit_in_flight_alone() {
    let mut edits = FlashEdits::default();
    let attempt = edits.begin(Some(copy_of_profile_2())).expect("idle");
    edits.dpi_saved();
    edits.answered(attempt, Ok(()));
    assert!(!edits.awaits_modes(), "the copy's wait goes on");
    assert!(edits.busy());
}
