//! Same-header requests: waiting, quarantine after a timeout, adoption, and ordering.

use super::*;
use crate::protocol::{ProtocolVersion, determine_version};

/// A request with the same header as one still in flight waits for it. Two
/// such requests get replies nothing on the wire tells apart, and a wireless
/// receiver can answer them out of order: on a Bolt-connected MX Master 4,
/// three startup sessions resolving features through root `getFeature` at once
/// had the thumbwheel's index handed to the wheel session and vice versa,
/// which pinned the wrong features for the rest of the session.
#[test]
fn a_request_waits_while_the_same_header_is_in_flight() {
    // Addressed to a device on a receiver, where requests with different
    // headers do not take turns.
    fn on_receiver(msg: HidppMessage) -> HidppMessage {
        let HidppMessage::Short(mut payload) = msg else {
            panic!("the test sends short messages only");
        };
        payload[0] = 0x01;
        HidppMessage::Short(payload)
    }

    futures::executor::block_on(async {
        let (raw, handle) = MockRawHidChannel::new();
        // Writes park, so the first request stays in flight for as long as the
        // test wants.
        handle.park_writes();
        let channel = channel_with_reader(raw).await;

        let first_reply = on_receiver(short_msg(0x11));
        let mut first = Box::pin(
            channel.send(on_receiver(short_msg(0x10)), move |candidate| {
                *candidate == first_reply
            }),
        );
        assert!(futures::poll!(first.as_mut()).is_pending());
        assert_eq!(handle.written_reports().len(), 1);
        assert_eq!(pending_len(&channel), 1);

        // Same device/feature/function bytes as `first`, different payload:
        // must not reach the wire, and must not be registered, while `first`
        // is pending.
        let mut same_header =
            std::pin::pin!(channel.send(on_receiver(same_header_msg(0x10, 0xa2)), |_| true));
        for _ in 0..5 {
            assert!(futures::poll!(same_header.as_mut()).is_pending());
            futures_timer::Delay::new(Duration::from_millis(5)).await;
        }
        assert_eq!(
            handle.written_reports().len(),
            1,
            "the second request went out early"
        );
        assert_eq!(pending_len(&channel), 1);

        // A different header is unaffected.
        let other_reply = on_receiver(short_msg(0x21));
        let mut other = std::pin::pin!(
            channel.send(on_receiver(short_msg(0x20)), move |candidate| {
                *candidate == other_reply
            }),
        );
        assert!(futures::poll!(other.as_mut()).is_pending());
        assert_eq!(handle.written_reports().len(), 2);
        assert_eq!(pending_len(&channel), 2);

        // Cancelling `first` unanswered does not free its header yet: its
        // reply is still expected, and would answer the parked request.
        drop(first);
        assert_eq!(pending_len(&channel), 1);
        assert_eq!(stale_len(&channel), 1);
        assert!(futures::poll!(same_header.as_mut()).is_pending());
        assert_eq!(
            handle.written_reports().len(),
            2,
            "the parked request went out while a reply with its header was outstanding"
        );

        // The late reply is discarded, and only then does the parked request
        // register and write.
        handle.send_incoming(first_reply).await;
        for _ in 0..20 {
            if handle.written_reports().len() == 3 {
                break;
            }
            assert!(futures::poll!(same_header.as_mut()).is_pending());
            futures_timer::Delay::new(Duration::from_millis(5)).await;
        }
        assert_eq!(handle.written_reports().len(), 3);
        assert_eq!(stale_len(&channel), 0);
        assert_eq!(pending_len(&channel), 2);
    });
}

/// A request that timed out unanswered keeps its header reserved until its
/// reply lands: the reply is discarded, and the next request with that header
/// — which nothing on the wire could tell it from — gets its own.
#[test]
fn a_reply_landing_after_a_timeout_cannot_answer_the_next_same_header_request() {
    futures::executor::block_on(async {
        let (raw, handle) = MockRawHidChannel::new();
        let channel = channel_with_reader(raw).await;
        let events = Arc::new(Mutex::new(Vec::new()));
        let listener_events = Arc::clone(&events);
        channel.add_msg_listener(move |msg, matched| {
            listener_events.lock().unwrap().push((msg, matched));
        });

        // Both requests share a header and accept any reply, as two root
        // `getFeature` calls for different features do.
        let err = channel
            .send_with_timeout(short_msg(0x10), |_| true, Duration::from_millis(25))
            .await
            .unwrap_err();
        assert!(matches!(err, ChannelError::Timeout));
        assert_pending_empty(&channel);
        assert_eq!(stale_len(&channel), 1);

        let mut second = Box::pin(channel.send(same_header_msg(0x10, 0xa2), |_| true));
        for _ in 0..5 {
            assert!(futures::poll!(second.as_mut()).is_pending());
            futures_timer::Delay::new(Duration::from_millis(5)).await;
        }
        assert_eq!(
            handle.written_reports().len(),
            1,
            "the second request went out with a reply to the first still expected"
        );

        // The first request's reply arrives late: discarded, not matched.
        let late_reply = short_msg(0x11);
        handle.send_incoming(late_reply).await;
        wait_for_event_count(&events, 1).await;
        assert_eq!(events.lock().unwrap()[0], (late_reply, false));

        // Now the second request goes out and is answered by its own reply.
        let second_reply = short_msg(0x12);
        handle.queue_response(second_reply);
        assert_eq!(second.await.unwrap(), second_reply);
        assert_eq!(handle.written_reports().len(), 2);
        assert_pending_empty(&channel);
        assert_eq!(stale_len(&channel), 0);
    });
}

/// A reply that never comes must not block its header for good: the
/// reservation lapses after [`STALE_REPLY_GRACE`].
#[test]
fn an_unanswered_header_frees_after_the_grace() {
    futures::executor::block_on(async {
        let (raw, handle) = MockRawHidChannel::new();
        let channel = channel_with_reader(raw).await;

        let abandoned = Instant::now();
        let err = channel
            .send_with_timeout(short_msg(0x10), |_| true, Duration::from_millis(25))
            .await
            .unwrap_err();
        assert!(matches!(err, ChannelError::Timeout));
        assert_eq!(stale_len(&channel), 1);

        let second_reply = short_msg(0x12);
        handle.queue_response(second_reply);
        let actual = channel
            .send_with_timeout(
                same_header_msg(0x10, 0xa2),
                |_| true,
                STALE_REPLY_GRACE + Duration::from_secs(2),
            )
            .await
            .unwrap();

        assert_eq!(actual, second_reply);
        let waited = abandoned.elapsed();
        assert!(
            waited >= STALE_REPLY_GRACE,
            "the second request went out {waited:?} after the first was abandoned"
        );
        assert_eq!(handle.written_reports().len(), 2);
        assert_pending_empty(&channel);
        assert_eq!(stale_len(&channel), 0);
    });
}

/// A request whose write fails is abandoned like one that timed out: the
/// transport's error does not prove the report never reached the device, so
/// its header stays reserved until a reply it may have provoked is discarded.
#[test]
fn a_failed_write_keeps_its_header_reserved_for_a_reply_it_may_have_provoked() {
    futures::executor::block_on(async {
        let (raw, handle) = MockRawHidChannel::new();
        handle.fail_writes();
        let channel = channel_with_reader(raw).await;
        let events = Arc::new(Mutex::new(Vec::new()));
        let listener_events = Arc::clone(&events);
        channel.add_msg_listener(move |msg, matched| {
            listener_events.lock().unwrap().push((msg, matched));
        });

        let err = channel.send(short_msg(0x10), |_| true).await.unwrap_err();
        assert!(matches!(err, ChannelError::Implementation(_)));
        assert_pending_empty(&channel);
        assert_eq!(stale_len(&channel), 1);

        let provoked = short_msg(0x11);
        handle.send_incoming(provoked).await;
        wait_for_event_count(&events, 1).await;
        assert_eq!(events.lock().unwrap()[0], (provoked, false));
        assert_eq!(stale_len(&channel), 0);
    });
}

/// Re-asking an abandoned request byte for byte gets no shortcut: the reply
/// still owed to the first ask is discarded when it lands, and only then does
/// the re-ask go out and get its own. The bytes say what was asked, not what
/// the answer is — see
/// [`a_re_asked_read_cannot_adopt_a_reply_from_before_an_intervening_write`].
#[test]
fn an_identical_re_ask_waits_for_the_quarantined_reply() {
    futures::executor::block_on(async {
        let (raw, handle) = MockRawHidChannel::new();
        let channel = channel_with_reader(raw).await;
        let events = Arc::new(Mutex::new(Vec::new()));
        let listener_events = Arc::clone(&events);
        channel.add_msg_listener(move |msg, matched| {
            listener_events.lock().unwrap().push((msg, matched));
        });

        let err = channel
            .send_with_timeout(short_msg(0x10), |_| true, Duration::from_millis(25))
            .await
            .unwrap_err();
        assert!(matches!(err, ChannelError::Timeout));
        assert_eq!(stale_len(&channel), 1);

        // The identical re-ask is parked like any other same-header request.
        let mut retry = Box::pin(channel.send(short_msg(0x10), |_| true));
        for _ in 0..5 {
            assert!(futures::poll!(retry.as_mut()).is_pending());
            futures_timer::Delay::new(Duration::from_millis(5)).await;
        }
        assert_eq!(
            handle.written_reports().len(),
            1,
            "the re-ask went out with the first ask's reply still owed"
        );
        assert_eq!(pending_len(&channel), 0);

        // The first ask's reply lands late: discarded, not handed to the
        // re-ask.
        let first_reply = short_msg(0x11);
        handle.send_incoming(first_reply).await;
        wait_for_event_count(&events, 1).await;
        assert_eq!(events.lock().unwrap()[0], (first_reply, false));

        // Only now does the re-ask go out, answered by its own reply.
        let retry_reply = short_msg(0x12);
        handle.queue_response(retry_reply);
        assert_eq!(retry.await.unwrap(), retry_reply);
        assert_eq!(handle.written_reports().len(), 2);
        assert_pending_empty(&channel);
        assert_eq!(stale_len(&channel), 0);
    });
}

/// A query of immutable state may say so and skip the wait: re-asking an
/// abandoned request byte for byte under [`AbandonedReply::AdoptIdentical`]
/// — what a feature-table read does when the link drops a report — goes out
/// at once and is answered by whichever reply comes first. The other is then
/// discarded rather than handed to a later, different request with the same
/// header.
#[test]
fn an_identical_re_ask_may_adopt_the_outstanding_reply_when_it_says_so() {
    futures::executor::block_on(async {
        let (raw, handle) = MockRawHidChannel::new();
        let channel = channel_with_reader(raw).await;
        let events = Arc::new(Mutex::new(Vec::new()));
        let listener_events = Arc::clone(&events);
        channel.add_msg_listener(move |msg, matched| {
            listener_events.lock().unwrap().push((msg, matched));
        });

        let err = channel
            .send_with_timeout(short_msg(0x10), |_| true, Duration::from_millis(25))
            .await
            .unwrap_err();
        assert!(matches!(err, ChannelError::Timeout));
        assert_eq!(stale_len(&channel), 1);

        // The identical re-ask goes straight out, adopting the owed reply.
        let mut retry = Box::pin(channel.send_with(
            short_msg(0x10),
            |_| true,
            SEND_RESPONSE_TIMEOUT,
            AbandonedReply::AdoptIdentical,
        ));
        assert!(futures::poll!(retry.as_mut()).is_pending());
        assert_eq!(handle.written_reports().len(), 2, "the re-ask waited");
        assert_eq!(pending_len(&channel), 1);
        assert_eq!(stale_len(&channel), 0);

        // The first send's reply lands late and answers the re-ask; the
        // re-ask's own reply is now the one owed.
        let first_reply = short_msg(0x11);
        handle.send_incoming(first_reply).await;
        assert_eq!(retry.await.unwrap(), first_reply);
        assert_pending_empty(&channel);
        assert_eq!(stale_len(&channel), 1);

        // A different question under the same header waits for it...
        let mut other = Box::pin(channel.send(same_header_msg(0x10, 0xa2), |_| true));
        for _ in 0..5 {
            assert!(futures::poll!(other.as_mut()).is_pending());
            futures_timer::Delay::new(Duration::from_millis(5)).await;
        }
        assert_eq!(
            handle.written_reports().len(),
            2,
            "the other request went out early"
        );

        // ...and goes out once it has been discarded.
        let retry_reply = short_msg(0x12);
        handle.send_incoming(retry_reply).await;
        wait_for_event_count(&events, 2).await;
        assert_eq!(events.lock().unwrap()[1], (retry_reply, false));
        // The reader discards the reply before it notifies listeners, so the
        // header is already free here, well inside `STALE_REPLY_GRACE`.
        assert_eq!(
            stale_len(&channel),
            0,
            "the discarded reply kept the header"
        );
        let other_reply = short_msg(0x13);
        handle.queue_response(other_reply);
        // Not polled for `Pending` first: one poll writes the request, and the
        // reader can deliver the queued reply before that poll returns.
        assert_eq!(other.await.unwrap(), other_reply);
        assert_eq!(handle.written_reports().len(), 3);
        assert_pending_empty(&channel);
        assert_eq!(stale_len(&channel), 0);
    });
}

/// A probe whose ping got lost, as on a link that has only just come up, does
/// not hold the next probe back.
#[test]
fn a_protocol_probe_goes_out_right_after_an_unanswered_one() {
    futures::executor::block_on(async {
        let (raw, handle) = MockRawHidChannel::new();
        let channel = channel_with_reader(raw).await;

        {
            let mut lost = std::pin::pin!(determine_version(&channel, 0x01));
            assert!(futures::poll!(lost.as_mut()).is_pending());
        }
        assert_eq!(handle.written_reports().len(), 1);
        assert_eq!(stale_len(&channel), 1);

        let mut again = std::pin::pin!(determine_version(&channel, 0x01));
        assert!(futures::poll!(again.as_mut()).is_pending());
        assert_eq!(handle.written_reports().len(), 2, "the second ping waited");
        handle
            .send_incoming(HidppMessage::Short([0x01, 0x00, 0x11, 4, 5, 0]))
            .await;
        assert_eq!(
            again.await.unwrap(),
            Some(ProtocolVersion::V20 {
                protocol_num: 4,
                target_sw: 5,
            })
        );
    });
}

/// Adoption is the re-ask's choice, not the abandoned request's: an
/// identical re-ask that does not opt in is quarantined like any other.
/// (The byte-identical case with the default policy is
/// [`an_identical_re_ask_waits_for_the_quarantined_reply`]; this pins that
/// the abandoned request's own policy plays no part.)
#[test]
fn adoption_is_decided_by_the_re_ask_not_the_abandoned_request() {
    futures::executor::block_on(async {
        let (raw, handle) = MockRawHidChannel::new();
        let channel = channel_with_reader(raw).await;

        let err = channel
            .send_with(
                short_msg(0x10),
                |_| true,
                Duration::from_millis(25),
                AbandonedReply::AdoptIdentical,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ChannelError::Timeout));
        assert_eq!(stale_len(&channel), 1);

        let mut retry = std::pin::pin!(channel.send(short_msg(0x10), |_| true));
        for _ in 0..5 {
            assert!(futures::poll!(retry.as_mut()).is_pending());
            futures_timer::Delay::new(Duration::from_millis(5)).await;
        }
        assert_eq!(
            handle.written_reports().len(),
            1,
            "a quarantining re-ask went out on the strength of the abandoned request's policy"
        );
    });
}

/// `AdjustableDpi` functions and payloads for
/// [`a_re_asked_read_cannot_adopt_a_reply_from_before_an_intervening_write`].
const GET_SENSOR_DPI: u8 = 2;

const SET_SENSOR_DPI: u8 = 3;

/// 800 dpi.
const BEFORE_WRITE: [u8; 3] = [0x00, 0x03, 0x20];

/// 1600 dpi.
const AFTER_WRITE: [u8; 3] = [0x00, 0x06, 0x40];

/// Why byte equality is not reply equivalence: a DPI read abandoned before
/// its reply, a DPI write acknowledged, then the read re-asked — all inside
/// one grace window. The re-ask must read the written value, not take the
/// first read's late reply carrying the value from before the write.
#[test]
fn a_re_asked_read_cannot_adopt_a_reply_from_before_an_intervening_write() {
    futures::executor::block_on(async {
        let (raw, handle) = MockRawHidChannel::new();
        let channel = channel_with_reader(raw).await;
        let events = Arc::new(Mutex::new(Vec::new()));
        let listener_events = Arc::clone(&events);
        channel.add_msg_listener(move |msg, matched| {
            listener_events.lock().unwrap().push((msg, matched));
        });

        let sw_id = channel.get_sw_id();
        let dpi = move |function: u8, payload: [u8; 3]| {
            v20::Message::Short(
                v20::MessageHeader {
                    device_index: 0x01,
                    feature_index: 0x0a,
                    function_id: nibble::U4::from_lo(function),
                    software_id: sw_id,
                },
                payload,
            )
        };

        // The read goes out, and its caller gives up before the reply lands.
        let mut read = Box::pin(channel.send_v20(dpi(GET_SENSOR_DPI, [0; 3])));
        assert!(futures::poll!(read.as_mut()).is_pending());
        assert_eq!(handle.written_reports().len(), 1);
        drop(read);
        assert_eq!(stale_len(&channel), 1);

        // A write under its own header is unaffected, and acknowledged.
        handle.queue_response(dpi(SET_SENSOR_DPI, AFTER_WRITE).into());
        channel
            .send_v20(dpi(SET_SENSOR_DPI, AFTER_WRITE))
            .await
            .unwrap();
        assert_eq!(handle.written_reports().len(), 2);
        wait_for_event_count(&events, 1).await;

        // The read re-asked byte for byte waits: the first read's reply is
        // still owed, and it is not this read's answer.
        let mut reread = Box::pin(channel.send_v20(dpi(GET_SENSOR_DPI, [0; 3])));
        for _ in 0..5 {
            assert!(futures::poll!(reread.as_mut()).is_pending());
            futures_timer::Delay::new(Duration::from_millis(5)).await;
        }
        assert_eq!(
            handle.written_reports().len(),
            2,
            "the re-asked read went out with the first read's reply still owed"
        );

        // The first read's reply — the value from before the write — lands:
        // discarded.
        let stale_reply: HidppMessage = dpi(GET_SENSOR_DPI, BEFORE_WRITE).into();
        handle.send_incoming(stale_reply).await;
        wait_for_event_count(&events, 2).await;
        assert_eq!(events.lock().unwrap()[1], (stale_reply, false));

        // The re-ask goes out and reads what was written.
        handle.queue_response(dpi(GET_SENSOR_DPI, AFTER_WRITE).into());
        let answer = reread.await.unwrap();
        assert_eq!(answer.extend_payload()[..3], AFTER_WRITE);
        assert_eq!(handle.written_reports().len(), 3);
        assert_pending_empty(&channel);
        assert_eq!(stale_len(&channel), 0);
    });
}

/// Two same-header requests issued together are answered in order, each by
/// its own reply — the serialisation costs nothing but the wait.
#[test]
fn same_header_requests_are_answered_in_order() {
    futures::executor::block_on(async {
        let (raw, handle) = MockRawHidChannel::new();
        let channel = Arc::new(channel_with_reader(raw).await);
        let first_reply = short_msg(0x31);
        let second_reply = short_msg(0x32);
        handle.queue_response(first_reply);
        handle.queue_response(second_reply);

        let (first, second) = futures::join!(
            channel.send(short_msg(0x30), |_| true),
            channel.send(short_msg(0x30), |_| true),
        );

        assert_eq!(first.unwrap(), first_reply);
        assert_eq!(second.unwrap(), second_reply);
        assert_eq!(handle.written_reports().len(), 2);
        assert_pending_empty(&channel);
    });
}

/// A version ping lost while a Bluetooth link is still coming back is asked
/// again within the request timeout, so the device is found soon after it is
/// reachable rather than after the whole timeout.
#[test]
fn a_lost_version_ping_is_asked_again_within_the_request_timeout() {
    futures::executor::block_on(async {
        let (raw, handle) = MockRawHidChannel::new();
        let channel = channel_with_reader(raw).await;
        let started = std::time::Instant::now();

        let mut version = std::pin::pin!(crate::protocol::determine_version(&channel, 0xff));
        while handle.written_reports().len() < 2 {
            assert!(futures::poll!(version.as_mut()).is_pending());
            assert!(started.elapsed() < Duration::from_secs(3), "no second ping");
            futures_timer::Delay::new(Duration::from_millis(5)).await;
        }
        let pings = handle.written_reports();
        assert_eq!(pings[0], pings[1], "the re-ask must be byte-identical");

        let header = v20::Message::from(HidppMessage::read_raw(&pings[1]).unwrap()).header();
        let reply = v20::Message::Short(header, [4, 5, 0]);
        handle.send_incoming(reply.into()).await;
        assert!(matches!(
            version.await,
            Ok(Some(crate::protocol::ProtocolVersion::V20 {
                protocol_num: 4,
                target_sw: 5,
            }))
        ));
        assert!(started.elapsed() < SEND_RESPONSE_TIMEOUT);
    });
}

/// One lost reply in a control-table walk is asked again soon. Waiting out the
/// request timeout for it ended the whole keyboard session, which then had to
/// start over.
#[test]
fn a_lost_control_table_row_is_asked_again_within_the_request_timeout() {
    use crate::feature::{CreatableFeature as _, reprog_controls::ReprogControlsFeature};

    futures::executor::block_on(async {
        let (raw, handle) = MockRawHidChannel::new();
        let channel = Arc::new(channel_with_reader(raw).await);
        let controls = ReprogControlsFeature::new(Arc::clone(&channel), 0xff, 0x08);
        let started = Instant::now();

        let mut row = std::pin::pin!(controls.get_cid_info(3));
        while handle.written_reports().len() < 2 {
            assert!(futures::poll!(row.as_mut()).is_pending());
            assert!(started.elapsed() < Duration::from_secs(3), "no second read");
            futures_timer::Delay::new(Duration::from_millis(5)).await;
        }
        let reads = handle.written_reports();
        assert_eq!(reads[0], reads[1], "the re-ask must be byte-identical");

        let header = v20::Message::from(HidppMessage::read_raw(&reads[1]).unwrap()).header();
        let mut payload = [0; 16];
        payload[..2].copy_from_slice(&0x00c7u16.to_be_bytes());
        handle
            .send_incoming(v20::Message::Long(header, payload).into())
            .await;
        assert_eq!(row.await.unwrap().cid.0, 0x00c7);
        assert!(started.elapsed() < SEND_RESPONSE_TIMEOUT);
    });
}

/// The reply to the control-table read `written`, for control `cid`.
fn control_row(written: &[u8], cid: u16) -> HidppMessage {
    let header = v20::Message::from(HidppMessage::read_raw(written).unwrap()).header();
    let mut payload = [0; 16];
    payload[..2].copy_from_slice(&cid.to_be_bytes());
    v20::Message::Long(header, payload).into()
}

/// The sessions of one keyboard walk the same control table at the same time.
/// A directly connected device is asked for each row once; a slot of a receiver
/// can be paired to another device, so it is asked every time.
#[test]
fn sessions_share_the_table_rows_of_a_direct_device() {
    use crate::feature::{CreatableFeature as _, reprog_controls::ReprogControlsFeature};

    futures::executor::block_on(async {
        for (device, reads) in [(0xff, 1), (0x01, 3)] {
            let (raw, handle) = MockRawHidChannel::new();
            let channel = Arc::new(channel_with_reader(raw).await);
            let mouse = ReprogControlsFeature::new(Arc::clone(&channel), device, 0x08);
            let keys = ReprogControlsFeature::new(Arc::clone(&channel), device, 0x08);

            let answer_every_read = async {
                let mut answered = 0;
                loop {
                    let unanswered = handle.written_reports().get(answered).cloned();
                    if let Some(read) = unanswered {
                        handle.send_incoming(control_row(&read, 0x00c7)).await;
                        answered += 1;
                    }
                    futures_timer::Delay::new(Duration::from_millis(1)).await;
                }
            };
            let walk = async {
                let (first, second) = futures::join!(mouse.get_cid_info(3), keys.get_cid_info(3));
                (first, second, mouse.get_cid_info(3).await)
            };
            let (first, second, later) = futures::select_biased! {
                rows = std::pin::pin!(walk.fuse()) => rows,
                () = std::pin::pin!(answer_every_read.fuse()) => unreachable!("answers forever"),
            };

            for row in [first, second, later] {
                assert_eq!(row.unwrap().cid.0, 0x00c7);
            }
            assert_eq!(handle.written_reports().len(), reads, "device {device:#x}");
        }
    });
}

/// Only an answer is shared: a row whose read was given up or refused is asked
/// again.
#[test]
fn a_table_row_that_was_not_answered_is_read_again() {
    use crate::feature::{CreatableFeature as _, reprog_controls::ReprogControlsFeature};

    futures::executor::block_on(async {
        let (raw, handle) = MockRawHidChannel::new();
        let channel = Arc::new(channel_with_reader(raw).await);
        let controls = ReprogControlsFeature::new(Arc::clone(&channel), 0xff, 0x08);

        {
            let mut given_up = std::pin::pin!(controls.get_cid_info(3));
            assert!(futures::poll!(given_up.as_mut()).is_pending());
        }
        {
            let mut refused = std::pin::pin!(controls.get_cid_info(3));
            assert!(futures::poll!(refused.as_mut()).is_pending());
            let written = handle.written_reports().pop().unwrap();
            let mut error = [0; 20];
            error[..6].copy_from_slice(&[0x11, 0xff, 0xff, written[2], written[3], 0x02]);
            handle
                .send_incoming(HidppMessage::read_raw(&error).unwrap())
                .await;
            refused.await.unwrap_err();
        }

        let before = handle.written_reports().len();
        futures_timer::Delay::new(STALE_REPLY_GRACE).await;
        let mut read = std::pin::pin!(controls.get_cid_info(3));
        assert!(futures::poll!(read.as_mut()).is_pending());
        let written = handle.written_reports();
        assert_eq!(written.len(), before + 1);
        handle
            .send_incoming(control_row(&written[before], 0x00c7))
            .await;
        assert_eq!(read.await.unwrap().cid.0, 0x00c7);
    });
}

/// A directly connected device gets the next request only after it answered the
/// one before: an MX Keys drops one of two that arrive together. A device that
/// stays silent holds the next request back only briefly.
#[test]
fn requests_to_a_direct_device_take_turns() {
    fn ask(device_index: u8, feature_index: u8) -> HidppMessage {
        let header = v20::MessageHeader {
            device_index,
            feature_index,
            function_id: U4::from_lo(0),
            software_id: U4::from_lo(2),
        };
        v20::Message::Long(header, [0; 16]).into()
    }
    futures::executor::block_on(async {
        for (device, written_together) in [(0xff, 1), (0x01, 2)] {
            let (raw, handle) = MockRawHidChannel::new();
            let channel = channel_with_reader(raw).await;
            let (first, second) = (ask(device, 3), ask(device, 4));
            let mut both = std::pin::pin!(futures::future::join(
                channel.send(first, move |reply| reply.header() == first.header()),
                channel.send(second, move |reply| reply.header() == second.header()),
            ));
            assert!(futures::poll!(both.as_mut()).is_pending());
            assert_eq!(handle.written_reports().len(), written_together);

            // Unanswered, the first request gives up its turn by itself.
            let started = Instant::now();
            while handle.written_reports().len() < 2 {
                assert!(futures::poll!(both.as_mut()).is_pending());
                assert!(
                    started.elapsed() < Duration::from_secs(1),
                    "still held back"
                );
                futures_timer::Delay::new(Duration::from_millis(5)).await;
            }
            handle.send_incoming(second).await;
            handle.send_incoming(first).await;
            let (first_reply, second_reply) = both.await;
            assert_eq!(first_reply.unwrap(), first);
            assert_eq!(second_reply.unwrap(), second);
        }
    });
}

/// A short message to a directly connected device; all with the same
/// `feature_index` share their header.
fn direct_msg(feature_index: u8, payload: [u8; 3]) -> HidppMessage {
    let header = v20::MessageHeader {
        device_index: 0xff,
        feature_index,
        function_id: U4::from_lo(1),
        software_id: U4::from_lo(2),
    };
    v20::Message::Short(header, payload).into()
}

/// Reads a fixed table row that [`direct_msg`] asks for.
async fn read_row(
    channel: &HidppChannel,
    row: HidppMessage,
    timeout: Duration,
) -> Result<HidppMessage, ChannelError> {
    channel
        .send_with(
            row,
            move |reply| reply.header() == row.header(),
            timeout,
            AbandonedReply::AdoptIdentical,
        )
        .await
}

/// A re-asked read can be answered by the late reply to its first ask while it
/// still waits for its turn. It must not go out after that: its own reply would
/// land with nobody waiting for it, and once the grace is over it would answer
/// the next lookup with the same header.
#[test]
fn adopted_reply_before_direct_turn_preserves_header() {
    futures::executor::block_on(async {
        let (raw, handle) = MockRawHidChannel::new();
        let channel = channel_with_reader(raw).await;
        let row = direct_msg(3, [1, 0, 0]);
        let first_ask = read_row(&channel, row, Duration::from_millis(25)).await;
        assert!(matches!(first_ask, Err(ChannelError::Timeout)));

        // An unanswered request has the turn, so the re-ask waits, registered
        // but not sent.
        let mut ahead = std::pin::pin!(channel.send_with_timeout(
            direct_msg(4, [0; 3]),
            |_| false,
            DIRECT_TURN_LIMIT * 2,
        ));
        assert!(futures::poll!(ahead.as_mut()).is_pending());
        let mut re_ask = std::pin::pin!(read_row(&channel, row, SEND_RESPONSE_TIMEOUT));
        assert!(futures::poll!(re_ask.as_mut()).is_pending());
        assert_eq!(handle.written_reports().len(), 2);

        let row_reply = direct_msg(3, [1, 0xaa, 0]);
        handle.send_incoming(row_reply).await;
        let (_, answer) = futures::join!(ahead, re_ask);
        assert_eq!(answer.unwrap(), row_reply);
        assert_eq!(
            handle.written_reports().len(),
            2,
            "the re-ask was sent although it was already answered"
        );

        // Nothing is owed under the header, so the next lookup goes out at once
        // and gets its own answer.
        assert_eq!(pending_len(&channel), 0);
        let other_reply = direct_msg(3, [2, 0xbb, 0]);
        handle.queue_response(other_reply);
        let other = read_row(&channel, direct_msg(3, [2, 0, 0]), SEND_RESPONSE_TIMEOUT).await;
        assert_eq!(other.unwrap(), other_reply);
        assert_eq!(
            stale_len(&channel),
            1,
            "only the request ahead owes a reply"
        );
    });
}

/// A re-asked read that is answered while it waits returns at once. Waiting for
/// a turn it no longer needs could use up its whole timeout.
#[test]
fn an_answered_re_ask_does_not_wait_for_its_turn() {
    futures::executor::block_on(async {
        let (raw, handle) = MockRawHidChannel::new();
        let channel = channel_with_reader(raw).await;
        let row = direct_msg(3, [1, 0, 0]);
        let first_ask = read_row(&channel, row, Duration::from_millis(25)).await;
        assert!(matches!(first_ask, Err(ChannelError::Timeout)));

        // Never polled again, so it keeps the turn for the whole test.
        let mut ahead = std::pin::pin!(channel.send(direct_msg(4, [0; 3]), |_| false));
        assert!(futures::poll!(ahead.as_mut()).is_pending());
        let mut re_ask = std::pin::pin!(read_row(&channel, row, Duration::from_secs(1)));
        assert!(futures::poll!(re_ask.as_mut()).is_pending());

        let row_reply = direct_msg(3, [1, 0xaa, 0]);
        handle.send_incoming(row_reply).await;
        assert_eq!(re_ask.await.unwrap(), row_reply);
    });
}
