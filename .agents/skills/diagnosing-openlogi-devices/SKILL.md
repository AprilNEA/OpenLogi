---
name: diagnosing-openlogi-devices
description: "Diagnoses OpenLogi HID/HID++ failures across enumeration, open, probe, IPC, and UI layers. Use for missing devices, failed opens or pairing, stale inventory, disconnect/reconnect failures, unsupported controls, or CLI/GUI disagreement."
---

# Diagnose OpenLogi Devices

Find the first failing layer before proposing a permission change or code fix.

## Establish the observation

1. Record the app/agent/CLI versions, OS, installation source, and active profile.
   Record the model and connection type: Bolt, Unifying, Bluetooth-direct, or wired.
   Distinguish an absent receiver from a paired device that is asleep or offline.
2. Read the existing report and logs before asking for new captures. Record the
   failing action, expected result, and whether the failure repeats.
3. Compare `openlogi list` stdout **and stderr** with the GUI, using the same profile.
   Read [list provenance](../../../crates/openlogi-cli/src/cmd/list.rs) if ambiguous:
   - `inventory read from the running agent` uses the GUI's HID inventory source.
   - Direct fallback uses the CLI's own permission identity and HID stack.
     A timeout or incompatible protocol can cause fallback, not just an absent agent.
   - Camera enumeration is direct in both modes; do not infer HID permission from it.
4. Use the failing agent's logs. If more detail is required, use `OPENLOGI_LOG=debug`
   with the correct launch path. A new foreground process can change permission
   attribution. Missing debug lines in an info-level log prove nothing.

## Locate the failure

| Evidence | Investigate next |
| --- | --- |
| No matching HID interfaces | Connection, model identity, transport, registry/enumeration filters |
| Interface found, open fails | Permission status of the opener, exclusive ownership, host transport |
| Channel opens, feature probe times out or fails | HID++ request/response and transport; do not reset permissions by default |
| Direct CLI works, agent inventory fails | Compare process identity, versions, profiles, and agent logs |
| Compatible agent snapshot has the device, GUI does not | IPC delivery, desktop state, capability filtering, presentation |
| Device appears, one feature fails | Reported feature ID/version, capability gating, then the owning operation |

For macOS symptoms, load the existing
[permission skill](../openlogi-macos-permissions/SKILL.md).
Use its identity map and read-only diagnosis; do not duplicate TCC procedures.
For Linux access failures, inspect the relevant `hidraw`, `input/event`, and
`uinput` permissions using [Linux access guidance](../../../docs/INSTALL-linux.md).
Do not install rules, change ACLs, reset permissions, or stop another app without
authorization. Do not diagnose a Windows failure from a macOS permission model.

## Choose the smallest diagnostic

Read the [diagnostic command definitions](../../../crates/openlogi-cli/src/cmd/diag.rs)
and the selected subcommand before running it. Explain direct hardware access and
coordinate with competing clients. Do not present enumeration as a zero-write session:
receiver discovery can enable notifications and request arrival reports.

| Diagnostic | Effect on the device |
| --- | --- |
| `diag features` | Reads feature/firmware tables for all online devices; has no `--device` flag |
| `diag battery`, `diag onboard` | Read the selected device |
| `diag controls` | Reads; `--reset` lands every control back on native reporting |
| `diag wheel` | Reads the wheel mode; `--resolution` writes without restoring |
| `diag sidetone` | Reads the level; a `LEVEL` argument writes without restoring |
| `diag mouse-buttons` | Can hold the mouse in host mode while it watches. If the command is interrupted, switch the mouse off and on |
| `diag dpi`, `diag pointer-speed` | Write a test value and attempt restoration; failures can prevent restoration |
| `diag smartshift` | Toggles the mode and attempts restoration. `--leave-flipped`, `--sensitivity`, and `--torque` write without restoring |
| `diag zones` | Lights each key zone in turn, asks which key lit, and writes `zones.tsv` in the working directory. Only a keyboard with the `0x8071` effect engine returns to its own lighting |
| `diag lighting` | Writes lighting without restoring |
| `diag host-switch` | Sends the device to another host through the running agent; the device leaves this computer |
| `diag hidpp` | Sends raw feature calls, which can change any setting. Call only functions whose specification says they read |

`controls --reset`, `hidpp`, and `zones` refuse to run while the agent runs.

Diagnostic `--device` takes a case-insensitive substring. If several online devices
match, an exact name wins; otherwise the command stops and lists the matches.
Without `--device`, a command uses the first online device that has the feature, so
name the target before writes.
Get authorization for setting writes or pairing/unpairing; do not run them as
default triage. Stop if ownership, target selection, or restoration is uncertain.

## Reproduce in the owning layer

Use [change verification](../verifying-openlogi-changes/SKILL.md#reproduce-regressions-before-fixing-them)
for the before/after test requirements. Start with an existing test seam:

- Enumeration, stale channels, and recovery: [device replay tests](../../../crates/openlogi-device/src/inventory/replay_tests.rs).
- Agent lifecycle: [injected inventory tests](../../../crates/openlogi-agent-core/src/watchers/inventory/replay_tests.rs)
  or [pairing tests](../../../crates/openlogi-agent-core/src/watchers/pairing/replay_tests.rs).
- IPC delivery and replacement: [IPC client tests](../../../crates/openlogi-ipc/src/client.rs)
  or [desktop IPC tests](../../../crates/openlogi-desktop/src/services/ipc.rs).
- Presentation only: [UI testing](../testing-openlogi-ui/SKILL.md), not a second mock framework.

Keep node presence, channel connectivity, paired-slot state, and published inventory
distinct. Assert intermediate cleanup and replacement, not only the final online state.

## Return actionable evidence

- Separate observed facts, suspected cause, and the next discriminating check.
  Quote the decisive error with its process, profile, and transport context.
- Redact serials, receiver IDs, Bluetooth addresses, pairing secrets, usernames,
  and host paths before sharing. Preserve protocol fields needed for diagnosis.
  Do not request full config or raw traffic when a sanitized excerpt is enough.
- For code changes, follow the owning crate's rules and
  [verification workflow](../verifying-openlogi-changes/SKILL.md).
  Use sanitized fixtures; derive expected values independently of the parser under test.
- If a new capture is justified, use
  [fixture contribution](../contributing-device-fixtures/SKILL.md).
  Report hardware verification separately. Checks without the affected physical
  device do not establish that the physical failure is fixed.
