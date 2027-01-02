//! Frozen Flow frame envelope and protobuf payload helpers.

use std::io;

use buffa::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::proto::openlogi::flow::v1 as proto;

/// The frame header is frozen.
pub const HEADER_LEN: usize = 8;
/// Maximum payload size for ordinary frames.
pub const MAX_PAYLOAD_LEN: usize = 1024 * 1024;
/// Maximum payload size for [`FrameKind::Chunk`].
pub const MAX_CHUNK_LEN: usize = 64 * 1024;

/// Preserves values introduced by newer peers.
#[derive(
    Clone, Copy, Debug, Eq, Hash, PartialEq, num_enum::FromPrimitive, num_enum::IntoPrimitive,
)]
#[repr(u16)]
pub enum FrameKind {
    /// Invalid on the wire.
    Unspecified = 0x00,
    /// Link negotiation.
    Hello = 0x01,
    /// Rejected link negotiation.
    HelloReject = 0x02,
    /// Generic RPC error.
    Error = 0x03,
    /// Liveness request.
    Ping = 0x04,
    /// Liveness response.
    Pong = 0x05,
    /// Pairing request.
    PairStart = 0x10,
    /// Pairing prompt acknowledgement.
    PairPrompted = 0x11,
    /// Pairing confirmation.
    PairConfirm = 0x12,
    /// Pairing outcome.
    PairOutcome = 0x13,
    /// Pairing cancellation.
    PairAbort = 0x14,
    /// Pairing commitment opening.
    PairReveal = 0x15,
    /// Pairing commitment verified.
    PairRevealed = 0x16,
    /// Peer information request.
    GetPeerInfo = 0x20,
    /// Peer information response.
    PeerInfo = 0x21,
    /// Device-state notification.
    AnnounceDevices = 0x22,
    /// Peer-state notification.
    PeerState = 0x23,
    /// Device handoff request.
    HandoffRequest = 0x30,
    /// Accepted handoff.
    HandoffAccept = 0x31,
    /// Rejected handoff.
    HandoffReject = 0x32,
    /// Handoff result notification.
    HandoffResult = 0x33,
    /// Handoff cancellation notification.
    HandoffCancel = 0x34,
    /// Clipboard availability notification.
    ClipboardAnnounce = 0x40,
    /// Clipboard payload request.
    ClipboardFetch = 0x41,
    /// Bulk payload response head.
    ClipboardData = 0x42,
    /// Bulk payload slice.
    Chunk = 0x43,
    /// Bulk payload terminator.
    ChunkEnd = 0x44,
    /// Clipboard file request.
    FileFetch = 0x45,
    /// Notification that the peer is done with a generation of copied files.
    ClipboardSettled = 0x46,
    /// A discriminator unknown to this implementation.
    #[num_enum(catch_all)]
    Unknown(u16),
}

impl FrameKind {
    /// The wire value is frozen.
    #[must_use]
    pub fn wire_value(self) -> u16 {
        self.into()
    }

    /// Returns the payload cap for this kind.
    #[must_use]
    pub const fn payload_cap(self) -> usize {
        if matches!(self, Self::Chunk) {
            MAX_CHUNK_LEN
        } else {
            MAX_PAYLOAD_LEN
        }
    }

    /// Returns whether the discriminator is known and meaningful.
    #[must_use]
    pub const fn is_supported(self) -> bool {
        !matches!(self, Self::Unspecified | Self::Unknown(_))
    }
}

/// An owned, validated envelope and its opaque payload.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Envelope {
    /// Frame discriminator.
    pub kind: FrameKind,
    /// Reserved; senders must use zero.
    pub flags: u16,
    /// Protobuf payload bytes.
    pub payload: Vec<u8>,
}

/// Why an envelope could not be read or encoded.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// The input ended before the declared frame ended.
    #[error("truncated frame")]
    Truncated,
    /// The declared payload exceeds its kind-specific cap.
    #[error("frame payload length {len} exceeds cap {cap}")]
    TooLarge {
        /// Declared payload length.
        len: usize,
        /// Applicable limit.
        cap: usize,
    },
    /// Protobuf encoding exceeded buffa's limit.
    #[error("protobuf encoding failed: {0}")]
    Encode(#[from] buffa::EncodeError),
    /// An asynchronous transport operation failed.
    #[error("frame transport failed: {0}")]
    Io(#[from] io::Error),
}

/// Protocol action for a malformed, unsupported, or oversized inbound frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InvalidDecision {
    /// Silently discard a notification.
    Drop,
    /// Send an `Error` response with this code for a request.
    Respond(proto::ErrorCode),
}

/// Whether an inbound frame occupies a response-bearing request position.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InboundRole {
    /// A one-way notification.
    Notification,
    /// On a bidirectional stream.
    Request,
}

impl InboundRole {
    /// The action is spec-mandated.
    #[must_use]
    pub const fn invalid(self, code: proto::ErrorCode) -> InvalidDecision {
        match self {
            Self::Notification => InvalidDecision::Drop,
            Self::Request => InvalidDecision::Respond(code),
        }
    }
}

impl Envelope {
    /// Creates an envelope, enforcing the kind-specific payload cap.
    pub fn new(kind: FrameKind, flags: u16, payload: Vec<u8>) -> Result<Self, FrameError> {
        check_len(kind, payload.len())?;
        Ok(Self {
            kind,
            flags,
            payload,
        })
    }

    /// Encodes one complete envelope into bytes.
    pub fn to_bytes(&self) -> Result<Vec<u8>, FrameError> {
        check_len(self.kind, self.payload.len())?;
        let len = u32::try_from(self.payload.len()).map_err(|_| FrameError::TooLarge {
            len: self.payload.len(),
            cap: self.kind.payload_cap(),
        })?;
        let mut out = Vec::with_capacity(HEADER_LEN + self.payload.len());
        out.extend_from_slice(&self.kind.wire_value().to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&self.payload);
        Ok(out)
    }

    /// Decodes exactly one envelope from a byte slice.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, FrameError> {
        if bytes.len() < HEADER_LEN {
            return Err(FrameError::Truncated);
        }
        let kind = FrameKind::from(u16::from_le_bytes([bytes[0], bytes[1]]));
        let flags = u16::from_le_bytes([bytes[2], bytes[3]]);
        let len = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
        check_len(kind, len)?;
        if bytes.len() != HEADER_LEN + len {
            return Err(FrameError::Truncated);
        }
        Ok(Self {
            kind,
            flags,
            payload: bytes[HEADER_LEN..].to_vec(),
        })
    }

    /// Reads one envelope from a Tokio-compatible asynchronous reader.
    pub async fn read_from(reader: &mut (impl AsyncRead + Unpin)) -> Result<Self, FrameError> {
        let mut header = [0; HEADER_LEN];
        reader.read_exact(&mut header).await?;
        let kind = FrameKind::from(u16::from_le_bytes([header[0], header[1]]));
        let flags = u16::from_le_bytes([header[2], header[3]]);
        let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        check_len(kind, len)?;
        let mut payload = vec![0; len];
        reader.read_exact(&mut payload).await?;
        Ok(Self {
            kind,
            flags,
            payload,
        })
    }

    /// Writes one envelope to a Tokio-compatible asynchronous writer.
    pub async fn write_to(&self, writer: &mut (impl AsyncWrite + Unpin)) -> Result<(), FrameError> {
        writer.write_all(&self.to_bytes()?).await?;
        Ok(())
    }

    /// Applied before payload decoding.
    #[must_use]
    pub const fn policy(&self, role: InboundRole) -> Option<InvalidDecision> {
        if !self.kind.is_supported() {
            Some(role.invalid(proto::ErrorCode::UnsupportedKind))
        } else if self.flags != 0 {
            Some(role.invalid(proto::ErrorCode::UnsupportedFlags))
        } else {
            None
        }
    }

    /// Decodes the payload, returning the spec's `INVALID` action on failure.
    pub fn decode<M: Message>(&self, role: InboundRole) -> Result<M, InvalidDecision> {
        M::decode_from_slice(&self.payload).map_err(|_| role.invalid(proto::ErrorCode::Invalid))
    }
}

fn check_len(kind: FrameKind, len: usize) -> Result<(), FrameError> {
    let cap = kind.payload_cap();
    if len > cap {
        Err(FrameError::TooLarge { len, cap })
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn golden_bytes_freeze_layout() {
        let frame = Envelope::new(FrameKind::Hello, 0x0201, vec![0xaa, 0xbb, 0xcc]).unwrap();
        assert_eq!(
            frame.to_bytes().unwrap(),
            [0x01, 0x00, 0x01, 0x02, 0x03, 0, 0, 0, 0xaa, 0xbb, 0xcc]
        );
    }

    #[test]
    fn unknown_kind_is_preserved_and_policy_depends_on_role() {
        let frame = Envelope::from_bytes(&[0xfe, 0xca, 0, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(frame.kind, FrameKind::Unknown(0xcafe));
        assert_eq!(
            frame.policy(InboundRole::Notification),
            Some(InvalidDecision::Drop)
        );
        assert_eq!(
            frame.policy(InboundRole::Request),
            Some(InvalidDecision::Respond(proto::ErrorCode::UnsupportedKind))
        );
    }

    #[test]
    fn flags_and_decode_failure_have_typed_decisions() {
        let flagged = Envelope::new(FrameKind::Ping, 1, Vec::new()).unwrap();
        assert_eq!(
            flagged.policy(InboundRole::Request),
            Some(InvalidDecision::Respond(proto::ErrorCode::UnsupportedFlags))
        );
        let invalid = Envelope::new(FrameKind::Ping, 0, vec![0xff]).unwrap();
        assert_eq!(
            invalid.decode::<proto::Ping>(InboundRole::Notification),
            Err(InvalidDecision::Drop)
        );
    }

    #[test]
    fn chunk_has_smaller_cap() {
        let error = Envelope::new(FrameKind::Chunk, 0, vec![0; MAX_CHUNK_LEN + 1]).unwrap_err();
        assert!(matches!(
            error,
            FrameError::TooLarge {
                cap: MAX_CHUNK_LEN,
                ..
            }
        ));
        Envelope::new(FrameKind::Ping, 0, vec![0; MAX_CHUNK_LEN + 1]).unwrap();
    }

    #[test]
    fn truncated_and_declared_oversize_are_rejected() {
        assert!(matches!(
            Envelope::from_bytes(&[1, 0]),
            Err(FrameError::Truncated)
        ));
        let mut header = [0; HEADER_LEN];
        header[0] = 0x43;
        header[4..].copy_from_slice(&(u32::try_from(MAX_CHUNK_LEN).unwrap() + 1).to_le_bytes());
        assert!(matches!(
            Envelope::from_bytes(&header),
            Err(FrameError::TooLarge { .. })
        ));
    }
}
