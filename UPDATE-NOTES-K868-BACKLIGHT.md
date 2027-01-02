# OpenLogi Update Notes: K868 Backlight Effects

> Date: 2027-01-02 (final review-fix build + backlight-duration fix; first build 2027-01-01, rebuilt and redeployed on 2027-01-02)
> Device: Logitech Signature Mechanical K868 (model ab39a)
> This is a local customization based on upstream AprilNEA/OpenLogi.

---

## 1. What's New

### 1. New: F6 Cycles Backlight Effects ✨
Press **Fn + F6** (or plain F6 with Fn-lock off) to cycle through the six predefined lighting effects, matching the Logitech Options+ experience:

| Effect byte | Mode |
|---|---|
| 0 | Static |
| 2 | Breathing |
| 3 | Contrast |
| 4 | Reaction |
| 5 | Random |
| 6 | Waves |

- OpenLogi auto-binds F6 on keyboards with a backlight; no manual setup. Choosing the key's **native function** in the editor records an opt-out, so neither the editor nor the agent binds or diverts F6 again and the firmware's own cycle takes over.
- The effect step is a volatile write (never persisted), matching firmware behavior.
- Global F1–F12 bindings are not captured: `CycleBacklightEffect` requires its firing keyboard, so the editor does not offer it as a global function key.

### 2. New: On-Screen Display for Effect Switching (OSD) 📺
Switching effects with F6 pops a small OSD card naming the current mode (e.g. "Lighting effect: Breathing"), styled like the existing backlight-level OSD; it auto-dismisses after ~1.5 s.

- The Chinese UI shows "灯效：呼吸"; the English UI shows "Lighting effect: Breathing".
- zh-TW / zh-HK and all 24 locale files carry the effect caption and action-name strings.

### 3. Fixed: Backlight Feature 0x1982 v4 Parsing Errors 🐛
The K868's backlight runs HID++ `0x1982` **v4**; OpenLogi parsed it as v3 and failed on unknown status values (e.g. 6). Now:

- Both v3 and v4 are handled; unknown status/effect bytes no longer fail reads;
- v4 writes keep the mode bits clear (measured: the firmware rejects writes carrying them), preserving firmware state.

### 4. Fixed: Overlay Died at Startup 🐛
The shipped `openlogi-overlay.exe` spoke IPC protocol v47 while the upgraded agent spoke v49; the version-skew check killed it ~40 ms after every launch, so even brightness OSDs never appeared. Now:

- IPC protocol bumped **v49 → v50** (`BacklightObservation` replaces `visible`/`effect` with `display: BacklightDisplay`: hidden, level bar, or effect byte);
- agent and overlay are rebuilt in lockstep and the overlay stays resident.

### 5. Fixed: Main Window Refused to Open from the Tray 🐛
The installed `OpenLogi.exe` was stuck on protocol v47, so the tray-launched window never came up. Now:

- The GUI is rebuilt from the same tree (protocol v50, matched with agent/overlay); the new "Cycle backlight effect" action renders correctly in Settings;
- The GUI now **writes its own daily log file** (`~/.local/state/openlogi/desktop.*.log`) instead of relying on the parent's log channel, so tray-launched and boot-launched instances are diagnosable too;
- The agent spawns the GUI with a **clean handle table** (no inherited device handles, IPC pipes or log files) and records the child's exit code for future debugging.

### 6. Heads-up: Antivirus Interception ⚠️
Custom-built binaries carry no official signature, so security software (e.g. 360 Safe Guard) may flag `openlogi-agent.exe` when it launches the GUI or overlay. **This is normal for unsigned software, not malware** — click "Allow" on the popup.

### 7. Fixed: Choosing a Backlight Duration Did Nothing 🐛
On the evening of 2027-01-02 the duration pills (5 s / 10 s / …) had no effect; the desktop log reported `WriteBacklight ... InvalidArgument`. Root cause: the K868's v4 firmware answers `getBacklightConfig` with the standard (v3) payload layout, while a previous "v4 layout" parser shifted every field by two bytes:

- the fade-out read as 6400 s instead of the stored 30 s, so the card said "not one of these steps";
- the current level was read as `0x7d` (125), which made the firmware reject the write as invalid.

The config is now decoded with the standard layout for every version, and it was verified on the device:

- the card highlights 30 s and no longer reports 6400 s;
- writing a 10 s duration succeeded and read back identically (then restored to the original 30 s);
- level and duration writes still keep the mode bits clear (writes carrying them are rejected with InvalidArgument).

---

## 2. Code Changes

| File | Change |
|---|---|
| `crates/openlogi-core/src/binding/action.rs` | New `CycleBacklightEffect` action (appended last, keeps serialization compatible) |
| `crates/openlogi-core/src/binding/effect.rs` | Classify the new action as `Effect::AgentSide` (not `Effect::None`) |
| `crates/openlogi-hidpp/src/feature/backlight.rs` | v4 `getBacklightConfig` decodes with the standard layout (no shifted "v4 layout"); tolerant of unknown status/effect bytes |
| `crates/openlogi-device/src/write/backlight.rs` | v4 controls expose only the verified level and duration settings and keep the mode bits clear on write; new `cycle_backlight_effect_on` with a `0x0003` unit ID preflight check |
| `crates/openlogi-device/src/write.rs` / `lib.rs` | Export the new function |
| `crates/openlogi-agent-core/src/hardware.rs` | New `cycle_backlight_effect_in_background` on the shared `WriteOrder` ticket; logs the confirmed effect at `info!` |
| `crates/openlogi-agent-core/src/backlight_overlay.rs` | New `show_effect`; every display change goes through one `transition` (fresh generation, expiry only for visible states, stale/hidden expiries refused) publishing `BacklightDisplay` |
| `crates/openlogi-agent-core/src/runtime.rs` | Hands resolved cycles to the current keyboard watcher via `CycleBacklightSink`, carrying the pressing session; short and long presses share the common press path |
| `crates/openlogi-agent-core/src/orchestrator/shared_handles.rs` | Shared `backlight_order` and `backlight_cycles` handles |
| `crates/openlogi-agent-core/src/watchers/keyboard.rs` | No longer intercepts F6 `ButtonDown`; a queued cycle carries its originating `HidppSessionId` and is refused unless that session still owns the slot, resolving route and unit ID for that session; publishes effects only while it still owns its slot |
| `crates/openlogi-agent-core/src/orchestrator/keyboard.rs` | Shared software-default rule binds F6 (`0x01b1`) on backlit keyboards, honors the `native_buttons` opt-out (no capture session if nothing else is bound), and populates `unit_id` |
| `crates/openlogi-core/src/config/device.rs` / `config/identity.rs` / `bindings.rs` | `DeviceConfig::native_buttons` opt-out; `button_bindings_for_with_software_defaults` shared by agent and desktop |
| `crates/openlogi-ipc/src/ipc.rs` / `tests/wire_format.rs` | `BacklightObservation.display: BacklightDisplay`; protocol v49→v50; wire assertions for hidden/level/effect and `"46"` for the new action |
| `crates/openlogi-agent/src/startup.rs` / `lifecycle.rs` | Forward keyboard reports to the overlay manager and wire the shared backlight handles |
| `crates/openlogi-agent/src/tray_windows.rs` | Tray launches the GUI with a clean handle table (`Stdio::null`) and logs the child's exit code |
| `crates/openlogi-desktop/src/main.rs` + `Cargo.toml` | GUI gains a daily file log (`tracing-appender`, same state dir as the agent) |
| `crates/openlogi-overlay/src/backlight.rs` | Render from `BacklightDisplay`: effect card, level bar, or nothing when hidden; unknown effect bytes fall back to the numeric label |
| `crates/openlogi-overlay/src/ipc.rs` | Adapt to `display` (lost agent closes with `Hidden`) |
| `crates/openlogi-ui/locales/*.toml` (24 files) | Seven effect caption strings and the action name |
| `docs/CONFIGURATION.md`, `docs/USAGE.md`, `README.md` | Document the default F6 binding, override path, and volatile behavior |

---

## 3. Deployment

Install directory: `%LocalAppData%\Programs\OpenLogi\`. On 2027-01-02 15:47 all four executables were rebuilt from commit `654d830e` (with every PR #3038 review fix) and replaced; the deployed files are byte-identical to the fresh build:

| File | Status |
|---|---|
| `openlogi-agent.exe` | Replaced with the 2027-01-02 build (25.1 MB; includes the tray-launch fix) |
| `openlogi-overlay.exe` | Replaced with the 2027-01-02 build (15.4 MB) |
| `OpenLogi.exe` | Replaced with the 2027-01-02 build (46.4 MB; protocol v50 + file logging) |
| `bin\openlogi.exe` | Replaced with the 2027-01-02 build (12.4 MB; adds the `diag hidpp` debug command) |

2027-01-02 19:01 redeploy of the backlight-duration fix: `openlogi-agent.exe` (19:01) and `bin\openlogi.exe` (18:58) were rebuilt and replaced; `OpenLogi.exe` and `openlogi-overlay.exe` had no code change and remain byte-identical to the installed files.

Backups:
- `backup-original-20270101\` — the pristine originals (4 `.bak` files)
- `backup-20270101-build\` — the 2027-01-01 custom build (`OpenLogi-gui.exe.bak`, `openlogi-agent.exe.bak`, `openlogi-overlay.exe.bak`, `openlogi-cli.exe.bak`)

**Rollback**: quit OpenLogi, then copy the `.bak` files from the matching backup folder back over the install directory (`OpenLogi-gui.exe.bak` → `OpenLogi.exe`, `openlogi-cli.exe.bak` → `bin\openlogi.exe`). The autostart entry (`OpenLogiAgent` under `HKCU\...\Run`) was left untouched.

---

## 4. Verification

- Automated verification of the final build (commit `654d830e`):
  - `cargo fmt --all -- --check` passes
  - `cargo clippy --workspace --all-targets -- -D warnings` reports 0 errors
  - `cargo test --workspace` passes all 48 test binaries (5057 tests, 0 failures)
  - Final Greptile review on PR #3038: 5/5 ("no outstanding findings"), all review threads resolved
- PR #3038 review fixes: global F-key binding no longer swallows the key; queued cycles tied to the originating capture session; native-function opt-out persisted and honored by editor + agent; test waits time-bounded; `BacklightDisplay` explicit state enum; firmware-cycle wording corrected in docs; an Actions Ring slot preserves the opening keyboard's capture session through activation
- Post-deployment check on the 2027-01-02 build:
  - `openlogi-agent.exe` starts and launches `openlogi-overlay.exe`, which stays resident (no more protocol-skew exit)
  - `bin\openlogi.exe backlight status` reads the K868 cleanly (level=5/7)
  - the agent log shows the keyboard key-capture session is active
  - the GUI (`OpenLogi.exe`) was not auto-launched by this deployment; double-click the tray icon to re-check it
- Checked on the device after the 19:01 backlight-duration fix:
  - `backlight status` reports `duration=30s` (no longer 6400 s)
  - `backlight duration 10` wrote and read back `duration=10s`
  - `backlight duration 30` restored the original value and read back identically
- On-device (verified by the user on the 2027-01-01 custom build):
  - `backlight status` reads cleanly (level=4/7), no more errors
  - Fn+F6 cycles effects correctly
  - The OSD card pops on each switch
  - The overlay stays resident after agent restarts
  - Double-clicking the tray icon opens the main window
  - With the OpenLogi agent stopped, the firmware's native Fn+F6 cycling still works — the firmware owns the behavior; the software layer adds the OSD and the takeover

---

## 5. Known Limitations

1. **Plain F6 requires Fn-lock off** (toggle with Fn+Esc); Fn+F6 always works.
2. Effect switching is not persisted; the firmware default returns after power loss/reconnect (same as stock).
3. Do not run Logi Options+ alongside — both fight over the keyboard.
4. **Antivirus may flag the binaries**: no official signature; click "Allow" on popups. Some AVs refuse to whitelist AppData directories, so per-prompt approval is the practical path.
5. **Updater settings verified safe**: OpenLogi only checks the feed by default and never auto-installs (`auto_install_updates = false`). Dismiss new-version prompts with "Later" to keep the customization; to upgrade, sync upstream, merge, rebuild and redeploy — installing an official build directly would overwrite this work.
