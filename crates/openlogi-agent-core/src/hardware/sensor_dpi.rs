//! The DPI each mouse's sensor counts at, as far as the writes that reached
//! it tell.
//!
//! [`SensorDpis::write`] is the only way to write a DPI here, so a reading
//! also follows precision mode and a held DPI shift.
//! [`DpiCycles`](crate::DpiCycles) keeps the DPI that config or an action
//! chose, which those two leave alone.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use openlogi_hid::{DeviceRoute, Dpi, DpiTarget, SharedChannel, WriteError};

/// What one connection of a mouse took last.
type Reading = Arc<Mutex<Option<Dpi>>>;

#[derive(Clone, Default)]
pub(crate) struct SensorDpis(Arc<Mutex<HashMap<DeviceRoute, Reading>>>);

impl SensorDpis {
    /// `None` until a write reaches the mouse after it connects.
    pub(crate) fn get(&self, route: &DeviceRoute) -> Option<Dpi> {
        let reading = self.lock().get(route).cloned()?;
        *reading.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The mouse is back at its onboard DPI. A write still running keeps the
    /// reading of the connection it started on, so it cannot fill the new one.
    pub(crate) fn reconnected(&self, route: &DeviceRoute) {
        self.lock().remove(route);
    }

    /// Returns the DPI written, or `None` when [`DpiTarget::Default`] finds no
    /// default.
    pub(crate) async fn write(
        &self,
        shared: &SharedChannel,
        target: DpiTarget,
    ) -> Result<Option<Dpi>, WriteError> {
        let reading = Arc::clone(self.lock().entry(shared.route().clone()).or_default());
        let written = openlogi_hid::set_dpi_target_on(shared, target).await?;
        if let Some(dpi) = written {
            *reading.lock().unwrap_or_else(PoisonError::into_inner) = Some(dpi);
        }
        Ok(written)
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<DeviceRoute, Reading>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use openlogi_hid::ChannelRegistry;

    use super::*;
    use crate::test_support::{in_time, publish_dpi_mouse};

    fn route() -> DeviceRoute {
        DeviceRoute::Bolt {
            receiver_uid: "AA00".into(),
            slot: 1,
        }
    }

    #[tokio::test]
    async fn a_write_that_outlives_its_connection_leaves_the_new_one_unknown() {
        let sensors = SensorDpis::default();
        let registry = ChannelRegistry::default();
        let reconnects = AtomicBool::new(true);
        let during_write = sensors.clone();
        publish_dpi_mouse(&registry, route(), move || {
            if reconnects.swap(false, Ordering::SeqCst) {
                during_write.reconnected(&route());
            }
            true
        })
        .await;
        let shared = registry.lookup(&route()).unwrap();

        let target = DpiTarget::Value(Dpi::new(1600));
        assert_eq!(
            in_time("the first write", sensors.write(&shared, target))
                .await
                .unwrap(),
            Some(Dpi::new(1600))
        );
        assert_eq!(sensors.get(&route()), None);

        in_time("the second write", sensors.write(&shared, target))
            .await
            .unwrap();
        assert_eq!(sensors.get(&route()), Some(Dpi::new(1600)));
    }

    #[tokio::test]
    async fn a_rejected_write_keeps_the_dpi_before_it() {
        let sensors = SensorDpis::default();
        let registry = ChannelRegistry::default();
        let accepts = AtomicBool::new(true);
        publish_dpi_mouse(&registry, route(), move || {
            accepts.swap(false, Ordering::SeqCst)
        })
        .await;
        let shared = registry.lookup(&route()).unwrap();

        in_time(
            "the accepted write",
            sensors.write(&shared, DpiTarget::Lowest),
        )
        .await
        .unwrap();
        in_time(
            "the rejected write",
            sensors.write(&shared, DpiTarget::Value(Dpi::new(1600))),
        )
        .await
        .unwrap_err();
        assert_eq!(sensors.get(&route()), Some(Dpi::new(800)));
    }
}
