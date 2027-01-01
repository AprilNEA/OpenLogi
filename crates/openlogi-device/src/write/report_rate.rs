//! HID++ report-rate reads and writes — `0x8061 ExtendedAdjustableReportRate`
//! (gaming mice that report faster than 1 kHz), with the original `0x8060
//! AdjustableReportRate` as the fallback.
//!
//! Both are presented in whole hertz ([`ReportRate`]). `0x8060` speaks report
//! intervals of 1–8 ms, rounded to the nearest hertz (3 ms is 333 Hz).
//! `0x8061` names one of seven rates from 125 Hz to 8 kHz and keeps one per
//! connection type, wired or gaming wireless. Its `setReportRate` takes no
//! connection type — it sets the rate of the connection the device is on — so
//! the read that lists and checks the rate names that same connection,
//! inferred from the HID++ index the device answers at: the direct
//! self-index `0xff` is the USB cable, a receiver slot the wireless link.
//! The rates the device lists come from `getActualReportRateList`, which the
//! specification defines for the current connection.
//!
//! A write asks only for a rate the device lists, is skipped when the device
//! already reports at it, and is read back afterwards: a device whose onboard
//! profile owns the rate acknowledges the write and keeps its own, which
//! surfaces as [`WriteError::ReportRateNotApplied`] instead of a success
//! nothing observed.

use std::ops::RangeInclusive;
use std::sync::Arc;

use hidpp::{
    device::Device,
    feature::{
        CreatableFeature as _,
        extended_report_rate::{
            ConnectionType, ExtendedReportRate, ExtendedReportRateFeature, ExtendedReportRateList,
        },
        report_rate::{ReportRateFeature, ReportRateList},
    },
};
use tracing::debug;

use crate::{DeviceIndex, SharedChannel};
use openlogi_core::hid::{ReportRate, ReportRateInfo};

use super::g700::{G700Link, g700_report_rate_info, set_g700_report_rate};
use super::{HidppOperation, WriteError, classify_hidpp_error, open_feature};

fn legacy_intervals_ms() -> RangeInclusive<u8> {
    1..=8
}

fn legacy_rate(interval_ms: u8) -> ReportRate {
    let interval_ms = u16::from(interval_ms.max(1));
    ReportRate::new((1000 + interval_ms / 2) / interval_ms)
}

fn legacy_interval(rate: ReportRate) -> Option<u8> {
    legacy_intervals_ms().find(|&interval_ms| legacy_rate(interval_ms) == rate)
}

/// Bit `n` is an interval of `n + 1` ms.
fn legacy_rates(list: ReportRateList) -> Vec<ReportRate> {
    legacy_intervals_ms()
        .rev()
        .filter(|interval_ms| list.bits() & (1 << (interval_ms - 1)) != 0)
        .map(legacy_rate)
        .collect()
}

/// The `0x8061` settings in wire order, slowest first.
const EXTENDED_RATES: [ExtendedReportRate; 7] = [
    ExtendedReportRate::Hz125,
    ExtendedReportRate::Hz250,
    ExtendedReportRate::Hz500,
    ExtendedReportRate::Hz1000,
    ExtendedReportRate::Hz2000,
    ExtendedReportRate::Hz4000,
    ExtendedReportRate::Hz8000,
];

/// 125 Hz doubled once per step.
fn extended_rate(setting: ExtendedReportRate) -> ReportRate {
    ReportRate::new(125 << u8::from(setting))
}

fn extended_setting(rate: ReportRate) -> Option<ExtendedReportRate> {
    EXTENDED_RATES
        .into_iter()
        .find(|&setting| extended_rate(setting) == rate)
}

/// Bit `n` is the `n`th setting. Bits past 8 kHz name no rate and are ignored.
fn extended_rates(list: ExtendedReportRateList) -> Vec<ReportRate> {
    EXTENDED_RATES
        .into_iter()
        .filter(|&setting| list.bits() & (1 << u8::from(setting)) != 0)
        .map(extended_rate)
        .collect()
}

fn connection_for(index: DeviceIndex) -> ConnectionType {
    if index == DeviceIndex::DIRECT {
        ConnectionType::Wired
    } else {
        ConnectionType::GamingWireless
    }
}

enum ReportRateControl {
    Extended {
        feature: Arc<ExtendedReportRateFeature>,
        connection: ConnectionType,
    },
    Legacy(Arc<ReportRateFeature>),
}

impl ReportRateControl {
    async fn open(device: &mut Device, index: DeviceIndex) -> Result<Self, WriteError> {
        match super::find_feature::<ExtendedReportRateFeature>(device).await? {
            Some(feature) => Ok(Self::Extended {
                feature,
                connection: connection_for(index),
            }),
            None => Ok(Self::Legacy(
                open_feature::<ReportRateFeature>(device).await?,
            )),
        }
    }

    fn feature_hex(&self) -> u16 {
        match self {
            Self::Extended { .. } => ExtendedReportRateFeature::ID,
            Self::Legacy(_) => ReportRateFeature::ID,
        }
    }

    async fn current(&self, operation: HidppOperation) -> Result<ReportRate, WriteError> {
        let classify = |e| classify_hidpp_error(e, operation, self.feature_hex());
        match self {
            Self::Extended {
                feature,
                connection,
            } => Ok(extended_rate(
                feature
                    .get_report_rate(*connection)
                    .await
                    .map_err(classify)?,
            )),
            Self::Legacy(feature) => Ok(legacy_rate(
                feature.get_report_rate().await.map_err(classify)?,
            )),
        }
    }

    /// A device that lists no rate answered nothing usable.
    async fn info(&self, operation: HidppOperation) -> Result<ReportRateInfo, WriteError> {
        let classify = |e| classify_hidpp_error(e, operation, self.feature_hex());
        let supported = match self {
            Self::Extended { feature, .. } => extended_rates(
                feature
                    .get_actual_report_rate_list()
                    .await
                    .map_err(classify)?,
            ),
            Self::Legacy(feature) => {
                legacy_rates(feature.get_report_rate_list().await.map_err(classify)?)
            }
        };
        if supported.is_empty() {
            return Err(WriteError::UnsupportedResponse {
                operation,
                feature_hex: self.feature_hex(),
            });
        }
        let current = self.current(operation).await?;
        Ok(ReportRateInfo { current, supported })
    }

    /// The caller has checked that the device lists `rate`.
    async fn write(&self, rate: ReportRate) -> Result<(), WriteError> {
        let unsupported = WriteError::ReportRateUnsupported { requested: rate };
        let classify =
            |e| classify_hidpp_error(e, HidppOperation::WriteReportRate, self.feature_hex());
        match self {
            Self::Extended { feature, .. } => feature
                .set_report_rate(extended_setting(rate).ok_or(unsupported)?)
                .await
                .map_err(classify),
            Self::Legacy(feature) => feature
                .set_report_rate(legacy_interval(rate).ok_or(unsupported)?)
                .await
                .map_err(classify),
        }
    }
}

async fn open_control(shared: &SharedChannel) -> Result<ReportRateControl, WriteError> {
    ReportRateControl::open(&mut shared.open().await?, shared.device_index()).await
}

/// Read the report rate and the rates the device lists. A G700 answers from
/// its live report-interval register.
pub async fn get_report_rate_info_on(shared: &SharedChannel) -> Result<ReportRateInfo, WriteError> {
    if let Some(link) = G700Link::on_shared(shared).await? {
        return g700_report_rate_info(&link).await;
    }
    open_control(shared)
        .await?
        .info(HidppOperation::ReadReportRate)
        .await
}

/// A rate the device does not list fails with
/// [`WriteError::ReportRateUnsupported`] before anything is written.
/// A G700 takes the rate in its live report-interval register; see
/// `g700::live` for why its onboard profile is left alone.
pub async fn set_report_rate_on(
    shared: &SharedChannel,
    rate: ReportRate,
) -> Result<ReportRateInfo, WriteError> {
    if let Some(link) = G700Link::on_shared(shared).await? {
        return set_g700_report_rate(&link, rate).await;
    }
    let index = shared.device_index();
    let control = open_control(shared).await?;
    let before = control.info(HidppOperation::WriteReportRate).await?;
    if !before.supports(rate) {
        return Err(WriteError::ReportRateUnsupported { requested: rate });
    }
    if before.current == rate {
        debug!(index = index.get(), %rate, "report rate already set");
        return Ok(before);
    }
    control.write(rate).await?;
    match control.current(HidppOperation::WriteReportRate).await {
        Ok(actual) if actual == rate => {
            debug!(index = index.get(), %rate, "report rate written");
            Ok(ReportRateInfo {
                current: actual,
                ..before
            })
        }
        Ok(actual) => Err(WriteError::ReportRateNotApplied {
            requested: rate,
            actual,
        }),
        Err(error) => {
            // The write itself was acknowledged. A rate change can make a
            // wireless link resynchronise, so a read straight after it may
            // time out; the DPI write treats its read-back the same way.
            debug!(index = index.get(), %rate, %error, "report rate written (read-back skipped)");
            Ok(ReportRateInfo {
                current: rate,
                ..before
            })
        }
    }
}

#[cfg(test)]
mod tests;
