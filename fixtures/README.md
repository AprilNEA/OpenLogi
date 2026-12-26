# OpenLogi fixture corpus

This directory is the repository-level home for reviewed, sanitized
captures produced by `openlogi fixture record`. One physical specimen owns one
directory:

```text
fixtures/devices/<synthetic-specimen-id>/
  manifest.json
  profile.json
  cases/
    <operation>.json
```

Only privacy-verified fixture assets belong here. Never commit native recorder
output, host paths, original hardware identities, passkeys, or unsanitized
temporary files. Run `openlogi fixture verify <fixture-directory>` before
review. `cargo test -p openlogi-cli fixture::verify` also discovers and strictly
verifies every fixture directory in this corpus and the packaged synthetic
corpus, including newly added specimens.

## Automatic verification

The repository tests discover every specimen through `openlogi_fixture::fs::repository_corpus`. Missing files, extra files, symlinks, invalid identities, and an absent or empty repository corpus fail the suite. Published packages without the repository workspace report that the contributed corpus is unavailable; their embedded synthetic fixture remains testable.

Run the complete recorded-data chain on macOS:

```sh
cargo test -p openlogi-cli -p openlogi-agent-core -p openlogi-agent -p openlogi-desktop contributed_corpus
cargo test -p openlogi-cli fixture::verify
cargo test -p openlogi-fixture --features fs fs::tests
```

| Boundary | Automated contract |
| --- | --- |
| CLI / device operations | Every declared case executes its production read and consumes every required cassette exchange. Settings match the profile. Feature tables, control tables, and battery diagnostics match fixed reviewed expectations. |
| Agent hardware | All recorded DPI, SmartShift, wheel, and backlight reads use the injected backend, exact-route registry, receiver lease, and device-I/O gate. An unpublished route and a suspended gate refuse the operation. Resuming permits the recorded read on one channel. |
| Mock Agent / IPC | Every profile supplies the real mock RPC handlers. Tests check setting support, DPI and SmartShift write/readback, snapshots, and frozen-time observations. Unix tests run the production handshake and bincode socket transport in an isolated process. |
| Desktop | Every profile enters `AppState::apply_agent_snapshot`. Tests check identity, routes, battery, measured capabilities, expected detail tabs, and stable identity across offline/online snapshots. |

The operation expectation file is [`corpus_diagnostics.json`](../crates/openlogi-cli/src/cmd/fixture/record_case/corpus_diagnostics.json). Each feature tuple is `[feature_id, version, type_bits]`; each control tuple is `[control_id, task_id, capability_bits]`. A battery-free device states `raw_battery: null`, which is reviewed as the recorded absence of the battery feature rather than a diagnostic string; a device without `0x1b04` states `controls: null` the same way. The initial tables were transcribed from reviewed response payloads, independently of the production decoder. Tests never regenerate expectations. When adding a specimen, review and add its exact case set, diagnostics, and desktop tab expectations. Unknown operations, missing expectations, deleted reviewed specimens, and changed case coverage fail.

All suites run under the existing workspace test jobs. CI selects those jobs when source, fixtures, test resources, dependencies, toolchain settings, or CI configuration change. Pure Markdown and unrelated design assets skip the test runners. The path filter lives in the `fmt` job of [ci.yml](../.github/workflows/ci.yml); local `cargo test` commands always run the requested suites. Linux and Windows run device and Agent tests; macOS also runs desktop tests. Unix socket isolation is unavailable on the fixed Windows pipe, so Windows runs the in-memory RPC suite instead.

These contributions contain individual read operations, not full discovery sessions. Agent tests publish an opened recorded route as fixture setup; separate synthetic enumeration tests cover discovery and reconnect topology. The corpus replay helper rejects multi-device and raw-HID profiles instead of guessing an operation target. Firmware cases remain excluded pending privacy classification. Mock writes, offline transitions, and replay do not establish physical write behavior, gestures, haptics, radio reconnects, or OS permissions.

## Contribute a device fixture

Use the contribution wizard instead of writing `manifest.json`, synthetic
identities, case relationships, or occurrence counts by hand:

```sh
openlogi fixture contribute \
  --id mx-master-3s-001 \
  --name "MX Master 3S" \
  --device "MX Master 3S" \
  --output fixtures/devices/mx-master-3s-001
```

The first run talks only to the running Agent and writes a privacy-safe semantic
profile plus resumable state. It then asks you to stop the Agent and rerun the
same command. The second run uses the CLI's own HID permission to capture all
eight supported read-only operations, self-replays them, generates the exact
identity ledger and case relationships, and runs strict on-disk verification.
Nothing is uploaded automatically.

Before selecting a target, direct discovery may enable wireless notifications
and request arrival reports on connected receivers. Notification flags are not
restored. The CLI warns before discovery; captured operations do not change
device settings or pairings.

Use `--profile-only` when direct HID access is unavailable. Standalone raw-HID
devices automatically produce profile-only fixtures because the cassette
format covers HID++, not raw device writes. A profile-only contribution is
still useful for the mock Agent and desktop tests.

Keep the same physical device connected between both runs. On macOS the Agent
and CLI are separate Input Monitoring identities, so permission granted to one
does not grant it to the other. The wizard deliberately does not add raw
recording to Agent IPC.

The small built-in synthetic profile is packaging data rather than captured
corpus. It stays under
`crates/openlogi-fixture/fixtures/devices/openlogi-canonical-synthetic-001/` so
the published `openlogi-fixture` crate and mock agent remain self-contained.
It intentionally declares no recorded cases or hardware provenance.

## MX Master 4 capture

`devices/mx-master-4-001` was captured on macOS on 2026-10-10 through a Bolt receiver (`046d:c548`, slot 2). The mouse reports model ID `0xb042`. The semantic profile came from CLI and Agent 0.8.11; the HID++ cassettes came from the repository CLI 0.8.13. Receiver and device identities are synthetic.

The fixture contains seven cases: feature table, reprogrammable controls, raw battery, DPI, SmartShift, wheel mode, and unsupported backlight state. The DPI capture reports 2000 DPI with a supported range of 200–8000 in steps of 50. The control table has nine entries, including separate gesture (`0x00c3`) and haptic panel (`0x01a0`) controls. Regression tests replay DPI and control reads through the production operations and require complete cassette consumption.

The firmware-entities case is excluded because nonzero `extra_version` bytes and entity flags beyond the active bit remain unclassified. The generated manifest retains the seven accepted cases and their existing identity occurrences. This capture does not verify setting writes, haptic output, gestures, or physical wheel behavior. The Agent and Overlay were restored after capture.

## MX Anywhere 3S capture

`devices/mx-anywhere-3s-001` was captured on macOS 26.4 on 2026-10-10 through Bluetooth LE (`046d:b037`). The semantic profile came from CLI and Agent 0.8.11; the HID++ cassettes came from the repository CLI 0.8.13. Device identities are synthetic.

The fixture contains seven cases: feature table, reprogrammable controls, raw battery, DPI, SmartShift, wheel mode, and unsupported backlight state. All 65 exchanges use 20-byte long reports. The DPI capture reports current and default values of 1000 DPI, with a supported range of 200–8000 in steps of 50. The control table has seven entries, including a physical control (`0x00c4`) with raw XY and analytics flags and a virtual control (`0x00d7`) with forced raw XY. Regression tests replay DPI and control reads through the production operations, exercise Bluetooth short-to-long request widening, and require complete cassette consumption.

The firmware-entities case is excluded because nonzero `extra_version` bytes remain unclassified. The generated manifest retains the seven accepted cases and removes the excluded case's unit-ID occurrence. This capture does not verify setting writes, gestures, physical wheel behavior, or reconnects. The Agent and Overlay were restored after capture.

## MX Master 3S capture

`devices/mx-master-3s-001` was captured on macOS 26.7.1 (25G241) on 2026-10-10 through Bluetooth LE (`046d:b034`). The semantic profile came from CLI and Agent 0.8.11; the HID++ cassettes came from the repository CLI 0.8.13. Device identities are synthetic.

The fixture contains seven cases: feature table, reprogrammable controls, raw battery, DPI, SmartShift, wheel mode, and unsupported backlight state. All 68 exchanges use 20-byte long reports. The DPI capture reports current and default values of 1000 DPI, with a supported range of 200–8000 in steps of 50. The control table has eight entries, including a gesture control (`0x00c3`, task `0x00a9`) with raw XY and analytics flags and a virtual control (`0x00d7`) with forced raw XY.

This specimen exposes legacy SmartShift (`0x2110`): ratchet mode, an auto-disengage threshold of 10, and no tunable torque. Regression tests replay SmartShift and control reads through the production operations and require complete cassette consumption. The SmartShift case covers two missing-`0x2111` probes followed by the `0x2110` read.

The firmware-entities case is excluded because two entities contain nonzero `extra_version` bytes that remain unclassified. The generated manifest retains the seven accepted cases and removes the excluded case's unit-ID occurrence. This capture does not verify setting writes, gestures, physical wheel behavior, reconnects, or alternate transports. The GUI, Agent, and Overlay were restored after capture.

## MX Master 3 capture

`devices/mx-master-3-001` was captured on macOS 26.5.1 (25F80) on 2026-10-27 through Bluetooth LE (`046d:b023`), with main firmware MPM19.01_0015. The semantic profile came from CLI and Agent 0.8.18; the HID++ cassettes came from the release CLI 0.8.18. Device identities are synthetic.

The fixture contains seven cases: feature table, reprogrammable controls, raw battery, DPI, SmartShift, wheel mode, and unsupported backlight state. All 64 exchanges use 20-byte long reports. The DPI capture reports current and default values of 1000 DPI, with a supported range of 200–4000 in steps of 50. The control table has the same eight entries as the MX Master 3S, including a gesture control (`0x00c3`, task `0x00a9`) and a virtual control (`0x00d7`) with forced raw XY. The feature table has 31 entries, including Thumbwheel (`0x2150`).

This specimen exposes legacy SmartShift (`0x2110`) in free-spin mode, with an auto-disengage threshold of 10 and no tunable torque. Its battery uses the legacy `0x1000` feature instead of `0x1004`. The mouse was charging: the raw read reports `discharge_level=0` and `Recharging`, while the Agent-derived profile reports 20 % (low, charging), because the Agent holds the last discharge reading while a legacy `0x1000` device charges. Regression tests replay DPI and SmartShift reads through the production operations and require complete cassette consumption. The SmartShift case covers two missing-`0x2111` probes followed by the `0x2110` read.

The firmware-entities case is excluded because the bootloader and application entities contain nonzero `extra_version` bytes that remain unclassified. The generated manifest retains the seven accepted cases and removes the excluded case's unit-ID occurrence. This capture does not verify setting writes, gestures, thumbwheel or physical wheel behavior, reconnects, or the receiver transport the device also advertises. The Agent was restored after capture.

## G604 capture

`devices/g604-001` records a G604 (`wpid 0x4085`) on a Lightspeed receiver,
slot 1. Its feature table includes `0x8100` and `0x8110`, but not
`0x1b04`; the fixture therefore records no reprogrammable-control table and
does not establish a button-slot mapping. The profile reports no mapped button
capability. DPI, battery, wheel, and unsupported SmartShift/backlight
reads are covered by seven cassettes.

The firmware-entities cassette is intentionally excluded: its
transport-specific response bytes are nonzero and not classified for this
transport. This fixture does not establish firmware-field semantics or button
slot order. The captures are sanitized and replay-verified; semantic accuracy
still requires hardware/maintainer review.

## MX Mechanical Mini for Mac capture

`devices/mx-mechanical-mini-mac-001` was captured on macOS 26.5.1 (25F80) on 2026-10-27 through Bluetooth LE (`046d:b36d`), with main firmware RBK75.01_0014. It is the first keyboard in the corpus. The semantic profile came from CLI and Agent 0.8.18; the HID++ cassettes came from the release CLI 0.8.18. Device identities are synthetic, and Easy-Switch host names are replaced with `Computer 1`–`Computer 3`.

The fixture contains seven cases: feature table, reprogrammable controls, raw battery, backlight state, and unsupported DPI, SmartShift, and wheel mode reads. All 87 exchanges use 20-byte long reports. The feature table has 33 entries, including Backlight2 (`0x1982` version 2), Fn inversion (`0x40a3`), DisableKeys (`0x4521`), MultiPlatform (`0x4531`), and ChangeHost/HostsInfo (`0x1814`/`0x1815`). The battery read uses `0x1004` version 3 and reports 100 %, full, discharging.

The control table has 32 entries, and none carries the mouse flag. Twelve Fn-row positions carry the function-key and Fn-toggle flags. The first three are the Easy-Switch host keys (`0x00d1`–`0x00d3`), which are neither reprogrammable nor divertable. Volume down and up (`0x00e8`/`0x00e9`) are reprogrammable, divertable hotkeys, and 16 further keys are reprogrammable and divertable without Fn flags. The last two controls (`0x00de`, `0x0034`) carry only the function-key or hotkey flag. Every control reports analytics key events.

The backlight is enabled with eight levels, current level 0, and a temporary-manual status. Its options support only power save and the wow effect, not automatic or manual modes, so power save is the only control offered beyond on/off. The profile also records Fn lock on (default off), three paired Bluetooth hosts, and Caps Lock as the only key that can be disabled. Regression tests replay control and backlight reads through the production operations and require complete cassette consumption. The desktop shows Keys, Actions Ring, and Device tabs.

The firmware-entities case is excluded because the bootloader and application entities contain nonzero `extra_version` bytes that remain unclassified. The generated manifest retains the seven accepted cases and removes the excluded case's unit-ID occurrence. This capture does not verify setting writes, key diversion, host switching, Fn-lock or OS-layout behavior, backlight level changes, or reconnects. The Agent was restored after capture.

## MX Creative Keypad capture

`devices/mx-creative-keypad-001` was captured on macOS 26.0 on 2026-10-12 as a direct wired USB device (`046d:c354`, model ID `0xc354`, extended model `0x02`, transports USB only). The semantic profile came from CLI and Agent 0.8.13; the HID++ cassettes came from the same repository CLI. Device identities are synthetic.

The fixture contains seven cases: feature table, reprogrammable controls, raw battery, and unsupported DPI, SmartShift, wheel, and backlight state. The feature table has 18 entries, including Reprogrammable Controls (`0x1b04`, version 6) and Brightness (`0x8040`, version 1). The device exposes no battery feature, so this is the first corpus specimen with a reviewed `raw_battery: null` expectation. The raw-battery case answers each battery-feature lookup (`0x1004`, `0x1000`, `0x1001`, `0x1F20`) with the absence the feature table records; the `0x1001` exchange was added after capture, when the diagnostic read gained that lookup. The control table has exactly two entries, `0x01a1` and `0x01a2` (the left and right paging keys), both task `0x0000` with divertable-only flags (`0x20`). The nine LCD grid keys are not HID++ controls: they arrive as `0x13` vendor reports, are not represented in the control table or the fixture, and remain out of scope. The device resolves its `numpad` kind from the in-repo keypad identity registry, not the external asset depot. Regression tests replay the feature and control tables through the production operations and require complete cassette consumption.

The firmware-entities case was recorded by the wizard but excluded because firmware observations need independently reviewed expectations, consistent with the other captures. This capture does not verify setting writes, key notifications, vendor-report handling, or reconnects. No OpenLogi process was running before the capture; the capture agent was stopped afterwards.

## MX Keys S capture

`devices/mx-keys-s-001` was captured on macOS 26.7.1 (25G241) on 2026-10-30 through Bluetooth LE (`046d:b378`), with main firmware RBK81.03_B0018. The semantic profile came from the development Agent and the HID++ cassettes from the repository CLI, both 0.8.19 at `cbb754e`. Device identities are synthetic, and Easy-Switch host names are replaced with `Computer 1` and `Computer 2`.

The fixture contains seven cases: feature table, reprogrammable controls, raw battery, backlight state, and unsupported DPI, SmartShift, and wheel mode reads. All 77 exchanges use 20-byte long reports. The feature table has 34 entries, including Backlight2 (`0x1982` version 3), Fn inversion (`0x40a3`), DisableKeys (`0x4521`), MultiPlatform (`0x4531`), and ChangeHost/HostsInfo (`0x1814`/`0x1815`). The battery read uses `0x1004` version 3 and reports 90 %, full, discharging.

The control table has 21 entries, and none carries the mouse flag. Twelve Fn-row positions carry the function-key and Fn-toggle flags; with five hotkeys, seventeen keys are reprogrammable and divertable. The Easy-Switch host keys (`0x00d1`–`0x00d3`) are hotkeys that are neither reprogrammable nor divertable, and `0x00de` carries no capability flag beyond analytics key events. The expected feature and control tables were taken from live `openlogi diag features` and `openlogi diag controls` reads of the same keyboard, not from the replay output.

The backlight is enabled with eight levels, current level 0, and a permanent-manual status, with automatic, level, power-save, and duration controls and a 15-second duration. The profile also records Fn lock on (default off), two paired hosts (one Bolt, one Bluetooth) out of three channels, and five keys that can be disabled. The desktop shows Keys, Actions Ring, and Device tabs.

The firmware-entities case is excluded because the softdevice and hardware entities contain unclassified name and version bytes. The manifest retains the seven accepted cases and removes the excluded case's unit-ID occurrence. This capture does not verify setting writes, key diversion, host switching, Fn-lock or OS-layout behavior, backlight level changes, or reconnects. The Agent and Overlay were restored after capture.

## G915 capture

`devices/g915-001` was contributed on 2026-11-01. It records a full-size G915 (the original model, not the G915 X) through a Lightspeed receiver (`046d:c541`, slot 1). The keyboard reports wireless PID `0x407c`, model IDs `0xb354`, `0x407c`, and `0xc33e`, and extended model `0x02`. It declares USB, eQuad, and Bluetooth LE transports, and its main firmware is MPK09.04_B0042. The contributor did not report the host OS or the CLI and Agent versions. Device identities are synthetic, and the Lightspeed host name is replaced with `Computer 1`.

The fixture contains seven cases: feature table, reprogrammable controls, raw battery, and unsupported DPI, SmartShift, wheel, and backlight state. The 69 exchanges use 7-byte short requests, except two 20-byte control reads. Every response is a 20-byte long report. The feature table has 38 entries, including RGB effects (`0x8071`), per-key lighting (`0x8081` version 2), G-keys (`0x8010`), M-keys (`0x8020`), report rate (`0x8060`), and onboard profiles (`0x8100`). The keyboard has no `0x1004` or `0x1000`. The battery read uses BatteryVoltage (`0x1001` version 3) and reports 4088 mV, discharging, not critical. The profile records the interpolated value: 92 %, full.

The control table has two entries, `0x00d1` and `0x00d2` (tasks `0x00ae` and `0x00af`). These are the host-switch control IDs that the MX Keys S also reports. Both are divertable and persistently divertable (`0x60`), but not reprogrammable. The G-keys and M-keys are not in the control table. The profile records a 1000 Hz report rate out of 125, 250, 500, and 1000 Hz, and two paired hosts (Lightspeed and Bluetooth). The reviewed desktop expectation is Keys, Actions Ring, Lighting, and Device tabs. This is the first corpus specimen with a Lighting tab.

The firmware-entities case was recorded but excluded. Its bootloader and main application entities contain nonzero `extra_version` bytes that remain unclassified. The manifest retains the seven accepted cases and removes the excluded case's receiver-serial and unit-ID occurrences. This capture does not verify setting writes, lighting effects, G-key or M-key diversion, onboard profiles, report-rate changes, host switching, or reconnects.

## MX Master 2S capture

`devices/mx-master-2s-001` was captured through a Unifying receiver (`046d:c52b`), slot 1, wpid `0x4069`. The main firmware is MPM12.01_B0006. The contributor submitted it in #2295 while reporting #2251, and did not state the host OS or the OpenLogi version. Device and receiver identities are synthetic.

The fixture contains seven cases: feature table, reprogrammable controls, raw battery, DPI, SmartShift, wheel mode, and unsupported backlight state. The 72 exchanges use 7-byte short requests, except the eight 20-byte `getCidInfo` requests. Every response is a 20-byte long report. The feature table has 32 entries. It includes Reprogrammable Controls (`0x1b04`) at version 3, legacy SmartShift (`0x2110`), and Gestures 2 (`0x6501`), but no Thumbwheel (`0x2150`).

The DPI capture reports current and default values of 1000 DPI, with a supported range of 200–4000 in steps of 50. SmartShift is in ratchet mode, with an auto-disengage threshold of 16 and no tunable torque. The wheel is in low resolution, not inverted, and reports to the native target. The battery uses the legacy `0x1000` feature and reports 50 %, next level 20, discharging.

The control table has the same eight control IDs and tasks as the MX Master 3. Left and right click (`0x0050`, `0x0051`) carry only the mouse flag. Middle, Back, Forward, the gesture button (`0x00c3`), and the SmartShift button (`0x00c4`) are divertable with raw XY (`0x0131`). The virtual control `0x00d7` adds forced raw XY (`0x03a0`). Unlike the MX Master 3 (`0x0531`), no control advertises analytics key events. The expected feature and control tables come from live `openlogi diag features` and `openlogi diag controls` reads that the contributor posted in #2251, not from the replay output. The battery expectation was decoded by hand from the response payload.

The firmware-entities case was recorded but excluded, as in the other captures, because firmware observations need independently reviewed expectations. The manifest drops that case and its receiver-serial and unit-ID occurrences. This capture does not verify setting writes, button diversion, gestures, the Gestures 2 thumb wheel, or reconnects. The desktop shows Buttons, Actions Ring, Pointer, and Device tabs.

## G815 capture

`devices/g815-001` was captured on Windows through wired USB (`046d:c33f`, direct slot 255) with a CLI and Agent built from master after 0.9.0. The device reports `G815 RGB MECHANICAL GAMING KEYBOARD`, model IDs `[c33f,0000,0000]`, and extended model `02`. The wizard replaced the unit identity with its synthetic identity before publication.

The seven contributed cases cover the feature table and the unsupported reprogrammable-control, battery, DPI, SmartShift, wheel, and backlight reads. The feature table has 24 entries, including the gaming cluster (`0x8010`, `0x8020`, `0x8030`), onboard profiles (`0x8100`), RGB effects (`0x8071`), and per-key lighting (`0x8081` version 2). The keyboard has no `0x1b04` (`controls: null`) and no battery feature (`raw_battery: null`). The feature expectations were transcribed by hand from the recorded response payloads and match a live `openlogi diag features` read. The firmware-entities capture is omitted because the corpus does not yet accept independently reviewed firmware expectations.

The corpus has no renders, so the reviewed desktop expectation is the Lighting and Device tabs; in the app, the G815's depot render adds Keys and Actions Ring. Replay verification does not establish lighting, G-key, or onboard-mode writes.

## G512 capture

`devices/g512-001` was captured on Windows through wired USB (`046d:c33c`, direct slot 255) with CLI and Agent 0.9.0. The device reports `G512 RGB MECHANICAL GAMING KEYBOARD`, model IDs `[c33c,0000,0000]`, and extended model `06`. This identity shares the G513 asset depot; the capture does not imply the physical keyboard is a G513. The wizard replaced the unit identity with its synthetic identity before publication.

The seven contributed cases cover the feature table, reprogrammable controls, and unsupported battery, DPI, SmartShift, wheel, and backlight reads. All 46 exchanges use 20-byte long reports. The feature table has 20 entries, including RGB effects (`0x8070` version 7), per-key lighting (`0x8080` version 2), report rate (`0x8060`), and Fn inversion (`0x40a2`). The keyboard has no `0x1004`, `0x1000`, `0x1001`, or `0x1f20`, so the battery read reports an absent feature (`raw_battery: null`). The control table has four entries, `0x00f7` through `0x00fa` (tasks `0x00cc` through `0x00cf`), all with capability bits `0x7a`. Feature and control expectations were transcribed from captured response fields independently of decoder output. The firmware-entities capture is omitted because the corpus does not yet accept independently reviewed firmware expectations.

The semantic profile reports lighting, Fn-lock, and report-rate support, and the reviewed desktop expectation is Keys, Actions Ring, Lighting, and Device tabs. No lighting, Fn-lock, report-rate, or remapping writes were tested. Replay verification does not establish physical write behavior or key-slot assignments. OpenLogi and G HUB were stopped for direct capture and restarted afterward.

## POP Icon Keys capture

`devices/pop-icon-keys-001` was captured on Linux (Arch, kernel 7.2.15, Hyprland on Wayland) on 2026-11-19 through a Logi Bolt receiver (`046d:c548`, slot 1), with main firmware RBK95.00_B0007. The keyboard reports wpid and model ID `0xb38f` (model IDs `[b38f,0000,0000]`) and advertises Bluetooth LE as its only transport. The semantic profile and the HID++ cassettes came from the release CLI and Agent 0.9.0 (signed Arch package) through the two-phase `openlogi fixture contribute` wizard with direct HID capture; the Agent and overlay were stopped for the second phase and restarted afterwards. The MX Master 4 normally paired to the same receiver was unpaired for the capture, so the profile holds only the keyboard. It is the first keyboard in the corpus captured through a Bolt receiver. Device and receiver identities are synthetic, and Easy-Switch host names are replaced with `Computer 1` and `Computer 3`.

The fixture contains seven cases: feature table, reprogrammable controls, raw battery, and unsupported DPI, SmartShift, wheel mode, and backlight state. All 77 responses are 20-byte long reports. The requests are 7-byte short reports, except the 18 20-byte `getCidInfo` requests. The feature table has 32 entries, including Reprogrammable Controls (`0x1b04` version 6), Fn inversion (`0x40a3`), DisableKeys (`0x4521`), MultiPlatform (`0x4531`), and ChangeHost/HostsInfo (`0x1814`/`0x1815`). The battery read uses `0x1004` version 5 and reports 100 %, full, discharging. The keyboard has no Backlight2 (`0x1982`), no DPI (`0x2201`), no SmartShift (`0x2111`/`0x2110`), and no wheel (`0x2121`) feature.

The control table has 18 entries, and none carries the mouse flag. Twelve Fn-row positions carry the function-key and Fn-toggle flags. The first three are the Easy-Switch host keys (`0x00d1`–`0x00d3`), which are neither reprogrammable nor divertable; the other nine are reprogrammable and divertable. Four further keys (`0x01a3`–`0x01a6`) are reprogrammable and divertable with only the Fn-toggle flag, and two (`0x00c7`, `0x00c8`) are reprogrammable and divertable with no Fn flag. Every control reports analytics key events.

The profile holds a single device on the Bolt receiver. It records Fn lock off (default off), Easy-Switch host 1 as a Bolt host (recorded OS macOS 26.2), host 2 as unpaired, and host 3 as a Bluetooth host. It also records three keys that can be disabled: Caps Lock, Insert, and Windows/Command (supported mask `0x19`). The desktop shows Keys, Actions Ring, and Device tabs: the keyboard has no Backlight2 or RGB feature, so it gets no Lighting tab.

The expected feature table, control table, and raw battery diagnostic were read live with `openlogi diag features`, `diag controls`, and `diag battery` from the same keyboard, then every entry was checked by hand against the raw response payloads in the cassettes. The live reads share the production decoder with replay, so the hand check is the independent one.

The firmware-entities case was recorded but excluded, pending privacy classification and because firmware observations need independently reviewed expectations. The manifest retains the seven accepted cases and removes the excluded case's unit-ID and receiver-UID occurrences. Before submission, `openlogi fixture verify` passed for this directory and `cargo test -p openlogi-cli -p openlogi-agent-core -p openlogi-agent -p openlogi-desktop contributed_corpus` passed with it in the corpus. This capture does not verify setting writes, key diversion, host switching, Fn-lock or OS-layout behavior, or reconnects.

## MX Keys for Mac capture

`devices/mx-keys-mac-001` was captured on Linux (Arch, kernel 7.2.15, Hyprland on Wayland) on 2026-11-19 through a Unifying receiver (`046d:c52b`, slot 2), with main firmware MPK16.00_B0003. The keyboard reports wpid `0x4092`, model IDs `[b361,4092,0000]`, extended model `0x02`, and eQuad and Bluetooth LE transports. The semantic profile and the HID++ cassettes came from the release CLI and Agent 0.9.0 (signed Arch package) through the two-phase `openlogi fixture contribute` wizard with direct HID capture; the Agent and overlay were stopped for the second phase and restarted afterwards. Device and receiver identities are synthetic, and Easy-Switch host names are replaced with `Computer 1`–`Computer 3`.

The fixture contains seven cases: feature table, reprogrammable controls, raw battery, backlight state, and unsupported DPI, SmartShift, and wheel mode reads. All 87 responses are 20-byte long reports. The requests are 7-byte short reports, except the 24 20-byte `getCidInfo` requests. The feature table has 33 entries, including Backlight2 (`0x1982` version 1), Reprogrammable Controls (`0x1b04` version 4), Fn inversion (`0x40a3`), DisableKeys (`0x4521`), MultiPlatform (`0x4531`), and ChangeHost/HostsInfo (`0x1814`/`0x1815`). The keyboard has no `0x1004`. The battery read uses legacy BatteryStatus (`0x1000` version 1) and reports discharge level 100, next level 50, discharging. The profile records 100 %, full, discharging.

The control table has 24 entries, and none carries the mouse flag. Sixteen keys are reprogrammable, divertable, and persistently divertable with the function-key and Fn-toggle flags. The Easy-Switch host keys (`0x00d1`–`0x00d3`) carry the same flags but are not reprogrammable. One hotkey (`0x000d`) is reprogrammable and divertable, two hotkeys (`0x00eb`, `0x00ec`) are divertable only, and the last two controls (`0x00de`, `0x0034`) carry only the function-key or hotkey flag. Every control reports analytics key events.

The backlight is enabled with eight levels and current level 2. Its options enable and support the wow effect and power save, and power save, which is on, is the only profile control beyond on/off; the automatic, level, and duration controls are unavailable. `getBacklightInfo` reports an ambient-light automatic status although `getBacklightConfig` advertises no automatic mode; the profile and the cassette agree on both. The profile also records Fn lock off (default off), three paired hosts (one Unifying, two Bluetooth), and one key that can be disabled. The desktop shows Keys, Actions Ring, and Device tabs. As on the MX Keys S and MX Mechanical Mini, the Backlight2 state is a card on the Device tab, not a Lighting tab, because the keyboard has no RGB effect or per-key lighting feature.

The live `openlogi diag features` read failed for this keyboard twice with "device at index 0x02 did not respond to HID++", while it was awake. The expected feature table was therefore transcribed by hand from the raw response payloads in `cases/feature-table.json` (feature ID, version, and type bits), not from the replay output. The expected control table and raw battery diagnostic were read live with `openlogi diag controls` and `diag battery` from the same keyboard, then checked by hand against the raw response payloads, as the feature table was.

The firmware-entities case was recorded but excluded, pending privacy classification and because firmware observations need independently reviewed expectations. The manifest retains the seven accepted cases and removes the excluded case's receiver-serial and unit-ID occurrences. Before submission, `openlogi fixture verify` passed for this directory and `cargo test -p openlogi-cli -p openlogi-agent-core -p openlogi-agent -p openlogi-desktop contributed_corpus` passed with it in the corpus. This capture does not verify setting writes, key diversion, host switching, Fn-lock or OS-layout behavior, backlight level changes, or reconnects.

## G305 capture

`devices/g305-001` was captured on Windows 11 on 2026-11-23 through a Lightspeed nano receiver (`046d:c53f`, slot 1), in the same session as `g915-tkl-001`. The mouse reports wireless PID `0x4074`, model IDs `0x4074`, `0x0000`, and `0x0000`, and extended model `0x00`. It declares only the eQuad transport, and its main firmware is RQM68.02_B0021. The semantic profile and the HID++ cassettes came from the repository Agent and CLI, both 0.9.0 at `da245558`. Receiver and device identities are synthetic. It is the first G-series mouse in the corpus, and the first specimen without ReprogControls (`0x1b04`).

The fixture contains seven cases: feature table, raw battery, DPI, and unsupported reprogrammable controls, SmartShift, wheel, and backlight state. All 56 exchanges use 7-byte short requests, and every response is a 20-byte long report. The feature table has 27 entries, including colour LED effects (`0x8070` version 6), onboard profiles (`0x8100`), the mouse button spy (`0x8110`), report rate (`0x8060`), mode status (`0x8090` version 1), and adjustable DPI (`0x2201` version 1). The control-table case answers the `0x1b04` lookup with the absence that the feature table records, so its reviewed expectation is `controls: null`.

The battery uses the legacy `0x1000` feature and reports 90 %, next level 50, discharging. The profile records a full battery without a percentage. The DPI capture reports a current value of 3200 and a default of 800, with a supported range of 200–12000 in steps of 50. The profile also records a 1000 Hz report rate out of 125, 250, 500, and 1000 Hz. The expected feature table and battery values were decoded by hand from the recorded response payloads, and they match live `openlogi diag features` and `openlogi diag battery` reads of the same mouse. Live `openlogi diag controls` reports that the device does not expose `0x1b04`.

The mouse has no dumped `0x8110` layout, so the desktop draws the standard buttons that the OS hook remaps. The reviewed desktop expectation is Buttons, Pointer, Lighting, and Device tabs, without an Actions Ring tab. The firmware-entities case was recorded but excluded, as in the other captures. The manifest drops that case and its receiver-serial and unit-ID occurrences. This capture does not verify setting writes, button remapping, the `0x8110` slots, onboard profile contents, DPI or report-rate changes, the DPI LED, performance mode, or reconnects. The mouse stayed in onboard mode during the capture.

## G915 TKL capture

`devices/g915-tkl-001` was captured on Windows 11 on 2026-11-23 through a Lightspeed receiver (`046d:c547`, slot 1). It records the tenkeyless G915 (the original model, not the G915 X TKL). The keyboard reports wireless PID `0x408e`, model IDs `0xb35f`, `0x408e`, and `0xc343`, and extended model `0x00`. It declares USB, eQuad, and Bluetooth LE transports, and its main firmware is MPK14.02_B0022. The semantic profile and the HID++ cassettes came from the repository Agent and CLI, both 0.9.0 at `da245558`. Receiver and device identities are synthetic.

The fixture contains seven cases: feature table, reprogrammable controls, raw battery, and unsupported DPI, SmartShift, wheel, and backlight state. The 69 exchanges use 7-byte short requests, except two 20-byte control reads. Every response is a 20-byte long report. The feature table has 38 entries, with the same feature IDs, versions, and type bits as the full-size `g915-001`, including RGB effects (`0x8071`), per-key lighting (`0x8081` version 2), G-keys (`0x8010`), M-keys (`0x8020`), report rate (`0x8060`), and onboard profiles (`0x8100`). The battery read uses BatteryVoltage (`0x1001` version 3) and reports 4025 mV, discharging, not critical. The profile records the interpolated value: 85 %, good.

The control table has two entries, `0x00d1` and `0x00d2` (tasks `0x00ae` and `0x00af`), both divertable and persistently divertable (`0x60`), but not reprogrammable. The G-keys and M-keys are not in the control table. The profile records a 1000 Hz report rate out of 125, 250, 500, and 1000 Hz, and two host slots, of which only the Lightspeed slot is paired. Neither slot has a host name. The expected feature table, control table, and battery values were decoded by hand from the recorded response payloads, and they match live `openlogi diag features`, `openlogi diag controls`, and `openlogi diag battery` reads of the same keyboard. The reviewed desktop expectation is Keys, Actions Ring, Lighting, and Device tabs.

The firmware-entities case was recorded but excluded, as in the other captures, because firmware observations need independently reviewed expectations. The manifest drops that case and its receiver-serial and unit-ID occurrences. This capture does not verify setting writes, lighting effects, G-key or M-key diversion, onboard profiles, report-rate changes, host switching, or reconnects. The G HUB agent and tray were closed before the capture, and the OpenLogi Agent was stopped afterward.

## G502 X LIGHTSPEED capture

`devices/g502-x-lightspeed-001` was captured on Windows 11 on 2026-11-26 through a Lightspeed receiver (`046d:c547`, slot 1). The mouse is the black G502 X LIGHTSPEED: wireless PID `0x409f`, model IDs `[409f,c098,0000]`, extended model `00`, and USB and eQuad transports. The semantic profile and the HID++ cassettes came from a release build of `da245558`. Device and receiver identities are synthetic.

The fixture contains seven cases: feature table, reprogrammable controls, raw battery, DPI, wheel mode, and unsupported SmartShift and backlight state. The 63 exchanges use 7-byte short requests; every response is a 20-byte long report. The feature table has 30 entries, including Extended Adjustable DPI (`0x2202`), the high-resolution wheel (`0x2121`), extended report rate (`0x8061`), onboard profiles (`0x8100`), and the mouse button spy (`0x8110`). It has no `0x1b04`, so this is the first corpus specimen with a reviewed `controls: null` expectation. The battery uses `0x1004` version 5 and reports 69 %, good, discharging.

The DPI capture reports 1600 DPI. The sensor ranges the mouse reports run from 100 to 44000 DPI in nine segments whose step grows from 1 to 200. That top value is above the 25,600 DPI Logitech advertises; it was decoded by hand from the `getSensorDpiRanges` reply (`0xabe0`), and the profile records what the mouse reports. The wheel is in low resolution, not inverted, and reports to the native target. The profile records a 1000 Hz report rate out of 125, 250, 500, and 1000 Hz. Feature expectations were transcribed from captured response fields independently of decoder output and match a live `openlogi diag features` read; the battery expectation was decoded by hand from the response payload.

The desktop shows Buttons, Pointer, and Device tabs: the gaming tables give it the Buttons panel and, as a gaming mouse, no Actions Ring. The firmware-entities case was recorded but excluded, as in the other captures. This capture does not verify setting writes, the button spy, onboard memory, or reconnects. The installed OpenLogi was stopped for the capture and restarted afterwards.

## PRO Gaming Keyboard capture

`devices/pro-gaming-keyboard-001` was captured on Windows 11 on 2026-11-26 through wired USB (`046d:c339`, direct slot 255), with the same build as the G502 X LIGHTSPEED capture. The device reports `PRO Gaming Keyboard`, model IDs `[c339,0000,0000]`, and extended model `04`. The wizard replaced the unit identity with its synthetic identity before publication.

The seven cases cover the feature table, reprogrammable controls, and unsupported battery, DPI, SmartShift, wheel, and backlight reads. All 39 exchanges use 20-byte long reports. The feature table has 18 entries, including RGB effects (`0x8070` version 5), per-key lighting (`0x8080` version 2), report rate (`0x8060`), Fn inversion (`0x40a2`), and `0x4522`. The keyboard has no `0x1b04` (`controls: null`) and no battery feature (`raw_battery: null`). Feature expectations were transcribed from captured response fields independently of decoder output and match a live `openlogi diag features` read.

The semantic profile reports lighting, Fn lock on (default on), and a 1000 Hz report rate out of 125, 250, 500, and 1000 Hz. Without HID++ controls, the keyboard's Keys tab comes only from a downloaded asset depot, so the reviewed desktop expectation is Lighting and Device tabs; the desktop corpus test now resolves assets from an empty, isolated root, because the developer's asset cache would otherwise add Keys and Actions Ring. The firmware-entities case was recorded but excluded. No lighting, Fn-lock, report-rate, or remapping writes were tested. The installed OpenLogi was stopped for the capture and restarted afterwards.

## PRO X TKL LIGHTSPEED capture

`devices/pro-x-tkl-lightspeed-001` was captured on Windows 11 on 2026-12-23 through its Lightspeed receiver (`046d:c547`, slot 1), with a CLI and Agent built from master at `51f444d8`. The keyboard reports `PRO X TKL`: wireless PID `0x40b0`, model IDs `[b382,40b0,c352]`, extended model `02`, and USB, eQuad and BLE transports. Device and receiver identities are synthetic.

The seven cases cover the feature table, raw battery, and unsupported reprogrammable-control, DPI, SmartShift, wheel, and backlight reads. All 60 exchanges use 7-byte short requests; every response is a 20-byte long report. The feature table has 34 entries, including RGB effects (`0x8071` version 3), per-key lighting (`0x8081` version 2), G-keys (`0x8010`), brightness control (`0x8040` version 0), report rate (`0x8060`), onboard profiles (`0x8100`), Fn inversion (`0x40a3`), `0x4523`, and `0x1b10`. The keyboard has no `0x1b04` (`controls: null`). The battery uses `0x1004` version 3 and reports 23 %, low, discharging. Feature expectations were transcribed from captured response fields independently of decoder output and match a live `openlogi diag features` read; the battery expectation was decoded by hand from the response payload.

The semantic profile reports lighting, G-keys, Fn lock off (default on), and a 1000 Hz report rate out of 125, 250, 500, and 1000 Hz. Like the G815, it has no HID++ controls for a Keys tab, so the reviewed desktop expectation is Lighting and Device tabs. The firmware-entities case was recorded but excluded, as in the other captures; the manifest drops it and its two identity occurrences. Separately from the capture, a solid colour written through `0x8071` by the 0.9.0 Agent showed on the keyboard. No other lighting, Fn-lock, report-rate, G-key, onboard-mode, or Bluetooth behaviour was tested. The installed OpenLogi was stopped for the capture and restarted afterwards.

## Mobi Fold capture

`devices/mobi-fold-001` was captured on Fedora Linux on 2026-12-26 through Bluetooth LE (`046d:b045`), with main firmware RBM28.00_B0022. Device identities are synthetic, and Easy-Switch host names are replaced with `Computer 1`–`Computer 3`.

The fixture contains seven cases: feature table, reprogrammable controls, raw battery, DPI, and unsupported SmartShift, wheel mode, and backlight state. All 60 exchanges use 20-byte long reports. The DPI capture reports current and default values of 800 DPI, with a supported range of 400–4000 in steps of 100. The battery uses `0x1004` version 5 and reports 80 %, full, discharging. The feature table has 33 entries. It includes `0x2130` for the touch strip, and neither HiResWheel (`0x2121`) nor SmartShift.

The control table has five entries: left and right click, Back (`0x0053`), Forward (`0x0056`), and `0x0059`. The last one's default task is the middle click (`0x003a`), but the contributor reports only two physical buttons under the strip, front for Forward and rear for Back, which cannot be pressed together. It is therefore not mapped to a button. The table has no classic middle button (`0x0052`), DPI button, or gesture button. The released Agent that wrote the profile did not measure those three, so the profile's `middle_button`, `dpi_button`, and `gesture_button` were set to `false` by hand from the reviewed control table. The expected feature table, control table, and battery line come from live `openlogi diag` reads of the same mouse, not from the replay output.

The firmware-entities case was recorded but excluded, because the bootloader and application entities contain nonzero `extra_version` bytes that remain unclassified. This capture does not verify setting writes, button diversion, touch-strip behavior, or reconnects.
