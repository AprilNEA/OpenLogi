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
//! acknowledges the image with `13 ff 02 2b [part] [status…]`: the last
//! packet's part byte without its `0x20` marker, then `00 01` when it queued
//! the image or `fb 00` when its queue is full.
//!
//! The layout follows `node-logitech-mx-creative-console` (MIT), and was
//! verified on hardware with `openlogi-hid`'s `mx_keypad_lcd_probe` (2026-10):
//! single-packet JPEG tiles at the registry's key positions filled each key
//! edge to edge, each answered by `13 ff 02 2b c1 00 01`. Where the panel's
//! keys sit is the product's identity fact, owned by
//! [`openlogi_device_registry::keypad`].

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use hidpp::channel::HidppChannel;
use openlogi_core::binding::GridKey;
pub use openlogi_device_registry::keypad::KeyDisplay;
use openlogi_device_registry::keypad::PanelPoint;
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;
use tracing::debug;

use super::{HidppOperation, WriteError, write_whole_raw_report_through};
use crate::keypad_vendor::{VendorFunction, input_payload, output_header};
use crate::{DeviceRoute, SharedChannel};

const IMAGE_HEADER: [u8; 4] = output_header(VendorFunction::Image);
const PACKET_LEN: usize = 4095;
const FIRST_HEADER_LEN: usize = 20;

/// The largest JPEG a single image packet carries. Only single-packet writes
/// are hardware-verified (every icon tile fits one); a renderer keeps its
/// tiles within this so a write never depends on the unverified multi-packet
/// path.
pub const KEY_IMAGE_SINGLE_PACKET_MAX: usize = PACKET_LEN - FIRST_HEADER_LEN;
const NEXT_HEADER_LEN: usize = 5;
const PART_MARKER: u8 = 0x20;
const ACK_ACCEPTED: [u8; 2] = [0x00, 0x01];
/// The keypad's image queue is full. It acknowledges an image when it queues
/// it, a millisecond after the write, and takes tens of milliseconds to draw
/// one: eleven or twelve sent back to back fill the queue
/// (`docs/hardware/mx-creative-console.md`).
const ACK_QUEUE_FULL: [u8; 2] = [0xfb, 0x00];
/// How long a refused image waits before it is sent again.
const QUEUE_FULL_DELAY: Duration = Duration::from_millis(20);
/// How long a full queue may keep refusing an image. A slot frees in about a
/// tenth of this.
const QUEUE_FULL_TIMEOUT: Duration = Duration::from_millis(400);
/// Acknowledgements arrive within milliseconds on hardware.
const ACK_TIMEOUT: Duration = Duration::from_secs(2);

/// How long an image waits for the HID++ requests already in flight. Replies
/// arrive within milliseconds; behind a request the keypad never answers, the
/// image gives up before its first packet, so a retry repeats nothing.
const PAUSE_TIMEOUT: Duration = Duration::from_millis(1500);

/// How long all packets of one image may take to go out.
const PACKETS_TIMEOUT: Duration = Duration::from_secs(1);

/// How long a caller waits for an image once its first packet may go out: a
/// full queue, the packets, then the acknowledgement.
const TRANSACTION_TIMEOUT: Duration = QUEUE_FULL_TIMEOUT
    .saturating_add(PACKETS_TIMEOUT)
    .saturating_add(ACK_TIMEOUT);

/// The longest [`write_key_image_on`] takes: the wait for requests in flight,
/// then the image. A caller with a deadline of its own must allow more than
/// this. Otherwise it gives up on an image that still lands, and draws it
/// again.
pub const KEY_IMAGE_DEADLINE: Duration = PAUSE_TIMEOUT.saturating_add(TRANSACTION_TIMEOUT);

/// The key-image writes started for one owner that are still running.
///
/// Once its first packet is out, an image runs until its native writes have
/// ended and the device acknowledged it or let the time for that pass, with
/// the channel's request pause held, even after its caller gave up
/// ([`write_key_image_on`]) — on a task of the caller's runtime. An owner about to let that runtime go waits for
/// [`Self::settled`] first: dropping the runtime would cancel the image
/// mid-write and release the pause while the keypad is still taking it.
#[derive(Clone, Debug, Default)]
pub struct KeyImageWrites(Arc<RunningWrites>);

#[derive(Debug, Default)]
struct RunningWrites {
    running: AtomicUsize,
    settled: Notify,
}

/// One running image write, counted until it ends — or is cancelled.
struct RunningWrite(Arc<RunningWrites>);

impl KeyImageWrites {
    fn start(&self) -> RunningWrite {
        self.0.running.fetch_add(1, Ordering::SeqCst);
        RunningWrite(Arc::clone(&self.0))
    }

    /// Wait until every image write started through these handles has
    /// ended — acknowledged, refused, or left unanswered. A native write the
    /// operating system has not finished holds this up: only its end says that
    /// the keypad is no longer taking the image.
    pub async fn settled(&self) {
        loop {
            let settled = self.0.settled.notified();
            if self.0.running.load(Ordering::SeqCst) == 0 {
                return;
            }
            settled.await;
        }
    }
}

impl Drop for RunningWrite {
    fn drop(&mut self) {
        if self.0.running.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.settled.notify_waiters();
        }
    }
}

/// `None` when the device's keys are not displays.
#[must_use]
pub fn key_display_for(route: &DeviceRoute) -> Option<KeyDisplay> {
    route.keypad().map(|keypad| keypad.key_display)
}

/// A baseline JPEG small enough for the image write's `u16` length field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyImageJpeg {
    bytes: Vec<u8>,
    len: u16,
}

impl KeyImageJpeg {
    /// `None` when the bytes are empty or longer than the write can declare
    /// (`u16::MAX`).
    #[must_use]
    pub fn new(bytes: Vec<u8>) -> Option<Self> {
        let len = u16::try_from(bytes.len()).ok().filter(|&len| len > 0)?;
        Some(Self { bytes, len })
    }

    /// The encoded bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    fn declared_len(&self) -> u16 {
        self.len
    }
}

/// Waits for the device to acknowledge the image, sending it again while the
/// device's queue is full.
///
/// `image` must already be encoded at `display.key_size` square; the device
/// places it, it does not scale it. A key off `display`'s grid is
/// [`WriteError::Hidpp`], since the caller derived both from one device.
///
/// HID++ requests on the channel wait while the image is written (see
/// [`hidpp::channel::HidppChannel::pause_requests`]). Once its first packet
/// is out, the image runs to the device's acknowledgement or its timeout
/// even if this future is dropped or its deadline passes, counted in `writes`
/// until it ends. A native write outlives its dropped future, so requests wait
/// until the write itself has ended.
pub async fn write_key_image_on(
    shared: &SharedChannel,
    display: KeyDisplay,
    key: GridKey,
    image: &KeyImageJpeg,
    writes: &KeyImageWrites,
) -> Result<(), WriteError> {
    let origin = display
        .key_origin(key.position())
        .ok_or_else(|| WriteError::Hidpp(format!("{key:?} is off the panel's key grid")))?;
    let packets = image_packets(origin, display.key_size, image);
    // `image_packets` always yields the first packet; the ack echoes the
    // last one's part.
    let ack_part = packets[packets.len() - 1][4] & !PART_MARKER;

    let channel = Arc::clone(shared.channel());
    // The keypad drops a HID++ request that is in flight when an image
    // arrives, and can restart a few seconds later (#2281). No request that
    // awaits a reply goes out from here until the image is acknowledged.
    let pause = tokio::time::timeout(PAUSE_TIMEOUT, channel.pause_requests())
        .await
        .map_err(|_| WriteError::RequestTimedOut {
            operation: HidppOperation::WriteKeyImage,
        })?;
    let (ack_tx, mut acks) = mpsc::unbounded_channel();
    let ack_listener = channel.add_raw_report_listener_guarded(move |report| {
        if let Some(ack) = image_ack(report, ack_part) {
            let _ = ack_tx.send(ack);
        }
    });

    let packet_count = packets.len();
    // Once the first packet goes out, the image runs to its ack or its
    // timeout with the pause held, even when the caller gives up meanwhile:
    // a request must not reach the keypad while it is still taking the image.
    // The caller's deadline therefore stays outside this task.
    let running = writes.start();
    let transaction = tokio::spawn(async move {
        let _running = running;
        let _pause = pause;
        let _ack_listener = ack_listener;
        let started = Instant::now();
        loop {
            match send_image(&channel, &packets, &mut acks).await? {
                Ok(()) => return Ok(()),
                Err(ACK_QUEUE_FULL)
                    if started.elapsed() + QUEUE_FULL_DELAY < QUEUE_FULL_TIMEOUT =>
                {
                    tokio::time::sleep(QUEUE_FULL_DELAY).await;
                }
                Err([high, low]) => {
                    return Err(WriteError::Hidpp(format!(
                        "keypad refused the key image: status {high:02x} {low:02x}"
                    )));
                }
            }
        }
    });
    tokio::time::timeout(TRANSACTION_TIMEOUT, transaction)
        .await
        .map_err(|_| WriteError::RequestTimedOut {
            operation: HidppOperation::WriteKeyImage,
        })?
        .map_err(|error| WriteError::Hidpp(format!("key image write stopped: {error}")))??;
    debug!(
        ?key,
        bytes = image.as_bytes().len(),
        packets = packet_count,
        "key image written"
    );
    Ok(())
}

/// Send the image once and wait for its acknowledgement: the inner `Err`
/// carries the status of a refusal. The packets have no timeout here (see
/// [`write_key_image_on`]).
async fn send_image(
    channel: &HidppChannel,
    packets: &[Vec<u8>],
    acks: &mut mpsc::UnboundedReceiver<Result<(), [u8; 2]>>,
) -> Result<Result<(), [u8; 2]>, WriteError> {
    for packet in packets {
        write_whole_raw_report_through(channel, packet, HidppOperation::WriteKeyImage).await?;
    }
    tokio::time::timeout(ACK_TIMEOUT, acks.recv())
        .await
        .ok()
        .flatten()
        .ok_or(WriteError::RequestTimedOut {
            operation: HidppOperation::WriteKeyImage,
        })
}

/// `Err` carries the status of a refused image; `None` when `report` answers
/// anything else — another function, another write's part, or a header cut short.
fn image_ack(report: &[u8], ack_part: u8) -> Option<Result<(), [u8; 2]>> {
    match input_payload(report, VendorFunction::Image)? {
        [part, high, low, ..] if *part == ack_part => {
            let status = [*high, *low];
            Some(if status == ACK_ACCEPTED {
                Ok(())
            } else {
                Err(status)
            })
        }
        _ => None,
    }
}

/// `index` is 1-based.
fn part_byte(index: u8, count: usize) -> u8 {
    let mut byte = index | PART_MARKER;
    if index == 1 {
        byte |= 0x80;
    }
    if usize::from(index) == count {
        byte |= 0x40;
    }
    byte
}

fn packet_header(part: u8) -> [u8; 5] {
    let [id, channel_hi, channel_lo, function] = IMAGE_HEADER;
    [id, channel_hi, channel_lo, function, part]
}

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
