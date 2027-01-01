# openlogi-hook — OS input capture

The event-tap crate: CGEventTap on macOS, evdev+uinput on Linux, WH_MOUSE_LL and
WH_KEYBOARD_LL on Windows. Cross-platform cfg discipline is in the
[platform rules](../AGENTS.md#platform-code-macos-green-proves-nothing), and the
macOS FFI contract is the
[openlogi-macos-ffi](../../.agents/skills/openlogi-macos-ffi/SKILL.md) skill; this
file is the crate's own load-bearing behavior.

- macOS: the CGEventTap freeze-hazard state machine is load-bearing. The tap must
  self-disable when Accessibility is revoked, on its own thread, with the bounded
  run-loop slice — a stopped watcher after grant once froze all input on the machine.
  Don't restructure it casually, and don't migrate the tap to `objc2-core-graphics`.
  The tap, its capability probe, and the `CGEvent` reads stay on `core-graphics`. The
  other native calls use the objc2 framework crates, or an `extern` block that
  the [FFI inventory](../../.agents/skills/openlogi-macos-ffi/references/inventory.md#raw-extern-blocks-only-where-no-bindings-exist)
  lists; every TCC call uses a typed binding.
- `AXIsProcessTrusted()` is **not** a revocation signal: it keeps returning `true`
  after the user deletes the app's row from System Settings, which is how #674 froze
  clicks machine-wide. `has_accessibility` pairs it with a throwaway filtering tap
  (`CGEventTapCreate` → NULL when the grant is gone); keep both, in that order — the
  trust read is the cheap short-circuit, the probe is the truth. Never probe with
  `ListenOnly`: that asks about Input Monitoring, a different grant.
- The live tap probes on cue, not every slice. `grant::ProbeCue` owns an `axwatch`
  watch — the `com.apple.accessibility.api` distributed notification plus tccd's
  `com.apple.tcc.access.changed` Darwin notification, the only one that fires when the
  row is *removed* — and a `PROBE_HEARTBEAT` backstop; each probe is a WindowServer
  round trip that stalls for seconds around a sleep transition (#952). Keep the
  heartbeat: the notifications are freshness, not a completeness proof, and the probe
  stays the authority. Delivery needs the agent's main-thread `NSApplication` loop,
  which `run_app_loop` starts once the core arms.
- Re-enabling the tap each slice is idempotent and recovers a disable the OS never
  reported. Charge `RearmBudget` from both `TapDisabledBy*` and
  `CGEventTapIsEnabled`: a tap the system keeps disabling must be let go instead of
  fought over, even when CoreGraphics omits the callback.
- Keep the `CGEventTap` owned by its run-loop thread. Normal teardown disables it
  synchronously there and `Drop` invalidates its Mach port; a watchdog whose tap
  thread is wedged force-exits so the OS destroys that process-owned port. Do not
  add cross-thread tap ownership solely to pre-invalidate it during process exit —
  Core Graphics does not document that operation as thread-safe.
- The tap callback must never block and never panic: use `try_read`/`try_lock` only,
  queue bound actions off-thread, wrap the user callback in `catch_unwind`, and keep
  the stuck-callback watchdog that force-exits the agent if the budget is exceeded.
  An active HID-level tap serialises every pointer event; a hang freezes clicks
  machine-wide. Only suppress events from remappable Logitech sources
  (`source_is_remappable`) — never the built-in trackpad.
- A macOS tap stop request is not proof of teardown. Keep the independent lifecycle
  watchdog armed until the tap thread reports the tap destroyed (and, for an explicit
  stop, the thread exited). The watchdog must not call the Accessibility trust API —
  that query can stall during TCC revocation; monitor tap-thread progress instead, and
  force-exit the agent if revocation or shutdown stalls so macOS releases the HID tap.
- A watchdog budget — lifecycle and callback alike — is charged only for stall the
  watchdog was awake to see, and a gap in a watchdog's own schedule is discounted only
  when a kernel sleep or wake fell inside it (`kern.sleeptime` / `kern.waketime`
  moved). Around such a transition the lifecycle watchdog thread has fired 1.0 s and
  4.8 s past its budget, which a thread evaluating every 100 ms cannot do: it was not
  running, and neither was the tap thread it judges. Reading its own schedule gap as
  tap-thread stall force-exited healthy agents on lid close (#952); the callback
  watchdog would read a callback entered just before the same freeze the same way. A
  gap with no transition in it is charged in full, so a watchdog merely delayed by
  scheduling still catches a wedged tap on schedule. The callback watchdog reads the
  epoch only on polls that find a callback entered (#2096), so its first sighting
  after idle polls is judged against the epoch it read last: a transition anywhere
  since then caps that one gap. Never charge more than a per-poll read would.
  Likewise the between-slice capability probe runs under `TapPhase::Probing` with
  its own budget: it is a WindowServer/TCC round trip, not tap servicing — and a
  stop that waited out a slow probe gets the short budget afresh for the teardown.
  Move the phase only through `WatchdogSignals::publish`: it refreshes progress
  *before* it publishes `Armed` again. In the other order the watchdog judges a probe
  that already returned against the pre-probe mark. Both exit logs carry `stalled_ms`
  (uptime since the stall began) and `watched_ms`; a wide gap between them is the
  process-frozen signature. The lifecycle log also carries `largest_gap_ms`: far above
  the 100 ms poll, the watchdog thread itself was not scheduled.
- AppKit reads on a thread without a run loop keep their explicit `autoreleasepool`:
  the frontmost-app, process-name, and focused-window reads, and the activation
  observer. The [FFI inventory](../../.agents/skills/openlogi-macos-ffi/references/inventory.md#off-main-autorelease-pools)
  owns the list.
  Every string they copy out (bundle id *and* localized name) must be owned before the
  pool drops.
- Secure Event Input hides `KeyDown` / `KeyUp` from every tap while any process holds it;
  mouse events and `FlagsChanged` still arrive. `secure_input_enabled` /
  `secure_input_app` report it off the tap thread so the GUI can say why key bindings
  stopped. Never read them from the tap callback: the app read is an AppKit and
  WindowServer round trip.
- This crate ships non-macOS implementations (evdev/uinput, WH_MOUSE_LL) that a
  macOS-green build never compiles. CI lints and tests them; treat the linux/windows CI
  jobs as the check, not local builds.
