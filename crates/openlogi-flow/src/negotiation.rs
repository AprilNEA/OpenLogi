//! Pure protocol-version, identity, and capability negotiation.

use std::collections::BTreeSet;

use buffa::EnumValue;

use crate::{frame::FrameKind, proto::openlogi::flow::v1 as proto, sas::PublicKey};

/// Protocol versions this implementation speaks.
pub const PROTOCOL_RANGE: ProtocolRange = ProtocolRange { min: 1, max: 1 };

/// A nonempty inclusive range of nonzero protocol versions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProtocolRange {
    min: u32,
    max: u32,
}

/// A zero lower bound or reversed protocol range.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("invalid protocol range {min}..={max}")]
pub struct InvalidProtocolRange {
    min: u32,
    max: u32,
}

impl ProtocolRange {
    /// Validates an inclusive version range at a wire or configuration boundary.
    pub const fn new(min: u32, max: u32) -> Result<Self, InvalidProtocolRange> {
        if min == 0 || min > max {
            Err(InvalidProtocolRange { min, max })
        } else {
            Ok(Self { min, max })
        }
    }

    /// Lowest supported version.
    #[must_use]
    pub const fn min(self) -> u32 {
        self.min
    }

    /// Highest supported version.
    #[must_use]
    pub const fn max(self) -> u32 {
        self.max
    }

    /// Highest mutually supported version, when the ranges overlap.
    #[must_use]
    pub fn highest_common(self, other: Self) -> Option<u32> {
        let version = self.max.min(other.max);
        (version >= self.min.max(other.min)).then_some(version)
    }
}

impl TryFrom<&proto::Hello> for ProtocolRange {
    type Error = InvalidProtocolRange;

    fn try_from(hello: &proto::Hello) -> Result<Self, Self::Error> {
        Self::new(hello.proto_min, hello.proto_max)
    }
}

/// A capability understood by this implementation.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Capability {
    /// Text clipboard representations and their bulk transfer frames.
    ClipboardText,
    /// Clipboard file-list representations and individual file fetches.
    ClipboardFiles,
}

/// Successful result of negotiating two `Hello` messages.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Negotiated {
    /// Highest mutually supported protocol version.
    pub version: u32,
    /// Known capabilities advertised by both peers.
    pub capabilities: BTreeSet<Capability>,
}

/// A typed reason to reject the peer's `Hello`.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum HelloRejection {
    /// The two inclusive version ranges do not overlap.
    #[error("protocol version ranges are disjoint")]
    VersionDisjoint,
    /// The protobuf key does not match the authenticated TLS identity.
    #[error("Hello public key does not match TLS identity")]
    KeyMismatch,
    /// A frozen Hello field violates its required shape.
    #[error("Hello contains an invalid version range or session nonce")]
    Malformed,
}

impl HelloRejection {
    /// Returns the corresponding protobuf rejection reason.
    #[must_use]
    pub const fn reason(&self) -> proto::RejectReason {
        match self {
            Self::VersionDisjoint => proto::RejectReason::VersionDisjoint,
            Self::KeyMismatch => proto::RejectReason::KeyMismatch,
            Self::Malformed => proto::RejectReason::Malformed,
        }
    }
}

/// Unknown capability numbers are deliberately ignored: protobuf evolution
/// requires accepting them, but this implementation cannot enable semantics
/// it does not understand.
pub fn negotiate(
    local: &proto::Hello,
    peer: &proto::Hello,
    peer_tls_identity: &PublicKey,
) -> Result<Negotiated, HelloRejection> {
    let hello_key =
        PublicKey::try_from(peer.public_key.as_slice()).map_err(|_| HelloRejection::KeyMismatch)?;
    if &hello_key != peer_tls_identity {
        return Err(HelloRejection::KeyMismatch);
    }
    let peer_range = ProtocolRange::try_from(peer).map_err(|_| HelloRejection::Malformed)?;
    let local_range = ProtocolRange::try_from(local).map_err(|_| HelloRejection::Malformed)?;
    if peer.session_nonce.len() != 16 || local.session_nonce.len() != 16 {
        return Err(HelloRejection::Malformed);
    }

    let version = local_range
        .highest_common(peer_range)
        .ok_or(HelloRejection::VersionDisjoint)?;

    let local_caps = known_capabilities(&local.capabilities);
    let peer_caps = known_capabilities(&peer.capabilities);
    Ok(Negotiated {
        version,
        capabilities: local_caps.intersection(&peer_caps).copied().collect(),
    })
}

/// Send-side protocol and capability gate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SendGate {
    negotiated: Negotiated,
}

impl SendGate {
    /// Creates a gate for a completed negotiation.
    #[must_use]
    pub const fn new(negotiated: Negotiated) -> Self {
        Self { negotiated }
    }

    /// Returns whether the peer enabled a known capability.
    #[must_use]
    pub fn may_send_capability(&self, capability: Capability) -> bool {
        self.negotiated.capabilities.contains(&capability)
    }

    /// All current kinds are version 1. `Chunk` and `ChunkEnd` are legal when
    /// either clipboard capability is enabled because they carry both text and
    /// file-fetch response bodies.
    #[must_use]
    pub fn may_send_kind(&self, kind: FrameKind) -> bool {
        if self.negotiated.version < 1 || !kind.is_supported() {
            return false;
        }
        match kind {
            FrameKind::ClipboardAnnounce | FrameKind::ClipboardFetch => {
                self.may_send_capability(Capability::ClipboardText)
            }
            FrameKind::FileFetch | FrameKind::ClipboardSettled => {
                self.may_send_capability(Capability::ClipboardFiles)
            }
            FrameKind::ClipboardData | FrameKind::Chunk | FrameKind::ChunkEnd => {
                self.may_send_capability(Capability::ClipboardText)
                    || self.may_send_capability(Capability::ClipboardFiles)
            }
            _ => true,
        }
    }
}

fn known_capabilities(values: &[EnumValue<proto::Capability>]) -> BTreeSet<Capability> {
    values
        .iter()
        .filter_map(|value| match value.as_known() {
            Some(proto::Capability::ClipboardText) => Some(Capability::ClipboardText),
            Some(proto::Capability::ClipboardFiles) => Some(Capability::ClipboardFiles),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(min: u32, max: u32, key: [u8; 32], caps: &[i32]) -> proto::Hello {
        proto::Hello {
            proto_min: min,
            proto_max: max,
            public_key: key.to_vec(),
            session_nonce: vec![0; 16],
            capabilities: caps.iter().copied().map(EnumValue::from).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn overlap_uses_lower_max_and_intersects_known_caps() {
        let key = PublicKey::from([7; 32]);
        let local = hello(1, 3, [1; 32], &[1, 2, 99]);
        let peer = hello(2, 4, [7; 32], &[1, 99]);
        let result = negotiate(&local, &peer, &key).unwrap();
        assert_eq!(result.version, 3);
        assert_eq!(
            result.capabilities,
            BTreeSet::from([Capability::ClipboardText])
        );
    }

    #[test]
    fn disjoint_versions_are_rejected() {
        let key = PublicKey::from([7; 32]);
        assert_eq!(
            negotiate(&hello(1, 1, [1; 32], &[]), &hello(2, 3, [7; 32], &[]), &key),
            Err(HelloRejection::VersionDisjoint)
        );
    }

    #[test]
    fn key_mismatch_is_rejected() {
        let key = PublicKey::from([8; 32]);
        assert_eq!(
            negotiate(&hello(1, 1, [1; 32], &[]), &hello(1, 1, [7; 32], &[]), &key),
            Err(HelloRejection::KeyMismatch)
        );
    }

    #[test]
    fn malformed_nonce_is_rejected() {
        let key = PublicKey::from([7; 32]);
        let local = hello(1, 1, [1; 32], &[]);
        let mut peer = hello(1, 1, [7; 32], &[]);
        peer.session_nonce = vec![0; 15];
        assert_eq!(
            negotiate(&local, &peer, &key),
            Err(HelloRejection::Malformed)
        );
    }

    #[test]
    fn send_gate_applies_family_capabilities() {
        let gate = SendGate::new(Negotiated {
            version: 1,
            capabilities: BTreeSet::from([Capability::ClipboardFiles]),
        });
        assert!(gate.may_send_kind(FrameKind::PairStart));
        assert!(!gate.may_send_kind(FrameKind::ClipboardFetch));
        assert!(gate.may_send_kind(FrameKind::FileFetch));
        assert!(gate.may_send_kind(FrameKind::ClipboardSettled));
        assert!(gate.may_send_kind(FrameKind::ClipboardData));
        assert!(gate.may_send_kind(FrameKind::Chunk));
        assert!(!gate.may_send_kind(FrameKind::Unknown(0x99)));

        let text_only = SendGate::new(Negotiated {
            version: 1,
            capabilities: BTreeSet::from([Capability::ClipboardText]),
        });
        assert!(text_only.may_send_kind(FrameKind::ClipboardFetch));
        assert!(!text_only.may_send_kind(FrameKind::FileFetch));
        assert!(!text_only.may_send_kind(FrameKind::ClipboardSettled));
    }
}
