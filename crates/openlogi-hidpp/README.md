# openlogi-hidpp

OpenLogi's hard fork of the [`hidpp`](https://crates.io/crates/hidpp) crate —
an implementation of the Logitech HID++ protocol.

- **Upstream:** <https://github.com/lus/logy> (crate `hidpp`)
- **Forked at:** commit `135c5600807845c269b5d5bfa1f33032281fbd86` (upstream v0.3.0, 2025-12-26)
- **License:** 0BSD © Lukas Schulte Pelkum (see [`LICENSE`](./LICENSE))

The library target is named `hidpp`, so dependents `use hidpp::…` unchanged.
Upstream records the code's provenance, not a merge target. The fork follows
OpenLogi's architecture and coding standards independently.

The crate is versioned with the OpenLogi workspace (unified versioning), not
upstream's `0.3.0` — that number is provenance, recorded above.

## Feature coverage

Beyond upstream, this fork adds typed wrappers for a broad set of HID++ 2.0
features. Each is registered in [`feature::registry`] and obtained via
`device.get_feature::<…>()`; implemented areas include:

- **Device & power** — Root, FeatureSet, DeviceInformation, DeviceTypeAndName,
  DeviceFriendlyName, UnifiedBattery, WirelessDeviceStatus.
- **Hosts & platform** — HostsInfo, ChangeHost, MultiPlatform, DualPlatform.
- **Pointer & wheel** — MousePointer, AdjustableDpi, ExtendedAdjustableDpi,
  VerticalScrolling, HiResWheel, Thumbwheel, SmartShift (and enhanced).
- **Controls & remapping** — ReprogControls (`0x1b04`, with named control-id and
  task-id constants), PersistentRemappableAction.
- **Keyboard** — Fn inversion (legacy and multi-host), DisableKeys,
  DisableKeysByUsage, ModeStatus.
- **Lighting** — Backlight, Illumination, BrightnessControl, ColorLedEffects,
  RgbEffects, PerKeyLighting.
- **Audio** — Sidetone, Equalizer.
- **Report rate** — AdjustableReportRate, ExtendedAdjustableReportRate.
- **Touch, crown & misc** — Crown, MultiRoller (`0x4610`), TouchpadRawXy, TouchMouseRaw,
  SolarKeyboardDashboard.

Each wrapper encodes/decodes the official wire format, models domain values with
enums/bitflags/newtypes, returns `Hidpp20Error::UnsupportedResponse` for unknown
wire values rather than guessing, and is unit-tested against the published spec.

Lighting wrappers share `feature::{Rgb, LedBinIndex}`; touch wrappers share
`feature::Origin`. Per-key lighting accepts `ZoneId`, which excludes reserved
terminators. SmartShift reads return validated current levels, and both DPI
features use the same range grammar and `DpiRange::expand` implementation.

Feature constructors and HID++ 2.0 headers take `protocol::v20::FeatureIndex`, not a feature ID or a raw byte. Construct indices explicitly with `FeatureIndex::new` at discovery boundaries; use `ROOT` for the Root feature and `ERROR` for error-response headers. With the optional `serde` feature, an index serializes as its original byte.

Device addresses use `protocol::DeviceIndex` in both protocol headers, register calls, and receiver connection notifications; `DIRECT` addresses a directly connected peripheral and `RECEIVER` addresses the receiver itself. Both encode as `0xff`, with the channel endpoint determining the target. Explicit `new` constructors keep device addresses and feature indices from being passed in each other's place.

### Disable Keys integration

`DisableKeys` (`0x4521`) is used beyond this protocol wrapper: OpenLogi's device
layer reads the supported mask, preserves advertised unknown disabled bits, and
confirms writes by reading them back. The agent serializes manual and lifecycle
writes on the inventory-owned channel. The desktop's capability-gated Device
card saves only confirmed known keys. See [Disabled keys configuration and
recovery](../../docs/CONFIGURATION.md#disabled-keys) for supported controls,
persistence, and reconnect behavior. `DisableKeysByUsage` is a separate feature;
this card does not provide arbitrary key remapping.

[`feature::registry`]: ./src/feature/registry.rs
