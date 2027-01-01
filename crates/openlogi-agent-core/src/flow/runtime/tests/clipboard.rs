//! Copied text and files go with the pointer between two running generations.

use std::fs;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use openlogi_clipboard::ClipboardText;
use openlogi_flow::clipboard::{Served, TextOffer, serve_fetch};
use openlogi_flow::frame::FrameKind;
use openlogi_flow::transport::{RpcEvent, message_envelope};

use super::bolt_round_trip::{
    KEYBOARD_UNIT, LEFT, MOUSE_UNIT, NOWHERE, Pair, RIGHT, cross, listed, wait_for_local_hold,
};
use super::{WAIT, call, rig_syncing};
use crate::flow::runtime::clipboard::test_support::FakeClipboard;

/// Two hosts with a clipboard each. The keyboard sleeps on the left one, so
/// that only the mouse crosses.
async fn start(left: &Arc<FakeClipboard>, right: &Arc<FakeClipboard>) -> Pair {
    let clipboards = [left, right].map(FakeClipboard::sync);
    let pair = Pair::start_syncing(clipboards).await;
    pair.radio.place(KEYBOARD_UNIT, NOWHERE);
    pair.left.inventory.send_replace(listed(false));
    wait_for_local_hold(&pair.left, KEYBOARD_UNIT, false).await;
    pair
}

async fn cross_with_the_mouse(pair: &mut Pair, from: u8) {
    let to = LEFT + RIGHT - from;
    let host = |side| {
        if side == LEFT {
            &pair.left
        } else {
            &pair.right
        }
    };
    cross(host(from)).await;
    assert_eq!(pair.next_switch().await, (MOUSE_UNIT, from, to));
    pair.radio.place(MOUSE_UNIT, to);
    let host = |side| {
        if side == LEFT {
            &pair.left
        } else {
            &pair.right
        }
    };
    wait_for_local_hold(host(to), MOUSE_UNIT, true).await;
    wait_for_local_hold(host(from), MOUSE_UNIT, false).await;
}

#[tokio::test]
async fn copied_text_goes_with_the_pointer_both_ways() {
    let left = FakeClipboard::holding_text("copied on the left");
    let right = FakeClipboard::holding_text("older text on the right");
    let mut pair = start(&left, &right).await;

    cross_with_the_mouse(&mut pair, LEFT).await;
    right.wait_for("copied on the left").await;

    right.copy(ClipboardText::Text("copied on the right".to_owned()));
    cross_with_the_mouse(&mut pair, RIGHT).await;
    left.wait_for("copied on the right").await;
    assert_eq!((left.writes(), right.writes()), (1, 1));
    pair.stop().await;
}

#[tokio::test]
async fn copied_files_go_with_the_pointer_once() {
    let here = tempfile::tempdir().unwrap();
    let folder = here.path().join("folder");
    let (inner, file) = (folder.join("inner"), here.path().join("file.txt"));
    fs::create_dir_all(folder.join("empty")).unwrap();
    // More than one chunk.
    let contents: Vec<u8> = (0..100_003_u32).map(|n| n.to_le_bytes()[0]).collect();
    fs::write(&inner, &contents).unwrap();
    fs::write(&file, "").unwrap();
    let modified = SystemTime::UNIX_EPOCH + Duration::from_millis(1_790_000_000_123);
    let handle = fs::File::options().write(true).open(&file).unwrap();
    handle.set_modified(modified).unwrap();

    let left = FakeClipboard::holding(ClipboardText::Absent);
    let right = FakeClipboard::holding_text("older text on the right");
    left.copy_files(&[folder, file]);
    let mut pair = start(&left, &right).await;
    cross_with_the_mouse(&mut pair, LEFT).await;
    let received = right.wait_for_files(0).await;
    let [folder, file] = &received[..] else {
        panic!("only what was copied itself can be pasted: {received:?}");
    };
    assert!(folder.ends_with("folder") && folder.join("empty").is_dir());
    assert_eq!(fs::read(folder.join("inner")).unwrap(), contents);
    assert!(file.ends_with("file.txt"));
    let metadata = fs::metadata(file).unwrap();
    assert_eq!(
        (metadata.len(), metadata.modified().unwrap()),
        (0, modified)
    );

    // Windows can count a change after the files were put there.
    right.copy_files(&received);
    cross_with_the_mouse(&mut pair, RIGHT).await;
    cross_with_the_mouse(&mut pair, LEFT).await;
    // Whatever those crossings brought would be there before the next text.
    right.copy(ClipboardText::Text("copied later".to_owned()));
    cross_with_the_mouse(&mut pair, RIGHT).await;
    left.wait_for("copied later").await;
    assert_eq!((left.writes(), right.writes()), (1, 1));
    pair.stop().await;
}

/// The left host still holds the text it sent. The image the user copied on the
/// right one since cannot go left, and the text must not come back over it.
#[tokio::test]
async fn text_already_sent_does_not_replace_a_later_copy() {
    let left = FakeClipboard::holding_text("copied on the left");
    let right = FakeClipboard::holding(ClipboardText::Absent);
    let mut pair = start(&left, &right).await;
    cross_with_the_mouse(&mut pair, LEFT).await;
    right.wait_for("copied on the left").await;

    right.copy(ClipboardText::Absent);
    cross_with_the_mouse(&mut pair, RIGHT).await;
    cross_with_the_mouse(&mut pair, LEFT).await;
    // Whatever that crossing brought would be there before the next text.
    cross_with_the_mouse(&mut pair, RIGHT).await;
    left.copy(ClipboardText::Text("copied later".to_owned()));
    cross_with_the_mouse(&mut pair, LEFT).await;
    right.wait_for("copied later").await;
    assert_eq!((left.writes(), right.writes()), (0, 2));
    pair.stop().await;
}

/// Both start with the same text, so nothing has to be written. Both know then
/// that the other one has it.
#[tokio::test]
async fn text_both_had_from_the_start_does_not_replace_a_later_copy() {
    let left = FakeClipboard::holding_text("on both");
    let right = FakeClipboard::holding_text("on both");
    let mut pair = start(&left, &right).await;
    cross_with_the_mouse(&mut pair, LEFT).await;
    right.wait_for_read().await;

    right.copy(ClipboardText::Absent);
    cross_with_the_mouse(&mut pair, RIGHT).await;
    cross_with_the_mouse(&mut pair, LEFT).await;
    cross_with_the_mouse(&mut pair, RIGHT).await;
    left.copy(ClipboardText::Text("copied later".to_owned()));
    cross_with_the_mouse(&mut pair, LEFT).await;
    right.wait_for("copied later").await;
    assert_eq!((left.writes(), right.writes()), (0, 1));
    pair.stop().await;
}

/// The user is on the right host already when the keyboard follows there. Text
/// that lands on the left clipboard meanwhile must not replace theirs.
#[tokio::test]
async fn a_keyboard_that_follows_brings_no_text() {
    let left = FakeClipboard::holding_text("copied on the left");
    let right = FakeClipboard::holding(ClipboardText::Absent);
    let mut pair = start(&left, &right).await;
    cross_with_the_mouse(&mut pair, LEFT).await;
    right.wait_for("copied on the left").await;

    left.copy(ClipboardText::Text("changed on the left".to_owned()));
    pair.radio.place(KEYBOARD_UNIT, LEFT);
    pair.left.inventory.send_replace(listed(true));
    assert_eq!(pair.next_switch().await, (KEYBOARD_UNIT, LEFT, RIGHT));
    pair.radio.place(KEYBOARD_UNIT, RIGHT);
    wait_for_local_hold(&pair.right, KEYBOARD_UNIT, true).await;

    right.copy(ClipboardText::Text("copied on the right".to_owned()));
    cross_with_the_mouse(&mut pair, RIGHT).await;
    left.wait_for("copied on the right").await;
    assert_eq!((left.writes(), right.writes()), (1, 1));
    pair.stop().await;
}

/// The peer does not answer the first fetch and goes on announcing. Its handoff
/// request still gets an answer before the peer gives up on it, which it does
/// after 2 s. The text it announced last arrives once that fetch is over.
#[tokio::test]
async fn a_handoff_does_not_wait_for_the_clipboard() {
    let clipboard = FakeClipboard::holding_text("older");
    let rig = rig_syncing(false, clipboard.sync()).await;
    let offer = |sequence| TextOffer::new(sequence, format!("text {sequence}")).unwrap();
    let announce = |sequence| {
        message_envelope(FrameKind::ClipboardAnnounce, &offer(sequence).announce()).unwrap()
    };
    tokio::time::timeout(WAIT, rig.connection.notify(announce(1)))
        .await
        .expect("the announce is sent in time")
        .unwrap();
    let unanswered = tokio::time::timeout(WAIT, rig.connection.accept_rpc())
        .await
        .expect("the text is fetched in time")
        .unwrap();
    for sequence in 2..=40 {
        tokio::time::timeout(WAIT, rig.connection.notify(announce(sequence)))
            .await
            .expect("the announce is sent in time")
            .unwrap();
    }
    // The request must not overtake the announces.
    tokio::time::sleep(Duration::from_millis(200)).await;

    let accept = tokio::time::timeout(Duration::from_secs(2), call(&rig.connection, 41))
        .await
        .expect("the handoff is answered while the fetch waits");
    assert_eq!(accept.transfer_id, 41);

    drop(unanswered);
    let last = offer(40);
    tokio::time::timeout(WAIT, async {
        loop {
            let RpcEvent::Request(fetch) = rig.connection.accept_rpc().await.unwrap() else {
                panic!("the fetch was rejected");
            };
            if let Served::Sent { .. } = serve_fetch(fetch, Some(&last)).await.unwrap() {
                break;
            }
        }
    })
    .await
    .expect("the last text is fetched in time");
    clipboard.wait_for("text 40").await;
    rig.host.stop().await;
}
