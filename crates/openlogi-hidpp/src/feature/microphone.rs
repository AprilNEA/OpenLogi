//! Implements the polar pattern (`0x8330`), blend (`0x8350`), headphone
//! volume (`0x8360`) and microphone settings (`0x8370`) features of
//! Logitech's USB microphones.
//!
//! No public spec covers these features. The layouts here were worked out on
//! the wire from Yeti X microphones that identify as `046d:0aaf`. One of them
//! reports `0x8330`, `0x8360` and `0x8370` at version 0. Each was matched to
//! a control by moving that control on the mic and watching which value
//! changed. A Yeti X that identifies as `046d:0ad1` answers the four reads in
//! the same layouts; no write was tried on it.
//!
//! `0x8360` and `0x8370` share a field layout:
//!
//! - A read is function 2 with `[0, field]`. It answers
//!   `[0, field, kind, value]`, where `kind` is `0` for an on/off field and
//!   `2` for a level.
//! - A write is function 3 with `[0, kind, value]` and echoes those three
//!   bytes. The mic picks the field from `kind`; any other `kind` byte is
//!   refused with `InvalidArgument`.
//!
//! The Yeti GX tools document `0x8370` with mute in field 0 and gain in
//! field 1 too, but with mute `1` meaning unmuted and a different write
//! layout. On the Yeti X mute `1` means muted.
//!
//! `0x8350` holds one value and has one known function, 2. Its first request
//! byte picks the direction: `[0]` reads and answers `[0, 0, blend]`, and
//! `[1, 0, blend]` writes and answers `[1, 0, blend, 1]`. A write that leaves
//! the value out sets the blend to 0, so a caller never sends the `1` alone.

#[cfg(test)]
mod tests;

use num_enum::{IntoPrimitive, TryFromPrimitive};
use openlogi_hidpp_derive::Feature;

use crate::{feature::FeatureEndpoint, protocol::v20::Hidpp20Error};

/// The highest headphone volume the Yeti X accepts. It refuses 101 with
/// `InvalidArgument`.
pub const MAX_HEADPHONE_VOLUME: u8 = 100;

/// The highest blend, where only the computer plays. The knob of one Yeti X
/// stops at 97.
pub const MAX_BLEND: u8 = 100;

/// The highest microphone gain. The Yeti X's knob stops at 100.
pub const MAX_MIC_GAIN: u8 = 100;

/// The `kind` byte of a level field, read back and written with.
const LEVEL_KIND: u8 = 0x02;

/// The `kind` byte of an on/off field, read back and written with.
const SWITCH_KIND: u8 = 0x00;

/// The leading `0x8350` byte of a read, in the request and in its answer.
const BLEND_READ: u8 = 0;

/// The leading `0x8350` byte of a write, in the request and in its answer.
const BLEND_WRITE: u8 = 1;

/// The only `0x8360` field, which holds the volume.
const VOLUME_FIELD: u8 = 0;

/// The `0x8370` field that holds the mute switch.
const MUTE_FIELD: u8 = 0;

/// The `0x8370` field that holds the gain.
const GAIN_FIELD: u8 = 1;

/// A microphone's polar pattern: the directions it picks sound up from.
///
/// The wire values were matched to the Yeti X's pattern lights.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, TryFromPrimitive, IntoPrimitive)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[repr(u8)]
pub enum PolarPattern {
    /// Left and right capsules recorded as a stereo pair.
    Stereo = 1,
    /// The front only.
    Cardioid = 2,
    /// The front and the back.
    Bidirectional = 3,
    /// Every direction.
    Omnidirectional = 4,
}

/// Implements the polar pattern / `0x8330` feature.
#[derive(Clone, Feature)]
#[creatable(id = 0x8330, version = 0)]
pub struct PolarPatternFeature {
    /// The endpoint this feature talks to.
    endpoint: FeatureEndpoint,
}

impl PolarPatternFeature {
    /// Retrieves the active polar pattern (function 1).
    pub async fn get_pattern(&self) -> Result<PolarPattern, Hidpp20Error> {
        pattern(self.endpoint.call(1, [0; 3]).await?.extend_payload()[0])
    }

    /// Selects a polar pattern (function 2) and returns the pattern the
    /// device echoes.
    pub async fn set_pattern(&self, to_set: PolarPattern) -> Result<PolarPattern, Hidpp20Error> {
        pattern(
            self.endpoint
                .call(2, [to_set.into(), 0, 0])
                .await?
                .extend_payload()[0],
        )
    }
}

/// Implements the blend / `0x8350` feature: how much of the headphone output
/// is the microphone itself and how much is the computer's sound.
///
/// 0 plays only the microphone and [`MAX_BLEND`] only the computer.
#[derive(Clone, Feature)]
#[creatable(id = 0x8350, version = 0)]
pub struct BlendFeature {
    /// The endpoint this feature talks to.
    endpoint: FeatureEndpoint,
}

impl BlendFeature {
    /// Retrieves the blend, in the `0..=100` range.
    ///
    /// A blend above 100 is an [`Hidpp20Error::UnsupportedResponse`].
    pub async fn get_blend(&self) -> Result<u8, Hidpp20Error> {
        self.call([BLEND_READ, 0, 0]).await
    }

    /// Sets the blend and returns the blend the device echoes.
    pub async fn set_blend(&self, blend: u8) -> Result<u8, Hidpp20Error> {
        self.call([BLEND_WRITE, 0, blend]).await
    }

    /// Function 2 in the direction `request` leads with. A reply that does
    /// not echo that direction is not this call's answer.
    async fn call(&self, request: [u8; 3]) -> Result<u8, Hidpp20Error> {
        let payload = self.endpoint.call(2, request).await?.extend_payload();
        if payload[..2] != request[..2] {
            return Err(Hidpp20Error::UnsupportedResponse);
        }
        level(payload[2], MAX_BLEND)
    }
}

/// Implements the headphone volume / `0x8360` feature: the level of the
/// microphone's own headphone output.
#[derive(Clone, Feature)]
#[creatable(id = 0x8360, version = 0)]
pub struct HeadphoneVolumeFeature {
    /// The endpoint this feature talks to.
    endpoint: FeatureEndpoint,
}

impl HeadphoneVolumeFeature {
    /// Retrieves the headphone volume, in the `0..=100` range.
    ///
    /// A volume above 100 is an [`Hidpp20Error::UnsupportedResponse`].
    pub async fn get_volume(&self) -> Result<u8, Hidpp20Error> {
        let raw = read_field(&self.endpoint, VOLUME_FIELD, LEVEL_KIND).await?;
        level(raw, MAX_HEADPHONE_VOLUME)
    }

    /// Sets the headphone volume and returns the volume the device echoes.
    /// The device refuses values above 100.
    pub async fn set_volume(&self, volume: u8) -> Result<u8, Hidpp20Error> {
        let raw = write_field(&self.endpoint, LEVEL_KIND, volume).await?;
        level(raw, MAX_HEADPHONE_VOLUME)
    }
}

/// Implements the microphone settings / `0x8370` feature: mute (field 0)
/// and gain (field 1).
#[derive(Clone, Feature)]
#[creatable(id = 0x8370, version = 0)]
pub struct MicSettingsFeature {
    /// The endpoint this feature talks to.
    endpoint: FeatureEndpoint,
}

impl MicSettingsFeature {
    /// Retrieves whether the microphone is muted.
    ///
    /// Any value other than 0 or 1 is an [`Hidpp20Error::UnsupportedResponse`].
    pub async fn get_mute(&self) -> Result<bool, Hidpp20Error> {
        muted(read_field(&self.endpoint, MUTE_FIELD, SWITCH_KIND).await?)
    }

    /// Mutes or unmutes the microphone and returns the state the device
    /// echoes.
    pub async fn set_mute(&self, mute: bool) -> Result<bool, Hidpp20Error> {
        muted(write_field(&self.endpoint, SWITCH_KIND, u8::from(mute)).await?)
    }

    /// Retrieves the microphone gain, in the `0..=100` range.
    ///
    /// A gain above 100 is an [`Hidpp20Error::UnsupportedResponse`].
    pub async fn get_gain(&self) -> Result<u8, Hidpp20Error> {
        level(
            read_field(&self.endpoint, GAIN_FIELD, LEVEL_KIND).await?,
            MAX_MIC_GAIN,
        )
    }

    /// Sets the microphone gain and returns the gain the device echoes.
    pub async fn set_gain(&self, gain: u8) -> Result<u8, Hidpp20Error> {
        level(
            write_field(&self.endpoint, LEVEL_KIND, gain).await?,
            MAX_MIC_GAIN,
        )
    }
}

/// Function 2 with `[0, field]`; the value is the fourth reply byte.
///
/// The reply must carry all four bytes, echo the request, and call the field
/// `kind`: a short reply has no byte 3, a reply about another field is not
/// this field's value, and a value of another kind is not in this field's
/// range.
async fn read_field(endpoint: &FeatureEndpoint, field: u8, kind: u8) -> Result<u8, Hidpp20Error> {
    let reply = endpoint.call(2, [0, field, 0]).await?;
    let payload = reply.extend_payload();
    if reply.payload_len() < 4 || payload[..3] != [0, field, kind] {
        return Err(Hidpp20Error::UnsupportedResponse);
    }
    Ok(payload[3])
}

/// Function 3 with `[0, kind, value]`; the echoed value is the third reply
/// byte.
///
/// A reply that does not echo the request up to `value` is not this write's
/// answer. The shortest report carries all three bytes.
async fn write_field(endpoint: &FeatureEndpoint, kind: u8, value: u8) -> Result<u8, Hidpp20Error> {
    let payload = endpoint.call(3, [0, kind, value]).await?.extend_payload();
    if payload[..2] != [0, kind] {
        return Err(Hidpp20Error::UnsupportedResponse);
    }
    Ok(payload[2])
}

fn level(raw: u8, max: u8) -> Result<u8, Hidpp20Error> {
    if raw > max {
        return Err(Hidpp20Error::UnsupportedResponse);
    }
    Ok(raw)
}

fn muted(raw: u8) -> Result<bool, Hidpp20Error> {
    match raw {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Hidpp20Error::UnsupportedResponse),
    }
}

fn pattern(raw: u8) -> Result<PolarPattern, Hidpp20Error> {
    PolarPattern::try_from(raw).map_err(|_| Hidpp20Error::UnsupportedResponse)
}
