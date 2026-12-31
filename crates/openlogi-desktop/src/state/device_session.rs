use openlogi_core::device::ModelTransport;
use openlogi_core::hid::ReceiverProtocol;
use std::any::TypeId;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};

use super::disable_keys::DisableKeysDeviceState;
use super::light::LightDeviceState;
use super::smartshift::SmartShiftDeviceState;

/// Process-unique identity of a local write, never serialized over IPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct WriteId(u64);

impl WriteId {
    #[expect(
        clippy::expect_used,
        reason = "exhausting process-wide identities must stop rather than reuse a live write ID"
    )]
    pub(crate) fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(
            NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
                next.checked_add(1)
            })
            .expect("write identity space exhausted"),
        )
    }
}

/// Pending intent fences replies older than the newest accepted answer.
#[derive(Debug)]
pub(crate) struct WriteTracker<T = ()> {
    pending: BTreeMap<WriteId, T>,
}

impl<T> Default for WriteTracker<T> {
    fn default() -> Self {
        Self {
            pending: BTreeMap::new(),
        }
    }
}

impl<T> WriteTracker<T> {
    pub(crate) fn begin(&mut self, value: T) -> WriteId {
        let id = WriteId::next();
        self.pending.insert(id, value);
        id
    }

    pub(crate) fn finish(&mut self, id: WriteId) -> bool {
        if !self.pending.contains_key(&id) {
            return false;
        }
        self.pending.retain(|pending, _| *pending > id);
        true
    }

    pub(crate) fn finish_latest(&mut self, id: WriteId) -> bool {
        if !self.is_latest(id) {
            self.pending.remove(&id);
            return false;
        }
        self.finish(id)
    }

    pub(crate) fn is_latest(&self, id: WriteId) -> bool {
        self.pending.last_key_value().map(|(pending, _)| *pending) == Some(id)
    }

    pub(crate) fn get(&self, id: WriteId) -> Option<&T> {
        self.pending.get(&id)
    }

    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(crate) fn pending(&self) -> impl Iterator<Item = &T> {
        self.pending.values()
    }
}

/// An observed connection mode, without a hardware address or write authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ObservedConnection {
    Direct(ModelTransport),
    Receiver(ReceiverProtocol),
}

/// Never persisted: gone with the process. One row per device keeps
/// light-command status scoped to the device that produced it. A device absent
/// from the owning map is equivalent to every field here at its default. How
/// many snapshots in a row omitted a device is not here: it is the record's own
/// [`Presence`](super::devices::Presence).
#[derive(Debug, Default)]
pub(super) struct DeviceSession {
    /// For offline presentation only.
    pub(super) last_connection: Option<ObservedConnection>,
    pub(super) smartshift: SmartShiftDeviceState,
    pub(super) light: LightDeviceState,
    pub(super) disable_keys: DisableKeysDeviceState,
    pub(super) writes: HashMap<TypeId, WriteTracker>,
}

impl super::AppState {
    pub(super) fn has_pending_device_write<T: 'static>(&self, key: &super::DeviceKey) -> bool {
        self.devices
            .sessions
            .get(key)
            .and_then(|session| session.writes.get(&TypeId::of::<T>()))
            .is_some_and(WriteTracker::has_pending)
    }

    pub(super) fn begin_device_write<T: 'static>(&mut self, key: &super::DeviceKey) -> WriteId {
        self.devices
            .sessions
            .entry(key.clone())
            .or_default()
            .writes
            .entry(TypeId::of::<T>())
            .or_default()
            .begin(())
    }

    pub(super) fn finish_device_write<T: 'static>(
        &mut self,
        key: &super::DeviceKey,
        id: WriteId,
    ) -> bool {
        self.devices
            .sessions
            .get_mut(key)
            .and_then(|session| session.writes.get_mut(&TypeId::of::<T>()))
            .is_some_and(|writes| writes.finish_latest(id))
    }

    pub(super) fn finish_ordered_device_write<T: 'static>(
        &mut self,
        key: &super::DeviceKey,
        id: WriteId,
    ) -> Option<bool> {
        let writes = self
            .devices
            .sessions
            .get_mut(key)?
            .writes
            .get_mut(&TypeId::of::<T>())?;
        let newest = writes.is_latest(id);
        writes.finish(id).then_some(newest)
    }
}
