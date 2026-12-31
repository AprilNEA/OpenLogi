use openlogi_core::device::{
    Capabilities, DeviceInventory, DeviceKind, PairedDevice, ReceiverInfo,
};
use openlogi_fixture::{CassetteExchange, HidCassette, RequestMatch};

pub(super) use crate::replay::test_support::short;
use crate::replay::test_support::{cassette, exact, h20, node_info, replay_channel};

use crate::replay::{
    NodePresence, OpenOutcome, RawWriterAvailability, ReceiverLinkState, ReceiverSlot,
    ReceiverSlotState, ReplayChannel, ReplayNode,
};
use crate::{DeviceRoute, NodeId};

pub(super) const DIRECT_CHANNEL: &str = "scenario-direct";
pub(super) const BOLT_CHANNEL: &str = "scenario-bolt";
pub(super) const BOLT_UID: &str = "A1B2C3D4E5F60708";
/// The wireless product id every scenario Bolt slot pairs and connects with.
const BOLT_SLOT_WPID: u16 = 0xb35b;

pub(super) struct DirectFixture {
    pub(super) node_id: NodeId,
    pub(super) inventory: DeviceInventory,
    pub(super) node: ReplayNode,
    pub(super) channel: ReplayChannel,
    pub(super) cassette: HidCassette,
}

pub(super) fn direct_fixture(open_outcome: OpenOutcome, probe_count: usize) -> DirectFixture {
    let node_id = NodeId::from("scenario-direct-node".to_string());
    let product_id = 0xb35b;
    let name = "Scenario Direct Mouse";
    let inventory = DeviceInventory {
        receiver: ReceiverInfo {
            name: name.to_string(),
            vendor_id: 0x046d,
            product_id,
            unique_id: None,
        },
        paired: vec![PairedDevice {
            slot: crate::DIRECT_DEVICE_INDEX,
            codename: Some(name.to_string()),
            wpid: None,
            kind: DeviceKind::Unknown,
            online: true,
            battery: None,
            model_info: None,
            capabilities: Some(Capabilities {
                pointer: true,
                ..Capabilities::default()
            }),
            settings_revision: 0,
            hidpp10: false,
        }],
    };
    let mut exchanges = Vec::new();
    for _ in 0..probe_count {
        exchanges.extend(direct_probe_exchanges());
    }
    DirectFixture {
        node_id: node_id.clone(),
        inventory,
        node: ReplayNode {
            info: node_info(node_id, product_id, name),
            presence: NodePresence::Present,
            open_outcome,
            channel: Some(DIRECT_CHANNEL.to_string()),
            raw_writer: RawWriterAvailability::Unavailable,
            receiver_slots: Vec::new(),
        },
        channel: replay_channel(DIRECT_CHANNEL),
        cassette: cassette("scenario-direct-probes", DIRECT_CHANNEL, exchanges),
    }
}

fn direct_probe_exchanges() -> Vec<CassetteExchange> {
    vec![
        h20(
            short(0xff, 0x00, 0x10, [0, 0, 0]),
            short(0xff, 0x00, 0x10, [4, 0, 0]),
        ),
        h20(
            short(0xff, 0x00, 0x00, [0x00, 0x01, 0]),
            short(0xff, 0x00, 0x00, [0x01, 0, 0]),
        ),
        h20(
            short(0xff, 0x01, 0x00, [0, 0, 0]),
            short(0xff, 0x01, 0x00, [2, 0, 0]),
        ),
        h20(
            short(0xff, 0x01, 0x10, [1, 0, 0]),
            short(0xff, 0x01, 0x10, [0x00, 0x01, 0]),
        ),
        h20(
            short(0xff, 0x01, 0x10, [2, 0, 0]),
            short(0xff, 0x01, 0x10, [0x22, 0x01, 0]),
        ),
    ]
}

pub(super) const HEADSET_CHANNEL: &str = "scenario-headset";

pub(super) struct HeadsetFixture {
    pub(super) node: ReplayNode,
    pub(super) channel: ReplayChannel,
    pub(super) cassette: HidCassette,
}

/// A G733-style headset dongle: its battery feature is the only evidence that a
/// device sits behind the node. The first of `adc_answers` rides the full probe,
/// each later one a cache-hit battery re-read.
pub(super) fn headset_fixture(adc_answers: &[Vec<u8>]) -> HeadsetFixture {
    battery_only_fixture(
        0x1f20,
        HEADSET_PRODUCT_ID,
        "G733 Gaming Headset",
        adc_answers,
    )
}

pub(super) const HEADSET_PRODUCT_ID: u16 = 0x0ab5;

/// `feature_id` sits at index 2. The first of `answers` rides the full probe,
/// each later one a cache-hit battery re-read. A legacy `0x1000` also answers
/// the probe's [`legacy_capability`] read.
pub(super) fn battery_only_fixture(
    feature_id: u16,
    product_id: u16,
    name: &str,
    answers: &[Vec<u8>],
) -> HeadsetFixture {
    let node_id = NodeId::from("scenario-headset-node".to_string());
    let [feature_high, feature_low] = feature_id.to_be_bytes();
    let mut exchanges = vec![
        h20(
            short(0xff, 0x00, 0x10, [0, 0, 0]),
            short(0xff, 0x00, 0x10, [4, 0, 0]),
        ),
        h20(
            short(0xff, 0x00, 0x00, [0x00, 0x01, 0]),
            short(0xff, 0x00, 0x00, [0x01, 0, 0]),
        ),
        h20(
            short(0xff, 0x01, 0x00, [0, 0, 0]),
            short(0xff, 0x01, 0x00, [2, 0, 0]),
        ),
        h20(
            short(0xff, 0x01, 0x10, [1, 0, 0]),
            short(0xff, 0x01, 0x10, [0x00, 0x01, 0]),
        ),
        h20(
            short(0xff, 0x01, 0x10, [2, 0, 0]),
            short(0xff, 0x01, 0x10, [feature_high, feature_low, 0]),
        ),
    ];
    if feature_id == 0x1000 {
        exchanges.push(legacy_capability());
    }
    exchanges.extend(
        answers
            .iter()
            .map(|answer| h20(short(0xff, 0x02, 0x00, [0, 0, 0]), answer.clone())),
    );
    HeadsetFixture {
        node: ReplayNode {
            info: node_info(node_id, product_id, name),
            presence: NodePresence::Present,
            open_outcome: OpenOutcome::Hidpp,
            channel: Some(HEADSET_CHANNEL.to_string()),
            raw_writer: RawWriterAvailability::Unavailable,
            receiver_slots: Vec::new(),
        },
        channel: replay_channel(HEADSET_CHANNEL),
        cassette: cassette("scenario-headset-probes", HEADSET_CHANNEL, exchanges),
    }
}

/// The legacy `0x1000` battery sits at index 2. `feature_id` sits at index 3;
/// the inventory probe lists it but never reads it. The first battery read rides
/// the full probe, each later one is a cache-hit re-read.
pub(super) fn setting_fixture(
    feature_id: u16,
    product_id: u16,
    name: &str,
    battery_reads: usize,
) -> HeadsetFixture {
    let node_id = NodeId::from("scenario-settings-node".to_string());
    let [feature_high, feature_low] = feature_id.to_be_bytes();
    let mut exchanges = vec![
        h20(
            short(0xff, 0x00, 0x10, [0, 0, 0]),
            short(0xff, 0x00, 0x10, [4, 0, 0]),
        ),
        h20(
            short(0xff, 0x00, 0x00, [0x00, 0x01, 0]),
            short(0xff, 0x00, 0x00, [0x01, 0, 0]),
        ),
        h20(
            short(0xff, 0x01, 0x00, [0, 0, 0]),
            short(0xff, 0x01, 0x00, [3, 0, 0]),
        ),
        h20(
            short(0xff, 0x01, 0x10, [1, 0, 0]),
            short(0xff, 0x01, 0x10, [0x00, 0x01, 0]),
        ),
        h20(
            short(0xff, 0x01, 0x10, [2, 0, 0]),
            short(0xff, 0x01, 0x10, [0x10, 0x00, 0]),
        ),
        h20(
            short(0xff, 0x01, 0x10, [3, 0, 0]),
            short(0xff, 0x01, 0x10, [feature_high, feature_low, 0]),
        ),
        legacy_capability(),
    ];
    exchanges.extend((0..battery_reads).map(|_| {
        h20(
            short(0xff, 0x02, 0x00, [0, 0, 0]),
            short(0xff, 0x02, 0x00, [50, 20, 0x00]),
        )
    }));
    HeadsetFixture {
        node: ReplayNode {
            info: node_info(node_id, product_id, name),
            presence: NodePresence::Present,
            open_outcome: OpenOutcome::Hidpp,
            channel: Some(HEADSET_CHANNEL.to_string()),
            raw_writer: RawWriterAvailability::Unavailable,
            receiver_slots: Vec::new(),
        },
        channel: replay_channel(HEADSET_CHANNEL),
        cassette: cassette("scenario-settings-probes", HEADSET_CHANNEL, exchanges),
    }
}

/// The `0x4220` lock-key state sits at index 3 and answers one `getLockState`
/// read.
pub(super) fn lock_key_fixture(
    product_id: u16,
    name: &str,
    battery_reads: usize,
    keys: u8,
) -> HeadsetFixture {
    let mut fixture = setting_fixture(0x4220, product_id, name, battery_reads);
    fixture.cassette.exchanges.push(h20(
        short(0xff, 0x03, 0x00, [0, 0, 0]),
        short(0xff, 0x03, 0x00, [keys, 0, 0]),
    ));
    fixture
}

/// Read once per full probe: four levels, rechargeable, no mileage, like the
/// `50`/`20` steps these fixtures report.
fn legacy_capability() -> CassetteExchange {
    h20(
        short(0xff, 0x02, 0x10, [0, 0, 0]),
        short(0xff, 0x02, 0x10, [4, 1 << 2, 0]),
    )
}

pub(super) fn adc_reading(voltage_mv: u16, flags: u8) -> Vec<u8> {
    let [high, low] = voltage_mv.to_be_bytes();
    short(0xff, 0x02, 0x00, [high, low, flags])
}

pub(super) fn adc_error(code: u8) -> Vec<u8> {
    vec![0x10, 0xff, 0xff, 0x02, 0x00, code, 0]
}

/// The voltage as big-endian millivolts, then the charging flags.
pub(super) fn voltage_reading(voltage_mv: u16, flags: u8) -> Vec<u8> {
    let [high, low] = voltage_mv.to_be_bytes();
    short(0xff, 0x02, 0x00, [high, low, flags])
}

#[derive(Clone, Copy)]
pub(super) struct BoltSlot {
    pub(super) slot: u8,
    pub(super) online: bool,
}

pub(super) struct BoltFixture {
    pub(super) node_id: NodeId,
    pub(super) inventory: DeviceInventory,
    pub(super) node: ReplayNode,
    pub(super) channel: ReplayChannel,
    pub(super) cassette: HidCassette,
}

pub(super) fn bolt_fixture(tag: &str, slots: &[BoltSlot], pass_count: usize) -> BoltFixture {
    // Register locks are host-wide. Independent replay scenarios must not
    // contend for the same synthetic receiver, including across test processes.
    let node_id = NodeId::from(format!("scenario-bolt-node-{}-{tag}", std::process::id()));
    let product_id = 0xc548;
    let mut exchanges = Vec::new();
    for _ in 0..pass_count {
        exchanges.extend(bolt_pass_exchanges(slots));
    }
    BoltFixture {
        node_id: node_id.clone(),
        inventory: DeviceInventory {
            receiver: ReceiverInfo {
                name: "Logi Bolt Receiver".to_string(),
                vendor_id: 0x046d,
                product_id,
                unique_id: Some(BOLT_UID.to_string()),
            },
            paired: slots
                .iter()
                .map(|spec| PairedDevice {
                    slot: spec.slot,
                    codename: Some(slot_name(spec.slot)),
                    wpid: Some(BOLT_SLOT_WPID),
                    kind: DeviceKind::Mouse,
                    online: spec.online,
                    battery: None,
                    model_info: None,
                    capabilities: None,
                    settings_revision: 0,
                    hidpp10: false,
                })
                .collect(),
        },
        node: ReplayNode {
            info: node_info(node_id, product_id, "Scenario Bolt Receiver"),
            presence: NodePresence::Present,
            open_outcome: OpenOutcome::Hidpp,
            channel: Some(BOLT_CHANNEL.to_string()),
            raw_writer: RawWriterAvailability::Unavailable,
            receiver_slots: slots
                .iter()
                .map(|spec| ReceiverSlot {
                    slot: spec.slot,
                    state: ReceiverSlotState::Paired(if spec.online {
                        ReceiverLinkState::Online
                    } else {
                        ReceiverLinkState::Offline
                    }),
                })
                .collect(),
        },
        channel: replay_channel(BOLT_CHANNEL),
        cassette: cassette("scenario-bolt-probes", BOLT_CHANNEL, exchanges),
    }
}

fn bolt_pass_exchanges(slots: &[BoltSlot]) -> Vec<CassetteExchange> {
    let mut exchanges = vec![
        exact(
            vec![0x10, 0xff, 0x81, 0x02, 0, 0, 0],
            Some(vec![
                0x10,
                0xff,
                0x81,
                0x02,
                0,
                u8::try_from(slots.len()).expect("at most six synthetic Bolt slots"),
                0,
            ]),
        ),
        exact(
            vec![0x10, 0xff, 0x83, 0xfb, 0, 0, 0],
            Some(unique_id_response()),
        ),
        exact(
            vec![0x10, 0xff, 0x81, 0x00, 0, 0, 0],
            Some(vec![0x10, 0xff, 0x81, 0x00, 0, 1, 0]),
        ),
        exact(
            vec![0x10, 0xff, 0x80, 0x02, 0x02, 0, 0],
            Some(vec![0x10, 0xff, 0x80, 0x02, 0x02, 0, 0]),
        ),
    ];
    for slot in 1..=6 {
        let request = vec![0x10, 0xff, 0x83, 0xb5, 0x50 + slot, 0, 0];
        let response = slots
            .iter()
            .find(|spec| spec.slot == slot)
            .copied()
            .map_or_else(
                || vec![0x10, 0xff, 0x8f, 0x83, 0xb5, 0x02, 0],
                pairing_response,
            );
        exchanges.push(exact(request, Some(response)));
        if slots.iter().any(|spec| spec.slot == slot) {
            exchanges.push(exact(
                vec![0x10, 0xff, 0x83, 0xb5, 0x60 + slot, 0x01, 0],
                Some(codename_response(slot)),
            ));
        }
    }
    for spec in slots.iter().filter(|spec| spec.online) {
        exchanges.push(h20(
            short(spec.slot, 0x00, 0x10, [0, 0, 0]),
            short(spec.slot, 0x00, 0x10, [4, 0, 0]),
        ));
        exchanges.push(h20(
            short(spec.slot, 0x00, 0x00, [0x00, 0x01, 0]),
            short(spec.slot, 0x00, 0x00, [0, 0, 0]),
        ));
    }
    exchanges
}

fn unique_id_response() -> Vec<u8> {
    let mut response = vec![0; 20];
    response[..4].copy_from_slice(&[0x11, 0xff, 0x83, 0xfb]);
    response[4..].copy_from_slice(BOLT_UID.as_bytes());
    response
}

fn pairing_response(spec: BoltSlot) -> Vec<u8> {
    let mut response = vec![0; 20];
    response[..4].copy_from_slice(&[0x11, 0xff, 0x83, 0xb5]);
    response[4] = 0x50 + spec.slot;
    response[5] = 0x02 | u8::from(!spec.online) << 6;
    response[6..8].copy_from_slice(&BOLT_SLOT_WPID.to_le_bytes());
    response[8..12].copy_from_slice(&[0, 0, 0, spec.slot]);
    response
}

fn codename_response(slot: u8) -> Vec<u8> {
    let name = slot_name(slot);
    let mut response = vec![0; 20];
    response[..4].copy_from_slice(&[0x11, 0xff, 0x83, 0xb5]);
    response[4] = 0x60 + slot;
    response[5] = 1;
    response[6] = u8::try_from(name.len()).expect("short synthetic codename");
    response[7..7 + name.len()].copy_from_slice(name.as_bytes());
    response
}

fn slot_name(slot: u8) -> String {
    format!("slot-{slot}")
}

pub(super) struct DpiFixture {
    pub(super) node_id: NodeId,
    pub(super) route: DeviceRoute,
    pub(super) node: ReplayNode,
    pub(super) channel: ReplayChannel,
    pub(super) cassette: HidCassette,
    pub(super) held_request: Vec<u8>,
}

pub(super) fn malformed_dpi_fixture() -> DpiFixture {
    let bolt = bolt_fixture(
        "malformed-dpi",
        &[BoltSlot {
            slot: 1,
            online: true,
        }],
        1,
    );
    let held_request = short(1, 0x05, 0x20, [0, 0, 0]);
    let exchanges = vec![
        exact(
            vec![0x10, 0xff, 0x83, 0xfb, 0, 0, 0],
            Some(unique_id_response()),
        ),
        h20(
            short(1, 0x00, 0x10, [0, 0, 0]),
            short(1, 0x00, 0x10, [4, 0, 0]),
        ),
        h20(
            short(1, 0x00, 0x00, [0x22, 0x01, 0]),
            short(1, 0x00, 0x00, [0x05, 0, 0]),
        ),
        h20(
            held_request.clone(),
            vec![0x10, 1, 0xff, 0x05, 0x20, 0xff, 0],
        ),
    ];
    DpiFixture {
        node_id: bolt.node_id,
        route: DeviceRoute::Bolt {
            receiver_uid: BOLT_UID.to_string(),
            slot: 1,
        },
        node: bolt.node,
        channel: bolt.channel,
        cassette: cassette("malformed-late-dpi", BOLT_CHANNEL, exchanges),
        held_request,
    }
}

pub(super) const HIDPP20_RECEIVER_CHANNEL: &str = "scenario-hidpp20-receiver";
pub(super) const HIDPP20_RECEIVER_UID: &str = "695A8298";

pub(super) struct Hidpp20ReceiverFixture {
    pub(super) node: ReplayNode,
    pub(super) channel: ReplayChannel,
    pub(super) cassette: HidCassette,
}

/// A `c54f`-style receiver that speaks HID++ 2.0 itself. `passes` lists, per
/// enumeration pass, the slots whose device answers its ping; every other
/// slot in `1..=6` stays silent. A slot answering for the first time gets a
/// feature walk that exposes `0x2201`; later passes reuse the cached probe.
pub(super) fn hidpp20_receiver_fixture(tag: &str, passes: &[&[u8]]) -> Hidpp20ReceiverFixture {
    let node_id = NodeId::from(format!(
        "scenario-hidpp20-node-{}-{tag}",
        std::process::id()
    ));
    let mut exchanges = Vec::new();
    let mut walked = Vec::new();
    for online in passes {
        exchanges.extend(hidpp20_receiver_unit_id_exchanges());
        for slot in 1..=6 {
            let ping = short(slot, 0x00, 0x10, [0, 0, 0x5a]);
            if online.contains(&slot) {
                exchanges.push(h20(ping, short(slot, 0x00, 0x10, [4, 2, 0x5a])));
                if !walked.contains(&slot) {
                    walked.push(slot);
                    exchanges.extend(slot_feature_walk(slot));
                }
            } else {
                exchanges.push(silent(ping));
            }
        }
    }
    Hidpp20ReceiverFixture {
        node: ReplayNode {
            info: node_info(node_id, 0xc54f, "Scenario HID++ 2.0 Receiver"),
            presence: NodePresence::Present,
            open_outcome: OpenOutcome::Hidpp,
            channel: Some(HIDPP20_RECEIVER_CHANNEL.to_string()),
            raw_writer: RawWriterAvailability::Unavailable,
            receiver_slots: Vec::new(),
        },
        channel: replay_channel(HIDPP20_RECEIVER_CHANNEL),
        cassette: cassette(
            "scenario-hidpp20-receiver-probes",
            HIDPP20_RECEIVER_CHANNEL,
            exchanges,
        ),
    }
}

/// A [`hidpp20_receiver_fixture`] node scripted for one route resolution:
/// the receiver's unit-id read, then — when `dpi_on_slot_one` — an
/// `AdjustableDpi` read of 800 DPI from the device on slot 1.
pub(super) fn hidpp20_receiver_route_fixture(
    tag: &str,
    dpi_on_slot_one: bool,
) -> Hidpp20ReceiverFixture {
    let mut fixture = hidpp20_receiver_fixture(tag, &[]);
    let mut exchanges = hidpp20_receiver_unit_id_exchanges();
    if dpi_on_slot_one {
        exchanges.extend([
            h20(
                short(1, 0x00, 0x10, [0, 0, 0]),
                short(1, 0x00, 0x10, [4, 0, 0]),
            ),
            h20(
                short(1, 0x00, 0x00, [0x22, 0x01, 0]),
                short(1, 0x00, 0x00, [0x05, 0, 0]),
            ),
            h20(
                short(1, 0x05, 0x20, [0, 0, 0]),
                short(1, 0x05, 0x20, [0, 0x03, 0x20]),
            ),
        ]);
    }
    fixture.cassette = cassette(
        "scenario-hidpp20-receiver-route",
        HIDPP20_RECEIVER_CHANNEL,
        exchanges,
    );
    fixture
}

/// The receiver answering `getFeature(0x0003)` and `getDeviceInfo` at `0xFF`
/// with unit id [`HIDPP20_RECEIVER_UID`].
fn hidpp20_receiver_unit_id_exchanges() -> Vec<CassetteExchange> {
    let mut device_info = vec![0; 20];
    device_info[..5].copy_from_slice(&[0x11, 0xff, 0x02, 0x00, 7]);
    device_info[5..9].copy_from_slice(&[0x69, 0x5a, 0x82, 0x98]);
    vec![
        h20(
            short(0xff, 0x00, 0x00, [0x00, 0x03, 0]),
            short(0xff, 0x00, 0x00, [0x02, 0, 0]),
        ),
        h20(short(0xff, 0x02, 0x00, [0, 0, 0]), device_info),
    ]
}

/// A [`hidpp20_receiver_fixture`] node whose slot-1 device answers its ping
/// and then falls silent: its feature walk's first request never gets a reply.
pub(super) fn hidpp20_receiver_stalled_walk_fixture(tag: &str) -> Hidpp20ReceiverFixture {
    let mut fixture = hidpp20_receiver_fixture(tag, &[]);
    let mut exchanges = hidpp20_receiver_unit_id_exchanges();
    exchanges.push(h20(
        short(1, 0x00, 0x10, [0, 0, 0x5a]),
        short(1, 0x00, 0x10, [4, 2, 0x5a]),
    ));
    exchanges.push(silent(short(1, 0x00, 0x10, [0, 0, 0])));
    for slot in 2..=6 {
        exchanges.push(silent(short(slot, 0x00, 0x10, [0, 0, 0x5a])));
    }
    fixture.cassette = cassette(
        "scenario-hidpp20-receiver-stalled-walk",
        HIDPP20_RECEIVER_CHANNEL,
        exchanges,
    );
    fixture
}

/// The paired device a [`hidpp20_receiver_fixture`] slot reports.
pub(super) fn hidpp20_receiver_device(slot: u8, online: bool) -> PairedDevice {
    PairedDevice {
        slot,
        codename: None,
        wpid: None,
        kind: DeviceKind::Unknown,
        online,
        battery: None,
        model_info: None,
        capabilities: Some(Capabilities {
            pointer: true,
            ..Capabilities::default()
        }),
        settings_revision: 0,
        hidpp10: false,
    }
}

/// Version ping plus a feature table of `FeatureSet` and `0x2201`.
fn slot_feature_walk(slot: u8) -> Vec<CassetteExchange> {
    vec![
        h20(
            short(slot, 0x00, 0x10, [0, 0, 0]),
            short(slot, 0x00, 0x10, [4, 0, 0]),
        ),
        h20(
            short(slot, 0x00, 0x00, [0x00, 0x01, 0]),
            short(slot, 0x00, 0x00, [0x01, 0, 0]),
        ),
        h20(
            short(slot, 0x01, 0x00, [0, 0, 0]),
            short(slot, 0x01, 0x00, [2, 0, 0]),
        ),
        h20(
            short(slot, 0x01, 0x10, [1, 0, 0]),
            short(slot, 0x01, 0x10, [0x00, 0x01, 0]),
        ),
        h20(
            short(slot, 0x01, 0x10, [2, 0, 0]),
            short(slot, 0x01, 0x10, [0x22, 0x01, 0]),
        ),
    ]
}

pub(super) fn connection_notification(slot: u8) -> Vec<u8> {
    let mut report = vec![0; 20];
    report[..3].copy_from_slice(&[0x11, slot, 0x41]);
    report[4] = 0x02;
    report[5..7].copy_from_slice(&BOLT_SLOT_WPID.to_le_bytes());
    report
}

/// A request the device never answers: an empty or offline receiver slot.
fn silent(request: Vec<u8>) -> CassetteExchange {
    CassetteExchange {
        request_match: RequestMatch::Hidpp20,
        request,
        response: None,
        required: true,
    }
}
