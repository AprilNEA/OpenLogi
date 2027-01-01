# openlogi-hid

HID++ device discovery and control helpers for OpenLogi.

This crate connects [`openlogi-device`](https://crates.io/crates/openlogi-device)
to the host through [`async-hid`](https://crates.io/crates/async-hid). It owns
native transport, permissions, the on-disk probe cache, and complete lighting
transactions. Protocol and device policy live in `openlogi-device`.

Use this crate when OpenLogi needs to talk to Logitech HID++ devices through the
host HID stack. Use `openlogi-hidpp` directly when implementing protocol-level
feature support that is independent of OpenLogi's discovery and transport
policy.

Public entry points include:

- `enumerate` for a one-shot inventory of receivers and paired devices.
- `list_pairing_receivers`, `run_pairing`, and `unpair` for receiver pairing.
- `get_dpi`, `set_dpi`, SmartShift, high-resolution wheel, thumbwheel, and
  reprogrammable-control helpers for supported HID++ features.
- `set_keyboard_color_with` for a solid `openlogi_core::color::Rgb` over a selected feature,
  with the lighting worker retaining ownership through cleanup.
- `dump_features` and `dump_reprog_reporting` for diagnostics.
- `apply_litra`, `read_litra_state`, and `watch_litra` resolve the light model from the complete route.
- `run_keyboard_capture_session` with a `KeyboardWanted` set of HID++
  `ControlId`s and keypad `GridKey`s; captured edges carry the corresponding
  `ButtonId` without a caller-supplied mapping.
- The re-exported `_on` operations for callers that already own a shared channel.

Use `RouteLocks` for an independent per-route transaction domain. Its typed
`DeviceRoute` keys distinguish receiver protocols even when their display text matches.

`lighting::LightingJob::spawn` passes a `CancellationToken` to the transaction.
Check cancellation between native requests; the worker retains its route lock
until any in-flight write and cleanup finish. Dropping the job cancels the token;
`detach` leaves the transaction running.

Control sessions keep the protocol's `CidInfo`, `ControlId`, and `TaskId`
types through capability checks and reporting writes. `ReprogControlsV4` adds
the reporting-change subscription policy to the protocol feature.

`CaptureSpec::controls` names each captured control's `ControlId`, `ButtonId`,
and `CaptureRole`. Arming applies capability fallbacks and orders firmware
writes by role; implicit DPI/ModeShift aliases share one press lifecycle.

Thumbwheel capture uses `hidpp::feature::thumbwheel` for protocol calls and events.
The device layer owns scroll scaling and restores the reporting mode and sign found before capture.

For scripted or non-native backends, call `openlogi_device::write` with an
explicit backend. The CLI uses that layer directly for `get_backlight` and
`dump_reprog_controls`.
