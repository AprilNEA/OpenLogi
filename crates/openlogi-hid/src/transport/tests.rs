use super::*;

#[test]
fn matches_usb_ble_and_keyboard_hidpp_collections() {
    assert!(is_hidpp_long_collection(HidUsage {
        page: 0xff00,
        id: 0x0002
    })); // USB / receiver / BT-classic
    assert!(is_hidpp_long_collection(HidUsage {
        page: 0xff43,
        id: 0x0202
    })); // BLE-direct (Lift, Signature)
    assert!(is_hidpp_long_collection(HidUsage {
        page: 0xff43,
        id: 0x0602
    })); // wired G-series keyboard (G513)
    assert!(is_hidpp_long_collection(HidUsage {
        page: 0xff43,
        id: 0x1a02
    })); // wired MX Creative Keypad
    assert!(is_hidpp_long_collection(HidUsage {
        page: 0xff43,
        id: 0x0302
    })); // wired G PRO 2 mouse (long)
    assert!(!is_hidpp_long_collection(HidUsage {
        page: 0xff43,
        id: 0x0301
    })); // its short collection: one node only
    assert!(!is_hidpp_long_collection(HidUsage {
        page: 0x0001,
        id: 0x0002
    })); // generic-desktop mouse
    assert!(!is_hidpp_long_collection(HidUsage {
        page: 0xff43,
        id: 0x0002
    })); // page right, usage wrong
}

/// Without its table entry, the MX Creative Keypad's only HID++ collection
/// (0xff43 / 0x1a02) is never opened.
#[test]
fn wired_keypad_collection_is_a_hidpp_candidate() {
    assert!(is_hidpp_candidate(
        UsbId::logitech(0xc354),
        HidUsage {
            page: 0xff43,
            id: 0x1a02
        },
        false
    ));
}

/// The wired G PRO 2 LIGHTSPEED mouse (`046d:c09a`) exposes a short (0x0301)
/// and a long (0x0302) vendor collection; only the long one is a candidate, so
/// the mouse enumerates as one HID++ node.
#[test]
fn wired_g_pro_2_long_collection_is_the_only_hidpp_candidate() {
    let usage = |id| HidUsage { page: 0xff43, id };
    assert!(is_hidpp_candidate(
        UsbId::logitech(0xc09a),
        usage(0x0302),
        false
    ));
    assert!(!is_hidpp_candidate(
        UsbId::logitech(0xc09a),
        usage(0x0301),
        false
    ));
}

#[test]
fn litra_ble_collection_is_not_a_hidpp_candidate() {
    assert!(!is_hidpp_candidate(
        UsbId::logitech(0xc900),
        HidUsage {
            page: 0xff43,
            id: 0x0202
        },
        false
    ));
    // The same BLE collection remains valid for ordinary directly-paired HID++
    // devices; filtering by usage page alone would regress those devices.
    assert!(is_hidpp_candidate(
        UsbId::logitech(0xb023),
        HidUsage {
            page: 0xff43,
            id: 0x0202
        },
        false
    ));
}

#[test]
fn only_ble_collection_is_long_only() {
    assert!(is_long_only_collection(HidUsage {
        page: 0xff43,
        id: 0x0202
    })); // BLE-direct → short-unsupported
    assert!(!is_long_only_collection(HidUsage {
        page: 0xff00,
        id: 0x0002
    })); // USB / receiver carries both reports
    assert!(!is_long_only_collection(HidUsage {
        page: 0xff43,
        id: 0x0602
    })); // wired G-series keyboard carries both
    assert!(!is_long_only_collection(HidUsage {
        page: 0xff43,
        id: 0x1a02
    })); // wired MX Creative Keypad carries both
    assert!(!is_long_only_collection(HidUsage {
        page: 0x0001,
        id: 0x0002
    })); // not a HID++ collection at all
}

#[test]
fn short_and_long_collections_of_one_interface_share_a_grouping_key() {
    // Real Bolt receiver paths: the short (Col01) and long (Col02) HID++
    // collections of interface MI_02 must collapse to the same key.
    let short = normalize_collection_path(
        r"\\?\HID#VID_046D&PID_C548&MI_02&Col01#7&348660ac&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}",
    );
    let long = normalize_collection_path(
        r"\\?\HID#VID_046D&PID_C548&MI_02&Col02#7&348660ac&0&0001#{4d1e55b2-f16f-11cf-88cb-001111000030}",
    );
    assert_eq!(short, long);
    assert_eq!(short, "vid_046d&pid_c548&mi_02#7&348660ac&0");
}

#[test]
fn distinct_interfaces_do_not_share_a_grouping_key() {
    // A different interface (MI_01) on the same receiver has its own instance
    // hash, so it must not pair with MI_02's HID++ collections.
    let mi01 = normalize_collection_path(
        r"\\?\HID#VID_046D&PID_C548&MI_01&Col02#7&1cc2d467&0&0001#{4d1e55b2-f16f-11cf-88cb-001111000030}",
    );
    let mi02 = normalize_collection_path(
        r"\\?\HID#VID_046D&PID_C548&MI_02&Col02#7&348660ac&0&0001#{4d1e55b2-f16f-11cf-88cb-001111000030}",
    );
    assert_ne!(mi01, mi02);
}

#[test]
fn distinct_physical_receivers_do_not_share_a_grouping_key() {
    // Two receivers plugged in at once (here two identical Bolt receivers, same
    // VID/PID/interface/collection) must not cross-pair: each physical device has a
    // distinct instance hash, which the key preserves.
    let recv_a = normalize_collection_path(
        r"\\?\HID#VID_046D&PID_C548&MI_02&Col01#7&348660ac&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}",
    );
    let recv_b = normalize_collection_path(
        r"\\?\HID#VID_046D&PID_C548&MI_02&Col01#7&9f1be20c&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}",
    );
    assert_ne!(recv_a, recv_b);

    let bolt = normalize_collection_path(
        r"\\?\HID#VID_046D&PID_C548&MI_02&Col02#7&348660ac&0&0001#{4d1e55b2-f16f-11cf-88cb-001111000030}",
    );
    let unifying = normalize_collection_path(
        r"\\?\HID#VID_046D&PID_C52B&MI_02&Col02#7&1a2b3c4d&0&0001#{4d1e55b2-f16f-11cf-88cb-001111000030}",
    );
    assert_ne!(bolt, unifying);
}

const UNIFYING_CHILD: &str = "/sys/devices/pci0000:00/0000:00:14.0/usb3/3-5/3-5.4/3-5.4.3/\
     3-5.4.3:1.2/0003:046D:C52B.0009/0003:046D:4076.000A";
const UNIFYING_RECEIVER: &str = "/sys/devices/pci0000:00/0000:00:14.0/usb3/3-5/3-5.4/3-5.4.3/\
     3-5.4.3:1.2/0003:046D:C52B.0009";
const BOLT_CHILD: &str = "/sys/devices/pci0000:00/0000:00:14.0/usb3/3-5/\
     0003:046D:C548.0001/0003:046D:B037.0002";
// A G915, wpid 407C, on c547.
const LIGHTSPEED_CHILD: &str = "/sys/devices/pci0000:00/0000:00:14.0/usb3/3-5/\
     0003:046D:C547.0003/0003:046D:407C.0004";
const UNRELATED: &str = "/sys/devices/pci0000:00/0000:00:15.0/i2c-0/0018:06CB:CE67.0001";

#[test]
fn child_of_unifying_receiver_is_detected() {
    assert!(is_receiver_child_sysfs_path(UNIFYING_CHILD));
}

#[test]
fn unifying_receiver_itself_is_not_a_child() {
    assert!(!is_receiver_child_sysfs_path(UNIFYING_RECEIVER));
}

#[test]
fn child_of_bolt_receiver_is_detected() {
    assert!(is_receiver_child_sysfs_path(BOLT_CHILD));
}

#[test]
fn child_of_lightspeed_receiver_is_detected() {
    assert!(is_receiver_child_sysfs_path(LIGHTSPEED_CHILD));
}

#[test]
fn unrelated_device_is_not_a_child() {
    assert!(!is_receiver_child_sysfs_path(UNRELATED));
}

#[test]
fn missing_grant_hint_names_the_agent_only_for_the_agent() {
    assert!(missing_grant_hint(true).contains("grant it to OpenLogi Agent under"));
    let command = missing_grant_hint(false);
    assert!(!command.contains("OpenLogi Agent"), "got: {command}");
    assert!(command.contains("the app that launched this command"));
}

#[test]
fn granted_open_hint_names_the_exclusive_holders() {
    // Karabiner-Elements seizes a Bluetooth-direct keyboard it modifies, which
    // blocks the HID++ collection on the same IOHIDDevice (issue #2171).
    assert!(GRANTED_OPEN_HINT.contains("Logi Options+"));
    assert!(GRANTED_OPEN_HINT.contains("Karabiner-Elements"));
    assert!(GRANTED_OPEN_HINT.contains("\"Modify events\""));
    assert!(GRANTED_OPEN_HINT.contains("log out and back in"));
}

#[cfg(target_os = "macos")]
#[test]
fn a_test_binary_is_not_the_agent() {
    assert!(!process_is_agent());
}
