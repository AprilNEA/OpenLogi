use crate::protocol::DeviceIndex;

/// The ID of the HID report that is used to transmit short HID++ messages.
pub const SHORT_REPORT_ID: u8 = 0x10;

/// The length of short HID++ message reports (including report ID).
pub const SHORT_REPORT_LENGTH: usize = 7;

/// The ID of the HID report that is used to transmit long HID++ messages.
pub const LONG_REPORT_ID: u8 = 0x11;

/// The length of long HID++ message reports (including report ID).
pub const LONG_REPORT_LENGTH: usize = 20;

/// A HID node can carry another protocol on the same interface — a Unifying
/// receiver on Linux also emits Logitech DJ reports (`0x20`/`0x21`) — so an
/// incoming report with any other ID is foreign traffic rather than a broken
/// HID++ report.
#[must_use]
pub const fn is_hidpp_report_id(report_id: u8) -> bool {
    matches!(report_id, SHORT_REPORT_ID | LONG_REPORT_ID)
}

/// Represents an unversioned HID++ message.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum HidppMessage {
    /// Check [`HidppChannel::supports_msg`](super::HidppChannel::supports_msg)
    /// before sending this kind of message.
    Short([u8; SHORT_REPORT_LENGTH - 1]),

    /// Check [`HidppChannel::supports_msg`](super::HidppChannel::supports_msg)
    /// before sending this kind of message.
    Long([u8; LONG_REPORT_LENGTH - 1]),
}

/// Header bytes shared by both report widths and used to reserve pending requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CorrelationKey {
    pub device: DeviceIndex,
    /// Feature index, or the HID++ 1.0 sub ID.
    pub feature: u8,
    /// Function/software ID, or the HID++ 1.0 register address.
    pub function: u8,
}

impl HidppMessage {
    /// Tries to read a HID++ message from raw data.
    #[must_use]
    pub fn read_raw(data: &[u8]) -> Option<Self> {
        let (&report_id, rest) = data.split_first()?;

        // The empty-remainder patterns enforce the exact report lengths.
        if report_id == SHORT_REPORT_ID
            && let Some((&payload, [])) = rest.split_first_chunk()
        {
            Some(HidppMessage::Short(payload))
        } else if report_id == LONG_REPORT_ID
            && let Some((&payload, [])) = rest.split_first_chunk()
        {
            Some(HidppMessage::Long(payload))
        } else {
            None
        }
    }

    /// Writes a HID++ message in its raw byte form into a buffer.
    pub fn write_raw(&self, buf: &mut [u8]) -> usize {
        match self {
            Self::Short(payload) => {
                buf[0] = SHORT_REPORT_ID;
                buf[1..SHORT_REPORT_LENGTH].copy_from_slice(payload);
                SHORT_REPORT_LENGTH
            }
            Self::Long(payload) => {
                buf[0] = LONG_REPORT_ID;
                buf[1..LONG_REPORT_LENGTH].copy_from_slice(payload);
                LONG_REPORT_LENGTH
            }
        }
    }

    /// The correlation header, at the same offsets in both report widths.
    pub(super) fn header(&self) -> CorrelationKey {
        let payload: &[u8] = match self {
            Self::Short(payload) => payload,
            Self::Long(payload) => payload,
        };
        CorrelationKey {
            device: DeviceIndex::new(payload[0]),
            feature: payload[1],
            function: payload[2],
        }
    }

    /// The HID++ header bytes (device / feature / function|sw) sit at the same
    /// offsets in both widths, so the only change is the report id plus
    /// zero-padding the trailing payload. (OpenLogi local addition.)
    #[must_use]
    pub(super) fn widened(self) -> Self {
        match self {
            Self::Short(payload) => {
                let mut long = [0u8; LONG_REPORT_LENGTH - 1];
                long[..payload.len()].copy_from_slice(&payload);
                Self::Long(long)
            }
            long @ Self::Long(_) => long,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{LONG_REPORT_ID, SHORT_REPORT_ID, is_hidpp_report_id};

    #[test]
    fn only_hidpp_report_ids_are_hidpp() {
        assert!(is_hidpp_report_id(SHORT_REPORT_ID));
        assert!(is_hidpp_report_id(LONG_REPORT_ID));
        // Logitech DJ short/long reports share the node on Linux.
        assert!(!is_hidpp_report_id(0x20));
        assert!(!is_hidpp_report_id(0x21));
    }
}
