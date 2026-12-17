//! Shared ownership of the agent's hardware backend and host-I/O policy.

use std::sync::Arc;

use openlogi_core::device::{BatteryInfo, CenturionVersion, LightState, StandaloneDevice};
use openlogi_core::hid::{EqBands, LightCommand, PairingError, SidetoneLevel, WriteError};
use openlogi_hid::backend::{HidBackend, HotplugStream};
use openlogi_hid::inventory::persist::ProbeCacheStore;
use openlogi_hid::pairing::ReceiverIdentityCache;
use openlogi_hid::{
    ChannelPool, DeviceIoGate, DeviceRoute, Enumerator, FileProbeCacheStore, InventoryError,
    LightWatch, LitraModel, PairingCommand, PairingEvent, ReceiverSelector,
};
use tokio::sync::mpsc;

/// One coherent source for every backend-dependent agent hardware service.
///
/// Production uses the process-wide native backend and device-I/O gate. Tests
/// and alternate hosts inject one backend identity and gate; their enumerator,
/// hotplug stream, standalone discovery, and channel pool all derive from it.
#[derive(Clone)]
pub struct HardwareContext {
    backend: Arc<dyn HidBackend>,
    device_io: DeviceIoGate,
    channel_pool: ChannelPool,
    probe_cache: Option<Arc<dyn ProbeCacheStore>>,
    receiver_identities: ReceiverIdentityCache,
}

impl HardwareContext {
    /// Build the production context over this process's native backend and
    /// lifecycle gate, with the usual file-backed probe cache when available.
    #[must_use]
    pub fn production() -> Self {
        let probe_cache = FileProbeCacheStore::in_data_dir()
            .map(|store| Arc::new(store) as Arc<dyn ProbeCacheStore>);
        Self::from_parts(
            openlogi_hid::host::backend(),
            openlogi_hid::host::device_io_gate(),
            probe_cache,
        )
    }

    /// Build an injected, memory-cache-only context over `backend` and
    /// `device_io`.
    #[must_use]
    pub fn injected(backend: Arc<dyn HidBackend>, device_io: DeviceIoGate) -> Self {
        Self::from_parts(backend, device_io, None)
    }

    /// Supply an explicit persistent probe-cache store.
    #[must_use]
    pub fn with_probe_cache(mut self, store: Arc<dyn ProbeCacheStore>) -> Self {
        self.probe_cache = Some(store);
        self
    }

    /// A read capability for the shared host-lifecycle gate.
    #[must_use]
    pub fn device_io(&self) -> DeviceIoGate {
        self.device_io.clone()
    }

    /// The shared route-opening channel pool derived from this context's
    /// backend.
    #[must_use]
    pub fn channel_pool(&self) -> ChannelPool {
        self.channel_pool.clone()
    }

    /// Apply one explicit semantic command to a standalone light through this
    /// context's backend and lifecycle gate.
    pub async fn apply_light(
        &self,
        route: &DeviceRoute,
        command: LightCommand,
    ) -> Result<(), WriteError> {
        super::light::cancel_light_reapply(route);
        super::light::apply_light(self, route, command).await
    }

    pub(crate) fn set_light_in_background(
        &self,
        target: Option<DeviceRoute>,
        light: &openlogi_core::config::LightSettings,
        capabilities: openlogi_core::device::LightCapabilities,
    ) {
        super::light::set_light_in_background(self, target, light, capabilities);
    }

    pub(crate) fn enumerator(&self) -> Enumerator {
        let enumerator = Enumerator::with_backend(Arc::clone(&self.backend))
            .with_receiver_identity_cache(self.receiver_identities.clone());
        match &self.probe_cache {
            Some(store) => enumerator.with_probe_cache(Arc::clone(store)),
            None => enumerator,
        }
    }

    pub(crate) fn watch_hotplug(&self) -> Result<HotplugStream, InventoryError> {
        openlogi_hid::inventory::hotplug::watch_hotplug(&*self.backend)
    }

    pub(crate) async fn enumerate_standalone(
        &self,
    ) -> Result<Vec<StandaloneDevice>, InventoryError> {
        openlogi_hid::inventory::standalone::enumerate_standalone(&*self.backend).await
    }

    pub(crate) async fn run_pairing(
        &self,
        target: ReceiverSelector,
        commands: mpsc::UnboundedReceiver<PairingCommand>,
        events: mpsc::UnboundedSender<PairingEvent>,
    ) -> Result<(), PairingError> {
        openlogi_hid::pairing::run_pairing_with_inventory(
            &*self.backend,
            target,
            commands,
            events,
            Some(&self.receiver_identities),
        )
        .await
    }

    /// Remove the device `route` reaches from its receiver's pairing table.
    pub async fn unpair(&self, route: &DeviceRoute) -> Result<(), PairingError> {
        openlogi_hid::pairing::unpair(&*self.backend, route).await
    }

    pub(super) async fn apply_litra(
        &self,
        route: &DeviceRoute,
        model: LitraModel,
        command: LightCommand,
    ) -> Result<Option<LightState>, WriteError> {
        openlogi_hid::write::apply_litra(&*self.backend, route, model, command).await
    }

    /// Watch the Litra `route` reaches for changes made on the light itself
    /// (`None` when only its raw report reaches it).
    pub(crate) async fn watch_litra(
        &self,
        route: &DeviceRoute,
        model: LitraModel,
    ) -> Result<Option<LightWatch>, WriteError> {
        openlogi_hid::write::watch_litra(&*self.backend, route, model).await
    }

    /// Read the sidetone level of the Centurion headset `route` reaches.
    pub(crate) async fn read_centurion_sidetone(
        &self,
        route: &DeviceRoute,
    ) -> Result<SidetoneLevel, WriteError> {
        openlogi_hid::write::read_centurion_sidetone(&*self.backend, route).await
    }

    /// Set the sidetone level of the Centurion headset `route` reaches, and
    /// return the level the headset confirms it settled on.
    pub(crate) async fn write_centurion_sidetone(
        &self,
        route: &DeviceRoute,
        level: SidetoneLevel,
    ) -> Result<SidetoneLevel, WriteError> {
        openlogi_hid::write::write_centurion_sidetone(&*self.backend, route, level).await
    }

    /// Read the battery state of the Centurion headset `route` reaches.
    pub(crate) async fn read_centurion_battery(
        &self,
        route: &DeviceRoute,
    ) -> Result<BatteryInfo, WriteError> {
        openlogi_hid::write::read_centurion_battery(&*self.backend, route).await
    }

    /// Read the inactive-time (auto-sleep) setting of the Centurion headset
    /// `route` reaches, in minutes.
    pub(crate) async fn read_centurion_inactive_time(
        &self,
        route: &DeviceRoute,
    ) -> Result<u8, WriteError> {
        openlogi_hid::write::read_centurion_inactive_time(&*self.backend, route).await
    }

    /// Set the inactive-time (auto-sleep) setting of the Centurion headset
    /// `route` reaches, and return the minutes it confirms.
    pub(crate) async fn write_centurion_inactive_time(
        &self,
        route: &DeviceRoute,
        minutes: u8,
    ) -> Result<u8, WriteError> {
        openlogi_hid::write::write_centurion_inactive_time(&*self.backend, route, minutes).await
    }

    /// Read the live mic-mute switch position of the Centurion headset
    /// `route` reaches. Read-only — this family's mic mute is a physical
    /// push-button, not a software setting.
    pub(crate) async fn read_centurion_mic_mute_status(
        &self,
        route: &DeviceRoute,
    ) -> Result<bool, WriteError> {
        openlogi_hid::write::read_centurion_mic_mute_status(&*self.backend, route).await
    }

    /// Read the mic-mute switch position of the Centurion headset `route`
    /// reaches, and keep listening for the presses it announces.
    pub(crate) async fn watch_centurion_mic_mute(
        &self,
        route: &DeviceRoute,
    ) -> Result<openlogi_hid::write::MicMuteWatch, WriteError> {
        openlogi_hid::write::watch_centurion_mic_mute(&*self.backend, route).await
    }

    /// Read the firmware/hardware version identifier of the Centurion
    /// headset `route` reaches.
    pub(crate) async fn read_centurion_version(
        &self,
        route: &DeviceRoute,
    ) -> Result<CenturionVersion, WriteError> {
        openlogi_hid::write::read_centurion_version(&*self.backend, route).await
    }

    /// Write a 10-band EQ curve to the Centurion headset `route` reaches.
    /// There is no confirmed value to return — see
    /// `openlogi_core::hid::eq`.
    pub(crate) async fn write_centurion_eq(
        &self,
        route: &DeviceRoute,
        eq: &EqBands,
    ) -> Result<(), WriteError> {
        openlogi_hid::write::write_centurion_eq(&*self.backend, route, eq).await
    }

    fn from_parts(
        backend: Arc<dyn HidBackend>,
        device_io: DeviceIoGate,
        probe_cache: Option<Arc<dyn ProbeCacheStore>>,
    ) -> Self {
        let channel_pool = ChannelPool::with_backend(Arc::clone(&backend));
        Self {
            backend,
            device_io,
            channel_pool,
            probe_cache,
            receiver_identities: ReceiverIdentityCache::default(),
        }
    }
}

#[cfg(test)]
#[path = "context/corpus_tests.rs"]
mod corpus_tests;
