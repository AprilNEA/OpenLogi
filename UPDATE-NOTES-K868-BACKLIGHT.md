# OpenLogi Update Notes: K868 Backlight Effects

> Date: 2027-01-01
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

- OpenLogi auto-binds F6 on keyboards with a backlight; no manual setup.
- The effect step is a volatile write (never persisted), matching firmware behavior.

### 2. New: On-Screen Display for Effect Switching (OSD) 📺
Switching effects with F6 pops a small OSD card naming the current mode (e.g. "Lighting effect: Breathing"), styled like the existing backlight-level OSD; it auto-dismisses after ~1.5 s.

- Localized for English and Simplified/Traditional Chinese (zh-CN / zh-TW / zh-HK).

### 3. Fixed: Backlight Feature 0x1982 v4 Parsing Errors 🐛
The K868's backlight runs HID++ `0x1982` **v4**; OpenLogi parsed it as v3 and failed on unknown status values (e.g. 6). Now:

- Both v3 and v4 are handled; unknown status/effect bytes no longer fail reads;
- v4 writes no longer touch the mode bits, preserving firmware state.

### 4. Fixed: Overlay Died at Startup 🐛
The shipped `openlogi-overlay.exe` spoke IPC protocol v47 while the upgraded agent spoke v49; the version-skew check killed it ~40 ms after every launch, so even brightness OSDs never appeared. Now:

- IPC protocol bumped **v49 → v50** (`BacklightObservation` gains an `effect` field);
- agent and overlay are rebuilt in lockstep and the overlay stays resident.

### 5. Fixed: Main Window Refused to Open from the Tray 🐛
The installed `OpenLogi.exe` was stuck on protocol v47, so the tray-launched window never came up. Now:

- The GUI is rebuilt from the same tree (protocol v50, matched with agent/overlay); the new "Cycle backlight effect" action renders correctly in Settings;
- The GUI now **writes its own daily log file** (`~/.local/state/openlogi/desktop.*.log`) instead of relying on the parent's log channel, so tray-launched and boot-launched instances are diagnosable too;
- The agent spawns the GUI with a **clean handle table** (no inherited device handles, IPC pipes or log files) and records the child's exit code for future debugging.

### 6. Heads-up: Antivirus Interception ⚠️
Custom-built binaries carry no official signature, so security software (e.g. 360 Safe Guard) may flag `openlogi-agent.exe` when it launches the GUI or overlay. **This is normal for unsigned software, not malware** — click "Allow" on the popup.

---

## 2. Code Changes

| File | Change |
|---|---|
| `crates/openlogi-core/src/binding/action.rs` | New `CycleBacklightEffect` action (appended last, keeps serialization compatible) |
| `crates/openlogi-core/src/binding/effect.rs` | Presentation branch for the new action |
| `crates/openlogi-hidpp/src/feature/backlight.rs` | Tolerant `0x1982` v4 parsing (unknown status/effect bytes no longer error) |
| `crates/openlogi-device/src/write/backlight.rs` | Version-branched reads; v4 writes leave mode bits alone; new `cycle_backlight_effect_on` |
| `crates/openlogi-device/src/write.rs` / `lib.rs` | Export the new function |
| `crates/openlogi-agent-core/src/hardware.rs` | New `cycle_backlight_effect_in_background` (reports the effect byte on completion) |
| `crates/openlogi-agent-core/src/backlight_overlay.rs` | New `show_effect`: publishes an effect-carrying OSD observation |
| `crates/openlogi-agent-core/src/watchers/keyboard.rs` | Intercept F6 (CID 0x01b1) to cycle effects; report via an mpsc channel |
| `crates/openlogi-agent-core/src/orchestrator/keyboard.rs` | Auto-bind F6 on backlit keyboards |
| `crates/openlogi-agent-core/src/runtime.rs` | Dispatch branch for `CycleBacklightEffect` |
| `crates/openlogi-ipc/src/ipc.rs` | `BacklightObservation.effect: Option<u8>`; protocol v49→v50 |
| `crates/openlogi-agent/src/startup.rs` / `lifecycle.rs` | Forward keyboard reports to the overlay manager |
| `crates/openlogi-agent/src/tray_windows.rs` | Tray launches the GUI with a clean handle table (`Stdio::null`) and logs the child's exit code |
| `crates/openlogi-desktop/src/main.rs` + `Cargo.toml` | GUI gains a daily file log (`tracing-appender`, same state dir as the agent) |
| `crates/openlogi-overlay/src/backlight.rs` | Render the "effect name" card; unknown bytes fall back to the numeric label |
| `crates/openlogi-overlay/src/ipc.rs` | Adapt to the new field |
| `crates/openlogi-ui/locales/{en,zh-CN,zh-TW,zh-HK}.toml` | Seven new effect strings |

---

## 3. Deployment

| File | Status |
|---|---|
| `openlogi-agent.exe` | Replaced (includes the tray-launch fix) |
| `openlogi-overlay.exe` | Replaced |
| `OpenLogi.exe` | Replaced (protocol v50 + file logging) |
| `bin\openlogi.exe` | Replaced (adds the `diag hidpp` debug command) |

Originals are backed up in the install directory: `backup-original-20270101\`
(`openlogi-agent.exe.bak`, `openlogi.exe.bak`, `openlogi-overlay.exe.bak`, `OpenLogi.exe.bak`)

**Rollback**: quit OpenLogi, rename the `.bak` files back, and copy them over the install directory.

---

## 4. Verification

- All automated tests pass: agent-core 1026, IPC 54, overlay 78, agent 150
- On-device:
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
