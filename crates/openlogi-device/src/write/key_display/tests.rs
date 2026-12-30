use std::time::Duration;

use openlogi_core::binding::GridKey;
use openlogi_device_registry::keypad::{KeyGrid, find_keypad};

use super::*;
use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};
use crate::replay::ReplayChannelHandle;

const KEYPAD: DeviceRoute = DeviceRoute::Direct {
    vendor_id: 0x046d,
    product_id: 0xc354,
};

const WAIT: Duration = Duration::from_secs(5);

fn display() -> KeyDisplay {
    key_display_for(&KEYPAD).expect("the MX Creative Keypad's keys are displays")
}

fn jpeg(len: usize) -> KeyImageJpeg {
    // Distinct bytes, so a misplaced chunk cannot pass for a correct one.
    let bytes = (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect();
    KeyImageJpeg::new(bytes).unwrap()
}

/// An image acknowledgement with the observed 32-byte report length.
fn hardware_ack_for(part: u8, status: [u8; 2]) -> Vec<u8> {
    let mut ack = vec![0u8; 32];
    ack[..7].copy_from_slice(&[0x13, 0xff, 0x02, 0x2b, part, status[0], status[1]]);
    ack
}

/// The ack the hardware sent for a single-packet tile.
fn hardware_ack() -> Vec<u8> {
    hardware_ack_for(0xc1, ACK_ACCEPTED)
}

/// An ack for a single-packet tile carrying `status`.
fn ack_with_status(status: [u8; 2]) -> Vec<u8> {
    hardware_ack_for(0xc1, status)
}

async fn keypad(acks: bool) -> (SharedChannel, ReplayChannelHandle) {
    answering(acks.then(hardware_ack)).await
}

/// A keypad that answers every image packet with `answer`, or never.
async fn answering(answer: Option<Vec<u8>>) -> (SharedChannel, ReplayChannelHandle) {
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        answer
            .clone()
            .filter(|_| request.first() == Some(&IMAGE_HEADER[0]))
    });
    (
        SharedChannel::new(scripted_channel(raw).await, KEYPAD),
        handle,
    )
}

/// Byte-for-byte the first header for key 1 with a 1024-byte JPEG. The packet
/// layout was hardware-verified in 2026-10; top-left `x = 25` was validated in
/// 2026-12.
#[test]
fn a_single_packet_tile_matches_the_hardware_verified_header() {
    let display = display();
    let origin = display.key_origin(GridKey::TopLeft.position()).unwrap();
    let packets = image_packets(origin, display.key_size, &jpeg(1024));

    assert_eq!(packets.len(), 1);
    assert_eq!(packets[0].len(), PACKET_LEN);
    assert_eq!(
        packets[0][..FIRST_HEADER_LEN],
        [
            0x14, 0xff, 0x02, 0x2b, 0xe1, 0x01, 0x00, 0x01, 0x00, 0x00, 0x19, 0x00, 0x06, 0x00,
            0x76, 0x00, 0x76, 0x00, 0x04, 0x00,
        ]
    );
    assert_eq!(
        packets[0][FIRST_HEADER_LEN..FIRST_HEADER_LEN + 1024],
        *jpeg(1024).as_bytes()
    );
    assert!(
        packets[0][FIRST_HEADER_LEN + 1024..]
            .iter()
            .all(|b| *b == 0)
    );
}

#[test]
fn a_large_image_continues_in_marked_packets_that_carry_the_rest() {
    let first_room = PACKET_LEN - FIRST_HEADER_LEN;
    let next_room = PACKET_LEN - NEXT_HEADER_LEN;
    let len = first_room + next_room + 10;
    let image = jpeg(len);
    let packets = image_packets(PanelPoint { x: 181, y: 164 }, 118, &image);

    assert_eq!(packets.len(), 3);
    // First: index 1, first marker, not last; declares the whole length.
    assert_eq!(packets[0][4], 0xa1);
    assert_eq!(
        packets[0][18..20],
        u16::try_from(len).unwrap().to_be_bytes()
    );
    // Middle: index 2, neither marker. Last: index 3, last marker.
    assert_eq!(packets[1][..5], [0x14, 0xff, 0x02, 0x2b, 0x22]);
    assert_eq!(packets[2][..5], [0x14, 0xff, 0x02, 0x2b, 0x63]);
    let carried: Vec<u8> = packets[0][FIRST_HEADER_LEN..]
        .iter()
        .chain(&packets[1][NEXT_HEADER_LEN..])
        .chain(&packets[2][NEXT_HEADER_LEN..NEXT_HEADER_LEN + 10])
        .copied()
        .collect();
    assert_eq!(carried, image.as_bytes());
}

#[test]
fn an_image_exactly_filling_the_first_packet_is_one_packet() {
    let packets = image_packets(
        PanelPoint { x: 0, y: 0 },
        118,
        &jpeg(PACKET_LEN - FIRST_HEADER_LEN),
    );
    assert_eq!(packets.len(), 1);
    assert_eq!(packets[0][4], 0xe1);
}

#[test]
fn key_image_jpeg_rejects_what_the_length_field_cannot_declare() {
    assert!(KeyImageJpeg::new(Vec::new()).is_none());
    assert!(KeyImageJpeg::new(vec![0; usize::from(u16::MAX) + 1]).is_none());
    assert!(KeyImageJpeg::new(vec![0; usize::from(u16::MAX)]).is_some());
}

#[test]
fn only_a_wired_keypad_with_display_keys_has_a_key_display() {
    assert_eq!(
        key_display_for(&KEYPAD),
        find_keypad(0x046d, 0xc354).map(|keypad| keypad.key_display)
    );
    assert!(
        key_display_for(&DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xc355,
        })
        .is_none()
    );
    assert!(
        key_display_for(&DeviceRoute::Bolt {
            receiver_uid: "uid".into(),
            slot: 1,
        })
        .is_none()
    );
}

#[test]
fn acknowledgement_parts_match_observed_single_and_multi_packet_writes() {
    assert_eq!(acknowledgement_part(part_byte(1, 1)), 0xc1);
    assert_eq!(acknowledgement_part(part_byte(1, 2)), 0xc1);
    assert_eq!(acknowledgement_part(part_byte(2, 2)), 0xc2);
}

#[test]
fn only_a_vendor_image_report_for_this_write_counts_as_an_ack() {
    let key = GridKey::Middle;
    // A single-packet write's part is 0xe1; its ack part is 0xc1.
    let part = acknowledgement_part(0xe1);
    assert_eq!(image_ack(&hardware_ack(), part, key), Some(Ok(())));
    // The last packet of a three-packet write is 0x63; its ack part is 0xc3.
    assert_eq!(
        image_ack(&hardware_ack(), acknowledgement_part(0x63), key),
        None
    );
    // A grid-key press shares the channel, not the function.
    assert_eq!(
        image_ack(&[0x13, 0xff, 0x02, 0x00, 0xc1, 0x00, 0x01], part, key),
        None
    );
    // A HID++ long reply with the same leading bytes is another report.
    assert_eq!(
        image_ack(&[0x11, 0xff, 0x02, 0x2b, 0xc1, 0x00, 0x01], part, key),
        None
    );
    assert_eq!(image_ack(&[0x13, 0xff, 0x02, 0x2b, 0xc1], part, key), None);
    assert_eq!(image_ack(&[0x13, 0xff], part, key), None);
}

#[test]
fn an_ack_with_any_other_status_is_a_refusal() {
    assert_eq!(
        image_ack(&ack_with_status([0x00, 0x00]), 0xc1, GridKey::Middle),
        Some(Err([0x00, 0x00]))
    );
}

#[tokio::test]
async fn a_tile_the_device_refuses_fails_instead_of_counting_as_written() {
    let (shared, _handle) = answering(Some(ack_with_status([0x01, 0x00]))).await;

    let error = write_key_image_on(&shared, display(), GridKey::TopLeft, &jpeg(900))
        .await
        .unwrap_err();

    assert!(matches!(error, WriteError::Hidpp(message) if message.contains("01 00")));
}

#[tokio::test]
async fn a_written_tile_lands_at_its_key_and_completes_on_the_ack() {
    let (shared, handle) = keypad(true).await;

    write_key_image_on(&shared, display(), GridKey::BottomMiddle, &jpeg(900))
        .await
        .unwrap();

    let images: Vec<_> = handle
        .written_reports()
        .into_iter()
        .filter(|report| report.first() == Some(&IMAGE_HEADER[0]))
        .collect();
    assert_eq!(images.len(), 1);
    // Bottom-middle is row 2, column 1: (23 + 158, 6 + 2·158).
    assert_eq!(images[0][9..13], [0x00, 0xb5, 0x01, 0x42]);
}

#[tokio::test]
async fn a_multi_packet_tile_ignores_intermediate_acks_and_completes_on_the_final_one() {
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(|request| {
        if request.first() != Some(&IMAGE_HEADER[0]) {
            return None;
        }
        match request.get(4).copied()? {
            0xa1 => Some(hardware_ack_for(0xc1, [0x00, 0x00])),
            0x62 => Some(hardware_ack_for(0xc2, ACK_ACCEPTED)),
            _ => None,
        }
    });
    let shared = SharedChannel::new(
        tokio::time::timeout(WAIT, scripted_channel(raw))
            .await
            .expect("scripted keypad channel setup timed out"),
        KEYPAD,
    );
    let len = PACKET_LEN - FIRST_HEADER_LEN + 10;

    tokio::time::timeout(
        WAIT,
        write_key_image_on(&shared, display(), GridKey::Middle, &jpeg(len)),
    )
    .await
    .expect("multi-packet key image write timed out")
    .unwrap();

    let images: Vec<_> = handle
        .written_reports()
        .into_iter()
        .filter(|report| report.first() == Some(&IMAGE_HEADER[0]))
        .collect();
    assert_eq!(images.len(), 2);
    assert_eq!(images[0][4], 0xa1);
    assert_eq!(images[1][4], 0x62);
}

async fn write_three_packets(final_status: [u8; 2]) -> Result<(), WriteError> {
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        if request.first() != Some(&0x14) {
            return None;
        }
        match request.get(4).copied()? {
            0xa1 => Some(hardware_ack_for(0xc1, [0x00, 0x00])),
            0x22 => Some(hardware_ack_for(0xc2, [0x00, 0x00])),
            0x63 => Some(hardware_ack_for(0xc3, final_status)),
            _ => None,
        }
    });
    let shared = SharedChannel::new(scripted_channel(raw).await, KEYPAD);
    let result = tokio::time::timeout(
        WAIT,
        write_key_image_on(&shared, display(), GridKey::Middle, &jpeg(9000)),
    )
    .await
    .expect("three-packet key image write timed out");
    let parts: Vec<_> = handle
        .written_reports()
        .into_iter()
        .filter(|report| report.first() == Some(&0x14))
        .map(|report| report[4])
        .collect();
    assert_eq!(parts, [0xa1, 0x22, 0x63]);
    result
}

#[tokio::test]
async fn a_three_packet_tile_completes_on_the_third_ack() {
    write_three_packets([0x00, 0x01]).await.unwrap();
}

#[tokio::test]
async fn a_three_packet_tile_reports_the_final_refusal() {
    let error = write_three_packets([0xfb, 0x00]).await.unwrap_err();
    let WriteError::Hidpp(message) = error else {
        panic!("expected a keypad refusal, got {error:?}");
    };
    for field in ["status fb 00", "bytes=9000", "packets=3", "ack_part=c3"] {
        assert!(message.contains(field), "missing {field} in {message}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_tile_the_device_never_acknowledges_times_out() {
    let (shared, _handle) = keypad(false).await;

    let error = write_key_image_on(&shared, display(), GridKey::TopLeft, &jpeg(900))
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        WriteError::RequestTimedOut {
            operation: HidppOperation::WriteKeyImage
        }
    ));
}

#[tokio::test]
async fn a_key_off_the_panel_writes_nothing() {
    let (shared, handle) = keypad(true).await;
    let one_key = KeyDisplay {
        grid: KeyGrid { rows: 1, cols: 1 },
        ..display()
    };

    let error = write_key_image_on(&shared, one_key, GridKey::Middle, &jpeg(10))
        .await
        .unwrap_err();

    assert!(matches!(error, WriteError::Hidpp(_)));
    assert!(
        !handle
            .written_reports()
            .iter()
            .any(|report| report.first() == Some(&IMAGE_HEADER[0]))
    );
}
