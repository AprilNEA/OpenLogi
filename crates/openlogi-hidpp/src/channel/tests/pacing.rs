//! [`RequestPacing::OneAtATime`]: no request overlaps another.

use super::*;

/// The G512 X 75 answers the first of two overlapping requests and drops the
/// second, whose sender then waits out its whole timeout. A request with a
/// header of its own must stay off the wire until the one before is answered.
#[test]
fn one_at_a_time_holds_a_different_header_until_the_reply() {
    futures::executor::block_on(async {
        let (raw, handle) = MockRawHidChannel::new();
        let mut channel = channel_with_reader(raw).await;
        channel.set_request_pacing(RequestPacing::OneAtATime);

        let first_reply = short_msg(0x11);
        let second_reply = short_msg(0x21);
        let mut first =
            Box::pin(channel.send(short_msg(0x10), move |candidate| *candidate == first_reply));
        let mut second =
            Box::pin(channel.send(short_msg(0x20), move |candidate| *candidate == second_reply));
        assert!(futures::poll!(first.as_mut()).is_pending());
        for _ in 0..5 {
            assert!(futures::poll!(second.as_mut()).is_pending());
            futures_timer::Delay::new(Duration::from_millis(5)).await;
        }
        assert_eq!(handle.written_reports().len(), 1, "the requests overlapped");

        handle.send_incoming(first_reply).await;
        assert_eq!(first.await.unwrap(), first_reply);
        handle.queue_response(second_reply);
        assert_eq!(second.await.unwrap(), second_reply);
        assert_eq!(handle.written_reports().len(), 2);
        assert_pending_empty(&channel);
    });
}

/// A request that is never answered holds the others back for its turn only,
/// not for its whole timeout.
#[test]
fn one_at_a_time_moves_on_from_an_unanswered_request() {
    futures::executor::block_on(async {
        let (raw, handle) = MockRawHidChannel::new();
        let mut channel = channel_with_reader(raw).await;
        channel.set_request_pacing(RequestPacing::OneAtATime);

        let mut unanswered = std::pin::pin!(channel.send(short_msg(0x10), |_| false));
        assert!(futures::poll!(unanswered.as_mut()).is_pending());

        let reply = short_msg(0x21);
        handle.queue_response(reply);
        let started = Instant::now();
        let answered = channel
            .send_with_timeout(
                short_msg(0x20),
                move |candidate| *candidate == reply,
                SEND_RESPONSE_TIMEOUT / 2,
            )
            .await;
        assert_eq!(answered.unwrap(), reply);
        assert!(
            started.elapsed() >= Duration::from_millis(50),
            "no turn held"
        );
        assert!(futures::poll!(unanswered.as_mut()).is_pending());
    });
}
