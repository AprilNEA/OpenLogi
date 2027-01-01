//! Report-rate read-back snapshot.

use nutype::nutype;
use serde::{Deserialize, Serialize};

/// How often a device sends movement reports, in whole hertz.
///
/// HID++ `0x8060 AdjustableReportRate` sets a report *interval* of 1–8 ms and
/// `0x8061 ExtendedAdjustableReportRate` one of seven rates from 125 Hz to
/// 8 kHz. Both map onto whole hertz rounded to the nearest (a 3 ms interval
/// is 333 Hz), and no two settings of either feature round to the same
/// value, so a rate names exactly one setting on the wire.
#[nutype(
    const_fn,
    derive(
        Debug,
        Clone,
        Copy,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        From,
        Into,
        Display,
        Serialize,
        Deserialize
    )
)]
pub struct ReportRate(u16);

/// A device's report rate and the rates it lets software choose.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportRateInfo {
    /// The rate the device reports at now.
    pub current: ReportRate,
    /// Every rate the device accepts on its current connection, ascending
    /// and without duplicates. The device layer never builds an empty list.
    #[serde(deserialize_with = "deserialize_supported")]
    pub supported: Vec<ReportRate>,
}

fn deserialize_supported<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ReportRate>, D::Error> {
    let mut supported = Vec::<ReportRate>::deserialize(deserializer)?;
    supported.sort_unstable();
    supported.dedup();
    if supported.is_empty() {
        return Err(serde::de::Error::custom(
            "report-rate list must not be empty",
        ));
    }
    Ok(supported)
}

impl ReportRateInfo {
    /// Whether the device accepts `rate` on its current connection.
    #[must_use]
    pub fn supports(&self, rate: ReportRate) -> bool {
        self.supported.contains(&rate)
    }
}

#[cfg(test)]
mod tests {
    use super::{ReportRate, ReportRateInfo};

    #[test]
    fn a_rate_is_whole_hertz() {
        let rate = ReportRate::new(1000);
        assert_eq!(u16::from(rate), 1000);
        assert_eq!(rate.to_string(), "1000");
    }

    #[test]
    fn supports_only_listed_rates() {
        let info = ReportRateInfo {
            current: ReportRate::new(1000),
            supported: vec![ReportRate::new(125), ReportRate::new(1000)],
        };
        assert!(info.supports(ReportRate::new(125)));
        assert!(info.supports(ReportRate::new(1000)));
        assert!(!info.supports(ReportRate::new(500)));
    }

    #[test]
    fn deserialization_normalizes_rates_and_rejects_empty_lists() {
        let info: ReportRateInfo =
            toml::from_str("current = 1000\nsupported = [1000, 125, 125]").unwrap();
        assert_eq!(
            info.supported,
            [ReportRate::new(125), ReportRate::new(1000)]
        );
        assert_eq!(
            toml::to_string(&info).unwrap(),
            "current = 1000\nsupported = [125, 1000]\n"
        );
        let error = toml::from_str::<ReportRateInfo>("current = 1000\nsupported = []").unwrap_err();
        assert!(
            error
                .to_string()
                .contains("report-rate list must not be empty")
        );
    }
}
