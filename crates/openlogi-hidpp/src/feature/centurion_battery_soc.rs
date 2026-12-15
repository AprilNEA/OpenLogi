//! Implements `CenturionBatterySoc` (feature `0x0104`) for gaming headsets (e.g. PRO X 2 LIGHTSPEED).

use openlogi_hidpp_derive::Feature;

use crate::{feature::FeatureEndpoint, protocol::v20::Hidpp20Error};

/// Battery charging status reported by Centurion devices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CenturionChargingStatus {
    /// Discharging battery.
    Discharging,
    /// Recharging battery.
    Recharging,
    /// Fully charged battery.
    Full,
}

/// Battery state of charge reading from feature `0x0104`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CenturionBatteryInfo {
    /// Battery charge percentage (0-100).
    pub percentage: u8,
    /// Charging status.
    pub status: CenturionChargingStatus,
}

/// Implements the `CenturionBatterySoc` / `0x0104` feature.
#[derive(Clone, Feature)]
#[creatable(id = 0x0104, version = 0)]
pub struct CenturionBatterySocFeature {
    endpoint: FeatureEndpoint,
}

impl CenturionBatterySocFeature {
    /// Reads battery percentage and charging status.
    /// Function 0 reply format: [percentage, duplicate_percentage, status, ...]
    pub async fn get_battery_info(&self) -> Result<CenturionBatteryInfo, Hidpp20Error> {
        let reply = self.endpoint.call(0, [0; 3]).await?;
        Ok(parse_battery_info(&reply.extend_payload()))
    }
}

/// Decode function 0's reply. Every status byte has a meaning, so none is
/// refused.
///
/// No spec covers `0x0104`. The status mapping is reverse-engineered from
/// G HUB's handler (`feature_c0104_battery_soc::onBatteryStatusChange`):
/// zero is on battery, any other value is on external power, and 3 is full.
/// Measured on a G522: `00` discharging, `02` charging.
fn parse_battery_info(payload: &[u8; 16]) -> CenturionBatteryInfo {
    let status = match payload[2] {
        0 => CenturionChargingStatus::Discharging,
        3 => CenturionChargingStatus::Full,
        _ => CenturionChargingStatus::Recharging,
    };
    CenturionBatteryInfo {
        percentage: payload[0],
        status,
    }
}

#[cfg(test)]
mod tests {
    use super::{CenturionChargingStatus, parse_battery_info};

    fn status(byte: u8) -> CenturionChargingStatus {
        let mut payload = [0; 16];
        payload[..3].copy_from_slice(&[61, 60, byte]);
        let info = parse_battery_info(&payload);
        assert_eq!(info.percentage, 61);
        info.status
    }

    #[test]
    fn zero_is_on_battery_three_is_full_and_any_other_status_is_charging() {
        assert_eq!(status(0), CenturionChargingStatus::Discharging);
        assert_eq!(status(3), CenturionChargingStatus::Full);
        for byte in [1, 2, 4, 0x80, 0xff] {
            assert_eq!(
                status(byte),
                CenturionChargingStatus::Recharging,
                "{byte:#04x}"
            );
        }
    }
}
