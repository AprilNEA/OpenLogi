//! Microphone wire exchanges, from the Yeti X's replies.

use std::sync::Arc;

use super::{MicGainFeature, MicSettingsFeature};
use crate::{
    channel::mock::{MockRawHidChannel, MockRawHidHandle, channel_with_reader},
    feature::{CreatableFeature, registry},
    nibble::U4,
    protocol::v20::{Hidpp20Error, Message, MessageHeader},
};

async fn gain_feature() -> (MicGainFeature, MockRawHidHandle) {
    let (raw, handle) = MockRawHidChannel::new();
    let channel = Arc::new(channel_with_reader(raw).await);
    (MicGainFeature::new(channel, 0xff, 7), handle)
}

async fn settings_feature() -> (MicSettingsFeature, MockRawHidHandle) {
    let (raw, handle) = MockRawHidChannel::new();
    let channel = Arc::new(channel_with_reader(raw).await);
    (MicSettingsFeature::new(channel, 0xff, 8), handle)
}

fn reply(feature_index: u8, function: u8, payload: &[u8]) -> Message {
    let header = MessageHeader {
        device_index: 0xff,
        feature_index,
        function_id: U4::from_lo(function),
        software_id: U4::from_lo(1),
    };
    let mut long = [0u8; 16];
    long[..payload.len()].copy_from_slice(payload);
    Message::Long(header, long)
}

#[test]
fn registry_accepts_both_version_zero_features() {
    for id in [MicGainFeature::ID, MicSettingsFeature::ID] {
        let versions = registry::lookup_version(id, 0).expect("known microphone feature");
        assert_eq!(versions.len(), 1);
    }
}

#[test]
fn reads_the_gain_from_the_fourth_byte() {
    futures::executor::block_on(async {
        let (feature, handle) = gain_feature().await;
        handle.queue_response(reply(7, 2, &[0, 0, 0x02, 0x34]).into());
        assert_eq!(feature.get_gain().await.unwrap(), 52);
        assert_eq!(
            handle.written_reports(),
            [vec![0x10, 0xff, 7, 0x21, 0, 0, 0]]
        );
    });
}

#[test]
fn writes_the_gain_with_its_kind_byte_and_returns_the_echo() {
    futures::executor::block_on(async {
        let (feature, handle) = gain_feature().await;
        handle.queue_response(reply(7, 3, &[0, 0x02, 48]).into());
        assert_eq!(feature.set_gain(48).await.unwrap(), 48);
        assert_eq!(
            handle.written_reports(),
            [vec![0x10, 0xff, 7, 0x31, 0, 0x02, 48]]
        );
    });
}

#[test]
fn a_gain_above_one_hundred_is_refused() {
    futures::executor::block_on(async {
        let (feature, handle) = gain_feature().await;
        handle.queue_response(reply(7, 2, &[0, 0, 0x02, 101]).into());
        assert!(matches!(
            feature.get_gain().await,
            Err(Hidpp20Error::UnsupportedResponse)
        ));
    });
}

#[test]
fn reads_one_as_muted() {
    futures::executor::block_on(async {
        let (feature, handle) = settings_feature().await;
        handle.queue_response(reply(8, 2, &[0, 0, 0, 1]).into());
        assert!(feature.get_mute().await.unwrap());
        assert_eq!(
            handle.written_reports(),
            [vec![0x10, 0xff, 8, 0x21, 0, 0, 0]]
        );
    });
}

#[test]
fn unmuting_writes_zero_and_returns_the_echo() {
    futures::executor::block_on(async {
        let (feature, handle) = settings_feature().await;
        handle.queue_response(reply(8, 3, &[0, 0, 0]).into());
        assert!(!feature.set_mute(false).await.unwrap());
        assert_eq!(
            handle.written_reports(),
            [vec![0x10, 0xff, 8, 0x31, 0, 0, 0]]
        );
    });
}

#[test]
fn a_mute_value_other_than_zero_or_one_is_refused() {
    futures::executor::block_on(async {
        let (feature, handle) = settings_feature().await;
        handle.queue_response(reply(8, 2, &[0, 0, 0, 2]).into());
        assert!(matches!(
            feature.get_mute().await,
            Err(Hidpp20Error::UnsupportedResponse)
        ));
    });
}
