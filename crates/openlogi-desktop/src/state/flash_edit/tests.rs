use openlogi_core::binding::FlashWrite;
use openlogi_core::hid::{
    DisabledProfile, FlashProfiles, OnboardMode, OnboardProfile, OnboardState, ProfileIndex,
};

use super::{FlashEdits, LandedCopy, PendingCopy};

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
        edits.reading(&listing(&[2, 3, 4], &[5], FlashWrite::Idle)),
        None
    );
    assert!(edits.busy());
    assert_eq!(
        edits.reading(&listing(&[2, 3, 4], &[5], FlashWrite::Writing)),
        None
    );
    assert_eq!(
        edits.reading(&listing(&[2, 3, 4, 8], &[5], FlashWrite::Idle)),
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
    edits.reading(&listing(
        &[2, 3, 4],
        &[5],
        FlashWrite::Failed("gone".into()),
    ));
    assert!(!edits.busy());

    let attempt = edits.begin(Some(copy_of_profile_2())).expect("idle");
    edits.answered(attempt, Ok(()));
    edits.reading(&listing(&[2, 3, 4], &[5], FlashWrite::Pending));
    // Page 5 was stored before: enabled, not copied to.
    assert_eq!(
        edits.reading(&listing(&[2, 3, 4, 5], &[], FlashWrite::Idle)),
        None
    );
    assert!(!edits.busy(), "the write ended without a copy to show");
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
