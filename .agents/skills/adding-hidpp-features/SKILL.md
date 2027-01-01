---
name: adding-hidpp-features
description: "Adds or extends support for a Logitech HID++ 2.0 feature in OpenLogi, from the protocol wrapper to the device layer, agent, CLI, and settings app. Use when implementing a feature ID such as 0x8300, adding a function, event, or version to an existing wrapper, or exposing a device setting or capability that the firmware already offers."
---

# Add an HID++ Feature

Most features cross 5 to 11 crates. Decide how far the feature goes before you write code,
then work from the protocol outward.

## Establish the protocol facts

1. Read [openlogi-hidpp](../../../crates/openlogi-hidpp/AGENTS.md) and
   [openlogi-device](../../../crates/openlogi-device/AGENTS.md).
2. Find the feature in `known_features!` in `crates/openlogi-hidpp/src/feature/registry.rs`.
   A row without a type is a feature that OpenLogi knows only by name.
3. Take the functions, byte offsets, ranges, and events from the Logitech specification.
   The `openlogi-hidpp` crate documentation links the public folder. If a fact comes from
   another source, name the source in the module documentation: firmware traffic, Options+,
   or Solaar.
4. Write down which feature version adds each function and field.
5. If a real device is available, run `openlogi diag features` to read its feature table
   and versions. `openlogi diag hidpp --feature <id> --call <fn>` calls one function. A
   call can change the device, so ask before you send a write to hardware.

## Choose the layers

Stop at the CLI when no result from real hardware confirms the behavior yet. Pointer
scaling (`0x2205`) shipped as a wrapper and a `diag` command in #1347, and its settings came
later in #1922.

| Layer | Add | Needed for |
|---|---|---|
| `openlogi-hidpp/src/feature/<name>.rs` | wrapper with `#[derive(Feature)]`, its `mod` line in `feature.rs`, and its type in `known_features!` | every feature |
| `openlogi-core/src/hid/` | validated value type; new `HidppOperation` variants in `error.rs` | a value or error that leaves the device layer |
| `openlogi-device/src/write/<name>.rs` | the `*_on(&SharedChannel)` operation and its route version, re-exported from `lib.rs` | every read or write |
| `openlogi-hid/src/host.rs` | the route version with this host's backend | the CLI |
| `openlogi-cli/src/cmd/diag/<name>.rs` | a command that reads, writes, and reports what the device confirms | every feature, so that an owner of the hardware can test it |
| `openlogi-core/src/device.rs` | `Capabilities` flag, set in `from_feature_ids` | a UI or agent decision |
| `openlogi-ipc/src/ipc.rs` | methods, under the [wire rules](../../../crates/openlogi-ipc/AGENTS.md) | the settings app or overlay |
| `openlogi-agent/src/server.rs`, `openlogi-agent-core` | the handler; concurrent writes of one setting go through a `WriteOrder` | the same |
| `mock_agent.rs`, `openlogi-fixture/src/schema.rs`, `openlogi-cli/src/cmd/fixture/record_profile.rs` | the setting's mock and recorded state | the same |
| `openlogi-desktop`, `openlogi-ui/locales/` | the panel, under the [GUI rules](../../../crates/openlogi-desktop/AGENTS.md#gui-rules) | the settings app |
| `docs/USAGE.md`, `docs/CONFIGURATION.md`, `README.md` | the command, the configuration key, the user-visible feature | what the change adds |

For a complete example, read `ed4a2bf5` (sidetone, `0x8300`): one value, one capability,
and every layer.

## Check the known failure modes

Each item was a bug that shipped or a later fix.

- Read a field or call a function only from the feature version that defines it. Pass the
  version from the root `getFeature` reply (#1941, #1952).
- When a write replaces a whole byte or mask, read it first and send back the bits that
  OpenLogi does not model (#1933).
- Refuse a short reply or an out-of-range value as an error. Do not read a zero-filled
  field as a value (#1939).
- Find out whether the device changes the setting itself, for example with a key or a DPI
  button. If it does, recognize its broadcast in `inventory/events.rs`, so that
  `settings_revision` moves and clients read the setting again (#1791, #1940).
- Find out whether the device keeps the value after a power cycle. Reapply a volatile
  value through the reconnect path in `orchestrator/reapply.rs` (#1270, #1997). Do not
  write a value that the device keeps.
- Find out what an immediate read returns after a write. A G535 returns the old sidetone
  level for about 200 ms, so its write trusts the echo.
- If the feature diverts controls or changes the device mode, save the state before the
  change and restore it on every exit, including a lost connection (#2222, #2496).
- When you add a `Capabilities` flag or an event index, increase `SCHEMA_VERSION` in
  `inventory/persist.rs`. Otherwise a cached device hides the feature after an update
  until its feature table is read again. About half of the commits that added a flag
  missed this step.
- Decide support from the capability, never from the device kind.

## Verify

1. Test the wrapper with `channel::mock::feature_call`. Assert the request bytes as well
   as the decoded reply. Give each payload byte a different value, so that a wrong offset
   fails. Cover an unknown value and each side of a version boundary.
2. Test the device operation with `channel::scripted`. Cover a device without the feature
   and a device that returns an error.
3. Test `Capabilities::from_feature_ids` with the feature table of a real device.
4. Run the checks for the changed boundaries from
   [verifying-openlogi-changes](../verifying-openlogi-changes/SKILL.md). `openlogi-hidpp`,
   `openlogi-device`, and `openlogi-core` must also pass the `wasm` job.
5. Report the model, connection, and firmware that confirmed the behavior. If no hardware
   was available, say so and give the `diag` command that an owner can run.
