//! Which node connect/disconnect events concern a Logitech node.

use std::collections::HashSet;
use std::hash::Hash;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// The Logitech nodes whose removal has not been seen yet.
///
/// A removed node can no longer be queried, so this is what tells its removal
/// apart from another vendor's. It is not the handle cache: an enumeration
/// replaces that cache, and a removal can still be queued behind a later
/// enumeration that no longer lists the node.
///
/// Shared between enumerations and the hotplug stream, so it locks itself.
pub(super) struct LogitechNodes<Id> {
    nodes: Mutex<HashSet<Id>>,
}

impl<Id> Default for LogitechNodes<Id> {
    fn default() -> Self {
        Self {
            nodes: Mutex::new(HashSet::new()),
        }
    }
}

impl<Id: Eq + Hash> LogitechNodes<Id> {
    fn nodes(&self) -> MutexGuard<'_, HashSet<Id>> {
        self.nodes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Record the Logitech nodes of an enumeration, given as `(id, logitech)`
    /// pairs. A node it no longer lists stays until its removal is read.
    pub(super) fn enumerated(&self, nodes: impl IntoIterator<Item = (Id, bool)>) {
        self.nodes().extend(
            nodes
                .into_iter()
                .filter(|&(_, logitech)| logitech)
                .map(|(id, _)| id),
        );
    }

    /// Whether a node's arrival concerns Logitech.
    ///
    /// `logitech` is the arrival filter's answer when the node could be queried;
    /// `None` when it could not. An unqueried node counts, since hiding a
    /// Logitech arrival costs more than one extra rescan, and the rescan it
    /// causes records the node if it is one.
    pub(super) fn arrived(&self, id: Id, logitech: Option<bool>) -> bool {
        match logitech {
            None => true,
            Some(true) => {
                self.nodes().insert(id);
                true
            }
            Some(false) => false,
        }
    }

    /// Whether a node's removal concerns Logitech.
    pub(super) fn departed(&self, id: &Id) -> bool {
        self.nodes().remove(id)
    }
}

#[cfg(test)]
mod tests {
    use super::LogitechNodes;

    #[test]
    fn another_vendors_node_raises_nothing_either_way() {
        let nodes = LogitechNodes::default();
        nodes.enumerated([(1, false)]);
        assert!(!nodes.departed(&1), "an enumerated node of another vendor");
        assert!(!nodes.arrived(2, Some(false)));
        assert!(!nodes.departed(&2), "an arrived node of another vendor");
    }

    #[test]
    fn zero_vendor_hidpp_arrival_is_tracked() {
        let nodes = LogitechNodes::default();
        assert!(nodes.arrived(7, Some(true)));
        assert!(nodes.departed(&7));
    }

    #[test]
    fn zero_vendor_generic_collection_does_not_raise() {
        let nodes = LogitechNodes::default();
        assert!(!nodes.arrived(7, Some(false)));
        assert!(!nodes.departed(&7));
    }

    #[test]
    fn a_logitech_arrival_and_its_removal_each_raise_once() {
        let nodes = LogitechNodes::default();
        assert!(nodes.arrived(1, Some(true)));
        assert!(nodes.departed(&1));
        assert!(
            !nodes.departed(&1),
            "a repeated removal is not a new change"
        );
    }

    #[test]
    fn an_unqueried_arrival_raises_but_is_not_recorded() {
        let nodes = LogitechNodes::default();
        assert!(nodes.arrived(1, None));
        assert!(
            !nodes.departed(&1),
            "only the rescan it caused may record it"
        );
    }

    /// A node that answered its query with no devices is not one that could
    /// not be queried: nothing behind it is Logitech's.
    #[test]
    fn a_queried_node_without_devices_raises_nothing() {
        let nodes = LogitechNodes::default();
        assert!(!nodes.arrived(1, Some(false)));
        assert!(!nodes.departed(&1));
    }

    #[test]
    fn an_enumerated_logitech_nodes_removal_raises() {
        let nodes = LogitechNodes::default();
        nodes.enumerated([(1, true), (2, false)]);
        assert!(nodes.departed(&1));
    }

    #[test]
    fn a_removal_queued_behind_a_later_enumeration_still_raises() {
        let nodes = LogitechNodes::default();
        nodes.enumerated([(1, true)]);
        // The node left, and an enumeration ran before its removal was read.
        nodes.enumerated([]);
        assert!(nodes.departed(&1));
    }
}
