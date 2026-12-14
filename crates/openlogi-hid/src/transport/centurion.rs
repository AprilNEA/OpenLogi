//! HID++ reports framed for a Centurion headset receiver, and back.
//!
//! The frame layout is in [`openlogi_device_registry::centurion`]. Both host
//! transports go through [`CenturionBridge`], so the framing and the headset's
//! dialect have one owner.

use std::sync::atomic::{AtomicU16, Ordering};

use hidpp::channel::{
    LONG_REPORT_ID, LONG_REPORT_LENGTH, SHORT_REPORT_ID, SHORT_REPORT_LENGTH, VERY_LONG_REPORT_ID,
    VERY_LONG_REPORT_LENGTH,
};
use hidpp::protocol::{v10, v20};
use openlogi_device_registry::centurion::{
    CENTURION_BRIDGE_INDEX, CENTURION_HEADSET_INDEX, CENTURION_RECEIVER_INDEX,
    CenturionHeadsetDescriptor,
};

/// The size of one Centurion report, report ID included.
pub(super) const FRAME_LEN: usize = 64;

/// Bridge function 1 (send a sub-message), with the software ID this host
/// sends on the bridge.
const BRIDGE_SEND: u8 = 0x1d;

/// The HID++ 2.0 error feature index.
const ERROR_FEATURE: u8 = 0xff;

/// A Centurion root's answer to `getFeature` for a feature it lacks: HID++
/// error 5, where HID++ answers index 0.
const UNKNOWN_FEATURE_ERROR: u8 = v20::ErrorType::LogitechInternal as u8;

/// Bridge function 1 as the receiver reports it: an acknowledgement of a
/// send (non-zero software ID) or the headset's reply (software ID 0).
const BRIDGE_MESSAGE_FUNCTION: u8 = 0x10;

/// The headset's FeatureSet index, measured on the PRO X 2 and the G522.
const FEATURE_SET_INDEX: u8 = 0x01;

/// The Centurion bridge to a headset: frames each request and turns each
/// reply back into HID++.
///
/// It remembers the last request it bridged, because the receiver answers a
/// request it could not deliver (the headset is off) with an error from the
/// bridge itself that does not say which request failed.
#[derive(Debug, Default)]
pub(super) struct CenturionBridge {
    /// The feature index and function byte of the last bridged request.
    pending: AtomicU16,
}

impl CenturionBridge {
    /// Frame `report` for the receiver and remember it if it is bridged.
    pub(super) fn wrap(
        &self,
        headset: &CenturionHeadsetDescriptor,
        report: &[u8],
    ) -> Result<[u8; FRAME_LEN], &'static str> {
        let frame = wrap(headset, report)?;
        if let [_, CENTURION_HEADSET_INDEX, index, function, ..] = *report {
            self.pending
                .store(u16::from_be_bytes([index, function]), Ordering::Relaxed);
        }
        Ok(frame)
    }

    /// Translate one frame into a HID++ report in `out`, returning its
    /// length; `None` when the frame carries nothing for HID++.
    ///
    /// A receiver error naming the bridge (measured on a PRO X 2: `FF 03 1D
    /// 0B` while the headset is off) says the pending request never reached
    /// the headset, without naming it. It is answered for the pending request
    /// in the form that request recognises:
    ///
    /// - the protocol ping (root, function 1) gets the HID++ 1.0 resource
    ///   error a receiver gives for a paired device it cannot reach;
    /// - any other request gets HID++ 2.0 `LogitechInternal`, which headset
    ///   dongles answer for a headset that is off (see `AdcMeasurement`).
    ///
    /// Either way it fails at once instead of waiting out its timeout. With
    /// requests overlapping, the error goes to the latest one.
    pub(super) fn unwrap(
        &self,
        headset: &CenturionHeadsetDescriptor,
        frame: &[u8],
        out: &mut [u8],
    ) -> Option<usize> {
        let len = unwrap(headset, frame, out)?;
        if out[1] == CENTURION_HEADSET_INDEX {
            return Some(normalize_headset_reply(out, len));
        }
        let [_, _, ERROR_FEATURE, CENTURION_BRIDGE_INDEX, BRIDGE_SEND, ..] = *out else {
            return Some(len);
        };
        let [index, function] = self.pending.load(Ordering::Relaxed).to_be_bytes();
        let is_ping = index == 0x00 && function >> 4 == 1;
        if is_ping {
            out[..7].copy_from_slice(&[
                SHORT_REPORT_ID,
                CENTURION_HEADSET_INDEX,
                v10::MessageType::Error as u8,
                index,
                function,
                v10::ErrorType::ResourceError as u8,
                0x00,
            ]);
            out[7..len].fill(0);
            return Some(SHORT_REPORT_LENGTH);
        }
        out[1..6].copy_from_slice(&[
            CENTURION_HEADSET_INDEX,
            ERROR_FEATURE,
            index,
            function,
            v20::ErrorType::LogitechInternal as u8,
        ]);
        out[6..len].fill(0);
        Some(len)
    }
}

/// Rewrite the headset's Centurion dialect of FeatureSet into HID++ 2.0, in
/// a reply unwrapped into `out` (`len` bytes). Both differences were measured
/// on a PRO X 2 and a G522; no spec covers them.
///
/// - `getCount` (function 0) counts the root too, one more than HID++ 2.0,
///   whose count excludes it.
/// - `getFeatureId` (function 1) answers with an entry count and then every
///   entry from the requested index on, four bytes each, where HID++ 2.0
///   answers with the requested entry alone. The list is wider than a long
///   report, so it arrives as a very-long one and leaves as a long one.
fn normalize_headset_reply(out: &mut [u8], len: usize) -> usize {
    match out[..len] {
        [_, _, FEATURE_SET_INDEX, function, ref mut count, ..] if function >> 4 == 0 => {
            *count = count.saturating_sub(1);
            len
        }
        [_, _, FEATURE_SET_INDEX, function, ref mut params @ ..]
            if function >> 4 == 1 && params.len() > 4 =>
        {
            params.copy_within(1..5, 0);
            params[4..].fill(0);
            out[0] = LONG_REPORT_ID;
            LONG_REPORT_LENGTH
        }
        _ => len,
    }
}

/// Wrap one HID++ report (`report id, device index, feature index,
/// function|software id, params`) in a Centurion frame. A request to
/// [`CENTURION_HEADSET_INDEX`] is bridged; any other goes to the receiver.
///
/// A very-long report is wider than a frame has room for: its trailing
/// padding is dropped, and only a report whose bytes do not fit is refused.
fn wrap(
    headset: &CenturionHeadsetDescriptor,
    report: &[u8],
) -> Result<[u8; FRAME_LEN], &'static str> {
    let device_index = report.get(1).copied().unwrap_or_default();
    let mut message = report.get(2..).unwrap_or_default();
    let bridged = device_index == CENTURION_HEADSET_INDEX;
    // Prefix, length and flags, then the bridge header when bridged.
    let room = FRAME_LEN - headset.frame_prefix.len() - 2 - if bridged { 5 } else { 0 };
    if report.first() == Some(&VERY_LONG_REPORT_ID) && message.len() > room {
        let (kept, padding) = message.split_at(room);
        if padding.iter().any(|&byte| byte != 0) {
            return Err("Centurion frame exceeds report size");
        }
        message = kept;
    }

    let mut payload = [0_u8; FRAME_LEN];
    let payload_len = if bridged {
        // The sub-message: sub-device 0, then the HID++ message itself.
        let sub_len = 1 + message.len();
        let [sub_hi, sub_lo] = u16::try_from(sub_len)
            .map_err(|_| "Centurion sub-message too long")?
            .to_be_bytes();
        let total = 5 + message.len();
        let dst = payload
            .get_mut(..total)
            .ok_or("Centurion frame exceeds report size")?;
        dst[..5].copy_from_slice(&[
            CENTURION_BRIDGE_INDEX,
            BRIDGE_SEND,
            sub_hi & 0x0f,
            sub_lo,
            0,
        ]);
        dst[5..].copy_from_slice(message);
        total
    } else {
        payload
            .get_mut(..message.len())
            .ok_or("Centurion frame exceeds report size")?
            .copy_from_slice(message);
        message.len()
    };

    let prefix = headset.frame_prefix;
    // Prefix, length, flags, payload.
    if prefix.len() + 2 + payload_len > FRAME_LEN {
        return Err("Centurion frame exceeds report size");
    }
    let mut frame = [0_u8; FRAME_LEN];
    frame[..prefix.len()].copy_from_slice(prefix);
    frame[prefix.len()] =
        u8::try_from(payload_len + 1).map_err(|_| "Centurion frame exceeds report size")?;
    frame[prefix.len() + 2..prefix.len() + 2 + payload_len]
        .copy_from_slice(&payload[..payload_len]);
    Ok(frame)
}

/// Translate one frame read from the receiver into a HID++ report in `out`,
/// returning its length; `None` when the frame carries nothing for HID++:
/// another collection's report, a continuation, or the bridge's
/// acknowledgement of a send. A message too long for a long report — the
/// G522's playback equalizer — becomes a very-long report.
fn unwrap(headset: &CenturionHeadsetDescriptor, frame: &[u8], out: &mut [u8]) -> Option<usize> {
    let prefix = headset.frame_prefix;
    let rest = frame.strip_prefix(prefix)?;
    let (&length, rest) = rest.split_first()?;
    let (&flags, rest) = rest.split_first()?;
    // Bits 1.. number the fragment; only the first carries a HID++ header.
    if flags >> 1 != 0 {
        return None;
    }
    let payload = rest.get(..usize::from(length).saturating_sub(1).min(rest.len()))?;

    let from_bridge = payload.first() == Some(&CENTURION_BRIDGE_INDEX)
        && payload
            .get(1)
            .is_some_and(|function| function & 0xf0 == BRIDGE_MESSAGE_FUNCTION);
    if from_bridge && payload[1] & 0x0f != 0 {
        return None;
    }
    // A bridged reply is `bridge, function, length (2), sub-device, message`;
    // anything else is the receiver's own.
    let (device_index, message) = if from_bridge && payload.len() >= 7 {
        (CENTURION_HEADSET_INDEX, &payload[5..])
    } else {
        (CENTURION_RECEIVER_INDEX, payload)
    };

    let (report_id, report_len) = if message.len() > LONG_REPORT_LENGTH - 2 {
        (VERY_LONG_REPORT_ID, VERY_LONG_REPORT_LENGTH)
    } else {
        (LONG_REPORT_ID, LONG_REPORT_LENGTH)
    };
    let out = out.get_mut(..report_len)?;
    out.fill(0);
    out[0] = report_id;
    out[1] = device_index;
    // `0xff, feature index, function|software id, error`: a root getFeature
    // (index 0, function 0) the root refused is HID++'s "not present", which
    // lets a caller fall back to another feature.
    if let [0xff, 0x00, function, UNKNOWN_FEATURE_ERROR, ..] = *message
        && function >> 4 == 0
    {
        out[3] = function;
        return Some(report_len);
    }
    let copied = message.len().min(report_len - 2);
    out[2..2 + copied].copy_from_slice(&message[..copied]);
    Some(report_len)
}

#[cfg(test)]
mod tests {
    use openlogi_device_registry::LOGITECH_VENDOR_ID;
    use openlogi_device_registry::centurion::{CenturionHeadsetDescriptor, find_centurion_headset};

    use super::{CenturionBridge, FRAME_LEN, unwrap, wrap};

    fn g522() -> &'static CenturionHeadsetDescriptor {
        find_centurion_headset(LOGITECH_VENDOR_ID, 0x0b18).expect("G522")
    }

    fn pro_x_2() -> &'static CenturionHeadsetDescriptor {
        find_centurion_headset(LOGITECH_VENDOR_ID, 0x0af7).expect("PRO X 2")
    }

    fn frame(bytes: &[u8]) -> [u8; FRAME_LEN] {
        let mut frame = [0; FRAME_LEN];
        frame[..bytes.len()].copy_from_slice(bytes);
        frame
    }

    fn long(bytes: &[u8]) -> [u8; 20] {
        let mut report = [0; 20];
        report[..bytes.len()].copy_from_slice(bytes);
        report
    }

    #[test]
    fn g522_bridges_its_root_to_the_headset() {
        // Root.getFeature(0x0104), as a long report padded to 16 params.
        let request = long(&[0x11, 0xff, 0x00, 0x0a, 0x01, 0x04]);
        let mut expected = vec![0x50, 0x23, 0x18, 0x00, 0x03, 0x1d, 0x00, 0x13, 0x00];
        expected.extend_from_slice(&request[2..]);
        assert_eq!(wrap(g522(), &request).unwrap(), frame(&expected));
    }

    #[test]
    fn pro_x_2_bridges_its_root_to_the_headset() {
        // Measured in #1285: a root lookup sent to the receiver reaches the
        // receiver's own table, so it is bridged like any headset request.
        let request = long(&[0x11, 0xff, 0x00, 0x0a, 0x01, 0x04]);
        let mut expected = vec![0x51, 0x18, 0x00, 0x03, 0x1d, 0x00, 0x13, 0x00];
        expected.extend_from_slice(&request[2..]);
        assert_eq!(wrap(pro_x_2(), &request).unwrap(), frame(&expected));
    }

    #[test]
    fn g522_sends_other_indexes_to_the_receiver() {
        // Bridge status, addressed to the receiver.
        let request = long(&[0x11, 0x00, 0x03, 0x0a]);
        let mut expected = vec![0x50, 0x23, 0x13, 0x00];
        expected.extend_from_slice(&request[2..]);
        assert_eq!(wrap(g522(), &request).unwrap(), frame(&expected));

        // A G522 whose headset is in Bluetooth mode answers that none is linked.
        let reply = frame(&[
            0x50, 0x23, 0x08, 0x00, 0x03, 0x0a, 0x03, 0xe8, 0x00, 0x00, 0x01,
        ]);
        let mut out = [0; FRAME_LEN];
        assert_eq!(unwrap(g522(), &reply, &mut out), Some(20));
        assert_eq!(
            out[..20],
            long(&[0x11, 0x00, 0x03, 0x0a, 0x03, 0xe8, 0x00, 0x00, 0x01])
        );
    }

    #[test]
    fn a_bridged_reply_becomes_the_headsets_hidpp_reply() {
        // Captured from a G522: Root.getFeature(0x0604) -> index 13, version 2.
        let reply = frame(&[
            0x50, 0x23, 0x0b, 0x00, 0x03, 0x10, 0x00, 0x06, 0x00, 0x00, 0x0a, 0x0d, 0x00, 0x02,
        ]);
        let mut out = [0; FRAME_LEN];
        assert_eq!(unwrap(g522(), &reply, &mut out), Some(20));
        assert_eq!(out[..20], long(&[0x11, 0xff, 0x00, 0x0a, 0x0d, 0x00, 0x02]));
    }

    #[test]
    fn a_refused_root_lookup_reads_as_not_present() {
        // Captured from a G522: Root.getFeature(0x8300) -> error 5.
        let reply = frame(&[
            0x50, 0x23, 0x0a, 0x00, 0x03, 0x10, 0x00, 0x05, 0x00, 0xff, 0x00, 0x0a, 0x05,
        ]);
        let mut out = [0; FRAME_LEN];
        assert_eq!(unwrap(g522(), &reply, &mut out), Some(20));
        assert_eq!(out[..20], long(&[0x11, 0xff, 0x00, 0x0a, 0x00]));
    }

    #[test]
    fn other_errors_stay_errors() {
        // Error 2 (InvalidArgument) from the feature at index 13.
        let reply = frame(&[
            0x50, 0x23, 0x0a, 0x00, 0x03, 0x10, 0x00, 0x05, 0x00, 0xff, 0x0d, 0x1a, 0x02,
        ]);
        let mut out = [0; FRAME_LEN];
        assert_eq!(unwrap(g522(), &reply, &mut out), Some(20));
        assert_eq!(out[..20], long(&[0x11, 0xff, 0xff, 0x0d, 0x1a, 0x02]));
    }

    #[test]
    fn acknowledgements_continuations_and_other_reports_are_skipped() {
        let mut out = [0; FRAME_LEN];
        let ack = frame(&[0x50, 0x23, 0x03, 0x00, 0x03, 0x11]);
        assert_eq!(unwrap(g522(), &ack, &mut out), None);
        let continuation = frame(&[0x50, 0x23, 0x05, 0x02, 0x06, 0x23, 0x00, 0x01]);
        assert_eq!(unwrap(g522(), &continuation, &mut out), None);
        let other = frame(&[0x51, 0x05, 0x00, 0x03, 0x10]);
        assert_eq!(unwrap(g522(), &other, &mut out), None);
    }

    #[test]
    fn the_first_fragment_of_a_long_reply_still_answers() {
        // Flags 0x01: more fragments follow; the header is in this one.
        let reply = frame(&[
            0x50, 0x23, 0x0b, 0x01, 0x03, 0x10, 0x00, 0x7c, 0x00, 0x01, 0x1a, 0x1e, 0x00, 0x00,
        ]);
        let mut out = [0; FRAME_LEN];
        assert_eq!(unwrap(g522(), &reply, &mut out), Some(20));
        assert_eq!(out[2..4], [0x01, 0x1a]);
    }

    #[test]
    fn an_unsolicited_headset_event_is_forwarded() {
        // Captured from a G522: a 0x0104 battery event at index 5, 60 %.
        let event = frame(&[
            0x50, 0x23, 0x0b, 0x00, 0x03, 0x10, 0x00, 0x06, 0x00, 0x05, 0x00, 0x3c, 0x3c, 0x00,
        ]);
        let mut out = [0; FRAME_LEN];
        assert_eq!(unwrap(g522(), &event, &mut out), Some(20));
        assert_eq!(out[..6], [0x11, 0xff, 0x05, 0x00, 0x3c, 0x3c]);
    }

    /// A bridged G522 reply carrying `message` (index, function, params).
    fn bridged(message: &[u8]) -> [u8; FRAME_LEN] {
        let mut bytes = vec![0x50, 0x23, 0, 0x00, 0x03, 0x10, 0x00];
        bytes.push(u8::try_from(message.len() + 1).unwrap());
        bytes.push(0x00);
        bytes.extend_from_slice(message);
        bytes[2] = u8::try_from(bytes.len() - 3).unwrap();
        frame(&bytes)
    }

    #[test]
    fn the_feature_set_count_excludes_the_root() {
        // Captured from a G522: getCount answers 0x1e for 29 features and the root.
        let bridge = CenturionBridge::default();
        let mut out = [0; FRAME_LEN];
        let reply = bridged(&[0x01, 0x0a, 0x1e]);
        assert_eq!(bridge.unwrap(g522(), &reply, &mut out), Some(20));
        assert_eq!(out[..5], [0x11, 0xff, 0x01, 0x0a, 0x1d]);
    }

    #[test]
    fn a_feature_set_entry_list_reads_as_its_first_entry() {
        // Captured from a G522: getFeatureId(4) answers 26 entries from index 4
        // on, starting with 0x010a at version 6.
        let bridge = CenturionBridge::default();
        let mut out = [0; FRAME_LEN];
        let reply = bridged(&[
            0x01, 0x1a, 0x1a, 0x01, 0x0a, 0x00, 0x06, 0x01, 0x04, 0x00, 0x03, 0x09, 0x00, 0x10,
            0x01, 0x09, 0x03, 0x10, 0x01, 0x09, 0x04, 0x10, 0x01, 0x09, 0x05, 0x10, 0x01,
        ]);
        // Wider than a long report, yet answered as one.
        assert_eq!(bridge.unwrap(g522(), &reply, &mut out), Some(20));
        assert_eq!(
            out[..20],
            long(&[0x11, 0xff, 0x01, 0x1a, 0x01, 0x0a, 0x00, 0x06])
        );
    }

    /// The receiver's own error for a request it could not bridge, measured
    /// on a PRO X 2 while the headset is off.
    fn bridge_error() -> [u8; FRAME_LEN] {
        frame(&[0x51, 0x05, 0x00, 0xff, 0x03, 0x1d, 0x0b])
    }

    #[test]
    fn an_undeliverable_ping_fails_as_an_unreachable_device() {
        let bridge = CenturionBridge::default();
        // The protocol ping: root (0x00), function 1, software id 0xa.
        bridge
            .wrap(pro_x_2(), &long(&[0x11, 0xff, 0x00, 0x1a]))
            .unwrap();
        let mut out = [0; FRAME_LEN];
        assert_eq!(bridge.unwrap(pro_x_2(), &bridge_error(), &mut out), Some(7));
        assert_eq!(out[..7], [0x10, 0xff, 0x8f, 0x00, 0x1a, 0x09, 0x00]);
    }

    #[test]
    fn an_undeliverable_feature_call_fails_as_logitech_internal() {
        let bridge = CenturionBridge::default();
        // CenturionBatterySoc (index 4), function 0, software id 0xa.
        bridge
            .wrap(pro_x_2(), &long(&[0x11, 0xff, 0x04, 0x0a]))
            .unwrap();
        let mut out = [0; FRAME_LEN];
        assert_eq!(
            bridge.unwrap(pro_x_2(), &bridge_error(), &mut out),
            Some(20)
        );
        assert_eq!(out[..20], long(&[0x11, 0xff, 0xff, 0x04, 0x0a, 0x05]));
    }

    #[test]
    fn a_headset_error_from_its_index_3_is_not_taken_for_the_bridge() {
        let bridge = CenturionBridge::default();
        bridge
            .wrap(g522(), &long(&[0x11, 0xff, 0x00, 0x0a, 0x01, 0x04]))
            .unwrap();
        // The headset's own feature at index 3 failing function 1 carries the
        // same bytes as the bridge's error, but arrives bridged.
        let reply = bridged(&[0xff, 0x03, 0x1d, 0x0b]);
        let mut out = [0; FRAME_LEN];
        assert_eq!(bridge.unwrap(g522(), &reply, &mut out), Some(20));
        assert_eq!(out[..20], long(&[0x11, 0xff, 0xff, 0x03, 0x1d, 0x0b]));
    }

    /// The G522's playback equalizer as it read back: `00`, then ten bands
    /// of frequency, Q and gain.
    const EQ_BANDS: [u8; 51] = [
        0x00, 0x00, 0x14, 0x16, 0x00, 0x78, 0x00, 0x32, 0x16, 0x00, 0x78, 0x00, 0xfa, 0x16, 0x00,
        0x82, 0x01, 0x90, 0x16, 0x00, 0x82, 0x03, 0x20, 0x16, 0x00, 0x87, 0x05, 0xdc, 0x16, 0x00,
        0x8c, 0x09, 0xc4, 0x16, 0x00, 0x91, 0x13, 0x88, 0x16, 0x00, 0x96, 0x27, 0x10, 0x16, 0x00,
        0x9b, 0x4a, 0x38, 0x16, 0x00, 0xaf,
    ];

    #[test]
    fn a_reply_wider_than_a_long_report_becomes_a_very_long_one() {
        // Captured from a G522: 0x020d (index 15) function 1.
        let mut bytes = vec![
            0x50, 0x23, 0x3b, 0x00, 0x03, 0x10, 0x00, 0x36, 0x00, 0x0f, 0x11,
        ];
        bytes.extend_from_slice(&EQ_BANDS);
        let mut out = [0; FRAME_LEN];
        assert_eq!(unwrap(g522(), &frame(&bytes), &mut out), Some(64));
        assert_eq!(out[..4], [0x12, 0xff, 0x0f, 0x11]);
        assert_eq!(out[4..55], EQ_BANDS);
        assert!(out[55..].iter().all(|&byte| byte == 0));
    }

    #[test]
    fn a_very_long_request_drops_the_padding_a_frame_has_no_room_for() {
        // 0x020d function 2: `00 00 00`, then ten bands — 53 bytes, filling
        // the frame exactly once the report's padding is dropped.
        let mut request = [0_u8; 64];
        request[..4].copy_from_slice(&[0x12, 0xff, 0x0f, 0x2a]);
        request[4..7].copy_from_slice(&[0, 0, 0]);
        request[7..57].copy_from_slice(&EQ_BANDS[1..]);
        let framed = wrap(g522(), &request).expect("fits");
        assert_eq!(
            framed[..9],
            [0x50, 0x23, 0x3d, 0x00, 0x03, 0x1d, 0x00, 0x38, 0x00]
        );
        assert_eq!(framed[9..], request[2..57]);

        request[60] = 1;
        wrap(g522(), &request).expect_err("padding that is not zero must not be dropped");
    }
}
