//! A microphone's writes when a newer one of the same setting is requested
//! before the older one gets its turn.

use openlogi_core::hid::{
    HeadphoneVolume, HidppOperation, MicBlend, MicGain, MicPattern, WriteError,
};
use openlogi_device::test_support::in_time;

use super::super::SharedHandles;
use super::*;
use crate::receiver_access::ExclusiveAccessReason;
use crate::test_support::publish_yeti_x;

/// The request that replaces a write decides the setting, so the replaced
/// write answers that it was superseded instead of a value it did not set.
#[tokio::test]
async fn a_superseded_microphone_write_answers_superseded_without_writing() {
    let (orch, route) = yeti_x();
    let published = publish_yeti_x(&orch.shared.channel_registry, route.clone());
    let writes = in_time("the Yeti X's channel", published).await;
    let shared = &orch.shared;

    let gain = race(
        shared,
        shared.set_mic_gain(&route, MicGain::try_new(40).unwrap()),
        shared.set_mic_gain(&route, MicGain::try_new(70).unwrap()),
    )
    .await;
    let mute = race(
        shared,
        shared.set_mic_mute(&route, false),
        shared.set_mic_mute(&route, true),
    )
    .await;
    let volume = race(
        shared,
        shared.set_headphone_volume(&route, HeadphoneVolume::try_new(20).unwrap()),
        shared.set_headphone_volume(&route, HeadphoneVolume::try_new(30).unwrap()),
    )
    .await;
    let pattern = race(
        shared,
        shared.set_mic_pattern(&route, MicPattern::Stereo),
        shared.set_mic_pattern(&route, MicPattern::Omnidirectional),
    )
    .await;
    let blend = race(
        shared,
        shared.set_mic_blend(&route, MicBlend::try_new(10).unwrap()),
        shared.set_mic_blend(&route, MicBlend::try_new(90).unwrap()),
    )
    .await;

    assert_eq!(
        gain,
        (
            superseded(HidppOperation::WriteMicGain),
            Ok(MicGain::try_new(70).unwrap())
        )
    );
    assert_eq!(mute, (superseded(HidppOperation::WriteMicMute), Ok(true)));
    assert_eq!(
        volume,
        (
            superseded(HidppOperation::WriteHeadphoneVolume),
            Ok(HeadphoneVolume::try_new(30).unwrap())
        )
    );
    assert_eq!(
        pattern,
        (
            superseded(HidppOperation::WriteMicPattern),
            Ok(MicPattern::Omnidirectional)
        )
    );
    assert_eq!(
        blend,
        (
            superseded(HidppOperation::WriteMicBlend),
            Ok(MicBlend::try_new(90).unwrap())
        )
    );
    assert_eq!(
        *writes.lock().unwrap(),
        [
            (0x8370, [0, 2, 70]),
            (0x8370, [0, 0, 1]),
            (0x8360, [0, 2, 30]),
            (0x8330, [4, 0, 0]),
            (0x8350, [1, 0, 90]),
        ],
        "only the newer write of each setting reaches the microphone"
    );
}

/// A write that waits for an earlier one must not hold the receiver
/// meanwhile, or pairing waits for both of them.
#[tokio::test]
async fn pairing_goes_before_a_microphone_write_that_waits_for_an_earlier_one() {
    let (orch, route) = yeti_x();
    let published = publish_yeti_x(&orch.shared.channel_registry, route.clone());
    let writes = in_time("the Yeti X's channel", published).await;
    let shared = &orch.shared;
    let mut first = Box::pin(shared.set_mic_gain(&route, MicGain::try_new(40).unwrap()));
    assert!(futures_lite::future::poll_once(&mut first).await.is_none());
    let mut second = Box::pin(shared.set_mic_gain(&route, MicGain::try_new(70).unwrap()));
    assert!(futures_lite::future::poll_once(&mut second).await.is_none());
    let mut pairing = Box::pin(
        shared
            .receiver_access
            .acquire_exclusive(ExclusiveAccessReason::Pairing),
    );
    assert!(
        futures_lite::future::poll_once(&mut pairing)
            .await
            .is_none(),
        "the running write keeps the receiver until it ends"
    );

    let confirmed = in_time("the running write's answer", first).await;
    let lease = in_time("pairing behind a waiting write", pairing).await;
    let during_pairing = futures_lite::future::poll_once(&mut second).await;
    let written_by_then = writes.lock().unwrap().clone();
    drop(lease);
    let after_pairing = in_time("the waiting write's answer", second).await;

    assert_eq!(confirmed, Ok(MicGain::try_new(40).unwrap()));
    assert_eq!(during_pairing, None, "pairing has the receiver to itself");
    assert_eq!(written_by_then, [(0x8370, [0, 2, 40])]);
    assert_eq!(after_pairing, Ok(MicGain::try_new(70).unwrap()));
    assert_eq!(
        *writes.lock().unwrap(),
        [(0x8370, [0, 2, 40]), (0x8370, [0, 2, 70])]
    );
}

/// `0x8350` reads and writes with one function, so a read must not leave the
/// blend changed.
#[tokio::test]
async fn reading_the_blend_writes_nothing() {
    let (orch, route) = yeti_x();
    let published = publish_yeti_x(&orch.shared.channel_registry, route.clone());
    let writes = in_time("the Yeti X's channel", published).await;

    for _ in 0..2 {
        assert_eq!(
            in_time("the blend", orch.shared.read_mic_blend(&route)).await,
            Ok(MicBlend::try_new(51).unwrap())
        );
    }

    assert!(writes.lock().unwrap().is_empty());
}

fn superseded<T>(operation: HidppOperation) -> Result<T, WriteError> {
    Err(WriteError::WriteSuperseded { operation })
}

/// Request `old`, then `new`, while pairing keeps both from the transport,
/// and return what each answers once pairing is over.
async fn race<T>(
    shared: &SharedHandles,
    old: impl Future<Output = T>,
    new: impl Future<Output = T>,
) -> (T, T) {
    let pairing = shared
        .receiver_access
        .acquire_exclusive(ExclusiveAccessReason::Pairing);
    let lease = in_time("exclusive access for pairing", pairing).await;
    let mut old = Box::pin(old);
    assert!(futures_lite::future::poll_once(&mut old).await.is_none());
    let mut new = Box::pin(new);
    assert!(futures_lite::future::poll_once(&mut new).await.is_none());
    drop(lease);
    let answers = async { (old.await, new.await) };
    in_time("the answers to two microphone writes", answers).await
}

fn yeti_x() -> (Orchestrator, DeviceRoute) {
    let microphone = dev("yeti-x", 1, true);
    let route = microphone.route.clone().expect("an online device's route");
    let mut orch = orchestrator(Config::default());
    orch.devices = vec![microphone];
    orch.rebuild();
    (orch, route)
}
