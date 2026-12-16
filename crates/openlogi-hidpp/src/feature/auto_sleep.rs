//! Implements `AutoSleep` (feature `0x0108`): how long an idle device waits
//! before each sleep stage.
//!
//! No spec covers it. The function numbers are reverse-engineered from G HUB
//! (`getSleepTimer` 0, `setSleepTimer` 1, `getSleepState` 2), as is the
//! layout: three bytes, the shutdown, shallow-sleep and deep-sleep timeouts,
//! the last two only from versions 3 and 4. G HUB's settings label the
//! shutdown timeout in minutes and write 0 for "never". A G522 (`046d:0b18`,
//! version 4) reads `1e 01 10` and takes any shutdown timeout from 0 to 60.

use openlogi_hidpp_derive::Feature;

use crate::{feature::FeatureEndpoint, protocol::v20::Hidpp20Error};

/// Implements the `AutoSleep` / `0x0108` feature.
#[derive(Clone, Feature)]
#[creatable(id = 0x0108, version = 0)]
pub struct AutoSleepFeature {
    endpoint: FeatureEndpoint,
}

/// The three raw timeouts of [`AutoSleepFeature`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SleepTimer {
    /// Minutes idle before the device turns off; 0 never.
    pub shutdown: u8,
    /// The shallow-sleep timeout, in a unit nothing documents.
    pub shallow: u8,
    /// The deep-sleep timeout, in a unit nothing documents.
    pub deep: u8,
}

impl AutoSleepFeature {
    /// Reads the three timeouts.
    pub async fn get_sleep_timer(&self) -> Result<SleepTimer, Hidpp20Error> {
        let payload = self.endpoint.call(0, [0; 3]).await?.extend_payload();
        Ok(SleepTimer {
            shutdown: payload[0],
            shallow: payload[1],
            deep: payload[2],
        })
    }

    /// Sets the three timeouts. Write back the shallow and deep timeouts
    /// [`Self::get_sleep_timer`] read to change only the shutdown timeout.
    pub async fn set_sleep_timer(&self, timer: SleepTimer) -> Result<(), Hidpp20Error> {
        self.endpoint
            .call(1, [timer.shutdown, timer.shallow, timer.deep])
            .await?;
        Ok(())
    }
}
