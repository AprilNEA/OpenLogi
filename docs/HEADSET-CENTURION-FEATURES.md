# Logitech Centurion headsets — feature inventory & build plan

Tracking document for the **Logitech G PRO X3 LIGHTSPEED** (dongle `046d:0b45`) and the
broader **Centurion** protocol family. It records every feature the headset firmware
exposes, what is already wired in OpenLogi, what is worth adding, and how each addition
would be built.

- **Probed:** 2026-12-16, Linux, dongle USB revision 1.02, device attached.
- **Method:** read-only probes plus reversible write experiments over the dongle's
  hidraw node (the vendor HID collection on USB interface 3). The probe scripts were
  throwaway and are not in the repository; the wire format is reproduced below so the
  experiments can be re-run without them.
- **Status:** read-only inventory **complete**. Write-verification (toggles + EQ)
  **complete**, including an audible listening test; see
  [hardware write-verification results](#hardware-write-verification-results-2026-12-16-completed).
  **Verdicts:** voice-prompts write — do not build (confirmed no effect). Mic-mute
  write — do not build (it's a physical switch). **Mic-mute status (read) and
  firmware/hardware version: built** — device driver, agent inventory polling,
  `HeadsetCapabilities`/`StandaloneDevice` fields, read-only GUI rows in the Audio
  panel, and locale across all 24 catalogs, all landed and tested (uncommitted on
  this branch). **EQ: built** on this branch (the Equalizer tab, presets, and a
  reapply on reconnect). Open items: the battery charging-state mapping (see
  [battery charging state](#battery-charging-state-0x0104-byte-2--partly-decoded-2026-12-17))
  a single-band listening test to confirm the EQ band frequencies, and optionally
  switching the mic-mute status from polling to the headset's own change
  notifications (see
  [mic activity isolation](#mic-activity-isolation--0x0618-and-mute-notifications-2026-12-17)).

---

## Wire protocol quick reference

Centurion is **not** HID++. It is a raw 64-byte report protocol spoken to the dongle,
which bridges requests to the headset.

- **Frame:** `[0x50, 0x23, len, flags, payload…]`, `len = payload_len + 1`, padded to 64.
  Report id `0x50`, magic `0x23`. (The G522 uses the same `50 23` prefix; the G PRO X 2
  uses `51` — the prefix is per-device, discovered at enumeration.)
- **Discovery:** the dongle exposes a **Root** feature (`0x0000`). `Root.getFeature(fid)`
  resolves a feature id to a runtime **index** (plus version and flags). The dongle also
  exposes a **CenturionBridge** feature (`0x0003`, index 3 here).
- **Headset access:** every headset-side feature is reached through the bridge with a
  sub-message `[0x00, sub_index, (function & 0xF0) | 0x01, params…]`, wrapped in an
  envelope `[bridge, 0x11, size_hi, size_lo]`. Replies come back as ack frames, echo
  frames, and result frames; a `0xFF` sub-index in the result position means *rejected*.
- **Function codes:** `0x00` = read/get. Write commands are **feature-specific** (observed
  on the G522 sibling): sidetone `0x10`, EQ `0x20`, lighting `0x30`, voice prompts `0x50`,
  mic-mute LED `0x20`. There is no single generic "write" function.
- **Bridge status:** a direct read of the bridge feature returns a status payload; a
  connection byte flips `01` (headset awake) ↔ `00` (headset asleep/offline). All
  headset-side reads time out while it is `00`.

---

## Feature inventory — headset side (27 features)

`FeatureSet (0x0001)` reports a count of `0x1b` (27). Index = runtime index resolved via
`Root.getFeature`. "ver/flags" are from the FeatureSet enumeration.

| ID | Idx | Ver | Flags | Read-back (hex) | Classification |
|------|----|----|-------|------------------|----------------|
| 0x0000 | 27 | 0 | 3 | — | protocol (Root) |
| 0x0001 | 1 | 0 | 2 | count = 27 | protocol (FeatureSet) |
| 0x0002 | 20 | 0 | 2 | *read rejected* | internal / write-only |
| 0x0004 | 19 | 0 | 4 | `01 76 e3 f3 34` | **not info/serial-like — an EQ-state checksum.** Revised after write-verification: see [hardware write-verification results](#hardware-write-verification-results-2026-12-16-completed) |
| 0x0005 | 2 | 0 | 1 | 16 × `00` (constant, all params) | internal (confirmed) |
| 0x0100 | 3 | 0 | 7 | `4d ff 05 09 80 00 00 00 01` | info (hw/fw version) |
| **0x0104** | 5 | 0 | 3 | `64 64 03` → **100 %** | **wired — battery** |
| **0x0108** | 17 | 0 | 4 | `1e 00 00` → **30 min** | **wired — inactive time** |
| 0x010a | 4 | 0 | 6 | *read rejected* | internal |
| **0x020d** | 15 | 16 | 2 | `01 01 fa 06 00 f1 00 00 00 06 0a 55 f0` | **candidate — parametric EQ** |
| 0x020e | 14 | 0 | 2 | *intermittent*: empty / `06` / rejected | internal, EQ-adjacent (unstable) |
| 0x0305 | 26 | 0 | 1 | `00` (constant, all params) | internal (confirmed) |
| **0x0601** | 18 | 0 | 2 | `01` | **candidate — mic-mute LED toggle** |
| **0x0604** | 13 | 0 | 2 | `01 01 00 00` → sidetone step 0 | **wired — sidetone** |
| **0x060b** | 23 | 0 | 2 | `01` | **candidate — voice-prompts toggle** |
| 0x0611 | 24 | 16 | 1 | `f4 0f` (constant, all params) | internal (confirmed) |
| 0x0617 | 21 | 0 | 1 | `00 00 01 0e` (constant, all params) | internal (confirmed) |
| 0x0618 | 22 | 0 | 1 | oscillates `00 7c`–`00 7f` | internal telemetry (dynamic) |
| 0x0623 | 25 | 0 | 1 | `00 00 00 02` (constant, all params) | internal (confirmed) |
| 0x0900 | 6 | 16 | 1 | `01` (constant, all params) | internal (confirmed) |
| 0x0901 | 12 | 16 | 1 | bare *rejected*; indexed read works | internal indexed store |
| 0x0902 | 11 | 16 | 1 | bare *rejected*; indexed read works | internal indexed store |
| 0x0903 | 7 | 16 | 1 | bare *rejected*; indexed read works | internal indexed store |
| 0x0904 | 8 | 16 | 1 | bare *rejected*; indexed read works | internal indexed store |
| 0x0905 | 9 | 16 | 1 | bare *rejected*; indexed read works | internal indexed store |
| 0x0907 | 10 | 16 | 1 | bare *rejected*; indexed read works | internal indexed store |
| 0x0908 | 16 | 16 | 2 | `01 01 fa 06 00 f1 00 00 00 01 0a 55 f0` | EQ-related (mirror of 0x020d?) |

**Indexed-read detail for the 0x09xx family** (probed on `0x0901`, representative):
`params=00` → empty, `01` → `00`, `02`/`03` → empty, `04` → `01`, `05` → `02`,
`06`–`0f` → empty. A sparse register, **not** a dense 10-element array — consistent with
internal DSP/calibration state rather than a user setting.

## Discovery pass 2 — feature expansion (2026-12-16, read-only)

A second probe pass (`centurion_probe4.py` / `centurion_probe5.py`) attacked the
remaining unknowns from four angles. Result: **nothing new to build** — the
inventory above is the complete user-facing surface.

- **Hidden-feature sweep (E/E2/E3).** `Root.getFeature` was queried across every
  observed ID space (0x00xx, 0x01xx, 0x02xx, 0x03xx, 0x0600–0x063f, 0x09xx). The first
  sweep appeared to find 16 "hidden" features — but every hit was exactly
  `enumerated_id + 1` returning the predecessor's byte-identical `[index, ver, flags]`
  triple. Targeted re-tests showed the hits are **not reproducible**: the same
  nonexistent ids (`0x0010`, `0x0650`, `0x0fff`, and `0x0602` at sweep pacing, spaced
  pacing, skip, and reverse order) are all **rejected**. Conclusion: the first sweep's
  hits were a transient reply artifact (likely the installed branch-build agent, which
  polls the same bridge concurrently), `getFeature` rejects nonexistent ids correctly,
  and the 27-entry FeatureSet enumeration is **authoritative and complete**.
  - Consequence for OpenLogi: `discover_feature` in `openlogi-device` treats a nonzero
    `getFeature` index as presence and relies on rejection for absence — verified safe
    by this pass. No hardening needed.
- **Parameterized reads of every unknown (F).** `0x0305`, `0x0611`, `0x0617`, `0x0623`,
  `0x0005`, `0x0900` return **constant** payloads for every param `00`–`07` — no
  substructure, no per-index settings. `0x0618` **oscillates** (`00 7c` ↔ `00 7d`, seen
  as `00 7f` in the first session) — dynamic internal telemetry, not a setting.
- **`0x020e` is unstable.** The same read returns empty, `06`, or *rejected* across
  rounds minutes apart. When it answers `06`, that matches `0x020d`'s byte 9 — an
  internal EQ-channel readout, not a writable setting. Do not expose.
- **EQ cannot be decoded further read-only (G).** `0x020d` and `0x0908` return the same
  13-byte whole-state payload for **every** param `00`–`0f` — there is no per-band
  parameterization to read. The two differ only in byte 9 (`06` vs `01`). Confirming the
  payload layout therefore **requires** the bounded write experiment below; there is no
  read-only shortcut.
- **Root/FeatureSet recon (H).** Root has no function beyond `getFeature` (all other
  function codes rejected without params); FeatureSet fn `0x00` is the count (`0x1b` =
  27). Nothing new on either protocol feature.

## Feature inventory — dongle side (6 features)

| ID | Idx | Ver | Flags | Read-back | Classification |
|------|----|----|-------|-----------|----------------|
| 0x0000 | 0 | 0 | 3 | — | protocol (Root) |
| 0x0001 | 1 | 0 | 2 | count = 6 | protocol (FeatureSet) |
| 0x0100 | 2 | 0 | 7 | `4c ff 05 09 80 00 00 00 01` | info (version) |
| 0x0003 | 3 | 0 | 1 | bridge status `e8 00 01 01` | protocol (CenturionBridge) |
| 0x010a | 4 | 0 | 6 | *read timeout* | internal (fw/pairing) |
| 0x0309 | 5 | 0 | 3 | *(empty)* | internal (pairing) |

The dongle-side `0x0100` differs from the headset-side one only in the first byte
(`4c` vs `4d`) — a dongle/headset role or revision marker.

---

## Classification summary

| Bucket | Features | Action |
|--------|----------|--------|
| **Already wired** | battery `0x0104`, inactive time `0x0108`, sidetone `0x0604` | none — done on this branch |
| **Confirmed, build it** | parametric EQ `0x020d` (relative `0x0908`) | audibly confirmed — a bass/treble-swapped write produced a correctly directioned, clearly audible change; see [write-verification results](#hardware-write-verification-results-2026-12-16-completed) |
| **Confirmed, build read-only** | mic-mute status `0x0601` | it's a physical push-button's live position, not a software setting — write confirmed inert (do not build write), read confirmed live (build a status display) |
| **Confirmed, ready to build** | firmware/hardware version `0x0100` | pure info, already decoded, zero further probing needed |
| **Verified no effect — do not build** | voice prompts `0x060b` | writes acked but zero observable effect across 4 independent probes |
| **EQ-write diagnostic only** | `0x0004` (**not info/serial-like** — a live, pollable checksum that tracks `0x020d` payload content, reverts on EQ restore, and is unaffected by sidetone/mic-mute writes) | do not expose directly; useful only as an EQ-write diagnostic |
| **Internal (confirmed by discovery pass 2)** | `0x0002`, `0x0005`, `0x010a`, `0x0305`, `0x0611`, `0x0617`, `0x0623`, `0x0900`–`0x0907`, `0x020e` | do not expose; constant or dynamic internal state, no parameterized substructure |
| **Internal (resolved 2026-12-17)** | `0x0618` | not a mic level: flat through 15 s of speech on an unmuted mic, moved only during rapid mute-button presses — see [mic activity isolation](#mic-activity-isolation--0x0618-and-mute-notifications-2026-12-17) |
| **Not applicable** | lighting `0x0621` (**absent** — the X3 has no RGB), onboard EQ `0x0636` (absent), DTS surround, BLUE VO!CE | nothing to wire (DTS/BLUE VO!CE are host-side G HUB processing, not headset-retained) |

Cross-check against Logitech's own materials: the X3's advertised G HUB controls are
**10-band parametric EQ + pro-player presets**, **sidetone**, battery, and auto-off. Voice
prompts and the mute-LED toggle exist in firmware but are not prominently documented for
the X3 — plausible, but "firmware-verified, G HUB-unconfirmed".

---

## Candidate settings — detail & build plan

Conventions followed throughout (from `AGENTS.md` and this branch's decisions):
capabilities are computed from **driver identity at enumeration** (never `kind` gates);
writes are **route-keyed** and resolved agent-side via `centurion_protocol_for_route`;
Centurion calls go through the **hardware path** (like `apply_litra`), not the HID++
`DeviceOp` path; the **GUI never learns the protocol**; IPC methods are **append-only**
and `PROTOCOL_VERSION` is **47** (v46 shipped in `v0.9.1-beta.144`); every single-source-of-truth decision
ships an **ast-grep guard**; locale strings go through `tr!` into all 24 catalogs.

### 1. Voice prompts — `0x060b` (quick, low risk)

- **What it is:** spoken prompts vs. tones (heard on the LIGHTSPEED/Bluetooth switch).
  Current read-back `01` (enabled).
- **Wire format (from the G522 sibling):** write function `0x50`, params `[0x00, enabled]`
  where `enabled` is `1` = spoken, `0` = tone. Read function `0x00`.
- **Verified:** feature present, readable. **Write has no observable effect** —
  confirmed across four independent probes (own read, indexed reads, alternate function
  code, EQ-style checksum correlation); see
  [hardware write-verification results](#hardware-write-verification-results-2026-12-16-completed).
  **Do not build.**
- **Build steps (do not build — see verification results above):**
  1. `openlogi-device/src/write/centurion.rs`: add `read_voice_prompt` / `write_voice_prompt`
     (feature-id constant, `Root.getFeature` discovery like the existing three).
  2. `openlogi-core/src/device.rs`: add a `voice_prompts: bool` flag to `HeadsetCapabilities`.
  3. Agent (`openlogi-agent-core/src/orchestrator.rs`): dispatch + handler on the hardware
     path; read-on-demand is fine for a toggle.
  4. `openlogi-ipc`: append `read_voice_prompt` / `write_voice_prompt` after the existing
     headset methods; wire golden.
  5. GUI: a toggle in the audio/features panel; `DeviceRecord` capability mapping; `tr!`
     keys × 24 catalogs.
  6. Tests: framing unit test, IPC golden, GUI state test.
- **Risk:** low. A wrong write is rejected or flips one audible boolean; fully reversible.

### 2. Mic-mute status — `0x0601` (read-only, reframed; quick, low risk)

- **What it is — revised:** not "whether the mute LED reacts to mic mute" (the G522
  framing). The X3's mic mute is a **physical push-button**, and a follow-up probe
  confirmed `0x0601` is that switch's **live position**, not a configurable setting —
  see [hardware write-verification results](#hardware-write-verification-results-2026-12-16-completed).
  It flipped `00`↔`01` in clean lockstep with physical button presses and held steady
  through a quiet stretch in between.
- **Write: confirmed inert, do not build.** Same four-probe null result as voice
  prompts (own read, indexed reads, alternate function code, checksum correlation) —
  consistent with this being a hardware switch state that firmware doesn't let software
  override, which is exactly what you'd expect for a physical mute control.
- **Read: build it as a status display, not a toggle.** A "mic muted: yes/no" indicator
  in the GUI, sourced from a plain `fn=0x00` read — no write path, no control the user
  can click.
- **Build steps (read-only — no write dispatch, no IPC write method):**
  1. `openlogi-device/src/write/centurion.rs`: add `read_mic_mute_status` (feature-id
     constant, `Root.getFeature` discovery like the existing three).
  2. `openlogi-core/src/device.rs`: add a `mic_mute_status: bool` flag to
     `HeadsetCapabilities` (read capability, not a write one).
  3. Agent: read-on-demand dispatch on the hardware path, same pattern as sidetone reads.
  4. `openlogi-ipc`: append `read_mic_mute_status` after the existing headset methods;
     wire golden.
  5. GUI: a status indicator (not a toggle) in the audio/features panel; `DeviceRecord`
     capability mapping; `tr!` keys × 24 catalogs.
  6. Tests: framing unit test, IPC golden, GUI state test.
- **Risk:** none — read-only, no write path exists for this one.

### 3. 10-band parametric EQ — `0x020d` (high value, higher effort) — **confirmed, build it**

- **What it is:** Logitech's headline X3 feature — a 10-band parametric playback EQ with
  pro-player presets. **Audibly confirmed** (see
  [hardware write-verification results](#hardware-write-verification-results-2026-12-16-completed)):
  a bass-boost/treble-cut write and its opposite produced a clearly audible, correctly
  directioned change with the headset worn and music playing. The G522 53-byte write
  layout works on the X3; `0x020d`'s own `fn=0x00` read stays a static 13-byte blob
  regardless (use the write-side checksum on feature `0x0004` for diagnostics, not this
  read, as the "did it take" signal).
- **Open question — onboard vs. host-side:** a readable `0x020d` implies onboard (device)
  EQ, but some G HUB EQ paths are computer-side. Still untested: does a written EQ survive
  a headset sleep/reconnect? Worth checking before deciding device-retained vs. config
  storage, though sidetone's precedent (device-retained) is the likely answer.
- **Relatives:** `0x0908` reads a near-identical payload (one channel byte differs: `06`
  vs `01`) and `0x020e` is unstable (empty / `06` / rejected across rounds). Discovery
  pass 2 established that `0x020d`/`0x0908` are **whole-state reads** — every param
  `00`–`0f` returns the same payload — so the band layout cannot be decoded read-only;
  the write experiment was the only path to confirming the format, and it's done.
- **Remaining before finalizing the GUI's band table:** the audible test confirmed the
  coarse low/high grouping is correctly decoded; it did not isolate one specific band
  frequency from its neighbors. A single-band boost (e.g. only 1 kHz) with a listening
  check would pin down the exact band→frequency mapping the GUI should label. Not a
  blocker on starting the build, but worth doing before shipping exact frequency labels.
- **Build steps:**
  1. Reverse-engineer the payload with bounded write experiments (below) — **done**.
  2. `openlogi-core`: an EQ model (10 bands: frequency, gain, Q) + preset table; decide
     device-retained vs. config (EQ written to the device is device-retained, like sidetone).
  3. `openlogi-device/src/write/centurion.rs`: `read_eq` / `write_eq` encoding/decoding.
  4. Agent + IPC: append EQ read/write methods; wire golden for the encoding.
  5. GUI: an EQ panel (per-band controls / presets) — the largest UI surface of the three.
  6. Tests: encoding unit tests, IPC golden, GUI state tests.
- **Risk:** medium. A mis-formatted write could leave the EQ in an odd state. Mitigate by
  always ending experiments on a known flat/default preset and logging before/after.

---

## Hardware write-verification results (2026-12-16, completed)

Ran with the headset awake (bridge `03 e8 00 01 01`, battery 100%). Protocol per
feature: read original → write inverse (or G522 preset) → read back → restore original →
read back; every exchange's raw frames were captured.

**Result: all three writes are accepted by the firmware (acked, no rejection frames) but
none of them change what the paired `fn=0x00` read reports.** That is a materially
different (and worse) outcome than "format rejected" — a rejection is unambiguous;
an accepted write with an unmoved read-back means either the read and write target
different registers, or a parameter (a profile/slot selector byte) is missing from both
calls and we're silently hitting the wrong slot. Detail per feature:

- **Voice prompts (`0x060b`):** read original `01`. Write `0x50 [0x00, 0]` → acked, echoed
  (`fn=0x51`), **read-back still `01`**. Write `0x50 [0x00, 1]` (restore) → acked, echoed,
  **plus an unsolicited frame** `sub=23 fn=0x10 params=00 01` — a push-style notification
  whose payload exactly mirrors the value just written. Read-back after restore: `01`
  (unchanged throughout — there was never anything to restore).
- **Mic-mute LED (`0x0601`):** read original `00`. Write `0x20 [1]` → acked, echoed
  (`fn=0x21`), **plus** an unsolicited `sub=18 fn=0x10 params=01` frame, **read-back still
  `00`**. Write `0x20 [0]` (restore) → acked, echoed, plus `sub=18 fn=0x10 params=00`,
  read-back `00` (unchanged).
- **EQ (`0x020d`):** wrote the G522 53-byte default preset (all gains 0 dB), then a
  +3 dB @ 1 kHz variant, then the default again. `0x020d`/`0x0908` read back **byte-identical
  to the pre-write snapshot after every single write** — the read is completely inert to
  this write. **But** every EQ write also produced an unsolicited frame from **feature
  index 19** (`0x0004`, the "serial-like info" feature) whose trailing 4 bytes changed
  with payload content and reverted exactly on restore: `…9b a1 4b` for the default/
  original payload, `…0a 6d c6 77` for the +3 dB variant, back to `…9b a1 4b` on restore.
  That looks like a config checksum/hash reacting to the write — i.e. the write is almost
  certainly processed somewhere, just not visible through `0x020d`'s own read function.

### Follow-up round — the EQ/toggle asymmetry is real, not a probing artifact

Two more read-only(-ish) rounds resolved the ambiguity above:

- **Feature `0x0004` (index 19) is directly, repeatably bare-readable** — `fn=0x00`, no
  params, no write needed to see it move. `01 85 9b a1 4b` at rest, `01 0a 6d c6 77`
  immediately after the +3 dB EQ write, back to `01 85 9b a1 4b` after restoring the
  default preset. This is not a one-off event-frame artifact; it's a stable, pollable
  checksum of **something** the EQ write touches.
- **Indexed reads (`params` `0x00`–`0x0f`) are a dead end everywhere tried** — `0x0004`,
  `0x060b`, `0x0601`, and `0x020d` each return the exact same payload for every param
  value. No hidden per-index substructure on any of the four.
- **`fn=0x10` as an alternate read on the toggles/EQ is cleanly rejected** (`sub=FF`
  rejection frames on all three) — there is no second "live" read function hiding behind
  a different function code.
- **The decisive test: does `0x0004`'s checksum move for a write we already know works?**
  Cycled the *sidetone* step (read → write step 1 via the real driver's own wire format,
  `openlogi-device/src/write/centurion.rs`'s `FUNCTION_WRITE=0x10`, params `[mic=0x01,
  selector=0xFF, step]` → confirmed read-back changed to step 1 → restored to step 0,
  confirmed) while polling `0x0004` before/after/after-restore. **The checksum never
  moved** — `01 85 9b a1 4b` throughout, despite the sidetone write demonstrably taking
  effect. Repeated the same before/after/restore bracket around the voice-prompts and
  mic-mute-LED writes: **the checksum never moved for those either.**

**Conclusion:** `0x0004`'s checksum is specific to the EQ feature (`0x020d`), not a
general "anything changed" settings hash — a known-good write (sidetone) doesn't touch
it, and neither do the toggle writes. That sharpens the picture into two different
verdicts instead of one uniform "unverified":

- **Voice prompts (`0x060b`) and mic-mute LED (`0x0601`): do not build.** Four independent
  read strategies — the feature's own `fn=0x00` read, indexed reads, an alternate function
  code, and the EQ-style checksum probe — all show **zero** observable effect from the
  write. This is no longer "format unconfirmed"; it's "no evidence of any effect found
  after a thorough search." The G522 wire format for these two does not appear to work
  on the X3 as documented.
- **EQ (`0x020d`): audibly confirmed — build it.** The checksum established the write
  wasn't inert; a listening test (2026-12-16, same session) closed the remaining gap.
  With the headset worn and music playing, writing a bass-boost/treble-cut preset
  (bands 0–3 +6 dB / bands 7–9 −6 dB) and then its opposite (bands 0–3 −6 dB / bands 7–9
  +6 dB) produced a clearly audible, correctly-directioned change: "def hear the change
  of deep bass to high treble." That rules out the raw-bytes-hash explanation — the
  firmware is genuinely decoding the 10-band structure, at least at the coarse
  low/high grouping level. Restored to the flat preset afterward (checksum `85 9b a1
  4b`, matching every prior flat write). **Verdict flips from "do not build" to
  "build it"** — see the per-feature build plan above, which is now unblocked. A
  finer single-band test (confirming one specific frequency rather than a low/high
  group) is still worth doing before finalizing the exact band→frequency table the
  GUI displays, but is no longer a gate on starting the implementation.

### Mic-mute status (`0x0601`) — reframed as read-only, confirmed live

A follow-up probe (polling `0x0601` and `0x0618` continuously while physically
pressing the mute control and speaking) resolved the "candidate toggle" framing above:
`0x0601` **is not a software LED-config toggle — it is the live physical mute-switch
position**, exactly as suspected from the X3's mute control being a physical
push-button. It flipped `00`↔`01` in clean lockstep with each button press and sat
perfectly steady through a ~12 s quiet stretch in between. This is a genuinely new,
zero-risk, read-only addition: a "mic muted" status indicator — **do not build a write
path** (confirmed inert above), but **do build a read-only display**.

`0x0618` (previously "internal telemetry, dynamic") also moved during both active
windows and sat dead flat during the quiet one — it's reacting to *something*
happening at the mic/boom — but it moved in lockstep with the mute-button presses too,
so a mic-level/link-quality interpretation isn't isolated from "the button click itself
perturbs it." Needs an isolated test (speak without touching the mute button at all)
before it's actionable. Not blocking anything; parked as a loose end. **Resolved 2026-12-17:** not a mic level — see
[mic activity isolation](#mic-activity-isolation--0x0618-and-mute-notifications-2026-12-17).

### Mic activity isolation — `0x0618` and mute notifications (2026-12-17)

A read-only probe (`mic_probe.py`) read `0x0618` and `0x0601` about four times a
second through scripted phases (quiet 10 s, talk 15 s with the button untouched,
quiet 10 s, mute button 20 s, quiet 5 s) and logged every frame it had not asked
for. The installed agent was polling the same dongle; its replies (software id 1)
were filtered out. Results:

- **`0x0618` is not a mic level.** It read `00 7d` on all 64 reads during speech,
  with the mic unmuted (`0x0601` = `00`) throughout. It moved (`7e`, `7f`, `80`,
  `83`) only during a burst of rapid button presses and settled back to `7d` within
  about a second. It reacts to the button or to its click, not to the voice. **Do
  not build.**
- **The headset pushes mic-mute changes.** Each button press produced exactly one
  unsolicited bridged frame, strictly alternating `01`/`00`:

  ```
  03 10 00 04 | 00 12 00 01      bridge 3, sub length 4 | sub index 0x12 (0x0601), fn/sw 0x00, muted
  03 10 00 04 | 00 12 00 00      … unmuted
  ```

  The software-id nibble is `0`, the notification shape. The next poll of
  `0x0601` always agreed with the frame's value, and no frame of that kind arrived
  in any quiet or talk phase (22 frames, all in the button phase). This lets a
  listener on the dongle update the mute status the moment the button is pressed,
  instead of every `POLL_INTERVAL` (2 s) in the agent's mic-mute watcher.
- **The existing driver ignores these frames safely.** `bridge_request` accepts a
  read result only when `payload[6]` is `0x01`, so a mute notification (`0x00`)
  never answers a read. A write's result is also `0x00`, but it must carry the
  written feature's sub index, and only `0x12` has been seen to notify, and nothing
  writes `0x0601`.

### Firmware/hardware version (`0x0100`) — read-only, no further probing needed

Already fully captured during the original inventory: `4d ff 05 09 80 00 00 00 01`
(headset) / `4c ff 05 09 80 00 00 00 01` (dongle, differing only in the first byte).
Pure info, zero write risk, fits the same "device info" pattern OpenLogi already uses
for HID++ firmware-entity display. Ready to build whenever wanted; no hardware
verification left to do.

The device was confirmed back in its original state after every round (`liveness.py`:
bridge awake, battery 100%, sidetone step 0 — all unchanged from before the
experiments; EQ restored to the flat checksum `85 9b a1 4b`).

---

## Battery charging state (`0x0104` byte 2) — partly decoded (2026-12-17)

The battery read returns `[percentage, 0x64, state]`. The driver maps state `0` to
discharging, `1` and `2` to charging, and anything else to unknown. A read-only log
(the battery read every 3 s for 10 min, headset at 100 %, cable plugged and unplugged
twice) showed:

| State | Seen when |
|-------|-----------|
| `00` | on battery, every unplugged stretch |
| `02` | on the cable at 100 %, both plugged stretches (about 2–3.5 min each) |

- **`00` = on battery:** confirmed.
- **`02` at 100 % on the cable:** it either means "fully charged on the cable" or is
  plain "charging" that keeps reporting at 100 %. At full charge the two look the same.
- **`01`: not observed.** The likely meaning is "charging, not yet full".
- **`03`: not observed.** It appeared once in the 2026-12-16 inventory (`64 64 03`, at
  100 %) and is still unexplained.

**Still to test before changing the mapping:** read the state while the headset is on
the cable *below* 100 %. If that reads `01`, map `02` to `BatteryStatus::Full`. If it
reads `02`, keep `02` as charging. Use the same read-only exchange as the driver: the
dongle's Root `getFeature(0x0003)` gives the bridge index, the headset's Root
`getFeature(0x0104)` through the bridge gives the battery index (5 on this unit), and a
bare bridged `fn=0x00` read on that index returns the three bytes.

## Non-goals

- **Lighting:** `0x0621` is absent — the X3 has no RGB. Nothing to wire.
- **DTS Headphone:X 2.0 / BLUE VO!CE:** host-side G HUB software processing, not
  headset-retained settings. OpenLogi cannot expose them as device settings.
- **The unknown `0x09xx` family and stray `0x06xx`/`0x03xx`/`0x00xx` features:** no
  reference implementation, and discovery pass 2 confirmed they carry constant or
  dynamic internal state with no parameterized substructure. Blind writes are off the
  table; leave them internal.
- **Hidden features:** the sweep found none — `getFeature` rejects nonexistent ids and
  the 27-entry FeatureSet enumeration is complete (discovery pass 2).
