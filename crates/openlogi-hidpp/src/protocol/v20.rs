//! Implements functionality specific to HID++2.0.

use futures::{FutureExt as _, select};
use num_enum::{IntoPrimitive, TryFromPrimitive};
use thiserror::Error;

use crate::{
    channel::{
        AbandonedReply, ChannelError, HidppChannel, HidppMessage, LONG_REPORT_LENGTH,
        SEND_RESPONSE_TIMEOUT, SHORT_REPORT_LENGTH,
    },
    nibble::{self, U4},
    protocol::DeviceIndex,
};

pub(crate) fn be16(payload: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes([payload[offset], payload[offset + 1]])
}

/// An index in a device's HID++ 2.0 feature table, not a feature ID.
///
/// The header also uses this byte for the error-response marker, so decoding
/// preserves every byte. Device feature discovery determines which indices exist.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
pub struct FeatureIndex(u8);

impl FeatureIndex {
    /// The Root feature is always at index zero (`x0000`, Overview).
    pub const ROOT: Self = Self(0);

    /// Header marker for a HID++ 2.0 error response, not an addressable feature.
    pub const ERROR: Self = Self(0xff);

    /// Wraps a feature-index byte at a protocol or discovery boundary.
    #[must_use]
    pub const fn new(index: u8) -> Self {
        Self(index)
    }

    /// Returns the wire byte.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

impl From<FeatureIndex> for u8 {
    fn from(index: FeatureIndex) -> Self {
        index.0
    }
}

/// Represents the header that every [`HidppMessage`] of HID++2.0 starts with.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct MessageHeader {
    /// The index of the device involved in the communication.
    pub device_index: DeviceIndex,

    /// The index returned from a feature enumeration request, not the feature ID.
    pub feature_index: FeatureIndex,

    /// The ID of the function involved in the communication.
    pub function_id: U4,

    /// The ID of the software communicating with the device.
    pub software_id: U4,
}

/// Represents a HID++2.0 message.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub enum Message {
    /// Represents a short HID++2.0 message with 3 bytes of payload.
    Short(MessageHeader, [u8; SHORT_REPORT_LENGTH - 4]),

    /// Represents a long HID++2.0 message with 16 bytes of payload.
    Long(MessageHeader, [u8; LONG_REPORT_LENGTH - 4]),
}

impl Message {
    /// Extracts the header of the message.
    #[must_use]
    pub fn header(&self) -> MessageHeader {
        match *self {
            Message::Short(header, _) | Message::Long(header, _) => header,
        }
    }

    /// The payload, filled up with zeroes to the longest possible payload.
    #[must_use]
    pub fn extend_payload(&self) -> [u8; LONG_REPORT_LENGTH - 4] {
        match *self {
            Message::Short(_, payload) => {
                let mut data = [0; LONG_REPORT_LENGTH - 4];
                data[..SHORT_REPORT_LENGTH - 4].copy_from_slice(&payload);
                data
            }
            Message::Long(_, payload) => payload,
        }
    }

    /// 3 in a short report, 16 in a long one. [`Self::extend_payload`] fills
    /// the rest with zeroes the device never sent.
    #[must_use]
    pub const fn payload_len(&self) -> usize {
        match self {
            Message::Short(..) => SHORT_REPORT_LENGTH - 4,
            Message::Long(..) => LONG_REPORT_LENGTH - 4,
        }
    }

    /// A HID++2.0 error response sets the feature index to `0xFF` and shifts
    /// the request's feature index and function byte one byte to the right,
    /// so an error can be attributed to its request from the header alone —
    /// also for a request written in a report width the channel cannot
    /// correlate, such as the 64-byte `0x12` lighting frame. An error code
    /// this crate does not know decodes as
    /// [`Hidpp20Error::UnsupportedResponse`].
    #[must_use]
    pub fn feature_error_for(&self, request: MessageHeader) -> Option<Hidpp20Error> {
        if !self.is_error_for(request) {
            return None;
        }
        Some(
            ErrorType::try_from(self.extend_payload()[1])
                .map_or(Hidpp20Error::UnsupportedResponse, Hidpp20Error::Feature),
        )
    }

    fn is_error_for(&self, request: MessageHeader) -> bool {
        let header = self.header();
        header.device_index == request.device_index
            && header.feature_index == FeatureIndex::ERROR
            && nibble::combine(header.function_id, header.software_id)
                == request.feature_index.get()
            && self.extend_payload()[0] == nibble::combine(request.function_id, request.software_id)
    }
}

impl From<HidppMessage> for Message {
    fn from(msg: HidppMessage) -> Self {
        match msg {
            HidppMessage::Short(payload) => {
                let [_, _, _, rest @ ..] = payload;
                Message::Short(
                    MessageHeader {
                        device_index: DeviceIndex::new(payload[0]),
                        feature_index: FeatureIndex::new(payload[1]),
                        function_id: U4::from_hi(payload[2]),
                        software_id: U4::from_lo(payload[2]),
                    },
                    rest,
                )
            }
            HidppMessage::Long(payload) => {
                let [_, _, _, rest @ ..] = payload;
                Message::Long(
                    MessageHeader {
                        device_index: DeviceIndex::new(payload[0]),
                        feature_index: FeatureIndex::new(payload[1]),
                        function_id: U4::from_hi(payload[2]),
                        software_id: U4::from_lo(payload[2]),
                    },
                    rest,
                )
            }
        }
    }
}

impl From<Message> for HidppMessage {
    fn from(msg: Message) -> Self {
        match msg {
            Message::Short(header, payload) => {
                let mut data = [0u8; SHORT_REPORT_LENGTH - 1];
                data[0] = header.device_index.get();
                data[1] = header.feature_index.get();
                data[2] = nibble::combine(header.function_id, header.software_id);
                data[3..].copy_from_slice(&payload);

                HidppMessage::Short(data)
            }
            Message::Long(header, payload) => {
                let mut data = [0u8; LONG_REPORT_LENGTH - 1];
                data[0] = header.device_index.get();
                data[1] = header.feature_index.get();
                data[2] = nibble::combine(header.function_id, header.software_id);
                data[3..].copy_from_slice(&payload);

                HidppMessage::Long(data)
            }
        }
    }
}

impl HidppChannel {
    /// Sends a message and waits for a response with a matching header.
    pub async fn send_v20(&self, msg: Message) -> Result<Message, Hidpp20Error> {
        self.send_v20_with(msg, AbandonedReply::Quarantine).await
    }

    /// [`Self::send_v20`] with a choice of [`AbandonedReply`] policy.
    pub async fn send_v20_with(
        &self,
        msg: Message,
        abandoned: AbandonedReply,
    ) -> Result<Message, Hidpp20Error> {
        let header = msg.header();
        let response = self
            .send_with(
                msg.into(),
                v20_response_predicate(header),
                SEND_RESPONSE_TIMEOUT,
                abandoned,
            )
            .await?;
        decode_v20_response(response)
    }

    /// [`Self::send_v20`] for a read whose answer is fixed for the life of the
    /// connection; see [`Self::send_fixed_read`]. An error from the device
    /// returns at once: asking again cannot change it.
    pub(crate) async fn send_v20_fixed_read(&self, msg: Message) -> Result<Message, Hidpp20Error> {
        let response = self
            .send_fixed_read(msg.into(), v20_response_predicate(msg.header()))
            .await?;
        decode_v20_response(response)
    }

    /// [`Self::send_v20_fixed_read`] for a row of a device table that several
    /// sessions walk. A directly connected device is asked for each row once
    /// per channel: whoever asks next, or meanwhile, gets the same answer.
    ///
    /// Through a receiver every read goes out. The same channel then reaches
    /// whatever device is paired to the slot, so an answer can go out of date.
    pub(crate) async fn send_v20_table_read(&self, msg: Message) -> Result<Message, Hidpp20Error> {
        let Some(row) = self.table_row(msg) else {
            return self.send_v20_fixed_read(msg).await;
        };
        let read = async {
            let mut answer = row.lock().await;
            if let Some(answer) = *answer {
                return Ok(answer);
            }
            let read = self.send_v20_fixed_read(msg).await?;
            *answer = Some(read);
            Ok(read)
        };
        // Waiting for another session's read of the row counts against the
        // same deadline as the read itself.
        select! {
            read = std::pin::pin!(read.fuse()) => read,
            () = futures_timer::Delay::new(SEND_RESPONSE_TIMEOUT).fuse() => {
                Err(ChannelError::Timeout.into())
            }
        }
    }

    /// Does not time out the native write, then waits up to
    /// [`SEND_RESPONSE_TIMEOUT`] for the matching response.
    ///
    /// `matches_payload` further filters successful responses where the feature
    /// defines echoed fields. Header-matched errors bypass this filter.
    ///
    /// The caller **must drive this future to completion**. Requester deadlines
    /// belong outside the task that owns this future; see
    /// [`HidppChannel::send_write_through`] for the transport-ordering contract.
    pub async fn send_v20_write_through(
        &self,
        msg: Message,
        matches_payload: impl Fn(&Message) -> bool + Send + 'static,
    ) -> Result<Message, Hidpp20Error> {
        self.send_v20_write_through_until(msg, matches_payload, std::future::pending())
            .await
    }

    /// Ends the response wait on `withdrawn`, but only after the native write
    /// completes. The ordinary response timeout still applies. Withdrawal
    /// returns [`ChannelError::Timeout`]; the owner must retain unfinished debt.
    pub async fn send_v20_write_through_until(
        &self,
        msg: Message,
        matches_payload: impl Fn(&Message) -> bool + Send + 'static,
        withdrawn: impl Future<Output = ()>,
    ) -> Result<Message, Hidpp20Error> {
        let matches_header = v20_response_predicate(msg.header());
        let response = self
            .send_write_through_until(
                msg.into(),
                move |raw| {
                    let response = Message::from(*raw);
                    matches_header(raw)
                        && (response.header().feature_index == FeatureIndex::ERROR
                            || matches_payload(&response))
                },
                async move {
                    let _ = futures::future::select(
                        std::pin::pin!(withdrawn),
                        std::pin::pin!(futures_timer::Delay::new(SEND_RESPONSE_TIMEOUT)),
                    )
                    .await;
                },
            )
            .await?;
        decode_v20_response(response)
    }
}

fn v20_response_predicate(
    header: MessageHeader,
) -> impl Fn(&HidppMessage) -> bool + Copy + Send + 'static {
    move |&response| {
        let response = Message::from(response);
        response.is_error_for(header) || response.header() == header
    }
}

fn decode_v20_response(response: HidppMessage) -> Result<Message, Hidpp20Error> {
    let response = Message::from(response);
    if response.header().feature_index == FeatureIndex::ERROR {
        let err = ErrorType::try_from(response.extend_payload()[1])
            .map_err(|_| Hidpp20Error::UnsupportedResponse)?;

        return Err(Hidpp20Error::Feature(err));
    }

    Ok(response)
}

/// The type of an error a HID++2.0 feature function returned.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, IntoPrimitive, TryFromPrimitive)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
#[repr(u8)]
pub enum ErrorType {
    /// No error.
    NoError = 0,
    /// Unknown error.
    Unknown = 1,
    /// Invalid argument.
    InvalidArgument = 2,
    /// Argument out of range.
    OutOfRange = 3,
    /// Hardware error.
    HwError = 4,
    /// Logitech-internal firmware error.
    LogitechInternal = 5,
    /// Invalid feature index.
    InvalidFeatureIndex = 6,
    /// Invalid function ID.
    InvalidFunctionId = 7,
    /// Device is busy.
    Busy = 8,
    /// Operation is unsupported.
    Unsupported = 9,
}

/// Represents an error that may occur when calling a HID++2.0 feature function.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Hidpp20Error {
    /// Indicates an error communicating across the HID++ channel.
    #[error("the HID++ channel returned an error")]
    Channel(#[from] ChannelError),

    /// Indicates that a HID++2.0 feature function returned an error.
    #[error("a HID++2.0 feature returned an error")]
    Feature(ErrorType),

    /// Indicates that a received response is not fully supported.
    #[error("the received response from the device is (partly) unsupported")]
    UnsupportedResponse,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> MessageHeader {
        MessageHeader {
            device_index: DeviceIndex::new(0x01),
            feature_index: FeatureIndex::new(0x07),
            function_id: U4::from_lo(0x3),
            software_id: U4::from_lo(0xa),
        }
    }

    /// A short report `[device, feature, function byte, payload..]`.
    fn short(bytes: [u8; SHORT_REPORT_LENGTH - 1]) -> Message {
        Message::from(HidppMessage::Short(bytes))
    }

    #[test]
    fn indices_preserve_each_wire_byte_in_both_report_widths() {
        for index in u8::MIN..=u8::MAX {
            for [device, feature] in [[2, index], [index, 7]] {
                let short = HidppMessage::Short([device, feature, 0x3a, 0x54, 0x87, 0x12]);
                let mut long_payload = [0x65; LONG_REPORT_LENGTH - 1];
                long_payload[..3].copy_from_slice(&[device, feature, 0x3a]);
                for raw in [short, HidppMessage::Long(long_payload)] {
                    let decoded = Message::from(raw);
                    assert_eq!(decoded.header().device_index.get(), device);
                    assert_eq!(decoded.header().feature_index.get(), feature);
                    assert_eq!(HidppMessage::from(decoded), raw);

                    let decoded = crate::protocol::v10::Message::from(raw);
                    assert_eq!(decoded.header().device_index.get(), device);
                    assert_eq!(decoded.header().sub_id, feature);
                    assert_eq!(HidppMessage::from(decoded), raw);
                }
            }
        }
        assert_eq!(FeatureIndex::ROOT.get(), 0);
        assert_eq!(FeatureIndex::ERROR.get(), 0xff);
        assert_eq!(DeviceIndex::RECEIVER.get(), 0xff);
        assert_eq!(DeviceIndex::DIRECT.get(), 0xff);
    }

    #[test]
    fn an_error_naming_the_request_is_attributed_to_it() {
        let error = short([0x01, 0xff, 0x07, 0x3a, 0x02, 0x00]);
        assert!(matches!(
            error.feature_error_for(request()),
            Some(Hidpp20Error::Feature(ErrorType::InvalidArgument))
        ));
    }

    #[test]
    fn an_error_for_another_request_is_not() {
        // Another function of the same feature, another feature, another
        // device, and the request's own success reply.
        for other in [
            [0x01, 0xff, 0x07, 0x5a, 0x02, 0x00],
            [0x01, 0xff, 0x08, 0x3a, 0x02, 0x00],
            [0x02, 0xff, 0x07, 0x3a, 0x02, 0x00],
            [0x01, 0x07, 0x3a, 0x00, 0x00, 0x00],
        ] {
            assert!(
                short(other).feature_error_for(request()).is_none(),
                "{other:02x?}"
            );
        }
    }

    #[test]
    fn an_unknown_error_code_is_an_unsupported_response() {
        let error = short([0x01, 0xff, 0x07, 0x3a, 0x7f, 0x00]);
        assert!(matches!(
            error.feature_error_for(request()),
            Some(Hidpp20Error::UnsupportedResponse)
        ));
    }
}
