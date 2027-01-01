---
paths:
  - "crates/openlogi-desktop/src/platform/**"
  - "crates/openlogi-overlay/src/platform.rs"
  - "crates/openlogi-permissions/**"
  - "crates/openlogi-camera/**"
  - "crates/openlogi-agent/src/activity_macos.rs"
  - "crates/openlogi-agent/src/tray.rs"
  - "crates/openlogi-agent/src/status_item.rs"
  - "crates/openlogi-agent/src/lifecycle/armed_session.rs"
  - "crates/openlogi-agent-core/src/watchers/camera.rs"
  - "crates/openlogi-hook/src/macos.rs"
  - "crates/openlogi-hook/src/macos/**"
  - "crates/openlogi-inject/src/inject/macos.rs"
  - "crates/openlogi-inject/src/inject/macos/**"
  - "crates/openlogi-hid/src/permissions.rs"
---

# macOS native FFI

OpenLogi's Objective-C FFI runs on **`objc2`** (0.6 / framework crates 0.3):
`Retained<T>` smart pointers, typed framework objects, `define_class!` for
subclasses. It is spread across crates rather than one directory — the GUI owns
almost none of it. The whole workspace's native macOS surface is exactly these
files; **keep this table in sync when you add or move one**:

| File | What it carries |
|---|---|
| `openlogi-agent/src/activity_macos.rs` | the device-I/O gate's levels: the `IOPMConnection` powerd subscription (hand-declared SPI, see below) and the `CGSessionCopyCurrentDictionary` console read |
| `openlogi-agent/src/status_item.rs` | safe `objc2` wrappers over `NSStatusItem` / `NSMenu` / `NSMenuItem` |
| `openlogi-agent/src/tray.rs` | the menu-bar semantics, `MenuTarget` + `SessionTarget` + the `NSApplicationDelegate` `AppDelegate` (`define_class!`), the Accessory `NSApplication` loop, the `NSWorkspace` session (fast-user-switch) notifications, `terminate:` routed to the graceful exit, the `NSRunningApplication` quit of a running GUI |
| `openlogi-agent-core/src/watchers/camera.rs` | the CoreMediaIO "camera is running" property read |
| `openlogi-camera/src/capture_macos.rs` | `AVCaptureSession` capture + the `define_class!` frame delegate, and the Camera TCC prompt |
| `openlogi-camera/src/macos.rs` | `AVCaptureDevice` enumeration (`objc2-av-foundation`), with `modelID` read as nullable |
| `openlogi-camera/src/uvc_macos.rs`, `.../uvc_macos/iokit.rs` | IOKit USB / UVC control transfers; every `unsafe` in the macOS UVC backend lives in `iokit.rs` |
| `openlogi-desktop/src/platform/registration/macos.rs` | `SMAppService` registration of the agent's launchd service (the login-item side of the agent lifecycle; the GUI must own it — the API resolves the plist against the calling app's bundle) |
| `openlogi-desktop/src/platform/os.rs` | `NSProcessInfo` OS version + the `NSAppearance` titlebar sync |
| `openlogi-hid/src/permissions.rs` | `IOHIDCheckAccess` / `IOHIDRequestAccess` (the prompting half of Input Monitoring) |
| `openlogi-hook/src/macos.rs` | the CGEventTap (on `core-graphics`, see below), the Accessibility-trust check/prompt, the off-tap `NSWorkspace` frontmost-app read, and the `CGGetEventTapList` enumeration |
| `openlogi-hook/src/macos/foreground.rs` | the `NSWorkspace` activation observer, the `NSRunningApplication` conversion behind every frontmost-app read, and the Safari PID snapshot |
| `openlogi-hook/src/macos/motion.rs` | the listen-only CGEventTap (on `core-graphics`) that observes unheld cursor motion, and the typed `CGEvent::timestamp` read that orders it against button presses |
| `openlogi-hook/src/macos/probe.rs` | Flow's pointer probe: the modifier read (`CGEventSourceFlagsState`), `CGGetActiveDisplayList` / `CGDisplayBounds`, and the `CGWarpMouseCursorPosition` warp |
| `openlogi-hook/src/macos/secure_input.rs` | the Secure Event Input read: `IsSecureEventInputEnabled` (hand-declared, see below) and the `kCGSSessionSecureInputPID` entry of `CGSessionCopyCurrentDictionary`, named through `foreground.rs`'s `NSRunningApplication` conversion |
| `openlogi-hook/src/macos/sender.rs` | the HID sender-id lookup and the IOKit registry walk that resolves it to a device |
| `openlogi-hook/src/macos/hid_watch.rs` | the `IOHIDManager` watcher of every mouse — device arrival/removal, wheel input values, and button element reads — on its own thread and run loop, never the tap's; the sender-less button and wheel attribution in `senderless_button.rs` / `translate.rs` above it is safe code |
| `openlogi-inject/src/inject/macos.rs` | media-key `NSEvent`s |
| `openlogi-inject/src/inject/macos/event.rs` | `SyntheticEvent`: the creation, synthetic tag, and posting of every key, click, and scroll `CGEvent` |
| `openlogi-inject/src/inject/macos/microphone.rs` | Core Audio default-input lookup, mute property reads and writes, and default-device and mute property listeners |
| `openlogi-inject/src/inject/macos/scroll.rs` | CGEvent scroll synthesis, including the continuous-scroll phase fields, and the zoom retyping of wheel events while Accessibility Zoom's scroll modifiers are held (`+[NSEvent modifierFlags]` and the `com.apple.universalaccess` defaults) |
| `openlogi-inject/src/inject/macos/ax.rs` | the shared `AXUIElement` attribute reads (`CFRetained` adoption of the Copy-rule out-pointer) and `AXChildren` iteration |
| `openlogi-inject/src/inject/macos/browser.rs` | Safari's toolbar-button navigation over `ax.rs`, and the off-thread `NSWorkspace` Safari validation |
| `openlogi-inject/src/inject/macos/menu_shortcut.rs` | the hidden probe `NSMenu` AppKit remaps for the keyboard layout, and pressing the frontmost app's matching menu item through AX |
| `openlogi-inject/src/inject/macos/{app_services,dock,symbolic_hotkey}.rs` | the `dlopen`'d private SPIs: `CoreDockSendNotification` and the CGS symbolic-hotkey trio |
| `openlogi-inject/src/inject/macos/keyboard_layout.rs` | the active keyboard layout's `uchr` data (Text Input Source Services, read on the main thread) and `UCKeyTranslate` over it |
| `openlogi-inject/src/inject/macos/main_thread.rs` | the bounded hand-off of main-thread work from the action worker to the main queue (`dispatch2`) |
| `openlogi-inject/src/inject/macos/virtual_keyboard/device.rs` | the `IOHIDUserDevice` virtual keyboard that key synthesis types through: its creation (which needs the `com.apple.developer.hid.virtual.device` entitlement) and its timestamped input reports. The report state in `virtual_keyboard.rs` above it is safe code |
| `openlogi-overlay/src/platform.rs` | the Actions Ring helper's window policy and reused panel lifecycle: accessory activation, a non-activating panel that a click does not make key (with `NSWindowAnimationBehavior::None` on the ring), `MacRingWindow` frame repositioning/resizing and `display` / `orderFront:` / `orderOut:` over `NSScreen` coordinates, the `NSEvent` global click-away monitor (`block2`), and `CGGetActiveDisplayList` / `CGDisplayBounds` |
| `openlogi-permissions/src/macos.rs` | non-prompting permission reads + System-Settings deep links; `+[CBManager authorization]` via an `AnyClass` lookup |

Every rule below binds all of them, whichever crate they live in.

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

## Ownership: `Retained<T>`, never raw `id`

`objc2` makes ownership a value: a `Retained<T>` releases exactly once on `Drop`.
That is *why* this code can't reproduce issue #99 (a `+1` `NSString` leaked on
every 2 s tray refresh under the old `cocoa`/`objc` 0.x path).

- Every string is `NSString::from_str(s)` → a `Retained<NSString>` used as a
  borrowed temporary; it releases at the end of the statement. **There is no
  `nsstring()` helper and no autorelease pool in the tray path** — don't
  reintroduce either.
- `alloc`/`init`/`new`/`copy` and the framework getters return `Retained<T>` /
  `Option<Retained<T>>`; you keep what you need and let `Drop` free it.
- IOKit handles get the same treatment by hand in `camera/src/uvc_macos/iokit.rs`:
  `IoObject`, `UsbInterface` and `SeizedDevice` release on drop, and
  CoreFoundation values arrive as `CFRetained`. Never hand-balance a release.
- **Never** call manual `retain`/`release`/`autorelease`, add raw `cocoa`/`objc`
  0.x, or build a bespoke retain/release helper layer — that re-derives
  `Retained<T>`, worse. AX navigation adopts Copy-rule outputs as `CFRetained`
  and downcasts their runtime types before use.

## Thread affinity is in the type system

- `NSMenu` and `NSMenuItem` are `#[thread_kind = MainThreadOnly]` → their
  `Retained` is `!Send`. `NSStatusItem`, `NSImage`, `NSWorkspace` are `AnyThread`
  (their `Retained` is still `!Send`, because a bare ObjC object is `!Sync`).
- Constructing a `MainThreadOnly` object needs a `MainThreadMarker`
  (`NSMenu::new(mtm)`, `NSMenuItem::alloc(mtm)`, `status_item.button(mtm)`).
  Mutating an already-held `Retained<NSMenuItem>` (`setTitle`/`setHidden`) does
  **not** — possessing the `!Send` handle already proves you're on the main
  thread.
- The `mtm` is obtained with `MainThreadMarker::new()` at each process's
  entry into AppKit — `tray::run_app_loop` in the agent, `configure_application`
  in the overlay, `set_app_appearance` in the GUI — and threaded down from
  there. Do **not** copy gpui's own `NSThread.isMainThread` + `dispatch2`
  runtime-check idiom; we use the compile-time `MainThreadMarker` guarantee.
- The tray needs no `static` and no `thread_local`: `run_app_loop` is `-> !`, so
  the status item, its `MenuTarget`, the `SessionTarget`, the `AppDelegate` and
  the powerd `PowerConnection` are bound as locals that outlive
  `NSApplication::run()`. They must stay bound — menu items reference their
  target *weakly*, the notification center does the same,
  `NSApplication.delegate` is a weak property, and the power callback's
  `param` points into the connection's own `Arc`.
- The agent's `NSApplication` always has a delegate, and its
  `applicationShouldTerminate:` never returns: it blocks the main thread in the
  same lifecycle handoff the menu's Quit uses until the core has restored
  firmware capture and exited. Without it AppKit answers `terminate:` — an
  Apple-Event quit, logout, shutdown — with a bare `exit()` that leaves every
  diverted control leaked in device RAM (#917).
- `openlogi-camera`'s frame delegate is deliberately the opposite: an
  `NSObject` subclass with no `thread_kind`, because AVFoundation drives it on
  a background dispatch queue. Its one ivar is the owning session's
  `Arc<FrameSink>` (`Send + Sync`), so which session a frame belongs to is
  carried by ownership instead of process-global statics.

## Privacy permissions (TCC): typed framework crates, never a hand-rolled `extern`

There is no general TCC API: Apple ships no public way to enumerate or request
TCC state generically, and `TCC.db` is SIP-protected (reading it needs Full Disk
Access). Crates that paper over this exist — `permission-flow` covers many
services — but none fit here, for the reason in the rules below. Every permission
is its own framework call, so "the TCC layer" is just this table:

| Permission | Crate | Symbol | Read / prompt |
|---|---|---|---|
| Accessibility | `objc2-application-services` (`HIServices` + `AXUIElement`) | `AXIsProcessTrusted` / `AXIsProcessTrustedWithOptions` | both in `openlogi-hook` |
| Input Monitoring / Post Event | `objc2-io-kit` (`hidsystem`) | `IOHIDCheckAccess` / `IOHIDRequestAccess` | read in `openlogi-permissions`, prompt in `openlogi-hid` |
| Bluetooth | `objc2` class lookup (see below) | `+[CBManager authorization]` | `openlogi-permissions` |
| Camera / microphone | `openlogi-camera` (`capture_macos.rs`) | `+[AVCaptureDevice authorizationStatusForMediaType:]` / `requestAccessForMediaType:` | `openlogi-camera` |
| Screen Recording (unused) | `objc2-core-graphics` | `CGPreflightScreenCaptureAccess` | — |
| Full Disk Access (unused) | — | no API; only a probe of a protected path | — |

Rules:

- **Never re-declare a permission API in a `#[link(name = "…", kind =
  "framework")] extern "C"` block** and never hardcode its discriminants. The
  generated bindings are typed (`IOHIDRequestType::ListenEvent`,
  `IOHIDAccessType::Granted`), which is the workspace rule about wire values in
  another guise — a bare `IOHIDCheckAccess(1) == 0` says nothing.
  `IOHIDCheckAccess` is a *safe* fn in `objc2-io-kit`; the AX pair is `unsafe`
  only because the options dictionary is untyped.
- Add these crates with `cargo add … --no-default-features --features <modules>`
  (they are huge and gated per C header), then declare the version once in the
  workspace table with `default-features = false` and pick features per crate.
  **Umbrella-feature trap:** a leaf feature is not enough — `AXUIElement` also
  needs `HIServices`, or the symbols silently don't exist.
- **Checking never prompts; prompting belongs to whoever owns the resource.**
  The agent raises the Accessibility prompt (it owns the tap) and calls
  `IOHIDRequestAccess` before opening HID; the GUI only reads status and
  deep-links to System Settings (`open_pane`, or the `gpui-tcc` drag guide,
  which opens the same pane and prompts nothing). Never call the prompting
  half from the GUI — the grant would land on the wrong code-signing identity
  (issue #214, see `disclaim`). This split is also why the ready-made
  permission crates don't fit: they model one app asking for itself.
  `permission-flow` additionally brings its own onboarding UI and links the
  Swift runtime into every downstream binary; `macos-accessibility-client` is
  a raw-`extern` wrapper where this file requires typed bindings.
- **TCC matches the full Designated Requirement, not the bundle ID** ([TN3127]).
  Re-signing one bundle ID with a different *kind* of certificate leaves a record
  that can never match again, and toggling the checkbox does not rewrite the
  stored `csreq`. Not hypothetical: 0.6.24–0.6.26 shipped `.dev` bundle IDs
  signed with Developer ID (`a344e22f`), so a dev build of the same ID signed
  *Apple Development* meets a stale Developer ID requirement and `tccd` logs
  `Failed to match existing code requirement`. Suspect this first when a grant
  silently does nothing; `tccutil reset <service> <bundle-id>` clears the record,
  and a never-used bundle ID (or a fresh user/VM) is the only clean re-test.
- **Accessibility does not use `tccd`'s generic consent sheet**, so its logs read
  oddly: a request answers *"Service kTCCServiceAccessibility does not allow
  prompting; returning Unknown"* with `DB Action:None`. That describes the `tccd`
  preflight **only** — the flow continues into `universalAccessAuthWarn`, which
  makes its own `TCCAccessCopyInformation` call and pre-creates an unchecked row
  when no matching record exists. Reading `DB Action:None` as "nothing is ever
  written" is wrong, and it points debugging away from the stale-requirement case
  above.
- `CBCentralManager.authorization` deliberately stays an `AnyClass::get` +
  `msg_send!` lookup rather than `objc2-core-bluetooth`: a missing class must
  degrade to `Unknown`, not panic.

[TN3127]: https://developer.apple.com/documentation/technotes/tn3127-inside-code-signing-requirements

## Availability: the bindings do not know the deployment floor

The bundles declare macOS 13.0 (`MACOSX_DEPLOYMENT_TARGET` in the release
workflows, `LSMinimumSystemVersion` in the `Info.plist` templates under
`crates/openlogi-desktop/bundle/`), but `objc2` generates every symbol a header
declares regardless of its `API_AVAILABLE(macos(N))`, and Rust has no
`@available` check. A *function* newer than the floor merely crashes
when called on an older macOS; an extern *static* — `SMAppServiceErrorDomain`
is `macos(15.0)` while the rest of `SMAppService` is 13.0 — is bound by dyld
at load, so the whole binary is refused before `main` (#1279; 0.8.2 and 0.8.3
would not launch on 13 or 14). CI never runs on the floor release, so nothing
catches it after the fact.

Before using a generated symbol, read its `API_AVAILABLE` in the SDK header
(`xcrun --show-sdk-path`). If it is newer than the floor: for a string
constant, spell the documented value out (the error domain above is the
literal `"SMAppServiceErrorDomain"` on every release since 13); for a
function, gate the call on the OS version and resolve it with `dlsym` —
never import it strongly.

## Raw `extern` blocks: only where no bindings exist

Typed framework crates are the default; a hand-written `unsafe extern "C"` block
is allowed **only** for symbols objc2 has no bindings for, and it stays next to
its single user. The current set, all deliberate:

- `openlogi-hook`: `CGEventCopyIOHIDEvent` / `IOHIDEventGetSenderID` —
  undocumented, no bindings anywhere.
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
- `openlogi-inject`: the `dlopen`/`dlsym`-resolved private SPIs
  (`CoreDockSendNotification`, the CGS symbolic-hotkey trio), and in
  `keyboard_layout.rs` Text Input Source Services, `LMGetKbdType`, and
  `UCKeyTranslate` — `objc2-carbon` skips HIToolbox and `objc2-core-services`
  skips CarbonCore. `UCKeyTranslate`'s lengths are `UniCharCount`, an
  `unsigned long`: `usize`, not `u32`.
- the `disclaim` crate: `responsibility_spawnattrs_setdisclaim` (private SPI).

## The `unsafe` that remains (and the `SAFETY` rule)

`unsafe_code` is `deny` workspace-wide; every file that needs it opts in with a
scoped `#[expect(unsafe_code, reason = "…")]`, and every block does one operation
under a `SAFETY` comment. Where it currently lives on macOS:

- `agent/status_item.rs` — `NSMenuItem::initWithTitle_action_keyEquivalent` +
  `setTarget:` (raw selector; the target is a *weak* reference, which is why the
  tray keeps `MenuTarget` alive for the app's lifetime).
- `agent/activity_macos.rs` — the `IOPMConnection` calls, its C callback (the
  `param` is the gate the `PowerConnection` keeps alive, and `Drop` drains the
  delivery queue before that `Arc` goes), and the `CGSession` dictionary cast.
- `agent/tray.rs` — `msg_send![super(this), init]`, the notification-center
  `addObserver:selector:name:object:`, and the `NSWorkspaceSession*Notification`
  name statics.
- `agent/lifecycle/armed_session.rs` — `SessionGetInfo` (`objc2-security`,
  `AuthSession`) and `sysctlbyname("kern.bootsessionuuid")`: two out-pointer reads
  that identify the login session, so the dormancy gate can re-arm a crash respawn.
- `agent-core/src/watchers/camera.rs` — `objc2-core-media-io` property reads
  write device IDs and running flags into caller-provided buffers. Check the
  returned byte counts before reading either buffer.
- `hook/macos.rs` — the whole tap (Core Graphics / Core Foundation C APIs),
  `AXIsProcessTrusted[WithOptions]` with the two extern statics they need
  (`kAXTrustedCheckOptionPrompt`, `kCFBooleanTrue`), and the `kern.sleeptime` /
  `kern.waketime` `sysctlbyname` reads the lifecycle watchdog gates its gap
  discount on. Its module-wide `#![expect(unsafe_code)]` covers the hook files
  below as well.
- `hook/macos/foreground.rs` — the `NSWorkspace` activation-observer
  registration and typed notification payload, and `NSString::to_str(pool)`
  (the borrow is tied to the pool).
- `hook/macos/secure_input.rs` — the `CGSession` dictionary cast.
- `hook/macos/sender.rs` — the sender-id `extern` calls and the IOKit registry
  walk, including the Create-rule `CFString` / `CFNumber` wraps.
- `hook/macos/hid_watch.rs` — the `IOHIDManager` setup and its C callbacks
  (their context is the watched state, which the watcher thread keeps alive
  until it has closed the manager), the unchecked element type, and the `Send`
  impls that let the tap thread hold a retained device and wake the watcher's
  run loop. Keep the `IOHIDDeviceGetValue` out-pointer nullable: the binding
  types it as never null.
- `hook/macos/probe.rs` — the `CGGetActiveDisplayList` out-pointers; the rest of
  Flow's pointer probe is safe `objc2-core-graphics`.
- `inject/macos/ax.rs` — AX attribute-copy out-pointers and the unchecked
  `AXChildren` element type; each child is downcast before use.
- `inject/macos/browser.rs` — typed AX creation, `AXPress`, and
  `NSString::to_str(pool)` for Safari validation.
- `inject/macos/menu_shortcut.rs` — AX application creation and `AXPress` on the
  frontmost app's menu item. The probe menu itself is safe `objc2-app-kit` on
  the main thread: AppKit remaps an item for the keyboard layout only once the
  run loop has turned with it in the main menu, so the agent installs the probes
  before `NSApplication::run`, and workers read them through `main_thread.rs`.
- `inject/macos/keyboard_layout.rs` — the input-source copy and property read,
  `LMGetKbdType`, and `UCKeyTranslate` over the copied `uchr` bytes. Text Input
  Source Services must run on the main thread (HIToolbox crashes when another
  thread reads the layout), so a worker hands the read to the main queue and
  waits a bounded time; only `UCKeyTranslate`, a pure function of the copied
  data, runs on the worker.
- `inject/macos/virtual_keyboard/device.rs` — `IOHIDUserDevice::with_properties`,
  `handle_report_with_time_stamp` over the eight-byte report, `mach2`'s
  `mach_absolute_time` for its timestamp, and the `Send` impl that lets the
  process-wide slot hold the device. The device is never scheduled on a dispatch
  queue, so it needs no `Activate` / `Cancel` pair: releasing it removes it.
- `permissions/macos.rs` — the CoreBluetooth force-link and the `CBManager`
  class-method send. `IOHIDCheckAccess` needs none: `objc2-io-kit` exposes it as
  a safe fn, in `openlogi-permissions` and `openlogi-hid` alike.
- `overlay/platform.rs` — borrowing GPUI's live `NSView` from
  `RawWindowHandle::AppKit` on the main thread (`mac_ring_window`, retained into
  `Retained<NSView>`), `NSEvent::removeMonitor`, and the
  `CGGetActiveDisplayList` / `CGDisplayBounds` pair.
- `desktop/platform/os.rs` — reading AppKit's `NSAppearanceName` statics to set
  `NSApp.appearance`.
- `desktop/platform/registration/macos.rs` — the `SMAppService` calls (all generated
  bindings are `unsafe fn`s). Together with `os.rs`, the GUI's entire `unsafe`
  surface.
- `camera/{macos,capture_macos}.rs` — the AVFoundation / CoreMedia / CoreVideo
  calls (nearly all generated bindings are `unsafe fn`s), the framework constant
  reads, and the row copies out of a locked `CVPixelBuffer`.
- `camera/uvc_macos/iokit.rs` — the IOKit USB plug-in; the file deliberately
  concentrates every `unsafe` of the macOS UVC backend so the descriptor parser
  above it is ordinary safe code.

## CGEventTap stays on `core-graphics` — on purpose

The event tap in `openlogi-hook/src/macos.rs` is **not** migrated.
`objc2-core-graphics` 0.3 *does* expose `CGEvent::tap_create`/`tap_enable` (it's
not an availability gap), but the tap's Accessibility-revoke **freeze-hazard**
state machine (the 500 ms run-loop slice + self-disable on its own thread) is
load-bearing and must stay byte-for-byte. Only the `NSWorkspace` frontmost-app
read moved to `objc2`. Don't "modernize" the tap casually.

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
  Input app read names its app through the same conversion, on the
  secure-input watcher thread, under its own pool.
- `openlogi-inject`'s `SyntheticEvent` posting — the scroll and action workers, where
  `CGEventPost` autoreleases a copy of the event's data on every call (#2893).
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

## Dependencies

`cocoa` / `objc` 0.x are gone from every crate's direct deps (they remain in
`Cargo.lock` only transitively via gpui — expected). Use `cargo add` for objc2
framework crates, then verify that `Cargo.lock` still carries one version-aligned
`gpui-pre` stack and the workspace's pinned Kit release.

Every ObjC / Core-framework crate is declared **once** in the workspace table —
`objc2`, `objc2-app-kit`, `objc2-foundation`, `objc2-core-foundation`,
`objc2-core-graphics`, `objc2-application-services`, `objc2-io-kit`,
`objc2-service-management`, `objc2-security`, `objc2-av-foundation`,
`objc2-core-media`, `objc2-core-media-io`, `objc2-core-video`, `block2`,
`core-graphics`, `core-foundation`. The header-gated ones carry
`default-features = false` there, and each member inherits with
`workspace = true` and adds only the feature modules it uses. A new one belongs
in that table too, never inline in a member manifest: the unified version is what
keeps the native framework types compatible across the app and GPUI. Trim a
member's feature list when the code that needed it moves out.

## Build & verify

The GUI crates need the real Xcode toolchain for gpui's Metal shader compile:
`DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`,
`SDKROOT=$(xcrun --show-sdk-path)`, `xcbuild` stripped from `PATH`. Behavioural
checks (tray icon shows, Open/Quit fire, device rows update, the ring follows the
cursor's display) need the running app. Confirm an FFI memory fix with `leaks`
over a multi-minute session: the `CFString`/`NSString` count must stay **flat**
(the empirical inverse of #99).
