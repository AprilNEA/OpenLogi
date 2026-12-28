//! What a stopped capture session waits for: a write on its way, and no answer
//! that it only reads.

use std::time::Duration;

use hidpp::channel::STALE_REPLY_GRACE;
use openlogi_fixture::RequestMatch;

use super::foreign_change::{Session, written_until};
use super::release::{
    KEY_DIVERTED, KEY_HANDED_BACK, RELEASED, STALE_MUTE, STALE_VOLUME_DOWN, capture_keyboard,
    stale_keyboard, wait_until_armed,
};
use super::*;
use crate::channel::scripted::reporting_writes;
use crate::session::capture::IDLE_INTERVAL;
use crate::session::capture_restore::CaptureSessionFailure;

/// Stop `session` and require that it ends well before a lost answer times out.
async fn stop_promptly(session: Session) -> Result<CaptureSessionOutcome, CaptureSessionFailure> {
    session.shutdown.send(CaptureSessionStop::Shutdown).unwrap();
    tokio::time::timeout(Duration::from_secs(1), session.task)
        .await
        .expect("the session ends without the answer")
        .expect("the session task does not panic")
}

/// Arming first reads the device, and an answer can be lost for good, as while
/// the link comes up. A stop does not wait for it: nothing is diverted yet.
#[tokio::test]
async fn a_stop_does_not_wait_for_an_answer_that_arming_reads() {
    for bound in [None, Some(STALE_VOLUME_DOWN.cid)] {
        let (registry, handle) = stale_keyboard().await;
        let count = handle.hold_next_response(
            RequestMatch::Hidpp20,
            &[0x10, 0xff, 0x22, 0x00, 0x00, 0x00, 0x00],
        );
        let session = capture_keyboard(&registry, bound);
        tokio::time::timeout(Duration::from_secs(2), count.request_written())
            .await
            .expect("arming reads the control count");

        let Err(failure) = stop_promptly(session).await else {
            panic!("the session never armed");
        };
        assert!(failure.into_parts().1.is_none(), "it owes no restore");
        assert_eq!(reporting_writes(&handle), vec![]);
    }
}

/// A stop does wait for a release that is already on its way. Otherwise a
/// keyboard session that takes over could divert the key, and the release could
/// land after that and leave the new binding dead. Arming ends there, also when
/// no other key is left to release.
#[tokio::test]
async fn a_stop_waits_for_a_release_on_its_way() {
    for (key, released) in [
        (STALE_MUTE.cid, vec![STALE_MUTE.cid]),
        (
            STALE_VOLUME_DOWN.cid,
            vec![STALE_MUTE.cid, STALE_VOLUME_DOWN.cid],
        ),
    ] {
        let (registry, handle) = stale_keyboard().await;
        let [cid_high, cid_low] = key.to_be_bytes();
        let mut write = [0; 20];
        write[..7].copy_from_slice(&[0x11, 0xff, 0x22, 0x30, cid_high, cid_low, RELEASED]);
        let release = handle.hold_next_response(RequestMatch::Hidpp20, &write);

        let mut gesture = capture_keyboard(&registry, None);
        tokio::time::timeout(Duration::from_secs(2), release.request_written())
            .await
            .expect("arming releases the key");
        gesture.shutdown.send(CaptureSessionStop::Shutdown).unwrap();
        let keyboard = capture_keyboard(&registry, Some(key));
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut gesture.task)
                .await
                .is_err(),
            "the release has not landed yet"
        );
        release.release();

        let outcome = tokio::time::timeout(Duration::from_secs(1), gesture.task)
            .await
            .expect("the session stops once the release has landed")
            .expect("the session task does not panic");
        assert!(outcome.is_err(), "the session never armed");
        let mut expected: Vec<_> = released.into_iter().map(|cid| (cid, RELEASED)).collect();
        expected.push((key, KEY_DIVERTED));
        written_until(&handle, "the bound key's divert", |_| {
            reporting_writes(&handle).len() == expected.len()
        })
        .await;
        assert_eq!(reporting_writes(&handle), expected);
        keyboard.stop().await;
    }
}

/// An armed session looks up the wake feature before it monitors the device. A
/// stop does not wait for that answer either, and still hands the key back.
#[tokio::test]
async fn a_stop_does_not_wait_for_the_wake_feature_lookup() {
    for (bound, handed_back) in [
        (None, vec![]),
        (
            Some(STALE_MUTE.cid),
            vec![(STALE_MUTE.cid, KEY_HANDED_BACK)],
        ),
    ] {
        let (registry, handle) = stale_keyboard().await;
        let lookup = handle.hold_next_response(
            RequestMatch::Hidpp20,
            &[0x10, 0xff, 0x00, 0x00, 0x1d, 0x4b, 0x00],
        );
        let session = capture_keyboard(&registry, bound);
        tokio::time::timeout(Duration::from_secs(2), lookup.request_written())
            .await
            .expect("the session looks up the wake feature");
        let armed = reporting_writes(&handle).len();

        assert!(matches!(
            stop_promptly(session).await,
            Ok(CaptureSessionOutcome::Restored)
        ));
        assert_eq!(reporting_writes(&handle)[armed..], handed_back);
    }
}

/// A session pings a device that has gone quiet, and a sleeping device may not
/// answer. A stop does not wait for the pong, and neither does whoever opens the
/// device next, such as the Flow crossing that asked for the stop.
#[tokio::test]
async fn a_stop_does_not_wait_for_a_pong() {
    let (registry, handle) = stale_keyboard().await;
    let session = capture_keyboard(&registry, None);
    wait_until_armed(&handle, 1).await;
    let request = [0x10, 0xff, 0x00, 0x10, 0x00, 0x00, 0x00];
    let pong = handle.hold_next_response(RequestMatch::Hidpp20, &request);

    // The idle interval starts at some point after the lookup, so let it pass
    // until the ping is out.
    let mut pinged = std::pin::pin!(pong.request_written());
    let mut waits = 0;
    while futures_lite::future::poll_once(&mut pinged).await.is_none() {
        assert!(waits < 400, "the session never pinged the quiet device");
        waits += 1;
        tokio::time::pause();
        tokio::time::advance(IDLE_INTERVAL).await;
        tokio::time::resume();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    assert!(matches!(
        stop_promptly(session).await,
        Ok(CaptureSessionOutcome::Restored)
    ));
    let shared = registry.lookup(&TEST_ROUTE).expect("still published");
    tokio::time::timeout(
        STALE_REPLY_GRACE / 2,
        Device::new(Arc::clone(shared.channel()), shared.device_index()),
    )
    .await
    .expect("opening the device does not wait for the lost pong")
    .expect("the device answers again");
}
