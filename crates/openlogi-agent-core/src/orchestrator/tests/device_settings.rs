//! Per-device settings the orchestrator derives: wheel mode, host-switch links and the DPI cycle.

use std::collections::BTreeSet;

use openlogi_core::device::UnitId;

use std::sync::atomic::{AtomicUsize, Ordering};

use openlogi_core::hid::{HidppOperation, WriteError};
use openlogi_hid::reprog_controls::{BACK_CIDS, ControlId};
use openlogi_hid::session::gesture::MainWheelDivert;
use openlogi_hook::ScrollInversion;

use crate::orchestrator::devices::{WheelVote, reverse_source};

use super::*;
use crate::receiver_access::ExclusiveAccessReason;
use crate::test_support::{in_time, publish_dpi_mouse};

/// The set the hook would get if it reversed exactly `dev`'s source.
fn reversing(dev: &AgentDevice) -> ScrollInversion {
    let mut inversion = ScrollInversion::default();
    let source = dev.transport.expect("a test mouse has a source");
    inversion.insert(source);
    inversion
}

/// Whether `orch` last told the hook to reverse the wheel of `source`.
fn publishes(orch: &Orchestrator, source: UsbId) -> bool {
    orch.publications
        .scroll_inversion
        .lock()
        .expect("published inversion")
        .contains(source)
}

/// A wheel-hold button scrolls sideways the way its main wheel scrolls: with
/// the native invert bit, as the link it is reached by is set; without it, as
/// the hook reverses it from the same link setting.
#[test]
fn held_wheel_inversion_follows_the_main_wheel_on_its_link() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.invert_scroll = true;
    });
    let mut device = dev("a", 1, true);
    assert!(
        !wheel_inverted(&config, &device),
        "unknown capabilities invert nothing"
    );
    device.capabilities = Some(Capabilities {
        scroll_inversion: true,
        ..Capabilities::default()
    });
    assert!(wheel_inverted(&config, &device));
    let mut link = LinkConfig::default();
    link.overrides.invert_scroll = Some(false);
    config
        .devices
        .get_mut("a")
        .expect("device entry")
        .links
        .insert(stable_id(&device).route_key(), link);
    assert!(
        !wheel_inverted(&config, &device),
        "the link's override is what the firmware is written"
    );
    device.capabilities = Some(Capabilities {
        scroll_inversion: false,
        ..Capabilities::default()
    });
    assert!(
        !wheel_inverted(&config, &device),
        "the hook also follows the link override"
    );
}

#[test]
fn disabling_a_reversed_mouse_never_writes_its_firmware() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.invert_scroll = true;
    });
    let mut orch = orchestrator(config.clone());
    let mut mouse = dev("mouse", 1, true);
    mouse.capabilities = Some(Capabilities {
        scroll_inversion: true,
        ..Capabilities::default()
    });
    orch.devices.push(mouse);
    orch.set_os_mouse_hook_available(true);
    orch.rebuild();
    orch.publications.wheel_writes.lock().unwrap().clear();

    config.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.enabled = false;
    });
    orch.replace_config(config.clone());
    assert!(wheel_writes_to(&orch, "mouse").is_empty());
    config.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.enabled = true;
    });
    orch.replace_config(config);
    assert!(!wheel_writes_to(&orch, "mouse").is_empty());
}

#[test]
fn a_disabled_keyboard_defers_its_fn_lock_until_enabled() {
    use crate::orchestrator::devices::configured_fn_lock;
    let keyboard = keyboard("kbd", 1, true);
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device.fn_lock = Some(true);
    });
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device.enabled = false;
    });
    assert_eq!(configured_fn_lock(&config, &keyboard), None);
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device.enabled = true;
    });
    assert_eq!(configured_fn_lock(&config, &keyboard), Some(true));
}

#[test]
fn disable_keys_reapply_distinguishes_unmanaged_empty_and_nonempty_config() {
    let mut config = Config::default();
    assert_eq!(
        configured_disabled_keys(&config, &ConfigKey::legacy_model("keyboard")),
        None
    );

    config.edit_device(&ConfigKey::legacy_model("keyboard"), |device| {
        device.disabled_keys = Some(BTreeSet::new());
    });
    assert_eq!(
        configured_disabled_keys(&config, &ConfigKey::legacy_model("keyboard")),
        Some(openlogi_hid::DisableKeysMask::EMPTY)
    );

    config.edit_device(&ConfigKey::legacy_model("keyboard"), |device| {
        device.disabled_keys = Some(BTreeSet::from([
            DisableKey::CapsLock,
            DisableKey::WindowsCommand,
        ]));
    });
    assert_eq!(
        configured_disabled_keys(&config, &ConfigKey::legacy_model("keyboard")),
        Some(
            openlogi_hid::DisableKeysMask::CAPS_LOCK
                | openlogi_hid::DisableKeysMask::WINDOWS_COMMAND
        )
    );
}

#[test]
fn configured_wheel_mode_gates_resolution_and_inversion_independently() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.scroll_resolution = Some(ScrollResolution::Low);
    });
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.invert_scroll = true;
    });
    let mut device = dev("a", 1, true);

    device.capabilities = Some(Capabilities {
        hires_wheel: true,
        scroll_inversion: false,
        ..Capabilities::default()
    });
    assert_eq!(
        configured_wheel_mode(&config, &device, true, &ScrollInversion::default()),
        Some(WheelModeChange::Resolution(ScrollResolution::Low))
    );

    device.capabilities = Some(Capabilities {
        hires_wheel: false,
        scroll_inversion: true,
        ..Capabilities::default()
    });
    // Firmware carries the inversion unless the hook reverses this wheel; then
    // the invert bit is cleared, so a zooming wheel keeps its own direction.
    assert_eq!(
        configured_wheel_mode(&config, &device, true, &ScrollInversion::default()),
        Some(WheelModeChange::Inversion(true))
    );
    assert_eq!(
        configured_wheel_mode(&config, &device, true, &reversing(&device)),
        Some(WheelModeChange::Inversion(false))
    );

    device.capabilities = None;
    assert_eq!(
        configured_wheel_mode(&config, &device, true, &ScrollInversion::default()),
        None
    );
}

#[test]
fn momentum_scrolling_diverts_the_wheel_in_high_resolution() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.smooth_wheel = true;
    });
    let mut device = dev("a", 1, true);
    device.capabilities = Some(Capabilities {
        hires_wheel: true,
        ..Capabilities::default()
    });
    let divert = |config: &Config| {
        main_wheel_divert(config, &device, true)
            .expect("the wheel is diverted")
            .high_resolution
    };
    assert!(!divert(&config));
    config.app_settings.momentum_scrolling.enabled = true;
    assert!(divert(&config));
    config.set_device_momentum_scrolling(
        &ConfigKey::legacy_model("a"),
        openlogi_core::config::MomentumScrolling::default(),
    );
    assert!(!divert(&config), "this mouse turned it off for itself");
}

#[test]
fn the_main_wheel_is_diverted_only_with_every_gate_open() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.scroll_resolution = Some(ScrollResolution::High);
    });
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.invert_scroll = true;
    });
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.smooth_wheel = true;
    });
    let wheel = Capabilities {
        hires_wheel: true,
        scroll_inversion: true,
        ..Capabilities::default()
    };
    let mut device = dev("a", 1, true);
    device.capabilities = Some(wheel);
    assert_eq!(
        main_wheel_divert(&config, &device, true),
        Some(MainWheelDivert {
            resolution: Some(ScrollResolution::High),
            inverted: Some(true),
            high_resolution: false,
        })
    );
    assert_eq!(
        configured_wheel_mode(&config, &device, true, &ScrollInversion::default()),
        None,
        "the capture session writes the mode with its divert"
    );

    assert_eq!(main_wheel_divert(&config, &device, false), None);
    // Without the hook, native inversion carries the saved direction.
    assert_eq!(
        configured_wheel_mode(&config, &device, false, &ScrollInversion::default()),
        Some(WheelModeChange::ResolutionAndInversion {
            resolution: ScrollResolution::High,
            inverted: true,
        })
    );

    config.app_settings.capture_mouse_events = false;
    assert_eq!(
        main_wheel_divert(&config, &device, true),
        None,
        "capture off"
    );
    config.app_settings.capture_mouse_events = true;

    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.enabled = false;
    });
    assert_eq!(main_wheel_divert(&config, &device, true), None, "disabled");
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.enabled = true;
    });

    device.capabilities = Some(Capabilities {
        hires_wheel: false,
        ..wheel
    });
    assert_eq!(main_wheel_divert(&config, &device, true), None, "no 0x2121");
    device.capabilities = None;
    assert_eq!(main_wheel_divert(&config, &device, true), None, "unknown");
    device.capabilities = Some(wheel);

    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.smooth_wheel = false;
    });
    assert_eq!(main_wheel_divert(&config, &device, true), None, "opted out");
}

#[test]
fn the_agent_writes_no_wheel_mode_under_a_diverting_session() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.scroll_resolution = Some(ScrollResolution::High);
    });
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.smooth_wheel = true;
    });
    let mut device = dev("a", 1, true);
    device.capabilities = Some(Capabilities {
        hires_wheel: true,
        ..Capabilities::default()
    });
    let mut orch = orchestrator(config);
    orch.set_os_mouse_hook_available(true);
    assert_eq!(orch.wheel_mode_change(&device), None);
    orch.set_os_mouse_hook_available(false);
    assert_eq!(
        orch.wheel_mode_change(&device),
        Some(WheelModeChange::Resolution(ScrollResolution::High))
    );
}

#[test]
fn configured_wheel_mode_leaves_unset_resolution_unmanaged() {
    let config = Config::default();
    let mut device = dev("a", 1, true);
    device.capabilities = Some(Capabilities {
        hires_wheel: true,
        scroll_inversion: false,
        ..Capabilities::default()
    });

    assert_eq!(
        configured_wheel_mode(&config, &device, true, &ScrollInversion::default()),
        None
    );
}

#[test]
fn native_wheel_inversion_is_cleared_only_where_software_reverses() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("inverted"), |device| {
        device.invert_scroll = true;
    });
    let mut mouse = dev("inverted", 1, true);
    mouse.capabilities = Some(Capabilities {
        hires_wheel: false,
        scroll_inversion: true,
        ..Capabilities::default()
    });
    for selected in [None, Some("inverted"), Some("plain")] {
        config.set_selected_device(selected.map(ConfigKey::legacy_model));
        assert_eq!(
            configured_wheel_mode(&config, &mouse, true, &ScrollInversion::default()),
            Some(WheelModeChange::Inversion(true)),
            "firmware carries inversion the hook does not apply (selected {selected:?})"
        );
        assert_eq!(
            configured_wheel_mode(&config, &mouse, true, &reversing(&mouse)),
            Some(WheelModeChange::Inversion(false)),
            "the hook's reversal clears the bit (selected {selected:?})"
        );
    }
}

/// Toggling Accessibility must swap firmware and software inversion without
/// leaving both on or neither on.
#[test]
fn native_wheel_hook_handoff() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.invert_scroll = true;
    });
    config.set_selected_device(Some(ConfigKey::legacy_model("a")));
    let mut device = dev("a", 1, true);
    device.capabilities = Some(Capabilities {
        scroll_inversion: true,
        ..Capabilities::default()
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![device];
    orch.current = 0;

    orch.set_os_mouse_hook_available(true);
    let hook_on = orch.wheel_mode_change(&orch.devices[0]);
    let source = orch.devices[0].transport.expect("source");
    assert_eq!(
        publishes(&orch, source),
        openlogi_hook::SOFTWARE_SCROLL_INVERSION,
        "software inversion follows the hook only where it can replace firmware"
    );

    orch.set_os_mouse_hook_available(false);
    assert_eq!(
        orch.wheel_mode_change(&orch.devices[0]),
        Some(WheelModeChange::Inversion(true)),
        "firmware carries inversion when the hook is gone"
    );
    assert!(
        !publishes(&orch, source),
        "software inversion stands down without the hook"
    );

    orch.set_os_mouse_hook_available(true);
    let hook_on_again = orch.wheel_mode_change(&orch.devices[0]);
    if openlogi_hook::SOFTWARE_SCROLL_INVERSION {
        assert_eq!(hook_on, Some(WheelModeChange::Inversion(false)));
        assert_eq!(hook_on_again, Some(WheelModeChange::Inversion(false)));
    } else {
        assert_eq!(hook_on, Some(WheelModeChange::Inversion(true)));
        assert_eq!(hook_on_again, Some(WheelModeChange::Inversion(true)));
    }
}

#[test]
fn publish_scroll_inversion_uses_the_link_override() {
    let mut device = dev("mouse", 1, true);
    device.capabilities = Some(Capabilities {
        scroll_inversion: true,
        ..Capabilities::default()
    });
    let mut config = Config::default();
    config.set_selected_device(Some(ConfigKey::legacy_model("mouse")));
    config.edit_device(&ConfigKey::legacy_model("mouse"), |settings| {
        settings.links.insert(
            stable_id(&device).route_key(),
            LinkConfig {
                overrides: openlogi_core::config::LinkOverrides {
                    invert_scroll: Some(true),
                    ..Default::default()
                },
                ..Default::default()
            },
        );
    });
    let mut orch = orchestrator(config);
    orch.set_os_mouse_hook_available(true);
    orch.devices = vec![device];
    orch.current = 0;
    orch.rebuild();
    assert_eq!(
        publishes(&orch, orch.devices[0].transport.expect("source")),
        openlogi_hook::SOFTWARE_SCROLL_INVERSION,
        "the link override turns software inversion on where it can replace firmware"
    );
}

/// A Bluetooth mouse reached directly, as `link` names it.
fn direct_mouse(key: &str, product_id: u16, online: bool) -> AgentDevice {
    AgentDevice {
        route: Some(DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id,
        }),
        slot: DIRECT_DEVICE_INDEX,
        capabilities: Some(Capabilities {
            scroll_inversion: true,
            ..Capabilities::default()
        }),
        transport: Some(UsbId::logitech(product_id)),
        ..dev(key, DIRECT_DEVICE_INDEX, online)
    }
}

/// Which device is selected — and the selection moves on its own when the
/// selected keyboard sleeps or wakes — changes neither the mouse's software
/// reversal nor its firmware bit, so its direction never flips mid-use.
#[test]
fn scroll_inversion_does_not_follow_the_selected_device() {
    if !openlogi_hook::SOFTWARE_SCROLL_INVERSION {
        return;
    }
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.invert_scroll = true;
    });
    config.set_selected_device(Some(ConfigKey::legacy_model("keyboard")));
    let mut keyboard = dev("keyboard", 2, true);
    keyboard.kind = DeviceKind::Keyboard;
    keyboard.transport = Some(UsbId::logitech(0xb35b));
    let mut orch = orchestrator(config);
    orch.set_os_mouse_hook_available(true);
    orch.devices = vec![direct_mouse("mouse", 0xb023, true), keyboard];
    for keyboard_online in [true, false, true] {
        orch.devices[1].online = keyboard_online;
        orch.current = pick_current(&orch.devices, orch.config.selected_device());
        orch.rebuild();
        assert!(
            publishes(&orch, UsbId::logitech(0xb023)),
            "keyboard online: {keyboard_online}"
        );
        assert_eq!(
            orch.wheel_mode_change(&orch.devices[0]),
            Some(WheelModeChange::Inversion(false)),
            "keyboard online: {keyboard_online}"
        );
    }
}

/// A direct mouse that dropped out of the inventory — asleep, reconnecting, or
/// failing its re-probe while the OS already delivers its wheel — stays
/// reversed, from the route its saved entry records.
#[test]
fn a_direct_mouse_missing_from_the_inventory_stays_reversed() {
    if !openlogi_hook::SOFTWARE_SCROLL_INVERSION {
        return;
    }
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.invert_scroll = true;
    });
    let link = stable_id(&direct_mouse("mouse", 0xb023, true)).route_key();
    config
        .devices
        .get_mut("mouse")
        .expect("device")
        .links
        .insert(link, LinkConfig::default());
    let mut orch = orchestrator(config);
    orch.set_os_mouse_hook_available(true);
    assert!(
        publishes(&orch, UsbId::logitech(0xb023)),
        "before any inventory"
    );

    orch.config
        .edit_device(&ConfigKey::legacy_model("mouse"), |device| {
            device.enabled = false;
        });
    orch.rebuild();
    assert!(
        !publishes(&orch, UsbId::logitech(0xb023)),
        "a disabled mouse is native"
    );
}

/// A receiver is one source for every mouse paired to it. It is reversed in
/// software for its mice with the fewest firmware bits set, and each mouse's
/// bit makes up the rest, so every mouse scrolls its own way. A keyboard on the
/// same receiver has no wheel and takes no part.
#[test]
fn a_receiver_serves_each_mouse_with_the_fewest_firmware_bits() {
    if !openlogi_hook::SOFTWARE_SCROLL_INVERSION {
        return;
    }
    let receiver = UsbId::logitech(0xc548);
    let wheel = Some(Capabilities {
        scroll_inversion: true,
        ..Capabilities::default()
    });
    let mouse = |key: &str, slot| {
        let mut mouse = dev(key, slot, true);
        mouse.capabilities = wheel;
        mouse
    };
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.invert_scroll = true;
    });
    config.edit_device(&ConfigKey::legacy_model("b"), |device| {
        device.invert_scroll = true;
    });
    let mut keyboard = dev("keyboard", 4, true);
    keyboard.kind = DeviceKind::Keyboard;
    let mut orch = orchestrator(config);
    orch.set_os_mouse_hook_available(true);
    orch.devices = vec![mouse("a", 1), keyboard];
    orch.rebuild();
    assert!(publishes(&orch, receiver), "the keyboard does not veto");

    // One mouse each way: a tie keeps the wheel native, and firmware inverts
    // the one mouse that wants it.
    orch.devices.push(mouse("plain", 3));
    orch.rebuild();
    assert!(!publishes(&orch, receiver), "a tie stays native");
    let mode = |orch: &Orchestrator, index: usize| orch.wheel_mode_change(&orch.devices[index]);
    assert_eq!(mode(&orch, 0), Some(WheelModeChange::Inversion(true)));
    assert_eq!(mode(&orch, 2), Some(WheelModeChange::Inversion(false)));

    // Two want it, one does not: the receiver is reversed, and the one that
    // does not want it gets its bit set to scroll the native way again.
    orch.devices.push(mouse("b", 2));
    orch.rebuild();
    assert!(
        publishes(&orch, receiver),
        "the majority is reversed in software"
    );
    assert_eq!(mode(&orch, 0), Some(WheelModeChange::Inversion(false)));
    assert_eq!(mode(&orch, 3), Some(WheelModeChange::Inversion(false)));
    assert_eq!(
        mode(&orch, 2),
        Some(WheelModeChange::Inversion(true)),
        "the bit cancels the receiver's reversal for this mouse"
    );

    // A mouse that does not want inversion and has no bit to cancel it with
    // keeps the receiver native, whatever the others want.
    orch.devices[2].capabilities = Some(Capabilities::default());
    orch.rebuild();
    assert!(
        !publishes(&orch, receiver),
        "nothing could undo the reversal"
    );
    assert_eq!(mode(&orch, 0), Some(WheelModeChange::Inversion(true)));
}

/// Every combination of wish and firmware bit for one source's mice.
#[test]
fn reverse_source_sets_the_fewest_bits_it_can() {
    let vote = |wants, invert_bit| WheelVote { wants, invert_bit };
    let cases: [(&[WheelVote], bool); 8] = [
        (&[], false),
        (&[vote(true, false)], true),
        (&[vote(false, false)], false),
        (&[vote(true, true), vote(false, true)], false),
        (
            &[vote(true, true), vote(true, true), vote(false, true)],
            true,
        ),
        (
            &[vote(true, true), vote(true, true), vote(false, false)],
            false,
        ),
        (&[vote(true, false), vote(false, true)], true),
        (
            &[vote(true, false), vote(false, false), vote(true, false)],
            true,
        ),
    ];
    for (votes, reversed) in cases {
        assert_eq!(reverse_source(votes), reversed, "{votes:?}");
    }

    for count in 0..=6_u32 {
        for encoded in 0..4_usize.pow(count) {
            let votes: Vec<_> = (0..count)
                .map(|index| {
                    let kind = (encoded >> (index * 2)) & 3;
                    vote(kind & 1 != 0, kind & 2 != 0)
                })
                .collect();
            let outcome = |reverse| {
                let mut served = 0;
                let mut bits = 0;
                for vote in &votes {
                    let firmware = vote.invert_bit && vote.wants != reverse;
                    served += usize::from((reverse != firmware) == vote.wants);
                    bits += usize::from(firmware);
                }
                (served, bits)
            };
            let chosen = reverse_source(&votes);
            let (served, bits) = outcome(chosen);
            let (other_served, other_bits) = outcome(!chosen);
            assert!(
                served >= other_served,
                "{votes:?}: {served} < {other_served}"
            );
            if served == other_served {
                assert!(bits <= other_bits, "{votes:?}: {bits} > {other_bits}");
                if bits == other_bits {
                    assert!(!chosen, "a tie keeps the source native: {votes:?}");
                }
            }
        }
    }
}

#[test]
fn configured_report_rate_needs_the_feature_and_a_saved_rate() {
    let mut config = Config::default();
    let mut device = dev("a", 1, true);
    device.capabilities = Some(Capabilities {
        report_rate: true,
        backlight: false,
        easy_switch: false,
        ..Capabilities::default()
    });
    assert_eq!(configured_report_rate(&config, &device), None);
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.report_rate = Some(ReportRate::new(2000));
    });
    assert_eq!(
        configured_report_rate(&config, &device),
        Some(ReportRate::new(2000))
    );
    device.capabilities = Some(Capabilities::default());
    assert_eq!(configured_report_rate(&config, &device), None);
    device.capabilities = None;
    assert_eq!(configured_report_rate(&config, &device), None);
}

#[test]
fn configured_force_sensing_needs_the_capability_and_a_saved_force() {
    let mut config = Config::default();
    let mut device = dev("a", 1, true);
    device.capabilities = Some(Capabilities {
        force_sensing: true,
        ..Capabilities::default()
    });
    assert_eq!(configured_force_sensing(&config, &device), None);
    config.edit_device(&ConfigKey::legacy_model("a"), |device| {
        device.force_sensing = Some(4500);
    });
    assert_eq!(configured_force_sensing(&config, &device), Some(4500));
    device.capabilities = Some(Capabilities::default());
    assert_eq!(configured_force_sensing(&config, &device), None);
    device.capabilities = None;
    assert_eq!(configured_force_sensing(&config, &device), None);
}

#[test]
fn a_reload_writes_a_changed_force_only_to_an_online_enabled_device() {
    let sensing = |key: &str, slot: u8, online: bool| {
        let mut device = dev(key, slot, online);
        device.capabilities = Some(Capabilities {
            force_sensing: true,
            ..Capabilities::default()
        });
        device
    };
    let devices = [
        sensing("unchanged", 1, true),
        sensing("changed", 2, true),
        sensing("disabled", 3, true),
        sensing("offline", 4, false),
        sensing("removed", 5, true),
    ];
    let mut previous = Config::default();
    previous.edit_device(&ConfigKey::legacy_model("unchanged"), |device| {
        device.force_sensing = Some(5000);
    });
    previous.edit_device(&ConfigKey::legacy_model("changed"), |device| {
        device.force_sensing = Some(5000);
    });
    previous.edit_device(&ConfigKey::legacy_model("removed"), |device| {
        device.force_sensing = Some(5000);
    });
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("unchanged"), |device| {
        device.force_sensing = Some(5000);
    });
    config.edit_device(&ConfigKey::legacy_model("changed"), |device| {
        device.force_sensing = Some(6000);
    });
    config.edit_device(&ConfigKey::legacy_model("disabled"), |device| {
        device.force_sensing = Some(6000);
    });
    config.edit_device(&ConfigKey::legacy_model("disabled"), |device| {
        device.enabled = false;
    });
    config.edit_device(&ConfigKey::legacy_model("offline"), |device| {
        device.force_sensing = Some(6000);
    });

    assert_eq!(
        changed_force_sensing(&previous, &config, &devices),
        vec![(bolt(2), 6000)],
        "a disabled device is left native, and a removed force writes nothing"
    );
    let disabled = config.clone();
    config.edit_device(&ConfigKey::legacy_model("disabled"), |device| {
        device.enabled = true;
    });
    assert_eq!(
        changed_force_sensing(&disabled, &config, &devices),
        vec![(bolt(3), 6000)],
        "enabling writes the force saved while disabled"
    );
}

/// A display-key brightness is written only to a device that measured
/// `0x8040`: a keypad whose feature table is not known yet, or one without
/// the feature, keeps its own level whatever is saved.
#[test]
fn key_brightness_requires_measured_support() {
    let level = openlogi_core::config::KeyDisplayBrightness::try_new(40).expect("valid level");
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("pad"), |device| {
        device.key_display_brightness = Some(level);
    });
    let mut keypad = dev("pad", 1, true);

    keypad.capabilities = None;
    assert_eq!(configured_key_brightness(&config, &keypad), None);
    keypad.capabilities = Some(Capabilities::default());
    assert_eq!(configured_key_brightness(&config, &keypad), None);
    keypad.capabilities = Some(Capabilities {
        key_brightness: true,
        ..Capabilities::default()
    });
    assert_eq!(configured_key_brightness(&config, &keypad), Some(level));

    let unmeasured = {
        let mut device = dev("unmeasured", 2, true);
        device.capabilities = None;
        device
    };
    let mut both = config.clone();
    both.edit_device(&ConfigKey::legacy_model("unmeasured"), |device| {
        device.key_display_brightness = Some(level);
    });
    let devices = [keypad, unmeasured];
    assert_eq!(
        changed_key_brightness(&Config::default(), &both, &devices),
        vec![(bolt(1), level)],
        "only the measured keypad is written"
    );

    let mut disabled = config.clone();
    disabled.edit_device(&ConfigKey::legacy_model("pad"), |device| {
        device.enabled = false;
    });
    assert_eq!(
        configured_key_brightness(&disabled, &devices[0]),
        None,
        "a disabled keypad is left native, on a reconnect too"
    );
    assert_eq!(
        changed_key_brightness(&disabled, &config, &devices),
        vec![(bolt(1), level)],
        "enabling writes the level saved while disabled"
    );
}

fn bolt(slot: u8) -> DeviceRoute {
    DeviceRoute::Bolt {
        receiver_uid: "AA00".into(),
        slot,
    }
}

fn keyboard_with_unit(key: &str, slot: u8, unit: u8, online: bool) -> AgentDevice {
    let mut keyboard = dev(key, slot, online);
    keyboard.kind = openlogi_core::device::DeviceKind::Keyboard;
    keyboard.unit_id = [0, 0, 0, unit].into();
    keyboard
}

fn lead(unit: u8) -> openlogi_hid::LeadCookie {
    openlogi_hid::LeadCookie::for_unit_id([0, 0, 0, unit].into())
        .expect("the test unit IDs hash to a non-zero byte")
}

fn linking(links: &[(&str, &[&str])]) -> Config {
    let mut config = Config::default();
    for (keyboard, targets) in links {
        config
            .devices
            .entry(ConfigKey::legacy_model(*keyboard))
            .or_default()
            .host_switch_targets = targets
            .iter()
            .map(|target| ConfigKey::legacy_model(*target))
            .collect();
    }
    config
}

fn cookie_write(
    key: &str,
    slot: u8,
    release: &[openlogi_hid::LeadCookie],
    link: &[openlogi_hid::LeadCookie],
) -> FollowerCookieWrite {
    FollowerCookieWrite {
        key: ConfigKey::legacy_model(key),
        follower: bolt(slot),
        release: release.to_vec(),
        link: link.to_vec(),
    }
}

#[test]
fn a_config_change_links_new_pairs_and_unlinks_removed_ones() {
    let devices = [
        keyboard_with_unit("keyboard", 1, 1, false),
        dev("mouse", 2, true),
        dev("trackball", 3, true),
        dev("asleep", 4, false),
    ];
    let writes = changed_follower_cookies(
        &linking(&[("keyboard", &["mouse", "asleep"])]),
        &linking(&[("keyboard", &["trackball", "asleep"])]),
        &devices,
        &mut FollowerCookieState::default(),
    );
    assert_eq!(
        writes,
        vec![
            cookie_write("mouse", 2, &[lead(1)], &[]),
            cookie_write("trackball", 3, &[], &[lead(1)]),
        ],
        "an offline keyboard still names its byte; an unchanged pair is not written"
    );
}

#[test]
fn a_keyboard_that_left_keeps_its_last_known_byte() {
    // Its receiver is unplugged, or it is asleep and reports no unit ID.
    let mut state = FollowerCookieState::default();
    state.remember_leads(&[keyboard_with_unit("keyboard", 1, 1, true)]);
    let linked = linking(&[("keyboard", &["mouse"])]);
    for devices in [
        vec![dev("mouse", 2, true)],
        vec![dev("keyboard", 1, false), dev("mouse", 2, true)],
    ] {
        assert_eq!(
            changed_follower_cookies(&linked, &Config::default(), &devices, &mut state),
            vec![cookie_write("mouse", 2, &[lead(1)], &[])],
            "the removed link is cleared"
        );
        assert_eq!(
            changed_follower_cookies(&Config::default(), &linked, &devices, &mut state),
            vec![cookie_write("mouse", 2, &[], &[lead(1)])],
            "a new link is written"
        );
    }
}

#[test]
fn a_link_moved_to_another_keyboard_clears_the_old_byte_first() {
    // Two writes for one mouse could run in either order. The new link would
    // then be refused while the old byte is there.
    let devices = [
        keyboard_with_unit("keyboard", 1, 1, true),
        keyboard_with_unit("other", 4, 2, true),
        dev("mouse", 2, true),
    ];
    let writes = changed_follower_cookies(
        &linking(&[("keyboard", &["mouse"])]),
        &linking(&[("other", &["mouse"])]),
        &devices,
        &mut FollowerCookieState::default(),
    );
    assert_eq!(
        writes,
        vec![cookie_write("mouse", 2, &[lead(1)], &[lead(2)])]
    );
}

#[test]
fn a_link_removed_while_the_device_is_offline_is_cleared_when_it_returns() {
    let linked = linking(&[("keyboard", &["mouse"])]);
    let unlinked = Config::default();
    let mut state = FollowerCookieState::default();
    let offline = [
        keyboard_with_unit("keyboard", 1, 1, true),
        dev("mouse", 2, false),
    ];
    assert!(changed_follower_cookies(&linked, &unlinked, &offline, &mut state).is_empty());

    let online = [
        keyboard_with_unit("keyboard", 1, 1, true),
        dev("mouse", 2, true),
    ];
    assert_eq!(
        reconnect_follower_cookies(&unlinked, &online, &online[1], &mut state),
        vec![cookie_write("mouse", 2, &[lead(1)], &[])]
    );
    assert!(
        reconnect_follower_cookies(&unlinked, &online, &online[1], &mut state).is_empty(),
        "a clear runs once"
    );
}

#[test]
fn a_pending_clear_is_dropped_when_the_link_comes_back() {
    let linked = linking(&[("keyboard", &["mouse"])]);
    let unlinked = Config::default();
    let mut state = FollowerCookieState::default();
    let offline = [
        keyboard_with_unit("keyboard", 1, 1, true),
        dev("mouse", 2, false),
    ];
    changed_follower_cookies(&linked, &unlinked, &offline, &mut state);
    changed_follower_cookies(&unlinked, &linked, &offline, &mut state);

    let online = [
        keyboard_with_unit("keyboard", 1, 1, true),
        dev("mouse", 2, true),
    ];
    assert_eq!(
        reconnect_follower_cookies(&linked, &online, &online[1], &mut state),
        vec![cookie_write("mouse", 2, &[], &[lead(1)])]
    );
}

#[test]
fn a_clear_that_did_not_finish_runs_on_the_next_reconnect() {
    let devices = [
        keyboard_with_unit("keyboard", 1, 1, true),
        dev("mouse", 2, true),
    ];
    let mut state = FollowerCookieState::default();
    state.requeue(&ConfigKey::legacy_model("mouse"), [lead(1)]);
    assert_eq!(
        reconnect_follower_cookies(&Config::default(), &devices, &devices[1], &mut state),
        vec![cookie_write("mouse", 2, &[lead(1)], &[])]
    );
}

#[test]
fn a_clear_that_did_not_finish_leaves_a_link_made_again() {
    // The user linked the pair again before the failed clear came back.
    let config = linking(&[("keyboard", &["mouse"])]);
    let devices = [
        keyboard_with_unit("keyboard", 1, 1, true),
        dev("mouse", 2, true),
    ];
    let mut state = FollowerCookieState::default();
    state.requeue(&ConfigKey::legacy_model("mouse"), [lead(1)]);
    assert_eq!(
        reconnect_follower_cookies(&config, &devices, &devices[1], &mut state),
        vec![cookie_write("mouse", 2, &[], &[lead(1)])]
    );
}

#[test]
fn a_re_enabled_device_gets_the_link_changes_made_while_it_was_disabled() {
    let devices = [
        keyboard_with_unit("keyboard", 1, 1, true),
        keyboard_with_unit("old", 4, 2, true),
        dev("mouse", 2, true),
    ];
    let disabled = |links: &[(&str, &[&str])]| {
        let mut config = linking(links);
        config.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
            device.enabled = false;
        });
        config
    };
    let both = disabled(&[("keyboard", &["mouse"]), ("old", &["mouse"])]);
    let one = disabled(&[("keyboard", &["mouse"])]);
    let mut state = FollowerCookieState::default();
    assert!(
        changed_follower_cookies(&both, &one, &devices, &mut state).is_empty(),
        "a disabled device gets no writes"
    );
    assert_eq!(
        changed_follower_cookies(
            &one,
            &linking(&[("keyboard", &["mouse"])]),
            &devices,
            &mut state
        ),
        vec![cookie_write("mouse", 2, &[lead(2)], &[lead(1)])],
        "the held clear runs, and the unchanged link is written"
    );
}

#[test]
fn a_byte_that_another_linked_keyboard_shares_is_not_cleared() {
    // Unit IDs 28 and 30 hash to the same byte, 0x4d.
    let devices = [
        keyboard_with_unit("keyboard", 1, 28, true),
        keyboard_with_unit("other", 4, 30, true),
        dev("mouse", 2, true),
    ];
    assert_eq!(lead(28), lead(30));
    let writes = changed_follower_cookies(
        &linking(&[("keyboard", &["mouse"]), ("other", &["mouse"])]),
        &linking(&[("other", &["mouse"])]),
        &devices,
        &mut FollowerCookieState::default(),
    );
    assert!(
        writes.is_empty(),
        "the mouse still follows the other keyboard"
    );
}

#[test]
fn cookie_writes_skip_an_unknown_keyboard_and_a_disabled_device() {
    let mut config = linking(&[("keyboard", &["mouse", "disabled"])]);
    config.edit_device(&ConfigKey::legacy_model("disabled"), |device| {
        device.enabled = false;
    });
    let devices = [
        dev("keyboard", 1, true),
        dev("mouse", 2, true),
        dev("disabled", 3, true),
    ];
    let mut state = FollowerCookieState::default();
    assert!(
        changed_follower_cookies(&Config::default(), &config, &devices, &mut state).is_empty(),
        "a keyboard without a unit ID has no byte"
    );
    let devices = [
        keyboard_with_unit("keyboard", 1, 1, true),
        dev("mouse", 2, true),
        dev("disabled", 3, true),
    ];
    let followers: Vec<_> =
        changed_follower_cookies(&Config::default(), &config, &devices, &mut state)
            .into_iter()
            .map(|write| write.follower)
            .collect();
    assert_eq!(followers, vec![bolt(2)], "a disabled device is left native");
}

#[test]
fn a_reconnect_links_each_pair_that_the_device_is_part_of() {
    let config = linking(&[("keyboard", &["mouse", "trackball"]), ("other", &["mouse"])]);
    let devices = [
        keyboard_with_unit("keyboard", 1, 1, true),
        keyboard_with_unit("other", 4, 2, true),
        dev("mouse", 2, true),
        dev("trackball", 3, true),
    ];
    let mut state = FollowerCookieState::default();
    assert_eq!(
        reconnect_follower_cookies(&config, &devices, &devices[2], &mut state),
        vec![cookie_write("mouse", 2, &[], &[lead(1), lead(2)])],
        "the first keyboard to write keeps the mouse; the second is refused on the device"
    );
    assert_eq!(
        reconnect_follower_cookies(&config, &devices, &devices[0], &mut state),
        vec![
            cookie_write("mouse", 2, &[], &[lead(1)]),
            cookie_write("trackball", 3, &[], &[lead(1)]),
        ]
    );
}

#[test]
fn host_switch_target_prefers_online_bolt_pairing() {
    let config = linking(&[("keyboard", &["mouse"])]);
    let unit = UnitId::new([0, 0, 0, 42]);
    let mut stale = dev("mouse", 2, false);
    stale.unit_id = unit;
    let mut live = dev("mouse", 4, true);
    live.unit_id = unit;
    let devices = [keyboard_with_unit("keyboard", 1, 1, true), stale, live];

    let links = host_switch_links(&config, &devices);

    assert_eq!(links.len(), 1);
    assert_eq!(
        links[0].targets,
        vec![bolt(4)],
        "the online route must win over an older offline slot"
    );
}

#[test]
fn host_switch_links_keep_sleeping_targets_but_require_online_keyboard() {
    let mut config = Config::default();
    config
        .devices
        .entry(ConfigKey::legacy_model("keyboard"))
        .or_default()
        .host_switch_targets = ["mouse", "offline", "missing"]
        .map(ConfigKey::legacy_model)
        .into();
    let devices = [
        dev("keyboard", 1, true),
        dev("mouse", 2, true),
        dev("offline", 3, false),
    ];

    let links = host_switch_links(&config, &devices);

    assert_eq!(links.len(), 1);
    assert_eq!(
        links[0].keyboard,
        DeviceRoute::Bolt {
            receiver_uid: "AA00".into(),
            slot: 1,
        }
    );
    assert_eq!(
        links[0].targets,
        vec![
            DeviceRoute::Bolt {
                receiver_uid: "AA00".into(),
                slot: 2,
            },
            DeviceRoute::Bolt {
                receiver_uid: "AA00".into(),
                slot: 3,
            }
        ]
    );
}

#[test]
fn dpi_cycle_drops_offline_device_and_restores_on_return() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.dpi_presets = vec![Dpi::new(800), Dpi::new(1600)];
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![dev("mouse", 1, true)];
    orch.rebuild();
    {
        let Ok(mut dpi) = orch.shared.dpi_cycle.write() else {
            panic!("DPI cycle lock should not be poisoned");
        };
        if let Some(state) = dpi.by_key.get_mut("mouse") {
            assert_eq!(state.set(1).unwrap().0, Dpi::new(1600));
        }
    }

    orch.devices[0].online = false;
    orch.publish_device_runtime();
    {
        let Ok(dpi) = orch.shared.dpi_cycle.read() else {
            panic!("DPI cycle lock should not be poisoned");
        };
        assert!(!dpi.by_key.contains_key("mouse"));
    }

    orch.devices[0].online = true;
    orch.publish_device_runtime();
    let Ok(dpi) = orch.shared.dpi_cycle.read() else {
        panic!("DPI cycle lock should not be poisoned");
    };
    assert_eq!(
        dpi.by_key
            .get("mouse")
            .and_then(crate::DpiCycleState::index),
        Some(0)
    );
    assert_eq!(
        dpi.by_key.get("mouse").map(|s| s.target.clone()),
        orch.devices[0].route
    );
}

#[test]
fn dpi_shift_returns_to_the_dpi_saved_for_the_current_link() {
    let mouse = dev("mouse", 1, true);
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.dpi = Some(Dpi::new(1600));
    });
    config
        .devices
        .entry(ConfigKey::legacy_model("mouse"))
        .or_default()
        .links
        .insert(
            stable_id(&mouse).route_key(),
            openlogi_core::config::LinkConfig {
                capabilities: None,
                overrides: openlogi_core::config::LinkOverrides {
                    dpi: Some(Dpi::new(800)),
                    ..Default::default()
                },
            },
        );
    let mut orch = orchestrator(config);
    orch.devices = vec![mouse];
    orch.rebuild();
    let Ok(dpi) = orch.shared.dpi_cycle.read() else {
        panic!("DPI cycle lock should not be poisoned");
    };
    let state = &dpi.by_key["mouse"];
    assert_eq!(state.committed, Some(Dpi::new(800)));
    assert_eq!(state.current, Some(Dpi::new(800)));
}

#[tokio::test]
async fn a_panel_dpi_write_is_where_a_dpi_shift_returns() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.dpi = Some(Dpi::new(1600));
    });
    config.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.dpi_presets = vec![Dpi::new(800), Dpi::new(1600)];
    });
    let mouse = dev("mouse", 1, true);
    let route = mouse.route.clone().unwrap();
    let mut orch = orchestrator(config);
    orch.devices = vec![mouse];
    orch.rebuild();
    publish_dpi_mouse(&orch.shared.channel_registry, route.clone(), || true).await;
    if let Ok(mut cycles) = orch.shared.dpi_cycle.write() {
        cycles.by_key.get_mut("mouse").unwrap().set(0);
    }

    orch.shared.set_dpi(&route, Dpi::new(1600)).await.unwrap();
    // The panel saves the same 1600, so the reload keeps the cached state.
    orch.rebuild();

    let Ok(dpi) = orch.shared.dpi_cycle.read() else {
        panic!("DPI cycle lock should not be poisoned");
    };
    assert_eq!(dpi.by_key["mouse"].current, Some(Dpi::new(1600)));
    assert_eq!(dpi.by_key["mouse"].index(), Some(1));
}

/// The mouse may be anywhere after a rejected write, so the shift reads it.
#[tokio::test]
async fn a_rejected_panel_dpi_write_makes_a_dpi_shift_read_the_mouse() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.dpi_presets = vec![Dpi::new(800), Dpi::new(1600)];
    });
    let mouse = dev("mouse", 1, true);
    let route = mouse.route.clone().unwrap();
    let mut orch = orchestrator(config);
    orch.devices = vec![mouse];
    orch.rebuild();
    publish_dpi_mouse(&orch.shared.channel_registry, route.clone(), || false).await;
    if let Ok(mut cycles) = orch.shared.dpi_cycle.write() {
        cycles.by_key.get_mut("mouse").unwrap().set(0);
    }

    orch.shared
        .set_dpi(&route, Dpi::new(1600))
        .await
        .unwrap_err();

    let Ok(dpi) = orch.shared.dpi_cycle.read() else {
        panic!("DPI cycle lock should not be poisoned");
    };
    assert_eq!(dpi.by_key["mouse"].current, None);
}

#[tokio::test]
async fn a_rejected_panel_dpi_write_keeps_a_preset_picked_meanwhile() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.dpi_presets = vec![Dpi::new(800), Dpi::new(1600)];
    });
    let mouse = dev("mouse", 1, true);
    let route = mouse.route.clone().unwrap();
    let mut orch = orchestrator(config);
    orch.devices = vec![mouse];
    orch.rebuild();
    let cycles = Arc::clone(&orch.shared.dpi_cycle);
    publish_dpi_mouse(&orch.shared.channel_registry, route.clone(), move || {
        cycles
            .write()
            .unwrap()
            .by_key
            .get_mut("mouse")
            .unwrap()
            .set(0);
        false
    })
    .await;

    orch.shared
        .set_dpi(&route, Dpi::new(1600))
        .await
        .unwrap_err();

    let Ok(dpi) = orch.shared.dpi_cycle.read() else {
        panic!("DPI cycle lock should not be poisoned");
    };
    assert_eq!(dpi.by_key["mouse"].current, Some(Dpi::new(800)));
}

/// The caller must not save a DPI the mouse never took.
#[tokio::test]
async fn a_superseded_dpi_write_answers_superseded_without_writing() {
    let mouse = dev("mouse", 1, true);
    let route = mouse.route.clone().unwrap();
    let mut orch = orchestrator(Config::default());
    orch.devices = vec![mouse];
    orch.rebuild();
    let writes = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&writes);
    publish_dpi_mouse(&orch.shared.channel_registry, route.clone(), move || {
        counted.fetch_add(1, Ordering::SeqCst);
        true
    })
    .await;
    let lease = orch
        .shared
        .receiver_access
        .acquire_exclusive(ExclusiveAccessReason::Pairing)
        .await;
    let mut old = std::pin::pin!(orch.shared.set_dpi(&route, Dpi::new(800)));
    assert!(futures_lite::future::poll_once(&mut old).await.is_none());
    let mut new = std::pin::pin!(orch.shared.set_dpi(&route, Dpi::new(1600)));
    assert!(futures_lite::future::poll_once(&mut new).await.is_none());
    drop(lease);

    assert_eq!(
        old.await.expect_err("superseded"),
        WriteError::WriteSuperseded {
            operation: HidppOperation::WriteDpi,
        }
    );
    new.await.expect("the newer write");
    assert_eq!(writes.load(Ordering::SeqCst), 1);
}

/// A mouse that reconnects is back at its onboard DPI. A reload keeps the
/// reading, since the mouse did not change.
#[test]
fn a_reconnect_forgets_the_dpi_read_before_a_shift() {
    let mouse = || dev("mouse", 1, true);
    let mut orch = orchestrator(Config::default());
    orch.devices = vec![mouse()];
    orch.rebuild();
    let reading = |orch: &Orchestrator| {
        orch.shared.dpi_cycle.read().unwrap().by_key["mouse"]
            .before_shift
            .get()
    };
    orch.shared.dpi_cycle.read().unwrap().by_key["mouse"]
        .before_shift
        .set(Dpi::new(1200));

    orch.rebuild();
    assert_eq!(reading(&orch), Some(Dpi::new(1200)));
    orch.reapply_volatile_settings(&mouse(), &[mouse()]);
    assert_eq!(reading(&orch), None);
}

/// With no DPI saved, a reconnect writes none, so the mouse stays at its
/// onboard DPI and not at the preset picked before.
#[tokio::test]
async fn a_reconnect_forgets_the_dpi_the_sensor_was_at() {
    let mouse = || dev("mouse", 1, true);
    let route = mouse().route.unwrap();
    let mut orch = orchestrator(Config::default());
    orch.devices = vec![mouse()];
    orch.rebuild();
    publish_dpi_mouse(&orch.shared.channel_registry, route.clone(), || true).await;
    in_time(
        "the panel write",
        orch.shared.set_dpi(&route, Dpi::new(1600)),
    )
    .await
    .unwrap();

    orch.rebuild();
    assert_eq!(orch.shared.sensor_dpis.get(&route), Some(Dpi::new(1600)));
    orch.reapply_volatile_settings(&mouse(), &[mouse()]);
    assert_eq!(orch.shared.sensor_dpis.get(&route), None);
}

#[test]
fn a_reconnect_resets_the_dpi_a_shift_returns_to() {
    // A mouse with adjustable DPI gets it through the pointer-speed write.
    for capabilities in [
        None,
        Some(Capabilities {
            pointer: true,
            ..Capabilities::default()
        }),
    ] {
        let mut config = Config::default();
        config.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
            device.dpi = Some(Dpi::new(1600));
        });
        config.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
            device.dpi_presets = vec![Dpi::new(800), Dpi::new(1600)];
        });
        let mouse = || AgentDevice {
            capabilities,
            ..dev("mouse", 1, true)
        };
        let mut orch = orchestrator(config);
        orch.devices = vec![mouse()];
        orch.rebuild();
        if let Ok(mut cycles) = orch.shared.dpi_cycle.write()
            && let Some(state) = cycles.by_key.get_mut("mouse")
        {
            state.set(0);
        }

        orch.reapply_volatile_settings(&mouse(), &[mouse()]);
        let Ok(dpi) = orch.shared.dpi_cycle.read() else {
            panic!("DPI cycle lock should not be poisoned");
        };
        assert_eq!(
            dpi.by_key["mouse"].current,
            Some(Dpi::new(1600)),
            "{capabilities:?}"
        );
    }
}

fn keyboard(key: &str, slot: u8, online: bool) -> AgentDevice {
    let mut device = dev(key, slot, online);
    device.kind = DeviceKind::Keyboard;
    device
}

#[test]
fn keyboard_spec_diverts_exactly_the_bound_controls() {
    let mut config = Config::default();
    // A catalogued key and a key OpenLogi has no catalog row for. A key explicitly
    // bound to `Action::None` is diverted just the same: presence in the config is
    // the user's explicit choice to suppress it (#1747), not a reason to leave it
    // native.
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device.bindings.insert(
            ButtonId::control(0x010a),
            Binding::Single(Action::Screenshot),
        );
    });
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device
            .bindings
            .insert(ButtonId::control(0x01f3), Binding::Single(Action::Copy));
    });
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device
            .bindings
            .insert(ButtonId::control(0x00e5), Binding::Single(Action::None));
    });
    // A K380's multiplatform Back key is a member of the mouse Back family,
    // but bound by number it is this keyboard's key and is diverted here.
    let [_, multiplatform_back, _, _] = BACK_CIDS;
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device.bindings.insert(
            ButtonId::control(multiplatform_back),
            Binding::Single(Action::Paste),
        );
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![keyboard("kbd", 1, true)];

    let spec = sole_keyboard_spec(&orch).expect("bound keys publish a spec");
    assert_eq!(
        spec.wanted,
        BTreeSet::from([
            ControlId(multiplatform_back),
            ControlId(0x010a),
            ControlId(0x01f3),
            ControlId(0x00e5),
        ])
    );
    assert_eq!(spec.config_key, ConfigKey::legacy_model("kbd"));
}

#[test]
fn grid_only_bindings_publish_their_index_set() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
        device.bindings.insert(
            ButtonId::grid(GridKey::Middle),
            Binding::Single(Action::Screenshot),
        );
    });
    config.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
        device.bindings.insert(
            ButtonId::grid(GridKey::BottomRight),
            Binding::Single(Action::None),
        );
    });
    let mut orch = orchestrator(config);
    let mut keypad = dev("keypad", 1, true);
    keypad.kind = DeviceKind::Numpad;
    orch.devices = vec![keypad];

    let spec = sole_keyboard_spec(&orch).expect("the bound grid key publishes a spec");
    assert_eq!(spec.grid, BTreeSet::from([GridKey::Middle]));
    assert!(spec.wanted.is_empty(), "grid keys divert nothing");
}

#[test]
fn keyboard_spec_is_absent_without_a_real_binding_or_for_a_disabled_keyboard() {
    let config = Config::default();
    let mut orch = orchestrator(config);
    orch.devices = vec![keyboard("kbd", 1, true)];
    assert!(
        sole_keyboard_spec(&orch).is_none(),
        "an unconfigured key is never diverted"
    );

    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device.bindings.insert(
            ButtonId::control(0x010a),
            Binding::Single(Action::Screenshot),
        );
    });
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device.enabled = false;
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![keyboard("kbd", 1, true)];
    assert!(
        sole_keyboard_spec(&orch).is_none(),
        "a disabled keyboard is left fully native"
    );
}

#[test]
fn a_taken_over_g_key_row_captures_without_bindings() {
    use openlogi_core::binding::ModeKey;
    use openlogi_core::config::{GKeyOwner, GamingKeyMode};

    let g915 = || {
        let mut device = keyboard("g915", 1, true);
        device.capabilities = Some(Capabilities {
            g_keys: true,
            m_keys: true,
            macro_record: true,
            ..Capabilities::default()
        });
        device
    };
    let mut orch = orchestrator(Config::default());
    orch.devices = vec![g915()];
    assert!(
        sole_keyboard_spec(&orch).is_none(),
        "the onboard G-key actions stay until the user takes the row"
    );

    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("g915"), |device| {
        device.g_key_owner = GKeyOwner::OpenLogi;
    });
    let mut orch = orchestrator(config.clone());
    orch.devices = vec![g915()];
    let spec = sole_keyboard_spec(&orch).expect("a taken row captures");
    assert!(spec.gaming.take_g_row);
    assert!(spec.wanted.is_empty());
    assert_eq!(
        spec.gaming.mode_keys.iter().copied().collect::<Vec<_>>(),
        [ModeKey::M1, ModeKey::M2, ModeKey::M3],
        "MR keeps recording macros while M1–M3 switch profiles"
    );

    config.edit_device(&ConfigKey::legacy_model("g915"), |device| {
        device.gaming_key_mode = GamingKeyMode::NineButtons;
    });
    let mut orch = orchestrator(config.clone());
    orch.devices = vec![g915()];
    let spec = sole_keyboard_spec(&orch).expect("a taken row captures");
    assert_eq!(spec.gaming_mode, GamingKeyMode::NineButtons);
    assert_eq!(spec.gaming.mode_keys.len(), 4);

    let mut orch = orchestrator(config);
    orch.devices = vec![keyboard("g915", 1, true)];
    assert!(
        sole_keyboard_spec(&orch).is_none(),
        "a keyboard without 0x8010 has no row to take"
    );
}

/// A keyboard and a keypad must never compete for one session.
#[test]
fn every_bound_keyboard_publishes_its_own_spec() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device.bindings.insert(
            ButtonId::control(0x010a),
            Binding::Single(Action::Screenshot),
        );
    });
    config.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
        device.bindings.insert(
            ButtonId::grid(GridKey::Middle),
            Binding::Single(Action::Copy),
        );
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![keyboard("kbd", 1, false), wired_keypad("keypad", true)];

    let specs = orch.keyboard_specs_for();
    let summary: Vec<_> = specs
        .iter()
        .map(|spec| {
            (
                spec.config_key.as_str(),
                spec.wanted.iter().map(|cid| cid.0).collect::<Vec<_>>(),
                spec.grid.iter().map(|key| key.index()).collect::<Vec<_>>(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [("kbd", vec![0x010a], vec![]), ("keypad", vec![], vec![5])]
    );
    assert_ne!(specs[0].route, specs[1].route);
    assert_eq!(
        specs[1].bindings.get(&ButtonId::grid(GridKey::Middle)),
        Some(&Binding::Single(Action::Copy)),
        "each spec dispatches its own device's bindings"
    );
}

/// A direct route names only a VID/PID, so two inventory entries on one route
/// still reach one device.
#[test]
fn entries_sharing_a_route_publish_one_spec_preferring_the_online_one() {
    let mut config = Config::default();
    for key in ["first", "second"] {
        config.edit_device(&ConfigKey::legacy_model(key), |device| {
            device.bindings.insert(
                ButtonId::grid(GridKey::Middle),
                Binding::Single(Action::Copy),
            );
        });
    }
    let mut orch = orchestrator(config);
    orch.devices = vec![wired_keypad("first", false), wired_keypad("second", true)];
    assert_eq!(
        sole_keyboard_spec(&orch).expect("spec").config_key,
        ConfigKey::legacy_model("second")
    );

    orch.devices = vec![wired_keypad("first", false), wired_keypad("second", false)];
    assert_eq!(
        sole_keyboard_spec(&orch).expect("spec").config_key,
        ConfigKey::legacy_model("first")
    );
}

#[test]
fn keyboard_spec_skips_a_keyboard_with_no_bound_controls() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("bound"), |device| {
        device.bindings.insert(
            ButtonId::control(0x010a),
            Binding::Single(Action::Screenshot),
        );
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![keyboard("unbound", 1, true), keyboard("bound", 2, true)];
    assert_eq!(
        sole_keyboard_spec(&orch).expect("spec").config_key,
        ConfigKey::legacy_model("bound")
    );

    orch.devices = vec![keyboard("unbound", 1, true), keyboard("bound", 2, false)];
    assert_eq!(
        sole_keyboard_spec(&orch).expect("spec").config_key,
        ConfigKey::legacy_model("bound")
    );
}

#[test]
fn keyboard_spec_ignores_an_unbound_stale_slot_while_the_live_keyboard_sleeps() {
    // #1581: the stale receiver slots of a re-paired MX Keys Mini carry no
    // bindings. When the live slot naps, the session must stay on it rather
    // than be torn down because an unbound slot sorted first.
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("live"), |device| {
        device.bindings.insert(
            ButtonId::control(0x010a),
            Binding::Single(Action::Screenshot),
        );
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![keyboard("stale", 1, false), keyboard("live", 2, false)];
    assert_eq!(
        sole_keyboard_spec(&orch).expect("spec").config_key,
        ConfigKey::legacy_model("live")
    );
}

/// A keyboard paired to two slots of one receiver has an entry per slot under
/// one key. Both keep their spec, so a running session survives a nap.
#[test]
fn keyboard_specs_say_which_of_two_links_is_online() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device.bindings.insert(
            ButtonId::control(0x010a),
            Binding::Single(Action::Screenshot),
        );
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![keyboard("kbd", 1, false), keyboard("kbd", 3, true)];
    assert_eq!(
        orch.keyboard_specs_for()
            .iter()
            .map(|spec| spec.online)
            .collect::<Vec<_>>(),
        [false, true]
    );
}

#[test]
fn keyboard_spec_never_diverts_reserved_controls() {
    // The Easy-Switch host keys belong to the host-switch session and the primary
    // clicks must never be swallowed.
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device
            .bindings
            .insert(ButtonId::control(0x00d1), Binding::Single(Action::Copy));
    });
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device
            .bindings
            .insert(ButtonId::control(0x0050), Binding::Single(Action::Copy));
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![keyboard("kbd", 1, true)];
    assert!(sole_keyboard_spec(&orch).is_none());

    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device
            .bindings
            .insert(ButtonId::control(0x00d1), Binding::Single(Action::Copy));
    });
    config.edit_device(&ConfigKey::legacy_model("kbd"), |device| {
        device.bindings.insert(
            ButtonId::control(0x010a),
            Binding::Single(Action::Screenshot),
        );
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![keyboard("kbd", 1, true)];
    assert_eq!(
        sole_keyboard_spec(&orch).expect("spec").wanted,
        BTreeSet::from([ControlId(0x010a)])
    );
}

/// A route the LCD lookup knows.
fn wired_keypad(key: &str, online: bool) -> AgentDevice {
    let keypad = &openlogi_device_registry::keypad::KEYPADS[0];
    AgentDevice {
        route: Some(DeviceRoute::Direct {
            vendor_id: keypad.usb.vendor,
            product_id: keypad.usb.product,
        }),
        slot: DIRECT_DEVICE_INDEX,
        kind: DeviceKind::Numpad,
        ..dev(key, DIRECT_DEVICE_INDEX, online)
    }
}

/// The same "bound" rule the capture set uses, so a lit key always does
/// something.
#[test]
fn keypad_key_faces_follow_the_bound_actions() {
    use crate::watchers::key_display::KeyFace;
    use openlogi_core::binding::ActionRingIcon;

    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
        device.bindings.insert(
            ButtonId::grid(GridKey::Middle),
            Binding::Single(Action::Copy),
        );
    });
    config.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
        device.bindings.insert(
            ButtonId::grid(GridKey::BottomRight),
            Binding::Single(Action::None),
        );
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![wired_keypad("keypad", true)];

    let specs = orch.key_display_specs_for();
    let [spec] = specs.as_slice() else {
        panic!("one keypad publishes one spec: {specs:?}");
    };
    assert_eq!(spec.faces.len(), 9);
    assert_eq!(
        spec.faces[&GridKey::Middle],
        KeyFace::Icon(ActionRingIcon::for_action(&Action::Copy))
    );
    assert_eq!(spec.faces[&GridKey::BottomRight], KeyFace::Blank);
    assert_eq!(spec.faces[&GridKey::TopLeft], KeyFace::Blank);
    assert_eq!(spec.display.key_size, 118);
}

/// Making the keypad's faces touches no file: a picture's version is only
/// looked up, as last read by the watcher outside the orchestrator's lock,
/// so a picture on a stalled share cannot hold up device updates. Handing in
/// a newly read version repaints the key; an unchanged one publishes
/// nothing.
#[test]
fn picture_revision_reads_do_not_block_device_updates() {
    use crate::watchers::key_display::{KeyFace, KeyPicture};
    use openlogi_core::config::{KeyFaceStyle, PictureRevisions};

    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("key.png");
    std::fs::write(&path, b"first").expect("picture written");
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
        device.key_faces.insert(
            ButtonId::grid(GridKey::Middle),
            KeyFaceStyle {
                image: Some(path.clone()),
                ..KeyFaceStyle::default()
            },
        );
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![wired_keypad("keypad", true)];
    let picture_of = |orch: &Orchestrator| {
        let specs = orch.key_display_specs_for();
        let [spec] = specs.as_slice() else {
            panic!("one keypad publishes one spec: {specs:?}");
        };
        match &spec.faces[&GridKey::Middle] {
            KeyFace::Styled(face) => face.image.clone().expect("the face has its picture"),
            other => panic!("a styled face, got {other:?}"),
        }
    };

    assert_eq!(orch.key_picture_paths(), BTreeSet::from([path.clone()]));
    assert_eq!(
        picture_of(&orch),
        KeyPicture::of(&path, &PictureRevisions::default()),
        "no version is read while making the faces"
    );

    let read = PictureRevisions::read(orch.key_picture_paths());
    orch.set_picture_revisions(&read);
    let first = picture_of(&orch);
    assert_eq!(first, KeyPicture::of(&path, &read));
    assert_ne!(first, KeyPicture::of(&path, &PictureRevisions::default()));

    std::fs::write(&path, b"replaced, and longer").expect("picture replaced");
    assert_eq!(picture_of(&orch), first, "still no file access of its own");
    orch.set_picture_revisions(&PictureRevisions::read(orch.key_picture_paths()));
    assert_ne!(
        picture_of(&orch),
        first,
        "the replaced picture is a new face"
    );
}

/// The keypad shows the faces of the application in front and repaints when
/// another comes forward: the app's own face, its action's icon on a key the
/// app rebinds without a face, and the device-wide face elsewhere.
#[test]
fn key_display_faces_follow_the_app_in_front() {
    use crate::watchers::key_display::KeyFace;
    use openlogi_core::app::ForegroundApp;
    use openlogi_core::binding::ActionRingIcon;
    use openlogi_core::config::KeyFaceStyle;

    let editor = "com.example.editor";
    let labelled = |label: &str| {
        Some(KeyFaceStyle {
            label: Some(label.into()),
            ..KeyFaceStyle::default()
        })
    };
    let (labelled_key, rebound_key) = (GridKey::BottomRight, GridKey::Middle);
    let mut config = Config::default();
    for (key, action, label) in [
        (labelled_key, Action::NextTab, "Next tab"),
        (rebound_key, Action::Copy, "Copy"),
    ] {
        let slot = ButtonId::grid(key);
        config.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
            device.bindings.insert(slot, Binding::Single(action));
            device.set_key_face_in_profile(slot, None, labelled(label));
        });
    }
    config.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
        for (key, action) in [(labelled_key, Action::Undo), (rebound_key, Action::Paste)] {
            device.set_per_app_binding(&editor.into(), ButtonId::grid(key), Some(action));
        }
        device.set_key_face_in_profile(
            ButtonId::grid(labelled_key),
            Some(&editor.into()),
            labelled("Best\nPractices"),
        );
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![wired_keypad("keypad", true)];
    let face = |orch: &Orchestrator, key| {
        let specs = orch.key_display_specs_for();
        let [spec] = specs.as_slice() else {
            panic!("one keypad publishes one spec: {specs:?}");
        };
        match &spec.faces[&key] {
            KeyFace::Styled(face) => face.label.clone().unwrap_or_default(),
            KeyFace::Icon(icon) => format!("icon {icon:?}"),
            KeyFace::Blank => "blank".into(),
        }
    };

    assert_eq!(face(&orch, labelled_key), "Next tab");
    assert_eq!(face(&orch, rebound_key), "Copy");

    orch.set_current_app(Some(ForegroundApp::unnamed(editor.into())));
    assert_eq!(face(&orch, labelled_key), "Best\nPractices");
    assert_eq!(
        face(&orch, rebound_key),
        format!("icon {:?}", ActionRingIcon::for_action(&Action::Paste)),
        "a rebound key without a face of its own shows its new action, not the old label"
    );

    orch.set_current_app(Some(ForegroundApp::unnamed("com.example.other".into())));
    assert_eq!(face(&orch, labelled_key), "Next tab");
}

#[test]
fn key_display_specs_need_a_present_enabled_display_keypad() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("other"), |device| {
        device.bindings.insert(
            ButtonId::grid(GridKey::Middle),
            Binding::Single(Action::Copy),
        );
    });
    let mut orch = orchestrator(config);
    let mut other = dev("other", 1, true);
    other.kind = DeviceKind::Numpad;
    orch.devices = vec![other, wired_keypad("asleep", false)];
    assert!(orch.key_display_specs_for().is_empty());

    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
        device.enabled = false;
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![wired_keypad("keypad", true)];
    assert!(orch.key_display_specs_for().is_empty());
}

/// Lets a test drive the orchestrator's own reconnect handling through
/// inventory refreshes.
fn keypad_inventory(online: bool) -> DeviceInventory {
    let keypad = &openlogi_device_registry::keypad::KEYPADS[0];
    let mut inventory = direct_inventory(None, [1, 2, 3, 4].into());
    inventory.receiver.name = "MX Creative Keypad".to_owned();
    inventory.receiver.product_id = keypad.usb.product;
    let device = &mut inventory.paired[0];
    device.codename = Some("MX Creative Keypad".to_owned());
    device.kind = DeviceKind::Numpad;
    device.online = online;
    device.capabilities = Some(Capabilities::presumed_from_kind(DeviceKind::Numpad));
    inventory
}

fn panel_generation(orch: &Orchestrator) -> u64 {
    let specs = orch.key_display_specs_for();
    let [spec] = specs.as_slice() else {
        panic!("one keypad publishes one spec: {specs:?}");
    };
    spec.generation
}

/// A reconnect the snapshot cannot show — the keypad's own `0x1d4b` broadcast
/// or a replaced channel — arrives as a forced re-apply.
#[test]
fn every_keypad_reconnect_moves_its_panel_generation() {
    let mut orch = orchestrator(Config::default());
    let online = [keypad_inventory(true)];
    orch.refresh_inventory(
        InventorySnapshot {
            inventories: online.to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    let first = panel_generation(&orch);

    orch.refresh_inventory(
        InventorySnapshot {
            inventories: online.to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert_eq!(panel_generation(&orch), first, "a steady snapshot");

    orch.reapply_reconnected_on_next_refresh();
    orch.refresh_inventory(
        InventorySnapshot {
            inventories: online.to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    let announced = panel_generation(&orch);
    assert_ne!(announced, first, "an announced reconnect repaints");

    orch.refresh_inventory(
        InventorySnapshot {
            inventories: vec![keypad_inventory(false)],
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert!(orch.key_display_specs_for().is_empty(), "nothing to paint");
    orch.refresh_inventory(
        InventorySnapshot {
            inventories: online.to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert_ne!(
        panel_generation(&orch),
        announced,
        "an observed reconnect repaints"
    );
}

#[test]
fn another_device_reconnecting_leaves_the_keypad_painted() {
    let mut orch = orchestrator(Config::default());
    let mut mouse = direct_inventory(Some("mouse"), [9, 9, 9, 9].into());
    mouse.paired[0].online = false;
    orch.refresh_inventory(
        InventorySnapshot {
            inventories: vec![keypad_inventory(true), mouse.clone()],
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    let before = panel_generation(&orch);

    mouse.paired[0].online = true;
    orch.refresh_inventory(
        InventorySnapshot {
            inventories: vec![keypad_inventory(true), mouse],
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );

    assert_eq!(panel_generation(&orch), before);
}

/// With more than one page the paging keys turn the page by default, so a
/// keypad with nothing else bound still needs its capture session for them.
#[test]
fn a_paged_keypad_with_nothing_bound_captures_its_paging_keys() {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
        device.set_keypad_pages(page(2));
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![wired_keypad("keypad", true)];

    let spec = sole_keyboard_spec(&orch).expect("the paging keys hold a session");
    let [left, right] = openlogi_core::binding::Cid::PAGING;
    assert_eq!(
        spec.wanted.iter().copied().collect::<Vec<_>>(),
        [ControlId(left.raw()), ControlId(right.raw())]
    );
    assert_eq!(
        spec.bindings[&ButtonId::Control(right)],
        Binding::Single(Action::NextKeypadPage)
    );

    orch.config
        .edit_device(&ConfigKey::legacy_model("keypad"), |device| {
            device.set_keypad_pages(page(1));
        });
    assert!(
        sole_keyboard_spec(&orch).is_none(),
        "one page leaves the paging keys native"
    );
}

fn page(number: u8) -> openlogi_core::binding::KeypadPage {
    openlogi_core::binding::KeypadPage::new(number).expect("a valid page")
}

fn on_page(number: u8, key: GridKey) -> ButtonId {
    ButtonId::Grid(openlogi_core::binding::GridSlot {
        page: page(number),
        key,
    })
}

fn paged_keypad() -> Orchestrator {
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
        device.set_keypad_pages(page(2));
    });
    config.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
        device
            .bindings
            .insert(on_page(1, GridKey::Middle), Binding::Single(Action::Copy));
    });
    config.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
        device
            .bindings
            .insert(on_page(2, GridKey::Middle), Binding::Single(Action::Paste));
    });
    config.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
        device
            .bindings
            .insert(on_page(2, GridKey::TopLeft), Binding::Single(Action::Undo));
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![wired_keypad("keypad", true)];
    orch
}

#[test]
fn a_page_turn_swaps_dispatch_without_changing_the_observed_keys() {
    use crate::runtime::PageTurn;
    let mut orch = paged_keypad();

    let first = sole_keyboard_spec(&orch).expect("bound keys publish a spec");
    assert_eq!(
        first.grid,
        BTreeSet::from([GridKey::TopLeft, GridKey::Middle])
    );
    assert_eq!(
        first.bindings.get(&ButtonId::grid(GridKey::Middle)),
        Some(&Binding::Single(Action::Copy))
    );
    assert!(
        !first
            .bindings
            .contains_key(&ButtonId::grid(GridKey::TopLeft))
    );
    assert_eq!(
        first.bindings.get(&ButtonId::Control(
            openlogi_core::binding::Cid::RIGHT_PAGING
        )),
        Some(&Binding::Single(Action::NextKeypadPage))
    );

    orch.turn_keypad_page(Some(&ConfigKey::legacy_model("keypad")), PageTurn::Next);
    let second = sole_keyboard_spec(&orch).expect("spec");
    assert_eq!(
        second.grid, first.grid,
        "the observed set is page-independent"
    );
    assert_eq!(second.wanted, first.wanted);
    assert_eq!(
        second.bindings.get(&ButtonId::grid(GridKey::Middle)),
        Some(&Binding::Single(Action::Paste))
    );
    assert_eq!(
        second.bindings.get(&ButtonId::grid(GridKey::TopLeft)),
        Some(&Binding::Single(Action::Undo))
    );
}

#[test]
fn the_lcd_follows_the_current_page_and_turns_wrap() {
    use crate::runtime::PageTurn;
    use crate::watchers::key_display::KeyFace;
    use openlogi_core::binding::ActionRingIcon;
    let mut orch = paged_keypad();
    let face = |orch: &Orchestrator, key| orch.key_display_specs_for()[0].faces[&key].clone();
    let icon = |action: Action| KeyFace::Icon(ActionRingIcon::for_action(&action));

    assert_eq!(face(&orch, GridKey::Middle), icon(Action::Copy));
    assert_eq!(face(&orch, GridKey::TopLeft), KeyFace::Blank);

    orch.turn_keypad_page(Some(&ConfigKey::legacy_model("keypad")), PageTurn::Previous);
    assert_eq!(
        face(&orch, GridKey::Middle),
        icon(Action::Paste),
        "1 wraps back to 2"
    );
    assert_eq!(face(&orch, GridKey::TopLeft), icon(Action::Undo));

    orch.turn_keypad_page(Some(&ConfigKey::legacy_model("keypad")), PageTurn::Next);
    assert_eq!(
        face(&orch, GridKey::Middle),
        icon(Action::Copy),
        "2 wraps on to 1"
    );
}

#[test]
fn page_turns_need_pages_and_a_removed_page_falls_back_to_the_first() {
    use crate::runtime::PageTurn;
    let mut orch = orchestrator(Config::default());
    orch.devices = vec![wired_keypad("keypad", true)];
    orch.turn_keypad_page(Some(&ConfigKey::legacy_model("keypad")), PageTurn::Next);
    orch.turn_keypad_page(None, PageTurn::Next);
    assert_eq!(
        orch.keypad_page(&ConfigKey::legacy_model("keypad")),
        page(1)
    );

    let mut orch = paged_keypad();
    orch.turn_keypad_page(Some(&ConfigKey::legacy_model("keypad")), PageTurn::Next);
    assert_eq!(
        orch.keypad_page(&ConfigKey::legacy_model("keypad")),
        page(2)
    );
    orch.config
        .edit_device(&ConfigKey::legacy_model("keypad"), |device| {
            device.set_keypad_pages(page(1));
        });
    assert_eq!(
        orch.keypad_page(&ConfigKey::legacy_model("keypad")),
        page(1)
    );
}

/// A live key's press activates it and runs its press action; the page keys
/// then adjust it instead of turning the page, and a second press ends it.
#[test]
fn a_live_key_takes_over_the_page_keys_while_active() {
    use crate::live_keys::LiveAction;
    use crate::runtime::PageTurn;
    use openlogi_core::binding::{GridSlot, KeypadPage};
    use openlogi_core::config::{LiveKey, LiveSource};
    let slot = ButtonId::Grid(GridSlot {
        page: KeypadPage::FIRST,
        key: GridKey::Middle,
    });
    let mut volume = LiveKey::new(LiveSource::Volume);
    volume.on_press = Some(Action::MuteVolume);
    let mut config = Config::default();
    let pad = &ConfigKey::legacy_model("pad");
    config.edit_device(pad, |device| device.live_keys.insert(slot, volume));
    let mut orch = orchestrator(config);
    let now = std::time::Instant::now();
    let runs = |action| {
        Some(LiveAction {
            key: (pad.clone(), slot),
            action,
        })
    };

    assert_eq!(orch.turn_keypad_page(Some(pad), PageTurn::Next), None);
    assert_eq!(
        orch.press_live_key(Some(pad), slot, now),
        runs(Action::MuteVolume)
    );
    assert_eq!(
        orch.turn_keypad_page(Some(pad), PageTurn::Next),
        runs(Action::VolumeUp)
    );
    assert_eq!(
        orch.turn_keypad_page(Some(pad), PageTurn::Previous),
        runs(Action::VolumeDown)
    );
    assert_eq!(orch.press_live_key(Some(pad), slot, now), None);
    assert_eq!(orch.turn_keypad_page(Some(pad), PageTurn::Next), None);
    assert_eq!(
        orch.press_live_key(Some(pad), ButtonId::Back, now),
        None,
        "no live key there"
    );
}
/// A single-page keypad whose only configuration is a live key still gets a
/// capture session: the key must reach the agent to activate, and the paging
/// buttons to adjust it. Its face is the live value, not the binding's icon.
#[test]
fn a_keypad_with_only_a_live_key_is_captured() {
    use openlogi_core::binding::{Cid, GridSlot, KeypadPage};
    use openlogi_core::config::{LiveKey, LiveSource};
    let slot = ButtonId::Grid(GridSlot {
        page: KeypadPage::FIRST,
        key: GridKey::Middle,
    });
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
        device
            .live_keys
            .insert(slot, LiveKey::new(LiveSource::Volume))
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![wired_keypad("keypad", true)];

    let spec = sole_keyboard_spec(&orch).expect("a live key alone publishes a spec");
    assert!(spec.grid.contains(&GridKey::Middle));
    for paging in Cid::PAGING {
        assert!(
            spec.wanted.contains(&ControlId(paging.raw())),
            "{paging:?} not captured"
        );
    }
    assert_eq!(
        spec.bindings.get(&ButtonId::grid(GridKey::Middle)),
        Some(&Binding::Single(Action::ActivateLiveKey(slot)))
    );
}

/// A live battery key says whose battery it shows: the device's name, as the
/// user renamed it, stands under the value. The key's own label and symbol
/// win, and a hidden icon leaves the bar.
#[test]
fn a_live_battery_key_names_its_device() {
    use crate::live_keys::{LiveReadDone, LiveSources};
    use crate::watchers::key_display::{KeyFace, StyledFace};
    use openlogi_core::config::{KeyFaceStyle, KeySymbol, LiveKey, LiveSource};
    use openlogi_core::device::{BatteryInfo, BatteryLevel, BatteryStatus};

    let (keypad, mouse) = (
        ConfigKey::legacy_model("keypad"),
        ConfigKey::legacy_model("mouse"),
    );
    let slot = ButtonId::grid(GridKey::Middle);
    let mut config = Config::default();
    config.edit_device(&keypad, |device| {
        device
            .live_keys
            .insert(slot, LiveKey::new(LiveSource::Battery(mouse.clone())))
    });
    let mut orch = orchestrator(config);
    let mut shown = dev("mouse", 2, true);
    shown.codename = Some("MX MASTER 4".into());
    shown.battery = Some(BatteryInfo {
        percentage: Some(80),
        level: BatteryLevel::Good,
        status: BatteryStatus::Discharging,
    });
    orch.devices = vec![wired_keypad("keypad", true), shown];
    let now = std::time::Instant::now();
    for read in orch.live_key_reads(now) {
        let value = Some(LiveSources::default().read(&read));
        let done = LiveReadDone {
            id: read.id,
            ticket: read.ticket,
            value,
        };
        orch.set_live_value(done, now);
    }
    let face = |orch: &Orchestrator| -> StyledFace {
        let specs = orch.key_display_specs_for();
        match &specs[0].faces[&GridKey::Middle] {
            KeyFace::Styled(face) => StyledFace::clone(face),
            other => panic!("a live key is styled, got {other:?}"),
        }
    };

    let plain = face(&orch);
    assert_eq!(plain.label.as_deref(), Some("80%"));
    assert_eq!(plain.caption.as_deref(), Some("MX Master 4"));
    assert_eq!(plain.battery.map(|battery| battery.charge), Some(80));
    assert_eq!(plain.progress, None, "the battery already shows the charge");

    orch.config
        .edit_device(&mouse, |device| device.custom_name = Some("Desk".into()));
    assert_eq!(face(&orch).caption.as_deref(), Some("Desk"));

    let symbol = KeySymbol::Lucide("mouse".into());
    let mut style = KeyFaceStyle {
        label: Some("My\nmouse".into()),
        symbol: Some(symbol.clone()),
        ..KeyFaceStyle::default()
    };
    orch.config.edit_device(&keypad, |device| {
        device.key_faces.insert(slot, style.clone());
    });
    let named = face(&orch);
    assert_eq!(named.caption.as_deref(), Some("My mouse"));
    assert_eq!((named.battery, named.symbol), (None, Some(symbol)));
    assert_eq!(named.progress, Some(80));

    style.symbol = None;
    style.icon = false;
    orch.config.edit_device(&keypad, |device| {
        device.key_faces.insert(slot, style);
    });
    let bare = face(&orch);
    assert_eq!((bare.battery, bare.symbol), (None, None));
    assert_eq!(bare.progress, Some(80));
}

/// A keypad without live keys keeps exactly the capture it had: on one page
/// its paging buttons stay native and nothing unbound is captured.
#[test]
fn a_single_page_keypad_without_live_keys_leaves_its_paging_keys_native() {
    use openlogi_core::binding::Cid;
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
        device.bindings.insert(
            ButtonId::grid(GridKey::Middle),
            Binding::Single(Action::Copy),
        );
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![wired_keypad("keypad", true)];

    let spec = sole_keyboard_spec(&orch).expect("a bound key publishes a spec");
    for paging in Cid::PAGING {
        assert!(!spec.wanted.contains(&ControlId(paging.raw())));
    }
    assert_eq!(spec.grid.len(), 1);
}

/// A dialpad diverts exactly the rotary controls with a stored direction,
/// at the device's thumb-wheel speed.
#[test]
fn a_dialpad_diverts_only_the_rotary_controls_it_binds() {
    use openlogi_core::binding::Rotary;
    let dialpad = &openlogi_device_registry::dialpad::DIALPADS[0];
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("dialpad"), |device| {
        device
            .bindings
            .insert(ButtonId::DialRight, Binding::Single(Action::VolumeUp));
    });
    let mut orch = orchestrator(config);
    orch.devices = vec![AgentDevice {
        route: Some(DeviceRoute::Direct {
            vendor_id: dialpad.usb.vendor,
            product_id: dialpad.usb.product,
        }),
        slot: DIRECT_DEVICE_INDEX,
        kind: DeviceKind::Dialpad,
        ..dev("dialpad", DIRECT_DEVICE_INDEX, true)
    }];

    let spec = sole_keyboard_spec(&orch).expect("a bound direction publishes a spec");
    assert_eq!(
        spec.rotary,
        std::collections::BTreeSet::from([Rotary::Dial])
    );
    assert!(spec.wanted.is_empty());
}

/// A Bolt receiver inventory with an online mouse per `(slot, unit id)`,
/// each with the `0x2121` invert bit.
fn receiver_mice(mice: &[(u8, UnitId)]) -> DeviceInventory {
    let mut inventory = direct_inventory(None, UnitId::UNKNOWN);
    inventory.receiver.product_id = 0xc548;
    inventory.receiver.unique_id = Some("AA00".into());
    let template = inventory.paired.remove(0);
    for &(slot, unit_id) in mice {
        let mut mouse = template.clone();
        mouse.slot = slot;
        if let Some(model) = mouse.model_info.as_mut() {
            model.unit_id = unit_id;
        }
        mouse.capabilities = Some(Capabilities {
            scroll_inversion: true,
            ..Capabilities::presumed_from_kind(DeviceKind::Mouse)
        });
        inventory.paired.push(mouse);
    }
    inventory
}

/// The wheel modes `orch` wrote to the mouse under `key`, in order.
fn wheel_writes_to(orch: &Orchestrator, key: &str) -> Vec<WheelModeChange> {
    orch.publications
        .wheel_writes
        .lock()
        .expect("wheel writes")
        .iter()
        .filter(|(written, _)| written.as_str() == key)
        .map(|(_, change)| *change)
        .collect()
}

/// A mouse first seen on a receiver gets the firmware bit its receiver's new
/// vote calls for, never one computed from the inventory it replaces; and
/// when more mice turn that receiver's vote, the mouse already online is
/// rewritten too, though it did not reconnect.
#[test]
fn inventory_vote_change_updates_existing_wheel_bits() {
    use crate::orchestrator::devices::PairedInput;

    // Only a receiver whose node carries its mice's input has a vote: on
    // Linux each mouse has a node, and so a source, of its own.
    if !openlogi_hook::SOFTWARE_SCROLL_INVERSION || PairedInput::HOST != PairedInput::Receiver {
        return;
    }
    let receiver = UsbId::logitech(0xc548);
    let (a, b, c) = ((1, [1; 4].into()), (2, [2; 4].into()), (3, [3; 4].into()));
    let key_of = |slot: u8| {
        let mut probe = orchestrator(Config::default());
        probe.refresh_inventory(
            InventorySnapshot {
                inventories: vec![receiver_mice(&[a, b, c])],
                standalone: Vec::new(),
                hid_open_failures: false,
            },
            InventoryRefreshKind::Observed,
        );
        probe
            .devices
            .iter()
            .find(|dev| dev.slot == slot)
            .expect("mouse in the probe inventory")
            .config_key
            .clone()
    };
    let inverted = key_of(1);
    let mut config = Config::default();
    config.edit_device(&inverted, |device| device.invert_scroll = true);
    let mut orch = orchestrator(config);
    orch.set_os_mouse_hook_available(true);

    orch.refresh_inventory(
        InventorySnapshot {
            inventories: vec![receiver_mice(&[a])],
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert!(
        publishes(&orch, receiver),
        "the one mouse wants it reversed"
    );
    let first = wheel_writes_to(&orch, &inverted);
    assert!(!first.is_empty(), "the first sighting writes the wheel");
    assert!(
        first
            .iter()
            .all(|change| *change == WheelModeChange::Inversion(false)),
        "never the bit the old inventory called for: {first:?}"
    );

    orch.refresh_inventory(
        InventorySnapshot {
            inventories: vec![receiver_mice(&[a, b, c])],
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert!(!publishes(&orch, receiver), "two mice now decline it");
    assert_eq!(
        wheel_writes_to(&orch, &inverted).last(),
        Some(&WheelModeChange::Inversion(true)),
        "the mouse already online takes over its own inversion"
    );
}
