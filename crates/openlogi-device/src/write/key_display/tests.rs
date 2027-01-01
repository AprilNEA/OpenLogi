use openlogi_core::binding::GridKey;
use openlogi_device_registry::UsbId;
use openlogi_device_registry::keypad::{KeyGrid, find_keypad};

use super::*;
use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};
use crate::replay::ReplayChannelHandle;

const KEYPAD: DeviceRoute = DeviceRoute::Direct {
    vendor_id: 0x046d,
    product_id: 0xc354,
};

/// How long a test waits for a report, a reply or a task it expects before
/// it fails, instead of hanging the run.
const DEADLINE: Duration = Duration::from_secs(5);

/// `future`'s output, or a failure naming `what` once [`DEADLINE`] passes.
async fn within<F: std::future::Future>(future: F, what: &str) -> F::Output {
    tokio::time::timeout(DEADLINE, future)
        .await
        .unwrap_or_else(|_| panic!("expected {what} within {DEADLINE:?}"))
}

fn display() -> KeyDisplay {
    key_display_for(&KEYPAD).expect("the MX Creative Keypad's keys are displays")
}

fn jpeg(len: usize) -> KeyImageJpeg {
    // Distinct bytes, so a misplaced chunk cannot pass for a correct one.
    let bytes = (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect();
    KeyImageJpeg::new(bytes).unwrap()
}

/// The ack the hardware sent for a single-packet tile.
fn hardware_ack() -> Vec<u8> {
    let mut ack = vec![0u8; 32];
    ack[..7].copy_from_slice(&[0x13, 0xff, 0x02, 0x2b, 0xc1, 0x00, 0x01]);
    ack
}

fn ack_with_status(status: [u8; 2]) -> Vec<u8> {
    let mut ack = hardware_ack();
    ack[5..7].copy_from_slice(&status);
    ack
}

async fn keypad(acks: bool) -> (SharedChannel, ReplayChannelHandle) {
    answering(acks.then(hardware_ack)).await
}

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

/// Byte-for-byte the first header `mx_keypad_lcd_probe` wrote for key 1 with a
/// 1024-byte JPEG — the write the panel drew correctly.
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
            0x14, 0xff, 0x02, 0x2b, 0xe1, 0x01, 0x00, 0x01, 0x00, 0x00, 0x17, 0x00, 0x06, 0x00,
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
        find_keypad(UsbId::logitech(0xc354)).map(|keypad| keypad.key_display)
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
fn only_a_vendor_image_report_for_this_write_counts_as_an_ack() {
    // A single-packet write's part is 0xe1; the ack echoes it as 0xc1.
    let part = 0xe1 & !PART_MARKER;
    assert_eq!(image_ack(&hardware_ack(), part), Some(Ok(())));
    // The last packet of a three-packet write is 0x63, echoed as 0x43.
    assert_eq!(image_ack(&hardware_ack(), 0x63 & !PART_MARKER), None);
    // A grid-key press shares the channel, not the function.
    assert_eq!(
        image_ack(&[0x13, 0xff, 0x02, 0x00, 0xc1, 0x00, 0x01], part),
        None
    );
    // A HID++ long reply with the same leading bytes is another report.
    assert_eq!(
        image_ack(&[0x11, 0xff, 0x02, 0x2b, 0xc1, 0x00, 0x01], part),
        None
    );
    assert_eq!(image_ack(&[0x13, 0xff, 0x02, 0x2b, 0xc1], part), None);
    assert_eq!(image_ack(&[0x13, 0xff], part), None);
}

#[test]
fn an_ack_with_any_other_status_is_a_refusal() {
    assert_eq!(
        image_ack(&ack_with_status([0x00, 0x00]), 0xc1),
        Some(Err([0x00, 0x00]))
    );
}

#[tokio::test]
async fn a_tile_the_device_refuses_fails_instead_of_counting_as_written() {
    let (shared, _handle) = answering(Some(ack_with_status([0x01, 0x00]))).await;

    let error = write_key_image_on(
        &shared,
        display(),
        GridKey::TopLeft,
        &jpeg(900),
        &KeyImageWrites::default(),
    )
    .await
    .unwrap_err();

    assert!(matches!(error, WriteError::Hidpp(message) if message.contains("01 00")));
}

/// A keypad whose image queue is full for the first `refusals` images.
async fn keypad_with_a_full_queue(refusals: usize) -> (SharedChannel, ReplayChannelHandle) {
    let seen = AtomicUsize::new(0);
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        (request.first() == Some(&IMAGE_HEADER[0])).then(|| {
            if seen.fetch_add(1, Ordering::SeqCst) < refusals {
                ack_with_status([0xfb, 0x00])
            } else {
                hardware_ack()
            }
        })
    });
    (
        SharedChannel::new(scripted_channel(raw).await, KEYPAD),
        handle,
    )
}

fn images_written(handle: &ReplayChannelHandle) -> Vec<Vec<u8>> {
    handle
        .written_reports()
        .into_iter()
        .filter(|report| report.first() == Some(&IMAGE_HEADER[0]))
        .collect()
}

/// The keypad acknowledges an image when it queues it and refuses one while
/// its queue is full. A slot frees within tens of milliseconds, so the same
/// image is sent again instead of failing.
#[tokio::test]
async fn an_image_refused_by_a_full_queue_is_sent_again() {
    let (shared, handle) = keypad_with_a_full_queue(3).await;

    within(
        write_key_image_on(
            &shared,
            display(),
            GridKey::TopRight,
            &jpeg(900),
            &KeyImageWrites::default(),
        ),
        "the image was taken after the queue drained",
    )
    .await
    .unwrap();

    let images = images_written(&handle);
    assert_eq!(images.len(), 4);
    assert!(images.iter().all(|image| *image == images[0]));
}

/// A queue that never drains is a failure like any other refusal, within the
/// deadline callers plan with.
#[tokio::test]
async fn an_image_a_keypad_keeps_refusing_fails_in_time() {
    let (shared, _handle) = keypad_with_a_full_queue(usize::MAX).await;
    let started = tokio::time::Instant::now();

    let error = within(
        write_key_image_on(
            &shared,
            display(),
            GridKey::TopRight,
            &jpeg(900),
            &KeyImageWrites::default(),
        ),
        "the refused image failed",
    )
    .await
    .unwrap_err();

    assert!(matches!(error, WriteError::Hidpp(message) if message.contains("fb 00")));
    assert!(started.elapsed() < KEY_IMAGE_DEADLINE);
}

#[tokio::test]
async fn a_written_tile_lands_at_its_key_and_completes_on_the_ack() {
    let (shared, handle) = keypad(true).await;

    write_key_image_on(
        &shared,
        display(),
        GridKey::BottomMiddle,
        &jpeg(900),
        &KeyImageWrites::default(),
    )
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

#[tokio::test(start_paused = true)]
async fn a_tile_the_device_never_acknowledges_times_out() {
    let (shared, _handle) = keypad(false).await;

    let error = write_key_image_on(
        &shared,
        display(),
        GridKey::TopLeft,
        &jpeg(900),
        &KeyImageWrites::default(),
    )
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

    let error = write_key_image_on(
        &shared,
        one_key,
        GridKey::Middle,
        &jpeg(10),
        &KeyImageWrites::default(),
    )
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

/// An image waits for the HID++ request in flight: the keypad drops a request
/// that is in flight when an image arrives, and can restart a few seconds
/// later (#2281).
#[tokio::test]
async fn an_image_waits_for_the_request_in_flight() {
    use std::sync::Arc;

    use hidpp::channel::HidppMessage;
    use openlogi_fixture::RequestMatch;

    use crate::channel::scripted::ping_reply;

    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(|request| {
        if request.first() == Some(&IMAGE_HEADER[0]) {
            Some(hardware_ack())
        } else {
            ping_reply(request)
        }
    });
    let channel = scripted_channel(raw).await;
    let shared = SharedChannel::new(Arc::clone(&channel), KEYPAD);
    let ping = [0xff, 0x00, 0x11, 0x00, 0x00, 0x5a];
    let held = handle.hold_next_response(
        RequestMatch::Hidpp20,
        &[0x10, ping[0], ping[1], ping[2], ping[3], ping[4], ping[5]],
    );
    let request = tokio::spawn({
        let channel = Arc::clone(&channel);
        async move {
            channel
                .send(
                    HidppMessage::Short(ping),
                    |reply| matches!(reply, HidppMessage::Short(bytes) if bytes[1] == 0x00),
                )
                .await
        }
    });
    within(held.request_written(), "the ping reached the keypad").await;
    let image = tokio::spawn(async move {
        write_key_image_on(
            &shared,
            display(),
            GridKey::TopLeft,
            &jpeg(900),
            &KeyImageWrites::default(),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let is_image = |report: &Vec<u8>| report.first() == Some(&IMAGE_HEADER[0]);
    assert!(
        !handle.written_reports().iter().any(is_image),
        "the image went out while a request awaited its reply"
    );

    held.release();
    within(request, "the ping got its reply")
        .await
        .unwrap()
        .unwrap();
    within(image, "the image was written after the ping")
        .await
        .unwrap()
        .unwrap();
    let written = handle.written_reports();
    let ping_at = written.iter().position(|report| report[2] == 0x00).unwrap();
    let image_at = written.iter().position(is_image).unwrap();
    assert!(ping_at < image_at);
}

/// A caller that gives up after the packets went out does not end the
/// pause: requests still wait until the image is acknowledged or its
/// acknowledgement times out.
#[tokio::test(start_paused = true)]
async fn a_cancelled_image_holds_requests_until_its_ack_times_out() {
    use std::sync::Arc;

    use hidpp::channel::HidppMessage;

    use crate::channel::scripted::ping_reply;

    // Never acknowledges an image; answers the protocol ping.
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(|request| {
        (request.first() != Some(&IMAGE_HEADER[0]))
            .then(|| ping_reply(request))
            .flatten()
    });
    let channel = scripted_channel(raw).await;
    let shared = SharedChannel::new(Arc::clone(&channel), KEYPAD);
    let is_image = |report: &Vec<u8>| report.first() == Some(&IMAGE_HEADER[0]);
    let is_ping = |report: &Vec<u8>| report[2] == 0x00;

    let cancelled = tokio::time::timeout(
        Duration::from_millis(100),
        write_key_image_on(
            &shared,
            display(),
            GridKey::TopLeft,
            &jpeg(900),
            &KeyImageWrites::default(),
        ),
    )
    .await;
    assert!(cancelled.is_err(), "the image is still awaiting its ack");
    assert!(handle.written_reports().iter().any(is_image));

    let request = tokio::spawn({
        let channel = Arc::clone(&channel);
        async move {
            channel
                .send(
                    HidppMessage::Short([0xff, 0x00, 0x11, 0x00, 0x00, 0x5a]),
                    |reply| matches!(reply, HidppMessage::Short(bytes) if bytes[1] == 0x00),
                )
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !handle.written_reports().iter().any(is_ping),
        "a request went out before the image's ack timed out"
    );

    tokio::time::sleep(ACK_TIMEOUT).await;
    // Bounded by the request's own response timeout, which runs on real
    // time: a Tokio deadline here would fire at once, since the paused clock
    // skips ahead while the reply comes from the scripted channel's thread.
    request.await.unwrap().unwrap();
    assert!(handle.written_reports().iter().any(is_ping));
}

/// An owner shutting down waits for an image whose caller already gave up:
/// it holds the request pause until the keypad acknowledges it or its
/// deadline passes, and dropping the runtime before then would cancel it
/// and release the pause early. With nothing running, there is nothing to
/// wait for.
#[tokio::test(start_paused = true)]
async fn key_display_shutdown_keeps_pause_until_ack() {
    use std::sync::Arc;

    use crate::channel::scripted::ping_reply;

    let writes = KeyImageWrites::default();
    tokio::time::timeout(Duration::from_millis(1), writes.settled())
        .await
        .expect("nothing running settles at once");

    // Never acknowledges an image; answers the protocol ping.
    let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder(|request| {
        (request.first() != Some(&IMAGE_HEADER[0]))
            .then(|| ping_reply(request))
            .flatten()
    });
    let channel = scripted_channel(raw).await;
    let shared = SharedChannel::new(Arc::clone(&channel), KEYPAD);
    let cancelled = tokio::time::timeout(
        Duration::from_millis(100),
        write_key_image_on(&shared, display(), GridKey::TopLeft, &jpeg(900), &writes),
    )
    .await;
    assert!(cancelled.is_err(), "the image is still awaiting its ack");

    let mut settled = std::pin::pin!(writes.settled());
    assert!(
        tokio::time::timeout(ACK_TIMEOUT / 2, &mut settled)
            .await
            .is_err(),
        "shutdown waits while the image holds the pause"
    );
    tokio::time::timeout(ACK_TIMEOUT, settled)
        .await
        .expect("the image ends at its acknowledgement deadline");
}

/// The operating system may still be sending an image whose deadline passed.
/// Its caller hears that it failed, but requests wait and the image counts as
/// running until the native write has ended.
#[tokio::test(start_paused = true)]
async fn stalled_native_image_keeps_request_pause() {
    use std::sync::Arc;

    use hidpp::channel::HidppMessage;
    use openlogi_fixture::RequestMatch;

    use crate::channel::scripted::ping_reply;

    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(ping_reply);
    let channel = scripted_channel(raw).await;
    let shared = SharedChannel::new(Arc::clone(&channel), KEYPAD);
    let is_ping = |report: &Vec<u8>| report[2] == 0x00;
    let writes = KeyImageWrites::default();
    let origin = display().key_origin(GridKey::TopLeft.position()).unwrap();
    let packet = &image_packets(origin, display().key_size, &jpeg(900))[0];
    let native_write = handle.hold_next_write_completion(RequestMatch::Exact, packet);

    let error = write_key_image_on(&shared, display(), GridKey::TopLeft, &jpeg(900), &writes)
        .await
        .unwrap_err();
    assert!(matches!(error, WriteError::RequestTimedOut { .. }));

    let request = tokio::spawn({
        let channel = Arc::clone(&channel);
        async move {
            channel
                .send(
                    HidppMessage::Short([0xff, 0x00, 0x11, 0x00, 0x00, 0x5a]),
                    |reply| matches!(reply, HidppMessage::Short(bytes) if bytes[1] == 0x00),
                )
                .await
        }
    });
    let mut settled = std::pin::pin!(writes.settled());
    assert!(
        tokio::time::timeout(KEY_IMAGE_DEADLINE, &mut settled)
            .await
            .is_err(),
        "the image ended while its native write was still running"
    );
    assert!(
        !handle.written_reports().iter().any(is_ping),
        "a request went out while the image was still being written"
    );

    native_write.release();
    tokio::time::timeout(ACK_TIMEOUT * 2, settled)
        .await
        .expect("the image ends once its native write has");
    request.await.unwrap().unwrap();
    assert!(handle.written_reports().iter().any(is_ping));
}
