# Native macOS inventory

- [Files](#files)
- [FFI that lives in external crates](#ffi-that-lives-in-external-crates)
- [Raw `extern` blocks: only where no bindings exist](#raw-extern-blocks-only-where-no-bindings-exist)
- [Constraints on the `unsafe` that remains](#constraints-on-the-unsafe-that-remains)
- [Off-main autorelease pools](#off-main-autorelease-pools)

## Files

This table lists every macOS file that contains `unsafe` code, and the safe files that
own a native boundary. It is the only inventory: name a file in the sections below only
for a constraint. To find a missing row, compare the table with:

```sh
rg -l '^[^/]*\bunsafe (\{|extern|impl|fn)' crates -g '*.rs' -g '!**/tests.rs' -g '!*windows*' -g '!*linux*' -g '!**/windows/**' -g '!**/linux/**' -g '!**/bin/mock_agent.rs'
```

| File | What it carries |
|---|---|
| `openlogi-agent/src/activity_macos.rs` | the device-I/O gate's levels: the `IOPMConnection` powerd subscription (hand-declared SPI, see below) and the `CGSessionCopyCurrentDictionary` console read |
| `openlogi-agent/src/lifecycle/armed_session.rs` | `SessionGetInfo` (`objc2-security`, `AuthSession`) and `sysctlbyname("kern.bootsessionuuid")`: two out-pointer reads that identify the login session, so the dormancy gate can re-arm a crash respawn |
| `openlogi-agent/src/status_item.rs` | safe `objc2` wrappers over `NSStatusItem` / `NSMenu` / `NSMenuItem` |
| `openlogi-agent/src/tray.rs` | the menu-bar semantics, `MenuTarget` + `SessionTarget` + the `NSApplicationDelegate` `AppDelegate` (`define_class!`), the Accessory `NSApplication` loop, the `NSWorkspace` session (fast-user-switch) notifications, `terminate:` routed to the graceful exit, the `NSRunningApplication` quit of a running GUI |
| `openlogi-agent-core/src/watchers/camera.rs` | the CoreMediaIO "camera is running" property read |
| `openlogi-audio/src/macos.rs` | the CoreAudio HAL property reads and writes behind a Blue Yeti's controls (gain, mute, headphone volume, monitoring) |
| `openlogi-camera/src/capture_macos.rs` | `AVCaptureSession` capture + the `define_class!` frame delegate, and the Camera TCC prompt |
| `openlogi-camera/src/macos.rs` | `AVCaptureDevice` enumeration (`objc2-av-foundation`), with `modelID` read as nullable |
| `openlogi-camera/src/uvc_macos.rs`, `.../uvc_macos/iokit.rs` | IOKit USB / UVC control transfers; every `unsafe` in the macOS UVC backend lives in `iokit.rs` |
| `openlogi-desktop/src/platform/registration/macos.rs` | `SMAppService` registration of the agent's launchd service (the login-item side of the agent lifecycle; the GUI must own it — the API resolves the plist against the calling app's bundle) |
| `openlogi-desktop/src/platform/os.rs` | `NSProcessInfo` OS version + the `NSAppearance` titlebar sync |
| `openlogi-hid/src/permissions.rs` | `IOHIDCheckAccess` / `IOHIDRequestAccess` (the prompting half of Input Monitoring) |
| `openlogi-hook/src/macos.rs` | the CGEventTap (on `core-graphics`, see below), the Accessibility-trust check/prompt, the off-tap `NSWorkspace` frontmost-app read, the `CGGetEventTapList` enumeration, and the `kern.sleeptime` / `kern.waketime` `sysctlbyname` reads the lifecycle watchdog gates its gap discount on |
| `openlogi-hook/src/macos/foreground.rs` | the `NSWorkspace` activation observer, the `NSRunningApplication` conversion behind every frontmost-app read, and the Safari PID snapshot |
| `openlogi-hook/src/macos/pointer.rs` | the window under the pointer (the `NSWindow` hit test and `CGWindowList` metadata) and the read-only AX check that it has focus, through the `_AXUIElementGetWindow` SPI (see below) |
| `openlogi-hook/src/macos/probe.rs` | Flow's pointer probe: the modifier read (`CGEventSource::flags_state`), `CGGetActiveDisplayList` / `CGDisplayBounds`, and the `CGWarpMouseCursorPosition` warp |
| `openlogi-hook/src/macos/secure_input.rs` | the Secure Event Input read: `IsSecureEventInputEnabled` (hand-declared, see below) and the `kCGSSessionSecureInputPID` entry of `CGSessionCopyCurrentDictionary`, named through `foreground.rs`'s `NSRunningApplication` conversion |
| `openlogi-hook/src/macos/sender.rs` | the HID sender-id lookup and the IOKit registry walk that resolves it to a device |
| `openlogi-hook/src/macos/hid_watch.rs` | the `IOHIDManager` watcher of every mouse — device arrival/removal, wheel input values, and button element reads — on its own thread and run loop, never the tap's; the sender-less button and wheel attribution in `senderless_button.rs` / `translate.rs` above it is safe code |
| `openlogi-inject/src/inject/macos.rs` | media-key `NSEvent`s |
| `openlogi-inject/src/inject/macos/event.rs` | `SyntheticEvent`: the creation, synthetic tag, and posting of every key, click, and scroll `CGEvent` |
| `openlogi-inject/src/inject/macos/microphone.rs` | Core Audio default-input lookup, mute property reads and writes, and default-device and mute property listeners |
| `openlogi-inject/src/inject/macos/scroll.rs` | CGEvent scroll synthesis, including the continuous-scroll phase fields, and the zoom retyping of wheel events while Accessibility Zoom's scroll modifiers are held (`+[NSEvent modifierFlags]` and the `com.apple.universalaccess` defaults) |
| `openlogi-inject/src/inject/macos/drag.rs` | posting of the scroll and Dock-swipe `CGEvent`s a held drag drives (safe code) |
| `openlogi-inject/src/inject/macos/spaces.rs` | adjacent-Space switches: the Dock-swipe `CGEvent`s and the private `HIDEvent` class behind them, the `NSWorkspace` active-Space observer, and the read-only SkyLight Space state; also the natural-scrolling `NSUserDefaults` read |
| `openlogi-inject/src/inject/macos/ax.rs` | the shared `AXUIElement` attribute reads (`CFRetained` adoption of the Copy-rule out-pointer) and `AXChildren` iteration |
| `openlogi-inject/src/inject/macos/browser.rs` | Safari's toolbar-button navigation over `ax.rs`, and the off-thread `NSWorkspace` Safari validation |
| `openlogi-inject/src/inject/macos/menu_shortcut.rs` | the hidden probe `NSMenu` AppKit remaps for the keyboard layout, and pressing the frontmost app's matching menu item through AX |
| `openlogi-inject/src/inject/macos/{app_services,dock,symbolic_hotkey}.rs` | the `dlopen`'d private SPIs: `CoreDockSendNotification` and the CGS symbolic-hotkey trio |
| `openlogi-inject/src/inject/macos/keyboard_layout.rs` | the active keyboard layout's `uchr` data (Text Input Source Services, read on the main thread) and `UCKeyTranslate` over it |
| `openlogi-inject/src/inject/macos/main_thread.rs` | the bounded hand-off of main-thread work from the action worker to the main queue (`dispatch2`) |
| `openlogi-inject/src/inject/macos/virtual_keyboard/device.rs` | the `IOHIDUserDevice` virtual keyboard that key synthesis types through: its creation (which needs the `com.apple.developer.hid.virtual.device` entitlement) and its timestamped input reports. The report state in `virtual_keyboard.rs` above it is safe code |
| `openlogi-overlay/src/platform.rs` | the Actions Ring helper's window policy and reused panel lifecycle: accessory activation, a non-activating panel that a click does not make key (with `NSWindowAnimationBehavior::None` on the ring), `MacRingWindow` frame repositioning/resizing and `display` / `orderFront:` / `orderOut:` over `NSScreen` coordinates, the `NSEvent` global click-away monitor (`block2`), and `CGGetActiveDisplayList` / `CGDisplayBounds` |
| `openlogi-permissions/src/macos.rs` | non-prompting permission reads + System-Settings deep links; the CoreBluetooth force-link and `+[CBManager authorization]` via an `AnyClass` lookup |

## FFI that lives in external crates

Spawning the agent under its own macOS TCC identity (so its Accessibility /
Input-Monitoring grants aren't attributed to the GUI, issue #214) lives in the
external [`disclaim`](https://crates.io/crates/disclaim) crate — `posix_spawn` +
the private `responsibility_spawnattrs_setdisclaim`, not ObjC.
`openlogi-desktop/src/services/ipc/launch.rs`'s `spawn_agent` uses it; there is no
in-tree FFI for it. Likewise, installed-application discovery and icon
rendering for per-app profiles live in the external
[`appcatalog`](https://crates.io/crates/appcatalog) crate (`NSWorkspace` +
`NSBitmapImageRep` there, not here); `openlogi-desktop/src/platform/app_icon.rs`
only wraps its PNG bytes into a `gpui::Image`. The privacy-grant change
notifications — the `com.apple.accessibility.api` distributed notification and
tccd's `com.apple.tcc.access.changed` Darwin notification — are observed by the
external [`axwatch`](https://crates.io/crates/axwatch) crate
(`CFNotificationCenter` there, not here); `openlogi-hook`'s `grant::ProbeCue`
and `openlogi-agent-core`'s grant watchers only consume its wakes. The System
Settings drag guide for the agent's Accessibility and Input Monitoring grants
lives in the external [`gpui-tcc`](https://github.com/AprilNEA/gpui-tcc) crate
(the `NSWorkspace` icon and frontmost-app reads, the
`CGWindowListCopyWindowInfo` lookup of the System Settings window, and the
overlay `NSWindow` level and `NSVisualEffectView` material are there, not
here); `openlogi-desktop/src/platform/permission_guide.rs` only decides when
to present it and which agent bundle it holds.

The rest of `openlogi-desktop/src/platform/` (`updater.rs`, on `gpui_updater`,
and `permission_guide.rs`, on `gpui_tcc`) carries **no** ObjC FFI — don't add
any. Neither do `openlogi-core`'s `single_instance.rs` (fs4 lock) or
`openlogi-agent`'s `autostart/macos.rs` (legacy-plist cleanup via `std::fs`).

## Raw `extern` blocks: only where no bindings exist

Typed framework crates are the default; a hand-written `unsafe extern "C"` block
is allowed **only** for symbols the bindings in use do not cover, and it stays next
to its single user. The current set, all deliberate:

- `openlogi-hook/src/macos.rs`: `CGEventTapEnable` / `CGEventTapIsEnabled` — the
  tap stays on `core-graphics`, which can only enable a tap and does
  not expose the state read.
- `openlogi-hook/src/macos/sender.rs`: `CGEventCopyIOHIDEvent` /
  `IOHIDEventGetSenderID` — undocumented, no bindings anywhere.
- `openlogi-hook/src/macos/pointer.rs`: `_AXUIElementGetWindow`, resolved with
  `dlsym` — no public API joins an `AXUIElement` to its `CGWindowID`.
- `openlogi-hook/src/macos/secure_input.rs`: `IsSecureEventInputEnabled` —
  Carbon HIToolbox, which `objc2-carbon` skips. It takes no arguments and has
  no precondition, so the block declares it `safe fn`.
- `openlogi-agent/src/activity_macos.rs`: the `IOPMConnection` SPI
  (`IOPMConnectionCreate` / `SetNotification` / `SetDispatchQueue` /
  `AcknowledgeEvent` / `Release` / `GetSystemCapabilities`) — exported by IOKit
  since 10.6 and what `pmset` is built on, but declared only in Apple's
  open-source `IOKitUser/pwr_mgt.subproj/IOPMLibPrivate.h`, so `objc2-io-kit`
  cannot generate it. It is the only API that reports a DarkWake → FullWake
  transition, which is why the gate needs it (see `docs/DECISIONS.md`).
- `openlogi-inject`: the symbols that `app_services.rs` resolves with
  `dlopen`/`dlsym` (`CoreDockSendNotification`, the CGS symbolic-hotkey trio, and
  for `spaces.rs` the SkyLight Space reads, `SLEventSetIOHIDEvent`, and
  `CGDisplayCreateUUIDFromDisplayID`), and in
  `keyboard_layout.rs` Text Input Source Services, `LMGetKbdType`, and
  `UCKeyTranslate` — `objc2-carbon` skips HIToolbox and `objc2-core-services`
  skips CarbonCore. `UCKeyTranslate`'s lengths are `UniCharCount`, an
  `unsigned long`: `usize`, not `u32`.
- the `disclaim` crate: `responsibility_spawnattrs_setdisclaim` (private SPI).

## Constraints on the `unsafe` that remains

`unsafe_code` is `deny` workspace-wide; every file that needs it opts in with a
scoped `#[expect(unsafe_code, reason = "…")]`, and every block does one operation
under a `SAFETY` comment. The module-wide `#![expect(unsafe_code)]` in
`hook/macos.rs` covers the files under `hook/macos/`. These constraints are easy to
break in an edit that still compiles:

- `agent/status_item.rs` — `setTarget:` holds a *weak* reference, so the tray must
  keep `MenuTarget` alive for the app's lifetime.
- `agent/activity_macos.rs` — the power callback's `param` is the gate the
  `PowerConnection` keeps alive, and `Drop` drains the delivery queue before that
  `Arc` goes.
- `agent-core/src/watchers/camera.rs` — the property reads write device IDs and
  running flags into caller-provided buffers. Check the returned byte counts before
  reading either buffer.
- `hook/macos/foreground.rs`, `inject/macos/browser.rs` — the borrow from
  `NSString::to_str(pool)` is tied to the pool.
- `hook/macos/hid_watch.rs` — the `IOHIDManager` callbacks' context is the watched
  state, which the watcher thread keeps alive until it has closed the manager. The
  `Send` impls let the tap thread hold a retained device and wake the watcher's run
  loop. Keep the out-pointer of the element value read nullable: the binding types
  it as never null.
- `hook/macos/pointer.rs` — the `NSWindow` hit test is main-thread-only, so a
  worker hands it to the main queue and waits a bounded time. `CGWindowListCreate`
  stores window IDs in pointer slots: compare the address, never dereference it.
  `_AXUIElementGetWindow` can be absent, and then the focus check reports no match.
- `inject/macos/ax.rs` — the `AXChildren` element type is unchecked; downcast each
  child before use.
- `inject/macos/menu_shortcut.rs` — AppKit remaps a probe item for the keyboard
  layout only once the run loop has turned with it in the main menu, so the agent
  installs the probes before `NSApplication::run`, and workers read them through
  `main_thread.rs`.
- `inject/macos/keyboard_layout.rs` — Text Input Source Services must run on the
  main thread (HIToolbox crashes when another thread reads the layout), so a worker
  hands the read to the main queue and waits a bounded time; only `UCKeyTranslate`,
  a pure function of the copied data, runs on the worker.
- `inject/macos/spaces.rs` — any SkyLight symbol can be absent: report the switch
  as unavailable, never unwrap it. Adopt each Copy- or Create-rule result exactly
  once as `CFRetained`, and downcast every value read from the managed-display
  dictionaries. The active-Space callback only coalesces a wake: it must not wait for
  the worker or panic. `HID.framework` adds the methods of `HIDEvent` that build a
  swipe, so `HidSwipe::new` checks each selector: add a selector there before you send it.
- `inject/macos/virtual_keyboard/device.rs` — the device is never scheduled on a
  dispatch queue, so it needs no `Activate` / `Cancel` pair: releasing it removes
  it.
- `overlay/platform.rs` — borrow GPUI's live `NSView` from
  `RawWindowHandle::AppKit` only on the main thread, and retain it into
  `Retained<NSView>`.
- `camera/capture_macos.rs` — copy rows out of a `CVPixelBuffer` only while it is
  locked.

## Off-main autorelease pools

Code on the main run loop needs no pool (`Retained` frees deterministically);
code on a bare thread does, because the framework still autoreleases internal
temporaries. The call sites that keep an explicit
`objc2::rc::autoreleasepool`, and the only ones that should:

- `openlogi-hook`'s frontmost-application reads and activation observer — the
  watcher and notification callback may run on threads with no run loop, and
  `to_str` borrows its UTF-8 view from the pool (both the bundle id and the
  localized name). Registration and removal use the same boundary so AppKit's
  internal autoreleased temporaries are drained as well. The Secure Event
  Input read and the window-under-pointer read name their app through the same
  conversion, on their own threads, each under its own pool.
- `openlogi-hook`'s focused-window check (`pointer.rs`) — a worker thread, where
  the `NSWorkspace` frontmost-app reads autorelease temporaries.
- `openlogi-inject`'s `SyntheticEvent` and held-drag (`drag.rs`) posting — worker
  threads, where `CGEventPost` autoreleases a copy of the event's data on every
  call (#2893).
- `openlogi-inject`'s Space switch (`spaces.rs`) — its worker thread, around the
  whole switch.
- `openlogi-inject`'s natural-scrolling read — the caller's thread, where the
  `NSUserDefaults` read autoreleases temporaries.
- `openlogi-inject`'s `post_media_key` — the hook/gesture dispatch threads, where
  both the `NSEvent` creation and the `CGEvent` getter autorelease temporaries.
- `openlogi-inject`'s `ax_browser_navigate` — the action worker, where `to_str`
  borrows the current frontmost app's bundle id while validating the captured
  Safari process.
- `openlogi-inject`'s menu-shortcut press — the action worker, where the
  `NSWorkspace` frontmost-app reads autorelease temporaries.
- `openlogi-inject`'s wheel-event zoom check — the scroll worker and hook
  threads, where the `NSUserDefaults` suite read autoreleases temporaries.
- `openlogi-camera`'s device enumeration and stream-mode listing — AVFoundation
  autoreleases internally, and everything read is copied out before the pool
  drains, so no `Retained<T>` escapes it.
