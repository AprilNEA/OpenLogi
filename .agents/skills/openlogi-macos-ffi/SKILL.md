---
name: openlogi-macos-ffi
description: Rules for OpenLogi's macOS native code, covering objc2 ownership, main-thread types, TCC permission bindings, SDK availability, raw extern blocks, and autorelease pools, with the inventory of every native file. Use before you add, edit, move, or review Rust code that calls Objective-C, AppKit, Core Graphics, IOKit, Core Foundation, Accessibility, or a private macOS symbol.
---

# macOS native FFI

OpenLogi's Objective-C FFI runs on **`objc2`** (0.6 / framework crates 0.3):
`Retained<T>` smart pointers, typed framework objects, `define_class!` for
subclasses. It is spread across crates rather than one directory — the GUI owns
almost none of it.

Before you edit a native file, read its row and its constraint in
[the inventory](references/inventory.md). When you add, move, or delete a file with
`unsafe` code, an `extern` symbol, or an autorelease pool, update that reference in
the same change.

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

## CGEventTap stays on `core-graphics` — on purpose

The event tap in `openlogi-hook/src/macos.rs` is **not** migrated.
`objc2-core-graphics` 0.3 *does* expose `CGEvent::tap_create`/`tap_enable` (it's
not an availability gap), but the tap's Accessibility-revoke **freeze-hazard**
state machine (the 500 ms run-loop slice + self-disable on its own thread) is
load-bearing and must stay byte-for-byte. The capability probe and the `CGEvent`
reads stay on `core-graphics` with it. Don't "modernize" the tap casually.

## Dependencies

`cocoa` / `objc` 0.x are gone from `Cargo.lock`; do not bring them back. Use
`cargo add` for objc2 framework crates, then verify that `Cargo.lock` still has one
`gpui` package and one `gpui-kit` revision.

Every ObjC / Core-framework crate (`objc2*`, `block2`, `dispatch2`,
`core-graphics`, `core-foundation`) is declared **once** in the workspace table of
the root `Cargo.toml`. The header-gated ones carry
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
