//! Linux input-device access probes.
//!
//! There is no privacy-consent database here: access comes from the udev rules
//! that put `/dev/uinput`, the Logitech `/dev/hidraw*` nodes, and those devices'
//! `/dev/input/event*` nodes in reach of the user, so each probe is an `open()`
//! that is immediately dropped.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use openlogi_core::hid::LOGITECH_VENDOR_ID;
use openlogi_core::uinput;

use crate::PermissionStatus;

/// Probe Linux input-device access: `/dev/uinput` (read/write), at least one
/// Logitech `/dev/hidraw*` (read/write), and those devices' `/dev/input/event*`
/// nodes (read).
///
/// All three matter, and the third is not implied by the other two. HID++ rides
/// hidraw, so DPI and SmartShift work off that alone, while button remapping
/// needs the hook to read the mouse's event node — which `logind` does not grant
/// on its own for a Bluetooth-direct mouse, whose node hangs off
/// `/devices/virtual/misc/uhid` and has no seat. Leftover rules from another
/// Logitech manager typically cover hidraw and uinput but not that, so reporting
/// on two probes called such a system `Granted` while remapping silently did
/// nothing.
///
/// - `Granted` — all three are accessible.
/// - `Denied` — any one of them is present but inaccessible.
/// - `Unknown` — uinput is fine but no Logitech hidraw is connected.
#[must_use]
pub fn input_device_access() -> PermissionStatus {
    Probes {
        uinput_read_write: probe_uinput(),
        hidraw: probe_logitech_hidraw(),
        event: probe_logitech_event(),
    }
    .into()
}

/// What probing the Logitech `/dev/hidraw*` nodes established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HidrawProbe {
    /// At least one Logitech hidraw opened read/write, and none was refused.
    Accessible,
    /// At least one Logitech hidraw is present but `open()` was refused.
    Denied,
    /// No Logitech hidraw is connected to probe.
    NonePresent,
}

/// What probing the hook-relevant Logitech `/dev/input/event*` nodes
/// established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EventProbe {
    /// Every matching node opened for reading.
    Readable,
    /// At least one matching node refused `open()`.
    Denied,
    /// No matching node was found to probe.
    NonePresent,
}

/// All three probes, taken together.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Probes {
    /// `/dev/uinput` opened for reading and writing.
    pub(crate) uinput_read_write: bool,
    pub(crate) hidraw: HidrawProbe,
    pub(crate) event: EventProbe,
}

/// The verdict is a total function of the three probes — split from the
/// probing itself so it is testable without device nodes.
///
/// `EventProbe::NonePresent` does not block `Granted`: with an accessible
/// hidraw it points at sysfs being unreadable rather than at a permission
/// problem. Only a definite denial downgrades, so a working setup can never be
/// reported as broken.
impl From<Probes> for PermissionStatus {
    fn from(probes: Probes) -> Self {
        match (probes.uinput_read_write, probes.hidraw, probes.event) {
            (false, _, _) | (_, HidrawProbe::Denied, _) | (_, _, EventProbe::Denied) => {
                Self::Denied
            }
            (true, HidrawProbe::Accessible, _) => Self::Granted,
            (true, HidrawProbe::NonePresent, _) => Self::Unknown,
        }
    }
}

/// Can the injector and the hook create their virtual devices on
/// `/dev/uinput`? NotFound (module not loaded) counts as no.
fn probe_uinput() -> bool {
    probe_uinput_at(Path::new("/dev/uinput"))
}

/// Open `node` for reading and writing, as `evdev`'s
/// `VirtualDeviceBuilder::new` does before it creates a device.
///
/// A write-only probe is not enough. Another package's rule that sets the
/// node's mode to `0620` clamps the ACL mask, so logind's `uaccess` entry
/// grants write alone. The node then passes a write-only `open()`, and device
/// creation still fails with `EACCES` (#1414).
pub(crate) fn probe_uinput_at(node: &Path) -> bool {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(node)
        .is_ok()
}

/// Probe every Logitech `/dev/hidraw*` node and fold the outcomes.
///
/// One accessible node is not enough: a USB Litra must not mask a Bluetooth
/// keyboard whose node has no ACL. The OpenLogi rules grant every Logitech
/// hidraw, so any refusal is a real access problem. On a multi-seat system a
/// device on another seat is intentionally inaccessible, which reads as a
/// denial here as it does for the event probe.
fn probe_logitech_hidraw() -> HidrawProbe {
    let Ok(entries) = fs::read_dir("/dev") else {
        return HidrawProbe::NonePresent;
    };
    let outcomes = entries.filter_map(Result::ok).filter_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        if !name.starts_with("hidraw") || !is_logitech_hidraw(&name) {
            return None;
        }
        Some(
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(Path::new("/dev").join(&name))
                .map(|_| ())
                .map_err(|error| error.kind()),
        )
    });
    fold_hidraw_access(outcomes)
}

/// Fold each Logitech hidraw node's open outcome into a [`HidrawProbe`].
///
/// A refusal on any node is a denial, even when another node opened: a USB
/// device must not hide a Bluetooth one whose ACL is missing. Errors other
/// than `PermissionDenied` (a device unplugged mid-walk) are neither evidence
/// of access nor of its absence.
pub(crate) fn fold_hidraw_access(
    outcomes: impl IntoIterator<Item = Result<(), ErrorKind>>,
) -> HidrawProbe {
    let mut accessible = false;
    let mut denied = false;
    for outcome in outcomes {
        match outcome {
            Ok(()) => accessible = true,
            Err(ErrorKind::PermissionDenied) => {
                denied = true;
                break;
            }
            Err(_) => {}
        }
    }
    if denied {
        HidrawProbe::Denied
    } else if accessible {
        HidrawProbe::Accessible
    } else {
        HidrawProbe::NonePresent
    }
}

/// Probe the Logitech `/dev/input/event*` nodes the hook would grab.
///
/// Read access is what the hook needs: it enumerates event nodes, keeps the
/// Logitech mice, and grabs them exclusively. `evdev::enumerate` silently skips
/// any node it cannot open, so a denied node does not surface as an error — the
/// mouse simply never appears and remapping does nothing.
///
/// Only the nodes the hook would actually grab count, and among those one denial
/// outweighs any number of readable siblings, as for hidraw. The hook needs
/// *each* mouse's own event node, so stopping at the first readable one would
/// let one mouse mask another whose node is denied — and which is seen first is
/// only filesystem order.
///
/// The capability filter is not optional. A single Logitech device publishes
/// several event nodes, and the non-pointer ones legitimately have no `uaccess`
/// ACL: a G502 exposes `Logitech G502 HERO Gaming Mouse Keyboard` alongside the
/// mouse, root-owned, on a correctly configured machine. Counting every node of
/// a Logitech device would report `Denied` for that, which is a working system.
/// [`is_hookable_logitech_mouse`] applies the same `clicks && moves` test the
/// hook's own `is_hookable_mouse` does.
///
/// Clicking and moving is not enough either: the node must also be one the
/// OpenLogi udev rules grant, and they grant only what udev classifies as a
/// mouse (`ID_INPUT_MOUSE`). systemd's hwdb clears that for a few keyboards
/// whose receiver node also reports `REL_X`, `REL_Y` and `BTN_LEFT` — the MX
/// Keys and the Craft on a Unifying receiver — so their nodes stay root-owned
/// on a correctly configured machine, and their keystrokes stay private.
/// Counting such a node reported `Denied` (#2365). See [`UdevMouse`].
fn probe_logitech_event() -> EventProbe {
    let Ok(entries) = fs::read_dir("/dev/input") else {
        return EventProbe::NonePresent;
    };
    let names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    classify_event_nodes(names.iter().map(String::as_str), &SystemNodes)
}

/// What [`classify_event_nodes`] reads about each `/dev/input` entry: the
/// running system's, or a fixture's in the tests.
pub(crate) trait EventNodes {
    /// The entry's sysfs `device/<attr>`, e.g. `attr(node, "id/vendor")`.
    fn attr(&self, node: &str, attr: &str) -> Option<String>;

    /// What udev's database says the entry is.
    fn udev_mouse(&self, node: &str) -> UdevMouse;

    /// Open the entry for reading, as the hook does.
    fn open(&self, node: &str) -> Result<(), ErrorKind>;
}

/// sysfs under `/sys/class/input`, udev's database under `/run/udev/data`, and
/// the nodes under `/dev/input`.
struct SystemNodes;

impl EventNodes for SystemNodes {
    fn attr(&self, node: &str, attr: &str) -> Option<String> {
        fs::read_to_string(format!("/sys/class/input/{node}/device/{attr}")).ok()
    }

    /// udev keys its record of a character device by `c<major>:<minor>`, which
    /// sysfs `dev` holds as `13:67`.
    fn udev_mouse(&self, node: &str) -> UdevMouse {
        fs::read_to_string(format!("/sys/class/input/{node}/dev"))
            .and_then(|dev| fs::read_to_string(format!("/run/udev/data/c{}", dev.trim())))
            .map_or(UdevMouse::Unrecorded, |record| {
                UdevMouse::from_record(&record)
            })
    }

    fn open(&self, node: &str) -> Result<(), ErrorKind> {
        fs::OpenOptions::new()
            .read(true)
            .open(Path::new("/dev/input").join(node))
            .map(|_| ())
            .map_err(|e| e.kind())
    }
}

/// udev's answer to whether an event node is a mouse: the `ID_INPUT_MOUSE`
/// property that `70-openlogi.rules` matches before it tags a node `uaccess`.
///
/// Only [`UdevMouse::NotMouse`] takes a node out of the probe. Without a record
/// (no udev, or a sandbox that hides its database) the capability test decides
/// alone, as it did before udev was consulted.
///
/// The hook does not consult udev, so on a setup that makes every input node
/// readable (the `input`-group variant of the rules) it still grabs such a
/// keyboard (#2367). That does not change the verdict: only a node that
/// refuses `open()` reports `Denied`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UdevMouse {
    /// The record sets `ID_INPUT_MOUSE=1`.
    Mouse,
    /// The record does not: the `input_id` builtin, or an hwdb entry such as
    /// the MX Keys' `ID_INPUT_MOUSE=0`, classified the node as something else.
    NotMouse,
    /// udev keeps no record of the node that this process can read.
    Unrecorded,
}

impl UdevMouse {
    /// Classify a udev database record, whose `E:` lines are the node's
    /// properties.
    pub(crate) fn from_record(record: &str) -> Self {
        if record.lines().any(|line| line == "E:ID_INPUT_MOUSE=1") {
            Self::Mouse
        } else {
            Self::NotMouse
        }
    }
}

/// The decision half of [`probe_logitech_event`], over `/dev/input` entry
/// names and what [`EventNodes`] reads about them — so which nodes count is
/// testable without device nodes. Only a candidate node is opened.
pub(crate) fn classify_event_nodes<'a>(
    nodes: impl IntoIterator<Item = &'a str>,
    source: &impl EventNodes,
) -> EventProbe {
    fold_event_access(
        nodes
            .into_iter()
            .filter(|node| {
                node.starts_with("event")
                    && is_hookable_logitech_mouse(|attr| source.attr(node, attr))
                    && source.udev_mouse(node) != UdevMouse::NotMouse
            })
            .map(|node| source.open(node)),
    )
}

/// Fold each node's open outcome into an [`EventProbe`], denial first.
///
/// Split from [`probe_logitech_event`] so the precedence rule is testable
/// without device nodes — in particular that it does not depend on the order
/// the nodes happen to be walked in.
///
/// Anything other than `PermissionDenied` (a device unplugged mid-walk, say) is
/// neither evidence of access nor of its absence, so it is ignored.
pub(crate) fn fold_event_access(
    outcomes: impl IntoIterator<Item = Result<(), ErrorKind>>,
) -> EventProbe {
    let mut any_accessible = false;
    let mut any_denied = false;

    for outcome in outcomes {
        match outcome {
            Ok(()) => any_accessible = true,
            Err(ErrorKind::PermissionDenied) => any_denied = true,
            Err(_) => {}
        }
    }

    if any_denied {
        EventProbe::Denied
    } else if any_accessible {
        EventProbe::Readable
    } else {
        EventProbe::NonePresent
    }
}

/// Is this event node a Logitech mouse the hook would grab?
///
/// Vendor comes from sysfs `device/id/vendor` (four hex digits, e.g. `046d`);
/// the rest mirrors the hook's `is_hookable_mouse`, which needs a device that
/// both clicks and moves relatively. The combo-device exclusions it also applies
/// are omitted deliberately: they decide whether grabbing is *safe*, while this
/// only needs to know which nodes are candidates at all.
///
/// OpenLogi's own uinput devices are excluded first, as the hook excludes them.
/// A pass-through mouse mirrors the vendor and capabilities of the mouse it
/// re-injects, so it passes every other test here — yet its node is created by
/// the agent, root-owned without a `uaccess` ACL, and never grabbed. Counting it
/// reported `Denied` whenever the agent was hooking a mouse (#1959).
fn is_hookable_logitech_mouse(attr: impl Fn(&str) -> Option<String>) -> bool {
    if attr("name").is_some_and(|name| uinput::is_own_device(name.trim_end_matches('\n'))) {
        return false;
    }
    let logitech = attr("id/vendor")
        .and_then(|vendor| u16::from_str_radix(vendor.trim(), 16).ok())
        .is_some_and(|vid| vid == LOGITECH_VENDOR_ID);
    if !logitech {
        return false;
    }
    let moves = attr("capabilities/rel").is_some_and(|rel| {
        has_capability_bit(&rel, REL_X_BIT) && has_capability_bit(&rel, REL_Y_BIT)
    });
    let clicks = attr("capabilities/key").is_some_and(|key| has_capability_bit(&key, BTN_LEFT_BIT));
    moves && clicks
}

/// `REL_X` / `REL_Y` and `BTN_LEFT` as their kernel event codes, the bit
/// positions sysfs capability bitmaps use.
const REL_X_BIT: usize = 0x00;
const REL_Y_BIT: usize = 0x01;
const BTN_LEFT_BIT: usize = 0x110;

/// Is `bit` set in a sysfs capability bitmap?
///
/// The kernel prints these as space-separated hex words, most significant
/// first — `ffff0000 0 0 0 0` sets `BTN_LEFT` (bit 0x110) in the fifth word from
/// the end. Reversing gives word `bit / 64` at its natural index.
pub(crate) fn has_capability_bit(bitmap: &str, bit: usize) -> bool {
    bitmap
        .split_whitespace()
        .rev()
        .nth(bit / u64::BITS as usize)
        .and_then(|word| u64::from_str_radix(word, 16).ok())
        .is_some_and(|word| word >> (bit % u64::BITS as usize) & 1 == 1)
}

/// Match a hidraw's sysfs `uevent` line `HID_ID=0003:0000046D:0000C52B`
/// (bus : vendor : product) against the Logitech vendor ID — numerically, so
/// `0000046D` and `046d` both match.
fn is_logitech_hidraw(hidraw_name: &str) -> bool {
    let uevent_path = format!("/sys/class/hidraw/{hidraw_name}/device/uevent");
    let Ok(contents) = fs::read_to_string(&uevent_path) else {
        return false;
    };
    contents.lines().any(|line| {
        line.starts_with("HID_ID=")
            && line
                .split(':')
                .nth(1)
                .and_then(|vendor| u16::from_str_radix(vendor.trim(), 16).ok())
                .is_some_and(|vid| vid == LOGITECH_VENDOR_ID)
    })
}
