//! One clipboard sync against a peer that the test plays, over loopback QUIC.

use std::fs;
use std::net::{Ipv4Addr, SocketAddr};

use openlogi_flow::clipboard::files::{
    Entry, FileList, FileRequest, FilesOffer, fetch_file, fetch_list, serve_file, serve_list,
};
use openlogi_flow::clipboard::{MAX_TEXT_BYTES, TextOffer, serve_fetch};
use openlogi_flow::transport::{
    FlowEndpoint, MachineIdentity, NotificationEvent, PeerTrust, RpcEvent,
};
use tokio::time::error::Elapsed;

use super::test_support::FakeClipboard;
use super::*;
use crate::flow::runtime::hello;

/// How long an expected frame may take to arrive.
const WAIT: Duration = Duration::from_secs(5);
/// How long to wait for a frame that must not come.
const QUIET: Duration = Duration::from_millis(200);

struct Link {
    endpoints: [FlowEndpoint; 2],
    peer_identity: MachineIdentity,
    ours: Arc<FlowConnection>,
    peer: FlowConnection,
}

fn bind(
    identity: MachineIdentity,
    peer: PublicKey,
    capabilities: &[proto::Capability],
) -> FlowEndpoint {
    let key = identity.public_key();
    FlowEndpoint::bind(
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        identity,
        PeerTrust::pinned([peer]),
        hello(key, capabilities),
    )
    .unwrap()
}

async fn connect(peer_capabilities: &[proto::Capability]) -> Link {
    let [ours, peer] = [(); 2].map(|()| MachineIdentity::generate().unwrap());
    let (our_key, peer_key) = (ours.public_key(), peer.public_key());
    let ours = bind(
        ours,
        peer_key,
        FakeClipboard::holding_text("").sync().capabilities(),
    );
    let peer_identity = peer.clone();
    let peer = bind(peer, our_key, peer_capabilities);
    let endpoints = [ours, peer];
    let (ours, peer) = dial(&endpoints).await;
    Link {
        endpoints,
        peer_identity,
        ours,
        peer,
    }
}

async fn dial([ours, peer]: &[FlowEndpoint; 2]) -> (Arc<FlowConnection>, FlowConnection) {
    let address = peer.local_addr().unwrap();
    let (dialed, accepted) = tokio::time::timeout(WAIT, async {
        tokio::join!(ours.connect(address), peer.accept())
    })
    .await
    .expect("connect in time");
    (Arc::new(dialed.unwrap()), accepted.unwrap())
}

async fn synced(clipboard: &Arc<FakeClipboard>) -> (ClipboardSync, Link) {
    let sync = clipboard.sync();
    let link = connect(sync.capabilities()).await;
    sync.spawn_worker();
    (sync, link)
}

impl Link {
    /// Replaces the connection, as after a network loss.
    async fn reconnect(&mut self, sync: &ClipboardSync) {
        self.peer.close();
        (self.ours, self.peer) = dial(&self.endpoints).await;
        sync.connection_started(&self.ours);
    }

    async fn next_announce(&self) -> AnnouncedText {
        match Announced::from_announce(&self.next_announce_of_any().await) {
            Announced::Text(announced) => announced,
            other => panic!("expected text, got {other:?}"),
        }
    }

    async fn next_files(&self) -> AnnouncedFiles {
        AnnouncedFiles::from_announce(&self.next_announce_of_any().await).expect("files")
    }

    async fn next_announce_of_any(&self) -> proto::ClipboardAnnounce {
        let envelope = self.next_notification().await;
        assert_eq!(envelope.kind, FrameKind::ClipboardAnnounce);
        envelope.decode(InboundRole::Notification).unwrap()
    }

    /// The generation that `sync` reports to the peer next.
    async fn next_settled(&self) -> u64 {
        let envelope = self.next_notification().await;
        assert_eq!(envelope.kind, FrameKind::ClipboardSettled);
        let settled: proto::ClipboardSettled = envelope.decode(InboundRole::Notification).unwrap();
        settled.sequence
    }

    async fn next_notification(&self) -> Envelope {
        let event = tokio::time::timeout(WAIT, self.peer.accept_notification())
            .await
            .expect("a notification arrives in time")
            .unwrap();
        let NotificationEvent::Notification(envelope) = event else {
            panic!("the notification was dropped: {event:?}");
        };
        envelope
    }

    async fn assert_no_notification(&self) {
        let notification = tokio::time::timeout(QUIET, self.peer.accept_notification()).await;
        assert!(notification.is_err(), "got {notification:?}");
    }

    /// What the peer's `fetch` gets from `sync`, unless it takes too long.
    async fn answered<T>(
        &self,
        sync: &ClipboardSync,
        fetch: impl Future<Output = T>,
    ) -> Result<T, Elapsed> {
        let serve = async {
            let event = self.ours.accept_rpc().await.unwrap();
            let RpcEvent::Request(rpc) = event else {
                panic!("the fetch was rejected: {event:?}");
            };
            sync.serve(self.ours.peer_key(), rpc).await;
        };
        let exchange = async { tokio::join!(serve, fetch) };
        let ((), fetched) = tokio::time::timeout(WAIT, exchange).await?;
        Ok(fetched)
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
        self.announce_any(sync, &offer.announce());
    }

    fn announce_any(&self, sync: &ClipboardSync, announce: &proto::ClipboardAnnounce) {
        let envelope = message_envelope(FrameKind::ClipboardAnnounce, announce).unwrap();
        sync.announced(Arc::clone(&self.ours), &envelope);
    }

    /// Announces `offer` and answers every fetch for it: each file holds as many
    /// zeros as the list says, plus `excess`.
    async fn send_files(&self, sync: &ClipboardSync, offer: &FilesOffer, excess: u64) {
        self.announce_any(sync, &offer.announce());
        answer_list(self.next_fetch().await, offer).await;
        for _ in offer.list().entries() {
            answer_file(self.next_fetch().await, offer, excess).await;
        }
    }
}

async fn answer(fetch: IncomingRpc, offered: &TextOffer) {
    tokio::time::timeout(WAIT, serve_fetch(fetch, Some(offered)))
        .await
        .expect("the fetch is answered in time")
        .unwrap();
}

async fn answer_list(fetch: IncomingRpc, offered: &FilesOffer) {
    tokio::time::timeout(WAIT, serve_list(fetch, Some(offered)))
        .await
        .expect("the fetch is answered in time")
        .unwrap();
}

async fn answer_file(fetch: IncomingRpc, offered: &FilesOffer, excess: u64) {
    let request = FileRequest::read(&fetch, Some(offered)).unwrap().unwrap();
    let Entry::File { size, .. } = offered.list().entries()[request.index] else {
        panic!("only files are fetched");
    };
    let zeros = vec![0; usize::try_from(size + excess).unwrap()];
    // Fails when it sends too much, which is up to the other side to notice.
    let _ = tokio::time::timeout(WAIT, serve_file(fetch, request, &mut &zeros[..]))
        .await
        .expect("the fetch is answered in time");
}

/// One generation with files of these names, of 3 bytes each.
fn files(sequence: u64, names: &[&str]) -> FilesOffer {
    let file = |name: &&str| Entry::File {
        path: (*name).to_owned().try_into().unwrap(),
        size: 3,
        modified: None,
    };
    FilesOffer::new(
        sequence,
        FileList::new(names.iter().map(file).collect()).unwrap(),
    )
    .unwrap()
}

/// How many transfers are on disk, once there are no more than `expected`.
async fn wait_for_transfers(clipboard: &FakeClipboard, expected: usize) {
    let count = || fs::read_dir(clipboard.received()).unwrap().count();
    tokio::time::timeout(WAIT, async {
        while count() > expected {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("older transfers are deleted in time");
    assert_eq!(count(), expected);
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
    let fetch = fetch_text(&link.peer, &announced);
    let fetched = link.answered(&sync, fetch).await;
    assert_eq!(
        fetched.expect("the text arrives in time").unwrap(),
        "copied"
    );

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
    let sync = FakeClipboard::holding_text("copied").sync();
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
    let sync = clipboard.sync();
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

/// What the peer fetched can still fail to reach its disk or its clipboard.
#[tokio::test]
async fn files_are_offered_until_the_peer_reports_them() {
    let here = tempfile::tempdir().unwrap();
    let copied = ["one", "two"].map(|name| here.path().join(name));
    for path in &copied {
        fs::write(path, "123").unwrap();
    }
    let clipboard = FakeClipboard::holding(ClipboardText::Absent);
    clipboard.copy_files(&copied);
    let (sync, link) = synced(&clipboard).await;
    let report = |sequence| {
        let settled = proto::ClipboardSettled {
            sequence,
            ..Default::default()
        };
        let envelope = message_envelope(FrameKind::ClipboardSettled, &settled).unwrap();
        sync.settled(link.ours.peer_key(), &envelope);
    };

    for _ in 0..2 {
        sync.offer(&link.ours);
        let announced = link.next_files().await;
        let fetch = fetch_list(&link.peer, &announced);
        let list = link.answered(&sync, fetch).await;
        let (list, _) = list.expect("the list arrives in time").unwrap();
        assert_eq!(list.size_bytes(), 6);
        for index in 0..2 {
            let mut contents = Vec::new();
            let fetch = fetch_file(&link.peer, &announced, index, 3, &mut contents);
            let fetched = link.answered(&sync, fetch).await;
            fetched.expect("the file arrives in time").unwrap();
            assert_eq!(contents, b"123");
        }
    }
    // Late: the files were offered again since.
    report(1);
    sync.offer(&link.ours);
    assert_eq!(link.next_files().await.sequence(), 3);
    report(3);
    sync.offer(&link.ours);
    link.assert_no_notification().await;
}

#[tokio::test]
async fn files_are_reported_once_they_are_on_the_clipboard() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;

    clipboard.set_busy(true);
    link.send_files(&sync, &files(1, &["a"]), 0).await;
    clipboard.wait_for_refusal().await;
    link.assert_no_notification().await;
    clipboard.set_busy(false);
    assert_eq!(link.next_settled().await, 1);
    assert_eq!(clipboard.writes(), 1);
}

/// The peer offers them again then.
#[tokio::test]
async fn files_that_the_clipboard_does_not_take_are_not_reported() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;

    clipboard.break_writes();
    link.send_files(&sync, &files(1, &["a"]), 0).await;
    clipboard.wait_for_refusal().await;
    assert_kept(&clipboard, &sync, &link, "older").await;
    wait_for_transfers(&clipboard, 0).await;
}

/// The connection is lost and replaced while the files wait for the clipboard.
#[tokio::test]
async fn a_report_that_its_connection_lost_goes_out_on_the_next_one() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, mut link) = synced(&clipboard).await;

    clipboard.set_busy(true);
    link.send_files(&sync, &files(1, &["a"]), 0).await;
    clipboard.wait_for_refusal().await;
    link.reconnect(&sync).await;
    clipboard.set_busy(false);
    assert_eq!(link.next_settled().await, 1);
}

/// It counts from 1 again, so a report about the files from before could name new
/// ones that are not here yet.
#[tokio::test]
async fn a_peer_that_started_again_gets_no_report_about_earlier_files() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, mut link) = synced(&clipboard).await;

    clipboard.set_busy(true);
    link.send_files(&sync, &files(1, &["a"]), 0).await;
    clipboard.wait_for_refusal().await;
    link.endpoints[1] = bind(
        link.peer_identity.clone(),
        link.peer.peer_key(),
        sync.capabilities(),
    );
    link.reconnect(&sync).await;
    clipboard.set_busy(false);
    clipboard.wait_for_files(0).await;
    link.assert_no_notification().await;
}

/// The data directory can be on a network drive, too. Files then have no place,
/// but text needs none.
#[tokio::test]
async fn text_arrives_while_the_folder_for_files_hangs() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;
    let kept = Arc::clone(&sync.running.as_ref().unwrap().received.kept);
    let (hangs, hung) = oneshot::channel();
    // Dropped at the end of the test, which ends the thread.
    let (_go_on, wait) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let _kept = kept.lock();
        hangs.send(()).unwrap();
        let _ = wait.recv();
    });
    tokio::time::timeout(WAIT, hung)
        .await
        .expect("the folder hangs in time")
        .unwrap();

    link.announce_any(&sync, &files(1, &["a"]).announce());
    let fetch = tokio::time::timeout(QUIET, link.peer.accept_rpc()).await;
    assert!(fetch.is_err(), "there is no place for files: {fetch:?}");
    let newer = offer(2, "newer");
    link.announce(&sync, &newer);
    answer(link.next_fetch().await, &newer).await;
    clipboard.wait_for("newer").await;
}

#[tokio::test]
async fn a_file_that_is_gone_is_refused() {
    let here = tempfile::tempdir().unwrap();
    let copied = here.path().join("gone");
    fs::write(&copied, "123").unwrap();
    let clipboard = FakeClipboard::holding(ClipboardText::Absent);
    clipboard.copy_files(std::slice::from_ref(&copied));
    let (sync, link) = synced(&clipboard).await;

    sync.offer(&link.ours);
    let announced = link.next_files().await;
    fs::remove_file(copied).unwrap();
    let mut contents = Vec::new();
    let fetch = fetch_file(&link.peer, &announced, 0, 3, &mut contents);
    let fetched = link.answered(&sync, fetch).await;
    let fetched = fetched.expect("the fetch is answered in time");
    assert!(
        matches!(
            fetched,
            Err(openlogi_flow::clipboard::FetchError::Refused(_))
        ),
        "got {fetched:?}"
    );
}

/// A network drive can stop answering after the files on it were listed. A fetch
/// that waited for it would keep the peer's next requests out.
#[cfg(unix)]
#[tokio::test]
async fn a_file_that_does_not_open_is_refused() {
    let here = tempfile::tempdir().unwrap();
    let copied = here.path().join("stuck");
    fs::write(&copied, "123").unwrap();
    let clipboard = FakeClipboard::holding(ClipboardText::Absent);
    clipboard.copy_files(std::slice::from_ref(&copied));
    let (sync, link) = synced(&clipboard).await;

    sync.offer(&link.ours);
    let announced = link.next_files().await;
    // Opening a pipe to read waits for a program that writes to it.
    fs::remove_file(&copied).unwrap();
    let made = std::process::Command::new("mkfifo").arg(&copied).status();
    assert!(made.unwrap().success());
    let mut contents = Vec::new();
    let fetch = fetch_file(&link.peer, &announced, 0, 3, &mut contents);
    let fetched = link.answered(&sync, fetch).await;
    // The test cannot end while a thread still opens the pipe. That thread can
    // wake late, so the pipe stays open for it.
    let pipe = fs::File::options().read(true).write(true).open(copied);
    std::mem::forget(pipe.unwrap());
    let fetched = fetched.expect("the fetch is answered in time");
    assert!(
        matches!(
            fetched,
            Err(openlogi_flow::clipboard::FetchError::Refused(_))
        ),
        "got {fetched:?}"
    );
}

/// The peer does not offer its copy again once it has sent every file, so what
/// cannot be stored here must fail before that. A full disk is the usual reason;
/// here it is a file whose folder is not in the list.
#[tokio::test]
async fn no_file_is_fetched_before_all_have_a_place() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;
    let offered = files(1, &["a", "missing/b"]);

    link.announce_any(&sync, &offered.announce());
    answer_list(link.next_fetch().await, &offered).await;
    let fetch = tokio::time::timeout(QUIET, link.peer.accept_rpc()).await;
    assert!(fetch.is_err(), "no file is fetched: {fetch:?}");
    assert_kept(&clipboard, &sync, &link, "older").await;
    wait_for_transfers(&clipboard, 0).await;
}

/// Released versions sync only text.
#[tokio::test]
async fn a_peer_that_syncs_only_text_is_offered_no_files() {
    let here = tempfile::tempdir().unwrap();
    let clipboard = FakeClipboard::holding(ClipboardText::Absent);
    clipboard.copy_files(&[here.path().to_owned()]);
    let link = connect(&[proto::Capability::ClipboardText]).await;
    let sync = clipboard.sync();
    sync.spawn_worker();

    sync.offer(&link.ours);
    link.assert_no_notification().await;
    clipboard.copy(text("copied"));
    sync.offer(&link.ours);
    assert_eq!(link.next_announce().await.sequence(), 1);
}

/// Files can take minutes. What the peer copied since must not wait for them.
#[tokio::test]
async fn a_newer_announce_ends_the_fetch_of_files() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;
    let first = files(1, &["a", "b"]);

    link.announce_any(&sync, &first.announce());
    answer_list(link.next_fetch().await, &first).await;
    let _unanswered = link.next_fetch().await;
    let second = offer(2, "newer");
    link.announce(&sync, &second);
    answer(link.next_fetch().await, &second).await;
    clipboard.wait_for("newer").await;
    assert_eq!(clipboard.writes(), 1);
    wait_for_transfers(&clipboard, 0).await;
}

/// The user copies something here while files arrive. It stays, so the peer need
/// not send the rest, nor offer the files again over it.
#[tokio::test]
async fn a_copy_made_here_ends_the_fetch_of_files() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;
    let offered = files(1, &["a"]);

    link.announce_any(&sync, &offered.announce());
    let _unanswered = link.next_fetch().await;
    clipboard.copy(text("copied here"));
    assert_eq!(link.next_settled().await, 1);
    wait_for_transfers(&clipboard, 0).await;
    assert_kept(&clipboard, &sync, &link, "copied here").await;
}

/// Without a copy made here since, this clipboard is older than what arrives.
#[tokio::test]
async fn an_offer_waits_for_files_that_are_newer() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;
    let offered = files(1, &["a"]);

    link.announce_any(&sync, &offered.announce());
    let list = link.next_fetch().await;
    sync.offer(&link.ours);
    link.assert_no_notification().await;
    answer_list(list, &offered).await;
    answer_file(link.next_fetch().await, &offered, 0).await;
    clipboard.wait_for_files(0).await;
    assert_eq!(link.next_settled().await, 1);
    link.assert_no_notification().await;
}

#[tokio::test]
async fn a_transfer_that_fails_leaves_nothing_behind() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;

    link.send_files(&sync, &files(1, &["a"]), 1).await;
    assert_kept(&clipboard, &sync, &link, "older").await;
    wait_for_transfers(&clipboard, 0).await;
}

/// A program can still paste from the transfer before the newest.
#[tokio::test]
async fn only_the_newest_two_transfers_stay_on_disk() {
    let clipboard = FakeClipboard::holding_text("older");
    let (sync, link) = synced(&clipboard).await;
    // Left by an earlier run.
    fs::create_dir(clipboard.received().join("earlier")).unwrap();

    let mut received = Vec::new();
    for (writes, sequence) in (1..=3).enumerate() {
        link.send_files(&sync, &files(sequence, &["a"]), 0).await;
        received.extend(clipboard.wait_for_files(writes).await);
    }
    // The worker takes it on once it is done with the files.
    let text = offer(4, "after the files");
    link.announce(&sync, &text);
    answer(link.next_fetch().await, &text).await;
    wait_for_transfers(&clipboard, 2).await;
    assert_eq!(
        received
            .iter()
            .map(|path| path.exists())
            .collect::<Vec<_>>(),
        [false, true, true]
    );
}
