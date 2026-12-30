//! Images on a keypad's LCD keys — the MX Creative Keypad's vendor image
//! write.
//!
//! The keys are tiles of one panel, and no HID++ feature drives it: an image
//! goes out as one or more 4095-byte output reports `0x14` on the vendor
//! channel (`ff 02`) that also carries the grid-key presses. The first packet
//! is
//!
//! ```text
//! 14 ff 02 2b [part] 01 00 01 00 [x] [y] [w] [h] 00 [len] [jpeg…]
//! ```
//!
//! with big-endian `u16` fields and the JPEG from byte 20; continuation
//! packets carry the rest from byte 5. `part` is the packet's 1-based index
//! `| 0x20`, `| 0x80` on the first packet and `| 0x40` on the last. The device
//! acknowledges the image with `13 ff 02 2b [part] [status…]`. On the observed
//! two-packet write, each acknowledgement cleared `0x20` and set both `0x80`
//! and `0x40`: packet 1 returned `c1 00 00`, and the last returned `c2 00 01`.
//!
//! The layout follows `node-logitech-mx-creative-console` (MIT), and was
//! verified on hardware with `openlogi-hid`'s `mx_keypad_lcd_probe` (2026-10):
//! single-packet JPEG tiles at the registry's key positions filled each key
//! edge to edge, each answered by `13 ff 02 2b c1 00 01`. Where the panel's
//! keys sit is the product's identity fact, owned by
//! [`openlogi_device_registry::keypad`].

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use openlogi_core::binding::GridKey;
pub use openlogi_device_registry::keypad::KeyDisplay;
use openlogi_device_registry::keypad::PanelPoint;
use tokio::sync::oneshot;
use tracing::{debug, trace};

use super::{HidppOperation, WriteError, write_whole_raw_report};
use crate::keypad_vendor::{VendorFunction, input_payload, output_header};
use crate::{DeviceRoute, SharedChannel};

/// Bytes 0–3 of every image packet.
const IMAGE_HEADER: [u8; 4] = output_header(VendorFunction::Image);
/// Every image packet is a full-width report.
const PACKET_LEN: usize = 4095;
const FIRST_HEADER_LEN: usize = 20;
const NEXT_HEADER_LEN: usize = 5;
/// Marks every part byte; acknowledgements clear it.
const PART_MARKER: u8 = 0x20;
const FIRST_PART: u8 = 0x80;
const LAST_PART: u8 = 0x40;
/// The status bytes after the echoed part when the device took the image.
const ACK_ACCEPTED: [u8; 2] = [0x00, 0x01];
/// How long the device may take to acknowledge an image after its last
/// packet. Acknowledgements arrive within milliseconds on hardware.
const ACK_TIMEOUT: Duration = Duration::from_secs(2);

/// The LCD key panel of the device at `route`, or `None` when its keys are not
/// displays: only a keypad the route reaches ([`DeviceRoute::keypad`]) has
/// one.
#[must_use]
pub fn key_display_for(route: &DeviceRoute) -> Option<KeyDisplay> {
    route.keypad().map(|keypad| keypad.key_display)
}

/// A baseline JPEG small enough for the image write's `u16` length field.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyImageJpeg {
    bytes: Arc<[u8]>,
    /// `bytes.len()`, as the write declares it.
    len: u16,
}

impl KeyImageJpeg {
    /// Wrap encoded JPEG bytes, or `None` when they are empty or longer than
    /// the write can declare (`u16::MAX`).
    #[must_use]
    pub fn new(bytes: Vec<u8>) -> Option<Self> {
        let len = u16::try_from(bytes.len()).ok().filter(|&len| len > 0)?;
        Some(Self {
            bytes: Arc::from(bytes),
            len,
        })
    }

    /// The encoded bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The length field of the image write's first packet.
    fn declared_len(&self) -> u16 {
        self.len
    }
}

/// Draw `image` on `key` of the panel `display` describes, through the
/// already-open channel `shared`, and wait for the device to acknowledge it.
///
/// `image` must already be encoded at `display.key_size` square; the device
/// places it, it does not scale it. A key off `display`'s grid is
/// [`WriteError::Hidpp`], since the caller derived both from one device.
pub async fn write_key_image_on(
    shared: &SharedChannel,
    display: KeyDisplay,
    key: GridKey,
    image: &KeyImageJpeg,
) -> Result<(), WriteError> {
    let origin = display
        .key_origin(key.position())
        .ok_or_else(|| WriteError::Hidpp(format!("{key:?} is off the panel's key grid")))?;
    let packets = image_packets(origin, display.key_size, image);
    let bytes = image.as_bytes().len();
    let packet_count = packets.len();
    // `image_packets` always yields the first packet; the final ack derives
    // from the last one's part.
    let ack_part = acknowledgement_part(packets[packet_count - 1][4]);

    let channel = shared.channel();
    let (ack_tx, ack_rx) = oneshot::channel();
    let ack_tx = Mutex::new(Some(ack_tx));
    let _ack_listener = channel.add_raw_report_listener_guarded(move |report| {
        if let Some(ack) = image_ack(report, ack_part, key)
            && let Some(tx) = ack_tx.lock().unwrap_or_else(PoisonError::into_inner).take()
        {
            let _ = tx.send(ack);
        }
    });

    for packet in &packets {
        trace!(
            ?key,
            bytes,
            packets = packet_count,
            part = format_args!("{:02x}", packet[4]),
            "sending key image packet"
        );
        write_whole_raw_report(channel, packet, HidppOperation::WriteKeyImage).await?;
    }
    tokio::time::timeout(ACK_TIMEOUT, ack_rx)
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or(WriteError::RequestTimedOut {
            operation: HidppOperation::WriteKeyImage,
        })?
        .map_err(|[high, low]| {
            WriteError::Hidpp(format!(
                "keypad refused the key image: status {high:02x} {low:02x} \
                 (bytes={bytes} packets={packet_count} ack_part={ack_part:02x})"
            ))
        })?;
    debug!(?key, bytes, packets = packet_count, "key image written");
    Ok(())
}

/// The device's answer in `report` to the image write whose acknowledgement
/// echoes `ack_part`: `Ok` when it took the image, `Err` with the status it
/// sent otherwise, and `None` when `report` answers anything else — another
/// function, another write's part, or a header cut short.
fn image_ack(report: &[u8], ack_part: u8, key: GridKey) -> Option<Result<(), [u8; 2]>> {
    let [part, high, low, ..] = input_payload(report, VendorFunction::Image)? else {
        return None;
    };
    trace!(
        ?key,
        part = format_args!("{part:02x}"),
        status = format_args!("{high:02x} {low:02x}"),
        expected_part = format_args!("{ack_part:02x}"),
        "received key image acknowledgement"
    );
    if *part != ack_part {
        return None;
    }
    let status = [*high, *low];
    Some(if status == ACK_ACCEPTED {
        Ok(())
    } else {
        Err(status)
    })
}

/// The part byte of packet `index` (1-based) of a write of `count` packets.
fn part_byte(index: u8, count: usize) -> u8 {
    let mut byte = index | PART_MARKER;
    if index == 1 {
        byte |= FIRST_PART;
    }
    if usize::from(index) == count {
        byte |= LAST_PART;
    }
    byte
}

/// The part byte in the keypad's acknowledgement for a sent `part`.
fn acknowledgement_part(part: u8) -> u8 {
    (part | FIRST_PART | LAST_PART) & !PART_MARKER
}

fn packet_header(part: u8) -> [u8; 5] {
    let [id, channel_hi, channel_lo, function] = IMAGE_HEADER;
    [id, channel_hi, channel_lo, function, part]
}

/// Split `image` into the vendor write's packets for a `size`-square tile at
/// `origin`.
fn image_packets(origin: PanelPoint, size: u16, image: &KeyImageJpeg) -> Vec<Vec<u8>> {
    let jpeg = image.as_bytes();
    let first_len = jpeg.len().min(PACKET_LEN - FIRST_HEADER_LEN);
    let count = 1 + (jpeg.len() - first_len).div_ceil(PACKET_LEN - NEXT_HEADER_LEN);

    let mut first = vec![0u8; PACKET_LEN];
    first[..5].copy_from_slice(&packet_header(part_byte(1, count)));
    first[5..7].copy_from_slice(&0x0100u16.to_be_bytes());
    first[7..9].copy_from_slice(&0x0100u16.to_be_bytes());
    first[9..11].copy_from_slice(&origin.x.to_be_bytes());
    first[11..13].copy_from_slice(&origin.y.to_be_bytes());
    first[13..15].copy_from_slice(&size.to_be_bytes());
    first[15..17].copy_from_slice(&size.to_be_bytes());
    first[18..20].copy_from_slice(&image.declared_len().to_be_bytes());
    first[FIRST_HEADER_LEN..FIRST_HEADER_LEN + first_len].copy_from_slice(&jpeg[..first_len]);

    let mut packets = vec![first];
    let rest = jpeg[first_len..].chunks(PACKET_LEN - NEXT_HEADER_LEN);
    for (index, chunk) in (2u8..).zip(rest) {
        let mut packet = vec![0u8; PACKET_LEN];
        packet[..NEXT_HEADER_LEN].copy_from_slice(&packet_header(part_byte(index, count)));
        packet[NEXT_HEADER_LEN..NEXT_HEADER_LEN + chunk.len()].copy_from_slice(chunk);
        packets.push(packet);
    }
    packets
}

#[cfg(test)]
mod tests;
