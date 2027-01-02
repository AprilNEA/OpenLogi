use super::*;

#[test]
fn hook_error_display() {
    let errors: &[HookError] = &[
        HookError::Unsupported,
        HookError::AccessibilityDenied,
        HookError::MacOsTap("test reason".into()),
        #[cfg(target_os = "linux")]
        HookError::NoDeviceFound,
        #[cfg(target_os = "linux")]
        HookError::Linux(std::io::Error::other("test reason")),
    ];
    for e in errors {
        assert!(!e.to_string().is_empty(), "empty display for {e:?}");
    }
}

#[test]
fn mouse_event_clone_and_debug() {
    let events = [
        MouseEvent::Button {
            id: ButtonId::Back,
            pressed: true,
            device: None,
            invalidated_sources: Vec::new(),
        },
        MouseEvent::Scroll {
            delta: ScrollDelta::wheel_ticks(1.0, -1.5),
            from_trackpad: false,
            device: None,
        },
        MouseEvent::Moved {
            delta_x: 3,
            delta_y: -2,
            device: None,
        },
    ];
    for e in &events {
        let cloned = e.clone();
        let _ = format!("{e:?}");
        let _ = format!("{cloned:?}");
    }
}

/// Guards the shared fix for #1737.
#[test]
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn negate_scroll_y_flips_only_scroll_events() {
    let scroll = MouseEvent::Scroll {
        delta: ScrollDelta::wheel_ticks(2.0, 3.0),
        from_trackpad: false,
        device: None,
    };
    assert_eq!(
        negate_scroll_y(scroll),
        MouseEvent::Scroll {
            delta: ScrollDelta::wheel_ticks(2.0, -3.0),
            from_trackpad: false,
            device: None,
        }
    );

    let moved = MouseEvent::Moved {
        delta_x: 1,
        delta_y: 2,
        device: None,
    };
    assert_eq!(negate_scroll_y(moved.clone()), moved);
}

/// The desktop must see the wheel reversed exactly once (#1737).
#[test]
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn delivery_reverses_the_callback_delta_and_only_a_forwarded_native_event() {
    let cases = [
        (true, EventDisposition::PassThrough, -3.0, true),
        (true, EventDisposition::Suppress, -3.0, false),
        (false, EventDisposition::PassThrough, 3.0, false),
        (false, EventDisposition::Suppress, 3.0, false),
    ];
    for (invert, disposition, seen_y, invert_native) in cases {
        let event = HookEvent::Mouse(MouseEvent::Scroll {
            delta: ScrollDelta::wheel_ticks(2.0, 3.0),
            from_trackpad: false,
            device: None,
        });
        let mut seen = None;
        let delivery = Delivery::run(event, invert, |hook_event| {
            seen = Some(hook_event);
            disposition
        });
        assert_eq!(
            delivery,
            Delivery {
                disposition,
                invert_native
            },
            "invert={invert} {disposition:?}"
        );
        assert!(
            matches!(
                seen,
                Some(HookEvent::Mouse(MouseEvent::Scroll { delta, .. }))
                    if delta == ScrollDelta::wheel_ticks(2.0, seen_y)
            ),
            "invert={invert} {disposition:?}: callback saw {seen:?}"
        );
    }
}

#[test]
fn event_disposition_equality() {
    assert_eq!(EventDisposition::PassThrough, EventDisposition::PassThrough);
    assert_eq!(EventDisposition::Suppress, EventDisposition::Suppress);
    assert_ne!(EventDisposition::PassThrough, EventDisposition::Suppress);
}

/// Remap policy is fail-closed.
#[test]
fn source_is_remappable_policy() {
    assert!(!source_is_remappable(None));

    let trackpad = EventDevice {
        vendor_id: Some(0),
        product_id: None,
        product_name: Some("Apple Internal Keyboard / Trackpad".into()),
    };
    assert!(!source_is_remappable(Some(&trackpad)));

    let apple_mouse = EventDevice {
        vendor_id: Some(0x05ac),
        product_id: Some(0x030d),
        product_name: Some("Magic Mouse".into()),
    };
    assert!(!source_is_remappable(Some(&apple_mouse)));

    let logi = EventDevice {
        vendor_id: Some(LOGITECH_VENDOR_ID),
        product_id: Some(0xb034),
        product_name: Some("MX Master 3S".into()),
    };
    assert!(source_is_remappable(Some(&logi)));

    let logi_by_name = EventDevice {
        vendor_id: None,
        product_id: None,
        product_name: Some("Logitech USB Receiver".into()),
    };
    assert!(source_is_remappable(Some(&logi_by_name)));

    // A Logitech touchpad exposing a mouse HID interface must stay excluded
    // by name even though its vendor id alone would make `is_logitech` true —
    // trackpad exclusion has to be checked before, not instead of, brand.
    let logi_trackpad = EventDevice {
        vendor_id: Some(LOGITECH_VENDOR_ID),
        product_id: Some(0xb00c),
        product_name: Some("Logitech Trackpad".into()),
    };
    assert!(!source_is_remappable(Some(&logi_trackpad)));
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
#[test]
fn unsupported_start_returns_unsupported() {
    use std::assert_matches;

    // Asserted via `.err()` because `Hook` itself has no `Debug` impl to print.
    let result = Hook::start(|_| EventDisposition::PassThrough);
    assert_matches!(result.err(), Some(HookError::Unsupported));
}

/// `WH_MOUSE_LL` needs no grant on Windows, and a headless Linux CI env fails
/// with `NoDeviceFound`.
#[cfg(any(target_os = "linux", target_os = "windows"))]
#[test]
fn supported_start_does_not_return_unsupported() {
    let result = Hook::start(|_| EventDisposition::PassThrough);
    assert!(
        !matches!(result, Err(HookError::Unsupported)),
        "Hook::start returned Unsupported on a supported platform"
    );
    if let Ok(hook) = result {
        hook.stop();
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn non_macos_has_accessibility_is_true() {
    assert!(Hook::has_accessibility());
}

fn tap(owner: Option<&str>, location: TapLocation, active: bool, enabled: bool) -> EventTapInfo {
    EventTapInfo {
        tap_id: 1,
        location,
        active,
        enabled,
        owner_pid: openlogi_core::app::ProcessId::new(100).unwrap(),
        owner_name: owner.map(str::to_owned),
        target_pid: None,
    }
}

#[test]
fn gates_input_requires_active_enabled_hid() {
    assert!(tap(None, TapLocation::Hid, true, true).gates_input());
    // listen-only, disabled, or session-level cannot stall the HID stream.
    assert!(!tap(None, TapLocation::Hid, false, true).gates_input());
    assert!(!tap(None, TapLocation::Hid, true, false).gates_input());
    assert!(!tap(None, TapLocation::Session, true, true).gates_input());
}

#[test]
fn known_input_conflict_matches_curated_list() {
    let hid = |owner| tap(Some(owner), TapLocation::Hid, true, true);
    assert_eq!(
        hid("logioptionsplus_agent").known_input_conflict(),
        Some("Logi Options+")
    );
    assert_eq!(
        hid("BetterMouse").known_input_conflict(),
        Some("BetterMouse")
    );
    assert_eq!(hid("SteerMouse").known_input_conflict(), Some("SteerMouse"));
    assert_eq!(hid("Raycast").known_input_conflict(), None);
    assert_eq!(
        tap(None, TapLocation::Hid, true, true).known_input_conflict(),
        None
    );
}

#[test]
fn only_known_and_unequal_ids_make_two_devices_differ() {
    let device = |product_id, name: &str| EventDevice {
        vendor_id: Some(0x046d),
        product_id,
        product_name: Some(name.to_owned()),
    };
    let mouse = device(Some(0xb042), "MX Master 4");
    assert!(mouse.differs_from(&device(Some(0xb03c), "G309")));
    assert!(
        !mouse.differs_from(&device(Some(0xb042), "Renamed")),
        "a name is not an identity"
    );
    assert!(!mouse.differs_from(&device(None, "G309")));
    assert!(!EventDevice::default().differs_from(&mouse));
}
