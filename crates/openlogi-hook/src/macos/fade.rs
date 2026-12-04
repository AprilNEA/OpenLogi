//! Fading pointer motion back in after a gesture: for a short while every
//! mouse move the HID tap sees is cut to a fraction of its distance.

use std::cell::Cell;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use core_graphics::event::{CGEvent, CGEventType, EventField};
use foreign_types_shared::ForeignType as _;
use objc2_core_foundation::CGPoint;
use openlogi_core::config::{CursorFade, FadeEasing};

use super::sender::{event_sender_id, sender_device_info};

/// Milliseconds are counted from here, so zero can mean "no fade".
static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

/// The fade in force: when it started (zero: none) and its settings, packed
/// so the tap callback reads them without a lock.
static STARTED_MS: AtomicU64 = AtomicU64::new(0);
static SETTINGS: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    u64::try_from(EPOCH.elapsed().as_millis()).unwrap_or(u64::MAX - 1) + 1
}

fn pack(fade: CursorFade) -> u64 {
    (u64::from(fade.duration_ms) << 32)
        | (u64::from(fade.start_percent) << 16)
        | easing_index(fade.easing)
}

fn easing_index(easing: FadeEasing) -> u64 {
    FadeEasing::ALL
        .iter()
        .position(|candidate| *candidate == easing)
        .and_then(|index| u64::try_from(index).ok())
        .unwrap_or(0)
}

fn unpack(packed: u64) -> CursorFade {
    let field = |shift: u32| u16::try_from((packed >> shift) & 0xffff).unwrap_or(u16::MAX);
    CursorFade {
        duration_ms: field(32),
        start_percent: field(16),
        easing: FadeEasing::ALL
            .get(usize::from(field(0)))
            .copied()
            .unwrap_or_default(),
    }
}

/// Start a fade now. Called off the tap, when a gesture ends.
pub(crate) fn start(fade: CursorFade) {
    let fade = fade.clamped();
    if fade.duration_ms == 0 {
        return;
    }
    SETTINGS.store(pack(fade), Ordering::Relaxed);
    STARTED_MS.store(now_ms(), Ordering::Release);
}

thread_local! {
    /// Which fade the tap thread is following, and where it last put the
    /// cursor: each move is scaled from there. The tap callback runs on one
    /// thread, so this needs no lock.
    static FOLLOWING: Cell<(u64, Option<(f64, f64)>)> = const { Cell::new((0, None)) };
}

/// Tap callback side: scale `event`, when it is a move, by the fade in
/// force, if any. Never blocks.
pub(super) fn apply(etype: CGEventType, event: &CGEvent) {
    if !matches!(
        etype,
        CGEventType::MouseMoved
            | CGEventType::LeftMouseDragged
            | CGEventType::RightMouseDragged
            | CGEventType::OtherMouseDragged
    ) {
        return;
    }
    let started = STARTED_MS.load(Ordering::Acquire);
    if started == 0 {
        return;
    }
    let speed = unpack(SETTINGS.load(Ordering::Relaxed)).speed_at(now_ms().saturating_sub(started));
    if speed >= 1.0 {
        // Over: forget it, unless a newer fade started meanwhile.
        let _ = STARTED_MS.compare_exchange(started, 0, Ordering::AcqRel, Ordering::Relaxed);
        return;
    }
    let reported = event.location();
    // Another pointer, such as the built-in trackpad, keeps its own speed; its
    // move is still where the next faded one starts from.
    if from_other_pointer(event) {
        FOLLOWING.set((started, Some((reported.x, reported.y))));
        return;
    }
    #[expect(clippy::cast_precision_loss, reason = "a few hundred points per move")]
    let delta = (
        event.get_integer_value_field(EventField::MOUSE_EVENT_DELTA_X) as f64,
        event.get_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y) as f64,
    );
    let (fade, last) = FOLLOWING.get();
    // The first move of a fade starts from where the cursor was before it.
    let from = last
        .filter(|_| fade == started)
        .unwrap_or((reported.x - delta.0, reported.y - delta.1));
    let to = scaled_move(from, (reported.x, reported.y), speed);
    FOLLOWING.set((started, Some(to)));
    // SAFETY: `event` is the live CGEventRef the tap handed to the callback;
    // the objc2 type is the same opaque CGEvent behind a different binding.
    let typed = unsafe { &*event.as_ptr().cast::<objc2_core_graphics::CGEvent>() };
    objc2_core_graphics::CGEvent::set_location(Some(typed), CGPoint { x: to.0, y: to.1 });
    #[expect(clippy::cast_possible_truncation, reason = "a scaled-down delta")]
    for (field, value) in [
        (EventField::MOUSE_EVENT_DELTA_X, delta.0),
        (EventField::MOUSE_EVENT_DELTA_Y, delta.1),
    ] {
        event.set_integer_value_field(field, (value * speed).round() as i64);
    }
}

/// Whether `event` comes from a pointer OpenLogi does not remap, such as the
/// built-in trackpad. A move macOS cannot attribute is not: it may be the
/// mouse that swiped.
fn from_other_pointer(event: &CGEvent) -> bool {
    event_sender_id(event)
        .filter(|sender| *sender != 0)
        .is_some_and(|sender| {
            !crate::source_is_remappable(Some(&sender_device_info(sender).event_device))
        })
}

/// Where the cursor goes when a move from `from` that would reach `reported`
/// runs at `speed` of its distance.
fn scaled_move(from: (f64, f64), reported: (f64, f64), speed: f64) -> (f64, f64) {
    (
        from.0 + (reported.0 - from.0) * speed,
        from.1 + (reported.1 - from.1) * speed,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_survive_packing() {
        let fade = CursorFade {
            duration_ms: 1000,
            start_percent: 35,
            easing: FadeEasing::EaseInOut,
        };
        assert_eq!(unpack(pack(fade)), fade);
    }

    #[test]
    fn a_move_covers_its_share_of_the_distance() {
        assert_eq!(scaled_move((10.0, 10.0), (30.0, 0.0), 0.5), (20.0, 5.0));
        assert_eq!(scaled_move((10.0, 10.0), (30.0, 0.0), 0.0), (10.0, 10.0));
        assert_eq!(scaled_move((10.0, 10.0), (30.0, 0.0), 1.0), (30.0, 0.0));
    }
}
