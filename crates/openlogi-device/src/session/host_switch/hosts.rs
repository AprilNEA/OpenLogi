//! The table is advisory. A device without `HostsInfo`, or one whose table
//! cannot be read, has no table, and the session then keeps the slot numbers
//! as they are.

use std::sync::Arc;

use hidpp::{
    device::Device,
    feature::{
        CreatableFeature,
        hosts_info::{HostIndex, HostsInfoFeature},
    },
    protocol::{
        DeviceIndex,
        v20::{self, FeatureIndex, Hidpp20Error},
    },
};
use openlogi_core::hid::HostSlot;
use tokio::time::timeout;
use tracing::debug;

use super::{HIDPP_OPERATION_TIMEOUT, timed_hidpp};
use crate::write::{host_slot_is_paired, read_host_friendly_name};

#[derive(Debug, Clone, PartialEq, Eq)]
enum HostPairing {
    Empty,
    /// A paired slot may have no friendly name.
    Paired(Option<String>),
}

/// Indexed by zero-based host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct HostTable(Vec<HostPairing>);

impl HostTable {
    pub(super) fn is_empty_slot(&self, host: HostSlot) -> bool {
        matches!(self.slot(host), Some(HostPairing::Empty))
    }

    pub(super) fn name(&self, host: HostSlot) -> Option<&str> {
        match self.slot(host) {
            Some(HostPairing::Paired(name)) => name.as_deref(),
            Some(HostPairing::Empty) | None => None,
        }
    }

    fn hosts_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = HostSlot> + 'a {
        (0..u8::MAX)
            .zip(&self.0)
            .filter(
                move |(_, slot)| matches!(slot, HostPairing::Paired(Some(stored)) if stored == name),
            )
            .filter_map(|(host, _)| HostSlot::new(host))
    }

    fn slot(&self, host: HostSlot) -> Option<&HostPairing> {
        self.0.get(usize::from(host.get()))
    }
}

const SET_HOST_FRIENDLY_NAME: u8 = 4;

pub(super) async fn locate_hosts_info(
    device: &mut Device,
) -> Option<(FeatureIndex, Arc<HostsInfoFeature>)> {
    match timed_hidpp(
        "locating hosts-info feature",
        device.root().get_feature(HostsInfoFeature::ID),
    )
    .await
    {
        Ok(Some(info)) => Some((
            info.index,
            device.add_feature::<HostsInfoFeature>(info.index),
        )),
        Ok(None) => None,
        Err(error) => {
            debug!(%error, "hosts-info lookup failed; slot names are unknown");
            None
        }
    }
}

pub(super) async fn read_host_table(device: &mut Device) -> Option<HostTable> {
    let (_, feature) = locate_hosts_info(device).await?;
    read_table(&feature).await
}

async fn read_table(feature: &HostsInfoFeature) -> Option<HostTable> {
    match timeout(HIDPP_OPERATION_TIMEOUT, read_slots(feature)).await {
        Ok(Ok(table)) => Some(table),
        Ok(Err(error)) => {
            debug!(?error, "hosts-info read failed; slot names are unknown");
            None
        }
        Err(_) => {
            debug!("hosts-info read timed out; slot names are unknown");
            None
        }
    }
}

/// A rename through this agent changes a name that the table holds. The
/// session therefore reads the table again after each rename, while the
/// keyboard is still on this host.
#[derive(Default)]
pub(super) struct KeyboardHosts {
    feature: Option<(FeatureIndex, Arc<HostsInfoFeature>)>,
    table: Option<HostTable>,
}

impl KeyboardHosts {
    pub(super) async fn locate(device: &mut Device) -> Self {
        Self {
            feature: locate_hosts_info(device).await,
            table: None,
        }
    }

    pub(super) fn feature_index(&self) -> Option<FeatureIndex> {
        self.feature.as_ref().map(|(index, _)| *index)
    }

    pub(super) fn table(&self) -> Option<&HostTable> {
        self.table.as_ref()
    }

    /// A failed read leaves no table, so that a departure keeps the slot
    /// numbers and does not use an old name.
    pub(super) async fn read(&mut self) {
        self.table = match &self.feature {
            Some((_, feature)) => read_table(feature).await,
            None => None,
        };
    }

    pub(super) fn forget(&mut self) {
        self.table = None;
    }

    #[cfg(test)]
    pub(super) fn with_table(table: HostTable) -> Self {
        Self {
            feature: None,
            table: Some(table),
        }
    }
}

/// An error reply uses feature index `0xff` and does not match.
pub(super) fn renames_host(
    message: &v20::Message,
    device_index: DeviceIndex,
    feature_index: FeatureIndex,
) -> bool {
    let header = message.header();
    header.device_index == device_index
        && header.feature_index == feature_index
        && header.function_id.to_lo() == SET_HOST_FRIENDLY_NAME
}

async fn read_slots(feature: &HostsInfoFeature) -> Result<HostTable, Hidpp20Error> {
    let info = feature.get_feature_info().await?;
    let mut slots = Vec::with_capacity(usize::from(info.host_count));
    for host in 0..info.host_count {
        let slot = feature.get_host_info(HostIndex::Slot(host)).await?;
        let name = if slot.name_len > 0 {
            read_host_friendly_name(
                feature,
                HostSlot::new(host).ok_or(Hidpp20Error::UnsupportedResponse)?,
                slot.name_len,
            )
            .await?
        } else {
            None
        };
        slots.push(if host_slot_is_paired(slot) {
            HostPairing::Paired(name)
        } else {
            HostPairing::Empty
        });
    }
    Ok(HostTable(slots))
}

/// Logi Options+ 2.8 moves a linked device to its paired slot whose
/// `HostsInfo` name equals the name that the keyboard stores for `host`, and
/// does not move it when no slot matches (reverse-engineered,
/// `feature_1815_hosts_infos::on_device_host_changed`). OpenLogi uses the
/// name only when the name is unambiguous, and keeps the slot number
/// otherwise, as it did before it read names.
pub(super) fn follower_host(
    keyboard: Option<&HostTable>,
    follower: Option<&HostTable>,
    host: HostSlot,
) -> HostSlot {
    let (Some(keyboard), Some(follower)) = (keyboard, follower) else {
        return host;
    };
    let Some(name) = keyboard.name(host) else {
        return host;
    };
    if keyboard.hosts_named(name).count() != 1 {
        return host;
    }
    let mut named = follower.hosts_named(name);
    match (named.next(), named.next()) {
        (Some(slot), None) => slot,
        _ => host,
    }
}

#[cfg(test)]
mod tests {
    use openlogi_core::hid::HostSlot;

    use super::{HostPairing, HostTable, follower_host};

    fn table(slots: &[Option<&str>]) -> HostTable {
        HostTable(
            slots
                .iter()
                .map(|name| match name {
                    Some(name) => HostPairing::Paired(Some((*name).to_owned())),
                    None => HostPairing::Empty,
                })
                .collect(),
        )
    }

    #[test]
    fn a_unique_name_moves_the_follower_to_the_slot_that_stores_it() {
        let keyboard = table(&[Some("Desk"), Some("Laptop"), None]);
        let follower = table(&[Some("Laptop"), Some("Desk"), None]);
        assert_eq!(
            follower_host(Some(&keyboard), Some(&follower), HostSlot::new(1).unwrap()),
            HostSlot::new(0).unwrap()
        );
        assert_eq!(
            follower_host(Some(&keyboard), Some(&follower), HostSlot::new(0).unwrap()),
            HostSlot::new(1).unwrap()
        );
    }

    #[test]
    fn the_slot_number_is_kept_when_the_name_does_not_settle_the_slot() {
        let keyboard = table(&[Some("Desk"), Some("Laptop"), None]);
        for (follower, why) in [
            (
                table(&[Some("Desk"), Some("Laptop"), None]),
                "the same slot stores it",
            ),
            (
                table(&[Some("Desk"), Some("Other"), None]),
                "no slot stores it",
            ),
            (
                table(&[Some("Laptop"), Some("Other"), Some("Laptop")]),
                "two slots store it",
            ),
        ] {
            assert_eq!(
                follower_host(Some(&keyboard), Some(&follower), HostSlot::new(1).unwrap()),
                HostSlot::new(1).unwrap(),
                "{why}"
            );
        }
    }

    #[test]
    fn a_name_that_two_keyboard_slots_store_keeps_the_slot_number() {
        let keyboard = table(&[Some("Mac"), Some("Mac"), None]);
        let follower = table(&[None, None, Some("Mac")]);
        assert_eq!(
            follower_host(Some(&keyboard), Some(&follower), HostSlot::new(1).unwrap()),
            HostSlot::new(1).unwrap()
        );
    }

    #[test]
    fn a_missing_name_or_table_keeps_the_slot_number() {
        let keyboard = table(&[Some("Desk"), None, None]);
        let follower = table(&[None, Some("Desk"), None]);
        assert_eq!(
            follower_host(Some(&keyboard), Some(&follower), HostSlot::new(1).unwrap()),
            HostSlot::new(1).unwrap()
        );
        assert_eq!(
            follower_host(None, Some(&follower), HostSlot::new(0).unwrap()),
            HostSlot::new(0).unwrap()
        );
        assert_eq!(
            follower_host(Some(&keyboard), None, HostSlot::new(0).unwrap()),
            HostSlot::new(0).unwrap()
        );
    }

    #[test]
    fn only_an_explicitly_empty_slot_is_empty() {
        let mut keyboard = table(&[Some("Desk"), None]);
        keyboard.0.push(HostPairing::Paired(None));
        assert!(!keyboard.is_empty_slot(HostSlot::new(0).unwrap()));
        assert!(keyboard.is_empty_slot(HostSlot::new(1).unwrap()));
        assert!(!keyboard.is_empty_slot(HostSlot::new(2).unwrap()));
        assert_eq!(keyboard.name(HostSlot::new(2).unwrap()), None);
        assert!(
            !keyboard.is_empty_slot(HostSlot::new(3).unwrap()),
            "a slot outside the table is not known to be empty"
        );
    }
}
