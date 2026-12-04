use objc2_foundation::NSArray;

use super::*;
use crate::inject::space_switch::Outcome;

#[test]
fn dock_swipe_encodes_both_directions_and_balanced_phases() {
    for (direction, progress, velocity) in [
        (Direction::Previous, -1.0_f64, -9999.0_f64),
        (Direction::Next, 1.0_f64, 9999.0_f64),
    ] {
        let events = field_swipe_events(direction).expect("CGEvent allocation");
        for (event, phase) in events.iter().zip([1, 4]) {
            assert_eq!(CGEvent::r#type(Some(event)), CGEventType(30));
            for (field, expected) in [(55, 30), (110, 23), (123, 1), (132, phase)] {
                assert_eq!(
                    CGEvent::integer_value_field(Some(event), CGEventField(field)),
                    expected
                );
            }
            assert_eq!(
                CGEvent::double_value_field(Some(event), CGEventField(124)).to_bits(),
                progress.to_bits()
            );
            assert_eq!(
                CGEvent::double_value_field(Some(event), CGEventField(129)).to_bits(),
                velocity.to_bits()
            );
            assert_eq!(
                CGEvent::integer_value_field(Some(event), CGEventField::EventSourceUserData),
                crate::inject::SYNTHETIC_EVENT_USER_DATA
            );
        }
    }
}

type CopyHidEvent = unsafe extern "C" fn(*const CGEvent) -> *mut AnyObject;

/// `CGEventCopyIOHIDEvent`, when this macOS has every HID swipe API. Older
/// macOS lacks them, and then reads the field layout.
fn hid_swipe_reader() -> Option<CopyHidEvent> {
    let setter_available = app_services::sky_light_symbol(c"SLEventSetIOHIDEvent").is_some();
    let class_available = AnyClass::get(c"HIDEvent").is_some();
    let copy_hid = app_services_symbol(c"CGEventCopyIOHIDEvent");
    eprintln!(
        "HID swipe test availability: class={class_available}, setter={setter_available}, copy={}",
        copy_hid.is_some()
    );
    let Some(copy_hid) = copy_hid.filter(|_| class_available && setter_available) else {
        assert_eq!(
            *DOCK_SWIPE_LAYOUT,
            DockSwipeLayout::Fields,
            "the HID-event layout requires the HID swipe APIs"
        );
        eprintln!("HID swipe assertions skipped: private APIs unavailable on this older macOS");
        return None;
    };
    // SAFETY: CGEventCopyIOHIDEvent returns a +1 HIDEvent, as documented
    // by Mac Mouse Fix's CGEventHIDEventBridge.m at f92d2d53a.
    Some(unsafe { std::mem::transmute::<*mut c_void, CopyHidEvent>(copy_hid) })
}

/// What a Dock swipe's attached `IOHIDEvent` carries.
#[derive(Debug)]
struct HidSwipeReading {
    phase: u32,
    progress: f64,
    /// The X and Y of the velocity child, which only an end phase has.
    velocity: Option<(f64, f64)>,
}

fn read_hid_swipe(copy_hid: CopyHidEvent, event: &CGEvent) -> HidSwipeReading {
    assert_eq!(CGEvent::r#type(Some(event)), CGEventType(30));
    assert_eq!(
        CGEvent::integer_value_field(Some(event), CGEventField::EventSourceUserData),
        crate::inject::SYNTHETIC_EVENT_USER_DATA
    );
    // SAFETY: event is live; the Copy API returns a retained HIDEvent or null.
    let hid = unsafe { copy_hid(&raw const *event) };
    // SAFETY: adopt the Copy-rule reference once; Retained releases the HIDEvent.
    let hid = unsafe { Retained::from_raw(hid) }.expect("attached HIDEvent");
    // SAFETY: HIDEvent.options returns uint32_t.
    let options: u32 = unsafe { msg_send![&*hid, options] };
    assert_eq!(options & ((1 << 24) - 1), 0, "only the phase is encoded");
    // SAFETY: HIDEvent's integer getter returns NSInteger for this field.
    let motion: isize = unsafe { msg_send![&*hid, integerValueForField: HID_FIELD_MOTION] };
    // SAFETY: HIDEvent's integer getter returns NSInteger for this field.
    let flavor: isize = unsafe { msg_send![&*hid, integerValueForField: HID_FIELD_FLAVOR] };
    assert_eq!(motion, HID_MOTION_HORIZONTAL);
    assert_eq!(flavor, HID_FLAVOR_DOCK_PRIMARY);
    // SAFETY: HIDEvent's progress getter returns double.
    let progress: f64 = unsafe { msg_send![&*hid, doubleValueForField: HID_FIELD_PROGRESS] };
    // SAFETY: HIDEvent.children returns a nullable NSArray of HIDEvent objects.
    let children: Option<Retained<NSArray<AnyObject>>> = unsafe { msg_send![&*hid, children] };
    assert!(
        children.as_ref().map_or(0, |children| children.len()) <= 1,
        "at most one velocity child"
    );
    let velocity = children
        .and_then(|children| children.firstObject())
        .map(|velocity| {
            // SAFETY: the child is a live HIDEvent; its X getter returns double.
            let vx: f64 =
                unsafe { msg_send![&*velocity, doubleValueForField: HID_FIELD_VELOCITY_X] };
            // SAFETY: the child is a live HIDEvent; its Y getter returns double.
            let vy: f64 =
                unsafe { msg_send![&*velocity, doubleValueForField: HID_FIELD_VELOCITY_Y] };
            (vx, vy)
        });
    HidSwipeReading {
        phase: options >> 24,
        progress,
        velocity,
    }
}

#[test]
fn hid_dock_swipe_attaches_balanced_phases_for_both_scroll_directions() {
    autoreleasepool(|_| {
        let Some(copy_hid) = hid_swipe_reader() else {
            return;
        };
        for (natural, direction, expected_progress, expected_velocity) in [
            (true, Direction::Previous, 1.0_f64, 9999.0_f64),
            (true, Direction::Next, -1.0, -9999.0),
            (false, Direction::Previous, -1.0, -9999.0),
            (false, Direction::Next, 1.0, 9999.0),
        ] {
            let events = hid_swipe_events(direction, natural).expect("HIDEvent-backed CGEvents");
            for (event, phase) in events.iter().zip([1_u32, 4_u32]) {
                let reading = read_hid_swipe(copy_hid, event);
                assert_eq!(reading.phase, phase, "encoded begin/end phase");
                assert_eq!(
                    reading.progress.to_bits(),
                    expected_progress.to_bits(),
                    "natural={natural}, direction={direction:?}"
                );
                assert_eq!(
                    reading.velocity.map(|(x, y)| (x.to_bits(), y.to_bits())),
                    (phase == 4)
                        .then_some((expected_velocity.to_bits(), expected_velocity.to_bits())),
                    "only the end phase carries one velocity child"
                );
            }
        }
        eprintln!("HID swipe assertions executed: both directions, both preferences, both phases");
    });
}

#[test]
fn hid_slide_frames_carry_the_flipped_progress_and_an_exit_velocity_on_end() {
    autoreleasepool(|_| {
        let Some(copy_hid) = hid_swipe_reader() else {
            return;
        };
        for natural in [true, false] {
            let flip = if natural { -1.0 } else { 1.0 };
            for direction in [Direction::Previous, Direction::Next] {
                let frames = space_switch::slide(direction);
                let events = hid_slide_events(&frames, natural).expect("HIDEvent-backed CGEvents");
                assert_eq!(events.len(), frames.len());
                for ((at, event), frame) in events.iter().zip(&frames) {
                    assert_eq!(*at, frame.at);
                    let reading = read_hid_swipe(copy_hid, event);
                    assert_eq!(reading.phase, slide_phase(frame.phase), "{frame:?}");
                    // The attached event may round the progress it stores.
                    let expected = flip * frame.progress;
                    assert!(
                        (reading.progress - expected).abs() < 1e-4,
                        "natural={natural}: {reading:?} vs {expected}"
                    );
                    let exit =
                        (frame.phase == SlidePhase::Ended).then(|| expected.signum() * 9999.0);
                    assert_eq!(
                        reading.velocity.map(|(x, y)| (x.to_bits(), y.to_bits())),
                        exit.map(|v: f64| (v.to_bits(), v.to_bits())),
                        "natural={natural}: {frame:?}"
                    );
                }
            }
        }
        eprintln!("HID slide assertions executed: both directions, both preferences");
    });
}

#[test]
fn slide_frames_carry_progress_phase_and_an_exit_velocity_on_end() {
    for (phase, value) in [
        (SlidePhase::Began, 1),
        (SlidePhase::Changed, 2),
        (SlidePhase::Ended, 4),
    ] {
        let frame = SlideFrame {
            phase,
            progress: -0.25,
            at: Duration::ZERO,
        };
        let event = slide_event(frame).expect("CGEvent allocation");
        assert_eq!(CGEvent::r#type(Some(&event)), CGEventType(30));
        for (field, expected) in [(110, 23), (123, 1), (165, 1), (132, value), (134, value)] {
            assert_eq!(
                CGEvent::integer_value_field(Some(&event), CGEventField(field)),
                expected
            );
        }
        assert_eq!(
            CGEvent::double_value_field(Some(&event), CGEventField(124)).to_bits(),
            (-0.25_f64).to_bits()
        );
        assert_eq!(
            CGEvent::integer_value_field(Some(&event), CGEventField(135)),
            i64::from((-0.25_f32).to_bits())
        );
        assert_eq!(
            CGEvent::integer_value_field(Some(&event), CGEventField::EventSourceUserData),
            crate::inject::SYNTHETIC_EVENT_USER_DATA
        );
        let velocity = CGEvent::double_value_field(Some(&event), CGEventField(129));
        if phase == SlidePhase::Ended {
            assert_eq!(velocity.to_bits(), (-9999.0_f64).to_bits());
        } else {
            assert_eq!(velocity.to_bits(), 0.0_f64.to_bits());
        }
    }
}

#[test]
fn an_instant_switch_keeps_its_two_frames() {
    for direction in [Direction::Previous, Direction::Next] {
        let output =
            Output::prepare(DesktopSwitch::Instant, direction).expect("CGEvent allocation");
        assert!(matches!(output, Output::Instant(_)), "{direction:?}");
    }
}

#[test]
fn the_host_choice_decides_how_the_next_switch_posts() {
    // A switch reads the choice when it starts. No other test reads or sets
    // it, so this test may change it, and it ends on the default.
    assert_eq!(
        desktop_switch(),
        DesktopSwitch::Instant,
        "switches stay instant until the host chooses"
    );
    set_desktop_switch(DesktopSwitch::Animated);
    assert_eq!(desktop_switch(), DesktopSwitch::Animated);
    set_desktop_switch(DesktopSwitch::Instant);
    assert_eq!(desktop_switch(), DesktopSwitch::Instant);
}

#[test]
fn an_animated_switch_prepares_every_slide_frame_with_its_time() {
    // Posting at those times is `space_switch::pace`, tested with a fake clock.
    // With the user's Space shortcut enabled the slide is its fallback, so
    // either way the switch carries every frame.
    for direction in [Direction::Previous, Direction::Next] {
        let output =
            Output::prepare(DesktopSwitch::Animated, direction).expect("CGEvent allocation");
        let frames = match output {
            Output::Slide(frames) => frames,
            Output::Shortcut { fallback, .. } => fallback,
            Output::Instant(_) => panic!("an animated switch slides: {direction:?}"),
        };
        let expected = space_switch::slide(direction);
        assert_eq!(frames.len(), expected.len());
        for ((at, event), frame) in frames.iter().zip(&expected) {
            assert_eq!(*at, frame.at);
            if *DOCK_SWIPE_LAYOUT == DockSwipeLayout::HidEvent {
                // The HID slide test reads the attached events.
                continue;
            }
            assert_eq!(
                CGEvent::integer_value_field(Some(event), CGEventField(132)),
                i64::from(slide_phase(frame.phase))
            );
            // The event keeps its progress at f32 precision, as the Dock reads it.
            let progress = CGEvent::double_value_field(Some(event), CGEventField(124));
            assert!(
                (progress - frame.progress).abs() < 1e-6,
                "{progress} vs {frame:?}"
            );
            assert_eq!(
                CGEvent::integer_value_field(Some(event), CGEventField(135)),
                i64::from(slide_progress_bits(frame.progress))
            );
        }
    }
}

/// A display configuration as Quartz would report it, one
/// `(display, primary, mirrors)` row per mirrored display. A display without
/// a row is unmirrored.
struct Displays(&'static [(u32, u32, u32)]);

impl Displays {
    fn row(&self, display: u32) -> Option<&(u32, u32, u32)> {
        self.0.iter().find(|row| row.0 == display)
    }

    /// The target for a cursor that lies on all of `hits`.
    fn cursor_target<const N: usize>(&self, hits: [u32; N]) -> Option<u32> {
        mirror_set(hits.map(|display| self.root(display)))
    }
}

impl MirrorSets for Displays {
    fn primary(&self, display: u32) -> u32 {
        self.row(display).map_or(display, |row| row.1)
    }

    fn mirrors(&self, display: u32) -> u32 {
        self.row(display).map_or(0, |row| row.2)
    }
}

#[test]
fn a_hardware_mirror_and_its_primary_are_one_cursor_display() {
    // #2147: the external display (3) is the primary and the built-in (1)
    // its hardware mirror. The cursor lies on both.
    let displays = Displays(&[(3, 3, 0), (1, 3, 3)]);
    assert_eq!(displays.cursor_target([3, 1]), Some(3));
    // The primary alone names the set when `mirrors` reports nothing.
    let primary_only = Displays(&[(3, 3, 0), (1, 3, 0)]);
    assert_eq!(primary_only.cursor_target([3, 1]), Some(3));
}

#[test]
fn a_software_mirror_resolves_to_the_display_it_copies() {
    let displays = Displays(&[(4, 4, 0), (2, 2, 4)]);
    assert_eq!(displays.cursor_target([4, 2]), Some(4));
}

#[test]
fn a_hardware_set_that_copies_a_display_resolves_through_its_primary() {
    // 1 is a hardware mirror of 3, and 3 a software mirror of 4.
    let displays = Displays(&[(1, 3, 3), (3, 3, 4), (4, 4, 0)]);
    assert_eq!(displays.root(1), 4);
    assert_eq!(displays.cursor_target([4, 3, 1]), Some(4));
}

#[test]
fn an_unmirrored_display_is_its_own_cursor_display() {
    assert_eq!(Displays(&[]).cursor_target([5]), Some(5));
}

#[test]
fn no_display_or_two_mirror_sets_fail_closed() {
    let unmirrored = Displays(&[]);
    assert_eq!(unmirrored.cursor_target([]), None);
    assert_eq!(unmirrored.cursor_target([0]), None);
    assert_eq!(unmirrored.cursor_target([3, 0]), None);
    assert_eq!(unmirrored.cursor_target([3, 1]), None);
}

#[test]
fn every_live_unmirrored_display_is_its_own_root() {
    let displays = CGDisplay::active_displays().unwrap_or_default();
    if displays.is_empty() {
        eprintln!("mirror-root assertions skipped: no active display");
    }
    for display in displays {
        if !CGDisplay::new(display).is_in_mirror_set() {
            assert_eq!(Quartz.root(display), display);
        }
    }
}

/// Opt-in hardware test. Run in a logged-in macOS session with Accessibility
/// granted to the test host, a next Space on the pointer's display, and no
/// concurrent trackpad/keyboard Space switching. For each switch style,
/// switches right, then left back to the original Space. A failure can leave
/// the display on the next Space; never changes keyboard settings, moves the
/// cursor, or retries.
#[test]
#[ignore = "changes the current macOS Space; requires explicit interactive execution"]
fn interactive_space_round_trip() {
    for switch in [DesktopSwitch::Instant, DesktopSwitch::Animated] {
        autoreleasepool(|_| {
            let display_id = cursor_display().expect("one unambiguous pointer display");
            let mut backend = Native::new(display_id, switch).expect("Space SPI available");
            let before = backend.state().expect("read initial display state");
            let result = space_switch::run(&mut backend, Direction::Next, PostGate::for_test())
                .expect("Space switch confirmed");
            let Outcome::Reached(target) = result else {
                panic!("move to a Space with a right-hand neighbor before running this test");
            };
            let after = backend.state().expect("read final display state");
            assert_eq!(after.display, before.display);
            assert_eq!(after.current, target);
            assert_ne!(after.current, before.current);
            assert_eq!(cursor_display(), Some(display_id));
            // Give the reverse transaction its own observer and deadline. The
            // expectation is the original native ID, not the direction encoder.
            let mut reverse = Native::new(display_id, switch).expect("Space SPI available");
            assert_eq!(
                space_switch::run(&mut reverse, Direction::Previous, PostGate::for_test())
                    .expect("reverse Space switch confirmed"),
                Outcome::Reached(before.current)
            );
            assert_eq!(
                reverse.state().expect("read restored display state"),
                before
            );
            assert_eq!(cursor_display(), Some(display_id));
        });
    }
}

const ROOM: Room = Room {
    previous: 5,
    next: 5,
};

#[test]
fn pan_settles_on_the_nearest_space_and_a_flick_always_commits() {
    let t = PanTuning::default();
    let commit = |target| Release {
        phase: HID_PHASE_ENDED,
        target,
        speed: t.commit_speed,
    };
    let back = Release {
        phase: HID_PHASE_CANCELLED,
        target: 0.0,
        speed: t.snap_back_speed,
    };
    // Past half a Space: commit onto the neighbour, however slowly it was released.
    assert_eq!(release(0.8, 0.001, 1.5, ROOM, &t), commit(1.5));
    assert_eq!(release(-0.8, -0.001, 1.5, ROOM, &t), commit(-1.5));
    // Short of half: return, unless the last motion was a flick onward.
    assert_eq!(release(0.3, 0.001, 1.5, ROOM, &t), back);
    assert_eq!(release(0.3, 0.05, 1.5, ROOM, &t), commit(1.5));
    // A flick back against the pan is not a commit.
    assert_eq!(release(0.3, -0.05, 1.5, ROOM, &t), back);
    assert_eq!(release(0.0, 0.0, 1.5, ROOM, &t), back);
}

#[test]
fn pan_release_follows_the_tuning() {
    let t = PanTuning {
        commit_distance_percent: 20,
        commit_speed: 40,
        snap_back_speed: 7,
        flick_threshold_permille: 100,
        ..PanTuning::default()
    };
    // 0.4 of a 1.5-wide Space is past the 20% commit distance.
    assert_eq!(release(0.4, 0.001, 1.5, ROOM, &t).speed, 40);
    // A frame of 0.05 is below the raised flick threshold; 0.1 is a flick.
    assert_eq!(release(0.1, 0.05, 1.5, ROOM, &t).speed, 7);
    assert_eq!(release(0.1, 0.1, 1.5, ROOM, &t).phase, HID_PHASE_ENDED);
}

#[test]
fn a_pan_across_several_spaces_lands_on_the_nearest_one() {
    let t = PanTuning::default();
    let landed = |offset, last_delta, room| {
        let r = release(offset, last_delta, 1.5, room, &t);
        (r.target / 1.5, r.phase)
    };
    // 2.3 Spaces: the partial 0.3 is short of half, so it lands two over.
    assert_eq!(landed(3.45, 0.001, ROOM), (2.0, HID_PHASE_ENDED));
    assert_eq!(landed(-3.45, -0.001, ROOM), (-2.0, HID_PHASE_ENDED));
    // 2.6 Spaces, or 2.3 ending on a flick onward, lands three over.
    assert_eq!(landed(3.9, 0.001, ROOM), (3.0, HID_PHASE_ENDED));
    assert_eq!(landed(3.45, 0.05, ROOM), (3.0, HID_PHASE_ENDED));
    // Never past the last Space on that side.
    let edge = Room {
        previous: 1,
        next: 2,
    };
    assert_eq!(landed(6.0, 0.001, edge), (1.0, HID_PHASE_ENDED));
    assert_eq!(landed(-6.0, -0.001, edge), (-2.0, HID_PHASE_ENDED));
    // No Space on that side at all: return.
    let first = Room {
        previous: 0,
        next: 3,
    };
    assert_eq!(landed(3.0, 0.001, first), (0.0, HID_PHASE_CANCELLED));
}

#[test]
fn a_pan_lands_each_whole_space_it_reaches() {
    // Hand over just before the next Space is fully in view.
    assert_eq!(crossed(1.4, 1.5, ROOM), None);
    assert_eq!(crossed(1.5, 1.5, ROOM), Some(1.0));
    assert_eq!(crossed(-1.6, 1.5, ROOM), Some(-1.0));
    // No Space beyond the edge: the Dock rubber-bands instead.
    let first = Room {
        previous: 0,
        next: 1,
    };
    assert_eq!(crossed(2.0, 1.5, first), None);
    assert_eq!(crossed(-2.0, 1.5, first), Some(-1.0));
}

#[test]
fn a_fast_pan_never_shows_past_the_next_space() {
    assert_eq!(reach(5.0, 1.5, ROOM), 1.5 * RELAY_AT);
    assert_eq!(reach(-5.0, 1.5, ROOM), -1.5 * RELAY_AT);
    assert_eq!(reach(0.4, 1.5, ROOM), 0.4);
    // Toward a side with no Space: only a short stretch.
    let first = Room {
        previous: 0,
        next: 1,
    };
    assert_eq!(reach(5.0, 1.5, first), 1.5 * EDGE_STRETCH);
    // The clamped progress still hands over.
    assert_eq!(crossed(reach(5.0, 1.5, ROOM), 1.5, ROOM), Some(1.0));
}

#[test]
fn the_room_is_counted_from_the_current_space() {
    let state = SpaceState {
        display: "display-a".into(),
        current: 3,
        ordered: vec![1, 2, 3, 4],
    };
    assert_eq!(
        room_of(&state),
        Some(Room {
            previous: 2,
            next: 1
        })
    );
}

#[test]
fn a_pan_that_rested_before_release_is_no_flick() {
    let t = PanTuning::default();
    let quick = release_velocity(0.05, Duration::from_millis(10));
    let rested = release_velocity(0.05, Duration::from_millis(500));
    assert_eq!(release(0.3, quick, 1.5, ROOM, &t).phase, HID_PHASE_ENDED);
    assert_eq!(
        release(0.3, rested, 1.5, ROOM, &t).phase,
        HID_PHASE_CANCELLED,
        "short of the commit distance and no longer moving: back"
    );
}
