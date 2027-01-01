//! Specific device feature implementations.

use std::{any::Any, sync::Arc};

use num_enum::{IntoPrimitive, TryFromPrimitive};

use crate::{
    channel::{
        AbandonedReply, HidppChannel, HidppMessage, LONG_REPORT_LENGTH, MessageListenerGuard,
        RequestSwIds,
    },
    emitter::EventEmitter,
    nibble::U4,
    protocol::{
        DeviceIndex,
        v20::{self, FeatureIndex, Hidpp20Error},
    },
};

pub mod adc_measurement;
pub mod adjustable_dpi;
pub mod backlight;
pub mod battery_status;
pub mod battery_voltage;
pub mod brightness_control;
pub mod change_host;
pub mod color_led_effects;
pub mod crown;
pub mod device_friendly_name;
pub mod device_information;
pub mod device_type_and_name;
pub mod disable_keys;
pub mod disable_keys_by_usage;
pub mod dual_platform;
pub mod equalizer;
pub mod extended_dpi;
pub mod extended_report_rate;
pub mod feature_set;
pub mod fn_inversion;
pub mod force_sensing_button;
pub mod gaming_g_keys;
pub mod gaming_m_keys;
pub mod gestures2;
pub mod haptic_feedback;
pub mod hires_wheel;
pub mod hosts_info;
pub mod illumination;
pub mod led_control;
pub mod lock_key_state;
pub mod macro_record;
pub mod mode_status;
pub mod mouse_button_spy;
pub mod mouse_pointer;
pub mod multi_platform;
pub mod onboard_profiles;
pub mod per_key_lighting;
pub mod persistent_remappable_action;
pub mod pointer_motion_scaling;
pub mod registry;
pub mod report_rate;
pub mod reprog_controls;
pub mod rgb_effects;
pub mod root;
pub mod sidetone;
pub mod smartshift;
pub mod smartshift_enhanced;
pub mod solar_dashboard;
pub mod thumbwheel;
pub mod touch_mouse_raw;
pub mod touchpad_raw_xy;
pub mod unified_battery;
pub mod vertical_scrolling;
pub mod wireless_device_status;

/// An 8-bit-per-channel RGB color shared by lighting features.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Rgb {
    /// Red channel.
    pub red: u8,
    /// Green channel.
    pub green: u8,
    /// Blue channel.
    pub blue: u8,
}

/// Selects the LED bin parameter addressed by lighting features.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, IntoPrimitive, TryFromPrimitive)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
#[repr(u8)]
pub enum LedBinIndex {
    /// Bin value: brightness.
    BinValueBrightness = 0,
    /// Bin value: color.
    BinValueColor = 1,
    /// Calibration factors.
    CalibrationFactors = 2,
    /// Brightness.
    Brightness = 3,
    /// Colorimetric X.
    ColorimetricX = 4,
    /// Colorimetric Y.
    ColorimetricY = 5,
}

/// The position of a touch surface's coordinate origin, viewed from above.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, IntoPrimitive, TryFromPrimitive)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
#[repr(u8)]
pub enum Origin {
    /// Lower-left corner.
    LowerLeft = 1,
    /// Lower-right corner.
    LowerRight = 2,
    /// Upper-left corner.
    UpperLeft = 3,
    /// Upper-right corner.
    UpperRight = 4,
}

/// Represents a concrete implementation of a HID++2.0 device feature.
pub trait Feature: Any + Send + Sync {}

/// Represents a [`Feature`] that can be instantiated automatically.
pub trait CreatableFeature: Feature {
    /// The protocol ID of the implemented feature.
    const ID: u16;

    /// The version of the feature the implementation starts to support.
    const STARTING_VERSION: u8;

    /// Creates a new instance of the feature implementation.
    fn new(chan: Arc<HidppChannel>, device_index: DeviceIndex, feature_index: FeatureIndex)
    -> Self;
}

/// Represents a [`Feature`] that emits events of type `T`.
pub trait EmittingFeature<T>: Feature {
    /// Creates a receiver notified of every new event of type `T`.
    fn listen(&self) -> async_channel::Receiver<T>;
}

/// Only what has to vary between features: [`EventSource`] owns the listener
/// registration, the [`inbound_report`] filtering, and the emitting.
pub(crate) trait DecodeEvent: Clone + Send + Sync + 'static {
    /// `None` drops the report.
    fn decode(sub_id: u8, payload: &[u8; LONG_REPORT_LENGTH - 4]) -> Option<Self>
    where
        Self: Sized;

    /// [`Self::decode`] sees a zero-extended payload, so it cannot tell a
    /// short report's missing fields from zeroes the device sent.
    fn min_payload_len(_sub_id: u8) -> usize {
        0
    }

    fn decode_message(msg: &v20::Message) -> Option<Self>
    where
        Self: Sized,
    {
        let sub_id = msg.header().function_id.to_lo();
        if msg.payload_len() < Self::min_payload_len(sub_id) {
            return None;
        }
        Self::decode(sub_id, &msg.extend_payload())
    }

    /// "Foreign" is any sender whose requests carry a software id this channel
    /// never sends (see [`RequestSwIds`]). Its response tells this channel that
    /// the client changed something; a feature decodes one only when its owner
    /// must learn of that change.
    fn decode_foreign_response(_response: &v20::Message) -> Option<Self>
    where
        Self: Sized,
    {
        None
    }
}

pub(crate) struct EventSource<E: DecodeEvent> {
    emitter: Arc<EventEmitter<E>>,

    _listener: MessageListenerGuard,
}

impl<E: DecodeEvent> EventSource<E> {
    pub(crate) fn attach(
        chan: &Arc<HidppChannel>,
        device_index: DeviceIndex,
        feature_index: FeatureIndex,
    ) -> Self {
        let emitter = Arc::new(EventEmitter::new());
        // Read once. Only `set_sw_id_policy` changes the policy, and it needs
        // `&mut HidppChannel`: a feature that decodes foreign responses keeps
        // `chan` shared in its endpoint for as long as this listener lives.
        let own = chan.request_sw_ids();

        let listener = chan.add_msg_listener_guarded({
            let emitter = Arc::clone(&emitter);

            move |raw, matched| {
                let event = match inbound_report(raw, matched, device_index, feature_index, own) {
                    Some(InboundReport::Broadcast(msg)) => E::decode_message(&msg),
                    Some(InboundReport::ForeignResponse(response)) => {
                        E::decode_foreign_response(&response)
                    }
                    None => None,
                };
                if let Some(event) = event {
                    emitter.emit(event);
                }
            }
        });

        Self {
            emitter,
            _listener: listener,
        }
    }

    pub(crate) fn listen(&self) -> async_channel::Receiver<E> {
        self.emitter.create_receiver()
    }
}

#[derive(Clone)]
pub(crate) struct FeatureEndpoint {
    chan: Arc<HidppChannel>,

    device_index: DeviceIndex,

    feature_index: FeatureIndex,
}

impl FeatureEndpoint {
    pub(crate) fn new(
        chan: Arc<HidppChannel>,
        device_index: DeviceIndex,
        feature_index: FeatureIndex,
    ) -> Self {
        Self {
            chan,
            device_index,
            feature_index,
        }
    }

    fn header(&self, function: u8) -> Result<v20::MessageHeader, Hidpp20Error> {
        Ok(v20::MessageHeader {
            device_index: self.device_index,
            feature_index: self.feature_index,
            function_id: U4::new(function)
                .ok_or(Hidpp20Error::Feature(v20::ErrorType::InvalidFunctionId))?,
            software_id: self.chan.get_sw_id(),
        })
    }

    pub(crate) async fn call(
        &self,
        function: u8,
        args: [u8; 3],
    ) -> Result<v20::Message, Hidpp20Error> {
        self.call_with(function, args, AbandonedReply::Quarantine)
            .await
    }

    pub(crate) async fn call_with_completion(
        &self,
        function: u8,
        args: [u8; 3],
        completion: crate::protocol::WriteCompletion,
    ) -> Result<v20::Message, Hidpp20Error> {
        match completion {
            crate::protocol::WriteCompletion::Bounded => self.call(function, args).await,
            crate::protocol::WriteCompletion::Drain => {
                self.call_write_through(function, args).await
            }
        }
    }

    /// Short-report call that drains its native write before the response
    /// deadline. The owner must drive it to completion after cancellation.
    /// Unlike RGB ownership commands, it does not require a payload echo.
    pub(crate) async fn call_write_through(
        &self,
        function: u8,
        args: [u8; 3],
    ) -> Result<v20::Message, Hidpp20Error> {
        self.chan
            .send_v20_write_through(v20::Message::Short(self.header(function)?, args), |_| true)
            .await
    }

    /// Only a function that reads state no write can change should pass
    /// [`AbandonedReply::AdoptIdentical`].
    pub(crate) async fn call_with(
        &self,
        function: u8,
        args: [u8; 3],
        abandoned: AbandonedReply,
    ) -> Result<v20::Message, Hidpp20Error> {
        self.chan
            .send_v20_with(v20::Message::Short(self.header(function)?, args), abandoned)
            .await
    }

    /// [`Self::call`] for a function whose answer no write can change; see
    /// [`HidppChannel::send_v20_fixed_read`].
    pub(crate) async fn read_fixed(
        &self,
        function: u8,
        args: [u8; 3],
    ) -> Result<v20::Message, Hidpp20Error> {
        self.chan
            .send_v20_fixed_read(v20::Message::Short(self.header(function)?, args))
            .await
    }

    /// [`Self::call_long`] for one row of a table that no write can change; see
    /// [`HidppChannel::send_v20_table_read`].
    pub(crate) async fn read_table_row(
        &self,
        function: u8,
        args: [u8; 16],
    ) -> Result<v20::Message, Hidpp20Error> {
        self.chan
            .send_v20_table_read(v20::Message::Long(self.header(function)?, args))
            .await
    }

    pub(crate) async fn call_long(
        &self,
        function: u8,
        args: [u8; 16],
    ) -> Result<v20::Message, Hidpp20Error> {
        self.chan
            .send_v20(v20::Message::Long(self.header(function)?, args))
            .await
    }

    /// Differing payloads (e.g. a late ownership claim during rollback) do not
    /// match.
    ///
    /// The owner must drive this future to completion; see
    /// [`HidppChannel::send_v20_write_through`].
    pub(crate) async fn call_echoed_write_through(
        &self,
        function: u8,
        args: [u8; 3],
    ) -> Result<v20::Message, Hidpp20Error> {
        self.chan
            .send_v20_write_through(
                v20::Message::Short(self.header(function)?, args),
                move |response| response.extend_payload()[..3] == args,
            )
            .await
    }

    /// The owner must drive this future to completion; see
    /// [`HidppChannel::send_v20_write_through`].
    pub(crate) async fn call_long_write_through(
        &self,
        function: u8,
        args: [u8; 16],
    ) -> Result<v20::Message, Hidpp20Error> {
        self.call_long_write_through_until(function, args, std::future::pending())
            .await
    }

    pub(crate) async fn call_long_write_through_until(
        &self,
        function: u8,
        args: [u8; 16],
        withdrawn: impl Future<Output = ()>,
    ) -> Result<v20::Message, Hidpp20Error> {
        self.chan
            .send_v20_write_through_until(
                v20::Message::Long(self.header(function)?, args),
                |_| true,
                withdrawn,
            )
            .await
    }

    /// For the rare function whose side effect (e.g. a host switch that resets
    /// the device) prevents a response from ever arriving.
    pub(crate) async fn notify(&self, function: u8, args: [u8; 3]) -> Result<(), Hidpp20Error> {
        self.chan
            .send_and_forget(v20::Message::Short(self.header(function)?, args).into())
            .await?;
        Ok(())
    }
}

/// Both variants carry the whole message, so the caller still knows how many
/// payload bytes it carried on the wire.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum InboundReport {
    /// Software id `0`. The function id is the event's sub-id.
    Broadcast(v20::Message),
    /// A nonzero software id that the channel's own requests never carry.
    ForeignResponse(v20::Message),
}

/// A response with an id in `own` can answer one of this channel's own
/// requests even when nothing matched it — late, or abandoned — so it is
/// dropped. Sub-id dispatch is left to the caller, so a multi-event feature
/// filters its sub-ids explicitly rather than folding the check into the
/// header guard.
pub(crate) fn inbound_report(
    raw: HidppMessage,
    matched: bool,
    device_index: DeviceIndex,
    feature_index: FeatureIndex,
    own: RequestSwIds,
) -> Option<InboundReport> {
    if matched {
        return None;
    }

    let msg = v20::Message::from(raw);
    let header = msg.header();
    if header.device_index != device_index || header.feature_index != feature_index {
        return None;
    }
    if header.software_id.to_lo() == 0 {
        Some(InboundReport::Broadcast(msg))
    } else if own.contains(header.software_id) {
        None
    } else {
        Some(InboundReport::ForeignResponse(msg))
    }
}

/// Takes the chunks already joined: a multi-byte UTF-8 character can straddle
/// two of them, so decoding each chunk on its own would reject a valid name.
pub(crate) fn decode_chunked_name(bytes: Vec<u8>) -> Result<String, Hidpp20Error> {
    let string = String::from_utf8(bytes).map_err(|_| Hidpp20Error::UnsupportedResponse)?;
    Ok(string.trim_end_matches(char::from(0)).to_string())
}

bitflags::bitflags! {
    /// A bitfield describing some properties of a feature.
    ///
    /// Documentation is taken from <https://drive.google.com/file/d/1ULmw9uJL8b8iwwUo5xjSS9F5Zvno-86y/view>.
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
    #[cfg_attr(feature = "serde", derive(serde::Serialize))]
    pub struct FeatureType: u8 {
        /// Replaced by a newer feature, but advertised in order for older SWs to
        /// still be able to support it.
        const OBSOLETE = 1 << 7;

        /// Should not be known/managed/used by end user configuration SW. The host
        /// should ignore this type of features.
        const HIDDEN = 1 << 6;

        /// A hidden feature that has been disabled for user software. Used for
        /// internal testing and manufacturing.
        const ENGINEERING = 1 << 5;

        /// A manufacturing feature that can be permanently deactivated. It is
        /// usually also hidden and engineering.
        ///
        /// This flag was added in feature version 2 and is never set by older
        /// versions.
        const MANUFACTURING_DEACTIVATABLE = 1 << 4;

        /// A compliance feature that can be permanently deactivated. It is
        /// usually also hidden and engineering.
        ///
        /// This flag was added in feature version 2 and is never set by older
        /// versions.
        const COMPLIANCE_DEACTIVATABLE = 1 << 3;
    }
}

impl FeatureType {
    /// The HID++ feature-type contract requires host software to ignore hidden
    /// and engineering features. Other flags, including obsolete, do not make a
    /// feature unavailable to existing user software.
    #[must_use]
    pub const fn is_end_user_configurable(self) -> bool {
        !self.contains(Self::HIDDEN) && !self.contains(Self::ENGINEERING)
    }
}

#[cfg(test)]
mod tests {
    use super::{DecodeEvent, FeatureType, InboundReport, inbound_report};
    use crate::{
        channel::{HidppMessage, RequestSwIds, SwIdPolicy},
        nibble::U4,
        protocol::{
            DeviceIndex,
            v20::{FeatureIndex, Message, MessageHeader},
        },
    };

    /// The default policy's set: id `1` only.
    fn own() -> RequestSwIds {
        SwIdPolicy::default().request_sw_ids()
    }

    #[test]
    fn hidden_and_engineering_features_are_not_end_user_configurable() {
        for typ in [FeatureType::HIDDEN, FeatureType::ENGINEERING] {
            assert!(!typ.is_end_user_configurable(), "{typ:?}");
        }
        assert!(FeatureType::OBSOLETE.is_end_user_configurable());
    }

    fn header(device_index: u8, feature_index: u8, function: u8, software: u8) -> MessageHeader {
        MessageHeader {
            device_index: DeviceIndex::new(device_index),
            feature_index: FeatureIndex::new(feature_index),
            function_id: U4::from_lo(function),
            software_id: U4::from_lo(software),
        }
    }

    fn message(device_index: u8, feature_index: u8, function: u8, software: u8) -> Message {
        Message::Long(
            header(device_index, feature_index, function, software),
            [0xab; 16],
        )
    }

    fn report(device_index: u8, feature_index: u8, function: u8, software: u8) -> HidppMessage {
        message(device_index, feature_index, function, software).into()
    }

    #[test]
    fn accepts_matching_broadcast_and_returns_sub_id() {
        let Some(InboundReport::Broadcast(msg)) = inbound_report(
            report(2, 5, 1, 0),
            false,
            DeviceIndex::new(2),
            FeatureIndex::new(5),
            own(),
        ) else {
            panic!("broadcast should pass");
        };
        assert_eq!(msg.header().function_id.to_lo(), 1);
        assert_eq!(msg.extend_payload(), [0xab; 16]);
    }

    #[test]
    fn rejects_request_matched_report() {
        // A report already matched to an outgoing request is a response, not an
        // event, whatever software id it carries.
        assert!(
            inbound_report(
                report(2, 5, 0, 0),
                true,
                DeviceIndex::new(2),
                FeatureIndex::new(5),
                own()
            )
            .is_none()
        );
        assert!(
            inbound_report(
                report(2, 5, 3, 9),
                true,
                DeviceIndex::new(2),
                FeatureIndex::new(5),
                own()
            )
            .is_none()
        );
    }

    #[test]
    fn rejects_other_device_or_feature() {
        for software in [0, 9] {
            assert!(
                inbound_report(
                    report(9, 5, 3, software),
                    false,
                    DeviceIndex::new(2),
                    FeatureIndex::new(5),
                    own()
                )
                .is_none()
            );
            assert!(
                inbound_report(
                    report(2, 9, 3, software),
                    false,
                    DeviceIndex::new(2),
                    FeatureIndex::new(5),
                    own()
                )
                .is_none()
            );
        }
    }

    #[test]
    fn gates_on_software_id_only_not_sub_id() {
        // Only the software id tells a broadcast from a response: a nonzero
        // function id is a valid event sub-id the caller dispatches on and
        // must still pass as a broadcast.
        assert!(matches!(
            inbound_report(
                report(2, 5, 7, 0),
                false,
                DeviceIndex::new(2),
                FeatureIndex::new(5),
                own()
            ),
            Some(InboundReport::Broadcast(..))
        ));
    }

    #[test]
    fn drops_an_unmatched_response_this_channel_may_have_asked_for() {
        // A late or abandoned reply to this channel's own request matches
        // nothing, but it reports no change made by anyone else.
        assert!(
            inbound_report(
                report(2, 5, 3, 1),
                false,
                DeviceIndex::new(2),
                FeatureIndex::new(5),
                own()
            )
            .is_none()
        );
    }

    #[test]
    fn keeps_another_clients_response_whole() {
        for software in [2, 9, 15] {
            assert_eq!(
                inbound_report(
                    report(2, 5, 3, software),
                    false,
                    DeviceIndex::new(2),
                    FeatureIndex::new(5),
                    own()
                ),
                Some(InboundReport::ForeignResponse(message(2, 5, 3, software))),
                "software id {software}"
            );
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Probe(u8, u8);

    impl DecodeEvent for Probe {
        fn decode(sub_id: u8, payload: &[u8; 16]) -> Option<Self> {
            Some(Self(sub_id, payload[0]))
        }

        fn min_payload_len(sub_id: u8) -> usize {
            if sub_id == 1 { 4 } else { 0 }
        }
    }

    #[test]
    fn decode_message_drops_a_wire_payload_below_the_minimum() {
        // A short report carries 3 payload bytes: below sub-id 1's minimum,
        // enough for sub-id 0, which has none.
        let short = |function| Message::Short(header(2, 5, function, 0), [7, 8, 9]);
        assert_eq!(Probe::decode_message(&short(1)), None);
        assert_eq!(Probe::decode_message(&short(0)), Some(Probe(0, 7)));
        let long = Message::Long(header(2, 5, 1, 0), [7; 16]);
        assert_eq!(Probe::decode_message(&long), Some(Probe(1, 7)));
    }
}
