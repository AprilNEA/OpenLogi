//! Device-list construction and selection helpers for [`super::AppState`].

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashSet};

use openlogi_camera::{Camera, PanTilt};
use openlogi_core::config::{Config, DeviceConfig, DeviceIdentity, canonical_device_key};
use openlogi_core::device::{
    BatteryInfo, Capabilities, DeviceInventory, DeviceKind, DeviceModelInfo, DeviceTransports,
    LightCapabilities, PairedDevice, StandaloneDevice, prettify_codename,
};
use openlogi_core::device_order::{
    DeviceIdentity as RouteIdentity, DeviceStableId, PhysicalDeviceKey,
};
use openlogi_core::hid::{
    DeviceRoute, KeypadDescriptor, LOGITECH_VENDOR_ID, ReceiverBrand, find_receiver,
};
use tracing::debug;

use super::device_key::DeviceKey;
use super::device_session::ObservedConnection;
use crate::services::assets::{AssetResolver, ResolvedAsset};

pub(super) mod presence;

pub(crate) use presence::{Link, Presence};

/// One paired device with everything the UI needs to switch to it in O(1):
/// its settings and runtime identities, display name, resolved asset (PNG +
/// metadata, or `None` for the synthetic fallback), and the [`DeviceRoute`]
/// HID++ writes / capture target.
///
/// The `kind` / `slot` / `battery` fields and the listed link of
/// [`Self::presence`] mirror the source
/// [`PairedDevice`](openlogi_core::device::PairedDevice) so the gallery can
/// render straight from the device list — the list is the single source of
/// truth for "which devices exist", keeping gallery order aligned with the
/// active selection in [`super::device_store::DeviceStore`].
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceRecord {
    /// Key used for persisted hardware settings. A serial-less camera uses a
    /// model-scoped key here, so use [`Self::record_key`] when one user-facing
    /// record must be distinguished from another.
    pub config_key: String,
    /// The key this device's settings ultimately belong under — derived from
    /// the device's own identity, not from the route it was reached on.
    ///
    /// Usually equal to [`Self::config_key`]. They differ for exactly as long
    /// as the settings still live under a pre-schema-5 route key that the
    /// load migration could not rename (`receiver:`, `raw:`): `config_key`
    /// then names where they are *now* and this names where
    /// [`Config::adopt_route`] will move them. `None` for a record with no
    /// identity-derived key of its own — a camera, an offline placeholder, a
    /// transient probe, the dev-only demo keyboard.
    pub(crate) canonical_key: Option<String>,
    /// Whether `config_key` identifies one physical device and may be written
    /// to configuration. False for a direct/routeless all-zero unit identity.
    pub(crate) persistent: bool,
    /// Key of the route this record was reached by — [`DeviceStableId::route_key`].
    /// A record with no route of its own (a camera, an offline placeholder,
    /// or the dev-only demo keyboard) repeats [`Self::config_key`] here
    /// instead.
    pub route_key: String,
    /// Stable model key used only for asset/model lookup and diagnostics.
    pub model_key: String,
    /// Hardware model name, unaffected by the user's per-device alias.
    pub model_name: String,
    /// Effective user-facing name: the configured alias, or [`Self::model_name`].
    pub display_name: String,
    pub asset: Option<ResolvedAsset>,
    pub model_info: Option<DeviceModelInfo>,
    pub codename: Option<String>,
    /// The agent's [`PairedDevice::wpid`]. `None` when the agent read none,
    /// and for a record with no paired device behind it: a camera, a
    /// standalone device, an offline placeholder, the dev-only demo keyboard.
    ///
    /// [`PairedDevice::wpid`]: openlogi_core::device::PairedDevice::wpid
    pub wpid: Option<u16>,
    pub serial_number: Option<String>,
    pub unit_id: [u8; 4],
    /// Standalone driver family, if this is a non-HID++ record.
    pub driver_id: Option<String>,
    /// Model-level asset registry identity for standalone devices.
    pub registry_model_id: Option<String>,
    pub route: Option<DeviceRoute>,
    /// Marketed family of the receiver behind `route`, kept separate from the
    /// Unifying-compatible protocol used to address Nano and Lightspeed slots.
    pub receiver_brand: Option<ReceiverBrand>,
    /// OS capture id for cameras (AVFoundation uniqueID / DirectShow path).
    /// Distinct from [`Self::config_key`], which prefers the port-stable USB
    /// serial. `None` for HID++ devices (those open via [`Self::route`]).
    pub capture_id: Option<String>,
    /// How a camera's pan and tilt move its picture ([`Camera::pan_tilt`]).
    /// `None` for every record that is not a camera.
    pub camera_pan_tilt: Option<PanTilt>,
    pub kind: DeviceKind,
    /// Configuration capabilities from the device's HID++ feature table.
    /// Continuity across sleep lives in the hid layer: its probe cache keeps
    /// serving the last-known capabilities for a known-but-offline device, so
    /// this is `None` only for a device never probed since the agent started —
    /// and the UI then falls back to [`Self::capabilities_or_presumed`].
    pub capabilities: Option<Capabilities>,
    /// The agent's [`PairedDevice::hidpp10`]: the device answered as HID++
    /// 1.0, so [`Self::capabilities`] is `None` although it was probed.
    /// `false` for a record with no HID++ device behind it.
    ///
    /// [`PairedDevice::hidpp10`]: openlogi_core::device::PairedDevice::hidpp10
    pub hidpp10: bool,
    /// Capabilities for standalone non-HID++ controls such as Litra lights.
    pub light_capabilities: Option<LightCapabilities>,
    pub slot: u8,
    /// Where the device stands against the latest inventory merge: listed
    /// online or offline, or grace-kept after the snapshot left it out.
    /// Read it through [`Self::is_online`] and [`Self::addressable_route`].
    pub(crate) presence: Presence,
    pub battery: Option<BatteryInfo>,
    /// The agent's [`PairedDevice::settings_revision`]: a move between two
    /// snapshots of one route means the device changed a setting itself.
    /// `0` for a record with no HID++ device behind it.
    ///
    /// [`PairedDevice::settings_revision`]: openlogi_core::device::PairedDevice::settings_revision
    pub settings_revision: u64,
    /// Other slots on this record's receiver that pair the same physical
    /// device and are offline: leftovers from pairing it again, folded into
    /// this card by [`collapse_duplicate_pairings`] and offered for removal.
    /// Ordered by slot. Empty for everything else.
    pub(crate) stale_pairings: Vec<DeviceRoute>,
}

impl DeviceRecord {
    /// [`Self::capabilities`], or the set presumed when none is measured:
    /// from the kind, or only the host-side set for a HID++ 1.0 device, whose
    /// DPI or lighting control would have no effect (#2161).
    #[must_use]
    pub fn capabilities_or_presumed(&self) -> Capabilities {
        self.capabilities.unwrap_or_else(|| {
            if self.hidpp10 {
                Capabilities::presumed_for_hidpp10(self.kind)
            } else {
                Capabilities::presumed_from_kind(self.kind)
            }
        })
    }

    /// Typed key for `AppState`'s per-device UI caches (DPI/SmartShift load
    /// state, standalone-light overrides, write lifecycles). Wraps
    /// [`Self::config_key`] — see [`DeviceKey`].
    pub(crate) fn device_key(&self) -> DeviceKey {
        DeviceKey::of_record(&self.config_key)
    }

    /// Return the configuration key only when it is safe to persist settings.
    pub(super) fn persistent_config_key(&self) -> Option<&str> {
        self.persistent.then_some(self.config_key.as_str())
    }

    /// Whether this record may participate in persistent configuration.
    pub(super) fn is_persistent(&self) -> bool {
        self.persistent
    }

    /// Key used to reconcile this live source across inventory snapshots.
    ///
    /// HID++ devices use [`Self::config_key`]. Cameras may share a model-scoped
    /// config key (two serial-less units of the same model), so they reconcile
    /// on the OS capture id instead — settings still persist under `config_key`.
    pub(super) fn inventory_key(&self) -> String {
        if self.kind == DeviceKind::Camera
            && let Some(id) = self.capture_id.as_deref().filter(|s| !s.is_empty())
        {
            return format!("cam-live:{id}");
        }
        self.config_key.clone()
    }

    /// Key for user-facing state such as selection, routing, and aliases.
    ///
    /// A camera with a USB serial uses its port-stable settings key. Serial-less
    /// same-model cameras have no unique hardware settings key, so their
    /// user-facing state follows the OS capture id instead of conflating both
    /// live records.
    pub(crate) fn record_key(&self) -> String {
        if self.kind == DeviceKind::Camera
            && self
                .serial_number
                .as_deref()
                .is_none_or(|serial| serial.trim().is_empty())
        {
            return self.inventory_key();
        }
        self.config_key.clone()
    }
}

impl super::AppState {
    /// The known keypad the selected device is ([`DeviceRoute::keypad`]), or
    /// `None` for any other device — a number pad among them: the keypad's
    /// grid and paging keys are its identity fact, not every number pad's.
    ///
    /// Online, the live route answers. Offline there is none, so the routes
    /// the saved entry's `links` record answer instead, and an unplugged
    /// keypad keeps its keys and app profiles.
    #[must_use]
    pub fn current_keypad(&self) -> Option<&'static KeypadDescriptor> {
        let record = self.current_record()?;
        if let Some(route) = &record.route {
            return route.keypad();
        }
        self.config
            .devices
            .get(&record.config_key)?
            .links
            .keys()
            .filter_map(|key| DeviceStableId::direct_route_of_key(key))
            .find_map(|route| route.keypad())
    }

    /// Presentation-only connection mode last observed for an offline device.
    /// After restart, only a sole recorded link is unambiguous: the saved link
    /// index has no chronology. Never restore a hardware-write route from history.
    pub(crate) fn offline_connection(&self, record: &DeviceRecord) -> Option<ObservedConnection> {
        if record.route.is_some() {
            return None;
        }
        if let Some(transport) = self
            .devices
            .sessions
            .get(&record.device_key())
            .and_then(|session| session.last_connection)
        {
            return Some(transport);
        }
        let mut links = self.config.devices.get(&record.config_key)?.links.keys();
        let link = links.next()?;
        if links.next().is_some() {
            return None;
        }
        let DeviceRoute::Direct {
            vendor_id,
            product_id,
        } = DeviceStableId::direct_route_of_key(link)?
        else {
            return None;
        };
        if vendor_id != LOGITECH_VENDOR_ID {
            return None;
        }
        record
            .model_info
            .as_ref()?
            .transport_for_product_id(product_id)
            .map(ObservedConnection::Direct)
    }
}

/// Persisted non-empty product name for a device, checking `config_key`
/// first and falling back to `canonical_key` while route adoption is pending.
pub(super) fn persisted_display_name(
    config: &Config,
    config_key: &str,
    canonical_key: Option<&str>,
) -> Option<String> {
    let lookup = |key| {
        config
            .device_identity(key)
            .map(|identity| identity.display_name.trim())
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    };
    lookup(config_key).or_else(|| canonical_key.and_then(lookup))
}

/// Resolve the name a receiver-paired device should show.
///
/// The asset catalog can lag the first inventory refresh. Until it answers,
/// prefer the product name a previous pass persisted over the firmware
/// codename, so the gallery never downgrades a known device.
fn paired_display_name(
    asset: Option<&ResolvedAsset>,
    config: &Config,
    config_key: &str,
    canonical_key: Option<&str>,
    paired: &PairedDevice,
) -> String {
    asset
        .map(|a| a.display_name.clone())
        .or_else(|| persisted_display_name(config, config_key, canonical_key))
        .or_else(|| paired.codename.as_deref().map(prettify_codename))
        .unwrap_or_else(|| {
            tr!("device.receiver_slot_number", number => paired.slot.to_string()).to_string()
        })
}

/// Build a [`DeviceRecord`] for one receiver-paired slot.
fn paired_record(
    inv: &DeviceInventory,
    paired: &PairedDevice,
    resolver: &AssetResolver,
    config: &Config,
) -> DeviceRecord {
    let route = DeviceRoute::for_slot(inv, paired.slot);
    let receiver_brand =
        find_receiver(inv.receiver.vendor_id, inv.receiver.product_id).map(|r| r.brand);
    let (model_key, asset, model_info, codename, serial_number, unit_id) =
        if let Some(model) = paired.model_info.as_ref() {
            let asset = resolver.resolve(model, paired.codename.as_deref());
            (
                model.model_key(),
                asset,
                Some(model.clone()),
                paired.codename.clone(),
                model.serial_number.clone(),
                model.unit_id,
            )
        } else {
            // No HID++ 2.0 model info — HID++ 1.0 device or feature walk
            // timed out. Surface the device anyway using the wpid (or slot
            // as a last-resort model key) so it appears in the gallery
            // with a stable display fallback.
            let key = paired.wpid.map_or_else(
                || format!("slot{}", paired.slot),
                |w| format!("wpid{w:04x}"),
            );
            (key, None, None, paired.codename.clone(), None, [0u8; 4])
        };
    let stable_id = DeviceStableId::from_parts(
        route.as_ref(),
        paired.slot,
        serial_number.as_deref(),
        unit_id,
    );
    let identity = RouteIdentity::from_parts(serial_number.as_deref(), unit_id);
    let (config_key, persistent) = config
        .resolve_device_key(&stable_id, paired.online.then_some(&identity))
        .map_or_else(
            || (stable_id.runtime_key(), false),
            |key| (key.into_string(), true),
        );
    let canonical_key = canonical_device_key(&stable_id, paired.online.then_some(&identity))
        .map(PhysicalDeviceKey::into_string);
    let route_key = stable_id.route_key();

    let display_name = paired_display_name(
        asset.as_ref(),
        config,
        &config_key,
        canonical_key.as_deref(),
        paired,
    );
    let kind = effective_kind(paired.kind, asset.as_ref().and_then(|a| a.kind));
    DeviceRecord {
        config_key,
        canonical_key,
        persistent,
        route_key,
        model_key,
        model_name: display_name.clone(),
        display_name,
        asset,
        model_info,
        codename,
        wpid: paired.wpid,
        serial_number,
        unit_id,
        driver_id: None,
        registry_model_id: None,
        route,
        receiver_brand,
        capture_id: None,
        camera_pan_tilt: None,
        kind,
        capabilities: paired.capabilities,
        hidpp10: paired.hidpp10,
        light_capabilities: None,
        slot: paired.slot,
        presence: Presence::listed(paired.online),
        battery: paired.battery.clone(),
        settings_revision: paired.settings_revision,
        stale_pairings: Vec::new(),
    }
}

/// Build the gallery's device list as the **union** of the live inventory and
/// the persisted set of devices we've seen before.
///
/// Live devices come from `inventories` (the agent's current HID++ probe).
/// Every device the user has previously seen online but that is *absent* from
/// this snapshot — asleep, or not yet re-probed after a cold start — is added
/// back as an offline placeholder from [`Config::known_identities`]. This is
/// what makes the list independent of whether a probe wins its timing race: a
/// known device (with its Pointer/Buttons panels) is always shown, and the live
/// probe only *enriches* it (online state, battery, asset photo) rather than
/// *gating* whether it appears at all. See issue #159. Placeholders that are
/// unreachable (their receiver is unplugged), structurally transient, or a
/// legacy same-model duplicate are suppressed — see [`append_offline_known`]
/// (#271/#280/#387).
pub(super) fn build_device_list(
    inventories: &[DeviceInventory],
    standalone: &[StandaloneDevice],
    resolver: &AssetResolver,
    config: &Config,
    cameras: &[Camera],
) -> Vec<DeviceRecord> {
    let mut list = Vec::new();
    for inv in inventories {
        for paired in &inv.paired {
            list.push(paired_record(inv, paired, resolver, config));
        }
    }
    let folded_keys = collapse_duplicate_pairings(&mut list, config);
    append_standalone(&mut list, standalone, resolver, config);
    #[cfg(debug_assertions)]
    if std::env::var_os("OPENLOGI_DEMO_KEYBOARD").is_some() {
        list.push(demo_keyboard());
    }
    let present_receivers: HashSet<String> = inventories
        .iter()
        .filter_map(|inv| inv.receiver.unique_id.as_deref())
        .map(str::to_ascii_lowercase)
        .collect();
    let known = config
        .known_identities()
        .filter(|(key, _)| !folded_keys.contains(*key));
    append_offline_known(&mut list, known, resolver, &present_receivers, config);
    // Cameras are UVC, not HID++, so they come from a parallel discovery path
    // (AVFoundation on macOS) rather than the receiver inventory. The caller
    // enumerates them off the UI thread — discovery is too slow for the render
    // path — so this assembly stays pure; the merge in
    // `super::AppState::refresh_inventories` reconciles them by inventory key.
    for camera in cameras {
        list.push(camera_record(camera, resolver));
    }
    apply_custom_names(&mut list, config);
    append_virtual_gamepads(&mut list, config);
    sort_device_list(&mut list);
    list
}

/// The [`DeviceRecord::model_key`] of a record that stands for a mouse's
/// virtual gamepad. No hardware model has it.
const VIRTUAL_GAMEPAD_MODEL_KEY: &str = "openlogi:virtual-gamepad";

/// Prefixed to a mouse's config key, the key of its virtual gamepad's
/// record. Never a config entry of its own: the pad's settings live in the
/// mouse's.
const VIRTUAL_GAMEPAD_KEY_PREFIX: &str = "gamepad:";

impl DeviceRecord {
    /// The config key of the mouse this record's virtual gamepad stands for,
    /// or `None` for a record of hardware.
    pub(crate) fn virtual_gamepad_of(&self) -> Option<&str> {
        if self.model_key != VIRTUAL_GAMEPAD_MODEL_KEY {
            return None;
        }
        self.config_key.strip_prefix(VIRTUAL_GAMEPAD_KEY_PREFIX)
    }
}

/// Add a card for every listed mouse whose virtual gamepad is on
/// ([`Config::virtual_gamepad`]), named as the mouse is. The pad exists for
/// as long as the agent runs, so it is online even while the mouse sleeps,
/// until [`show_missing_virtual_gamepads_offline`] learns the agent could
/// not create it.
fn append_virtual_gamepads(list: &mut Vec<DeviceRecord>, config: &Config) {
    let pads: Vec<DeviceRecord> = list
        .iter()
        .filter(|mouse| {
            mouse.is_persistent() && config.virtual_gamepad(&mouse.config_key).is_some()
        })
        .map(virtual_gamepad_record)
        .collect();
    list.extend(pads);
}

/// Show offline each virtual gamepad card whose pad the agent reports it
/// does not have: it could not create the device (no `/dev/uinput` access,
/// or a macOS build without the HID virtual-device entitlement). `present`
/// is `None` until the agent first reports, which leaves every card as
/// listed. The card stays, so the user can still reach its settings.
pub(super) fn show_missing_virtual_gamepads_offline(
    list: &mut [DeviceRecord],
    present: Option<&[String]>,
) {
    let Some(present) = present else {
        return;
    };
    for record in list {
        if let Some(mouse) = record.virtual_gamepad_of()
            && !present.iter().any(|key| key == mouse)
        {
            record.presence = Presence::Listed(Link::Offline);
        }
    }
}

fn virtual_gamepad_record(mouse: &DeviceRecord) -> DeviceRecord {
    DeviceRecord {
        model_key: VIRTUAL_GAMEPAD_MODEL_KEY.to_owned(),
        config_key: format!("{VIRTUAL_GAMEPAD_KEY_PREFIX}{}", mouse.config_key),
        canonical_key: None,
        // Not persistent: selecting it must not make it the agent's selected
        // device, and it has no identity or name of its own to save.
        persistent: false,
        route_key: format!("{VIRTUAL_GAMEPAD_KEY_PREFIX}{}", mouse.config_key),
        model_name: mouse.model_name.clone(),
        display_name: mouse.display_name.clone(),
        asset: None,
        model_info: None,
        codename: None,
        wpid: None,
        serial_number: None,
        unit_id: [0; 4],
        driver_id: None,
        registry_model_id: None,
        route: None,
        receiver_brand: None,
        capture_id: None,
        kind: DeviceKind::Gamepad,
        capabilities: None,
        hidpp10: false,
        light_capabilities: None,
        slot: 0,
        presence: Presence::Listed(Link::Online),
        battery: None,
        settings_revision: 0,
        stale_pairings: Vec::new(),
    }
}

/// Fold the offline slots that pair one physical device to the same receiver
/// into a single card.
///
/// A receiver keeps a pairing until it is told to drop it, so pairing a
/// device to it again leaves the old slot behind — answering with the same
/// unit id, and with the same serial from the probe cache. Shown as is, one
/// keyboard becomes three cards. The card that stays is the online slot, else
/// the slot whose key is the device's own identity (the one that owns its
/// settings), else a slot whose key holds saved settings, else the lowest
/// slot; the other offline slots become its
/// [`DeviceRecord::stale_pairings`]. An online duplicate is never folded: a
/// live link is not a leftover. Slots on different receivers stay separate
/// cards, since a second receiver can be a deliberate Easy-Switch host.
///
/// Returns the config keys of the folded slots, so a saved identity under one
/// of them does not come back as an offline placeholder.
fn collapse_duplicate_pairings(list: &mut Vec<DeviceRecord>, config: &Config) -> HashSet<String> {
    let mut groups: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    for (index, record) in list.iter().enumerate() {
        let Some(
            DeviceRoute::Bolt { receiver_uid, .. } | DeviceRoute::Unifying { receiver_uid, .. },
        ) = &record.route
        else {
            continue;
        };
        let Some(identity) =
            RouteIdentity::from_parts(record.serial_number.as_deref(), record.unit_id).config_key()
        else {
            continue;
        };
        groups
            .entry((receiver_uid.to_ascii_lowercase(), identity))
            .or_default()
            .push(index);
    }
    let mut folded = HashSet::new();
    for ((_, identity), members) in groups {
        let Some(&keeper) = members.iter().max_by_key(|&&index| {
            let record = &list[index];
            (
                record.is_online(),
                record.config_key == identity,
                config
                    .devices
                    .get(&record.config_key)
                    .is_some_and(DeviceConfig::holds_settings),
                std::cmp::Reverse(record.slot),
            )
        }) else {
            continue;
        };
        let mut stale: Vec<usize> = members
            .into_iter()
            .filter(|&index| index != keeper && !list[index].is_online())
            .collect();
        if stale.is_empty() {
            continue;
        }
        stale.sort_by_key(|&index| list[index].slot);
        list[keeper].stale_pairings = stale
            .iter()
            .filter_map(|&index| list[index].route.clone())
            .collect();
        folded.extend(stale);
    }
    let folded_keys = folded
        .iter()
        .map(|&index| list[index].config_key.clone())
        .collect();
    let mut index = 0;
    list.retain(|_| {
        let keep = !folded.contains(&index);
        index += 1;
        keep
    });
    folded_keys
}

fn apply_custom_names(list: &mut [DeviceRecord], config: &Config) {
    for record in list {
        if !record.is_persistent() {
            continue;
        }
        let key = record.record_key();
        if let Some(name) = config.device_custom_name(&key) {
            record.display_name = name.to_string();
        }
    }
}

/// A [`DeviceRecord`] for a Logitech UVC webcam.
///
/// [`Camera::config_key`] prefers the USB serial so saved controls survive a
/// port change; [`DeviceRecord::capture_id`] keeps the OS open id the preview
/// and UVC layer need. `route: None` / `capabilities: None` keep it out of
/// every HID++ path — its only detail surface is the live preview tab.
///
/// The asset registry keys cameras by their 4-hex USB product id (e.g. the
/// StreamCam's `0893`), so a webcam's product render resolves through the same
/// [`AssetResolver`] as HID++ devices once we synthesize a minimal
/// [`DeviceModelInfo`] from the USB pid.
fn camera_record(camera: &Camera, resolver: &AssetResolver) -> DeviceRecord {
    let config_key = camera.config_key();
    // Cameras are UVC, not HID++, so they carry no `DeviceStableId` route of
    // their own — the config key doubles as the route key.
    let route_key = config_key.clone();
    let model_info = camera_model_info(camera);
    let asset = resolver.resolve(&model_info, Some(&camera.name));
    DeviceRecord {
        model_key: format!("{:04x}", camera.product_id),
        config_key,
        // A camera is UVC, not HID++: it never resolves through
        // `Config::resolve_device_key`, so it has no identity-derived key
        // distinct from the one it already uses.
        canonical_key: None,
        persistent: true,
        route_key,
        model_name: camera.name.clone(),
        display_name: camera.name.clone(),
        asset,
        model_info: None,
        codename: None,
        wpid: None,
        serial_number: camera.serial_number.clone(),
        unit_id: [0; 4],
        driver_id: None,
        registry_model_id: None,
        route: None,
        receiver_brand: None,
        capture_id: Some(camera.unique_id.clone()),
        camera_pan_tilt: Some(camera.pan_tilt()),
        kind: DeviceKind::Camera,
        capabilities: None,
        hidpp10: false,
        light_capabilities: None,
        slot: 0,
        presence: Presence::Listed(Link::Online),
        battery: None,
        settings_revision: 0,
        stale_pairings: Vec::new(),
    }
}

/// A minimal [`DeviceModelInfo`] standing in for a UVC camera, carrying just the
/// USB product id in `model_ids[0]` so [`AssetResolver::resolve`] can match the
/// registry's camera depots (which key on the 4-hex pid).
pub(crate) fn camera_model_info(camera: &Camera) -> DeviceModelInfo {
    DeviceModelInfo {
        entity_count: 0,
        serial_number: None,
        unit_id: [0; 4],
        transports: DeviceTransports::default(),
        model_ids: [camera.product_id, 0, 0],
        extended_model_id: 0,
    }
}

fn append_standalone(
    list: &mut Vec<DeviceRecord>,
    devices: &[StandaloneDevice],
    resolver: &AssetResolver,
    config: &Config,
) {
    for device in devices {
        let route = Some(device.route());
        let stable_id = DeviceStableId::from_parts(
            route.as_ref(),
            openlogi_core::hid::DIRECT_DEVICE_INDEX,
            device.serial_number.as_deref(),
            device.unit_id,
        );
        let identity = RouteIdentity::from_parts(device.serial_number.as_deref(), device.unit_id);
        let (config_key, persistent) = config
            .resolve_device_key(&stable_id, device.online.then_some(&identity))
            .map_or_else(
                || (stable_id.runtime_key(), false),
                |key| (key.into_string(), true),
            );
        let canonical_key = canonical_device_key(&stable_id, device.online.then_some(&identity))
            .map(PhysicalDeviceKey::into_string);
        let route_key = stable_id.route_key();
        let asset = device
            .registry_model_id
            .as_deref()
            .and_then(|model_id| resolver.resolve_registry_model(model_id));
        let display_name = asset
            .as_ref()
            .filter(|asset| !asset.display_name.trim().is_empty())
            .map_or_else(
                || device.display_name.clone(),
                |asset| asset.display_name.clone(),
            );
        list.push(DeviceRecord {
            config_key,
            canonical_key,
            persistent,
            route_key,
            // The registry id is presentation metadata, not a replacement for
            // the raw-device model identity used before registry integration.
            model_key: format!("raw:{:04x}", device.address.product_id),
            model_name: display_name.clone(),
            display_name,
            asset,
            model_info: None,
            codename: None,
            wpid: None,
            serial_number: device.serial_number.clone(),
            unit_id: device.unit_id,
            driver_id: Some(device.driver_id.clone()),
            registry_model_id: device.registry_model_id.clone(),
            route,
            receiver_brand: None,
            capture_id: None,
            camera_pan_tilt: None,
            kind: device.kind,
            capabilities: device.capabilities,
            hidpp10: false,
            light_capabilities: device.light_capabilities,
            slot: openlogi_core::hid::DIRECT_DEVICE_INDEX,
            presence: Presence::listed(device.online),
            battery: None,
            settings_revision: 0,
            stale_pairings: Vec::new(),
        });
    }
}

/// Append an offline placeholder for every known device not already present in
/// `list`, skipping unreachable devices and invalid transient identities.
///
/// The gates keep phantom cards out without conflating model identity with
/// physical identity:
/// - an exact physical key match against a live record — the device is already
///   in the list;
/// - every route the entry could be reached by names a receiver that is not
///   plugged in — its paired devices are unreachable until that receiver
///   returns (e.g. the work receiver's mouse while at home);
/// - a historical direct/routeless all-zero unit key, which never identified a
///   physical device;
/// - for legacy model-scoped keys only, a model/PID already visible live or as
///   an earlier placeholder. This preserves the #271/#280 compatibility fix
///   without hiding a second physical device of the same model.
fn append_offline_known<'a>(
    list: &mut Vec<DeviceRecord>,
    known: impl Iterator<Item = (&'a str, &'a DeviceIdentity)>,
    resolver: &AssetResolver,
    present_receivers: &HashSet<String>,
    config: &Config,
) {
    let mut present_keys: HashSet<String> = list
        .iter()
        .map(|record| record.config_key.clone())
        .collect();
    let mut blocked_legacy_models: HashSet<String> =
        list.iter().map(|record| record.model_key.clone()).collect();
    let mut blocked_legacy_pids: HashSet<String> =
        list.iter().filter_map(record_wire_pid).collect();
    let mut known = known.collect::<Vec<_>>();
    known.sort_by_key(|(key, identity)| (identity.model_info.is_none(), (*key).to_string()));

    for (key, identity) in known {
        if PhysicalDeviceKey::is_transient(key) {
            continue;
        }
        if entry_is_unreachable(key, config, present_receivers) {
            continue;
        }
        if present_keys.contains(key) {
            continue;
        }
        let is_legacy_model_key = PhysicalDeviceKey::parse(key).is_none();
        let model_key = identity
            .model_info
            .as_ref()
            .map_or_else(|| key.to_string(), DeviceModelInfo::model_key);
        if is_legacy_model_key && blocked_legacy_models.contains(&model_key) {
            continue;
        }
        let record = offline_record(key, identity, resolver);
        let wire_pid = record_wire_pid(&record);
        if is_legacy_model_key
            && wire_pid
                .as_ref()
                .is_some_and(|pid| blocked_legacy_pids.contains(pid))
        {
            continue;
        }
        present_keys.insert(record.config_key.clone());
        blocked_legacy_models.insert(record.model_key.clone());
        if let Some(pid) = wire_pid {
            blocked_legacy_pids.insert(pid);
        }
        list.push(record);
    }
}

/// The receiver UID embedded in a `receiver:<uid>:slot:<n>` config key.
fn receiver_uid_of(key: &str) -> Option<String> {
    key.strip_prefix("receiver:")
        .and_then(|rest| rest.split(':').next())
        .map(str::to_ascii_lowercase)
}

/// Whether every receiver-shaped route this entry could be reached by names a
/// receiver that is not currently plugged in.
///
/// Checks the entry key itself — the legacy shape for a device never adopted
/// since Task 6 (`migrate_transport_scoped_keys` deliberately leaves a
/// `receiver:` key as-is; it is only folded into its transport-free entry at
/// runtime by `Config::adopt_route`) — plus every route recorded in the
/// entry's persisted `links` table, since an adopted device's entry key may
/// now be its own identity (`unit:…`) rather than `receiver:<uid>:slot:<n>`.
/// A device with no receiver-shaped route at all (never receiver-paired, or
/// never adopted) is never considered unreachable by this check — nor is a
/// device with a mix of routes, one of them a non-receiver (direct/raw) link:
/// a recorded direct route might still reach it, so only an entry whose
/// *every* route is receiver-shaped is judged by receiver presence alone.
fn entry_is_unreachable(key: &str, config: &Config, present_receivers: &HashSet<String>) -> bool {
    let linked_routes: Vec<&str> = config
        .devices
        .get(key)
        .into_iter()
        .flat_map(|device| device.links.keys().map(String::as_str))
        .collect();
    // A linked route that is not receiver-shaped (a direct/raw route) means
    // the device might still be reachable that way, so its presence alone
    // keeps the entry reachable regardless of any receiver-shaped route's
    // presence — only when *every* linked route names a receiver does
    // that receiver's absence matter.
    if linked_routes
        .iter()
        .any(|route| receiver_uid_of(route).is_none())
    {
        return false;
    }
    let mut receiver_uids = std::iter::once(key)
        .chain(linked_routes)
        .filter_map(receiver_uid_of)
        .peekable();
    receiver_uids.peek().is_some() && receiver_uids.all(|uid| !present_receivers.contains(&uid))
}

/// The record's wire product id, used to suppress legacy same-model duplicate
/// cards without conflating physical device keys.
pub(super) fn record_wire_pid(record: &DeviceRecord) -> Option<String> {
    match record.model_info.as_ref().map(|m| m.model_ids[0]) {
        Some(pid) if pid != 0 => Some(format!("{pid:04x}")),
        // A degenerate `model_ids[0] == 0` falls through to `None` (no PID dedup);
        // the record still dedups by key, so two identical zero-id models showing
        // as separate offline cards is a rare, accepted gap.
        _ => record
            .model_key
            .strip_prefix("wpid")
            .map(str::to_ascii_lowercase),
    }
}

/// Synthesize an offline placeholder from a persisted [`DeviceIdentity`].
///
/// `route: None` keeps every hardware write a no-op until the live inventory
/// supplies the real route when the device wakes; `capabilities: Some(..)` from
/// the persisted measurement is what keeps the device's config panels visible
/// while it sleeps. When the identity was written by a version that persisted
/// model info, the cached asset is resolved immediately so cold-start cards do
/// not flash the synthetic silhouette while waiting for live inventory.
fn offline_record(
    config_key: &str,
    identity: &DeviceIdentity,
    resolver: &AssetResolver,
) -> DeviceRecord {
    let model_info = identity
        .model_info
        .clone()
        .or_else(|| model_info_from_legacy_model_key(config_key));
    let asset = identity
        .registry_model_id
        .as_deref()
        .and_then(|model_id| resolver.resolve_registry_model(model_id))
        .or_else(|| {
            model_info
                .as_ref()
                .and_then(|model| resolver.resolve(model, identity.codename.as_deref()))
        });
    // Keep offline standalone records keyed exactly as before. The registry id
    // only selects artwork and must not alter configuration or deduplication.
    let model_key = model_info
        .as_ref()
        .map_or_else(|| config_key.to_string(), DeviceModelInfo::model_key);
    let display_name = asset
        .as_ref()
        .filter(|asset| !asset.display_name.trim().is_empty())
        .map_or_else(
            || identity.display_name.clone(),
            |asset| asset.display_name.clone(),
        );
    DeviceRecord {
        config_key: config_key.to_string(),
        // Nothing was probed this session: the persisted key is all there is.
        canonical_key: None,
        persistent: true,
        // No live route: the offline placeholder was never reached on any
        // particular route this session, so its route key is its config key.
        route_key: config_key.to_string(),
        model_key,
        model_name: display_name.clone(),
        display_name,
        asset,
        model_info,
        codename: identity.codename.clone(),
        wpid: None,
        serial_number: None,
        unit_id: [0; 4],
        driver_id: identity.driver_id.clone(),
        registry_model_id: identity.registry_model_id.clone(),
        route: None,
        receiver_brand: None,
        capture_id: None,
        camera_pan_tilt: None,
        kind: identity.kind,
        capabilities: Some(identity.capabilities),
        hidpp10: false,
        light_capabilities: identity.light_capabilities,
        slot: 0,
        presence: Presence::Listed(Link::Offline),
        battery: None,
        settings_revision: 0,
        stale_pairings: Vec::new(),
    }
}

fn model_info_from_legacy_model_key(key: &str) -> Option<DeviceModelInfo> {
    if key.len() <= 4 || !key.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let split = key.len() - 4;
    let (ext, pid) = key.split_at(split);
    Some(DeviceModelInfo {
        entity_count: 0,
        serial_number: None,
        unit_id: [0; 4],
        transports: DeviceTransports::default(),
        model_ids: [u16::from_str_radix(pid, 16).ok()?, 0, 0],
        extended_model_id: u8::from_str_radix(ext, 16).ok()?,
    })
}

/// The `direct:<vid>:<pid>` prefix of a direct config key, or `None` for any
/// other key shape. Two keys sharing a prefix name the same wire product.
pub(super) fn direct_key_prefix(key: &str) -> Option<&str> {
    let rest = key.strip_prefix("direct:")?;
    let (vid, rest) = rest.split_once(':')?;
    let (pid, identity) = rest.split_once(':')?;
    (!vid.is_empty() && !pid.is_empty() && !identity.is_empty())
        .then(|| &key[..key.len() - identity.len() - 1])
}

/// Fold a transient live record into the known card it physically is: the card
/// keeps its persisted identity while the live record supplies volatile state.
pub(super) fn adopt_transient_record(known: &DeviceRecord, live: DeviceRecord) -> DeviceRecord {
    DeviceRecord {
        config_key: known.config_key.clone(),
        canonical_key: live.canonical_key.or_else(|| known.canonical_key.clone()),
        persistent: true,
        // The live probe supplies the route this sighting came in on.
        route_key: live.route_key,
        model_key: known.model_key.clone(),
        model_name: known.model_name.clone(),
        display_name: known.display_name.clone(),
        asset: known.asset.clone().or(live.asset),
        model_info: known.model_info.clone().or(live.model_info),
        codename: known.codename.clone().or(live.codename),
        wpid: live.wpid.or(known.wpid),
        serial_number: known.serial_number.clone().or(live.serial_number),
        unit_id: known.unit_id,
        driver_id: live.driver_id.or_else(|| known.driver_id.clone()),
        registry_model_id: live
            .registry_model_id
            .or_else(|| known.registry_model_id.clone()),
        route: live.route,
        // The family names the receiver behind `route`, so it travels with it.
        receiver_brand: live.receiver_brand,
        capture_id: live.capture_id.or_else(|| known.capture_id.clone()),
        camera_pan_tilt: live.camera_pan_tilt.or(known.camera_pan_tilt),
        kind: if known.kind == DeviceKind::Unknown {
            live.kind
        } else {
            known.kind
        },
        capabilities: live.capabilities.or(known.capabilities),
        hidpp10: live.hidpp10,
        light_capabilities: live.light_capabilities.or(known.light_capabilities),
        slot: live.slot,
        presence: live.presence,
        battery: live.battery.or_else(|| known.battery.clone()),
        settings_revision: live.settings_revision,
        stale_pairings: live.stale_pairings,
    }
}

/// Collapse records that resolve the same [`DeviceRecord::inventory_key`] into
/// one, which is how a device sighted on two routes in the same snapshot
/// becomes a single card.
///
/// **An online record always wins.** The surviving record carries the route
/// every HID++ write goes to, so picking the sleeping one leaves the UI
/// writing into a dead link while the device is in active use. Leaving that to
/// sort order would be right only by luck: `sort_device_list` orders by
/// [`DeviceStableId`], whose derived `Ord` puts `Bolt` before `Direct`, so the
/// direct record wins whether or not it is the live one — right for the
/// headline case (cable live, receiver asleep), wrong for an already-adopted
/// but disconnected Bluetooth-direct node beside a live receiver link.
///
/// Between two records of equal liveness the later one in sort order wins, as
/// it always has.
pub(super) fn fold_by_inventory_key(
    list: impl IntoIterator<Item = DeviceRecord>,
) -> BTreeMap<String, DeviceRecord> {
    let mut by_key: BTreeMap<String, DeviceRecord> = BTreeMap::new();
    for record in list {
        match by_key.entry(record.inventory_key()) {
            Entry::Vacant(slot) => {
                slot.insert(record);
            }
            Entry::Occupied(mut slot) => {
                let mut record = record;
                if record.is_online() || !slot.get().is_online() {
                    let mut stale = std::mem::take(&mut slot.get_mut().stale_pairings);
                    stale.append(&mut record.stale_pairings);
                    record.stale_pairings = stale;
                    slot.insert(record);
                } else {
                    slot.get_mut()
                        .stale_pairings
                        .append(&mut record.stale_pairings);
                }
            }
        }
    }
    by_key
}

/// Order the gallery by physical route. HID enumeration order can change as
/// different mice wake, sleep, or are selected; sorting by the stable route
/// (not whichever HID node was reported first) keeps the header stable.
/// Applied both on a fresh build and after [`super::AppState`] merges a
/// snapshot, so a newly-appeared device lands in its canonical slot rather than
/// being appended.
pub(super) fn sort_device_list(list: &mut [DeviceRecord]) {
    list.sort_by_key(device_order_key);
}

fn device_order_key(record: &DeviceRecord) -> (DeviceStableId, String, String) {
    (
        DeviceStableId::from_parts(
            record.route.as_ref(),
            record.slot,
            record.serial_number.as_deref(),
            record.unit_id,
        ),
        record.model_key.clone(),
        record.model_name.clone(),
    )
}

/// Dev-only synthetic keyboard so the keyboard detail panel + lighting controls
/// render without the hardware. Gated behind the `OPENLOGI_DEMO_KEYBOARD` env
/// var (debug builds only); `route: None` keeps every hardware write a no-op.
#[cfg(debug_assertions)]
fn demo_keyboard() -> DeviceRecord {
    DeviceRecord {
        config_key: "demo-g513".to_string(),
        canonical_key: None,
        persistent: true,
        route_key: "demo-g513".to_string(),
        model_key: "demo-g513".to_string(),
        model_name: "Logitech G513".to_string(),
        display_name: "Logitech G513".to_string(),
        asset: None,
        model_info: None,
        codename: None,
        wpid: None,
        serial_number: None,
        unit_id: [0; 4],
        driver_id: None,
        registry_model_id: None,
        route: None,
        receiver_brand: None,
        capture_id: None,
        camera_pan_tilt: None,
        kind: DeviceKind::Keyboard,
        capabilities: Some(Capabilities {
            lighting: true,
            ..Capabilities::default()
        }),
        hidpp10: false,
        light_capabilities: None,
        slot: 0,
        presence: Presence::Listed(Link::Online),
        battery: None,
        settings_revision: 0,
        stale_pairings: Vec::new(),
    }
}

/// Last step of the device-kind precedence chain:
///
/// > **asset registry** > HID++ `0x0005` > register
///
/// where *register* is the Bolt pairing register for receiver-attached
/// devices and the curated identity registry (`direct_identity_kind`) on the
/// direct path. The two HID++ sources are already folded into `hid_kind` by
/// `resolve_device_kind` (`crates/openlogi-device/src/inventory/mappings.rs`);
/// this applies the final override. Adding a kind source means slotting it
/// into this one chain — here if it should beat the HID++ sources, in
/// `resolve_device_kind` otherwise — and updating both docs.
///
/// The registry type wins because it is per-model and human-maintained, so a
/// device that matched a known depot is classified by what that model *is* —
/// not by a Bolt pairing register that can misreport (the failure behind #127).
/// We fall back to `hid_kind` when the asset side has no opinion (`None`: no
/// asset, or an unmodelled registry type). A genuine disagreement is logged at
/// debug (the list rebuilds on every snapshot, so a louder level would spam);
/// it flags a HID++ source we shouldn't trust for that device.
///
/// Kind is cosmetic (icon / label) since #127: config panels gate on
/// [`Capabilities`], never on kind, so a wrong pick can't hide functionality.
fn effective_kind(hid_kind: DeviceKind, asset_kind: Option<DeviceKind>) -> DeviceKind {
    let Some(asset_kind) = asset_kind else {
        return hid_kind;
    };
    if hid_kind != DeviceKind::Unknown && hid_kind != asset_kind {
        debug!(
            ?hid_kind,
            ?asset_kind,
            "HID++ device kind disagrees with the asset registry — trusting the registry"
        );
    }
    asset_kind
}

pub(super) fn pick_initial_device(list: &[DeviceRecord], saved: Option<&str>) -> usize {
    saved
        .and_then(|key| {
            list.iter()
                .position(|record| record.is_persistent() && record.config_key == key)
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
