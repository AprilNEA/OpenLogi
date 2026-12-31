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
    /// The side the clipboard sync under test is on.
    ours: Arc<FlowConnection>,
    peer: FlowConnection,
}

/// Connect to a peer that lists `peer_capabilities`.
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

/// A sync of `clipboard`, connected to a peer that syncs too.
async fn synced(clipboard: &Arc<FakeClipboard>) -> (ClipboardSync, Link) {
    let link = connect(&[proto::Capability::ClipboardText]).await;
    let (sync, _worker) = ClipboardSync::start(Arc::clone(clipboard) as _);
    assert_eq!(sync.capabilities(), [proto::Capability::ClipboardText]);
    (sync, link)
}

impl Link {
    /// The next text announced to the peer.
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

    /// The next fetch by our side.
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

    /// The peer announces `offer` to `sync`.
    async fn announce(&self, sync: &ClipboardSync, offer: &TextOffer) {
        let envelope = message_envelope(FrameKind::ClipboardAnnounce, &offer.announce()).unwrap();
        sync.announced(Arc::clone(&self.ours), &envelope).await;
    }
}

/// The peer answers `fetch` with `offered`.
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
        Some(TextDigest::of(copied))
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

    // The next announce is for the next copy: the peer has this text.
    sync.offer(&link.ours);
    clipboard.copy(text("copied later"));
    sync.offer(&link.ours);
    assert_eq!(
        link.next_announce().await.digest(),
        Some(TextDigest::of("copied later"))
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
    let (sync, _worker) = ClipboardSync::start(FakeClipboard::holding_text("copied"));

    sync.offer(&link.ours);
    let announce = tokio::time::timeout(QUIET, link.peer.accept_notification()).await;
    assert!(announce.is_err(), "nothing is announced: {announce:?}");
}

#[tokio::test]
async fn announced_text_replaces_what_was_copied_here_before() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;
    let offered = offer(1, "from the peer");

    link.announce(&sync, &offered).await;
    answer(link.next_fetch().await, &offered).await;
    clipboard.wait_for("from the peer").await;
}

/// It is fetched, so that the peer knows, but the copy here stays with the other
/// formats it can have. It is not sent back either.
#[tokio::test]
async fn text_already_here_is_not_replaced() {
    let clipboard = FakeClipboard::holding_text("same on both");
    let (sync, link) = synced(&clipboard).await;
    let offered = offer(1, "same on both");

    link.announce(&sync, &offered).await;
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

    link.announce(&sync, &offered).await;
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

    link.announce(&sync, &first).await;
    let fetch = link.next_fetch().await;
    link.announce(&sync, &second).await;
    clipboard.copy(text("copied here"));
    answer(fetch, &first).await;
    answer(link.next_fetch().await, &second).await;
    assert_kept(&clipboard, &sync, &link, "copied here").await;
}

#[tokio::test]
async fn a_newer_announce_wins_over_the_text_being_fetched() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;
    let (first, second) = (offer(1, "first"), offer(2, "second"));

    link.announce(&sync, &first).await;
    let fetch = link.next_fetch().await;
    link.announce(&sync, &second).await;
    answer(fetch, &first).await;
    answer(link.next_fetch().await, &second).await;
    clipboard.wait_for("second").await;
    assert_eq!(clipboard.writes(), 1, "the first text was not written");
}
