//! Events emitted by the `RgbEffects` feature (`0x8071`).
//!
//! Events `0`–`2` are decoded field by field. Event `3` is
//! reverse-engineered and its payload layout is unknown, so
//! [`RgbEffectsEvent::NvEffectSync`] carries the payload unparsed. Treat it
//! as a hint to re-read the non-volatile configuration with
//! [`get_nv_config`](super::RgbEffectsFeature::get_nv_config) (function
//! `3`). Events `4` and above are dropped.
//!
//! [`RgbEffectsEvent::PowerModeSetElsewhere`] is no numbered event: it is a
//! `setRgbPowerMode` response that answers no request of this channel.

use super::types::{
    ActivityEventType, CLUSTER_EFFECT_PARAM_COUNT, GetOrSet, PowerModeTarget, RgbPersistence,
    RgbPowerMode, be16,
};
use crate::{feature::DecodeEvent, protocol::v20};

/// Function id of `manageRgbPowerMode`, in requests and their responses.
pub(super) const MANAGE_POWER_MODE: u8 = 8;

/// Bit offset of the power-mode target in the cluster-effect flags byte.
const POWER_TARGET_SHIFT: u8 = 2;
/// Mask of the 2-bit fields packed into the cluster-effect flags byte.
const FLAGS_FIELD_MASK: u8 = 0b11;

/// An event emitted by [`RgbEffectsFeature`](super::RgbEffectsFeature).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub enum RgbEffectsEvent {
    /// A period effect reached a synchronization point.
    EffectSync {
        /// Cluster the event applies to; `0xff` means all clusters.
        cluster_index: u8,
        /// Current timing position within the period, in milliseconds.
        effect_counter: u16,
    },
    /// User activity started or its absence timed out.
    UserActivity(ActivityEventType),
    /// A cluster's effect changed; mirrors a `setRgbClusterEffect` request.
    ClusterChanged {
        /// Index of the cluster.
        cluster_index: u8,
        /// Index of the effect within the cluster.
        cluster_effect_index: u8,
        /// The effect parameters (meaning depends on the effect).
        params: [u8; CLUSTER_EFFECT_PARAM_COUNT],
        /// Persistence the effect was applied with.
        persistence: RgbPersistence,
        /// Power-mode target the effect applies to, or `None` when the device
        /// reported a value this crate does not model.
        power_mode: Option<PowerModeTarget>,
    },
    /// The device's stored (non-volatile) effect configuration may have
    /// changed (event `3`).
    ///
    /// REVERSE-ENGINEERED: Logi Options+ 2.8 (static analysis, not a spec)
    /// dispatches event `3` to a fourth handler, for NV-effect
    /// synchronization, beside its handlers for events `0`–`2`. The analysis
    /// did not recover the payload layout, so this variant names no field in
    /// it.
    ///
    /// Treat the event as a hint to re-read the stored configuration with
    /// [`get_nv_config`](super::RgbEffectsFeature::get_nv_config) (function
    /// `3`). No payload byte is known to identify what changed, so re-read
    /// every capability you depend on.
    ///
    /// The variant is non-exhaustive so that typed fields can join `payload`
    /// once the layout is known.
    #[non_exhaustive]
    NvEffectSync {
        /// The event payload, unparsed. A short report is zero-extended to
        /// 16 bytes, so trailing zeroes need not come from the device.
        payload: [u8; 16],
    },
    /// The device reported a `setRgbPowerMode` response that this channel did
    /// not ask for: another client set the mode.
    ///
    /// REVERSE-ENGINEERED: on Windows, Logitech's LampArray service
    /// (`logi_lamparray_service`) causes such a response, with software id
    /// `0xf` and the payload `01 00`, when the keyboard wakes and again about
    /// 4 s later. A G915 TKL and a PRO X TKL LIGHTSPEED send none on a wake
    /// while the service is stopped (#2751). With the service running, a wired
    /// PRO X TKL LIGHTSPEED (`046d:c352`) shows its onboard effect after the
    /// second one.
    PowerModeSetElsewhere {
        /// The mode, or `None` when the second payload byte names no mode this
        /// crate models. `None` does not rule out full power: a G915 TKL
        /// answers a full-power write with `01 00` too.
        mode: Option<RgbPowerMode>,
    },
}

/// Decodes an unsolicited `0x8071` event payload by its sub-id. Sub-ids `4`
/// and above return `None`.
pub(super) fn decode_event(sub_id: u8, payload: &[u8; 16]) -> Option<RgbEffectsEvent> {
    match sub_id {
        0 => Some(RgbEffectsEvent::EffectSync {
            cluster_index: payload[0],
            effect_counter: be16(payload, 1),
        }),
        1 => Some(RgbEffectsEvent::UserActivity(ActivityEventType::from(
            payload[0],
        ))),
        2 => {
            let mut params = [0; CLUSTER_EFFECT_PARAM_COUNT];
            params.copy_from_slice(&payload[2..2 + CLUSTER_EFFECT_PARAM_COUNT]);
            // The flags byte mirrors setRgbClusterEffect: persistence in the low
            // two bits, power-mode target in bits 2..=3.
            let flags = payload[2 + CLUSTER_EFFECT_PARAM_COUNT];
            Some(RgbEffectsEvent::ClusterChanged {
                cluster_index: payload[0],
                cluster_effect_index: payload[1],
                params,
                persistence: RgbPersistence::from_bits_retain(flags & FLAGS_FIELD_MASK),
                power_mode: PowerModeTarget::try_from(
                    (flags >> POWER_TARGET_SHIFT) & FLAGS_FIELD_MASK,
                )
                .ok(),
            })
        }
        3 => Some(RgbEffectsEvent::NvEffectSync { payload: *payload }),
        _ => None,
    }
}

impl DecodeEvent for RgbEffectsEvent {
    fn decode(sub_id: u8, payload: &[u8; 16]) -> Option<Self> {
        decode_event(sub_id, payload)
    }

    /// Decodes a `setRgbPowerMode` response. Every other response is dropped,
    /// and so is a read of the mode, which changes nothing.
    fn decode_foreign_response(response: &v20::Message) -> Option<Self> {
        if response.header().function_id.to_lo() != MANAGE_POWER_MODE {
            return None;
        }
        let payload = response.extend_payload();
        (payload[0] == u8::from(GetOrSet::Set)).then(|| Self::PowerModeSetElsewhere {
            mode: RgbPowerMode::try_from(payload[1]).ok(),
        })
    }
}
