//! ControlList (0x1b10), reverse-engineered from the G512 X 75 key table.
use crate::{
    feature::{FeatureEndpoint, reprog_controls::ControlId},
    protocol::v20::{ErrorType, Hidpp20Error},
};
use openlogi_hidpp_derive::Feature;

/// Reads physical slot identifiers independently of keyboard layout.
#[derive(Feature)]
#[creatable(id = 0x1b10, version = 0)]
pub struct ControlListFeature {
    endpoint: FeatureEndpoint,
}

/// A populated slot. Gaps in the table must survive in subsequent indices.
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Control {
    /// Position in the ControlList, also the switch mask bit.
    pub index: u8,
    /// Logitech control identifier.
    pub cid: ControlId,
}

impl ControlListFeature {
    /// Read eight big-endian CIDs, retaining empty positions.
    pub async fn read_block(&self, selector: u8) -> Result<[u16; 8], Hidpp20Error> {
        let mut args = [0; 16];
        args[0] = selector;
        let reply = self.endpoint.call_long(1, args).await?;
        if reply.payload_len() != 16 {
            return Err(Hidpp20Error::UnsupportedResponse);
        }
        let payload = reply.extend_payload();
        Ok(std::array::from_fn(|i| {
            u16::from_be_bytes([payload[i * 2], payload[i * 2 + 1]])
        }))
    }

    /// Read the 112 physical slots covered by the G512 X 75 capture.
    /// No fn0 length field is documented in the captures or the reference.
    /// Keep the captured slot span, including gaps, independent of how many
    /// CIDs are populated. The reference gives the table but not the request stride. A selector
    /// of one overlaps seven CIDs on offset-addressed firmware, whereas a
    /// page selector returns the next eight. Reject a repeated block.
    pub async fn g512x_controls(&self) -> Result<Vec<Control>, Hidpp20Error> {
        let first = self.read_block(0).await?;
        let (stride, second) = match self.read_block(1).await {
            Ok(next) if next == first => return Err(Hidpp20Error::UnsupportedResponse),
            Ok(next) if first[1..] != next[..7] => (1, next),
            Ok(_) | Err(Hidpp20Error::Feature(ErrorType::InvalidArgument)) => {
                (8, self.read_block(8).await?)
            }
            Err(error) => return Err(error),
        };
        let mut controls = Vec::new();
        for page in 0u8..14 {
            let block = match page {
                0 => first,
                1 => second,
                _ => self.read_block(page * stride).await?,
            };
            for (index, cid) in (page * 8..).zip(block) {
                if !matches!(cid, 0 | 0xffff) {
                    controls.push(Control {
                        index,
                        cid: ControlId(cid),
                    });
                }
            }
        }
        let addressing = if stride == 1 { "page" } else { "slot offset" };
        tracing::debug!(
            addressing,
            populated = controls.len(),
            "read G512 X ControlList"
        );
        Ok(controls)
    }
}
