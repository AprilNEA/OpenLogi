//! Microphone wire exchanges, from the Yeti X's replies.

use std::sync::Arc;

use super::{
    BlendFeature, HeadphoneVolumeFeature, MicSettingsFeature, PolarPattern, PolarPatternFeature,
};
use crate::{
    channel::mock::{MockRawHidChannel, MockRawHidHandle, channel_with_reader},
    feature::{CreatableFeature, registry},
    nibble::U4,
    protocol::{
        DeviceIndex,
        v20::{FeatureIndex, Hidpp20Error, Message, MessageHeader},
    },
};

async fn channel() -> (Arc<crate::channel::HidppChannel>, MockRawHidHandle) {
    let (raw, handle) = MockRawHidChannel::new();
    (Arc::new(channel_with_reader(raw).await), handle)
}

fn reply(feature_index: u8, function: u8, payload: &[u8]) -> Message {
    let header = MessageHeader {
        device_index: DeviceIndex::DIRECT,
        feature_index: FeatureIndex::new(feature_index),
        function_id: U4::from_lo(function),
        software_id: U4::from_lo(1),
    };
    let mut long = [0u8; 16];
    long[..payload.len()].copy_from_slice(payload);
    Message::Long(header, long)
}

#[test]
fn registry_accepts_the_version_zero_features() {
    for id in [
        PolarPatternFeature::ID,
        BlendFeature::ID,
        HeadphoneVolumeFeature::ID,
        MicSettingsFeature::ID,
    ] {
        let versions = registry::lookup_version(id, 0).expect("known microphone feature");
        assert_eq!(versions.len(), 1);
    }
}

#[test]
fn reads_the_pattern_with_function_one() {
    futures::executor::block_on(async {
        let (channel, handle) = channel().await;
        let feature = PolarPatternFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(5));
        handle.queue_response(reply(5, 1, &[3]).into());
        assert_eq!(
            feature.get_pattern().await.unwrap(),
            PolarPattern::Bidirectional
        );
        assert_eq!(
            handle.written_reports(),
            [vec![0x10, 0xff, 5, 0x11, 0, 0, 0]]
        );
    });
}

#[test]
fn selects_the_pattern_with_function_two() {
    futures::executor::block_on(async {
        let (channel, handle) = channel().await;
        let feature = PolarPatternFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(5));
        handle.queue_response(reply(5, 2, &[4]).into());
        assert_eq!(
            feature
                .set_pattern(PolarPattern::Omnidirectional)
                .await
                .unwrap(),
            PolarPattern::Omnidirectional
        );
        assert_eq!(
            handle.written_reports(),
            [vec![0x10, 0xff, 5, 0x21, 4, 0, 0]]
        );
    });
}

#[test]
fn a_pattern_outside_one_to_four_is_refused() {
    futures::executor::block_on(async {
        let (channel, handle) = channel().await;
        let feature = PolarPatternFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(5));
        handle.queue_response(reply(5, 1, &[0]).into());
        assert!(matches!(
            feature.get_pattern().await,
            Err(Hidpp20Error::UnsupportedResponse)
        ));
    });
}

#[test]
fn reads_the_headphone_volume_from_field_zero() {
    futures::executor::block_on(async {
        let (channel, handle) = channel().await;
        let feature =
            HeadphoneVolumeFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(7));
        handle.queue_response(reply(7, 2, &[0, 0, 0x02, 0x34]).into());
        assert_eq!(feature.get_volume().await.unwrap(), 52);
        assert_eq!(
            handle.written_reports(),
            [vec![0x10, 0xff, 7, 0x21, 0, 0, 0]]
        );
    });
}

#[test]
fn writes_the_headphone_volume_with_the_level_kind() {
    futures::executor::block_on(async {
        let (channel, handle) = channel().await;
        let feature =
            HeadphoneVolumeFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(7));
        handle.queue_response(reply(7, 3, &[0, 0x02, 48]).into());
        assert_eq!(feature.set_volume(48).await.unwrap(), 48);
        assert_eq!(
            handle.written_reports(),
            [vec![0x10, 0xff, 7, 0x31, 0, 0x02, 48]]
        );
    });
}

#[test]
fn a_volume_above_one_hundred_is_refused() {
    futures::executor::block_on(async {
        let (channel, handle) = channel().await;
        let feature =
            HeadphoneVolumeFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(7));
        handle.queue_response(reply(7, 2, &[0, 0, 0x02, 101]).into());
        assert!(matches!(
            feature.get_volume().await,
            Err(Hidpp20Error::UnsupportedResponse)
        ));
    });
}

#[test]
fn reads_one_as_muted_from_field_zero() {
    futures::executor::block_on(async {
        let (channel, handle) = channel().await;
        let feature = MicSettingsFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(8));
        handle.queue_response(reply(8, 2, &[0, 0, 0, 1]).into());
        assert!(feature.get_mute().await.unwrap());
        assert_eq!(
            handle.written_reports(),
            [vec![0x10, 0xff, 8, 0x21, 0, 0, 0]]
        );
    });
}

#[test]
fn unmuting_writes_the_switch_kind_and_returns_the_echo() {
    futures::executor::block_on(async {
        let (channel, handle) = channel().await;
        let feature = MicSettingsFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(8));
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
        let (channel, handle) = channel().await;
        let feature = MicSettingsFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(8));
        handle.queue_response(reply(8, 2, &[0, 0, 0, 2]).into());
        assert!(matches!(
            feature.get_mute().await,
            Err(Hidpp20Error::UnsupportedResponse)
        ));
    });
}

#[test]
fn reads_the_gain_from_field_one() {
    futures::executor::block_on(async {
        let (channel, handle) = channel().await;
        let feature = MicSettingsFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(8));
        handle.queue_response(reply(8, 2, &[0, 1, 0x02, 0x50]).into());
        assert_eq!(feature.get_gain().await.unwrap(), 80);
        assert_eq!(
            handle.written_reports(),
            [vec![0x10, 0xff, 8, 0x21, 0, 1, 0]]
        );
    });
}

#[test]
fn writes_the_gain_with_the_level_kind() {
    futures::executor::block_on(async {
        let (channel, handle) = channel().await;
        let feature = MicSettingsFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(8));
        handle.queue_response(reply(8, 3, &[0, 0x02, 96]).into());
        assert_eq!(feature.set_gain(96).await.unwrap(), 96);
        assert_eq!(
            handle.written_reports(),
            [vec![0x10, 0xff, 8, 0x31, 0, 0x02, 96]]
        );
    });
}

fn short_reply(feature_index: u8, function: u8, payload: [u8; 3]) -> Message {
    let header = MessageHeader {
        device_index: DeviceIndex::DIRECT,
        feature_index: FeatureIndex::new(feature_index),
        function_id: U4::from_lo(function),
        software_id: U4::from_lo(1),
    };
    Message::Short(header, payload)
}

#[test]
fn a_short_read_reply_is_refused_not_read_as_zero() {
    futures::executor::block_on(async {
        let (channel, handle) = channel().await;
        let feature = MicSettingsFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(8));
        handle.queue_response(short_reply(8, 2, [0, 1, 0x02]).into());
        assert!(matches!(
            feature.get_gain().await,
            Err(Hidpp20Error::UnsupportedResponse)
        ));
    });
}

#[test]
fn a_read_reply_about_another_field_is_refused() {
    futures::executor::block_on(async {
        let (channel, handle) = channel().await;
        let feature = MicSettingsFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(8));
        // Asked for the gain (field 1), answered about mute (field 0).
        handle.queue_response(reply(8, 2, &[0, 0, 0, 1]).into());
        assert!(matches!(
            feature.get_gain().await,
            Err(Hidpp20Error::UnsupportedResponse)
        ));
    });
}

#[test]
fn a_write_reply_without_the_kind_echo_is_refused() {
    futures::executor::block_on(async {
        let (channel, handle) = channel().await;
        let feature =
            HeadphoneVolumeFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(7));
        handle.queue_response(reply(7, 3, &[0, 0, 48]).into());
        assert!(matches!(
            feature.set_volume(48).await,
            Err(Hidpp20Error::UnsupportedResponse)
        ));
    });
}

#[test]
fn a_read_reply_of_another_kind_is_refused() {
    futures::executor::block_on(async {
        let (channel, handle) = channel().await;
        let volume = HeadphoneVolumeFeature::new(
            Arc::clone(&channel),
            DeviceIndex::DIRECT,
            FeatureIndex::new(7),
        );
        let settings = MicSettingsFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(8));
        // Each value is legal for its reader; only the kind is not.
        handle.queue_response(reply(7, 2, &[0, 0, 0, 1]).into());
        assert!(matches!(
            volume.get_volume().await,
            Err(Hidpp20Error::UnsupportedResponse)
        ));
        handle.queue_response(reply(8, 2, &[0, 1, 0, 1]).into());
        assert!(matches!(
            settings.get_gain().await,
            Err(Hidpp20Error::UnsupportedResponse)
        ));
        handle.queue_response(reply(8, 2, &[0, 0, 0x02, 1]).into());
        assert!(matches!(
            settings.get_mute().await,
            Err(Hidpp20Error::UnsupportedResponse)
        ));
    });
}

#[test]
fn a_reply_that_does_not_echo_the_leading_zero_is_refused() {
    futures::executor::block_on(async {
        let (channel, handle) = channel().await;
        let feature = MicSettingsFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(8));
        handle.queue_response(reply(8, 2, &[1, 1, 0x02, 62]).into());
        assert!(matches!(
            feature.get_gain().await,
            Err(Hidpp20Error::UnsupportedResponse)
        ));
        handle.queue_response(reply(8, 3, &[1, 0x02, 62]).into());
        assert!(matches!(
            feature.set_gain(62).await,
            Err(Hidpp20Error::UnsupportedResponse)
        ));
    });
}

/// A `0x8350` call without the leading `1` is the read: the same function
/// with it would write.
#[test]
fn reads_the_blend_without_the_write_flag() {
    futures::executor::block_on(async {
        let (channel, handle) = channel().await;
        let feature = BlendFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(6));
        handle.queue_response(reply(6, 2, &[0, 0, 51, 0]).into());
        assert_eq!(feature.get_blend().await.unwrap(), 51);
        assert_eq!(
            handle.written_reports(),
            [vec![0x10, 0xff, 6, 0x21, 0, 0, 0]]
        );
    });
}

#[test]
fn writes_the_blend_with_the_write_flag() {
    futures::executor::block_on(async {
        let (channel, handle) = channel().await;
        let feature = BlendFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(6));
        handle.queue_response(reply(6, 2, &[1, 0, 30, 1]).into());
        assert_eq!(feature.set_blend(30).await.unwrap(), 30);
        assert_eq!(
            handle.written_reports(),
            [vec![0x10, 0xff, 6, 0x21, 1, 0, 30]]
        );
    });
}

#[test]
fn a_blend_reply_to_the_other_call_or_out_of_range_is_refused() {
    futures::executor::block_on(async {
        let (channel, handle) = channel().await;
        let feature = BlendFeature::new(channel, DeviceIndex::DIRECT, FeatureIndex::new(6));
        // A write's answer, a reply without the echoed zero, and 101 %.
        for answer in [[1, 0, 51, 1], [0, 1, 51, 0], [0, 0, 101, 0]] {
            handle.queue_response(reply(6, 2, &answer).into());
            assert!(
                matches!(
                    feature.get_blend().await,
                    Err(Hidpp20Error::UnsupportedResponse)
                ),
                "read answered {answer:?}"
            );
        }
        for answer in [[0, 0, 51, 0], [1, 1, 51, 1], [1, 0, 101, 1]] {
            handle.queue_response(reply(6, 2, &answer).into());
            assert!(
                matches!(
                    feature.set_blend(51).await,
                    Err(Hidpp20Error::UnsupportedResponse)
                ),
                "write answered {answer:?}"
            );
        }
    });
}
