//! One clipboard sync against a peer that the test plays, over loopback QUIC.

use std::net::{Ipv4Addr, SocketAddr};

use openlogi_flow::clipboard::TextOffer;
use openlogi_flow::transport::{
    FlowEndpoint, MachineIdentity, NotificationEvent, PeerTrust, RpcEvent,
};

use super::test_support::FakeClipboard;
use super::*;
use crate::flow::runtime::hello;

/// How long an expected frame may take to arrive.
const WAIT: Duration = Duration::from_secs(5);
/// How long to wait for a frame that must not come.
const QUIET: Duration = Duration::from_millis(200);

struct Link {
    _endpoints: [FlowEndpoint; 2],
    ours: Arc<FlowConnection>,
    peer: FlowConnection,
}

async fn connect(peer_capabilities: &[proto::Capability]) -> Link {
    let bind = |identity: MachineIdentity, peer: PublicKey, capabilities: &[proto::Capability]| {
        let key = identity.public_key();
        FlowEndpoint::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            identity,
            PeerTrust::pinned([peer]),
            hello(key, capabilities),
        )
        .unwrap()
    };
    let [ours, peer] = [(); 2].map(|()| MachineIdentity::generate().unwrap());
    let (our_key, peer_key) = (ours.public_key(), peer.public_key());
    let ours = bind(ours, peer_key, &[proto::Capability::ClipboardText]);
    let peer = bind(peer, our_key, peer_capabilities);
    let address = peer.local_addr().unwrap();
    let (dialed, accepted) = tokio::time::timeout(WAIT, async {
        tokio::join!(ours.connect(address), peer.accept())
    })
    .await
    .expect("connect in time");
    Link {
        ours: Arc::new(dialed.unwrap()),
        peer: accepted.unwrap(),
        _endpoints: [ours, peer],
    }
}

async fn synced(clipboard: &Arc<FakeClipboard>) -> (ClipboardSync, Link) {
    let link = connect(&[proto::Capability::ClipboardText]).await;
    let sync = ClipboardSync::new(Arc::clone(clipboard) as _);
    sync.spawn_worker();
    assert_eq!(sync.capabilities(), [proto::Capability::ClipboardText]);
    (sync, link)
}

impl Link {
    async fn next_announce(&self) -> AnnouncedText {
        let event = tokio::time::timeout(WAIT, self.peer.accept_notification())
            .await
            .expect("an announce arrives in time")
            .unwrap();
        let NotificationEvent::Notification(envelope) = event else {
            panic!("the announce was dropped: {event:?}");
        };
        let announce = envelope
            .decode::<proto::ClipboardAnnounce>(InboundRole::Notification)
            .unwrap();
        match Announced::from_announce(&announce) {
            Announced::Text(announced) => announced,
            other => panic!("expected text, got {other:?}"),
        }
    }

    async fn next_fetch(&self) -> IncomingRpc {
        let event = tokio::time::timeout(WAIT, self.peer.accept_rpc())
            .await
            .expect("a fetch arrives in time")
            .unwrap();
        let RpcEvent::Request(rpc) = event else {
            panic!("the fetch was rejected: {event:?}");
        };
        rpc
    }

    fn announce(&self, sync: &ClipboardSync, offer: &TextOffer) {
        let envelope = message_envelope(FrameKind::ClipboardAnnounce, &offer.announce()).unwrap();
        sync.announced(Arc::clone(&self.ours), &envelope);
    }
}

async fn answer(fetch: IncomingRpc, offered: &TextOffer) {
    tokio::time::timeout(WAIT, serve_fetch(fetch, Some(offered)))
        .await
        .expect("the fetch is answered in time")
        .unwrap();
}

/// Assert that `copied` is still what this clipboard offers, once the worker is
/// done with what it was asked for before.
async fn assert_kept(clipboard: &FakeClipboard, sync: &ClipboardSync, link: &Link, copied: &str) {
    sync.offer(&link.ours);
    assert_eq!(
        link.next_announce().await.digest(),
        Some(ContentDigest::of(copied))
    );
    assert_eq!(clipboard.writes(), 0);
}

fn text(text: &str) -> ClipboardText {
    ClipboardText::Text(text.to_owned())
}

fn offer(sequence: u64, text: &str) -> TextOffer {
    TextOffer::new(sequence, text.to_owned()).unwrap()
}

#[tokio::test]
async fn the_peer_fetches_the_text_it_was_offered_once() {
    let clipboard = FakeClipboard::holding_text("copied");
    let (sync, link) = synced(&clipboard).await;

    sync.offer(&link.ours);
    let announced = link.next_announce().await;
    let serve = async {
        let RpcEvent::Request(rpc) = link.ours.accept_rpc().await.unwrap() else {
            panic!("the fetch was rejected");
        };
        sync.serve(link.ours.peer_key(), rpc).await;
    };
    let fetch = async { tokio::join!(serve, fetch_text(&link.peer, &announced)) };
    let ((), fetched) = tokio::time::timeout(WAIT, fetch)
        .await
        .expect("the peer gets the text in time");
    assert_eq!(fetched.unwrap(), "copied");

    sync.offer(&link.ours);
    let again = tokio::time::timeout(QUIET, link.peer.accept_notification()).await;
    assert!(again.is_err(), "the peer has this text: {again:?}");
    clipboard.copy(text("copied later"));
    sync.offer(&link.ours);
    assert_eq!(
        link.next_announce().await.digest(),
        Some(ContentDigest::of("copied later"))
    );
}

#[tokio::test]
async fn what_must_stay_here_is_not_offered() {
    let clipboard = FakeClipboard::holding(ClipboardText::Private);
    let (sync, link) = synced(&clipboard).await;
    for content in [
        ClipboardText::Private,
        ClipboardText::Absent,
        text(&"x".repeat(MAX_TEXT_BYTES + 1)),
    ] {
        clipboard.copy(content);
        sync.offer(&link.ours);
        let announce = tokio::time::timeout(QUIET, link.peer.accept_notification()).await;
        assert!(announce.is_err(), "nothing is announced: {announce:?}");
    }

    clipboard.copy(text("copied"));
    sync.offer(&link.ours);
    assert_eq!(link.next_announce().await.sequence(), 1);
}

#[tokio::test]
async fn a_peer_without_clipboard_sync_is_offered_nothing() {
    let link = connect(&[]).await;
    let sync = ClipboardSync::new(FakeClipboard::holding_text("copied"));
    sync.spawn_worker();

    sync.offer(&link.ours);
    let announce = tokio::time::timeout(QUIET, link.peer.accept_notification()).await;
    assert!(announce.is_err(), "nothing is announced: {announce:?}");
}

#[tokio::test]
async fn announced_text_replaces_what_was_copied_here_before() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;
    let offered = offer(1, "from the peer");

    link.announce(&sync, &offered);
    answer(link.next_fetch().await, &offered).await;
    clipboard.wait_for("from the peer").await;
}

/// The peer does not announce this copy again, so it must not get lost.
#[tokio::test]
async fn text_that_finds_the_clipboard_in_use_is_written_later() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;
    let offered = offer(1, "from the peer");

    clipboard.set_busy(true);
    link.announce(&sync, &offered);
    answer(link.next_fetch().await, &offered).await;
    clipboard.wait_for_refusal().await;
    clipboard.set_busy(false);
    clipboard.wait_for("from the peer").await;
}

/// The next text does not wait for the clipboard to become free for this one.
#[tokio::test]
async fn text_that_finds_the_clipboard_in_use_gives_way_to_newer_text() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;
    let (first, second) = (offer(1, "first"), offer(2, "second"));

    clipboard.set_busy(true);
    link.announce(&sync, &first);
    answer(link.next_fetch().await, &first).await;
    clipboard.wait_for_refusal().await;
    link.announce(&sync, &second);
    let fetch = link.next_fetch().await;
    clipboard.set_busy(false);
    answer(fetch, &second).await;
    clipboard.wait_for("second").await;
    assert_eq!(clipboard.writes(), 1, "the first text was not written");
}

/// It is fetched, so that the peer knows, but the copy here stays with the other
/// formats it can have. It is not sent back either.
#[tokio::test]
async fn text_already_here_is_not_replaced() {
    let clipboard = FakeClipboard::holding_text("same on both");
    let (sync, link) = synced(&clipboard).await;
    let offered = offer(1, "same on both");

    link.announce(&sync, &offered);
    answer(link.next_fetch().await, &offered).await;
    sync.offer(&link.ours);
    let announce = tokio::time::timeout(QUIET, link.peer.accept_notification()).await;
    assert!(announce.is_err(), "nothing is announced: {announce:?}");
    assert_eq!(clipboard.writes(), 0);
}

#[tokio::test]
async fn text_copied_here_during_a_fetch_is_kept() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;
    let offered = offer(1, "from the peer");

    link.announce(&sync, &offered);
    let fetch = link.next_fetch().await;
    clipboard.copy(text("copied here"));
    answer(fetch, &offered).await;
    assert_kept(&clipboard, &sync, &link, "copied here").await;
}

/// The second text waits for the fetch of the first one when the user copies
/// something. It was announced before that.
#[tokio::test]
async fn text_copied_here_while_a_fetch_waits_its_turn_is_kept() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;
    let (first, second) = (offer(1, "first"), offer(2, "second"));

    link.announce(&sync, &first);
    let fetch = link.next_fetch().await;
    link.announce(&sync, &second);
    clipboard.copy(text("copied here"));
    answer(fetch, &first).await;
    answer(link.next_fetch().await, &second).await;
    assert_kept(&clipboard, &sync, &link, "copied here").await;
}

#[tokio::test]
async fn a_copy_after_unlock_is_not_adopted_as_part_of_the_previous_write() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;
    let (first, second) = (offer(1, "first"), offer(2, "second"));
    let (released, go_on) = clipboard.pause_after_replacement();

    link.announce(&sync, &first);
    answer(link.next_fetch().await, &first).await;
    tokio::time::timeout(WAIT, released)
        .await
        .expect("the first replacement releases the clipboard in time")
        .unwrap();
    link.announce(&sync, &second);
    clipboard.copy(text("copied after unlock"));
    go_on.send(()).unwrap();
    answer(link.next_fetch().await, &second).await;

    sync.offer(&link.ours);
    assert_eq!(
        link.next_announce().await.digest(),
        Some(ContentDigest::of("copied after unlock"))
    );
    assert_eq!(
        clipboard.writes(),
        1,
        "only the first remote text was written"
    );
}

/// The pointer crossed and came back with text while the first fetch went on.
#[tokio::test]
async fn an_offer_that_waited_does_not_send_older_text_back() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;
    let (first, second) = (offer(1, "first"), offer(2, "second"));

    link.announce(&sync, &first);
    let fetch = link.next_fetch().await;
    sync.offer(&link.ours);
    link.announce(&sync, &second);
    answer(fetch, &first).await;
    answer(link.next_fetch().await, &second).await;
    clipboard.wait_for("second").await;
    let announce = tokio::time::timeout(QUIET, link.peer.accept_notification()).await;
    assert!(announce.is_err(), "nothing is announced: {announce:?}");
}

#[tokio::test]
async fn a_replacement_that_outlives_the_sync_writes_nothing() {
    let clipboard = FakeClipboard::holding_text("older");
    let link = connect(&[proto::Capability::ClipboardText]).await;
    let sync = ClipboardSync::new(Arc::clone(&clipboard) as _);
    let worker = sync.spawn_worker().unwrap();
    let offered = offer(1, "from the peer");

    let (paused, go_on) = clipboard.pause_replacement();
    link.announce(&sync, &offered);
    answer(link.next_fetch().await, &offered).await;
    tokio::time::timeout(WAIT, paused)
        .await
        .expect("the text is about to be written in time")
        .unwrap();
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());
    drop(sync);
    go_on.send(()).unwrap();

    // Only the replacement still holds the clipboard besides this test.
    tokio::time::timeout(WAIT, async {
        while Arc::strong_count(&clipboard) > 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the replacement ends in time");
    assert_eq!(clipboard.writes(), 0);
}

#[tokio::test]
async fn a_newer_announce_wins_over_the_text_being_fetched() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;
    let (first, second) = (offer(1, "first"), offer(2, "second"));

    link.announce(&sync, &first);
    let fetch = link.next_fetch().await;
    link.announce(&sync, &second);
    answer(fetch, &first).await;
    answer(link.next_fetch().await, &second).await;
    clipboard.wait_for("second").await;
    assert_eq!(clipboard.writes(), 1, "the first text was not written");
}
