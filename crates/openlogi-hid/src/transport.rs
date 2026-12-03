//! `RawHidChannel` implementation over `async-hid`.
//!
//! `hidpp` derives short/long-report support by reading the HID report
//! descriptor, but `async-hid 0.4` only exposes descriptors on Linux. We avoid
//! that path by pre-filtering to the Logitech HID++ vendor collections at
//! enumeration time (see [`HIDPP_LONG_COLLECTIONS`]) and reporting support
//! straight from [`hidpp::channel::RawHidChannel::supports_short_long_hidpp`]: USB / receiver
//! collections carry both reports; BLE-direct collections are long-only, and the
//! `hidpp` channel up-converts outgoing short messages to long for them.

use std::collections::BTreeSet;
#[cfg(not(target_os = "windows"))]
use std::error::Error;
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex as StdMutex, PoisonError};

#[cfg(not(target_os = "windows"))]
use async_hid::{AsyncHidRead, AsyncHidWrite, DeviceReader, DeviceWriter};
use async_hid::{DeviceInfo, HidBackend};
use futures_lite::{Stream, StreamExt as _};
#[cfg(not(target_os = "windows"))]
use hidpp::async_trait;
use hidpp::channel::{ChannelObserver, HidppChannel, RawHidChannel, RequestSwId, SwIdPolicy};
use hidpp::nibble::U4;
#[cfg(not(target_os = "windows"))]
use tokio::sync::Mutex;
#[cfg(target_os = "macos")]
use tracing::info;
use tracing::{debug, warn};

use crate::LOGITECH_VENDOR_ID;
use openlogi_device::backend::{BackendError, NodeId, NodeInfo};
use openlogi_device::host_lock;
use openlogi_device::write::matches_litra;
use openlogi_device::{DeviceIoGate, DeviceIoSignal, device_io_channel};

/// Collapses `async-hid`'s error taxonomy into the backend-agnostic
/// [`BackendError`] every caller above this module sees.
///
/// A named function, not a `From` impl: both types are foreign to this crate
/// now that the contract lives in `openlogi-device`, which is the orphan rule
/// saying out loud what the layering already did — an adapter belongs to the
/// backend it adapts. `Disconnected` and `NotConnected` fold together; nothing
/// above the transport acts on the distinction.
fn backend_error(error: async_hid::HidError) -> BackendError {
    match error {
        async_hid::HidError::Disconnected | async_hid::HidError::NotConnected => {
            BackendError::Disconnected
        }
        #[cfg(target_os = "macos")]
        other if transfer_refused(&other) => {
            BackendError::Backend(format!("{other}: {TRANSFER_REFUSED_HINT}"))
        }
        other => BackendError::Backend(other.to_string()),
    }
}

/// Whether the kernel refused a report transfer on a handle that opened fine.
/// `async-hid` surfaces macOS `kIOReturnNotPermitted` (`0xE00002E2`) as an
/// [`std::io::ErrorKind::PermissionDenied`] source; nothing else on macOS
/// produces one.
#[cfg(target_os = "macos")]
fn transfer_refused(error: &async_hid::HidError) -> bool {
    matches!(
        error,
        async_hid::HidError::Other(source)
            if source
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::PermissionDenied)
    )
}

/// Why macOS refuses a transfer on an open handle (#1799). `IOHIDLibUserClient`
/// holds a client invalid — and answers every report transfer with
/// `kIOReturnNotPermitted` — while it lacks the console privilege its device
/// demands: for a device whose primary usage is a keyboard (a BLE-direct
/// mouse can be one — its report map may lead with a keyboard collection),
/// that another process holds Secure Event Input; for any device, that this login session is off the
/// console. The kernel revalidates the client when either ends, so the device
/// recovers on its own. Unlike a failed open, Input Monitoring plays no part.
#[cfg(target_os = "macos")]
const TRANSFER_REFUSED_HINT: &str = "macOS is refusing HID++ writes to this device — \
     another app holds Secure Input (a focused password field, Terminal's \
     Secure Keyboard Entry, a password manager), or this login session is not \
     on the console. Device controls resume once that ends; re-granting \
     permissions does not help";

/// Classify a failed device open. On macOS `IOHIDDeviceOpen` denies silently —
/// the error is indistinguishable from exclusive access — so fold the Input
/// Monitoring state into the message: it is the difference between "grant the
/// permission" and "close the other app, or log out and back in".
#[cfg(not(target_os = "windows"))]
fn open_error(error: async_hid::HidError) -> BackendError {
    match backend_error(error) {
        #[cfg(target_os = "macos")]
        BackendError::Backend(message) => {
            let hint = if crate::permissions::has_access() {
                GRANTED_OPEN_HINT.to_owned()
            } else {
                missing_grant_hint(process_is_agent())
            };
            BackendError::Backend(format!("{message}: {hint}"))
        }
        other => other,
    }
}

/// What a failed open means once Input Monitoring is granted: another client
/// opened the device with `kIOHIDOptionsTypeSeizeDevice`, or macOS is serving a
/// stale permission session.
///
/// Name the two holders users actually hit. Logi Options+ is the obvious one.
/// Karabiner-Elements seizes every device it modifies (keyboards by default),
/// and a seize covers the whole `IOHIDDevice`. A Bluetooth-direct keyboard is
/// one `IOHIDDevice` whose HID++ collection sits beside the keyboard
/// collections, so the seize blocks our non-exclusive open too. A receiver
/// exposes HID++ on its own USB interface, a separate `IOHIDDevice`, which is
/// why this conflict is Bluetooth-specific.
#[cfg(any(target_os = "macos", test))]
const GRANTED_OPEN_HINT: &str = "Input Monitoring is granted to this process — another app may \
     hold the device exclusively (quit Logi Options+; in Karabiner-Elements → Settings → \
     Devices, turn off \"Modify events\" for this device), or macOS is serving a stale \
     permission session (log out and back in)";

/// Where a missing Input Monitoring grant has to be made. macOS judges the
/// responsible process: the agent helper's own bundle for the shipped agent,
/// but the launching app — usually a terminal — for a CLI command that opens
/// devices directly.
#[cfg(any(target_os = "macos", test))]
fn missing_grant_hint(process_is_agent: bool) -> String {
    let target = if process_is_agent {
        openlogi_core::brand::Helper::Agent.display_name()
    } else {
        "the app that launched this command (for example Terminal)"
    };
    format!(
        "Input Monitoring is NOT granted to this process; grant it to {target} under \
         System Settings → Privacy & Security → Input Monitoring"
    )
}

/// Whether this process is the agent helper, by its executable name.
#[cfg(target_os = "macos")]
fn process_is_agent() -> bool {
    std::env::current_exe().is_ok_and(|exe| {
        exe.file_name()
            .is_some_and(|name| name == openlogi_core::brand::Helper::Agent.executable())
    })
}

/// `DeviceId` is an opaque OS handle (a hidraw path, a Windows device path, an
/// IOKit entry), so [`NodeId`] carries its `Debug` rendering verbatim.
///
/// Verbatim matters: that string is what [`NodeInfo::identity`] has always
/// embedded for serial-less nodes, so keeping it byte-identical keeps existing
/// raw-HID routes resolving across this refactor.
fn node_id(info: &DeviceInfo) -> NodeId {
    NodeId::from(format!("{:?}", info.id))
}

/// Restates an `async-hid` node as the backend-agnostic [`NodeInfo`] every
/// layer above this module stores, filters and routes on.
fn node_info(info: &DeviceInfo) -> NodeInfo {
    {
        NodeInfo {
            id: node_id(info),
            vendor_id: info.vendor_id,
            product_id: info.product_id,
            usage_page: info.usage_page,
            usage_id: info.usage_id,
            name: info.name.clone(),
            manufacturer: info.manufacturer.clone(),
            serial_number: info.serial_number.clone(),
        }
    }
}

/// The software id the Linux kernel's `hid-logitech-hidpp` driver puts on
/// every HID++ 2.0 request it sends (`LINUX_KERNEL_SW_ID` in
/// `drivers/hid/hid-logitech-hidpp.c`).
///
/// That driver binds the devices paired to every Logitech receiver and the
/// directly connected devices it lists. `hid-logitech-dj` forwards each
/// receiver HID++ report to it and still hands the report to hid-core, so the
/// kernel's replies reach every hidraw reader of the node. The driver runs
/// its connect work — a root ping, root `getFeature` lookups, battery
/// queries — on every `0x41` connection notification, including the ones a
/// receiver sends when OpenLogi triggers device arrival, so its requests
/// overlap OpenLogi's probe of the same device. It matches replies by header
/// alone, as a channel does, and no lease can see it: a channel on this id
/// and the kernel take each other's replies (#2376).
///
/// Reserved on every host, not only Linux. It is also
/// [`SwIdPolicy::default`]'s id, the one any HID++ client without an
/// allocator sends, and one pool keeps the leases and their lock files the
/// same everywhere. The cost is one id of fifteen.
const LINUX_KERNEL_SW_ID: u8 = 0x01;

/// The software ids a channel can lease: every nonzero id above
/// [`LINUX_KERNEL_SW_ID`].
const LEASABLE_SW_IDS: RangeInclusive<u8> = LINUX_KERNEL_SW_ID + 1..=0x0f;

/// The HID++ software ids ([`LEASABLE_SW_IDS`]) leased by this process's
/// channels, as `(node lock name, id)` — see [`sw_id_lock_name`].
///
/// HID++ correlates request/response by `(device, feature, function, software_id)`.
/// Every open of the same physical HID node gets a private pending queue but
/// the same OS input report stream — macOS, Windows and Linux all hand every
/// input report to every open handle — so two channels sharing a software id
/// satisfy each other's requests. A root `getFeature` reply carries no feature
/// id, so one taken from another process pins the wrong feature index for the
/// rest of a session: DPI writes fail with `InvalidFunctionId`, control diverts
/// with `InvalidArgument`, and the agent's capture comes up with no buttons.
/// Each channel therefore leases one **fixed** id for its lifetime (no
/// rotation — offset rotating sequences still collide) and returns it on drop
/// via [`SwIdPolicy::Leased`].
///
/// Ids are scoped to the node: report streams of different nodes never meet,
/// so each node has the whole pool, and a node whose pool is exhausted does
/// not refuse an open on another. A lease is held two ways: an entry here,
/// which arbitrates between channels of this process, and an exclusive OS
/// lock on the id's file in the host lock directory, which arbitrates between
/// OpenLogi processes — the agent and a CLI or GUI opening the node while it
/// runs. The OS drops a file lock with its holder, so a crashed process cannot
/// strand an id. When the lock directory is unusable the lease is this entry
/// alone, which is process-unique only.
static SW_ID_LEASES: StdMutex<BTreeSet<(String, u8)>> = StdMutex::new(BTreeSet::new());

/// One channel's software id on one node, held for the channel's lifetime.
/// Dropping it returns the id.
struct SwIdLease {
    id: RequestSwId,
    /// This lease's [`SW_ID_LEASES`] entry.
    key: (String, u8),
    /// The exclusive OS lock on the id's file, held only to be dropped. `None`
    /// when the lock directory was unusable: the id is then unique to this
    /// process only.
    _lock: Option<host_lock::HostLock>,
}

impl SwIdLease {
    fn id(&self) -> RequestSwId {
        self.id
    }
}

impl Drop for SwIdLease {
    fn drop(&mut self) {
        SW_ID_LEASES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.key);
    }
}

/// Whether the lock-directory fallback has been reported. It is reported once:
/// the condition is per-host, not per-open.
static SW_ID_LOCK_FALLBACK_REPORTED: AtomicBool = AtomicBool::new(false);

mod hotplug;
mod native;
pub(crate) use native::{native_backend, recording_backend};

#[cfg(any(target_os = "windows", test))]
mod windows;
// Native Win32 HID report-write fallback, used by the Windows composite
// channel in `windows` when async-hid's async write path fails.
#[cfg(target_os = "windows")]
mod windows_hid;
#[cfg(target_os = "windows")]
use windows::WindowsHidppChannel;
#[cfg(test)]
use windows::normalize_collection_path;

/// HID++ long-report vendor collections, as `(usage_page, usage_id, long_only)`.
///
/// Logitech exposes its HID++ long-report (report id `0x11`) under a
/// vendor-defined HID collection, but the page differs by transport:
///
/// - `0xFF00 / 0x0002` — USB, Logi Bolt / Unifying receivers, and
///   Bluetooth-*classic* devices (MX Master over BT).
/// - `0xFF43 / 0x0202` — Bluetooth-*Low-Energy* directly-paired devices
///   (e.g. the Logitech Lift / Signature mice). Same HID++ protocol, just a
///   different vendor page on the BLE HID report descriptor.
/// - `0xFF43 / 0x0602` — wired G-series gaming keyboards (e.g. the G513): a
///   distinct vendor collection on the same `0xFF43` page. Carries both report
///   widths, so it is not long-only.
///
/// `long_only` marks a transport that exposes *only* the long report — no
/// short-report (`0x10`) collection — so short HID++ requests must be
/// up-converted to long (handled by the `hidpp` channel). BLE-direct devices and
/// the G733 headset's interface are long-only; USB / receiver / wired-keyboard
/// devices carry both. On Windows a long-only collection is therefore never
/// paired with a short sibling collection.
/// Keeping the flag in this table means a new long-only transport is a
/// single-line addition here, with no second site to update.
///
/// Filtering on these pairs gives us one HID node per physical HID++ device on
/// every supported OS, without reading report descriptors (`async-hid 0.4`
/// only exposes those on Linux).
const HIDPP_LONG_COLLECTIONS: [(u16, u16, bool); 4] = [
    (0xff00, 0x0002, false),
    (0xff43, 0x0202, true),
    (0xff43, 0x0602, false),
    // Wired MX Creative Keypad. Only this vendor pair is listed so the device
    // enumerates as one HID++ node. On macOS its five collections share one
    // registry entry and accept standard short/long framing on any handle
    // (measured live), so its vendor reports — grid-key input 0x13 and LCD
    // image output 0x14 — ride this node too. Windows gives them the sibling
    // collections 0x1a08 and 0x1a10, which `windows::WindowsHidppChannel`
    // pairs by usage (#2281).
    (0xff43, 0x1a02, false),
];

/// Whether `(usage_page, usage_id)` is one of the HID++ long-report collections.
fn is_hidpp_long_collection(usage_page: u16, usage_id: u16) -> bool {
    HIDPP_LONG_COLLECTIONS
        .iter()
        .any(|&(page, usage, _)| (page, usage) == (usage_page, usage_id))
}

/// Whether the matched HID++ collection exposes only the long report, so short
/// requests must be re-framed as long (done in the `hidpp` channel). `false` for
/// pages not in [`HIDPP_LONG_COLLECTIONS`].
fn is_long_only_collection(usage_page: u16, usage_id: u16) -> bool {
    HIDPP_LONG_COLLECTIONS
        .iter()
        .any(|&(page, usage, long_only)| long_only && (page, usage) == (usage_page, usage_id))
}

/// Process-wide HID backend, created once and reused for every enumeration.
///
/// async-hid's macOS backend wraps an `IOHIDManager`; `HidBackend::default()`
/// builds, schedules, and (on drop) cancels one. Building a fresh backend per
/// reconciliation spun up and tore down an `IOHIDManager` repeatedly — needless
/// churn (issue #99). Reusing one long-lived backend is the usage async-hid
/// intends, and keeps the device set warm between event/recovery passes.
/// `HidBackend` is `Arc`-backed, so this is shared, not copied.
///
/// Inventory and route-addressed standalone operations may enumerate through
/// this one backend concurrently. That is sound: async-hid declares the backend
/// `Send + Sync`, `enumerate` only reads a snapshot
/// (`IOHIDManagerCopyDevices`), and sharing a single long-lived `IOHIDManager`
/// across threads is the model hidapi uses too.
static HID_BACKEND: LazyLock<HidBackend> = LazyLock::new(HidBackend::default);

/// One process-wide lifecycle authority for this host HID stack. Every native
/// backend handle and open channel receives the corresponding read gate.
static DEVICE_IO: LazyLock<(DeviceIoSignal, DeviceIoGate)> = LazyLock::new(device_io_channel);

pub(crate) fn device_io_signal() -> DeviceIoSignal {
    DEVICE_IO.0.clone()
}

pub(crate) fn device_io_gate() -> DeviceIoGate {
    DEVICE_IO.1.clone()
}

/// Subscribe to the backend's node connect/disconnect events.
pub(crate) fn watch_nodes()
-> Result<impl Stream<Item = async_hid::DeviceEvent> + Send + Unpin, BackendError> {
    HID_BACKEND.watch().map_err(backend_error)
}

/// The vendor ids of the devices behind the node `id` names, or `None` when it
/// could not be queried.
pub(crate) async fn node_vendor_ids(
    id: &async_hid::DeviceId,
) -> Option<impl Iterator<Item = u16> + use<>> {
    match HID_BACKEND.query_devices(id).await {
        Ok(devices) => Some(devices.map(|device| device.vendor_id)),
        Err(error) => {
            debug!(%error, "arriving HID node could not be queried");
            None
        }
    }
}

pub(crate) async fn enumerate_devices() -> Result<Vec<async_hid::Device>, BackendError> {
    let all: Vec<async_hid::Device> = HID_BACKEND
        .enumerate()
        .await
        .map_err(backend_error)?
        .collect()
        .await;

    // One-time visibility into what the OS actually reports for Logitech nodes,
    // so a transport that uses an unexpected vendor page (e.g. a new BLE mouse)
    // can be diagnosed from `OPENLOGI_LOG=debug` without a rebuild.
    for d in all.iter().filter(|d| d.vendor_id == LOGITECH_VENDOR_ID) {
        debug!(
            name = %d.name,
            pid = format_args!("{:04x}", d.product_id),
            usage_page = format_args!("{:#06x}", d.usage_page),
            usage_id = format_args!("{:#06x}", d.usage_id),
            matched = is_hidpp_long_collection(d.usage_page, d.usage_id),
            "logitech HID node"
        );
    }

    Ok(all)
}

/// Whether an enumerated node belongs to the HID++ channel path.
///
/// Wraps [`is_hidpp_candidate`] with the parts only this backend can answer:
/// the platform node id needed to recognise a `hid-logitech-dj` child node.
pub(crate) fn is_hidpp_node(device: &async_hid::Device) -> bool {
    is_hidpp_candidate(
        device.vendor_id,
        device.product_id,
        device.usage_page,
        device.usage_id,
        is_receiver_child_node(&device.id),
    )
}

/// Whether an enumerated node belongs to the HID++ channel path.
///
/// Standalone drivers have precedence over the generic collection matcher. A
/// Litra Glow intentionally uses the same BLE usage collection as Logitech
/// HID++ peripherals, so the full product/usage tuple must be excluded here;
/// the collection itself remains a valid HID++ candidate for other products.
fn is_hidpp_candidate(
    vendor_id: u16,
    product_id: u16,
    usage_page: u16,
    usage_id: u16,
    receiver_child: bool,
) -> bool {
    vendor_id == LOGITECH_VENDOR_ID
        && is_hidpp_long_collection(usage_page, usage_id)
        && !matches_litra(vendor_id, product_id, usage_page, usage_id)
        && !receiver_child
}

/// Returns `true` when a HID++ node is a virtual per-device interface created by
/// the `hid-logitech-dj` kernel driver as a child of a Unifying or Bolt receiver.
///
/// On Linux, each device paired to a Unifying receiver gets its own hidraw node
/// whose sysfs path is a subdirectory of the receiver's HID device path. These
/// nodes expose the same HID++ long-report collection as the receiver, but HID++
/// communication must go through the receiver node, not these child nodes.
/// Probing them directly causes long timeouts and produces no useful inventory.
///
/// Detection: the sysfs path of a child node looks like
/// `.../0003:046D:C52B.0009/0003:046D:4076.000A`
/// while the receiver itself ends at `…/0003:046D:C52B.0009`. We check whether
/// any known receiver PID appears as a *parent directory* component in the path.
#[cfg(target_os = "linux")]
fn is_receiver_child_node(id: &async_hid::DeviceId) -> bool {
    use async_hid::DeviceId;
    let DeviceId::DevPath(dev_path) = id else {
        return false;
    };
    let Some(node_name) = dev_path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let sysfs_link = format!("/sys/class/hidraw/{node_name}/device");
    let Ok(real_path) = std::fs::canonicalize(&sysfs_link) else {
        return false;
    };
    is_receiver_child_sysfs_path(&real_path.to_string_lossy())
}

/// Determines whether a resolved sysfs path belongs to a device that is a
/// child of a known receiver. Separated from `is_receiver_child_node` so it
/// can be unit-tested without filesystem access.
#[cfg(any(target_os = "linux", test))]
fn is_receiver_child_sysfs_path(path: &str) -> bool {
    // Build parent-component markers from the canonical receiver registry so
    // adding a new receiver identity only needs to be done in one place.
    // The kernel HID device name format is "BUS:VID:PID.IFACE" with uppercase hex.
    crate::RECEIVERS.iter().any(|receiver| {
        let marker = format!(":{:04X}:{:04X}.", receiver.vendor_id, receiver.product_id);
        // A parent component contains the marker followed by at least one
        // more "/" — it is not the terminal component of the path.
        path.find(&marker)
            .is_some_and(|idx| path[idx + marker.len()..].contains('/'))
    })
}

#[cfg(not(target_os = "linux"))]
fn is_receiver_child_node(_id: &async_hid::DeviceId) -> bool {
    false
}

/// The host lock name of software id `id` on `node`: the node's own lock name
/// (see [`host_lock::node_lock_name`]) with the id appended, so the file sits
/// beside the node's register-phase lock and is unique to the node.
fn sw_id_lock_name(node: &NodeId, id: u8) -> String {
    format!("{}-sw-{id:02}", host_lock::node_lock_name(node))
}

/// Lease one software id in [`LEASABLE_SW_IDS`] on `node` that no channel of
/// this process and no other OpenLogi process holds, or `None` if every one
/// is taken.
fn try_lease_sw_id(node: &NodeId) -> Option<SwIdLease> {
    let node_name = host_lock::node_lock_name(node);
    let mut leases = SW_ID_LEASES.lock().unwrap_or_else(PoisonError::into_inner);
    for sw_id in LEASABLE_SW_IDS.filter_map(|id| RequestSwId::new(U4::from_lo(id))) {
        let id = sw_id.get().to_lo();
        let key = (node_name.clone(), id);
        if leases.contains(&key) {
            continue;
        }
        let lock = match host_lock::try_lock(&sw_id_lock_name(node, id)) {
            Ok(Some(lock)) => Some(lock),
            Ok(None) => continue,
            Err(error) => {
                if !SW_ID_LOCK_FALLBACK_REPORTED.swap(true, Ordering::Relaxed) {
                    warn!(
                        dir = %host_lock::lock_dir().display(),
                        %error,
                        "HID++ software-id lock directory unusable — ids are unique to this process only, \
                         so another OpenLogi process opening the same device may cross-match replies"
                    );
                }
                None
            }
        };
        leases.insert(key.clone());
        return Some(SwIdLease {
            id: sw_id,
            key,
            _lock: lock,
        });
    }
    None
}

/// Give `channel` a fixed software id on `node` for its lifetime, or refuse
/// when every id in [`LEASABLE_SW_IDS`] is leased.
///
/// The `Leased` policy is fixed-id by construction — rotation cannot be
/// combined with it, which is the point: concurrent channels that share a
/// rotating `1..=15` sequence eventually reuse the same id and cross-match.
/// Refusing on exhaustion is equally deliberate: the default id is
/// [`LINUX_KERNEL_SW_ID`], which the pool leaves out, so falling back to it
/// would silently recreate the response cross-matching this allocator exists
/// to prevent. A refused open surfaces as a failed probe, which the ledger
/// replays and retries next tick.
fn configure_channel_sw_ids(channel: &mut HidppChannel, node: &NodeId) -> Result<(), BackendError> {
    let lease = try_lease_sw_id(node).ok_or_else(|| {
        BackendError::Backend(
            "every leasable HID++ software id on this node is leased by this or other OpenLogi processes — refusing an open that would share one".into(),
        )
    })?;
    channel.set_sw_id_policy(SwIdPolicy::Leased {
        id: lease.id(),
        lease: Box::new(lease),
    });
    Ok(())
}

pub(crate) async fn open_hidpp_channel(
    dev: &async_hid::Device,
    device_io: DeviceIoGate,
) -> Result<Option<Arc<HidppChannel>>, BackendError> {
    open_hidpp_channel_inner(dev, device_io, None).await
}

/// Open a native HID++ channel with `observer` installed before the channel's
/// reader thread starts.
pub(crate) async fn open_hidpp_channel_with_observer(
    dev: &async_hid::Device,
    device_io: DeviceIoGate,
    observer: Arc<dyn ChannelObserver>,
) -> Result<Option<Arc<HidppChannel>>, BackendError> {
    open_hidpp_channel_inner(dev, device_io, Some(observer)).await
}

async fn open_hidpp_channel_inner(
    dev: &async_hid::Device,
    device_io: DeviceIoGate,
    observer: Option<Arc<dyn ChannelObserver>>,
) -> Result<Option<Arc<HidppChannel>>, BackendError> {
    device_io.ensure_allowed()?;
    // `Device: Deref<Target = DeviceInfo>` — clone the deref'd value because
    // the channel keeps it for the lifetime of the open.
    let info: DeviceInfo = (**dev).clone();
    // On Windows the short (0x10) and long (0x11) HID++ report collections are
    // exposed as separate device interfaces, so the channel must open both and
    // route by report id (see WindowsHidppChannel). Elsewhere one node carries
    // both reports (or is long-only), handled by AsyncHidChannel.
    #[cfg(target_os = "windows")]
    {
        let raw = WindowsHidppChannel::open(dev, info.clone(), device_io)
            .await
            .map_err(backend_error)?;
        let channel = match hidpp_channel_from_raw(raw, observer).await {
            Ok(mut c) => {
                configure_channel_sw_ids(&mut c, &node_id(&info))?;
                Arc::new(c)
            }
            Err(e) => {
                debug!(name = %info.name, error = ?e, "not a HID++ channel");
                return Ok(None);
            }
        };
        Ok(Some(channel))
    }

    #[cfg(not(target_os = "windows"))]
    {
        let (reader, writer) = dev.open().await.map_err(open_error)?;
        device_io.ensure_allowed()?;
        // BLE-direct devices expose only the long HID++ report; flag the channel so
        // it advertises short-unsupported and the `hidpp` channel up-converts shorts.
        let long_only = is_long_only_collection(info.usage_page, info.usage_id);
        let raw = AsyncHidChannel::new(reader, writer, info.clone(), long_only, device_io);
        let channel = match hidpp_channel_from_raw(raw, observer).await {
            Ok(mut c) => {
                configure_channel_sw_ids(&mut c, &node_id(&info))?;
                Arc::new(c)
            }
            Err(e) => {
                debug!(name = %info.name, error = ?e, "not a HID++ channel");
                return Ok(None);
            }
        };
        // Logged once per actual open. The inventory watcher reuses channels across
        // reconciliations, so a steadily-connected device should log this on first
        // sight (and on reconnect) only — not every pass.
        debug!(name = %info.name, vid = format_args!("{:04x}", info.vendor_id), "opened HID++ channel");
        Ok(Some(channel))
    }
}

pub(crate) async fn hidpp_channel_from_raw(
    raw: impl RawHidChannel,
    observer: Option<Arc<dyn ChannelObserver>>,
) -> Result<HidppChannel, hidpp::channel::ChannelError> {
    match observer {
        Some(observer) => HidppChannel::from_raw_channel_with_observer(raw, observer).await,
        None => HidppChannel::from_raw_channel(raw).await,
    }
}

#[cfg(test)]
mod sw_id_lease_tests {
    use std::fs::{File, TryLockError};

    use openlogi_device::backend::NodeId;
    use openlogi_device::host_lock;

    use super::{LEASABLE_SW_IDS, SW_ID_LEASES, sw_id_lock_name, try_lease_sw_id};

    /// A node no real device has, unique to this process and test, so tests
    /// neither lease each other's ids nor a running agent's.
    fn node(tag: &str) -> NodeId {
        NodeId::from(format!("sw-id-lease-test-{}-{tag}", std::process::id()))
    }

    /// A leased id's lock file is held for as long as the lease lasts, as seen
    /// through a second open of the file — a separate open file description,
    /// which is exactly what another process holds.
    #[test]
    fn lease_holds_the_ids_os_lock_until_dropped() {
        let node = node("hold");
        let lease = try_lease_sw_id(&node).expect("a fresh node has every id free");
        let id = lease.id().get().to_lo();
        let observer = File::open(host_lock::lock_dir().join(sw_id_lock_name(&node, id)))
            .expect("leasing creates the id's lock file");
        assert!(
            matches!(observer.try_lock(), Err(TryLockError::WouldBlock)),
            "a leased id's lock file must be held"
        );

        drop(lease);
        assert!(
            !SW_ID_LEASES
                .lock()
                .unwrap()
                .contains(&(host_lock::node_lock_name(&node), id))
        );
        observer
            .try_lock()
            .expect("dropping the lease releases the OS lock");
    }

    /// An id whose lock another process holds is skipped, not shared.
    #[test]
    fn lease_skips_an_id_held_by_another_process() {
        let node = node("skip");
        let first = *LEASABLE_SW_IDS.start();
        let foreign = host_lock::try_lock(&sw_id_lock_name(&node, first))
            .unwrap()
            .expect("nothing else locks this test's node");

        let lease = try_lease_sw_id(&node).expect("the rest of the pool remains");
        assert_ne!(
            lease.id().get().to_lo(),
            first,
            "an id locked by another process must be skipped"
        );
        drop(lease);
        drop(foreign);
    }

    /// The kernel's `hid-logitech-hidpp` sends every request with software id
    /// 1, outside any lease, so the pool never hands that id out: not first
    /// on a fresh node, and not once every other id is taken (#2376).
    #[test]
    fn the_pool_never_leases_the_linux_kernels_sw_id() {
        let node = node("kernel");
        let pool: Vec<_> = std::iter::from_fn(|| try_lease_sw_id(&node)).collect();
        let ids: Vec<u8> = pool.iter().map(|lease| lease.id().get().to_lo()).collect();
        assert_eq!(
            ids,
            (2..=15).collect::<Vec<u8>>(),
            "the pool is 2..=15 in order: id 1 belongs to the Linux kernel"
        );
        drop(pool);
    }

    #[test]
    fn leases_on_one_node_are_unique_until_dropped() {
        let node = node("unique");
        let a = try_lease_sw_id(&node).unwrap();
        let b = try_lease_sw_id(&node).unwrap();
        assert_ne!(a.id(), b.id());
        let first = a.id();
        drop(a);
        let c = try_lease_sw_id(&node).unwrap();
        assert_eq!(c.id(), first, "a dropped id is reusable");
        drop(b);
        drop(c);
    }

    /// Ids are per node: another node's report stream cannot cross-match, so
    /// exhausting one node's pool must not refuse an open on another.
    #[test]
    fn unrelated_nodes_do_not_share_one_pool() {
        let left = node("left");
        let right = node("right");
        let all_of_left: Vec<_> = LEASABLE_SW_IDS
            .map(|_| try_lease_sw_id(&left).expect("a fresh node has every id free"))
            .collect();
        assert!(
            try_lease_sw_id(&left).is_none(),
            "a channel past the pool on one node is refused"
        );

        let on_right = try_lease_sw_id(&right).expect("another node is unaffected");
        assert_eq!(on_right.id().get().to_lo(), *LEASABLE_SW_IDS.start());
        drop(on_right);
        drop(all_of_left);
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) struct AsyncHidChannel {
    reader: Mutex<DeviceReader>,
    writer: Mutex<DeviceWriter>,
    info: DeviceInfo,
    connected: AtomicBool,
    /// Whether the last write was refused by the kernel (#1799) — logged once
    /// per refusal spell rather than on every retry.
    #[cfg(target_os = "macos")]
    writes_refused: AtomicBool,
    device_io: DeviceIoGate,
    /// Whether the device exposes only the long HID++ report (a BLE-direct
    /// peripheral on macOS). Reported via `supports_short_long_hidpp` so the
    /// `hidpp` channel up-converts outgoing short messages to long.
    long_only: bool,
}

#[cfg(not(target_os = "windows"))]
impl AsyncHidChannel {
    pub(crate) fn new(
        reader: DeviceReader,
        writer: DeviceWriter,
        info: DeviceInfo,
        long_only: bool,
        device_io: DeviceIoGate,
    ) -> Self {
        Self {
            reader: Mutex::new(reader),
            writer: Mutex::new(writer),
            info,
            connected: AtomicBool::new(true),
            #[cfg(target_os = "macos")]
            writes_refused: AtomicBool::new(false),
            device_io,
            long_only,
        }
    }

    fn mark_disconnected(&self) {
        if self.connected.swap(false, Ordering::AcqRel) {
            debug!(name = %self.info.name, "HID channel disconnected");
        }
    }
}

#[cfg(not(target_os = "windows"))]
#[async_trait]
impl RawHidChannel for AsyncHidChannel {
    fn vendor_id(&self) -> u16 {
        self.info.vendor_id
    }

    fn product_id(&self) -> u16 {
        self.info.product_id
    }

    async fn write_report(&self, src: &[u8]) -> Result<usize, Box<dyn Error + Send + Sync>> {
        self.device_io.ensure_allowed()?;
        let mut w = self.writer.lock().await;
        self.device_io.ensure_allowed()?;
        match w.write_output_report(src).await {
            Ok(()) => {
                #[cfg(target_os = "macos")]
                if self.writes_refused.swap(false, Ordering::AcqRel) {
                    info!(name = %self.info.name, "macOS accepts HID++ writes again");
                }
                Ok(src.len())
            }
            Err(e) => {
                if matches!(e, async_hid::HidError::Disconnected) {
                    self.mark_disconnected();
                }
                #[cfg(target_os = "macos")]
                if !transfer_refused(&e) {
                    // Some other failure: the spell, if any, is over, and
                    // this one is for the caller to judge on its own.
                    self.writes_refused.store(false, Ordering::Release);
                } else if !self.writes_refused.swap(true, Ordering::AcqRel) {
                    warn!(name = %self.info.name, error = %e, "{TRANSFER_REFUSED_HINT}");
                }
                Err(e.into())
            }
        }
    }

    async fn read_report(&self, buf: &mut [u8]) -> Result<usize, Box<dyn Error + Send + Sync>> {
        let result = {
            let mut r = self.reader.lock().await;
            r.read_input_report(buf).await
        };
        match result {
            Ok(n) => Ok(n),
            // The device disconnected — there will never be another input
            // report, so this is the permanent-failure case of the
            // `RawHidChannel::read_report` contract: errors are retried by the
            // `hidpp` read loop (surfacing this one would busy-spin a core
            // until the inventory watcher evicts the channel), so park instead.
            // The contract guarantees every caller races this future against
            // the channel's close signal, which tears the read down on drop.
            Err(async_hid::HidError::Disconnected) => {
                self.mark_disconnected();
                std::future::pending().await
            }
            Err(e) => Err(e.into()),
        }
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    fn writes_refused(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.writes_refused.load(Ordering::Acquire);
        #[cfg(not(target_os = "macos"))]
        false
    }

    fn supports_short_long_hidpp(&self) -> Option<(bool, bool)> {
        // USB / receiver collections carry both reports; BLE-direct collections
        // are long-only (no short report on macOS), where the `hidpp` channel
        // up-converts outgoing short messages to long.
        Some((!self.long_only, true))
    }

    async fn get_report_descriptor(
        &self,
        _buf: &mut [u8],
    ) -> Result<usize, Box<dyn Error + Send + Sync>> {
        Err("get_report_descriptor is not implemented; pre-filter to HID++ usage pages".into())
    }
}

#[cfg(test)]
mod tests;
